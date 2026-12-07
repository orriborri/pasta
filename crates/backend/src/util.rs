use chrono::Local;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

pub fn log_dir() -> PathBuf {
    // Tests log under the temp directory, not into the crate they run from.
    #[cfg(test)]
    let dir = std::env::temp_dir().join(format!("pasta-test-logs-{}", std::process::id()));
    #[cfg(not(test))]
    let dir = PathBuf::from("./logs");
    // Callers cannot take an error here, so report it on stderr.
    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("cannot create log dir {}: {e}", dir.display());
    }
    dir
}

pub fn log(agent: &str, msg: &str) {
    let path = log_dir().join("scheduler.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        // A line that fails to write has no log to report itself to.
        let _ = writeln!(
            f,
            "[{}] [{}] {}",
            Local::now().format("%Y-%m-%d %H:%M:%S"),
            agent,
            msg
        );
    }
}

pub fn get_rss_mb() -> f64 {
    fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
        .map(|pages| pages as f64 * 4096.0 / 1_048_576.0)
        .unwrap_or(0.0)
}
