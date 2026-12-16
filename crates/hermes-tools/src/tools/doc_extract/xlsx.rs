//! Office Open XML spreadsheets: XLSX.

use super::archive::{part_path, Package};
use super::xml::{attr, walk_xml, Xml};
use super::{joined, Budget, MAX_COLS, MAX_ROWS_PER_SHEET};

/// One sheet cell as it is read: its column, type and texts.
#[derive(Default)]
struct Cell {
    col: usize,
    kind: String,
    value: String,
    inline: String,
}

impl Cell {
    /// The cell's text; a shared string is charged to `budget` before it is
    /// copied, and left out once the budget is spent.
    fn text(self, shared: &[String], budget: &mut Budget) -> String {
        match self.kind.as_str() {
            "s" => self
                .value
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|i| shared.get(i))
                .filter(|text| budget.take(text.len()))
                .cloned()
                .unwrap_or_default(),
            "inlineStr" => self.inline,
            "b" if matches!(self.value.trim(), "1" | "true" | "TRUE") => "TRUE".into(),
            "b" => "FALSE".into(),
            "e" if self.value.is_empty() => "#ERROR".into(),
            _ => self.value,
        }
    }
}

/// 0-based column of a cell reference: `A1` is 0 and `AB7` is 27.
pub(super) fn column_index(reference: &str) -> usize {
    reference
        .bytes()
        .take_while(u8::is_ascii_alphabetic)
        .fold(0usize, |acc, letter| {
            let digit = usize::from(letter.to_ascii_uppercase() - b'A') + 1;
            acc.saturating_mul(26).saturating_add(digit)
        })
        .saturating_sub(1)
}

/// The strings of a shared-strings part, leaving out phonetic guides.
fn shared_strings(xml: &[u8]) -> Result<Vec<String>, String> {
    let (mut strings, mut current) = (Vec::new(), String::new());
    let (mut in_text, mut phonetic) = (0usize, 0usize);
    walk_xml(xml, "xl/sharedStrings.xml", |node| match node {
        Xml::Close("si") => strings.push(std::mem::take(&mut current)),
        Xml::Open("t", _) => in_text += 1,
        Xml::Close("t") => in_text -= 1,
        Xml::Open("rPh", _) => phonetic += 1,
        Xml::Close("rPh") => phonetic -= 1,
        Xml::Text(text) if in_text > 0 && phonetic == 0 => current.push_str(text),
        _ => {}
    })?;
    Ok(strings)
}

/// The rows of a worksheet part as tab-separated text, at most
/// `MAX_ROWS_PER_SHEET` rows of `MAX_COLS` columns, trailing empty rows cut.
pub(super) fn sheet_rows(
    xml: &[u8],
    part: &str,
    shared: &[String],
    budget: &mut Budget,
) -> Result<Vec<String>, String> {
    let (mut rows, mut row, mut cell) = (Vec::<Vec<String>>::new(), Vec::new(), Cell::default());
    let (mut in_value, mut in_text, mut phonetic) = (0usize, 0usize, 0usize);
    walk_xml(xml, part, |node| match node {
        Xml::Close("row") => {
            let finished = std::mem::take(&mut row);
            if rows.len() < MAX_ROWS_PER_SHEET {
                rows.push(finished);
            }
        }
        Xml::Open("c", tag) => {
            cell = Cell {
                col: attr(tag, "r", false).map_or(row.len(), |r| column_index(&r)),
                kind: attr(tag, "t", false).unwrap_or_default(),
                ..Cell::default()
            }
        }
        Xml::Close("c") if cell.col < MAX_COLS => {
            let col = cell.col;
            if row.len() <= col {
                row.resize(col + 1, String::new());
            }
            row[col] = std::mem::take(&mut cell).text(shared, budget);
        }
        Xml::Open("v", _) => in_value += 1,
        Xml::Close("v") => in_value -= 1,
        Xml::Open("t", _) => in_text += 1,
        Xml::Close("t") => in_text -= 1,
        Xml::Open("rPh", _) => phonetic += 1,
        Xml::Close("rPh") => phonetic -= 1,
        Xml::Text(text) if in_value > 0 => cell.value.push_str(text),
        Xml::Text(text) if in_text > 0 && phonetic == 0 => cell.inline.push_str(text),
        _ => {}
    })?;
    while rows
        .last()
        .is_some_and(|row| row.iter().all(|v| v.trim().is_empty()))
    {
        rows.pop();
    }
    Ok(rows.iter().map(|row| row.join("\t")).collect())
}

/// The name and part of each visible sheet, in workbook order.
fn visible_sheets(package: &mut Package<'_>) -> Result<Vec<(String, String)>, String> {
    let rels = package.relationships("xl/_rels/workbook.xml.rels")?;
    let mut sheets = Vec::new();
    let part = "xl/workbook.xml";
    walk_xml(&package.member(part)?, part, |node| {
        if let Xml::Open("sheet", tag) = node {
            let hidden = matches!(
                attr(tag, "state", false).as_deref(),
                Some("hidden" | "veryHidden")
            );
            let name = attr(tag, "name", false).unwrap_or_else(|| "Sheet".into());
            let target = attr(tag, "id", true).and_then(|id| rels.get(&id).cloned());
            let target = target.filter(|_| !hidden);
            sheets.extend(target.map(|t| (name, part_path("xl", &t))));
        }
    })?;
    Ok(sheets)
}

pub(super) fn xlsx(data: &[u8]) -> Result<String, String> {
    let mut package = Package::open(data, "XLSX")?;
    let shared = match package.read("xl/sharedStrings.xml")? {
        Some(xml) => shared_strings(&xml)?,
        None => Vec::new(),
    };
    let mut out = Vec::new();
    for (name, part) in visible_sheets(&mut package)? {
        let Some(xml) = package.read(&part)? else {
            continue;
        };
        let rows = sheet_rows(&xml, &part, &shared, &mut package.text)?;
        out.push(format!("# ── Sheet: {name} ──"));
        if rows.is_empty() {
            out.push("(empty)".into());
        }
        out.extend(rows);
        out.push(String::new());
    }
    joined(
        out,
        "XLSX has no visible sheets with content",
        &mut package.text,
    )
}
