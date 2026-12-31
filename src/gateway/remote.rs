//! A client for remote MCP servers over streamable HTTP, requests answered as JSON or as a
//! server-sent event stream. It speaks two kinds of the protocol: [`STATELESS`], where every
//! request says all the server needs and a tool call may come back as a question for the owner,
//! and the ones before it, which open a session with `initialize`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use url::{Host, Url};

use zeroize::Zeroizing;

use super::oauth::{read_limited, secure_url};

/// The stateless protocol revision, used with every server that speaks it.
const STATELESS: &str = "2026-07-28";
/// The revision asked for with `initialize`; the server answers with the one it speaks.
const PROTOCOL: &str = "2025-06-18";
/// How long a server gets to say whether it speaks [`STATELESS`]: one that does not may stay silent.
const DISCOVER_WAIT: Duration = Duration::from_secs(10);
/// The error of a server that does not speak the revision a request names.
const UNSUPPORTED_VERSION: i64 = -32022;
/// How often a call is sent again because the server only wants its own state back.
const STATE_ROUNDS: usize = 5;
/// The most choices a server's question may have.
const CHOICES_MAX: usize = 12;

/// The most of one answer read: tool results can carry files.
const ANSWER_MAX: usize = 32 * 1024 * 1024;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// How to talk to a remote server: the revision it speaks and, before [`STATELESS`], its session.
#[derive(Clone, Debug, Default)]
pub struct Session {
    /// The server's `Mcp-Session-Id`, when it keeps sessions.
    pub id: Option<String>,
    pub version: String,
}

impl Session {
    /// For a server known to speak the stateless protocol.
    pub fn none() -> Self {
        Self {
            id: None,
            version: STATELESS.into(),
        }
    }

    fn stateless(&self) -> bool {
        self.version == STATELESS
    }
}

/// What a tool call came to.
#[derive(Debug)]
pub enum Called {
    /// Its result, as the server gave it.
    Done(Value),
    /// The server ran nothing yet: it wants the owner's answer first.
    Asks(Question),
}

/// A server's question to the owner about a call, answered by picking one of its choices.
#[derive(Debug)]
pub struct Question {
    /// What the call would do, in the server's words (Markdown).
    pub message: String,
    pub title: Option<String>,
    /// The labels to pick from. The server's own ways of saying no are left out: saying no means
    /// that the call is not sent again.
    pub choices: Vec<String>,
    values: Vec<Value>,
    /// The id of the request in the server's result, and the field its form wants, if any.
    key: String,
    field: Option<String>,
    state: Option<Value>,
}

/// An answered question, to send with the same call again.
#[derive(Debug)]
pub struct Reply {
    responses: Option<Value>,
    /// The server's own state, given back as it came.
    state: Option<Value>,
}

impl Question {
    /// Reads the one question mobimux can show from an `input_required` result: a form with
    /// nothing to fill in, or with one choice to make.
    fn read(result: &Value) -> Result<Self> {
        let cannot = || {
            anyhow!(
                "The server asks for details mobimux cannot show the owner, so nothing was done."
            )
        };
        let requests = result
            .get("inputRequests")
            .and_then(Value::as_object)
            .filter(|r| r.len() == 1)
            .ok_or_else(cannot)?;
        let (key, request) = requests.iter().next().ok_or_else(cannot)?;
        let params = &request["params"];
        let mode = params.get("mode").and_then(Value::as_str);
        if request["method"] != "elicitation/create" || mode.is_some_and(|m| m != "form") {
            return Err(cannot());
        }
        let text = |v: &Value| v.as_str().map(str::to_string);
        let fields = params["requestedSchema"]["properties"].as_object();
        let mut fields = fields.into_iter().flatten();
        let (field, title, picks) = match (fields.next(), fields.next()) {
            (None, _) => (None, None, vec![(json!({}), "Allow".to_string())]),
            (Some((name, f)), None) => (Some(name.clone()), text(&f["title"]), picks(f)),
            _ => return Err(cannot()),
        };
        let (values, choices): (Vec<Value>, Vec<String>) = picks
            .into_iter()
            .filter(|(v, _)| !v.as_str().is_some_and(|v| v.starts_with("DENY")))
            .unzip();
        if choices.is_empty() || choices.len() > CHOICES_MAX {
            return Err(cannot());
        }
        Ok(Self {
            message: text(&params["message"]).unwrap_or_default(),
            title,
            choices,
            values,
            key: key.clone(),
            field,
            state: result.get("requestState").cloned(),
        })
    }

    /// The reply that picks choice `i`, if there is one.
    pub fn pick(&self, i: usize) -> Option<Reply> {
        let value = self.values.get(i)?;
        let content = match &self.field {
            Some(f) => json!({ f: value }),
            None => json!({}),
        };
        Some(Reply {
            responses: Some(json!({ &self.key: {"action": "accept", "content": content} })),
            state: self.state.clone(),
        })
    }
}

/// The values a form's field takes, each with its label; none for one that is not a choice.
fn picks(field: &Value) -> Vec<(Value, String)> {
    let label = |v: &Value, name: Option<&Value>| {
        let name = name.and_then(Value::as_str).or(v.as_str());
        name.unwrap_or_default().to_string()
    };
    if field["type"] == "boolean" {
        return vec![(json!(true), "Yes".into()), (json!(false), "No".into())];
    }
    if let Some(values) = field["enum"].as_array() {
        let names = &field["enumNames"];
        return values
            .iter()
            .enumerate()
            .map(|(i, v)| (v.clone(), label(v, names.get(i))))
            .collect();
    }
    let options = field["oneOf"].as_array();
    options
        .into_iter()
        .flatten()
        .map(|o| (o["const"].clone(), label(&o["const"], o.get("title"))))
        .collect()
}

/// An argument a server wants repeated in a header (`x-mcp-header` in the tool's schema): the
/// header's name and where in the arguments its value is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderArg {
    name: String,
    path: Vec<String>,
}

/// Every argument of a tool that goes into a header too.
///
/// Thrown for a tool the protocol says to leave out: a name that is no header's, one used twice,
/// or an argument that is no text, whole number or yes/no, or is not always at the same place.
pub fn header_args(schema: &Value) -> Result<Vec<HeaderArg>> {
    fn marks(v: &Value) -> usize {
        match v {
            Value::Object(m) => {
                usize::from(m.contains_key("x-mcp-header")) + m.values().map(marks).sum::<usize>()
            }
            Value::Array(a) => a.iter().map(marks).sum(),
            _ => 0,
        }
    }
    fn walk(schema: &Value, path: &mut Vec<String>, out: &mut Vec<HeaderArg>) -> Result<()> {
        for (key, field) in schema["properties"].as_object().into_iter().flatten() {
            path.push(key.clone());
            if let Some(name) = field.get("x-mcp-header") {
                let name = name.as_str().unwrap_or_default();
                let header = format!("mcp-param-{name}").to_ascii_lowercase();
                let known = matches!(
                    field["type"].as_str(),
                    Some("string" | "integer" | "boolean")
                );
                if name.is_empty()
                    || !known
                    || reqwest::header::HeaderName::from_bytes(header.as_bytes()).is_err()
                    || out.iter().any(|a| a.name == header)
                {
                    bail!("argument {} cannot go into a header", path.join("."));
                }
                out.push(HeaderArg {
                    name: header,
                    path: path.clone(),
                });
            }
            walk(field, path, out)?;
            path.pop();
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(schema, &mut Vec::new(), &mut out)?;
    // A property may be called `x-mcp-header`; a mark anywhere else is one the walk missed.
    if marks(schema) != out.len() {
        bail!("an argument for a header is not always at the same place");
    }
    Ok(out)
}

impl HeaderArg {
    fn value(&self, args: &Value) -> Option<String> {
        match self.path.iter().try_fold(args, |v, k| v.get(k))? {
            Value::String(s) => Some(header_text(s)),
            v @ (Value::Bool(_) | Value::Number(_)) => Some(v.to_string()),
            _ => None,
        }
    }
}

/// Text as a header can carry it: as it is when plain, else in the protocol's Base64 form.
fn header_text(s: &str) -> String {
    let plain = s.bytes().all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
        && s.trim() == s
        && !(s.starts_with("=?base64?") && s.ends_with("?="));
    if plain {
        s.to_string()
    } else {
        format!("=?base64?{}?=", STANDARD.encode(s))
    }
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

/// A tool's answer as data: its structured content, or the JSON in its text.
pub fn structured(answer: &Value) -> Option<Value> {
    if answer["isError"] == true {
        return None;
    }
    if let Some(v) = answer.get("structuredContent").filter(|v| v.is_object()) {
        return Some(v.clone());
    }
    answer["content"]
        .as_array()?
        .iter()
        .filter_map(|c| c["text"].as_str())
        .find_map(|t| serde_json::from_str(t).ok())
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
            if s.stateless() {
                req = req.header("Mcp-Method", body["method"].as_str().unwrap_or_default());
                if let Some(name) = body["params"]["name"].as_str() {
                    req = req.header("Mcp-Name", header_text(name));
                }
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
        self.request_as(session, id, method, params, &[]).await
    }

    async fn request_as(
        &self,
        session: Option<&Session>,
        id: u64,
        method: &str,
        mut params: Value,
        headers: &[(String, String)],
    ) -> Result<(Value, Option<String>)> {
        let stateless = session.is_some_and(Session::stateless);
        if stateless {
            params["_meta"] = json!({
                "io.modelcontextprotocol/protocolVersion": STATELESS,
                "io.modelcontextprotocol/clientInfo": client_info(),
                "io.modelcontextprotocol/clientCapabilities": {"elicitation": {"form": {}}},
            });
        }
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut req = self.post(session, &body)?;
        for (name, value) in headers {
            req = req.header(name, value);
        }
        // Errors leave the address out: a server's address can hold a key.
        let resp = req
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
            // Stateless servers give their reason with an error status.
            if stateless
                && let Ok(v) = serde_json::from_slice::<Value>(&text)
                && let Some(e) = v.get("error")
            {
                return Err(refused(e));
            }
            let text = String::from_utf8_lossy(&text);
            // A web page is for a browser: it says no more than the status.
            if text.trim_start().starts_with('<') {
                bail!("the server answered {status}");
            }
            bail!(
                "the server answered {status}: {}",
                text.chars().take(300).collect::<String>()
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
            return Err(refused(e));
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

    /// Finds out how to talk to the server, opening a session if it keeps them.
    pub async fn connect(&self) -> Result<Session> {
        let stateless = Session {
            id: None,
            version: STATELESS.into(),
        };
        let asked = self.request(Some(&stateless), "server/discover", json!({}));
        match tokio::time::timeout(DISCOVER_WAIT, asked).await {
            Ok(Ok((found, _)))
                if found["supportedVersions"]
                    .as_array()
                    .is_some_and(|v| v.iter().any(|v| v == STATELESS)) =>
            {
                Ok(stateless)
            }
            // `initialize` would meet the same.
            Ok(Err(e))
                if e.is::<Unauthorized>()
                    || e.downcast_ref::<reqwest::Error>()
                        .is_some_and(reqwest::Error::is_connect) =>
            {
                Err(e)
            }
            _ => self.initialize().await,
        }
    }

    async fn initialize(&self) -> Result<Session> {
        let params = json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": client_info(),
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
        if session.stateless() {
            tools.retain(|t| match header_args(&t["inputSchema"]) {
                Ok(_) => true,
                Err(e) => {
                    tracing::warn!(tool = %t["name"], "left out a tool: {e:#}");
                    false
                }
            });
        }
        Ok(tools)
    }

    /// Calls one tool, with the owner's reply when the server asked for one. The server binds a
    /// reply to the arguments, so they must be the same as before.
    pub async fn call(
        &self,
        session: &Session,
        name: &str,
        arguments: &Value,
        headers: &[HeaderArg],
        reply: Option<&Reply>,
    ) -> Result<Called> {
        let mut params = json!({"name": name, "arguments": arguments});
        let mut headers_now = Vec::new();
        if session.stateless() {
            headers_now.extend(
                headers
                    .iter()
                    .filter_map(|h| Some((h.name.clone(), h.value(arguments)?))),
            );
            if let Some(r) = reply {
                if let Some(v) = &r.responses {
                    params["inputResponses"] = v.clone();
                }
                if let Some(v) = &r.state {
                    params["requestState"] = v.clone();
                }
            }
        }
        for _ in 0..STATE_ROUNDS {
            let result = self
                .call_once(session, params.clone(), &headers_now)
                .await?;
            if !session.stateless() || result["resultType"] != "input_required" {
                return Ok(Called::Done(result));
            }
            if result.get("inputRequests").is_some() {
                return Question::read(&result).map(Called::Asks);
            }
            params["requestState"] = result["requestState"].clone();
        }
        bail!("the server kept asking for the same call again")
    }

    /// Sends one call. Dropped before the answer (the agent cancelled), it tells a server with
    /// sessions, for which a closed request is no cancel; for a stateless one it is.
    async fn call_once(
        &self,
        session: &Session,
        params: Value,
        headers: &[(String, String)],
    ) -> Result<Value> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let mut cancel = Cancel {
            http: self.http.clone(),
            url: self.url.to_string(),
            token: self.token.map(|t| Zeroizing::new(t.to_string())),
            session: session.clone(),
            id,
            armed: !session.stateless(),
        };
        let answer = self
            .request_as(Some(session), id, "tools/call", params, headers)
            .await;
        cancel.armed = false;
        Ok(answer?.0)
    }
}

fn client_info() -> Value {
    json!({"name": "mobimux", "version": env!("CARGO_PKG_VERSION")})
}

/// The error of a request the server refused. One that no longer speaks the revision counts as
/// [`Gone`], so that the next try finds out again.
fn refused(e: &Value) -> anyhow::Error {
    if e["code"] == UNSUPPORTED_VERSION {
        return Gone.into();
    }
    let msg = e["message"].as_str().unwrap_or("an error");
    anyhow!("the server refused: {msg}")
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
