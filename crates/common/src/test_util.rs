//! Test helper that points Pasta at a temporary config file.
//!
//! Config is cached process-wide on first read, so call [`use_temp_config`]
//! before any code reads config. Integration test binaries are separate
//! processes and can call it at the start of each test; unit tests share one
//! process, so every caller gets the same once-initialised file.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_CONFIG: OnceLock<PathBuf> = OnceLock::new();

/// Writes a minimal config into a fresh temporary directory.
///
/// Sets `PASTA_CONFIG` to it. The vault and kb data directory are inside that
/// temporary directory too, so nothing reads or writes the user's real data.
/// Returns the config path. Idempotent within a process.
///
/// # Panics
///
/// Panics if the temporary config directory or file cannot be written.
pub fn use_temp_config() -> &'static Path {
    TEMP_CONFIG
        .get_or_init(|| {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir()
                .join(format!("pasta-test-config-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("create temp config dir");
            let path = dir.join("config.toml");
            let contents = format!(
                "[general]\nvault_path = {:?}\n\n[kb]\ndata_dir = {:?}\n",
                dir.join("vault").to_string_lossy(),
                dir.join("kb").to_string_lossy(),
            );
            std::fs::write(&path, contents).expect("write temp config");
            std::env::set_var("PASTA_CONFIG", &path);
            path
        })
        .as_path()
}
