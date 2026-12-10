//! Filesystem primitives: Python-style path handling, symlink-refusing path
//! checks, atomic writes, the wiki lock and JSON input/output.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::error::{Error, Result};
use crate::pyjson;

/// Components of `PurePosixPath(s).parts`: empty and `.` components dropped,
/// `..` kept, a leading `/` (or exactly `//`) kept as a root part.
pub fn pure_parts(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    if s.starts_with("//") && !s.starts_with("///") {
        parts.push("//".to_string());
    } else if s.starts_with('/') {
        parts.push("/".to_string());
    }
    parts.extend(
        s.split('/')
            .filter(|c| !c.is_empty() && *c != ".")
            .map(str::to_string),
    );
    parts
}

/// `Path.resolve()` (non-strict): absolute, symlinks resolved where they
/// exist, `..` applied after resolution, missing tails kept.
pub fn resolve(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    Ok(resolve_from(PathBuf::from("/"), &absolute, 0))
}

fn resolve_from(mut resolved: PathBuf, path: &Path, depth: usize) -> PathBuf {
    let mut components = path.components();
    while let Some(component) = components.next() {
        match component {
            Component::RootDir => resolved = PathBuf::from("/"),
            Component::Prefix(_) | Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                let candidate = resolved.join(name);
                match fs::read_link(&candidate) {
                    Ok(target) if depth < 40 => {
                        resolved = resolve_from(resolved, &target, depth + 1);
                    }
                    Ok(_) => {
                        // Symlink loop: keep the rest unresolved, as Python does.
                        let mut rest = candidate;
                        rest.extend(components);
                        return rest;
                    }
                    Err(_) => resolved = candidate,
                }
            }
        }
    }
    resolved
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// `checked_path` of `vault.py`: `relative` inside `wiki`, refusing `..`,
/// absolute paths and a symlink in any component, dangling ones included.
pub fn checked_path(wiki: &Path, relative: &str) -> Result<PathBuf> {
    let root = resolve(wiki)?;
    let mut target = root.clone();
    for part in pure_parts(relative) {
        if part == ".." || part.starts_with('/') {
            return Err(Error::wiki("path escapes the wiki"));
        }
        target.push(&part);
        if is_symlink(&target) {
            return Err(Error::wiki(format!("symlink inside wiki: {relative}")));
        }
    }
    if !resolve(&target)?.starts_with(&root) {
        return Err(Error::wiki("path escapes the wiki"));
    }
    Ok(target)
}

/// POSIX form of `path` relative to `base`.
pub fn relative_posix(path: &Path, base: &Path) -> String {
    let relative = path.strip_prefix(base).unwrap_or(path);
    relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

pub fn file_hash(path: &Path) -> Result<String> {
    Ok(pyjson::sha256_hex(
        &fs::read(path).map_err(Error::io(path))?,
    ))
}

fn temp_name(attempt: u32) -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u32(attempt);
    if let Ok(elapsed) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        hasher.write_u128(elapsed.as_nanos());
    }
    let mut n = hasher.finish();
    let mut suffix = String::from(".wiki-");
    for _ in 0..8 {
        let digit = u32::try_from(n % 36).unwrap_or(0);
        suffix.push(char::from_digit(digit, 36).unwrap_or('x'));
        n /= 36;
    }
    suffix
}

/// Write `text` to a 0600 temp file beside `path`, fsync it, rename it over
/// `path` and fsync the directory. The temp file never outlives a failure.
pub fn atomic_write(path: &Path, text: &str) -> Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let mut attempt = 0;
    let (temporary, mut file) = loop {
        let candidate = parent.join(temp_name(attempt));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                attempt += 1;
            }
            Err(e) => return Err(Error::io(&candidate)(e)),
        }
    };
    let result = (|| {
        file.write_all(text.as_bytes())
            .map_err(Error::io(&temporary))?;
        file.sync_all().map_err(Error::io(&temporary))?;
        drop(file);
        fs::rename(&temporary, path).map_err(Error::io(path))?;
        File::open(&parent)
            .and_then(|dir| dir.sync_all())
            .map_err(Error::io(&parent))
    })();
    if fs::symlink_metadata(&temporary).is_ok() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Exclusive `flock` on `.llm-wiki/lock`, released when the file is dropped.
pub fn wiki_lock(wiki: &Path) -> Result<File> {
    let directory = checked_path(wiki, crate::wiki::STATE_DIR)?;
    fs::create_dir_all(&directory).map_err(Error::io(&directory))?;
    let path = checked_path(wiki, &format!("{}/lock", crate::wiki::STATE_DIR))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(Error::io(&path))?;
    file.lock().map_err(Error::io(&path))?;
    Ok(file)
}

fn is_stdio(path: &Path) -> bool {
    path.as_os_str() == "-"
}

/// Read JSON from a file, or from stdin when the path is `-`.
pub fn read_json(path: &Path) -> Result<Value> {
    let text = if is_stdio(path) {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        text
    } else {
        fs::read_to_string(path).map_err(Error::io(path))?
    };
    serde_json::from_str(&text)
        .map_err(|e| Error::Json(format!("invalid JSON in {}: {e}", path.display())))
}

/// Pretty JSON with sorted keys and a trailing newline, to stdout or atomically to a file.
pub fn write_json(value: &Value, path: Option<&Path>) -> Result<()> {
    let text = pyjson::dumps_pretty(value) + "\n";
    match path {
        Some(path) if !is_stdio(path) => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).map_err(Error::io(parent))?;
            }
            atomic_write(path, &text)
        }
        _ => {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(text.as_bytes())?;
            stdout.flush()?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_parts_matches_pure_posix_path() {
        assert_eq!(pure_parts("a//b/./c/"), ["a", "b", "c"]);
        assert_eq!(pure_parts("/a/../b"), ["/", "a", "..", "b"]);
        assert_eq!(pure_parts("//a"), ["//", "a"]);
        assert_eq!(pure_parts("///a"), ["/", "a"]);
        assert!(pure_parts("").is_empty());
        assert!(pure_parts(".").is_empty());
    }

    #[test]
    fn checked_path_rejects_escapes_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let wiki = dir.path().join("wiki");
        fs::create_dir(&wiki).unwrap();
        assert!(checked_path(&wiki, "../x").is_err());
        assert!(checked_path(&wiki, "/etc/passwd").is_err());
        std::os::unix::fs::symlink(dir.path().join("missing"), wiki.join("dangling")).unwrap();
        assert!(
            matches!(checked_path(&wiki, "dangling/x"), Err(Error::Wiki(m)) if m.starts_with("symlink inside wiki"))
        );
        assert_eq!(
            checked_path(&wiki, "a/./b").unwrap(),
            resolve(&wiki).unwrap().join("a/b")
        );
    }

    #[test]
    fn atomic_write_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.json");
        atomic_write(&path, "one").unwrap();
        atomic_write(&path, "two").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
