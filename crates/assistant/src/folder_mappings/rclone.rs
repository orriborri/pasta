//! Narrow rclone adapter: one read-only folder listing per scan, time-limited.
use anyhow::{bail, Context, Result};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

/// Long enough for a deep recursive listing of a cloud drive, short enough that
/// a hung remote cannot hold the operator's scan forever.
const LISTING_TIMEOUT: Duration = Duration::from_mins(30);

pub struct Rclone {
    executable: PathBuf,
}
impl Default for Rclone {
    fn default() -> Self {
        Self {
            executable: std::env::var_os("PASTA_RCLONE_BIN")
                .map_or_else(|| PathBuf::from("rclone"), PathBuf::from),
        }
    }
}
impl Rclone {
    /// Select an operator-installed rclone binary, never a model argument.
    #[must_use]
    pub const fn new(executable: PathBuf) -> Self {
        Self { executable }
    }
    /// The rclone binary this adapter runs; migration plans name the same one.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.executable
    }
    /// Run `rclone lsjson --dirs-only -R NAME:` and return the raw stdout bytes.
    /// # Errors
    /// Fails if rclone cannot start, exits unsuccessfully, or exceeds the time limit.
    pub async fn list_folders(&self, remote: &str) -> Result<Vec<u8>> {
        let mut command = tokio::process::Command::new(&self.executable);
        command
            .args(["lsjson", "--dirs-only", "-R"])
            .arg(format!("{remote}:"))
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(LISTING_TIMEOUT, command.output())
            .await
            .context("rclone folder listing timed out")?
            .with_context(|| format!("could not start {}", self.executable.display()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: String = stderr.trim().chars().rev().take(2000).collect();
            let tail: String = tail.chars().rev().collect();
            bail!("rclone folder listing failed ({}): {tail}", output.status);
        }
        Ok(output.stdout)
    }
}
