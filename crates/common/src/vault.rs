use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::note;

/// The `JDex` registry file at the vault root. Its entries may carry a `role`.
pub const REGISTRY_FILE: &str = "jdex-registry.json";

/// A management-area job that the `JDex` registry gives to one JD ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Where captures and unsorted items wait for a human to file them.
    Intake,
    /// Where task files live.
    Tasks,
    /// Where daily and weekly notes live, one file per day or week.
    Journal,
}

impl Role {
    /// The value of a registry entry's `role` field.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Intake => "intake",
            Self::Tasks => "tasks",
            Self::Journal => "journal",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "intake" => Some(Self::Intake),
            "tasks" => Some(Self::Tasks),
            "journal" => Some(Self::Journal),
            _ => None,
        }
    }
}

/// Why a role's folder, or a file kept in it, could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoleError {
    /// The registry is missing, unreadable or breaks the role rules.
    Registry { path: PathBuf, reason: String },
    /// No approved or management entry carries the role.
    Unassigned { role: Role, path: PathBuf },
    /// The role's JD ID does not resolve to exactly one folder.
    Folder {
        role: Role,
        id: String,
        source: JdError,
    },
    /// The triage patterns file exists but cannot be read or parsed, or
    /// cannot be written. A file that fails to load is never overwritten.
    TriagePatterns { path: PathBuf, reason: String },
}

impl std::fmt::Display for RoleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Registry { path, reason } => {
                write!(f, "cannot use JDex registry {}: {reason}", path.display())
            }
            Self::Unassigned { role, path } => write!(
                f,
                "no approved JD ID has the `{}` role in {}; give one management JD ID \"role\": \"{}\"",
                role.as_str(),
                path.display(),
                role.as_str()
            ),
            Self::Folder { role, id, source } => write!(
                f,
                "the `{}` role's JD ID {id} has no usable folder: {source}",
                role.as_str()
            ),
            Self::TriagePatterns { path, reason } => {
                write!(f, "cannot use triage patterns {}: {reason}", path.display())
            }
        }
    }
}

impl std::error::Error for RoleError {}

/// The approved role holders in a registry's JSON text. A role may be on an
/// entry of any state, but it must sit in the management area `00–09`, and
/// only one approved or management entry may hold each role.
fn parse_roles(text: &str) -> Result<HashMap<Role, String>, String> {
    #[derive(serde::Deserialize)]
    struct Registry {
        entries: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        jd_id: String,
        #[serde(default)]
        state: Option<String>,
        #[serde(default)]
        role: Option<String>,
    }

    let registry: Registry =
        serde_json::from_str(text).map_err(|e| format!("not a JDex registry: {e}"))?;
    let mut holders = HashMap::new();
    for entry in registry.entries {
        let Some(name) = entry.role else {
            continue;
        };
        let role = Role::parse(&name)
            .ok_or_else(|| format!("unknown role `{name}` on JD ID {}", entry.jd_id))?;
        if !is_jd_id(&entry.jd_id) || !entry.jd_id.starts_with('0') {
            return Err(format!(
                "the `{}` role must be on a management JD ID 00-09, not {}",
                role.as_str(),
                entry.jd_id
            ));
        }
        if !matches!(entry.state.as_deref(), Some("approved" | "management")) {
            continue;
        }
        if let Some(other) = holders.insert(role, entry.jd_id.clone()) {
            return Err(format!(
                "the `{}` role is on both {other} and {}",
                role.as_str(),
                entry.jd_id
            ));
        }
    }
    Ok(holders)
}

/// The JD IDs whose state is `approved` in a registry's JSON text, in registry
/// order. Proposed, management and other states are left out.
fn parse_approved(text: &str) -> Result<Vec<String>, String> {
    #[derive(serde::Deserialize)]
    struct Registry {
        entries: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        jd_id: String,
        #[serde(default)]
        state: Option<String>,
    }

    let registry: Registry =
        serde_json::from_str(text).map_err(|e| format!("not a JDex registry: {e}"))?;
    let mut ids = Vec::new();
    for entry in registry.entries {
        if !is_jd_id(&entry.jd_id) {
            return Err(format!("not a JD ID: {}", entry.jd_id));
        }
        if entry.state.as_deref() == Some("approved") {
            ids.push(entry.jd_id);
        }
    }
    Ok(ids)
}

/// Why a JD lookup could not give one answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JdError {
    /// The text is not an exact `NN.NN` JD ID.
    InvalidId(String),
    /// No folder carries this JD ID.
    NotFound(String),
    /// More than one folder carries this JD ID.
    Ambiguous { id: String, matches: Vec<PathBuf> },
    /// The path is outside the vault, or no ID folder sits above it.
    NoIdFolder(PathBuf),
}

impl std::fmt::Display for JdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidId(text) => write!(f, "`{text}` is not an NN.NN JD ID"),
            Self::NotFound(id) => write!(f, "no folder for JD ID {id}"),
            Self::Ambiguous { id, matches } => {
                write!(f, "{} folders claim JD ID {id}", matches.len())
            }
            Self::NoIdFolder(path) => {
                write!(f, "no JD ID folder above {}", path.display())
            }
        }
    }
}

impl std::error::Error for JdError {}

/// `NN.NN` exactly: two digits, a dot, two digits.
fn is_jd_id(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 5
        && b[..2].iter().all(u8::is_ascii_digit)
        && b[2] == b'.'
        && b[3..].iter().all(u8::is_ascii_digit)
}

/// The JD ID an ID folder name starts with: `NN.NN` alone, or `NN.NN Label`.
/// `41.13Training` and `41.130 Label` do not start with an ID.
#[must_use]
pub fn id_prefix(name: &str) -> Option<&str> {
    let id = name.get(..5)?;
    if !is_jd_id(id) {
        return None;
    }
    match name.as_bytes().get(5) {
        None | Some(b' ') => Some(id),
        _ => None,
    }
}

/// The two-digit category a category folder starts with (`NN Label`).
fn category_prefix(name: &str) -> Option<&str> {
    let number = name.get(..2)?;
    if !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match name.as_bytes().get(2) {
        None | Some(b' ') => Some(number),
        _ => None,
    }
}

/// The `(low, high)` range of an area folder (`NN-NN Label`).
fn area_range(name: &str) -> Option<(u32, u32)> {
    let low = name.get(..2)?;
    let high = name.get(3..5)?;
    if name.as_bytes().get(2) != Some(&b'-') {
        return None;
    }
    if !low.bytes().chain(high.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    match name.as_bytes().get(5) {
        None | Some(b' ') => Some((low.parse().ok()?, high.parse().ok()?)),
        _ => None,
    }
}

/// A vault on disk, built once from its root and passed to every caller.
///
/// It knows the Johnny.Decimal layout: area folders `NN-NN Label`, category
/// folders `NN Label` and ID folders `NN.NN Label`. It finds the folder for a
/// JD ID, reads the JD ID of a path, and walks markdown files with the one
/// rule for which files count (`Kanban*` and `_*` are left out).
#[derive(Debug, Clone)]
pub struct Vault {
    root: PathBuf,
    warned: std::sync::Arc<std::sync::Mutex<HashSet<String>>>,
}

impl Vault {
    /// A vault rooted at `root`. Nothing is read until a method is called.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            warned: std::sync::Arc::new(std::sync::Mutex::new(HashSet::new())),
        }
    }

    /// The vault at the configured `[general] vault_path`. Entry points call
    /// this once and pass the result down.
    #[must_use]
    pub fn from_config() -> Self {
        Self::new(&crate::config::get().general.vault_path)
    }

    /// The vault root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Child directories of `dir` whose names satisfy `keep`, sorted by name.
    fn child_dirs(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(dir) else {
            return vec![];
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.file_name().and_then(|n| n.to_str()).is_some_and(&keep))
            .collect();
        dirs.sort();
        dirs
    }

    /// The folder for an exact `NN.NN` JD ID, looked up through the area and
    /// category that contain it. Missing or ambiguous IDs are errors.
    ///
    /// # Errors
    /// Returns [`JdError`] when the text is not an ID, when no folder carries
    /// it, or when more than one does.
    pub fn jd_folder(&self, id: &str) -> Result<PathBuf, JdError> {
        if !is_jd_id(id) {
            return Err(JdError::InvalidId(id.to_string()));
        }
        let category = &id[..2];
        let number: u32 = category.parse().unwrap_or_default();

        let areas = Self::child_dirs(&self.root, |n| {
            area_range(n).is_some_and(|(lo, hi)| lo <= number && number <= hi)
        });
        let categories: Vec<PathBuf> = areas
            .iter()
            .flat_map(|area| Self::child_dirs(area, |n| category_prefix(n) == Some(category)))
            .collect();
        let mut matches: Vec<PathBuf> = categories
            .iter()
            .flat_map(|cat| Self::child_dirs(cat, |n| id_prefix(n) == Some(id)))
            .collect();

        match matches.len() {
            0 => Err(JdError::NotFound(id.to_string())),
            1 => Ok(matches.remove(0)),
            _ => Err(JdError::Ambiguous {
                id: id.to_string(),
                matches,
            }),
        }
    }

    /// The JD ID of the nearest ID folder at or above `path`. A file counts
    /// only through its parent folder.
    ///
    /// # Errors
    /// Returns [`JdError::NoIdFolder`] when `path` is outside the vault or no
    /// ID folder sits above it.
    pub fn jd_id_of(&self, path: &Path) -> Result<String, JdError> {
        let no_id = || JdError::NoIdFolder(path.to_path_buf());
        let relative = path.strip_prefix(&self.root).map_err(|_| no_id())?;
        let parts: Vec<_> = relative.components().collect();
        let mut current = self.root.clone();
        let mut nearest = None;
        for (index, part) in parts.iter().enumerate() {
            current.push(part.as_os_str());
            let is_last = index + 1 == parts.len();
            if is_last && !current.is_dir() {
                break;
            }
            if let Some(id) = part.as_os_str().to_str().and_then(id_prefix) {
                nearest = Some(id.to_string());
            }
        }
        nearest.ok_or_else(no_id)
    }

    /// The area folders whose content is indexed: every `NN-NN` area except
    /// the management area `00-09`, whose contents are operational.
    #[must_use]
    pub fn content_area_dirs(&self) -> Vec<PathBuf> {
        Self::child_dirs(&self.root, |n| {
            area_range(n).is_some_and(|(lo, _)| lo >= 10)
        })
    }

    /// Every markdown file under `dir`, recursively. Files whose names start
    /// with `Kanban` or `_` are left out, here and wherever this is used.
    /// A `dir` outside the vault yields nothing.
    #[must_use]
    pub fn walk_md(&self, dir: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        if dir.starts_with(&self.root) {
            collect_md(dir, &mut files);
        }
        files
    }

    /// Print `message` the first time `key` is seen by this vault.
    fn warn_once(&self, key: &str, message: &str) {
        let mut warned = self.warned.lock().unwrap();
        if warned.insert(key.to_string()) {
            eprintln!("Warning: {message}");
        }
    }

    /// A root-level folder by name, warning once when it is missing.
    fn named_dir(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        if !path.exists() {
            self.warn_once(name, &format!("vault directory missing: {name}"));
        }
        path
    }

    /// The JD IDs the `JDex` registry marks `approved`, in registry order. The
    /// registry is read on each call.
    ///
    /// # Errors
    /// Returns [`RoleError::Registry`] when the registry is missing, unreadable
    /// or not a valid registry.
    pub fn approved_jd_ids(&self) -> Result<Vec<String>, RoleError> {
        let path = self.root.join(REGISTRY_FILE);
        let registry_error = |reason: String| RoleError::Registry {
            path: path.clone(),
            reason,
        };
        let text = fs::read_to_string(&path).map_err(|e| registry_error(e.to_string()))?;
        parse_approved(&text).map_err(registry_error)
    }

    /// The folder of the JD ID that the `JDex` registry gives `role`. The
    /// registry is `jdex-registry.json` at the vault root, read on each call
    /// so edits take effect at once.
    ///
    /// # Errors
    /// Returns [`RoleError`] when the registry cannot be read, no approved
    /// entry holds the role, or the holder's folder is missing or ambiguous.
    pub fn role_dir(&self, role: Role) -> Result<PathBuf, RoleError> {
        let path = self.root.join(REGISTRY_FILE);
        let registry_error = |reason: String| RoleError::Registry {
            path: path.clone(),
            reason,
        };
        let text = fs::read_to_string(&path).map_err(|e| registry_error(e.to_string()))?;
        let holders = parse_roles(&text).map_err(registry_error)?;
        let Some(id) = holders.get(&role) else {
            return Err(RoleError::Unassigned {
                role,
                path: path.clone(),
            });
        };
        self.jd_folder(id).map_err(|source| RoleError::Folder {
            role,
            id: id.clone(),
            source,
        })
    }

    /// The task folder, the folder of the `tasks` role.
    ///
    /// # Errors
    /// Returns [`RoleError`] when the `tasks` role has no usable folder.
    pub fn tasks(&self) -> Result<PathBuf, RoleError> {
        self.role_dir(Role::Tasks)
    }

    /// Path to the people directory (`People/`).
    #[must_use]
    pub fn people(&self) -> PathBuf {
        self.named_dir("People")
    }

    /// Path to the feeds directory (`.feeds/`).
    #[must_use]
    pub fn feeds(&self) -> PathBuf {
        self.named_dir(".feeds")
    }

    /// Path to the archive (`Archive/`), where the vault manager moves
    /// duplicate tasks.
    #[must_use]
    pub fn archive(&self) -> PathBuf {
        self.root.join("Archive")
    }

    /// Path to the roadmap directory (`Roadmap/`).
    #[must_use]
    pub fn roadmap(&self) -> PathBuf {
        self.root.join("Roadmap")
    }

    /// Path to the `Waiting For.md` GTD file at the vault root.
    #[must_use]
    pub fn waiting(&self) -> PathBuf {
        self.root.join("Waiting For.md")
    }

    /// Path to the stale-task archive (`Archive/Tasks-Stale/`).
    #[must_use]
    pub fn stale_archive(&self) -> PathBuf {
        self.archive().join("Tasks-Stale")
    }

    /// The daily note for `date` (`YYYY-MM-DD.md`), in the `journal` folder.
    ///
    /// # Errors
    /// Returns [`RoleError`] when the `journal` role has no usable folder.
    pub fn daily_note(&self, date: &str) -> Result<PathBuf, RoleError> {
        Ok(self.role_dir(Role::Journal)?.join(format!("{date}.md")))
    }

    /// Raw personal captures, the `Raw` folder inside the `intake` folder.
    ///
    /// # Errors
    /// Returns [`RoleError`] when the `intake` role has no usable folder.
    pub fn raw_inbox(&self) -> Result<PathBuf, RoleError> {
        Ok(self.role_dir(Role::Intake)?.join("Raw"))
    }

    /// The triage patterns file, in the `intake` folder.
    ///
    /// # Errors
    /// Returns [`RoleError`] when the `intake` role has no usable folder.
    pub fn triage_patterns_path(&self) -> Result<PathBuf, RoleError> {
        Ok(self.role_dir(Role::Intake)?.join("triage-patterns.json"))
    }
}

/// Recursively collect markdown files under `dir` (see [`Vault::walk_md`]).
fn collect_md(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_md(&path, files);
        } else if path.extension().is_some_and(|e| e == "md") {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if !name.starts_with("Kanban") && !name.starts_with('_') {
                files.push(path);
            }
        }
    }
}

/// Task awaiting user approval — created from a kb record but not yet active.
pub const STATUS_PENDING: &str = "pending";
/// Approved (active) task.
pub const STATUS_OPEN: &str = "open";
/// Pending task the user declined. The file is kept so the same kb record is
/// not proposed again, but it is hidden from task lists.
pub const STATUS_REJECTED: &str = "rejected";
/// Completed task.
pub const STATUS_DONE: &str = "done";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Task {
    pub title: String,
    pub status: String,
    pub priority: String,
    pub project: String,
    pub due: Option<String>,
    /// Path to the task file, relative to the vault root. Used to write
    /// mutations back to the file the task was actually loaded from,
    /// including tasks routed into `<tasks folder>/<Initiative>/` subfolders.
    pub path: std::path::PathBuf,
    pub id: String,
    pub blocked_by: Vec<String>,
    pub source_url: Option<String>,
}

impl Task {
    /// The file name, without any parent directories. Used for display and
    /// for matching, not for locating the file on disk.
    #[must_use]
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string()
    }

    /// True when this task still needs approval before it counts as active work.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.status == STATUS_PENDING
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InboxItem {
    pub text: String,
    pub checked: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WaitingItem {
    pub date: String,
    pub person: String,
    pub item: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Feed {
    pub source: String,
    pub fetched: String,
    pub body: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Person {
    pub name: String,
    pub has_file: bool,
    pub waiting_on: Vec<String>,
    pub tasks: Vec<String>,
    pub identifiers: Vec<(String, String)>,
}

/// Kanban column tags, in board order. Shared by the Obsidian Kanban board and
/// the Trello list mapping.
pub const COLUMN_TAGS: [&str; 4] = ["today", "this-week", "later", "backlog"];

fn parse_tag_list(raw: &str) -> Vec<String> {
    raw.trim()
        .trim_matches(&['[', ']'] as &[char])
        .split(',')
        .map(|s| {
            s.trim()
                .trim_matches('"')
                .trim_start_matches('#')
                .to_ascii_lowercase()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// The column tag currently assigned to a task, if any.
#[must_use]
pub fn column_tag(content: &str) -> Option<String> {
    let tags = parse_tag_list(&note::value(content, "tags").unwrap_or_default());
    COLUMN_TAGS
        .iter()
        .find(|c| tags.iter().any(|t| t == *c))
        .map(|c| (*c).to_string())
}

/// Replace the task's column tag, leaving any non-column tags in place.
#[must_use]
pub fn set_column_tag(content: &str, tag: &str) -> String {
    let mut tags: Vec<String> = parse_tag_list(&note::value(content, "tags").unwrap_or_default())
        .into_iter()
        .filter(|t| !COLUMN_TAGS.contains(&t.as_str()))
        .collect();
    tags.insert(0, tag.to_string());
    note::set(content, "tags", &format!("[{}]", tags.join(", ")))
}

/// Every task in the `tasks` role's folder.
///
/// # Errors
/// Returns [`RoleError`] when the `tasks` role has no usable folder.
pub fn load_tasks(vault: &Vault) -> Result<Vec<Task>, RoleError> {
    Ok(load_tasks_from(vault, &vault.tasks()?))
}

/// Load every task under `dir`, recursing into initiative subfolders so
/// routed tasks are not silently hidden. Exposed separately from
/// `load_tasks` so tests can point it at a scratch directory.
fn load_tasks_from(vault: &Vault, dir: &Path) -> Vec<Task> {
    let mut tasks: Vec<Task> = vault
        .walk_md(dir)
        .iter()
        .filter_map(|p| parse_task(p))
        .collect();
    tasks.sort_by(|a, b| a.priority.cmp(&b.priority));
    tasks
}

fn parse_task(path: &Path) -> Option<Task> {
    let content = fs::read_to_string(path).ok()?;
    note::frontmatter(&content)?;

    let get = |key: &str| note::value(&content, key).unwrap_or_default();

    let status = get("status");
    if status == STATUS_DONE || status == STATUS_REJECTED {
        return None;
    }

    let blocked_by: Vec<String> = note::value(&content, "blocked_by")
        .or_else(|| note::value(&content, "dependsOn"))
        .map(|val| {
            val.trim_matches(&['[', ']'] as &[char])
                .split(',')
                .map(|s| s.trim().trim_matches('"').to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    Some(Task {
        title: get("title"),
        status,
        priority: get("priority"),
        project: get("project").replace("[[", "").replace("]]", ""),
        due: {
            let d = get("due");
            if d.is_empty() {
                None
            } else {
                Some(d)
            }
        },
        path: path.to_path_buf(),
        id: get("id"),
        blocked_by,
        source_url: {
            let u = get("source_url");
            if u.is_empty() {
                None
            } else {
                Some(u)
            }
        },
    })
}

#[must_use]
pub fn load_waiting(vault: &Vault) -> Vec<WaitingItem> {
    let path = vault.waiting();
    let Ok(content) = fs::read_to_string(&path) else {
        return vec![];
    };

    content
        .lines()
        .filter(|l| l.starts_with("| 20"))
        .filter_map(|l| {
            let cols: Vec<&str> = l.split('|').map(str::trim).collect();
            if cols.len() >= 4 {
                Some(WaitingItem {
                    date: cols[1].to_string(),
                    person: cols[2].to_string(),
                    item: cols[3].to_string(),
                })
            } else {
                None
            }
        })
        .collect()
}

/// Set the task's `priority:` frontmatter, leaving the body untouched.
///
/// # Errors
/// Returns the I/O error when the task file cannot be read or written.
pub fn update_task_priority(task: &Task, new_priority: &str) -> std::io::Result<()> {
    rewrite_frontmatter(task, "priority", new_priority)
}

/// Set a task's `status:` frontmatter, leaving the body untouched.
fn rewrite_status(task: &Task, new_status: &str) -> std::io::Result<()> {
    rewrite_frontmatter(task, "status", new_status)
}

fn rewrite_frontmatter(task: &Task, key: &str, value: &str) -> std::io::Result<()> {
    let content = fs::read_to_string(&task.path)?;
    fs::write(&task.path, note::set(&content, key, value))
}

/// Mark a task done.
///
/// # Errors
/// Returns the I/O error when the task file cannot be read or written.
pub fn close_task(task: &Task) -> std::io::Result<()> {
    rewrite_status(task, STATUS_DONE)
}

/// Restore a task's previous status (undo for close/approve/reject).
///
/// # Errors
/// Returns the I/O error when the task file cannot be read or written.
pub fn reopen_task(task: &Task) -> std::io::Result<()> {
    rewrite_status(task, &task.status)
}

/// Approve a pending task: it becomes active work.
///
/// # Errors
/// Returns the I/O error when the task file cannot be read or written.
pub fn approve_task(task: &Task) -> std::io::Result<()> {
    rewrite_status(task, STATUS_OPEN)
}

/// Reject a pending task: hidden from task lists and not proposed again.
///
/// # Errors
/// Returns the I/O error when the task file cannot be read or written.
pub fn reject_task(task: &Task) -> std::io::Result<()> {
    rewrite_status(task, STATUS_REJECTED)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory under the OS temp dir, removed on drop.
    struct ScratchDir(std::path::PathBuf);

    impl ScratchDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("pasta-vault-test-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const TASK_MD: &str =
        "---\ntitle: Subfolder task\nstatus: open\npriority: today\nid: t-1\n---\nBody\n";

    #[test]
    fn load_tasks_finds_files_in_initiative_subfolders() {
        let scratch = ScratchDir::new("load");
        let tasks_dir = scratch.path().join("Tasks");
        let sub_dir = tasks_dir.join("Some Initiative");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(sub_dir.join("routed-task.md"), TASK_MD).unwrap();
        fs::write(tasks_dir.join("top-level-task.md"), TASK_MD).unwrap();

        let tasks = load_tasks_from(&Vault::new(scratch.path()), &tasks_dir);

        assert_eq!(
            tasks.len(),
            2,
            "both the top-level and the routed task must appear"
        );
        assert!(tasks
            .iter()
            .any(|t| t.path == sub_dir.join("routed-task.md")));
        assert!(tasks
            .iter()
            .any(|t| t.path == tasks_dir.join("top-level-task.md")));
    }

    #[test]
    fn load_tasks_leaves_out_kanban_and_underscore_files() {
        let scratch = ScratchDir::new("load_skip");
        roles_tree(scratch.path());
        let tasks_dir = scratch.path().join(TASKS_FOLDER);
        fs::write(tasks_dir.join("real.md"), TASK_MD).unwrap();
        fs::write(tasks_dir.join("Kanban Board.md"), TASK_MD).unwrap();
        fs::write(tasks_dir.join("_template.md"), TASK_MD).unwrap();

        let tasks = load_tasks(&Vault::new(scratch.path())).unwrap();

        let names: Vec<String> = tasks.iter().map(Task::file_name).collect();
        assert_eq!(names, ["real.md"]);
    }

    #[test]
    fn close_task_writes_to_the_subfolder_path_it_was_loaded_from() {
        let scratch = ScratchDir::new("close");
        let sub_dir = scratch.path().join("Tasks").join("Some Initiative");
        fs::create_dir_all(&sub_dir).unwrap();
        let task_path = sub_dir.join("routed-task.md");
        fs::write(&task_path, TASK_MD).unwrap();

        let task = parse_task(&task_path).expect("task should parse");
        assert_eq!(task.path, task_path);

        close_task(&task).unwrap();

        let updated = fs::read_to_string(&task_path).unwrap();
        assert!(
            updated.contains("status: done"),
            "status must be updated at the real path: {updated}"
        );
        // No file should have been created anywhere else, e.g. at the top
        // level of the task directory.
        assert!(!scratch.path().join("Tasks").join("routed-task.md").exists());
    }

    #[test]
    fn approve_task_writes_to_the_subfolder_path_it_was_loaded_from() {
        let scratch = ScratchDir::new("approve");
        let sub_dir = scratch.path().join("Tasks").join("Some Initiative");
        fs::create_dir_all(&sub_dir).unwrap();
        let task_path = sub_dir.join("routed-task.md");
        let pending_md = TASK_MD.replace("status: open", "status: pending");
        fs::write(&task_path, &pending_md).unwrap();

        let task = parse_task(&task_path).expect("pending task should still parse");
        assert!(task.is_pending());
        assert_eq!(task.path, task_path);

        approve_task(&task).unwrap();

        let updated = fs::read_to_string(&task_path).unwrap();
        assert!(
            updated.contains("status: open"),
            "approval must land at the real path: {updated}"
        );
    }

    #[test]
    fn task_count_is_unchanged_across_a_routing_move() {
        let scratch = ScratchDir::new("routing_move");
        let tasks_dir = scratch.path().join("Tasks");
        let sub_dir = tasks_dir.join("Some Initiative");
        fs::create_dir_all(&sub_dir).unwrap();

        // Two tasks start at the top level of the task directory.
        fs::write(tasks_dir.join("stays-put.md"), TASK_MD).unwrap();
        let before_path = tasks_dir.join("gets-routed.md");
        fs::write(&before_path, TASK_MD).unwrap();

        let before = load_tasks_from(&Vault::new(scratch.path()), &tasks_dir);
        assert_eq!(before.len(), 2, "both tasks visible before the move");

        // Simulate semantic routing relocating one task into an initiative
        // subfolder (the same rename `route_new_tasks_semantic` performs).
        let after_path = sub_dir.join("gets-routed.md");
        fs::rename(&before_path, &after_path).unwrap();

        let after = load_tasks_from(&Vault::new(scratch.path()), &tasks_dir);
        assert_eq!(
            after.len(),
            2,
            "routing into a subfolder must not change the task count"
        );
        assert!(
            after.iter().any(|t| t.path == after_path),
            "routed task now loads from its subfolder path"
        );
        assert!(
            after
                .iter()
                .any(|t| t.path == tasks_dir.join("stays-put.md")),
            "the untouched task still loads"
        );
    }
    #[test]
    fn column_tag_returns_the_column_when_present_and_none_otherwise() {
        let with_col = "---\ntags: [today, project]\n---\nbody\n";
        assert_eq!(column_tag(with_col), Some("today".to_string()));

        let without_col = "---\ntags: [project, idea]\n---\nbody\n";
        assert_eq!(column_tag(without_col), None);
    }

    #[test]
    fn set_column_tag_swaps_the_column_and_keeps_other_tags() {
        let doc = "---\ntags: [later, project]\n---\nbody\n";
        let out = set_column_tag(doc, "today");
        let tags = parse_tag_list(&note::value(&out, "tags").expect("tags present"));
        assert_eq!(
            column_tag(&out),
            Some("today".to_string()),
            "new column active"
        );
        assert!(
            !tags.contains(&"later".to_string()),
            "previous column tag replaced"
        );
        assert!(
            tags.contains(&"project".to_string()),
            "non-column tag survives"
        );
    }

    #[test]
    fn parse_task_filters_out_done_and_rejected() {
        let scratch = ScratchDir::new("parse_task_filter");
        let dir = scratch.path();

        let open_path = dir.join("open.md");
        fs::write(
            &open_path,
            "---\ntitle: Open one\nstatus: open\n---\nbody\n",
        )
        .unwrap();
        assert!(parse_task(&open_path).is_some(), "open task must parse");

        let done_path = dir.join("done.md");
        fs::write(
            &done_path,
            "---\ntitle: Done one\nstatus: done\n---\nbody\n",
        )
        .unwrap();
        assert!(
            parse_task(&done_path).is_none(),
            "done task must be filtered out"
        );

        let rejected_path = dir.join("rejected.md");
        fs::write(
            &rejected_path,
            "---\ntitle: Rejected one\nstatus: rejected\n---\nbody\n",
        )
        .unwrap();
        assert!(
            parse_task(&rejected_path).is_none(),
            "rejected task must be filtered out"
        );
    }

    /// A task whose body holds `status:` and `priority:` lines, which must never be touched.
    const BODY_LOOKALIKE_TASK: &str = "---\ntitle: Lookalike\nstatus: open\npriority: today\n---\nnotes\nstatus: maybe later\npriority: whenever\n";

    fn write_task(dir: &Path, name: &str, content: &str) -> Task {
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        parse_task(&path).expect("task should parse")
    }

    #[test]
    fn close_task_changes_only_frontmatter_status_and_keeps_body_lines() {
        let scratch = ScratchDir::new("body_status");
        let task = write_task(scratch.path(), "lookalike.md", BODY_LOOKALIKE_TASK);

        close_task(&task).unwrap();

        let out = fs::read_to_string(&task.path).unwrap();
        assert_eq!(out, "---\ntitle: Lookalike\nstatus: done\npriority: today\n---\nnotes\nstatus: maybe later\npriority: whenever\n");
    }

    #[test]
    fn update_task_priority_changes_only_frontmatter_and_keeps_body_lines() {
        let scratch = ScratchDir::new("body_priority");
        let task = write_task(scratch.path(), "lookalike.md", BODY_LOOKALIKE_TASK);

        update_task_priority(&task, "backlog").unwrap();

        let out = fs::read_to_string(&task.path).unwrap();
        assert_eq!(out, "---\ntitle: Lookalike\nstatus: open\npriority: backlog\n---\nnotes\nstatus: maybe later\npriority: whenever\n");
    }

    #[test]
    fn task_writes_keep_the_trailing_newline() {
        let scratch = ScratchDir::new("trailing_nl");
        let task = write_task(scratch.path(), "nl.md", "---\nstatus: open\n---\nbody\n");

        close_task(&task).unwrap();
        assert!(fs::read_to_string(&task.path).unwrap().ends_with("body\n"));

        update_task_priority(&task, "today").unwrap();
        assert!(fs::read_to_string(&task.path).unwrap().ends_with("body\n"));
    }

    #[test]
    fn update_task_priority_inserts_a_missing_priority_inside_the_frontmatter() {
        let scratch = ScratchDir::new("insert_priority");
        let task = write_task(
            scratch.path(),
            "nopri.md",
            "---\ntitle: No priority\nstatus: open\n---\nstatus: maybe\n",
        );

        update_task_priority(&task, "today").unwrap();

        let out = fs::read_to_string(&task.path).unwrap();
        assert_eq!(
            out,
            "---\ntitle: No priority\nstatus: open\npriority: today\n---\nstatus: maybe\n"
        );
    }

    /// A `JDex` tree with `41.13 Training` and `41.12 Pilot` under one category,
    /// beside folders named `41.1 …` and `41.130 …` that only look like
    /// `41.13`, a garden area for a second category, and the management area
    /// `00-09`.
    fn jdex_tree(root: &Path) {
        for dir in [
            "40-49 Volunteering/41 Sea rescue/41.13 Training",
            "40-49 Volunteering/41 Sea rescue/41.12 Pilot",
            "40-49 Volunteering/41 Sea rescue/41.1 Drafts",
            "40-49 Volunteering/41 Sea rescue/41.130 Logbook",
            "10-19 Home/11 Garden/11.02 Plants",
            "00-09 System/00 Management/00.01 Intake",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
    }

    #[test]
    fn jd_folder_resolves_an_id_to_its_nested_folder() {
        let scratch = ScratchDir::new("jd_folder");
        jdex_tree(scratch.path());
        let vault = Vault::new(scratch.path());

        assert_eq!(
            vault.jd_folder("41.13").unwrap(),
            scratch
                .path()
                .join("40-49 Volunteering/41 Sea rescue/41.13 Training")
        );
    }

    #[test]
    fn jd_folder_does_not_match_an_id_that_is_a_prefix_of_another() {
        let scratch = ScratchDir::new("jd_prefix");
        jdex_tree(scratch.path());
        let vault = Vault::new(scratch.path());

        assert_eq!(
            vault.jd_folder("41.12").unwrap(),
            scratch
                .path()
                .join("40-49 Volunteering/41 Sea rescue/41.12 Pilot"),
            "41.12 must resolve to its own folder, not 41.13"
        );
        assert!(matches!(
            vault.jd_folder("41.1"),
            Err(JdError::InvalidId(_))
        ));
        assert!(matches!(
            vault.jd_folder("41.130"),
            Err(JdError::InvalidId(_))
        ));
        assert!(matches!(
            vault.jd_folder("41.20"),
            Err(JdError::NotFound(_))
        ));
    }

    #[test]
    fn jd_folder_reports_an_ambiguous_id_instead_of_guessing() {
        let scratch = ScratchDir::new("jd_ambiguous");
        jdex_tree(scratch.path());
        fs::create_dir_all(
            scratch
                .path()
                .join("40-49 Volunteering/41 Sea rescue/41.13 Duplicate"),
        )
        .unwrap();
        let vault = Vault::new(scratch.path());

        assert!(matches!(
            vault.jd_folder("41.13"),
            Err(JdError::Ambiguous { .. })
        ));
    }

    #[test]
    fn jd_id_of_reads_the_id_of_the_nearest_id_folder() {
        let scratch = ScratchDir::new("jd_id_of");
        jdex_tree(scratch.path());
        let training = scratch
            .path()
            .join("40-49 Volunteering/41 Sea rescue/41.13 Training");
        fs::write(training.join("session.md"), "x").unwrap();
        let vault = Vault::new(scratch.path());

        assert_eq!(
            vault.jd_id_of(&training.join("session.md")).unwrap(),
            "41.13"
        );
        assert_eq!(vault.jd_id_of(&training).unwrap(), "41.13");
        assert!(matches!(
            vault.jd_id_of(&scratch.path().join("40-49 Volunteering/notes.md")),
            Err(JdError::NoIdFolder(_))
        ));
        for near_miss in ["41.1 Drafts", "41.130 Logbook"] {
            let file = scratch
                .path()
                .join("40-49 Volunteering/41 Sea rescue")
                .join(near_miss)
                .join("x.md");
            assert!(
                matches!(vault.jd_id_of(&file), Err(JdError::NoIdFolder(_))),
                "{near_miss} must not read as 41.13"
            );
        }
        assert!(matches!(
            vault.jd_id_of(Path::new("/elsewhere/41.13 Training/x.md")),
            Err(JdError::NoIdFolder(_))
        ));
    }

    #[test]
    fn jd_id_prefix_needs_an_exact_id_followed_by_space_or_end() {
        assert_eq!(id_prefix("41.13 Training"), Some("41.13"));
        assert_eq!(id_prefix("41.13"), Some("41.13"));
        assert_eq!(id_prefix("41.13Training"), None);
        assert_eq!(id_prefix("41.130 Training"), None);
        assert_eq!(id_prefix("41.1 Pilot"), None, "41.1 is not an NN.NN ID");
        assert_eq!(id_prefix(""), None);
        assert_eq!(id_prefix("41 Sea rescue"), None);
    }

    #[test]
    fn content_area_dirs_leaves_out_the_management_area() {
        let scratch = ScratchDir::new("content_areas");
        jdex_tree(scratch.path());
        let vault = Vault::new(scratch.path());

        let names: Vec<String> = vault
            .content_area_dirs()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, ["10-19 Home", "40-49 Volunteering"]);
    }

    /// The management area with an Intake, a tasks and a journal folder, a
    /// registry that gives each its role, and a root-level `Tasks/` that must
    /// not be read any more.
    const TASKS_FOLDER: &str = "00-09 System/00 Management/00.02 Tasks";

    fn roles_tree(root: &Path) {
        for dir in [
            "00-09 System/00 Management/00.01 Intake/Raw",
            TASKS_FOLDER,
            "00-09 System/00 Management/00.03 Journal",
            "Tasks",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(
            root.join(REGISTRY_FILE),
            r#"{"entries":[
                {"jd_id":"00.01","label":"Intake","state":"management","role":"intake"},
                {"jd_id":"00.02","label":"Tasks","state":"management","role":"tasks"},
                {"jd_id":"00.03","label":"Journal","state":"management","role":"journal"}
            ]}"#,
        )
        .unwrap();
    }

    #[test]
    fn role_dir_resolves_each_role_to_its_marked_id_folder() {
        let scratch = ScratchDir::new("role_dir");
        roles_tree(scratch.path());
        let vault = Vault::new(scratch.path());
        let management = scratch.path().join("00-09 System/00 Management");

        assert_eq!(
            vault.role_dir(Role::Intake).unwrap(),
            management.join("00.01 Intake")
        );
        assert_eq!(vault.tasks().unwrap(), management.join("00.02 Tasks"));
        assert_eq!(
            vault.daily_note("2026-12-06").unwrap(),
            management.join("00.03 Journal/2026-12-06.md")
        );
        assert_eq!(
            vault.raw_inbox().unwrap(),
            management.join("00.01 Intake/Raw")
        );
        assert_eq!(
            vault.triage_patterns_path().unwrap(),
            management.join("00.01 Intake/triage-patterns.json")
        );
    }

    #[test]
    fn role_dir_reports_a_missing_registry_with_its_path() {
        let scratch = ScratchDir::new("role_no_registry");
        roles_tree(scratch.path());
        fs::remove_file(scratch.path().join(REGISTRY_FILE)).unwrap();

        let err = Vault::new(scratch.path()).tasks().unwrap_err();

        assert!(matches!(err, RoleError::Registry { .. }), "{err}");
        assert!(err.to_string().contains(REGISTRY_FILE), "{err}");
    }

    #[test]
    fn role_dir_reports_an_unassigned_role_instead_of_a_fallback() {
        let scratch = ScratchDir::new("role_unassigned");
        roles_tree(scratch.path());
        fs::write(
            scratch.path().join(REGISTRY_FILE),
            r#"{"entries":[{"jd_id":"00.01","label":"Intake","state":"management","role":"intake"}]}"#,
        )
        .unwrap();

        let err = Vault::new(scratch.path())
            .daily_note("2026-12-06")
            .unwrap_err();

        assert_eq!(
            err,
            RoleError::Unassigned {
                role: Role::Journal,
                path: scratch.path().join(REGISTRY_FILE)
            }
        );
        assert!(err.to_string().contains("`journal` role"), "{err}");
    }

    #[test]
    fn role_dir_reports_a_holder_whose_folder_is_missing() {
        let scratch = ScratchDir::new("role_folder");
        roles_tree(scratch.path());
        fs::remove_dir(scratch.path().join(TASKS_FOLDER)).unwrap();

        let err = Vault::new(scratch.path()).tasks().unwrap_err();

        assert!(
            matches!(err, RoleError::Folder { role: Role::Tasks, ref id, source: JdError::NotFound(_) } if id == "00.02"),
            "{err}"
        );
    }

    #[test]
    fn triage_patterns_refuse_to_overwrite_a_file_that_does_not_parse() {
        let scratch = ScratchDir::new("triage_corrupt");
        roles_tree(scratch.path());
        let vault = Vault::new(scratch.path());
        let path = vault.triage_patterns_path().unwrap();
        let damaged = "[{\"source\": \"gmail\", \"keywords\": [";
        fs::write(&path, damaged).unwrap();

        let err = load_triage_patterns(&vault).unwrap_err();
        assert!(err.to_string().contains("triage-patterns.json"), "{err}");

        let pattern = TriagePattern {
            source: "gmail".to_string(),
            keywords: vec!["invoice".to_string()],
            column: "today".to_string(),
            hits: 1,
            misses: 0,
            last_updated: "2026-12-06".to_string(),
        };
        assert!(save_triage_patterns(&vault, &[pattern]).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), damaged);
    }

    #[test]
    fn triage_patterns_survive_reruns_and_a_missing_file_loads_empty() {
        let scratch = ScratchDir::new("triage_rerun");
        roles_tree(scratch.path());
        let vault = Vault::new(scratch.path());
        assert!(load_triage_patterns(&vault).unwrap().is_empty());

        let pattern = TriagePattern {
            source: "gmail".to_string(),
            keywords: vec!["invoice".to_string()],
            column: "today".to_string(),
            hits: 2,
            misses: 1,
            last_updated: "2026-12-06".to_string(),
        };
        save_triage_patterns(&vault, std::slice::from_ref(&pattern)).unwrap();
        save_triage_patterns(&vault, std::slice::from_ref(&pattern)).unwrap();

        let loaded = load_triage_patterns(&vault).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].source, "gmail");
        assert_eq!(loaded[0].keywords, ["invoice"]);
        assert_eq!((loaded[0].hits, loaded[0].misses), (2, 1));
    }

    #[test]
    fn triage_patterns_treat_an_empty_file_as_damaged_and_read_crlf_files() {
        let scratch = ScratchDir::new("triage_edges");
        roles_tree(scratch.path());
        let vault = Vault::new(scratch.path());
        let path = vault.triage_patterns_path().unwrap();

        fs::write(&path, "").unwrap();
        assert!(load_triage_patterns(&vault).is_err());
        assert!(save_triage_patterns(&vault, &[]).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "");

        let crlf = "[\r\n  {\"source\": \"gmail\", \"keywords\": [\"invoice\"], \"column\": \"today\",\r\n   \"hits\": 1, \"misses\": 0, \"last_updated\": \"2026-12-06\"}\r\n]\r\n";
        fs::write(&path, crlf).unwrap();
        let loaded = load_triage_patterns(&vault).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].keywords, ["invoice"]);
    }

    #[test]
    fn registry_roles_reject_two_holders_of_one_role() {
        let two = r#"{"entries":[
            {"jd_id":"00.02","label":"Tasks","state":"management","role":"tasks"},
            {"jd_id":"00.04","label":"More tasks","state":"approved","role":"tasks"}
        ]}"#;
        let err = parse_roles(two).unwrap_err();
        assert!(err.contains("`tasks` role is on both"), "{err}");
    }

    #[test]
    fn registry_roles_reject_an_id_outside_the_management_area() {
        let outside = r#"{"entries":[{"jd_id":"41.13","label":"Training","state":"approved","role":"journal"}]}"#;
        let err = parse_roles(outside).unwrap_err();
        assert!(err.contains("management JD ID 00-09, not 41.13"), "{err}");
    }

    #[test]
    fn registry_roles_reject_an_unknown_role_name() {
        let unknown = r#"{"entries":[{"jd_id":"00.02","label":"Tasks","state":"management","role":"Tasks"}]}"#;
        assert!(parse_roles(unknown)
            .unwrap_err()
            .contains("unknown role `Tasks`"));
    }

    #[test]
    fn registry_roles_count_only_approved_or_management_holders() {
        let proposed = r#"{"entries":[
            {"jd_id":"00.02","label":"Tasks","state":"proposed","role":"tasks"},
            {"jd_id":"00.04","label":"Tasks","state":"approved","role":"tasks"}
        ]}"#;
        let holders = parse_roles(proposed).unwrap();
        assert_eq!(holders.get(&Role::Tasks).map(String::as_str), Some("00.04"));
    }

    #[test]
    fn registry_roles_ignore_look_alike_keys_and_accept_crlf() {
        let text = "{\r\n  \"entries\": [\r\n    {\"jd_id\": \"00.03\", \"label\": \"Journal\",\r\n     \"state\": \"management\", \"roles\": \"journal\", \"role_note\": \"x\"}\r\n  ]\r\n}";
        assert!(
            parse_roles(text).unwrap().is_empty(),
            "`roles` is not `role`"
        );
    }

    #[test]
    fn registry_roles_reject_empty_and_entryless_input() {
        assert!(parse_roles("").is_err());
        assert!(parse_roles("{\"other\": []}").is_err());
    }

    #[test]
    fn approved_ids_keep_only_approved_entries_in_registry_order() {
        let text = r#"{"entries":[
            {"jd_id":"41.13","label":"Training","state":"approved"},
            {"jd_id":"41.14","label":"Pilot","state":"proposed"},
            {"jd_id":"00.01","label":"Intake","state":"management","role":"intake"},
            {"jd_id":"42.01","label":"Other","state":"approved-later"},
            {"jd_id":"42.02","label":"Last","state":"approved"}
        ]}"#;
        assert_eq!(parse_approved(text).unwrap(), ["41.13", "42.02"]);
    }

    #[test]
    fn approved_ids_accept_crlf_and_ignore_look_alike_keys() {
        let text = "{\r\n  \"entries\": [\r\n    {\"jd_id\": \"41.13\", \"jd_id_note\": \"41.99\",\r\n     \"state\": \"approved\", \"state_note\": \"proposed\"}\r\n  ]\r\n}";
        assert_eq!(parse_approved(text).unwrap(), ["41.13"]);
    }

    #[test]
    fn approved_ids_reject_empty_entryless_and_malformed_input() {
        assert!(parse_approved("").is_err());
        assert!(parse_approved("{\"other\": []}").is_err());
        assert!(parse_approved(r#"{"entries":[{"jd_id":"41.1","state":"approved"}]}"#).is_err());
    }

    #[test]
    fn approved_ids_without_a_registry_file_is_an_error() {
        let scratch = ScratchDir::new("approved_no_registry");
        let error = Vault::new(scratch.path()).approved_jd_ids().unwrap_err();
        assert!(matches!(error, RoleError::Registry { .. }));
    }

    #[test]
    fn walk_md_skips_kanban_and_underscore_files_everywhere() {
        let scratch = ScratchDir::new("walk_rule");
        let tasks = scratch.path().join("Tasks");
        fs::create_dir_all(tasks.join("sub")).unwrap();
        for file in [
            "a.md",
            "Kanban Board.md",
            "_template.md",
            "sub/b.md",
            "sub/Kanban x.md",
            "sub/_state.md",
            "c.txt",
        ] {
            fs::write(tasks.join(file), "x").unwrap();
        }
        let vault = Vault::new(scratch.path());

        let mut found: Vec<PathBuf> = vault
            .walk_md(&tasks)
            .iter()
            .map(|p| p.strip_prefix(&tasks).unwrap().to_path_buf())
            .collect();
        found.sort();
        assert_eq!(found, [PathBuf::from("a.md"), PathBuf::from("sub/b.md")]);
    }
}

#[must_use]
pub fn load_feeds(vault: &Vault) -> Vec<Feed> {
    let dir = vault.feeds();
    let Ok(entries) = fs::read_dir(&dir) else {
        return vec![];
    };
    let mut feeds: Vec<Feed> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
        .filter_map(|e| {
            let content = fs::read_to_string(e.path()).ok()?;
            let (source, fetched, body) = parse_feed_frontmatter(&content);
            Some(Feed {
                source,
                fetched,
                body,
            })
        })
        .collect();
    feeds.sort_by(|a, b| b.fetched.cmp(&a.fetched));
    feeds
}

/// People from waiting items, task `waiting_for` links and `People/` files.
///
/// # Errors
/// Returns [`RoleError`] when the `tasks` role has no usable folder.
pub fn load_people(vault: &Vault) -> Result<Vec<Person>, RoleError> {
    let tasks_dir = vault.tasks()?;
    let mut people: std::collections::HashMap<String, Person> = std::collections::HashMap::new();

    for w in load_waiting(vault) {
        let name = w.person.trim().to_string();
        if name.is_empty() {
            continue;
        }
        let entry = people.entry(name.clone()).or_insert_with(|| Person {
            name: name.clone(),
            has_file: false,
            waiting_on: vec![],
            tasks: vec![],
            identifiers: vec![],
        });
        entry.waiting_on.push(w.item);
    }

    if let Ok(entries) = fs::read_dir(&tasks_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "md") {
                if let Ok(content) = fs::read_to_string(&path) {
                    let title = note::value(&content, "title").unwrap_or_default();
                    if let Some(name) = note::value(&content, "waiting_for") {
                        let name = name.replace("[[People/", "").replace("]]", "");
                        if !name.is_empty() {
                            let entry = people.entry(name.clone()).or_insert_with(|| Person {
                                name: name.clone(),
                                has_file: false,
                                waiting_on: vec![],
                                tasks: vec![],
                                identifiers: vec![],
                            });
                            entry.tasks.push(title);
                        }
                    }
                }
            }
        }
    }

    let people_dir = vault.people();
    if let Ok(entries) = fs::read_dir(&people_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "md") {
                let name = path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                if name == "Me" {
                    continue;
                }
                let person = people.entry(name.clone()).or_insert_with(|| Person {
                    name: name.clone(),
                    has_file: false,
                    waiting_on: vec![],
                    tasks: vec![],
                    identifiers: vec![],
                });
                person.has_file = true;
                if let Ok(content) = fs::read_to_string(&path) {
                    for key in ["gitlab", "slack", "linear", "email", "slack_id"] {
                        if let Some(val) = note::value(&content, key).filter(|v| !v.is_empty()) {
                            person.identifiers.push((key.to_string(), val));
                        }
                    }
                }
            }
        }
    }

    let mut result: Vec<Person> = people.into_values().collect();
    result.sort_by(|a, b| {
        b.waiting_on
            .len()
            .cmp(&a.waiting_on.len())
            .then(a.name.cmp(&b.name))
    });
    Ok(result)
}

fn parse_feed_frontmatter(content: &str) -> (String, String, String) {
    let source = note::value(content, "source").unwrap_or_default();
    let fetched = note::value(content, "fetched").unwrap_or_default();
    let body = note::body(content).unwrap_or(content).to_string();
    (source, fetched, body)
}

// --- Triage Patterns ---

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TriagePattern {
    pub source: String,
    pub keywords: Vec<String>,
    pub column: String,
    pub hits: u32,
    pub misses: u32,
    pub last_updated: String,
}

/// Read the triage patterns file. A missing file means none saved yet; a file
/// that exists but cannot be read or parsed is an error, never an empty list.
fn read_triage_patterns(path: &Path) -> Result<Vec<TriagePattern>, RoleError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(RoleError::TriagePatterns {
                path: path.to_path_buf(),
                reason: format!("cannot read it: {e}"),
            })
        }
    };
    serde_json::from_str(&text).map_err(|e| RoleError::TriagePatterns {
        path: path.to_path_buf(),
        reason: format!("not a triage patterns list: {e}"),
    })
}

/// The saved triage patterns. A missing file means none saved yet.
///
/// # Errors
/// Returns [`RoleError`] when the `intake` role has no usable folder, or when
/// the triage patterns file exists but cannot be read or parsed.
pub fn load_triage_patterns(vault: &Vault) -> Result<Vec<TriagePattern>, RoleError> {
    read_triage_patterns(&vault.triage_patterns_path()?)
}

/// Save the triage patterns into the `intake` folder.
///
/// # Errors
/// Returns [`RoleError`] when the `intake` role has no usable folder, when the
/// existing triage patterns file cannot be loaded (it is left unchanged), or
/// when the new file cannot be written.
pub fn save_triage_patterns(vault: &Vault, patterns: &[TriagePattern]) -> Result<(), RoleError> {
    let path = vault.triage_patterns_path()?;
    read_triage_patterns(&path)?;
    let json = serde_json::to_string_pretty(patterns).map_err(|e| RoleError::TriagePatterns {
        path: path.clone(),
        reason: format!("cannot encode the patterns: {e}"),
    })?;
    fs::write(&path, json).map_err(|e| RoleError::TriagePatterns {
        path,
        reason: format!("cannot write it: {e}"),
    })
}
