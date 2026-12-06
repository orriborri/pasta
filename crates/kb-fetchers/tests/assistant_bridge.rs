use kb_core::Source;
use kb_fetchers::assistant::AssistantFetcher;
use pasta_assistant::Store;

#[test]
fn restart_preserves_original_versions_and_collision_free_logical_identity() {
    let path = std::env::temp_dir().join(format!("assistant-bridge-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    assert!(AssistantFetcher::new(Some(path.clone()))
        .read_records()
        .is_err());
    assert!(!path.exists());
    let store = Store::open(&path).unwrap();
    let first = store
        .capture("telegram", "owner/chat/message", "Call electrician")
        .unwrap();
    assert_eq!(
        store
            .capture("telegram", "owner/chat/message", "Call electrician")
            .unwrap(),
        first
    );
    store
        .capture("telegram", "owner/chat/message", "Call plumber instead")
        .unwrap();
    store.capture("a:b", "c", "Boundary one").unwrap();
    store.capture("a", "b:c", "Boundary two").unwrap();
    drop(store);
    let records = AssistantFetcher::new(Some(path.clone()))
        .read_records()
        .unwrap();
    assert_eq!(records.len(), 4);
    let original = records
        .iter()
        .find(|r| r.id == format!("vault-assistant-{first}"))
        .unwrap();
    assert_eq!(original.content, "Call electrician");
    assert_eq!(original.url, format!("assistant:evidence:{first}"));
    assert_eq!(original.source, Source::Assistant);
    assert!(records.iter().all(|r| r.source == Source::Assistant));
    assert_eq!(
        records
            .iter()
            .find(|r| r.content == "Call plumber instead")
            .unwrap()
            .thread_id,
        original.thread_id
    );
    assert_ne!(
        records
            .iter()
            .find(|r| r.content == "Boundary one")
            .unwrap()
            .thread_id,
        records
            .iter()
            .find(|r| r.content == "Boundary two")
            .unwrap()
            .thread_id
    );
    let replay = AssistantFetcher::new(Some(path.clone()))
        .read_records()
        .unwrap();
    assert_eq!(
        records
            .iter()
            .map(kb_core::Record::content_hash)
            .collect::<Vec<_>>(),
        replay
            .iter()
            .map(kb_core::Record::content_hash)
            .collect::<Vec<_>>()
    );
    std::fs::remove_file(path).unwrap();
}

/// `kb sync -s assistant` with no store configured must fail, not report "no new records".
#[test]
fn unconfigured_store_is_an_error_naming_the_setting() {
    let error = AssistantFetcher::new(None).read_records().unwrap_err();
    assert!(error.to_string().contains("PASTA_ASSISTANT_DATABASE"));
}
