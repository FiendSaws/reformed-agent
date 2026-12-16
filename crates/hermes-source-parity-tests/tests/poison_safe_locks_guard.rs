//! Source guard ensuring production Rust code does not panic on poisoned
//! `Mutex` or `RwLock` locks via `.lock().unwrap()`, `.read().unwrap()`,
//! `.write().unwrap()`, or `.expect(...)`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;

const DQUOTE: u8 = 0x22;
const SQUOTE: u8 = 0x27;
const BACKSLASH: u8 = 0x5c;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn repo_files(root: &Path, dirs: &[&str]) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
        ])
        .args(dirs)
        .output()
        .expect("run git ls-files");
    assert!(output.status.success(), "git ls-files failed: {output:?}");
    String::from_utf8(output.stdout)
        .expect("git paths are UTF-8")
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

fn is_production_rust_file(path: &str) -> bool {
    if !path.ends_with(".rs") {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts
        .iter()
        .any(|part| matches!(*part, "tests" | "benches" | "examples"))
    {
        return false;
    }
    let name = parts.last().copied().unwrap_or_default();
    !(name == "tests.rs"
        || name.ends_with("_tests.rs")
        || name.ends_with("_test.rs")
        || name.starts_with("tests_")
        || name.starts_with("test_")
        || name.ends_with("_coverage_gen.rs"))
}

#[derive(Default)]
struct BraceScanState {
    in_string: bool,
    raw_hashes: Option<usize>,
    block_comment_depth: usize,
    skip_pending: bool,
    delimiter_depth: usize,
    generic_depth: usize,
    brace_depth: usize,
}

fn advance_block_comment(bytes: &[u8], i: usize, state: &mut BraceScanState) -> Option<usize> {
    if state.block_comment_depth == 0 {
        return None;
    }
    if bytes[i..].starts_with(b"/*") {
        state.block_comment_depth += 1;
        return Some(i + 2);
    }
    if bytes[i..].starts_with(b"*/") {
        state.block_comment_depth -= 1;
        return Some(i + 2);
    }
    Some(i + 1)
}

fn advance_in_string(bytes: &[u8], i: usize, state: &mut BraceScanState) -> Option<usize> {
    if let Some(hashes) = state.raw_hashes {
        let end = i + 1 + hashes;
        if bytes[i] == DQUOTE && end <= bytes.len() && bytes[i + 1..end].iter().all(|b| *b == b'#')
        {
            state.raw_hashes = None;
            return Some(end);
        }
        return Some(i + 1);
    }
    if !state.in_string {
        return None;
    }
    if bytes[i] == BACKSLASH {
        return Some(i + 2);
    }
    if bytes[i] == DQUOTE {
        state.in_string = false;
    }
    Some(i + 1)
}

fn try_enter_raw_string(bytes: &[u8], i: usize, state: &mut BraceScanState) -> Option<usize> {
    if bytes[i] != b'r' {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() && bytes[j] == b'#' {
        j += 1;
    }
    if j < bytes.len() && bytes[j] == DQUOTE {
        state.raw_hashes = Some(j - i - 1);
        return Some(j + 1);
    }
    None
}

fn try_enter_char_literal(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes[i] != SQUOTE {
        return None;
    }
    if i + 3 < bytes.len() && bytes[i + 1] == BACKSLASH && bytes[i + 3] == SQUOTE {
        return Some(i + 4);
    }
    if i + 2 < bytes.len() && bytes[i + 2] == SQUOTE {
        return Some(i + 3);
    }
    None
}

fn try_enter_literal_or_comment(
    bytes: &[u8],
    i: usize,
    state: &mut BraceScanState,
) -> Option<usize> {
    if bytes[i..].starts_with(b"/*") {
        state.block_comment_depth = 1;
        return Some(i + 2);
    }
    if bytes[i] == DQUOTE {
        state.in_string = true;
        return Some(i + 1);
    }
    try_enter_raw_string(bytes, i, state).or_else(|| try_enter_char_literal(bytes, i))
}

fn blank_range(out: &mut [u8], start: usize, end: usize) {
    for b in &mut out[start..end] {
        if *b != b'\n' {
            *b = b' ';
        }
    }
}

fn skip_line_comment(bytes: &[u8], i: usize) -> Option<usize> {
    if !bytes[i..].starts_with(b"//") {
        return None;
    }
    let mut j = i + 2;
    while j < bytes.len() && bytes[j] != b'\n' {
        j += 1;
    }
    Some(j)
}

fn step_skipped_token(bytes: &[u8], i: usize, state: &mut BraceScanState) {
    let byte = bytes[i];
    // A field ends at a comma or the enclosing brace. Commas inside a
    // signature, tuple or generic type do not end the attributed item.
    if state.skip_pending {
        match byte {
            b'(' | b'[' => state.delimiter_depth += 1,
            b'{' if state.delimiter_depth != 0 || state.generic_depth != 0 => {
                state.delimiter_depth += 1;
                return;
            }
            b')' | b']' | b'}' if state.delimiter_depth != 0 => {
                state.delimiter_depth -= 1;
                return;
            }
            // Comparisons inside const expressions are not generic arguments.
            _ if state.delimiter_depth != 0 => return,
            b'<' => state.generic_depth += 1,
            b'>' if !bytes[..i].ends_with(b"-") => {
                state.generic_depth = state.generic_depth.saturating_sub(1)
            }
            b',' if state.generic_depth == 0 => state.skip_pending = false,
            b';' | b'}' => state.skip_pending = false,
            _ => {}
        }
    }
    match byte {
        b'{' => {
            state.brace_depth += 1;
            state.skip_pending = false;
        }
        b'}' => state.brace_depth = state.brace_depth.saturating_sub(1),
        _ => {}
    }
}

fn strip_cfg_test_blocks(text: &str, cfg_test: &Regex) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut attr_ranges = cfg_test
        .find_iter(text)
        .map(|m| (m.start(), m.end()))
        .peekable();
    let mut state = BraceScanState::default();
    let mut i = 0;
    while i < bytes.len() {
        // Comments and literals can contain both fake attributes and lock calls.
        if let Some(next) = advance_block_comment(bytes, i, &mut state)
            .or_else(|| advance_in_string(bytes, i, &mut state))
            .or_else(|| skip_line_comment(bytes, i))
            .or_else(|| try_enter_literal_or_comment(bytes, i, &mut state))
        {
            let next = next.min(bytes.len());
            blank_range(&mut out, i, next);
            i = next;
            continue;
        }
        while attr_ranges.peek().is_some_and(|&(s, _)| s < i) {
            attr_ranges.next();
        }
        if !state.skip_pending && state.brace_depth == 0 {
            if let Some(&(s, e)) = attr_ranges.peek() {
                if s == i {
                    attr_ranges.next();
                    blank_range(&mut out, s, e);
                    state = BraceScanState {
                        skip_pending: true,
                        ..Default::default()
                    };
                    i = e;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        step_skipped_token(bytes, i, &mut state);
        blank_range(&mut out, i, i + 1);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn strip_cfg_test_blocks_preserves_production_code_after_inline_tests() {
    let cfg_test = Regex::new(r"(?m)^\s*#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]").unwrap();
    let sample = [
        "fn before() { a.lock_or_recover(); }",
        "/*",
        "#[cfg(test)]",
        "example.lock().unwrap() */",
        "fn real() { actual.lock().unwrap(); }",
        "const HELP: &str = r#\"",
        "#[cfg(test)]",
        "fake.read().unwrap()\"#;",
        "// comment.write().unwrap()",
        "fn also_real() { actual.read().unwrap(); }",
        "struct Policy {",
        "    #[cfg(test)]",
        "    resolver: HashMap<String, usize>,",
        "    timeout: Duration,",
        "    #[cfg(test)]",
        "    bytes: [u8; if 1 < 2 { 1 } else { 2 }],",
        "    #[cfg(test)]",
        "    flag: bool",
        "}",
        "impl Default for Policy { fn default() -> Self { policy.lock().unwrap() } }",
        "#[cfg(test)]",
        "fn pair<F: Fn() -> u8, T>(a: F, b: T) { pair.lock().unwrap(); }",
        "#[cfg(test)]",
        "// comment with ; should not terminate skip_pending",
        "mod tests {",
        "    const OPEN: &str = \"{\";",
        "    const RAW: &str = r#\"{{\"#;",
        "    const CH: char = '{';",
        "    // comment with {",
        "    /* block comment with { */",
        "    fn helper() { b.lock().unwrap(); }",
        "} fn same_line_after() { d.lock().unwrap(); }",
        "fn after() { c.lock().unwrap(); }",
    ]
    .join("\n");
    let stripped = strip_cfg_test_blocks(&sample, &cfg_test);
    assert!(!stripped.contains("example.lock()"));
    assert!(!stripped.contains("fake.read()"));
    assert!(!stripped.contains("comment.write()"));
    assert!(stripped.contains("actual.lock().unwrap()"));
    assert!(stripped.contains("actual.read().unwrap()"));
    assert!(!stripped.contains("resolver:"));
    assert!(!stripped.contains("usize>"));
    assert!(stripped.contains("timeout: Duration"));
    assert!(!stripped.contains("],"));
    assert!(stripped.contains("policy.lock().unwrap()"));
    assert!(!stripped.contains("pair.lock()"));
    assert_eq!(stripped.lines().count(), sample.lines().count());
    assert!(!stripped.contains("b.lock().unwrap()"));
    assert!(stripped.contains("d.lock().unwrap()"));
    assert!(stripped.contains("c.lock().unwrap()"));
}

#[test]
fn production_rust_uses_no_panicking_lock_unwrap() {
    let root = repo_root();
    let cfg_test = Regex::new(r"(?m)^\s*#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]").unwrap();
    let panicking_lock =
        Regex::new(r"\.(lock|read|write)\(\)\s*\.\s*(unwrap|expect)\s*\(").unwrap();
    let mut found = Vec::new();
    for path in repo_files(&root, &["crates"])
        .into_iter()
        .filter(|path| is_production_rust_file(path))
    {
        let Ok(text) = fs::read_to_string(root.join(&path)) else {
            continue;
        };
        let prod = strip_cfg_test_blocks(&text, &cfg_test);
        for m in panicking_lock.find_iter(&prod) {
            let line = prod[..m.start()].bytes().filter(|b| *b == b'\n').count() + 1;
            found.push(format!("{path}:{line}: {}", m.as_str().replace('\n', " ")));
        }
    }
    assert!(
        found.is_empty(),
        "Production panicking lock unwrap/expect detected:\n{}",
        found.join("\n")
    );
}
