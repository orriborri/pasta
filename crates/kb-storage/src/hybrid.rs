use anyhow::{Context, Result};
use kb_core::KbConfig;
use std::collections::HashMap;
use std::sync::Arc;

use crate::embedder::Embedder;
use crate::text_index::{TextIndex, TextResult};
use crate::vector_store::{VectorResult, VectorStore};

/// A unified search result from hybrid (vector + full-text) search.
pub struct SearchResult {
    pub id: String,
    pub source: String,
    pub title: String,
    pub content: String,
    pub created_at: String,
    pub url: String,
    pub score: f32,
}

/// RRF constant: controls how steeply rank contributes to the fused score.
const K: f32 = 60.0;

/// Run vector + full-text in parallel, merge with Reciprocal Rank Fusion.
///
/// # Errors
/// Returns error if the text index cannot be opened, or if the vector search
/// fails (for example the embedder is not ready). A failed vector search is
/// never reported as an empty result.
pub async fn hybrid_search(
    config: &KbConfig,
    embedder: Arc<Embedder>,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchResult>> {
    let query_vector = embedder.embed(query).await.context("embed query")?;
    hybrid_search_by_vector(config, embedder, query, query_vector, limit).await
}

/// [`hybrid_search`] for a query already embedded as `query_vector`, so a
/// caller that searches repeatedly embeds the query once.
///
/// # Errors
/// Returns error if the text index cannot be opened or the vector search fails.
pub async fn hybrid_search_by_vector(
    config: &KbConfig,
    embedder: Arc<Embedder>,
    query: &str,
    query_vector: Vec<f32>,
    limit: usize,
) -> Result<Vec<SearchResult>> {
    let vector_store = VectorStore::new(config, embedder);
    let text_index = TextIndex::open(config)?;

    let vector_results = vector_store
        .search_by_vector(query_vector, limit * 2)
        .await?;
    let text_results = text_index.search(query, limit * 2).unwrap_or_default();
    Ok(fuse(vector_results, text_results, limit))
}

/// Full-text search alone, scored the same way as [`hybrid_search`]. For
/// callers that report a degraded search when the vector half is unavailable.
///
/// # Errors
/// Returns error if the text index cannot be opened.
pub fn text_search(config: &KbConfig, query: &str, limit: usize) -> Result<Vec<SearchResult>> {
    let text_results = TextIndex::open(config)?
        .search(query, limit * 2)
        .unwrap_or_default();
    Ok(fuse(Vec::new(), text_results, limit))
}

/// Merge ranked vector and text hits with Reciprocal Rank Fusion, best first.
#[allow(clippy::cast_precision_loss)]
fn fuse(
    vector_results: Vec<VectorResult>,
    text_results: Vec<TextResult>,
    limit: usize,
) -> Vec<SearchResult> {
    // RRF merge: score = sum(1 / (k + rank)) across result lists
    let mut scores: HashMap<String, (f32, SearchResult)> = HashMap::new();

    for (rank, r) in vector_results.into_iter().enumerate() {
        let rrf = 1.0 / (K + rank as f32 + 1.0);
        scores
            .entry(r.id.clone())
            .or_insert_with(|| {
                (
                    0.0,
                    SearchResult {
                        id: r.id,
                        source: r.source,
                        title: r.title,
                        content: r.content,
                        created_at: r.created_at,
                        url: r.url,
                        score: 0.0,
                    },
                )
            })
            .0 += rrf;
    }

    for (rank, r) in text_results.into_iter().enumerate() {
        let rrf = 1.0 / (K + rank as f32 + 1.0);
        let entry = scores.entry(r.id.clone()).or_insert_with(|| {
            (
                0.0,
                SearchResult {
                    id: r.id,
                    source: r.source,
                    title: r.title,
                    content: r.content,
                    created_at: r.created_at,
                    url: r.url,
                    score: 0.0,
                },
            )
        });
        entry.0 += rrf;
    }

    // Sort by RRF score descending
    let mut merged: Vec<SearchResult> = scores
        .into_values()
        .map(|(score, mut r)| {
            r.score = score;
            r
        })
        .collect();
    merged.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    merged.truncate(limit);
    merged
}
