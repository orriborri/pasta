use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::{schemars, tool, tool_router, transport::stdio, ErrorData, ServiceExt};

use kb_core::{EntityRef, RelationKind};
use kb_query::{
    ChangePage, ContextView, EntityView, EvidenceView, ParseRefError, RelatedView, SearchFilter,
    SearchHit, TimelineEntry,
};
use kb_storage::Embedder;
use std::sync::Arc;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct SearchKnowledgeParams {
    /// Semantic search query
    query: String,
    /// Filter by source: slack, gmail, linear, git, gdocs, calendar, vault
    source: Option<String>,
    /// Max results (default 10)
    limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct ChangesParams {
    /// Opaque cursor returned by a previous `get_changes` call. Omit to bootstrap.
    cursor: Option<String>,
    /// Filter by source: slack, gmail, linear, gitlab, git, gdocs, calendar, vault.
    source: Option<String>,
    /// Max records per page (default 200, maximum 1000).
    limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct EntityParams {
    /// Canonical entity reference, e.g. "linear:AB-123" or "person:alice"
    entity: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct RelatedParams {
    /// Canonical entity reference, e.g. "linear:AB-123"
    entity: String,
    /// Optional relation kind filter, one of: `references`, `authored_by`,
    /// `participated_in`, `part_of_thread`, `mentions`, `linked_to`
    kind: Option<String>,
    /// Max relations (default 25)
    limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct EvidenceParams {
    /// Record ids to resolve to evidence
    record_ids: Vec<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct ContextParams {
    /// Canonical entity reference
    entity: String,
    /// Max relations to include (default 25)
    limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct TimelineParams {
    /// Canonical entity reference
    entity: String,
    /// Max entries (default 50)
    limit: Option<usize>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
struct IndexSyncResponse {
    indexed_records: usize,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
struct SearchResponse {
    hits: Vec<SearchHit>,
    /// Present only when semantic search failed (for example the embedding
    /// service is down) and the hits come from full-text search alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    degraded: Option<String>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
struct EvidenceResponse {
    records: Vec<EvidenceView>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
struct TimelineResponse {
    entries: Vec<TimelineEntry>,
}

fn invalid_params(e: &ParseRefError) -> ErrorData {
    ErrorData::invalid_params(e.to_string(), None)
}

fn parse_entity(s: &str) -> Result<EntityRef, ErrorData> {
    kb_query::parse_entity_ref(s).map_err(|e| invalid_params(&e))
}

fn parse_kind(s: Option<&str>) -> Result<Option<RelationKind>, ErrorData> {
    s.map(kb_query::parse_relation_kind)
        .transpose()
        .map_err(|e| invalid_params(&e))
}

fn query_err(e: &anyhow::Error) -> ErrorData {
    ErrorData::internal_error(format!("query error: {e}"), None)
}

#[derive(Clone)]
struct KbServer {
    embedder: Arc<Embedder>,
}

#[tool_router(server_handler)]
// rmcp routes tools through instance methods, including stateless handlers.
#[allow(clippy::unused_self)]
impl KbServer {
    #[tool(
        description = "Rebuild Gmail indexes from verified retained local messages and attachment originals. Uses operator-configured evidence paths, makes no Gmail calls, and never writes vault metadata. Unsupported attachment formats remain metadata-only search records."
    )]
    async fn sync_gmail_evidence(&self) -> Result<Json<IndexSyncResponse>, ErrorData> {
        let count = kb_sync::sync_gmail_evidence(Arc::clone(&self.embedder))
            .await
            .map_err(|e| query_err(&e))?;
        Ok(Json(IndexSyncResponse {
            indexed_records: count,
        }))
    }

    #[tool(
        description = "Import retained assistant captures into Pasta indexes. Uses operator-configured paths and never writes vault metadata. Failure does not mean indexing succeeded."
    )]
    async fn sync_assistant_captures(&self) -> Result<Json<IndexSyncResponse>, ErrorData> {
        let count = kb_sync::sync_assistant_captures(Arc::clone(&self.embedder))
            .await
            .map_err(|e| query_err(&e))?;
        Ok(Json(IndexSyncResponse {
            indexed_records: count,
        }))
    }

    #[tool(
        description = "Search the knowledge base using hybrid search (semantic + full-text). Returns structured hits, each with record_id, source, title, snippet, url, timestamp, and score. If semantic search is unavailable, the hits are full-text only and a `degraded` field says why."
    )]
    async fn search_knowledge(
        &self,
        Parameters(p): Parameters<SearchKnowledgeParams>,
    ) -> Result<Json<SearchResponse>, ErrorData> {
        let config = pasta_common::config::kb_config();
        let limit = p.limit.unwrap_or(kb_query::DEFAULT_SEARCH_LIMIT);
        let filter = SearchFilter {
            source: p.source,
            ..SearchFilter::default()
        };
        let outcome = kb_query::search(
            &config,
            Arc::clone(&self.embedder),
            &p.query,
            &filter,
            limit,
        )
        .await
        .map_err(|e| query_err(&e))?;
        Ok(Json(SearchResponse {
            hits: outcome.hits,
            degraded: outcome.degraded,
        }))
    }

    #[tool(
        description = "Return a stable page of records changed after an opaque cursor. Use this for incremental consumers such as an LLM-maintained wiki. The response includes next_cursor and has_more."
    )]
    fn get_changes(
        &self,
        Parameters(p): Parameters<ChangesParams>,
    ) -> Result<Json<ChangePage>, ErrorData> {
        let config = pasta_common::config::kb_config();
        let limit = p
            .limit
            .unwrap_or(kb_query::DEFAULT_CHANGES_LIMIT)
            .clamp(1, 1000);
        let page = kb_query::get_changes(&config, p.cursor.as_deref(), p.source.as_deref(), limit)
            .map_err(|e| query_err(&e))?;
        Ok(Json(page))
    }

    #[tool(
        description = "Resolve a canonical entity reference (e.g. \"linear:AB-123\") to a typed view: whether a backing record exists and its in/out relation degree."
    )]
    fn get_entity(
        &self,
        Parameters(p): Parameters<EntityParams>,
    ) -> Result<Json<EntityView>, ErrorData> {
        let config = pasta_common::config::kb_config();
        let entity = parse_entity(&p.entity)?;
        let view = kb_query::get_entity(&config, &entity).map_err(|e| query_err(&e))?;
        Ok(Json(view))
    }

    #[tool(
        description = "List the relations connected to an entity (both directions), each with its evidence_record_id and derivation. Optionally filter by relation kind."
    )]
    fn get_related(
        &self,
        Parameters(p): Parameters<RelatedParams>,
    ) -> Result<Json<RelatedView>, ErrorData> {
        let config = pasta_common::config::kb_config();
        let entity = parse_entity(&p.entity)?;
        let kind = parse_kind(p.kind.as_deref())?;
        let limit = p.limit.unwrap_or(kb_query::DEFAULT_RELATION_LIMIT);
        let view =
            kb_query::get_related(&config, &entity, kind, limit).map_err(|e| query_err(&e))?;
        Ok(Json(view))
    }

    #[tool(
        description = "Resolve evidence record ids to the underlying records (source, kind, title, snippet, url, timestamp). Records absent from the source of truth are omitted."
    )]
    fn get_evidence(
        &self,
        Parameters(p): Parameters<EvidenceParams>,
    ) -> Result<Json<EvidenceResponse>, ErrorData> {
        let config = pasta_common::config::kb_config();
        let ids: Vec<&str> = p.record_ids.iter().map(String::as_str).collect();
        let records = kb_query::get_evidence(&config, &ids).map_err(|e| query_err(&e))?;
        Ok(Json(EvidenceResponse { records }))
    }

    #[tool(
        description = "Assemble an entity context bundle: the entity, its top relations, and the evidence records behind them, in one structured payload."
    )]
    fn get_context(
        &self,
        Parameters(p): Parameters<ContextParams>,
    ) -> Result<Json<ContextView>, ErrorData> {
        let config = pasta_common::config::kb_config();
        let entity = parse_entity(&p.entity)?;
        let limit = p.limit.unwrap_or(kb_query::DEFAULT_RELATION_LIMIT);
        let view = kb_query::get_context(&config, &entity, limit).map_err(|e| query_err(&e))?;
        Ok(Json(view))
    }

    #[tool(
        description = "Produce a time-ordered list of the evidence records touching an entity (what happened with this entity, in order)."
    )]
    fn get_timeline(
        &self,
        Parameters(p): Parameters<TimelineParams>,
    ) -> Result<Json<TimelineResponse>, ErrorData> {
        let config = pasta_common::config::kb_config();
        let entity = parse_entity(&p.entity)?;
        let limit = p.limit.unwrap_or(kb_query::DEFAULT_TIMELINE_LIMIT);
        let entries = kb_query::get_timeline(&config, &entity, limit).map_err(|e| query_err(&e))?;
        Ok(Json(TimelineResponse { entries }))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Log to stderr so it doesn't interfere with MCP stdio
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let embedder = Arc::new(Embedder::init().await?);
    let service = KbServer { embedder }.serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}
