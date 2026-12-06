//! Narrow rclone adapter: one read-only folder listing per scan, time-limited.
use anyhow::{bail, Context, Result};
use std::{path::PathBuf, process::Stdio, time::Duration};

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
            bail!("rclone folder listing failed ({})", output.status);
        }
        Ok(output.stdout)
    }
}
