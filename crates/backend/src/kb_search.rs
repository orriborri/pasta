//! Backend search, delegated to kb-query. The source, date and participant
//! filters run inside kb-query, before the limit, so this module only maps
//! kb-query's hits to the TUI's `SearchResultItem`.

use std::sync::Arc;

use chrono::{DateTime, NaiveDate, Utc};
use kb_query::SearchFilter;
use kb_storage::Embedder;
use pasta_common::ipc::SearchResultItem;

/// The result of one backend search.
#[derive(Debug)]
pub struct BackendSearch {
    /// Matching hits, best first, mapped for the TUI.
    pub results: Vec<SearchResultItem>,
    /// Set when the search ran full-text only; says why (see
    /// [`kb_query::SearchOutcome::degraded`]).
    pub degraded: Option<String>,
}

/// Search the knowledge base, mapping hits to the TUI's `SearchResultItem`.
///
/// # Errors
/// Returns an error if `after` is not a date or timestamp, or the search fails.
pub async fn search(
    embedder: Arc<Embedder>,
    query: &str,
    source: Option<&str>,
    participant: Option<&str>,
    after: Option<&str>,
    limit: usize,
) -> anyhow::Result<BackendSearch> {
    let cfg = pasta_common::config::kb_config();
    search_with_config(&cfg, embedder, query, source, participant, after, limit).await
}

/// [`search`] over an explicit knowledge base, so tests can use a temp one.
///
/// # Errors
/// Returns an error if `after` is not a date or timestamp, or the search fails.
pub async fn search_with_config(
    cfg: &kb_core::KbConfig,
    embedder: Arc<Embedder>,
    query: &str,
    source: Option<&str>,
    participant: Option<&str>,
    after: Option<&str>,
    limit: usize,
) -> anyhow::Result<BackendSearch> {
    let filter = SearchFilter {
        source: source.map(str::to_string),
        participant: participant.map(str::to_string),
        created_after: after.map(parse_after).transpose()?,
        created_before: None,
    };
    let outcome = kb_query::search(cfg, embedder, query, &filter, limit).await?;
    if let Some(reason) = &outcome.degraded {
        tracing::warn!(%reason, "TUI search ran full-text only");
    }
    let results = outcome
        .hits
        .into_iter()
        .map(|r| SearchResultItem {
            path: if r.url.is_empty() { r.record_id } else { r.url },
            source: r.source,
            participants: String::new(),
            date: r.created_at,
            content: if r.title.is_empty() {
                r.content
            } else {
                format!("{}\n{}", r.title, r.content)
            },
        })
        .collect();
    Ok(BackendSearch {
        results,
        degraded: outcome.degraded,
    })
}

/// Parse the TUI's `after` filter: an RFC 3339 timestamp, or a date taken as
/// midnight UTC.
fn parse_after(text: &str) -> anyhow::Result<DateTime<Utc>> {
    if let Ok(at) = DateTime::parse_from_rfc3339(text) {
        return Ok(at.with_timezone(&Utc));
    }
    let date = NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .map_err(|_| anyhow::anyhow!("invalid search date '{text}', expected YYYY-MM-DD"))?;
    Ok(date
        .and_hms_opt(0, 0, 0)
        .expect("midnight is a valid time")
        .and_utc())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use kb_core::{Kind, Record, Source};
    use kb_storage::{ParquetStore, VectorStore};

    fn record(id: &str, month: u32, author: &str, content: &str) -> Record {
        let at = Utc.with_ymd_and_hms(2026, month, 1, 12, 0, 0).unwrap();
        Record {
            id: id.to_string(),
            source: Source::Slack,
            kind: Kind::Message,
            title: String::new(),
            content: content.to_string(),
            author: author.to_string(),
            participants: vec![],
            created_at: at,
            updated_at: at,
            url: String::new(),
            thread_id: String::new(),
            entities: vec![],
            tags: vec![],
        }
    }

    /// Write `records` to Parquet and index their vectors, under a temp data dir.
    async fn index(config: &kb_core::KbConfig, embedder: &Arc<Embedder>, records: &[Record]) {
        ParquetStore::new(config).write(records).unwrap();
        let ids: Vec<String> = records.iter().map(|r| r.id.clone()).collect();
        let contents: Vec<String> = records.iter().map(|r| r.content.clone()).collect();
        let sources: Vec<String> = records.iter().map(|r| r.source.to_string()).collect();
        let titles = vec![String::new(); records.len()];
        let created = vec!["2026-01-01 12:00".to_string(); records.len()];
        let urls = vec![String::new(); records.len()];
        let embeddings = embedder.embed_batch(&contents).await.unwrap();
        VectorStore::new(config, Arc::clone(embedder))
            .upsert(
                &ids, &contents, &sources, &titles, &created, &urls, embeddings,
            )
            .await
            .unwrap();
    }

    #[test]
    fn parse_after_accepts_a_date_or_a_timestamp_and_rejects_other_text() {
        assert_eq!(
            parse_after("2026-05-01").unwrap(),
            Utc.with_ymd_and_hms(2026, 5, 1, 0, 0, 0).unwrap()
        );
        assert_eq!(
            parse_after("2026-05-01T09:30:00Z").unwrap(),
            Utc.with_ymd_and_hms(2026, 5, 1, 9, 30, 0).unwrap()
        );
        assert!(parse_after("last tuesday").is_err());
    }

    #[tokio::test]
    async fn date_filter_applies_before_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let config = kb_core::KbConfig {
            data_dir: dir.path().to_path_buf(),
        };
        let embedder = Arc::new(Embedder::fake(16));
        let mut records: Vec<Record> = (0..6)
            .map(|i| record(&format!("jan-{i}"), 1, "bob", &format!("budget thread {i}")))
            .collect();
        records.push(record("june-1", 6, "bob", "budget thread june"));
        index(&config, &embedder, &records).await;

        let hits = search_with_config(
            &config,
            embedder,
            "budget",
            None,
            None,
            Some("2026-05-01"),
            2,
        )
        .await
        .unwrap();
        let paths: Vec<&str> = hits.results.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, vec!["june-1"]);
    }

    #[tokio::test]
    async fn participant_filter_matches_the_record_author() {
        let dir = tempfile::tempdir().unwrap();
        let config = kb_core::KbConfig {
            data_dir: dir.path().to_path_buf(),
        };
        let embedder = Arc::new(Embedder::fake(16));
        let mut records: Vec<Record> = (0..6)
            .map(|i| record(&format!("bob-{i}"), 1, "bob", &format!("budget thread {i}")))
            .collect();
        records.push(record("alice-1", 1, "alice", "budget thread alice"));
        index(&config, &embedder, &records).await;

        let hits = search_with_config(&config, embedder, "budget", None, Some("alice"), None, 1)
            .await
            .unwrap();
        let paths: Vec<&str> = hits.results.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, vec!["alice-1"]);
    }

    #[tokio::test]
    async fn search_reports_a_degraded_search_with_its_full_text_hits() {
        let dir = tempfile::tempdir().unwrap();
        let config = kb_core::KbConfig {
            data_dir: dir.path().to_path_buf(),
        };
        let records = vec![record("r1", 1, "bob", "quarterly budget review")];
        index(&config, &Arc::new(Embedder::fake(16)), &records).await;
        kb_storage::TextIndex::open(&config)
            .unwrap()
            .upsert(&records)
            .unwrap();

        // Vectors of the wrong size cannot search the vector index.
        let mismatched = Arc::new(Embedder::fake(8));
        let search = search_with_config(&config, mismatched, "budget", None, None, None, 5)
            .await
            .unwrap();
        assert!(search.degraded.is_some());
        let paths: Vec<&str> = search.results.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, vec!["r1"]);
    }
}
