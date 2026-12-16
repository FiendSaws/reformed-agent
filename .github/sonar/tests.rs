use super::*;
use std::collections::HashSet;

const SHA: &str = "0123456789012345678901234567890123456789";
const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const CI: &str = ".github/workflows/ci-ready.yml";
const PR: &str = ".github/workflows/sonar-pr.yml";

fn select(run: &str, prs: &str, tip: &str, rehearsal: bool) -> Result<Option<String>> {
    target::select("42", rehearsal, |args| {
        let path = args[0];
        if path.ends_with("/actions/runs/42") {
            Ok(run.into())
        } else if path.ends_with("/pulls") {
            Ok(prs.into())
        } else if path.ends_with("/branches/main") || path.contains("/compare/") {
            Ok(tip.into())
        } else {
            Err("unexpected request".into())
        }
    })
}

#[test]
fn main_requires_a_current_successful_run() {
    let run =
        format!("42\tyungSNAT/reformed-agent\t1\tsuccess\tpush\t{CI}\t{SHA}\t1\tdev\tmain\t\n");
    assert_eq!(
        select(&run, "", SHA, false).unwrap(),
        Some(format!("sha={SHA}"))
    );
    assert!(select(&run, "", BASE, false).unwrap().is_none());
    assert!(select(&run, "", "", false).is_err());
    for (from, to) in [
        ("42", "41"),
        ("success", "failure"),
        ("main", "other"),
        (CI, PR),
        ("yungSNAT/", "other/"),
        (SHA, "invalid"),
        ("push", "pull_request_target"),
    ] {
        assert!(select(&run.replace(from, to), "", SHA, false).is_err());
    }
}

#[test]
fn forks_require_an_exact_unambiguous_head_even_without_run_pr_metadata() {
    let run = format!(
        "42\tyungSNAT/reformed-agent\t1\tsuccess\tpull_request\t{PR}\t{SHA}\t2\tdev\ttopic\t"
    );
    let pull = format!("9\topen\ttrue\t2\ttopic\t{SHA}\t1\tmain\t{BASE}");
    let result = select(&run, &pull, "", false).unwrap().unwrap();
    assert_eq!(
        result,
        format!("number=9\nbranch=topic\nbase=main\ncomparison={BASE}\nsha={SHA}")
    );
    assert!(select(&run, &pull.replace("true", "false"), "", false)
        .unwrap()
        .is_some());
    for (from, to) in [
        ("open", "closed"),
        ("topic", "older"),
        (SHA, BASE),
        ("\t2\t", "\t3\t"),
        ("\t1\t", "\t3\t"),
    ] {
        assert!(select(&run, &pull.replace(from, to), "", false)
            .unwrap()
            .is_none());
    }
    assert!(select(&run, &format!("{pull}\n{pull}"), "", false).is_err());
    assert!(select(&run, &pull.replace("main", "bad name"), "", false).is_err());
    let closed = pull.replace("open", "closed");
    assert!(select(&run.replace(PR, CI), &closed, "true", true)
        .unwrap()
        .is_some());
    assert!(select(&run.replace(PR, CI), &closed, "false", true)
        .unwrap()
        .is_none());
}

#[test]
fn a_changed_base_routes_coverage_to_the_head() {
    let run = format!(
        "42\tyungSNAT/reformed-agent\t1\tsuccess\tpull_request\t{CI}\t{SHA}\t1\tdev\ttopic\t{BASE}"
    );
    let pull = format!("9\topen\tfalse\t1\ttopic\t{SHA}\t1\tmain\t{BASE}");
    assert!(select(&run, &pull, "true", false).unwrap().is_some());
    assert!(select(&run, &pull, "false", false).unwrap().is_none());
    assert!(select(&run.replace(CI, PR), &pull, "false", false)
        .unwrap()
        .is_some());
    assert!(select(&run.replace(CI, PR), &pull, "true", false)
        .unwrap()
        .is_none());
    assert!(select(&run, &pull, "", false).is_err());
    assert!(select(&run.replace(BASE, ""), &pull, "true", false).is_err());
}

#[test]
fn diff_intersects_executed_and_missed_rust_lines() {
    let report = b"SF:crates/a.rs\nDA:2,0\nSF:crates/b.rs\nDA:1,5\nSF:crates/c.rs\nDA:4,1\n";
    let diff = "+++ b/crates/a.rs\n@@ -4 +1,2 @@\n+++ b/crates/b.rs\n@@ -1 +2,0 @@\n+++ b/crates/c.rs\n@@ -2 +4 @@";
    let paths = measure::expected(&report[..], Some(diff)).unwrap();
    assert_eq!(
        paths,
        HashSet::from(["crates/a.rs".into(), "crates/c.rs".into()])
    );
    let main = measure::expected(&report[..], None).unwrap();
    assert_eq!(
        main,
        HashSet::from(["crates/b.rs".into(), "crates/c.rs".into()])
    );
}

#[test]
fn reject_stale_missing_or_unrelated_service_results() {
    let cases = |pr: &str, revision: &str, totals: &str, files: &str, expected: bool| {
        let mut paths = HashSet::new();
        if expected {
            paths.insert("crates/a.rs".into());
        }
        measure::confirm(SHA, pr, &paths, |endpoint, _| {
            if endpoint.starts_with("measures/component_tree") {
                Ok(files.into())
            } else if endpoint.starts_with("measures/component?") {
                Ok(totals.into())
            } else {
                Ok(revision.into())
            }
        })
    };
    for pr in ["", "9"] {
        assert!(cases(pr, SHA, "1\t100", "1\ncrates/a.rs", true).is_ok());
        for (revision, totals, files) in [
            (BASE, "1\t100", "1\ncrates/a.rs"),
            (SHA, "0\t", "0"),
            (SHA, "1\t100", "1\nother.js"),
            (SHA, "1\t0", "0"),
            (SHA, "1\t", "0"),
            (SHA, "", "0"),
        ] {
            assert!(cases(pr, revision, totals, files, true).is_err());
        }
    }
    assert!(cases("9", SHA, "0\t", "true", false).is_ok());
    assert!(cases("", SHA, "0\t", "true", false).is_err());
}

#[test]
fn a_matching_reader_file_cannot_substitute_for_the_application() {
    let both = b"SF:crates/a.rs\nDA:1,1\nSF:.github/sonar/main.rs\nDA:1,1\n";
    let diff = "+++ b/crates/a.rs\n@@ -1 +1 @@\n+++ b/.github/sonar/main.rs\n@@ -1 +1 @@";
    for changes in [None, Some(diff)] {
        let paths = measure::expected(&both[..], changes).unwrap();
        assert_eq!(paths, HashSet::from(["crates/a.rs".into()]));
    }
    let reader = "+++ b/.github/sonar/main.rs\n@@ -1 +1 @@";
    let paths = measure::expected(&both[..], Some(reader)).unwrap();
    assert_eq!(paths, HashSet::from([".github/sonar/main.rs".into()]));
}
