use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct KbConfig {
    pub data_dir: PathBuf,
}

impl Default for KbConfig {
    fn default() -> Self {
        Self {
            data_dir: dirs::home_dir().unwrap().join(".kb"),
        }
    }
}

impl KbConfig {
    #[must_use]
    pub fn raw_dir(&self) -> PathBuf {
        self.data_dir.join("raw")
    }
    #[must_use]
    pub fn vectors_dir(&self) -> PathBuf {
        self.data_dir.join("vectors")
    }
    #[must_use]
    pub fn index_dir(&self) -> PathBuf {
        self.data_dir.join("index")
    }
    /// Path to the evidence graph derived index (`graph.db`), sibling to the
    /// vector and text indexes. Safe to delete and rebuild from Parquet.
    #[must_use]
    pub fn graph_path(&self) -> PathBuf {
        self.data_dir.join("graph.db")
    }
}

/// Embedding backend settings: the `[embedding]` section of pasta config.
/// The defaults are the values the embedder used before they were configurable.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct EmbeddingConfig {
    pub ollama_url: String,
    pub ollama_model: String,
    /// Seconds allowed to establish a connection, for every embedding call.
    pub connect_timeout_secs: u64,
    /// Whole-request limit in seconds for one `OpenAI` embedding call.
    pub openai_request_timeout_secs: u64,
    /// Whole-request limit in seconds for one Ollama embedding call.
    pub ollama_request_timeout_secs: u64,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            ollama_url: "http://localhost:11434/api/embed".to_string(),
            ollama_model: "nomic-embed-text".to_string(),
            connect_timeout_secs: 5,
            openai_request_timeout_secs: 30,
            ollama_request_timeout_secs: 60,
        }
    }
}

#[cfg(test)]
mod embedding_config_tests {
    use super::EmbeddingConfig;

    #[test]
    fn a_partial_section_keeps_the_defaults_for_the_rest() {
        let cfg: EmbeddingConfig =
            serde_json::from_str(r#"{"ollama_model": "mxbai-embed-large"}"#).unwrap();
        assert_eq!(cfg.ollama_model, "mxbai-embed-large");
        assert_eq!(cfg.ollama_url, EmbeddingConfig::default().ollama_url);
        assert_eq!(cfg.connect_timeout_secs, 5);
    }
}
