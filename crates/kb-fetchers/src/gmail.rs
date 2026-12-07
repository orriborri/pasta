//! Read-only Gmail ingestion. Each canonical full-message snapshot is retained
//! independently; snippets are never substituted for original message bodies.
use crate::fetcher::{ready_fetch, FetchFuture, Fetcher};
use anyhow::{bail, Context, Result};
use base64::{
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
    Engine as _,
};
use chrono::{DateTime, Utc};
use kb_core::{Kind, Record, Source, SyncState};
use pasta_gmail_evidence::{message_record_id, resolve_evidence_dir, SCHEMA};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::PathBuf, time::Duration};
use tracing::info;

/// What a Gmail fetcher needs from `[gog]`. The caller builds it, so the fetcher
/// never loads config itself. Empty strings count as unset.
#[derive(Clone)]
pub struct GmailSettings {
    /// The gog executable to run.
    pub executable: PathBuf,
    /// Mailbox from `[gog] account`. `GOG_ACCOUNT` takes precedence over it.
    pub account: String,
    /// Durable evidence directory from `[gog] gmail_evidence_dir`.
    /// `PASTA_GMAIL_EVIDENCE_DIR` takes precedence over it.
    pub evidence_dir: String,
    /// `[gog] home`, passed to gog as `GOG_HOME` when non-empty.
    pub home: String,
    /// `[gog] keyring_backend`, passed as `GOG_KEYRING_BACKEND` when non-empty.
    pub keyring_backend: String,
    /// `[gog] keyring_password`, passed as `GOG_KEYRING_PASSWORD` when non-empty.
    pub keyring_password: String,
}

impl Default for GmailSettings {
    fn default() -> Self {
        Self {
            executable: "gog".into(),
            account: String::new(),
            evidence_dir: String::new(),
            home: String::new(),
            keyring_backend: String::new(),
            keyring_password: String::new(),
        }
    }
}

pub struct GmailFetcher {
    lookback_days: i64,
    account: Option<String>,
    evidence_dir: Option<PathBuf>,
    settings: GmailSettings,
}

impl GmailFetcher {
    #[must_use]
    pub const fn new(settings: GmailSettings) -> Self {
        Self {
            lookback_days: 30,
            account: None,
            evidence_dir: None,
            settings,
        }
    }

    /// Select a pinned/operator-installed gog executable without changing process PATH.
    #[must_use]
    pub fn with_gog_executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.settings.executable = path.into();
        self
    }

    /// Select the actual mailbox email, rather than an implicit default or alias.
    #[must_use]
    pub fn with_account(mut self, account: impl Into<String>) -> Self {
        self.account = Some(account.into());
        self
    }

    /// Set durable local NAS storage for original messages and attachment bytes.
    #[must_use]
    pub fn with_evidence_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.evidence_dir = Some(path.into());
        self
    }

    fn evidence_dir(&self) -> Option<PathBuf> {
        resolve_evidence_dir(self.evidence_dir.as_deref(), || {
            Some(PathBuf::from(&self.settings.evidence_dir))
        })
    }

    /// Replay verified originals into disposable Pasta indexes without Gmail access.
    /// # Errors
    /// Returns an error for missing configuration, incomplete/corrupt manifests or blobs.
    pub fn retained_records(&self) -> Result<Vec<Record>> {
        let root = self
            .evidence_dir()
            .context("configure [gog] gmail_evidence_dir or PASTA_GMAIL_EVIDENCE_DIR")?;
        attachments::read_records(&root)
    }

    fn account(&self) -> Result<String> {
        let account = self
            .account
            .clone()
            .or_else(|| std::env::var("GOG_ACCOUNT").ok().filter(|a| !a.is_empty()))
            .unwrap_or_else(|| self.settings.account.clone())
            .trim()
            .to_ascii_lowercase();
        if !account.contains('@')
            || account.starts_with('-')
            || account.chars().any(char::is_whitespace)
            || account.chars().any(char::is_control)
        {
            bail!("Gmail ingestion requires an explicit mailbox email in [gog] account or GOG_ACCOUNT; aliases and auto are unsupported");
        }
        Ok(account)
    }

    /// Fetch all matching messages, retaining full source payloads and versions.
    /// The account-scoped cursor is staged only after every page and get succeeds.
    /// The caller must persist returned records before committing staged cursors.
    ///
    /// Coverage is bounded: initial 30 days plus a one-day replay overlap;
    /// promotions/social are excluded. Attachment originals require a configured durable evidence directory.
    /// # Errors
    /// Returns an error for missing account, failed commands, malformed responses,
    /// repeated pagination tokens, invalid source dates, or mismatched identities.
    pub async fn read_records(&self, state: &SyncState) -> Result<Vec<Record>> {
        let account = self.account()?;
        let key = cursor_key(&account);
        let upper = Utc::now();
        let since = state.cursor(&key).map_or_else(
            || Ok(upper - chrono::Duration::days(self.lookback_days)),
            |s| {
                DateTime::parse_from_rfc3339(&s)
                    .map(|d| d.with_timezone(&Utc))
                    .context("invalid Gmail cursor")
            },
        )?;
        if since > upper {
            bail!("Gmail cursor is in the future");
        }
        let lower = since - chrono::Duration::days(1);
        let query = format!(
            "after:{} before:{} -category:promotions -category:social",
            lower.timestamp(),
            upper.timestamp() + 1
        );
        let records = self.fetch_query(&account, &query).await?;
        state.update_window(&key, &since.to_rfc3339(), &upper.to_rfc3339())?;
        info!(
            count = records.len(),
            "Gmail message and attachment evidence fetched"
        );
        Ok(records)
    }

    async fn fetch_query(&self, account: &str, query: &str) -> Result<Vec<Record>> {
        let mut records = Vec::new();
        let mut page: Option<String> = None;
        let mut seen_pages = HashSet::new();
        let mut seen_messages = HashSet::new();
        loop {
            let mut args: Vec<String> = [
                "gmail",
                "messages",
                "search",
                query,
                "--max",
                "100",
                "--timezone",
                "UTC",
            ]
            .map(str::to_owned)
            .into();
            if let Some(token) = &page {
                args.extend(["--page".into(), token.clone()]);
            }
            let response: SearchResult =
                serde_json::from_value(self.request(account, &args).await?)
                    .context("expected gog Gmail messages search envelope")?;
            for message in response.messages {
                validate_id(&message.id)?;
                if !seen_messages.insert(message.id.clone()) {
                    continue;
                }
                let args = vec![
                    "gmail".into(),
                    "get".into(),
                    message.id.clone(),
                    "--format".into(),
                    "full".into(),
                    "--use-indexed-attachment-ids=false".into(),
                ];
                let full = self.request(account, &args).await?;
                let parent =
                    message_to_record(account, &message.id, &message.labels, full.clone())?;
                records.extend(
                    self.retain_message(account, &message.id, &full, parent)
                        .await?,
                );
            }
            match response.next_page_token.filter(|s| !s.is_empty()) {
                Some(token) => {
                    if !seen_pages.insert(token.clone()) {
                        bail!("Gmail search repeated a pagination token");
                    }
                    page = Some(token);
                }
                None => break,
            }
        }
        Ok(records)
    }

    async fn retain_message(
        &self,
        account: &str,
        message: &str,
        full: &Value,
        mut parent: Record,
    ) -> Result<Vec<Record>> {
        let parts = attachments::discover(full)?;
        let Some(root) = self.evidence_dir() else {
            if !parts.is_empty() {
                bail!("Gmail attachments require [gog] gmail_evidence_dir or PASTA_GMAIL_EVIDENCE_DIR on durable local NAS storage");
            }
            parent.tags.retain(|tag| tag != "attachments:metadata-only");
            parent.tags.push("attachments:none-reported".into());
            parent.tags.sort();
            return Ok(vec![parent]);
        };
        let store = attachments::EvidenceStore::open(&root)?;
        let mut retained = Vec::new();
        for part in parts {
            let blob = if let Some(blob) = store.cached(account, message, &part)? {
                blob
            } else {
                let pending = store.pending()?;
                let destination = pending.path().join("download");
                if let Some(id) = &part.attachment_id {
                    if id.is_empty() || id.starts_with('-') || id.chars().any(char::is_control) {
                        bail!("invalid Gmail attachment ID");
                    }
                    let args = vec![
                        "gmail".into(),
                        "attachment".into(),
                        message.into(),
                        id.clone(),
                        "--out".into(),
                        destination
                            .to_str()
                            .context("invalid attachment storage path")?
                            .into(),
                        "--use-indexed-attachment-ids=false".into(),
                    ];
                    self.request(account, &args).await?;
                } else if let Some(data) = &part.inline_data {
                    let bytes = URL_SAFE_NO_PAD
                        .decode(data)
                        .or_else(|_| URL_SAFE.decode(data))
                        .context("invalid Gmail inline attachment base64")?;
                    std::fs::write(&destination, bytes)?;
                } else if part.size == Some(0) {
                    std::fs::write(&destination, [])?;
                } else {
                    bail!("Gmail attachment has no retrievable bytes");
                }
                store.retain(account, message, &part, &destination)?
            };
            retained.push((part, blob));
        }
        store.finish(parent, retained)
    }

    async fn request(&self, account: &str, args: &[String]) -> Result<Value> {
        let mut command = tokio::process::Command::new(&self.settings.executable);
        command
            .args([
                format!("--account={account}"),
                "--json".into(),
                "--no-input".into(),
                "--readonly".into(),
                "--wrap-untrusted=false".into(),
            ])
            .args(args)
            .kill_on_drop(true);
        let settings = &self.settings;
        for (key, value) in [
            ("GOG_HOME", &settings.home),
            ("GOG_KEYRING_BACKEND", &settings.keyring_backend),
            ("GOG_KEYRING_PASSWORD", &settings.keyring_password),
        ] {
            if !value.is_empty() {
                command.env(key, value);
            }
        }
        let output = tokio::time::timeout(Duration::from_mins(2), command.output())
            .await
            .context("gog Gmail command timed out")??;
        if !output.status.success() {
            bail!(
                "gog Gmail read failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        serde_json::from_slice(&output.stdout).context("gog Gmail returned invalid JSON")
    }
}

fn cursor_key(account: &str) -> String {
    format!("gmail_forward:v3:{:x}", Sha256::digest(account.as_bytes()))
}

fn validate_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.starts_with('-')
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        bail!("invalid Gmail native ID");
    }
    Ok(())
}

fn message_to_record(
    account: &str,
    expected_id: &str,
    labels: &[String],
    mut full: Value,
) -> Result<Record> {
    let source: FullMessage = serde_json::from_value(full.clone())
        .context("expected unsanitized gog Gmail full-message envelope")?;
    let message = source.message;
    validate_id(&message.id)?;
    validate_id(&message.thread_id)?;
    if message.id != expected_id {
        bail!("Gmail get returned a different message ID");
    }
    if !message.payload.is_object() {
        bail!("Gmail full message is missing its MIME payload");
    }
    let millis: i64 = message
        .internal_date
        .parse()
        .context("invalid Gmail internalDate")?;
    let created =
        DateTime::from_timestamp_millis(millis).context("Gmail internalDate is out of range")?;
    let mut label_ids = message.label_ids;
    label_ids.sort();
    label_ids.dedup();
    if full["message"].get("labelIds").is_some() {
        full["message"]["labelIds"] = json!(label_ids);
    }
    let mut labels = labels.to_vec();
    labels.sort();
    labels.dedup();
    let mut tags = labels.clone();
    tags.extend(label_ids.iter().map(|id| format!("gmail-label-id:{id}")));
    tags.extend([
        "evidence:gmail-api-full".into(),
        "attachments:metadata-only".into(),
        if source.body.as_ref().is_some_and(|body| !body.is_empty()) {
            "body:decoded"
        } else {
            "body:not-reported"
        }
        .into(),
    ]);
    tags.sort();
    tags.dedup();
    let content = serde_json::to_string(
        &json!({"schema":SCHEMA, "account":account, "message_id":message.id, "listed_labels":labels, "full_message":full}),
    )?;
    let thread = format!(
        "gmail-thread-{:x}",
        Sha256::digest(serde_json::to_vec(&(account, &message.thread_id))?)
    );
    let people = project_correspondents(&source.headers);
    if people.partial {
        tags.push("participants:partial".into());
        tags.sort();
    }
    Ok(Record {
        id: message_record_id(&content),
        source: Source::Gmail,
        kind: Kind::Message,
        title: source.headers.get("subject").cloned().unwrap_or_default(),
        content,
        author: people.author,
        participants: people.participants,
        created_at: created,
        updated_at: created,
        url: format!(
            "https://mail.google.com/mail/?authuser={}#all/{}",
            encode_component(account),
            message.id
        ),
        thread_id: thread,
        entities: vec![],
        tags,
    })
}

struct Correspondents {
    author: String,
    participants: Vec<String>,
    partial: bool,
}

fn project_correspondents(headers: &std::collections::HashMap<String, String>) -> Correspondents {
    let mut projection = Correspondents {
        author: String::new(),
        participants: vec![],
        partial: false,
    };
    for name in ["from", "to", "cc", "bcc"] {
        let Some(value) = headers.get(name).filter(|value| !value.is_empty()) else {
            continue;
        };
        let Ok(parsed) = mailparse::addrparse(value) else {
            projection.partial = true;
            continue;
        };
        let mut mailboxes = Vec::new();
        for address in parsed.iter() {
            match address {
                mailparse::MailAddr::Single(mailbox) => mailboxes.push(mailbox.addr.clone()),
                mailparse::MailAddr::Group(group) => {
                    mailboxes.extend(group.addrs.iter().map(|mailbox| mailbox.addr.clone()));
                }
            }
        }
        if name == "from" && mailboxes.len() == 1 {
            projection.author.clone_from(&mailboxes[0]);
        }
        projection.participants.extend(mailboxes);
    }
    projection.participants.sort();
    projection.participants.dedup();
    projection
}

fn encode_component(value: &str) -> String {
    use std::fmt::Write;
    let mut result = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            result.push(char::from(byte));
        } else {
            let _ = write!(result, "%{byte:02X}");
        }
    }
    result
}

#[derive(Deserialize)]
struct SearchResult {
    messages: Vec<SearchMessage>,
    #[serde(default, rename = "nextPageToken", alias = "next_page_token")]
    next_page_token: Option<String>,
}
#[derive(Deserialize)]
struct SearchMessage {
    id: String,
    #[serde(default)]
    labels: Vec<String>,
}
#[derive(Deserialize)]
struct FullMessage {
    message: ApiMessage,
    headers: std::collections::HashMap<String, String>,
    #[serde(default)]
    body: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiMessage {
    id: String,
    thread_id: String,
    internal_date: String,
    payload: Value,
    #[serde(default)]
    label_ids: Vec<String>,
}

impl Fetcher for GmailFetcher {
    fn fetch<'a>(&'a self, state: &'a SyncState) -> FetchFuture<'a> {
        Box::pin(self.read_records(state))
    }
}

/// Replays the retained Gmail originals with no provider calls.
pub struct GmailReplay {
    settings: GmailSettings,
}

impl GmailReplay {
    #[must_use]
    pub const fn new(settings: GmailSettings) -> Self {
        Self { settings }
    }
}

impl Fetcher for GmailReplay {
    fn fetch<'a>(&'a self, _state: &'a SyncState) -> FetchFuture<'a> {
        ready_fetch(GmailFetcher::new(self.settings.clone()).retained_records())
    }
}

#[cfg(test)]
mod tests;

mod attachments;
