//! A green gate and a project percentage alone do not prove Rust import.
use super::{command, sha, Result};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::{env, fs::File, path::Path};

const KEY: &str = "yungSNAT_reformed-agent";

fn changed(diff: &str) -> Result<HashMap<&str, Vec<std::ops::Range<u32>>>> {
    let mut changes = HashMap::<_, Vec<_>>::new();
    let mut path = "";
    for line in diff.lines() {
        if let Some(name) = line.strip_prefix("+++ b/") {
            path = name;
        } else if line.starts_with("@@ ") {
            let added = line
                .split_whitespace()
                .nth(2)
                .and_then(|s| s.strip_prefix('+'))
                .ok_or("invalid diff")?;
            let (start, count) = added.split_once(',').unwrap_or((added, "1"));
            let start = start.parse::<u32>()?;
            let end = start
                .checked_add(count.parse()?)
                .ok_or("invalid change range")?;
            changes.entry(path).or_default().push(start..end);
        }
    }
    Ok(changes)
}

pub(super) fn expected(report: impl BufRead, diff: Option<&str>) -> Result<HashSet<String>> {
    let changes = changed(diff.unwrap_or_default())?;
    let mut paths = HashSet::new();
    let mut path = String::new();
    for line in report.lines() {
        let line = line?;
        if let Some(file) = line.strip_prefix("SF:") {
            path = file.to_owned();
        } else if let Some(data) = line.strip_prefix("DA:") {
            let (line, count) = data.split_once(',').ok_or("invalid line record")?;
            let line = line.parse::<u32>()?;
            let applies = match diff {
                Some(_) => changes
                    .get(path.as_str())
                    .is_some_and(|ranges| ranges.iter().any(|r| r.contains(&line))),
                None => count != "0",
            };
            if applies && !paths.contains(&path) {
                paths.insert(path.clone());
            }
        }
    }
    if diff.is_none() || paths.iter().any(|p| p.starts_with("crates/")) {
        paths.retain(|p| p.starts_with("crates/"));
    }
    Ok(paths)
}

fn fetch(endpoint: &str, filter: &str) -> Result<String> {
    let output = Path::new(&env::var("RUNNER_TEMP")?).join("measures.json");
    let file = output.to_str().ok_or("invalid report path")?;
    command(
        "curl",
        &[
            "-fsS",
            "--retry",
            "3",
            "--max-time",
            "30",
            "-o",
            file,
            &format!("https://sonarcloud.io/api/{endpoint}"),
        ],
    )?;
    command("jq", &["-r", filter, file])
}

pub(super) fn confirm(
    revision: &str,
    pr: &str,
    paths: &HashSet<String>,
    get: impl Fn(&str, &str) -> Result<String>,
) -> Result<String> {
    let (actual, selector, prefix) = if pr.is_empty() {
        (
            get(
                &format!("project_analyses/search?project={KEY}&ps=1"),
                ".analyses[0].revision",
            )?,
            "branch=main".to_owned(),
            "",
        )
    } else {
        let id = pr.parse::<u64>()?;
        (
            get(
                &format!("project_pull_requests/list?project={KEY}"),
                &format!(r#".pullRequests[] | select(.key=="{id}") | .commit.sha"#),
            )?,
            format!("pullRequest={id}"),
            "new_",
        )
    };
    if actual.trim() != revision {
        return Err("SonarCloud revision does not match the measured commit".into());
    }
    let query =
        format!("component={KEY}&{selector}&metricKeys={prefix}lines_to_cover,{prefix}coverage");
    let totals = get(
        &format!("measures/component?{query}"),
        &format!(
            r#".component.measures | map({{key:.metric,value:(.value // .periods[0].value)}})
           | from_entries | [.{prefix}lines_to_cover, .{prefix}coverage] | @tsv"#
        ),
    )?;
    let (lines, percentage) = totals
        .trim_end_matches('\n')
        .split_once('\t')
        .ok_or("missing metrics")?;
    let lines = lines.parse::<u64>()?;
    if lines == 0 && paths.is_empty() && !pr.is_empty() {
        return Ok("No new coverable lines".to_owned());
    }
    let coverage = percentage.parse::<f64>().unwrap_or_default();
    if lines == 0 || !(coverage > 0.0 && coverage <= 100.0) {
        return Err("missing or empty coverage for measured Rust files".into());
    }
    if !paths.is_empty() {
        confirm_file(&query, prefix, paths, get)?;
    }
    Ok(format!("Coverage: {percentage}% at {revision}"))
}

fn confirm_file(
    query: &str,
    prefix: &str,
    paths: &HashSet<String>,
    get: impl Fn(&str, &str) -> Result<String>,
) -> Result<()> {
    let filter = format!(
        r#".paging.total, (.components[] | select(.language == "rust" and
        any(.measures[]; .metric == "{prefix}coverage" and ((.value // .periods[0].value) | tonumber) > 0)) | .path)"#
    );
    for page in 1_u64.. {
        let files = get(
            &format!("measures/component_tree?{query}&qualifiers=FIL&ps=500&p={page}"),
            &filter,
        )?;
        let mut entries = files.lines();
        let total = entries
            .next()
            .ok_or("missing file measures")?
            .parse::<u64>()?;
        if entries.any(|path| paths.contains(path)) {
            return Ok(());
        }
        if page * 500 >= total {
            break;
        }
    }
    Err("no covered Rust file matched the LCOV report".into())
}

pub(super) fn check() -> Result<()> {
    let pr = env::var("PR")?;
    let revision = env::var("SHA")?;
    let diff = if pr.is_empty() {
        None
    } else {
        let base = env::var("COMPARISON")?;
        if !sha(&base) {
            return Err("invalid comparison revision".into());
        }
        Some(command(
            "git",
            &[
                "-C",
                "source",
                "diff",
                "--no-ext-diff",
                "--no-renames",
                "-U0",
                &format!("{base}...HEAD"),
                "--",
                "crates/*.rs",
                ".github/sonar/*.rs",
            ],
        )?)
    };
    let input = File::open(Path::new(&env::var("RUNNER_TEMP")?).join("rust.lcov"))?;
    let paths = expected(BufReader::new(input), diff.as_deref())?;
    if paths.is_empty() && pr.is_empty() {
        return Err("missing main coverage".into());
    }
    println!("Measured {} relevant Rust files at {revision}", paths.len());
    match env::var("MODE")?.as_str() {
        "live" => println!("{}", confirm(&revision, &pr, &paths, fetch)?),
        "verify" => (),
        _ => return Err("invalid mode".into()),
    }
    Ok(())
}
