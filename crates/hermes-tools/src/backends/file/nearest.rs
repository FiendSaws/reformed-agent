//! Closest-span hint for a patch whose search text was not found.
//!
//! Scores every window of the file with as many lines as the search text,
//! plus or minus one, by character-bigram Dice similarity on
//! whitespace-collapsed lines. Windows slide incrementally, so the cost is
//! linear in the file size for each of the 3 window heights.

use std::collections::HashMap;
use std::path::Path;

/// Minimum similarity for a window to be shown.
const MIN_SIMILARITY: f64 = 0.5;
/// Bound the optional scan while a file edit is waiting on this result.
const MAX_INPUT_BYTES: usize = 131_072;

type Counts = HashMap<(char, char), u64>;

fn line_bigrams(line: &str) -> Vec<(char, char)> {
    let mut bigrams = Vec::new();
    let mut prev: Option<char> = None;
    let mut push = |ch: char| {
        if let Some(p) = prev {
            bigrams.push((p, ch));
        }
        prev = Some(ch);
    };
    for (idx, word) in line.split_whitespace().enumerate() {
        if idx > 0 {
            push(' ');
        }
        word.chars().for_each(&mut push);
    }
    if let Some(p) = prev {
        bigrams.push((p, '\n'));
    }
    bigrams
}

/// Compare candidate `(start, height, score)` against current best:
/// higher score wins, then height closer to `needle_lines`, then earliest start.
fn is_better(
    candidate: (usize, usize, f64),
    best: Option<(usize, usize, f64)>,
    needle_lines: usize,
) -> bool {
    let Some((bs, bh, bscore)) = best else {
        return true;
    };
    let (cs, ch, cscore) = candidate;
    match cscore.total_cmp(&bscore) {
        std::cmp::Ordering::Equal => {
            (ch.abs_diff(needle_lines), cs) < (bh.abs_diff(needle_lines), bs)
        }
        ord => ord.is_gt(),
    }
}

fn slide_height(
    grams: &[Vec<(char, char)>],
    wanted: &Counts,
    wanted_total: u64,
    height: usize,
    needle_lines: usize,
    best: &mut Option<(usize, usize, f64)>,
) {
    let (mut window, mut shared, mut total) = (Counts::new(), 0u64, 0u64);
    for (end, added) in grams.iter().enumerate() {
        for gram in added {
            let have = window.entry(*gram).or_default();
            if *have < wanted.get(gram).copied().unwrap_or(0) {
                shared += 1;
            }
            *have += 1;
            total += 1;
        }
        if end >= height {
            for gram in &grams[end - height] {
                let have = window.get_mut(gram).expect("gram counted on entry");
                *have -= 1;
                if *have < wanted.get(gram).copied().unwrap_or(0) {
                    shared -= 1;
                }
                total -= 1;
            }
        }
        if end + 1 >= height {
            let candidate = (
                end + 1 - height,
                height,
                2.0 * shared as f64 / (total + wanted_total) as f64,
            );
            if is_better(candidate, *best, needle_lines) {
                *best = Some(candidate);
            }
        }
    }
}

/// Highest-scoring window as (start line index, line count, similarity).
/// Ties prefer the height closest to the search line count, then earliest start.
fn best_window(lines: &[&str], needle: &str) -> Option<(usize, usize, f64)> {
    let mut wanted = Counts::new();
    let mut wanted_total = 0u64;
    let needle_lines = needle.lines().count().max(1);
    for gram in needle.lines().flat_map(line_bigrams) {
        *wanted.entry(gram).or_default() += 1;
        wanted_total += 1;
    }
    if wanted_total == 0 {
        return None;
    }
    let grams: Vec<Vec<(char, char)>> = lines.iter().map(|l| line_bigrams(l)).collect();
    let mut best: Option<(usize, usize, f64)> = None;
    let min_height = needle_lines.saturating_sub(1).max(1);
    let max_height = (needle_lines + 1).min(lines.len());
    for height in min_height..=max_height {
        slide_height(
            &grams,
            &wanted,
            wanted_total,
            height,
            needle_lines,
            &mut best,
        );
    }
    best.filter(|(_, _, score)| *score >= MIN_SIMILARITY)
}

/// Location and character overlap of the closest candidate. Read the text
/// separately through the normal file-read tool.
fn closest_span_hint(content: &str, needle: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let Some((start, height, score)) = best_window(&lines, needle) else {
        return String::new();
    };
    format!(
        "\n\nClosest match (lines {}-{}, {:.0}% per-line text overlap). Use read_file to inspect those lines before retrying.",
        start + 1,
        start + height,
        score * 100.0,
    )
}

/// Edit permission does not grant read permission. Only add the hint when
/// the same path passes the read tool's checks.
pub(super) async fn readable_span_hint(path: &Path, content: &str, needle: &str) -> String {
    if content.len().saturating_add(needle.len()) > MAX_INPUT_BYTES {
        return String::new();
    }
    let Some(path) = path.to_str() else {
        return String::new();
    };
    let (path, content, needle) = (path.to_owned(), content.to_owned(), needle.to_owned());
    tokio::task::spawn_blocking(move || {
        let guard = crate::credential_guard::CredentialGuard::new();
        let safety = hermes_config::file_safety::ReadSafetyGuard::new();
        let readable = crate::tools::file::check_read_path_access_with(
            &path,
            true,
            cfg!(windows),
            &guard,
            &safety,
        );
        if !readable.is_ok_and(|resolved| Path::new(&resolved) == Path::new(&path)) {
            return String::new();
        }
        closest_span_hint(&content, &needle)
    })
    .await
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "fn main() {\n    let total = compute(1, 2);\n    println!(\"{total}\");\n}\n\nfn compute(a: i32, b: i32) -> i32 {\n    a + b\n}\n";

    #[test]
    fn one_changed_word_points_at_the_right_lines() {
        let hint = closest_span_hint(FILE, "fn compute(a: i64, b: i32) -> i32 {\n    a + b\n}");
        assert!(hint.contains("Closest match (lines 6-8,"), "{hint}");
        assert!(hint.contains("Use read_file"), "{hint}");
    }

    #[test]
    fn whitespace_difference_points_at_the_right_line() {
        let hint = closest_span_hint(FILE, "let  total =  compute(1,2);");
        assert!(hint.contains("Closest match (lines 2-2,"), "{hint}");
    }

    #[test]
    fn unrelated_search_returns_no_span() {
        assert_eq!(
            closest_span_hint(FILE, "SELECT * FROM users WHERE id = 7;"),
            ""
        );
        assert_eq!(closest_span_hint("", "anything"), "");
        assert_eq!(closest_span_hint(FILE, "  \n"), "");
    }

    #[test]
    fn crlf_and_lf_produce_the_same_hint() {
        let needle = "let total = compute(2, 2);";
        let hint = closest_span_hint(FILE, needle);
        assert!(!hint.is_empty());
        assert_eq!(closest_span_hint(&FILE.replace('\n', "\r\n"), needle), hint);
    }

    #[tokio::test]
    async fn hints_require_read_permission_and_fit_the_scan_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let blocked = tmp.path().join(".envrc");
        let ordinary = tmp.path().join("main.rs");
        let needle = "let total = compute(2, 2);";
        assert_eq!(readable_span_hint(&blocked, FILE, needle).await, "");
        let mut content = FILE.to_owned();
        content.push_str(&"x".repeat(MAX_INPUT_BYTES - content.len() - needle.len()));
        std::fs::write(&ordinary, &content).unwrap();
        let hint = readable_span_hint(&ordinary, &content, needle).await;
        assert!(hint.contains("Closest match (lines 2-2,"), "{hint}");
        content.push('x');
        std::fs::write(&ordinary, &content).unwrap();
        assert_eq!(readable_span_hint(&ordinary, &content, needle).await, "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_utf8_path_gets_no_hint() {
        use std::os::unix::ffi::OsStrExt;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp
            .path()
            .join(std::ffi::OsStr::from_bytes(b"main-\xff.rs"));
        std::fs::write(&path, FILE).unwrap();
        assert_eq!(
            readable_span_hint(&path, FILE, "let total = compute(2, 2);").await,
            ""
        );
    }

    #[test]
    fn equally_close_windows_pick_the_first() {
        let content = "alpha\nlet value = 1;\nbeta\nlet value = 1;\n";
        let hint = closest_span_hint(content, "let value = 2;");
        assert!(hint.contains("Closest match (lines 2-2,"), "{hint}");
    }

    #[tokio::test]
    async fn patch_not_found_error_names_the_closest_span_without_echoing_it() {
        use crate::tools::file::PatchBackend;
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("main.rs");
        std::fs::write(&path, FILE).expect("write file");
        let backend = super::super::LocalPatchBackend::new();
        let path = path.to_str().unwrap();
        for replace_all in [false, true] {
            let err = backend
                .patch_file(
                    path,
                    "let sum = add(1, 2);\n    println!(\"{sum}\");",
                    "x",
                    replace_all,
                )
                .await
                .expect_err("no match");
            let message = err.to_string();
            assert!(message.contains("Closest match (lines 2-3,"), "{message}");
            assert!(message.contains("Use read_file"), "{message}");
            assert!(!message.contains("compute(1, 2)"), "{message}");
            assert!(!message.contains("{total}"), "{message}");
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), FILE);
    }

    #[test]
    fn helpers_and_boundary_conditions_are_exact() {
        // line_bigrams inserts spaces only between words (idx > 0).
        assert_eq!(
            line_bigrams("ab cd ef"),
            vec![
                ('a', 'b'),
                ('b', ' '),
                (' ', 'c'),
                ('c', 'd'),
                ('d', ' '),
                (' ', 'e'),
                ('e', 'f'),
                ('f', '\n'),
            ]
        );

        // is_better tie-breaking: identical candidate is not better; earlier start / closer height wins.
        assert!(!is_better((1, 2, 0.8), Some((1, 2, 0.8)), 2));
        assert!(is_better((0, 2, 0.8), Some((1, 2, 0.8)), 2));
        assert!(!is_better((2, 2, 0.8), Some((1, 2, 0.8)), 2));
        assert!(is_better((5, 2, 0.8), Some((0, 3, 0.8)), 2));

        // best_window rejects either empty lines or empty needle.
        assert_eq!(best_window(&[], "hello world"), None);
        assert_eq!(best_window(&["hello world"], ""), None);

        // best_window tries both needle_lines - 1 and needle_lines + 1.
        let shorter = best_window(
            &["fn alpha_one()", "fn beta_two()"],
            "fn alpha_one()\nfn beta_two()\nfn gamma_three()",
        )
        .expect("shorter window matches");
        assert_eq!((shorter.0, shorter.1), (0, 2));

        let taller = best_window(
            &["fn alpha_one()", "x", "fn beta_two()"],
            "fn alpha_one()\nfn beta_two()",
        )
        .expect("taller window matches");
        assert_eq!((taller.0, taller.1), (0, 3));
    }
}
