use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const OPENAI_EMBED_URL: &str = "https://api.openai.com/v1/embeddings";
const OPENAI_MODEL: &str = "text-embedding-3-small";
const OPENAI_DIMS: usize = 1536;

const OLLAMA_URL: &str = "http://localhost:11434/api/embed";
const OLLAMA_MODEL: &str = "nomic-embed-text";
const OLLAMA_DIMS: usize = 768;

/// Startup probe: a silent `OpenAI` endpoint counts as unreachable after this long.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Limit on establishing the TCP connection, for every call.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Whole-request limit for embedding calls.
const OPENAI_EMBED_TIMEOUT: Duration = Duration::from_secs(30);
const OLLAMA_EMBED_TIMEOUT: Duration = Duration::from_mins(1);

/// A text embedder. Created once at each entry point with [`Embedder::init`]
/// and passed to whatever needs it. There is no process-wide instance, so an
/// embedder can only exist after it has been created.
#[derive(Clone)]
pub enum Embedder {
    OpenAi {
        key: String,
    },
    Ollama,
    /// Deterministic, offline embedder for tests (hashes text into a fixed-size vector).
    /// `embedded` counts the texts it has embedded, shared by its clones.
    #[cfg(any(test, feature = "test-util"))]
    Fake {
        dims: usize,
        embedded: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    },
}

impl Embedder {
    /// Choose the embedding backend: `OpenAI` when an API key is configured and a
    /// probe call succeeds, otherwise Ollama.
    ///
    /// # Errors
    /// Returns an error only if constructing the HTTP client fails.
    pub async fn init() -> Result<Self> {
        let Some(key) = api_key() else {
            tracing::info!(model = OLLAMA_MODEL, "embedding model locked");
            return Ok(Self::Ollama);
        };
        let embedder = match probe_openai(OPENAI_EMBED_URL, &key, PROBE_TIMEOUT).await {
            Ok(()) => Self::OpenAi { key },
            Err(e) => {
                tracing::warn!(error = %e, "OpenAI embedding probe failed, falling back to Ollama");
                Self::Ollama
            }
        };
        tracing::info!(model = embedder.model_name(), "embedding model locked");
        Ok(embedder)
    }

    /// A deterministic fake embedder producing vectors of `dims` components.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn fake(dims: usize) -> Self {
        Self::Fake {
            dims,
            embedded: std::sync::Arc::default(),
        }
    }

    /// How many texts this fake embedder and its clones have embedded, so a
    /// test can prove that nothing was embedded. Always 0 for real embedders.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn embedded_texts(&self) -> usize {
        match self {
            Self::Fake { embedded, .. } => embedded.load(std::sync::atomic::Ordering::SeqCst),
            _ => 0,
        }
    }

    /// Dimensionality of the vectors this embedder produces.
    #[must_use]
    pub const fn dims(&self) -> usize {
        match self {
            Self::OpenAi { .. } => OPENAI_DIMS,
            Self::Ollama => OLLAMA_DIMS,
            #[cfg(any(test, feature = "test-util"))]
            Self::Fake { dims, .. } => *dims,
        }
    }

    /// The model name (recorded in sync state).
    #[must_use]
    pub const fn model_name(&self) -> &'static str {
        match self {
            Self::OpenAi { .. } => OPENAI_MODEL,
            Self::Ollama => OLLAMA_MODEL,
            #[cfg(any(test, feature = "test-util"))]
            Self::Fake { .. } => "fake-embedder",
        }
    }

    /// Embed a single text.
    ///
    /// # Errors
    /// Returns error if the embedding API call fails or returns empty.
    pub async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let batch = self.embed_batch(&[text.to_string()]).await?;
        batch
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("empty embedding response"))
    }

    /// Embed a batch of texts.
    ///
    /// # Errors
    /// Returns error if the embedding API call fails.
    pub async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        match self {
            Self::OpenAi { key } => embed_openai(texts, key).await,
            Self::Ollama => embed_ollama(texts).await,
            #[cfg(any(test, feature = "test-util"))]
            Self::Fake { dims, embedded } => {
                embedded.fetch_add(texts.len(), std::sync::atomic::Ordering::SeqCst);
                Ok(texts.iter().map(|t| fake_vector(t, *dims)).collect())
            }
        }
    }
}

// Hand-written so the OpenAI API key never reaches logs or panic messages.
impl std::fmt::Debug for Embedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Embedder")
            .field("model", &self.model_name())
            .field("dims", &self.dims())
            .finish()
    }
}

/// Hash `text` into a fixed-size vector with components in [-1, 1]. Identical
/// text always gives an identical vector.
#[cfg(any(test, feature = "test-util"))]
fn fake_vector(text: &str, dims: usize) -> Vec<f32> {
    let mut base: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        base ^= u64::from(b);
        base = base.wrapping_mul(0x0100_0000_01b3);
    }
    (0..dims)
        .map(|i| {
            let mut x = base ^ (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            x ^= x >> 31;
            x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x ^= x >> 29;
            #[allow(clippy::cast_precision_loss)]
            let unit = (x % 2001) as f32 / 1000.0 - 1.0;
            unit
        })
        .collect()
}

#[derive(Serialize)]
struct OpenAIReq<'a> {
    model: &'a str,
    input: &'a [String],
}
#[derive(Deserialize)]
struct OpenAIResp {
    data: Vec<OpenAIData>,
}
#[derive(Deserialize)]
struct OpenAIData {
    embedding: Vec<f32>,
}

/// Turn a failed request into an error that names the endpoint, and says so
/// plainly when it was the timeout that fired.
fn request_error(endpoint: &str, timeout: Duration, err: &reqwest::Error) -> anyhow::Error {
    if err.is_timeout() {
        anyhow!(
            "embedding endpoint {endpoint} did not respond within {}s",
            timeout.as_secs()
        )
    } else {
        anyhow!("embedding request to {endpoint} failed: {err}")
    }
}

fn http_client(timeout: Duration) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout);
    // Tests talk to a local listener; an `HTTP_PROXY` in the environment
    // would otherwise route them through a real proxy.
    #[cfg(test)]
    let builder = builder.no_proxy();
    builder
        .build()
        .context("cannot build the embedding HTTP client")
}

/// Check that the `OpenAI` endpoint answers with a success status. A timeout,
/// connection failure or error status is returned as an error.
async fn probe_openai(url: &str, key: &str, timeout: Duration) -> Result<()> {
    let client = http_client(timeout)?;
    let resp = client
        .post(url)
        .header("Authorization", format!("Bearer {key}"))
        .json(&OpenAIReq {
            model: OPENAI_MODEL,
            input: &["test".to_string()],
        })
        .send()
        .await
        .map_err(|e| request_error(url, timeout, &e))?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(anyhow!("OpenAI endpoint {url} returned {}", resp.status()))
    }
}

async fn embed_openai(texts: &[String], key: &str) -> Result<Vec<Vec<f32>>> {
    embed_openai_at(OPENAI_EMBED_URL, key, OPENAI_EMBED_TIMEOUT, texts).await
}

async fn embed_openai_at(
    url: &str,
    key: &str,
    timeout: Duration,
    texts: &[String],
) -> Result<Vec<Vec<f32>>> {
    let resp: OpenAIResp = http_client(timeout)?
        .post(url)
        .header("Authorization", format!("Bearer {key}"))
        .json(&OpenAIReq {
            model: OPENAI_MODEL,
            input: texts,
        })
        .send()
        .await
        .map_err(|e| request_error(url, timeout, &e))?
        .json()
        .await
        .map_err(|e| request_error(url, timeout, &e))?;
    Ok(resp.data.into_iter().map(|d| d.embedding).collect())
}

#[derive(Serialize)]
struct OllamaReq<'a> {
    model: &'a str,
    input: &'a [String],
}
#[derive(Deserialize)]
struct OllamaResp {
    embeddings: Vec<Vec<f32>>,
}

async fn embed_ollama(texts: &[String]) -> Result<Vec<Vec<f32>>> {
    embed_ollama_at(OLLAMA_URL, OLLAMA_EMBED_TIMEOUT, texts).await
}

async fn embed_ollama_at(url: &str, timeout: Duration, texts: &[String]) -> Result<Vec<Vec<f32>>> {
    let resp: OllamaResp = http_client(timeout)?
        .post(url)
        .json(&OllamaReq {
            model: OLLAMA_MODEL,
            input: texts,
        })
        .send()
        .await
        .map_err(|e| request_error(url, timeout, &e))?
        .json()
        .await
        .map_err(|e| request_error(url, timeout, &e))?;
    Ok(resp.embeddings)
}

fn api_key() -> Option<String> {
    std::env::var("OPENAI_API_KEY").ok().or_else(|| {
        let path = dirs::home_dir()?.join(".config/openai/api_key");
        std::fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::{embed_ollama_at, embed_openai_at, probe_openai};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    /// A local endpoint that accepts connections but never answers. The
    /// listener stays bound (the kernel completes the handshake from its
    /// backlog), so the client sends its request and then waits.
    fn silent_endpoint() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/embed", listener.local_addr().unwrap());
        (listener, url)
    }

    const SHORT: Duration = Duration::from_millis(300);
    const BOUND: Duration = Duration::from_secs(10);

    #[tokio::test]
    async fn probe_gives_up_on_a_silent_endpoint_within_its_timeout() {
        let (_silent, url) = silent_endpoint();
        let started = Instant::now();
        let err = probe_openai(&url, "test-key", SHORT).await.unwrap_err();
        assert!(
            started.elapsed() < BOUND,
            "probe hung for {:?}",
            started.elapsed()
        );
        let msg = format!("{err:#}");
        assert!(msg.contains(&url), "error should name the endpoint: {msg}");
        assert!(
            msg.contains("did not respond"),
            "error should say it timed out: {msg}"
        );
    }

    #[tokio::test]
    async fn openai_embedding_times_out_with_an_error_naming_the_endpoint() {
        let (_silent, url) = silent_endpoint();
        let started = Instant::now();
        let err = embed_openai_at(&url, "test-key", SHORT, &["hello".to_string()])
            .await
            .unwrap_err();
        assert!(
            started.elapsed() < BOUND,
            "embedding hung for {:?}",
            started.elapsed()
        );
        let msg = format!("{err:#}");
        assert!(msg.contains(&url), "error should name the endpoint: {msg}");
        assert!(
            msg.contains("did not respond"),
            "error should say it timed out: {msg}"
        );
    }

    #[tokio::test]
    async fn ollama_embedding_times_out_with_an_error_naming_the_endpoint() {
        let (_silent, url) = silent_endpoint();
        let started = Instant::now();
        let err = embed_ollama_at(&url, SHORT, &["hello".to_string()])
            .await
            .unwrap_err();
        assert!(
            started.elapsed() < BOUND,
            "embedding hung for {:?}",
            started.elapsed()
        );
        let msg = format!("{err:#}");
        assert!(msg.contains(&url), "error should name the endpoint: {msg}");
        assert!(
            msg.contains("did not respond"),
            "error should say it timed out: {msg}"
        );
    }
}
