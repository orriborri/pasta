use super::*;
use std::path::PathBuf;

const REGISTRY: &str = r#"{"entries":[
  {"jd_id":"00.01","label":"Intake","state":"management","role":"intake"},
  {"jd_id":"41.13","label":"Training","state":"approved"},
  {"jd_id":"41.14","label":"Pilot","state":"proposed"},
  {"jd_id":"41.15","label":"Retired","state":"retired"},
  {"jd_id":"42.01","label":"Photos","state":"approved"}
]}"#;

const SINGLE_LINE_BEFORE: &str = "{\n  \"entries\": [\n    {\"jd_id\": \"41.13\", \"label\": \"Training\", \"state\": \"approved\"}\n  ]\n}\n";
const SINGLE_LINE_AFTER: &str = "{\n  \"entries\": [\n    {\"jd_id\": \"41.13\", \"label\": \"Training\", \"state\": \"approved\"},\n    {\"jd_id\": \"41.16\", \"label\": \"Pilot\", \"state\": \"approved\"}\n  ]\n}\n";
const MULTI_LINE_BEFORE: &str = "{\n  \"entries\": [\n    {\n      \"jd_id\": \"41.13\",\n      \"label\": \"Training\",\n      \"state\": \"approved\"\n    }\n  ]\n}\n";
const MULTI_LINE_AFTER: &str = "{\n  \"entries\": [\n    {\n      \"jd_id\": \"41.13\",\n      \"label\": \"Training\",\n      \"state\": \"approved\"\n    },\n    {\n      \"jd_id\": \"41.16\",\n      \"label\": \"Pilot\",\n      \"state\": \"approved\"\n    }\n  ]\n}\n";

struct Fixture {
    root: tempfile::TempDir,
    registry: PathBuf,
}
impl Fixture {
    fn new(registry_text: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let registry = root.path().join("jdex-registry.json");
        std::fs::write(&registry, registry_text).unwrap();
        Self { root, registry }
    }
    fn store(&self) -> Store {
        Store::open(&self.root.path().join("assistant.sqlite")).unwrap()
    }
    fn text(&self) -> String {
        std::fs::read_to_string(&self.registry).unwrap()
    }
    /// Backup files the approval left next to the registry, as (name, bytes).
    fn backups(&self) -> Vec<(String, Vec<u8>)> {
        std::fs::read_dir(self.root.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().ends_with(".bak"))
            .map(|p| {
                (
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    std::fs::read(&p).unwrap(),
                )
            })
            .collect()
    }
}

fn request(key: &str, jd_id: &str, label: &str) -> JdProposalRequest {
    JdProposalRequest {
        request_key: key.into(),
        jd_id: jd_id.into(),
        label: label.into(),
        rationale: "Pilot files from the owner's cloud drive fit no ID".into(),
        examples: vec!["Pilot/2026".into(), "gmail-message-abc".into()],
    }
}

#[test]
fn propose_records_a_reviewable_proposal_and_leaves_the_registry_alone() {
    let fixture = Fixture::new(REGISTRY);
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("p1", "41.16", "Pilot"))
        .unwrap();
    assert_eq!(proposal.state, JdProposalState::Proposed);
    assert_eq!(proposal.plan.category, "41");
    assert_eq!(proposal.plan.request.label, "Pilot");
    assert_eq!(proposal.plan.request.examples.len(), 2);
    assert_eq!(proposal.digest.len(), 64);
    assert_eq!(
        store.jd_proposal(&proposal.id).unwrap().digest,
        proposal.digest
    );
    assert_eq!(fixture.text(), REGISTRY);
    assert!(fixture.backups().is_empty());
}

#[test]
fn malformed_ids_are_refused() {
    let fixture = Fixture::new(REGISTRY);
    let mut store = fixture.store();
    for (key, id) in [
        ("m1", "41.1"),
        ("m2", "41.1a"),
        ("m3", "4116"),
        ("m4", "41-16"),
        ("m5", "041.16"),
        ("m6", "41.166"),
        ("m7", " 41.16"),
    ] {
        assert!(
            store
                .propose_jd_id(&fixture.registry, &request(key, id, "Pilot"))
                .is_err(),
            "{id} should be refused"
        );
    }
}

#[test]
fn used_ids_are_refused_whatever_their_state() {
    let fixture = Fixture::new(REGISTRY);
    let mut store = fixture.store();
    for (key, id) in [
        ("u1", "41.13"),
        ("u2", "41.14"),
        ("u3", "41.15"),
        ("u4", "00.01"),
    ] {
        assert!(
            store
                .propose_jd_id(&fixture.registry, &request(key, id, "Again"))
                .is_err(),
            "{id} is already in the registry"
        );
    }
}

#[test]
fn ids_outside_an_existing_category_are_refused() {
    let fixture = Fixture::new(REGISTRY);
    let mut store = fixture.store();
    assert!(store
        .propose_jd_id(&fixture.registry, &request("c1", "43.01", "Nowhere"))
        .is_err());
    // A category whose only entry is still proposed does not exist yet.
    let only_proposed =
        Fixture::new(r#"{"entries":[{"jd_id":"44.01","label":"Draft","state":"proposed"}]}"#);
    assert!(store
        .propose_jd_id(&only_proposed.registry, &request("c2", "44.02", "Next"))
        .is_err());
}

#[test]
fn a_pending_id_cannot_be_proposed_twice_and_retries_must_match() {
    let fixture = Fixture::new(REGISTRY);
    let mut store = fixture.store();
    let first = store
        .propose_jd_id(&fixture.registry, &request("p1", "41.16", "Pilot"))
        .unwrap();
    assert!(store
        .propose_jd_id(&fixture.registry, &request("p2", "41.16", "Other"))
        .is_err());
    let retry = store
        .propose_jd_id(&fixture.registry, &request("p1", "41.16", "Pilot"))
        .unwrap();
    assert_eq!(retry.id, first.id);
    assert!(store
        .propose_jd_id(&fixture.registry, &request("p1", "41.16", "Changed"))
        .is_err());
}

#[test]
fn blank_labels_rationales_and_missing_registries_are_refused() {
    let fixture = Fixture::new(REGISTRY);
    let mut store = fixture.store();
    assert!(store
        .propose_jd_id(&fixture.registry, &request("b1", "41.16", "  "))
        .is_err());
    let mut blank_rationale = request("b2", "41.16", "Pilot");
    blank_rationale.rationale = " ".into();
    assert!(store
        .propose_jd_id(&fixture.registry, &blank_rationale)
        .is_err());
    let missing = fixture.root.path().join("no-registry.json");
    assert!(store
        .propose_jd_id(&missing, &request("b3", "41.16", "Pilot"))
        .is_err());
}

#[test]
fn approval_writes_one_approved_entry_in_the_same_format_and_backs_up_the_old_file() {
    let fixture = Fixture::new(SINGLE_LINE_BEFORE);
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("a1", "41.16", "Pilot"))
        .unwrap();
    let approved = store
        .approve_jd_proposal(&proposal.id, &proposal.digest, &fixture.registry)
        .unwrap();
    assert_eq!(approved.state, JdProposalState::Approved);
    assert_eq!(fixture.text(), SINGLE_LINE_AFTER);
    let backups = fixture.backups();
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].1, SINGLE_LINE_BEFORE.as_bytes());
    let registry = Registry::load(&fixture.registry).unwrap();
    let entry = registry
        .entries
        .iter()
        .find(|e| e.jd_id == "41.16")
        .unwrap();
    assert_eq!(entry.state.as_deref(), Some("approved"));
    assert!(
        !entry.gmail_enabled(),
        "approval does not enable Gmail labels"
    );
}

#[test]
fn approval_keeps_multi_line_entries_multi_line() {
    let fixture = Fixture::new(MULTI_LINE_BEFORE);
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("a2", "41.16", "Pilot"))
        .unwrap();
    store
        .approve_jd_proposal(&proposal.id, &proposal.digest, &fixture.registry)
        .unwrap();
    assert_eq!(fixture.text(), MULTI_LINE_AFTER);
}

#[test]
fn approval_keeps_crlf_line_endings() {
    let before = SINGLE_LINE_BEFORE.replace('\n', "\r\n");
    let fixture = Fixture::new(&before);
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("a3", "41.16", "Pilot"))
        .unwrap();
    store
        .approve_jd_proposal(&proposal.id, &proposal.digest, &fixture.registry)
        .unwrap();
    assert_eq!(fixture.text(), SINGLE_LINE_AFTER.replace('\n', "\r\n"));
}

#[test]
fn text_inside_values_and_key_prefixes_do_not_confuse_the_insertion() {
    let before = r#"{"entries_old":[{"jd_id":"41.13","label":"x] } {","state":"approved"}],"note":"\"entries\": [ ] {","entries":[{"jd_id":"41.13","label":"Training ] }","state":"approved"}]}"#;
    let fixture = Fixture::new(before);
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("a4", "41.16", "Pilot"))
        .unwrap();
    store
        .approve_jd_proposal(&proposal.id, &proposal.digest, &fixture.registry)
        .unwrap();
    let after: serde_json::Value = serde_json::from_str(&fixture.text()).unwrap();
    let old: serde_json::Value = serde_json::from_str(before).unwrap();
    assert_eq!(after["entries_old"], old["entries_old"]);
    assert_eq!(after["note"], old["note"]);
    assert_eq!(after["entries"].as_array().unwrap().len(), 2);
    assert_eq!(after["entries"][1]["jd_id"], "41.16");
    assert_eq!(after["entries"][1]["label"], "Pilot");
    assert_eq!(after["entries"][1]["state"], "approved");
}

#[test]
fn a_registry_with_a_duplicate_entries_key_is_refused() {
    let before =
        r#"{"entries":[{"jd_id":"41.13","label":"Training","state":"approved"}],"entries":[]}"#;
    let fixture = Fixture::new(before);
    let mut store = fixture.store();
    assert!(store
        .propose_jd_id(&fixture.registry, &request("d1", "41.16", "Pilot"))
        .is_err());
}

#[test]
fn approval_is_idempotent_and_never_duplicates_the_entry() {
    let fixture = Fixture::new(SINGLE_LINE_BEFORE);
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("i1", "41.16", "Pilot"))
        .unwrap();
    store
        .approve_jd_proposal(&proposal.id, &proposal.digest, &fixture.registry)
        .unwrap();
    store
        .approve_jd_proposal(&proposal.id, &proposal.digest, &fixture.registry)
        .unwrap();
    assert_eq!(fixture.text(), SINGLE_LINE_AFTER);
}

#[test]
fn approval_refuses_a_wrong_digest_and_leaves_the_registry_alone() {
    let fixture = Fixture::new(REGISTRY);
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("w1", "41.16", "Pilot"))
        .unwrap();
    assert!(store
        .approve_jd_proposal(&proposal.id, "deadbeef", &fixture.registry)
        .is_err());
    assert_eq!(fixture.text(), REGISTRY);
    assert_eq!(
        store.jd_proposal(&proposal.id).unwrap().state,
        JdProposalState::Proposed
    );
}

#[test]
fn approval_refuses_an_id_taken_by_hand_after_the_proposal() {
    let fixture = Fixture::new(REGISTRY);
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("t1", "41.16", "Pilot"))
        .unwrap();
    let taken = r#"{"entries":[{"jd_id":"41.16","label":"Trips","state":"approved"}]}"#;
    std::fs::write(&fixture.registry, taken).unwrap();
    assert!(store
        .approve_jd_proposal(&proposal.id, &proposal.digest, &fixture.registry)
        .is_err());
    assert_eq!(fixture.text(), taken);
}

#[test]
fn rejection_records_the_decision_and_blocks_approval() {
    let fixture = Fixture::new(REGISTRY);
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("r1", "41.16", "Pilot"))
        .unwrap();
    let rejected = store.reject_jd_proposal(&proposal.id).unwrap();
    assert_eq!(rejected.state, JdProposalState::Rejected);
    assert_eq!(
        store.jd_proposal(&proposal.id).unwrap().state,
        JdProposalState::Rejected
    );
    assert!(store
        .approve_jd_proposal(&proposal.id, &proposal.digest, &fixture.registry)
        .is_err());
    assert_eq!(fixture.text(), REGISTRY);
    assert!(store
        .reject_jd_proposal(&proposal.id)
        .map(|p| p.state == JdProposalState::Rejected)
        .unwrap());
}

#[test]
fn an_approved_proposal_cannot_be_rejected() {
    let fixture = Fixture::new(SINGLE_LINE_BEFORE);
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("x1", "41.16", "Pilot"))
        .unwrap();
    store
        .approve_jd_proposal(&proposal.id, &proposal.digest, &fixture.registry)
        .unwrap();
    assert!(store.reject_jd_proposal(&proposal.id).is_err());
}

#[test]
fn a_rejected_id_can_be_proposed_again() {
    let fixture = Fixture::new(REGISTRY);
    let mut store = fixture.store();
    let first = store
        .propose_jd_id(&fixture.registry, &request("again1", "41.16", "Pilot"))
        .unwrap();
    store.reject_jd_proposal(&first.id).unwrap();
    assert!(store
        .propose_jd_id(&fixture.registry, &request("again2", "41.16", "Pilot v2"))
        .is_ok());
}

#[test]
fn reads_never_create_the_proposal_table() {
    let fixture = Fixture::new(REGISTRY);
    let store = fixture.store();
    assert!(store.jd_proposals(10).unwrap().is_empty());
    assert!(store.jd_proposal("missing").is_err());
}

#[test]
fn insertion_refuses_malformed_registries_and_used_ids() {
    assert!(insert_approved_entry(b"", "41.16", "Pilot").is_err());
    assert!(insert_approved_entry(b"{\"other\":[]}", "41.16", "Pilot").is_err());
    assert!(insert_approved_entry(REGISTRY.as_bytes(), "41.13", "Pilot").is_err());
    let out = insert_approved_entry(SINGLE_LINE_BEFORE.as_bytes(), "41.16", "Pilot").unwrap();
    assert_eq!(out, SINGLE_LINE_AFTER.as_bytes());
}

#[test]
fn insertion_follows_tab_indents_and_compact_layouts() {
    let tabs = "{\n\t\"entries\": [\n\t\t{\n\t\t\t\"jd_id\": \"41.13\",\n\t\t\t\"label\": \"Training\",\n\t\t\t\"state\": \"approved\"\n\t\t}\n\t]\n}\n";
    let out = insert_approved_entry(tabs.as_bytes(), "41.16", "Pilot").unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "{\n\t\"entries\": [\n\t\t{\n\t\t\t\"jd_id\": \"41.13\",\n\t\t\t\"label\": \"Training\",\n\t\t\t\"state\": \"approved\"\n\t\t},\n\t\t{\n\t\t\t\"jd_id\": \"41.16\",\n\t\t\t\"label\": \"Pilot\",\n\t\t\t\"state\": \"approved\"\n\t\t}\n\t]\n}\n"
    );
    let compact = r#"{"entries":[{"jd_id":"41.13","label":"Training","state":"approved"}]}"#;
    let out = insert_approved_entry(compact.as_bytes(), "41.16", "Pilöt").unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        r#"{"entries":[{"jd_id":"41.13","label":"Training","state":"approved"},{"jd_id": "41.16", "label": "Pilöt", "state": "approved"}]}"#
    );
}

#[cfg(unix)]
#[test]
fn approval_through_a_symlink_updates_the_real_registry_and_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new(SINGLE_LINE_BEFORE);
    let real = fixture.root.path().join("real-registry.json");
    std::fs::rename(&fixture.registry, &real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&real, &fixture.registry).unwrap();
    let mut store = fixture.store();
    let proposal = store
        .propose_jd_id(&fixture.registry, &request("l1", "41.16", "Pilot"))
        .unwrap();
    store
        .approve_jd_proposal(&proposal.id, &proposal.digest, &fixture.registry)
        .unwrap();
    assert!(std::fs::symlink_metadata(&fixture.registry)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read_to_string(&real).unwrap(), SINGLE_LINE_AFTER);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&real), 0o600);
    let backups = fixture.backups();
    assert_eq!(backups.len(), 1);
    assert!(backups[0].0.starts_with("real-registry.json."));
    assert_eq!(mode(&fixture.root.path().join(&backups[0].0)), 0o600);
}
