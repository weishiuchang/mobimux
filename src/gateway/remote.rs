//! A client for remote MCP servers over streamable HTTP: one session per connection, requests
//! answered as JSON or as a server-sent event stream.

use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use url::{Host, Url};

use zeroize::Zeroizing;

use super::oauth::{read_limited, secure_url};

/// The protocol revision mobimux asks for; the server answers with the one it speaks.
pub const PROTOCOL: &str = "2025-06-18";

/// The most of one answer read: tool results can carry files.
const ANSWER_MAX: usize = 32 * 1024 * 1024;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// One MCP session with a remote server.
#[derive(Clone, Debug, Default)]
pub struct Session {
    /// The server's `Mcp-Session-Id`, when it keeps sessions.
    pub id: Option<String>,
    pub version: String,
}

/// Gets a server's address if mobimux may reach it with nothing secret: https, or plain HTTP to
/// this machine or the local network (a `.local` name, or a loopback, private or link-local
/// address), as a server on the home network gives. A sign-in or a token goes only where
/// [`secure_url`] allows.
///
/// Thrown also when the address holds a user name or password, which would be sent with every
/// request and kept outside the passkey's lock; the error leaves such an address out.
pub fn open_url(url: &str) -> Result<Url> {
    let u = Url::parse(url).map_err(|e| anyhow!("not an address: {e}"))?;
    if !u.username().is_empty() || u.password().is_some() {
        bail!(
            "give the server's address without a user name or password: mobimux keeps none in an address"
        );
    }
    match u.scheme() {
        "https" => Ok(u),
        "http" if on_local_network(&u) => Ok(u),
        _ => bail!(
            "{url} is not an https address, nor plain HTTP to this machine or the local network"
        ),
    }
}

/// Checks whether an address names this machine or the local network.
fn on_local_network(u: &Url) -> bool {
    match u.host() {
        Some(Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d == "localhost" || d.ends_with(".local")
        }
        Some(Host::Ipv4(a)) => a.is_loopback() || a.is_private() || a.is_link_local(),
        Some(Host::Ipv6(a)) => a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local(),
        None => false,
    }
}

/// Checks that a server asking for a sign-in may be signed in to: only where [`secure_url`]
/// allows, so that no sign-in or token crosses a network unencrypted.
pub fn may_sign_in(url: &str) -> Result<()> {
    secure_url(url).map(drop).map_err(|_| {
        anyhow!(
            "{url} asks for a sign-in, and mobimux signs in only over https: give its https address."
        )
    })
}

/// The server wants a (fresh) access token. Carries its `WWW-Authenticate` challenge.
#[derive(Debug)]
pub struct Unauthorized(pub Option<String>);

impl std::fmt::Display for Unauthorized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the server asks for a sign-in")
    }
}

impl std::error::Error for Unauthorized {}

/// The server forgot the session: start a new one.
#[derive(Debug)]
pub struct Gone;

impl std::fmt::Display for Gone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the server ended the session")
    }
}

impl std::error::Error for Gone {}

/// One remote server, reached with an access token when it needs one.
pub struct Remote<'a> {
    pub http: &'a reqwest::Client,
    pub url: &'a str,
    pub token: Option<&'a str>,
}

impl Remote<'_> {
    fn post(&self, session: Option<&Session>, body: &Value) -> Result<reqwest::RequestBuilder> {
        let url = match self.token {
            Some(_) => secure_url(self.url)?,
            None => open_url(self.url)?,
        };
        let mut req = self
            .http
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(body.to_string());
        if let Some(t) = self.token {
            req = req.bearer_auth(t);
        }
        if let Some(s) = session {
            req = req.header("MCP-Protocol-Version", &s.version);
            if let Some(id) = &s.id {
                req = req.header("Mcp-Session-Id", id);
            }
        }
        Ok(req)
    }

    /// Sends one request and reads its result, with the session id the server gave.
    async fn request(
        &self,
        session: Option<&Session>,
        method: &str,
        params: Value,
    ) -> Result<(Value, Option<String>)> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        self.request_as(session, id, method, params).await
    }

    async fn request_as(
        &self,
        session: Option<&Session>,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<(Value, Option<String>)> {
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        // Errors leave the address out: a server's address can hold a key.
        let resp = self
            .post(session, &body)?
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("reaching the server")?;
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            let challenge = resp
                .headers()
                .get("www-authenticate")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            return Err(Unauthorized(challenge).into());
        }
        if status == reqwest::StatusCode::NOT_FOUND && session.and_then(|s| s.id.as_ref()).is_some()
        {
            return Err(Gone.into());
        }
        let session_id = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let stream = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.starts_with("text/event-stream"));
        if !status.is_success() {
            let text = read_limited(resp, 64 * 1024).await.unwrap_or_default();
            bail!(
                "the server answered {status}: {}",
                String::from_utf8_lossy(&text)
                    .chars()
                    .take(300)
                    .collect::<String>()
            );
        }
        let answer = if stream {
            read_events(resp, id).await?
        } else {
            let body = read_limited(resp, ANSWER_MAX).await?;
            let v: Value =
                serde_json::from_slice(&body).context("the server's answer is not JSON")?;
            // A batch holds the answer among others.
            match v {
                Value::Array(items) => items
                    .into_iter()
                    .find(|m| m.get("id") == Some(&json!(id)))
                    .context("the server's answer is missing")?,
                v => v,
            }
        };
        if let Some(e) = answer.get("error") {
            let msg = e
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("an error");
            bail!("the server refused: {msg}");
        }
        Ok((
            answer.get("result").cloned().unwrap_or(Value::Null),
            session_id,
        ))
    }

    async fn notify(&self, session: &Session, method: &str) -> Result<()> {
        let body = json!({"jsonrpc": "2.0", "method": method});
        let resp = self
            .post(Some(session), &body)?
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(Unauthorized(None).into());
        }
        Ok(())
    }

    /// Opens a session.
    pub async fn initialize(&self) -> Result<Session> {
        let params = json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": {"name": "mobimux", "version": env!("CARGO_PKG_VERSION")},
        });
        let (result, id) = self.request(None, "initialize", params).await?;
        let version = result
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .unwrap_or(PROTOCOL)
            .to_string();
        let session = Session { id, version };
        self.notify(&session, "notifications/initialized").await?;
        Ok(session)
    }

    /// Every tool the server offers.
    pub async fn tools(&self, session: &Session) -> Result<Vec<Value>> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        // A server that never ends its list stops here.
        for _ in 0..50 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let (result, _) = self.request(Some(session), "tools/list", params).await?;
            if let Some(list) = result.get("tools").and_then(|t| t.as_array()) {
                tools.extend(list.iter().cloned());
            }
            cursor = result
                .get("nextCursor")
                .and_then(|c| c.as_str())
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(tools)
    }

    /// Calls one tool; its result as the server gave it. Dropped before the answer (the agent
    /// cancelled), it tells the server: with streamable HTTP, a closed request is no cancel.
    pub async fn call(&self, session: &Session, name: &str, arguments: Value) -> Result<Value> {
        let params = json!({"name": name, "arguments": arguments});
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let mut cancel = Cancel {
            http: self.http.clone(),
            url: self.url.to_string(),
            token: self.token.map(|t| Zeroizing::new(t.to_string())),
            session: session.clone(),
            id,
            armed: true,
        };
        let answer = self
            .request_as(Some(session), id, "tools/call", params)
            .await;
        cancel.armed = false;
        Ok(answer?.0)
    }
}

/// Sends `notifications/cancelled` for a call dropped before its answer.
struct Cancel {
    http: reqwest::Client,
    url: String,
    token: Option<Zeroizing<String>>,
    session: Session,
    id: u64,
    armed: bool,
}

impl Drop for Cancel {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let http = self.http.clone();
        let url = std::mem::take(&mut self.url);
        let token = self.token.take();
        let session = std::mem::take(&mut self.session);
        let id = self.id;
        rt.spawn(async move {
            let r = Remote {
                http: &http,
                url: &url,
                token: token.as_deref().map(|t| t.as_str()),
            };
            let body = json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": {"requestId": id, "reason": "the agent cancelled it"},
            });
            if let Ok(req) = r.post(Some(&session), &body) {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(10), req.send()).await;
            }
        });
    }
}

/// Reads a server-sent event stream until the answer to request `id` arrives.
async fn read_events(mut resp: reqwest::Response, id: u64) -> Result<Value> {
    let mut buf: Vec<u8> = Vec::new();
    let mut read = 0usize;
    // How far `buf` was searched for an event's end, so each byte is looked at about once.
    let mut searched = 0usize;
    let want = json!(id);
    loop {
        let Some(chunk) = resp
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)
            .context("reading the server's events")?
        else {
            bail!("the server ended its events without an answer");
        };
        read += chunk.len();
        if read > ANSWER_MAX {
            bail!("the answer is too large");
        }
        buf.extend_from_slice(&chunk);
        loop {
            let Some((end, skip)) = event_end(&buf, searched) else {
                // An ending can start in the last 3 bytes and finish in the next chunk.
                searched = buf.len().saturating_sub(3);
                break;
            };
            searched = 0;
            let event: Vec<u8> = buf.drain(..end + skip).take(end).collect();
            let text = String::from_utf8_lossy(&event);
            let data: Vec<&str> = text
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(|d| d.strip_prefix(' ').unwrap_or(d))
                .collect();
            if data.is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(&data.join("\n")) else {
                continue;
            };
            if msg.get("id") == Some(&want)
                && (msg.get("result").is_some() || msg.get("error").is_some())
            {
                return Ok(msg);
            }
        }
    }
}

/// Where the first event in `buf` ends, and how long its blank-line ending is, looking from
/// `from` on (no event ends before it).
fn event_end(buf: &[u8], from: usize) -> Option<(usize, usize)> {
    let rest = buf.get(from..)?;
    // One pass: the first blank line, `\n\n` or `\r\n\r\n`.
    let at = rest.iter().enumerate().position(|(i, b)| {
        *b == b'\n' && (rest.get(i + 1) == Some(&b'\n') || rest[i + 1..].starts_with(b"\r\n"))
    })?;
    let skip = if rest[at + 1] == b'\n' { 2 } else { 3 };
    // `\r\n\r\n`: the event ends at the first `\r`.
    if skip == 3 && at > 0 && rest[at - 1] == b'\r' {
        return Some((from + at - 1, 4));
    }
    Some((from + at, skip))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_end_at_a_blank_line() {
        assert_eq!(event_end(b"data: 1\n\ndata: 2", 0), Some((7, 2)));
        assert_eq!(event_end(b"data: 1\r\n\r\n", 0), Some((7, 4)));
        assert_eq!(event_end(b"data: 1\n", 0), None);
        assert_eq!(event_end(b"data: 1\n\n", 5), Some((7, 2)));
        assert_eq!(event_end(b"data: 1\n", 9), None);
    }

    #[test]
    fn plain_http_reaches_only_this_machine_and_the_local_network() {
        for url in [
            "https://example.com/mcp",
            "http://localhost:8080/mcp",
            "http://127.0.0.1:8080/mcp",
            "http://[::1]:8080/mcp",
            "http://box.local:8080/mcp/Home%20Alarms",
            "http://BOX.LOCAL./mcp",
            "http://192.168.1.20:8080/mcp",
            "http://10.1.2.3/mcp",
            "http://172.20.0.1/mcp",
            "http://169.254.1.1/mcp",
            "http://[fd12:3456::1]/mcp",
            "http://[fe80::1]/mcp",
        ] {
            assert!(open_url(url).is_ok(), "{url}");
        }
        for url in [
            "http://example.com/mcp",
            "http://box.local.example.com/mcp",
            "http://local/mcp",
            "http://8.8.8.8/mcp",
            "http://172.32.0.1/mcp",
            "http://100.64.0.1/mcp",
            "http://[2001:db8::1]/mcp",
            "ftp://box.local/mcp",
            "file:///etc/passwd",
            "box.local:8080/mcp",
        ] {
            assert!(open_url(url).is_err(), "{url}");
        }
        for url in [
            "https://someone:hunter2@example.com/mcp",
            "http://someone:hunter2@box.local/mcp",
            "http://:hunter2@127.0.0.1/mcp",
            "http://someone@box.local/mcp",
            "http://someone:hunter2@box.local:99999/mcp",
        ] {
            let e = format!("{:#}", open_url(url).unwrap_err());
            assert!(!e.contains("hunter2") && !e.contains("someone"), "{e}");
        }
        // A sign-in goes over https, or to this machine by its own name for itself.
        assert!(may_sign_in("https://example.com/mcp").is_ok());
        assert!(may_sign_in("http://127.0.0.1:9/mcp").is_ok());
        let e = may_sign_in("http://box.local:8080/mcp").unwrap_err();
        assert!(e.to_string().contains("signs in only over https"), "{e}");
    }
}
