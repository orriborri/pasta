use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// Failures, split the way `vault.py` split them: refusals and I/O or JSON
/// errors exit 2 with a one-line message; malformed inputs that crashed the
/// Python script with a traceback exit 1.
#[derive(Debug)]
pub enum Error {
    /// A deliberate refusal (`WikiError` in `vault.py`).
    Wiki(String),
    Io {
        source: io::Error,
        path: Option<PathBuf>,
    },
    Json(String),
    /// A structurally malformed plan, patch or state file.
    Malformed(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn wiki(message: impl Into<String>) -> Self {
        Self::Wiki(message.into())
    }

    pub fn malformed(message: impl Into<String>) -> Self {
        Self::Malformed(message.into())
    }

    pub fn io(path: &Path) -> impl FnOnce(io::Error) -> Self + '_ {
        move |source| Self::Io {
            source,
            path: Some(path.to_path_buf()),
        }
    }

    pub const fn exit_code(&self) -> i32 {
        match self {
            Self::Malformed(_) => 1,
            _ => 2,
        }
    }
}

impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Self::Io { source, path: None }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wiki(message) | Self::Json(message) => f.write_str(message),
            Self::Malformed(message) => write!(f, "malformed input: {message}"),
            Self::Io { source, path } => {
                // Same shape as Python's OSError: "[Errno 2] No such file or directory: 'x'".
                let text = source.to_string();
                match source.raw_os_error() {
                    Some(code) => {
                        let description = text
                            .strip_suffix(&format!(" (os error {code})"))
                            .unwrap_or(&text);
                        write!(f, "[Errno {code}] {description}")?;
                    }
                    None => f.write_str(&text)?,
                }
                if let Some(path) = path {
                    write!(f, ": '{}'", path.display())?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for Error {}
