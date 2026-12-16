//! EPUB books.

use std::collections::HashMap;

use super::archive::{part_path, Package};
use super::joined;
use super::xml::{attr, walk_xml, Xml};

const XHTML_BLOCKS: &[&str] = &[
    "p",
    "div",
    "li",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "tr",
    "section",
    "blockquote",
    "pre",
];

/// The visible text of an XHTML part: one line per block element, spacing
/// collapsed.
fn xhtml_text(xml: &[u8], part: &str) -> Result<Vec<String>, String> {
    let (mut text, mut hidden) = (String::new(), 0usize);
    walk_xml(xml, part, |node| match node {
        Xml::Open("head" | "script" | "style", _) => hidden += 1,
        Xml::Close("head" | "script" | "style") => hidden -= 1,
        Xml::Open("br", _) => text.push('\n'),
        Xml::Close(tag) if XHTML_BLOCKS.contains(&tag) => text.push('\n'),
        Xml::Text(chunk) if hidden == 0 => {
            text.extend(
                chunk
                    .chars()
                    .map(|c| if c.is_whitespace() { ' ' } else { c }),
            );
        }
        _ => {}
    })?;
    Ok(text
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect())
}

/// The chapters of an EPUB in reading (spine) order.
pub(super) fn epub(data: &[u8]) -> Result<String, String> {
    let mut package = Package::open(data, "EPUB")?;
    let container = "META-INF/container.xml";
    let mut package_path = None;
    walk_xml(&package.member(container)?, container, |node| {
        if let Xml::Open("rootfile", tag) = node {
            package_path = package_path
                .take()
                .or_else(|| attr(tag, "full-path", false));
        }
    })?;
    let package_path = package_path.ok_or("EPUB container names no package document")?;
    let (mut manifest, mut spine) = (HashMap::new(), Vec::new());
    walk_xml(
        &package.member(&package_path)?,
        &package_path,
        |node| match node {
            Xml::Open("item", tag) => {
                if let (Some(id), Some(href)) = (attr(tag, "id", false), attr(tag, "href", false)) {
                    manifest.insert(id, href);
                }
            }
            Xml::Open("itemref", tag) => spine.extend(attr(tag, "idref", false)),
            _ => {}
        },
    )?;
    let dir = package_path.rsplit_once('/').map_or("", |(dir, _)| dir);
    let mut out = Vec::new();
    for id in spine {
        let Some(part) = manifest.get(&id).map(|href| part_path(dir, href)) else {
            continue;
        };
        let Some(xml) = package.read(&part)? else {
            continue;
        };
        let lines = xhtml_text(&xml, &part)?;
        out.extend(lines);
        out.push(String::new());
    }
    joined(out, "EPUB contains no extractable text", &mut package.text)
}
