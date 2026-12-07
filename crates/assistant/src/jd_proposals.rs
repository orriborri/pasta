//! Proposed `JD ID`s for the `JDex` registry.
//!
//! A proposal is stored with a digest and only an operator approves it through the
//! CLI. Approval writes one `approved` entry into the registry file, keeping the rest
//! of its text byte for byte, and first backs up the previous version.
use crate::{Registry, Store};
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::Path;

const MAX_LABEL: usize = 200;
const MAX_RATIONALE: usize = 16384;
const MAX_EXAMPLES: usize = 50;
const MAX_EXAMPLE: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct JdProposalRequest {
    pub request_key: String,
    /// Exact `NN.NN` ID that is unused and sits in an existing category.
    pub jd_id: String,
    pub label: String,
    pub rationale: String,
    /// Items that prompted the proposal: folder paths or message IDs.
    #[serde(default)]
    pub examples: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JdProposalState {
    Proposed,
    Approved,
    Rejected,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JdProposalPlan {
    pub request: JdProposalRequest,
    /// The two-digit category the ID sits in, such as `41`.
    pub category: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JdProposal {
    pub id: String,
    pub digest: String,
    pub state: JdProposalState,
    pub plan: JdProposalPlan,
}

impl Store {
    fn proposal_schema(&self) -> Result<()> {
        self.0.execute_batch(
            "CREATE TABLE IF NOT EXISTS jd_proposals (
          id TEXT PRIMARY KEY, request_key TEXT UNIQUE NOT NULL, jd_id TEXT NOT NULL,
          input TEXT NOT NULL, digest TEXT NOT NULL, plan TEXT NOT NULL,
          state TEXT NOT NULL);",
        )?;
        Ok(())
    }

    /// Read paths never create tables: a store without them has no proposals.
    fn proposal_tables_exist(&self) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='jd_proposals')",
            [],
            |row| row.get(0),
        )?)
    }

    /// Propose a new `JD ID`. The ID must be exact, unused in the registry and not
    /// already proposed, and must sit in a category with an approved or management entry.
    /// Nothing is written to the registry file.
    /// # Errors
    /// Rejects malformed, used or uncategorised IDs, invalid requests, conflicting
    /// retry keys, unreadable registries and database failures.
    pub fn propose_jd_id(
        &mut self,
        registry: &Path,
        request: &JdProposalRequest,
    ) -> Result<JdProposal> {
        self.proposal_schema()?;
        let request = normalize_request(request)?;
        let input = serde_json::to_string(&request)?;
        let id = crate::digest(&["jd-proposal", &request.request_key]);
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(existing) = tx
            .query_row("SELECT input FROM jd_proposals WHERE id=?1", [&id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
        {
            if existing != input {
                bail!("request key reused with a different JD ID proposal");
            }
            let result = read_proposal(&tx, &id)?;
            tx.commit()?;
            return Ok(result);
        }
        let bytes = std::fs::read(registry)?;
        let parsed = Registry::parse(&bytes)?;
        if parsed.contains_any_state(&request.jd_id) {
            bail!("JD ID {} is already in the JDex registry", request.jd_id);
        }
        let category = category_of(&request.jd_id).to_owned();
        check_category(&parsed, &category)?;
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM jd_proposals WHERE jd_id=?1 AND state='proposed')",
            [&request.jd_id],
            |row| row.get(0),
        )?;
        if pending {
            bail!("JD ID {} already has a pending proposal", request.jd_id);
        }
        let plan = JdProposalPlan { request, category };
        let digest = hash(&serde_json::to_vec(&plan)?);
        tx.execute(
            "INSERT INTO jd_proposals VALUES (?1,?2,?3,?4,?5,?6,'proposed')",
            params![
                id,
                plan.request.request_key,
                plan.request.jd_id,
                input,
                digest,
                serde_json::to_string(&plan)?
            ],
        )?;
        let result = read_proposal(&tx, &id)?;
        tx.commit()?;
        Ok(result)
    }

    /// Operator approval of the exact reviewed digest. Not an MCP tool. Writes one
    /// `approved` entry into the registry file and leaves a backup of the previous
    /// version next to it.
    /// # Errors
    /// Rejects wrong digests, rejected proposals, IDs taken or categories gone since
    /// the proposal, and registries that cannot be updated safely.
    pub fn approve_jd_proposal(
        &mut self,
        id: &str,
        digest: &str,
        registry: &Path,
    ) -> Result<JdProposal> {
        self.proposal_schema()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let proposal = read_proposal(&tx, id)?;
        if proposal.digest != digest {
            bail!("approval digest does not match reviewed JD ID proposal");
        }
        match proposal.state {
            JdProposalState::Approved => return Ok(proposal),
            JdProposalState::Proposed => {}
            JdProposalState::Rejected => bail!("JD ID proposal cannot be approved in this state"),
        }
        let request = &proposal.plan.request;
        let bytes = std::fs::read(registry)?;
        let parsed = Registry::parse(&bytes)?;
        match parsed.entries.iter().find(|e| e.jd_id == request.jd_id) {
            // An earlier attempt wrote the entry but did not record the approval.
            Some(entry)
                if entry.state.as_deref() == Some("approved") && entry.label == request.label => {}
            Some(_) => bail!("JD ID {} is already in the JDex registry", request.jd_id),
            None => {
                check_category(&parsed, &proposal.plan.category)?;
                let updated = insert_approved_entry(&bytes, &request.jd_id, &request.label)?;
                write_with_backup(registry, &bytes, &updated)?;
            }
        }
        tx.execute(
            "UPDATE jd_proposals SET state='approved' WHERE id=?1 AND state='proposed'",
            [id],
        )?;
        let result = read_proposal(&tx, id)?;
        tx.commit()?;
        Ok(result)
    }

    /// Reject a pending proposal. The ID never enters the registry; the rejection stays on record.
    /// # Errors
    /// Rejects approved proposals and unknown IDs.
    pub fn reject_jd_proposal(&mut self, id: &str) -> Result<JdProposal> {
        self.proposal_schema()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let proposal = read_proposal(&tx, id)?;
        match proposal.state {
            JdProposalState::Proposed => {
                tx.execute(
                    "UPDATE jd_proposals SET state='rejected' WHERE id=?1 AND state='proposed'",
                    [id],
                )?;
            }
            JdProposalState::Rejected => {}
            JdProposalState::Approved => bail!("an approved JD ID cannot be rejected"),
        }
        let result = read_proposal(&tx, id)?;
        tx.commit()?;
        Ok(result)
    }

    /// # Errors
    /// Returns an error for unknown proposals or corrupt stored plans.
    pub fn jd_proposal(&self, id: &str) -> Result<JdProposal> {
        if !self.proposal_tables_exist()? {
            bail!("unknown JD ID proposal");
        }
        read_proposal(&self.0, id)
    }

    /// Recent proposals, newest first.
    /// # Errors
    /// Returns database or corrupt-plan errors.
    pub fn jd_proposals(&self, limit: usize) -> Result<Vec<JdProposal>> {
        if !self.proposal_tables_exist()? {
            return Ok(vec![]);
        }
        let mut query = self
            .0
            .prepare("SELECT id FROM jd_proposals ORDER BY rowid DESC LIMIT ?1")?;
        let ids = query
            .query_map([limit.min(100)], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.iter().map(|id| read_proposal(&self.0, id)).collect()
    }

    /// Whether a `JD ID` has a proposal still waiting for a human. Read paths never create tables.
    /// # Errors
    /// Returns an error when the proposal table cannot be read.
    pub fn has_pending_jd_proposal(&self, jd_id: &str) -> Result<bool> {
        if !self.proposal_tables_exist()? {
            return Ok(false);
        }
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM jd_proposals WHERE jd_id=?1 AND state='proposed')",
            [jd_id],
            |row| row.get(0),
        )?)
    }

    /// Check that a task may carry this `JD ID`. A pending proposal is named as proposed,
    /// because nothing reaches the registry file until a human approves it.
    /// # Errors
    /// Returns an error for a `JD ID` that is pending, unknown, proposed, retired or stateless.
    pub fn require_task_jd(&self, registry: &Registry, jd_id: &str) -> Result<()> {
        if !registry.contains_any_state(jd_id) && self.has_pending_jd_proposal(jd_id)? {
            bail!("JD ID {jd_id} is proposed and awaits approval; tasks need an approved JD ID");
        }
        registry.require_task_jd(jd_id)
    }
}

/// Validate a registry's bytes and add one `approved` entry.
///
/// Nothing else in the text changes: the new entry goes after the last one, in that
/// entry's layout and line endings. The result is checked to equal the old registry
/// plus that one entry.
/// # Errors
/// Rejects malformed registries, invalid IDs or labels, IDs already in use, and text
/// the entry layout cannot be read from.
pub fn insert_approved_entry(bytes: &[u8], jd_id: &str, label: &str) -> Result<Vec<u8>> {
    let registry = Registry::parse(bytes)?;
    if !is_jd_id(jd_id) {
        bail!("JD ID must be an exact NN.NN");
    }
    if label.trim().is_empty() {
        bail!("label is required");
    }
    if registry.contains_any_state(jd_id) {
        bail!("JD ID {jd_id} is already in the JDex registry");
    }
    let text = std::str::from_utf8(bytes).context("JDex registry is not UTF-8")?;
    let (open, close) = entries_array(text)?;
    let elements = element_spans(text, open, close)?;
    let &(last_start, last_end) = elements
        .last()
        .context("JDex registry entries array is empty; add the first entry by hand")?;
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let last = &text[last_start..last_end];
    // The whitespace before the last entry, after its `,` or the `[`, is reused before the new one.
    let gap = &text[text[..last_start].trim_end().len()..last_start];
    let entry = render_entry(jd_id, label, last, line_indent(text, last_start), newline)?;
    let mut out = String::with_capacity(text.len() + entry.len() + gap.len() + 1);
    out.push_str(&text[..last_end]);
    out.push(',');
    out.push_str(gap);
    out.push_str(&entry);
    out.push_str(&text[last_end..]);

    let mut expected: serde_json::Value = serde_json::from_slice(bytes)?;
    expected["entries"]
        .as_array_mut()
        .context("JDex registry has no entries array")?
        .push(json!({"jd_id": jd_id, "label": label, "state": "approved"}));
    let actual: serde_json::Value = serde_json::from_str(&out)?;
    if actual != expected {
        bail!("internal error: registry edit would change more than the new entry");
    }
    Ok(out.into_bytes())
}

/// The new entry in the layout of `last`, the current last entry: one line, or one
/// key per line indented like `last`'s first key and closed at `indent`.
fn render_entry(
    jd_id: &str,
    label: &str,
    last: &str,
    indent: &str,
    newline: &str,
) -> Result<String> {
    let jd_json = serde_json::to_string(jd_id)?;
    let label_json = serde_json::to_string(label)?;
    let Some(line_end) = last.find('\n') else {
        return Ok(format!(
            "{{\"jd_id\": {jd_json}, \"label\": {label_json}, \"state\": \"approved\"}}"
        ));
    };
    let rest = &last[line_end + 1..];
    let inner = &rest[..rest.len() - rest.trim_start_matches([' ', '\t']).len()];
    Ok(format!(
        "{{{newline}{inner}\"jd_id\": {jd_json},{newline}{inner}\"label\": {label_json},{newline}{inner}\"state\": \"approved\"{newline}{indent}}}"
    ))
}

/// Byte positions of the `[` and `]` of the top-level `"entries"` array. The file must
/// name that key exactly once; similar keys and text inside values are ignored.
fn entries_array(text: &str) -> Result<(usize, usize)> {
    let b = text.as_bytes();
    let mut open = None;
    let mut keys = 0;
    let mut depth = 0usize;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                let end = string_end(b, i)?;
                if depth == 1 && &text[i + 1..end] == "entries" {
                    if let Some(colon) = next_non_ws(b, end + 1).filter(|&c| b[c] == b':') {
                        keys += 1;
                        let start = next_non_ws(b, colon + 1).context("entries has no value")?;
                        if b[start] != b'[' {
                            bail!("entries must be an array");
                        }
                        open = Some(start);
                    }
                }
                i = end;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    if keys != 1 {
        bail!("JDex registry must have exactly one entries array");
    }
    let open = open.context("JDex registry has no entries array")?;
    Ok((open, matching_close(b, open)?))
}

/// The `{`..`}` spans of the elements directly inside the array at `open`..`close`.
fn element_spans(text: &str, open: usize, close: usize) -> Result<Vec<(usize, usize)>> {
    let b = text.as_bytes();
    let mut spans = Vec::new();
    let mut start = None;
    let mut depth = 0usize;
    let mut i = open + 1;
    while i < close {
        match b[i] {
            b'"' => i = string_end(b, i)?,
            b'{' | b'[' => {
                if depth == 0 && b[i] == b'{' {
                    start = Some(i);
                }
                depth += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && b[i] == b'}' {
                    let from = start.take().context("malformed JDex entry")?;
                    spans.push((from, i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    Ok(spans)
}

/// Index of the closing quote of the JSON string that opens at `start`.
fn string_end(b: &[u8], start: usize) -> Result<usize> {
    let mut j = start + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'"' => return Ok(j),
            _ => j += 1,
        }
    }
    bail!("unterminated string in JDex registry")
}

fn matching_close(b: &[u8], open: usize) -> Result<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'"' => i = string_end(b, i)?,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    bail!("unterminated entries array in JDex registry")
}

fn next_non_ws(b: &[u8], from: usize) -> Option<usize> {
    (from..b.len()).find(|&i| !matches!(b[i], b' ' | b'\t' | b'\r' | b'\n'))
}

/// The leading spaces and tabs of the line that holds `pos`.
fn line_indent(text: &str, pos: usize) -> &str {
    let line_start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
    let line = &text[line_start..];
    let width = line.len() - line.trim_start_matches([' ', '\t']).len();
    &line[..width]
}

fn write_with_backup(registry: &Path, previous: &[u8], updated: &[u8]) -> Result<()> {
    // Write next to the real file, so a symlinked registry path stays a symlink.
    let registry = std::fs::canonicalize(registry)?;
    let permissions = std::fs::metadata(&registry)?.permissions();
    let name = registry
        .file_name()
        .context("JDex registry path has no file name")?
        .to_string_lossy()
        .into_owned();
    let backup = registry.with_file_name(format!("{name}.{}.bak", &hash(previous)[..12]));
    if !backup.exists() {
        write_atomically(&backup, previous, &permissions)?;
    }
    write_atomically(&registry, updated, &permissions)
}

/// Write to a temporary sibling with the given permissions, flush it, then rename over
/// the target so readers never see a partial file.
fn write_atomically(path: &Path, bytes: &[u8], permissions: &std::fs::Permissions) -> Result<()> {
    use std::io::Write;
    let name = path
        .file_name()
        .context("path has no file name")?
        .to_string_lossy()
        .into_owned();
    let temp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| -> Result<()> {
        let mut file = std::fs::File::create(&temp)?;
        file.set_permissions(permissions.clone())?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn normalize_request(request: &JdProposalRequest) -> Result<JdProposalRequest> {
    let label = request.label.trim();
    let rationale = request.rationale.trim();
    if request.request_key.trim().is_empty()
        || label.is_empty()
        || label.len() > MAX_LABEL
        || label.chars().any(char::is_control)
        || rationale.is_empty()
        || rationale.len() > MAX_RATIONALE
    {
        bail!("request key, a label and a bounded rationale are required");
    }
    if !is_jd_id(&request.jd_id) {
        bail!("JD ID must be an exact NN.NN");
    }
    if request.examples.len() > MAX_EXAMPLES {
        bail!("at most {MAX_EXAMPLES} examples");
    }
    let examples = request
        .examples
        .iter()
        .map(|example| {
            let example = example.trim();
            if example.is_empty()
                || example.len() > MAX_EXAMPLE
                || example.chars().any(char::is_control)
            {
                bail!("each example must be a short, nonempty reference");
            }
            Ok(example.to_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(JdProposalRequest {
        request_key: request.request_key.clone(),
        jd_id: request.jd_id.clone(),
        label: label.to_owned(),
        rationale: rationale.to_owned(),
        examples,
    })
}

/// Exact `NN.NN`: two ASCII digits, a dot, two ASCII digits.
fn is_jd_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 5
        && b[2] == b'.'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 2 || c.is_ascii_digit())
}

fn category_of(jd_id: &str) -> &str {
    &jd_id[..2]
}

/// A category exists when an approved or management entry sits in it.
fn check_category(registry: &Registry, category: &str) -> Result<()> {
    let exists = registry.entries.iter().any(|entry| {
        entry.jd_id.get(..2) == Some(category)
            && matches!(entry.state.as_deref(), Some("approved" | "management"))
    });
    if !exists {
        bail!("JD ID must sit in an existing category; none has an approved entry in {category}");
    }
    Ok(())
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn read_proposal(db: &Connection, id: &str) -> Result<JdProposal> {
    let (digest, plan, state): (String, String, String) = db
        .query_row(
            "SELECT digest,plan,state FROM jd_proposals WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .context("unknown JD ID proposal")?;
    let plan: JdProposalPlan = serde_json::from_str(&plan)?;
    if hash(&serde_json::to_vec(&plan)?) != digest {
        bail!("stored JD ID proposal digest mismatch");
    }
    Ok(JdProposal {
        id: id.into(),
        digest,
        state: serde_json::from_value(serde_json::Value::String(state))?,
        plan,
    })
}

#[cfg(test)]
mod tests;
