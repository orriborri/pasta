//! Import immutable assistant capture versions without modifying the source store.
use crate::fetcher::{ready_fetch, FetchFuture, Fetcher};
use anyhow::Result;
use chrono::{DateTime, Utc};
use kb_core::{Kind, Record, Source, SyncState};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Reads the assistant's evidence store, set by `PASTA_ASSISTANT_DATABASE`.
pub struct AssistantFetcher {
    database: Option<PathBuf>,
}

impl AssistantFetcher {
    #[must_use]
    pub const fn new(database: Option<PathBuf>) -> Self {
        Self { database }
    }

    /// Read every retained version from the configured store.
    ///
    /// # Errors
    /// Returns an error when no store is configured, so a sync that includes
    /// the assistant source says it was skipped; and errors for unreadable
    /// stores, incompatible schema, or malformed timestamps.
    pub fn read_records(&self) -> Result<Vec<Record>> {
        let Some(database) = self.database.as_deref() else {
            anyhow::bail!("PASTA_ASSISTANT_DATABASE is required");
        };
        read_database(database)
    }
}

impl Fetcher for AssistantFetcher {
    fn fetch<'a>(&'a self, _state: &'a SyncState) -> FetchFuture<'a> {
        ready_fetch(self.read_records())
    }
}

/// Read every retained version. Missing stores fail without creating an empty database.
fn read_database(path: &Path) -> Result<Vec<Record>> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(10))?;
    let mut query = db.prepare(
        "SELECT id,source,source_id,content,captured_at FROM evidence ORDER BY captured_at,id",
    )?;
    let rows = query.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    rows.map(|row| {
        let (id, origin, native, content, captured) = row?;
        let at = DateTime::parse_from_rfc3339(&captured)?.with_timezone(&Utc);
        let thread = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(&origin, &native))?)
        );
        Ok(Record {
            // The ID keeps its `vault-assistant-` form: tasks cite it as
            // `pasta_record_id`, and the indexes already hold it.
            id: format!("vault-assistant-{id}"),
            source: Source::Assistant,
            kind: Kind::Message,
            title: content
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect(),
            content,
            author: String::new(),
            participants: vec![],
            created_at: at,
            updated_at: at,
            url: format!("assistant:evidence:{id}"),
            thread_id: thread,
            entities: vec![],
            tags: vec!["original-capture".into(), format!("origin:{origin}")],
        })
    })
    .collect()
}
