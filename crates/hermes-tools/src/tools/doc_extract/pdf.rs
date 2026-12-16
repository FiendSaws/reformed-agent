//! PDF text, parsed on a bounded thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::Budget;

pub(super) const PDF_TIME_LIMIT: Duration = Duration::from_secs(30);
/// Most bytes one PDF stream may decompress to, both while loading (object
/// and cross-reference streams) and for each page's content: an eighth of
/// lopdf's 256 MiB default. A page whose content passes it reads as empty.
pub(super) const PDF_STREAM_LIMIT: usize = 32 << 20;

/// Held by the one PDF parse allowed at a time. A parse past its time limit
/// keeps its thread until its next cancellation check, so a retry must not
/// start a second parse beside it: a later request waits for the lock within
/// its own time limit, and if that runs out it is cancelled before it starts.
pub(super) static PDF_PARSE: Mutex<()> = Mutex::new(());
/// A PDF page with fewer extracted characters than this counts as empty.
pub(super) const PDF_EMPTY_PAGE_CHARS: usize = 20;
pub(super) const MAX_PAGE_RANGES: usize = 20;

/// Runs `job` on its own thread and waits at most `limit` for it. A panic in
/// `job` becomes an error. A thread cannot be stopped, so a job past the limit
/// has the flag it is given set, and should stop at its next check of it.
pub(super) fn run_bounded<T: Send + 'static>(
    limit: Duration,
    job: impl FnOnce(&AtomicBool) -> T + Send + 'static,
) -> Result<T, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let run = std::panic::AssertUnwindSafe(|| job(&flag));
        let _ = send.send(std::panic::catch_unwind(run));
    });
    let outcome = receive.recv_timeout(limit);
    cancel.store(outcome.is_err(), Ordering::Relaxed);
    outcome
        .map_err(|_| format!("parsing did not finish within {} seconds", limit.as_secs()))?
        .map_err(|_| "parser crashed on this file".to_owned())
}

#[cfg(test)]
pub(super) fn run_bounded_after_ready<T: Send + 'static>(
    ready_rx: std::sync::mpsc::Receiver<()>,
    ready_wait: Duration,
    limit: Duration,
    job: impl FnOnce(&AtomicBool) -> T + Send + 'static,
) -> (Result<T, String>, std::thread::JoinHandle<()>) {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let (send, receive) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let run = std::panic::AssertUnwindSafe(|| job(&flag));
        let _ = send.send(std::panic::catch_unwind(run));
    });
    if let Err(err) = ready_rx.recv_timeout(ready_wait) {
        cancel.store(true, Ordering::Relaxed);
        panic!("worker did not signal readiness before timeout: {err}");
    }
    let outcome = receive.recv_timeout(limit);
    cancel.store(outcome.is_err(), Ordering::Relaxed);
    let result = outcome
        .map_err(|_| format!("parsing did not finish within {} seconds", limit.as_secs()))
        .and_then(|res| res.map_err(|_| "parser crashed on this file".to_owned()));
    (result, handle)
}

/// An error once `cancel` is set.
fn live(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("parse cancelled after the time limit".into());
    }
    Ok(())
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn render_hint(shown: &str) -> String {
    format!(
        "To read them, render just those pages with `pdftoppm -jpeg -r 150 -f <first> -l <last> {} $TMPDIR/page` and inspect each image with vision_analyze, or check whether an OCR skill is available (skills_list).",
        shell_quote(shown)
    )
}

/// Page numbers as ranges, such as `3, 5-7`, at most `MAX_PAGE_RANGES` shown.
pub(super) fn page_ranges(pages: &[usize]) -> String {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for &page in pages {
        match ranges.last_mut() {
            Some((_, end)) if *end + 1 == page => *end = page,
            _ => ranges.push((page, page)),
        }
    }
    let shown: Vec<String> = ranges
        .iter()
        .take(MAX_PAGE_RANGES)
        .map(|&(first, last)| {
            if first == last {
                first.to_string()
            } else {
                format!("{first}-{last}")
            }
        })
        .collect();
    let shown = shown.join(", ");
    match ranges.len().checked_sub(MAX_PAGE_RANGES) {
        Some(more) if more > 0 => format!("{shown} and {more} more ranges"),
        _ => shown,
    }
}

/// The text of a PDF from its pages' text. A PDF with no text at all is an
/// error that says how to read its pages as images; one with many empty pages
/// gets a warning first, since paging may never reach a footer.
pub(super) fn pdf_text(pages: &[String], shown: &str) -> Result<String, String> {
    if pages.iter().all(|page| page.trim().is_empty()) {
        return Err(format!(
            "PDF has no extractable text layer; its pages are likely scanned images, or their text could not be decoded. {}",
            render_hint(shown)
        ));
    }
    let empty: Vec<usize> = (1..=pages.len())
        .filter(|&n| pages[n - 1].trim().chars().count() < PDF_EMPTY_PAGE_CHARS)
        .collect();
    let (gaps, total) = (empty.len(), pages.len());
    let note = if gaps >= 2 && (gaps * 5 >= total || gaps >= 10) {
        format!(
            "[EXTRACTION COVERAGE WARNING: {gaps} of {total} pages in this PDF yielded no text (pages {}). They are likely scanned images or blank, so their content is missing below. {}]\n",
            page_ranges(&empty),
            render_hint(shown)
        )
    } else {
        String::new()
    };
    Ok(format!(
        "{note}{}\n",
        pages.join("\n").trim_end_matches('\n')
    ))
}

/// The text of each page, holding [`PDF_PARSE`]. Every stream decompresses to
/// at most `PDF_STREAM_LIMIT`, so a compressed bomb fails instead of
/// exhausting memory, and the pages' text is charged to a text budget. A page
/// whose text cannot be decoded, or passes that bound, reads as empty.
/// `cancel` is checked before loading and before each page. lopdf decodes
/// object and cross-reference streams while loading, which cannot be
/// cancelled: a parse still loading at its time limit runs until loading ends.
pub(super) fn pdf_pages(data: &[u8], cancel: &AtomicBool) -> Result<Vec<String>, String> {
    let _only = PDF_PARSE.lock().unwrap_or_else(PoisonError::into_inner);
    live(cancel)?;
    let options = lopdf::LoadOptions::with_max_decompressed_size(PDF_STREAM_LIMIT);
    let document =
        lopdf::Document::load_mem_with_options(data, options).map_err(|e| e.to_string())?;
    let (mut pages, mut budget) = (Vec::new(), Budget::default());
    for page in document.get_pages().into_keys() {
        live(cancel)?;
        let chunks = document.extract_text_chunks_with_limit(&[page], PDF_STREAM_LIMIT);
        let text: String = chunks.into_iter().filter_map(Result::ok).collect();
        budget.charge(text.len())?;
        pages.push(text);
    }
    Ok(pages)
}

pub(super) fn pdf(data: Vec<u8>, shown: &str) -> Result<String, String> {
    let pages = run_bounded(PDF_TIME_LIMIT, move |cancel| pdf_pages(&data, cancel))
        .map_err(|e| format!("PDF {e}"))?
        .map_err(|e| format!("PDF extraction failed: {e}"))?;
    pdf_text(&pages, shown)
}
