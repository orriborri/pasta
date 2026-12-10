//! The Rust `vault` must write the same bytes as `llm-wiki/vault.py`.
//!
//! `fixtures/expected/` was produced by the Python implementation from
//! `fixtures/input/` (see `fixtures/regenerate.py`). Plan IDs and receipts are
//! digests of the JSON, so byte equality here is what keeps plans and state
//! files interchangeable between the two implementations.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn vault(cwd: &Path, args: &[&str]) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_vault"))
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run vault");
    assert!(
        output.status.success(),
        "vault {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// Write `fixtures/input/pages.json` (JSON, so CRLF survives git) as generated pages.
fn seed_pages(wiki: &Path) {
    let pages: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&fs::read_to_string(fixtures().join("input/pages.json")).unwrap())
            .unwrap();
    for (relative, text) in &pages {
        let path = wiki.join(".llm-wiki/generated").join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text.as_str().unwrap()).unwrap();
    }
}

fn expected(name: &str) -> String {
    fs::read_to_string(fixtures().join("expected").join(name)).unwrap()
}

#[test]
fn full_cycle_matches_python_byte_for_byte() {
    let td = tempfile::tempdir().unwrap();
    let work = td.path();
    let wiki = work.join("wiki");
    let input = fixtures().join("input");
    seed_pages(&wiki);
    let wiki_arg = wiki.to_str().unwrap();
    let path_arg = |name: &str| input.join(name).to_str().unwrap().to_string();

    vault(
        work,
        &[
            "init",
            "--wiki",
            wiki_arg,
            "--registry",
            &path_arg("registry.json"),
        ],
    );
    let plan = vault(
        work,
        &[
            "plan",
            "--wiki",
            wiki_arg,
            "--changes",
            &path_arg("changes.json"),
        ],
    );
    let plan_text = String::from_utf8(plan.stdout).unwrap();
    assert_eq!(
        plan_text,
        expected("plan.json"),
        "plan differs from vault.py"
    );
    fs::write(work.join("plan.json"), &plan_text).unwrap();

    vault(
        work,
        &[
            "apply",
            "--wiki",
            wiki_arg,
            "--plan",
            "plan.json",
            "--patch",
            &path_arg("patch.json"),
        ],
    );
    let patch: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(input.join("patch.json")).unwrap()).unwrap();
    let plan: serde_json::Value = serde_json::from_str(&plan_text).unwrap();
    for job in plan["jobs"].as_array().unwrap() {
        if job["job_id"] != patch["job_id"] {
            let job_id = job["job_id"].as_str().unwrap();
            vault(
                work,
                &[
                    "skip",
                    "--wiki",
                    wiki_arg,
                    "--plan",
                    "plan.json",
                    "--job-id",
                    job_id,
                    "--reason",
                    "no durable change",
                ],
            );
        }
    }
    let state = wiki.join(".llm-wiki/state.json");
    assert_eq!(
        fs::read_to_string(&state).unwrap(),
        expected("state-before-advance.json")
    );
    assert_eq!(
        fs::read_to_string(wiki.join(".llm-wiki/generated/41.13/Alpha.md")).unwrap(),
        expected("Alpha.md")
    );

    vault(
        work,
        &[
            "advance",
            "--wiki",
            wiki_arg,
            "--plan",
            "plan.json",
            "--changes",
            &path_arg("changes.json"),
        ],
    );
    assert_eq!(
        fs::read_to_string(&state).unwrap(),
        expected("state-after-advance.json")
    );

    let audit = vault(work, &["audit", "--wiki", wiki_arg]);
    assert_eq!(
        String::from_utf8(audit.stdout).unwrap(),
        expected("audit.json")
    );
}

#[test]
fn a_plan_written_by_python_applies() {
    // The expected plan is Python's output; applying it proves the Rust side
    // recomputes the same plan_id, registry and page digests.
    let td = tempfile::tempdir().unwrap();
    let work = td.path();
    let wiki = work.join("wiki");
    let input = fixtures().join("input");
    seed_pages(&wiki);
    let wiki_arg = wiki.to_str().unwrap();
    let registry = input.join("registry.json");
    vault(
        work,
        &[
            "init",
            "--wiki",
            wiki_arg,
            "--registry",
            registry.to_str().unwrap(),
        ],
    );
    fs::write(work.join("plan.json"), expected("plan.json")).unwrap();
    let patch = input.join("patch.json");
    let output = vault(
        work,
        &[
            "validate",
            "--wiki",
            wiki_arg,
            "--plan",
            "plan.json",
            "--patch",
            patch.to_str().unwrap(),
        ],
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "{\n  \"errors\": [],\n  \"valid\": true\n}\n"
    );
    vault(
        work,
        &[
            "apply",
            "--wiki",
            wiki_arg,
            "--plan",
            "plan.json",
            "--patch",
            patch.to_str().unwrap(),
        ],
    );
}

#[test]
fn refusals_exit_2_with_the_python_message() {
    let td = tempfile::tempdir().unwrap();
    fs::write(td.path().join("changes.json"), "[]").unwrap();
    let wiki = td.path().to_str().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_vault"))
        .args(["plan", "--wiki", wiki, "--changes", "changes.json"])
        .current_dir(td.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "wiki-toolkit: JDex registry missing; initialize with init --registry PATH\n"
    );
}
