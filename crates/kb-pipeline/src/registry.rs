use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use pasta_common::note;

/// In-memory registry loaded from People/ and Projects/ vault directories.
/// Provides lookup for identity resolution and project mapping.
pub struct EntityRegistry {
    /// identifier (lowercase) → canonical person name
    pub people: HashMap<String, String>,
    /// project name (lowercase) → `ProjectEntry`
    pub projects: HashMap<String, ProjectEntry>,
}

#[derive(Debug, Clone)]
pub struct ProjectEntry {
    pub name: String,
    pub linear_prefix: Option<String>,
    pub gitlab_repos: Vec<String>,
    pub slack_channels: Vec<String>,
}

impl EntityRegistry {
    #[must_use]
    pub fn load(vault_path: &str) -> Self {
        let vault = PathBuf::from(vault_path);
        let people = load_people(&vault.join("People"));
        let projects = load_projects(&vault.join("1. Projects"));
        Self { people, projects }
    }

    /// Resolve an author identifier to a canonical name.
    #[must_use]
    pub fn resolve_person(&self, id: &str) -> Option<&str> {
        self.people
            .get(&id.to_lowercase())
            .map(std::string::String::as_str)
    }

    /// Find which project a Linear issue prefix belongs to.
    #[must_use]
    pub fn project_for_linear(&self, prefix: &str) -> Option<&str> {
        self.projects
            .values()
            .find(|p| p.linear_prefix.as_deref() == Some(prefix))
            .map(|p| p.name.as_str())
    }

    /// Find which project a GitLab repo belongs to.
    #[must_use]
    pub fn project_for_repo(&self, repo: &str) -> Option<&str> {
        let repo_lower = repo.to_lowercase();
        self.projects
            .values()
            .find(|p| {
                p.gitlab_repos
                    .iter()
                    .any(|r| r.to_lowercase() == repo_lower)
            })
            .map(|p| p.name.as_str())
    }

    /// Find which project a Slack channel belongs to.
    #[must_use]
    pub fn project_for_channel(&self, channel: &str) -> Option<&str> {
        let ch_lower = channel.to_lowercase();
        self.projects
            .values()
            .find(|p| {
                p.slack_channels
                    .iter()
                    .any(|c| c.to_lowercase() == ch_lower)
            })
            .map(|p| p.name.as_str())
    }
}

fn load_people(dir: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if !dir.exists() {
        return map;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "md") {
            let name = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };

            for key in ["slack_id", "slack", "email", "gitlab", "linear"] {
                if let Some(val) = note::value(&content, key) {
                    let val = val.trim_matches('\'');
                    if !val.is_empty() {
                        map.insert(val.to_lowercase(), name.clone());
                    }
                }
            }
            // Always map the name itself
            map.insert(name.to_lowercase(), name.clone());
        }
    }
    map
}

fn load_projects(dir: &Path) -> HashMap<String, ProjectEntry> {
    let mut map = HashMap::new();
    if !dir.exists() {
        return map;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "md") {
            let name = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };

            let mut proj = ProjectEntry {
                name: name.clone(),
                linear_prefix: None,
                gitlab_repos: vec![],
                slack_channels: vec![],
            };

            let field = |key: &str| {
                note::value(&content, key)
                    .map(|v| v.trim_matches('\'').to_string())
                    .filter(|v| !v.is_empty())
            };
            proj.linear_prefix = field("linear_prefix");
            if let Some(v) = field("gitlab_repos") {
                proj.gitlab_repos = parse_list(&v);
            }
            if let Some(v) = field("slack_channels") {
                proj.slack_channels = parse_list(&v);
            }

            map.insert(name.to_lowercase(), proj);
        }
    }
    map
}

fn parse_list(val: &str) -> Vec<String> {
    val.trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}
