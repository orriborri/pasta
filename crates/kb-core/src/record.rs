use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Slack,
    Gmail,
    Linear,
    GitLab,
    Git,
    Gdocs,
    Calendar,
    /// Original files under approved JD ID folders on the NAS.
    Files,
    /// Vault notes.
    Vault,
    /// Captures made through the assistant. They are not files.
    Assistant,
}

/// The one string mapping for [`Source`]: the tag used in Parquet, in query
/// results, in source filters and in the MCP output.
const SOURCE_TAGS: [(Source, &str); 10] = [
    (Source::Slack, "slack"),
    (Source::Gmail, "gmail"),
    (Source::Linear, "linear"),
    (Source::GitLab, "gitlab"),
    (Source::Git, "git"),
    (Source::Gdocs, "gdocs"),
    (Source::Calendar, "calendar"),
    (Source::Files, "files"),
    (Source::Vault, "vault"),
    (Source::Assistant, "assistant"),
];

impl Source {
    /// The stable tag for this source, such as `"gitlab"`.
    #[must_use]
    pub fn as_tag(self) -> &'static str {
        SOURCE_TAGS
            .iter()
            .find(|(source, _)| *source == self)
            .map_or("vault", |(_, tag)| tag)
    }

    /// The source with this tag, or `None` when the tag is unknown.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        SOURCE_TAGS
            .iter()
            .find(|(_, known)| *known == tag)
            .map(|(source, _)| *source)
    }
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_tag())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Message,
    Thread,
    Issue,
    Commit,
    Doc,
    Event,
}

/// The one string mapping for [`Kind`]: the tag used in Parquet, in query
/// results and in the MCP output.
const KIND_TAGS: [(Kind, &str); 6] = [
    (Kind::Message, "message"),
    (Kind::Thread, "thread"),
    (Kind::Issue, "issue"),
    (Kind::Commit, "commit"),
    (Kind::Doc, "doc"),
    (Kind::Event, "event"),
];

impl Kind {
    /// The stable tag for this kind, such as `"commit"`.
    #[must_use]
    pub fn as_tag(self) -> &'static str {
        KIND_TAGS
            .iter()
            .find(|(kind, _)| *kind == self)
            .map_or("message", |(_, tag)| tag)
    }

    /// The kind with this tag, or `None` when the tag is unknown.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        KIND_TAGS
            .iter()
            .find(|(_, known)| *known == tag)
            .map(|(kind, _)| *kind)
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_tag())
    }
}

#[cfg(test)]
mod kind_tests {
    use super::Kind;

    #[test]
    fn kind_tags_round_trip_through_display_and_from_tag() {
        for kind in [
            Kind::Message,
            Kind::Thread,
            Kind::Issue,
            Kind::Commit,
            Kind::Doc,
            Kind::Event,
        ] {
            assert_eq!(Kind::from_tag(&kind.to_string()), Some(kind));
        }
        assert_eq!(Kind::Commit.to_string(), "commit");
        assert_eq!(Kind::from_tag("nope"), None);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub source: Source,
    pub kind: Kind,
    pub title: String,
    pub content: String,
    pub author: String,
    pub participants: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub url: String,
    pub thread_id: String,
    pub entities: Vec<String>,
    pub tags: Vec<String>,
}

impl Record {
    /// Deterministic ID: `<source>-<native_id>`.
    #[must_use]
    pub fn make_id(source: Source, native_id: &str) -> String {
        format!("{source}-{native_id}")
    }

    /// Hash the complete record for change detection (skip re-embed if unchanged).
    ///
    /// # Panics
    /// Panics if serializing the plain record fields unexpectedly fails.
    #[must_use]
    pub fn content_hash(&self) -> String {
        // Include metadata used by retrieval and the graph. JSON encoding also
        // avoids ambiguous delimiter boundaries in titles/content.
        let mut h = Sha256::new();
        h.update(serde_json::to_vec(self).expect("Record serialization cannot fail"));
        format!("{:x}", h.finalize())
    }
}

#[cfg(test)]
mod source_tests {
    use super::Source;

    #[test]
    fn source_tags_round_trip_through_display_and_from_tag() {
        for source in [
            Source::Slack,
            Source::Gmail,
            Source::Linear,
            Source::GitLab,
            Source::Git,
            Source::Gdocs,
            Source::Calendar,
            Source::Files,
            Source::Vault,
            Source::Assistant,
        ] {
            assert_eq!(Source::from_tag(&source.to_string()), Some(source));
        }
        assert_eq!(Source::Assistant.to_string(), "assistant");
        assert_eq!(Source::from_tag("nope"), None);
    }
}
