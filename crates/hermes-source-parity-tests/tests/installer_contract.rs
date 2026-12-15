use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct TempTree {
    path: PathBuf,
}

impl TempTree {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "hermes-installer-contract-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp tree");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct InstallerFixture {
    _temp: TempTree,
    root: PathBuf,
    install_dir: PathBuf,
    home_dir: PathBuf,
    tools_dir: PathBuf,
    invocation_log: PathBuf,
    tar_mark: PathBuf,
}

impl InstallerFixture {
    fn new(label: &str) -> Self {
        let temp = TempTree::new(label);
        let root = temp.path().to_path_buf();
        let install_dir = root.join("bin");
        let home_dir = root.join("home");
        let tools_dir = root.join("tools");
        let invocation_log = root.join("hermes-invocations.log");
        let tar_mark = root.join("tar-ran");

        fs::create_dir_all(&install_dir).expect("create install dir");
        fs::create_dir_all(&home_dir).expect("create home dir");
        fs::create_dir_all(&tools_dir).expect("create fake tools dir");

        // Serves a fixed archive (none when HERMES_FAKE_ARCHIVE is "missing"),
        // a SHA256SUMS that lists it under every asset
        // name (or a wrong hash, near-miss names or no file, per
        // HERMES_FAKE_SUMS), an empty signature bundle, and a redirect from
        // releases/latest to the tag in HERMES_FAKE_LATEST_TAG (none when
        // that is empty). Logs every URL to HERMES_FAKE_CURL_LOG.
        write_executable(
            &tools_dir.join("curl"),
            r#"#!/usr/bin/env sh
out=""
url=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-o" ]; then
    out="$2"
    shift 2
  else
    url="$1"
    shift
  fi
done
if [ -z "$out" ]; then
  exit 2
fi
printf '%s\n' "$url" >> "${HERMES_FAKE_CURL_LOG:-/dev/null}"
case "$url" in
  */releases/latest)
    tag="${HERMES_FAKE_LATEST_TAG-v9.9.9}"
    [ -n "$tag" ] || exit 22
    printf 'https://github.com/yungSNAT/reformed-agent/releases/tag/%s' "$tag"
    exit 0
    ;;
esac
mkdir -p "$(dirname "$out")"
case "$url" in
  */SHA256SUMS)
    [ "${HERMES_FAKE_SUMS:-}" = "missing" ] && exit 22
    sum="$({ if [ -n "${HERMES_TEST_ARCHIVE_FILE:-}" ]; then cat "$HERMES_TEST_ARCHIVE_FILE"; else printf 'fake-archive\n'; fi; } | { sha256sum 2>/dev/null || shasum -a 256; } | awk '{print $1}')"
    [ "${HERMES_FAKE_SUMS:-}" = "wrong" ] && sum="0000000000000000000000000000000000000000000000000000000000000000"
    : > "$out"
    name=reformed-agent
    [ "${HERMES_FAKE_ARCHIVE:-}" = "legacy" ] && name=hermes
    for os in linux-x86_64 linux-aarch64 linux-arm64 linux-armv7-musl linux-i686-musl linux-riscv64-musl macos-x86_64 macos-aarch64 macos-arm64; do
      if [ "${HERMES_FAKE_SUMS:-}" = "other-names" ]; then
        printf '%s  reformed-agent-%s.tar.gz.old\n%s  x-reformed-agent-%s.tar.gz\n' "$sum" "$os" "$sum" "$os" >> "$out"
      else
        printf '%s  %s-%s.tar.gz\n' "$sum" "$name" "$os" >> "$out"
      fi
    done
    ;;
  */SHA256SUMS.sigstore.json) printf '{}\n' > "$out" ;;
  *)
    [ "${HERMES_FAKE_ARCHIVE:-}" = "missing" ] && exit 22
    case "${HERMES_FAKE_ARCHIVE:-}:$url" in
      legacy:*/reformed-agent-*.tar.gz) exit 22 ;;
    esac
    if [ -n "${HERMES_TEST_ARCHIVE_FILE:-}" ]; then cp "$HERMES_TEST_ARCHIVE_FILE" "$out"; else printf 'fake-archive\n' > "$out"; fi
    ;;
esac
"#,
        )
        .expect("write fake curl");

        write_executable(
            &tools_dir.join("tar"),
            r#"#!/usr/bin/env sh
if [ -n "${HERMES_TEST_ARCHIVE_FILE:-}" ]; then PATH="${PATH#*:}" exec tar "$@"; fi
: > "${HERMES_FAKE_TAR_MARK:?}"
name=reformed
[ "${HERMES_FAKE_ARCHIVE:-}" = "legacy" ] && name=hermes
case "$1" in
  -tzf)
    [ -n "${HERMES_FAKE_TAR_EMPTY:-}" ] || printf '%s\n' "$name"
    ;;
  -tvzf) [ "$4" = "$name" ] && printf '%s\n' "-rwxr-xr-x $name" ;;
  -xOzf)
    [ "$4" = "$name" ] || exit 2
    cat <<'BIN'
#!/usr/bin/env sh
printf '%s\n' "$*" >> "${HERMES_FAKE_BIN_LOG:?}"
exit 0
BIN
    ;;
  *) exit 2 ;;
esac
"#,
        )
        .expect("write fake tar");

        // Reports HERMES_FAKE_UNAME_S and HERMES_FAKE_UNAME_M when set, and
        // the host's values otherwise.
        write_executable(
            &tools_dir.join("uname"),
            r#"#!/usr/bin/env sh
case "$1" in
  -s) [ -n "${HERMES_FAKE_UNAME_S:-}" ] && { printf '%s\n' "$HERMES_FAKE_UNAME_S"; exit 0; } ;;
  -m) [ -n "${HERMES_FAKE_UNAME_M:-}" ] && { printf '%s\n' "$HERMES_FAKE_UNAME_M"; exit 0; } ;;
esac
PATH="${PATH#*:}" exec uname "$@"
"#,
        )
        .expect("write fake uname");

        write_executable(
            &tools_dir.join("dpkg"),
            r#"#!/usr/bin/env sh
if [ "$1" = "--print-architecture" ] && [ -n "${HERMES_FAKE_DPKG_ARCH:-}" ]; then
  printf '%s\n' "$HERMES_FAKE_DPKG_ARCH"
  exit 0
fi
exit 1
"#,
        )
        .expect("write fake dpkg");

        Self {
            _temp: temp,
            root,
            install_dir,
            home_dir,
            tools_dir,
            invocation_log,
            tar_mark,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new("bash");
        command
            .arg(repo_root().join("scripts/install.sh"))
            .arg("--version")
            .arg("v-test")
            .arg("--dir")
            .arg(&self.install_dir)
            .env("HOME", &self.home_dir)
            .env("HERMES_HOME", self.root.join("hermes-home"))
            .env("HERMES_FAKE_BIN_LOG", &self.invocation_log)
            .env("HERMES_FAKE_TAR_MARK", &self.tar_mark)
            .env("HERMES_FAKE_CURL_LOG", self.root.join("curl-urls.log"))
            .env_remove("HERMES_FAKE_LATEST_TAG")
            .env_remove("HERMES_REQUIRE_SIGNATURE")
            .env_remove("HERMES_RELEASE_BASE_URL")
            .env_remove("HERMES_FAKE_UNAME_S")
            .env_remove("HERMES_FAKE_UNAME_M")
            .env_remove("HERMES_FAKE_DPKG_ARCH")
            .env_remove("HERMES_ARM_ABI")
            .env("HERMES_INSTALL_PROBE_TIMEOUT_SECONDS", "3")
            .env("PATH", fixture_path(&self.tools_dir))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, extra_args: &[&str]) -> Output {
        let mut command = self.command();
        for arg in extra_args {
            command.arg(arg);
        }
        command.output().expect("run installer")
    }
}

fn fixture_path(tools_dir: &Path) -> String {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    format!("{}:{}", tools_dir.display(), existing.to_string_lossy())
}

fn write_executable(path: &Path, content: &str) -> io::Result<()> {
    fs::write(path, content)?;
    #[cfg(unix)]
    {
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn output_text(output: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[cfg(unix)]
#[test]
fn release_smoke_writes_failure_diagnostics_without_program_output() {
    let fixture = TempTree::new("smoke-failure");
    let assets = fixture.path().join("assets");
    fs::create_dir(&assets).expect("create staged assets");
    fs::write(
        assets.join("install.sh"),
        "#!/usr/bin/env bash\necho fixture-diagnostic-canary >&2\nexit 19\n",
    )
    .expect("write staged installer");
    let report = fixture.path().join("report.json");

    let output = Command::new("bash")
        .arg(repo_root().join("scripts/smoke-release-artifact.sh"))
        .arg("--asset-dir")
        .arg(&assets)
        .arg("--output-json")
        .arg(&report)
        .env("CI", "true")
        .env("TMPDIR", fixture.path())
        .stdin(Stdio::null())
        .output()
        .expect("run release smoke");

    assert_eq!(output.status.code(), Some(19), "{}", output_text(&output));
    let json = fs::read_to_string(report).expect("read smoke failure report");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).expect("parse smoke failure report"),
        serde_json::json!({"schema_version": 1, "status": "FAIL", "phase": "install", "exit_status": 19}),
    );
    assert!(!output_text(&output).contains("fixture-diagnostic-canary"));
}

#[cfg(unix)]
#[test]
fn release_smoke_timeout_stops_legacy_probe_descendants() {
    let fixture = TempTree::new("smoke-timeout");
    let assets = fixture.path().join("assets");
    fs::create_dir(&assets).expect("create staged assets");
    fs::write(
        assets.join("install.sh"),
        r#"#!/usr/bin/env bash
set -eu
bin="$3"
cat > "$bin/hermes" <<'SENTINEL'
#!/usr/bin/env bash
echo fixture-diagnostic-canary >&2
bash -c 'sleep 4; : > "$HERMES_SMOKE_LATE_FILE"'
SENTINEL
chmod +x "$bin/hermes"
cp "$bin/hermes" "$bin/reformed"
echo "Installing reformed from ${HERMES_RELEASE_BASE_URL}/fixture"
echo "Checksum verified against SHA256SUMS."
echo "Legacy hermes alias not installed by default"
echo "Installed to $bin/reformed"
"#,
    )
    .expect("write staged installer");
    let report = fixture.path().join("report.json");
    let late_file = fixture.path().join("late-write");

    let output = Command::new("bash")
        .arg(repo_root().join("scripts/smoke-release-artifact.sh"))
        .arg("--asset-dir")
        .arg(&assets)
        .arg("--output-json")
        .arg(&report)
        .env("CI", "true")
        .env("TMPDIR", fixture.path())
        .env("HERMES_SMOKE_COMMAND_TIMEOUT_SECONDS", "1")
        .env("HERMES_SMOKE_LATE_FILE", &late_file)
        .stdin(Stdio::null())
        .output()
        .expect("run release smoke");

    assert_eq!(output.status.code(), Some(124), "{}", output_text(&output));
    let json = fs::read_to_string(report).expect("read timeout report");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).expect("parse timeout report"),
        serde_json::json!({"schema_version": 1, "status": "FAIL", "phase": "legacy-hermes", "exit_status": 124}),
    );
    assert!(!output_text(&output).contains("fixture-diagnostic-canary"));
    std::thread::sleep(Duration::from_secs(3));
    assert!(!late_file.exists(), "timed-out probe left a child running");
}

#[test]
fn noninteractive_auto_install_skips_post_install_verification() {
    let fixture = InstallerFixture::new("noninteractive-auto");

    let output = fixture.run(&[]);
    let text = output_text(&output);

    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("Post-install setup skipped (non-interactive install). Run later:"),
        "{text}"
    );
    assert!(
        text.contains(
            "To run verification during install, pass --setup or set RUN_SETUP_MODE=always."
        ),
        "{text}"
    );
    assert!(
        !text.contains("Running post-install verification"),
        "{text}"
    );
    assert!(
        !fixture.invocation_log.exists(),
        "installed binary should not be invoked in non-interactive auto mode"
    );
}

#[test]
fn explicit_setup_runs_bounded_post_install_probes() {
    let fixture = InstallerFixture::new("explicit-setup");

    let started = Instant::now();
    let output = fixture.run(&["--setup"]);
    let elapsed = started.elapsed();
    let text = output_text(&output);

    assert!(output.status.success(), "{text}");
    assert!(
        elapsed < Duration::from_secs(5),
        "fast probes must not wait for the full watchdog timeout; elapsed={elapsed:?}\n{text}"
    );
    assert!(text.contains("Running post-install verification"), "{text}");
    assert!(text.contains("Current auth/platform status:"), "{text}");

    let invocations =
        fs::read_to_string(&fixture.invocation_log).expect("installed binary should be invoked");
    assert!(
        invocations.lines().any(|line| line == "doctor"),
        "{invocations}"
    );
    assert!(
        invocations.lines().any(|line| line == "auth status"),
        "{invocations}"
    );
    assert!(
        !invocations.lines().any(|line| line == "setup"),
        "non-TTY explicit setup should run probes but skip interactive setup: {invocations}"
    );
}

#[test]
fn default_install_preserves_existing_upstream_hermes_command() {
    let fixture = InstallerFixture::new("coexist-upstream");
    let upstream_hermes = fixture.install_dir.join("hermes");
    write_executable(
        &upstream_hermes,
        "#!/usr/bin/env sh\necho upstream hermes\n",
    )
    .expect("seed upstream hermes");

    let output = fixture.run(&[]);
    let text = output_text(&output);

    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("Legacy hermes alias not installed by default; existing upstream hermes commands are left untouched."),
        "{text}"
    );
    assert!(fixture.install_dir.join("reformed").is_file());
    assert!(!fixture.install_dir.join("reformed").is_symlink());
    assert!(
        fs::symlink_metadata(&upstream_hermes)
            .expect("upstream hermes remains")
            .file_type()
            .is_file(),
        "default installer must not replace upstream hermes with a symlink"
    );
    assert_eq!(
        fs::read_to_string(&upstream_hermes).expect("read upstream hermes"),
        "#!/usr/bin/env sh\necho upstream hermes\n"
    );
}

impl InstallerFixture {
    /// Puts a fake `cosign` on PATH that logs its arguments and exits `status`, and
    /// reports a version that has the signature fix.
    fn fake_cosign(&self, status: i32) -> PathBuf {
        self.fake_cosign_reporting(status, "echo 'GitVersion:    v3.1.6'")
    }

    /// As `fake_cosign`, with `cosign version` running `version_body` and logging nothing.
    fn fake_cosign_reporting(&self, status: i32, version_body: &str) -> PathBuf {
        let log = self.root.join("cosign-args.log");
        write_executable(
            &self.tools_dir.join("cosign"),
            &format!(
                "#!/usr/bin/env sh\nif [ \"$1\" = version ]; then {version_body}; exit 0; fi\n\
                 printf '%s\\n' \"$@\" >> '{}'\nexit {status}\n",
                log.display()
            ),
        )
        .expect("write fake cosign");
        log
    }

    /// Puts a fake `cargo` on PATH, so a source build is seen without
    /// building. Returns the file it creates when it runs.
    fn fake_cargo(&self) -> PathBuf {
        let mark = self.root.join("cargo-ran");
        write_executable(
            &self.tools_dir.join("cargo"),
            &format!("#!/usr/bin/env sh\n: > '{}'\nexit 0\n", mark.display()),
        )
        .expect("write fake cargo");
        mark
    }
}

/// Asserts the installer refused before extracting or installing anything.
fn assert_refused(fixture: &InstallerFixture, output: &Output, reason: &str) {
    let text = output_text(output);
    assert!(!output.status.success(), "{text}");
    assert!(text.contains("Refusing to install:"), "{text}");
    assert!(text.contains(reason), "{text}");
    assert!(!fixture.tar_mark.exists(), "tar ran: {text}");
    assert!(!fixture.install_dir.join("reformed").exists(), "{text}");
    assert!(!text.contains("building from source"), "{text}");
}

#[test]
fn archive_is_checked_against_sha256sums_before_extraction() {
    let fixture = InstallerFixture::new("sums-match");

    let output = fixture.run(&[]);
    let text = output_text(&output);

    assert!(output.status.success(), "{text}");
    assert!(text.contains("against SHA256SUMS."), "{text}");
    assert!(fixture.tar_mark.exists(), "{text}");
}

#[test]
fn each_machine_architecture_downloads_its_own_archive() {
    for (os, machine, asset) in [
        ("Linux", "x86_64", "reformed-agent-linux-x86_64.tar.gz"),
        ("Linux", "amd64", "reformed-agent-linux-x86_64.tar.gz"),
        ("Linux", "aarch64", "reformed-agent-linux-aarch64.tar.gz"),
        ("Linux", "armv7l", "reformed-agent-linux-armv7-musl.tar.gz"),
        ("Linux", "armv7", "reformed-agent-linux-armv7-musl.tar.gz"),
        ("Linux", "i686", "reformed-agent-linux-i686-musl.tar.gz"),
        ("Linux", "i386", "reformed-agent-linux-i686-musl.tar.gz"),
        (
            "Linux",
            "riscv64",
            "reformed-agent-linux-riscv64-musl.tar.gz",
        ),
        ("Darwin", "arm64", "reformed-agent-macos-aarch64.tar.gz"),
        ("Darwin", "x86_64", "reformed-agent-macos-x86_64.tar.gz"),
    ] {
        let fixture = InstallerFixture::new("arch-map");
        let mut cmd = fixture.command();
        cmd.env("HERMES_FAKE_UNAME_S", os)
            .env("HERMES_FAKE_UNAME_M", machine);
        if machine.starts_with("armv7") {
            cmd.env("HERMES_FAKE_DPKG_ARCH", "armhf");
        }
        let output = cmd.output().expect("run installer");
        let text = output_text(&output);
        assert!(output.status.success(), "{os} {machine}: {text}");
        let urls = fs::read_to_string(fixture.root.join("curl-urls.log")).expect("curl log");
        let archive = urls
            .lines()
            .find(|url| url.ends_with(".tar.gz"))
            .unwrap_or_else(|| panic!("{os} {machine}: no archive download in {urls}"));
        assert!(
            archive.ends_with(&format!("/{asset}")),
            "{os} {machine}: {urls}"
        );
        assert!(
            text.contains(&format!("Verified {asset} against SHA256SUMS.")),
            "{text}"
        );
    }
}

#[test]
fn linux_arm_archive_matches_user_space_on_a_64_bit_kernel() {
    for (bits, deb_arch, abi, asset) in [
        ("32", "", "hf", "armv7-musl"),
        ("", "armhf", "", "armv7-musl"),
        ("64", "arm64", "", "aarch64"),
        ("32", "armel", "", ""),
    ] {
        let fixture = InstallerFixture::new("arm-user-space");
        write_executable(
            &fixture.tools_dir.join("getconf"),
            &format!("#!/bin/sh\n[ \"$1\" = LONG_BIT ] && echo '{bits}'\n"),
        )
        .expect("write fake getconf");
        let output = fixture
            .command()
            .env("HERMES_FAKE_UNAME_S", "Linux")
            .env("HERMES_FAKE_UNAME_M", "aarch64")
            .env("HERMES_FAKE_DPKG_ARCH", deb_arch)
            .env("HERMES_ARM_ABI", abi)
            .output()
            .expect("run installer");
        let text = output_text(&output);
        if asset.is_empty() {
            assert!(!output.status.success(), "{text}");
            assert!(text.contains("hard-float"), "{text}");
            assert!(text.contains("Build from source with Cargo"), "{text}");
            assert!(!text.contains("--from-source"), "{text}");
            assert!(!fixture.root.join("curl-urls.log").exists());
        } else {
            assert!(output.status.success(), "{text}");
            assert!(
                text.contains(&format!(
                    "Verified reformed-agent-linux-{asset}.tar.gz against SHA256SUMS."
                )),
                "{text}"
            );
        }
    }
}

#[test]
fn architectures_without_an_archive_are_refused() {
    for (os, machine) in [("Darwin", "i386"), ("Linux", "mips64"), ("Linux", "armv6l")] {
        let fixture = InstallerFixture::new("arch-unsupported");
        let mut cmd = fixture.command();
        cmd.env("HERMES_FAKE_UNAME_S", os)
            .env("HERMES_FAKE_UNAME_M", machine);
        if machine.starts_with("armv7") {
            cmd.env("HERMES_FAKE_DPKG_ARCH", "armhf");
        }
        let output = cmd.output().expect("run installer");
        let text = output_text(&output);
        assert!(!output.status.success(), "{os} {machine}: {text}");
        assert!(text.contains("Unsupported arch"), "{os} {machine}: {text}");
        assert!(!fixture.root.join("curl-urls.log").exists(), "{text}");
        assert!(!fixture.tar_mark.exists(), "{text}");
    }
}

#[test]
fn soft_float_armv7_is_refused() {
    for (dpkg_arch, abi_override) in [("armel", ""), ("", "sf")] {
        let fixture = InstallerFixture::new("armv7-softfloat");
        let mut cmd = fixture.command();
        cmd.env("HERMES_FAKE_UNAME_S", "Linux")
            .env("HERMES_FAKE_UNAME_M", "armv7l");
        if !dpkg_arch.is_empty() {
            cmd.env("HERMES_FAKE_DPKG_ARCH", dpkg_arch);
        }
        if !abi_override.is_empty() {
            cmd.env("HERMES_ARM_ABI", abi_override);
        }
        let output = cmd.output().expect("run installer");
        let text = output_text(&output);
        assert!(!output.status.success(), "{text}");
        assert!(text.contains("hard-float"), "{text}");
        assert!(!fixture.root.join("curl-urls.log").exists(), "{text}");
        assert!(!fixture.tar_mark.exists(), "{text}");
    }
}

#[cfg(unix)]
#[test]
fn source_fallback_installs_the_staged_binary_with_a_custom_target() {
    let fixture = InstallerFixture::new("source-target");
    write_executable(
        &fixture.tools_dir.join("cargo"),
        r#"#!/bin/sh
set -eu
[ "$#" -eq 9 ] && [ "$1 $2 $3 $4 $5 $6 $7 $8" = 'install --locked --path crates/hermes-cli --bin reformed --no-track --root' ] || exit 2
[ "$CARGO_TARGET_DIR" = 'custom target' ] && [ -n "$CARGO_BUILD_TARGET" ] || exit 3
case "$9" in /*) ;; *) exit 4 ;; esac
mkdir -p "$9/bin"
printf '#!/bin/sh\n# just built\nexit 0\n' > "$9/bin/reformed"
chmod +x "$9/bin/reformed"
"#,
    )
    .unwrap();
    let output = fixture
        .command()
        .arg("--skip-setup")
        .env("CARGO_TARGET_DIR", "custom target")
        .env("CARGO_BUILD_TARGET", "x86_64-unknown-linux-gnu")
        .env("HERMES_FAKE_ARCHIVE", "missing")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", output_text(&output));
    assert_eq!(
        fs::read_to_string(fixture.install_dir.join("reformed")).unwrap(),
        "#!/bin/sh\n# just built\nexit 0\n"
    );
}

#[test]
fn blank_home_settings_use_the_first_nonblank_profile() {
    let fixture = InstallerFixture::new("home-priority");
    let secondary = fixture.root.join("selected");
    let unset = fixture
        .command()
        .env("HERMES_HOME", " \t")
        .env("REFORMED_AGENT_HOME", " \t")
        .output()
        .unwrap();
    assert!(unset.status.success(), "{}", output_text(&unset));
    assert!(!fixture.home_dir.join(".reformed-agent").exists());
    let selected = fixture
        .command()
        .env("HERMES_HOME", " \t")
        .env("REFORMED_AGENT_HOME", &secondary)
        .output()
        .unwrap();
    assert!(selected.status.success(), "{}", output_text(&selected));
    assert!(secondary.join("SOUL.md").is_file());
    assert!(!fixture.home_dir.join(".reformed-agent").exists());
}

#[test]
fn quoted_profile_paths_expand_the_same_way_as_the_cli() {
    let fixture = InstallerFixture::new("home-spellings");
    for (spelling, name) in [
        ("  ~/quoted home  ", "quoted home"),
        ("${PROFILE_PARENT}/braced", "braced"),
        ("$PROFILE_PARENT/unbraced", "unbraced"),
        (
            "~/${UNSET_FIXTURE_NAME}/literal",
            "${UNSET_FIXTURE_NAME}/literal",
        ),
    ] {
        let output = fixture
            .command()
            .env("PROFILE_PARENT", &fixture.home_dir)
            .env_remove("UNSET_FIXTURE_NAME")
            .args(["--hermes-home", spelling])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", output_text(&output));
        assert!(
            fixture.home_dir.join(name).join("SOUL.md").is_file(),
            "{spelling}"
        );
    }
}

#[test]
fn verified_earlier_archives_install_under_the_new_command() {
    let fixture = InstallerFixture::new("earlier-archive");
    let output = fixture
        .command()
        .env("HERMES_FAKE_ARCHIVE", "legacy")
        .output()
        .expect("run installer");
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("against SHA256SUMS."), "{text}");
    assert!(fixture.install_dir.join("reformed").is_file());
    assert!(!fixture.install_dir.join("hermes").exists());
    let installed = fixture.install_dir.join("reformed");
    fs::write(&installed, "existing binary").unwrap();
    let output = fixture
        .command()
        .arg("--setup")
        .env("HERMES_FAKE_ARCHIVE", "legacy")
        .env_remove("HERMES_HOME")
        .env("REFORMED_AGENT_HOME", fixture.root.join("new-release-only"))
        .output()
        .unwrap();
    assert!(!output.status.success(), "{}", output_text(&output));
    assert!(output_text(&output).contains("set HERMES_HOME or --hermes-home"));
    assert_eq!(fs::read_to_string(installed).unwrap(), "existing binary");
}

#[cfg(unix)]
#[test]
fn verified_archive_member_installs_only_the_selected_executable() {
    let fixture = InstallerFixture::new("selected-member");
    let name = "earlier-command";
    let archive = fixture.root.join("release.tar.gz");
    let script = "#!/bin/sh\nexit 0\n";
    fs::write(fixture.root.join(name), script).unwrap();
    for entries in [vec![name], vec![name, name]] {
        assert!(Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&fixture.root)
            .args(&entries)
            .status()
            .unwrap()
            .success());
        let output = fixture
            .command()
            .args(["--archive-member", name, "--skip-setup"])
            .env("HERMES_TEST_ARCHIVE_FILE", &archive)
            .output()
            .unwrap();
        assert_eq!(
            output.status.success(),
            entries.len() == 1,
            "{}",
            output_text(&output)
        );
        assert_eq!(
            fs::read_to_string(fixture.install_dir.join("reformed")).unwrap(),
            script
        );
        assert!(!fixture.install_dir.join(name).exists());
    }
}

#[cfg(unix)]
#[test]
fn published_archive_members_install_automatically_under_the_canonical_name() {
    for name in ["reformed", "reformed-agent", "hermes"] {
        let fixture = InstallerFixture::new(name);
        let archive = fixture.root.join("release.tar.gz");
        let script = format!("#!/bin/sh\n# {name}\nexit 0\n");
        fs::write(fixture.root.join(name), &script).unwrap();
        assert!(Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&fixture.root)
            .arg(name)
            .status()
            .unwrap()
            .success());
        let output = fixture
            .command()
            .arg("--skip-setup")
            .env("HERMES_TEST_ARCHIVE_FILE", &archive)
            .env(
                "HERMES_FAKE_ARCHIVE",
                if name == "hermes" { "legacy" } else { "" },
            )
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", output_text(&output));
        assert_eq!(
            fs::read_to_string(fixture.install_dir.join("reformed")).unwrap(),
            script
        );
        assert!(!fixture.install_dir.join("hermes").exists());
    }
}

#[test]
fn archive_that_does_not_match_sha256sums_is_refused() {
    let fixture = InstallerFixture::new("sums-wrong");

    let output = fixture
        .command()
        .env("HERMES_FAKE_SUMS", "wrong")
        .output()
        .expect("run installer");

    assert_refused(&fixture, &output, "does not match SHA256SUMS");
}

#[test]
fn release_without_sha256sums_is_refused() {
    let fixture = InstallerFixture::new("sums-missing");

    let output = fixture
        .command()
        .env("HERMES_FAKE_SUMS", "missing")
        .output()
        .expect("run installer");

    assert_refused(&fixture, &output, "could not download SHA256SUMS");
}

#[test]
fn checksum_listed_only_under_other_names_is_refused() {
    let fixture = InstallerFixture::new("sums-other-names");

    let output = fixture
        .command()
        .env("HERMES_FAKE_SUMS", "other-names")
        .output()
        .expect("run installer");

    assert_refused(&fixture, &output, "is not listed in SHA256SUMS");
}

/// The value cosign was given for `flag`, from the fake cosign's log.
fn cosign_arg(log: &Path, flag: &str) -> Option<String> {
    let args = fs::read_to_string(log).expect("cosign was called");
    let args: Vec<&str> = args.lines().collect();
    assert_eq!(args.first(), Some(&"verify-blob"), "{args:?}");
    args.iter()
        .position(|arg| *arg == flag)
        .map(|i| args[i + 1].to_string())
}

#[test]
fn cosign_on_path_verifies_sha256sums_against_the_release_workflow() {
    let fixture = InstallerFixture::new("cosign-ok");
    let log = fixture.fake_cosign(0);

    let output = fixture.run(&[]);
    let text = output_text(&output);

    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("Verified the signature on SHA256SUMS."),
        "{text}"
    );
    // Only the requested tag's run of release.yml, so an older signed release
    // cannot stand in for it.
    assert_eq!(
        cosign_arg(&log, "--certificate-identity-regexp").as_deref(),
        Some(
            r"^https://github\.com/yungSNAT/reformed-agent/\.github/workflows/release\.yml@refs/tags/v-test$"
        )
    );
    assert_eq!(
        cosign_arg(&log, "--certificate-oidc-issuer").as_deref(),
        Some("https://token.actions.githubusercontent.com")
    );
}

#[test]
fn latest_is_pinned_to_its_tag_for_downloads_and_the_signature() {
    let fixture = InstallerFixture::new("latest-tag");
    let log = fixture.fake_cosign(0);

    let output = fixture.run(&["--version", "latest"]);
    let text = output_text(&output);

    assert!(output.status.success(), "{text}");
    assert_eq!(
        cosign_arg(&log, "--certificate-identity-regexp").as_deref(),
        Some(
            r"^https://github\.com/yungSNAT/reformed-agent/\.github/workflows/release\.yml@refs/tags/v9\.9\.9$"
        )
    );
    let urls = fs::read_to_string(fixture.root.join("curl-urls.log")).expect("curl log");
    let downloads: Vec<&str> = urls
        .lines()
        .filter(|url| !url.ends_with("/releases/latest"))
        .collect();
    assert!(!downloads.is_empty(), "{urls}");
    assert!(
        downloads
            .iter()
            .all(|url| url.contains("/releases/download/v9.9.9/")),
        "{urls}"
    );
}

#[test]
fn unresolved_latest_is_refused_when_cosign_must_check_it() {
    let fixture = InstallerFixture::new("latest-unresolved");
    fixture.fake_cosign(0);

    let output = fixture
        .command()
        .arg("--version")
        .arg("latest")
        .env("HERMES_FAKE_LATEST_TAG", "")
        .output()
        .expect("run installer");

    assert_refused(
        &fixture,
        &output,
        "could not resolve the latest release tag",
    );
}

#[test]
fn signature_that_cosign_rejects_is_refused() {
    let fixture = InstallerFixture::new("cosign-bad");
    fixture.fake_cosign(1);

    let output = fixture.run(&[]);

    assert_refused(&fixture, &output, "is not signed by");
}

/// Releases of cosign before 3.1.3 (2.6.5 on the 2 line) accept a legacy bundle holding a
/// bare public key and ignore the pinned identity (GHSA-fx35-mq7g-6g98).
#[test]
fn cosign_without_the_signature_fix_is_refused_before_it_verifies() {
    for (label, version_body) in [
        ("3-1-2", "echo 'GitVersion:    v3.1.2'"),
        ("3-0-0", "echo 'GitVersion:    v3.0.0'"),
        ("2-6-4", "echo 'GitVersion:    v2.6.4'"),
        ("1-13", "echo 'GitVersion:    v1.13.6'"),
        ("rc", "echo 'GitVersion:    v3.1.3-rc.1'"),
        ("devel", "echo 'GitVersion:    devel'"),
        ("silent", "exit 0"),
    ] {
        let fixture = InstallerFixture::new(&format!("cosign-old-{label}"));
        let log = fixture.fake_cosign_reporting(0, version_body);

        let output = fixture.run(&[]);

        assert_refused(&fixture, &output, "Update cosign and retry");
        assert!(!log.exists(), "{label}: cosign verified");
    }
}

#[test]
fn cosign_with_the_signature_fix_verifies() {
    for (label, version_body) in [
        ("3-1-3", "echo 'GitVersion:    v3.1.3'"),
        ("3-1-10", "echo 'GitVersion:    v3.1.10'"),
        ("4-0-0", "echo 'GitVersion:    v4.0.0'"),
        ("2-6-5", "echo 'GitVersion:    2.6.5'"),
        ("2-10-0", "echo 'GitVersion:    v2.10.0'"),
    ] {
        let fixture = InstallerFixture::new(&format!("cosign-new-{label}"));
        let log = fixture.fake_cosign_reporting(0, version_body);

        let output = fixture.run(&[]);

        let text = output_text(&output);
        assert!(output.status.success(), "{label}: {text}");
        assert!(log.exists(), "{label}: cosign did not verify");
    }
}

#[test]
fn required_signature_without_cosign_is_refused() {
    let fixture = InstallerFixture::new("cosign-required");

    // Only the fake tools and the system folders, so no cosign is on PATH.
    let output = fixture
        .command()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", fixture.tools_dir.display()),
        )
        .env("HERMES_REQUIRE_SIGNATURE", "true")
        .output()
        .expect("run installer");

    assert_refused(&fixture, &output, "cosign is not on PATH");
}

#[test]
fn required_signature_refuses_the_source_build_fallback() {
    let fixture = InstallerFixture::new("cosign-required-no-archive");
    fixture.fake_cosign(0);
    let cargo_mark = fixture.fake_cargo();

    let output = fixture
        .command()
        .env("HERMES_FAKE_ARCHIVE", "missing")
        .env("HERMES_REQUIRE_SIGNATURE", "true")
        .output()
        .expect("run installer");

    assert_refused(&fixture, &output, "no signed release archive");
    assert!(!cargo_mark.exists(), "{}", output_text(&output));
}

#[test]
fn required_signature_refuses_a_verified_archive_without_a_binary() {
    let fixture = InstallerFixture::new("cosign-required-empty-archive");
    fixture.fake_cosign(0);
    let cargo_mark = fixture.fake_cargo();

    let output = fixture
        .command()
        .env("HERMES_FAKE_TAR_EMPTY", "1")
        .env("HERMES_REQUIRE_SIGNATURE", "true")
        .output()
        .expect("run installer");
    let text = output_text(&output);

    // The archive passed its checks and was extracted, but held no binary.
    assert!(
        text.contains("Verified the signature on SHA256SUMS."),
        "{text}"
    );
    assert!(fixture.tar_mark.exists(), "{text}");
    assert!(!output.status.success(), "{text}");
    assert!(text.contains("Refusing to install:"), "{text}");
    assert!(text.contains("no signed release archive"), "{text}");
    assert!(!text.contains("building from source"), "{text}");
    assert!(!cargo_mark.exists(), "{text}");
    assert!(!fixture.install_dir.join("reformed").exists(), "{text}");
}

#[test]
fn unselected_home_waits_for_a_choice_before_bootstrap() {
    let fixture = InstallerFixture::new("default-home");

    let output = fixture
        .command()
        .env_remove("HERMES_HOME")
        .env_remove("REFORMED_AGENT_HOME")
        .output()
        .expect("run installer");
    let text = output_text(&output);

    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("Set HERMES_HOME to your existing profile"),
        "{text}"
    );
    assert!(!fixture.home_dir.join(".reformed-agent").exists(), "{text}");
    assert!(!fixture.home_dir.join(".hermes").exists(), "{text}");
    assert!(!fixture.invocation_log.exists(), "{text}");

    let profile = fixture.home_dir.join(".reformed-agent");
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join("config.yaml"), "{}").unwrap();
    let output = fixture
        .command()
        .env_remove("HERMES_HOME")
        .env_remove("REFORMED_AGENT_HOME")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(!profile.join("SOUL.md").exists());
    let output = fixture
        .command()
        .arg("--hermes-home")
        .arg(&profile)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(profile.join("SOUL.md").is_file());
}

#[test]
fn an_earlier_home_is_kept_and_named_whilst_the_new_one_holds_no_profile() {
    let fixture = InstallerFixture::new("earlier-home");
    let run = || {
        let output = fixture
            .command()
            .env_remove("HERMES_HOME")
            .env_remove("REFORMED_AGENT_HOME")
            .env_remove("HERMES_AGENT_ULTRA_HOME")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", output_text(&output));
        output_text(&output)
    };
    let earlier = fixture.home_dir.join(".hermes-agent-ultra");
    fs::create_dir(&earlier).unwrap();
    let text = run();
    assert!(
        text.contains(&format!(
            "set HERMES_HOME={} to keep using it",
            earlier.display()
        )),
        "{text}"
    );
    fs::write(earlier.join("config.yaml"), "{}").unwrap();
    let text = run();
    assert!(!text.contains("Set HERMES_HOME to your existing"), "{text}");
    assert!(!earlier.join("SOUL.md").exists(), "{text}");
    assert!(!fixture.home_dir.join(".reformed-agent").exists(), "{text}");
}

#[cfg(unix)]
#[test]
fn implicit_profile_link_leaves_an_upstream_profile_untouched() {
    let fixture = InstallerFixture::new("linked-profile");
    let upstream = fixture.home_dir.join(".hermes");
    fs::create_dir(&upstream).unwrap();
    fs::write(upstream.join("config.yaml"), "{}").unwrap();
    std::os::unix::fs::symlink(&upstream, fixture.home_dir.join(".reformed-agent")).unwrap();
    let output = fixture
        .command()
        .env_remove("HERMES_HOME")
        .env_remove("REFORMED_AGENT_HOME")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(!upstream.join("SOUL.md").exists());
    assert!(!fixture.invocation_log.exists());
}

#[test]
fn powershell_installer_enforces_security_and_coexistence_contracts() {
    let text = fs::read_to_string(repo_root().join("scripts/install.ps1"))
        .expect("read scripts/install.ps1");

    for required in [
        "yungSNAT/reformed-agent",
        "reformed-agent-windows-x86_64.zip",
        "SHA256SUMS",
        "[string]$Version",
        "[string]$InstallDir",
        "SecurityProtocolType]::Tls12",
        "Test-TrustedUri",
        "AllowAutoRedirect = $false",
        "Resolve-LocalPath",
        "GetUnresolvedProviderPathFromPSPath",
        "Invoke-NativeCaptured",
        "$ErrorActionPreference = 'Continue'",
        "-LiteralPath",
        "Confirm-InteractiveStep",
        "^[-/]noni",
        "& `\"$BinPath`\" setup",
        "HERMES_REQUIRE_SIGNATURE",
        "cosign",
        "release\\.yml@refs/tags/",
        ".reformed-agent",
        "reformed.exe",
        "Legacy hermes.exe alias not installed by default",
    ] {
        assert!(
            text.contains(required),
            "scripts/install.ps1 missing required contract marker: {required}"
        );
    }

    assert!(
        !text.contains("*.old"),
        "scripts/install.ps1 must not sweep unrelated *.old recovery backups before replacement succeeds"
    );

    let hash_pos = text
        .find("if ($actualHash -cne $expectedHash)")
        .expect("hash check before extraction");
    let extract_pos = text
        .find("[IO.Compression.ZipFile]::OpenRead")
        .expect("zip extraction");
    assert!(
        hash_pos < extract_pos,
        "scripts/install.ps1 must verify SHA256SUMS before opening the zip archive"
    );
}

#[test]
fn powershell_installer_maps_windows_architectures() {
    let text = fs::read_to_string(repo_root().join("scripts/install.ps1"))
        .expect("read scripts/install.ps1");
    for required in [
        "'ARM64' { @('reformed-agent-windows-aarch64.zip') }",
        "'x86' { @('reformed-agent-windows-i686.zip') }",
        "if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }",
        "-AssetNames $assetNames",
    ] {
        assert!(
            text.contains(required),
            "scripts/install.ps1 missing Windows arch marker: {required}"
        );
    }
}
