use chrono::Local;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// `logs/` next to the config file, so the log location does not depend on the working directory.
fn log_dir_for(config_path: &Path) -> PathBuf {
    let dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    dir.join("logs")
}

#[must_use]
pub fn log_dir() -> PathBuf {
    // Tests log under the temp directory, not into the user's config directory.
    #[cfg(test)]
    let dir = std::env::temp_dir().join(format!("pasta-test-logs-{}", std::process::id()));
    #[cfg(not(test))]
    let dir = log_dir_for(&pasta_common::config::config_path());
    // Callers cannot take an error here, so report it on stderr.
    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("cannot create log dir {}: {e}", dir.display());
    }
    dir
}

pub fn log(agent: &str, msg: &str) {
    let path = log_dir().join("scheduler.log");
    if let Err(e) = append_line(&path, agent, msg) {
        eprintln!("cannot write log {}: {e}", path.display());
    }
}

fn append_line(path: &Path, agent: &str, msg: &str) -> io::Result<()> {
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(
        f,
        "[{}] [{}] {}",
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        agent,
        msg
    )
}

#[must_use]
// Page counts stay far below 2^52, so the f64 conversion is exact.
#[allow(clippy::cast_precision_loss)]
pub fn get_rss_mb() -> f64 {
    fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
        .map_or(0.0, |pages| pages as f64 * 4096.0 / 1_048_576.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_dir_sits_next_to_the_configured_file() {
        let config = Path::new("/srv/pasta/config.toml");
        assert_eq!(log_dir_for(config), PathBuf::from("/srv/pasta/logs"));
    }

    #[test]
    fn log_line_is_appended_to_the_given_file() {
        let dir = std::env::temp_dir().join(format!("pasta-util-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scheduler.log");
        let _ = fs::remove_file(&path);
        append_line(&path, "agent", "hello").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(text.ends_with("] [agent] hello\n"), "{text}");
    }

    #[test]
    fn unwritable_log_location_is_an_error() {
        // A regular file in place of the directory makes the open fail on every platform, even as root.
        let file = std::env::temp_dir().join(format!("pasta-util-file-{}", std::process::id()));
        fs::write(&file, "").unwrap();
        let result = append_line(&file.join("scheduler.log"), "agent", "lost");
        let _ = fs::remove_file(&file);
        assert!(result.is_err());
    }
}
