use chrono::{TimeZone, Utc};
use pasta_assistant::Store;
use std::path::Path;

#[test]
fn captures_are_versioned_and_task_retries_are_safe() {
    let mut s = Store::open(Path::new(":memory:")).unwrap();
    let a = s.capture("gmail", "account/message", "original").unwrap();
    assert_eq!(
        a,
        s.capture("gmail", "account/message", "original").unwrap()
    );
    let b = s.capture("gmail", "account/message", "edited").unwrap();
    assert_ne!(a, b);
    assert_eq!(s.evidence(&a).unwrap()["content"], "original");
    let task = s.add_task("request-1", "Reply", &a, None, None, 1).unwrap();
    assert_eq!(
        task.id,
        s.add_task("request-1", "Reply", &a, None, None, 1)
            .unwrap()
            .id
    );
    assert!(s
        .add_task("request-1", "Different", &a, None, None, 1)
        .is_err());
    assert!(s
        .add_task("request-2", "Missing source", "unknown", None, None, 1)
        .is_err());
    s.done(task.id).unwrap();
    s.done(task.id).unwrap();
    assert!(s.next(Utc::now(), 5).unwrap().is_empty());
    assert!(s.done(999).is_err());
}
#[test]
fn next_prioritizes_overdue_and_capture_does_not_create_tasks() {
    let mut s = Store::open(Path::new(":memory:")).unwrap();
    let e = s
        .capture("telegram", "chat/1", "an idea, not a commitment")
        .unwrap();
    let now = Utc.with_ymd_and_hms(2026, 10, 26, 12, 0, 0).unwrap();
    assert!(s.next(now, 5).unwrap().is_empty());
    s.add_task("later", "Important", &e, None, None, 3).unwrap();
    s.add_task(
        "due",
        "Reply now",
        &e,
        None,
        Some("2026-10-26T10:00:00+02:00"),
        0,
    )
    .unwrap();
    assert_eq!(s.next(now, 5).unwrap()[0].title, "Reply now");
    assert!(s
        .add_task("bad", "Ambiguous", &e, None, Some("tomorrow"), 1)
        .is_err());
}
#[test]
fn restart_retains_sources_and_commitments() {
    let path = std::env::temp_dir().join(format!(
        "pasta-assistant-test-{}.sqlite",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let id;
    {
        let mut s = Store::open(&path).unwrap();
        id = s.capture("memo", "1", "Call back").unwrap();
        s.add_task("call", "Call back", &id, None, None, 1).unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.next(Utc::now(), 5).unwrap().len(), 1);
    assert_eq!(s.evidence(&id).unwrap()["content"], "Call back");
    drop(s);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn registry_preserves_string_ids_and_rejects_invalid_or_duplicate_ids() {
    let path =
        std::env::temp_dir().join(format!("pasta-registry-test-{}.json", std::process::id()));
    std::fs::write(&path, r#"{"entries":[{"jd_id":"00.01","label":"Inbox"}]}"#).unwrap();
    assert!(pasta_assistant::Registry::load(&path)
        .unwrap()
        .contains_any_state("00.01"));
    for text in [
        r#"{"entries":[{"jd_id":0.01,"label":"Inbox"}]}"#,
        r#"{"entries":[{"jd_id":"0.01","label":"Inbox"}]}"#,
        r#"{"entries":[{"jd_id":"00.01","label":"A"},{"jd_id":"00.01","label":"B"}]}"#,
    ] {
        std::fs::write(&path, text).unwrap();
        assert!(pasta_assistant::Registry::load(&path).is_err());
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn mcp_exposes_shared_attention_tools_over_stdio() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let path = std::env::temp_dir().join(format!("pasta-mcp-test-{}.sqlite", std::process::id()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_pasta-assistant"))
        .args(["--database", path.to_str().unwrap(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})).unwrap();
    input.flush().unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let init: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert!(init.get("result").is_some(), "{line}");
    writeln!(
        input,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
    )
    .unwrap();
    input.flush().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    let names: Vec<_> = response["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"capture"));
    assert!(names.contains(&"next_actions"));
    assert!(names.contains(&"complete_task"));
    assert!(names.contains(&"gmail_label_preview"));
    assert!(!names.contains(&"gmail_label_approve"));
    assert!(!names.contains(&"approve_gmail_label"));
    writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0","id":90,"method":"tools/call","params":{"name":"gmail_label_apply","arguments":{"id":"unapproved"}}})).unwrap();
    input.flush().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    assert!(line.contains("disabled"), "{line}");

    writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"capture","arguments":{"source":"telegram","source_id":"owner-chat/message","content":"verbatim memo"}}})).unwrap();
    input.flush().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let capture: serde_json::Value = serde_json::from_str(&line).unwrap();
    let id = capture["result"]["structuredContent"]["result"]["evidence_id"]
        .as_str()
        .unwrap();
    assert_eq!(
        Store::open(&path).unwrap().evidence(id).unwrap()["content"],
        "verbatim memo"
    );
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn task_lifecycle_survives_restore_and_rejects_stale_or_cyclic_edits() {
    use pasta_assistant::TaskEdit;
    let mut store = Store::open(Path::new(":memory:")).unwrap();
    let evidence = store
        .capture("telegram", "owner/chat/99", "Call electrician")
        .unwrap();
    let task = store
        .add_task("create", "Call electrician", &evidence, None, None, 1)
        .unwrap();
    let mut edit = TaskEdit {
        request_key: "defer".into(),
        task_id: task.id,
        expected_revision: 0,
        title: "Call electrician on Tuesday".into(),
        due_at: None,
        priority: 2,
        status: "deferred".into(),
        deferred_until: Some("2026-10-27T09:00:00+02:00".into()),
        waiting_reason: None,
        blocked_by: None,
    };
    let deferred = store.edit_task(&edit).unwrap();
    assert_eq!(store.edit_task(&edit).unwrap().revision, deferred.revision);
    let before = Utc.with_ymd_and_hms(2026, 10, 26, 12, 0, 0).unwrap();
    assert!(store.next(before, 5).unwrap().is_empty());
    let after = Utc.with_ymd_and_hms(2026, 10, 28, 12, 0, 0).unwrap();
    assert_eq!(store.next(after, 5).unwrap().len(), 1);
    edit.request_key = "stale".into();
    assert!(store.edit_task(&edit).is_err());
    edit.expected_revision = 1;
    edit.blocked_by = Some(task.id);
    assert!(store.edit_task(&edit).is_err());
    edit.blocked_by = None;
    edit.status = "waiting".into();
    edit.deferred_until = None;
    assert!(store.edit_task(&edit).is_err());
    edit.waiting_reason = Some("Electrician reply".into());
    store.edit_task(&edit).unwrap();
    assert!(store.next(after, 5).unwrap().is_empty());
    for (revision, status) in [(2, "canceled"), (3, "open")] {
        edit.request_key = status.into();
        edit.expected_revision = revision;
        edit.status = status.into();
        edit.waiting_reason = None;
        store.edit_task(&edit).unwrap();
    }
    let backup =
        std::env::temp_dir().join(format!("assistant-restore-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&backup);
    store.backup(&backup).unwrap();
    assert!(store.backup(&backup).is_err());
    let mut restored = Store::open(&backup).unwrap();
    assert_eq!(restored.task(task.id).unwrap().revision, 4);
    assert_eq!(
        restored.evidence(&evidence).unwrap()["content"],
        "Call electrician"
    );
    restored.done(task.id).unwrap();
    assert!(restored.next(after, 5).unwrap().is_empty());
    assert_eq!(store.next(after, 5).unwrap().len(), 1);
    drop(restored);
    std::fs::remove_file(backup).unwrap();
}

#[test]
fn mcp_task_edit_and_cli_read_share_one_register() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let path = std::env::temp_dir().join(format!("pasta-mcp-edit-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut child = Command::new(env!("CARGO_BIN_EXE_pasta-assistant"))
        .args(["--database", path.to_str().unwrap(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    {
        let mut call = |request: serde_json::Value| {
            writeln!(input, "{request}").unwrap();
            input.flush().unwrap();
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            serde_json::from_str::<serde_json::Value>(&line).unwrap()
        };
        call(
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"lifecycle","version":"1"}}}),
        );
    }
    // Notifications produce no response.
    writeln!(
        input,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    let mut call = |id: u64, name: &str, args: serde_json::Value| {
        writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert!(response["result"]["isError"] != true, "{response}");
        response["result"]["structuredContent"]["result"].clone()
    };
    let capture = call(
        2,
        "capture",
        serde_json::json!({"source":"telegram","source_id":"owner/chat/42","content":"Call back"}),
    );
    assert_eq!(capture["indexing"], "not_verified");
    let task = call(
        3,
        "add_task",
        serde_json::json!({"request_key":"mcp-create","title":"Call back","evidence_id":capture["evidence_id"],"priority":1}),
    );
    let edit = serde_json::json!({"request_key":"mcp-defer","task_id":task["id"],"expected_revision":0,"title":"Call tomorrow","priority":2,"status":"deferred","deferred_until":"2099-01-01T10:00:00+02:00"});
    let revised = call(4, "edit_task", edit.clone());
    assert_eq!(call(5, "edit_task", edit), revised);
    assert_eq!(
        call(6, "next_actions", serde_json::json!({}))["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let cli = Command::new(env!("CARGO_BIN_EXE_pasta-assistant"))
        .args([
            "--database",
            path.to_str().unwrap(),
            "get",
            task["id"].as_i64().unwrap().to_string().as_str(),
        ])
        .output()
        .unwrap();
    assert!(cli.status.success());
    let fetched: serde_json::Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(fetched, revised);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn mcp_proposes_jd_ids_but_offers_no_approval() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let dir = std::env::temp_dir().join(format!("pasta-jd-mcp-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let registry = dir.join("jdex-registry.json");
    std::fs::write(
        &registry,
        r#"{"entries":[{"jd_id":"41.13","label":"Training","state":"approved"}]}"#,
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pasta-assistant"))
        .args([
            "--database",
            dir.join("assistant.sqlite").to_str().unwrap(),
            "mcp",
            "--registry",
            registry.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})).unwrap();
    input.flush().unwrap();
    output.read_line(&mut line).unwrap();
    writeln!(
        input,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
    )
    .unwrap();
    input.flush().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    let names: Vec<_> = response["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"jd_propose"));
    assert!(names.contains(&"jd_proposal_show"));
    assert!(names
        .iter()
        .all(|name| !name.contains("approve") && !name.contains("reject")));
    writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"jd_propose","arguments":{"request_key":"mcp-1","jd_id":"41.14","label":"Pilot","rationale":"Pilot files fit no ID","examples":["Pilot/2026"]}}})).unwrap();
    input.flush().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let proposed: serde_json::Value = serde_json::from_str(&line).unwrap();
    let result = &proposed["result"]["structuredContent"]["result"];
    assert_eq!(result["state"], "proposed", "{line}");
    assert_eq!(result["plan"]["request"]["jd_id"], "41.14");
    assert_eq!(
        std::fs::read_to_string(&registry).unwrap(),
        r#"{"entries":[{"jd_id":"41.13","label":"Training","state":"approved"}]}"#
    );
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_proposes_then_only_the_reviewed_digest_approves_a_jd_id() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let dir = std::env::temp_dir().join(format!("pasta-jd-cli-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let registry = dir.join("jdex-registry.json");
    std::fs::write(
        &registry,
        "{\n  \"entries\": [\n    {\"jd_id\": \"41.13\", \"label\": \"Training\", \"state\": \"approved\"}\n  ]\n}\n",
    )
    .unwrap();
    let database = dir.join("assistant.sqlite");
    let run = |args: &[&str], stdin: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pasta-assistant"))
            .arg("--database")
            .arg(&database)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let propose = run(
        &[
            "registry",
            "propose",
            "--registry",
            registry.to_str().unwrap(),
        ],
        r#"{"request_key":"cli-1","jd_id":"41.14","label":"Pilot","rationale":"Pilot files fit no ID","examples":["Pilot/2026"]}"#,
    );
    assert!(
        propose.status.success(),
        "{}",
        String::from_utf8_lossy(&propose.stderr)
    );
    let proposal: serde_json::Value = serde_json::from_slice(&propose.stdout).unwrap();
    let id = proposal["id"].as_str().unwrap().to_owned();
    let digest = proposal["digest"].as_str().unwrap().to_owned();
    assert_eq!(proposal["state"], "proposed");
    let before = std::fs::read_to_string(&registry).unwrap();
    assert!(!before.contains("41.14"));

    let wrong = run(
        &[
            "registry",
            "approve",
            &id,
            "--digest",
            "wrong",
            "--registry",
            registry.to_str().unwrap(),
        ],
        "",
    );
    assert!(!wrong.status.success());
    assert_eq!(std::fs::read_to_string(&registry).unwrap(), before);

    let approve = run(
        &[
            "registry",
            "approve",
            &id,
            "--digest",
            &digest,
            "--registry",
            registry.to_str().unwrap(),
        ],
        "",
    );
    assert!(
        approve.status.success(),
        "{}",
        String::from_utf8_lossy(&approve.stderr)
    );
    let after = std::fs::read_to_string(&registry).unwrap();
    assert!(after.contains(r#"{"jd_id": "41.14", "label": "Pilot", "state": "approved"}"#));
    let backups: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".bak"))
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), before);
    pasta_assistant::Registry::load(&registry).unwrap();

    std::fs::remove_dir_all(dir).unwrap();
}

/// Runs the assistant binary against a shared database and returns its raw output.
fn assistant(database: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_pasta-assistant"))
        .arg("--database")
        .arg(database)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn cli_task_accepts_only_approved_or_management_jd_ids() {
    let dir = std::env::temp_dir().join(format!("pasta-task-jd-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let registry = dir.join("jdex-registry.json");
    std::fs::write(
        &registry,
        r#"{"entries":[
            {"jd_id":"00.02","label":"Tasks","state":"management","role":"tasks"},
            {"jd_id":"41.13","label":"Training","state":"approved"},
            {"jd_id":"41.14","label":"Pilot","state":"proposed"},
            {"jd_id":"41.15","label":"Old","state":"retired"},
            {"jd_id":"41.16","label":"Blank"}
        ]}"#,
    )
    .unwrap();
    let database = dir.join("assistant.sqlite");
    let evidence = Store::open(&database)
        .unwrap()
        .capture("telegram", "owner/chat/1", "Call the vet")
        .unwrap();
    let add = |key: &str, jd: &str| {
        assistant(
            &database,
            &[
                "task",
                "--request-key",
                key,
                "--title",
                "Call the vet",
                "--evidence",
                &evidence,
                "--jd-id",
                jd,
                "--registry",
                registry.to_str().unwrap(),
            ],
        )
    };
    for (key, jd, state) in [
        ("proposed", "41.14", "proposed"),
        ("retired", "41.15", "retired"),
        ("stateless", "41.16", "no state"),
    ] {
        let out = add(key, jd);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{jd} was accepted");
        assert!(stderr.contains(jd) && stderr.contains(state), "{stderr}");
    }
    let missing = add("missing", "41.99");
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("not in the registry"));
    assert!(
        Store::open(&database)
            .unwrap()
            .next(Utc::now(), 10)
            .unwrap()
            .is_empty(),
        "refused tasks must not be stored"
    );

    for (key, jd) in [("approved", "41.13"), ("management", "00.02")] {
        let out = add(key, jd);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let task: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(task["jd_id"], jd);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mcp_add_task_rejects_proposed_and_retired_jd_ids_with_their_state() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let dir = std::env::temp_dir().join(format!("pasta-task-jd-mcp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let registry = dir.join("jdex-registry.json");
    std::fs::write(
        &registry,
        r#"{"entries":[
            {"jd_id":"41.13","label":"Training","state":"approved"},
            {"jd_id":"41.14","label":"Pilot","state":"proposed"},
            {"jd_id":"41.15","label":"Old","state":"retired"}
        ]}"#,
    )
    .unwrap();
    let database = dir.join("assistant.sqlite");
    let evidence = Store::open(&database)
        .unwrap()
        .capture("telegram", "owner/chat/2", "Call the vet")
        .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pasta-assistant"))
        .args([
            "--database",
            database.to_str().unwrap(),
            "mcp",
            "--registry",
        ])
        .arg(&registry)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut call = |id: u64, method: &str, params: serde_json::Value| {
        writeln!(
            input,
            "{}",
            serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    call(
        1,
        "initialize",
        serde_json::json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
    );
    let mut add = |id: u64, key: &str, jd: &str| {
        call(
            id,
            "tools/call",
            serde_json::json!({"name":"add_task","arguments":{"request_key":key,"title":"Call the vet","evidence_id":evidence,"jd_id":jd,"priority":1}}),
        )
    };
    for (id, key, jd, state) in [
        (2, "proposed", "41.14", "proposed"),
        (3, "retired", "41.15", "retired"),
    ] {
        let response = add(id, key, jd);
        let message = response["error"]["message"].as_str().unwrap_or_default();
        assert!(
            response["error"].is_object(),
            "{jd} was accepted: {response}"
        );
        assert!(message.contains(jd) && message.contains(state), "{message}");
    }
    let accepted = add(4, "approved", "41.13");
    assert_eq!(
        accepted["result"]["structuredContent"]["result"]["jd_id"], "41.13",
        "{accepted}"
    );
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(
        Store::open(&database)
            .unwrap()
            .next(Utc::now(), 10)
            .unwrap()
            .len(),
        1
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_task_on_a_proposed_jd_id_works_once_the_owner_approves_it() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let dir = std::env::temp_dir().join(format!("pasta-task-jd-flow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let registry = dir.join("jdex-registry.json");
    std::fs::write(
        &registry,
        "{\n  \"entries\": [\n    {\"jd_id\": \"41.13\", \"label\": \"Training\", \"state\": \"approved\"}\n  ]\n}\n",
    )
    .unwrap();
    let database = dir.join("assistant.sqlite");
    let evidence = Store::open(&database)
        .unwrap()
        .capture("telegram", "owner/chat/3", "Book the pilot briefing")
        .unwrap();
    let registry_arg = registry.to_str().unwrap();
    let task_args = |key: &'static str| -> Vec<&str> {
        vec![
            "task",
            "--request-key",
            key,
            "--title",
            "Book the pilot briefing",
            "--evidence",
            evidence.as_str(),
            "--jd-id",
            "41.14",
            "--registry",
            registry_arg,
        ]
    };
    let propose = Command::new(env!("CARGO_BIN_EXE_pasta-assistant"))
        .arg("--database")
        .arg(&database)
        .args(["registry", "propose", "--registry", registry_arg])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    propose
        .stdin
        .as_ref()
        .unwrap()
        .write_all(br#"{"request_key":"flow-1","jd_id":"41.14","label":"Pilot","rationale":"Pilot files fit no ID","examples":["Pilot/2026"]}"#)
        .unwrap();
    let propose = propose.wait_with_output().unwrap();
    assert!(
        propose.status.success(),
        "{}",
        String::from_utf8_lossy(&propose.stderr)
    );
    let proposal: serde_json::Value = serde_json::from_slice(&propose.stdout).unwrap();
    let (id, digest) = (
        proposal["id"].as_str().unwrap().to_owned(),
        proposal["digest"].as_str().unwrap().to_owned(),
    );

    let refused = assistant(&database, &task_args("flow-task"));
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("proposed"));

    let approve = assistant(
        &database,
        &[
            "registry",
            "approve",
            &id,
            "--digest",
            &digest,
            "--registry",
            registry_arg,
        ],
    );
    assert!(
        approve.status.success(),
        "{}",
        String::from_utf8_lossy(&approve.stderr)
    );

    let first = assistant(&database, &task_args("flow-task"));
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let retry = assistant(&database, &task_args("flow-task"));
    assert!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    let (first, retry): (serde_json::Value, serde_json::Value) = (
        serde_json::from_slice(&first.stdout).unwrap(),
        serde_json::from_slice(&retry.stdout).unwrap(),
    );
    assert_eq!(first["id"], retry["id"]);
    assert_eq!(first["jd_id"], "41.14");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_reads_on_a_missing_database_create_no_file_or_directory() {
    let dir = std::env::temp_dir().join(format!("pasta-read-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let database = dir.join("not-yet").join("assistant.sqlite");
    for args in [&["next"][..], &["folders", "list"], &["labels", "list"]] {
        let output = assistant(&database, args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            value == serde_json::json!([]) || value["items"] == serde_json::json!([]),
            "{args:?}: {value}"
        );
    }
    assert!(!assistant(&database, &["evidence", "unknown"])
        .status
        .success());
    assert!(!dir.join("not-yet").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_write_on_a_missing_database_still_creates_it() {
    let dir = std::env::temp_dir().join(format!("pasta-write-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let database = dir.join("new").join("assistant.sqlite");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_pasta-assistant"))
        .arg("--database")
        .arg(&database)
        .args(["capture", "--source", "memo", "--source-id", "1"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(b"Call")?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(database.exists());
    std::fs::remove_dir_all(dir).unwrap();
}
