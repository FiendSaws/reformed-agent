//! Accept the line records from one Linux cargo-llvm-cov report.
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Component, Path};

fn source<'a>(name: &'a str, root: &Path) -> Result<&'a str, &'static str> {
    let path = name
        .strip_prefix("/home/runner/work/reformed-agent/reformed-agent/")
        .unwrap_or(name);
    let file = Path::new(path);
    if !(path.starts_with("crates/") || path.starts_with(".github/sonar/"))
        || !path.ends_with(".rs")
        || path.contains(['\\', '\r', '\0'])
        || file
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("unexpected source path in Rust coverage");
    }
    let full = root.join(file);
    if !full.is_file() || full.canonicalize().as_deref().ok() != Some(full.as_path()) {
        return Err("coverage does not match the checked-out Rust sources");
    }
    Ok(path)
}

fn prepare(
    input: impl BufRead,
    mut output: impl Write,
    root: &Path,
    required: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut in_file = false;
    let mut last = 0;
    let mut hits = false;
    let mut applies = false;
    for line in input.lines() {
        let line = line?;
        if let Some(name) = line.strip_prefix("SF:") {
            if in_file {
                return Err("missing end_of_record".into());
            }
            let file = source(name, root)?;
            applies = file.starts_with(required);
            writeln!(output, "SF:{file}")?;
            in_file = true;
            last = 0;
        } else if let Some(data) = line.strip_prefix("DA:") {
            let (line, count) = data.split_once(',').ok_or("malformed DA record")?;
            let line: u32 = line.parse()?;
            let count: u64 = count.parse()?;
            if !in_file || line <= last {
                return Err("invalid Rust coverage line".into());
            }
            writeln!(output, "DA:{line},{count}")?;
            last = line;
            hits |= applies && count > 0;
        } else if line == "end_of_record" {
            if !in_file {
                return Err("unexpected end_of_record".into());
            }
            writeln!(output, "end_of_record")?;
            in_file = false;
        }
    }
    if in_file || !hits {
        return Err("incomplete Rust coverage or no executed lines".into());
    }
    output.flush()?;
    Ok(())
}

pub(super) fn read() -> Result<(), Box<dyn std::error::Error>> {
    let root = fs::canonicalize(env::args_os().nth(2).ok_or("missing checkout")?)?;
    let report = File::open(env::args_os().nth(3).ok_or("missing LCOV file")?)?;
    if !report.metadata()?.is_file() || report.metadata()?.len() > 128 * 1024 * 1024 {
        return Err("unexpected coverage file".into());
    }
    prepare(
        BufReader::new(report),
        BufWriter::new(io::stdout().lock()),
        &root,
        match env::args().nth(4).as_deref() {
            Some("reader") => ".github/sonar/",
            Some("workspace") | None => "crates/",
            _ => return Err("unknown report scope".into()),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = ".github/sonar/report.rs";

    fn check(text: &str) -> Result<String, Box<dyn std::error::Error>> {
        let mut out = Vec::new();
        prepare(
            text.as_bytes(),
            &mut out,
            &fs::canonicalize(".")?,
            ".github/sonar/",
        )?;
        Ok(String::from_utf8(out)?)
    }

    #[test]
    fn maps_runner_paths_and_keeps_missed_lines() {
        let relative = format!("SF:{FILE}\nDA:1,2\nDA:2,0\nend_of_record\n");
        let absolute =
            relative.replace("SF:", "SF:/home/runner/work/reformed-agent/reformed-agent/");
        assert_eq!(check(&absolute).unwrap(), relative);
        assert_eq!(check(&relative).unwrap(), relative);
    }

    #[test]
    fn reader_hits_cannot_hide_an_empty_workspace() {
        let root = fs::canonicalize(".").unwrap();
        let reader = format!("SF:{FILE}\nDA:1,2\nend_of_record\n");
        let workspace = "SF:crates/hermes-core/src/lib.rs\nDA:1,0\nend_of_record\n";
        for report in [reader.clone(), format!("{workspace}{reader}")] {
            assert!(prepare(report.as_bytes(), io::sink(), &root, "crates/").is_err());
        }
        let covered = workspace.replace("DA:1,0", "DA:1,1");
        prepare(covered.as_bytes(), io::sink(), &root, "crates/").unwrap();
    }

    #[test]
    fn refuses_empty_truncated_and_malformed_reports() {
        for data in [
            "",
            "DA:1,0\n",
            "DA:1\n",
            "DA:0,1\n",
            "DA:2,1\nDA:1,1\n",
            "DA:1,-1\n",
        ] {
            assert!(check(&format!("SF:{FILE}\n{data}end_of_record\n")).is_err());
        }
        assert!(check("").is_err());
        assert!(check(&format!("SF:{FILE}\nDA:1,2\n")).is_err());
        assert!(check(&format!("SF:{FILE}\nSF:{FILE}\nDA:1,1\nend_of_record")).is_err());
        assert!(check("DA:1,2\nend_of_record").is_err());
        assert!(check("end_of_record").is_err());
    }

    #[test]
    fn rejects_unmapped_and_escaping_sources() {
        for bad in [
            "crates/missing.rs",
            "/tmp/unrelated.rs",
            "crates/../../outside.rs",
            "crates/Cargo.toml",
        ] {
            assert!(check(&format!("SF:{bad}\nDA:1,1\nend_of_record")).is_err());
        }
    }
}
