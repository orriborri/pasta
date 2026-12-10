//! Frontmatter and citation parsing, matching `vault.py` exactly, including
//! Python's `str.strip()`, `str.splitlines()` and regex `\s` semantics.

use std::collections::{BTreeMap, BTreeSet};

pub const CITATION_PREFIX: &str = "pasta:evidence:";

/// Python `str.isspace()` for one character.
pub fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub fn strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

pub fn lstrip(s: &str) -> &str {
    s.trim_start_matches(is_py_space)
}

pub fn rstrip(s: &str) -> &str {
    s.trim_end_matches(is_py_space)
}

/// Python `str.strip('"\'')`.
fn strip_quotes(s: &str) -> &str {
    s.trim_matches(|c| c == '"' || c == '\'')
}

/// Python `str.splitlines()` (no line ends kept).
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let is_break = matches!(
            c,
            '\n' | '\r'
                | '\u{0b}'
                | '\u{0c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !is_break {
            continue;
        }
        lines.push(&s[start..i]);
        let mut end = i + c.len_utf8();
        if c == '\r' {
            if let Some(&(j, '\n')) = chars.peek() {
                chars.next();
                end = j + 1;
            }
        }
        start = end;
    }
    if start < s.len() {
        lines.push(&s[start..]);
    }
    lines
}

/// Text-mode read with universal newlines, as Python's `Path.read_text()`.
pub fn universal_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrontmatterValue {
    Text(String),
    List(Vec<String>),
}

impl FrontmatterValue {
    /// A scalar counts as a one-item list, as `vault.py` reads `entities` and `evidence`.
    pub fn items(&self) -> Vec<String> {
        match self {
            Self::Text(s) => vec![s.clone()],
            Self::List(items) => items.clone(),
        }
    }
}

pub type Frontmatter = BTreeMap<String, FrontmatterValue>;

/// The deliberately small frontmatter reader of `vault.py`: `key: value`
/// scalars and `key:` followed by `- item` lists, nothing else.
pub fn parse_frontmatter(text: &str) -> Frontmatter {
    let mut result = Frontmatter::new();
    let Some(rest) = text.strip_prefix("---\n") else {
        return result;
    };
    let Some(end) = rest.find("\n---\n") else {
        return result;
    };
    let mut current_list: Option<String> = None;
    for raw in splitlines(&rest[..end]) {
        let line = rstrip(raw);
        if let Some(key) = current_list.as_deref().filter(|k| !k.is_empty()) {
            if let Some(item) = lstrip(line).strip_prefix("- ") {
                let item = strip_quotes(strip(item)).to_string();
                if let Some(FrontmatterValue::List(items)) = result.get_mut(key) {
                    items.push(item);
                }
                continue;
            }
        }
        current_list = None;
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let (key, value) = (strip(key).to_string(), strip(value));
        if value.is_empty() {
            result.insert(key.clone(), FrontmatterValue::List(Vec::new()));
            current_list = Some(key);
        } else {
            result.insert(key, FrontmatterValue::Text(strip_quotes(value).to_string()));
        }
    }
    result
}

fn ends_citation(c: char) -> bool {
    is_py_space(c) || matches!(c, ']' | ')' | '}' | '>' | ';' | ',')
}

/// Every `pasta:evidence:<record_id>` citation, as `re.findall(r"pasta:evidence:([^\s\])}>;,]+)")`.
pub fn citations(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find(CITATION_PREFIX) {
        let id_start = from + offset + CITATION_PREFIX.len();
        let id_len: usize = text[id_start..]
            .chars()
            .take_while(|&c| !ends_citation(c))
            .map(char::len_utf8)
            .sum();
        if id_len == 0 {
            from = from + offset + 1;
        } else {
            found.insert(text[id_start..id_start + id_len].to_string());
            from = id_start + id_len;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> FrontmatterValue {
        FrontmatterValue::Text(s.into())
    }

    fn list(items: &[&str]) -> FrontmatterValue {
        FrontmatterValue::List(items.iter().map(|s| (*s).to_string()).collect())
    }

    #[test]
    fn reads_scalars_and_lists() {
        let meta = parse_frontmatter("---\nllm_wiki: 1\njd_id: \"41.13\"\nentities:\n  - project:x\n  - 'person:A'\n---\nbody\n");
        assert_eq!(meta["llm_wiki"], text("1"));
        assert_eq!(meta["jd_id"], text("41.13"));
        assert_eq!(meta["entities"], list(&["project:x", "person:A"]));
    }

    #[test]
    fn empty_input_and_missing_section() {
        assert!(parse_frontmatter("").is_empty());
        assert!(parse_frontmatter("# no frontmatter\n").is_empty());
        assert!(parse_frontmatter("---\nkey: value\nno closing delimiter\n").is_empty());
    }

    #[test]
    fn crlf_frontmatter_is_not_recognised() {
        // vault.py only accepts "---\n"; files are read with universal newlines,
        // so CRLF files still parse after `universal_newlines`.
        let crlf = "---\r\nentities:\r\n  - project:x\r\n---\r\nbody\r\n";
        assert!(parse_frontmatter(crlf).is_empty());
        assert_eq!(
            parse_frontmatter(&universal_newlines(crlf))["entities"],
            list(&["project:x"])
        );
    }

    #[test]
    fn delimiter_inside_value_and_body() {
        let meta = parse_frontmatter(
            "---\ntitle: a --- b\nurl: https://x:8080/p\n---\nbody\n---\nmore: 1\n",
        );
        assert_eq!(meta["title"], text("a --- b"));
        assert_eq!(meta["url"], text("https://x:8080/p"));
        assert!(!meta.contains_key("more"));
    }

    #[test]
    fn key_that_prefixes_another_key() {
        let meta = parse_frontmatter("---\nentity: one\nentities:\n  - two\n---\n");
        assert_eq!(meta["entity"], text("one"));
        assert_eq!(meta["entities"], list(&["two"]));
    }

    #[test]
    fn list_ends_at_first_non_item_line() {
        let meta = parse_frontmatter("---\nentities:\n  - a\nnote\n  - b\n---\n");
        assert_eq!(meta["entities"], list(&["a"]));
    }

    #[test]
    fn citations_stop_at_delimiters() {
        let found = citations(
            "[a](pasta:evidence:r1) pasta:evidence:r2, pasta:evidence: pasta:evidence:x>y",
        );
        assert_eq!(found.into_iter().collect::<Vec<_>>(), ["r1", "r2", "x"]);
    }

    #[test]
    fn splitlines_matches_python() {
        assert_eq!(splitlines("a\r\nb\rc\u{2028}d\n"), ["a", "b", "c", "d"]);
        assert_eq!(splitlines("a\n\nb"), ["a", "", "b"]);
        assert!(splitlines("").is_empty());
    }
}
