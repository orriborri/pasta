//! Typed, read-only query layer over the evidence graph and Parquet.
//!
//! This crate turns the evidence graph (`graph.db`) and the record source of
//! truth (Parquet) into structured, typed results: [`get_entity`],
//! [`get_related`], [`get_evidence`], [`get_context`], [`get_timeline`], and a
//! structured [`search`]. Every relation returned carries its
//! `evidence_record_id` and [`Derivation`], so a consumer can always trace a
//! claim back to a record. Nothing here writes or fetches — it only reads.

use anyhow::Result;
use chrono::{DateTime, Utc};
use kb_core::{EntityRef, KbConfig, Record, RelationKind};
use kb_storage::{Embedder, GraphStore, ParquetStore, StoredRelation};
use schemars::JsonSchema;
use serde::Serialize;
use std::sync::Arc;

/// A resolved entity with its presence and degree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct EntityView {
    /// Canonical reference string, e.g. `"linear:AB-123"`.
    pub entity: String,
    /// The typed kind tag, e.g. `"linear"`.
    pub kind: String,
    /// Whether a backing record exists for this entity in Parquet.
    pub present: bool,
    /// Number of relations where this entity is the subject.
    pub out_degree: usize,
    /// Number of relations where this entity is the object.
    pub in_degree: usize,
}

/// A relation with its evidence and provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RelationView {
    pub subject: String,
    pub predicate: String,
    pub object: String,
    pub evidence_record_id: String,
    /// Provenance: `"explicit"` or `"rule:<name>"`.
    pub derivation: String,
    pub created_at: String,
}

impl RelationView {
    fn from_stored(r: &StoredRelation) -> Self {
        Self {
            subject: r.subject.canonical(),
            predicate: r.predicate.as_tag().to_string(),
            object: r.object.canonical(),
            evidence_record_id: r.evidence_record_id.clone(),
            derivation: r.derivation.canonical(),
            created_at: r.created_at.to_rfc3339(),
        }
    }
}

/// A record resolved as evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct EvidenceView {
    pub record_id: String,
    pub source: String,
    pub kind: String,
    pub title: String,
    pub snippet: String,
    pub content: String,
    pub updated_at: String,
    pub version_hash: String,
    pub url: String,
    pub created_at: String,
}

impl EvidenceView {
    fn from_record(r: &Record) -> Self {
        let snippet: String = r.content.chars().take(400).collect();
        Self {
            record_id: r.id.clone(),
            source: r.source.to_string(),
            kind: kind_tag(r.kind).to_string(),
            title: r.title.clone(),
            snippet,
            content: r.content.clone(),
            updated_at: r.updated_at.to_rfc3339(),
            version_hash: r.content_hash(),
            url: r.url.clone(),
            created_at: r.created_at.to_rfc3339(),
        }
    }
}

/// An entity plus its relations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RelatedView {
    pub entity: EntityView,
    pub relations: Vec<RelationView>,
}

/// An entity, its relations, and the evidence behind them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ContextView {
    pub entity: EntityView,
    pub relations: Vec<RelationView>,
    pub evidence: Vec<EvidenceView>,
}

/// A single time-ordered entry touching an entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TimelineEntry {
    pub at: String,
    pub record: EvidenceView,
    pub relation: Option<RelationView>,
}

/// A typed search hit, the one result format shared by every search surface.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SearchHit {
    pub record_id: String,
    pub source: String,
    pub title: String,
    pub snippet: String,
    pub url: String,
    pub created_at: String,
    pub score: f32,
    /// The full indexed text, for display. Not serialised, so the MCP output
    /// keeps its `snippet` form.
    #[serde(skip)]
    #[schemars(skip)]
    pub content: String,
}

/// Default number of hits for [`search`].
pub const DEFAULT_SEARCH_LIMIT: usize = 10;
/// Default number of relations for [`get_related`] and [`get_context`].
pub const DEFAULT_RELATION_LIMIT: usize = 25;
/// Default number of entries for [`get_timeline`].
pub const DEFAULT_TIMELINE_LIMIT: usize = 50;
/// Default number of records for [`get_changes`].
pub const DEFAULT_CHANGES_LIMIT: usize = 200;

/// Filters applied to search hits before the limit, so a filtered search still
/// returns up to `limit` matching hits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchFilter {
    /// Only hits from this source, e.g. `"slack"`.
    pub source: Option<String>,
    /// Only records created at or after this time.
    pub created_after: Option<DateTime<Utc>>,
    /// Only records created strictly before this time.
    pub created_before: Option<DateTime<Utc>>,
    /// Only records whose author or a participant matches this name
    /// (case-insensitive).
    pub participant: Option<String>,
}

/// Candidates fetched for a search start at this many times the limit.
const SEARCH_POOL_FACTOR: usize = 4;
/// Most candidates one search will fetch from the indexes.
const SEARCH_POOL_MAX: usize = 4096;

/// The hits of one [`search`], and whether the search ran degraded.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchOutcome {
    /// Matching hits, best first, at most `limit`.
    pub hits: Vec<SearchHit>,
    /// Set when the vector half of the search failed (for example the embedder
    /// is not running) and the hits come from full-text search alone. Says
    /// what failed.
    pub degraded: Option<String>,
}

/// Hybrid search with filters applied before the limit.
///
/// The indexes are queried for a pool of candidates, which is filtered and cut
/// to `limit`. When too few candidates match, a larger pool is fetched, up to
/// [`SEARCH_POOL_MAX`]. An empty query, or a query beyond that bound, can return
/// fewer than `limit` hits. The query is embedded once, whatever the pool.
///
/// If the query cannot be embedded or the vector index cannot be searched, the
/// search falls back to full-text only and says so in
/// [`SearchOutcome::degraded`]; it never drops the vector half silently.
///
/// # Errors
/// Returns an error if the text index cannot be searched, or the filters need
/// records that cannot be read from Parquet.
pub async fn search(
    config: &KbConfig,
    embedder: Arc<Embedder>,
    query: &str,
    filter: &SearchFilter,
    limit: usize,
) -> Result<SearchOutcome> {
    let mut outcome = SearchOutcome {
        hits: Vec::new(),
        degraded: None,
    };
    if limit == 0 {
        return Ok(outcome);
    }
    let mut query_vector = match embedder.embed(query).await {
        Ok(v) => Some(v),
        Err(e) => {
            outcome.degraded = Some(degraded_reason(&e.context("embed query")));
            None
        }
    };
    let mut records = None;
    let mut pool = limit
        .saturating_mul(SEARCH_POOL_FACTOR)
        .min(SEARCH_POOL_MAX);
    loop {
        let candidates = if let Some(qv) = query_vector.clone() {
            match kb_storage::hybrid_search_by_vector(
                config,
                Arc::clone(&embedder),
                query,
                qv,
                pool,
            )
            .await
            {
                Ok(c) => c,
                Err(e) => {
                    outcome.degraded = Some(degraded_reason(&e));
                    query_vector = None;
                    continue;
                }
            }
        } else {
            kb_storage::text_search(config, query, pool)?
        };
        // Fewer candidates than asked for means the indexes have no more to give.
        let exhausted = candidates.len() < pool;
        let mut hits = filter_hits(config, &mut records, candidates, filter)?;
        if hits.len() >= limit || exhausted || pool >= SEARCH_POOL_MAX {
            hits.truncate(limit);
            outcome.hits = hits;
            return Ok(outcome);
        }
        pool = (pool * 2).min(SEARCH_POOL_MAX);
    }
}

/// Describe a failed vector search for [`SearchOutcome::degraded`].
fn degraded_reason(e: &anyhow::Error) -> String {
    format!("semantic search unavailable, results are full-text only: {e:#}")
}

/// Keep the candidates that match `filter`, in rank order. `records` caches
/// the Parquet records across calls, read on first need.
fn filter_hits(
    config: &KbConfig,
    records: &mut Option<std::collections::HashMap<String, Record>>,
    candidates: Vec<kb_storage::SearchResult>,
    filter: &SearchFilter,
) -> Result<Vec<SearchHit>> {
    let needs_record = filter.created_after.is_some()
        || filter.created_before.is_some()
        || filter.participant.is_some();
    // Only the date and participant filters read the record; the index already
    // carries the source. A candidate with no record in Parquet fails them.
    let records = if needs_record {
        if records.is_none() {
            *records = Some(
                ParquetStore::new(config)
                    .read_latest()?
                    .into_iter()
                    .map(|r| (r.id.clone(), r))
                    .collect(),
            );
        }
        records.as_ref()
    } else {
        None
    };

    Ok(candidates
        .into_iter()
        .filter(|c| filter.source.as_deref().is_none_or(|s| c.source == s))
        .filter(|c| !c.content.trim().is_empty())
        .filter(|c| {
            records.is_none_or(|rs| rs.get(&c.id).is_some_and(|r| record_matches(r, filter)))
        })
        .map(|c| {
            let snippet: String = c.content.chars().take(400).collect();
            SearchHit {
                record_id: c.id,
                source: c.source,
                title: c.title,
                snippet,
                url: c.url,
                created_at: c.created_at,
                score: c.score,
                content: c.content,
            }
        })
        .collect())
}

/// Whether a record passes the date and participant parts of `filter`.
fn record_matches(record: &Record, filter: &SearchFilter) -> bool {
    filter
        .created_after
        .is_none_or(|after| record.created_at >= after)
        && filter
            .created_before
            .is_none_or(|before| record.created_at < before)
        && filter.participant.as_deref().is_none_or(|p| {
            record.author.eq_ignore_ascii_case(p)
                || record
                    .participants
                    .iter()
                    .any(|x| x.eq_ignore_ascii_case(p))
        })
}

/// A user-supplied entity reference or relation kind that did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseRefError {
    /// Not a canonical entity reference such as `linear:AB-123`.
    Entity(String),
    /// Not a relation kind tag such as `references`.
    RelationKind(String),
}

impl std::fmt::Display for ParseRefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Entity(s) => write!(f, "invalid entity reference '{s}'"),
            Self::RelationKind(k) => write!(f, "unknown relation kind '{k}'"),
        }
    }
}

impl std::error::Error for ParseRefError {}

/// Parse a canonical entity reference such as `linear:AB-123`. Every surface
/// that takes an entity from a user goes through here.
///
/// # Errors
/// Returns [`ParseRefError::Entity`] when the text is not a canonical reference.
pub fn parse_entity_ref(s: &str) -> std::result::Result<EntityRef, ParseRefError> {
    s.parse::<EntityRef>()
        .map_err(|_| ParseRefError::Entity(s.to_string()))
}

/// Parse a relation kind tag such as `references`. Every surface that takes a
/// relation kind from a user goes through here.
///
/// # Errors
/// Returns [`ParseRefError::RelationKind`] when the tag is not a known kind.
pub fn parse_relation_kind(s: &str) -> std::result::Result<RelationKind, ParseRefError> {
    RelationKind::from_tag(s).ok_or_else(|| ParseRefError::RelationKind(s.to_string()))
}

/// A lightweight record surfaced by the incremental change feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ChangeHit {
    pub record_id: String,
    pub source: String,
    pub kind: String,
    pub title: String,
    pub url: String,
    pub author: String,
    pub participants: Vec<String>,
    pub thread_id: String,
    pub entities: Vec<String>,
    pub tags: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub ingested_at: String,
}

/// A stable, paged view of records that changed after an opaque cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ChangePage {
    pub records: Vec<ChangeHit>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

const fn kind_tag(kind: kb_core::Kind) -> &'static str {
    match kind {
        kb_core::Kind::Message => "message",
        kb_core::Kind::Thread => "thread",
        kb_core::Kind::Issue => "issue",
        kb_core::Kind::Commit => "commit",
        kb_core::Kind::Doc => "doc",
        kb_core::Kind::Event => "event",
    }
}

/// Deterministic ordering key for a stored relation.
fn order_key(r: &StoredRelation) -> (DateTime<Utc>, String) {
    (
        r.created_at,
        format!(
            "{}|{}|{}",
            r.subject.canonical(),
            r.predicate.as_tag(),
            r.object.canonical()
        ),
    )
}

/// Resolve an entity to a typed view (presence + degree).
///
/// # Errors
/// Returns error if the graph cannot be read.
pub fn get_entity(config: &KbConfig, entity: &EntityRef) -> Result<EntityView> {
    let graph = GraphStore::open(config)?;
    let (out_degree, in_degree) = graph.entity_degree(entity)?;
    // "Present" means a backing record exists; a relation endpoint with no
    // record is known but not present.
    let present = record_exists(config, entity)?;
    Ok(EntityView {
        entity: entity.canonical(),
        kind: entity.kind.as_tag().to_string(),
        present,
        out_degree,
        in_degree,
    })
}

/// The relations incident to an entity, optionally filtered by kind, ordered
/// deterministically and truncated to `limit`.
///
/// # Errors
/// Returns error if the graph cannot be read.
pub fn get_related(
    config: &KbConfig,
    entity: &EntityRef,
    kind_filter: Option<RelationKind>,
    limit: usize,
) -> Result<RelatedView> {
    let graph = GraphStore::open(config)?;
    let (out_degree, in_degree) = graph.entity_degree(entity)?;
    let mut incident = graph.relations_incident(entity)?;
    if let Some(k) = kind_filter {
        incident.retain(|r| r.predicate == k);
    }
    incident.sort_by_key(order_key);
    incident.truncate(limit);
    let relations = incident.iter().map(RelationView::from_stored).collect();
    Ok(RelatedView {
        entity: EntityView {
            entity: entity.canonical(),
            kind: entity.kind.as_tag().to_string(),
            present: record_exists(config, entity)?,
            out_degree,
            in_degree,
        },
        relations,
    })
}

/// Resolve evidence record ids to structured evidence views. Records absent
/// from Parquet are simply omitted (never fabricated).
///
/// # Errors
/// Returns error if Parquet cannot be read.
pub fn get_evidence(config: &KbConfig, record_ids: &[&str]) -> Result<Vec<EvidenceView>> {
    let parquet = ParquetStore::new(config);
    let records = parquet.get_by_ids(record_ids)?;
    let mut views: Vec<EvidenceView> = records.iter().map(EvidenceView::from_record).collect();
    views.sort_by(|a, b| a.record_id.cmp(&b.record_id));
    Ok(views)
}

/// Assemble an entity context bundle: the entity, its top relations, and the
/// evidence records behind them. Introduces no data beyond graph + Parquet.
///
/// # Errors
/// Returns error if the graph or Parquet cannot be read.
pub fn get_context(config: &KbConfig, entity: &EntityRef, limit: usize) -> Result<ContextView> {
    let related = get_related(config, entity, None, limit)?;
    let ids: Vec<String> = {
        let mut v: Vec<String> = related
            .relations
            .iter()
            .map(|r| r.evidence_record_id.clone())
            .collect();
        v.sort();
        v.dedup();
        v
    };
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let evidence = get_evidence(config, &id_refs)?;
    Ok(ContextView {
        entity: related.entity,
        relations: related.relations,
        evidence,
    })
}

/// A time-ordered list of the evidence records touching an entity, ordered by
/// the record's `created_at` with a stable tie-break on record id.
///
/// # Errors
/// Returns error if the graph or Parquet cannot be read.
pub fn get_timeline(
    config: &KbConfig,
    entity: &EntityRef,
    limit: usize,
) -> Result<Vec<TimelineEntry>> {
    let graph = GraphStore::open(config)?;
    let incident = graph.relations_incident(entity)?;

    // Resolve the distinct evidence records once.
    let mut ids: Vec<String> = incident
        .iter()
        .map(|r| r.evidence_record_id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let parquet = ParquetStore::new(config);
    let records = parquet.get_by_ids(&id_refs)?;

    // Map record id -> the first incident relation that cites it, for context.
    let mut entries: Vec<TimelineEntry> = records
        .iter()
        .map(|rec| {
            let relation = incident
                .iter()
                .find(|r| r.evidence_record_id == rec.id)
                .map(RelationView::from_stored);
            TimelineEntry {
                at: rec.created_at.to_rfc3339(),
                record: EvidenceView::from_record(rec),
                relation,
            }
        })
        .collect();

    entries.sort_by(|a, b| {
        a.at.cmp(&b.at)
            .then_with(|| a.record.record_id.cmp(&b.record.record_id))
    });
    entries.truncate(limit);
    Ok(entries)
}

/// Return a stable page of the latest version of records after an opaque cursor.
///
/// Pages are ordered by ingestion time (when Pasta stored that record version)
/// and record id. Source timestamps are not usable here: a late-fetched record can
/// carry an old `updated_at`, and a calendar event a future one, and either would
/// be skipped by a cursor keyed on them. The v2 cursor marks the ingestion-time
/// format; legacy cursors are validated and replayed once during migration.
///
/// # Errors
/// Returns an error if Parquet cannot be read or the cursor is malformed.
pub fn get_changes(
    config: &KbConfig,
    cursor: Option<&str>,
    source_filter: Option<&str>,
    limit: usize,
) -> Result<ChangePage> {
    use std::collections::HashMap;

    let parquet = ParquetStore::new(config);
    let mut latest: HashMap<String, (Record, DateTime<Utc>)> = HashMap::new();
    for (record, ingested) in parquet.read_all_ingested()? {
        let key = kb_storage::parquet_store::current_key(&record);
        let replace = latest.get(&key).is_none_or(|(current, current_ingested)| {
            (ingested, record.updated_at) > (*current_ingested, current.updated_at)
        });
        if replace {
            latest.insert(key, (record, ingested));
        }
    }

    // v1 cursors used source timestamps and could skip late arrivals. Validate
    // them but replay once when migrating to ingestion-ordered v2 cursors.
    let after = if let Some(value) = cursor.and_then(|value| value.strip_prefix("v2|")) {
        Some(parse_change_cursor(value)?)
    } else {
        if let Some(value) = cursor {
            parse_change_cursor(value)?;
        }
        None
    };
    let mut records: Vec<(Record, DateTime<Utc>)> = latest
        .into_values()
        .filter(|(record, _)| {
            source_filter.is_none_or(|source| record.source.to_string() == source)
        })
        .filter(|(record, ingested)| {
            after.as_ref().is_none_or(|(at, id)| {
                *ingested > *at || (*ingested == *at && record.id.as_str() > id.as_str())
            })
        })
        .collect();

    records.sort_by(|(a, a_at), (b, b_at)| a_at.cmp(b_at).then_with(|| a.id.cmp(&b.id)));
    let limit = limit.clamp(1, 1000);
    let has_more = records.len() > limit;
    records.truncate(limit);
    let next_cursor = records
        .last()
        .map(|(record, observed)| format!("v2|{}|{}", observed.to_rfc3339(), record.id))
        .or_else(|| cursor.map(str::to_string));
    // Entity extraction augments the change envelope; evidence bodies remain
    // the original source snapshots returned by get_evidence.
    let pipeline =
        kb_pipeline::Pipeline::new(vec![Box::new(kb_pipeline::extract::ExtractStage::new())]);
    let records = records.into_iter().flat_map(|(record, ingested)| {
        pipeline
            .run(vec![record])
            .into_iter()
            .map(move |record| (record, ingested))
    });

    let records = records
        .into_iter()
        .map(|(record, ingested)| ChangeHit {
            record_id: record.id,
            source: record.source.to_string(),
            kind: kind_tag(record.kind).to_string(),
            title: record.title,
            url: record.url,
            author: record.author,
            participants: record.participants,
            thread_id: record.thread_id,
            entities: record.entities,
            tags: record.tags,
            created_at: record.created_at.to_rfc3339(),
            updated_at: record.updated_at.to_rfc3339(),
            ingested_at: ingested.to_rfc3339(),
        })
        .collect();

    Ok(ChangePage {
        records,
        next_cursor,
        has_more,
    })
}

fn parse_change_cursor(cursor: &str) -> Result<(DateTime<Utc>, String)> {
    let (timestamp, record_id) = cursor
        .split_once('|')
        .ok_or_else(|| anyhow::anyhow!("invalid change cursor"))?;
    if record_id.is_empty() {
        return Err(anyhow::anyhow!("invalid change cursor"));
    }
    let updated_at = DateTime::parse_from_rfc3339(timestamp)
        .map_err(|_| anyhow::anyhow!("invalid change cursor"))?
        .with_timezone(&Utc);
    Ok((updated_at, record_id.to_string()))
}

/// Whether a backing record exists in Parquet for the entity. Matches the
/// record whose deterministic id or thread/native id corresponds to the ref.
fn record_exists(config: &KbConfig, entity: &EntityRef) -> Result<bool> {
    // The graph stores relation endpoints that may not have records. A record is
    // considered present when Parquet contains a record whose id ends with the
    // entity's native id (the entity id is the native portion of a record id, or
    // a thread id). This is a read-only best-effort presence check.
    let parquet = ParquetStore::new(config);
    let all = parquet.read_current()?;
    let id = &entity.id;
    Ok(all
        .iter()
        .any(|r| r.id == *id || r.id.ends_with(&format!("-{id}")) || r.thread_id == *id))
}
