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

        self.write_indexes(current, &changed, &retired).await?;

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

    /// `current` is every record that should stay indexed, so entity rows that
    /// no current record declares or relates to are pruned after the writes.
    async fn write_indexes(
        &self,
        current: &[Record],
        changed: &[Record],
        retired: &[Record],
    ) -> Result<()> {
        let retired_ids: Vec<String> = retired.iter().map(|r| r.id.clone()).collect();
        self.state.lock_model(self.embedder.model_name())?;
        self.text.remove_ids(&retired_ids)?;
        self.text.upsert(changed)?;
        self.vector.remove_ids(&retired_ids).await?;
        embed_and_upsert(self.vector, self.embedder.as_ref(), changed).await?;
        self.graph.remove_records(retired)?;
        let relations = kb_pipeline::relations_from_records(changed);
        self.graph.replace_records(changed, &relations)?;
        self.graph.prune_entities(current)?;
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
    use kb_storage::ParquetStore;
    use pasta_common::vault::Vault;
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
        let issue = EntityRef::new(EntityKind::LinearIssue, "AB-123");
        let retired_only = EntityRef::new(EntityKind::LinearIssue, "AB-500");
        for entity in [&issue, &retired_only] {
            assert_eq!(
                a.graph.entity_degree(entity).unwrap(),
                b.graph.entity_degree(entity).unwrap(),
                "degree of {}",
                entity.canonical()
            );
        }
        assert_eq!(
            a.graph.relation_count().unwrap(),
            b.graph.relation_count().unwrap()
        );
    }

    /// Two stores that should look the same after the same final records: entity
    /// and relation counts, degrees, search hits and content hashes.
    async fn assert_same_state(a: &Stores, b: &Stores, corpus: &Corpus) {
        assert_same_indexes(
            a,
            b,
            &[
                &corpus.note.id,
                &corpus.beta_final.id,
                &corpus.gamma.id,
                &corpus.gone.id,
            ],
        )
        .await;
        assert_eq!(
            a.graph.entity_count().unwrap(),
            b.graph.entity_count().unwrap(),
            "entity count"
        );
        // A rebuild saves no retired marker for `gone`; only current records'
        // hashes must agree.
        for record in corpus.last() {
            assert_eq!(
                a.state.get_hash(&record.id),
                b.state.get_hash(&record.id),
                "hash for {}",
                record.id
            );
        }
    }

    /// The records a walk of syncs and rebuilds applies. `gone` is retired by
    /// the second step and is the only record declaring `linear:AB-500`.
    struct Corpus {
        note: Record,
        gone: Record,
        beta_draft: Record,
        beta_final: Record,
        gamma: Record,
    }

    impl Corpus {
        fn new(vault_dir: &std::path::Path) -> Self {
            let mut gone = record("slack-gone", "kayak rota for the spring");
            gone.entities = vec!["linear:AB-500".to_string(), "linear:AB-123".to_string()];
            let mut gamma = record("slack-c", "gamma launch");
            gamma.entities = vec!["linear:AB-123".to_string()];
            Self {
                note: vault_note(&vault_dir.join("note.md"), "quarterly budget review"),
                gone,
                beta_draft: record("slack-b", "beta draft"),
                beta_final: record("slack-b", "beta final"),
                gamma,
            }
        }

        fn initial(&self) -> Vec<Record> {
            vec![
                self.note.clone(),
                self.gone.clone(),
                self.beta_draft.clone(),
            ]
        }

        fn retired_step(&self) -> Vec<Record> {
            vec![self.note.clone(), self.beta_final.clone()]
        }

        fn last(&self) -> Vec<Record> {
            vec![
                self.note.clone(),
                self.beta_final.clone(),
                self.gamma.clone(),
            ]
        }
    }

    fn config_in(dir: &tempfile::TempDir) -> KbConfig {
        KbConfig {
            data_dir: dir.path().to_path_buf(),
        }
    }

    fn open_in(config: &KbConfig) -> (Arc<Embedder>, Stores) {
        let embedder = Arc::new(Embedder::fake(DIMS));
        let stores = Stores::open(config, &embedder).unwrap();
        (embedder, stores)
    }

    /// Syncs the retirement and the final state, then runs the final sync again,
    /// which must find nothing to index.
    async fn sync_retired_step(indexer: &Indexer<'_>, corpus: &Corpus) {
        indexer
            .sync(&corpus.retired_step(), std::slice::from_ref(&corpus.gone))
            .await
            .unwrap();
        indexer.sync(&corpus.last(), &[]).await.unwrap();
        assert_eq!(indexer.sync(&corpus.last(), &[]).await.unwrap(), 0, "rerun");
    }

    #[tokio::test]
    async fn sync_and_rebuild_give_the_same_indexes_in_either_order() {
        let dir_rebuild = tempfile::tempdir().unwrap();
        let dir_sync = tempfile::tempdir().unwrap();
        let dir_sync_rebuild = tempfile::tempdir().unwrap();
        let dir_rebuild_sync = tempfile::tempdir().unwrap();
        let corpus = Corpus::new(dir_rebuild.path());

        // Reference: a rebuild over the final records.
        let (embedder_r, reference) = open_in(&config_in(&dir_rebuild));
        let report = reference
            .indexer(&embedder_r)
            .rebuild(&corpus.last(), RebuildScope::All)
            .await
            .unwrap();
        assert_eq!(report.records, 3);
        assert_eq!(embedder_r.embedded_texts(), 3);
        assert!(reference.text.search("kayak", 5).unwrap().is_empty());

        // Sync only: add, edit, retire, then rerun.
        let (embedder_s, synced) = open_in(&config_in(&dir_sync));
        let indexer = synced.indexer(&embedder_s);
        indexer.sync(&corpus.initial(), &[]).await.unwrap();
        sync_retired_step(&indexer, &corpus).await;
        assert_same_state(&synced, &reference, &corpus).await;

        // Sync, then a rebuild over the same final records.
        let (emb_sync_rebuild, synced_then_rebuilt) = open_in(&config_in(&dir_sync_rebuild));
        let indexer = synced_then_rebuilt.indexer(&emb_sync_rebuild);
        indexer.sync(&corpus.initial(), &[]).await.unwrap();
        sync_retired_step(&indexer, &corpus).await;
        indexer
            .rebuild(&corpus.last(), RebuildScope::All)
            .await
            .unwrap();
        assert_same_state(&synced_then_rebuilt, &reference, &corpus).await;

        // A rebuild over the first records, then the rest of the walk as syncs.
        let (emb_rebuild_sync, rebuilt_then_synced) = open_in(&config_in(&dir_rebuild_sync));
        let indexer = rebuilt_then_synced.indexer(&emb_rebuild_sync);
        indexer
            .rebuild(&corpus.initial(), RebuildScope::All)
            .await
            .unwrap();
        sync_retired_step(&indexer, &corpus).await;
        assert_same_state(&rebuilt_then_synced, &reference, &corpus).await;
    }

    #[tokio::test]
    async fn retiring_the_only_record_that_declared_an_entity_removes_its_row() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_in(&dir);
        let (embedder, stores) = open_in(&config);
        let indexer = stores.indexer(&embedder);
        let mut gone = record("slack-gone", "kayak rota for the spring");
        gone.entities = vec!["linear:AB-500".to_string(), "linear:AB-123".to_string()];
        let mut kept = record("slack-kept", "budget review");
        kept.entities = vec!["linear:AB-123".to_string()];
        let only_gone = EntityRef::new(EntityKind::LinearIssue, "AB-500");
        let shared = EntityRef::new(EntityKind::LinearIssue, "AB-123");
        indexer
            .sync(&[gone.clone(), kept.clone()], &[])
            .await
            .unwrap();
        assert!(stores.graph.has_entity(&only_gone).unwrap());

        indexer
            .sync(std::slice::from_ref(&kept), std::slice::from_ref(&gone))
            .await
            .unwrap();

        assert!(!stores.graph.has_entity(&only_gone).unwrap());
        assert!(stores.graph.has_entity(&shared).unwrap());
    }

    #[tokio::test]
    async fn rebuild_does_not_index_a_vault_note_whose_file_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_in(&dir);
        let vault = Vault::new(dir.path().join("vault"));
        let note_dir = vault.root().join("40-49 Removal test/41 Notes");
        fs::create_dir_all(&note_dir).unwrap();
        let note_path = note_dir.join("rebuilt-away.md");
        fs::write(&note_path, "tentative kayak rota for the spring").unwrap();
        let note = vault_note(&note_path, "tentative kayak rota for the spring");
        let kept = record("slack-kept", "budget review");
        ParquetStore::new(&config)
            .write_changed(&[note.clone(), kept.clone()])
            .unwrap();
        fs::remove_file(&note_path).unwrap();
        let embedder = Arc::new(Embedder::fake(DIMS));

        let report = crate::rebuild_with(&config, &vault, RebuildScope::All, Arc::clone(&embedder))
            .await
            .unwrap();

        assert_eq!(report.records, 1);
        let stores = Stores::open(&config, &embedder).unwrap();
        assert!(stores.text.search("kayak", 5).unwrap().is_empty());
        assert_eq!(stores.text.search("budget", 5).unwrap()[0].id, kept.id);
        assert!(!stores
            .vector_ids_for("tentative kayak rota")
            .await
            .contains(&note.id));
        assert!(stores
            .graph
            .relations_by_evidence(&note.id)
            .unwrap()
            .is_empty());
        assert_eq!(stores.state.get_hash(&note.id), None);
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
