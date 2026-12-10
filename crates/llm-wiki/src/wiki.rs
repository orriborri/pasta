//! The plan / validate / apply / skip / advance / audit cycle of `vault.py`.
//!
//! The toolkit never calls an LLM. It turns a Pasta change page into
//! deterministic jobs, validates model-produced patches against each job's
//! evidence boundary, applies them atomically and tracks the opaque Pasta
//! cursor. Plans, patches and state files are interchangeable with the Python
//! implementation: same JSON, same digests, same refusals.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::error::{Error, Result};
use crate::fsio::{self, checked_path, file_hash, pure_parts, read_json, write_json};
use crate::markdown::{self, citations, parse_frontmatter, FrontmatterValue};
use crate::pyjson::{self, digest, eq, eq_str, get_or};

pub const STATE_DIR: &str = ".llm-wiki";
pub const GENERATED_DIR: &str = ".llm-wiki/generated";
pub const STATE_FILE: &str = "state.json";
pub const REGISTRY_FILE: &str = "jdex-registry.json";

const NULL: Value = Value::Null;

fn empty_object() -> Value {
    Value::Object(Map::new())
}

fn as_object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>> {
    value.as_object().ok_or_else(|| {
        Error::malformed(format!(
            "{what} must be a JSON object, not {}",
            pyjson::type_name(value)
        ))
    })
}

fn items_of(value: &Value, what: &str) -> Result<Vec<Value>> {
    pyjson::iter_items(value)
        .ok_or_else(|| Error::malformed(format!("{what} is not iterable: {}", pyjson::repr(value))))
}

fn contains(container: &Value, needle: &str, what: &str) -> Result<bool> {
    pyjson::contains(container, needle)
        .ok_or_else(|| Error::malformed(format!("{what} cannot hold page paths")))
}

/// An exact `NN.NN` JD ID.
pub fn is_jd_id(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2] == b'.'
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
}

// ---------------------------------------------------------------- state ---

pub fn state_path(wiki: &Path) -> Result<PathBuf> {
    checked_path(wiki, &format!("{STATE_DIR}/{STATE_FILE}"))
}

pub fn load_state(wiki: &Path) -> Result<Map<String, Value>> {
    let path = state_path(wiki)?;
    if !path.exists() {
        return Ok(Map::from_iter([
            ("version".into(), json!(1)),
            ("cursor".into(), Value::Null),
        ]));
    }
    match read_json(&path)? {
        Value::Object(state) => Ok(state),
        _ => Err(Error::wiki(format!(
            "invalid state file: {}",
            path.display()
        ))),
    }
}

pub fn save_state(wiki: &Path, state: &Map<String, Value>) -> Result<()> {
    write_json(&Value::Object(state.clone()), Some(&state_path(wiki)?))
}

fn state_cursor(wiki: &Path) -> Result<Value> {
    Ok(load_state(wiki)?
        .get("cursor")
        .cloned()
        .unwrap_or(Value::Null))
}

// ------------------------------------------------------------- registry ---

pub fn load_registry(wiki: &Path) -> Result<Value> {
    let path = checked_path(wiki, &format!("{STATE_DIR}/{REGISTRY_FILE}"))?;
    if !path.exists() {
        return Err(Error::wiki(
            "JDex registry missing; initialize with init --registry PATH",
        ));
    }
    let registry = read_json(&path)?;
    let Some(entries) = registry.get("entries").and_then(Value::as_array) else {
        return Err(Error::wiki("JDex registry must contain an entries array"));
    };
    let mut seen = BTreeSet::new();
    for entry in entries {
        let Some(entry) = entry.as_object() else {
            return Err(Error::wiki("invalid JDex entry"));
        };
        let Some(jd_id) = entry
            .get("jd_id")
            .and_then(Value::as_str)
            .filter(|id| is_jd_id(id))
        else {
            return Err(Error::wiki("JD IDs must be exact NN.NN strings"));
        };
        let labelled = entry
            .get("label")
            .and_then(Value::as_str)
            .is_some_and(|l| !markdown::strip(l).is_empty());
        if seen.contains(jd_id) || !labelled {
            return Err(Error::wiki("duplicate JD ID or missing label"));
        }
        seen.insert(jd_id.to_string());
    }
    Ok(registry)
}

/// JD IDs a patch may publish to: `approved` or `management` entries with `publication_enabled: true`.
pub fn routing_entries(registry: &Value) -> Vec<Value> {
    let entries = registry
        .get("entries")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    entries
        .iter()
        .filter(|e| {
            let state = e.get("state").unwrap_or(&NULL);
            (eq_str(state, "approved") || eq_str(state, "management")) && e.get("publication_enabled") == Some(&Value::Bool(true))
        })
        .map(|e| json!({"jd_id": e.get("jd_id").unwrap_or(&NULL), "label": e.get("label").unwrap_or(&NULL)}))
        .collect()
}

// ---------------------------------------------------------------- pages ---

#[derive(Debug, Clone)]
pub struct PageIndex {
    pub path: String,
    pub entities: BTreeSet<String>,
    pub evidence: BTreeSet<String>,
}

/// Every `*.md` under `.llm-wiki/generated`, like `Path.rglob("*.md")` filtered
/// by `is_file()`: hidden entries included, symlinked directories not entered.
fn iter_markdown(wiki: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                walk(&path, out);
            } else if entry.file_name().as_encoded_bytes().ends_with(b".md") && path.is_file() {
                out.push(path);
            }
        }
    }
    let generated = wiki.join(GENERATED_DIR);
    let mut out = Vec::new();
    if generated.exists() {
        walk(&generated, &mut out);
    }
    out
}

pub fn index_pages(wiki: &Path) -> Result<Vec<PageIndex>> {
    let mut pages = Vec::new();
    for found in iter_markdown(wiki) {
        let relative = fsio::relative_posix(&found, wiki);
        let path = checked_path(wiki, &relative)?;
        let bytes = fs::read(&path).map_err(Error::io(&path))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| Error::malformed(format!("{} is not valid UTF-8", path.display())))?;
        let text = markdown::universal_newlines(&text);
        let meta = parse_frontmatter(&text);
        let field = |key: &str| {
            meta.get(key)
                .map(FrontmatterValue::items)
                .unwrap_or_default()
        };
        let entities = field("entities")
            .into_iter()
            .filter(|e| !e.is_empty())
            .collect();
        let mut evidence: BTreeSet<String> = field("evidence")
            .into_iter()
            .filter(|e| !e.is_empty())
            .collect();
        evidence.extend(citations(&text));
        pages.push(PageIndex {
            path: relative,
            entities,
            evidence,
        });
    }
    Ok(pages)
}

// ----------------------------------------------------------------- plan ---

fn person(value: &Value) -> Option<String> {
    let name = markdown::strip(value.as_str()?);
    (!name.is_empty() && name != "?" && name != "unknown").then(|| format!("person:{name}"))
}

/// Entities a change record touches: namespaced `entities`, its author and
/// participants as `person:`, and its thread as `thread:`.
pub fn canonical_entities(record: &Map<String, Value>) -> Result<Vec<String>> {
    let mut values = BTreeSet::new();
    let list = |key: &str| -> Result<Vec<Value>> {
        let value = get_or(record, key, &NULL);
        if pyjson::truthy(value) {
            items_of(value, &format!("record.{key}"))
        } else {
            Ok(Vec::new())
        }
    };
    for entity in list("entities")? {
        if let Some(entity) = entity.as_str().filter(|e| e.contains(':')) {
            values.insert(entity.to_string());
        }
    }
    values.extend(person(get_or(record, "author", &NULL)));
    for participant in list("participants")? {
        values.extend(person(&participant));
    }
    if let Some(thread) = record
        .get("thread_id")
        .and_then(Value::as_str)
        .map(markdown::strip)
        .filter(|t| !t.is_empty())
    {
        values.insert(format!("thread:{thread}"));
    }
    Ok(values.into_iter().collect())
}

pub struct ChangePage {
    pub records: Vec<Value>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

pub fn normalize_change_page(data: &Value) -> Result<ChangePage> {
    match data {
        Value::Array(records) => Ok(ChangePage {
            records: records.clone(),
            next_cursor: None,
            has_more: false,
        }),
        Value::Object(page) => {
            let Value::Array(records) = page.get("records").cloned().unwrap_or_else(|| json!([]))
            else {
                return Err(Error::wiki("changes.records must be an array"));
            };
            let next_cursor = match page.get("next_cursor") {
                None | Some(Value::Null) => None,
                Some(Value::String(cursor)) => Some(cursor.clone()),
                Some(_) => return Err(Error::wiki("changes.next_cursor must be a string or null")),
            };
            Ok(ChangePage {
                records,
                next_cursor,
                has_more: pyjson::truthy(get_or(page, "has_more", &NULL)),
            })
        }
        _ => Err(Error::wiki("changes input must be a JSON object or array")),
    }
}

pub fn make_job_id(entity: &str, evidence_ids: &[String]) -> String {
    let mut sorted = evidence_ids.to_vec();
    sorted.sort();
    let material = format!("{entity}\0{}", sorted.join("\0"));
    pyjson::sha256_hex(material.as_bytes())[..16].to_string()
}

fn record_id(record: &Map<String, Value>) -> String {
    let value = [record.get("record_id"), record.get("id")]
        .into_iter()
        .flatten()
        .find(|v| pyjson::truthy(v));
    value.map_or_else(String::new, |v| {
        markdown::strip(&pyjson::str_of(v)).to_string()
    })
}

pub fn build_plan(wiki: &Path, changes: &Value) -> Result<Value> {
    let registry = load_registry(wiki)?;
    let page = normalize_change_page(changes)?;
    let pages = index_pages(wiki)?;
    let mut by_entity: BTreeMap<String, (BTreeSet<String>, Vec<Value>)> = BTreeMap::new();

    for record in &page.records {
        let Some(record) = record.as_object() else {
            continue;
        };
        let record_id = record_id(record);
        if record_id.is_empty() {
            continue;
        }
        let mut entities: BTreeSet<String> = canonical_entities(record)?.into_iter().collect();
        // A removed mention still requires refreshing the page that cited this
        // record previously, even though its entity is absent from the new data.
        for indexed in pages.iter().filter(|p| p.evidence.contains(&record_id)) {
            entities.extend(indexed.entities.iter().cloned());
        }
        if entities.is_empty() {
            entities.insert(format!("record:{record_id}"));
        }
        let field = |key: &str| record.get(key).cloned().unwrap_or_else(|| json!(""));
        let summary = json!({
            "record_id": record_id,
            "source": field("source"),
            "kind": field("kind"),
            "title": field("title"),
            "url": field("url"),
            "created_at": field("created_at"),
            "updated_at": field("updated_at"),
        });
        for entity in entities {
            let bucket = by_entity.entry(entity).or_default();
            bucket.0.insert(record_id.clone());
            bucket.1.push(summary.clone());
        }
    }

    let routing = routing_entries(&registry);
    let mut jobs = Vec::new();
    for (entity, (evidence, records)) in by_entity {
        let evidence_ids: Vec<String> = evidence.into_iter().collect();
        let candidates: Vec<&PageIndex> = {
            let mut c: Vec<&PageIndex> = pages
                .iter()
                .filter(|p| p.entities.contains(&entity))
                .collect();
            c.sort_by(|a, b| a.path.cmp(&b.path));
            c
        };
        let existing: BTreeSet<&String> = candidates.iter().flat_map(|p| &p.evidence).collect();
        let mut page_hashes = Map::new();
        for candidate in &candidates {
            page_hashes.insert(
                candidate.path.clone(),
                json!(file_hash(&checked_path(wiki, &candidate.path)?)?),
            );
        }
        jobs.push(json!({
            "job_id": make_job_id(&entity, &evidence_ids),
            "routing_entries": routing,
            "entity": entity,
            "evidence_record_ids": evidence_ids,
            "existing_evidence_record_ids": existing.into_iter().collect::<Vec<_>>(),
            "candidate_pages": candidates.iter().map(|p| p.path.as_str()).collect::<Vec<_>>(),
            "records": records,
            "page_hashes": page_hashes,
        }));
    }

    let mut existing_page_hashes = Map::new();
    for indexed in &pages {
        existing_page_hashes.insert(
            indexed.path.clone(),
            json!(file_hash(&checked_path(wiki, &indexed.path)?)?),
        );
    }
    let mut plan = json!({
        "version": 1,
        "registry_sha256": digest(&registry),
        "routing_entries": routing,
        "start_cursor": state_cursor(wiki)?,
        "changes_sha256": digest(changes),
        "next_cursor": page.next_cursor,
        "has_more": page.has_more,
        "jobs": jobs,
        "existing_page_hashes": existing_page_hashes,
    });
    let plan_id = digest(&plan);
    plan["plan_id"] = json!(plan_id);
    Ok(plan)
}

// ------------------------------------------------------------- validate ---

/// A generated page's normalised path and its parts, or the refusal `vault.py` gives.
pub fn safe_page_path(page: &str) -> Result<(String, Vec<String>)> {
    let parts = pure_parts(page);
    let suffix_ok = parts.last().is_some_and(|name| {
        name.rfind('.')
            .is_some_and(|i| i > 0 && i < name.len() - 1 && name[i..].eq_ignore_ascii_case(".md"))
    });
    if page.starts_with('/')
        || parts.iter().any(|p| p == "..")
        || page.contains('\\')
        || parts.is_empty()
        || !suffix_ok
    {
        return Err(Error::wiki(format!(
            "unsafe wiki page path: {}",
            pyjson::repr_str(page)
        )));
    }
    if parts.len() < 3 || parts[0] != ".llm-wiki" || parts[1] != "generated" {
        return Err(Error::wiki(
            "machine-generated pages must live under .llm-wiki/generated/",
        ));
    }
    if parts.len() < 4 || !is_jd_id(&parts[2]) {
        return Err(Error::wiki(
            "generated pages require a JD ID folder: .llm-wiki/generated/NN.NN/title.md",
        ));
    }
    Ok((parts.join("/"), parts))
}

pub fn find_job<'a>(plan: &'a Value, job_id: &Value) -> Result<&'a Map<String, Value>> {
    let plan = as_object(plan, "plan")?;
    let jobs = get_or(plan, "jobs", &NULL);
    let jobs: &[Value] = match jobs {
        Value::Array(items) => items,
        Value::Null if !plan.contains_key("jobs") => &[],
        other => {
            return Err(Error::malformed(format!(
                "plan.jobs must be a list, not {}",
                pyjson::type_name(other)
            )))
        }
    };
    for job in jobs {
        let job = as_object(job, "plan job")?;
        if eq(get_or(job, "job_id", &NULL), job_id) {
            return Ok(job);
        }
    }
    Err(Error::wiki(format!(
        "patch references unknown job_id: {}",
        pyjson::str_of(job_id)
    )))
}

fn string_items(value: &Value, what: &str) -> Result<BTreeSet<String>> {
    Ok(items_of(value, what)?
        .into_iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect())
}

fn ensure_trailing_newline(content: &str) -> String {
    if content.ends_with('\n') {
        content.to_string()
    } else {
        format!("{content}\n")
    }
}

/// Refusals for `patch` against its job, in `vault.py`'s order (at most one).
/// I/O failures and malformed plans are errors, not refusals.
pub fn validate_patch(wiki: &Path, plan: &Value, patch: &Value) -> Result<Vec<String>> {
    match check_patch(wiki, plan, patch) {
        Ok(()) => Ok(Vec::new()),
        Err(Error::Wiki(message)) => Ok(vec![message]),
        Err(other) => Err(other),
    }
}

fn check_patch(wiki: &Path, plan: &Value, patch: &Value) -> Result<()> {
    let patch = as_object(patch, "patch")?;
    if !eq(get_or(patch, "version", &NULL), &json!(1)) {
        return Err(Error::wiki("patch.version must be 1"));
    }
    let job_id = get_or(patch, "job_id", &NULL);
    if job_id.as_str().is_none_or(str::is_empty) {
        return Err(Error::wiki("patch.job_id is required"));
    }
    let job = find_job(plan, job_id)?;
    let plan = as_object(plan, "plan")?;
    if !eq_str(get_or(patch, "operation", &NULL), "upsert") {
        return Err(Error::wiki("only operation=upsert is supported in v1"));
    }
    let Some(page_value) = patch.get("page").and_then(Value::as_str) else {
        return Err(Error::wiki("patch.page is required"));
    };
    let (page, parts) = safe_page_path(page_value)?;
    let registry = load_registry(wiki)?;
    if !eq_str(get_or(plan, "registry_sha256", &NULL), &digest(&registry)) {
        return Err(Error::wiki("JDex registry changed; rebuild the plan"));
    }
    let routing = routing_entries(&registry);
    let jd_id = patch.get("jd_id").and_then(Value::as_str);
    let enabled = jd_id.is_some_and(|id| routing.iter().any(|e| eq_str(&e["jd_id"], id)));
    if !enabled || jd_id != Some(parts[2].as_str()) {
        return Err(Error::wiki(
            "patch JD ID must be enabled and match its destination folder",
        ));
    }
    let jd_id = jd_id.unwrap_or_default();
    let content = match patch.get("content") {
        Some(Value::String(c)) if !markdown::strip(c).is_empty() => c,
        _ => return Err(Error::wiki("patch.content must be non-empty Markdown")),
    };
    if !content.starts_with("---\n") {
        return Err(Error::wiki(
            "patch.content must start with YAML frontmatter",
        ));
    }

    let meta = parse_frontmatter(content);
    if meta.get("llm_wiki") != Some(&FrontmatterValue::Text("1".into())) {
        return Err(Error::wiki(
            "frontmatter must include llm_wiki: 1 to prevent evidence feedback",
        ));
    }
    if meta.get("jd_id") != Some(&FrontmatterValue::Text(jd_id.into())) {
        return Err(Error::wiki("frontmatter jd_id must match patch.jd_id"));
    }
    let entities = meta
        .get("entities")
        .map(FrontmatterValue::items)
        .unwrap_or_default();
    let entity = job
        .get("entity")
        .ok_or_else(|| Error::malformed("plan job has no entity"))?;
    if !entity
        .as_str()
        .is_some_and(|e| entities.iter().any(|x| x == e))
    {
        return Err(Error::wiki(format!(
            "frontmatter entities must include job entity {}",
            pyjson::repr(entity)
        )));
    }

    let declared = match patch.get("evidence_record_ids") {
        None => BTreeSet::new(),
        Some(Value::Array(ids)) if ids.iter().all(Value::is_string) => ids
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(_) => {
            return Err(Error::wiki(
                "patch.evidence_record_ids must be a string array",
            ))
        }
    };
    let used = citations(content);
    if used.is_empty() {
        return Err(Error::wiki(
            "page must contain at least one pasta:evidence:<record_id> citation",
        ));
    }
    let undeclared: Vec<&String> = used.difference(&declared).collect();
    if !undeclared.is_empty() {
        return Err(Error::wiki(format!(
            "citations missing from patch.evidence_record_ids: {}",
            pyjson::repr_str_list(&undeclared)
        )));
    }

    check_target(wiki, plan, job, &page, content, &declared)
}

/// The evidence boundary and the destination page's state since planning.
fn check_target(
    wiki: &Path,
    plan: &Map<String, Value>,
    job: &Map<String, Value>,
    page: &str,
    content: &str,
    declared: &BTreeSet<String>,
) -> Result<()> {
    let empty_list = json!([]);
    let empty_map = empty_object();
    let mut allowed = string_items(
        job.get("evidence_record_ids").unwrap_or(&empty_list),
        "job.evidence_record_ids",
    )?;
    allowed.extend(string_items(
        job.get("existing_evidence_record_ids")
            .unwrap_or(&empty_list),
        "job.existing_evidence_record_ids",
    )?);
    let target = checked_path(wiki, page)?;
    let page_hashes = job.get("page_hashes").unwrap_or(&empty_map);
    if target.exists() {
        let current = file_hash(&target)?;
        let expected = pyjson::sha256_hex(ensure_trailing_newline(content).as_bytes());
        if contains(
            job.get("candidate_pages").unwrap_or(&empty_list),
            page,
            "job.candidate_pages",
        )? {
            let planned = as_object(page_hashes, "job.page_hashes")?
                .get(page)
                .unwrap_or(&NULL);
            if !eq_str(planned, &current) && current != expected {
                return Err(Error::wiki(
                    "page changed since planning; rebuild the plan before applying",
                ));
            }
        } else {
            let existing = plan.get("existing_page_hashes").unwrap_or(&empty_map);
            if contains(existing, page, "plan.existing_page_hashes")? || current != expected {
                return Err(Error::wiki(
                    "job may not overwrite an unrelated existing page",
                ));
            }
        }
    } else if contains(page_hashes, page, "job.page_hashes")? {
        return Err(Error::wiki(
            "planned page was deleted; rebuild the plan before applying",
        ));
    }
    let unsupported: Vec<&String> = declared.difference(&allowed).collect();
    if !unsupported.is_empty() {
        return Err(Error::wiki(format!(
            "patch cites evidence outside this job/existing page: {}",
            pyjson::repr_str_list(&unsupported)
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------- apply ---

fn assert_plan_current(wiki: &Path, plan: &Value) -> Result<String> {
    let plan = as_object(plan, "plan")?;
    if !eq_str(
        get_or(plan, "registry_sha256", &NULL),
        &digest(&load_registry(wiki)?),
    ) {
        return Err(Error::wiki("JDex registry changed; rebuild the plan"));
    }
    let mut material = plan.clone();
    material.remove("plan_id");
    let plan_id = digest(&Value::Object(material));
    if !eq_str(get_or(plan, "plan_id", &NULL), &plan_id) {
        return Err(Error::wiki(
            "plan identity is missing or invalid; rebuild the plan",
        ));
    }
    if !eq(get_or(plan, "start_cursor", &NULL), &state_cursor(wiki)?) {
        return Err(Error::wiki(
            "wiki cursor changed since planning; rebuild the plan",
        ));
    }
    Ok(plan_id)
}

fn completed_for<'a>(
    state: &'a Map<String, Value>,
    plan_id: &str,
) -> Result<Option<&'a Map<String, Value>>> {
    match state.get("completed") {
        None => Ok(None),
        Some(completed) => match as_object(completed, "state.completed")?.get(plan_id) {
            None => Ok(None),
            Some(receipts) => Ok(Some(as_object(receipts, "state.completed receipts")?)),
        },
    }
}

fn record_completion(wiki: &Path, plan_id: &str, job_id: &str, receipt: Value) -> Result<()> {
    let mut state = load_state(wiki)?;
    let completed = state.entry("completed").or_insert_with(empty_object);
    let completed = completed
        .as_object_mut()
        .ok_or_else(|| Error::malformed("state.completed must be a JSON object"))?;
    let receipts = completed.entry(plan_id).or_insert_with(empty_object);
    let receipts = receipts
        .as_object_mut()
        .ok_or_else(|| Error::malformed("state.completed receipts must be a JSON object"))?;
    receipts.insert(job_id.to_string(), receipt);
    save_state(wiki, &state)
}

fn job_id_key(job: &Map<String, Value>) -> Result<String> {
    job.get("job_id")
        .map(pyjson::str_of)
        .ok_or_else(|| Error::malformed("plan job has no job_id"))
}

/// Apply a validated patch under the wiki lock; returns the page's wiki-relative path.
/// Re-applying the same patch to an unchanged page is a no-op.
pub fn apply_patch(wiki: &Path, plan: &Value, patch: &Value) -> Result<String> {
    let _lock = fsio::wiki_lock(wiki)?;
    let plan_id = assert_plan_current(wiki, plan)?;
    let patch_map = as_object(patch, "patch")?;
    let empty = json!("");
    let job = find_job(plan, patch_map.get("job_id").unwrap_or(&empty))?;
    let page_value = patch_map.get("page").unwrap_or(&empty);
    let page_value = page_value
        .as_str()
        .ok_or_else(|| Error::malformed("patch.page must be a string"))?;
    let (page, _) = safe_page_path(page_value)?;
    let target = checked_path(wiki, &page)?;
    let Value::String(content) = patch_map.get("content").unwrap_or(&empty) else {
        return Err(Error::wiki("patch.content must be Markdown"));
    };
    let content = ensure_trailing_newline(content);
    let expected = pyjson::sha256_hex(content.as_bytes());
    let job_id = job_id_key(job)?;
    let patch_sha256 = digest(patch);

    let state = load_state(wiki)?;
    let previous = match completed_for(&state, &plan_id)? {
        Some(receipts) if job.get("job_id").is_some_and(Value::is_string) => receipts.get(&job_id),
        _ => None,
    };
    if let Some(previous) = previous {
        let previous = as_object(previous, "completion receipt")?;
        if eq_str(get_or(previous, "patch_sha256", &NULL), &patch_sha256)
            && target.exists()
            && file_hash(&target)? == expected
        {
            return Ok(page);
        }
    }

    let errors = validate_patch(wiki, plan, patch)?;
    if !errors.is_empty() {
        return Err(Error::wiki(errors.join("; ")));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(Error::io(parent))?;
    }
    let target = checked_path(wiki, &page)?;
    // Repeat validation under the lock immediately before replacing a file.
    let errors = validate_patch(wiki, plan, patch)?;
    if !errors.is_empty() {
        return Err(Error::wiki(errors.join("; ")));
    }
    fsio::atomic_write(&target, &content)?;
    record_completion(
        wiki,
        &plan_id,
        &job_id,
        json!({"page": page, "sha256": expected, "patch_sha256": patch_sha256}),
    )?;
    Ok(page)
}

/// Complete a job without a page change; the reason is kept in the receipt.
pub fn skip_job(wiki: &Path, plan: &Value, job_id: &str, reason: &str) -> Result<()> {
    if markdown::strip(reason).is_empty() {
        return Err(Error::wiki("skipping a job requires a reason"));
    }
    let _lock = fsio::wiki_lock(wiki)?;
    let plan_id = assert_plan_current(wiki, plan)?;
    find_job(plan, &json!(job_id))?;
    record_completion(
        wiki,
        &plan_id,
        job_id,
        json!({"skipped": true, "reason": reason}),
    )
}

/// Save the change page's `next_cursor` once every job of the plan has a
/// receipt and every applied page still has the content that was applied.
pub fn advance(wiki: &Path, plan: &Value, changes: &Value) -> Result<String> {
    let _lock = fsio::wiki_lock(wiki)?;
    let plan_id = assert_plan_current(wiki, plan)?;
    let plan = as_object(plan, "plan")?;
    if !eq_str(get_or(plan, "changes_sha256", &NULL), &digest(changes)) {
        return Err(Error::wiki(
            "changes input does not match the completed plan",
        ));
    }
    let Some(cursor) = normalize_change_page(changes)?.next_cursor else {
        return Err(Error::wiki("changes input has no next_cursor"));
    };
    let mut state = load_state(wiki)?;
    let no_receipts = Map::new();
    let completed = completed_for(&state, &plan_id)?.unwrap_or(&no_receipts);
    let jobs = plan
        .get("jobs")
        .ok_or_else(|| Error::malformed("plan has no jobs"))?;
    let mut missing = Vec::new();
    for job in items_of(jobs, "plan.jobs")? {
        let job_id = as_object(&job, "plan job")?
            .get("job_id")
            .cloned()
            .ok_or_else(|| Error::malformed("plan job has no job_id"))?;
        if !job_id.as_str().is_some_and(|id| completed.contains_key(id)) {
            missing.push(job_id);
        }
    }
    if !missing.is_empty() {
        return Err(Error::wiki(format!(
            "cannot advance past unfinished jobs: {}",
            pyjson::repr(&Value::Array(missing))
        )));
    }
    for receipt in completed.values() {
        let receipt = as_object(receipt, "completion receipt")?;
        if pyjson::truthy(get_or(receipt, "skipped", &NULL)) {
            continue;
        }
        let page = receipt
            .get("page")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::malformed("receipt has no page"))?;
        let path = checked_path(wiki, page)?;
        let unchanged = path.exists() && {
            let sha = receipt
                .get("sha256")
                .ok_or_else(|| Error::malformed("receipt has no sha256"))?;
            eq_str(sha, &file_hash(&path)?)
        };
        if !unchanged {
            return Err(Error::wiki(
                "an applied page changed before cursor advancement; rebuild the plan",
            ));
        }
    }
    state.insert("cursor".into(), json!(cursor));
    state.remove("completed");
    save_state(wiki, &state)?;
    Ok(cursor)
}

// ---------------------------------------------------------------- audit ---

/// Deterministic hygiene report over generated pages.
pub fn audit(wiki: &Path) -> Result<Value> {
    let pages = index_pages(wiki)?;
    let mut missing_entity_metadata = Vec::new();
    let mut uncited_pages = Vec::new();
    let mut evidence_ids = BTreeSet::new();
    let mut owners: BTreeMap<&String, Vec<&str>> = BTreeMap::new();
    for page in &pages {
        if page.entities.is_empty() {
            missing_entity_metadata.push(page.path.as_str());
        }
        if page.evidence.is_empty() {
            uncited_pages.push(page.path.as_str());
        }
        evidence_ids.extend(page.evidence.iter());
        for entity in &page.entities {
            owners.entry(entity).or_default().push(&page.path);
        }
    }
    missing_entity_metadata.sort_unstable();
    uncited_pages.sort_unstable();
    let duplicates: Map<String, Value> = owners
        .into_iter()
        .filter(|(_, paths)| paths.len() > 1)
        .map(|(entity, mut paths)| {
            paths.sort_unstable();
            (entity.clone(), json!(paths))
        })
        .collect();
    Ok(json!({
        "version": 1,
        "pages": pages.len(),
        "evidence_record_ids": evidence_ids,
        "missing_entity_metadata": missing_entity_metadata,
        "uncited_pages": uncited_pages,
        "duplicate_entity_pages": duplicates,
    }))
}

// ----------------------------------------------------------------- init ---

/// Create the wiki root, import the registry once and create cursor state.
/// Returns `{"wiki", "state", "cursor"}`.
pub fn init(wiki: &Path, registry: &Path) -> Result<Value> {
    let wiki = fsio::resolve(wiki)?;
    fs::create_dir_all(&wiki).map_err(Error::io(&wiki))?;
    let generated = wiki.join(GENERATED_DIR);
    fs::create_dir_all(&generated).map_err(Error::io(&generated))?;
    let registry_path = checked_path(&wiki, &format!("{STATE_DIR}/{REGISTRY_FILE}"))?;
    if registry_path.exists() {
        if !eq(&read_json(&registry_path)?, &read_json(registry)?) {
            return Err(Error::wiki(
                "registry already exists; explicit registry updates require replanning",
            ));
        }
    } else {
        write_json(&read_json(registry)?, Some(&registry_path))?;
    }
    load_registry(&wiki)?;
    let state = state_path(&wiki)?;
    if !state.exists() {
        save_state(
            &wiki,
            &Map::from_iter([("version".into(), json!(1)), ("cursor".into(), Value::Null)]),
        )?;
    }
    Ok(json!({
        "wiki": wiki.to_string_lossy(),
        "state": state.to_string_lossy(),
        "cursor": state_cursor(&wiki)?,
    }))
}

#[cfg(test)]
mod tests {
    //! Ports of `llm-wiki/tests/test_vault.py`.
    use super::*;
    use std::os::unix::fs::symlink;

    fn registry(root: &Path) {
        let path = root.join(".llm-wiki/jdex-registry.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() {
            fs::write(
                &path,
                r#"{"entries": [{"jd_id": "41.13", "label": "Training", "state": "approved", "publication_enabled": true}]}"#,
            )
            .unwrap();
        }
    }

    fn make_plan(root: &Path, has_more: bool) -> (Value, Value, Value) {
        let changes = json!({"records": [{"record_id": "r1", "entities": ["project:x"]}],
            "next_cursor": "v2|2026-10-01T00:00:00Z|r1", "has_more": has_more});
        registry(root);
        let plan = build_plan(root, &changes).unwrap();
        let patch = json!({"version": 1, "job_id": plan["jobs"][0]["job_id"], "operation": "upsert", "jd_id": "41.13",
            "page": ".llm-wiki/generated/41.13/X.md", "evidence_record_ids": ["r1"],
            "content": "---\nllm_wiki: 1\njd_id: 41.13\nentities:\n  - project:x\n---\n\nFact [source](pasta:evidence:r1)\n"});
        (changes, plan, patch)
    }

    fn refuses<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Wiki(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn symlink_escape_is_rejected_without_writing() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path().join("wiki");
        let outside = td.path().join("outside");
        fs::create_dir_all(root.join(".llm-wiki/generated")).unwrap();
        fs::create_dir(&outside).unwrap();
        symlink(&outside, root.join(".llm-wiki/generated/41.13")).unwrap();
        let (_, plan, patch) = make_plan(&root, false);
        assert!(!validate_patch(&root, &plan, &patch).unwrap().is_empty());
        refuses(apply_patch(&root, &plan, &patch));
        assert!(!outside.join("X.md").exists());
    }

    #[test]
    fn unrelated_page_cannot_be_overwritten() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let target = root.join(".llm-wiki/generated/41.13/Other.md");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(
            &target,
            "---\nentities:\n  - project:y\n---\nUnrelated page\n",
        )
        .unwrap();
        let (_, plan, mut patch) = make_plan(root, false);
        patch["page"] = json!(".llm-wiki/generated/41.13/Other.md");
        assert!(!validate_patch(root, &plan, &patch).unwrap().is_empty());
        assert!(fs::read_to_string(&target)
            .unwrap()
            .contains("Unrelated page"));
    }

    #[test]
    fn edit_since_planning_is_preserved() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let target = root.join(".llm-wiki/generated/41.13/X.md");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "---\nentities:\n  - project:x\n---\nOriginal\n").unwrap();
        let (_, plan, patch) = make_plan(root, false);
        fs::write(&target, "My newer manual edit\n").unwrap();
        refuses(apply_patch(root, &plan, &patch));
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "My newer manual edit\n"
        );
    }

    #[test]
    fn cursor_requires_all_jobs_completed_and_supports_pages() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let (changes, plan, patch) = make_plan(root, true);
        refuses(advance(root, &plan, &changes));
        apply_patch(root, &plan, &patch).unwrap();
        assert_eq!(
            advance(root, &plan, &changes).unwrap(),
            changes["next_cursor"]
        );
    }

    #[test]
    fn reapplying_after_a_lost_receipt_succeeds() {
        // Python: test_page_write_is_recoverable_if_receipt_write_fails. The page
        // was written but the receipt was not; a retry must not refuse.
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let (changes, plan, patch) = make_plan(root, false);
        let target = root.join(".llm-wiki/generated/41.13/X.md");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, patch["content"].as_str().unwrap()).unwrap();
        apply_patch(root, &plan, &patch).unwrap();
        advance(root, &plan, &changes).unwrap();
    }

    #[test]
    fn advance_rejects_different_change_page_or_modified_output() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let (changes, plan, patch) = make_plan(root, false);
        let page = apply_patch(root, &plan, &patch).unwrap();
        let mut different = changes.clone();
        different["next_cursor"] = json!("different");
        refuses(advance(root, &plan, &different));
        fs::write(root.join(page), "Modified after apply").unwrap();
        refuses(advance(root, &plan, &changes));
    }

    #[test]
    fn skip_requires_reason_and_records_completion() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let (changes, plan, patch) = make_plan(root, false);
        let job_id = patch["job_id"].as_str().unwrap();
        refuses(skip_job(root, &plan, job_id, " "));
        skip_job(root, &plan, job_id, "No durable change").unwrap();
        advance(root, &plan, &changes).unwrap();
    }

    #[test]
    fn removed_mention_still_schedules_existing_page() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        fs::create_dir_all(root.join(".llm-wiki/generated/41.13")).unwrap();
        fs::write(
            root.join(".llm-wiki/generated/41.13/Old.md"),
            "---\nentities:\n  - project:old\n---\n[source](pasta:evidence:r1)\n",
        )
        .unwrap();
        let (_, plan, _) = make_plan(root, false);
        let job = plan["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["entity"] == "project:old")
            .unwrap();
        assert_eq!(
            job["candidate_pages"],
            json!([".llm-wiki/generated/41.13/Old.md"])
        );
    }

    #[test]
    fn state_directory_symlink_is_rejected() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path().join("wiki");
        fs::create_dir(&root).unwrap();
        symlink(td.path(), root.join(STATE_DIR)).unwrap();
        refuses(load_state(&root));
    }

    #[test]
    fn plan_validate_apply_and_audit() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path().join("Knowledge");
        let existing = root.join(".llm-wiki/generated/41.13/Alpha.md");
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, "---\nllm_wiki: 1\njd_id: 41.13\nentities:\n  - project:alpha\nevidence:\n  - old-1\n---\n\n# Alpha\n\nOld fact [src](pasta:evidence:old-1)\n").unwrap();
        let changes = json!({"records": [{"record_id": "slack-C1-1", "source": "slack", "kind": "message",
            "title": "alpha update", "entities": ["project:alpha", "linear:AB-1"], "author": "Alice",
            "participants": [], "thread_id": "T1", "created_at": "2026-09-23T10:00:00Z",
            "updated_at": "2026-09-23T10:00:00Z", "url": "https://example"}],
            "next_cursor": "2026-09-23T10:00:00+00:00|slack-C1-1", "has_more": false});
        registry(&root);
        let plan = build_plan(&root, &changes).unwrap();
        let alpha = plan["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["entity"] == "project:alpha")
            .unwrap();
        assert_eq!(
            alpha["candidate_pages"],
            json!([".llm-wiki/generated/41.13/Alpha.md"])
        );
        assert!(alpha["existing_evidence_record_ids"]
            .as_array()
            .unwrap()
            .contains(&json!("old-1")));

        let patch = json!({"version": 1, "job_id": alpha["job_id"], "operation": "upsert", "jd_id": "41.13",
            "page": ".llm-wiki/generated/41.13/Alpha.md", "evidence_record_ids": ["old-1", "slack-C1-1"],
            "content": "---\nllm_wiki: 1\njd_id: 41.13\nentities:\n  - project:alpha\nevidence:\n  - old-1\n  - slack-C1-1\n---\n\n# Alpha\n\nOld fact [src](pasta:evidence:old-1). New fact [src](pasta:evidence:slack-C1-1).\n"});
        assert!(validate_patch(&root, &plan, &patch).unwrap().is_empty());
        let mut unmarked = patch.clone();
        unmarked["content"] = json!(patch["content"]
            .as_str()
            .unwrap()
            .replace("llm_wiki: 1\njd_id: 41.13\n", ""));
        assert!(validate_patch(&root, &plan, &unmarked).unwrap()[0].contains("llm_wiki"));
        let mut para = patch.clone();
        para["page"] = json!("1. Projects/Alpha.md");
        assert!(validate_patch(&root, &plan, &para).unwrap()[0].contains(".llm-wiki/generated"));
        let mut unsafe_state = patch.clone();
        unsafe_state["page"] = json!(".llm-wiki/state.json");
        assert!(validate_patch(&root, &plan, &unsafe_state).unwrap()[0]
            .contains("unsafe wiki page path"));
        let page = apply_patch(&root, &plan, &patch).unwrap();
        assert!(root.join(page).exists());
        let report = audit(&root).unwrap();
        assert!(report["evidence_record_ids"]
            .as_array()
            .unwrap()
            .contains(&json!("slack-C1-1")));
        assert_eq!(report["uncited_pages"], json!([]));
    }

    #[test]
    fn rejects_unsupported_evidence() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let (_, plan, mut patch) = make_plan(root, false);
        patch["evidence_record_ids"] = json!(["made-up"]);
        patch["content"] = json!("---\nllm_wiki: 1\njd_id: 41.13\nentities:\n  - project:x\n---\n\n# X\n[p](pasta:evidence:made-up)\n");
        assert!(validate_patch(root, &plan, &patch).unwrap()[0].contains("outside this job"));
    }

    #[test]
    fn rejects_path_traversal() {
        refuses(safe_page_path("../oops.md"));
    }

    #[test]
    fn jdex_registry_change_invalidates_plan_and_cursor() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let (changes, plan, patch) = make_plan(root, false);
        assert!(validate_patch(root, &plan, &patch).unwrap().is_empty());
        apply_patch(root, &plan, &patch).unwrap();
        let registry_path = root.join(".llm-wiki/jdex-registry.json");
        let mut data: Value =
            serde_json::from_str(&fs::read_to_string(&registry_path).unwrap()).unwrap();
        data["entries"][0]["publication_enabled"] = json!(false);
        fs::write(&registry_path, data.to_string()).unwrap();
        assert!(!validate_patch(root, &plan, &patch).unwrap().is_empty());
        refuses(advance(root, &plan, &changes));
    }

    #[test]
    fn proposed_jd_ids_are_not_wiki_targets() {
        let registry = json!({"entries": [
            {"jd_id": "41.13", "label": "Training", "state": "approved", "publication_enabled": true},
            {"jd_id": "41.16", "label": "Pilot", "state": "proposed", "publication_enabled": true}]});
        assert_eq!(
            routing_entries(&registry),
            vec![json!({"jd_id": "41.13", "label": "Training"})]
        );
    }

    #[test]
    fn jd_id_must_be_enabled_and_match_folder() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let (_, plan, mut patch) = make_plan(root, false);
        patch["page"] = json!(".llm-wiki/generated/41.14/X.md");
        assert!(validate_patch(root, &plan, &patch).unwrap()[0].contains("JD ID must be enabled"));
    }

    #[test]
    fn crlf_pages_are_indexed() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let page = root.join(".llm-wiki/generated/41.13/Win.md");
        fs::create_dir_all(page.parent().unwrap()).unwrap();
        fs::write(
            &page,
            "---\r\nentities:\r\n  - project:win\r\n---\r\n[s](pasta:evidence:w1)\r\n",
        )
        .unwrap();
        let pages = index_pages(root).unwrap();
        assert_eq!(
            pages[0].entities.iter().collect::<Vec<_>>(),
            ["project:win"]
        );
        assert_eq!(pages[0].evidence.iter().collect::<Vec<_>>(), ["w1"]);
    }
}
