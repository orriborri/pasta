use anyhow::Result;
use arrow_array::{ArrayRef, RecordBatch, StringArray};
use arrow_schema::{DataType, Field, Schema};
use chrono::{DateTime, NaiveDateTime, Utc};
use kb_core::{KbConfig, Kind, Record, Source};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;
use parquet::file::properties::WriterProperties;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

static BATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub struct ParquetStore {
    raw_dir: PathBuf,
    corpus_reads: AtomicUsize,
}

/// Every stored version of every record, read from Parquet once. Questions
/// about the corpus are answered from this snapshot, so one request that asks
/// several of them reads the files once.
pub struct Corpus {
    versions: Vec<(Record, DateTime<Utc>)>,
}

/// A record in the change feed, with the time Pasta stored this version.
#[derive(Debug, Clone)]
pub struct Change {
    pub record: Record,
    pub ingested_at: DateTime<Utc>,
}

/// One page of changes, and whether more follow it.
#[derive(Debug, Clone)]
pub struct ChangeSlice {
    pub changes: Vec<Change>,
    pub has_more: bool,
}

impl ParquetStore {
    #[must_use]
    pub fn new(config: &KbConfig) -> Self {
        Self {
            raw_dir: config.raw_dir(),
            corpus_reads: AtomicUsize::new(0),
        }
    }

    /// How many times this handle has read the corpus from Parquet.
    #[must_use]
    pub fn corpus_reads(&self) -> usize {
        self.corpus_reads.load(Ordering::Relaxed)
    }

    /// Write records to Parquet, partitioned by source/month.
    /// Uses a unique filename per sync batch to avoid overwriting previous data.
    ///
    /// # Errors
    /// Returns error if directories cannot be created or Parquet files cannot be written.
    ///
    /// # Panics
    /// Panics if a partition path has no parent directory.
    pub fn write(&self, records: &[Record]) -> Result<()> {
        self.write_at(records, Utc::now())
    }

    /// Write records as one batch ingested at `at`. The batch filename encodes `at`,
    /// which the change feed ([`Corpus::changes_after`]) reports as each record's ingestion time.
    ///
    /// # Errors
    /// Returns error if directories cannot be created or Parquet files cannot be written.
    ///
    /// # Panics
    /// Panics if a partition path has no parent directory.
    pub fn write_at(&self, records: &[Record], at: DateTime<Utc>) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }

        let batch_ts = at.format(BATCH_TS_FORMAT).to_string();
        let sequence = BATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed);

        // Group by source + month
        let mut groups: std::collections::HashMap<String, Vec<&Record>> =
            std::collections::HashMap::new();
        for r in records {
            let key = format!("{}/{}", r.source, r.created_at.format("%Y-%m"));
            groups.entry(key).or_default().push(r);
        }

        for (partition, recs) in &groups {
            let path = self.raw_dir.join(format!(
                "{partition}/{batch_ts}-{}-{sequence}.parquet",
                std::process::id()
            ));
            fs::create_dir_all(path.parent().unwrap())?;
            Self::write_batch(&path, recs)?;
        }
        Ok(())
    }

    fn write_batch(path: &Path, records: &[&Record]) -> Result<()> {
        let schema = Self::schema();
        let batch = Self::records_to_batch(records, &schema)?;

        let temporary = path.with_extension("parquet.tmp");
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        let props = WriterProperties::builder().build();
        let mut writer = ArrowWriter::try_new(file, Arc::new(schema), Some(props))?;
        writer.write(&batch)?;
        writer.close()?;
        fs::File::open(&temporary)?.sync_all()?;
        fs::rename(&temporary, path)?;
        fs::File::open(path.parent().expect("partition has a parent"))?.sync_all()?;
        Ok(())
    }

    fn records_to_batch(records: &[&Record], schema: &Schema) -> Result<RecordBatch> {
        let ids: Vec<&str> = records.iter().map(|r| r.id.as_str()).collect();
        let sources: Vec<&str> = records.iter().map(|r| r.source.as_tag()).collect();
        let kinds: Vec<&str> = records.iter().map(|r| r.kind.as_tag()).collect();
        let titles: Vec<&str> = records.iter().map(|r| r.title.as_str()).collect();
        let contents: Vec<&str> = records.iter().map(|r| r.content.as_str()).collect();
        let authors: Vec<&str> = records.iter().map(|r| r.author.as_str()).collect();
        let participants: Vec<String> = records
            .iter()
            .map(|r| serde_json::to_string(&r.participants))
            .collect::<std::result::Result<_, _>>()?;
        let participants_ref: Vec<&str> = participants
            .iter()
            .map(std::string::String::as_str)
            .collect();
        let created: Vec<String> = records.iter().map(|r| r.created_at.to_rfc3339()).collect();
        let created_ref: Vec<&str> = created.iter().map(std::string::String::as_str).collect();
        let updated: Vec<String> = records.iter().map(|r| r.updated_at.to_rfc3339()).collect();
        let updated_ref: Vec<&str> = updated.iter().map(std::string::String::as_str).collect();
        let urls: Vec<&str> = records.iter().map(|r| r.url.as_str()).collect();
        let thread_ids: Vec<&str> = records.iter().map(|r| r.thread_id.as_str()).collect();
        let entities: Vec<String> = records
            .iter()
            .map(|r| serde_json::to_string(&r.entities))
            .collect::<std::result::Result<_, _>>()?;
        let entities_ref: Vec<&str> = entities.iter().map(std::string::String::as_str).collect();
        let tags: Vec<String> = records
            .iter()
            .map(|r| serde_json::to_string(&r.tags))
            .collect::<std::result::Result<_, _>>()?;
        let tags_ref: Vec<&str> = tags.iter().map(std::string::String::as_str).collect();

        let columns: Vec<ArrayRef> = vec![
            Arc::new(StringArray::from(ids)),
            Arc::new(StringArray::from(sources)),
            Arc::new(StringArray::from(kinds)),
            Arc::new(StringArray::from(titles)),
            Arc::new(StringArray::from(contents)),
            Arc::new(StringArray::from(authors)),
            Arc::new(StringArray::from(participants_ref)),
            Arc::new(StringArray::from(created_ref)),
            Arc::new(StringArray::from(updated_ref)),
            Arc::new(StringArray::from(urls)),
            Arc::new(StringArray::from(thread_ids)),
            Arc::new(StringArray::from(entities_ref)),
            Arc::new(StringArray::from(tags_ref)),
        ];

        Ok(RecordBatch::try_new(Arc::new(schema.clone()), columns)?)
    }

    fn schema() -> Schema {
        Schema::new(vec![
            Field::new("id", DataType::Utf8, false),
            Field::new("source", DataType::Utf8, false),
            Field::new("kind", DataType::Utf8, false),
            Field::new("title", DataType::Utf8, false),
            Field::new("content", DataType::Utf8, false),
            Field::new("author", DataType::Utf8, false),
            Field::new("participants", DataType::Utf8, false),
            Field::new("created_at", DataType::Utf8, false),
            Field::new("updated_at", DataType::Utf8, false),
            Field::new("url", DataType::Utf8, false),
            Field::new("thread_id", DataType::Utf8, false),
            Field::new("entities", DataType::Utf8, false),
            Field::new("tags", DataType::Utf8, false),
        ])
    }

    /// Read the whole corpus once. Every question below is answered from the
    /// snapshot, so a caller that needs several answers reads the files once.
    ///
    /// # Errors
    /// Returns error if a Parquet file cannot be opened or parsed.
    pub fn snapshot(&self) -> Result<Corpus> {
        self.corpus_reads.fetch_add(1, Ordering::Relaxed);
        Ok(Corpus {
            versions: self.read_versions()?,
        })
    }

    /// Current records, optionally created at or after `since` and from one
    /// source (by its tag, such as `"slack"`). See [`Corpus::current`].
    ///
    /// # Errors
    /// Returns error if a Parquet file cannot be opened or parsed.
    pub fn current(
        &self,
        since: Option<DateTime<Utc>>,
        source: Option<&str>,
    ) -> Result<Vec<Record>> {
        Ok(self.snapshot()?.current(since, source))
    }

    /// The latest stored version of each record among `ids`. Legacy IDs stay
    /// resolvable here even after they are no longer current.
    ///
    /// # Errors
    /// Returns error if a Parquet file cannot be opened or parsed.
    pub fn evidence(&self, ids: &[&str]) -> Result<Vec<Record>> {
        Ok(self.snapshot()?.evidence(ids))
    }

    /// Every stored version with its ingestion time, oldest first.
    fn read_versions(&self) -> Result<Vec<(Record, DateTime<Utc>)>> {
        let mut records = Vec::new();
        let mut skipped = SkippedRecords::new();
        let mut files = walkdir(&self.raw_dir)?;
        files.sort_by(|a, b| observed_at(a).cmp(&observed_at(b)).then_with(|| a.cmp(b)));
        for path in files {
            if path.extension().is_some_and(|e| e == "parquet") {
                let ingested = ingested_at(&path);
                let file = fs::File::open(&path)?;
                let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
                let reader = builder.build()?;
                for batch in reader {
                    let batch = batch?;
                    records.extend(
                        batch_to_records(&batch, &mut skipped)
                            .into_iter()
                            .map(|r| (r, ingested)),
                    );
                }
            }
        }
        warn_once_per_value(&skipped);
        Ok(records)
    }

    /// Persist only new snapshots, retaining unchanged observations and history.
    ///
    /// # Errors
    /// Returns an error if reading or durable writing fails.
    pub fn write_changed(&self, records: &[Record]) -> Result<usize> {
        let mut latest: std::collections::HashMap<_, _> = self
            .snapshot()?
            .latest_by_id()
            .into_iter()
            .map(|r| (r.id.clone(), r.content_hash()))
            .collect();
        let changed: Vec<_> = records
            .iter()
            .filter(|record| {
                let hash = record.content_hash();
                if latest.get(&record.id) == Some(&hash) {
                    return false;
                }
                latest.insert(record.id.clone(), hash);
                true
            })
            .cloned()
            .collect();
        self.write(&changed)?;
        Ok(changed.len())
    }
}

impl Corpus {
    /// Current records: one per record, with legacy vault basename IDs retired
    /// when the same file has been observed under its collision-free ID. Sorted
    /// by current key. `since` compares creation time; `source` is a source tag.
    #[must_use]
    pub fn current(&self, since: Option<DateTime<Utc>>, source: Option<&str>) -> Vec<Record> {
        let mut current = std::collections::BTreeMap::new();
        for (record, _) in &self.versions {
            current.insert(current_key(record), record);
        }
        current
            .into_values()
            .filter(|r| since.is_none_or(|t| r.created_at >= t))
            .filter(|r| source.is_none_or(|s| r.source.to_string() == s))
            .cloned()
            .collect()
    }

    /// The latest version of each record among `ids`.
    #[must_use]
    pub fn evidence(&self, ids: &[&str]) -> Vec<Record> {
        let want: std::collections::HashSet<&str> = ids.iter().copied().collect();
        let mut latest = std::collections::BTreeMap::new();
        for (record, _) in &self.versions {
            if want.contains(record.id.as_str()) {
                latest.insert(record.id.as_str(), record);
            }
        }
        latest.into_values().cloned().collect()
    }

    /// Whether a current record belongs to the entity with this native ID: the
    /// record ID is it, ends with it, or its thread ID is it.
    #[must_use]
    pub fn has_record_for(&self, entity_id: &str) -> bool {
        let suffix = format!("-{entity_id}");
        self.current(None, None)
            .iter()
            .any(|r| r.id == entity_id || r.id.ends_with(&suffix) || r.thread_id == entity_id)
    }

    /// Latest versions whose IDs are not among `active`: records that were
    /// current before and must now leave every index.
    #[must_use]
    pub fn retired(&self, active: &std::collections::HashSet<String>) -> Vec<Record> {
        self.latest_by_id()
            .into_iter()
            .filter(|r| !active.contains(&r.id))
            .collect()
    }

    /// Changes after an opaque position, ordered by ingestion time then ID.
    /// Each record appears once, at its newest version: the one with the latest
    /// ingestion time, then the latest source timestamp. `after` is the
    /// `(ingested_at, record_id)` of the last change already seen.
    #[must_use]
    pub fn changes_after(
        &self,
        after: Option<(DateTime<Utc>, &str)>,
        source: Option<&str>,
        limit: usize,
    ) -> ChangeSlice {
        use std::collections::HashMap;

        let mut newest: HashMap<String, (Record, DateTime<Utc>)> = HashMap::new();
        for (record, ingested) in &self.versions {
            let key = current_key(record);
            let replace = newest.get(&key).is_none_or(|(current, current_ingested)| {
                (*ingested, record.updated_at) > (*current_ingested, current.updated_at)
            });
            if replace {
                newest.insert(key, (record.clone(), *ingested));
            }
        }

        let mut changes: Vec<Change> = newest
            .into_values()
            .filter(|(record, _)| source.is_none_or(|s| record.source.to_string() == s))
            .filter(|(record, ingested)| {
                after.is_none_or(|(at, id)| {
                    *ingested > at || (*ingested == at && record.id.as_str() > id)
                })
            })
            .map(|(record, ingested_at)| Change {
                record,
                ingested_at,
            })
            .collect();
        changes.sort_by(|a, b| {
            a.ingested_at
                .cmp(&b.ingested_at)
                .then_with(|| a.record.id.cmp(&b.record.id))
        });
        let has_more = changes.len() > limit;
        changes.truncate(limit);
        ChangeSlice { changes, has_more }
    }

    /// The latest stored version of every record ID, sorted by ID.
    fn latest_by_id(&self) -> Vec<Record> {
        let mut latest = std::collections::BTreeMap::new();
        for (record, _) in &self.versions {
            latest.insert(record.id.clone(), record);
        }
        latest.into_values().cloned().collect()
    }
}

/// Stable current-state identity, including aliases from legacy vault IDs.
fn current_key(record: &Record) -> String {
    if record.source == Source::Vault && !record.url.is_empty() {
        format!("vault-file:{}", record.url)
    } else {
        record.id.clone()
    }
}

// Nanosecond precision so two batches in the same second never truncate each other's file.
const BATCH_TS_FORMAT: &str = "%Y%m%d%H%M%S%9f";
const LEGACY_BATCH_TS_FORMAT: &str = "%Y%m%d%H%M%S";

fn ingested_at(path: &Path) -> DateTime<Utc> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let timestamp = stem.split('-').next().unwrap_or_default();
    [BATCH_TS_FORMAT, LEGACY_BATCH_TS_FORMAT]
        .iter()
        .find_map(|fmt| chrono::NaiveDateTime::parse_from_str(timestamp, fmt).ok())
        .map(|t| t.and_utc())
        .or_else(|| {
            fs::metadata(path)
                .and_then(|m| m.modified())
                .ok()
                .map(DateTime::<Utc>::from)
        })
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

fn walkdir(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    if !dir.exists() {
        return Ok(files);
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(walkdir(&path)?);
        } else if path.extension().is_some_and(|ext| ext == "parquet") {
            files.push(path);
        }
    }
    Ok(files)
}

fn observed_at(path: &Path) -> DateTime<Utc> {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let timestamp = name.split('-').next().unwrap_or_default();
    let Some(seconds) = timestamp.get(..14) else {
        return DateTime::<Utc>::UNIX_EPOCH;
    };
    let Ok(time) = NaiveDateTime::parse_from_str(seconds, "%Y%m%d%H%M%S") else {
        return DateTime::<Utc>::UNIX_EPOCH;
    };
    let nanos = timestamp
        .get(14..23)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    DateTime::from_timestamp(time.and_utc().timestamp(), nanos)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

fn parse_list(value: &str) -> Vec<String> {
    // Read legacy comma-separated fields as well as lossless JSON arrays.
    serde_json::from_str(value).unwrap_or_else(|_| {
        value
            .split(',')
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect()
    })
}

/// Records a read skipped because a stored value is unreadable, keyed by column
/// and bad value: how many, and the ID of the first one.
type SkippedRecords = BTreeMap<(&'static str, String), (usize, String)>;

/// Bad column values already warned about by this process.
static WARNED_VALUES: Mutex<BTreeSet<(&'static str, String)>> = Mutex::new(BTreeSet::new());

/// Count a record skipped because `column` holds the unreadable `value`.
fn note_skipped(skipped: &mut SkippedRecords, column: &'static str, value: &str, id: &str) {
    skipped
        .entry((column, value.to_string()))
        .or_insert_with(|| (0, id.to_string()))
        .0 += 1;
}

/// Warn about each bad column value once per process, with the count from
/// this read. The corpus is read on every query, so a warning per read would
/// repeat on every search.
fn warn_once_per_value(skipped: &SkippedRecords) {
    let mut warned = WARNED_VALUES.lock().unwrap_or_else(PoisonError::into_inner);
    for ((column, value), (count, first_id)) in skipped {
        if warned.insert((column, value.clone())) {
            tracing::warn!(
                column,
                value,
                count,
                first_id,
                "skipping stored records with an unreadable value; they are not read back \
                 (warned once per value)"
            );
        }
    }
}

/// The records in `batch`. A record whose source or kind is unknown, or whose
/// timestamp does not parse, is left out and counted in `skipped`: it is never
/// read back as a default value.
fn batch_to_records(batch: &RecordBatch, skipped: &mut SkippedRecords) -> Vec<Record> {
    let get_str = |name: &str| -> Option<&StringArray> {
        batch
            .column_by_name(name)
            .and_then(|c| c.as_any().downcast_ref::<StringArray>())
    };

    let Some(ids) = get_str("id") else {
        return vec![];
    };
    let sources = get_str("source");
    let kinds = get_str("kind");
    let titles = get_str("title");
    let contents = get_str("content");
    let authors = get_str("author");
    let participants = get_str("participants");
    let created_ats = get_str("created_at");
    let updated_ats = get_str("updated_at");
    let urls = get_str("url");
    let thread_ids = get_str("thread_id");
    let entities = get_str("entities");
    let tags = get_str("tags");

    (0..batch.num_rows())
        .filter_map(|i| {
            let s =
                |arr: Option<&StringArray>| arr.map(|a| a.value(i).to_string()).unwrap_or_default();
            let url = s(urls);
            let id = ids.value(i);
            let tag = sources.map_or("slack", |a| a.value(i));
            let Some(source) = parse_source(tag, &url) else {
                note_skipped(skipped, "source", tag, id);
                return None;
            };
            let kind_tag = kinds.map_or("message", |a| a.value(i));
            let Some(kind) = Kind::from_tag(kind_tag) else {
                note_skipped(skipped, "kind", kind_tag, id);
                return None;
            };
            let created = s(created_ats);
            let Some(created_at) = parse_dt(&created) else {
                note_skipped(skipped, "created_at", &created, id);
                return None;
            };
            let updated = s(updated_ats);
            let Some(updated_at) = parse_dt(&updated) else {
                note_skipped(skipped, "updated_at", &updated, id);
                return None;
            };
            Some(Record {
                id: id.to_string(),
                source,
                kind,
                title: s(titles),
                content: s(contents),
                author: s(authors),
                participants: parse_list(&s(participants)),
                created_at,
                updated_at,
                url,
                thread_id: s(thread_ids),
                entities: parse_list(&s(entities)),
                tags: parse_list(&s(tags)),
            })
        })
        .collect()
}

/// URL prefix of assistant captures, as stored before `Source::Assistant`.
const LEGACY_ASSISTANT_URL_PREFIX: &str = "assistant:evidence:";

/// The source of a stored record, or `None` when the tag is unknown. Batches
/// written before `Source::Assistant` tagged assistant captures `vault` with an
/// `assistant:evidence:` URL; they read back as assistant captures, so they need
/// no rewrite. An unknown tag, such as one from a newer build, is skipped by
/// the caller rather than misfiled as a vault note.
fn parse_source(tag: &str, url: &str) -> Option<Source> {
    match Source::from_tag(tag)? {
        Source::Vault if url.starts_with(LEGACY_ASSISTANT_URL_PREFIX) => Some(Source::Assistant),
        source => Some(source),
    }
}

/// The UTC time in an RFC 3339 string, or `None` when it does not parse.
fn parse_dt(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_written_version_stays_in_history_while_current_shows_the_newest() {
        let dir = std::env::temp_dir().join(format!(
            "parquet-history-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = ParquetStore::new(&KbConfig {
            data_dir: dir.clone(),
        });
        let mut record = Record {
            id: "vault-history".to_string(),
            source: Source::Vault,
            kind: Kind::Doc,
            title: String::new(),
            content: "first".to_string(),
            author: String::new(),
            participants: vec![],
            created_at: Utc::now(),
            updated_at: Utc::now(),
            url: String::new(),
            thread_id: String::new(),
            entities: vec![],
            tags: vec![],
        };
        store.write(std::slice::from_ref(&record)).unwrap();
        record.content = "second".to_string();
        store.write(std::slice::from_ref(&record)).unwrap();

        let history = store.snapshot().unwrap().versions.len();
        let newest = store.evidence(&["vault-history"]).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(history, 2);
        assert_eq!(newest.len(), 1);
        assert_eq!(newest[0].content, "second");
    }

    #[test]
    fn ingested_at_parses_current_and_legacy_batch_names() {
        let at = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        assert_eq!(
            ingested_at(Path::new("slack/2026-09/20260925052021123456789.parquet")),
            at("2026-09-25T05:20:21.123456789Z")
        );
        assert_eq!(
            ingested_at(Path::new("slack/2026-09/20260925052021.parquet")),
            at("2026-09-25T05:20:21Z")
        );
    }

    #[test]
    fn gitlab_source_string_round_trips() {
        let now = Utc::now();
        let record = Record {
            id: "gitlab-mr-1-2".to_string(),
            source: Source::GitLab,
            kind: Kind::Issue,
            title: String::new(),
            content: String::new(),
            author: String::new(),
            participants: vec![],
            created_at: now,
            updated_at: now,
            url: String::new(),
            thread_id: String::new(),
            entities: vec![],
            tags: vec![],
        };

        assert_eq!(record.source.as_tag(), "gitlab");
        assert_eq!(
            parse_source(record.source.as_tag(), ""),
            Some(Source::GitLab)
        );
    }

    #[test]
    fn files_source_string_round_trips() {
        assert_eq!(Source::Files.to_string(), "files");
        assert_eq!(parse_source("files", ""), Some(Source::Files));
    }

    /// Batch written by the release before `Source::Assistant`: one assistant
    /// capture (`vault-assistant-7`, Vault source, `assistant:evidence:` URL)
    /// and one vault note. Regenerate only with the code that wrote the old tags.
    const LEGACY_VAULT_CAPTURES: &[u8] =
        include_bytes!("../fixtures/legacy-vault-captures.parquet");

    #[test]
    fn legacy_vault_captures_read_back_as_assistant_and_notes_stay_vault() {
        let dir = std::env::temp_dir().join(format!("legacy-captures-{}", std::process::id()));
        let raw = dir.join("raw/vault/2026-03");
        fs::create_dir_all(&raw).unwrap();
        fs::write(
            raw.join("20260301120000000000000-legacy-0.parquet"),
            LEGACY_VAULT_CAPTURES,
        )
        .unwrap();
        let store = ParquetStore::new(&KbConfig {
            data_dir: dir.clone(),
        });

        let current = store.snapshot().unwrap().current(None, None);
        let capture = current
            .iter()
            .find(|r| r.id == "vault-assistant-7")
            .unwrap();
        let note = current
            .iter()
            .find(|r| r.id == "vault-notes-plan-md")
            .unwrap();
        let assistant = store.snapshot().unwrap().current(None, Some("assistant"));
        let vault = store.snapshot().unwrap().current(None, Some("vault"));
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(capture.source, Source::Assistant);
        assert_eq!(capture.url, "assistant:evidence:7");
        assert_eq!(capture.content, "Call the electrician");
        assert_eq!(note.source, Source::Vault);
        assert_eq!(
            assistant.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["vault-assistant-7"]
        );
        assert_eq!(
            vault.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["vault-notes-plan-md"]
        );
    }

    #[test]
    fn assistant_source_string_round_trips() {
        assert_eq!(Source::Assistant.to_string(), "assistant");
        assert_eq!(parse_source("assistant", ""), Some(Source::Assistant));
    }

    fn record_with_source(id: &str, source: Source) -> Record {
        let now = Utc::now();
        Record {
            id: id.to_string(),
            source,
            kind: Kind::Message,
            title: String::new(),
            content: String::new(),
            author: String::new(),
            participants: vec![],
            created_at: now,
            updated_at: now,
            url: String::new(),
            thread_id: String::new(),
            entities: vec![],
            tags: vec![],
        }
    }

    /// A batch holding `record` with its `column` replaced by `value`, as a
    /// newer or misspelled build would have written it.
    fn batch_with_value(record: &Record, column: &str, value: &str) -> RecordBatch {
        let schema = ParquetStore::schema();
        let batch = ParquetStore::records_to_batch(&[record], &schema).unwrap();
        let mut columns = batch.columns().to_vec();
        let column_index = schema.index_of(column).unwrap();
        columns[column_index] = Arc::new(StringArray::from(vec![value; batch.num_rows()]));
        RecordBatch::try_new(batch.schema(), columns).unwrap()
    }

    #[test]
    fn unknown_kind_or_bad_timestamp_is_skipped_not_defaulted() {
        let kind = batch_with_value(&record_with_source("kind-1", Source::Git), "kind", "future");
        let created = batch_with_value(
            &record_with_source("created-1", Source::Git),
            "created_at",
            "yesterday",
        );
        let updated = batch_with_value(
            &record_with_source("updated-1", Source::Git),
            "updated_at",
            "",
        );
        let mut skipped = SkippedRecords::new();

        assert!(batch_to_records(&kind, &mut skipped).is_empty());
        assert!(batch_to_records(&created, &mut skipped).is_empty());
        assert!(batch_to_records(&updated, &mut skipped).is_empty());

        assert_eq!(
            skipped.get(&("kind", "future".to_string())),
            Some(&(1, "kind-1".to_string()))
        );
        assert_eq!(
            skipped.get(&("created_at", "yesterday".to_string())),
            Some(&(1, "created-1".to_string()))
        );
        assert_eq!(
            skipped.get(&("updated_at", String::new())),
            Some(&(1, "updated-1".to_string()))
        );
    }

    #[test]
    fn every_kind_round_trips_through_parquet_columns() {
        let kinds = [
            Kind::Message,
            Kind::Thread,
            Kind::Issue,
            Kind::Commit,
            Kind::Doc,
            Kind::Event,
        ];
        let schema = ParquetStore::schema();
        for kind in kinds {
            let record = Record {
                kind,
                ..record_with_source("kind-round-trip", Source::Git)
            };
            let batch = ParquetStore::records_to_batch(&[&record], &schema).unwrap();
            let mut skipped = SkippedRecords::new();
            let read = batch_to_records(&batch, &mut skipped);

            assert_eq!(read.iter().map(|r| r.kind).collect::<Vec<_>>(), [kind]);
            assert!(skipped.is_empty());
        }
    }

    #[test]
    fn unknown_source_tag_is_skipped_and_known_records_still_read() {
        let dir = std::env::temp_dir().join(format!("unknown-source-tag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = ParquetStore::new(&KbConfig {
            data_dir: dir.clone(),
        });
        store
            .write(&[record_with_source("git-1", Source::Git)])
            .unwrap();

        let future = batch_with_value(
            &record_with_source("future-1", Source::Git),
            "source",
            "nope",
        );
        let unknown_dir = dir.join("raw/nope/2026-03");
        fs::create_dir_all(&unknown_dir).unwrap();
        let file =
            fs::File::create(unknown_dir.join("20260301120000000000000-future.parquet")).unwrap();
        let mut writer = ArrowWriter::try_new(file, future.schema(), None).unwrap();
        writer.write(&future).unwrap();
        writer.close().unwrap();

        let snapshot = store.snapshot().unwrap();
        let current = snapshot.current(None, None);
        let vault = snapshot.current(None, Some("vault"));
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(
            current.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["git-1"]
        );
        assert!(vault.is_empty());
    }

    #[test]
    fn skipped_records_are_counted_by_tag_with_the_first_id() {
        let batch = batch_with_value(
            &record_with_source("future-1", Source::Git),
            "source",
            "nope",
        );
        let second = batch_with_value(
            &record_with_source("future-2", Source::Git),
            "source",
            "nope",
        );
        let mut skipped = SkippedRecords::new();

        assert!(batch_to_records(&batch, &mut skipped).is_empty());
        assert!(batch_to_records(&second, &mut skipped).is_empty());

        assert_eq!(
            skipped.get(&("source", "nope".to_string())),
            Some(&(2, "future-1".to_string()))
        );
    }
}
