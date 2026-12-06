use anyhow::Result;
use chrono::Local;
use kb_core::{Record, Source, SyncState};
use kb_storage::{embedder, ParquetStore, TextIndex, VectorStore};
use pasta_common::vault::VaultLayout;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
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

/// Returns the feeds directory path using `VaultLayout`.
/// This ensures the feeds directory is always relative to the configured vault path.
#[must_use]
pub fn feeds_dir() -> PathBuf {
    let vault_path = Path::new(&pasta_common::config::get().general.vault_path);
    VaultLayout::new(vault_path).feeds()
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
    let parquet = ParquetStore::new(&config);

    let mut all_records: Vec<Record> = Vec::new();
    let mut successful_sources = Vec::new();

    for src in sources {
        // Each source stages its own cursors; failed sources discard them.
        let state = SyncState::open_staged(&config)?;
        // Fetch each source independently. A single source failing (e.g. an
        // expired credential) must NOT abort the whole cycle — log it and
        // continue so the remaining sources still produce feeds/records.
        let result: Result<Vec<Record>> = match *src {
            "slack" => {
                kb_fetchers::slack::SlackFetcher::new()
                    .with_lookback_days(lookback_days)
                    .fetch(&state)
                    .await
            }
            "gmail" => kb_fetchers::gmail::GmailFetcher::new().fetch(&state).await,
            "linear" => {
                kb_fetchers::linear::LinearFetcher::new()
                    .fetch(&state)
                    .await
            }
            "gitlab" => {
                kb_fetchers::gitlab::GitLabFetcher::new()
                    .fetch(&state)
                    .await
            }
            "git" => {
                let repos = pasta_common::config::get()
                    .repos
                    .iter()
                    .map(|r| r.path.clone())
                    .collect();
                kb_fetchers::git::GitFetcher::new(repos).fetch(&state)
            }
            "vault" => {
                let vault_path = &pasta_common::config::get().general.vault_path;
                kb_fetchers::vault::VaultFetcher::new(vault_path).fetch()
            }
            "calendar" => {
                let cal_ids = pasta_common::config::get().gog.calendar_ids.clone();
                kb_fetchers::calendar::CalendarFetcher::new()
                    .with_calendar_ids(cal_ids)
                    .fetch(&state)
                    .await
            }
            "gmail-evidence" => kb_fetchers::gmail::GmailFetcher::new().retained_records(),
            "assistant" => std::env::var_os("PASTA_ASSISTANT_DATABASE").map_or_else(
                || Ok(vec![]),
                |p| kb_fetchers::assistant::fetch(Path::new(&p)),
            ),
            "gdocs" => kb_fetchers::gdocs::GdocsFetcher::new().fetch(&state).await,
            _ => continue,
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

/// Index records through the pipeline and store them.
///
/// # Errors
/// Returns error if embedding, pipeline, or storage fails.
pub async fn index(records: Vec<Record>) -> Result<usize> {
    index_with_vault_writes(records, pasta_common::config::get().kb.write_vault_metadata).await
}

/// Index retained captures with no entity or discovery writes to the vault.
/// # Errors
/// Returns errors if the configured store or any index cannot be read/written.
pub async fn sync_assistant_captures() -> Result<usize> {
    let path = std::env::var_os("PASTA_ASSISTANT_DATABASE")
        .ok_or_else(|| anyhow::anyhow!("PASTA_ASSISTANT_DATABASE is required"))?;
    index_with_vault_writes(kb_fetchers::assistant::fetch(Path::new(&path))?, false).await
}

/// Rebuild Gmail search projections from verified local originals, without provider calls.
/// # Errors
/// Returns errors for missing/corrupt evidence or failed index writes.
pub async fn sync_gmail_evidence() -> Result<usize> {
    index_with_vault_writes(
        kb_fetchers::gmail::GmailFetcher::new().retained_records()?,
        false,
    )
    .await
}

async fn index_with_vault_writes(
    records: Vec<Record>,
    write_vault_metadata: bool,
) -> Result<usize> {
    let config = pasta_common::config::kb_config();
    let parquet = ParquetStore::new(&config);
    // Save complete fetched records before any transformation or API call.
    parquet.write_changed(&records)?;
    let vault_path = &pasta_common::config::get().general.vault_path;
    // Revisit durable records on every cycle, even when fetch returns no new
    // records. Hashes describe completed indexes, never merely attempted writes.
    let state = SyncState::open(&config)?;
    let current = parquet.read_current()?;
    let active_ids: std::collections::HashSet<_> =
        current.iter().map(|record| record.id.clone()).collect();
    let retired: Vec<_> = parquet
        .read_latest()?
        .into_iter()
        .filter(|record| {
            !active_ids.contains(&record.id)
                && state.get_hash(&record.id).as_deref() != Some("retired:v1")
        })
        .collect();
    let retired_ids: Vec<_> = retired.iter().map(|record| record.id.clone()).collect();
    let all_records = kb_pipeline::prepare_evidence(current, vault_path);

    // Entity management
    let kb_cfg = &pasta_common::config::get().kb;
    let allowlist = kb_pipeline::entity_manager::InternalAllowlist {
        domains: kb_cfg.internal_domains.clone(),
        slack_is_internal: kb_cfg.internal_slack,
    };
    let entity_mgr = kb_pipeline::entity_manager::EntityManager::new(vault_path, allowlist);
    if write_vault_metadata {
        let discoveries = entity_mgr.update_from_records(&all_records);
        kb_pipeline::discoveries::surface_discoveries(vault_path, &discoveries);
    }

    // Hash filter unchanged records
    let records: Vec<_> = all_records
        .into_iter()
        .filter(|r| {
            let hash = r.content_hash();
            state.get_hash(&r.id).as_deref() != Some(hash.as_str())
        })
        .collect();

    if records.is_empty() && retired_ids.is_empty() {
        return Ok(0);
    }
    info!(changed = records.len(), "records after hash filter");

    complete_indexing(&state, &records, async {
        embedder::init().await?;
        state.lock_model(embedder::model_name())?;
        let text_index = TextIndex::open(&config)?;
        text_index.remove_ids(&retired_ids)?;
        text_index.upsert(&records)?;
        let vector = VectorStore::new(&config);
        vector.remove_ids(&retired_ids).await?;
        embed_and_upsert(&vector, &records).await?;
        let graph = kb_storage::GraphStore::open(&config)?;
        let relations = kb_pipeline::relations_from_records(&records);
        graph.replace_records(&retired, &[])?;
        graph.replace_records(&records, &relations)?;
        Ok(())
    })
    .await?;
    for record in &retired {
        state.set_hash(&record.id, "retired:v1")?;
    }
    Ok(records.len())
}

async fn complete_indexing(
    state: &SyncState,
    records: &[Record],
    write_indexes: impl std::future::Future<Output = Result<()>>,
) -> Result<usize> {
    write_indexes.await?;
    // Partial hash commits are safe: their records have all indexes durable.
    for record in records {
        state.set_hash(&record.id, &record.content_hash())?;
    }
    Ok(records.len())
}

/// Convenience: fetch + index in one call (full lookback for CLI use).
///
/// # Errors
/// Returns error if fetching or indexing fails.
pub async fn run(sources: &[&str]) -> Result<usize> {
    if sources == ["gmail-evidence"] {
        return sync_gmail_evidence().await;
    }
    if sources == ["assistant"] {
        return sync_assistant_captures().await;
    }
    let records = fetch_with_lookback(sources, 30).await?;
    index(records).await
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
    let feeds_path = feeds_dir();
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

async fn embed_and_upsert(vector: &VectorStore, records: &[Record]) -> Result<()> {
    for (i, chunk) in records.chunks(50).enumerate() {
        let texts: Vec<String> = chunk
            .iter()
            .map(|r| {
                if r.title.is_empty() {
                    r.content.clone()
                } else {
                    format!("{}\n{}", r.title, r.content)
                }
            })
            .collect();
        let ids: Vec<String> = chunk.iter().map(|r| r.id.clone()).collect();
        let contents: Vec<String> = chunk.iter().map(|r| r.content.clone()).collect();
        let sources: Vec<String> = chunk.iter().map(|r| r.source.to_string()).collect();
        let titles: Vec<String> = chunk.iter().map(|r| r.title.clone()).collect();
        let created_ats: Vec<String> = chunk
            .iter()
            .map(|r| r.created_at.format("%Y-%m-%d %H:%M").to_string())
            .collect();
        let urls: Vec<String> = chunk.iter().map(|r| r.url.clone()).collect();

        let embeddings = embedder::embed_batch(&texts).await?;
        vector
            .upsert(
                &ids,
                &contents,
                &sources,
                &titles,
                &created_ats,
                &urls,
                embeddings,
            )
            .await?;
        info!(
            batch = i + 1,
            total_batches = records.len().div_ceil(50),
            "embedded"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_index_is_retried_from_saved_evidence_after_fetch_cursor_commits() {
        let directory = std::env::temp_dir().join(format!(
            "kb-retry-{}-{}",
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
        assert!(SyncState::open(&config)
            .unwrap()
            .cursor("channel")
            .is_none());
        let time = chrono::Utc::now();
        let record = Record {
            id: "slack-test".into(),
            source: Source::Slack,
            kind: kb_core::Kind::Message,
            title: "Test".into(),
            content: "Full source body".into(),
            author: String::new(),
            participants: vec![],
            created_at: time,
            updated_at: time,
            url: String::new(),
            thread_id: String::new(),
            entities: vec![],
            tags: vec![],
        };
        let parquet = ParquetStore::new(&config);
        parquet
            .write_changed(std::slice::from_ref(&record))
            .unwrap();
        state.commit_windows().unwrap();
        assert_eq!(
            SyncState::open(&config)
                .unwrap()
                .cursor("channel")
                .as_deref(),
            Some("2")
        );

        let result = complete_indexing(&state, std::slice::from_ref(&record), async {
            // Simulate a vector failure after a successful text write.
            TextIndex::open(&config)?.upsert(std::slice::from_ref(&record))?;
            anyhow::bail!("injected vector failure")
        })
        .await;
        assert!(result.is_err());
        assert!(state.get_hash(&record.id).is_none());

        // Restart, with no new fetched records: unfinished saved evidence is
        // still available and not marked completed.
        let restarted = SyncState::open(&config).unwrap();
        let pending: Vec<_> = parquet
            .read_latest()
            .unwrap()
            .into_iter()
            .filter(|r| restarted.get_hash(&r.id).as_deref() != Some(r.content_hash().as_str()))
            .collect();
        assert_eq!(pending.len(), 1);
        complete_indexing(&restarted, &pending, async { Ok(()) })
            .await
            .unwrap();
        assert_eq!(restarted.get_hash(&record.id), Some(record.content_hash()));
        let _ = fs::remove_dir_all(directory);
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
        assert!(ParquetStore::new(&config).read_latest().is_err());
        drop(state); // failed source drops its staged cursors
        assert!(SyncState::open(&config)
            .unwrap()
            .cursor("channel")
            .is_none());
        let _ = fs::remove_dir_all(directory);
    }

    /// Test that kb-sync's `write_feeds` uses `VaultLayout` instead of hardcoded path
    #[test]
    fn write_feeds_uses_vault_layout_for_feeds_dir() {
        // This test verifies that write_feeds uses VaultLayout::feeds() instead
        // of a hardcoded absolute path like "/home/orre/Obsidian/Readpeak/.feeds"

        let feeds_path = feeds_dir();

        // The path should end with .feeds
        assert!(feeds_path.to_string_lossy().ends_with("/.feeds"));

        // The path should be constructed from the vault path in config
        let config = pasta_common::config::get();
        let vault_path = Path::new(&config.general.vault_path);
        assert_eq!(feeds_path, vault_path.join(".feeds"));
    }

    /// Test that kb-sync uses configured vault path from config
    #[test]
    fn kb_sync_uses_configured_vault_path() {
        // This test verifies that kb-sync uses the vault path from config
        // rather than a hardcoded absolute path

        let config = pasta_common::config::get();
        let vault_path = Path::new(&config.general.vault_path);
        let feeds_path = feeds_dir();

        // The feeds directory should be a subdirectory of the vault path
        assert!(feeds_path.starts_with(vault_path));

        // The path should be exactly vault_path/.feeds
        assert_eq!(feeds_path, vault_path.join(".feeds"));
    }

    /// Test that `feeds_dir` returns a vault-relative path
    #[test]
    fn feeds_dir_is_vault_relative() {
        // This test verifies that feeds_dir() returns a path relative to
        // the configured vault path, not an absolute hardcoded path

        let config = pasta_common::config::get();
        let vault_path = Path::new(&config.general.vault_path);
        let feeds_path = feeds_dir();

        // The path should start with the vault path
        assert!(feeds_path.starts_with(vault_path));

        // The path should end with .feeds
        assert!(feeds_path.to_string_lossy().ends_with("/.feeds"));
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
