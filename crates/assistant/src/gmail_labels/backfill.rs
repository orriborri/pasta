//! Batch backfill of reviewed `JDex` Gmail labels over retained mail in a window.
//! An agent proposes one label per message inside a batch, the owner approves the
//! whole batch against one digest, and each action is still applied on its own.
//! Nothing here archives, trashes or deletes mail.
use super::{
    canonical_jd, message_version, normalize_request, read_action, retained_source, valid_id,
    Action, LabelContext, LabelRequest, Provider, Snapshot, State,
};
use crate::{digest, Store};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Months, Utc};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashSet, path::Path};

/// A retained Gmail message that a batch asks an agent to classify.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchCandidate {
    pub account: String,
    pub message_id: String,
    pub evidence_record_id: String,
}

/// A retained message a scan passed over for a reason the owner should see. It is not
/// marked as handled, so a later scan checks it again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedMessage {
    #[serde(flatten)]
    pub message: BatchCandidate,
    pub reason: String,
}

/// A stored set of candidates and their proposed actions. `digest` covers every
/// action's ID, plan digest and state, so any change after review makes it stale.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Batch {
    pub id: String,
    pub window: String,
    pub digest: String,
    pub candidates: Vec<BatchCandidate>,
    pub actions: Vec<Action>,
    /// Candidates with no proposal (unknown or low-confidence). They get no label.
    pub unclassified: Vec<BatchCandidate>,
    /// Messages the scan that started this batch passed over: live content no longer
    /// matches retained evidence, or Gmail could not be read for them.
    pub skipped: Vec<SkippedMessage>,
}

/// The start of a backfill window such as `2y`: whole years back from `now`.
/// # Errors
/// Rejects anything other than a positive whole number of years.
pub fn since_cutoff(spec: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let years: u32 = spec
        .strip_suffix('y')
        .and_then(|digits| digits.parse().ok())
        .context("backfill window must be whole years, such as 2y")?;
    if years == 0 {
        bail!("backfill window must be at least one year");
    }
    now.checked_sub_months(Months::new(
        years
            .checked_mul(12)
            .context("backfill window is too large")?,
    ))
    .context("backfill window is out of range")
}

impl Store {
    fn batch_schema(&self) -> Result<()> {
        self.label_schema()?;
        self.0.execute_batch(
            "CREATE TABLE IF NOT EXISTS gmail_label_batches (
          id TEXT PRIMARY KEY, window TEXT NOT NULL, created_at TEXT NOT NULL,
          candidates TEXT NOT NULL, skipped TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS gmail_label_batch_actions (
          action_id TEXT PRIMARY KEY REFERENCES gmail_label_actions(id),
          batch_id TEXT NOT NULL REFERENCES gmail_label_batches(id));
          CREATE TABLE IF NOT EXISTS gmail_backfill_cursors (
          window TEXT PRIMARY KEY, position TEXT NOT NULL);",
        )?;
        Ok(())
    }

    /// Start a batch of up to `batch_size` retained messages from `since` that have no
    /// proposal, no batch membership and no live `JDex/` label. Scanning resumes after
    /// the window's cursor and wraps around once. The batch is stored, so a stopped run
    /// is finished by attaching proposals to it rather than by scanning again. Messages
    /// whose live content no longer matches retained evidence, or whose Gmail read
    /// fails, are listed in the batch's `skipped` with the reason.
    /// # Errors
    /// Rejects a zero batch size or a bad window and unreadable or corrupt retained
    /// evidence. Fails when every Gmail read of the run failed, so an unusable provider
    /// is not reported as a mailbox of skipped messages. Nothing is stored in those cases.
    pub async fn backfill_gmail_labels(
        &mut self,
        evidence_dir: &Path,
        since: &str,
        batch_size: usize,
        provider: &impl Provider,
    ) -> Result<Batch> {
        if batch_size == 0 {
            bail!("batch size must be at least 1");
        }
        self.batch_schema()?;
        let cutoff = since_cutoff(since, Utc::now())?.timestamp_millis();
        let record_ids = retained_record_ids(evidence_dir)?;
        let handled = self.handled_messages()?;
        let cursor: Option<String> = self
            .0
            .query_row(
                "SELECT position FROM gmail_backfill_cursors WHERE window=?1",
                [since],
                |row| row.get(0),
            )
            .optional()?;
        let start = cursor.map_or(0, |position| {
            record_ids.partition_point(|id| *id <= position)
        });
        let mut candidates: Vec<BatchCandidate> = Vec::new();
        let mut skipped: Vec<SkippedMessage> = Vec::new();
        let mut read_ok = false;
        let mut first_read_error = None;
        let mut last = None;
        for record_id in record_ids[start..].iter().chain(&record_ids[..start]) {
            if candidates.len() == batch_size {
                break;
            }
            let source = retained_source(evidence_dir, record_id)?;
            if internal_millis(&source)? < cutoff {
                continue;
            }
            let candidate = BatchCandidate {
                account: source["account"]
                    .as_str()
                    .context("retained message lacks an account")?
                    .to_ascii_lowercase(),
                message_id: source["message_id"]
                    .as_str()
                    .context("retained message lacks a message ID")?
                    .into(),
                evidence_record_id: record_id.clone(),
            };
            valid_id(&candidate.message_id)?;
            if handled.contains(&(candidate.account.clone(), candidate.message_id.clone())) {
                continue;
            }
            let snapshot = match provider
                .snapshot(&candidate.account, &candidate.message_id)
                .await
                .and_then(Snapshot::normalize)
            {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    let reason = format!("Gmail read failed: {error:#}");
                    first_read_error.get_or_insert_with(|| {
                        format!("message {}: {reason}", candidate.message_id)
                    });
                    skipped.push(SkippedMessage {
                        message: candidate,
                        reason,
                    });
                    continue;
                }
            };
            read_ok = true;
            if has_jdex_label(&snapshot) {
                continue;
            }
            if snapshot.content_version
                != message_version(&source["full_message"], &candidate.message_id)?
            {
                skipped.push(SkippedMessage {
                    message: candidate,
                    reason:
                        "live Gmail content no longer matches retained evidence; refresh evidence"
                            .into(),
                });
                continue;
            }
            last = Some(record_id.clone());
            candidates.push(candidate);
        }

        if let (false, Some(error)) = (read_ok, first_read_error) {
            bail!("every Gmail read in this backfill failed; nothing stored ({error})");
        }
        // A full batch leaves the cursor on its last candidate. A batch that ran short
        // scanned the whole corpus, so the next run starts from the beginning.
        let cursor = last.filter(|_| candidates.len() == batch_size);
        let id = self.store_batch(since, &candidates, &skipped, cursor.as_deref())?;
        self.gmail_label_batch(&id)
    }

    /// Store a scanned batch and move the window's cursor (`None` clears it), together.
    fn store_batch(
        &mut self,
        since: &str,
        candidates: &[BatchCandidate],
        skipped: &[SkippedMessage],
        cursor: Option<&str>,
    ) -> Result<String> {
        let created_at = Utc::now().to_rfc3339();
        let candidates_json = serde_json::to_string(candidates)?;
        let skipped_json = serde_json::to_string(skipped)?;
        let id = digest(&[
            "gmail-label-batch",
            since,
            created_at.as_str(),
            candidates_json.as_str(),
        ]);
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO gmail_label_batches VALUES (?1,?2,?3,?4,?5)",
            params![id, since, created_at, candidates_json, skipped_json],
        )?;
        match cursor {
            Some(position) => {
                tx.execute(
                    "INSERT INTO gmail_backfill_cursors(window,position) VALUES (?1,?2)
                     ON CONFLICT(window) DO UPDATE SET position=excluded.position",
                    params![since, position],
                )?;
            }
            None => {
                tx.execute(
                    "DELETE FROM gmail_backfill_cursors WHERE window=?1",
                    [since],
                )?;
            }
        }
        tx.commit()?;
        Ok(id)
    }

    /// Preview reviewed classifications as proposals in an open batch. Each request must
    /// name one of the batch's candidates. Resubmitting a request is idempotent.
    /// # Errors
    /// Rejects unknown batches, requests for messages outside the batch, two requests for
    /// one message, and any preview failure. Earlier previews stay stored, so a failed
    /// call can be resubmitted.
    pub async fn attach_gmail_label_proposals(
        &mut self,
        batch: &str,
        context: &LabelContext,
        requests: &[LabelRequest],
        provider: &impl Provider,
    ) -> Result<Batch> {
        self.batch_schema()?;
        let members = self.gmail_label_batch(batch)?.candidates;
        let mut seen = HashSet::new();
        for request in requests {
            let request = normalize_request(request)?;
            let member = members
                .iter()
                .find(|candidate| {
                    candidate.account == request.account
                        && candidate.message_id == request.message_id
                })
                .context("message is not a candidate of this batch")?;
            if member.evidence_record_id != request.evidence_record_id {
                bail!("evidence does not match the batch candidate");
            }
            if !seen.insert(request.message_id.clone()) {
                bail!("batch contains two proposals for one message");
            }
            let action = self
                .preview_gmail_label(context, &request, provider)
                .await?;
            self.0.execute(
                "INSERT OR IGNORE INTO gmail_label_batch_actions(action_id,batch_id) VALUES (?1,?2)",
                params![action.id, batch],
            )?;
            let owner: String = self.0.query_row(
                "SELECT batch_id FROM gmail_label_batch_actions WHERE action_id=?1",
                [&action.id],
                |row| row.get(0),
            )?;
            if owner != batch {
                bail!("proposal already belongs to another batch");
            }
        }
        self.gmail_label_batch(batch)
    }

    /// Read a stored batch with its proposals, unclassified candidates and digest.
    /// # Errors
    /// Returns an error for unknown batches and corrupt stored candidates or actions.
    pub fn gmail_label_batch(&self, id: &str) -> Result<Batch> {
        self.batch_schema()?;
        let (window, candidates, skipped): (String, String, String) = self
            .0
            .query_row(
                "SELECT window,candidates,skipped FROM gmail_label_batches WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .context("unknown Gmail label batch")?;
        let candidates: Vec<BatchCandidate> = serde_json::from_str(&candidates)?;
        let skipped: Vec<SkippedMessage> = serde_json::from_str(&skipped)?;
        let action_ids = {
            let mut query = self.0.prepare(
                "SELECT action_id FROM gmail_label_batch_actions WHERE batch_id=?1 ORDER BY rowid",
            )?;
            let ids = query
                .query_map([id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            ids
        };
        let actions = action_ids
            .iter()
            .map(|action| read_action(&self.0, action))
            .collect::<Result<Vec<_>>>()?;
        let digest = batch_digest(id, &actions);
        let proposed: HashSet<(&str, &str)> = actions
            .iter()
            .map(|action| {
                (
                    action.plan.request.account.as_str(),
                    action.plan.request.message_id.as_str(),
                )
            })
            .collect();
        let unclassified = candidates
            .iter()
            .filter(|candidate| {
                !proposed.contains(&(candidate.account.as_str(), candidate.message_id.as_str()))
            })
            .cloned()
            .collect();
        Ok(Batch {
            id: id.into(),
            window,
            digest,
            candidates,
            actions,
            unclassified,
            skipped,
        })
    }

    /// Approve every open action of a reviewed batch. The digest must match the batch as
    /// reviewed, so any changed or rejected action makes an old digest stale. Rejected
    /// actions stay rejected. Each approval still checks that action's own digest.
    /// # Errors
    /// Rejects a stale digest, an empty batch, and any action already executing,
    /// uncertain or applied. Nothing is approved in those cases.
    pub fn approve_gmail_label_batch(&mut self, id: &str, digest: &str) -> Result<Batch> {
        let batch = self.gmail_label_batch(id)?;
        if batch.digest != digest {
            bail!("batch digest does not match reviewed batch");
        }
        if batch.actions.is_empty() {
            bail!("batch has no proposals to approve");
        }
        if batch.actions.iter().any(|action| {
            !matches!(
                action.state,
                State::Preview | State::Approved | State::Rejected
            )
        }) {
            bail!("batch has an action already executing or applied");
        }
        for action in batch
            .actions
            .iter()
            .filter(|action| matches!(action.state, State::Preview | State::Approved))
        {
            self.approve_gmail_label(&action.id, &action.digest)?;
        }
        self.gmail_label_batch(id)
    }

    /// Accounts and message IDs that already have a proposal or batch membership.
    fn handled_messages(&self) -> Result<HashSet<(String, String)>> {
        let mut handled = HashSet::new();
        let mut actions = self.0.prepare("SELECT input FROM gmail_label_actions")?;
        for input in actions.query_map([], |row| row.get::<_, String>(0))? {
            let request: LabelRequest = serde_json::from_str(&input?)?;
            handled.insert((request.account, request.message_id));
        }
        let mut batches = self
            .0
            .prepare("SELECT candidates FROM gmail_label_batches")?;
        for candidates in batches.query_map([], |row| row.get::<_, String>(0))? {
            for candidate in serde_json::from_str::<Vec<BatchCandidate>>(&candidates?)? {
                handled.insert((candidate.account, candidate.message_id));
            }
        }
        Ok(handled)
    }
}

fn has_jdex_label(snapshot: &Snapshot) -> bool {
    snapshot.label_ids.iter().any(|id| {
        snapshot
            .labels
            .iter()
            .any(|label| label.id == *id && canonical_jd(&label.name).is_some())
    })
}

fn batch_digest(id: &str, actions: &[Action]) -> String {
    let mut lines: Vec<String> = actions
        .iter()
        .map(|action| {
            let state = match action.state {
                State::Preview | State::Approved => "open",
                _ => action.state.tag(),
            };
            format!("{}\n{}\n{state}", action.id, action.digest)
        })
        .collect();
    lines.sort();
    let lines = lines.join("\n");
    digest(&["gmail-label-batch-digest", id, lines.as_str()])
}

/// Retained Gmail message record IDs in a stable order, so cursors mean the same thing
/// on every run.
fn retained_record_ids(evidence_dir: &Path) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(evidence_dir.join("messages"))
        .context("retained Gmail evidence directory is unreadable")?
    {
        let name = entry?.file_name();
        let name = name
            .to_str()
            .context("retained evidence file name is not UTF-8")?;
        if let Some(id) = name
            .strip_suffix(".json")
            .filter(|id| id.starts_with("gmail-message-"))
        {
            ids.push(id.to_string());
        }
    }
    ids.sort();
    Ok(ids)
}

fn internal_millis(source: &Value) -> Result<i64> {
    let value = &source["full_message"]["message"]["internalDate"];
    value
        .as_str()
        .and_then(|text| text.parse::<i64>().ok())
        .or_else(|| value.as_i64())
        .context("retained message lacks a valid internalDate")
}
