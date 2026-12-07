//! The source registry: every source runs through the [`Fetcher`] interface.
//!
//! Each source is built here from config, so fetchers never read the global
//! config. Each entry also says which sources `kb sync` runs by default, which
//! the scheduler runs, and how its `.feeds/` file is formatted.

use kb_core::Record;
use kb_fetchers::assistant::AssistantFetcher;
use kb_fetchers::calendar::CalendarFetcher;
use kb_fetchers::fetcher::Fetcher;
use kb_fetchers::files::{FilesFetcher, MarkItDown};
use kb_fetchers::gdocs::GdocsFetcher;
use kb_fetchers::git::GitFetcher;
use kb_fetchers::gitlab::GitLabFetcher;
use kb_fetchers::gmail::{GmailFetcher, GmailReplay, GmailSettings};
use kb_fetchers::linear::LinearFetcher;
use kb_fetchers::slack::SlackFetcher;
use kb_fetchers::vault::VaultFetcher;
use pasta_common::config::{AppConfig, GogConfig};
use pasta_common::vault::Vault;
use std::path::PathBuf;

/// Formats the records of one source as the body of its `.feeds/` file.
pub type FeedFormatter = fn(&[&Record]) -> String;

/// One registered source: its name, its fetcher and the roles it plays.
pub struct SourceEntry {
    pub name: &'static str,
    pub fetcher: Box<dyn Fetcher>,
    /// Formats this source's `.feeds/` file, when it has one.
    pub feed: Option<FeedFormatter>,
    /// Synced by `kb sync` with no arguments, and by backfill.
    pub default: bool,
    /// Synced by the scheduled fetch cycle.
    pub scheduled: bool,
    /// Reads data kept locally, with no provider calls. Run alone, it indexes
    /// without writing vault metadata.
    pub replay: bool,
}

impl SourceEntry {
    #[must_use]
    pub fn new(name: &'static str, fetcher: impl Fetcher + 'static) -> Self {
        Self {
            name,
            fetcher: Box::new(fetcher),
            feed: None,
            default: false,
            scheduled: false,
            replay: false,
        }
    }

    #[must_use]
    pub fn with_feed(mut self, feed: FeedFormatter) -> Self {
        self.feed = Some(feed);
        self
    }

    #[must_use]
    pub const fn default_sync(mut self) -> Self {
        self.default = true;
        self
    }

    #[must_use]
    pub const fn scheduled(mut self) -> Self {
        self.scheduled = true;
        self
    }

    #[must_use]
    pub const fn replay(mut self) -> Self {
        self.replay = true;
        self
    }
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

    /// Every source, built from `config` and `vault`. `lookback_days` is the
    /// window for sources that have no cursor yet.
    #[must_use]
    pub fn from_config(config: &AppConfig, vault: Vault, lookback_days: i64) -> Self {
        Self::build(config, vault, lookback_days, gmail_settings(&config.gog))
    }

    fn build(config: &AppConfig, vault: Vault, lookback_days: i64, gmail: GmailSettings) -> Self {
        let repos = config.repos.iter().map(|r| r.path.clone()).collect();
        let assistant_store = std::env::var_os("PASTA_ASSISTANT_DATABASE").map(PathBuf::from);
        Self::new(vec![
            SourceEntry::new(
                "slack",
                SlackFetcher::new().with_lookback_days(lookback_days),
            )
            .with_feed(crate::format_slack_feed)
            .default_sync()
            .scheduled(),
            SourceEntry::new("gmail", GmailFetcher::new(gmail.clone()))
                .with_feed(crate::format_gmail_feed)
                .default_sync()
                .scheduled(),
            SourceEntry::new("linear", LinearFetcher::new())
                .with_feed(crate::format_linear_feed)
                .default_sync()
                .scheduled(),
            SourceEntry::new("gitlab", GitLabFetcher::new(&config.binaries.glab))
                .with_feed(crate::format_gitlab_feed)
                .default_sync()
                .scheduled(),
            SourceEntry::new("git", GitFetcher::new(repos)).default_sync(),
            SourceEntry::new("vault", VaultFetcher::new(vault))
                .default_sync()
                .scheduled(),
            SourceEntry::new(
                "calendar",
                CalendarFetcher::new().with_calendar_ids(config.gog.calendar_ids.clone()),
            )
            .with_feed(crate::format_calendar_feed)
            .default_sync()
            .scheduled(),
            SourceEntry::new("gdocs", GdocsFetcher::new()).default_sync(),
            SourceEntry::new("assistant", AssistantFetcher::new(assistant_store))
                .default_sync()
                .replay(),
            SourceEntry::new("gmail-evidence", GmailReplay::new(gmail)).replay(),
            SourceEntry::new("files", files_fetcher(&config.files)),
        ])
    }

    /// The entry registered under `name`, if any.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SourceEntry> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    /// The names of the entries that match `role`, in registry order.
    #[must_use]
    pub fn names(&self, role: impl Fn(&SourceEntry) -> bool) -> Vec<&'static str> {
        self.entries
            .iter()
            .filter(|entry| role(entry))
            .map(|entry| entry.name)
            .collect()
    }

    /// The entries that have a feed formatter, in registry order.
    pub fn feeds(&self) -> impl Iterator<Item = &SourceEntry> {
        self.entries.iter().filter(|entry| entry.feed.is_some())
    }
}

/// The Gmail settings from `[gog]`. The executable is the PATH command `gog`.
fn gmail_settings(gog: &GogConfig) -> GmailSettings {
    GmailSettings {
        account: gog.account.clone(),
        evidence_dir: gog.gmail_evidence_dir.clone(),
        home: gog.home.clone(),
        keyring_backend: gog.keyring_backend.clone(),
        keyring_password: gog.keyring_password.clone(),
        ..GmailSettings::default()
    }
}

/// The `files` fetcher from `[files]`. An empty `markitdown` uses the PATH
/// command, and `max_bytes` of zero means no size limit.
fn files_fetcher(settings: &pasta_common::config::FilesConfig) -> FilesFetcher {
    let command = if settings.markitdown.is_empty() {
        "markitdown"
    } else {
        settings.markitdown.as_str()
    };
    let max_bytes = (settings.max_bytes > 0).then_some(settings.max_bytes);
    FilesFetcher::new(&settings.root, MarkItDown::new(command), max_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_core::SyncState;
    use pasta_common::config::{FilesConfig, RepoEntry};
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
        let registry =
            SourceRegistry::from_config(&config, Vault::new(dir.path().join("vault")), 30);
        let state = SyncState::open(&kb_core::KbConfig {
            data_dir: dir.path().join("kb"),
        })
        .unwrap();

        let entry = registry.get("git").expect("git is registered");
        let records = entry.fetcher.fetch(&state).await.unwrap();

        assert_eq!(records.len(), 1);
        assert!(records[0].title.contains("registry commit"));
    }

    fn all_sources() -> SourceRegistry {
        SourceRegistry::from_config(&AppConfig::default(), Vault::new("/unused"), 30)
    }

    /// A `gog` stand-in for the Gmail source. It answers one search and one full
    /// get with canned JSON, and it refuses any call for another account or
    /// command, so a fetch that reads the wrong config fails here.
    #[cfg(unix)]
    const GOG_STAND_IN: &str = r#"#!/bin/sh
case "$*" in
  *--account=owner@example.com*) ;;
  *) echo "unexpected account: $*" >&2; exit 1 ;;
esac
case "$*" in
  *"gmail messages search"*)
    echo '{"messages":[{"id":"a1","labels":["INBOX"]}]}' ;;
  *"gmail get"*)
    echo '{"message":{"id":"a1","threadId":"t1","internalDate":"1793012400000","labelIds":["INBOX"],"payload":{"mimeType":"text/plain","headers":[],"body":{"size":0}}},"headers":{"from":"Alice <alice@example.com>","subject":"Hello"},"body":"hi"}' ;;
  *) echo "unexpected call: $*" >&2; exit 1 ;;
esac
"#;

    /// The gmail entry, built from `[gog]` in a test config, fetches through the
    /// configured account and writes its evidence to the configured directory.
    #[cfg(unix)]
    #[tokio::test]
    async fn gmail_entry_fetches_with_the_account_and_evidence_dir_from_config() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let evidence = dir.path().join("originals");
        let script = dir.path().join("gog");
        std::fs::write(&script, GOG_STAND_IN).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = AppConfig {
            gog: GogConfig {
                account: "owner@example.com".into(),
                gmail_evidence_dir: evidence.to_string_lossy().into_owned(),
                ..GogConfig::default()
            },
            ..AppConfig::default()
        };
        let mut gmail = gmail_settings(&config.gog);
        gmail.executable = script;
        let registry =
            SourceRegistry::build(&config, Vault::new(dir.path().join("vault")), 30, gmail);
        let state = SyncState::open(&kb_core::KbConfig {
            data_dir: dir.path().join("kb"),
        })
        .unwrap();

        let entry = registry.get("gmail").expect("gmail is registered");
        let records = entry.fetcher.fetch(&state).await.unwrap();

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].title, "Hello");
        assert_eq!(
            std::fs::read_dir(evidence.join("messages"))
                .unwrap()
                .count(),
            1,
            "the manifest is written under the configured evidence directory"
        );
    }

    /// `kb sync` with no arguments must keep the set and order it always synced.
    #[test]
    fn default_sources_are_the_set_kb_sync_always_synced() {
        assert_eq!(
            all_sources().names(|e| e.default),
            [
                "slack",
                "gmail",
                "linear",
                "gitlab",
                "git",
                "vault",
                "calendar",
                "gdocs",
                "assistant"
            ]
        );
    }

    #[test]
    fn scheduled_fetch_cycle_is_the_six_sources_the_scheduler_runs() {
        let mut scheduled = all_sources().names(|e| e.scheduled);
        scheduled.sort_unstable();
        assert_eq!(
            scheduled,
            ["calendar", "gitlab", "gmail", "linear", "slack", "vault"]
        );
    }

    /// The scheduler's config names (`pasta_common::data::FETCH_GROUP_NAMES`) live
    /// below kb-sync, so this test keeps them equal to the registry's fetch cycle.
    #[test]
    fn scheduler_config_names_match_the_registry_fetch_cycle() {
        let mut config_names = pasta_common::data::FETCH_GROUP_NAMES.to_vec();
        config_names.sort_unstable();
        let mut scheduled = all_sources().names(|e| e.scheduled);
        scheduled.sort_unstable();
        assert_eq!(config_names, scheduled);
    }

    /// `files` runs only when asked by name: it is not in the default or the
    /// scheduled set, so an unconfigured NAS root never runs on its own.
    #[test]
    fn files_source_is_registered_but_not_swept_into_default_runs() {
        let registry = all_sources();
        let entry = registry.get("files").expect("files is registered");
        assert!(!entry.default);
        assert!(!entry.scheduled);
        assert!(!entry.replay);
        assert!(entry.feed.is_none());
    }

    #[tokio::test]
    async fn files_fetcher_reads_its_root_from_config() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("nas");
        std::fs::create_dir(&root).unwrap();
        let config = AppConfig {
            files: FilesConfig {
                root: root.to_string_lossy().into_owned(),
                ..FilesConfig::default()
            },
            ..AppConfig::default()
        };
        let registry =
            SourceRegistry::from_config(&config, Vault::new(dir.path().join("vault")), 30);
        let state = SyncState::open(&kb_core::KbConfig {
            data_dir: dir.path().join("kb"),
        })
        .unwrap();

        // The root holds no JDex registry, so the fetch fails, which shows the
        // configured root was used rather than skipped.
        let entry = registry.get("files").expect("files is registered");
        assert!(entry.fetcher.fetch(&state).await.is_err());
    }

    #[test]
    fn replay_sources_read_only_retained_local_data() {
        assert_eq!(
            all_sources().names(|e| e.replay),
            ["assistant", "gmail-evidence"]
        );
    }

    #[test]
    fn feed_formatters_are_registered_for_the_five_feed_sources() {
        let registry = all_sources();
        let with_feed = registry.names(|e| e.feed.is_some());
        assert_eq!(
            with_feed,
            ["slack", "gmail", "linear", "gitlab", "calendar"]
        );
    }

    #[test]
    fn every_registered_name_is_unique() {
        let registry = all_sources();
        let mut names = registry.names(|_| true);
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total);
    }
}
