use super::*;
use serde_json::json;

const ACCOUNT: &str = "owner@example.com";

fn full_message(body: &str) -> Value {
    json!({"message":{"id":"a1","threadId":"a1","internalDate":"1793012400000",
        "labelIds":["INBOX"],"historyId":"7",
        "payload":{"mimeType":"text/plain","body":{"data":body}}}})
}

fn snapshot_text(full: &Value) -> String {
    serde_json::to_string(
        &json!({"schema":SCHEMA,"account":ACCOUNT,"message_id":"a1","full_message":full}),
    )
    .unwrap()
}

/// Writes one manifest the way the fetcher does and returns its record ID.
fn write_manifest(root: &Path, content: String, version: u8) -> String {
    let id = message_record_id(&content);
    let manifest = Manifest {
        version,
        message: MessageEntry {
            id: id.clone(),
            source: "gmail".into(),
            kind: "message".into(),
            content,
        },
        attachments: vec![],
    };
    create_layout(root).unwrap();
    publish_manifest(root, &id, &manifest).unwrap();
    id
}

fn manifest_file(root: &Path, id: &str) -> PathBuf {
    root.join("messages").join(format!("{id}.json"))
}

#[test]
fn a_written_manifest_is_read_back_with_its_identity_and_version() {
    let root = tempfile::tempdir().unwrap();
    let full = full_message("original");
    let id = write_manifest(root.path(), snapshot_text(&full), FORMAT_VERSION);

    let retained = read_retained_message(root.path(), &id).unwrap();

    assert_eq!(retained.account, ACCOUNT);
    assert_eq!(retained.message_id, "a1");
    assert_eq!(retained.full_message, full);
    assert_eq!(
        message_version(&retained.full_message, "a1").unwrap(),
        message_version(&full, "a1").unwrap()
    );
}

#[test]
fn label_and_history_changes_keep_the_message_version() {
    let mut relabelled = full_message("original");
    relabelled["message"]["labelIds"] = json!(["INBOX", "Label_1"]);
    relabelled["message"]["historyId"] = json!("99");
    assert_eq!(
        message_version(&full_message("original"), "a1").unwrap(),
        message_version(&relabelled, "a1").unwrap()
    );
    assert_ne!(
        message_version(&full_message("original"), "a1").unwrap(),
        message_version(&full_message("edited"), "a1").unwrap()
    );
}

#[test]
fn a_changed_snapshot_is_rejected_as_a_checksum_mismatch() {
    let root = tempfile::tempdir().unwrap();
    let id = write_manifest(
        root.path(),
        snapshot_text(&full_message("original")),
        FORMAT_VERSION,
    );
    let path = manifest_file(root.path(), &id);
    let edited = std::fs::read_to_string(&path)
        .unwrap()
        .replace("original", "edited");
    std::fs::write(&path, edited).unwrap();

    let error = read_retained_message(root.path(), &id).unwrap_err();

    assert!(
        error.to_string().contains("identity/checksum mismatch"),
        "{error}"
    );
}

#[test]
fn an_unknown_manifest_version_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let id = write_manifest(root.path(), snapshot_text(&full_message("original")), 2);

    let error = read_retained_message(root.path(), &id).unwrap_err();

    assert!(
        error.to_string().contains("identity/checksum mismatch"),
        "{error}"
    );
}

#[test]
fn an_unknown_snapshot_schema_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let content =
        snapshot_text(&full_message("original")).replace(SCHEMA, "pasta.gmail.evidence.v0");
    let id = write_manifest(root.path(), content, FORMAT_VERSION);

    let error = read_retained_message(root.path(), &id).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("unsupported retained Gmail evidence schema"),
        "{error}"
    );
}

#[test]
fn empty_and_truncated_manifests_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    let id = write_manifest(
        root.path(),
        snapshot_text(&full_message("original")),
        FORMAT_VERSION,
    );
    let path = manifest_file(root.path(), &id);

    std::fs::write(&path, b"").unwrap();
    assert!(read_retained_message(root.path(), &id).is_err());

    std::fs::write(&path, b"{\"version\":1,\"message\":{\"id\"").unwrap();
    assert!(read_retained_message(root.path(), &id).is_err());
}

#[test]
fn a_manifest_missing_its_message_section_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let id = write_manifest(
        root.path(),
        snapshot_text(&full_message("original")),
        FORMAT_VERSION,
    );
    std::fs::write(
        manifest_file(root.path(), &id),
        br#"{"version":1,"attachments":[]}"#,
    )
    .unwrap();

    assert!(read_retained_message(root.path(), &id).is_err());
}

#[test]
fn crlf_line_endings_and_delimiters_inside_values_round_trip() {
    let root = tempfile::tempdir().unwrap();
    let full = full_message("line one\r\nline \"two\" with }, ] and \"message\":1");
    let id = write_manifest(root.path(), snapshot_text(&full), FORMAT_VERSION);
    let path = manifest_file(root.path(), &id);
    let pretty =
        serde_json::to_string_pretty(&read_manifest::<MessageEntry>(&path).unwrap()).unwrap();
    std::fs::write(&path, pretty.replace('\n', "\r\n")).unwrap();

    let retained = read_retained_message(root.path(), &id).unwrap();

    assert_eq!(retained.full_message, full);
}

#[test]
fn keys_that_prefix_another_key_do_not_shadow_it() {
    let root = tempfile::tempdir().unwrap();
    let mut full = full_message("original");
    full["message"]["payloadExtra"] = json!("not the payload");
    let content = serde_json::to_string(&json!({"schema":SCHEMA,"account":ACCOUNT,"account_id":"other","message_id":"a1","full_message":full})).unwrap();
    let id = write_manifest(root.path(), content, FORMAT_VERSION);

    let retained = read_retained_message(root.path(), &id).unwrap();

    assert_eq!(retained.account, ACCOUNT);
}

#[test]
fn relative_roots_and_malformed_record_ids_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let id = write_manifest(
        root.path(),
        snapshot_text(&full_message("original")),
        FORMAT_VERSION,
    );

    assert!(read_retained_message(Path::new("relative"), &id).is_err());
    assert!(read_retained_message(root.path(), "gmail-message-short").is_err());
    assert!(read_retained_message(root.path(), "slack-message-x").is_err());
}

#[test]
fn retained_ids_are_sorted_and_ignore_other_files() {
    let root = tempfile::tempdir().unwrap();
    let first = write_manifest(
        root.path(),
        snapshot_text(&full_message("a")),
        FORMAT_VERSION,
    );
    let second = write_manifest(
        root.path(),
        snapshot_text(&full_message("b")),
        FORMAT_VERSION,
    );
    std::fs::write(root.path().join("messages").join("notes.txt"), b"x").unwrap();

    let ids = retained_message_ids(root.path()).unwrap();

    let mut expected = vec![first, second];
    expected.sort();
    assert_eq!(ids, expected);
}

#[test]
fn reads_never_create_the_layout() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("not-yet");

    assert!(retained_message_ids(&missing).is_err());
    assert!(!missing.exists());
}

#[test]
fn explicit_directory_wins_and_configuration_is_not_read_when_unneeded() {
    let explicit = PathBuf::from("/explicit");
    let mut read_config = false;

    let resolved = resolve_evidence_dir(Some(&explicit), || {
        read_config = true;
        Some(PathBuf::from("/configured"))
    });

    assert_eq!(resolved, Some(explicit));
    assert!(!read_config);
}

#[test]
fn an_empty_configured_directory_counts_as_unset() {
    if std::env::var_os(EVIDENCE_DIR_ENV).is_some_and(|value| !value.is_empty()) {
        return;
    }
    assert_eq!(resolve_evidence_dir(None, || Some(PathBuf::new())), None);
}

/// A manifest exactly as the fetcher wrote it before this crate existed (version 1, one
/// text attachment), produced by the pre-change `EvidenceStore` and stored byte for byte.
const PRE_CHANGE_MANIFEST: &str = include_str!("../fixtures/pre_change_manifest.json");
const PRE_CHANGE_ID: &str =
    "gmail-message-539a0a7f0783ea7ae979c4c03a61c73931d69713d0ec905d7bb482055d3abedb";

#[test]
fn a_manifest_written_before_this_crate_still_reads() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("messages")).unwrap();
    std::fs::write(
        manifest_file(root.path(), PRE_CHANGE_ID),
        PRE_CHANGE_MANIFEST,
    )
    .unwrap();

    let retained = read_retained_message(root.path(), PRE_CHANGE_ID).unwrap();
    let manifest =
        read_manifest::<MessageEntry>(&manifest_file(root.path(), PRE_CHANGE_ID)).unwrap();

    assert_eq!(retained.account, "owner@example.com");
    assert_eq!(retained.message_id, "a1");
    assert!(message_version(&retained.full_message, "a1").is_ok());
    assert_eq!(retained_message_ids(root.path()).unwrap(), [PRE_CHANGE_ID]);
    assert_eq!(manifest.attachments.len(), 1);
    assert_eq!(manifest.attachments[0].part_path, "0.1");
}

#[test]
fn a_manifest_without_its_attachment_list_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let id = write_manifest(
        root.path(),
        snapshot_text(&full_message("original")),
        FORMAT_VERSION,
    );
    let path = manifest_file(root.path(), &id);
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest.as_object_mut().unwrap().remove("attachments");
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();

    assert!(read_manifest::<MessageEntry>(&path).is_err());
    assert!(read_retained_message(root.path(), &id).is_err());
}
