use anyhow::Result;
use axum::{extract::Query, routing::get, Json, Router};
use clap::{Parser, Subcommand};
use kb_core::{KbConfig, Record};
use kb_storage::{hybrid_search, Embedder, ParquetStore};
use kb_sync::indexer::RebuildScope;
use serde::{Deserialize, Serialize};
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
        /// Sources to sync: slack, gmail, linear, git, vault, calendar, gdocs, assistant, gmail-evidence (local replay; comma-separated, default: all)
        #[arg(short, long)]
        source: Option<String>,
    },
    /// Hybrid search (vector + full-text + RRF merge)
    Search {
        query: Vec<String>,
        #[arg(short, long, default_value = "10")]
        limit: usize,
    },
    /// List records created within the last N days as JSON
    Recent {
        /// Look back this many days
        #[arg(long, default_value = "2")]
        days: i64,
        /// Only this source (slack, gmail, linear, ...)
        #[arg(short, long)]
        source: Option<String>,
    },
    /// Page through records changed after an opaque cursor
    Changes {
        /// Opaque cursor returned by the previous changes page
        #[arg(long)]
        cursor: Option<String>,
        /// Only this source (slack, gmail, linear, ...)
        #[arg(short, long)]
        source: Option<String>,
        /// Maximum records to return (1-1000)
        #[arg(short, long, default_value = "200")]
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
        #[arg(short, long, default_value = "25")]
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
        #[arg(short, long, default_value = "25")]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show a time-ordered timeline of records touching an entity
    Timeline {
        /// Canonical entity reference
        entity: String,
        #[arg(short, long, default_value = "50")]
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

    let cli = Cli::parse();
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

async fn cmd_sync(source_filter: Option<&str>) -> Result<()> {
    let sources: Vec<&str> =
        source_filter.map_or_else(|| kb_sync::ALL_SOURCES.to_vec(), |s| s.split(',').collect());
    let embedder = Arc::new(Embedder::init().await?);
    let model = embedder.model_name();
    let count = kb_sync::run(&sources, embedder).await?;
    if count == 0 {
        println!("No new records to sync.");
    } else {
        println!("✓ Synced {count} records (model: {model})");
    }
    Ok(())
}

async fn cmd_search(config: &KbConfig, query: &str, limit: usize) -> Result<()> {
    let embedder = Arc::new(Embedder::init().await?);
    let results = hybrid_search(config, embedder, query, limit).await?;
    let results: Vec<_> = results
        .into_iter()
        .filter(|r| !r.content.trim().is_empty())
        .collect();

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
    let parquet = ParquetStore::new(config);
    let mut records: Vec<Record> = parquet
        .read_current()?
        .into_iter()
        .filter(|r| r.created_at >= cutoff)
        .filter(|r| source.is_none_or(|s| r.source.to_string() == s))
        .collect();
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
    let page = kb_query::get_changes(config, cursor, source, limit)?;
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
    let embedder = Arc::new(Embedder::init().await?);
    let model = embedder.model_name();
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
    let embedder = Arc::new(Embedder::init().await?);
    let model = embedder.model_name();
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

#[derive(Serialize)]
struct SearchResponse {
    results: Vec<SearchHit>,
}

#[derive(Serialize)]
struct SearchHit {
    id: String,
    source: String,
    title: String,
    content: String,
    created_at: String,
    score: f32,
}

/// Parse a canonical `EntityRef` from a CLI string argument.
fn parse_entity(s: &str) -> Result<kb_core::EntityRef> {
    s.parse::<kb_core::EntityRef>()
        .map_err(|e| anyhow::anyhow!("{e}"))
}

fn cmd_entity(config: &KbConfig, entity: &str, json: bool) -> Result<()> {
    let entity = parse_entity(entity)?;
    let view = kb_query::get_entity(config, &entity)?;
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
    let entity = parse_entity(entity)?;
    let kind_filter = match kind {
        None => None,
        Some(k) => Some(
            kb_core::RelationKind::from_tag(k)
                .ok_or_else(|| anyhow::anyhow!("unknown relation kind '{k}'"))?,
        ),
    };
    let view = kb_query::get_related(config, &entity, kind_filter, limit)?;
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
    let views = kb_query::get_evidence(config, &ids)?;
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
    let entity = parse_entity(entity)?;
    let ctx = kb_query::get_context(config, &entity, limit)?;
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
    let entity = parse_entity(entity)?;
    let entries = kb_query::get_timeline(config, &entity, limit)?;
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
    let embedder = Arc::new(Embedder::init().await?);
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
    let embedder = Arc::new(Embedder::init().await?);

    let cfg = config.clone();
    let app = Router::new()
        .route(
            "/search",
            get(move |q: Query<SearchQuery>| {
                let cfg = cfg.clone();
                let embedder = Arc::clone(&embedder);
                async move {
                    let results = hybrid_search(&cfg, embedder, &q.q, q.limit)
                        .await
                        .unwrap_or_default();
                    let hits: Vec<SearchHit> = results
                        .into_iter()
                        .filter(|r| {
                            if let Some(ref src) = q.source {
                                return r.source == *src;
                            }
                            true
                        })
                        .map(|r| SearchHit {
                            id: r.id,
                            source: r.source,
                            title: r.title,
                            content: r.content,
                            created_at: r.created_at,
                            score: r.score,
                        })
                        .collect();
                    Json(SearchResponse { results: hits })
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
