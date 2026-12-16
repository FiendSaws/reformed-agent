//! OpenDocument text, presentations and spreadsheets: ODT, ODP and ODS.

use quick_xml::events::BytesStart;

use super::archive::Package;
use super::xml::{attr, push_text, walk_xml, Xml};
use super::{joined, Budget, MAX_COLS, MAX_ROWS_PER_SHEET};

/// Most spaces one OpenDocument `text:s` element expands to.
pub(super) const MAX_SPACES: usize = 1_024;

/// Paragraphs and headings of an OpenDocument text or presentation; each
/// presentation page gets a slide heading.
pub(super) fn odf_text(data: &[u8]) -> Result<String, String> {
    let mut package = Package::open(data, "OpenDocument")?;
    let part = "content.xml";
    let (mut open, mut lines, mut slides) = (Vec::<String>::new(), Vec::new(), 0usize);
    walk_xml(&package.member(part)?, part, |node| match node {
        Xml::Open("p" | "h", _) => open.push(String::new()),
        Xml::Close("p" | "h") => {
            let paragraph = open.pop().unwrap_or_default();
            lines.extend(paragraph.split('\n').map(str::to_owned));
        }
        Xml::Open("page", _) => {
            slides += 1;
            lines.push(format!("# ── Slide {slides} ──"));
        }
        Xml::Close("page") => lines.push(String::new()),
        Xml::Open("tab", _) => push_text(&mut open, "\t"),
        Xml::Open("line-break", _) => push_text(&mut open, "\n"),
        Xml::Open("s", tag) => {
            let count = repeats(tag, "c").min(MAX_SPACES);
            if package.text.take(count) {
                push_text(&mut open, &" ".repeat(count));
            }
        }
        Xml::Text(text) => push_text(&mut open, text),
        _ => {}
    })?;
    joined(
        lines,
        "OpenDocument file contains no extractable text",
        &mut package.text,
    )
}

fn repeats(tag: &BytesStart<'_>, name: &str) -> usize {
    attr(tag, name, true)
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(1)
}

/// Ends a table: trailing empty rows are cut, and its rows join `out`.
fn close_table(out: &mut Vec<String>, rows: &mut Vec<String>) {
    while rows.last().is_some_and(|row| row.trim().is_empty()) {
        rows.pop();
    }
    if rows.is_empty() {
        out.push("(empty)".into());
    }
    out.append(rows);
    out.push(String::new());
}

/// Ends a cell: `repeat` copies of `text` join `row` up to the column limit,
/// once `budget` has paid for them.
fn close_cell(row: &mut Vec<String>, text: String, repeat: usize, budget: &mut Budget) {
    let copies = repeat.min(MAX_COLS.saturating_sub(row.len()));
    if budget.take(text.len().saturating_mul(copies)) {
        row.extend(std::iter::repeat_n(text, copies));
    }
}

/// Ends a row: trailing empty cells are cut, and `repeat` copies join `rows`
/// up to the sheet limit, once `budget` has paid for them.
fn close_row(row: &mut Vec<String>, repeat: usize, rows: &mut Vec<String>, budget: &mut Budget) {
    while row.last().is_some_and(|text| text.trim().is_empty()) {
        row.pop();
    }
    let copies = repeat.min(MAX_ROWS_PER_SHEET.saturating_sub(rows.len()));
    let line = row.join("\t");
    if budget.take(line.len().saturating_mul(copies)) {
        rows.extend(std::iter::repeat_n(line, copies));
    }
}

/// Each table of an OpenDocument spreadsheet as tab-separated rows, with
/// repeated rows and columns expanded only up to the sheet limits.
pub(super) fn ods(data: &[u8]) -> Result<String, String> {
    let mut package = Package::open(data, "OpenDocument spreadsheet")?;
    let part = "content.xml";
    let (mut out, mut rows, mut row) = (Vec::new(), Vec::<String>::new(), Vec::<String>::new());
    let (mut row_repeat, mut col_repeat, mut cell) = (1usize, 1usize, None::<String>);
    walk_xml(&package.member(part)?, part, |node| match node {
        Xml::Open("table", tag) => {
            let name = attr(tag, "name", true).unwrap_or_else(|| "Sheet".into());
            out.push(format!("# ── Sheet: {name} ──"));
            rows.clear();
        }
        Xml::Close("table") => close_table(&mut out, &mut rows),
        Xml::Open("table-row", tag) => {
            row.clear();
            row_repeat = repeats(tag, "number-rows-repeated");
        }
        Xml::Close("table-row") => close_row(&mut row, row_repeat, &mut rows, &mut package.text),
        Xml::Open("table-cell" | "covered-table-cell", tag) => {
            cell = Some(String::new());
            col_repeat = repeats(tag, "number-columns-repeated");
        }
        Xml::Close("table-cell" | "covered-table-cell") => {
            let text = cell.take().unwrap_or_default();
            close_cell(&mut row, text, col_repeat, &mut package.text);
        }
        Xml::Open("p", _) => {
            // Paragraphs within one cell are joined with a space.
            if let Some(text) = cell.as_mut().filter(|text| !text.is_empty()) {
                text.push(' ');
            }
        }
        Xml::Text(text) => {
            if let Some(current) = cell.as_mut() {
                current.push_str(text);
            }
        }
        _ => {}
    })?;
    joined(
        out,
        "OpenDocument spreadsheet has no sheets",
        &mut package.text,
    )
}
