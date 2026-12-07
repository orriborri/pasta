//! Frontmatter-aware reads and writes for vault notes.
//!
//! A note is an optional `---` fenced block at the top of the file, followed by
//! a body. Every read and write here is limited to that fence: body lines are
//! never matched, and writes keep every byte outside the fence unchanged,
//! including the trailing newline. Frontmatter is single-line `key: value`
//! pairs; multi-line values are not handled.

use std::fmt::Write as _;

/// Byte offsets of the fence in `content`: `(inner_start, inner_end, body_start)`.
/// The frontmatter text is `inner_start..inner_end`; the body starts at `body_start`.
fn fence(content: &str) -> Option<(usize, usize, usize)> {
    let mut lines = content.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end() != "---" {
        return None;
    }
    let inner_start = first.len();
    let mut offset = inner_start;
    for line in lines {
        if line.trim_end() == "---" {
            return Some((inner_start, offset, offset + line.len()));
        }
        offset += line.len();
    }
    None
}

/// The line ending (`\n`, `\r\n` or nothing) at the end of `line`.
fn line_ending(line: &str) -> &str {
    &line[line.trim_end_matches(['\n', '\r']).len()..]
}

/// The frontmatter text between the fences, if the note has a closed fence.
#[must_use]
pub fn frontmatter(content: &str) -> Option<&str> {
    let (start, end, _) = fence(content)?;
    Some(&content[start..end])
}

/// Everything after the closing fence, if the note has one.
#[must_use]
pub fn body(content: &str) -> Option<&str> {
    let (_, _, body_start) = fence(content)?;
    Some(&content[body_start..])
}

/// Read a frontmatter value, without surrounding quotes.
#[must_use]
pub fn value(content: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    frontmatter(content)?
        .lines()
        .find(|l| l.starts_with(&prefix))
        .map(|l| l[prefix.len()..].trim().trim_matches('"').to_string())
}

/// True when the frontmatter key holds exactly `expected`.
#[must_use]
pub fn has_value(content: &str, key: &str, expected: &str) -> bool {
    value(content, key).is_some_and(|v| v == expected)
}

/// Upsert a frontmatter key. A new key is added as the last line of the fence.
/// Returns `content` unchanged when there is no closed fence to write into.
#[must_use]
pub fn set(content: &str, key: &str, value: &str) -> String {
    let Some((start, end, _)) = fence(content) else {
        return content.to_string();
    };
    let prefix = format!("{key}:");
    let mut out = String::with_capacity(content.len() + key.len() + value.len() + 4);
    out.push_str(&content[..start]);
    let mut replaced = false;
    for line in content[start..end].split_inclusive('\n') {
        if !replaced && line.starts_with(&prefix) {
            let _ = write!(out, "{key}: {value}{}", line_ending(line));
            replaced = true;
        } else {
            out.push_str(line);
        }
    }
    if !replaced {
        let eol = match line_ending(&content[..start]) {
            "" => "\n",
            opening => opening,
        };
        let _ = write!(out, "{key}: {value}{eol}");
    }
    out.push_str(&content[end..]);
    out
}

/// Remove a frontmatter key if present. Only the first matching line in the fence goes.
#[must_use]
pub fn remove(content: &str, key: &str) -> String {
    let Some((start, end, _)) = fence(content) else {
        return content.to_string();
    };
    let prefix = format!("{key}:");
    let mut out = String::with_capacity(content.len());
    out.push_str(&content[..start]);
    let mut removed = false;
    for line in content[start..end].split_inclusive('\n') {
        if !removed && line.starts_with(&prefix) {
            removed = true;
        } else {
            out.push_str(line);
        }
    }
    out.push_str(&content[end..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FM_DOC: &str = "---\ntitle: Note\nstatus: open\n---\nBody line one\nBody line two\n";

    #[test]
    fn value_reads_only_the_fence() {
        let doc = "---\ntitle: Note\n---\nstatus: body-only\n";
        assert_eq!(value(doc, "status"), None, "a body line is not frontmatter");
        assert_eq!(value(doc, "title"), Some("Note".to_string()));
    }

    #[test]
    fn value_matches_whole_keys_only() {
        let doc = "---\nstatuses: many\nstatus-ish: x\n---\n";
        assert_eq!(value(doc, "status"), None);
    }

    #[test]
    fn value_strips_quotes_and_whitespace() {
        let doc = "---\ntitle:   \"Quoted\"  \n---\n";
        assert_eq!(value(doc, "title"), Some("Quoted".to_string()));
    }

    #[test]
    fn has_value_requires_an_exact_match() {
        let doc = "---\nstale: truish\n---\n";
        assert!(!has_value(doc, "stale", "true"));
        assert!(has_value("---\nstale: true\n---\n", "stale", "true"));
    }

    #[test]
    fn body_is_everything_after_the_closing_fence() {
        assert_eq!(body(FM_DOC), Some("Body line one\nBody line two\n"));
        assert_eq!(body("no fence\n"), None);
        assert_eq!(body("---\nunclosed: yes\n"), None);
    }

    #[test]
    fn set_upserts_an_existing_key() {
        let out = set(FM_DOC, "status", "draft");
        assert_eq!(
            out,
            "---\ntitle: Note\nstatus: draft\n---\nBody line one\nBody line two\n"
        );
    }

    #[test]
    fn set_inserts_a_new_key_inside_the_fence() {
        let out = set(FM_DOC, "priority", "today");
        assert_eq!(
            out,
            "---\ntitle: Note\nstatus: open\npriority: today\n---\nBody line one\nBody line two\n"
        );
    }

    #[test]
    fn set_leaves_body_lines_that_look_like_keys_alone() {
        let doc = "---\ntitle: Note\n---\nstatus: body\n";
        assert_eq!(
            set(doc, "status", "done"),
            "---\ntitle: Note\nstatus: done\n---\nstatus: body\n"
        );
    }

    #[test]
    fn set_keeps_trailing_newline_and_missing_trailing_newline() {
        assert!(set(FM_DOC, "status", "x").ends_with("Body line two\n"));
        let no_newline = "---\nstatus: open\n---\nbody";
        assert_eq!(
            set(no_newline, "status", "done"),
            "---\nstatus: done\n---\nbody"
        );
    }

    #[test]
    fn set_keeps_crlf_line_endings() {
        let doc = "---\r\nstatus: open\r\n---\r\nbody\r\n";
        assert_eq!(
            set(doc, "status", "done"),
            "---\r\nstatus: done\r\n---\r\nbody\r\n"
        );
    }

    #[test]
    fn set_without_frontmatter_returns_input_unchanged() {
        let plain = "no frontmatter here\njust body\n";
        assert_eq!(set(plain, "status", "draft"), plain);
    }

    #[test]
    fn remove_drops_the_key_and_keeps_the_rest() {
        let out = remove(FM_DOC, "status");
        assert_eq!(out, "---\ntitle: Note\n---\nBody line one\nBody line two\n");
    }

    #[test]
    fn remove_leaves_body_lines_alone() {
        let doc = "---\ntitle: Note\n---\nstale: true\n";
        assert_eq!(remove(doc, "stale"), doc);
    }

    #[test]
    fn remove_absent_key_is_a_no_op() {
        assert_eq!(remove(FM_DOC, "nonexistent"), FM_DOC);
    }

    #[test]
    fn remove_without_frontmatter_returns_input_unchanged() {
        let plain = "plain body\nno fence\n";
        assert_eq!(remove(plain, "status"), plain);
    }

    #[test]
    fn value_matches_key_not_a_longer_key_with_the_same_prefix() {
        let doc = "---\nstatus_note: see body\nstatus: open\n---\n";
        assert_eq!(value(doc, "status"), Some("open".to_string()));
        let out = set(doc, "status", "done");
        assert_eq!(out, "---\nstatus_note: see body\nstatus: done\n---\n");
        assert_eq!(remove(doc, "status"), "---\nstatus_note: see body\n---\n");
    }

    #[test]
    fn value_keeps_colons_inside_the_value() {
        let doc = "---\nsource_url: https://x.test/a:b\nfetched: 2026-12-06T10:30\n---\n";
        assert_eq!(
            value(doc, "source_url"),
            Some("https://x.test/a:b".to_string())
        );
        assert_eq!(value(doc, "fetched"), Some("2026-12-06T10:30".to_string()));
    }

    #[test]
    fn a_fence_line_in_the_body_does_not_extend_the_frontmatter() {
        let doc = "---\ntitle: a --- b\n---\nintro\n---\nstatus: body\n";
        assert_eq!(value(doc, "title"), Some("a --- b".to_string()));
        assert_eq!(value(doc, "status"), None);
        assert_eq!(body(doc), Some("intro\n---\nstatus: body\n"));
        assert_eq!(
            set(doc, "status", "done"),
            "---\ntitle: a --- b\nstatus: done\n---\nintro\n---\nstatus: body\n"
        );
    }

    #[test]
    fn an_empty_frontmatter_block_reads_nothing_and_accepts_inserts() {
        let doc = "---\n---\nbody\n";
        assert_eq!(frontmatter(doc), Some(""));
        assert_eq!(value(doc, "status"), None);
        assert_eq!(set(doc, "status", "open"), "---\nstatus: open\n---\nbody\n");
    }

    #[test]
    fn no_frontmatter_reads_nothing() {
        let plain = "status: open\nbody\n";
        assert_eq!(frontmatter(plain), None);
        assert_eq!(value(plain, "status"), None);
    }

    #[test]
    fn crlf_reads_and_inserts_keep_crlf() {
        let doc = "---\r\ntitle: Note\r\n---\r\nbody\r\n";
        assert_eq!(value(doc, "title"), Some("Note".to_string()));
        assert_eq!(
            set(doc, "status", "open"),
            "---\r\ntitle: Note\r\nstatus: open\r\n---\r\nbody\r\n"
        );
        assert_eq!(remove(doc, "title"), "---\r\n---\r\nbody\r\n");
    }
}
