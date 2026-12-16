use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use hermes_core::{AgentError, CommandOutput, TerminalBackend, ToolError, ToolHandler};
use serde_json::{json, Value};

use super::notebook::notebook_v4;
use super::{docx_of, paragraphs};
use crate::tools::doc_extract::{extract, extract_file, Kind, MAX_DOCUMENT_BYTES};
use crate::tools::file::{ReadFileHandler, WriteFileHandler};

// ── Safety 2 and 5, and read_file end to end ────────────────────────────

/// Answers every read with `contents of <path>` and counts the reads.
#[derive(Default)]
struct EchoBackend(AtomicUsize);

#[async_trait]
impl TerminalBackend for EchoBackend {
    async fn execute_command(
        &self,
        _cmd: &str,
        _timeout: Option<u64>,
        _workdir: Option<&str>,
        _bg: bool,
        _pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        unreachable!("read_file must not execute commands")
    }

    async fn read_file(
        &self,
        path: &str,
        _offset: Option<u64>,
        _limit: Option<u64>,
    ) -> Result<String, AgentError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(format!("contents of {path}"))
    }

    async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
        Ok(())
    }

    async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
        Ok(true)
    }
}

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

/// Runs `read_file` with `params` on the local terminal, or on `terminal`,
/// and returns its result and how many reads reached the backend.
fn read_with(vars: &[(&str, Option<&Path>)], params: Value) -> (Result<String, ToolError>, usize) {
    let mut env = vars.to_vec();
    for key in ["TERMINAL_ENV", "TERMINAL_BACKEND"] {
        if !env.iter().any(|(k, _)| *k == key) {
            env.push((key, None));
        }
    }
    crate::test_env::with_env(&env, || {
        let backend = Arc::new(EchoBackend::default());
        let result = block_on(ReadFileHandler::new(backend.clone()).execute(params));
        (result, backend.0.load(Ordering::SeqCst))
    })
}

fn read(params: Value) -> (Result<String, ToolError>, usize) {
    read_with(&[], params)
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> String {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_str().unwrap().to_owned()
}

#[test]
fn read_file_pages_extracted_text() {
    let tmp = tempfile::tempdir().unwrap();
    let path = write_file(
        tmp.path(),
        "five.docx",
        &docx_of(&paragraphs(&["p1", "p2", "p3", "p4", "p5"])),
    );
    let page = |params: Value| {
        let (result, calls) = read(params);
        assert_eq!(calls, 0, "a document read reached the backend");
        result.unwrap()
    };
    assert_eq!(page(json!({"path": path})), "p1\np2\np3\np4\np5");
    assert_eq!(page(json!({"path": path, "offset": 0, "limit": 1})), "p1");
    assert_eq!(
        page(json!({"path": path, "offset": 2, "limit": 2})),
        "p2\np3"
    );
    assert_eq!(page(json!({"path": path, "offset": 4})), "p4\np5");
    assert_eq!(page(json!({"path": path, "limit": 1})), "p1");
    assert_eq!(page(json!({"path": path, "offset": 9})), "");
    assert_eq!(page(json!({"path": path, "offset": -2})), "p4\np5");
    assert_eq!(page(json!({"path": path, "offset": -3, "limit": 1})), "p3");
}

#[test]
fn read_file_keeps_the_read_safety_limit_for_documents() {
    let tmp = tempfile::tempdir().unwrap();
    let wide = "w".repeat(crate::tools::file::DEFAULT_MAX_READ_CHARS + 1);
    let path = write_file(
        tmp.path(),
        "wide.docx",
        &docx_of(&paragraphs(&[&wide, "after"])),
    );
    for params in [json!({"path": path}), json!({"path": path, "offset": -2})] {
        let err = read(params).0.unwrap_err().to_string();
        assert!(err.contains("Read safety limit exceeded"), "{err}");
    }
    let (result, _) = read(json!({"path": path, "offset": 2, "limit": 1}));
    assert_eq!(result.unwrap(), "after");
}

#[test]
fn read_file_reports_a_document_it_cannot_extract() {
    let tmp = tempfile::tempdir().unwrap();
    let path = write_file(tmp.path(), "broken.docx", b"not a zip");
    let (result, calls) = read(json!({"path": path}));
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains(&format!(
            "Cannot read '{path}': document extraction failed: Not a valid DOCX"
        )),
        "{err}"
    );
    assert!(err.contains("Use terminal utilities"), "{err}");
    assert_eq!(calls, 0);
}

#[test]
fn read_file_extracts_notebooks_and_reads_invalid_ones_as_text() {
    let tmp = tempfile::tempdir().unwrap();
    let good = write_file(
        tmp.path(),
        "good.ipynb",
        notebook_v4().to_string().as_bytes(),
    );
    let (result, calls) = read(json!({"path": good, "limit": 2}));
    assert_eq!(result.unwrap(), "# ── Markdown cell 1 ──\n# Title");
    assert_eq!(calls, 0);

    let bad = write_file(tmp.path(), "bad.ipynb", b"{ not json");
    let (result, calls) = read(json!({"path": bad}));
    assert!(result.unwrap().starts_with("contents of "));
    assert_eq!(calls, 1);
}

/// Safety 6: other binaries, missing files and remote terminals read as before.
#[test]
fn read_file_leaves_other_files_and_remote_terminals_to_the_backend() {
    let tmp = tempfile::tempdir().unwrap();
    let docx = docx_of(&paragraphs(&["text"]));
    let archive = write_file(tmp.path(), "bundle.zip", &docx);
    let binary = write_file(tmp.path(), "blob.bin", b"\x00\xff\xfe");
    let gone = tmp.path().join("gone.docx").to_str().unwrap().to_owned();
    for path in [&archive, &binary, &gone] {
        let (result, calls) = read(json!({"path": path}));
        assert!(result.unwrap().starts_with("contents of "), "{path}");
        assert_eq!(calls, 1, "{path}");
    }

    let document = write_file(tmp.path(), "remote.docx", &docx);
    let (result, calls) = read_with(
        &[("TERMINAL_ENV", Some(Path::new("docker")))],
        json!({"path": document}),
    );
    assert_eq!(result.unwrap(), format!("contents of {document}"));
    assert_eq!(calls, 1);
}

#[test]
fn read_file_refuses_documents_above_the_size_limit_before_reading_them() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("huge.pdf");
    std::fs::File::create(&path)
        .unwrap()
        .set_len(MAX_DOCUMENT_BYTES + 1)
        .unwrap();
    let (result, calls) = read(json!({"path": path.to_str().unwrap()}));
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("Document too large to convert (52428801 bytes, limit is 52428800)"),
        "{err}"
    );
    assert_eq!(calls, 0);

    // A document at the limit is read and parsed.
    let at_limit = tmp.path().join("limit.docx");
    std::fs::File::create(&at_limit)
        .unwrap()
        .set_len(MAX_DOCUMENT_BYTES)
        .unwrap();
    let err = extract_file(&at_limit, Kind::Docx, "limit.docx").unwrap_err();
    assert!(err.starts_with("Not a valid DOCX"), "{err}");
}

#[test]
fn only_regular_files_are_extracted() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("folder.docx");
    std::fs::create_dir(&folder).unwrap();
    assert_eq!(extract_file(&folder, Kind::Docx, "folder.docx"), Ok(None));
    let gone = tmp.path().join("gone.pdf");
    assert_eq!(extract_file(&gone, Kind::Pdf, "gone.pdf"), Ok(None));
    #[cfg(unix)]
    {
        // A named pipe would block a read; it is left to the ordinary path.
        let pipe = tmp.path().join("pipe.pdf");
        let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert_eq!(extract_file(&pipe, Kind::Pdf, "pipe.pdf"), Ok(None));
    }
}

/// Safety 5: the read guards see a document before extraction opens it.
#[test]
fn read_file_guards_run_before_extraction() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let hermes_home = home.join(".reformed-agent");
    std::fs::create_dir_all(hermes_home.join("vault")).unwrap();
    let secret = hermes_home.join("vault/secret.docx");
    std::fs::write(&secret, docx_of(&paragraphs(&["classified"]))).unwrap();
    let env: Vec<(&str, Option<&Path>)> = vec![
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];

    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut candidates: Vec<PathBuf> = vec![secret.clone()];
    #[cfg(unix)]
    {
        let link = tmp.path().join("innocent.docx");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        candidates.push(link);
    }
    for candidate in candidates {
        let (result, calls) = read_with(&env, json!({"path": candidate.to_str().unwrap()}));
        let err = result
            .expect_err("a protected document was read")
            .to_string();
        assert!(
            err.contains("Access denied"),
            "{}: {err}",
            candidate.display()
        );
        assert!(!err.contains("classified"));
        assert_eq!(calls, 0);
    }
}

#[test]
fn a_document_read_earns_no_write_credit() {
    // Writing the extracted text back would destroy the document.
    let tmp = tempfile::tempdir().unwrap();
    let path = write_file(tmp.path(), "keep.docx", &docx_of(&paragraphs(&["text"])));
    let mut params = json!({ "path": path });
    crate::file_state::prepare_call("read_file", &mut params);
    let (content, _) = read(params.clone());
    let content = content.unwrap();
    assert_eq!(content, "text");
    crate::file_state::delivered("read_file", &params, true, &content, false);

    let written = crate::test_env::with_env(
        &[("TERMINAL_ENV", None), ("TERMINAL_BACKEND", None)],
        || {
            let handler = WriteFileHandler::new(Arc::new(EchoBackend::default()));
            block_on(handler.execute(json!({ "path": path, "content": "text\n" })))
        },
    );
    assert!(
        written.is_err(),
        "a document read let write_file replace it"
    );
}

#[test]
fn every_kind_dispatches_to_its_extractor() {
    let cases: [(Kind, Vec<u8>, &str); 7] = [
        (Kind::Notebook, b"[]".to_vec(), "Notebook root"),
        (Kind::Docx, b"x".to_vec(), "Not a valid DOCX"),
        (Kind::Xlsx, b"x".to_vec(), "Not a valid XLSX"),
        (Kind::Pptx, b"x".to_vec(), "Not a valid PPTX"),
        (Kind::OdfText, b"x".to_vec(), "Not a valid OpenDocument:"),
        (
            Kind::Ods,
            b"x".to_vec(),
            "Not a valid OpenDocument spreadsheet",
        ),
        (Kind::Epub, b"x".to_vec(), "Not a valid EPUB"),
    ];
    for (kind, data, start) in cases {
        let err = extract(kind, data, "f").unwrap_err();
        assert!(err.starts_with(start), "{kind:?}: {err}");
    }
    assert!(extract(Kind::Pdf, b"x".to_vec(), "f")
        .unwrap_err()
        .starts_with("PDF "));
}

fn on_local<T>(run: impl FnOnce() -> T) -> T {
    crate::test_env::with_env(&[("TERMINAL_ENV", None), ("TERMINAL_BACKEND", None)], run)
}

/// One `read_file` call on `backend`, delivered to the model as the agent
/// loop delivers it.
fn delivered_read(backend: Arc<dyn TerminalBackend>, mut params: Value) -> String {
    crate::file_state::prepare_call("read_file", &mut params);
    let content = on_local(|| block_on(ReadFileHandler::new(backend).execute(params.clone())));
    let content = content.unwrap();
    crate::file_state::delivered("read_file", &params, true, &content, false);
    content
}

fn write_over(path: &str) -> Result<String, ToolError> {
    let handler = WriteFileHandler::new(Arc::new(EchoBackend::default()));
    on_local(|| block_on(handler.execute(json!({ "path": path, "content": "{}" }))))
}

#[test]
fn a_raw_read_shows_a_notebooks_json_and_lets_write_file_replace_it() {
    let tmp = tempfile::tempdir().unwrap();
    let notebook = notebook_v4().to_string();
    let path = write_file(tmp.path(), "edit.ipynb", notebook.as_bytes());
    let echo = Arc::new(EchoBackend::default());
    let cells = delivered_read(echo, json!({ "path": path, "raw": false }));
    assert!(cells.starts_with("# ── Markdown cell 1 ──"), "{cells}");
    let refused = write_over(&path).unwrap_err().to_string();
    assert!(
        refused.contains("read it with raw: true to see its JSON"),
        "{refused}"
    );

    let disk = Arc::new(hermes_environments::LocalBackend::new(30, 100_000));
    let raw = delivered_read(disk, json!({ "path": path, "raw": true }));
    assert_eq!(raw, notebook);
    write_over(&path).expect("a raw read did not earn write credit");

    let text = write_file(tmp.path(), "plain.txt", b"line1\nline2\n");
    let refused = write_over(&text).unwrap_err().to_string();
    assert!(!refused.contains("raw: true"), "{refused}");
    // Partial read of an unchanged file: last_read == current, must report unseen rather than modified.
    let partial_disk = Arc::new(hermes_environments::LocalBackend::new(30, 100_000));
    let _ = delivered_read(
        partial_disk,
        json!({ "path": text, "offset": 1, "limit": 1 }),
    );
    let partial_refused = write_over(&text).unwrap_err().to_string();
    assert!(
        !partial_refused.contains("modified since"),
        "{partial_refused}"
    );
    assert!(
        partial_refused.contains("has not seen its full current content"),
        "{partial_refused}"
    );
}

#[test]
fn extracted_text_earns_no_read_credit_even_where_it_matches_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    // Line 2 of the notebook's JSON and of its extracted text are both `}`.
    let json = "{\"cells\":[{\"cell_type\":\"markdown\",\"source\":\"}\"}],\"nbformat\":4\n}";
    let path = write_file(tmp.path(), "brace.ipynb", json.as_bytes());
    let echo = Arc::new(EchoBackend::default());
    let line = delivered_read(echo, json!({ "path": path, "offset": 2, "limit": 1 }));
    assert_eq!(line, "}");
    std::fs::write(&path, "{}\n").unwrap();
    // Had that line counted as read, the refusal would say the file changed.
    let refused = write_over(&path).unwrap_err().to_string();
    assert!(!refused.contains("modified since"), "{refused}");
    assert!(
        refused.contains("has not seen its full current content"),
        "{refused}"
    );
}

#[test]
fn a_changed_document_is_extracted_again() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("draft.docx");
    let read = || {
        extract_file(&path, Kind::Docx, "draft.docx")
            .unwrap()
            .unwrap()
    };
    let first = docx_of(&paragraphs(&["alpha"]));
    let second = docx_of(&paragraphs(&["omega"]));
    assert_eq!(first.len(), second.len());
    std::fs::write(&path, &first).unwrap();
    assert_eq!(read(), "alpha\n");
    assert_eq!(read(), "alpha\n");
    // Same size and immediate rewrite (same mtime resolution): digest misses cache.
    std::fs::write(&path, &second).unwrap();
    assert_eq!(read(), "omega\n");
    #[cfg(unix)]
    {
        let target_a = tmp.path().join("a.docx");
        let target_b = tmp.path().join("b.docx");
        std::fs::write(&target_a, &first).unwrap();
        std::fs::write(&target_b, &second).unwrap();
        let link = tmp.path().join("link.docx");
        std::os::unix::fs::symlink(&target_a, &link).unwrap();
        assert_eq!(
            extract_file(&link, Kind::Docx, "link.docx")
                .unwrap()
                .unwrap(),
            "alpha\n"
        );
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&target_b, &link).unwrap();
        assert_eq!(
            extract_file(&link, Kind::Docx, "link.docx")
                .unwrap()
                .unwrap(),
            "omega\n"
        );
    }
}
