//! Cloud folder listings and reviewed folder-to-`JD ID` mappings.
//!
//! File-by-file proposals for files no whole-folder mapping covers live in
//! `folder_mappings::files`. Proposals are stored with a digest; only an operator
//! approves one. Nothing is copied here.
use crate::{Registry, Store};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

mod files;
mod migration;
mod rclone;
pub use files::{FileEvent, FileProposal, FileRequest};
pub use migration::FolderVerification;
pub use rclone::Rclone;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FolderRequest {
    pub request_key: String,
    /// Configured rclone remote name, without the trailing colon.
    pub remote: String,
    /// Folder path relative to the remote root, such as `Photos/2019`.
    pub path: String,
    /// Exact `JDex` registry ID; mutually exclusive with `intake`.
    #[serde(default)]
    pub jd_id: Option<String>,
    /// Route to the registry's intake role holder; mutually exclusive with `jd_id`.
    #[serde(default)]
    pub intake: bool,
    /// File by file: the folder takes no whole-folder copy, and its files get their
    /// own proposals. Takes no `jd_id` or `intake`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub mixed: bool,
    pub rationale: String,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes fields by reference.
const fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderTarget {
    pub jd_id: String,
    pub label: String,
    pub state: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FolderPlan {
    pub request: FolderRequest,
    pub registry_hash: String,
    /// The JD ID the whole folder copies into; absent for a mixed folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<FolderTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderState {
    Preview,
    Approved,
    Rejected,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FolderMapping {
    pub id: String,
    pub digest: String,
    pub state: FolderState,
    pub plan: FolderPlan,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FolderScan {
    pub id: i64,
    pub remote: String,
    pub scanned_at: String,
    pub folder_count: usize,
    /// Files recorded by this scan: every file the listing names.
    pub file_count: usize,
}

/// A file recorded by the latest scan of a remote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannedFile {
    pub path: String,
    /// Bytes, or `None` when the provider reports no size (Google-native files).
    pub size: Option<i64>,
    pub modified_at: Option<String>,
}

/// One entry of an `rclone lsjson -R` listing, normalised.
struct ListedFile {
    path: String,
    size: Option<i64>,
    modified_at: Option<String>,
}

struct Listing {
    folders: Vec<String>,
    files: Vec<ListedFile>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FolderEvent {
    pub mapping_id: Option<String>,
    pub scan_id: Option<i64>,
    pub event: String,
    pub occurred_at: String,
    pub detail: String,
}

impl Store {
    fn folder_schema(&self) -> Result<()> {
        self.0.execute_batch(
            "CREATE TABLE IF NOT EXISTS folder_scans (
          id INTEGER PRIMARY KEY, remote TEXT NOT NULL, scanned_at TEXT NOT NULL,
          folder_count INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS folder_tree (
          scan_id INTEGER NOT NULL REFERENCES folder_scans(id), path TEXT NOT NULL,
          PRIMARY KEY(scan_id, path));
          CREATE TABLE IF NOT EXISTS folder_files (
          scan_id INTEGER NOT NULL REFERENCES folder_scans(id), path TEXT NOT NULL,
          size INTEGER, modified_at TEXT, PRIMARY KEY(scan_id, path));
          CREATE TABLE IF NOT EXISTS folder_mappings (
          id TEXT PRIMARY KEY, request_key TEXT UNIQUE NOT NULL, remote TEXT NOT NULL,
          path TEXT NOT NULL, input TEXT NOT NULL, digest TEXT NOT NULL, plan TEXT NOT NULL,
          state TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS folder_events (
          id INTEGER PRIMARY KEY, mapping_id TEXT REFERENCES folder_mappings(id),
          scan_id INTEGER REFERENCES folder_scans(id), event TEXT NOT NULL,
          occurred_at TEXT NOT NULL, detail TEXT NOT NULL,
          CHECK ((mapping_id IS NULL) <> (scan_id IS NULL)));",
        )?;
        Ok(())
    }

    /// Read paths never create tables: a store without folder tables is simply empty.
    fn folder_tables_exist(&self) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='folder_mappings')",
            [],
            |row| row.get(0),
        )?)
    }

    /// List one remote with `rclone lsjson -R`, recording an immutable snapshot of its
    /// folders and files. Every file is recorded, even under an approved whole-folder
    /// mapping, because a file proposal takes precedence over its folder's mapping and
    /// folders can be approved after the scan. A failed or unstartable listing records
    /// nothing. Recording a scan drops the file rows of older scans of the same remote
    /// that no approved file proposal refers to (see `prune_file_rows`).
    /// # Errors
    /// Rejects invalid remote names, failed or timed-out listings, and malformed output.
    pub async fn scan_folders(&mut self, remote: &str, rclone: &Rclone) -> Result<FolderScan> {
        valid_remote(remote)?;
        self.folder_schema()?;
        let listing = parse_lsjson(&rclone.list_tree(remote).await?)?;
        let scanned_at = Utc::now().to_rfc3339();
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO folder_scans(remote,scanned_at,folder_count) VALUES (?1,?2,?3)",
            params![remote, scanned_at, i64::try_from(listing.folders.len())?],
        )?;
        let id = tx.last_insert_rowid();
        for path in &listing.folders {
            tx.execute(
                "INSERT INTO folder_tree(scan_id,path) VALUES (?1,?2)",
                params![id, path],
            )?;
        }
        {
            let mut insert = tx.prepare(
                "INSERT INTO folder_files(scan_id,path,size,modified_at) VALUES (?1,?2,?3,?4)",
            )?;
            for file in &listing.files {
                insert.execute(params![id, file.path, file.size, file.modified_at])?;
            }
        }
        prune_file_rows(&tx, remote, id)?;
        record_event(
            &tx,
            None,
            Some(id),
            "scan",
            &format!(
                "{} folders, {} files",
                listing.folders.len(),
                listing.files.len()
            ),
        )?;
        tx.commit()?;
        Ok(FolderScan {
            id,
            remote: remote.into(),
            scanned_at,
            folder_count: listing.folders.len(),
            file_count: listing.files.len(),
        })
    }

    /// Folder paths from the latest scan of a remote, sorted.
    /// # Errors
    /// Returns database errors.
    pub fn folder_tree(&self, remote: &str) -> Result<Vec<String>> {
        if !self.folder_tables_exist()? {
            return Ok(vec![]);
        }
        let Some(scan_id) = self.latest_scan_id(remote)? else {
            return Ok(vec![]);
        };
        let mut query = self
            .0
            .prepare("SELECT path FROM folder_tree WHERE scan_id=?1 ORDER BY path")?;
        let paths = query
            .query_map([scan_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(paths)
    }

    /// Files recorded by the latest scan of a remote, sorted by path.
    /// # Errors
    /// Returns database errors.
    pub fn scanned_files(&self, remote: &str) -> Result<Vec<ScannedFile>> {
        if !self.folder_tables_exist()? {
            return Ok(vec![]);
        }
        let Some(scan_id) = self.latest_scan_id(remote)? else {
            return Ok(vec![]);
        };
        let mut query = self.0.prepare(
            "SELECT path,size,modified_at FROM folder_files WHERE scan_id=?1 ORDER BY path",
        )?;
        let files = query
            .query_map([scan_id], |row| {
                Ok(ScannedFile {
                    path: row.get(0)?,
                    size: row.get(1)?,
                    modified_at: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(files)
    }

    fn latest_scan_id(&self, remote: &str) -> Result<Option<i64>> {
        Ok(self
            .0
            .query_row(
                "SELECT id FROM folder_scans WHERE remote=?1 ORDER BY id DESC LIMIT 1",
                [remote],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Preview a proposed folder mapping against the `JDex` registry; makes no
    /// provider calls and never falls back to a nearest match.
    /// # Errors
    /// Rejects unknown, proposed, or retired JD IDs, invalid requests, conflicting
    /// retry keys, unreadable registries, and database failures.
    pub fn preview_folder_mapping(
        &mut self,
        registry: &Path,
        request: &FolderRequest,
    ) -> Result<FolderMapping> {
        self.folder_schema()?;
        let request = normalize_request(request)?;
        let input = serde_json::to_string(&request)?;
        let id = crate::digest(&["folder-mapping", &request.request_key]);
        if let Some(existing) = self
            .0
            .query_row(
                "SELECT input FROM folder_mappings WHERE id=?1",
                [&id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            if existing != input {
                bail!("request key reused with different folder mapping");
            }
            return read_mapping(&self.0, &id);
        }
        let bytes = std::fs::read(registry)?;
        let target = resolve_target(&Registry::parse(&bytes)?, &request)?;
        let plan = FolderPlan {
            request,
            registry_hash: hash(&bytes),
            target,
        };
        let digest = hash(&serde_json::to_vec(&plan)?);
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO folder_mappings VALUES (?1,?2,?3,?4,?5,?6,?7,'preview')",
            params![
                id,
                plan.request.request_key,
                plan.request.remote,
                plan.request.path,
                input,
                digest,
                serde_json::to_string(&plan)?
            ],
        )?;
        let saved: String = tx.query_row(
            "SELECT input FROM folder_mappings WHERE id=?1",
            [&id],
            |row| row.get(0),
        )?;
        if saved != input {
            bail!("request key reused with different folder mapping");
        }
        if inserted == 1 {
            record_event(&tx, Some(&id), None, "preview", &digest)?;
        }
        let result = read_mapping(&tx, &id)?;
        tx.commit()?;
        Ok(result)
    }

    /// Operator approval of the exact reviewed digest. Not an MCP tool.
    /// # Errors
    /// Rejects wrong digests, rejected or unknown mappings, and a second approved
    /// mapping for the same remote folder.
    pub fn approve_folder_mapping(&mut self, id: &str, digest: &str) -> Result<FolderMapping> {
        self.folder_schema()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mapping = read_mapping(&tx, id)?;
        if mapping.digest != digest {
            bail!("approval digest does not match reviewed mapping");
        }
        match mapping.state {
            FolderState::Approved => return Ok(mapping),
            FolderState::Preview => {}
            FolderState::Rejected => bail!("mapping cannot be approved in this state"),
        }
        let conflict: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM folder_mappings WHERE remote=?1 AND path=?2 AND state='approved' AND id<>?3)",
            params![mapping.plan.request.remote, mapping.plan.request.path, id],
            |row| row.get(0),
        )?;
        if conflict {
            bail!("another approved mapping already covers this folder");
        }
        tx.execute(
            "UPDATE folder_mappings SET state='approved' WHERE id=?1 AND state='preview'",
            [id],
        )?;
        record_event(&tx, Some(id), None, "approved", digest)?;
        let result = read_mapping(&tx, id)?;
        tx.commit()?;
        Ok(result)
    }

    /// Reject a proposal or revoke an unused approval. Rejected mappings stay on record.
    /// # Errors
    /// Returns an error for unknown mappings or database failures.
    pub fn reject_folder_mapping(&mut self, id: &str) -> Result<FolderMapping> {
        self.folder_schema()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mapping = read_mapping(&tx, id)?;
        if mapping.state != FolderState::Rejected {
            tx.execute(
                "UPDATE folder_mappings SET state='rejected' WHERE id=?1",
                [id],
            )?;
            record_event(&tx, Some(id), None, "rejected", &mapping.digest)?;
        }
        let result = read_mapping(&tx, id)?;
        tx.commit()?;
        Ok(result)
    }

    /// # Errors
    /// Returns an error for unknown mappings or corrupt plans.
    pub fn folder_mapping(&self, id: &str) -> Result<FolderMapping> {
        if !self.folder_tables_exist()? {
            bail!("unknown folder mapping");
        }
        read_mapping(&self.0, id)
    }

    /// Recent mappings, newest first.
    /// # Errors
    /// Returns database or corrupt-plan errors.
    pub fn folder_mappings(&self, limit: usize) -> Result<Vec<FolderMapping>> {
        if !self.folder_tables_exist()? {
            return Ok(vec![]);
        }
        let mut query = self
            .0
            .prepare("SELECT id FROM folder_mappings ORDER BY rowid DESC LIMIT ?1")?;
        let ids = query
            .query_map([limit.min(100)], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.iter().map(|id| read_mapping(&self.0, id)).collect()
    }

    /// The nearest approved mapping at or above `path`; an approved parent covers its subfolders.
    /// # Errors
    /// Returns an error for an invalid path or database failures.
    pub fn folder_mapping_for(&self, remote: &str, path: &str) -> Result<Option<FolderMapping>> {
        if !self.folder_tables_exist()? {
            return Ok(None);
        }
        let path = normalize_path(path)?;
        let mut candidate = Some(path.as_str());
        while let Some(current) = candidate {
            let id: Option<String> = self
                .0
                .query_row(
                    "SELECT id FROM folder_mappings WHERE remote=?1 AND path=?2 AND state='approved'",
                    params![remote, current],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(id) = id {
                return read_mapping(&self.0, &id).map(Some);
            }
            candidate = current.rsplit_once('/').map(|(parent, _)| parent);
        }
        Ok(None)
    }

    /// Every recorded scan, preview, approval and rejection, oldest first.
    /// # Errors
    /// Returns database errors.
    pub fn folder_events(&self) -> Result<Vec<FolderEvent>> {
        if !self.folder_tables_exist()? {
            return Ok(vec![]);
        }
        let mut query = self.0.prepare(
            "SELECT mapping_id,scan_id,event,occurred_at,detail FROM folder_events ORDER BY id",
        )?;
        let events = query
            .query_map([], |row| {
                Ok(FolderEvent {
                    mapping_id: row.get(0)?,
                    scan_id: row.get(1)?,
                    event: row.get(2)?,
                    occurred_at: row.get(3)?,
                    detail: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(events)
    }
}

/// Drop the `folder_files` rows of every older scan of `remote` except scans that an
/// approved file proposal refers to: a scan is kept when it lists the proposal's file.
/// `folder_scans` and `folder_tree` rows stay. Only the latest scan's rows are read.
fn prune_file_rows(db: &Connection, remote: &str, latest: i64) -> Result<()> {
    let proposals_exist: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='file_proposals')",
        [],
        |row| row.get(0),
    )?;
    let referenced = if proposals_exist {
        " AND scan_id NOT IN (SELECT ff.scan_id FROM folder_files ff \
         JOIN folder_scans fs ON fs.id = ff.scan_id \
         JOIN file_proposals fp ON fp.remote = fs.remote AND fp.path = ff.path \
         WHERE fp.state = 'approved')"
    } else {
        ""
    };
    db.execute(
        &format!(
            "DELETE FROM folder_files WHERE scan_id IN \
             (SELECT id FROM folder_scans WHERE remote = ?1 AND id <> ?2){referenced}"
        ),
        params![remote, latest],
    )?;
    Ok(())
}

/// Parse `rclone lsjson` output into sorted, unique, canonical folder paths.
fn parse_lsjson(bytes: &[u8]) -> Result<Listing> {
    #[derive(Deserialize)]
    struct Item {
        #[serde(rename = "Path")]
        path: String,
        #[serde(rename = "IsDir")]
        is_dir: bool,
        #[serde(rename = "Size")]
        size: Option<i64>,
        #[serde(rename = "ModTime")]
        mod_time: Option<String>,
    }
    let items: Vec<Item> = serde_json::from_slice(bytes).context("invalid rclone lsjson output")?;
    let mut folders = BTreeSet::new();
    let mut files = BTreeMap::new();
    for item in items {
        let path = normalize_path(&item.path)?;
        if item.is_dir {
            folders.insert(path);
        } else {
            // Negative sizes mean the provider does not report one.
            let size = item.size.filter(|size| *size >= 0);
            let modified_at = item.mod_time.filter(|time| !time.is_empty());
            files.insert(
                path.clone(),
                ListedFile {
                    path,
                    size,
                    modified_at,
                },
            );
        }
    }
    if files.keys().any(|path| folders.contains(path)) {
        bail!("rclone listing names the same path as a file and a folder");
    }
    Ok(Listing {
        folders: folders.into_iter().collect(),
        files: files.into_values().collect(),
    })
}

/// The target of a folder request: `None` for a mixed folder, which copies nothing whole.
fn resolve_target(registry: &Registry, request: &FolderRequest) -> Result<Option<FolderTarget>> {
    if request.mixed {
        if request.jd_id.is_some() || request.intake {
            bail!("a mixed folder takes no JD ID or intake; each of its files gets a proposal");
        }
        return Ok(None);
    }
    resolve_route(registry, request.jd_id.as_deref(), request.intake).map(Some)
}

/// The approved or management registry entry a filing goes to: exactly one of an
/// exact `JD ID` or the intake role holder.
pub(super) fn resolve_route(
    registry: &Registry,
    jd_id: Option<&str>,
    intake: bool,
) -> Result<FolderTarget> {
    let entry = match (jd_id, intake) {
        (Some(jd), false) => registry
            .entries
            .iter()
            .find(|entry| entry.jd_id == jd)
            .context("JD ID is not in the JDex registry")?,
        (None, true) => {
            let holders: Vec<_> = registry
                .entries
                .iter()
                .filter(|entry| {
                    entry.role.as_deref() == Some("intake")
                        && matches!(entry.state.as_deref(), Some("approved" | "management"))
                })
                .collect();
            let [only] = holders.as_slice() else {
                bail!("exactly one approved or management JD ID must hold the intake role");
            };
            *only
        }
        _ => bail!("exactly one of jd_id or intake is required"),
    };
    if !matches!(entry.state.as_deref(), Some("approved" | "management")) {
        bail!(
            "JD ID {} is not approved or management; filings need an approved JD ID",
            entry.jd_id
        );
    }
    Ok(FolderTarget {
        jd_id: entry.jd_id.clone(),
        label: entry.label.clone(),
        state: entry.state.clone().unwrap_or_default(),
    })
}

fn normalize_request(request: &FolderRequest) -> Result<FolderRequest> {
    if request.request_key.trim().is_empty()
        || request.rationale.trim().is_empty()
        || request.rationale.len() > 16384
    {
        bail!("request key and a bounded rationale are required");
    }
    valid_remote(&request.remote)?;
    Ok(FolderRequest {
        path: normalize_path(&request.path)?,
        ..request.clone()
    })
}

fn valid_remote(remote: &str) -> Result<()> {
    if remote.is_empty()
        || remote.starts_with('-')
        || !remote
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!("remote must be a configured rclone remote name");
    }
    Ok(())
}

/// Canonical relative folder path: no leading or trailing slash, no empty, `.` or `..` parts.
pub(super) fn normalize_path(path: &str) -> Result<String> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        bail!("folder path must be a relative cloud folder path");
    }
    Ok(trimmed.to_owned())
}

pub(super) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn record_event(
    db: &Connection,
    mapping_id: Option<&str>,
    scan_id: Option<i64>,
    event: &str,
    detail: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO folder_events(mapping_id,scan_id,event,occurred_at,detail) VALUES (?1,?2,?3,?4,?5)",
        params![mapping_id, scan_id, event, Utc::now().to_rfc3339(), detail],
    )?;
    Ok(())
}

pub(super) fn read_mapping(db: &Connection, id: &str) -> Result<FolderMapping> {
    let (digest, plan, state): (String, String, String) = db
        .query_row(
            "SELECT digest,plan,state FROM folder_mappings WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .context("unknown folder mapping")?;
    let plan: FolderPlan = serde_json::from_str(&plan)?;
    if hash(&serde_json::to_vec(&plan)?) != digest {
        bail!("stored folder mapping plan digest mismatch");
    }
    Ok(FolderMapping {
        id: id.into(),
        digest,
        state: serde_json::from_value(json!(state))?,
        plan,
    })
}

#[cfg(test)]
mod tests;
