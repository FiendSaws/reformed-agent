//! Jupyter notebooks.

use serde_json::Value;

use super::{joined, Budget};

/// Most characters of output kept per notebook code cell.
pub(super) const MAX_OUTPUT_CHARS: usize = 20_000;

/// Notebook source and text fields: a string or a list of string fragments.
fn source_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// `text` without terminal escapes, keeping the last `\r` frame of each line.
fn clean_stream(text: &str) -> String {
    crate::ansi_strip::strip_ansi(text)
        .replace("\r\n", "\n")
        .split('\n')
        .map(|line| {
            line.split('\r')
                .rfind(|frame| !frame.is_empty())
                .unwrap_or("")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn human_size(bytes: usize) -> String {
    if bytes >= 1024 {
        format!("{} KB", (bytes as f64 / 1024.0).round())
    } else {
        format!("{bytes} B")
    }
}

/// Approximate decoded size of a base64 payload, whitespace ignored.
pub(super) fn base64_bytes(payload: &str) -> usize {
    let clean: Vec<char> = payload
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
        .collect();
    let padding = clean.iter().rev().take_while(|c| **c == '=').count().min(2);
    (clean.len() * 3 / 4).saturating_sub(padding)
}

fn output_text(output: &Value) -> String {
    match output.get("output_type").and_then(Value::as_str) {
        Some("stream") => {
            let body = clean_stream(&source_text(output.get("text")));
            if body.trim().is_empty() {
                String::new()
            } else {
                body
            }
        }
        Some("error" | "pyerr") => {
            let traceback: Vec<&str> = output
                .get("traceback")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let field = |key: &str| output.get(key).and_then(Value::as_str).unwrap_or("");
            let header = format!("Error: {}: {}", field("ename"), field("evalue"));
            let body = clean_stream(&traceback.join("\n"));
            format!("{}\n{body}", header.trim_end_matches([':', ' ']))
                .trim_end()
                .to_owned()
        }
        Some("execute_result" | "display_data" | "pyout") => rich_output(output),
        _ => String::new(),
    }
}

/// The payloads of a result or display output by MIME type. Legacy (v3)
/// outputs keep theirs on the output itself.
fn output_data(output: &Value) -> Vec<(&str, &Value)> {
    match output.get("data").and_then(Value::as_object) {
        Some(map) => map
            .iter()
            .map(|(mime, value)| (mime.as_str(), value))
            .collect(),
        None => {
            let text = output.get("text").filter(|t| t.is_string() || t.is_array());
            let text = text.map(|value| ("text/plain", value));
            let legacy = [
                ("png", "image/png"),
                ("jpeg", "image/jpeg"),
                ("svg", "image/svg+xml"),
                ("html", "text/html"),
            ];
            text.into_iter()
                .chain(
                    legacy
                        .iter()
                        .filter_map(|(key, mime)| Some((*mime, output.get(*key)?))),
                )
                .collect()
        }
    }
}

/// A result or display output: its text, or a sized placeholder for images,
/// HTML and widgets. Legacy (v3) outputs keep their payloads on the output.
fn rich_output(output: &Value) -> String {
    let data = output_data(output);
    let find = |wanted: &str| {
        data.iter()
            .find(|(mime, _)| *mime == wanted)
            .map(|(_, v)| *v)
    };
    if find("application/vnd.jupyter.widget-view+json").is_some() {
        return "[interactive widget omitted]".into();
    }
    for mime in ["text/plain", "text/markdown"] {
        let body = clean_stream(&source_text(find(mime)));
        if !body.trim().is_empty() {
            return body;
        }
    }
    if let Some((mime, value)) = data.iter().find(|(mime, _)| mime.starts_with("image/")) {
        let size = human_size(base64_bytes(&source_text(Some(*value))));
        return format!("[{mime} output, {size}, omitted]");
    }
    if let Some(html) = find("text/html") {
        let chars = source_text(Some(html)).chars().count();
        return format!("[text/html output, {chars} chars, omitted]");
    }
    let mimes: Vec<&str> = data.iter().map(|(mime, _)| *mime).collect();
    let mimes = if mimes.is_empty() {
        "unknown".to_owned()
    } else {
        mimes.join(", ")
    };
    format!("[{mimes} output omitted]")
}

fn cell_outputs(cell: &Value) -> String {
    let outputs: Vec<String> = cell
        .get("outputs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(output_text)
        .filter(|text| !text.is_empty())
        .collect();
    let joined = outputs.join("\n");
    let total = joined.chars().count();
    if total <= MAX_OUTPUT_CHARS {
        return joined;
    }
    let kept: String = joined.chars().take(MAX_OUTPUT_CHARS).collect();
    format!(
        "{kept}\n… [{} output chars truncated]",
        total - MAX_OUTPUT_CHARS
    )
}

/// The cells of a notebook root: under `cells`, or under `worksheets` in
/// nbformat v3.
fn notebook_cells(root: &serde_json::Map<String, Value>) -> Vec<&Value> {
    match root.get("cells").and_then(Value::as_array) {
        Some(cells) => cells.iter().collect(),
        // nbformat v3 keeps its cells under worksheets.
        None => root
            .get("worksheets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|sheet| sheet.get("cells")?.as_array())
            .flatten()
            .collect(),
    }
}

/// Adds `cell` to `out`: its heading, source and outputs. `counts` holds how
/// many markdown, code and raw cells came before it.
fn push_cell(out: &mut Vec<String>, counts: &mut [usize; 3], cell: &Value) {
    let (index, label) = match cell.get("cell_type").and_then(Value::as_str) {
        Some("markdown") => (0, "Markdown"),
        Some("code") => (1, "Code"),
        Some("raw") => (2, "Raw"),
        _ => return,
    };
    counts[index] += 1;
    let number = if index == 2 {
        String::new()
    } else {
        format!(" {}", counts[index])
    };
    out.push(format!("# ── {label} cell{number} ──"));
    out.push(
        source_text(cell.get("source"))
            .trim_end_matches('\n')
            .to_owned(),
    );
    out.push(String::new());
    let outputs = if index == 1 {
        cell_outputs(cell)
    } else {
        String::new()
    };
    if !outputs.is_empty() {
        out.push(format!("# ── Output (cell {}) ──", counts[1]));
        out.push(outputs.trim_end_matches('\n').to_owned());
        out.push(String::new());
    }
}

pub(super) fn notebook(data: &[u8]) -> Result<String, String> {
    let text = String::from_utf8_lossy(data);
    let root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("Not a valid notebook: {e}"))?;
    let Some(root) = root.as_object() else {
        return Err("Notebook root is not an object".into());
    };
    let cells = notebook_cells(root);
    if cells.is_empty() {
        return Err("Notebook contains no cells".into());
    }
    let mut counts = [0usize; 3];
    let mut out = Vec::new();
    for cell in cells {
        push_cell(&mut out, &mut counts, cell);
    }
    joined(
        out,
        "Notebook contains no readable cells",
        &mut Budget::default(),
    )
}
