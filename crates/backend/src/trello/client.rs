//! Minimal Trello REST client — only the calls the vault sync needs.
//!
//! Auth is key + token in an `Authorization: OAuth ...` header on every
//! request, per Trello's token-based scheme
//! (<https://developer.atlassian.com/cloud/trello/rest/>). They never go in the
//! URL: reqwest's error text includes the URL, and the sync logs that text.

use reqwest::header::{HeaderValue, AUTHORIZATION};
use serde::Deserialize;

const API: &str = "https://api.trello.com/1";

/// A list (column) on the board.
#[derive(Debug, Clone, Deserialize)]
pub struct List {
    pub id: String,
    pub name: String,
}

/// A card, including archived ones (`closed`).
#[derive(Debug, Clone, Deserialize)]
pub struct Card {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub desc: String,
    #[serde(rename = "idList")]
    pub id_list: String,
    #[serde(default)]
    pub closed: bool,
}

pub struct TrelloClient {
    http: reqwest::Client,
    base: String,
    /// The `Authorization` header, marked sensitive so `Debug` hides it.
    auth: HeaderValue,
    board: String,
}

impl TrelloClient {
    /// Credentials come from config, falling back to the environment.
    ///
    /// # Errors
    /// Returns an error when key, token or board id is missing.
    pub fn from_config() -> anyhow::Result<Self> {
        let cfg = &pasta_common::config::get().trello;
        let key = or_env(&cfg.api_key, "TRELLO_API_KEY");
        let token = or_env(&cfg.token, "TRELLO_TOKEN");
        let board = or_env(&cfg.board_id, "TRELLO_BOARD_ID");

        for (name, value) in [("api_key", &key), ("token", &token), ("board_id", &board)] {
            if value.is_empty() {
                anyhow::bail!("trello {name} is not configured");
            }
        }

        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
        Self::new(API, &key, &token, board, http)
    }

    /// A client for the API at `base`. Tests point this at a local listener.
    ///
    /// # Errors
    /// Returns an error when the key or token holds a character that can't sit
    /// inside the header's quoted values. The error never quotes the value.
    fn new(
        base: &str,
        key: &str,
        token: &str,
        board: String,
        http: reqwest::Client,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            http,
            base: base.to_string(),
            auth: auth_header(key, token)?,
            board,
        })
    }

    /// Lists on the configured board, in board order.
    ///
    /// # Errors
    /// Returns an error if the request fails or the board is not accessible.
    pub async fn lists(&self) -> anyhow::Result<Vec<List>> {
        let url = format!("{}/boards/{}/lists", self.base, self.board);
        let resp = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.auth.clone())
            .query(&[("fields", "name"), ("filter", "open")])
            .send()
            .await?;
        Ok(check(resp).await?.json().await?)
    }

    /// Create a list at the end of the board.
    ///
    /// # Errors
    /// Returns an error if the request fails.
    pub async fn create_list(&self, name: &str) -> anyhow::Result<List> {
        let resp = self
            .http
            .post(format!("{}/lists", self.base))
            .header(AUTHORIZATION, self.auth.clone())
            .query(&[
                ("idBoard", self.board.as_str()),
                ("name", name),
                ("pos", "bottom"),
            ])
            .send()
            .await?;
        Ok(check(resp).await?.json().await?)
    }

    /// Every card on the board, archived ones included.
    ///
    /// # Errors
    /// Returns an error if the request fails.
    pub async fn cards(&self) -> anyhow::Result<Vec<Card>> {
        let url = format!("{}/boards/{}/cards", self.base, self.board);
        let resp = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.auth.clone())
            .query(&[("filter", "all"), ("fields", "name,desc,idList,closed")])
            .send()
            .await?;
        Ok(check(resp).await?.json().await?)
    }

    /// Create a card at the top of `list_id`.
    ///
    /// # Errors
    /// Returns an error if the request fails.
    pub async fn create_card(&self, list_id: &str, name: &str, desc: &str) -> anyhow::Result<Card> {
        let resp = self
            .http
            .post(format!("{}/cards", self.base))
            .header(AUTHORIZATION, self.auth.clone())
            .query(&[
                ("idList", list_id),
                ("name", name),
                ("desc", desc),
                ("pos", "top"),
            ])
            .send()
            .await?;
        Ok(check(resp).await?.json().await?)
    }

    /// Move a card to another list.
    ///
    /// # Errors
    /// Returns an error if the request fails.
    pub async fn move_card(&self, card_id: &str, list_id: &str) -> anyhow::Result<()> {
        let resp = self
            .http
            .put(format!("{}/cards/{card_id}", self.base))
            .header(AUTHORIZATION, self.auth.clone())
            .query(&[("idList", list_id)])
            .send()
            .await?;
        check(resp).await.map(|_| ())
    }

    /// Archive a card.
    ///
    /// # Errors
    /// Returns an error if the request fails.
    pub async fn archive_card(&self, card_id: &str) -> anyhow::Result<()> {
        let resp = self
            .http
            .put(format!("{}/cards/{card_id}", self.base))
            .header(AUTHORIZATION, self.auth.clone())
            .query(&[("closed", "true")])
            .send()
            .await?;
        check(resp).await.map(|_| ())
    }
}

/// Trello's OAuth-style header. It carries the key and token outside the URL,
/// so a transport error (which reqwest words with the full URL) can't print
/// them.
fn auth_header(key: &str, token: &str) -> anyhow::Result<HeaderValue> {
    for (name, value) in [("api_key", key), ("token", token)] {
        if !value
            .chars()
            .all(|c| c.is_ascii_graphic() && c != '"' && c != '\\')
        {
            anyhow::bail!("trello {name} contains a character that is not allowed");
        }
    }
    let mut header = HeaderValue::from_str(&format!(
        "OAuth oauth_consumer_key=\"{key}\", oauth_token=\"{token}\""
    ))?;
    header.set_sensitive(true);
    Ok(header)
}

/// Config value if set, else the environment variable, else empty.
fn or_env(configured: &str, env_key: &str) -> String {
    if configured.is_empty() {
        std::env::var(env_key).unwrap_or_default()
    } else {
        configured.to_string()
    }
}

/// Turn a non-2xx response into an error carrying Trello's message, which is
/// plain text like `invalid key` or `unauthorized card permission requested`.
async fn check(resp: reqwest::Response) -> anyhow::Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    anyhow::bail!("trello api {status}: {}", body.trim());
}

#[cfg(test)]
mod tests {
    use super::{auth_header, TrelloClient};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;

    const KEY: &str = "key-SECRET-abc123";
    const TOKEN: &str = "token-SECRET-xyz789";
    const BOARD: &str = "board1";

    /// A client for a local listener. `no_proxy` keeps an `HTTP_PROXY` in the
    /// environment from routing the test through a real proxy.
    fn client(base: &str) -> TrelloClient {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("test client");
        TrelloClient::new(base, KEY, TOKEN, BOARD.to_string(), http).expect("client")
    }

    /// Read one request head (up to the blank line) from the socket.
    async fn read_head(sock: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut chunk = [0u8; 1024];
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut chunk).await.expect("read request");
            if n == 0 {
                break;
            }
            head.extend_from_slice(&chunk[..n]);
        }
        String::from_utf8_lossy(&head).into_owned()
    }

    /// A local server for one request. With `reply` it answers with that JSON
    /// body; without it, it drops the connection. Either way it returns the
    /// request head it received.
    async fn one_shot(reply: Option<&'static str>) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}/1", listener.local_addr().expect("addr"));
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let head = read_head(&mut sock).await;
            if let Some(body) = reply {
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(response.as_bytes())
                    .await
                    .expect("write reply");
            }
            drop(sock);
            head
        });
        (base, server)
    }

    /// The value of the first header named `name` in a request head.
    fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then_some(value.trim())
        })
    }

    #[tokio::test]
    async fn dropped_connection_error_names_neither_key_nor_token() {
        let (base, server) = one_shot(None).await;

        let err = client(&base).lists().await.unwrap_err();
        server.await.expect("server task");

        let texts = [format!("{err}"), format!("{err:#}"), format!("{err:?}")];
        for text in &texts {
            assert!(
                !text.contains(KEY) && !text.contains(TOKEN),
                "credentials in error: {text}"
            );
        }
        assert!(
            texts[1].contains(&format!("/boards/{BOARD}/lists")),
            "error should still name the request: {}",
            texts[1]
        );
    }

    #[tokio::test]
    async fn requests_send_credentials_in_an_authorization_header() {
        let body = r#"[{"id":"l1","name":"Today"}]"#;
        let (base, server) = one_shot(Some(body)).await;

        let lists = client(&base).lists().await.expect("lists");
        let head = server.await.expect("server task");

        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].name, "Today");
        let request_line = head.lines().next().unwrap_or_default();
        assert!(
            !request_line.contains(KEY) && !request_line.contains(TOKEN),
            "credentials in request line: {request_line}"
        );
        assert_eq!(
            header(&head, "authorization"),
            Some(format!("OAuth oauth_consumer_key=\"{KEY}\", oauth_token=\"{TOKEN}\"").as_str()),
            "request head: {head}"
        );
    }

    #[test]
    fn auth_header_rejects_characters_that_break_it_without_quoting_them() {
        for bad in ["a\"b", "a\\b", "a\r\nX-Evil: 1", "a b"] {
            let err = auth_header(bad, TOKEN).expect_err(bad).to_string();
            assert!(err.contains("api_key"), "{err}");
            assert!(!err.contains(bad), "value in error: {err}");
            assert!(auth_header(KEY, bad).is_err(), "token {bad:?} accepted");
        }
    }

    #[test]
    fn debug_output_hides_the_authorization_header() {
        let header = auth_header(KEY, TOKEN).expect("header");
        assert!(header.is_sensitive());
        let request = reqwest::Client::new()
            .get("http://127.0.0.1/1")
            .header(reqwest::header::AUTHORIZATION, header);
        let text = format!("{request:?}");
        assert!(!text.contains(KEY) && !text.contains(TOKEN), "{text}");
    }
}
