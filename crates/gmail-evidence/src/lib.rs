//! The retained Gmail evidence format: one manifest per message under `messages/`,
//! attachment bytes under `blobs/`, and the evidence directory that holds them.
//! `kb-fetchers` writes this format and `pasta-assistant` reads it, so both go through
//! this crate. It does not depend on the `kb-*` crates or `pasta-common`.

use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Manifest version written and accepted by this crate.
pub const FORMAT_VERSION: u8 = 1;
/// Schema tag of the message snapshot stored inside a manifest.
pub const SCHEMA: &str = "pasta.gmail.evidence.v1";
/// Environment variable that names the evidence directory.
pub const EVIDENCE_DIR_ENV: &str = "PASTA_GMAIL_EVIDENCE_DIR";
const MESSAGE_PREFIX: &str = "gmail-message-";

/// Finds the evidence directory.
///
/// Order: `explicit`, then `PASTA_GMAIL_EVIDENCE_DIR`, then `configured`. Empty paths
/// count as unset. `configured` runs only when the first two are unset, so a caller's
/// configuration is not read when it is not needed.
#[must_use]
pub fn resolve_evidence_dir(
    explicit: Option<&Path>,
    configured: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    explicit
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os(EVIDENCE_DIR_ENV)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| configured().filter(|path| !path.as_os_str().is_empty()))
}

/// A stored file: its SHA-256 and size in bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blob {
    pub sha256: String,
    pub size: u64,
}

/// Links one MIME part of a message to the blob holding its bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentReference {
    pub part_path: String,
    pub blob: Blob,
}

/// One message's manifest.
///
/// `M` is the message record the writer stores; readers that only need the identity
/// fields use [`MessageEntry`]. Every manifest the writer has published lists its
/// attachments, even when there are none, so a manifest without the list is rejected
/// rather than replayed as a message with no attachments.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest<M> {
    pub version: u8,
    pub message: M,
    pub attachments: Vec<AttachmentReference>,
}

/// The identity fields of a stored message record. Other fields are ignored.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageEntry {
    pub id: String,
    pub source: String,
    pub kind: String,
    pub content: String,
}

/// A verified retained Gmail message: the account and message it belongs to, and the
/// full Gmail API message as it was fetched.
#[derive(Clone, Debug, Deserialize)]
pub struct RetainedMessage {
    pub schema: String,
    pub account: String,
    pub message_id: String,
    pub full_message: Value,
}

/// The record ID of a message whose snapshot is `content`: `gmail-message-<sha256>`.
#[must_use]
pub fn message_record_id(content: &str) -> String {
    format!("{MESSAGE_PREFIX}{}", checksum(content.as_bytes()))
}

/// Lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn checksum(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The version of one Gmail message: a checksum of its full payload without the fields
/// that change when only labels or history move. Fails unless the payload is that message.
/// # Errors
/// Returns an error if `full` is not the message `expected_id` or has no payload.
pub fn message_version(full: &Value, expected_id: &str) -> Result<String> {
    let mut message = full["message"]
        .as_object()
        .context("missing full Gmail message")?
        .clone();
    if message.get("id").and_then(Value::as_str) != Some(expected_id)
        || !message.get("payload").is_some_and(Value::is_object)
    {
        bail!("wrong/incomplete Gmail message");
    }
    message.remove("labelIds");
    message.remove("historyId");
    Ok(checksum(&serde_json::to_vec(&message)?))
}

/// Reads one retained message and checks its identity, version, checksum and schema.
/// # Errors
/// Rejects a record ID that is not `gmail-message-<64 hex>`, a relative evidence directory,
/// a missing or unreadable manifest, and any manifest whose version, identity, source,
/// kind or content checksum does not match.
pub fn read_retained_message(evidence_dir: &Path, record_id: &str) -> Result<RetainedMessage> {
    let digest = record_id
        .strip_prefix(MESSAGE_PREFIX)
        .context("expected retained Gmail message record ID")?;
    if digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || !evidence_dir.is_absolute()
    {
        bail!("invalid retained Gmail evidence reference or root");
    }
    let manifest: Manifest<MessageEntry> = serde_json::from_slice(&fs::read(
        messages_dir(evidence_dir).join(format!("{record_id}.json")),
    )?)?;
    if manifest.version != FORMAT_VERSION
        || manifest.message.id != record_id
        || manifest.message.source != "gmail"
        || manifest.message.kind != "message"
        || checksum(manifest.message.content.as_bytes()) != digest
    {
        bail!("retained message identity/checksum mismatch");
    }
    let message: RetainedMessage = serde_json::from_str(&manifest.message.content)?;
    if message.schema != SCHEMA {
        bail!("unsupported retained Gmail evidence schema");
    }
    Ok(message)
}

/// Record IDs of every retained message under `evidence_dir`, sorted, so cursors mean the
/// same thing on every run. Reads only; a missing `messages/` directory is an error.
/// # Errors
/// Returns an error if the messages directory cannot be read or a file name is not UTF-8.
pub fn retained_message_ids(evidence_dir: &Path) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for entry in fs::read_dir(messages_dir(evidence_dir))
        .context("retained Gmail evidence directory is unreadable")?
    {
        let name = entry?.file_name();
        let name = name
            .to_str()
            .context("retained evidence file name is not UTF-8")?;
        if let Some(id) = name
            .strip_suffix(".json")
            .filter(|id| id.starts_with(MESSAGE_PREFIX))
        {
            ids.push(id.to_string());
        }
    }
    ids.sort();
    Ok(ids)
}

/// Every manifest file under `root/messages/`, sorted. An absent directory has none.
/// # Errors
/// Returns an error if the directory exists but cannot be read.
pub fn manifest_paths(root: &Path) -> Result<Vec<PathBuf>> {
    let directory = messages_dir(root);
    if !directory.exists() {
        return Ok(vec![]);
    }
    let mut paths = fs::read_dir(directory)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.retain(|path| path.extension().is_some_and(|ext| ext == "json"));
    paths.sort();
    Ok(paths)
}

/// Creates the layout under `root` (`blobs/`, `receipts/`, `messages/`, `pending/`),
/// durably. Only the writer calls this; readers never create files.
/// # Errors
/// Rejects a relative `root` and returns any filesystem error.
pub fn create_layout(root: &Path) -> Result<()> {
    if !root.is_absolute() {
        bail!("Gmail evidence directory must be an absolute local storage path");
    }
    for directory in ["blobs", "receipts", "messages", "pending"] {
        create_directory_durable(&root.join(directory))?;
    }
    Ok(())
}

/// Path of a blob under `root`, after checking that its checksum is well formed.
/// # Errors
/// Rejects a checksum that is not 64 lowercase hex digits.
pub fn blob_path(root: &Path, blob: &Blob) -> Result<PathBuf> {
    validate_digest(&blob.sha256)?;
    Ok(root.join("blobs").join(&blob.sha256))
}

/// Checks a stored blob against its recorded checksum and size.
/// # Errors
/// Returns an error if the blob is missing, not a regular file, or does not match.
pub fn verify_blob(root: &Path, blob: &Blob) -> Result<PathBuf> {
    let path = blob_path(root, blob)?;
    let actual = fingerprint(&path)?;
    if actual.sha256 != blob.sha256 || actual.size != blob.size {
        bail!("retained Gmail attachment failed checksum/size verification");
    }
    Ok(path)
}

/// Checksum and size of a regular file, read in full.
/// # Errors
/// Returns an error for a symlink or other non-regular file, or on a read failure.
pub fn fingerprint(path: &Path) -> Result<Blob> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        bail!("Gmail evidence blob is not a regular file");
    }
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 16384];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        size += count as u64;
    }
    Ok(Blob {
        sha256: format!("{:x}", hash.finalize()),
        size,
    })
}

/// Writes a manifest as `root/messages/<record_id>.json`. Publishing the same bytes again
/// is a no-op; different bytes under the same name are refused.
/// # Errors
/// Returns an error on a conflicting existing file or any filesystem failure.
pub fn publish_manifest<M: Serialize>(
    root: &Path,
    record_id: &str,
    manifest: &Manifest<M>,
) -> Result<()> {
    publish_json(
        &messages_dir(root).join(format!("{record_id}.json")),
        manifest,
    )
}

/// Reads a manifest file.
/// # Errors
/// Returns an error if the file is unreadable or is not a valid manifest of type `M`.
pub fn read_manifest<M: DeserializeOwned>(path: &Path) -> Result<Manifest<M>> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// Writes `value` as JSON at `path`, atomically and durably. Identical bytes already at
/// `path` are accepted; any other bytes there are an error.
/// # Errors
/// Returns an error on a conflicting existing file or any filesystem failure.
pub fn publish_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if path.exists() {
        if fs::read(path)? != bytes {
            bail!("conflicting immutable Gmail evidence manifest/receipt");
        }
        return sync_directory(path.parent().context("missing evidence directory")?);
    }
    let parent = path.parent().context("missing evidence directory")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(path) {
        Ok(_) => sync_directory(parent),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            if fs::read(path)? != bytes {
                bail!("concurrent conflicting Gmail evidence write");
            }
            sync_directory(parent)
        }
        Err(error) => Err(error.error.into()),
    }
}

/// Flushes a directory entry to disk. A no-op off Unix.
/// # Errors
/// Returns an error if the directory cannot be opened or synced.
pub fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn messages_dir(root: &Path) -> PathBuf {
    root.join("messages")
}

fn validate_digest(value: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        bail!("invalid Gmail blob checksum");
    }
    Ok(())
}

fn create_directory_durable(path: &Path) -> Result<()> {
    if !path.is_dir() {
        let parent = path
            .parent()
            .context("missing evidence directory ancestor")?;
        create_directory_durable(parent)?;
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => {}
            Err(error) => return Err(error.into()),
        }
    }
    sync_directory(path)?;
    if let Some(parent) = path.parent() {
        sync_directory(parent)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
