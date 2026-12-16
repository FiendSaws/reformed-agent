use std::time::Duration;

use super::{zip_of, zip_with};
use crate::tools::doc_extract::archive::{
    part_path, Package, MAX_ARCHIVE_MEMBERS, MAX_UNCOMPRESSED_BYTES,
};
use crate::tools::doc_extract::pdf::{PDF_STREAM_LIMIT, PDF_TIME_LIMIT};
use crate::tools::doc_extract::{document_kind, Kind, MAX_DOCUMENT_BYTES, MAX_TEXT_BYTES};

// ── Kinds and paths ─────────────────────────────────────────────────────

#[test]
fn document_kinds_follow_the_extension_in_any_case() {
    let cases = [
        ("a.ipynb", Some(Kind::Notebook)),
        ("a.docx", Some(Kind::Docx)),
        ("a.DOCM", Some(Kind::Docx)),
        ("a.xlsx", Some(Kind::Xlsx)),
        ("a.xlsm", Some(Kind::Xlsx)),
        ("a.pptx", Some(Kind::Pptx)),
        ("a.pptm", Some(Kind::Pptx)),
        ("a.ppsx", Some(Kind::Pptx)),
        ("a.ppsm", Some(Kind::Pptx)),
        ("a.odt", Some(Kind::OdfText)),
        ("a.odp", Some(Kind::OdfText)),
        ("a.ods", Some(Kind::Ods)),
        ("a.epub", Some(Kind::Epub)),
        ("/x/Report.PDF", Some(Kind::Pdf)),
        ("a.zip", None),
        ("a.bin", None),
        ("a.docx.bak", None),
        ("Makefile", None),
    ];
    for (path, kind) in cases {
        assert_eq!(document_kind(path), kind, "{path}");
    }
}

#[test]
fn part_paths_resolve_relative_absolute_and_prefixed_targets() {
    assert_eq!(
        part_path("xl", "worksheets/sheet1.xml"),
        "xl/worksheets/sheet1.xml"
    );
    assert_eq!(
        part_path("xl", "/xl/worksheets/s.xml"),
        "xl/worksheets/s.xml"
    );
    assert_eq!(
        part_path("xl", "xl/worksheets/s.xml"),
        "xl/worksheets/s.xml"
    );
    assert_eq!(part_path("ppt", "../media/x.xml"), "media/x.xml");
    assert_eq!(part_path("", "a/./b.xml"), "a/b.xml");
    assert_eq!(part_path("x", "../../a"), "a");
}

#[test]
fn limits_have_their_documented_values() {
    assert_eq!(MAX_DOCUMENT_BYTES, 52_428_800);
    assert_eq!(MAX_UNCOMPRESSED_BYTES, 209_715_200);
    assert_eq!(MAX_ARCHIVE_MEMBERS, 10_000);
    assert_eq!(PDF_TIME_LIMIT, Duration::from_secs(30));
    assert_eq!(PDF_STREAM_LIMIT, 33_554_432);
    assert_eq!(MAX_TEXT_BYTES, 67_108_864);
}

// ── Safety 1: archive expansion and member count ────────────────────────

#[test]
fn an_archive_with_too_many_members_is_refused() {
    let names: Vec<String> = (0..=MAX_ARCHIVE_MEMBERS).map(|n| format!("m{n}")).collect();
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let members: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b""[..])).collect();
    let at_limit = zip_with(&members[..MAX_ARCHIVE_MEMBERS], stored);
    assert!(Package::open(&at_limit, "DOCX").is_ok());
    let over = zip_with(&members, stored);
    let err = Package::open(&over, "DOCX").err().unwrap();
    assert_eq!(
        err,
        "DOCX archive lists 10001 members, more than the limit of 10000"
    );
}

#[test]
fn reads_stop_at_the_shared_decompression_budget() {
    let zeros = vec![0u8; 4096];
    let data = zip_with(
        &[("big", &zeros), ("one", b"x")],
        zip::write::SimpleFileOptions::default(),
    );
    // The deflated member is far smaller than what it expands to.
    assert!(data.len() < 1024, "{}", data.len());

    let mut package = Package::open(&data, "DOCX").unwrap();
    assert_eq!(package.left, MAX_UNCOMPRESSED_BYTES);
    package.left = 4095;
    let err = package.read("big").unwrap_err();
    assert!(err.contains("expands past the limit"), "{err}");
    assert!(err.ends_with("at big"), "{err}");

    // Exactly the budget passes; anything after it is refused.
    let mut package = Package::open(&data, "DOCX").unwrap();
    package.left = 4096;
    assert_eq!(package.read("big").unwrap().unwrap().len(), 4096);
    assert_eq!(package.left, 0);
    assert!(package.read("one").is_err());
}

#[test]
fn a_bomb_inside_a_document_fails_the_read() {
    let zeros = vec![0u8; 64 * 1024];
    let data = zip_with(
        &[("word/document.xml", &zeros)],
        zip::write::SimpleFileOptions::default(),
    );
    let mut package = Package::open(&data, "DOCX").unwrap();
    package.left = 1024;
    assert!(package.member("word/document.xml").is_err());
}

#[test]
fn missing_and_corrupt_members_are_told_apart() {
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut data = zip_with(&[("part.xml", b"MARKER-CONTENT")], stored);
    let mut package = Package::open(&data, "DOCX").unwrap();
    assert_eq!(package.read("absent.xml").unwrap(), None);
    assert_eq!(
        package.member("absent.xml").unwrap_err(),
        "Missing absent.xml"
    );
    assert!(package.relationships("absent.rels").unwrap().is_empty());

    let at = data
        .windows(6)
        .position(|w| w == b"MARKER")
        .expect("stored bytes");
    data[at] = b'N';
    let mut package = Package::open(&data, "DOCX").unwrap();
    let err = package.read("part.xml").unwrap_err();
    assert!(err.starts_with("Cannot read part.xml:"), "{err}");
}

#[test]
fn relationships_keep_what_a_malformed_part_gave() {
    let rels = r#"<Relationships><Relationship Id="rId1" Target="a.xml"/><Relationship Id="rId2"/><Relationship Target="lost.xml"/><broken></Relationships>"#;
    let data = zip_of(&[("r.rels", rels)]);
    let mut package = Package::open(&data, "DOCX").unwrap();
    let map = package.relationships("r.rels").unwrap();
    assert_eq!(map.get("rId1").map(String::as_str), Some("a.xml"));
    assert_eq!(map.get("rId2").map(String::as_str), Some(""));
    assert_eq!(map.len(), 2);
}
