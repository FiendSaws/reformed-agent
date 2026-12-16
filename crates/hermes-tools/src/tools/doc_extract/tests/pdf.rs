use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::pdf_with;
use crate::tools::doc_extract::pdf::{
    page_ranges, pdf, pdf_pages, pdf_text, run_bounded, run_bounded_after_ready, MAX_PAGE_RANGES,
    PDF_EMPTY_PAGE_CHARS, PDF_PARSE,
};

// ── Safety 4: PDF ───────────────────────────────────────────────────────

#[test]
fn bounded_jobs_report_panics_and_overruns() {
    assert_eq!(run_bounded(Duration::from_secs(5), |_| 7), Ok(7));
    let crashed = run_bounded(Duration::from_secs(5), |_| -> u8 {
        panic!("hostile input")
    });
    assert_eq!(crashed.unwrap_err(), "parser crashed on this file");
    let slow = run_bounded(Duration::from_millis(50), |_| {
        std::thread::sleep(Duration::from_secs(2));
    });
    assert_eq!(slow.unwrap_err(), "parsing did not finish within 0 seconds");
}

#[test]
fn a_pdf_with_text_is_extracted() {
    let pdf_bytes = pdf_with("BT /F1 24 Tf 72 700 Td (Hello from a PDF) Tj ET");
    let text = pdf(pdf_bytes, "doc.pdf").unwrap();
    assert!(text.contains("Hello"), "{text:?}");
    assert!(text.ends_with('\n'));
}

#[test]
fn a_pdf_without_a_text_layer_explains_how_to_read_it() {
    let err = pdf(pdf_with("0 0 m 100 100 l S"), "it's.pdf").unwrap_err();
    assert!(
        err.starts_with("PDF has no extractable text layer;"),
        "{err}"
    );
    assert!(
        err.contains(r"pdftoppm -jpeg -r 150 -f <first> -l <last> 'it'\''s.pdf' $TMPDIR/page"),
        "{err}"
    );
    assert!(
        err.contains("vision_analyze") && err.contains("skills_list"),
        "{err}"
    );
}

#[test]
fn a_broken_pdf_is_an_error() {
    for bytes in [&b"%PDF-1.4\nnot really a pdf"[..], b"", b"\x00\x01\x02"] {
        let err = pdf(bytes.to_vec(), "x.pdf").unwrap_err();
        assert!(err.starts_with("PDF "), "{err}");
    }
}

#[test]
fn many_empty_pdf_pages_get_a_coverage_warning() {
    let page = |text: bool| {
        if text {
            "a page with plenty of text on it".to_owned()
        } else {
            "  short ".to_owned()
        }
    };
    let pages = |empty: &[usize], total: usize| -> Vec<String> {
        (1..=total).map(|n| page(!empty.contains(&n))).collect()
    };
    let warned = |pages: &[String]| {
        pdf_text(pages, "p.pdf")
            .unwrap()
            .starts_with("[EXTRACTION COVERAGE WARNING")
    };

    assert!(!warned(&pages(&[2], 2)));
    assert!(warned(&pages(&[2, 3], 10)));
    assert!(!warned(&pages(&[2, 3], 11)));
    let ten: Vec<usize> = (1..=10).collect();
    assert!(warned(&pages(&ten, 100)));
    assert!(!warned(&pages(&ten[..9], 100)));
    // A page of exactly the threshold counts as text.
    assert!(!warned(&vec!["x".repeat(PDF_EMPTY_PAGE_CHARS); 10]));

    let text = pdf_text(&pages(&[2, 3], 10), "p.pdf").unwrap();
    assert!(
        text.starts_with(
            "[EXTRACTION COVERAGE WARNING: 2 of 10 pages in this PDF yielded no text (pages 2-3)."
        ),
        "{text}"
    );
    assert!(text.ends_with("a page with plenty of text on it\n"));
    let plain = [
        "first page with enough text".to_owned(),
        "second page with enough text\n\n".to_owned(),
    ];
    assert_eq!(
        pdf_text(&plain, "p.pdf").unwrap(),
        "first page with enough text\nsecond page with enough text\n"
    );
}

#[test]
fn page_ranges_collapse_runs_and_stop_at_the_limit() {
    assert_eq!(page_ranges(&[1, 2, 3, 5, 7, 8]), "1-3, 5, 7-8");
    let odd = |count: usize| -> Vec<usize> { (0..count).map(|n| n * 2 + 1).collect() };
    let twenty = page_ranges(&odd(MAX_PAGE_RANGES));
    assert!(twenty.ends_with(", 39"), "{twenty}");
    let more = page_ranges(&odd(MAX_PAGE_RANGES + 1));
    assert!(more.ends_with(", 39 and 1 more ranges"), "{more}");
}

#[test]
fn a_job_past_its_limit_is_told_to_stop() {
    let (stopped, saw_stop) = std::sync::mpsc::channel();
    let slow = run_bounded(Duration::from_millis(50), move |cancel: &AtomicBool| {
        while !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        stopped.send(()).unwrap();
    });
    assert!(slow.is_err());
    saw_stop
        .recv_timeout(Duration::from_secs(10))
        .expect("the job never saw its cancellation");
    // A job within its limit is not cancelled.
    let flag = run_bounded(Duration::from_secs(5), |cancel| {
        cancel.load(Ordering::Relaxed)
    });
    assert_eq!(flag, Ok(false));
}

#[test]
fn a_cancelled_parse_stops_before_loading() {
    let err = pdf_pages(b"not a pdf", &AtomicBool::new(true)).unwrap_err();
    assert_eq!(err, "parse cancelled after the time limit");
    let pages = pdf_pages(
        &pdf_with("BT /F1 24 Tf (Hi) Tj ET"),
        &AtomicBool::new(false),
    );
    assert_eq!(pages.unwrap().len(), 1);
}

#[test]
fn one_pdf_is_parsed_at_a_time() {
    let data = pdf_with("BT /F1 24 Tf 72 700 Td (Queued) Tj ET");
    let parse = |limit, data: Vec<u8>| run_bounded(limit, move |c| pdf_pages(&data, c));
    let busy = PDF_PARSE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let waited = parse(Duration::from_millis(200), data.clone());
    assert!(waited.is_err(), "a second parse ran beside the first");
    drop(busy);
    let pages = parse(Duration::from_secs(20), data).unwrap().unwrap();
    assert!(pages[0].contains("Queued"), "{pages:?}");
}

#[test]
fn adversarial_malformed_pdfs_fail_promptly_within_bounds() {
    let nested = format!(
        "%PDF-1.4\n1 0 obj\n{}{}\nendobj\n%%EOF\n",
        "[".repeat(4096),
        "]".repeat(4096)
    );
    // Structurally valid PDF with exact xref/startxref whose /Pages tree is cyclic.
    let mut cyclic = b"%PDF-1.4\n".to_vec();
    let o1 = cyclic.len();
    cyclic.extend(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let o2 = cyclic.len();
    cyclic.extend(b"2 0 obj\n<< /Type /Pages /Kids [2 0 R] /Count 1 >>\nendobj\n");
    let xref = cyclic.len();
    cyclic.extend(
        format!(
            "xref\n0 3\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n\
             trailer\n<< /Size 3 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    // Verify lopdf actually loads the cyclic fixture via its xref table and
    // traverses /Pages without looping or failing early at parse time (bounded).
    let cyclic_check = cyclic.clone();
    let page_count = run_bounded(Duration::from_secs(5), move |_| {
        let loaded = lopdf::Document::load_mem_with_options(
            &cyclic_check,
            lopdf::LoadOptions::with_max_decompressed_size(
                crate::tools::doc_extract::pdf::PDF_STREAM_LIMIT,
            ),
        )
        .expect("cyclic fixture must be structurally valid for lopdf");
        loaded.get_pages().len()
    })
    .expect("bounded direct lopdf cyclic traversal must not time out");
    assert_eq!(page_count, 0, "cyclic /Pages must terminate with 0 pages");

    for (name, bytes) in [("nested", nested.into_bytes()), ("cyclic", cyclic)] {
        let start = std::time::Instant::now();
        let err = pdf(bytes, name).unwrap_err();
        let elapsed = start.elapsed();
        if name == "cyclic" {
            assert!(
                err.starts_with("PDF has no extractable text layer;"),
                "cyclic fixture must complete traversal (not timeout/load-fail): {err}"
            );
        } else {
            assert!(err.starts_with("PDF "), "{name}: {err}");
        }
        assert!(
            elapsed < Duration::from_secs(5),
            "{name} took too long: {elapsed:?}"
        );
        // Worker thread must have released PDF_PARSE cleanly so a follow-up parse succeeds.
        let followup = pdf(
            pdf_with("BT /F1 24 Tf 72 700 Td (AfterMalformed) Tj ET"),
            "after.pdf",
        )
        .expect("follow-up PDF parse must succeed after malformed input");
        assert!(followup.contains("AfterMalformed"), "{followup:?}");
    }
}

#[test]
fn a_readiness_timeout_cancels_the_worker_before_panicking() {
    use std::sync::mpsc::channel;

    let (_ready_tx, ready_rx) = channel();
    let (release, wait) = channel();
    let (report, observed) = channel();
    let panic = std::panic::catch_unwind(move || {
        run_bounded_after_ready(ready_rx, Duration::ZERO, Duration::ZERO, move |cancel| {
            // Read the flag only after the caller has caught the readiness panic.
            wait.recv().unwrap();
            report.send(cancel.load(Ordering::Relaxed)).unwrap();
        })
    })
    .unwrap_err();
    release.send(()).unwrap();
    assert_eq!(observed.recv_timeout(Duration::from_secs(5)), Ok(true));
    assert!(panic
        .downcast_ref::<String>()
        .is_some_and(|s| s.starts_with("worker did not signal readiness before timeout")));
}

#[test]
fn repeated_timeouts_release_pdf_parse_and_workers_exit() {
    for round in 0..3 {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (outcome, handle) = run_bounded_after_ready(
            ready_rx,
            Duration::from_secs(5),
            Duration::from_millis(30),
            move |cancel| {
                let _lock = PDF_PARSE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                assert!(
                    !cancel.load(Ordering::Relaxed),
                    "worker must not be cancelled before signalling readiness"
                );
                let _ = ready_tx.send(());
                while !cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            },
        );
        assert!(
            outcome
                .unwrap_err()
                .contains("parsing did not finish within"),
            "round {round} should time out"
        );
        let exit_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !handle.is_finished() && std::time::Instant::now() < exit_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            handle.is_finished(),
            "round {round} timed-out worker thread did not exit within 5s"
        );
        handle
            .join()
            .expect("timed-out worker thread must exit cleanly");
        let recovered = pdf(
            pdf_with("BT /F1 24 Tf 72 700 Td (Recovered) Tj ET"),
            "recovered.pdf",
        )
        .expect("PDF parse must recover after timed-out worker exits");
        assert!(recovered.contains("Recovered"), "{recovered:?}");
    }
}
