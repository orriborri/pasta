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
assert sys.argv[1:] == ['lsjson','-R','nas:'], sys.argv
print(json.dumps([
  {"Path":"Photos","IsDir":True,"Size":-1},
  {"Path":"Photos/2019","IsDir":True,"Size":-1},
  {"Path":"Photos/2019/Trips","IsDir":True,"Size":-1},
  {"Path":"Photos/2019/a.pdf","IsDir":False,"Size":12,"ModTime":"2019-05-01T10:00:00Z"},
  {"Path":"Work","IsDir":True,"Size":-1},
  {"Path":"Work/notes.gdoc","IsDir":False,"Size":-1,"ModTime":"2024-01-02T03:04:05Z"}]))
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
        mixed: false,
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
        parse_lsjson(b"[\r\n {\"Path\":\"Photos/2019\",\"IsDir\":true}\r\n]")
            .unwrap()
            .folders,
        ["Photos/2019"]
    );
    assert!(parse_lsjson(b"").is_err());
    assert!(parse_lsjson(b"[{\"PathOther\":\"Photos\",\"IsDir\":true}]").is_err());
    assert!(parse_lsjson(b"[{\"Path\":\"../escape\",\"IsDir\":true}]").is_err());
    assert!(parse_lsjson(b"[{\"Path\":\"Photos\"}]").is_err());
    assert!(parse_lsjson(b"[]").unwrap().folders.is_empty());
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
    assert_eq!(mapping.plan.target.as_ref().unwrap().jd_id, "00.01");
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
            .as_ref()
            .unwrap()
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
            .as_ref()
            .unwrap()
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
            .as_ref()
            .unwrap()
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
            .as_ref()
            .unwrap()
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
    assert!(!store.table_exists("folder_mappings").unwrap());
}

#[test]
fn lsjson_parser_keeps_delimiters_and_unicode_inside_names() {
    let json = r#"[{"Name":"a:b","Path":"Docs/a:b \"q\" ／ é","PathX":"ignored","IsDir":true}]"#;
    assert_eq!(
        parse_lsjson(json.as_bytes()).unwrap().folders,
        ["Docs/a:b \"q\" ／ é"]
    );
    // Duplicate and differently-slashed paths collapse to one canonical path.
    assert_eq!(
        parse_lsjson(br#"[{"Path":"Docs/","IsDir":true},{"Path":"Docs","IsDir":true}]"#)
            .unwrap()
            .folders,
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

/// A NAS root with the given JD folders created under the vault layout
/// (`NN-NN Area/NN Category/NN.NN Label`).
fn nas_with(fixture: &Fixture, folders: &[&str]) -> PathBuf {
    let root = fixture.root.path().join("nas");
    for folder in folders {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    root
}

const JD_PHOTOS: &str = "40-49 Media/42 Photos/42.01 Photos";
const JD_TRIPS: &str = "40-49 Media/41 Travel/41.16 Trips";

fn approved(
    store: &mut Store,
    fixture: &Fixture,
    key: &str,
    path: &str,
    jd: &str,
) -> FolderMapping {
    let preview = store
        .preview_folder_mapping(&fixture.registry, &request(key, path, Some(jd)))
        .unwrap();
    store
        .approve_folder_mapping(&preview.id, &preview.digest)
        .unwrap()
}

fn rclone_program() -> Rclone {
    Rclone::new(PathBuf::from("rclone"))
}

#[tokio::test]
async fn plan_prints_a_copy_and_a_check_for_each_approved_mapping() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS]);
    let mapping = approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let target = nas.join(JD_PHOTOS).join("Photos");
    let script = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap();
    let copy = format!(
        "rclone copy nas:Photos '{}' --drive-export-formats docx,xlsx,pptx --ignore-existing",
        target.display()
    );
    let check = format!(
        "rclone check nas:Photos '{}' --one-way --drive-export-formats docx,xlsx,pptx --log-file \"$LOG_DIR/{}.check.log\"",
        target.display(),
        mapping.id
    );
    assert!(script.lines().any(|line| line == copy), "{script}");
    assert!(script.lines().any(|line| line == check), "{script}");
    assert_eq!(script.matches("rclone copy").count(), 1);
    assert_eq!(script.matches("rclone check").count(), 1);
}

#[tokio::test]
async fn plan_adds_download_to_checks_of_drive_remotes() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS]);
    approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let script = store
        .folder_migration_plan(&nas, &["nas".to_string()], &rclone_program())
        .unwrap();
    assert!(
        script
            .lines()
            .any(|line| line.starts_with("rclone check nas:Photos")
                && line.contains(" --one-way --download ")),
        "{script}"
    );
}

#[tokio::test]
async fn plan_never_emits_move_sync_delete_or_purge() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS, JD_TRIPS]);
    approved(&mut store, &fixture, "photos", "Photos", "42.01");
    approved(&mut store, &fixture, "trips", "Photos/2019/Trips", "41.16");
    let script = store
        .folder_migration_plan(&nas, &["nas".to_string()], &rclone_program())
        .unwrap();
    for word in script.split_whitespace() {
        let word = word.trim_matches('\'');
        assert!(
            !matches!(
                word,
                "move" | "moveto" | "sync" | "delete" | "deletefile" | "purge"
            ) && !word.starts_with("--delete")
                && word != "--purge",
            "forbidden word {word:?} in plan:\n{script}"
        );
    }
    assert!(script
        .lines()
        .filter(|l| l.starts_with("rclone"))
        .all(|l| { l.starts_with("rclone copy ") || l.starts_with("rclone check ") }));
}

#[tokio::test]
async fn plan_refuses_a_mapping_whose_jd_folder_is_missing() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[]);
    approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let error = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap_err();
    let text = format!("{error:#}");
    assert!(text.contains("42.01") && text.contains("create"), "{text}");
}

#[tokio::test]
async fn plan_refuses_a_target_that_is_a_file_not_a_folder() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS]);
    std::fs::write(nas.join(JD_PHOTOS).join("Photos"), b"not a folder").unwrap();
    approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let error = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap_err();
    assert!(format!("{error:#}").contains("not a folder"), "{error:#}");
}

#[tokio::test]
async fn plan_refuses_two_mappings_that_would_copy_into_the_same_folder() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    // Two different cloud folders that share a name, both mapped to one JD ID.
    let rclone = fixture.fake_rclone(
        r#"import json
print(json.dumps([{"Path":"A","IsDir":True},{"Path":"A/Trips","IsDir":True},
  {"Path":"B","IsDir":True},{"Path":"B/Trips","IsDir":True}]))
"#,
    );
    store.scan_folders("nas", &rclone).await.unwrap();
    let nas = nas_with(&fixture, &[JD_TRIPS]);
    approved(&mut store, &fixture, "a-trips", "A/Trips", "41.16");
    approved(&mut store, &fixture, "b-trips", "B/Trips", "41.16");
    let error = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap_err();
    assert!(format!("{error:#}").contains("same folder"), "{error:#}");
}

#[tokio::test]
async fn plan_excludes_a_nested_approved_mapping_from_its_parent_copy() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS, JD_TRIPS]);
    let parent = approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let child = approved(&mut store, &fixture, "trips", "Photos/2019/Trips", "41.16");
    let script = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap();
    let parent_copy = format!(
        "rclone copy nas:Photos '{}' --exclude '/2019/Trips/**' --drive-export-formats docx,xlsx,pptx --ignore-existing",
        nas.join(JD_PHOTOS).join("Photos").display()
    );
    let child_copy = format!(
        "rclone copy nas:Photos/2019/Trips '{}' --drive-export-formats docx,xlsx,pptx --ignore-existing",
        nas.join(JD_TRIPS).join("Trips").display()
    );
    assert!(script.lines().any(|l| l == parent_copy), "{script}");
    assert!(script.lines().any(|l| l == child_copy), "{script}");
    assert!(script.contains(&parent.id) && script.contains(&child.id));
}

#[tokio::test]
async fn plan_refuses_paths_that_are_not_exactly_in_the_latest_scan() {
    let variants = ["photos", "Cafe\u{301}", "caf\u{e9}"];
    for variant in variants {
        let fixture = Fixture::new();
        let mut store = fixture.store();
        let rclone = fixture.fake_rclone(
            r#"import json
print(json.dumps([{"Path":"Café","IsDir":True},{"Path":"Work","IsDir":True}]))
"#,
        );
        store.scan_folders("nas", &rclone).await.unwrap();
        let nas = nas_with(&fixture, &["40-49 Media/42 Photos/42.01 Photos"]);
        let preview = store
            .preview_folder_mapping(&fixture.registry, &request("m", variant, Some("42.01")))
            .unwrap();
        store
            .approve_folder_mapping(&preview.id, &preview.digest)
            .unwrap();
        let error = store
            .folder_migration_plan(&nas, &[], &rclone_program())
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("not in the latest scan"),
            "{variant:?}: {error:#}"
        );
    }
    // The exact spelling from the scan is accepted.
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let rclone = fixture.fake_rclone(
        r#"import json
print(json.dumps([{"Path":"Café","IsDir":True}]))
"#,
    );
    store.scan_folders("nas", &rclone).await.unwrap();
    let nas = nas_with(&fixture, &["40-49 Media/42 Photos/42.01 Photos"]);
    approved(&mut store, &fixture, "exact", "Caf\u{e9}", "42.01");
    assert!(store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .is_ok());
}

#[test]
fn plan_refuses_a_mapping_when_no_scan_exists() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let nas = nas_with(&fixture, &[JD_PHOTOS]);
    approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let error = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("not in the latest scan"),
        "{error:#}"
    );
}

#[tokio::test]
async fn verify_records_verified_and_failed_events_from_rclone_check_logs() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let mapping = approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let write = |name: &str, text: &str| {
        let path = fixture.root.path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let pass = write(
        "pass.log",
        "2026/12/06 10:00:00 NOTICE: Photos: 3 matching files\n2026/12/06 10:00:00 NOTICE: Photos: 0 differences found\n",
    );
    let outcome = store.verify_folder_mapping(&mapping.id, &pass).unwrap();
    assert_eq!(outcome.event, "verified");
    let missing = write(
        "missing.log",
        "2026/12/06 10:01:00 ERROR : Photos/a.pdf: File not in NAS\n2026/12/06 10:01:00 NOTICE: Photos: 1 differences found\n",
    );
    let outcome = store.verify_folder_mapping(&mapping.id, &missing).unwrap();
    assert_eq!(outcome.event, "failed");
    assert!(
        outcome.reason.contains("File not in NAS"),
        "{}",
        outcome.reason
    );
    let differ = write(
        "differ.log",
        "2026/12/06 10:02:00 NOTICE: Photos: 2 differences found\r\n",
    );
    let outcome = store.verify_folder_mapping(&mapping.id, &differ).unwrap();
    assert_eq!(outcome.event, "failed");
    let empty = write("empty.log", "");
    let outcome = store.verify_folder_mapping(&mapping.id, &empty).unwrap();
    assert_eq!(outcome.event, "failed");
    assert!(
        outcome.reason.contains("no check summary"),
        "{}",
        outcome.reason
    );
    let events: Vec<_> = store
        .folder_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.mapping_id.as_deref() == Some(mapping.id.as_str()))
        .map(|event| event.event)
        .collect();
    assert_eq!(
        events,
        ["preview", "approved", "verified", "failed", "failed", "failed"]
    );
}

#[test]
fn verify_refuses_unapproved_mappings_and_unreadable_logs_record_nothing() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let preview = store
        .preview_folder_mapping(
            &fixture.registry,
            &request("preview", "Photos", Some("42.01")),
        )
        .unwrap();
    let log = fixture.root.path().join("pass.log");
    std::fs::write(&log, "NOTICE: Photos: 0 differences found\n").unwrap();
    assert!(store.verify_folder_mapping(&preview.id, &log).is_err());
    let approved = store
        .approve_folder_mapping(&preview.id, &preview.digest)
        .unwrap();
    assert!(store
        .verify_folder_mapping(&approved.id, &fixture.root.path().join("absent.log"))
        .is_err());
    let events: Vec<_> = store
        .folder_events()
        .unwrap()
        .into_iter()
        .map(|event| event.event)
        .collect();
    assert_eq!(events, ["preview", "approved"]);
}

#[tokio::test]
async fn plan_script_passes_hostile_folder_names_to_rclone_as_literal_words() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let nasty = "it's $(touch pwned) `touch pwned` -x [a]*?{b} \\ \"q\"";
    let lsjson = fixture.fake_rclone(&format!(
        "import json\nprint(json.dumps([{{\"Path\":\"Photos\",\"IsDir\":True}},{{\"Path\":{path:?},\"IsDir\":True}},{{\"Path\":\"Photos/x/z\",\"IsDir\":True}}]))\n",
        path = format!("Photos/{nasty}")
    ));
    store.scan_folders("nas", &lsjson).await.unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS, JD_TRIPS]);
    approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let child = approved(
        &mut store,
        &fixture,
        "nasty",
        &format!("Photos/{nasty}"),
        "41.16",
    );
    // A recording rclone: each call appends its arguments as one JSON line.
    let calls = fixture.root.path().join("calls.jsonl");
    let recorder = fixture.fake_rclone(&format!(
        "import json,sys\nwith open({:?},'a') as f: f.write(json.dumps(sys.argv[1:])+'\\n')\n",
        calls.display().to_string()
    ));
    let script = store.folder_migration_plan(&nas, &[], &recorder).unwrap();
    let work = fixture.root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .current_dir(&work)
        .status()
        .unwrap();
    assert!(status.success(), "{script}");
    assert!(!work.join("pwned").exists(), "{script}");
    let calls: Vec<Vec<String>> = std::fs::read_to_string(&calls)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let parent_copy = calls
        .iter()
        .find(|call| call[0] == "copy" && call[1] == "nas:Photos")
        .unwrap();
    // Anchored to the copy's root and glob-escaped, so only the nested folder is skipped.
    let pattern = "/it's $(touch pwned) `touch pwned` -x \\[a\\]\\*\\?\\{b\\} \\\\ \"q\"/**";
    assert!(
        parent_copy
            .windows(2)
            .any(|pair| pair[0] == "--exclude" && pair[1] == pattern),
        "{parent_copy:?}"
    );
    let child_copy = calls
        .iter()
        .find(|call| call[0] == "copy" && call[1] != "nas:Photos")
        .unwrap();
    assert_eq!(child_copy[1], format!("nas:{}", child.plan.request.path));
    assert_eq!(
        child_copy[2],
        nas.join(JD_TRIPS).join(nasty).to_str().unwrap()
    );
    assert_eq!(calls.len(), 4);
}

#[tokio::test]
async fn plan_starts_each_check_from_an_empty_log() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS]);
    let mapping = approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let script = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap();
    let truncate = format!(": > \"$LOG_DIR/{}.check.log\"", mapping.id);
    let lines: Vec<&str> = script.lines().collect();
    let at = lines.iter().position(|line| *line == truncate).unwrap();
    assert!(lines[at + 1].starts_with("rclone check "), "{script}");
}

#[tokio::test]
async fn verify_fails_a_check_that_could_not_compare_hashes() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let mapping = approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let log = fixture.root.path().join("nohash.log");
    std::fs::write(
        &log,
        "2026/12/06 10:00:00 NOTICE: Local file system at /nas: 0 differences found\n\
         2026/12/06 10:00:00 NOTICE: Local file system at /nas: 2 hashes could not be checked\n\
         2026/12/06 10:00:00 NOTICE: Local file system at /nas: 5 matching files\n",
    )
    .unwrap();
    let outcome = store.verify_folder_mapping(&mapping.id, &log).unwrap();
    assert_eq!(outcome.event, "failed");
    assert!(outcome.reason.contains("--download"), "{}", outcome.reason);
}

const JD_INTAKE: &str = "00-09 Management/00 Intake/00.01 Intake";

fn mixed_request(key: &str, path: &str) -> FolderRequest {
    FolderRequest {
        mixed: true,
        ..request(key, path, None)
    }
}

fn file_request(key: &str, path: &str, jd_id: Option<&str>) -> FileRequest {
    FileRequest {
        request_key: key.into(),
        remote: "nas".into(),
        path: path.into(),
        jd_id: jd_id.map(Into::into),
        intake: false,
        rationale: "Owner-reviewed receipt".into(),
    }
}

fn approved_file(
    store: &mut Store,
    fixture: &Fixture,
    key: &str,
    path: &str,
    jd: &str,
) -> FileProposal {
    let preview = store
        .preview_file_proposal(&fixture.registry, &file_request(key, path, Some(jd)))
        .unwrap();
    store
        .approve_file_proposal(&preview.id, &preview.digest)
        .unwrap()
}

fn scanned_paths(store: &Store) -> Vec<String> {
    store
        .scanned_files("nas")
        .unwrap()
        .into_iter()
        .map(|file| file.path)
        .collect()
}

#[tokio::test]
async fn scan_records_every_file_even_under_an_approved_folder_mapping() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    // A file proposal can override its folder's mapping, so the scan keeps every file.
    approved(&mut store, &fixture, "photos", "Photos", "42.01");
    let scan = store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    assert_eq!(scan.folder_count, 4);
    assert_eq!(scan.file_count, 2);
    assert_eq!(
        scanned_paths(&store),
        ["Photos/2019/a.pdf", "Work/notes.gdoc"]
    );
}

#[tokio::test]
async fn scan_keeps_name_size_and_modified_time_of_each_recorded_file() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let files = store.scanned_files("nas").unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, "Photos/2019/a.pdf");
    assert_eq!(files[0].size, Some(12));
    assert_eq!(
        files[0].modified_at.as_deref(),
        Some("2019-05-01T10:00:00Z")
    );
    // Google-native files report no size; the record keeps that as unknown.
    assert_eq!(files[1].size, None);
    assert!(store.scanned_files("other").unwrap().is_empty());
}

/// Stored `folder_files` rows for every scan, oldest first; a scan with no rows counts as 0.
fn file_rows_per_scan(store: &Store) -> Vec<(i64, usize)> {
    let mut query = store
        .0
        .prepare("SELECT id, (SELECT COUNT(*) FROM folder_files WHERE scan_id = folder_scans.id) FROM folder_scans ORDER BY id")
        .unwrap();
    query
        .query_map([], |row| Ok((row.get(0)?, row.get::<_, usize>(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

#[tokio::test]
async fn rescan_drops_the_file_rows_of_the_older_scan() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let first = store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let second = store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    assert_eq!(file_rows_per_scan(&store), [(first.id, 0), (second.id, 2)]);
    // The latest scan still answers every read as before.
    assert_eq!(
        scanned_paths(&store),
        ["Photos/2019/a.pdf", "Work/notes.gdoc"]
    );
}

#[tokio::test]
async fn approved_file_survives_rescan_pruning_and_still_plans() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let nas = nas_with(&fixture, &[JD_PHOTOS]);
    let first = store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    approved_file(&mut store, &fixture, "scan", "Photos/2019/a.pdf", "42.01");
    let script = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap();
    assert!(script.contains("copyto nas:Photos/2019/a.pdf"), "{script}");
    let second = store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    // Pruning drops the first scan's rows even though they list the approved file:
    // plan reads only the latest scan.
    let script = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap();
    assert!(script.contains("copyto nas:Photos/2019/a.pdf"), "{script}");
    assert_eq!(file_rows_per_scan(&store), [(first.id, 0), (second.id, 2)]);
}

#[tokio::test]
async fn pruning_touches_only_the_scanned_remote() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let other = fixture.fake_rclone(
        r#"import json
print(json.dumps([{"Path":"Docs/x.txt","IsDir":False,"Size":3}]))
"#,
    );
    let elsewhere = store.scan_folders("other", &other).await.unwrap();
    let first = store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let second = store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    assert_eq!(
        file_rows_per_scan(&store),
        [(elsewhere.id, 1), (first.id, 0), (second.id, 2)]
    );
}

#[test]
fn mixed_mappings_take_no_jd_id_and_plan_no_target() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let preview = store
        .preview_folder_mapping(&fixture.registry, &mixed_request("mixed", "Photos"))
        .unwrap();
    assert!(preview.plan.target.is_none());
    assert!(store
        .preview_folder_mapping(&fixture.registry, &{
            let mut both = mixed_request("mixed-id", "Photos");
            both.jd_id = Some("41.13".into());
            both
        })
        .is_err());
    assert!(store
        .preview_folder_mapping(&fixture.registry, &{
            let mut intake = mixed_request("mixed-intake", "Photos");
            intake.intake = true;
            intake
        })
        .is_err());
    assert!(store
        .preview_folder_mapping(&fixture.registry, &request("plain", "Photos", None))
        .is_err());
}

#[tokio::test]
async fn mixed_folders_get_no_folder_copy_while_their_approved_files_do() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS]);
    let preview = store
        .preview_folder_mapping(&fixture.registry, &mixed_request("mixed", "Photos"))
        .unwrap();
    store
        .approve_folder_mapping(&preview.id, &preview.digest)
        .unwrap();
    let file = approved_file(&mut store, &fixture, "pdf", "Photos/2019/a.pdf", "42.01");
    let script = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap();
    assert!(
        !script
            .lines()
            .any(|l| l.starts_with("rclone copy nas:Photos ")),
        "{script}"
    );
    assert!(
        !script
            .lines()
            .any(|l| l.starts_with("rclone check nas:Photos ")),
        "{script}"
    );
    let target = nas.join(JD_PHOTOS).join("a.pdf");
    let copy = format!(
        "rclone copyto nas:Photos/2019/a.pdf '{}' --drive-export-formats docx,xlsx,pptx --ignore-existing",
        target.display()
    );
    let check = format!(
        "rclone check nas:Photos/2019 '{}' --include /a.pdf --one-way --drive-export-formats docx,xlsx,pptx --log-file \"$LOG_DIR/{}.check.log\"",
        nas.join(JD_PHOTOS).display(),
        file.id
    );
    assert!(script.lines().any(|l| l == copy), "{script}");
    assert!(script.lines().any(|l| l == check), "{script}");
}

#[tokio::test]
async fn file_proposals_are_planned_only_once_approved() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS]);
    let preview = store
        .preview_file_proposal(
            &fixture.registry,
            &file_request("pending", "Photos/2019/a.pdf", Some("42.01")),
        )
        .unwrap();
    let before = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap();
    assert!(!before.contains("copyto"), "{before}");
    store
        .approve_file_proposal(&preview.id, &preview.digest)
        .unwrap();
    let after = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap();
    assert_eq!(after.matches("rclone copyto ").count(), 1, "{after}");
}

#[tokio::test]
async fn low_confidence_files_copy_into_the_intake_folder() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_INTAKE]);
    let mut unsure = file_request("unsure", "Work/notes.gdoc", None);
    unsure.intake = true;
    let preview = store
        .preview_file_proposal(&fixture.registry, &unsure)
        .unwrap();
    assert_eq!(preview.plan.target.jd_id, "00.01");
    store
        .approve_file_proposal(&preview.id, &preview.digest)
        .unwrap();
    let script = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap();
    let copy = format!(
        "rclone copyto nas:Work/notes.gdoc '{}' --drive-export-formats docx,xlsx,pptx --ignore-existing",
        nas.join(JD_INTAKE).join("notes.gdoc").display()
    );
    assert!(script.lines().any(|l| l == copy), "{script}");
}

#[tokio::test]
async fn a_file_proposal_wins_over_its_folder_mapping() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS, JD_INTAKE]);
    let parent = approved(&mut store, &fixture, "photos", "Photos", "42.01");
    // A rescan after the folder is approved still records the file.
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let mut unsure = file_request("unsure", "Photos/2019/a.pdf", None);
    unsure.intake = true;
    let preview = store
        .preview_file_proposal(&fixture.registry, &unsure)
        .unwrap();
    store
        .approve_file_proposal(&preview.id, &preview.digest)
        .unwrap();
    let script = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap();
    let parent_copy = format!(
        "rclone copy nas:Photos '{}' --exclude /2019/a.pdf --drive-export-formats docx,xlsx,pptx --ignore-existing",
        nas.join(JD_PHOTOS).join("Photos").display()
    );
    assert!(script.lines().any(|l| l == parent_copy), "{script}");
    assert!(script.contains(&parent.id), "{script}");
    assert!(
        script.contains(&format!(
            "rclone copyto nas:Photos/2019/a.pdf '{}'",
            nas.join(JD_INTAKE).join("a.pdf").display()
        )),
        "{script}"
    );
}

#[test]
fn file_proposals_validate_routes_and_rationale_like_folder_mappings() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    assert!(store
        .preview_file_proposal(
            &fixture.registry,
            &file_request("ok", "a.pdf", Some("41.13"))
        )
        .is_ok());
    let mut intake = file_request("intake", "a.pdf", None);
    intake.intake = true;
    assert!(store
        .preview_file_proposal(&fixture.registry, &intake)
        .is_ok());
    for (key, id) in [
        ("proposed", "41.14"),
        ("retired", "41.15"),
        ("unknown", "99.99"),
        ("nearest", "41.12"),
    ] {
        assert!(
            store
                .preview_file_proposal(&fixture.registry, &file_request(key, "a.pdf", Some(id)))
                .is_err(),
            "{id} must be refused"
        );
    }
    let mut both = file_request("both", "a.pdf", Some("41.13"));
    both.intake = true;
    assert!(store
        .preview_file_proposal(&fixture.registry, &both)
        .is_err());
    assert!(store
        .preview_file_proposal(&fixture.registry, &file_request("none", "a.pdf", None))
        .is_err());
    let mut unexplained = file_request("unexplained", "a.pdf", Some("41.13"));
    unexplained.rationale = "  ".into();
    assert!(store
        .preview_file_proposal(&fixture.registry, &unexplained)
        .is_err());
    assert!(store
        .preview_file_proposal(
            &fixture.registry,
            &file_request("dots", "Work/../a.pdf", Some("41.13"))
        )
        .is_err());
    let reused = file_request("ok", "other.pdf", Some("41.13"));
    assert!(store
        .preview_file_proposal(&fixture.registry, &reused)
        .is_err());
    let stored = store
        .preview_file_proposal(
            &fixture.registry,
            &file_request("same", "a.pdf", Some("41.13")),
        )
        .unwrap();
    let again = store
        .preview_file_proposal(
            &fixture.registry,
            &file_request("same", "a.pdf", Some("41.13")),
        )
        .unwrap();
    assert_eq!(stored.id, again.id);
}

#[tokio::test]
async fn file_proposals_approve_on_the_reviewed_digest_and_one_approval_per_file() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let first = store
        .preview_file_proposal(
            &fixture.registry,
            &file_request("one", "Photos/2019/a.pdf", Some("42.01")),
        )
        .unwrap();
    assert!(store.approve_file_proposal(&first.id, "wrong").is_err());
    assert_eq!(
        store.file_proposal(&first.id).unwrap().state,
        FolderState::Preview
    );
    let approved = store
        .approve_file_proposal(&first.id, &first.digest)
        .unwrap();
    assert_eq!(approved.state, FolderState::Approved);
    let second = store
        .preview_file_proposal(
            &fixture.registry,
            &file_request("two", "Photos/2019/a.pdf", Some("41.13")),
        )
        .unwrap();
    assert!(store
        .approve_file_proposal(&second.id, &second.digest)
        .is_err());
    let third = store
        .preview_file_proposal(
            &fixture.registry,
            &file_request("three", "Work/notes.gdoc", Some("41.13")),
        )
        .unwrap();
    let rejected = store.reject_file_proposal(&third.id).unwrap();
    assert_eq!(rejected.state, FolderState::Rejected);
    assert!(store
        .approve_file_proposal(&third.id, &third.digest)
        .is_err());
    assert_eq!(store.file_proposals(20).unwrap().len(), 3);
    let events: Vec<_> = store
        .file_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.file_id == first.id)
        .map(|event| event.event)
        .collect();
    assert_eq!(events, ["preview", "approved"]);
}

#[tokio::test]
async fn plan_refuses_a_file_that_is_not_in_the_latest_scan() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    store
        .scan_folders("nas", &fixture.tree_rclone())
        .await
        .unwrap();
    let nas = nas_with(&fixture, &[JD_PHOTOS]);
    approved_file(
        &mut store,
        &fixture,
        "missing",
        "Photos/2019/missing.pdf",
        "42.01",
    );
    let error = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("not in the latest scan"),
        "{error:#}"
    );
}

#[tokio::test]
async fn plan_refuses_two_file_proposals_that_would_copy_onto_one_file() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let rclone = fixture.fake_rclone(
        r#"import json
print(json.dumps([{"Path":"Docs","IsDir":True},{"Path":"Docs/a.pdf","IsDir":False,"Size":1},
  {"Path":"Other","IsDir":True},{"Path":"Other/a.pdf","IsDir":False,"Size":2}]))
"#,
    );
    store.scan_folders("nas", &rclone).await.unwrap();
    let nas = nas_with(&fixture, &[JD_TRIPS]);
    approved_file(&mut store, &fixture, "docs", "Docs/a.pdf", "41.16");
    approved_file(&mut store, &fixture, "other", "Other/a.pdf", "41.16");
    let error = store
        .folder_migration_plan(&nas, &[], &rclone_program())
        .unwrap_err();
    assert!(format!("{error:#}").contains("same file"), "{error:#}");
}

#[tokio::test]
async fn plan_script_passes_hostile_file_names_to_rclone_as_literal_words() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let nasty = "it's $(touch pwned) `touch pwned` -x [a]*?{b} \\ \"q\".pdf";
    let lsjson = fixture.fake_rclone(&format!(
        "import json\nprint(json.dumps([{{\"Path\":\"Docs\",\"IsDir\":True}},{{\"Path\":{path:?},\"IsDir\":False,\"Size\":1}}]))\n",
        path = format!("Docs/{nasty}")
    ));
    store.scan_folders("nas", &lsjson).await.unwrap();
    let nas = nas_with(&fixture, &[JD_TRIPS, JD_PHOTOS]);
    // The folder copy must exclude the file, which its own proposal copies.
    approved(&mut store, &fixture, "docs", "Docs", "42.01");
    approved_file(
        &mut store,
        &fixture,
        "nasty",
        &format!("Docs/{nasty}"),
        "41.16",
    );
    let calls = fixture.root.path().join("file-calls.jsonl");
    let recorder = fixture.fake_rclone(&format!(
        "import json,sys\nwith open({:?},'a') as f: f.write(json.dumps(sys.argv[1:])+'\\n')\n",
        calls.display().to_string()
    ));
    let script = store.folder_migration_plan(&nas, &[], &recorder).unwrap();
    let work = fixture.root.path().join("file-work");
    std::fs::create_dir(&work).unwrap();
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .current_dir(&work)
        .status()
        .unwrap();
    assert!(status.success(), "{script}");
    assert!(!work.join("pwned").exists(), "{script}");
    let calls: Vec<Vec<String>> = std::fs::read_to_string(&calls)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(calls.len(), 4, "{script}");
    // Glob characters and backslashes escaped; the leading slash anchors the name.
    let literal = "/it's $(touch pwned) `touch pwned` -x \\[a\\]\\*\\?\\{b\\} \\\\ \"q\".pdf";
    let folder_copy = calls.iter().find(|call| call[0] == "copy").unwrap();
    assert_eq!(folder_copy[1], "nas:Docs");
    let exclude = folder_copy
        .iter()
        .position(|arg| arg == "--exclude")
        .unwrap();
    assert_eq!(folder_copy[exclude + 1], literal);
    let copy = calls.iter().find(|call| call[0] == "copyto").unwrap();
    assert_eq!(copy[1], format!("nas:Docs/{nasty}"));
    assert_eq!(copy[2], nas.join(JD_TRIPS).join(nasty).to_str().unwrap());
    let check = calls
        .iter()
        .find(|call| call[0] == "check" && call.contains(&"--include".to_owned()))
        .unwrap();
    assert_eq!(check[1], "nas:Docs");
    assert_eq!(check[2], nas.join(JD_TRIPS).to_str().unwrap());
    let include = check.iter().position(|arg| arg == "--include").unwrap();
    assert_eq!(check[include + 1], literal);
    let folder_check = calls
        .iter()
        .find(|call| call[0] == "check" && call.contains(&"--exclude".to_owned()))
        .unwrap();
    let exclude = folder_check
        .iter()
        .position(|arg| arg == "--exclude")
        .unwrap();
    assert_eq!(folder_check[exclude + 1], literal);
}

#[test]
fn file_read_paths_on_a_fresh_store_create_no_tables() {
    let fixture = Fixture::new();
    let store = fixture.store();
    assert!(store.file_proposals(20).unwrap().is_empty());
    assert!(store.file_events().unwrap().is_empty());
    assert!(store.scanned_files("nas").unwrap().is_empty());
    assert!(store.file_proposal("missing").is_err());
    assert!(!store.table_exists("file_proposals").unwrap());
}
