//! Office Open XML text documents and presentations: DOCX and PPTX.

use super::archive::{part_path, Package};
use super::joined;
use super::xml::{attr, push_text, walk_xml, Xml};

/// The paragraphs of an Office Open XML part: the text of its `t` elements,
/// with tabs and breaks, leaving out paragraph properties and ruby guides.
fn ooxml_paragraphs(xml: &[u8], part: &str) -> Result<Vec<String>, String> {
    let (mut open, mut done) = (Vec::<String>::new(), Vec::new());
    let (mut in_text, mut skip) = (0usize, 0usize);
    walk_xml(xml, part, |node| match node {
        Xml::Open("p", _) => open.push(String::new()),
        Xml::Close("p") => done.extend(open.pop()),
        Xml::Open("t", _) => in_text += 1,
        Xml::Close("t") => in_text -= 1,
        Xml::Open("pPr" | "rt", _) => skip += 1,
        Xml::Close("pPr" | "rt") => skip -= 1,
        Xml::Open("tab", _) if skip == 0 => push_text(&mut open, "\t"),
        Xml::Open("br" | "cr", _) if skip == 0 => push_text(&mut open, "\n"),
        Xml::Text(text) if in_text > 0 && skip == 0 => push_text(&mut open, text),
        _ => {}
    })?;
    Ok(done)
}

pub(super) fn docx(data: &[u8]) -> Result<String, String> {
    let mut package = Package::open(data, "DOCX")?;
    let part = "word/document.xml";
    let paragraphs = ooxml_paragraphs(&package.member(part)?, part)?;
    let lines = paragraphs
        .iter()
        .flat_map(|p| p.split('\n'))
        .map(str::to_owned)
        .collect();
    joined(
        lines,
        "DOCX contains no extractable text",
        &mut package.text,
    )
}

pub(super) fn pptx(data: &[u8]) -> Result<String, String> {
    let mut package = Package::open(data, "PPTX")?;
    let rels = package.relationships("ppt/_rels/presentation.xml.rels")?;
    let mut slides = Vec::new();
    let part = "ppt/presentation.xml";
    walk_xml(&package.member(part)?, part, |node| {
        if let Xml::Open("sldId", tag) = node {
            slides.extend(attr(tag, "id", true));
        }
    })?;
    let mut out = Vec::new();
    for (number, id) in slides.iter().enumerate() {
        let Some(part) = rels.get(id).map(|target| part_path("ppt", target)) else {
            continue;
        };
        let Some(xml) = package.read(&part)? else {
            continue;
        };
        out.push(format!("# ── Slide {} ──", number + 1));
        let paragraphs = ooxml_paragraphs(&xml, &part)?;
        out.extend(paragraphs.into_iter().filter(|p| !p.trim().is_empty()));
        out.push(String::new());
    }
    joined(out, "PPTX contains no extractable text", &mut package.text)
}
