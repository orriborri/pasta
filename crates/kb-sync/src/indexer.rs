//! The Indexer keeps the text, vector and graph indexes and the content hashes
//! in agreement with the record store.

use anyhow::Result;
use kb_core::{Record, SyncState};
use kb_storage::{Embedder, GraphStore, TextIndex, VectorStore};
use std::sync::Arc;
use tracing::info;

/// Hash recorded for a record whose indexes were cleared because it was retired.
const RETIRED_HASH: &str = "retired:v1";

/// What a full rebuild clears and repopulates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildScope {
    /// The model lock, content hashes, text and vector indexes and the graph.
    All,
    /// The evidence graph only.
    GraphOnly,
}

/// Counts reported after a full rebuild.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebuildReport {
    pub records: usize,
    pub entities: usize,
    pub relations: usize,
}

/// Brings the three indexes and the saved content hashes into agreement.
pub struct Indexer<'a> {
    embedder: Arc<Embedder>,
    text: &'a TextIndex,
    vector: &'a VectorStore,
    graph: &'a GraphStore,
    state: &'a SyncState,
}

impl<'a> Indexer<'a> {
    #[must_use]
    pub const fn new(
        embedder: Arc<Embedder>,
        text: &'a TextIndex,
        vector: &'a VectorStore,
        graph: &'a GraphStore,
        state: &'a SyncState,
    ) -> Self {
        Self {
            embedder,
            text,
            vector,
            graph,
            state,
        }
    }

    /// Incremental sync. `current` is every record that should be indexed;
    /// `retired` holds records that should no longer be in any index. Records
    /// whose content hash already matches the saved hash are skipped, so they
    /// are not embedded again.
    ///
    /// Hashes are saved only after all three indexes have written. A failed
    /// sync saves none, so a rerun indexes the same records again.
    ///
    /// # Errors
    /// Returns an error if the model lock, an index write or a hash write fails.
    pub async fn sync(&self, current: &[Record], retired: &[Record]) -> Result<usize> {
        let changed: Vec<Record> = current
            .iter()
            .filter(|r| self.state.get_hash(&r.id).as_deref() != Some(r.content_hash().as_str()))
            .cloned()
            .collect();
        let retired: Vec<Record> = retired
            .iter()
            .filter(|r| self.state.get_hash(&r.id).as_deref() != Some(RETIRED_HASH))
            .cloned()
            .collect();
        if changed.is_empty() && retired.is_empty() {
            return Ok(0);
        }
        info!(changed = changed.len(), retired = retired.len(), "indexing");

        self.write_indexes(&changed, &retired).await?;

        for record in &retired {
            self.state.set_hash(&record.id, RETIRED_HASH)?;
        }
        for record in &changed {
            self.state.set_hash(&record.id, &record.content_hash())?;
        }
        Ok(changed.len())
    }

    /// Full rebuild from `records`, which must already be prepared as evidence.
    /// Unlike [`Indexer::sync`], nothing is skipped: every record is written.
    ///
    /// `All` clears the model lock, every content hash, the text and vector
    /// indexes and the graph, then writes them all and saves a hash per record.
    /// Hashes are cleared first, so a rebuild that fails part way leaves no
    /// hashes that claim a finished index, and a later sync repairs it.
    /// `GraphOnly` rewrites the graph and leaves the text and vector indexes and
    /// the hashes untouched. It embeds nothing.
    ///
    /// # Errors
    /// Returns an error if the model lock, an index write or a hash write fails.
    pub async fn rebuild(&self, records: &[Record], scope: RebuildScope) -> Result<RebuildReport> {
        info!(records = records.len(), ?scope, "rebuilding");
        let relations = kb_pipeline::relations_from_records(records);
        match scope {
            RebuildScope::All => {
                self.state.clear_model()?;
                self.state.lock_model(self.embedder.model_name())?;
                self.state.clear_hashes()?;
                self.text.clear()?;
                self.text.upsert(records)?;
                self.vector.clear()?;
                embed_and_upsert(self.vector, self.embedder.as_ref(), records).await?;
                self.graph.replace_all(records, &relations)?;
                for record in records {
                    self.state.set_hash(&record.id, &record.content_hash())?;
                }
            }
            RebuildScope::GraphOnly => {
                self.graph.replace_all(records, &relations)?;
            }
        }
        Ok(RebuildReport {
            records: records.len(),
            entities: self.graph.entity_count()?,
            relations: self.graph.relation_count()?,
        })
    }

    async fn write_indexes(&self, changed: &[Record], retired: &[Record]) -> Result<()> {
        let retired_ids: Vec<String> = retired.iter().map(|r| r.id.clone()).collect();
        self.state.lock_model(self.embedder.model_name())?;
        self.text.remove_ids(&retired_ids)?;
        self.text.upsert(changed)?;
        self.vector.remove_ids(&retired_ids).await?;
        embed_and_upsert(self.vector, self.embedder.as_ref(), changed).await?;
        self.graph.replace_records(retired, &[])?;
        let relations = kb_pipeline::relations_from_records(changed);
        self.graph.replace_records(changed, &relations)?;
        Ok(())
    }
}

async fn embed_and_upsert(
    vector: &VectorStore,
    embedder: &Embedder,
    records: &[Record],
) -> Result<()> {
    for (i, chunk) in records.chunks(50).enumerate() {
        let texts: Vec<String> = chunk
            .iter()
            .map(|r| {
                if r.title.is_empty() {
                    r.content.clone()
                } else {
                    format!("{}\n{}", r.title, r.content)
                }
            })
            .collect();
        let ids: Vec<String> = chunk.iter().map(|r| r.id.clone()).collect();
        let contents: Vec<String> = chunk.iter().map(|r| r.content.clone()).collect();
        let sources: Vec<String> = chunk.iter().map(|r| r.source.to_string()).collect();
        let titles: Vec<String> = chunk.iter().map(|r| r.title.clone()).collect();
        let created_ats: Vec<String> = chunk
            .iter()
            .map(|r| r.created_at.format("%Y-%m-%d %H:%M").to_string())
            .collect();
        let urls: Vec<String> = chunk.iter().map(|r| r.url.clone()).collect();

        let embeddings = embedder.embed_batch(&texts).await?;
        vector
            .upsert(
                &ids,
                &contents,
                &sources,
                &titles,
                &created_ats,
                &urls,
                embeddings,
            )
            .await?;
        info!(
            batch = i + 1,
            total_batches = records.len().div_ceil(50),
            "embedded"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use kb_core::{EntityKind, EntityRef, KbConfig, Kind, Source};
    use std::fs;

    const DIMS: usize = 8;

    fn record(id: &str, content: &str) -> Record {
        let now = Utc::now();
        Record {
            id: id.to_string(),
            source: Source::Slack,
            kind: Kind::Message,
            title: String::new(),
            content: content.to_string(),
            author: "alice".to_string(),
            participants: vec![],
            created_at: now,
            updated_at: now,
            url: String::new(),
            thread_id: String::new(),
            entities: vec![],
            tags: vec![],
        }
    }

    /// A vault note with an entity, so it produces graph relations.
    fn vault_note(path: &std::path::Path, content: &str) -> Record {
        let now = Utc::now();
        Record {
            id: Record::make_id(Source::Vault, &path.to_string_lossy()),
            source: Source::Vault,
            kind: Kind::Doc,
            title: "note".to_string(),
            content: content.to_string(),
            author: "alice".to_string(),
            participants: vec![],
            created_at: now,
            updated_at: now,
            url: path.to_string_lossy().to_string(),
            thread_id: "area".to_string(),
            entities: vec!["linear:AB-123".to_string()],
            tags: vec!["area".to_string()],
        }
    }

    /// Every store, opened the way a fresh process opens them over one data directory.
    struct Stores {
        text: TextIndex,
        vector: VectorStore,
        graph: GraphStore,
        state: SyncState,
    }

    impl Stores {
        fn open(config: &KbConfig, embedder: &Arc<Embedder>) -> Result<Self> {
            Ok(Self {
                text: TextIndex::open(config)?,
                vector: VectorStore::new(config, Arc::clone(embedder)),
                graph: GraphStore::open(config)?,
                state: SyncState::open(config)?,
            })
        }

        fn indexer(&self, embedder: &Arc<Embedder>) -> Indexer<'_> {
            Indexer::new(
                Arc::clone(embedder),
                &self.text,
                &self.vector,
                &self.graph,
                &self.state,
            )
        }

        async fn vector_ids_for(&self, query: &str) -> Vec<String> {
            self.vector
                .search(query, 10)
                .await
                .unwrap()
                .into_iter()
                .map(|hit| hit.id)
                .collect()
        }
    }

    #[tokio::test]
    async fn failed_vector_write_saves_no_hashes_and_a_rerun_finishes_indexing() {
        let dir = tempfile::tempdir().unwrap();
        let config = KbConfig {
            data_dir: dir.path().to_path_buf(),
        };
        let embedder = Arc::new(Embedder::fake(DIMS));
        let records = vec![
            record("slack-a", "alpha launch notes"),
            record("slack-b", "beta budget review"),
        ];

        // A file where the vector directory belongs makes the vector write fail
        // after the text write has succeeded.
        fs::create_dir_all(&config.data_dir).unwrap();
        fs::write(config.vectors_dir(), "blocks the vector index").unwrap();
        let stores = Stores::open(&config, &embedder).unwrap();
        let result = stores.indexer(&embedder).sync(&records, &[]).await;

        assert!(result.is_err());
        assert!(stores.state.get_hash("slack-a").is_none());
        assert!(stores.state.get_hash("slack-b").is_none());
        assert_eq!(stores.text.search("alpha", 5).unwrap()[0].id, "slack-a");
        drop(stores);

        fs::remove_file(config.vectors_dir()).unwrap();
        let stores = Stores::open(&config, &embedder).unwrap();
        let indexed = stores.indexer(&embedder).sync(&records, &[]).await.unwrap();

        assert_eq!(indexed, 2);
        assert_eq!(
            stores.state.get_hash("slack-a"),
            Some(records[0].content_hash())
        );
        assert!(stores
            .vector_ids_for("alpha launch notes")
            .await
            .contains(&"slack-a".to_string()));
    }

    #[tokio::test]
    async fn removed_note_leaves_the_text_vector_and_graph_indexes() {
        let dir = tempfile::tempdir().unwrap();
        let config = KbConfig {
            data_dir: dir.path().to_path_buf(),
        };
        let embedder = Arc::new(Embedder::fake(DIMS));
        let note = vault_note(&dir.path().join("note.md"), "quarterly budget review");
        let stores = Stores::open(&config, &embedder).unwrap();
        let indexer = stores.indexer(&embedder);
        indexer
            .sync(std::slice::from_ref(&note), &[])
            .await
            .unwrap();

        assert_eq!(stores.text.search("budget", 5).unwrap().len(), 1);
        assert!(stores
            .vector_ids_for("quarterly budget review")
            .await
            .contains(&note.id));
        assert!(!stores
            .graph
            .relations_by_evidence(&note.id)
            .unwrap()
            .is_empty());

        indexer
            .sync(&[], std::slice::from_ref(&note))
            .await
            .unwrap();

        assert!(stores.text.search("budget", 5).unwrap().is_empty());
        assert!(!stores
            .vector_ids_for("quarterly budget review")
            .await
            .contains(&note.id));
        assert!(stores
            .graph
            .relations_by_evidence(&note.id)
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn unchanged_records_are_not_re_embedded() {
        let dir = tempfile::tempdir().unwrap();
        let config = KbConfig {
            data_dir: dir.path().to_path_buf(),
        };
        let embedder = Arc::new(Embedder::fake(DIMS));
        let stores = Stores::open(&config, &embedder).unwrap();
        let indexer = stores.indexer(&embedder);
        let first = vec![record("slack-a", "alpha"), record("slack-b", "beta")];

        assert_eq!(indexer.sync(&first, &[]).await.unwrap(), 2);
        assert_eq!(embedder.embedded_texts(), 2);
        assert_eq!(indexer.sync(&first, &[]).await.unwrap(), 0);
        assert_eq!(embedder.embedded_texts(), 2);

        let edited = vec![record("slack-a", "alpha, edited"), first[1].clone()];
        assert_eq!(indexer.sync(&edited, &[]).await.unwrap(), 1);
        assert_eq!(embedder.embedded_texts(), 3);
    }

    /// A capture indexed while captures were `Source::Vault` has a saved hash
    /// that no longer matches once it reads back as `Assistant`. The next sync
    /// re-indexes it once, replacing its `vault` source in the indexes, and the
    /// sync after that embeds nothing.
    #[tokio::test]
    async fn legacy_vault_capture_is_re_indexed_once_as_assistant() {
        let dir = tempfile::tempdir().unwrap();
        let config = KbConfig {
            data_dir: dir.path().to_path_buf(),
        };
        let embedder = Arc::new(Embedder::fake(DIMS));
        let stores = Stores::open(&config, &embedder).unwrap();
        let indexer = stores.indexer(&embedder);
        let mut legacy = record("vault-assistant-7", "call the electrician");
        legacy.source = Source::Vault;
        legacy.url = "assistant:evidence:7".to_string();
        indexer
            .sync(std::slice::from_ref(&legacy), &[])
            .await
            .unwrap();
        let capture = Record {
            source: Source::Assistant,
            ..legacy
        };

        assert_eq!(
            indexer
                .sync(std::slice::from_ref(&capture), &[])
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            indexer
                .sync(std::slice::from_ref(&capture), &[])
                .await
                .unwrap(),
            0
        );
        assert_eq!(embedder.embedded_texts(), 2);
        let text_hits = stores.text.search("electrician", 5).unwrap();
        assert_eq!(text_hits.len(), 1);
        assert_eq!(text_hits[0].source, "assistant");
        let vector_hits = stores
            .vector
            .search("call the electrician", 10)
            .await
            .unwrap();
        assert_eq!(vector_hits.len(), 1);
        assert_eq!(vector_hits[0].source, "assistant");
    }

    /// What a full rebuild should answer the same way as an incremental sync.
    async fn assert_same_indexes(a: &Stores, b: &Stores, evidence: &[&str]) {
        for query in ["budget", "kayak", "beta", "gamma"] {
            let mut text_a: Vec<String> = a
                .text
                .search(query, 10)
                .unwrap()
                .into_iter()
                .map(|hit| hit.id)
                .collect();
            let mut text_b: Vec<String> = b
                .text
                .search(query, 10)
                .unwrap()
                .into_iter()
                .map(|hit| hit.id)
                .collect();
            text_a.sort();
            text_b.sort();
            assert_eq!(text_a, text_b, "text search for {query}");

            let mut vector_a = a.vector_ids_for(query).await;
            let mut vector_b = b.vector_ids_for(query).await;
            vector_a.sort();
            vector_b.sort();
            assert_eq!(vector_a, vector_b, "vector search for {query}");
        }
        for id in evidence {
            let mut relations_a: Vec<String> = a
                .graph
                .relations_by_evidence(id)
                .unwrap()
                .iter()
                .map(|r| format!("{r:?}"))
                .collect();
            let mut relations_b: Vec<String> = b
                .graph
                .relations_by_evidence(id)
                .unwrap()
                .iter()
                .map(|r| format!("{r:?}"))
                .collect();
            relations_a.sort();
            relations_b.sort();
            assert_eq!(relations_a, relations_b, "graph relations for {id}");
        }
        // Entity rows are not compared: sync leaves the rows of retired records
        // in place, while a rebuild starts from none. Relations and degrees
        // are what queries read.
        let issue = EntityRef::new(EntityKind::LinearIssue, "AB-123");
        assert_eq!(
            a.graph.entity_degree(&issue).unwrap(),
            b.graph.entity_degree(&issue).unwrap()
        );
        assert_eq!(
            a.graph.relation_count().unwrap(),
            b.graph.relation_count().unwrap()
        );
    }

    #[tokio::test]
    async fn full_rebuild_gives_the_same_indexes_as_an_incremental_sync() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let config_a = KbConfig {
            data_dir: dir_a.path().to_path_buf(),
        };
        let config_b = KbConfig {
            data_dir: dir_b.path().to_path_buf(),
        };
        let embedder_a = Arc::new(Embedder::fake(DIMS));
        let embedder_b = Arc::new(Embedder::fake(DIMS));
        let note = vault_note(&dir_a.path().join("note.md"), "quarterly budget review");
        let gone = record("slack-gone", "kayak rota for the spring");
        let beta_draft = record("slack-b", "beta draft");
        let beta_final = record("slack-b", "beta final");
        let gamma = record("slack-c", "gamma launch");
        let final_records = vec![note.clone(), beta_final.clone(), gamma.clone()];

        // Incremental: add, edit and retire over three syncs.
        let stores_a = Stores::open(&config_a, &embedder_a).unwrap();
        let indexer_a = stores_a.indexer(&embedder_a);
        indexer_a
            .sync(&[note.clone(), gone.clone(), beta_draft], &[])
            .await
            .unwrap();
        indexer_a
            .sync(
                &[note.clone(), beta_final.clone()],
                std::slice::from_ref(&gone),
            )
            .await
            .unwrap();
        indexer_a.sync(&final_records, &[]).await.unwrap();

        // Full rebuild of the same final records, over a directory that was never synced.
        let stores_b = Stores::open(&config_b, &embedder_b).unwrap();
        let rebuilt = stores_b
            .indexer(&embedder_b)
            .rebuild(&final_records, RebuildScope::All)
            .await
            .unwrap();

        assert_eq!(rebuilt.records, 3);
        assert_eq!(embedder_b.embedded_texts(), 3);
        assert!(stores_b.text.search("kayak", 5).unwrap().is_empty());
        // A rebuild has no retired list, so it saves no retired marker; only the
        // hashes of current records must agree.
        for record in &final_records {
            assert_eq!(
                stores_a.state.get_hash(&record.id),
                stores_b.state.get_hash(&record.id),
                "hash for {}",
                record.id
            );
        }
        assert_same_indexes(
            &stores_a,
            &stores_b,
            &[&note.id, &beta_final.id, &gamma.id, &gone.id],
        )
        .await;
    }

    #[tokio::test]
    async fn graph_only_rebuild_embeds_nothing_and_keeps_text_vector_and_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let config = KbConfig {
            data_dir: dir.path().to_path_buf(),
        };
        let embedder = Arc::new(Embedder::fake(DIMS));
        let note = vault_note(&dir.path().join("note.md"), "quarterly budget review");
        let stores = Stores::open(&config, &embedder).unwrap();
        let indexer = stores.indexer(&embedder);
        indexer
            .sync(std::slice::from_ref(&note), &[])
            .await
            .unwrap();
        let embedded_before = embedder.embedded_texts();

        // Wipe the graph by hand, then rebuild only it.
        stores.graph.replace_all(&[], &[]).unwrap();
        assert!(stores
            .graph
            .relations_by_evidence(&note.id)
            .unwrap()
            .is_empty());
        indexer
            .rebuild(std::slice::from_ref(&note), RebuildScope::GraphOnly)
            .await
            .unwrap();

        assert!(!stores
            .graph
            .relations_by_evidence(&note.id)
            .unwrap()
            .is_empty());
        assert_eq!(embedder.embedded_texts(), embedded_before);
        assert_eq!(stores.text.search("budget", 5).unwrap().len(), 1);
        assert_eq!(stores.state.get_hash(&note.id), Some(note.content_hash()));
    }

    #[tokio::test]
    async fn note_deleted_from_the_vault_disappears_after_the_next_sync() {
        pasta_common::test_util::use_temp_config();
        let vault_root = pasta_common::vault::Vault::from_config()
            .root()
            .to_path_buf();
        let note_dir = vault_root.join("40-49 Removal test/41 Notes");
        fs::create_dir_all(&note_dir).unwrap();
        let note_path = note_dir.join("deleted-note.md");
        fs::write(&note_path, "tentative kayak rota for the spring").unwrap();
        let note = vault_note(&note_path, "tentative kayak rota for the spring");
        let embedder = Arc::new(Embedder::fake(DIMS));
        let config = pasta_common::config::kb_config();

        crate::index(vec![note.clone()], Arc::clone(&embedder))
            .await
            .unwrap();
        let stores = Stores::open(&config, &embedder).unwrap();
        assert!(!stores
            .graph
            .relations_by_evidence(&note.id)
            .unwrap()
            .is_empty());
        drop(stores);

        fs::remove_file(&note_path).unwrap();
        crate::index(vec![], Arc::clone(&embedder)).await.unwrap();

        let stores = Stores::open(&config, &embedder).unwrap();
        assert!(stores.text.search("kayak", 5).unwrap().is_empty());
        assert!(!stores
            .vector_ids_for("tentative kayak rota")
            .await
            .contains(&note.id));
        assert!(stores
            .graph
            .relations_by_evidence(&note.id)
            .unwrap()
            .is_empty());
    }
}
