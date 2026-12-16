use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::tools::doc_extract::{
    cached, read_capped, Budget, Cache, Key, MAX_DOCUMENT_BYTES, MAX_TEXT_BYTES,
};

#[test]
fn a_spent_text_budget_stays_spent() {
    let mut budget = Budget::default();
    assert!(budget.take(MAX_TEXT_BYTES - 1));
    assert_eq!(budget.charge(1), Ok(()));
    assert!(!budget.take(1));
    // Nothing more fits, not even an empty copy.
    assert!(!budget.take(0));
    assert_eq!(
        budget.charge(0).unwrap_err(),
        "Document text passes the limit of 67108864 bytes"
    );
}

/// A document that grows after its size was checked is still read only to
/// the limit.
#[test]
fn reads_stop_at_the_document_limit() {
    let growing = std::io::repeat(7).take(MAX_DOCUMENT_BYTES + 10);
    let data = read_capped(growing).unwrap();
    assert_eq!(data.len() as u64, MAX_DOCUMENT_BYTES);
}

fn key(size: u64) -> Key {
    Key {
        file: Some(PathBuf::from("book.pdf")),
        shown: "book.pdf".into(),
        sha256: [size as u8; 32],
    }
}

#[test]
fn the_last_extraction_is_reused_until_the_file_changes() {
    let cache: Cache = Mutex::new(None);
    assert_eq!(
        cached(&cache, key(1), || Ok("first".into())),
        Ok("first".into())
    );
    let again = cached(&cache, key(1), || panic!("extracted the same file twice"));
    assert_eq!(again, Ok("first".into()));
    // A changed size, or a failed extraction, is never served from the cache.
    assert_eq!(
        cached(&cache, key(2), || Ok("second".into())),
        Ok("second".into())
    );
    assert_eq!(
        cached(&cache, key(3), || Err("broken".into())),
        Err("broken".into())
    );
    assert_eq!(
        cached(&cache, key(2), || Ok("unused".into())),
        Ok("second".into())
    );
}
