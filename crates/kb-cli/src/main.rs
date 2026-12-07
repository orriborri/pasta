use anyhow::Result;
use axum::{extract::Query, http::StatusCode, routing::get, Json, Router};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use kb_core::{KbConfig, Record};
use kb_query::Kb;
use kb_storage::{Embedder, ParquetStore};
use kb_sync::indexer::RebuildScope;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "kb", about = "Knowledge base engine")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Fetch from sources and store (Parquet → `LanceDB` + Tantivy)
    Sync {
        /// Sources to sync (comma-separated); see the help below for names
        #[arg(short, long)]
        source: Option<String>,
    },
    /// Hybrid search (vector + full-text + RRF merge)
    Search {
        query: Vec<String>,
        #[arg(short, long, default_value_t = kb_query::DEFAULT_SEARCH_LIMIT)]
        limit: usize,
    },
    /// List records created within the last N days as JSON
    Recent {
        /// Look back this many days
        #[arg(long, default_value = "2")]
        days: i64,
        /// Only this source (a name from `kb sync --help`)
        #[arg(short, long)]
        source: Option<String>,
    },
    /// Page through records changed after an opaque cursor
    Changes {
        /// Opaque cursor returned by the previous changes page
        #[arg(long)]
        cursor: Option<String>,
        /// Only this source (a name from `kb sync --help`)
        #[arg(short, long)]
        source: Option<String>,
        /// Maximum records to return (1-1000)
        #[arg(short, long, default_value_t = kb_query::DEFAULT_CHANGES_LIMIT)]
        limit: usize,
        /// Emit the complete page as JSON
        #[arg(long)]
        json: bool,
    },
    /// Rebuild `LanceDB` + Tantivy from Parquet (source of truth)
    Reindex,
    /// Rebuild only the evidence graph (`graph.db`) from Parquet — no re-embedding
    GraphRebuild,
    /// Re-run pipeline on all Parquet data and rebuild indexes
    Reprocess,
    /// Start HTTP API server
    Serve {
        #[arg(short, long, default_value = "3030")]
        port: u16,
    },
    /// Resolve an entity to a typed view (presence + relation degree)
    Entity {
        /// Canonical entity reference, e.g. "linear:AB-123"
        entity: String,
        #[arg(long)]
        json: bool,
    },
    /// List the relations connected to an entity
    Related {
        /// Canonical entity reference
        entity: String,
        /// Relation kind filter, one of: `references`, `authored_by`, `participated_in`, `part_of_thread`, `mentions`, `linked_to`
        #[arg(short, long)]
        kind: Option<String>,
        #[arg(short, long, default_value_t = kb_query::DEFAULT_RELATION_LIMIT)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Resolve evidence record ids to the underlying records
    Evidence {
        /// One or more record ids
        record_ids: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show an entity context bundle (entity + relations + evidence)
    Context {
        /// Canonical entity reference
        entity: String,
        #[arg(short, long, default_value_t = kb_query::DEFAULT_RELATION_LIMIT)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show a time-ordered timeline of records touching an entity
    Timeline {
        /// Canonical entity reference
        entity: String,
        #[arg(short, long, default_value_t = kb_query::DEFAULT_TIMELINE_LIMIT)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    // The source list in `sync --help` comes from the registry, not from this file.
    let matches = Cli::command()
        .mut_subcommand("sync", |sync| {
            sync.mut_arg("source", |arg| arg.help(sync_source_help()))
        })
        .get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    let config = pasta_common::config::kb_config();

    match cli.command {
        Cmd::Sync { source } => cmd_sync(source.as_deref()).await,
        Cmd::Search { query, limit } => cmd_search(&config, &query.join(" "), limit).await,
        Cmd::Recent { days, source } => cmd_recent(&config, days, source.as_deref()),
        Cmd::Changes {
            cursor,
            source,
            limit,
            json,
        } => cmd_changes(&config, cursor.as_deref(), source.as_deref(), limit, json),
        Cmd::Reindex => cmd_reindex().await,
        Cmd::GraphRebuild => cmd_graph_rebuild().await,
        Cmd::Reprocess => cmd_reprocess().await,
        Cmd::Serve { port } => cmd_serve(&config, port).await,
        Cmd::Entity { entity, json } => cmd_entity(&config, &entity, json),
        Cmd::Related {
            entity,
            kind,
            limit,
            json,
        } => cmd_related(&config, &entity, kind.as_deref(), limit, json),
        Cmd::Evidence { record_ids, json } => cmd_evidence(&config, &record_ids, json),
        Cmd::Context {
            entity,
            limit,
            json,
        } => cmd_context(&config, &entity, limit, json),
        Cmd::Timeline {
            entity,
            limit,
            json,
        } => cmd_timeline(&config, &entity, limit, json),
    }
}

fn sync_source_help() -> String {
    format!(
        "Sources to sync, comma-separated (default: {}; every source: {})",
        kb_sync::default_sources().join(", "),
        kb_sync::source_names().join(", ")
    )
}

async fn cmd_sync(source_filter: Option<&str>) -> Result<()> {
    let sources: Vec<&str> = source_filter.map_or_else(
        || kb_sync::default_sources().into_iter().collect(),
        |list| list.split(',').collect(),
    );
    let embedder = Arc::new(Embedder::init(&pasta_common::config::get().embedding).await?);
    let model = embedder.model_name().to_string();
    let count = kb_sync::run(&sources, embedder).await?;
    if count == 0 {
        println!("No new records to sync.");
    } else {
        println!("✓ Synced {count} records (model: {model})");
    }
    Ok(())
}

async fn cmd_search(config: &KbConfig, query: &str, limit: usize) -> Result<()> {
    let embedder = Arc::new(Embedder::init(&pasta_common::config::get().embedding).await?);
    let outcome = kb_query::search(
        config,
        embedder,
        query,
        &kb_query::SearchFilter::default(),
        limit,
    )
    .await?;
    if let Some(reason) = &outcome.degraded {
        eprintln!("warning: {reason}");
    }
    let results = outcome.hits;

    if results.is_empty() {
        println!("No results found.");
        return Ok(());
    }

    for (i, r) in results.iter().enumerate() {
        println!("─── {} (score: {:.4}) ───", i + 1, r.score);
        println!("source: {} | {} | {}", r.source, r.created_at, r.title);
        println!("{}\n", r.content.trim());
    }
    Ok(())
}

fn cmd_recent(config: &KbConfig, days: i64, source: Option<&str>) -> Result<()> {
    use chrono::{Duration, Utc};
    let cutoff = Utc::now() - Duration::days(days);
    let mut records: Vec<Record> = ParquetStore::new(config).current(Some(cutoff), source)?;
    records.sort_by_key(|r| std::cmp::Reverse(r.created_at));
    println!("{}", serde_json::to_string(&records)?);
    Ok(())
}

fn cmd_changes(
    config: &KbConfig,
    cursor: Option<&str>,
    source: Option<&str>,
    limit: usize,
    json: bool,
) -> Result<()> {
    let page = kb_query::get_changes(&Kb::open(config)?, cursor, source, limit)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&page)?);
    } else if page.records.is_empty() {
        println!("No changed records.");
        if let Some(cursor) = page.next_cursor {
            println!("cursor: {cursor}");
        }
    } else {
        for record in &page.records {
            println!(
                "{}  {} [{}] {}",
                record.updated_at, record.record_id, record.source, record.title
            );
        }
        if let Some(cursor) = page.next_cursor {
            println!("cursor: {cursor}");
        }
        if page.has_more {
            println!("more records available");
        }
    }
    Ok(())
}

/// Rebuild every derived index from Parquet.
async fn cmd_reindex() -> Result<()> {
    let embedder = Arc::new(Embedder::init(&pasta_common::config::get().embedding).await?);
    let model = embedder.model_name().to_string();
    let report = kb_sync::rebuild(RebuildScope::All, embedder).await?;
    if report.records == 0 {
        println!("No records in Parquet to reindex.");
    } else {
        println!("✓ Reindexed {} records (model: {model})", report.records);
    }
    Ok(())
}

/// Rebuild every derived index from Parquet, after the evidence pipeline runs.
async fn cmd_reprocess() -> Result<()> {
    let embedder = Arc::new(Embedder::init(&pasta_common::config::get().embedding).await?);
    let model = embedder.model_name().to_string();
    let report = kb_sync::rebuild(RebuildScope::All, embedder).await?;
    if report.records == 0 {
        println!("No records in Parquet to reprocess.");
    } else {
        println!(
            "✓ Reprocessed {} records through pipeline (model: {model})",
            report.records
        );
    }
    Ok(())
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    #[serde(default = "default_limit")]
    limit: usize,
    source: Option<String>,
}

const fn default_limit() -> usize {
    10
}

/// The `/search` JSON body for a kb-query search. Field names are the HTTP
/// contract. `degraded` is present only when the vector half failed. A search
/// that failed outright is a 500, never an empty result.
fn search_body(
    outcome: Result<kb_query::SearchOutcome>,
) -> std::result::Result<Json<serde_json::Value>, (StatusCode, String)> {
    let outcome = outcome.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let results: Vec<serde_json::Value> = outcome
        .hits
        .into_iter()
        .map(|h| {
            serde_json::json!({
                "id": h.record_id,
                "source": h.source,
                "title": h.title,
                "content": h.content,
                "created_at": h.created_at,
                "score": h.score,
            })
        })
        .collect();
    let mut body = serde_json::json!({ "results": results });
    if let Some(reason) = outcome.degraded {
        body["degraded"] = serde_json::Value::String(reason);
    }
    Ok(Json(body))
}

fn cmd_entity(config: &KbConfig, entity: &str, json: bool) -> Result<()> {
    let entity = kb_query::parse_entity_ref(entity)?;
    let view = kb_query::get_entity(&Kb::open(config)?, &entity)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&view)?);
    } else {
        println!(
            "{} (kind: {}) — present: {}, out: {}, in: {}",
            view.entity, view.kind, view.present, view.out_degree, view.in_degree
        );
    }
    Ok(())
}

fn cmd_related(
    config: &KbConfig,
    entity: &str,
    kind: Option<&str>,
    limit: usize,
    json: bool,
) -> Result<()> {
    let entity = kb_query::parse_entity_ref(entity)?;
    let kind_filter = kind.map(kb_query::parse_relation_kind).transpose()?;
    let view = kb_query::get_related(&Kb::open(config)?, &entity, kind_filter, limit)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&view)?);
    } else {
        println!(
            "{} — {} relation(s):",
            view.entity.entity,
            view.relations.len()
        );
        for r in &view.relations {
            println!(
                "  {} --{}--> {}  [evidence: {}, {}]",
                r.subject, r.predicate, r.object, r.evidence_record_id, r.derivation
            );
        }
    }
    Ok(())
}

fn cmd_evidence(config: &KbConfig, record_ids: &[String], json: bool) -> Result<()> {
    let ids: Vec<&str> = record_ids.iter().map(String::as_str).collect();
    let views = kb_query::get_evidence(&Kb::open(config)?, &ids)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&views)?);
    } else if views.is_empty() {
        println!("No evidence records found.");
    } else {
        for e in &views {
            println!("─── {} [{}] {} ───", e.record_id, e.source, e.created_at);
            println!("{}", e.title);
            if !e.snippet.trim().is_empty() {
                println!("{}", e.snippet.trim());
            }
            println!();
        }
    }
    Ok(())
}

fn cmd_context(config: &KbConfig, entity: &str, limit: usize, json: bool) -> Result<()> {
    let entity = kb_query::parse_entity_ref(entity)?;
    let ctx = kb_query::get_context(&Kb::open(config)?, &entity, limit)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&ctx)?);
    } else {
        println!(
            "{} (present: {}) — {} relation(s), {} evidence record(s)",
            ctx.entity.entity,
            ctx.entity.present,
            ctx.relations.len(),
            ctx.evidence.len()
        );
        for r in &ctx.relations {
            println!(
                "  {} --{}--> {}  [{}]",
                r.subject, r.predicate, r.object, r.evidence_record_id
            );
        }
        for e in &ctx.evidence {
            println!("  evidence {} [{}]: {}", e.record_id, e.source, e.title);
        }
    }
    Ok(())
}

fn cmd_timeline(config: &KbConfig, entity: &str, limit: usize, json: bool) -> Result<()> {
    let entity = kb_query::parse_entity_ref(entity)?;
    let entries = kb_query::get_timeline(&Kb::open(config)?, &entity, limit)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
    } else if entries.is_empty() {
        println!("No timeline entries.");
    } else {
        for e in &entries {
            println!(
                "{}  {} [{}] {}",
                e.at, e.record.record_id, e.record.source, e.record.title
            );
        }
    }
    Ok(())
}

/// Rebuild only the evidence graph from Parquet. Nothing is re-embedded.
async fn cmd_graph_rebuild() -> Result<()> {
    let embedder = Arc::new(Embedder::init(&pasta_common::config::get().embedding).await?);
    let report = kb_sync::rebuild(RebuildScope::GraphOnly, embedder).await?;
    if report.records == 0 {
        println!("No records in Parquet to build a graph from.");
    } else {
        println!(
            "✓ Rebuilt evidence graph: {} entities, {} relations",
            report.entities, report.relations
        );
    }
    Ok(())
}

async fn cmd_serve(config: &KbConfig, port: u16) -> Result<()> {
    let embedder = Arc::new(Embedder::init(&pasta_common::config::get().embedding).await?);

    let cfg = config.clone();
    let app = Router::new()
        .route(
            "/search",
            get(move |q: Query<SearchQuery>| {
                let cfg = cfg.clone();
                let embedder = Arc::clone(&embedder);
                async move {
                    let filter = kb_query::SearchFilter {
                        source: q.source.clone(),
                        ..kb_query::SearchFilter::default()
                    };
                    let outcome = kb_query::search(&cfg, embedder, &q.q, &filter, q.limit).await;
                    search_body(outcome)
                }
            }),
        )
        .route("/health", get(|| async { "ok" }));

    let addr = format!("0.0.0.0:{port}");
    println!("kb serve listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    fn hit(id: &str, source: &str) -> kb_query::SearchHit {
        kb_query::SearchHit {
            record_id: id.to_string(),
            source: source.to_string(),
            title: format!("title {id}"),
            snippet: "snippet".to_string(),
            url: format!("https://example/{id}"),
            created_at: "2026-01-01T12:00:00+00:00".to_string(),
            score: 0.5,
            content: format!("full content of {id}"),
        }
    }

    #[test]
    fn search_body_keeps_the_response_field_names_and_omits_degraded_when_unset() {
        let outcome = kb_query::SearchOutcome {
            hits: vec![hit("r1", "slack")],
            degraded: None,
        };
        let body = search_body(Ok(outcome)).unwrap().0;
        assert_eq!(
            body,
            serde_json::json!({
                "results": [{
                    "id": "r1",
                    "source": "slack",
                    "title": "title r1",
                    "content": "full content of r1",
                    "created_at": "2026-01-01T12:00:00+00:00",
                    "score": 0.5
                }]
            })
        );
    }

    #[test]
    fn search_body_reports_a_degraded_search_and_keeps_its_hits() {
        let outcome = kb_query::SearchOutcome {
            hits: vec![hit("r1", "vault")],
            degraded: Some("semantic search unavailable".to_string()),
        };
        let body = search_body(Ok(outcome)).unwrap().0;
        assert_eq!(body["degraded"], "semantic search unavailable");
        assert_eq!(body["results"][0]["id"], "r1");
    }

    #[test]
    fn search_body_returns_an_error_status_when_search_fails() {
        let (status, _) = search_body(Err(anyhow::anyhow!("text index unreadable"))).unwrap_err();
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }
}
