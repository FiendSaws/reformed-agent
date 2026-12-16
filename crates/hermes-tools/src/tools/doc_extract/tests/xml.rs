use super::{texts, zip_of};
use crate::tools::doc_extract::ooxml::docx;
use crate::tools::doc_extract::xml::{attr, walk_xml, Xml};

// ── Safety 3: XML ───────────────────────────────────────────────────────

#[test]
fn entity_declarations_are_refused_and_never_expanded() {
    for xml in [
        r#"<!DOCTYPE d [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><d>&xxe;</d>"#,
        r#"<!DOCTYPE d [<!ENTITY a "ha"><!ENTITY b "&a;&a;&a;&a;">]><d>&b;</d>"#,
        r#"<?xml version="1.0"?><!DOCTYPE d [<!ENTITY x "boom">]><d>&x;</d>"#,
    ] {
        assert_eq!(
            texts(xml).unwrap_err(),
            "Refused XML (entity declarations) in part.xml",
            "{xml}"
        );
    }
    let hostile = zip_of(&[(
        "word/document.xml",
        r#"<!DOCTYPE w:document [<!ENTITY x "boom">]><w:document><w:p><w:t>&x;</w:t></w:p></w:document>"#,
    )]);
    assert_eq!(
        docx(&hostile).unwrap_err(),
        "Refused XML (entity declarations) in word/document.xml"
    );
}

#[test]
fn references_resolve_only_to_built_ins_and_characters() {
    let xml = r#"<!DOCTYPE d SYSTEM "http://example.invalid/d.dtd"><d>a&undefined;b&amp;&lt;&gt;&quot;&apos;&#x41;&#66;&#0;&nbsp;<![CDATA[<raw>]]></d>"#;
    let seen = texts(xml).unwrap().concat();
    assert_eq!(seen, "ab&<>\"'AB\u{a0}<raw>");
}

#[test]
fn malformed_xml_is_an_error_not_a_panic() {
    for xml in ["<a><b></a>", "<a><b>", "<a></b>", "\u{fffd}<<<&&&"] {
        let err = texts(xml).unwrap_err();
        assert!(err.starts_with("Malformed XML in part.xml"), "{xml}: {err}");
    }
    assert!(walk_xml(b"\xff\xfe<<<", "p", |_| {}).is_err());
    assert_eq!(texts("").unwrap(), Vec::<String>::new());
}

#[test]
fn deep_nesting_needs_no_stack() {
    let depth = 200_000;
    let xml = format!("{}x{}", "<a>".repeat(depth), "</a>".repeat(depth));
    assert_eq!(texts(&xml).unwrap(), vec!["x".to_owned()]);
}

#[test]
fn attributes_match_by_local_name_and_namespace_presence() {
    let mut found = Vec::new();
    let xml = r#"<s id="1" r:id="rId2" name="a&amp;b" bad="x&unknown;y"/>"#;
    walk_xml(xml.as_bytes(), "p", |node| {
        if let Xml::Open("s", tag) = node {
            found.push(attr(tag, "id", false));
            found.push(attr(tag, "id", true));
            found.push(attr(tag, "name", false));
            found.push(attr(tag, "bad", false));
            found.push(attr(tag, "missing", false));
        }
    })
    .unwrap();
    let expected = [
        Some("1"),
        Some("rId2"),
        Some("a&b"),
        Some("x&unknown;y"),
        None,
    ];
    let expected: Vec<Option<String>> = expected.iter().map(|v| v.map(str::to_owned)).collect();
    assert_eq!(found, expected);
}
