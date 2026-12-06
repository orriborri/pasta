pub mod indexer;
pub mod registry;

use anyhow::Result;
use chrono::Local;
use indexer::{Indexer, RebuildReport, RebuildScope};
use kb_core::{KbConfig, Record, Source, SyncState};
use kb_storage::{Embedder, GraphStore, ParquetStore, TextIndex, VectorStore};
use pasta_common::vault::Vault;
use registry::SourceRegistry;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

/// Sources that can be synced.
pub const ALL_SOURCES: &[&str] = &[
    "slack",
    "gmail",
    "linear",
    "gitlab",
    "git",
    "vault",
    "calendar",
    "gdocs",
    "assistant",
];

/// The `.feeds/` directory of `vault`.
#[must_use]
pub fn feeds_dir(vault: &Vault) -> PathBuf {
    vault.feeds()
}

/// Fetch records plus the sources that completed successfully.
pub struct FetchOutcome {
    pub records: Vec<Record>,
    pub successful_sources: Vec<String>,
}

/// Fetch records from specified sources. Does NOT index them.
/// `lookback_days` controls how far back to go for channels without cursors (default: 1 for scheduled, 30 for backfill).
///
/// # Errors
/// Returns error if any fetcher fails critically.
pub async fn fetch(sources: &[&str]) -> Result<Vec<Record>> {
    Ok(fetch_outcome(sources).await?.records)
}

/// Fetch records and preserve which sources produced authoritative snapshots.
///
/// # Errors
/// Returns error if shared fetch state cannot be opened.
pub async fn fetch_outcome(sources: &[&str]) -> Result<FetchOutcome> {
    fetch_outcome_with_lookback(sources, 1).await
}

/// Fetch with explicit lookback for first-time channels (used by backfill).
///
/// # Errors
/// Returns error if any fetcher fails critically.
pub async fn fetch_with_lookback(sources: &[&str], lookback_days: i64) -> Result<Vec<Record>> {
    Ok(fetch_outcome_with_lookback(sources, lookback_days)
        .await?
        .records)
}

async fn fetch_outcome_with_lookback(sources: &[&str], lookback_days: i64) -> Result<FetchOutcome> {
    let config = pasta_common::config::kb_config();
    let registry = SourceRegistry::from_config(pasta_common::config::get(), Vault::from_config());
    fetch_with_registry(&config, &registry, sources, lookback_days).await
}

/// Fetch each named source, committing a source's cursors only when its records
/// are saved. Registered sources run through their [`Fetcher`]; the others use
/// the legacy per-source code below.
async fn fetch_with_registry(
    config: &KbConfig,
    registry: &SourceRegistry,
    sources: &[&str],
    lookback_days: i64,
) -> Result<FetchOutcome> {
    let parquet = ParquetStore::new(config);

    let mut all_records: Vec<Record> = Vec::new();
    let mut successful_sources = Vec::new();

    for src in sources {
        // Each source stages its own cursors; failed sources discard them.
        let state = SyncState::open_staged(config)?;
        // Fetch each source independently. A single source failing (e.g. an
        // expired credential) must NOT abort the whole cycle — log it and
        // continue so the remaining sources still produce feeds/records.
        let result = if let Some(entry) = registry.get(src) {
            entry.fetcher.fetch(&state).await
        } else {
            match fetch_legacy(src, &state, lookback_days).await {
                Some(result) => result,
                None => continue,
            }
        };
        match result {
            Ok(records) => {
                parquet.write_changed(&records)?;
                state.commit_windows()?;
                successful_sources.push((*src).to_string());
                info!(source = src, count = records.len(), "fetched");
                all_records.extend(records);
            }
            Err(e) => {
                tracing::warn!(source = src, error = %e, "fetcher failed, skipping");
            }
        }
    }

    Ok(FetchOutcome {
        records: all_records,
        successful_sources,
    })
}

/// Fetch one source that has not moved onto the registry yet. `None` for a name
/// that no source has.
async fn fetch_legacy(
    src: &str,
    state: &SyncState,
    lookback_days: i64,
) -> Option<Result<Vec<Record>>> {
    Some(match src {
        "slack" => {
            kb_fetchers::slack::SlackFetcher::new()
                .with_lookback_days(lookback_days)
                .fetch(state)
                .await
        }
        "gmail" => kb_fetchers::gmail::GmailFetcher::new().fetch(state).await,
        "linear" => kb_fetchers::linear::LinearFetcher::new().fetch(state).await,
        "gitlab" => kb_fetchers::gitlab::GitLabFetcher::new().fetch(state).await,
        "calendar" => {
            let cal_ids = pasta_common::config::get().gog.calendar_ids.clone();
            kb_fetchers::calendar::CalendarFetcher::new()
                .with_calendar_ids(cal_ids)
                .fetch(state)
                .await
        }
        "gmail-evidence" => kb_fetchers::gmail::GmailFetcher::new().retained_records(),
        "assistant" => std::env::var_os("PASTA_ASSISTANT_DATABASE").map_or_else(
            || Ok(vec![]),
            |p| kb_fetchers::assistant::fetch(Path::new(&p)),
        ),
        "gdocs" => kb_fetchers::gdocs::GdocsFetcher::new().fetch(state).await,
        _ => return None,
    })
}

/// Index records through the pipeline and store them.
///
/// # Errors
/// Returns error if embedding, pipeline, or storage fails.
pub async fn index(records: Vec<Record>, embedder: Arc<Embedder>) -> Result<usize> {
    index_with_vault_writes(
        records,
        pasta_common::config::get().kb.write_vault_metadata,
        embedder,
    )
    .await
}

/// Index retained captures with no entity or discovery writes to the vault.
/// # Errors
/// Returns errors if the configured store or any index cannot be read/written.
pub async fn sync_assistant_captures(embedder: Arc<Embedder>) -> Result<usize> {
    let path = std::env::var_os("PASTA_ASSISTANT_DATABASE")
        .ok_or_else(|| anyhow::anyhow!("PASTA_ASSISTANT_DATABASE is required"))?;
    index_with_vault_writes(
        kb_fetchers::assistant::fetch(Path::new(&path))?,
        false,
        embedder,
    )
    .await
}

/// Rebuild Gmail search projections from verified local originals, without provider calls.
/// # Errors
/// Returns errors for missing/corrupt evidence or failed index writes.
pub async fn sync_gmail_evidence(embedder: Arc<Embedder>) -> Result<usize> {
    index_with_vault_writes(
        kb_fetchers::gmail::GmailFetcher::new().retained_records()?,
        false,
        embedder,
    )
    .await
}

async fn index_with_vault_writes(
    records: Vec<Record>,
    write_vault_metadata: bool,
    embedder: Arc<Embedder>,
) -> Result<usize> {
    let config = pasta_common::config::kb_config();
    let parquet = ParquetStore::new(&config);
    // Save complete fetched records before any transformation or API call.
    parquet.write_changed(&records)?;
    let vault = Vault::from_config();
    // Revisit durable records on every cycle, even when fetch returns no new
    // records. Hashes describe completed indexes, never merely attempted writes.
    let state = SyncState::open(&config)?;
    let mounted_vault_root = vault.root().exists().then(|| vault.root());
    let corpus = parquet.snapshot()?;
    let current: Vec<_> = corpus
        .current(None, None)
        .into_iter()
        .filter(|record| !is_removed_vault_note(record, mounted_vault_root))
        .collect();
    let active_ids: std::collections::HashSet<_> =
        current.iter().map(|record| record.id.clone()).collect();
    let retired = corpus.retired(&active_ids);
    let all_records = kb_pipeline::prepare_evidence(current, &vault);

    // Entity management
    let kb_cfg = &pasta_common::config::get().kb;
    let allowlist = kb_pipeline::entity_manager::InternalAllowlist {
        domains: kb_cfg.internal_domains.clone(),
        slack_is_internal: kb_cfg.internal_slack,
    };
    let entity_mgr = kb_pipeline::entity_manager::EntityManager::new(&vault, allowlist);
    if write_vault_metadata {
        let discoveries = entity_mgr.update_from_records(&all_records);
        if let Err(e) = kb_pipeline::discoveries::surface_discoveries(&vault, &discoveries) {
            tracing::warn!("discoveries not surfaced: {e}");
        }
    }

    let text = TextIndex::open(&config)?;
    let vector = VectorStore::new(&config, Arc::clone(&embedder));
    let graph = GraphStore::open(&config)?;
    Indexer::new(embedder, &text, &vector, &graph, &state)
        .sync(&all_records, &retired)
        .await
}

/// A vault note whose file has been deleted. Only records whose URL is a file
/// under the vault root count: assistant captures are also `Source::Vault` but
/// have no file. Nothing is retired while the vault root is missing (for
/// example an unmounted drive), or when the file's existence cannot be checked.
fn is_removed_vault_note(record: &Record, mounted_vault_root: Option<&Path>) -> bool {
    let Some(root) = mounted_vault_root else {
        return false;
    };
    let path = Path::new(&record.url);
    record.source == Source::Vault
        && path.starts_with(root)
        && matches!(path.try_exists(), Ok(false))
}

/// Convenience: fetch + index in one call (full lookback for CLI use).
///
/// # Errors
/// Returns error if fetching or indexing fails.
pub async fn run(sources: &[&str], embedder: Arc<Embedder>) -> Result<usize> {
    if sources == ["gmail-evidence"] {
        return sync_gmail_evidence(embedder).await;
    }
    if sources == ["assistant"] {
        return sync_assistant_captures(embedder).await;
    }
    let records = fetch_with_lookback(sources, 30).await?;
    index(records, embedder).await
}

/// Rebuild the derived indexes from the records stored in Parquet.
///
/// Used by `kb reindex`, `kb reprocess` and `kb graph-rebuild`. Evidence is
/// prepared once, here. When Parquet holds no records, nothing is written and
/// the report is all zeros.
///
/// # Errors
/// Returns error if the records cannot be read or any index write fails.
pub async fn rebuild(scope: RebuildScope, embedder: Arc<Embedder>) -> Result<RebuildReport> {
    let config = pasta_common::config::kb_config();
    let records = ParquetStore::new(&config).current(None, None)?;
    info!(count = records.len(), "records read from parquet");
    if records.is_empty() {
        return Ok(RebuildReport {
            records: 0,
            entities: 0,
            relations: 0,
        });
    }
    let records = kb_pipeline::prepare_evidence(records, &Vault::from_config());
    let state = SyncState::open(&config)?;
    let text = match scope {
        // Recreate the text index so an older on-disk schema is upgraded.
        // Hashes go first, so a failure after this point leaves nothing that
        // claims a finished index, and the next sync repopulates it.
        RebuildScope::All => {
            state.clear_hashes()?;
            TextIndex::recreate(&config)?
        }
        RebuildScope::GraphOnly => TextIndex::open(&config)?,
    };
    let vector = VectorStore::new(&config, Arc::clone(&embedder));
    let graph = GraphStore::open(&config)?;
    Indexer::new(embedder, &text, &vector, &graph, &state)
        .rebuild(&records, scope)
        .await
}

/// Write all `.feeds/` markdown files from fetched records, grouped by source.
///
/// # Errors
/// Returns an error if the feeds directory or a feed file cannot be written.
pub fn write_feeds(records: &[Record]) -> Result<()> {
    let sources = ["slack", "gmail", "linear", "gitlab", "calendar"].map(ToString::to_string);
    write_feeds_for_sources(records, &sources)
}

/// Write feeds only for sources whose fetch completed successfully. This keeps
/// a transient source failure from replacing its last good feed with a false
/// empty snapshot.
///
/// # Errors
/// Returns an error if the feeds directory or a feed file cannot be written.
pub fn write_feeds_for_sources(records: &[Record], successful_sources: &[String]) -> Result<()> {
    let feeds_path = feeds_dir(&Vault::from_config());
    fs::create_dir_all(&feeds_path)?;
    let now = Local::now().format("%Y-%m-%dT%H:%M");

    for source in feed_sources(successful_sources) {
        let source_records: Vec<&Record> = records.iter().filter(|r| r.source == source).collect();
        let name = source.to_string();
        let body = format_feed(&source_records, source);
        let content = format!("---\nsource: {name}\nfetched: {now}\n---\n\n{body}");
        let path = feeds_path.join(format!("{name}.md"));
        fs::write(path, content)?;
    }
    Ok(())
}

fn feed_sources(successful_sources: &[String]) -> Vec<Source> {
    [
        Source::Slack,
        Source::Gmail,
        Source::Linear,
        Source::GitLab,
        Source::Calendar,
    ]
    .into_iter()
    .filter(|source| {
        let name = source.to_string();
        successful_sources
            .iter()
            .any(|successful| successful == &name)
    })
    .collect()
}

fn format_feed(records: &[&Record], source: Source) -> String {
    match source {
        Source::Slack => format_slack_feed(records),
        Source::Gmail => format_gmail_feed(records),
        Source::Linear => format_linear_feed(records),
        Source::GitLab => format_gitlab_feed(records),
        Source::Calendar => format_calendar_feed(records),
        _ => String::new(),
    }
}

fn format_slack_feed(records: &[&Record]) -> String {
    let mut body = String::new();

    let dms: Vec<&&Record> = records
        .iter()
        .filter(|r| r.tags.contains(&"dm".to_string()))
        .collect();
    let channels: Vec<&&Record> = records
        .iter()
        .filter(|r| r.tags.contains(&"channel".to_string()))
        .collect();

    body.push_str("## Unread DMs\n\n");
    if dms.is_empty() {
        body.push_str("No open DMs.\n");
    } else {
        // Group by thread_id (conversation)
        let mut seen_threads = std::collections::HashSet::new();
        for r in &dms {
            if !seen_threads.insert(&r.thread_id) {
                continue;
            }
            let thread_msgs: Vec<&&&Record> =
                dms.iter().filter(|m| m.thread_id == r.thread_id).collect();
            let person = r.title.split(" - ").nth(1).unwrap_or(&r.author);
            let _ = writeln!(body, "**{person}**");
            for m in thread_msgs.iter().rev().take(3) {
                let text: String = m.content.chars().take(100).collect();
                let _ = writeln!(body, "  - {}: {}", m.author, text);
            }
            body.push('\n');
        }
    }

    body.push_str("## Unread Channels\n\n");
    if channels.is_empty() {
        body.push_str("No unread channels.\n");
    } else {
        let mut seen_threads = std::collections::HashSet::new();
        for r in &channels {
            if !seen_threads.insert(&r.thread_id) {
                continue;
            }
            let thread_msgs: Vec<&&&Record> = channels
                .iter()
                .filter(|m| m.thread_id == r.thread_id)
                .collect();
            let ch_name = r
                .title
                .split(" - ")
                .next()
                .unwrap_or("?")
                .trim_start_matches('#');
            let _ = writeln!(body, "**#{}** ({} messages)", ch_name, thread_msgs.len());
            for m in thread_msgs.iter().rev().take(5) {
                let text: String = m.content.chars().take(100).collect();
                let _ = writeln!(body, "  - {}: {}", m.author, text);
            }
            body.push('\n');
        }
    }
    body
}

fn format_gmail_feed(records: &[&Record]) -> String {
    let mut body = String::new();

    let actionable: Vec<&&Record> = records
        .iter()
        .filter(|r| !r.tags.contains(&"Gitlab".to_string()))
        .take(50)
        .collect();

    body.push_str("## Actionable Unread\n\n");
    if actionable.is_empty() {
        body.push_str("No actionable unread emails.\n");
    }
    for r in &actionable {
        let _ = writeln!(
            body,
            "- **{}** — {} ({})",
            r.author,
            r.title,
            r.created_at.format("%b %d")
        );
    }

    let gitlab: Vec<&&Record> = records
        .iter()
        .filter(|r| r.tags.contains(&"Gitlab".to_string()))
        .collect();
    if !gitlab.is_empty() {
        let _ = write!(body, "\n## GitLab Notifications ({})\n\n", gitlab.len());
        for r in gitlab.iter().take(5) {
            let _ = writeln!(body, "- {} ({})", r.title, r.created_at.format("%b %d"));
        }
        if gitlab.len() > 5 {
            let _ = writeln!(body, "- ...and {} more", gitlab.len() - 5);
        }
    }
    body
}

fn format_linear_feed(records: &[&Record]) -> String {
    let mut body = String::new();

    body.push_str("## Open Issues\n\n");
    if records.is_empty() {
        body.push_str("No assigned issues.\n");
    } else {
        body.push_str("| Issue | Status | Project |\n|-------|--------|--------|\n");
        for r in records {
            let status = r.tags.first().map_or("-", String::as_str);
            let project = r.tags.get(1).map_or("-", String::as_str);
            let link = if r.url.is_empty() {
                r.title.clone()
            } else {
                format!("[{}]({})", r.title, r.url)
            };
            let _ = writeln!(body, "| {link} | {status} | {project} |");
        }
    }
    body
}

fn format_gitlab_feed(records: &[&Record]) -> String {
    const REVIEW_REQUEST: &str = "category:review-request";
    const AUTHORED: &str = "category:authored";
    const TODO: &str = "category:todo";

    fn write_section(body: &mut String, heading: &str, empty: &str, records: &[&&Record]) {
        let _ = writeln!(body, "## {heading}\n");
        if records.is_empty() {
            let _ = writeln!(body, "{empty}\n");
            return;
        }
        for record in records {
            if record.url.is_empty() {
                let _ = writeln!(body, "- {}", record.title);
            } else {
                let _ = writeln!(body, "- [{}]({})", record.title, record.url);
            }
        }
        body.push('\n');
    }

    let review_requests: Vec<&&Record> = records
        .iter()
        .filter(|record| record.tags.iter().any(|tag| tag == REVIEW_REQUEST))
        .collect();
    let authored: Vec<&&Record> = records
        .iter()
        .filter(|record| record.tags.iter().any(|tag| tag == AUTHORED))
        .collect();
    let todos: Vec<&&Record> = records
        .iter()
        .filter(|record| record.tags.iter().any(|tag| tag == TODO))
        .collect();

    let mut body = String::new();
    write_section(
        &mut body,
        "Review Requested",
        "No reviews pending.",
        &review_requests,
    );
    write_section(&mut body, "My MRs", "No open merge requests.", &authored);
    write_section(&mut body, "Todos / Mentions", "No pending todos.", &todos);
    body
}

fn format_calendar_feed(records: &[&Record]) -> String {
    use chrono::{Local, TimeZone};

    let mut body = String::new();
    let today = Local::now().date_naive();

    // Split into today vs upcoming
    let mut today_events: Vec<&Record> = Vec::new();
    let mut upcoming_events: Vec<&Record> = Vec::new();

    for r in records {
        let local_date = Local
            .from_utc_datetime(&r.created_at.naive_utc())
            .date_naive();
        if local_date == today {
            today_events.push(r);
        } else if local_date > today {
            upcoming_events.push(r);
        }
    }

    // Sort by time
    today_events.sort_by_key(|r| r.created_at);
    upcoming_events.sort_by_key(|r| r.created_at);

    body.push_str("## Today's Meetings\n\n");
    if today_events.is_empty() {
        body.push_str("No meetings today.\n");
    } else {
        for r in &today_events {
            let local_time = Local
                .from_utc_datetime(&r.created_at.naive_utc())
                .format("%H:%M");
            let _ = writeln!(body, "- **{}** — {}", r.title, local_time);
            if !r.content.is_empty() && r.content != r.title {
                let preview: String = r.content.chars().take(80).collect();
                let _ = writeln!(body, "  {preview}");
            }
        }
    }

    body.push_str("\n## Upcoming Events\n\n");
    if upcoming_events.is_empty() {
        body.push_str("No upcoming events.\n");
    } else {
        for r in upcoming_events.iter().take(15) {
            let local_dt = Local.from_utc_datetime(&r.created_at.naive_utc());
            let _ = writeln!(
                body,
                "- **{}** — {}",
                r.title,
                local_dt.format("%a %b %d %H:%M")
            );
        }
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_fetchers::fetcher::{FetchFuture, Fetcher};
    use registry::SourceEntry;

    fn vault_record(url: &str) -> Record {
        let now = chrono::Utc::now();
        Record {
            id: Record::make_id(Source::Vault, url),
            source: Source::Vault,
            kind: kb_core::Kind::Doc,
            title: String::new(),
            content: "body".into(),
            author: String::new(),
            participants: vec![],
            created_at: now,
            updated_at: now,
            url: url.into(),
            thread_id: String::new(),
            entities: vec![],
            tags: vec![],
        }
    }

    #[test]
    fn only_vault_files_missing_under_a_mounted_root_are_removed() {
        let vault = tempfile::tempdir().unwrap();
        let present = vault.path().join("present.md");
        fs::write(&present, "body").unwrap();
        let missing = vault.path().join("missing.md");
        let root = Some(vault.path());

        assert!(is_removed_vault_note(
            &vault_record(&missing.to_string_lossy()),
            root
        ));
        assert!(!is_removed_vault_note(
            &vault_record(&present.to_string_lossy()),
            root
        ));
        // Assistant captures are Source::Vault but have no file.
        assert!(!is_removed_vault_note(
            &vault_record("assistant:evidence:42"),
            root
        ));
        // A file outside the configured vault is not this vault's to retire.
        assert!(!is_removed_vault_note(
            &vault_record("/elsewhere/missing.md"),
            root
        ));
        // An unmounted vault retires nothing.
        assert!(!is_removed_vault_note(
            &vault_record(&missing.to_string_lossy()),
            None
        ));
        let mut slack = vault_record(&missing.to_string_lossy());
        slack.source = Source::Slack;
        assert!(!is_removed_vault_note(&slack, root));
    }

    #[test]
    fn failed_raw_write_does_not_commit_fetch_cursor() {
        let directory = std::env::temp_dir().join(format!(
            "kb-write-failure-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let config = kb_core::KbConfig {
            data_dir: directory.clone(),
        };
        let state = SyncState::open_staged(&config).unwrap();
        state.update_window("channel", "1", "2").unwrap();
        fs::write(config.raw_dir(), "a file blocks the raw directory").unwrap();
        assert!(ParquetStore::new(&config).current(None, None).is_err());
        drop(state); // failed source drops its staged cursors
        assert!(SyncState::open(&config)
            .unwrap()
            .cursor("channel")
            .is_none());
        let _ = fs::remove_dir_all(directory);
    }

    /// `.feeds/` is a folder directly under the vault root it is given.
    #[test]
    fn feeds_dir_is_under_the_vault_root() {
        let root = std::env::temp_dir().join(format!("pasta-feeds-root-{}", std::process::id()));
        let vault = Vault::new(&root);

        assert_eq!(feeds_dir(&vault), root.join(".feeds"));
    }

    /// Each vault gets its own feeds folder, so a feeds write follows the vault it is given.
    #[test]
    fn feeds_dir_follows_the_vault_it_is_given() {
        let first = Vault::new("/scratch/vault-one");
        let second = Vault::new("/scratch/vault-two");

        assert_eq!(feeds_dir(&first), Path::new("/scratch/vault-one/.feeds"));
        assert_eq!(feeds_dir(&second), Path::new("/scratch/vault-two/.feeds"));
    }

    /// A fake registered source. It stages a cursor, then returns its records,
    /// or fails after staging so the test can see the cursor is discarded.
    struct FakeFetcher {
        cursor: &'static str,
        records: Vec<Record>,
        fail: bool,
    }

    impl Fetcher for FakeFetcher {
        fn fetch<'a>(&'a self, state: &'a SyncState) -> FetchFuture<'a> {
            Box::pin(async move {
                state.update_window(self.cursor, "1", "2")?;
                if self.fail {
                    anyhow::bail!("expired credential");
                }
                Ok(self.records.clone())
            })
        }
    }

    fn fake_entry(name: &'static str, cursor: &'static str, id: &str, fail: bool) -> SourceEntry {
        let now = chrono::Utc::now();
        let record = Record {
            id: Record::make_id(Source::Vault, id),
            source: Source::Vault,
            kind: kb_core::Kind::Doc,
            title: id.into(),
            content: "body".into(),
            author: String::new(),
            participants: vec![],
            created_at: now,
            updated_at: now,
            url: id.into(),
            thread_id: String::new(),
            entities: vec![],
            tags: vec![],
        };
        SourceEntry {
            name,
            fetcher: Box::new(FakeFetcher {
                cursor,
                records: vec![record],
                fail,
            }),
            feed: None,
        }
    }

    #[tokio::test]
    async fn failing_source_discards_its_cursor_and_the_others_commit() {
        let dir = tempfile::tempdir().unwrap();
        let config = kb_core::KbConfig {
            data_dir: dir.path().join("kb"),
        };
        let registry = SourceRegistry::new(vec![
            fake_entry("first", "first-cursor", "first-note", false),
            fake_entry("broken", "broken-cursor", "broken-note", true),
            fake_entry("last", "last-cursor", "last-note", false),
        ]);

        let outcome = fetch_with_registry(&config, &registry, &["first", "broken", "last"], 1)
            .await
            .unwrap();

        assert_eq!(outcome.successful_sources, ["first", "last"]);
        let fetched: Vec<&str> = outcome.records.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(fetched, ["first-note", "last-note"]);
        let state = SyncState::open(&config).unwrap();
        assert!(state.cursor("first-cursor").is_some());
        assert!(state.cursor("last-cursor").is_some());
        assert!(state.cursor("broken-cursor").is_none());
        let stored: Vec<String> = ParquetStore::new(&config)
            .current(None, None)
            .unwrap()
            .into_iter()
            .map(|r| r.title)
            .collect();
        assert!(stored.contains(&"first-note".to_string()));
        assert!(stored.contains(&"last-note".to_string()));
        assert!(!stored.contains(&"broken-note".to_string()));
    }

    #[test]
    fn failed_source_is_excluded_from_feed_rewrites() {
        let successful = vec!["slack".to_string(), "linear".to_string()];

        let sources = feed_sources(&successful);

        assert!(sources.contains(&Source::Slack));
        assert!(sources.contains(&Source::Linear));
        assert!(!sources.contains(&Source::GitLab));
    }

    #[test]
    fn gitlab_feed_groups_current_work_by_category() {
        let now = chrono::Utc::now();
        let record = |title: &str, url: &str, category: &str| Record {
            id: Record::make_id(Source::GitLab, title),
            source: Source::GitLab,
            kind: kb_core::Kind::Issue,
            title: title.to_string(),
            content: String::new(),
            author: String::new(),
            participants: vec![],
            created_at: now,
            updated_at: now,
            url: url.to_string(),
            thread_id: String::new(),
            entities: vec![],
            tags: vec![category.to_string()],
        };
        let records = [
            record(
                "Review MR",
                "https://gitlab.example/review",
                "category:review-request",
            ),
            record(
                "My MR",
                "https://gitlab.example/authored",
                "category:authored",
            ),
            record("Mention", "https://gitlab.example/todo", "category:todo"),
        ];
        let refs: Vec<&Record> = records.iter().collect();

        let feed = format_gitlab_feed(&refs);

        assert!(feed.contains("## Review Requested"));
        assert!(feed.contains("[Review MR](https://gitlab.example/review)"));
        assert!(feed.contains("## My MRs"));
        assert!(feed.contains("[My MR](https://gitlab.example/authored)"));
        assert!(feed.contains("## Todos / Mentions"));
        assert!(feed.contains("[Mention](https://gitlab.example/todo)"));
    }
}
