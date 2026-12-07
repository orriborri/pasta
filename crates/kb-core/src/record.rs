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

impl Source {
    /// Every source. A new source goes here as well as in `as_tag`; one
    /// missing here is skipped, with a warning, when the store reads it back.
    const ALL: [Self; 10] = [
        Self::Slack,
        Self::Gmail,
        Self::Linear,
        Self::GitLab,
        Self::Git,
        Self::Gdocs,
        Self::Calendar,
        Self::Files,
        Self::Vault,
        Self::Assistant,
    ];

    /// The stable tag for this source, such as `"gitlab"`: the one string
    /// mapping used in Parquet, in query results, in source filters and in the
    /// MCP output.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Slack => "slack",
            Self::Gmail => "gmail",
            Self::Linear => "linear",
            Self::GitLab => "gitlab",
            Self::Git => "git",
            Self::Gdocs => "gdocs",
            Self::Calendar => "calendar",
            Self::Files => "files",
            Self::Vault => "vault",
            Self::Assistant => "assistant",
        }
    }

    /// The source with this tag, or `None` when the tag is unknown.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.as_tag() == tag)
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

impl Kind {
    /// Every kind. A new kind goes here as well as in `as_tag`; one missing
    /// here is skipped, with a warning, when the store reads it back.
    const ALL: [Self; 6] = [
        Self::Message,
        Self::Thread,
        Self::Issue,
        Self::Commit,
        Self::Doc,
        Self::Event,
    ];

    /// The stable tag for this kind, such as `"commit"`: the one string
    /// mapping used in Parquet, in query results and in the MCP output.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Thread => "thread",
            Self::Issue => "issue",
            Self::Commit => "commit",
            Self::Doc => "doc",
            Self::Event => "event",
        }
    }

    /// The kind with this tag, or `None` when the tag is unknown.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_tag() == tag)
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
        for kind in Kind::ALL {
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
        for source in Source::ALL {
            assert_eq!(Source::from_tag(&source.to_string()), Some(source));
        }
        assert_eq!(Source::Assistant.to_string(), "assistant");
        assert_eq!(Source::from_tag("nope"), None);
    }
}
