//! Document text for `read_file`: Jupyter notebooks, Office Open XML (DOCX,
//! XLSX, PPTX), OpenDocument (ODT, ODS, ODP), EPUB and PDF, parsed in-process
//! from bytes. Input size, archive expansion, sheet size, text size and PDF
//! parsing time are all bounded.

use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use sha2::{Digest, Sha256};

mod archive;
mod epub;
mod notebook;
mod ooxml;
mod opendoc;
mod pdf;
mod xlsx;
mod xml;

/// Largest document read; a larger file is refused before its bytes are read.
pub(crate) const MAX_DOCUMENT_BYTES: u64 = 50 << 20;
const MAX_ROWS_PER_SHEET: usize = 5_000;
const MAX_COLS: usize = 256;
/// Most bytes of text one document may produce. `read_file` returns at most
/// 200,000 characters per unpaged read, and paging through 64 MiB of text
/// would take hundreds of reads, so no document worth paging is refused;
/// yet text held in memory (its lines, the joined text and the cached copy)
/// stays at a few hundred MiB however a file repeats or references its text.
pub(super) const MAX_TEXT_BYTES: usize = 64 << 20;

/// What remains of one document's text budget; `None` once it is spent.
/// Every copy that can multiply text (a repeated row, column or run of
/// spaces, a resolved shared string, a PDF page) is charged before it is
/// built, and the whole text again when its lines are joined. Text copied
/// once from XML is already bounded by the archive's decompression budget.
pub(super) struct Budget(Option<usize>);

impl Default for Budget {
    fn default() -> Self {
        Self(Some(MAX_TEXT_BYTES))
    }
}

impl Budget {
    /// Takes `bytes` before they are built: false, and the budget spent for
    /// good, when they do not fit.
    pub(super) fn take(&mut self, bytes: usize) -> bool {
        self.0 = self.0.and_then(|left| left.checked_sub(bytes));
        self.0.is_some()
    }

    /// Takes `bytes`, or fails once the budget is spent.
    pub(super) fn charge(&mut self, bytes: usize) -> Result<(), String> {
        if self.take(bytes) {
            return Ok(());
        }
        Err(format!(
            "Document text passes the limit of {MAX_TEXT_BYTES} bytes"
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Notebook,
    Docx,
    Xlsx,
    Pptx,
    OdfText,
    Ods,
    Epub,
    Pdf,
}

/// The document kind `read_file` extracts for `path`, from its extension.
pub(crate) fn document_kind(path: &str) -> Option<Kind> {
    let ext = Path::new(path)
        .extension()?
        .to_string_lossy()
        .to_lowercase();
    Some(match ext.as_str() {
        "ipynb" => Kind::Notebook,
        "docx" | "docm" => Kind::Docx,
        "xlsx" | "xlsm" => Kind::Xlsx,
        "pptx" | "pptm" | "ppsx" | "ppsm" => Kind::Pptx,
        "odt" | "odp" => Kind::OdfText,
        "ods" => Kind::Ods,
        "epub" => Kind::Epub,
        "pdf" => Kind::Pdf,
        _ => return None,
    })
}

/// The text of the document at `file`, a path the read guards have passed.
/// `Ok(None)` when it is not a regular file or cannot be opened, so the
/// ordinary read reports why. `shown` is the path as the model gave it.
pub(crate) fn extract_file(file: &Path, kind: Kind, shown: &str) -> Result<Option<String>, String> {
    let Some((handle, meta)) = open_regular(file) else {
        return Ok(None);
    };
    let size = meta.len();
    if size > MAX_DOCUMENT_BYTES {
        return Err(format!(
            "Document too large to convert ({size} bytes, limit is {MAX_DOCUMENT_BYTES})"
        ));
    }
    let data = read_capped(handle)?;
    let key = Key {
        file: std::fs::canonicalize(file).ok(),
        shown: shown.to_owned(),
        sha256: Sha256::digest(&data).into(),
    };
    cached(&LAST, key, || extract(kind, data, shown)).map(Some)
}

/// `file` open for reading, with its metadata, when it is a regular file. The
/// type comes from the open handle, so a file swapped after a check cannot
/// pass it; on Unix the open does not block, so a named pipe cannot hold it.
fn open_regular(file: &Path) -> Option<(File, Metadata)> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let handle = options.open(file).ok()?;
    let meta = handle.metadata().ok().filter(Metadata::is_file)?;
    Some((handle, meta))
}

/// At most `MAX_DOCUMENT_BYTES` of `reader`: a file that grows after its size
/// was checked is still read only to the limit.
fn read_capped(reader: impl Read) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    reader
        .take(MAX_DOCUMENT_BYTES)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    Ok(data)
}

/// Which canonical file, as the model named it, with which raw-byte digest.
#[derive(PartialEq)]
struct Key {
    file: Option<PathBuf>,
    shown: String,
    sha256: [u8; 32],
}

type Cache = Mutex<Option<(Key, String)>>;

/// The last text extracted, so paging through a document does not extract it
/// again for every page. One entry, and only text, never an error.
static LAST: Cache = Mutex::new(None);

/// The text `cache` holds for `key`, or else what `extract` gives, which
/// replaces it. The cache is not locked while `extract` runs.
fn cached(
    cache: &Cache,
    key: Key,
    extract: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    let lock = || cache.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, text)) = lock().as_ref().filter(|(last, _)| *last == key) {
        return Ok(text.clone());
    }
    let text = extract()?;
    *lock() = Some((key, text.clone()));
    Ok(text)
}

fn extract(kind: Kind, data: Vec<u8>, shown: &str) -> Result<String, String> {
    match kind {
        Kind::Notebook => notebook::notebook(&data),
        Kind::Docx => ooxml::docx(&data),
        Kind::Xlsx => xlsx::xlsx(&data),
        Kind::Pptx => ooxml::pptx(&data),
        Kind::OdfText => opendoc::odf_text(&data),
        Kind::Ods => opendoc::ods(&data),
        Kind::Epub => epub::epub(&data),
        Kind::Pdf => pdf::pdf(data, shown),
    }
}

/// `lines` as text with one final newline, charged to `budget`, or `empty`
/// when none has text.
fn joined(lines: Vec<String>, empty: &str, budget: &mut Budget) -> Result<String, String> {
    budget.charge(lines.iter().map(|line| line.len() + 1).sum())?;
    if lines.iter().all(|line| line.trim().is_empty()) {
        return Err(empty.to_owned());
    }
    Ok(format!("{}\n", lines.join("\n").trim_end_matches('\n')))
}

#[cfg(test)]
mod tests;
