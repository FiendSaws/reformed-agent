//! Check tracked files for release credentials without retaining matched text.

use std::borrow::Cow;
use std::fs;
use std::process::Command;
use std::sync::LazyLock;

use clap::Args;
use fancy_regex::Regex;

use crate::py::{self, Py};
use crate::report_io::{ensure_parent, resolve_argument, write_report};

const SKIP_PREFIXES: &[&str] = &[".git/", "target/", "node_modules/", ".sync-reports/"];

const SKIP_LINE_HINTS: &[&str] = &[
    "example",
    "redacted",
    "dummy",
    "placeholder",
    "test-key",
    "fake",
    "xxxx",
    "changeme",
    "detect_secrets(",
    concat!("sk-", "abc123def456ghi789jkl012mno345"),
    concat!("akia", "1234567890abcdef"),
    "abcdefghijklmnopqrstuvwxyzabcd1234",
    "miievg",
    concat!("1234567890", ":", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
];

const SAFE_FIXTURE_SUBSTRINGS: &[&str] = &[
    "tok_super_secret_123456",
    concat!("sk-ant-", "oat01-abcdef1234567890"),
    concat!("sk-ant-", "api03-abcdef1234567890"),
    concat!("sk-ant-", "oat01-expired-env-token"),
    concat!("ghp_", "abc123def456ghi789jkl"),
    concat!("7123456789", ":", "aahdqtcvch1vgwjxfseofsas0k5paldsaw"),
    concat!("sk-ant-", "oat-expiredtoken00000"),
    concat!("sk-ant-", "api03-regularpaypertokenkey"),
    concat!("sk-ant-", "oat01-from-claude-setup"),
    concat!("ghp_", "abcdefghijklmnop1234"),
    concat!("gho_", "abcdefghijklmnop1234"),
    concat!("ghu_", "abcdefghijklmnop1234"),
    concat!("sk-ant-", "api-abcdef1234567890"),
    concat!("sk-ant-", "api03-test1234567890"),
    concat!("ghp_", "1234567890abcdef1234"),
    concat!("xoxb-", "1234567890-abcdef"),
    concat!("sk-", "abcdefghijklmnopqrstuvwxyz1234567890"),
    concat!("7123456789", ":", "aah1bgcioijsuzi1niisinr5cci6ikp"),
    concat!("sk-ant-", "api03-your-second-key"),
    concat!("xoxb-", "your-bot-token-here"),
    concat!("xoxb-", "workspace1-token"),
    concat!("xoxb-", "workspace2-token"),
    concat!("xoxb-", "workspace3-token"),
    concat!("xoxb-", "workspace-token-here"),
    concat!("sk-ant-", "api03-abcdefghijklmnopqrstuvwxyz0123456789"),
];

const PATTERNS: &[(&str, &str)] = &[
    ("openai_key", r"\bsk-[A-Za-z0-9]{20,}\b"),
    ("anthropic_key", r"\bsk-ant-[A-Za-z0-9\-_]{20,}\b"),
    ("github_pat", r"\bgh[pousr]_[A-Za-z0-9]{20,}\b"),
    ("telegram_bot_token", r"\b\d{8,10}:[A-Za-z0-9_-]{30,}\b"),
    ("aws_access_key", r"\bAKIA[0-9A-Z]{16}\b"),
    ("slack_token", r"\bxox[baprs]-[A-Za-z0-9-]{16,}\b"),
    (
        "private_key_block",
        r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----",
    ),
];

const REDACTED: &str = "[redacted]";

// Python's word character set is alphanumeric characters and underscore.
// The regex crate's default Unicode word class also includes combining marks.
const PYTHON_WORD: &str = r"[\p{L}\p{N}_]";

struct Detector {
    name: &'static str,
    candidate: Regex,
    boundary_checked: Option<Regex>,
}

impl Detector {
    fn new(name: &'static str, pattern: &str) -> Result<Self, fancy_regex::Error> {
        let body = pattern
            .strip_prefix(r"\b")
            .and_then(|rest| rest.strip_suffix(r"\b"));
        let candidate = Regex::new(body.unwrap_or(pattern))?;
        let boundary_checked = body
            .map(|body| {
                // Check boundaries only on lines that can match the detector.
                let boundary = format!(
                    r"(?:(?<!{PYTHON_WORD})(?={PYTHON_WORD})|(?<={PYTHON_WORD})(?!{PYTHON_WORD}))"
                );
                Regex::new(&format!("{boundary}{body}{boundary}"))
            })
            .transpose()?;
        Ok(Self {
            name,
            candidate,
            boundary_checked,
        })
    }

    fn is_match(&self, text: &str) -> Result<bool, fancy_regex::Error> {
        if !self.candidate.is_match(text)? {
            return Ok(false);
        }
        self.boundary_checked
            .as_ref()
            .map_or(Ok(true), |regex| regex.is_match(text))
    }
}

static DETECTORS: LazyLock<Result<Vec<Detector>, String>> = LazyLock::new(|| {
    PATTERNS
        .iter()
        .map(|&(name, pattern)| {
            Detector::new(name, pattern)
                .map_err(|error| format!("cannot compile release scanner detector {name}: {error}"))
        })
        .collect()
});

#[derive(Args, Debug)]
#[command(args_override_self = true, infer_long_args = true)]
pub struct ScanArgs {
    /// Repository root.
    #[arg(long, default_value = ".")]
    repo_root: String,
    /// Optional JSON report output path.
    #[arg(long, default_value = "")]
    report: String,
}

#[derive(Debug, PartialEq, Eq)]
struct Finding<'a> {
    file: &'a str,
    line: usize,
    detector: &'a str,
}

impl Finding<'_> {
    fn report_entry(&self) -> Py {
        Py::dict([
            ("file", Py::Str(self.file.to_string())),
            ("line", Py::Int(self.line as i128)),
            ("pattern", Py::Str(self.detector.to_string())),
            ("snippet", Py::Str(REDACTED.to_string())),
        ])
    }
}

fn utf8_ignoring_errors(bytes: &[u8]) -> Cow<'_, str> {
    if let Ok(valid) = std::str::from_utf8(bytes) {
        Cow::Borrowed(valid)
    } else {
        Cow::Owned(bytes.utf8_chunks().map(|chunk| chunk.valid()).collect())
    }
}

fn should_skip_file(relative: &str) -> bool {
    let normalized = relative.replace('\\', "/");
    SKIP_PREFIXES
        .iter()
        .any(|&prefix| normalized.starts_with(prefix))
        || [".png", ".jpg", ".jpeg", ".gif", ".pdf", ".ico", ".wasm"]
            .iter()
            .any(|&suffix| normalized.ends_with(suffix))
}

fn file_findings<'a>(
    relative: &'a str,
    contents: &str,
    detectors: &[Detector],
    findings: &mut Vec<Finding<'a>>,
) -> Result<(), String> {
    let contents = if contents.contains("\r\n") {
        Cow::Owned(contents.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(contents)
    };
    for (line, text) in contents
        .split_terminator([
            '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
        ])
        .enumerate()
    {
        let folded = text.to_lowercase();
        if SKIP_LINE_HINTS
            .iter()
            .chain(SAFE_FIXTURE_SUBSTRINGS)
            .any(|&hint| folded.contains(hint))
        {
            continue;
        }
        for detector in detectors {
            if detector
                .is_match(text)
                .map_err(|_| format!("release scanner detector {} failed", detector.name))?
            {
                findings.push(Finding {
                    file: relative,
                    line: line + 1,
                    detector: detector.name,
                });
            }
        }
    }
    Ok(())
}

pub fn run(args: ScanArgs) -> Result<i32, String> {
    let root = resolve_argument(&py::expanduser(&args.repo_root)?)?;
    let listing = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(&root)
        .output()
        .map_err(|error| format!("could not run git: {error}"))?;
    if !listing.status.success() {
        return Err("git ls-files failed; run from a git repository root".to_string());
    }
    let paths = utf8_ignoring_errors(&listing.stdout);
    let detectors = DETECTORS.as_ref().map_err(Clone::clone)?;
    let mut findings = Vec::new();
    for relative in paths.split('\0').filter(|path| !path.is_empty()) {
        let file = root.join(relative);
        if should_skip_file(relative) || !file.is_file() {
            continue;
        }
        if let Some(bytes) = fs::read(file).ok().filter(|bytes| !bytes.contains(&0)) {
            let text = utf8_ignoring_errors(&bytes);
            file_findings(relative, &text, detectors, &mut findings)?;
        }
    }

    if !args.report.is_empty() {
        let path = py::join(&root, &args.report);
        ensure_parent(&path)?;
        let report = Py::dict([
            ("repo_root", Py::Str(py::path_str(&root))),
            ("total_findings", Py::Int(findings.len() as i128)),
            (
                "findings",
                Py::List(findings.iter().map(Finding::report_entry).collect()),
            ),
        ]);
        write_report(&path, py::dumps(&report, Some(2), false) + "\n")?;
    }
    if findings.is_empty() {
        println!("[release-secret-scan] OK: no tracked secret patterns detected");
        return Ok(0);
    }
    println!("[release-secret-scan] FAILED: potential secrets detected");
    for finding in findings.iter().take(50) {
        eprintln!(
            "- {}:{} [{}] {REDACTED}",
            finding.file, finding.line, finding.detector
        );
    }
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn findings_keep_locations_and_never_keep_the_matched_text() {
        let detectors = [Detector::new("fixture", r"\bmarker\b").unwrap()];
        let mut findings = Vec::new();
        file_findings(
            "notes.txt",
            "plain\r\nmarker\u{2028}plain\rmarker",
            &detectors,
            &mut findings,
        )
        .unwrap();
        assert_eq!(
            findings
                .iter()
                .map(|finding| finding.line)
                .collect::<Vec<_>>(),
            [2, 4]
        );
        assert_eq!(
            findings[0].report_entry().get("snippet"),
            Some(&Py::Str(REDACTED.to_string()))
        );
        assert!(!detectors[0].is_match("prefixmarker").unwrap());
        assert!(!detectors[0].is_match("markervalue").unwrap());
    }

    #[test]
    fn paths_and_source_ignore_invalid_utf8() {
        const ISOLATED: &str = "HERMES_PARITY_RELEASE_SECRET_SCAN_ISOLATED";
        if std::env::var_os(ISOLATED).is_some() {
            assert_eq!(utf8_ignoring_errors(b"a\xffb\xe2\x82"), "ab");
            let detectors = DETECTORS.as_ref().unwrap();
            let mut findings = Vec::new();
            file_findings(
                "a.txt",
                "example_token placeholder",
                detectors,
                &mut findings,
            )
            .unwrap();
            assert!(findings.is_empty());

            let non_git = tempfile::tempdir().unwrap();
            assert!(run(ScanArgs {
                repo_root: non_git.path().to_string_lossy().into_owned(),
                report: String::new(),
            })
            .is_err());

            let repo = tempfile::tempdir().unwrap();
            let root = repo.path();
            let git_run = |args: &[&str]| {
                Command::new("git")
                    .arg("-C")
                    .arg(root)
                    .args(args)
                    .output()
                    .unwrap()
            };
            assert!(git_run(&["init", "-q"]).status.success());
            fs::write(root.join("clean.txt"), "hello\n").unwrap();
            fs::write(root.join("bin.dat"), b"a\0b").unwrap();
            fs::write(root.join("deleted.txt"), "gone\n").unwrap();
            assert!(git_run(&["add", "-A"]).status.success());
            fs::remove_file(root.join("deleted.txt")).unwrap();
            assert_eq!(
                run(ScanArgs {
                    repo_root: root.to_string_lossy().into_owned(),
                    report: String::new(),
                })
                .unwrap(),
                0
            );
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let output = crate::script_helpers::rerun_test_isolated(
            module_path!(),
            "paths_and_source_ignore_invalid_utf8",
            home.path(),
            &[
                (ISOLATED, std::ffi::OsStr::new("1")),
                ("GIT_ALLOW_PROTOCOL", std::ffi::OsStr::new("file")),
                ("GIT_TERMINAL_PROMPT", std::ffi::OsStr::new("0")),
            ],
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let ok = output.status.success() && stdout.contains("1 passed");
        assert!(ok, "stdout:\n{stdout}\nstderr:\n{stderr}");
    }

    #[test]
    fn scanner_source_contains_no_raw_credential_literals_and_allowlist_still_suppresses() {
        let detectors = DETECTORS.as_ref().unwrap();
        let source = include_str!("release_secret_scan.rs");
        for (idx, line) in source.lines().enumerate() {
            for detector in detectors {
                assert!(
                    !detector.is_match(line).unwrap(),
                    "line {} matched detector {}",
                    idx + 1,
                    detector.name
                );
            }
        }
        let mut findings = Vec::new();
        for fixture in SAFE_FIXTURE_SUBSTRINGS {
            file_findings("fixture.txt", fixture, detectors, &mut findings).unwrap();
        }
        assert!(findings.is_empty());
    }
}
