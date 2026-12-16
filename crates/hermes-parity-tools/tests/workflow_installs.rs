use std::{fs, path::Path};

#[test]
fn recurring_ci_uses_prebuilt_tools() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let install = regex::Regex::new(r#"\bcargo\s+(?:["']?[+-][^;&|\n]*?\s+)?install\b"#).unwrap();
    assert!(install.is_match(r#"cargo "+$NIGHTLY" install cargo-fuzz"#));
    let verified_archive = regex::Regex::new(concat!(
        r"(?m)^curl --proto '=https' --proto-redir '=https' [^\n]* -o cargo-fuzz\.tar\.gz\s+",
        r"https://github\.com/rust-fuzz/cargo-fuzz/releases/download/\S+\n",
        r"echo '[0-9a-f]{64}  cargo-fuzz\.tar\.gz' \| sha256sum --check --strict\n",
        r"tar -xzf cargo-fuzz\.tar\.gz ",
    ))
    .unwrap();
    // Only build the pinned cross revision on a cache miss.
    let cached_cross = regex::Regex::new(concat!(
        r"^if ! command -v cross >/dev/null 2>&1; then\s+",
        r"cargo install cross --locked --git https://github\.com/cross-rs/cross ",
        r"--rev [0-9a-f]{40}\s+fi$",
    ))
    .unwrap();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_str().unwrap();
        // Release packaging builds its own tools without trusting CI caches.
        if file == "release.yml" || !(file.ends_with(".yml") || file.ends_with(".yaml")) {
            continue;
        }
        let workflow: serde_yaml::Value = serde_yaml::from_str(&fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|err| panic!("{file}: {err}"));
        for (job, spec) in workflow["jobs"].as_mapping().unwrap() {
            let Some(steps) = spec["steps"].as_sequence() else {
                continue;
            };
            let mut verified = false;
            for step in steps {
                let uses = step["uses"].as_str().unwrap_or_default();
                if uses.starts_with("taiki-e/install-action@") {
                    assert_eq!(
                        step["with"]["fallback"], "none",
                        "{file}: {job:?} must disable installer fallback"
                    );
                }
                let run = step["run"].as_str().unwrap_or_default().replace("\\\n", "");
                for command in run.lines().filter(|line| line.contains(" fuzz run ")) {
                    assert!(
                        verified,
                        "{file}: verify the HTTPS archive before extraction"
                    );
                    assert!(
                        command.contains("--target x86_64-unknown-linux-gnu "),
                        "{file}: do not inherit the prebuilt tool's musl target"
                    );
                }
                verified |= verified_archive.is_match(&run);
                assert!(
                    !install.is_match(&run)
                        || (file == "ci-ready.yml"
                            && job == "cross-build"
                            && cached_cross.is_match(run.trim())),
                    "{file}: {job:?} should use a prebuilt tool"
                );
            }
        }
    }
}
