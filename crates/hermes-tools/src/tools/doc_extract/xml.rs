//! Streaming XML reading shared by every format.

use std::borrow::Cow;

use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::XmlVersion;

pub(super) enum Xml<'a> {
    Open(&'a str, &'a BytesStart<'a>),
    Close(&'a str),
    Text(&'a str),
}

/// Streams the elements and text of `data` to `visit`, by local name. No
/// entity is ever expanded beyond the XML built-ins and character references:
/// a document type that declares entities is refused, and other references
/// are dropped. Holds no tree, so nesting depth costs no stack.
pub(super) fn walk_xml(
    data: &[u8],
    part: &str,
    mut visit: impl FnMut(Xml<'_>),
) -> Result<(), String> {
    let source = String::from_utf8_lossy(data);
    let mut reader = quick_xml::Reader::from_str(&source);
    reader.config_mut().expand_empty_elements = true;
    let mut depth = 0usize;
    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("Malformed XML in {part}: {e}"))?;
        if matches!(event, Event::Eof) {
            return if depth > 0 {
                Err(format!(
                    "Malformed XML in {part}: the document ends inside an element"
                ))
            } else {
                Ok(())
            };
        }
        match event {
            Event::Start(tag) => {
                depth += 1;
                visit(Xml::Open(tag.local_name().as_ref(), &tag));
            }
            Event::End(tag) => {
                depth -= 1;
                visit(Xml::Close(tag.local_name().as_ref()));
            }
            Event::Text(text) => visit(Xml::Text(&text.xml10_content())),
            Event::CData(text) => visit(Xml::Text(&text.xml10_content())),
            Event::GeneralRef(entity) => {
                if let Some(text) = entity_text(&entity) {
                    visit(Xml::Text(&text));
                }
            }
            Event::DocType(doctype) if doctype.contains("<!ENTITY") => {
                return Err(format!("Refused XML (entity declarations) in {part}"));
            }
            _ => {}
        }
    }
}

/// The text a character reference or built-in entity stands for.
fn entity_text(entity: &BytesRef<'_>) -> Option<String> {
    match entity.resolve_char_ref() {
        Ok(Some(c)) => Some(c.to_string()),
        _ => known_entity(entity).map(str::to_owned),
    }
}

/// The XML built-in entities, and `nbsp`, which XHTML books use undeclared.
fn known_entity(name: &str) -> Option<&'static str> {
    match name {
        "nbsp" => Some("\u{a0}"),
        _ => quick_xml::escape::resolve_predefined_entity(name),
    }
}

/// The value of the attribute with local name `name`, namespaced or not.
pub(super) fn attr(tag: &BytesStart<'_>, name: &str, prefixed: bool) -> Option<String> {
    tag.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name && a.key.prefix().is_some() == prefixed)
        .map(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .map_or_else(|_| a.value.to_string(), Cow::into_owned)
        })
}

pub(super) fn push_text(open: &mut [String], text: &str) {
    if let Some(current) = open.last_mut() {
        current.push_str(text);
    }
}
