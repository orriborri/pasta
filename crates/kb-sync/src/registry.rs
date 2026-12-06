//! The source registry: the sources that run through the [`Fetcher`] interface.
//! Each one is built here from config, so fetchers never read the global config.

use kb_core::Record;
use kb_fetchers::fetcher::Fetcher;
use kb_fetchers::git::GitFetcher;
use kb_fetchers::vault::VaultFetcher;
use pasta_common::config::AppConfig;
use pasta_common::vault::Vault;

/// Formats the records of one source as the body of its `.feeds/` file.
pub type FeedFormatter = fn(&[&Record]) -> String;

/// One registered source: its name, its fetcher and, when it has one, its feed formatter.
pub struct SourceEntry {
    pub name: &'static str,
    pub fetcher: Box<dyn Fetcher>,
    pub feed: Option<FeedFormatter>,
}

/// The registered sources, looked up by name.
#[derive(Default)]
pub struct SourceRegistry {
    entries: Vec<SourceEntry>,
}

impl SourceRegistry {
    #[must_use]
    pub const fn new(entries: Vec<SourceEntry>) -> Self {
        Self { entries }
    }

    /// The registry for the sources migrated so far, built from `config` and `vault`.
    #[must_use]
    pub fn from_config(config: &AppConfig, vault: Vault) -> Self {
        let repos = config.repos.iter().map(|r| r.path.clone()).collect();
        Self::new(vec![
            SourceEntry {
                name: "git",
                fetcher: Box::new(GitFetcher::new(repos)),
                feed: None,
            },
            SourceEntry {
                name: "vault",
                fetcher: Box::new(VaultFetcher::new(vault)),
                feed: None,
            },
        ])
    }

    /// The entry registered under `name`, if any.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SourceEntry> {
        self.entries.iter().find(|entry| entry.name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_core::SyncState;
    use pasta_common::config::RepoEntry;
    use std::process::Command;

    /// A repository with one commit, so a `git` entry built from a config that
    /// names it must return that commit's record.
    #[tokio::test]
    async fn git_entry_reads_the_repos_its_config_names() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let run = |args: &[&str]| {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success());
        };
        run(&["init", "-q"]);
        run(&[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "registry commit",
        ]);
        let config = AppConfig {
            repos: vec![RepoEntry {
                path: repo.to_string_lossy().into_owned(),
                include: vec![],
            }],
            ..AppConfig::default()
        };
        let registry = SourceRegistry::from_config(&config, Vault::new(dir.path().join("vault")));
        let state = SyncState::open(&kb_core::KbConfig {
            data_dir: dir.path().join("kb"),
        })
        .unwrap();

        let entry = registry.get("git").expect("git is registered");
        let records = entry.fetcher.fetch(&state).await.unwrap();

        assert_eq!(records.len(), 1);
        assert!(records[0].title.contains("registry commit"));
    }

    #[test]
    fn unmigrated_names_are_not_in_the_registry() {
        let registry = SourceRegistry::from_config(&AppConfig::default(), Vault::new("/unused"));

        assert!(registry.get("slack").is_none());
        assert!(registry.get("gmail").is_none());
    }
}
