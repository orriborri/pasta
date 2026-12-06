//! File-by-file filing proposals. A file gets one when its folder has no approved
//! whole-folder mapping, or sits in a mixed folder. Proposals are reviewed like folder
//! mappings: stored with a digest, approved only by an operator, and every change is
//! an event. Nothing is copied here; `folders plan` prints the single-file copies.
use super::{hash, normalize_path, resolve_route, valid_remote, FolderState, FolderTarget};
use crate::{Registry, Store};
use anyhow::{bail, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FileRequest {
    pub request_key: String,
    /// Configured rclone remote name, without the trailing colon.
    pub remote: String,
    /// File path relative to the remote root, such as `Photos/2019/scan.pdf`.
    pub path: String,
    /// Exact `JDex` registry ID; mutually exclusive with `intake`.
    #[serde(default)]
    pub jd_id: Option<String>,
    /// Route to the registry's intake role holder, for files Pasta is unsure about;
    /// mutually exclusive with `jd_id`.
    #[serde(default)]
    pub intake: bool,
    pub rationale: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FilePlan {
    pub request: FileRequest,
    pub registry_hash: String,
    pub target: FolderTarget,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileProposal {
    pub id: String,
    pub digest: String,
    pub state: FolderState,
    pub plan: FilePlan,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileEvent {
    pub file_id: String,
    pub event: String,
    pub occurred_at: String,
    pub detail: String,
}

impl Store {
    fn file_schema(&self) -> Result<()> {
        self.0.execute_batch(
            "CREATE TABLE IF NOT EXISTS file_proposals (
          id TEXT PRIMARY KEY, request_key TEXT UNIQUE NOT NULL, remote TEXT NOT NULL,
          path TEXT NOT NULL, input TEXT NOT NULL, digest TEXT NOT NULL, plan TEXT NOT NULL,
          state TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS file_events (
          id INTEGER PRIMARY KEY, file_id TEXT NOT NULL REFERENCES file_proposals(id),
          event TEXT NOT NULL, occurred_at TEXT NOT NULL, detail TEXT NOT NULL);",
        )?;
        Ok(())
    }

    /// Read paths never create tables: a store without them has no file proposals.
    pub(super) fn file_tables_exist(&self) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='file_proposals')",
            [],
            |row| row.get(0),
        )?)
    }

    /// Propose filing one file under an approved or management `JD ID`, or the intake.
    /// Nothing is copied, and the file need not be in a scan yet: `folders plan` checks that.
    /// # Errors
    /// Rejects unknown, proposed, or retired JD IDs, invalid requests, conflicting
    /// retry keys, unreadable registries, and database failures.
    pub fn preview_file_proposal(
        &mut self,
        registry: &Path,
        request: &FileRequest,
    ) -> Result<FileProposal> {
        self.file_schema()?;
        let request = normalize_file_request(request)?;
        let input = serde_json::to_string(&request)?;
        let id = crate::digest(&["file-proposal", &request.request_key]);
        if let Some(existing) = self
            .0
            .query_row(
                "SELECT input FROM file_proposals WHERE id=?1",
                [&id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            if existing != input {
                bail!("request key reused with different file proposal");
            }
            return read_file_proposal(&self.0, &id);
        }
        let bytes = std::fs::read(registry)?;
        let target = resolve_route(
            &Registry::parse(&bytes)?,
            request.jd_id.as_deref(),
            request.intake,
        )?;
        let plan = FilePlan {
            request,
            registry_hash: hash(&bytes),
            target,
        };
        let digest = hash(&serde_json::to_vec(&plan)?);
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO file_proposals VALUES (?1,?2,?3,?4,?5,?6,?7,'preview')",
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
            "SELECT input FROM file_proposals WHERE id=?1",
            [&id],
            |row| row.get(0),
        )?;
        if saved != input {
            bail!("request key reused with different file proposal");
        }
        if inserted == 1 {
            record_file_event(&tx, &id, "preview", &digest)?;
        }
        let result = read_file_proposal(&tx, &id)?;
        tx.commit()?;
        Ok(result)
    }

    /// Operator approval of the exact reviewed digest. Not an MCP tool.
    /// # Errors
    /// Rejects wrong digests, rejected or unknown proposals, and a second approved
    /// proposal for the same remote file.
    pub fn approve_file_proposal(&mut self, id: &str, digest: &str) -> Result<FileProposal> {
        self.file_schema()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let proposal = read_file_proposal(&tx, id)?;
        if proposal.digest != digest {
            bail!("approval digest does not match reviewed file proposal");
        }
        match proposal.state {
            FolderState::Approved => return Ok(proposal),
            FolderState::Preview => {}
            FolderState::Rejected => bail!("file proposal cannot be approved in this state"),
        }
        let conflict: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM file_proposals WHERE remote=?1 AND path=?2 AND state='approved' AND id<>?3)",
            params![proposal.plan.request.remote, proposal.plan.request.path, id],
            |row| row.get(0),
        )?;
        if conflict {
            bail!("another approved file proposal already covers this file");
        }
        tx.execute(
            "UPDATE file_proposals SET state='approved' WHERE id=?1 AND state='preview'",
            [id],
        )?;
        record_file_event(&tx, id, "approved", digest)?;
        let result = read_file_proposal(&tx, id)?;
        tx.commit()?;
        Ok(result)
    }

    /// Reject a proposal or revoke an unused approval. Rejected proposals stay on record.
    /// # Errors
    /// Returns an error for unknown proposals or database failures.
    pub fn reject_file_proposal(&mut self, id: &str) -> Result<FileProposal> {
        self.file_schema()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let proposal = read_file_proposal(&tx, id)?;
        if proposal.state != FolderState::Rejected {
            tx.execute(
                "UPDATE file_proposals SET state='rejected' WHERE id=?1",
                [id],
            )?;
            record_file_event(&tx, id, "rejected", &proposal.digest)?;
        }
        let result = read_file_proposal(&tx, id)?;
        tx.commit()?;
        Ok(result)
    }

    /// # Errors
    /// Returns an error for unknown proposals or corrupt plans.
    pub fn file_proposal(&self, id: &str) -> Result<FileProposal> {
        if !self.file_tables_exist()? {
            bail!("unknown file proposal");
        }
        read_file_proposal(&self.0, id)
    }

    /// Recent file proposals, newest first.
    /// # Errors
    /// Returns database or corrupt-plan errors.
    pub fn file_proposals(&self, limit: usize) -> Result<Vec<FileProposal>> {
        if !self.file_tables_exist()? {
            return Ok(vec![]);
        }
        let mut query = self
            .0
            .prepare("SELECT id FROM file_proposals ORDER BY rowid DESC LIMIT ?1")?;
        let ids = query
            .query_map([limit.min(100)], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.iter()
            .map(|id| read_file_proposal(&self.0, id))
            .collect()
    }

    /// Every preview, approval and rejection of a file proposal, oldest first.
    /// # Errors
    /// Returns database errors.
    pub fn file_events(&self) -> Result<Vec<FileEvent>> {
        if !self.file_tables_exist()? {
            return Ok(vec![]);
        }
        let mut query = self
            .0
            .prepare("SELECT file_id,event,occurred_at,detail FROM file_events ORDER BY id")?;
        let events = query
            .query_map([], |row| {
                Ok(FileEvent {
                    file_id: row.get(0)?,
                    event: row.get(1)?,
                    occurred_at: row.get(2)?,
                    detail: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(events)
    }

    /// Approved file proposals in a stable order: by remote, then by path.
    pub(super) fn approved_file_proposals(&self) -> Result<Vec<FileProposal>> {
        if !self.file_tables_exist()? {
            return Ok(vec![]);
        }
        let mut query = self.0.prepare(
            "SELECT id FROM file_proposals WHERE state='approved' ORDER BY remote, path",
        )?;
        let ids = query
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.iter()
            .map(|id| read_file_proposal(&self.0, id))
            .collect()
    }
}

fn normalize_file_request(request: &FileRequest) -> Result<FileRequest> {
    if request.request_key.trim().is_empty()
        || request.rationale.trim().is_empty()
        || request.rationale.len() > 16384
    {
        bail!("request key and a bounded rationale are required");
    }
    valid_remote(&request.remote)?;
    Ok(FileRequest {
        path: normalize_path(&request.path)?,
        ..request.clone()
    })
}

fn record_file_event(db: &Connection, file_id: &str, event: &str, detail: &str) -> Result<()> {
    db.execute(
        "INSERT INTO file_events(file_id,event,occurred_at,detail) VALUES (?1,?2,?3,?4)",
        params![file_id, event, Utc::now().to_rfc3339(), detail],
    )?;
    Ok(())
}

fn read_file_proposal(db: &Connection, id: &str) -> Result<FileProposal> {
    let (digest, plan, state): (String, String, String) = db
        .query_row(
            "SELECT digest,plan,state FROM file_proposals WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| anyhow::anyhow!("unknown file proposal"))?;
    let plan: FilePlan = serde_json::from_str(&plan)?;
    if hash(&serde_json::to_vec(&plan)?) != digest {
        bail!("stored file proposal plan digest mismatch");
    }
    Ok(FileProposal {
        id: id.into(),
        digest,
        state: serde_json::from_value(json!(state))?,
        plan,
    })
}
