//! Vault organization: the daily activity feed. Decoupled from knowledge-base
//! indexing — the daily feed reads recent kb records and kb-engine search for
//! backlinks.

use anyhow::Result;
use chrono::{Local, NaiveDate, TimeZone};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use kb_core::Record;
use kb_storage::{Embedder, ParquetStore};
use pasta_common::vault::Vault;
use std::sync::Arc;

/// One daily activity entry: (source, summary, backlinks).
type ActivityItem = (String, String, Vec<String>);

/// The current version of each record in the store. Read errors are ignored,
/// as the daily note has always done.
fn current_records(store: &ParquetStore) -> Vec<Record> {
    store.current(None, None).unwrap_or_default()
}

/// `(source, summary)` for each feed-source record created on `today`, once per record.
fn daily_candidates(records: &[Record], today: NaiveDate) -> Vec<(String, String)> {
    records
        .iter()
        .filter_map(|rec| {
            let src = rec.source.to_string();
            if !matches!(src.as_str(), "slack" | "gmail" | "linear") {
                return None;
            }
            if Local
                .from_utc_datetime(&rec.created_at.naive_utc())
                .date_naive()
                != today
            {
                return None;
            }

            let summary = if rec.title.is_empty() {
                rec.content.lines().next().unwrap_or("").to_string()
            } else {
                rec.title.clone()
            };
            if summary.trim().is_empty() {
                return None;
            }
            Some((src, summary))
        })
        .collect()
}

/// Generate the daily activity feed from recent kb-engine records. The note
/// goes in the `journal` role's folder.
///
/// # Errors
/// Returns an error when the `journal` role has no usable folder, or the daily
/// note cannot be written.
pub async fn generate_daily(vault: &Vault, embedder: Arc<Embedder>) -> Result<()> {
    let today = Local::now().format("%Y-%m-%d").to_string();
    let today_date = Local::now().date_naive();
    let daily_path = vault.daily_note(&today)?;

    // Pull the current version of each record from kb-engine's Parquet store.
    let cfg = pasta_common::config::kb_config();
    let records = current_records(&ParquetStore::new(&cfg));

    let mut activity: Vec<ActivityItem> = Vec::new(); // (source, text, backlinks)
    for (src, summary) in daily_candidates(&records, today_date) {
        // Related vault notes as backlinks, via kb-engine search.
        let backlinks: Vec<String> =
            crate::kb_search::search(embedder.clone(), &summary, Some("vault"), None, None, 3)
                .await
                .map(|s| s.results)
                .unwrap_or_default()
                .iter()
                .filter_map(|r| {
                    let t = title_of(&r.content);
                    if t.is_empty() {
                        None
                    } else {
                        Some(format!("[[{t}]]"))
                    }
                })
                .take(2)
                .collect();

        activity.push((src, summary, backlinks));
    }

    if activity.is_empty() {
        tracing::info!("daily: no activity today");
        return Ok(());
    }

    if write_daily_note(&daily_path, &today, &activity)? {
        tracing::info!(items = activity.len(), "daily: generated activity feed");
    }
    Ok(())
}

/// Write `activity` into the daily note at `daily_path` as its activity feed
/// section, replacing an earlier feed and keeping the sections after it.
///
/// Returns `Ok(false)` and leaves the note alone when it exists but cannot be
/// read: writing would replace its contents with only the feed. A missing note
/// starts empty.
///
/// # Errors
/// Returns an error when the note's folder or file cannot be written.
fn write_daily_note(daily_path: &Path, today: &str, activity: &[ActivityItem]) -> Result<bool> {
    // Format activity section grouped by source.
    let mut section = String::from("\n## 🔗 Activity Feed\n\n");
    let mut by_source: HashMap<&str, Vec<&ActivityItem>> = HashMap::new();
    for item in activity {
        by_source.entry(item.0.as_str()).or_default().push(item);
    }
    for (source, items) in &by_source {
        let heading = match *source {
            "slack" => "### Slack",
            "gmail" => "### Email",
            "linear" => "### Linear",
            _ => "### Other",
        };
        let _ = writeln!(section, "{heading}");
        for item in items {
            let link_str = if item.2.is_empty() {
                String::new()
            } else {
                format!(" → {}", item.2.join(", "))
            };
            let _ = writeln!(
                section,
                "- {}{}",
                item.1.chars().take(80).collect::<String>(),
                link_str
            );
        }
        section.push('\n');
    }

    // Write to daily note, preserving content after the activity feed section.
    let existing = match fs::read_to_string(daily_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            tracing::warn!(path = %daily_path.display(), error = %e, "cannot read the daily note; leaving it unchanged");
            return Ok(false);
        }
    };
    let updated = if existing.contains("## 🔗 Activity Feed") {
        let before = existing
            .split("## 🔗 Activity Feed")
            .next()
            .unwrap_or(&existing);
        let after_section_start =
            existing.find("## 🔗 Activity Feed").unwrap() + "## 🔗 Activity Feed".len();
        let rest = &existing[after_section_start..];
        let after = rest.find("\n## ").map_or("", |i| &rest[i..]);
        format!("{}{}{}", before.trim_end(), section, after)
    } else if existing.is_empty() {
        format!("---\ntitle: {today}\ndate: {today}\ntype: daily\n---\n\n# {today}\n{section}")
    } else {
        format!("{}\n{}", existing.trim_end(), section)
    };

    if let Some(dir) = daily_path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(daily_path, updated)?;
    Ok(true)
}

// generate_weekly retired (remove-embedded-agent-layer task 6): superseded by the KiroCrew weekly pipeline (vault -> status:ready -> Google Doc via gog).

/// kb-engine search results carry content as `"<title>\n<body>"`; the title is
/// the first line.
fn title_of(content: &str) -> String {
    content.lines().next().unwrap_or("").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use kb_core::{KbConfig, Kind, Source};

    fn record(title: &str, created_at: chrono::DateTime<Utc>) -> Record {
        Record {
            id: "slack-msg-1".to_string(),
            source: Source::Slack,
            kind: Kind::Message,
            title: title.to_string(),
            content: format!("body of {title}"),
            author: "someone".to_string(),
            participants: vec![],
            created_at,
            updated_at: created_at,
            url: String::new(),
            thread_id: String::new(),
            entities: vec![],
            tags: vec![],
        }
    }

    #[test]
    fn record_stored_in_several_versions_is_listed_once_in_daily_feed() {
        let dir = std::env::temp_dir().join(format!("pasta-daily-current-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ParquetStore::new(&KbConfig {
            data_dir: dir.clone(),
        });

        let now = Utc::now();
        store
            .write_at(&[record("first version", now)], now - Duration::hours(2))
            .unwrap();
        store
            .write_at(&[record("latest version", now)], now - Duration::hours(1))
            .unwrap();

        let records = current_records(&store);
        let today = Local.from_utc_datetime(&now.naive_utc()).date_naive();
        let items = daily_candidates(&records, today);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            items,
            vec![("slack".to_string(), "latest version".to_string())],
            "the daily feed must list the record once, with its newest title"
        );
    }

    #[tokio::test]
    async fn daily_note_without_a_journal_role_is_a_clear_error() {
        let dir =
            std::env::temp_dir().join(format!("pasta-daily-no-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("jdex-registry.json"),
            r#"{"entries":[{"jd_id":"00.01","label":"Intake","state":"management","role":"intake"}]}"#,
        )
        .unwrap();

        let embedder = Arc::new(Embedder::Ollama(kb_core::EmbeddingConfig::default()));
        let err = generate_daily(&Vault::new(&dir), embedder)
            .await
            .unwrap_err();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(err.to_string().contains("`journal` role"), "{err}");
    }

    #[test]
    fn unreadable_daily_note_is_left_byte_for_byte_unchanged() {
        let dir =
            std::env::temp_dir().join(format!("pasta-daily-unreadable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let journal = dir.join("00-09 System/00 Management/00.03 Journal");
        std::fs::create_dir_all(&journal).unwrap();
        std::fs::write(
            dir.join("jdex-registry.json"),
            r#"{"entries":[{"jd_id":"00.03","label":"Journal","state":"management","role":"journal"}]}"#,
        )
        .unwrap();
        let path = Vault::new(&dir).daily_note("2026-12-06").unwrap();
        // Not UTF-8, so it cannot be read as text.
        let bytes = b"# Today\n\xff\xfe my notes\n".to_vec();
        std::fs::write(&path, &bytes).unwrap();
        let activity = [("slack".to_string(), "new item".to_string(), vec![])];

        let logs = CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .finish();
        let result = tracing::subscriber::with_default(subscriber, || {
            write_daily_note(&path, "2026-12-06", &activity)
        });
        let after = std::fs::read(&path);
        let _ = std::fs::remove_dir_all(&dir);

        result.unwrap();
        assert_eq!(after.unwrap(), bytes);
        let logged = logs.text();
        assert!(logged.contains("WARN"), "{logged}");
        assert!(
            logged.contains(&path.display().to_string()),
            "the warning must name the daily note's path: {logged}"
        );
    }

    /// Collects tracing output so a test can assert on the warning.
    #[derive(Clone, Default)]
    struct CapturedLogs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl CapturedLogs {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl std::io::Write for CapturedLogs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn daily_note_is_written_into_the_journal_role_folder() {
        let dir = std::env::temp_dir().join(format!("pasta-daily-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let journal = dir.join("00-09 System/00 Management/00.03 Journal");
        std::fs::create_dir_all(&journal).unwrap();
        std::fs::create_dir_all(dir.join("0. Inbox/Daily")).unwrap();
        std::fs::write(
            dir.join("jdex-registry.json"),
            r#"{"entries":[{"jd_id":"00.03","label":"Journal","state":"management","role":"journal"}]}"#,
        )
        .unwrap();
        let path = Vault::new(&dir).daily_note("2026-12-06").unwrap();
        let first = [("slack".to_string(), "old item".to_string(), vec![])];
        let second = [("gmail".to_string(), "new item".to_string(), vec![])];

        write_daily_note(&path, "2026-12-06", &first).unwrap();
        let mut note = std::fs::read_to_string(&path).unwrap();
        note.push_str("\n## Notes\nmine\n");
        std::fs::write(&path, note).unwrap();
        write_daily_note(&path, "2026-12-06", &second).unwrap();

        let written = std::fs::read_to_string(journal.join("2026-12-06.md"));
        let old_inbox_empty = std::fs::read_dir(dir.join("0. Inbox/Daily"))
            .unwrap()
            .next()
            .is_none();
        let _ = std::fs::remove_dir_all(&dir);
        let written = written.expect("the daily note must be in the journal folder");
        assert!(written.contains("- new item"), "{written}");
        assert!(!written.contains("old item"), "{written}");
        assert!(written.contains("## Notes\nmine"), "{written}");
        assert!(
            old_inbox_empty,
            "nothing may be written to the old daily folder"
        );
    }
}
