use anyhow::Result;
use chrono::{DateTime, Utc};
use kb_core::{Kind, Record, Source};
use pasta_common::vault::Vault;
use std::fs;
use std::path::Path;
use tracing::info;

pub struct VaultFetcher {
    vault: Vault,
}

impl VaultFetcher {
    #[must_use]
    pub const fn new(vault: Vault) -> Self {
        Self { vault }
    }

    /// Read Tasks/, People/, the raw inbox and the content areas into Records.
    ///
    /// # Errors
    /// Returns error if directory reading fails.
    pub fn fetch(&self) -> Result<Vec<Record>> {
        let mut records = Vec::new();

        // Tasks
        let tasks_dir = self.vault.tasks();
        if tasks_dir.exists() {
            for path in self.vault.walk_md(&tasks_dir) {
                if let Some(r) = self.file_to_record(&path, "task") {
                    records.push(r);
                }
            }
        }

        // People
        let people_dir = self.vault.people();
        if people_dir.exists() {
            for path in self.vault.walk_md(&people_dir) {
                if let Some(r) = self.file_to_record(&path, "person") {
                    records.push(r);
                }
            }
        }

        // Raw personal inbox: append-only captures from external agents. It sits
        // in the Intake, so it is unavailable until the Intake JD ID is approved.
        if let Some(raw_inbox_dir) = self.vault.raw_inbox() {
            if raw_inbox_dir.exists() {
                for path in self.vault.walk_md(&raw_inbox_dir) {
                    if let Some(r) = self.file_to_record(&path, "raw-inbox") {
                        records.push(r);
                    }
                }
            }
        }

        // Content areas (every JD area except the management area 00-09).
        for dir in self.vault.content_area_dirs() {
            for path in self.vault.walk_md(&dir) {
                if let Some(r) = self.file_to_record(&path, "area") {
                    records.push(r);
                }
            }
        }

        info!(total = records.len(), "vault fetch complete");
        Ok(records)
    }

    fn file_to_record(&self, path: &Path, tag: &str) -> Option<Record> {
        let content = fs::read_to_string(path).ok()?;
        if content.trim().is_empty() || pasta_common::note::has_value(&content, "llm_wiki", "1") {
            return None;
        }

        let stem = path.file_stem()?.to_string_lossy().to_string();
        // Use the relative path, not the basename: separate folders can contain
        // identically named notes. Retain readable IDs without slug collisions.
        let relative = path
            .strip_prefix(self.vault.root())
            .ok()?
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        // Citation IDs must not contain whitespace or Markdown delimiters.
        let encoded: String = relative
            .bytes()
            .map(|byte| {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.') {
                    char::from(byte).to_string()
                } else {
                    format!("%{byte:02X}")
                }
            })
            .collect();
        let id = Record::make_id(Source::Vault, &encoded);

        let modified = fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .map_or_else(Utc::now, DateTime::<Utc>::from);

        Some(Record {
            id,
            source: Source::Vault,
            kind: Kind::Doc,
            title: stem,
            content,
            author: String::new(),
            participants: vec![],
            created_at: modified,
            updated_at: modified,
            url: path.to_string_lossy().to_string(),
            thread_id: tag.to_string(),
            entities: vec![],
            tags: vec![tag.to_string()],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_vault() -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "pasta-vault-fetcher-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn generated_pages_are_excluded_inside_jd_areas() {
        let dir = temp_vault();
        for folder in [
            "40-49 Volunteering/41 Sea rescue/41.13 Training",
            "10-19 Home/11 Garden/11.02 Plants",
        ] {
            let root = dir.join(folder);
            fs::create_dir_all(&root).unwrap();
            fs::write(
                root.join("generated.md"),
                "---\nllm_wiki: 1\n---\nDerived prose",
            )
            .unwrap();
            fs::write(
                root.join("manual.md"),
                "---\nstatus: active\n---\nOriginal note\nllm_wiki: 1",
            )
            .unwrap();
        }
        let records = VaultFetcher::new(Vault::new(&dir)).fetch().unwrap();
        assert_eq!(records.len(), 2);
        assert!(records.iter().all(|r| r.title == "manual"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn kanban_and_underscore_files_are_not_indexed() {
        let dir = temp_vault();
        let tasks = dir.join("Tasks");
        fs::create_dir_all(&tasks).unwrap();
        fs::write(tasks.join("real.md"), "A real task").unwrap();
        fs::write(tasks.join("Kanban Board.md"), "board").unwrap();
        fs::write(tasks.join("_template.md"), "template").unwrap();
        let area = dir.join("40-49 Volunteering/41 Sea rescue/41.13 Training");
        fs::create_dir_all(&area).unwrap();
        fs::write(area.join("Kanban.md"), "board").unwrap();
        fs::write(area.join("_state.md"), "state").unwrap();
        fs::write(area.join("session.md"), "A session").unwrap();

        let records = VaultFetcher::new(Vault::new(&dir)).fetch().unwrap();
        let mut titles: Vec<&str> = records.iter().map(|r| r.title.as_str()).collect();
        titles.sort_unstable();

        assert_eq!(titles, ["real", "session"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn management_area_files_are_not_indexed() {
        let dir = temp_vault();
        let intake = dir.join("00-09 System/00 Management/00.01 Intake");
        fs::create_dir_all(&intake).unwrap();
        fs::write(intake.join("operational.md"), "Operational intake file.").unwrap();

        let records = VaultFetcher::new(Vault::new(&dir)).fetch().unwrap();

        assert!(
            records.is_empty(),
            "management area is operational, not content"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn same_basename_in_different_directories_has_distinct_identity() {
        let dir = temp_vault();
        std::fs::create_dir_all(dir.join("Tasks/A")).unwrap();
        std::fs::create_dir_all(dir.join("Tasks/B")).unwrap();
        std::fs::write(dir.join("Tasks/A/Test.md"), "First task").unwrap();
        std::fs::write(dir.join("Tasks/B/Test.md"), "Second task").unwrap();
        let records = VaultFetcher::new(Vault::new(&dir)).fetch().unwrap();
        assert_eq!(records.len(), 2);
        assert_ne!(records[0].id, records[1].id);
        let _ = std::fs::remove_dir_all(dir);
    }
}
