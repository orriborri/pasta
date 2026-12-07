use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

static CONFIG: OnceLock<AppConfig> = OnceLock::new();

pub fn get() -> &'static AppConfig {
    CONFIG.get_or_init(|| {
        let path = config_path();
        if !path.exists() {
            return AppConfig::default();
        }
        fs::read_to_string(&path)
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    })
}

/// Call once at startup to initialize config. Returns error message if the
/// file could not be read, parsed or created (uses defaults).
///
/// # Panics
///
/// Panics if the config path has no parent directory or the home directory cannot be found.
#[must_use]
pub fn init() -> Option<String> {
    let path = config_path();
    if !path.exists() {
        let default = generate_default_toml();
        let written =
            fs::create_dir_all(path.parent().unwrap()).and_then(|()| fs::write(&path, &default));
        publish(AppConfig::default());
        return written
            .err()
            .map(|e| format!("cannot write default config {}: {}", path.display(), e));
    }
    match fs::read_to_string(&path) {
        Ok(content) => match toml::from_str::<AppConfig>(&content) {
            Ok(cfg) => {
                publish(cfg);
                None
            }
            Err(e) => {
                let msg = format!("config parse error: {e}");
                publish(AppConfig::default());
                Some(msg)
            }
        },
        Err(e) => {
            let msg = format!("config read error: {e}");
            publish(AppConfig::default());
            Some(msg)
        }
    }
}

/// Store the loaded config. Only the first value stands: if `get` already ran,
/// its value is kept and this one is dropped.
fn publish(cfg: AppConfig) {
    let _ = CONFIG.set(cfg);
}

/// The config file Pasta reads: `$PASTA_CONFIG` when set and non-empty,
/// otherwise `~/.pasta/config.toml`.
///
/// # Panics
///
/// Panics if `PASTA_CONFIG` is unset or empty and the home directory cannot be found.
#[must_use]
pub fn config_path() -> PathBuf {
    match std::env::var_os("PASTA_CONFIG") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => dirs::home_dir().unwrap().join(".pasta/config.toml"),
    }
}

/// Resolve the kb-engine data dir from pasta config (`[kb] data_dir`).
///
/// When `data_dir` is empty, returns `KbConfig::default()` (`~/.kb`).
/// When `data_dir` is set, returns `KbConfig` with the configured path.
///
/// This is the single resolution site for the kb data dir — every consumer
/// (kb-sync, kb-cli, kb-mcp, and the backend readers/search) routes through it
/// so ingestion and search always agree on where the store lives.
#[must_use]
pub fn kb_config() -> kb_core::KbConfig {
    kb_config_for(&get().kb.data_dir)
}

/// Pure resolution of a data-dir string to a `KbConfig`. Split out from
/// [`kb_config`] so the empty-vs-configured behaviour is unit-testable without
/// the process-global config singleton (Req 5.8: a scratch `data_dir` is honoured).
fn kb_config_for(dir: &str) -> kb_core::KbConfig {
    if dir.is_empty() {
        kb_core::KbConfig::default()
    } else {
        kb_core::KbConfig {
            data_dir: std::path::PathBuf::from(dir),
        }
    }
}

#[cfg(test)]
mod kb_config_tests {
    use super::kb_config_for;

    #[test]
    fn empty_data_dir_falls_back_to_the_default() {
        assert_eq!(
            kb_config_for("").data_dir,
            kb_core::KbConfig::default().data_dir
        );
    }

    #[test]
    fn configured_scratch_data_dir_is_honoured() {
        let scratch = "/tmp/pasta-scratch-kb";
        assert_eq!(
            kb_config_for(scratch).data_dir,
            std::path::PathBuf::from(scratch)
        );
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub general: GeneralConfig,
    pub schedules: HashMap<String, NativeScheduleEntry>,
    pub repos: Vec<RepoEntry>,
    pub binaries: BinaryConfig,
    pub gog: GogConfig,
    pub kb: KbSection,
    pub embedding: kb_core::EmbeddingConfig,
    pub trello: TrelloConfig,
    pub files: FilesConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub vault_path: String,
    pub log_level: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct NativeScheduleEntry {
    pub interval_minutes: u64,
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepoEntry {
    pub path: String,
    pub include: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct BinaryConfig {
    pub glab: String,
    pub slack_api: String,
    pub linear_api: String,
    pub kiro_cli: String,
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct GogConfig {
    /// Durable Gmail originals, separate from disposable KB indexes.
    pub gmail_evidence_dir: String,
    pub account: String,
    pub credentials_file: String,
    pub keyring_backend: String,
    pub keyring_password: String,
    pub home: String,
    /// Calendar IDs to fetch events from. When empty, fetches from all
    /// calendars (`--all`). Set to e.g. `["oscar.henriksson@readpeak.com"]`
    /// to exclude delegated/subscribed calendars.
    pub calendar_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct KbSection {
    /// Permit entity/discovery note writes to the vault.
    pub write_vault_metadata: bool,
    pub data_dir: String,
    // Fetch sources are hardcoded per call site (fetch_cycle.rs / commands.rs);
    // there is no config-driven source list, so no `sources`/`sync_on_fetch` here.
    /// Email domains considered internal (auto-create People/ files for these).
    pub internal_domains: Vec<String>,
    /// Slack workspace members are considered internal if true.
    pub internal_slack: bool,
}

/// The NAS file-tree source. Files are read from `root`, which must hold the
/// `JDex` registry (`jdex-registry.json`) at its top. Only folders whose JD ID is
/// approved there are read.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct FilesConfig {
    /// The read-only `JDex` tree on the NAS. Empty disables the source.
    pub root: String,
    /// The `MarkItDown` command, run as `<markitdown> <file>`. Empty uses `markitdown` from PATH.
    pub markitdown: String,
    /// Files larger than this many bytes are listed as unsupported, not converted.
    /// Zero means no limit.
    pub max_bytes: u64,
}

impl Default for FilesConfig {
    fn default() -> Self {
        Self {
            root: String::new(),
            markitdown: "markitdown".to_string(),
            max_bytes: 0,
        }
    }
}

/// Trello board sync.
///
/// Credentials come from here or, when empty, from the
/// `TRELLO_API_KEY` / `TRELLO_TOKEN` / `TRELLO_BOARD_ID` environment variables —
/// prefer the env vars, since `config.toml` is plaintext on disk.
#[derive(Clone, Deserialize, Default)]
#[serde(default)]
pub struct TrelloConfig {
    pub enabled: bool,
    pub api_key: String,
    pub token: String,
    /// Board id or shortLink (the segment after `/b/` in a board URL).
    pub board_id: String,
    /// Push the full task body into the card description. Off by default: task
    /// bodies contain verbatim Slack/Gmail/GitLab content.
    pub sync_description: bool,
}

/// Debug stand-in for a secret: `None` when unset, `<redacted>` otherwise.
struct Secret<'a>(&'a str);

impl fmt::Debug for Secret<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            f.write_str("None")
        } else {
            f.write_str("<redacted>")
        }
    }
}

impl fmt::Debug for GogConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GogConfig")
            .field("gmail_evidence_dir", &self.gmail_evidence_dir)
            .field("account", &self.account)
            .field("credentials_file", &self.credentials_file)
            .field("keyring_backend", &self.keyring_backend)
            .field("keyring_password", &Secret(&self.keyring_password))
            .field("home", &self.home)
            .field("calendar_ids", &self.calendar_ids)
            .finish()
    }
}

impl fmt::Debug for TrelloConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrelloConfig")
            .field("enabled", &self.enabled)
            .field("api_key", &Secret(&self.api_key))
            .field("token", &Secret(&self.token))
            .field("board_id", &self.board_id)
            .field("sync_description", &self.sync_description)
            .finish()
    }
}

// --- Defaults ---

impl Default for AppConfig {
    fn default() -> Self {
        let mut schedules = HashMap::new();
        for name in &crate::data::FETCH_GROUP_NAMES {
            schedules.insert(
                name.to_string(),
                NativeScheduleEntry {
                    interval_minutes: 60,
                    enabled: true,
                },
            );
        }
        {
            let name = &"vault-maintenance";
            schedules.insert(
                name.to_string(),
                NativeScheduleEntry {
                    interval_minutes: 1440,
                    enabled: true,
                },
            );
        }
        schedules.insert(
            "trello".to_string(),
            NativeScheduleEntry {
                interval_minutes: 10,
                enabled: true,
            },
        );
        Self {
            general: GeneralConfig::default(),
            schedules,
            repos: vec![],
            binaries: BinaryConfig::default(),
            gog: GogConfig::default(),
            kb: KbSection::default(),
            embedding: kb_core::EmbeddingConfig::default(),
            trello: TrelloConfig::default(),
            files: FilesConfig::default(),
        }
    }
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            vault_path: dirs::home_dir()
                .unwrap()
                .join("Obsidian/Readpeak")
                .to_string_lossy()
                .to_string(),
            log_level: "info".to_string(),
        }
    }
}

impl Default for NativeScheduleEntry {
    fn default() -> Self {
        Self {
            interval_minutes: 60,
            enabled: true,
        }
    }
}

impl Default for GogConfig {
    fn default() -> Self {
        Self {
            gmail_evidence_dir: String::new(),
            account: String::new(),
            credentials_file: String::new(),
            keyring_backend: "file".to_string(),
            keyring_password: "pasta-gog-keyring".to_string(),
            home: dirs::home_dir()
                .unwrap()
                .join(".kiro/gog")
                .to_string_lossy()
                .to_string(),
            calendar_ids: vec![],
        }
    }
}

impl Default for KbSection {
    fn default() -> Self {
        Self {
            write_vault_metadata: true,
            data_dir: dirs::home_dir()
                .unwrap()
                .join(".kb")
                .to_string_lossy()
                .to_string(),
            internal_domains: vec!["@readpeak.com".into()],
            internal_slack: true,
        }
    }
}

fn generate_default_toml() -> String {
    r#"# pasta configuration
# Restart the daemon after making changes.

[general]
vault_path = "/home/orre/Obsidian/Readpeak"
# Log level: trace, debug, info, warn, error (env RUST_LOG overrides)
log_level = "info"

# Native schedule intervals (minutes). Set enabled = false to disable.
[schedules.gitlab]
interval_minutes = 60
enabled = true

[schedules.linear]
interval_minutes = 60
enabled = true

[schedules.slack]
interval_minutes = 60
enabled = true

[schedules.gmail]
interval_minutes = 60
enabled = true

[schedules.calendar]
interval_minutes = 60
enabled = true

[schedules.vault]
interval_minutes = 60
enabled = true

[schedules.vault-maintenance]
interval_minutes = 1440
enabled = true

# Trello board sync (see [trello] below).
[schedules.trello]
interval_minutes = 10
enabled = true

# Repos to index. Treesitter extracts symbols (functions, classes, types) from
# matching files — full file contents are not copied, only structural summaries.
[[repos]]
path = "/home/orre/ReadPeak/wiki"
include = ["*.md"]

[[repos]]
path = "/home/orre/ReadPeak/eks-workloads"
include = ["**/*.ts", "README.md"]

[[repos]]
path = "/home/orre/ReadPeak/cdk"
include = ["**/*.ts", "README.md", "config/*.toml"]

[[repos]]
path = "/home/orre/ReadPeak/mononode"
include = ["README.md", "docs/**", "apps/platform/graphql/src/**/*.ts"]

# Embedding model for search. The OpenAI key comes from OPENAI_API_KEY or
# ~/.config/openai/api_key; when it is absent or the probe fails, Ollama is used.
# Changing ollama_model after an index exists is refused until `kb reindex`.
# Only 768-dimension Ollama models (such as nomic-embed-text) are supported.
[embedding]
ollama_url = "http://localhost:11434/api/embed"
ollama_model = "nomic-embed-text"
connect_timeout_secs = 5
openai_request_timeout_secs = 30
ollama_request_timeout_secs = 60

# Binary paths. Empty = auto-detect from PATH.
[binaries]
glab = ""
slack_api = ""
linear_api = ""
kiro_cli = ""

# Two-way sync between the tasks folder and a Trello board.
# Lists Today / This Week / Later /
# Backlog / Done are created if missing and map to the Kanban column tags.
# Cards you create on the board become task files.
# Leave api_key/token empty and export TRELLO_API_KEY / TRELLO_TOKEN instead:
# this file is plaintext. Get both from https://trello.com/power-ups/admin
[trello]
enabled = false
api_key = ""
token = ""
board_id = ""
# Push task bodies (verbatim Slack/Gmail/GitLab content) into card descriptions.
sync_description = false
"#
    .to_string()
}

#[cfg(test)]
mod secret_redaction_tests {
    use super::{AppConfig, GogConfig, TrelloConfig};

    #[test]
    fn gog_config_debug_output_hides_the_keyring_password() {
        let cfg = GogConfig {
            keyring_password: "gog-keyring-secret".to_string(),
            account: "owner-account".to_string(),
            ..GogConfig::default()
        };
        let shown = format!("{cfg:?}");
        assert!(!shown.contains("gog-keyring-secret"), "{shown}");
        assert!(shown.contains("keyring_password: <redacted>"), "{shown}");
        assert!(shown.contains("owner-account"), "{shown}");
    }

    #[test]
    fn trello_config_debug_output_hides_the_api_key_and_token() {
        let cfg = TrelloConfig {
            enabled: true,
            api_key: "trello-api-key-secret".to_string(),
            token: "trello-token-secret".to_string(),
            board_id: "board-abc".to_string(),
            sync_description: false,
        };
        let shown = format!("{cfg:?}");
        assert!(!shown.contains("trello-api-key-secret"), "{shown}");
        assert!(!shown.contains("trello-token-secret"), "{shown}");
        assert!(shown.contains("api_key: <redacted>"), "{shown}");
        assert!(shown.contains("token: <redacted>"), "{shown}");
        assert!(shown.contains("board-abc"), "{shown}");
    }

    #[test]
    fn app_config_debug_output_hides_nested_secrets() {
        let mut cfg = AppConfig::default();
        cfg.gog.keyring_password = "gog-keyring-secret".to_string();
        cfg.trello.api_key = "trello-api-key-secret".to_string();
        cfg.trello.token = "trello-token-secret".to_string();
        let shown = format!("{cfg:?}");
        for secret in [
            "gog-keyring-secret",
            "trello-api-key-secret",
            "trello-token-secret",
        ] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
}

#[cfg(test)]
mod embedding_section_tests {
    use super::{generate_default_toml, AppConfig};

    #[test]
    fn default_toml_embedding_section_matches_the_built_in_defaults() {
        let cfg: AppConfig = toml::from_str(&generate_default_toml()).unwrap();
        let built_in = kb_core::EmbeddingConfig::default();
        assert_eq!(cfg.embedding.ollama_url, built_in.ollama_url);
        assert_eq!(cfg.embedding.ollama_model, built_in.ollama_model);
        assert_eq!(
            cfg.embedding.connect_timeout_secs,
            built_in.connect_timeout_secs
        );
        assert_eq!(
            cfg.embedding.openai_request_timeout_secs,
            built_in.openai_request_timeout_secs
        );
        assert_eq!(
            cfg.embedding.ollama_request_timeout_secs,
            built_in.ollama_request_timeout_secs
        );
    }
}
