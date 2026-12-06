use anyhow::{Context, Result};
use arrow_array::{ArrayRef, FixedSizeListArray, Float32Array, RecordBatch, StringArray};
use arrow_schema::{DataType, Field, Schema};
use futures::TryStreamExt;
use kb_core::KbConfig;
use lance_arrow::FixedSizeListArrayExt;
use lancedb::connect;
use lancedb::query::{ExecutableQuery, QueryBase};
use std::sync::Arc;

use crate::embedder::Embedder;

const TABLE_NAME: &str = "records";

pub struct VectorStore {
    db_path: String,
    embedder: Arc<Embedder>,
}

/// A search result from the vector store.
pub struct VectorResult {
    pub id: String,
    pub content: String,
    pub source: String,
    pub title: String,
    pub created_at: String,
    pub url: String,
    pub score: f32,
}

impl VectorStore {
    #[must_use]
    pub fn new(config: &KbConfig, embedder: Arc<Embedder>) -> Self {
        Self {
            db_path: config.vectors_dir().to_string_lossy().to_string(),
            embedder,
        }
    }

    /// Upsert records with their embeddings into `LanceDB`.
    ///
    /// # Errors
    /// Returns error if the embedding dimensions overflow `i32`, or any `LanceDB` operation fails.
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert(
        &self,
        ids: &[String],
        contents: &[String],
        sources: &[String],
        titles: &[String],
        created_ats: &[String],
        urls: &[String],
        embeddings: Vec<Vec<f32>>,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }

        let dims = i32::try_from(self.embedder.dims()).context("embedding dims exceed i32")?;
        let db = connect(&self.db_path).execute().await?;

        let schema = Arc::new(Schema::new(vec![
            Field::new("id", DataType::Utf8, false),
            Field::new("content", DataType::Utf8, false),
            Field::new("source", DataType::Utf8, false),
            Field::new("title", DataType::Utf8, false),
            Field::new("created_at", DataType::Utf8, false),
            Field::new("url", DataType::Utf8, false),
            Field::new(
                "vector",
                DataType::FixedSizeList(
                    Arc::new(Field::new("item", DataType::Float32, true)),
                    dims,
                ),
                false,
            ),
        ]));

        let flat: Vec<f32> = embeddings.into_iter().flatten().collect();
        let values = Float32Array::from(flat);
        let vector_array = FixedSizeListArray::try_new_from_values(values, dims)?;

        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(StringArray::from(ids.to_vec())) as ArrayRef,
                Arc::new(StringArray::from(contents.to_vec())) as ArrayRef,
                Arc::new(StringArray::from(sources.to_vec())) as ArrayRef,
                Arc::new(StringArray::from(titles.to_vec())) as ArrayRef,
                Arc::new(StringArray::from(created_ats.to_vec())) as ArrayRef,
                Arc::new(StringArray::from(urls.to_vec())) as ArrayRef,
                Arc::new(vector_array) as ArrayRef,
            ],
        )?;

        // Create the table or upsert into the existing compatible table.
        let tables = db.table_names().execute().await?;
        if tables.contains(&TABLE_NAME.to_string()) {
            let table = db.open_table(TABLE_NAME).execute().await?;
            // Require an explicit migration for incompatible schemas.
            let existing_schema = table.schema().await?;
            if existing_schema.field_with_name("created_at").is_err()
                || existing_schema.field_with_name("url").is_err()
            {
                anyhow::bail!(
                    "Vector index schema requires migration; run `kb reindex` before syncing"
                );
            }
            // Delete existing records by ID for true upsert
            let id_filter = ids
                .iter()
                .map(|id| format!("'{}'", id.replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(", ");
            if !id_filter.is_empty() {
                table.delete(&format!("id IN ({id_filter})")).await?;
            }
            table.add(vec![batch]).execute().await?;
        } else {
            db.create_table(TABLE_NAME, vec![batch]).execute().await?;
        }

        Ok(())
    }

    /// Delete the whole vector index directory. The next upsert creates it again.
    ///
    /// # Errors
    /// Returns an error if the directory exists but cannot be removed.
    pub fn clear(&self) -> Result<()> {
        match std::fs::remove_dir_all(&self.db_path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Remove superseded record identities without discarding other vectors.
    ///
    /// # Errors
    /// Returns an error if the index cannot be opened or updated.
    pub async fn remove_ids(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let db = connect(&self.db_path).execute().await?;
        if !db
            .table_names()
            .execute()
            .await?
            .contains(&TABLE_NAME.to_string())
        {
            return Ok(());
        }
        let table = db.open_table(TABLE_NAME).execute().await?;
        for chunk in ids.chunks(100) {
            let filter = chunk
                .iter()
                .map(|id| format!("'{}'", id.replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(", ");
            table.delete(&format!("id IN ({filter})")).await?;
        }
        Ok(())
    }

    /// Vector search returning top-k results.
    ///
    /// # Errors
    /// Returns error if the query cannot be embedded or the `LanceDB` search fails.
    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<VectorResult>> {
        // Embedding first, so an embedder that is not ready is an error even
        // when the index is empty.
        let qv = self.embedder.embed(query).await.context("embed query")?;
        self.search_by_vector(qv, limit).await
    }

    /// Vector search for an already embedded query, returning top-k results.
    ///
    /// # Errors
    /// Returns error if the `LanceDB` search fails, for example when the vector
    /// does not match the index's dimensions.
    pub async fn search_by_vector(&self, qv: Vec<f32>, limit: usize) -> Result<Vec<VectorResult>> {
        let db = connect(&self.db_path).execute().await?;
        // No table yet means nothing has been indexed: an empty result, not a failure.
        if !db
            .table_names()
            .execute()
            .await?
            .contains(&TABLE_NAME.to_string())
        {
            return Ok(Vec::new());
        }
        let table = db.open_table(TABLE_NAME).execute().await?;

        let results = table.vector_search(qv)?.limit(limit).execute().await?;
        let batches: Vec<RecordBatch> = results.try_collect().await?;

        let mut out = Vec::new();
        for batch in &batches {
            let ids = batch
                .column_by_name("id")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let contents = batch
                .column_by_name("content")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let sources = batch
                .column_by_name("source")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let titles = batch
                .column_by_name("title")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let created_ats = batch
                .column_by_name("created_at")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let urls = batch
                .column_by_name("url")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());

            let (Some(ids), Some(contents), Some(sources), Some(titles)) =
                (ids, contents, sources, titles)
            else {
                continue;
            };

            for i in 0..batch.num_rows() {
                out.push(VectorResult {
                    id: ids.value(i).to_string(),
                    content: contents.value(i).to_string(),
                    source: sources.value(i).to_string(),
                    title: titles.value(i).to_string(),
                    created_at: created_ats
                        .map(|c| c.value(i).to_string())
                        .unwrap_or_default(),
                    url: urls.map(|c| c.value(i).to_string()).unwrap_or_default(),
                    score: 0.0,
                });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedder::Embedder;

    fn record(id: &str, content: &str) -> (String, String, String, String, String, String) {
        (
            id.to_string(),
            content.to_string(),
            "test".to_string(),
            String::new(),
            "2026-01-01 00:00".to_string(),
            String::new(),
        )
    }

    #[tokio::test]
    async fn search_ranks_exact_text_first_using_offline_fake_embedder() {
        let dir = tempfile::tempdir().unwrap();
        let config = KbConfig {
            data_dir: dir.path().to_path_buf(),
        };
        let embedder = Arc::new(Embedder::fake(16));
        let store = VectorStore::new(&config, Arc::clone(&embedder));

        let rows = [
            record("a", "alpha meeting notes"),
            record("b", "quarterly budget review"),
            record("c", "deploy pipeline failure"),
        ];
        let texts: Vec<String> = rows.iter().map(|r| r.1.clone()).collect();
        let embeddings = embedder.embed_batch(&texts).await.unwrap();
        let ids: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
        let sources: Vec<String> = rows.iter().map(|r| r.2.clone()).collect();
        let titles: Vec<String> = rows.iter().map(|r| r.3.clone()).collect();
        let created: Vec<String> = rows.iter().map(|r| r.4.clone()).collect();
        let urls: Vec<String> = rows.iter().map(|r| r.5.clone()).collect();
        store
            .upsert(&ids, &texts, &sources, &titles, &created, &urls, embeddings)
            .await
            .unwrap();

        let hits = store.search("quarterly budget review", 3).await.unwrap();
        assert_eq!(hits.first().map(|h| h.id.as_str()), Some("b"));
    }
}
