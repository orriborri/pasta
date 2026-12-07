//! The `files` source: Original files under approved JD ID folders on the NAS,
//! each with its Extracted text from `MarkItDown`.
//!
//! The NAS tree is only read. Each file becomes one record under its
//! NAS-relative path. A manifest in the sync state remembers each Original's
//! checksum, so a rerun extracts only what changed. An Original that is gone
//! gets a `removed` record under the same ID; its earlier versions stay in the
//! record history.

use crate::fetcher::{ready_fetch, FetchFuture, Fetcher};
use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use kb_core::{Kind, Record, Source, SyncState};
use pasta_common::vault::Vault;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tracing::warn;

/// The sync-state key of the manifest of Originals seen by the last committed fetch.
const MANIFEST_KEY: &str = "files.manifest";

/// The extensions `MarkItDown` converts. Every other file is listed as unsupported.
const SUPPORTED: [&str; 6] = ["pdf", "docx", "xlsx", "pptx", "txt", "md"];

/// The first eight bytes of an OLE compound file. Office documents that are
/// password-protected are stored in this container, not as a zip package.
const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// Turns one Original into Markdown.
pub trait Converter: Send + Sync {
    /// The Markdown text of the file at `path`.
    ///
    /// # Errors
    /// Returns an error when the file cannot be converted.
    fn to_markdown(&self, path: &Path) -> Result<String>;
}

/// How long one conversion may run before it is stopped and counted as failed.
const CONVERT_TIMEOUT: Duration = Duration::from_mins(10);

/// The converter command could not be started, so no Original can be converted.
/// This fails the whole fetch instead of marking every file `failed`, which
/// would not be retried until each file changed.
#[derive(Debug)]
pub struct ConverterUnavailable(String);

impl std::fmt::Display for ConverterUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConverterUnavailable {}

/// The `MarkItDown` CLI, run as `<command> <file>`. Its standard output is the
/// Markdown. The file is passed as an argument, never through a shell.
///
/// A run that takes longer than the timeout is killed and counts as failed.
pub struct MarkItDown {
    command: String,
    timeout: Duration,
}

impl MarkItDown {
    #[must_use]
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            timeout: CONVERT_TIMEOUT,
        }
    }

    /// The same command with another time limit per conversion.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl Converter for MarkItDown {
    fn to_markdown(&self, path: &Path) -> Result<String> {
        let mut child = Command::new(&self.command)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                anyhow::Error::new(ConverterUnavailable(format!(
                    "cannot run {}: {e}",
                    self.command
                )))
            })?;
        // Drain both pipes on their own threads so a large output cannot block the child.
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "{} timed out after {} seconds",
                    self.command,
                    self.timeout.as_secs()
                );
            }
            thread::sleep(Duration::from_millis(20));
        };
        let stdout = stdout.join().unwrap_or_default();
        let stderr = stderr.join().unwrap_or_default();
        if !status.success() {
            bail!(
                "{} failed: {}",
                self.command,
                String::from_utf8_lossy(&stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }
}

/// Reads a child's pipe to the end on its own thread.
fn drain(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

/// What became of an Original. The tag is stored in each record's tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Indexed,
    Unsupported,
    Encrypted,
    Failed,
    Removed,
}

impl Status {
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Indexed => "indexed",
            Self::Unsupported => "unsupported",
            Self::Encrypted => "encrypted",
            Self::Failed => "failed",
            Self::Removed => "removed",
        }
    }
}

/// What the manifest keeps for an Original that was present at the last fetch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ManifestEntry {
    jd_id: String,
    sha256: String,
    /// Defaults to 0 for manifests written before this field existed, so those
    /// Originals are hashed once more and then skipped.
    #[serde(default)]
    size: u64,
    modified: DateTime<Utc>,
    status: Status,
}

/// The `files` source. It reads the NAS tree at `root` and no other path.
pub struct FilesFetcher {
    root: PathBuf,
    converter: Box<dyn Converter>,
    max_bytes: Option<u64>,
}

impl FilesFetcher {
    /// A fetcher over the tree at `root`. `max_bytes` is the size above which
    /// an Original is listed as unsupported instead of converted.
    #[must_use]
    pub fn new(
        root: impl Into<PathBuf>,
        converter: impl Converter + 'static,
        max_bytes: Option<u64>,
    ) -> Self {
        Self {
            root: root.into(),
            converter: Box::new(converter),
            max_bytes,
        }
    }

    /// The records of every Original that is new, changed or removed since the
    /// manifest in `state` was saved. Unchanged Originals produce nothing.
    ///
    /// # Errors
    /// Returns an error when the root is not a directory, the `JDex` registry is
    /// missing or invalid, or the tree cannot be listed. Nothing is marked
    /// removed in those cases.
    pub fn read_records(&self, state: &SyncState) -> Result<Vec<Record>> {
        if self.root.as_os_str().is_empty() {
            warn!("files source is off: [files] root is not set");
            return Ok(vec![]);
        }
        if !self.root.is_dir() {
            bail!(
                "files root {} is not a directory; nothing was marked removed",
                self.root.display()
            );
        }
        let vault = Vault::new(&self.root);
        let approved = vault.approved_jd_ids()?;
        let previous = load_manifest(state);

        let mut manifest: BTreeMap<String, ManifestEntry> = BTreeMap::new();
        let mut records = Vec::new();
        let mut walked: HashSet<String> = HashSet::new();
        for jd_id in &approved {
            let folder = match vault.jd_folder(jd_id) {
                Ok(folder) => folder,
                Err(e) => {
                    warn!(jd_id = %jd_id, error = %e, "files: approved JD ID has no usable folder, skipped");
                    continue;
                }
            };
            walked.insert(jd_id.clone());
            for path in files_under(&folder)? {
                let Ok(owner) = vault.jd_id_of(&path) else {
                    continue;
                };
                if !approved.contains(&owner) {
                    continue;
                }
                let rel = relative_name(&self.root, &path);
                if manifest.contains_key(&rel) {
                    continue;
                }
                match self.observe(&path, &owner, previous.get(&rel)) {
                    Ok((entry, record)) => {
                        manifest.insert(rel, entry);
                        records.extend(record);
                    }
                    Err(e) if e.is::<ConverterUnavailable>() => return Err(e),
                    Err(e) => {
                        // Keep what the last fetch knew, so an unreadable file is not removed.
                        warn!(path = %path.display(), error = %e, "files: cannot read Original, kept as it was");
                        if let Some(entry) = previous.get(&rel) {
                            manifest.insert(rel, entry.clone());
                        }
                    }
                }
            }
        }

        for (rel, entry) in &previous {
            if manifest.contains_key(rel) {
                continue;
            }
            if walked.contains(&entry.jd_id) {
                records.push(removed_record(rel, entry));
            } else {
                // Its JD ID was not walked this time, so the file may still exist.
                manifest.insert(rel.clone(), entry.clone());
            }
        }

        state.set_meta(MANIFEST_KEY, &serde_json::to_string(&manifest)?)?;
        Ok(records)
    }

    /// The manifest entry for one Original, and its record when it is new or
    /// changed. An Original whose size and modified time match the last fetch
    /// is not read at all. One whose checksum matches produces no record and is
    /// not converted.
    fn observe(
        &self,
        path: &Path,
        jd_id: &str,
        previous: Option<&ManifestEntry>,
    ) -> Result<(ManifestEntry, Option<Record>)> {
        // A PDF marked encrypted before owner-password PDFs were converted gets one more try.
        let previous =
            previous.filter(|p| !(p.status == Status::Encrypted && extension_of(path) == "pdf"));
        let metadata = fs::metadata(path)?;
        let size = metadata.len();
        let modified = metadata
            .modified()
            .map_or_else(|_| Utc::now(), DateTime::<Utc>::from);
        if let Some(prev) =
            previous.filter(|p| p.jd_id == jd_id && p.size == size && p.modified == modified)
        {
            return Ok((prev.clone(), None));
        }
        let sha256 = sha256_hex(path)?;
        if let Some(prev) = previous {
            if prev.sha256 == sha256 && prev.jd_id == jd_id {
                // Same bytes under a new size or time: keep the status, remember the new stat.
                return Ok((
                    ManifestEntry {
                        size,
                        modified,
                        ..prev.clone()
                    },
                    None,
                ));
            }
        }

        let rel = relative_name(&self.root, path);
        let extension = extension_of(path);
        let (status, content) = self.extract(path, size, &extension)?;
        let entry = ManifestEntry {
            jd_id: jd_id.to_string(),
            sha256,
            size,
            modified,
            status,
        };
        let record = Record {
            id: Record::make_id(Source::Files, &rel),
            source: Source::Files,
            kind: Kind::Doc,
            title: rel.clone(),
            content,
            author: String::new(),
            participants: vec![],
            created_at: modified,
            updated_at: modified,
            url: rel,
            thread_id: jd_id.to_string(),
            entities: vec![],
            tags: tags_for(jd_id, status, &entry.sha256, &extension),
        };
        Ok((entry, Some(record)))
    }

    /// The status and the text of an Original that is not yet known. A failed
    /// conversion is a status, not an error, so the rest of the run goes on.
    fn extract(&self, path: &Path, size: u64, extension: &str) -> Result<(Status, String)> {
        if extension.is_empty() {
            return Ok((
                Status::Unsupported,
                "Not indexed: unsupported, no file extension".to_string(),
            ));
        }
        if !SUPPORTED.contains(&extension) {
            return Ok((
                Status::Unsupported,
                format!("Not indexed: unsupported type .{extension}"),
            ));
        }
        if self.max_bytes.is_some_and(|max| size > max) {
            let max = self.max_bytes.unwrap_or_default();
            return Ok((
                Status::Unsupported,
                format!("Not indexed: unsupported, larger than the {max}-byte limit"),
            ));
        }
        // A PDF with `/Encrypt` may only have an owner password, so it is converted
        // and counted as encrypted only if that fails. Office files are not tried.
        let encrypted = is_encrypted(path, extension)?;
        if encrypted && extension != "pdf" {
            return Ok(encrypted_status());
        }
        match self.converter.to_markdown(path) {
            Ok(markdown) => Ok((Status::Indexed, markdown)),
            Err(e) if e.is::<ConverterUnavailable>() => Err(e),
            Err(_) if encrypted => Ok(encrypted_status()),
            Err(e) => Ok((
                Status::Failed,
                format!("Not indexed: conversion failed: {e:#}"),
            )),
        }
    }
}

impl Fetcher for FilesFetcher {
    fn fetch<'a>(&'a self, state: &'a SyncState) -> FetchFuture<'a> {
        ready_fetch(self.read_records(state))
    }
}

/// The manifest saved by the last committed fetch. A manifest that cannot be
/// read is dropped, so every Original is read again.
fn load_manifest(state: &SyncState) -> BTreeMap<String, ManifestEntry> {
    let Some(text) = state.meta(MANIFEST_KEY) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&text).unwrap_or_else(|e| {
        warn!(error = %e, "files manifest unreadable; every Original is read again");
        BTreeMap::new()
    })
}

/// The record that marks an Original as removed. It keeps the ID, so the
/// earlier versions stay in the record history.
fn removed_record(rel: &str, entry: &ManifestEntry) -> Record {
    Record {
        id: Record::make_id(Source::Files, rel),
        source: Source::Files,
        kind: Kind::Doc,
        title: rel.to_string(),
        content: String::new(),
        author: String::new(),
        participants: vec![],
        created_at: entry.modified,
        updated_at: Utc::now(),
        url: rel.to_string(),
        thread_id: entry.jd_id.clone(),
        entities: vec![],
        tags: tags_for(
            &entry.jd_id,
            Status::Removed,
            &entry.sha256,
            &extension_of(Path::new(rel)),
        ),
    }
}

fn tags_for(jd_id: &str, status: Status, sha256: &str, extension: &str) -> Vec<String> {
    vec![
        format!("jd:{jd_id}"),
        format!("status:{}", status.tag()),
        format!("sha256:{sha256}"),
        format!("media:{}", media_type(extension)),
    ]
}

/// The regular files under `dir`, sorted by name. Hidden names, `@` folders
/// such as Synology's `@eaDir`, Office lock files and symbolic links are left
/// out, so nothing is read through a link.
fn files_under(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    let mut files = Vec::new();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(['.', '@']) || name.starts_with("~$") {
            continue;
        }
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            files.extend(files_under(&entry.path())?);
        } else if file_type.is_file() {
            files.push(entry.path());
        }
    }
    Ok(files)
}

/// The NAS-relative path of `path`, with `/` separators.
fn relative_name(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The lower-cased extension of `path`, or an empty string.
fn extension_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn media_type(extension: &str) -> &'static str {
    match extension {
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        _ => "application/octet-stream",
    }
}

/// The SHA-256 of the file's bytes, read in chunks.
fn sha256_hex(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn encrypted_status() -> (Status, String) {
    (
        Status::Encrypted,
        "Not indexed: encrypted or password-protected".to_string(),
    )
}

/// Whether the file looks encrypted. A PDF counts when it has an `/Encrypt`
/// entry, which only means it may need a password; `extract` still tries to
/// convert it. An Office file counts when it is an OLE container, which is how
/// Office stores a password-protected document. This is a byte-level check,
/// so an unencrypted PDF that mentions `/Encrypt` is flagged too.
fn is_encrypted(path: &Path, extension: &str) -> Result<bool> {
    match extension {
        "pdf" => Ok(contains_bytes(path, b"/Encrypt")?),
        "docx" | "xlsx" | "pptx" => {
            let mut head = Vec::with_capacity(OLE_MAGIC.len());
            File::open(path)?
                .take(OLE_MAGIC.len() as u64)
                .read_to_end(&mut head)?;
            Ok(head == OLE_MAGIC)
        }
        _ => Ok(false),
    }
}

/// Whether `needle` occurs in the file. The file is read in chunks, and each
/// chunk keeps the last `needle.len() - 1` bytes so a match across a boundary is found.
fn contains_bytes(path: &Path, needle: &[u8]) -> std::io::Result<bool> {
    let mut file = File::open(path)?;
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut carry: Vec<u8> = Vec::new();
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(false);
        }
        let mut window = std::mem::take(&mut carry);
        window.extend_from_slice(&buffer[..read]);
        if window.windows(needle.len()).any(|w| w == needle) {
            return Ok(true);
        }
        let keep = needle.len().saturating_sub(1).min(window.len());
        carry = window[window.len() - keep..].to_vec();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_core::KbConfig;
    use std::sync::{Arc, Mutex};

    /// A converter that records each file name it is asked to convert. Names
    /// starting with `broken` fail, as a real converter might.
    #[derive(Clone, Default)]
    struct FakeConverter {
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl FakeConverter {
        fn converted(&self) -> Vec<String> {
            let mut names = self.calls.lock().unwrap().clone();
            names.sort();
            names
        }
    }

    impl Converter for FakeConverter {
        fn to_markdown(&self, path: &Path) -> Result<String> {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            self.calls.lock().unwrap().push(name.clone());
            if name.starts_with("broken") {
                bail!("fake converter refused {name}");
            }
            Ok(format!("# Converted {name}\n\nextracted body"))
        }
    }

    const REGISTRY: &str = r#"{"entries":[
        {"jd_id":"00.01","label":"Intake","state":"management","role":"intake"},
        {"jd_id":"41.13","label":"Notes","state":"approved"},
        {"jd_id":"41.14","label":"Pilot","state":"proposed"}
    ]}"#;

    fn write(root: &Path, rel: &str, bytes: &[u8]) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    /// A NAS tree with one approved JD ID folder, one proposed folder and a
    /// loose file at the top, plus a hidden file in the approved folder.
    fn nas_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "jdex-registry.json", REGISTRY.as_bytes());
        let notes = "41-49 Work/41 Training/41.13 Notes";
        write(root, &format!("{notes}/report.txt"), b"quarterly plan");
        write(root, &format!("{notes}/old.md"), b"# to be deleted");
        write(root, &format!("{notes}/sub/deep.md"), b"# nested");
        write(root, &format!("{notes}/photo.jpg"), b"\xFF\xD8\xFF");
        write(root, &format!("{notes}/broken.docx"), b"PK\x03\x04 bad zip");
        write(
            root,
            &format!("{notes}/locked.docx"),
            &[&OLE_MAGIC[..], &b"rest"[..]].concat(),
        );
        write(
            root,
            &format!("{notes}/secret.pdf"),
            b"%PDF-1.7 trailer << /Encrypt 5 0 R >>",
        );
        write(root, &format!("{notes}/.hidden.txt"), b"hidden");
        write(
            root,
            "41-49 Work/41 Training/41.14 Pilot/plan.txt",
            b"not approved",
        );
        write(root, "loose.txt", b"outside every JD ID folder");
        dir
    }

    fn fetcher(root: &Path, converter: &FakeConverter, max_bytes: Option<u64>) -> FilesFetcher {
        FilesFetcher::new(root, converter.clone(), max_bytes)
    }

    fn state(dir: &Path) -> SyncState {
        SyncState::open(&KbConfig {
            data_dir: dir.join("kb"),
        })
        .unwrap()
    }

    fn status_of(record: &Record) -> &str {
        record
            .tags
            .iter()
            .find_map(|tag| tag.strip_prefix("status:"))
            .unwrap()
    }

    fn by_title<'a>(records: &'a [Record], suffix: &str) -> &'a Record {
        records
            .iter()
            .find(|r| r.title.ends_with(suffix))
            .unwrap_or_else(|| panic!("no record for {suffix}"))
    }

    #[test]
    fn approved_originals_get_their_status_and_jd_id() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let records = fetcher(tree.path(), &converter, None)
            .read_records(&state(db.path()))
            .unwrap();

        let mut found: Vec<(String, &str)> = records
            .iter()
            .map(|r| (r.title.clone(), status_of(r)))
            .collect();
        found.sort();
        let notes = "41-49 Work/41 Training/41.13 Notes";
        let expected: Vec<(String, &str)> = vec![
            (format!("{notes}/broken.docx"), "failed"),
            (format!("{notes}/locked.docx"), "encrypted"),
            (format!("{notes}/old.md"), "indexed"),
            (format!("{notes}/photo.jpg"), "unsupported"),
            (format!("{notes}/report.txt"), "indexed"),
            (format!("{notes}/secret.pdf"), "indexed"),
            (format!("{notes}/sub/deep.md"), "indexed"),
        ];
        assert_eq!(found, expected);

        let report = by_title(&records, "report.txt");
        assert_eq!(report.source, Source::Files);
        assert_eq!(
            report.id,
            "files-41-49 Work/41 Training/41.13 Notes/report.txt"
        );
        assert_eq!(report.thread_id, "41.13");
        assert!(report.tags.contains(&"jd:41.13".to_string()));
        assert!(report.tags.iter().any(|t| t.starts_with("sha256:")));
        assert!(report.tags.contains(&"media:text/plain".to_string()));
        assert!(report.content.contains("# Converted report.txt"));
        assert!(by_title(&records, "broken.docx")
            .content
            .starts_with("Not indexed: conversion failed"));
        assert!(by_title(&records, "photo.jpg")
            .content
            .starts_with("Not indexed: unsupported"));
        assert!(by_title(&records, "secret.pdf")
            .content
            .starts_with("# Converted secret.pdf"));
        assert_eq!(
            converter.converted(),
            [
                "broken.docx",
                "deep.md",
                "old.md",
                "report.txt",
                "secret.pdf"
            ]
        );
    }

    #[test]
    fn owner_password_pdf_is_encrypted_only_when_conversion_fails() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "jdex-registry.json", REGISTRY.as_bytes());
        let notes = "41-49 Work/41 Training/41.13 Notes";
        let pdf = b"%PDF-1.7 trailer << /Encrypt 5 0 R >>";
        write(dir.path(), &format!("{notes}/broken-locked.pdf"), pdf);
        let db = tempfile::tempdir().unwrap();

        let records = fetcher(dir.path(), &FakeConverter::default(), None)
            .read_records(&state(db.path()))
            .unwrap();

        let locked = by_title(&records, "broken-locked.pdf");
        assert_eq!(status_of(locked), "encrypted");
        assert!(locked.content.starts_with("Not indexed: encrypted"));
    }

    #[test]
    fn pdf_marked_encrypted_by_an_older_fetch_is_converted_again() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let state = state(db.path());
        let fetch = fetcher(tree.path(), &converter, None);
        fetch.read_records(&state).unwrap();
        let mut manifest = load_manifest(&state);
        for entry in manifest.values_mut() {
            entry.status = Status::Encrypted;
        }
        state
            .set_meta(MANIFEST_KEY, &serde_json::to_string(&manifest).unwrap())
            .unwrap();

        let records = fetch.read_records(&state).unwrap();

        let titles: Vec<&str> = records.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["41-49 Work/41 Training/41.13 Notes/secret.pdf"]);
        assert_eq!(status_of(&records[0]), "indexed");
    }

    #[test]
    fn unchanged_size_and_time_skip_reading_the_file() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let state = state(db.path());
        let fetch = fetcher(tree.path(), &converter, None);
        fetch.read_records(&state).unwrap();
        let path = tree
            .path()
            .join("41-49 Work/41 Training/41.13 Notes/report.txt");
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        // Same length and time, different bytes: a read would notice the change.
        fs::write(&path, b"quarterly PLAN").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();

        let records = fetch.read_records(&state).unwrap();

        assert!(records.is_empty());
        assert_eq!(converter.converted().len(), 5);
    }

    #[test]
    fn changed_modified_time_is_hashed_and_reindexed_when_content_changed() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let state = state(db.path());
        let fetch = fetcher(tree.path(), &converter, None);
        fetch.read_records(&state).unwrap();
        let path = tree
            .path()
            .join("41-49 Work/41 Training/41.13 Notes/report.txt");
        let later = fs::metadata(&path).unwrap().modified().unwrap() + Duration::from_hours(1);
        fs::write(&path, b"quarterly PLAN").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();

        let records = fetch.read_records(&state).unwrap();

        assert_eq!(records.len(), 1);
        assert!(records[0].title.ends_with("report.txt"));
        assert_eq!(converter.converted().len(), 6);
    }

    #[test]
    fn originals_outside_approved_jd_folders_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "jdex-registry.json", REGISTRY.as_bytes());
        write(
            dir.path(),
            "41-49 Work/41 Training/41.14 Pilot/plan.txt",
            b"proposed",
        );
        write(dir.path(), "loose.txt", b"loose");
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();

        let records = fetcher(dir.path(), &converter, None)
            .read_records(&state(db.path()))
            .unwrap();

        assert!(records.is_empty());
        assert!(converter.converted().is_empty());
    }

    #[test]
    fn rerun_without_changes_extracts_nothing_again() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let state = state(db.path());
        let fetch = fetcher(tree.path(), &converter, None);
        assert_eq!(fetch.read_records(&state).unwrap().len(), 7);
        let calls_after_first_run = converter.converted().len();

        let second = fetch.read_records(&state).unwrap();

        assert!(second.is_empty());
        assert_eq!(converter.converted().len(), calls_after_first_run);
    }

    #[test]
    fn changed_original_is_extracted_again() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let state = state(db.path());
        let fetch = fetcher(tree.path(), &converter, None);
        fetch.read_records(&state).unwrap();
        let notes = tree.path().join("41-49 Work/41 Training/41.13 Notes");
        fs::write(notes.join("report.txt"), b"revised plan").unwrap();

        let records = fetch.read_records(&state).unwrap();

        assert_eq!(records.len(), 1);
        assert!(records[0].title.ends_with("report.txt"));
        assert_eq!(status_of(&records[0]), "indexed");
        assert_eq!(
            converter
                .converted()
                .iter()
                .filter(|n| *n == "report.txt")
                .count(),
            2
        );
    }

    #[test]
    fn deleted_original_is_marked_removed_under_the_same_id() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let state = state(db.path());
        let fetch = fetcher(tree.path(), &converter, None);
        let first = fetch.read_records(&state).unwrap();
        let original = by_title(&first, "old.md").id.clone();
        fs::remove_file(
            tree.path()
                .join("41-49 Work/41 Training/41.13 Notes/old.md"),
        )
        .unwrap();

        let records = fetch.read_records(&state).unwrap();

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, original);
        assert_eq!(status_of(&records[0]), "removed");
        assert!(records[0].content.is_empty());
        assert_eq!(
            converter
                .converted()
                .iter()
                .filter(|n| *n == "old.md")
                .count(),
            1
        );
    }

    #[test]
    fn size_limit_lists_large_originals_as_unsupported() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();

        let records = fetcher(tree.path(), &converter, Some(5))
            .read_records(&state(db.path()))
            .unwrap();

        let report = by_title(&records, "report.txt");
        assert_eq!(status_of(report), "unsupported");
        assert!(report.content.contains("larger than the 5-byte limit"));
        assert!(!converter.converted().contains(&"report.txt".to_string()));
    }

    #[test]
    fn reading_never_writes_to_the_tree() {
        fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
            let mut out = vec![];
            let mut stack = vec![root.to_path_buf()];
            while let Some(dir) = stack.pop() {
                for entry in fs::read_dir(&dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        stack.push(path);
                    } else {
                        out.push((path.clone(), fs::read(&path).unwrap()));
                    }
                }
            }
            out.sort();
            out
        }
        let tree = nas_tree();
        let before = snapshot(tree.path());
        let db = tempfile::tempdir().unwrap();

        fetcher(tree.path(), &FakeConverter::default(), None)
            .read_records(&state(db.path()))
            .unwrap();

        assert_eq!(snapshot(tree.path()), before);
    }

    #[test]
    fn unreadable_registry_is_an_error_and_marks_nothing_removed() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let state = state(db.path());
        let fetch = fetcher(tree.path(), &converter, None);
        fetch.read_records(&state).unwrap();
        let registry = tree.path().join("jdex-registry.json");
        fs::remove_file(&registry).unwrap();

        assert!(fetch.read_records(&state).is_err());

        fs::write(&registry, REGISTRY).unwrap();
        assert!(fetch.read_records(&state).unwrap().is_empty());
    }

    #[test]
    fn missing_root_is_an_error_and_an_empty_root_turns_the_source_off() {
        let db = tempfile::tempdir().unwrap();
        let state = state(db.path());
        let converter = FakeConverter::default();
        let missing = db.path().join("not-mounted");

        assert!(fetcher(&missing, &converter, None)
            .read_records(&state)
            .is_err());
        assert!(fetcher(Path::new(""), &converter, None)
            .read_records(&state)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn records_are_remembered_only_once_the_fetch_is_committed() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let config = KbConfig {
            data_dir: db.path().join("kb"),
        };
        let staged = SyncState::open_staged(&config).unwrap();
        let fetch = fetcher(tree.path(), &converter, None);
        assert_eq!(fetch.read_records(&staged).unwrap().len(), 7);
        // The fetch was abandoned before commit, so nothing is remembered.

        let next = SyncState::open(&config).unwrap();
        assert_eq!(fetch.read_records(&next).unwrap().len(), 7);
    }

    #[test]
    fn committed_fetch_is_remembered_so_the_rerun_is_empty() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let config = KbConfig {
            data_dir: db.path().join("kb"),
        };
        let staged = SyncState::open_staged(&config).unwrap();
        let fetch = fetcher(tree.path(), &converter, None);
        assert_eq!(fetch.read_records(&staged).unwrap().len(), 7);
        staged.commit_windows().unwrap();

        let next = SyncState::open(&config).unwrap();
        assert!(fetch.read_records(&next).unwrap().is_empty());
    }

    #[test]
    fn unreadable_manifest_is_rebuilt_from_the_originals() {
        let tree = nas_tree();
        let converter = FakeConverter::default();
        let db = tempfile::tempdir().unwrap();
        let state = state(db.path());
        state.set_meta(MANIFEST_KEY, "not json").unwrap();

        let records = fetcher(tree.path(), &converter, None)
            .read_records(&state)
            .unwrap();

        assert_eq!(records.len(), 7);
    }

    #[test]
    fn markitdown_command_gets_the_file_and_its_stdout_is_the_markdown() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-markitdown");
        fs::write(&script, "#!/bin/sh\necho \"# from $1\"\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let file = dir.path().join("note.txt");
        fs::write(&file, b"x").unwrap();

        let markdown = MarkItDown::new(script.to_string_lossy())
            .to_markdown(&file)
            .unwrap();

        assert_eq!(markdown.trim(), format!("# from {}", file.display()));
    }

    #[test]
    fn markitdown_failure_carries_its_stderr() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("failing-markitdown");
        fs::write(&script, "#!/bin/sh\necho 'bad input' >&2\nexit 3\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let file = dir.path().join("note.txt");
        fs::write(&file, b"x").unwrap();

        let error = MarkItDown::new(script.to_string_lossy())
            .to_markdown(&file)
            .unwrap_err();

        assert!(error.to_string().contains("bad input"));
    }

    #[test]
    fn hung_markitdown_is_stopped_and_counts_as_failed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("hung-markitdown");
        fs::write(&script, "#!/bin/sh\nexec sleep 30\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let file = dir.path().join("note.txt");
        fs::write(&file, b"x").unwrap();

        let started = Instant::now();
        let error = MarkItDown::new(script.to_string_lossy())
            .with_timeout(Duration::from_millis(200))
            .to_markdown(&file)
            .unwrap_err();

        assert!(error.to_string().contains("timed out"));
        assert!(!error.is::<ConverterUnavailable>());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A missing converter fails the fetch and remembers nothing, so the
    /// Originals are converted once it is installed rather than left `failed`.
    #[test]
    fn missing_markitdown_fails_the_fetch_and_marks_nothing_failed() {
        let tree = nas_tree();
        let db = tempfile::tempdir().unwrap();
        let state = state(db.path());
        let missing = db.path().join("no-such-markitdown");

        let error = FilesFetcher::new(
            tree.path(),
            MarkItDown::new(missing.to_string_lossy()),
            None,
        )
        .read_records(&state)
        .unwrap_err();
        assert!(error.is::<ConverterUnavailable>());

        let converter = FakeConverter::default();
        let records = fetcher(tree.path(), &converter, None)
            .read_records(&state)
            .unwrap();
        assert_eq!(status_of(by_title(&records, "report.txt")), "indexed");
    }

    #[test]
    fn encrypted_pdf_detection_finds_the_key_past_the_first_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big.pdf");
        let mut bytes = vec![b' '; 200_000];
        bytes.extend_from_slice(b"/Encrypt 4 0 R");
        fs::write(&file, &bytes).unwrap();
        assert!(is_encrypted(&file, "pdf").unwrap());

        fs::write(&file, b"%PDF-1.4 plain").unwrap();
        assert!(!is_encrypted(&file, "pdf").unwrap());
    }
}
