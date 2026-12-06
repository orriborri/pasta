use super::*;
use std::{os::unix::fs::PermissionsExt, path::PathBuf};

const REGISTRY: &str = r#"{"entries":[
  {"jd_id":"00.01","label":"Intake","state":"management","role":"intake"},
  {"jd_id":"41.13","label":"Training","state":"approved"},
  {"jd_id":"41.14","label":"Proposed","state":"proposed"},
  {"jd_id":"41.15","label":"Retired","state":"retired"},
  {"jd_id":"41.16","label":"Trips","state":"approved"},
  {"jd_id":"42.01","label":"Photos","state":"approved"}
]}"#;

struct Fixture {
    root: tempfile::TempDir,
    registry: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let registry = root.path().join("jdex-registry.json");
        std::fs::write(&registry, REGISTRY).unwrap();
        Self { root, registry }
    }
    fn store(&self) -> Store {
        Store::open(&self.root.path().join("assistant.sqlite")).unwrap()
    }
    /// Writes an executable fake `rclone` that runs `body` as Python.
    fn fake_rclone(&self, body: &str) -> Rclone {
        let script = self.root.path().join("rclone");
        std::fs::write(&script, format!("#!/usr/bin/env python3\n{body}")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        Rclone::new(script)
    }
    fn tree_rclone(&self) -> Rclone {
        self.fake_rclone(
            r#"import json,sys
assert sys.argv[1:] == ['lsjson','--dirs-only','-R','nas:'], sys.argv
print(json.dumps([
  {"Path":"Photos","IsDir":True},
  {"Path":"Photos/2019","IsDir":True},
  {"Path":"Photos/2019/Trips","IsDir":True},
  {"Path":"Work","IsDir":True}]))
"#,
        )
    }
}

fn request(key: &str, path: &str, jd_id: Option<&str>) -> FolderRequest {
    FolderRequest {
        request_key: key.into(),
        remote: "nas".into(),
        path: path.into(),
        jd_id: jd_id.map(Into::into),
        intake: false,
        rationale: "Owner-reviewed photo archive".into(),
    }
}

#[tokio::test]
async fn scan_stores_the_folder_tree_from_rclone_lsjson() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let scan = store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    assert_eq!(scan.folder_count, 4);
    assert_eq!(
        store.folder_tree("nas").unwrap(),
        ["Photos", "Photos/2019", "Photos/2019/Trips", "Work"]
    );
    assert!(store.folder_tree("other").unwrap().is_empty());
    assert_eq!(store.folder_events().unwrap()[0].event, "scan");
}

#[tokio::test]
async fn failed_or_missing_rclone_records_no_scan() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let failing = fixture.fake_rclone("import sys\nsys.exit(3)\n");
    assert!(store.scan_folders("nas", &failing).await.is_err());
    let missing = Rclone::new(fixture.root.path().join("no-such-rclone"));
    assert!(store.scan_folders("nas", &missing).await.is_err());
    assert!(store.folder_tree("nas").unwrap().is_empty());
    assert!(store.folder_events().unwrap().is_empty());
}

#[test]
fn lsjson_parser_handles_crlf_empty_missing_prefix_and_delimiter_cases() {
    assert_eq!(
        parse_lsjson(b"[\r\n {\"Path\":\"Photos/2019\"}\r\n]").unwrap(),
        ["Photos/2019"]
    );
    assert!(parse_lsjson(b"").is_err());
    assert!(parse_lsjson(b"[{\"PathOther\":\"Photos\"}]").is_err());
    assert!(parse_lsjson(b"[{\"Path\":\"../escape\"}]").is_err());
    assert_eq!(parse_lsjson(b"[]").unwrap(), Vec::<String>::new());
}

#[test]
fn folder_paths_are_relative_and_canonical() {
    assert_eq!(normalize_path("/Photos/2019/").unwrap(), "Photos/2019");
    assert!(normalize_path("").is_err());
    assert!(normalize_path("/").is_err());
    assert!(normalize_path("a//b").is_err());
    assert!(normalize_path("a/../b").is_err());
}

#[test]
fn preview_accepts_approved_and_management_ids_only() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    assert!(store
        .preview_folder_mapping(&fixture.registry, &request("ok-1", "Photos", Some("41.13")))
        .is_ok());
    assert!(store
        .preview_folder_mapping(&fixture.registry, &request("ok-2", "Work", Some("00.01")))
        .is_ok());
    for (key, id) in [
        ("proposed", "41.14"),
        ("retired", "41.15"),
        ("unknown", "99.99"),
        ("nearest", "41.12"),
    ] {
        assert!(
            store
                .preview_folder_mapping(&fixture.registry, &request(key, "Work", Some(id)))
                .is_err(),
            "{id} must be refused"
        );
    }
}

#[test]
fn intake_request_resolves_to_the_intake_role_holder_and_needs_one_target() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let mut intake = request("intake-1", "Unsorted", None);
    intake.intake = true;
    let mapping = store
        .preview_folder_mapping(&fixture.registry, &intake)
        .unwrap();
    assert_eq!(mapping.plan.target.jd_id, "00.01");
    let mut both = request("both", "Unsorted", Some("41.13"));
    both.intake = true;
    assert!(store
        .preview_folder_mapping(&fixture.registry, &both)
        .is_err());
    assert!(store
        .preview_folder_mapping(&fixture.registry, &request("none", "Unsorted", None))
        .is_err());
}

#[test]
fn approve_fails_on_a_wrong_digest_and_then_accepts_the_reviewed_one() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let preview = store
        .preview_folder_mapping(
            &fixture.registry,
            &request("digest-1", "Photos", Some("42.01")),
        )
        .unwrap();
    assert!(store.approve_folder_mapping(&preview.id, "wrong").is_err());
    assert_eq!(
        store.folder_mapping(&preview.id).unwrap().state,
        FolderState::Preview
    );
    let approved = store
        .approve_folder_mapping(&preview.id, &preview.digest)
        .unwrap();
    assert_eq!(approved.state, FolderState::Approved);
    assert_eq!(
        store.folder_events().unwrap().last().unwrap().event,
        "approved"
    );
}

#[test]
fn subfolders_inherit_the_nearest_approved_mapping() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let photos = store
        .preview_folder_mapping(
            &fixture.registry,
            &request("photos", "Photos", Some("42.01")),
        )
        .unwrap();
    store
        .approve_folder_mapping(&photos.id, &photos.digest)
        .unwrap();
    let trips = store
        .preview_folder_mapping(
            &fixture.registry,
            &request("trips", "Photos/2019/Trips", Some("41.16")),
        )
        .unwrap();
    // A proposed nearer mapping must not hide the approved one above it.
    let deeper = store
        .preview_folder_mapping(
            &fixture.registry,
            &request("deeper", "Photos/2019/Trips/Raw", Some("41.13")),
        )
        .unwrap();
    assert_eq!(
        store
            .folder_mapping_for("nas", "Photos/2020")
            .unwrap()
            .unwrap()
            .plan
            .target
            .jd_id,
        "42.01"
    );
    assert_eq!(
        store
            .folder_mapping_for("nas", "Photos/2019/Trips/Raw/x")
            .unwrap()
            .unwrap()
            .plan
            .target
            .jd_id,
        "42.01"
    );
    store
        .approve_folder_mapping(&trips.id, &trips.digest)
        .unwrap();
    assert_eq!(
        store
            .folder_mapping_for("nas", "Photos/2019/Trips/Raw")
            .unwrap()
            .unwrap()
            .plan
            .target
            .jd_id,
        "41.16"
    );
    store
        .approve_folder_mapping(&deeper.id, &deeper.digest)
        .unwrap();
    assert_eq!(
        store
            .folder_mapping_for("nas", "Photos/2019/Trips/Raw/x")
            .unwrap()
            .unwrap()
            .plan
            .target
            .jd_id,
        "41.13"
    );
    assert!(store.folder_mapping_for("nas", "Work").unwrap().is_none());
    assert!(store
        .folder_mapping_for("other", "Photos")
        .unwrap()
        .is_none());
}

#[test]
fn a_second_approved_mapping_for_the_same_folder_is_refused() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let first = store
        .preview_folder_mapping(&fixture.registry, &request("first", "Work", Some("41.13")))
        .unwrap();
    let second = store
        .preview_folder_mapping(&fixture.registry, &request("second", "Work", Some("42.01")))
        .unwrap();
    store
        .approve_folder_mapping(&first.id, &first.digest)
        .unwrap();
    assert!(store
        .approve_folder_mapping(&second.id, &second.digest)
        .is_err());
}

#[test]
fn rejected_mappings_cannot_be_approved_and_every_change_is_an_event() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let mapping = store
        .preview_folder_mapping(&fixture.registry, &request("reject", "Work", Some("41.13")))
        .unwrap();
    let rejected = store.reject_folder_mapping(&mapping.id).unwrap();
    assert_eq!(rejected.state, FolderState::Rejected);
    assert!(store
        .approve_folder_mapping(&mapping.id, &mapping.digest)
        .is_err());
    assert_eq!(store.folder_mappings(20).unwrap().len(), 1);
    let events: Vec<_> = store
        .folder_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.mapping_id.as_deref() == Some(mapping.id.as_str()))
        .map(|event| event.event)
        .collect();
    assert_eq!(events, ["preview", "rejected"]);
}

#[test]
fn read_paths_on_a_fresh_store_create_no_folder_tables() {
    let fixture = Fixture::new();
    let store = fixture.store();
    assert!(store.folder_tree("nas").unwrap().is_empty());
    assert!(store.folder_mappings(20).unwrap().is_empty());
    assert!(store.folder_mapping("missing").is_err());
    assert!(store.folder_mapping_for("nas", "Photos").unwrap().is_none());
    assert!(store.folder_events().unwrap().is_empty());
    assert!(!store.folder_tables_exist().unwrap());
}

#[test]
fn lsjson_parser_keeps_delimiters_and_unicode_inside_names() {
    let json = r#"[{"Name":"a:b","Path":"Docs/a:b \"q\" ／ é","PathX":"ignored","IsDir":true}]"#;
    assert_eq!(
        parse_lsjson(json.as_bytes()).unwrap(),
        ["Docs/a:b \"q\" ／ é"]
    );
    // Duplicate and differently-slashed paths collapse to one canonical path.
    assert_eq!(
        parse_lsjson(br#"[{"Path":"Docs/"},{"Path":"Docs"}]"#).unwrap(),
        ["Docs"]
    );
}

#[tokio::test]
async fn failed_rclone_reports_its_stderr() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let failing = fixture.fake_rclone(
        "import sys\nsys.stderr.write('didn\\'t find section in config file')\nsys.exit(1)\n",
    );
    let error = store.scan_folders("nas", &failing).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("didn't find section"),
        "{error:#}"
    );
}

#[tokio::test]
async fn remote_names_that_look_like_flags_never_reach_rclone() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let rclone = fixture.fake_rclone("import sys\nsys.exit(9)\n");
    for remote in ["-v", "--config=/x", "a:b", "a/b", ""] {
        let error = store.scan_folders(remote, &rclone).await.unwrap_err();
        assert!(
            error.to_string().contains("remote must be"),
            "{remote}: {error}"
        );
    }
}
