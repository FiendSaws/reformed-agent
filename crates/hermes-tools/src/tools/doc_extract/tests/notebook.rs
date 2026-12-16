use serde_json::{json, Value};

use crate::tools::doc_extract::notebook::{base64_bytes, human_size, notebook, MAX_OUTPUT_CHARS};

pub(super) fn notebook_v4() -> Value {
    json!({"cells": [
        {"cell_type": "markdown", "source": ["# Title\n", "text"]},
        {"cell_type": "code", "source": "print(1)\n", "outputs": [
            {"output_type": "stream", "text": ["50%\r100%\n", "\u{1b}[31mred\u{1b}[0m\n"]},
            {"output_type": "stream", "text": "   "},
            {"output_type": "execute_result", "data": {"text/plain": ["42"]}},
            {"output_type": "display_data", "data": {"image/png": "iVBORw0KGgo=\n"}},
            {"output_type": "display_data", "data": {"text/html": "<b>x</b>"}},
            {"output_type": "display_data", "data": {"application/vnd.jupyter.widget-view+json": {}, "text/plain": "w"}},
            {"output_type": "display_data", "data": {"application/json": {}}},
            {"output_type": "display_data", "data": {}},
            {"output_type": "display_data", "data": {"text/markdown": "**md**", "text/plain": "  "}},
            {"output_type": "error", "ename": "ValueError", "evalue": "bad", "traceback": ["\u{1b}[0;31mTraceback\u{1b}[0m", "line"]},
            {"output_type": "error", "traceback": "not a list"},
            {"output_type": "clear_output"},
            "not an object"
        ]},
        {"cell_type": "raw", "source": "raw text"},
        {"cell_type": "code", "source": "x", "outputs": []},
        {"cell_type": "unknown", "source": "skip"},
        {"source": 7}
    ]})
}

#[test]
fn notebooks_render_cells_and_compact_outputs() {
    let data = format!("\u{feff}{}", notebook_v4());
    let text = notebook(data.as_bytes()).unwrap();
    let outputs = [
        "100%\nred\n",
        "42",
        "[image/png output, 8 B, omitted]",
        "[text/html output, 8 chars, omitted]",
        "[interactive widget omitted]",
        "[application/json output omitted]",
        "[unknown output omitted]",
        "**md**",
        "Error: ValueError: bad\nTraceback\nline",
        "Error",
    ]
    .join("\n");
    let expected = format!(
        "# ── Markdown cell 1 ──\n# Title\ntext\n\n# ── Code cell 1 ──\nprint(1)\n\n# ── Output (cell 1) ──\n{outputs}\n\n# ── Raw cell ──\nraw text\n\n# ── Code cell 2 ──\nx\n"
    );
    assert_eq!(text, expected);
}

#[test]
fn legacy_notebooks_keep_cells_under_worksheets() {
    let nb = json!({"worksheets": [{"cells": [{"cell_type": "code", "source": "a = 1", "outputs": [
        {"output_type": "pyout", "text": ["7"]},
        {"output_type": "pyout", "png": "AAAA"},
        {"output_type": "pyout", "html": "<i>h</i>", "text": 5},
        {"output_type": "pyerr", "ename": "E", "evalue": "v", "traceback": []}
    ]}]}, "not a sheet"]});
    let text = notebook(nb.to_string().as_bytes()).unwrap();
    assert_eq!(
        text,
        "# ── Code cell 1 ──\na = 1\n\n# ── Output (cell 1) ──\n7\n[image/png output, 3 B, omitted]\n[text/html output, 8 chars, omitted]\nError: E: v\n"
    );
}

#[test]
fn long_cell_output_is_cut_at_the_limit() {
    let nb = json!({"cells": [{"cell_type": "code", "source": "", "outputs": [
        {"output_type": "stream", "text": "x".repeat(MAX_OUTPUT_CHARS + 10)}
    ]}]});
    let text = notebook(nb.to_string().as_bytes()).unwrap();
    let kept = "x".repeat(MAX_OUTPUT_CHARS);
    let cut = format!("{kept}\n… [10 output chars truncated]\n");
    assert!(text.contains(&cut), "{} chars", text.len());

    let nb = json!({"cells": [{"cell_type": "code", "source": "", "outputs": [
        {"output_type": "stream", "text": "x".repeat(MAX_OUTPUT_CHARS)}
    ]}]});
    assert!(!notebook(nb.to_string().as_bytes())
        .unwrap()
        .contains("truncated"));
}

#[test]
fn sizes_and_payloads_are_estimated() {
    assert_eq!(human_size(1023), "1023 B");
    assert_eq!(human_size(1024), "1 KB");
    assert_eq!(human_size(1536), "2 KB");
    assert_eq!(base64_bytes("AAAA"), 3);
    assert_eq!(base64_bytes("AA==\n"), 1);
    assert_eq!(base64_bytes("A==="), 1);
    assert_eq!(base64_bytes(""), 0);
}

#[test]
fn notebook_errors_name_the_problem() {
    assert!(notebook(b"{")
        .unwrap_err()
        .starts_with("Not a valid notebook: "));
    assert_eq!(
        notebook(b"[]").unwrap_err(),
        "Notebook root is not an object"
    );
    assert_eq!(
        notebook(b"{\"cells\": []}").unwrap_err(),
        "Notebook contains no cells"
    );
    assert_eq!(notebook(b"{}").unwrap_err(), "Notebook contains no cells");
    assert_eq!(
        notebook(br#"{"cells": [{"cell_type": "weird"}]}"#).unwrap_err(),
        "Notebook contains no readable cells"
    );
}
