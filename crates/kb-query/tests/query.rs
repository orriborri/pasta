//! Integration tests for the structured query layer over a temp Parquet +
//! graph derived from a fixed record fixture.

use chrono::{DateTime, TimeZone, Utc};
use kb_core::{EntityKind, EntityRef, KbConfig, Kind, Record, RelationKind, Source};
use kb_query::Kb;
use kb_storage::{Embedder, ParquetStore};
use std::sync::Arc;

fn at(y: i32, mo: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, 12, 0, 0).unwrap()
}

fn rec(id: &str, source: Source, kind: Kind, created: DateTime<Utc>) -> Record {
    Record {
        id: id.to_string(),
        source,
        kind,
        title: format!("title {id}"),
        content: format!("content of {id}"),
        author: String::new(),
        participants: vec![],
        created_at: created,
        updated_at: created,
        url: format!("https://example/{id}"),
        thread_id: String::new(),
        entities: vec![],
        tags: vec![],
    }
}

struct TempConfig {
    dir: std::path::PathBuf,
    config: KbConfig,
    kb: Kb,
}
impl TempConfig {
    fn new() -> Self {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "kb-query-it-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config = KbConfig {
            data_dir: dir.clone(),
        };
        let kb = Kb::open(&config).unwrap();
        Self { dir, config, kb }
    }
}
impl Drop for TempConfig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Build a fixture: a commit (authored by alice, references AB-1) and a Slack
/// message (in thread T1, mentions AB-1). AB-1 has no record of its own.
fn setup() -> TempConfig {
    let tc = TempConfig::new();

    let mut commit = rec("git-repo-abc", Source::Git, Kind::Commit, at(2026, 1, 1));
    commit.author = "alice".into();
    commit.entities = vec!["linear:AB-1".into()];

    let mut msg = rec("slack-C1-1.0", Source::Slack, Kind::Message, at(2026, 2, 1));
    msg.author = "bob".into();
    msg.thread_id = "T1".into();
    msg.entities = vec!["linear:AB-1".into()];

    let records = vec![commit, msg];

    tc.kb.ingest(&records).unwrap();

    tc
}

#[test]
fn get_entity_present_and_absent() {
    let tc = setup();
    // The commit has a backing record.
    let commit = EntityRef::new(EntityKind::Commit, "repo-abc");
    let cv = kb_query::get_entity(&tc.kb, &commit).unwrap();
    assert!(cv.present, "commit record exists");
    assert!(cv.out_degree >= 1);

    // AB-1 is only a relation endpoint; no record.
    let issue = EntityRef::new(EntityKind::LinearIssue, "AB-1");
    let iv = kb_query::get_entity(&tc.kb, &issue).unwrap();
    assert!(!iv.present, "issue has no backing record");
    assert!(iv.in_degree >= 1, "issue is referenced/mentioned");
}

#[test]
fn get_related_directions_filter_and_determinism() {
    let tc = setup();
    let issue = EntityRef::new(EntityKind::LinearIssue, "AB-1");

    let all = kb_query::get_related(&tc.kb, &issue, None, 50).unwrap();
    // AB-1 is the object of a References (from commit) and a Mentions (from msg).
    assert!(all.relations.len() >= 2);

    let refs = kb_query::get_related(&tc.kb, &issue, Some(RelationKind::References), 50).unwrap();
    assert!(refs.relations.iter().all(|r| r.predicate == "references"));
    assert!(!refs.relations.is_empty());

    // Determinism.
    let again = kb_query::get_related(&tc.kb, &issue, None, 50).unwrap();
    assert_eq!(all, again);
}

#[test]
fn get_evidence_present_and_absent() {
    let tc = setup();
    let present = kb_query::get_evidence(&tc.kb, &["git-repo-abc"]).unwrap();
    assert_eq!(present.len(), 1);
    assert_eq!(present[0].record_id, "git-repo-abc");
    assert!(!present[0].title.is_empty());

    let absent = kb_query::get_evidence(&tc.kb, &["does-not-exist"]).unwrap();
    assert!(absent.is_empty(), "absent evidence is not fabricated");
}

#[test]
fn get_context_is_grounded() {
    let tc = setup();
    let issue = EntityRef::new(EntityKind::LinearIssue, "AB-1");
    let ctx = kb_query::get_context(&tc.kb, &issue, 50).unwrap();

    assert!(!ctx.relations.is_empty());
    // Every relation traces to an evidence id.
    for r in &ctx.relations {
        assert!(!r.evidence_record_id.is_empty());
    }
    // Every evidence view corresponds to a real record id from the fixture.
    let known: std::collections::HashSet<&str> =
        ["git-repo-abc", "slack-C1-1.0"].into_iter().collect();
    for e in &ctx.evidence {
        assert!(known.contains(e.record_id.as_str()));
    }
}

#[test]
fn get_timeline_is_ordered_and_deterministic() {
    let tc = setup();
    let issue = EntityRef::new(EntityKind::LinearIssue, "AB-1");
    let tl = kb_query::get_timeline(&tc.kb, &issue, 50).unwrap();
    assert_eq!(tl.len(), 2);
    // Commit (Jan) before message (Feb).
    assert_eq!(tl[0].record.record_id, "git-repo-abc");
    assert_eq!(tl[1].record.record_id, "slack-C1-1.0");
    assert!(tl[0].at <= tl[1].at);

    let again = kb_query::get_timeline(&tc.kb, &issue, 50).unwrap();
    assert_eq!(tl, again);
}

#[test]
fn get_changes_pages_stably_with_opaque_cursor() {
    let tc = setup();

    let first = kb_query::get_changes(&tc.kb, None, None, 1).unwrap();
    assert_eq!(first.records.len(), 1);
    assert!(first.has_more);
    assert_eq!(first.records[0].record_id, "git-repo-abc");
    let cursor = first.next_cursor.expect("first page has cursor");

    let second = kb_query::get_changes(&tc.kb, Some(&cursor), None, 10).unwrap();
    assert_eq!(second.records.len(), 1);
    assert!(!second.has_more);
    assert_eq!(second.records[0].record_id, "slack-C1-1.0");
    assert_ne!(second.next_cursor.as_deref(), Some(cursor.as_str()));

    let empty =
        kb_query::get_changes(&tc.kb, second.next_cursor.as_deref(), Some("git"), 10).unwrap();
    assert!(empty.records.is_empty());
    assert_eq!(empty.next_cursor, second.next_cursor);
}

#[test]
fn get_changes_pages_by_ingestion_not_source_time() {
    let tc = TempConfig::new();
    let store = tc.kb.store();
    let future_event = rec(
        "calendar-future",
        Source::Calendar,
        Kind::Event,
        at(2099, 1, 1),
    );
    store.write_at(&[future_event], at(2026, 9, 1)).unwrap();

    let first = kb_query::get_changes(&tc.kb, None, None, 10).unwrap();
    assert_eq!(first.records.len(), 1);
    let cursor = first.next_cursor.unwrap();

    // Fetched later, but dated long before the cursor's record.
    let late = rec("git-old-commit", Source::Git, Kind::Commit, at(2020, 1, 1));
    store.write_at(&[late], at(2026, 9, 2)).unwrap();

    let second = kb_query::get_changes(&tc.kb, Some(&cursor), None, 10).unwrap();
    let ids: Vec<_> = second
        .records
        .iter()
        .map(|r| r.record_id.as_str())
        .collect();
    assert_eq!(ids, ["git-old-commit"]);
    assert!(second.records[0].ingested_at.starts_with("2026-09-02"));
}

#[test]
fn get_changes_reports_newest_ingested_version() {
    let tc = TempConfig::new();
    let store = tc.kb.store();
    let mut v1 = rec("linear-AB-1", Source::Linear, Kind::Issue, at(2026, 1, 1));
    store.write_at(&[v1.clone()], at(2026, 9, 1)).unwrap();
    v1.title = "renamed".into();
    store
        .write_at(&[v1], at(2026, 9, 1) + chrono::Duration::milliseconds(1))
        .unwrap();

    let page = kb_query::get_changes(&tc.kb, None, None, 10).unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].title, "renamed");
}

#[test]
fn get_changes_rejects_malformed_cursor() {
    let tc = setup();
    assert!(kb_query::get_changes(&tc.kb, Some("not-a-cursor"), None, 10).is_err());
}

#[test]
fn late_arrival_and_same_timestamp_edit_are_visible_after_cursor() {
    let tc = setup();
    let first = kb_query::get_changes(&tc.kb, None, None, 100).unwrap();
    let mut old = rec("git-late", Source::Git, Kind::Commit, at(2020, 1, 1));
    let parquet = tc.kb.store();
    parquet.write(std::slice::from_ref(&old)).unwrap();
    let next = kb_query::get_changes(&tc.kb, first.next_cursor.as_deref(), None, 100).unwrap();
    assert_eq!(next.records.len(), 1);
    assert_eq!(next.records[0].record_id, old.id);
    old.content = "Edited without changing source timestamp".into();
    parquet.write(&[old]).unwrap();
    let edited = kb_query::get_changes(&tc.kb, next.next_cursor.as_deref(), None, 100).unwrap();
    assert_eq!(edited.records.len(), 1);
    let evidence = kb_query::get_evidence(&tc.kb, &["git-late"]).unwrap();
    assert_eq!(evidence.len(), 1);
    assert_eq!(
        evidence[0].content,
        "Edited without changing source timestamp"
    );
}

#[test]
fn assistant_capture_restart_import_retrieve_and_search_preserves_versions() {
    let temp = TempConfig::new();
    let path = temp.dir.join("assistant.sqlite");
    let store = pasta_assistant::Store::open(&path).unwrap();
    let id = store
        .capture("telegram", "owner/chat/message", "Call the electrician")
        .unwrap();
    store
        .capture("telegram", "owner/chat/message", "Call the plumber instead")
        .unwrap();
    drop(store);
    let records = kb_fetchers::assistant::AssistantFetcher::new(Some(path))
        .read_records()
        .unwrap();
    let parquet = temp.kb.store();
    assert_eq!(parquet.write_changed(&records).unwrap(), records.len());
    assert_eq!(parquet.write_changed(&records).unwrap(), 0);
    let record_id = format!("vault-assistant-{id}");
    let evidence = kb_query::get_evidence(&temp.kb, &[&record_id]).unwrap();
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].content, "Call the electrician");
    assert_eq!(evidence[0].url, format!("assistant:evidence:{id}"));
    let text = kb_storage::TextIndex::open(&temp.config).unwrap();
    text.upsert(&records).unwrap();
    assert!(!text.search("electrician", 5).unwrap().is_empty());
    assert_eq!(evidence[0].source, "assistant");
    let page = kb_query::get_changes(&temp.kb, None, Some("assistant"), 10).unwrap();
    assert_eq!(page.records.len(), 2);
    assert!(page.records.iter().all(|r| !r.ingested_at.is_empty()));
    let vault_page = kb_query::get_changes(&temp.kb, None, Some("vault"), 10).unwrap();
    assert!(vault_page.records.is_empty());
}

/// A capture stored before `Source::Assistant` (Vault source, same ID) reads
/// back as an assistant capture, and a rescan of the same capture adds no version.
#[test]
fn legacy_vault_capture_is_read_as_assistant_and_rescan_does_not_duplicate() {
    let temp = TempConfig::new();
    let path = temp.dir.join("assistant.sqlite");
    let store = pasta_assistant::Store::open(&path).unwrap();
    let id = store
        .capture("telegram", "owner/chat/message", "Call the electrician")
        .unwrap();
    drop(store);
    let fetched = kb_fetchers::assistant::AssistantFetcher::new(Some(path))
        .read_records()
        .unwrap();
    // The release before this one stored the capture as `Vault`; the tag on
    // disk is the same string, so writing it with `Vault` reproduces that file.
    let mut legacy = fetched.clone();
    for record in &mut legacy {
        record.source = Source::Vault;
    }
    let parquet = temp.kb.store();
    parquet.write(&legacy).unwrap();

    assert_eq!(parquet.write_changed(&fetched).unwrap(), 0);
    let record_id = format!("vault-assistant-{id}");
    let evidence = kb_query::get_evidence(&temp.kb, &[&record_id]).unwrap();
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].source, "assistant");
    let assistant = kb_query::get_changes(&temp.kb, None, Some("assistant"), 10).unwrap();
    assert_eq!(assistant.records.len(), 1);
    let vault = kb_query::get_changes(&temp.kb, None, Some("vault"), 10).unwrap();
    assert!(vault.records.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn gmail_attachment_originals_rebuild_search_after_projection_loss() {
    use std::os::unix::fs::PermissionsExt;
    // The Gmail fetcher reads [gog] config, so keep it off the real config file.
    pasta_common::test_util::use_temp_config();
    let temp = TempConfig::new();
    let executable = temp.dir.join("gog");
    std::fs::write(&executable, r"#!/usr/bin/env python3
import json, sys, base64
if 'search' in sys.argv:
    print(json.dumps({'messages':[{'id':'a1'}]}))
else:
    assert 'get' in sys.argv
    data = b'call electrician'
    print(json.dumps({'headers':{'subject':'Original mail'},'body':'Retained original message',
      'message':{'id':'a1','threadId':'a1','internalDate':'1793012400000',
        'payload':{'mimeType':'multipart/mixed','parts':[
          {'partId':'1','filename':'../notes.txt','mimeType':'text/plain','body':{'size':len(data),'data':base64.urlsafe_b64encode(data).decode()}}]}}}))
").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let fetcher =
        kb_fetchers::gmail::GmailFetcher::new(kb_fetchers::gmail::GmailSettings::default())
            .with_account("owner@example.com")
            .with_gog_executable(&executable)
            .with_evidence_dir(temp.dir.join("originals"));
    let config = KbConfig {
        data_dir: temp.dir.join("indexes"),
    };
    let state = kb_core::SyncState::open_staged(&config).unwrap();
    let records = fetcher.read_records(&state).await.unwrap();
    assert_eq!(records.len(), 2);
    let attachment = records
        .iter()
        .find(|record| record.kind == Kind::Doc)
        .unwrap();
    let attachment_id = attachment.id.clone();
    let expected_content = attachment.content.clone();
    ParquetStore::new(&config).write_changed(&records).unwrap();
    state.commit_windows().unwrap();
    drop(state);
    std::fs::remove_dir_all(&config.data_dir).unwrap();
    // No provider reads are possible now; only retained originals remain.
    std::fs::remove_file(executable).unwrap();
    let replay = fetcher.retained_records().unwrap();
    ParquetStore::new(&config).write_changed(&replay).unwrap();
    let text = kb_storage::TextIndex::open(&config).unwrap();
    text.upsert(&replay).unwrap();
    assert!(!text.search("electrician", 5).unwrap().is_empty());
    let kb = Kb::open(&config).unwrap();
    let evidence = kb_query::get_evidence(&kb, &[&attachment_id]).unwrap();
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].content, expected_content);
    assert!(!temp.dir.join("notes.txt").exists());
}

#[tokio::test]
async fn search_finds_record_offline_with_fake_embedder() {
    use kb_storage::VectorStore;

    let temp = TempConfig::new();
    let embedder = Arc::new(Embedder::fake(16));
    let texts = vec!["quarterly budget review".to_string()];
    let embeddings = embedder.embed_batch(&texts).await.unwrap();
    VectorStore::new(&temp.config, Arc::clone(&embedder))
        .upsert(
            &["r1".to_string()],
            &texts,
            &["vault".to_string()],
            &[String::new()],
            &["2026-01-01 00:00".to_string()],
            &[String::new()],
            embeddings,
        )
        .await
        .unwrap();

    let outcome = kb_query::search(
        &temp.config,
        embedder,
        "quarterly budget review",
        &kb_query::SearchFilter::default(),
        5,
    )
    .await
    .unwrap();
    assert_eq!(outcome.degraded, None, "a working embedder is not degraded");
    assert_eq!(
        outcome.hits.first().map(|h| h.record_id.as_str()),
        Some("r1")
    );
}

/// Embed and index `(id, content, source)` rows in the vector store.
async fn index_vectors(
    config: &KbConfig,
    embedder: &Arc<kb_storage::Embedder>,
    rows: &[(String, String, String)],
) {
    use kb_storage::VectorStore;

    let ids: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
    let contents: Vec<String> = rows.iter().map(|r| r.1.clone()).collect();
    let sources: Vec<String> = rows.iter().map(|r| r.2.clone()).collect();
    let titles = vec![String::new(); rows.len()];
    let created = vec!["2026-01-01 00:00".to_string(); rows.len()];
    let urls = vec![String::new(); rows.len()];
    let embeddings = embedder.embed_batch(&contents).await.unwrap();
    VectorStore::new(config, Arc::clone(embedder))
        .upsert(
            &ids, &contents, &sources, &titles, &created, &urls, embeddings,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn source_filtered_search_returns_limit_hits_of_that_source() {
    let temp = TempConfig::new();
    let embedder = Arc::new(Embedder::fake(16));
    // Many more vault hits than the limit, so the slack hits can only be found
    // by looking past the first page of candidates.
    let mut rows: Vec<(String, String, String)> = (0..40)
        .map(|i| {
            (
                format!("vault-{i}"),
                format!("budget note {i}"),
                "vault".to_string(),
            )
        })
        .collect();
    rows.extend((0..3).map(|i| {
        (
            format!("slack-{i}"),
            format!("budget chat {i}"),
            "slack".to_string(),
        )
    }));
    index_vectors(&temp.config, &embedder, &rows).await;

    let filter = kb_query::SearchFilter {
        source: Some("slack".into()),
        ..Default::default()
    };
    let hits = kb_query::search(&temp.config, embedder, "budget", &filter, 3)
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 3, "limit hits of the source come back");
    assert!(hits.iter().all(|h| h.source == "slack"));
}

#[tokio::test]
async fn search_falls_back_to_full_text_with_a_degraded_flag_when_vector_search_fails() {
    let temp = TempConfig::new();
    let indexed = Arc::new(Embedder::fake(16));
    index_vectors(
        &temp.config,
        &indexed,
        &[(
            "r1".into(),
            "quarterly budget review".into(),
            "vault".into(),
        )],
    )
    .await;
    let mut record = rec("r1", Source::Vault, Kind::Doc, at(2026, 1, 1));
    record.content = "quarterly budget review".into();
    kb_storage::TextIndex::open(&temp.config)
        .unwrap()
        .upsert(&[record])
        .unwrap();

    // An embedder whose vectors do not match the index cannot run the vector
    // half of the search. The full-text hits still come back, flagged.
    let mismatched = Arc::new(Embedder::fake(8));
    let outcome = kb_query::search(
        &temp.config,
        mismatched,
        "quarterly budget review",
        &kb_query::SearchFilter::default(),
        5,
    )
    .await
    .unwrap();
    assert!(
        outcome.degraded.is_some(),
        "a failed vector search is flagged, not swallowed"
    );
    let ids: Vec<&str> = outcome.hits.iter().map(|h| h.record_id.as_str()).collect();
    assert_eq!(ids, vec!["r1"], "full-text hits still come back");
}

#[tokio::test]
async fn search_on_an_empty_index_returns_no_hits() {
    let temp = TempConfig::new();
    let embedder = Arc::new(Embedder::fake(16));
    let hits = kb_query::search(
        &temp.config,
        embedder,
        "anything",
        &kb_query::SearchFilter::default(),
        5,
    )
    .await
    .unwrap()
    .hits;
    assert!(hits.is_empty());
}

#[tokio::test]
async fn participant_filter_applies_before_the_limit() {
    let temp = TempConfig::new();
    let embedder = Arc::new(Embedder::fake(16));
    let mut records: Vec<Record> = (0..6)
        .map(|i| {
            let mut r = rec(
                &format!("bob-{i}"),
                Source::Slack,
                Kind::Message,
                at(2026, 1, 1),
            );
            r.content = format!("budget thread {i}");
            r.participants = vec!["bob".into()];
            r
        })
        .collect();
    let mut alice = rec("alice-1", Source::Slack, Kind::Message, at(2026, 1, 1));
    alice.content = "budget thread alice".into();
    alice.participants = vec!["alice".into()];
    records.push(alice);
    temp.kb.store().write(&records).unwrap();
    let rows: Vec<(String, String, String)> = records
        .iter()
        .map(|r| (r.id.clone(), r.content.clone(), r.source.to_string()))
        .collect();
    index_vectors(&temp.config, &embedder, &rows).await;

    let filter = kb_query::SearchFilter {
        participant: Some("alice".into()),
        ..Default::default()
    };
    let hits = kb_query::search(&temp.config, embedder, "budget", &filter, 1)
        .await
        .unwrap()
        .hits;
    let ids: Vec<&str> = hits.iter().map(|h| h.record_id.as_str()).collect();
    assert_eq!(ids, vec!["alice-1"]);
}

#[tokio::test]
async fn date_filter_applies_before_the_limit() {
    let temp = TempConfig::new();
    let embedder = Arc::new(Embedder::fake(16));
    let mut records: Vec<Record> = (0..6)
        .map(|i| {
            let mut r = rec(
                &format!("jan-{i}"),
                Source::Slack,
                Kind::Message,
                at(2026, 1, 1),
            );
            r.content = format!("budget thread {i}");
            r
        })
        .collect();
    let mut june = rec("june-1", Source::Slack, Kind::Message, at(2026, 6, 1));
    june.content = "budget thread june".into();
    records.push(june);
    temp.kb.store().write(&records).unwrap();
    let rows: Vec<(String, String, String)> = records
        .iter()
        .map(|r| (r.id.clone(), r.content.clone(), r.source.to_string()))
        .collect();
    index_vectors(&temp.config, &embedder, &rows).await;

    let filter = kb_query::SearchFilter {
        created_after: Some(at(2026, 5, 1)),
        ..Default::default()
    };
    let hits = kb_query::search(&temp.config, embedder, "budget", &filter, 2)
        .await
        .unwrap()
        .hits;
    let ids: Vec<&str> = hits.iter().map(|h| h.record_id.as_str()).collect();
    assert_eq!(ids, vec!["june-1"]);
}

#[test]
fn entity_refs_and_relation_kinds_parse_in_one_place() {
    use kb_query::{parse_entity_ref, parse_relation_kind};

    let issue = parse_entity_ref("linear:AB-123").unwrap();
    assert_eq!(issue, EntityRef::new(EntityKind::LinearIssue, "AB-123"));
    assert_eq!(issue.canonical(), "linear:AB-123");

    assert!(parse_entity_ref("").is_err(), "empty input");
    assert!(parse_entity_ref("AB-123").is_err(), "no kind separator");
    assert!(parse_entity_ref("nope:AB-123").is_err(), "unknown kind");
    assert!(parse_entity_ref("linear:").is_err(), "empty id");

    assert_eq!(
        parse_relation_kind("references").unwrap(),
        RelationKind::References
    );
    assert!(parse_relation_kind("").is_err(), "empty kind");
    assert!(parse_relation_kind("nope").is_err(), "unknown kind");
}

#[test]
fn get_context_reads_the_record_corpus_at_most_once() {
    let tc = setup();
    let issue = EntityRef::new(EntityKind::LinearIssue, "AB-1");
    let before = tc.kb.store().corpus_reads();
    let ctx = kb_query::get_context(&tc.kb, &issue, 50).unwrap();
    assert_eq!(ctx.evidence.len(), 2);
    assert!(tc.kb.store().corpus_reads() - before <= 1);
}

#[test]
fn record_only_queries_leave_the_graph_database_alone() {
    let tc = TempConfig::new();
    tc.kb
        .store()
        .write(&[rec("git-only", Source::Git, Kind::Commit, at(2026, 1, 1))])
        .unwrap();
    let page = kb_query::get_changes(&tc.kb, None, None, 10).unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(
        kb_query::get_evidence(&tc.kb, &["git-only"]).unwrap().len(),
        1
    );
    assert!(!tc.config.graph_path().exists());
}
