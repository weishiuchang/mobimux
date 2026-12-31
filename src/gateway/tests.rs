//! The gateway against a stand-in MCP server and its authorization server, on loopback: discovery,
//! client registration, sign-in, token refresh, grants, approvals, the vault across a restart,
//! and the MCP server the agents talk to.

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

use super::*;
use crate::testutil::until;

#[derive(Default)]
struct Fake {
    base: String,
    /// The access token the MCP server takes now.
    access: String,
    expires_in: u64,
    refreshes: usize,
    reject_refresh: bool,
    /// The metadata names another resource, or another issuer.
    other_resource: bool,
    other_issuer: bool,
    /// The MCP server has the alarm and timer tools instead.
    clock: bool,
    rejected: usize,
    revoked: Vec<String>,
    /// The `initialize` requests the MCP server answered.
    sessions: usize,
    calls: Vec<Value>,
    /// The stateless server's answers to its next calls; "did …" once they run out.
    asks: std::collections::VecDeque<Value>,
    verifiers: Vec<String>,
}

type Shared = Arc<Mutex<Fake>>;

fn json_response(v: Value) -> Response {
    ([("content-type", "application/json")], v.to_string()).into_response()
}

fn form(body: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

async fn resource_meta(State(f): State<Shared>) -> Response {
    let (base, other) = {
        let f = f.lock().unwrap();
        (f.base.clone(), f.other_resource)
    };
    json_response(json!({
        "resource": format!("{base}/{}", if other { "elsewhere" } else { "mcp" }),
        "authorization_servers": [base],
        "scopes_supported": ["mail.read", "mail.send"],
    }))
}

async fn server_meta(State(f): State<Shared>) -> Response {
    let (base, other) = {
        let f = f.lock().unwrap();
        (f.base.clone(), f.other_issuer)
    };
    json_response(json!({
        "issuer": if other { "https://issuer.example.com".to_string() } else { base.clone() },
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "revocation_endpoint": format!("{base}/revoke"),
        "registration_endpoint": format!("{base}/register"),
        "code_challenge_methods_supported": ["S256"],
    }))
}

async fn register(body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["token_endpoint_auth_method"], "none");
    json_response(json!({"client_id": "client-1"}))
}

async fn token(State(f): State<Shared>, body: Bytes) -> Response {
    let p = form(&body);
    let mut f = f.lock().unwrap();
    assert_eq!(p["client_id"], "client-1");
    match p["grant_type"].as_str() {
        "authorization_code" => {
            if p["code"] != "good-code" {
                return (
                    StatusCode::BAD_REQUEST,
                    json_response(json!({"error": "invalid_grant"})),
                )
                    .into_response();
            }
            f.verifiers.push(p["code_verifier"].clone());
            f.access = "at-0".into();
            json_response(
                json!({"access_token": "at-0", "expires_in": f.expires_in, "refresh_token": "rt-secret"}),
            )
        }
        "refresh_token" => {
            assert_eq!(p["refresh_token"], "rt-secret");
            if f.reject_refresh {
                f.rejected += 1;
                return (StatusCode::BAD_REQUEST, json_response(json!({"error": "invalid_grant", "error_description": "Token has been expired or revoked."}))).into_response();
            }
            f.refreshes += 1;
            f.access = format!("at-{}", f.refreshes);
            json_response(json!({"access_token": f.access, "expires_in": f.expires_in}))
        }
        other => panic!("grant {other}"),
    }
}

async fn revoke(State(f): State<Shared>, body: Bytes) -> Response {
    let p = form(&body);
    f.lock().unwrap().revoked.push(p["token"].clone());
    StatusCode::OK.into_response()
}

fn mcp_tools() -> Value {
    json!([
        {"name": "search", "description": "Find mail", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": true}},
        {"name": "label", "description": "Label mail", "inputSchema": {"type": "object"}},
        {"name": "send_mail", "description": "Send mail", "inputSchema": {"type": "object"}},
    ])
}

/// The alarm and timer tools, as Alarm Sync's server names them.
fn clock_tools() -> Value {
    [
        "status",
        "ping",
        "set_alarm",
        "arm_alarm",
        "disarm_alarm",
        "delete_alarm",
        "start_timer",
        "pause_timer",
        "resume_timer",
        "cancel_timer",
        "stop_ringing",
    ]
    .iter()
    .map(|n| {
        json!({
            "name": n,
            "inputSchema": {"type": "object"},
            "annotations": {"readOnlyHint": matches!(*n, "status" | "ping")},
        })
    })
    .collect()
}

/// An MCP server; `/mcp` wants the current access token, `/open` none.
async fn mcp(State(f): State<Shared>, headers: HeaderMap, body: Bytes, open: bool) -> Response {
    let base = f.lock().unwrap().base.clone();
    if !open {
        let want = format!("Bearer {}", f.lock().unwrap().access);
        if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(&want) {
            let challenge = format!(
                "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\""
            );
            return (StatusCode::UNAUTHORIZED, [("www-authenticate", challenge)]).into_response();
        }
    }
    let msg: Value = serde_json::from_slice(&body).unwrap();
    let Some(id) = msg.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match msg["method"].as_str().unwrap() {
        "initialize" => {
            f.lock().unwrap().sessions += 1;
            json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "fake"}})
        }
        "tools/list" => {
            let clock = f.lock().unwrap().clock;
            json!({"tools": if clock { clock_tools() } else { mcp_tools() }})
        }
        "tools/call" => {
            f.lock().unwrap().calls.push(msg["params"].clone());
            json!({"content": [{"type": "text", "text": format!("did {}", msg["params"]["name"].as_str().unwrap())}]})
        }
        "server/discover" => {
            let e = json!({"code": -32601, "message": "Method not found"});
            return json_response(json!({"jsonrpc": "2.0", "id": id, "error": e}));
        }
        m => panic!("method {m}"),
    };
    let mut resp = json_response(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    resp.headers_mut()
        .insert("mcp-session-id", "sess-1".parse().unwrap());
    resp
}

/// A server of the stateless protocol: it refuses a request without what each must carry.
async fn stateless_mcp(State(f): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let msg: Value = serde_json::from_slice(&body).unwrap();
    let head = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or("");
    let method = msg["method"].as_str().unwrap();
    let params = &msg["params"];
    let error = |code: i64, message: &str| {
        let v =
            json!({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": code, "message": message}});
        (StatusCode::BAD_REQUEST, json_response(v)).into_response()
    };
    let meta = &params["_meta"];
    if head("mcp-protocol-version") != "2026-07-28"
        || meta["io.modelcontextprotocol/protocolVersion"] != "2026-07-28"
        || head("mcp-method") != method
        || head("mcp-name") != params["name"].as_str().unwrap_or("")
        || headers.contains_key("mcp-session-id")
    {
        return error(-32020, "Header mismatch");
    }
    if meta["io.modelcontextprotocol/clientCapabilities"]["elicitation"]["form"] != json!({}) {
        return error(-32021, "This action requires user confirmation.");
    }
    let result = match method {
        "server/discover" => {
            json!({"resultType": "complete", "supportedVersions": ["2025-06-18", "2026-07-28"], "capabilities": {"tools": {}}})
        }
        "tools/list" => {
            let mut tools = mcp_tools();
            tools[2]["inputSchema"] = json!({"type": "object", "properties": {"to": {"type": "string", "x-mcp-header": "To"}}});
            tools.as_array_mut().unwrap().push(json!({"name": "broken", "inputSchema": {"type": "object", "properties": {"list": {"type": "array", "items": {"type": "string", "x-mcp-header": "Item"}}}}}));
            json!({"resultType": "complete", "tools": tools})
        }
        "tools/call" => {
            let mut f = f.lock().unwrap();
            let mut call = params.clone();
            call["_header_to"] = json!(head("mcp-param-to"));
            f.calls.push(call);
            f.asks.pop_front().unwrap_or_else(|| {
                json!({"resultType": "complete", "content": [{"type": "text", "text": format!("did {}", head("mcp-name"))}]})
            })
        }
        m => panic!("method {m}"),
    };
    json_response(json!({"jsonrpc": "2.0", "id": msg["id"], "result": result}))
}

/// A question as Google's servers ask it, with `fields` in its form.
fn asking(state: &str, fields: Value) -> Value {
    json!({
        "resultType": "input_required",
        "requestState": state,
        "inputRequests": {"approval_choice": {"method": "elicitation/create", "params": {
            "mode": "form",
            "message": "**Lunch**, to ann@example.com",
            "requestedSchema": {"type": "object", "properties": fields},
        }}},
    })
}

fn approval() -> Value {
    json!({"approval_choice": {
        "type": "string",
        "title": "Allow mobimux to use send_mail?",
        "enum": ["ALLOW_ONCE", "ALLOW_TOOL_ALWAYS", "DENY_ONCE"],
        "enumNames": ["Allow once", "Always allow this tool", "Don't allow"],
    }})
}

async fn start_fake(expires_in: u64) -> (Shared, String) {
    start_fake_at("127.0.0.1", expires_in).await
}

/// Starts the stand-in servers as [`start_fake`] does, on another of this machine's addresses.
async fn start_fake_at(ip: &str, expires_in: u64) -> (Shared, String) {
    let f: Shared = Arc::new(Mutex::new(Fake {
        expires_in,
        ..Fake::default()
    }));
    let app = Router::new()
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(resource_meta),
        )
        .route("/.well-known/oauth-authorization-server", get(server_meta))
        .route("/register", post(register))
        .route("/token", post(token))
        .route("/revoke", post(revoke))
        .route("/mcp", post(|s, h, b| mcp(s, h, b, false)))
        .route("/open", post(|s, h, b| mcp(s, h, b, true)))
        .route("/stateless", post(stateless_mcp))
        .with_state(f.clone());
    let listener = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    f.lock().unwrap().base = base.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (f, base)
}

static DIRS: AtomicUsize = AtomicUsize::new(0);

/// A fresh folder with a short path: a Unix socket's path has at most 107 bytes.
fn scratch() -> PathBuf {
    let n = DIRS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = PathBuf::from("/tmp").join(format!("mobimux-test-gw-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const REDIRECT: &str = "https://box.example/oauth/callback";
const PRF: [u8; 32] = [7; 32];

fn nothing(_: &str) {}

fn caller() -> Caller {
    Caller {
        agent: "agent-a".into(),
        session: Some("work".into()),
        ..Caller::default()
    }
}

fn process_identity(pid: u32) -> crate::connector::AgentIdentity {
    crate::connector::AgentIdentity::Process { pid, start: 1 }
}

fn identified_caller(identity: crate::connector::AgentIdentity) -> Caller {
    Caller {
        identity: Some(identity),
        ..caller()
    }
}

fn spawn_call(gw: &Arc<Gateway>, caller: &Caller, tool: &str) -> tokio::task::JoinHandle<Value> {
    let gw = gw.clone();
    let caller = caller.clone();
    let tool = tool.to_string();
    tokio::spawn(async move { gw.call(&caller, &tool, json!({}), &nothing).await })
}

async fn wait_for_pending(gw: &Gateway) -> Value {
    assert!(
        until(Duration::from_secs(5), async || !gw.brief()["pending"]
            .as_array()
            .unwrap()
            .is_empty())
        .await
    );
    gw.brief()["pending"][0].clone()
}

async fn ready_to_call(base: &str) -> (Arc<Gateway>, PathBuf) {
    ready_to_call_at(&format!("{base}/open")).await
}

async fn ready_to_call_at(url: &str) -> (Arc<Gateway>, PathBuf) {
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    assert_eq!(
        gw.add_remote("mail", "Test mail", url, None, REDIRECT)
            .await
            .unwrap(),
        None
    );
    (gw, dir)
}

/// Adds the stand-in server as connection `mail` and signs in to it.
async fn signed_in(gw: &Gateway, base: &str) -> String {
    assert_eq!(
        gw.offer_prf("key-1", &PRF, true).unwrap(),
        vault::Offered::Created
    );
    let account = gw
        .add_remote("mail", "Test mail", &format!("{base}/mcp"), None, REDIRECT)
        .await
        .unwrap()
        .expect("the server wants a sign-in");
    let url = gw.sign_in(&account, REDIRECT, "phone").await.unwrap();
    let q: HashMap<String, String> = url::Url::parse(&url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    assert_eq!(q["client_id"], "client-1");
    assert_eq!(q["redirect_uri"], REDIRECT);
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["resource"], format!("{base}/mcp"));
    assert_eq!(q["scope"], "mail.read mail.send");
    assert!(
        gw.finish_sign_in("not-a-state", "good-code", None, "phone")
            .await
            .is_err()
    );
    // Only on the device that started it, and once.
    assert!(
        gw.finish_sign_in(&q["state"], "good-code", None, "laptop")
            .await
            .is_err()
    );
    for name in gw
        .finish_sign_in(&q["state"], "good-code", Some(base), "phone")
        .await
        .unwrap()
    {
        gw.reload_tools(&name).await;
    }
    assert!(
        gw.finish_sign_in(&q["state"], "good-code", None, "phone")
            .await
            .is_err()
    );
    account
}

fn names(tools: &[Value]) -> Vec<String> {
    tools
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn signs_in_and_calls_within_the_grants() {
    let (fake, base) = start_fake(3600).await;
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    assert!(gw.tools_for("agent-a").is_empty());
    assert!(gw.instructions_for("agent-a").contains("no connections"));
    signed_in(&gw, &base).await;
    assert_eq!(fake.lock().unwrap().verifiers.len(), 1);
    assert_eq!(
        names(&gw.tools_for("agent-a")),
        ["mail_search", "mail_label", "mail_send_mail"]
    );
    assert!(
        gw.tools_for("agent-a")[0]["description"]
            .as_str()
            .unwrap()
            .starts_with("[mail: Test mail]")
    );

    let r = gw
        .call(
            &caller(),
            "mail_search",
            json!({"q": "x", "thread_id": "t-9"}),
            &nothing,
        )
        .await;
    assert_eq!(r["content"][0]["text"], "did search", "{r}");
    assert_eq!(fake.lock().unwrap().calls[0]["arguments"]["q"], "x");

    // A token the server stopped taking is renewed once, unasked.
    fake.lock().unwrap().access = "rotated".into();
    let r = gw.call(&caller(), "mail_search", json!({}), &nothing).await;
    assert_eq!(r["content"][0]["text"], "did search", "{r}");
    assert_eq!(fake.lock().unwrap().refreshes, 1);

    // Nothing secret is in a file mobimux keeps, nor the account's data in its log.
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            !text.contains("rt-secret") && !text.contains("at-0"),
            "{}",
            path.display()
        );
        use std::os::unix::fs::PermissionsExt;
        if path.is_file() {
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600,
                "{}",
                path.display()
            );
        }
    }

    // Each class runs as granted.
    gw.set_grant("mail", Class::Write, Grant::Denied).unwrap();
    let r = gw.call(&caller(), "mail_label", json!({}), &nothing).await;
    assert_eq!(r["isError"], true);
    assert_eq!(fake.lock().unwrap().calls.len(), 2);
    // `send_mail` sends: outbound, which asks.
    gw.set_grant("mail", Class::Outbound, Grant::Ask).unwrap();
    let g = gw.clone();
    let call = tokio::spawn(async move {
        let long = "x".repeat(1000);
        g.call(
            &caller(),
            "mail_send_mail",
            json!({"body": long, "to": "a@b"}),
            &nothing,
        )
        .await
    });
    assert!(
        until(Duration::from_secs(5), async || !gw.brief()["pending"]
            .as_array()
            .unwrap()
            .is_empty())
        .await
    );
    let pending = gw.brief()["pending"][0].clone();
    assert_eq!(pending["class"], "outbound");
    assert_eq!(pending["session"], "work");
    // Whom it goes to comes first, however long the rest.
    assert_eq!(pending["args"][0]["name"], "to");
    assert_eq!(pending["args"][0]["value"], "a@b");
    assert_eq!(pending["args"][1]["name"], "body");
    assert_eq!(pending["args"][1]["cut"], true);
    gw.answer(pending["id"].as_str().unwrap(), Answer::Once)
        .unwrap();
    assert_eq!(call.await.unwrap()["content"][0]["text"], "did send_mail");
    assert!(gw.brief()["pending"].as_array().unwrap().is_empty());
    // Once leaves the grant as it was; Deny refuses; Allow lets the class run from then on.
    for (answer, ran) in [(Answer::Deny, false), (Answer::Allow, true)] {
        let g = gw.clone();
        let call = tokio::spawn(async move {
            g.call(&caller(), "mail_send_mail", json!({}), &nothing)
                .await
        });
        assert!(
            until(Duration::from_secs(5), async || !gw.brief()["pending"]
                .as_array()
                .unwrap()
                .is_empty())
            .await
        );
        let id = gw.brief()["pending"][0]["id"].as_str().unwrap().to_string();
        gw.answer(&id, answer).unwrap();
        let r = call.await.unwrap();
        assert_eq!(r.get("isError").is_none(), ran, "{r}");
    }
    let r = gw
        .call(&caller(), "mail_send_mail", json!({}), &nothing)
        .await;
    assert_eq!(r["content"][0]["text"], "did send_mail");

    // The owner's own class for a tool wins over mobimux's.
    gw.set_class("mail", "search", Some(Class::Write)).unwrap();
    let r = gw.call(&caller(), "mail_search", json!({}), &nothing).await;
    assert_eq!(r["isError"], true);
    gw.set_class("mail", "search", None).unwrap();

    let log = gw.log(LOG_KEEP);
    assert_eq!(gw.log(2)["entries"].as_array().unwrap().len(), 2);
    assert_eq!(gw.log(2)["total"], log["total"]);
    let outcomes: Vec<&str> = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["outcome"].as_str().unwrap())
        .collect();
    assert_eq!(
        outcomes,
        ["denied", "ok", "ok", "refused", "ok", "denied", "ok", "ok"]
    );
    let first = log["entries"].as_array().unwrap().last().unwrap();
    assert_eq!(first["ids"], json!(["t-9"]));
    assert_eq!(first["agent"], "agent-a");
    assert!(
        !log.to_string().contains("\"x\""),
        "no arguments in the log"
    );

    // Removing the connection revokes its account's access.
    gw.remove("mail").await.unwrap();
    assert_eq!(fake.lock().unwrap().revoked, ["rt-secret"]);
    assert!(gw.tools_for("agent-a").is_empty());
    let r = gw.call(&caller(), "mail_search", json!({}), &nothing).await;
    assert_eq!(r["isError"], true);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn an_allowed_call_with_a_voice_gate_asks_for_each_call() {
    let (fake, base) = start_fake(3600).await;
    let (gw, dir) = ready_to_call(&base).await;
    let identity = process_identity(41);
    let caller = identified_caller(identity.clone());
    let reason = "Voice verification required for this turn.";
    gw.arm_voice_gate(identity, reason.into(), false);

    for expected_calls in 1..=2 {
        let call = spawn_call(&gw, &caller, "mail_search");
        let pending = wait_for_pending(&gw).await;
        assert_eq!(pending["voice_gate_reason"], json!(reason));
        assert_eq!(pending["allow_always"], false);
        gw.answer(pending["id"].as_str().unwrap(), Answer::Once)
            .unwrap();
        assert_eq!(call.await.unwrap()["content"][0]["text"], "did search");
        assert_eq!(fake.lock().unwrap().calls.len(), expected_calls);
    }
    assert!(!gw.log(LOG_KEEP).to_string().contains(reason));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_servers_own_question_goes_to_the_owner_and_the_call_goes_again_with_the_answer() {
    let (fake, base) = start_fake(3600).await;
    let (gw, dir) = ready_to_call_at(&format!("{base}/stateless")).await;
    let ask = |v: Value| fake.lock().unwrap().asks.push_back(v);
    let calls = || std::mem::take(&mut fake.lock().unwrap().calls);
    let send = || {
        let gw = gw.clone();
        let args = json!({"to": "Zoë"});
        tokio::spawn(async move { gw.call(&caller(), "mail_send_mail", args, &nothing).await })
    };
    // No session was opened, and a tool whose header arguments are wrong is left out.
    assert_eq!(fake.lock().unwrap().sessions, 0);
    assert_eq!(gw.lock().data.connections[0].tools.len(), 3);

    // The choice goes back with the same arguments and the server's state as it was.
    ask(asking("state-1", approval()));
    let call = send();
    let p = wait_for_pending(&gw).await;
    let id = p["id"].as_str().unwrap();
    assert_eq!(p["question"]["from"], "127.0.0.1");
    assert_eq!(p["question"]["message"], "**Lunch**, to ann@example.com");
    assert_eq!(
        p["question"]["choices"],
        json!(["Allow once", "Always allow this tool"])
    );
    // Only the server's choices answer it.
    for wrong in [Answer::Allow, Answer::Once, Answer::Choice(2)] {
        assert!(gw.answer(id, wrong).is_err());
    }
    gw.answer(id, Answer::Choice(1)).unwrap();
    assert_eq!(call.await.unwrap()["content"][0]["text"], "did send_mail");
    let made = calls();
    assert_eq!(made.len(), 2);
    assert_eq!(made[0].get("requestState"), None);
    assert_eq!(made[1]["requestState"], "state-1");
    assert_eq!(
        made[1]["inputResponses"],
        json!({"approval_choice": {"action": "accept", "content": {"approval_choice": "ALLOW_TOOL_ALWAYS"}}})
    );
    assert_eq!(made[0]["arguments"], made[1]["arguments"]);
    assert_eq!(made[1]["_header_to"], "=?base64?Wm/Dqw==?=");

    // A no sends nothing more.
    ask(asking("state-2", approval()));
    let call = send();
    let p = wait_for_pending(&gw).await;
    gw.answer(p["id"].as_str().unwrap(), Answer::Deny).unwrap();
    assert_eq!(call.await.unwrap()["isError"], true);
    assert_eq!(calls().len(), 1);

    // What the owner turned off while it waited holds.
    ask(asking("state-3", approval()));
    let call = send();
    let p = wait_for_pending(&gw).await;
    gw.set_grant("mail", Class::Outbound, Grant::Denied)
        .unwrap();
    gw.answer(p["id"].as_str().unwrap(), Answer::Choice(0))
        .unwrap();
    assert_eq!(call.await.unwrap()["isError"], true);
    assert_eq!(calls().len(), 1);
    gw.set_grant("mail", Class::Outbound, Grant::Allowed)
        .unwrap();

    // A bare question is a yes or no; one that only wants its state back is no question.
    ask(json!({"resultType": "input_required", "requestState": "again"}));
    ask(asking("state-4", json!({})));
    let call = send();
    let p = wait_for_pending(&gw).await;
    assert_eq!(p["question"]["choices"], json!(["Allow"]));
    gw.answer(p["id"].as_str().unwrap(), Answer::Choice(0))
        .unwrap();
    assert_eq!(call.await.unwrap()["content"][0]["text"], "did send_mail");
    let made = calls();
    assert_eq!(made[1]["requestState"], "again");
    assert_eq!(
        made[2]["inputResponses"]["approval_choice"],
        json!({"action": "accept", "content": {}})
    );

    // What mobimux cannot show fails without asking.
    ask(asking("state-5", json!({"name": {"type": "string"}})));
    let r = send().await.unwrap();
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("nothing was done")
    );
    assert!(gw.lock().pending.is_empty());

    // A server that never stops asking is given up on.
    for _ in 0..=QUESTIONS_MAX {
        ask(asking("more", approval()));
    }
    let call = send();
    for _ in 0..QUESTIONS_MAX {
        let p = wait_for_pending(&gw).await;
        gw.answer(p["id"].as_str().unwrap(), Answer::Choice(0))
            .unwrap();
        assert!(
            until(Duration::from_secs(5), async || {
                gw.brief()["pending"][0]["id"] != p["id"]
            })
            .await
        );
    }
    assert_eq!(call.await.unwrap()["isError"], true);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_call_left_waiting_is_told_of_once_more() {
    let (_fake, base) = start_fake(3600).await;
    let (gw, dir) = ready_to_call(&base).await;
    gw.set_grant("mail", Class::Read, Grant::Ask).unwrap();
    let call = spawn_call(&gw, &caller(), "mail_search");
    let p = wait_for_pending(&gw).await;
    let first = gw.lock().asked_push.unwrap();
    assert!(
        until(Duration::from_secs(5), async || {
            gw.lock().asked_push != Some(first)
        })
        .await
    );
    let second = gw.lock().asked_push;
    tokio::time::sleep(ASK_PUSH_EVERY * 2).await;
    assert_eq!(gw.lock().asked_push, second);
    gw.answer(p["id"].as_str().unwrap(), Answer::Once).unwrap();
    assert_eq!(call.await.unwrap()["content"][0]["text"], "did search");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A gateway whose Google Drive is the stateless stand-in, with one account for Drive and Docs.
async fn with_drive(base: &str) -> (Arc<Gateway>, PathBuf) {
    let dir = scratch();
    let mut gw = Gateway::open(&dir, Vec::new(), None);
    Arc::get_mut(&mut gw).unwrap().drive_mcp = format!("{base}/stateless");
    gw.offer_prf("key-1", &PRF, true).unwrap();
    let services = GoogleChoices {
        drive: Some(("drive".into(), "Files".into())),
        docs: Some(("docs".into(), "Docs".into())),
        ..GoogleChoices::default()
    };
    let account = gw
        .add_google(GoogleSetup {
            client_id: "cid".into(),
            client_secret: "csec".into(),
            services,
        })
        .unwrap();
    {
        let mut inner = gw.lock();
        let until = Instant::now() + Duration::from_secs(3600);
        inner
            .tokens
            .insert(account, (Zeroizing::new("tok".into()), until));
        let a = &mut inner.data.accounts[0];
        a.signed_in = true;
        a.granted_scopes = vec![DRIVE_SCOPE.into(), DOCS_SCOPE.into()];
    }
    gw.reload_tools("drive").await;
    (gw, dir)
}

fn permissions(roles: &[&str]) -> Value {
    let list: Vec<Value> = roles.iter().map(|r| json!({"role": r})).collect();
    json!({"resultType": "complete", "content": [], "structuredContent": {"permissions": list}})
}

#[tokio::test]
async fn drive_is_googles_server_with_mobimuxs_file_tools() {
    let (fake, base) = start_fake(3600).await;
    let (gw, dir) = with_drive(&base).await;
    let mine = scratch();
    let made = || std::mem::take(&mut fake.lock().unwrap().calls);
    let ask = |v: Value| fake.lock().unwrap().asks.push_back(v);
    let call = |tool: &str, args: Value| {
        let (gw, tool) = (gw.clone(), format!("drive_{tool}"));
        tokio::spawn(async move { gw.call(&caller(), &tool, args, &nothing).await })
    };
    let listed = names(&gw.tools_for("agent-a"));
    assert!(listed.contains(&"drive_search".into()) && listed.contains(&"drive_download".into()));

    // An upload Google asks about goes again unchanged, though the file changed meanwhile.
    let file = mine.join("notes.txt");
    std::fs::write(&file, "one").unwrap();
    ask(asking("state-1", approval()));
    let sent = call("upload", json!({"path": file, "title": "Notes"}));
    let p = wait_for_pending(&gw).await;
    assert!(!p.to_string().contains("b25l"), "only the path is shown");
    std::fs::write(&file, "two").unwrap();
    gw.answer(p["id"].as_str().unwrap(), Answer::Choice(0))
        .unwrap();
    assert_eq!(sent.await.unwrap()["content"][0]["text"], "did create_file");
    let calls = made();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["arguments"]["base64Content"], "b25l");
    assert_eq!(calls[0]["arguments"], calls[1]["arguments"]);

    // A download's content goes to the file, never to the agent.
    ask(json!({"resultType": "complete", "structuredContent": {"content": "b25l"}}));
    let to = mine.join("saved.txt");
    let said = call("download", json!({"fileId": "f", "path": to}));
    assert!(!said.await.unwrap().to_string().contains("b25l"));
    assert_eq!(std::fs::read(&to).unwrap(), b"one");
    assert_eq!(made()[0]["arguments"], json!({"fileId": "f"}));

    // What lands where others see it, or may, is Send to others: asked of Google first.
    gw.set_grant("drive", Class::Outbound, Grant::Denied)
        .unwrap();
    for (answer, goes) in [
        (permissions(&["owner"]), true),
        (permissions(&["owner", "reader"]), false),
        (permissions(&[]), false),
        (json!({"resultType": "complete", "isError": true}), false),
        (asking("state-2", approval()), false),
    ] {
        ask(answer);
        let r = call("upload", json!({"path": file, "parentId": "folder"})).await;
        assert_eq!(r.unwrap()["isError"] != true, goes);
        let calls = made();
        assert_eq!(calls[0]["name"], "get_file_permissions");
        assert_eq!(calls[0]["arguments"], json!({"fileId": "folder"}));
        assert_eq!(calls.len(), if goes { 2 } else { 1 });
    }

    // The same answer decides for a document.
    let conn = Target {
        name: "docs".into(),
        account: gw.lock().data.connections[1].account.clone(),
        upstream: Upstream::Remote {
            url: DOCS_MCP.into(),
        },
        grants: all_allowed(),
        header_args: Vec::new(),
    };
    let edit = json!({"documentId": "doc", "requests": [{"insertText": {"text": "hi"}}]});
    for (roles, others) in [(vec!["owner"], false), (vec!["owner", "writer"], true)] {
        ask(permissions(&roles));
        let reaches = gw.docs_reaches_others(&conn, "update_doc", &edit).await;
        assert_eq!(reaches.unwrap(), others);
    }
    made();
    // Without the right to see a document's sharing, it counts as shared, and nothing is asked.
    gw.lock().data.accounts[0].granted_scopes = vec![DOCS_SCOPE.into()];
    let reaches = gw.docs_reaches_others(&conn, "update_doc", &edit).await;
    assert!(reaches.unwrap() && made().is_empty());
    std::fs::remove_dir_all(&mine).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn opening_the_vault_lists_the_tools_again() {
    let (_fake, base) = start_fake(3600).await;
    let (gw, dir) = with_drive(&base).await;
    // Only Drive: the stand-in is not Google's Docs server.
    gw.remove("docs").await.unwrap();
    gw.lock().data.connections[0].tools.clear();
    gw.refresh_tools();
    assert!(
        until(Duration::from_secs(5), async || {
            gw.lock().data.connections[0].tools.len() == 5
        })
        .await
    );
    // Nothing new: nothing is saved, and no agent is told.
    let (saves, mut told) = (gw.lock().saves, gw.tools_changed.subscribe());
    gw.reload_tools("drive").await;
    assert_eq!(gw.lock().saves, saves);
    assert!(told.try_recv().is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn an_unanswered_call_ends_as_the_owner_set() {
    let (fake, base) = start_fake(3600).await;
    let (gw, dir) = ready_to_call_at(&format!("{base}/stateless")).await;
    gw.set_grant("mail", Class::Outbound, Grant::Ask).unwrap();
    let made = || std::mem::take(&mut fake.lock().unwrap().calls).len();
    let last = || gw.log(1)["entries"][0].clone();
    let set = |then| gw.lock().data.unanswered = Unanswered { then, secs: 1 };

    // Out of the box it runs once, after a minute; what the owner sets is kept.
    assert_eq!(
        gw.state(None)["unanswered"],
        json!({"then": "once", "secs": 60})
    );
    for secs in [0, 29, 601] {
        let then = Silence::Once;
        assert!(gw.set_unanswered(Unanswered { then, secs }).is_err());
    }
    gw.set_unanswered(Unanswered {
        then: Silence::Deny,
        secs: 120,
    })
    .unwrap();
    let kept: Value =
        serde_json::from_slice(&std::fs::read(gw.dir().join("gateway.json")).unwrap()).unwrap();
    assert_eq!(kept["unanswered"], json!({"then": "deny", "secs": 120}));

    set(Silence::Deny);
    let call = spawn_call(&gw, &caller(), "mail_send_mail");
    let p = wait_for_pending(&gw).await;
    assert_eq!(p["then"], "deny");
    assert!((1..=1000).contains(&p["left_ms"].as_u64().unwrap()));
    assert_eq!(call.await.unwrap()["isError"], true);
    assert_eq!((made(), last()["outcome"].as_str()), (0, Some("timeout")));

    // Allowed by silence: it runs this once, the log says so, and the class still asks.
    set(Silence::Once);
    let call = spawn_call(&gw, &caller(), "mail_send_mail");
    let p = wait_for_pending(&gw).await;
    assert_eq!(p["then"], "once");
    assert_eq!(call.await.unwrap()["content"][0]["text"], "did send_mail");
    assert_eq!((made(), &last()["unanswered"]), (1, &json!(true)));
    assert_eq!(
        gw.lock().data.connections[0].grants[&Class::Outbound],
        Grant::Ask
    );
    let late = gw.answer(p["id"].as_str().unwrap(), Answer::Deny);
    assert!(late.is_err());

    // An answer in time holds, and is not marked.
    let call = spawn_call(&gw, &caller(), "mail_send_mail");
    let p = wait_for_pending(&gw).await;
    gw.answer(p["id"].as_str().unwrap(), Answer::Deny).unwrap();
    assert_eq!(call.await.unwrap()["isError"], true);
    assert_eq!((made(), last().get("unanswered")), (0, None));

    // Silence never answers a server's own question, nor for a voice in doubt.
    gw.set_grant("mail", Class::Outbound, Grant::Allowed)
        .unwrap();
    fake.lock()
        .unwrap()
        .asks
        .push_back(asking("state", approval()));
    let call = spawn_call(&gw, &caller(), "mail_send_mail");
    assert_eq!(wait_for_pending(&gw).await["then"], "deny");
    assert_eq!(call.await.unwrap()["isError"], true);
    assert_eq!(made(), 1);
    let identity = process_identity(61);
    gw.arm_voice_gate(identity.clone(), "Not sure who spoke".into(), false);
    let call = spawn_call(&gw, &identified_caller(identity), "mail_send_mail");
    let p = wait_for_pending(&gw).await;
    assert_eq!(p["voice_gate_reason"], "Not sure who spoke");
    assert_eq!(p["then"], "deny");
    assert_eq!(call.await.unwrap()["isError"], true);
    assert_eq!(made(), 0);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn allowing_the_base_grant_does_not_clear_a_voice_gate() {
    let (_fake, base) = start_fake(3600).await;
    let (gw, dir) = ready_to_call(&base).await;
    gw.set_grant("mail", Class::Read, Grant::Ask).unwrap();
    let identity = process_identity(42);
    let caller = identified_caller(identity.clone());
    gw.arm_voice_gate(identity, "Verify this turn".into(), false);

    let call = spawn_call(&gw, &caller, "mail_search");
    let pending = wait_for_pending(&gw).await;
    assert_eq!(pending["voice_gate_reason"], "Verify this turn");
    assert_eq!(pending["allow_always"], true);
    gw.answer(pending["id"].as_str().unwrap(), Answer::Allow)
        .unwrap();
    assert_eq!(call.await.unwrap()["content"][0]["text"], "did search");
    assert_eq!(
        gw.lock().data.connections[0]
            .grants
            .get(&Class::Read)
            .copied()
            .unwrap_or_default(),
        Grant::Allowed
    );

    let call = spawn_call(&gw, &caller, "mail_search");
    let pending = wait_for_pending(&gw).await;
    assert_eq!(pending["voice_gate_reason"], "Verify this turn");
    assert_eq!(pending["allow_always"], false);
    gw.answer(pending["id"].as_str().unwrap(), Answer::Once)
        .unwrap();
    assert_eq!(call.await.unwrap()["content"][0]["text"], "did search");
    assert!(gw.has_active_voice_gates());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_voice_gate_never_overrides_a_denied_grant() {
    let (fake, base) = start_fake(3600).await;
    let (gw, dir) = ready_to_call(&base).await;
    gw.set_grant("mail", Class::Read, Grant::Denied).unwrap();
    let identity = process_identity(43);
    let caller = identified_caller(identity.clone());
    gw.arm_voice_gate(identity, "Verify this turn".into(), false);

    let result = tokio::time::timeout(
        Duration::from_secs(5),
        gw.call(&caller, "mail_search", json!({}), &nothing),
    )
    .await
    .expect("a denied call does not ask");
    assert_eq!(result["isError"], true);
    assert!(fake.lock().unwrap().calls.is_empty());
    assert!(gw.brief()["pending"].as_array().unwrap().is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn an_unidentified_caller_fails_closed_while_a_voice_gate_is_active() {
    let (_fake, base) = start_fake(3600).await;
    let (gw, dir) = ready_to_call(&base).await;
    gw.arm_voice_gate(process_identity(44), "Another caller's turn".into(), false);

    let call = spawn_call(&gw, &caller(), "mail_search");
    let pending = wait_for_pending(&gw).await;
    assert_eq!(
        pending["voice_gate_reason"],
        "Voice verification active; caller session could not be identified"
    );
    assert_eq!(pending["allow_always"], false);
    gw.answer(pending["id"].as_str().unwrap(), Answer::Once)
        .unwrap();
    assert_eq!(call.await.unwrap()["content"][0]["text"], "did search");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn observed_session(
    pane: &str,
    identity: &crate::connector::AgentIdentity,
    state: crate::connector::State,
) -> crate::connector::Session {
    let process = identity.process().expect("a process identity");
    crate::connector::Session {
        key: pane.into(),
        connector: Arc::new(crate::connector::Tmux::new()),
        info: crate::connector::SessionInfo {
            id: pane.into(),
            name: "work".into(),
            created: 0,
            owned: false,
            archived: false,
            cwd: None,
            caps: crate::connector::Capabilities::read_only(),
            labels_key: pane.into(),
            followups: Default::default(),
            idle: Default::default(),
            followup: None,
            aside: None,
        },
        location: crate::connector::Location::Process,
        agent: Some(crate::connector::Agent::local(
            crate::agents::registry().pop().unwrap(),
            process,
            Default::default(),
            state,
        )),
    }
}

#[test]
fn voice_gate_rollback_restores_displaced_gates_across_both_maps() {
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    let identity = process_identity(45);

    let old = gw.arm_voice_gate(identity.clone(), "old".into(), false);
    let current = gw.arm_voice_gate(identity.clone(), "current".into(), false);
    gw.rollback_voice_gate(&identity, old);
    assert_eq!(
        gw.voice_gate_reason(&identified_caller(identity.clone()))
            .as_deref(),
        Some("current")
    );
    gw.rollback_voice_gate(&identity, current);
    {
        let inner = gw.lock();
        assert_eq!(inner.voice_gates[&identity].generation, old);
        assert_eq!(inner.voice_gates[&identity].reason, "old");
        assert!(inner.voice_gates[&identity].previous.is_none());
    }
    gw.rollback_voice_gate(&identity, old);
    assert!(!gw.has_active_voice_gates());

    let old = gw.arm_pending_pane_gate("%45".into(), "old".into());
    let current = gw.arm_pending_pane_gate("%45".into(), "current".into());
    gw.rollback_pending_pane_gate("%45", old);
    assert_eq!(gw.lock().pending_pane_gates["%45"].generation, current);
    gw.rollback_pending_pane_gate("%45", current);
    assert_eq!(gw.lock().pending_pane_gates["%45"].generation, old);
    gw.rollback_pending_pane_gate("%45", old);
    assert!(!gw.has_active_voice_gates());

    let previous = gw.arm_voice_gate(identity.clone(), "previous".into(), false);
    let migrated = gw.arm_pending_pane_gate("%45".into(), "migrated".into());
    let panes = HashMap::from([(
        "%45".into(),
        observed_session("%45", &identity, crate::connector::State::Working),
    )]);
    gw.observe_agents(&panes);
    assert!(gw.lock().pending_pane_gates.is_empty());
    assert_eq!(gw.lock().voice_gates[&identity].generation, migrated);
    gw.rollback_pending_pane_gate("%45", migrated);
    assert_eq!(gw.lock().voice_gates[&identity].generation, previous);
    assert_eq!(gw.lock().voice_gates[&identity].reason, "previous");

    gw.clear_voice_gate(&identity);
    assert!(!gw.has_active_voice_gates());
    gw.arm_voice_gate(identity.clone(), "clear".into(), false);
    gw.clear_voice_gate(&identity);
    assert!(!gw.has_active_voice_gates());
    gw.arm_pending_pane_gate("%45".into(), "clear".into());
    gw.clear_pane_voice_gate("%45");
    assert!(!gw.has_active_voice_gates());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn observing_agents_migrates_pane_gates_and_ends_completed_turns() {
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    let identity = process_identity(46);
    let generation = gw.arm_pending_pane_gate("%46".into(), "verify".into());
    let mut panes = HashMap::from([(
        "%46".into(),
        observed_session("%46", &identity, crate::connector::State::Working),
    )]);

    gw.observe_agents(&panes);
    {
        let inner = gw.lock();
        assert!(inner.pending_pane_gates.is_empty());
        assert_eq!(inner.voice_gates[&identity].generation, generation);
        assert!(inner.voice_gates[&identity].delivery_pending);
        assert!(!inner.voice_gates[&identity].saw_working);
    }
    gw.confirm_voice_gate(generation);
    gw.observe_agents(&panes);
    assert!(gw.lock().voice_gates[&identity].saw_working);
    panes.insert(
        "%46".into(),
        observed_session("%46", &identity, crate::connector::State::Asking),
    );
    gw.observe_agents(&panes);
    assert!(gw.lock().voice_gates.contains_key(&identity));
    panes.insert(
        "%46".into(),
        observed_session("%46", &identity, crate::connector::State::Idle),
    );
    gw.observe_agents(&panes);
    assert!(!gw.has_active_voice_gates());

    gw.arm_pending_pane_gate("%46".into(), "older".into());
    let newer = gw.arm_voice_gate(identity.clone(), "newer".into(), false);
    panes.insert(
        "%46".into(),
        observed_session("%46", &identity, crate::connector::State::Working),
    );
    gw.observe_agents(&panes);
    {
        let inner = gw.lock();
        assert!(inner.pending_pane_gates.is_empty());
        assert_eq!(inner.voice_gates[&identity].generation, newer);
        assert_eq!(inner.voice_gates[&identity].reason, "newer");
    }
    gw.observe_agents(&HashMap::new());
    assert!(!gw.has_active_voice_gates(), "a gone agent drops its gate");

    gw.arm_pending_pane_gate("%gone".into(), "gone".into());
    gw.lock()
        .pending_pane_gates
        .get_mut("%gone")
        .unwrap()
        .armed_at = Instant::now() - Duration::from_secs(16);
    gw.observe_agents(&HashMap::new());
    assert!(!gw.has_active_voice_gates());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn starting_voice_gates_fail_closed_then_resolve_to_the_new_pane() {
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    let starting = gw.arm_starting_voice_gate("new session".into());
    assert_eq!(
        gw.voice_gate_reason(&caller()).as_deref(),
        Some("Voice-started session initializing; confirm this call")
    );

    gw.resolve_starting_voice_gate(starting, Some("%47".into()), false);
    assert!(gw.lock().starting_voice_gates.is_empty());
    assert!(gw.lock().pending_pane_gates.contains_key("%47"));
    let identity = process_identity(47);
    let panes = HashMap::from([(
        "%47".into(),
        observed_session("%47", &identity, crate::connector::State::Working),
    )]);
    gw.observe_agents(&panes);
    assert_eq!(
        gw.voice_gate_reason(&identified_caller(identity.clone()))
            .as_deref(),
        Some("new session")
    );

    gw.clear_voice_gate(&identity);
    let failed_start = gw.arm_starting_voice_gate("failed start".into());
    gw.resolve_starting_voice_gate(failed_start, None, false);
    assert!(!gw.has_active_voice_gates());
    assert_eq!(gw.voice_gate_reason(&caller()), None);

    let stale = gw.arm_starting_voice_gate("stale start".into());
    gw.lock()
        .starting_voice_gates
        .get_mut(&stale)
        .unwrap()
        .armed_at = Instant::now() - Duration::from_secs(31);
    gw.observe_agents(&HashMap::new());
    assert!(!gw.has_active_voice_gates());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_gate_armed_while_working_waits_for_the_new_turn() {
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    let identity = process_identity(48);
    let generation = gw.arm_voice_gate(identity.clone(), "steer".into(), true);
    gw.confirm_voice_gate(generation);
    let pane = "%48".to_string();
    let mut panes = HashMap::from([(
        pane.clone(),
        observed_session(&pane, &identity, crate::connector::State::Working),
    )]);

    gw.observe_agents(&panes);
    {
        let inner = gw.lock();
        assert!(inner.voice_gates[&identity].armed_while_working);
        assert!(!inner.voice_gates[&identity].saw_working);
    }
    panes.insert(
        pane.clone(),
        observed_session(&pane, &identity, crate::connector::State::Idle),
    );
    gw.observe_agents(&panes);
    assert!(gw.has_active_voice_gates());
    assert!(gw.lock().voice_gates[&identity].idle_since.is_some());

    panes.insert(
        pane.clone(),
        observed_session(&pane, &identity, crate::connector::State::Working),
    );
    gw.observe_agents(&panes);
    {
        let inner = gw.lock();
        assert!(!inner.voice_gates[&identity].armed_while_working);
        assert!(inner.voice_gates[&identity].idle_since.is_none());
        assert!(inner.voice_gates[&identity].saw_working);
    }
    panes.insert(
        pane.clone(),
        observed_session(&pane, &identity, crate::connector::State::Idle),
    );
    gw.observe_agents(&panes);
    assert!(!gw.has_active_voice_gates());

    let generation = gw.arm_voice_gate(identity.clone(), "mid-turn".into(), true);
    gw.confirm_voice_gate(generation);
    panes.insert(
        pane.clone(),
        observed_session(&pane, &identity, crate::connector::State::Working),
    );
    gw.observe_agents(&panes);
    panes.insert(
        pane.clone(),
        observed_session(&pane, &identity, crate::connector::State::Idle),
    );
    gw.observe_agents(&panes);
    assert!(gw.has_active_voice_gates());
    gw.lock().voice_gates.get_mut(&identity).unwrap().idle_since =
        Some(Instant::now() - Duration::from_secs(6));
    gw.observe_agents(&panes);
    assert!(
        !gw.has_active_voice_gates(),
        "sustained idle without a new turn retires the gate"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_delayed_voice_started_agent_settles_or_rolls_back_its_initial_prompt_gate() {
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    let identity = process_identity(49);
    let pane = "%49".to_string();

    let starting = gw.arm_starting_voice_gate("initial prompt".into());
    gw.resolve_starting_voice_gate(starting, Some(pane.clone()), true);
    gw.lock()
        .pending_pane_gates
        .get_mut(&pane)
        .unwrap()
        .armed_at = Instant::now() - Duration::from_secs(20);
    let mut caller = identified_caller(identity.clone());
    caller.pane = Some(pane.clone());
    assert_eq!(
        gw.voice_gate_reason(&caller).as_deref(),
        Some("initial prompt")
    );

    let panes = HashMap::from([(
        pane.clone(),
        observed_session(&pane, &identity, crate::connector::State::Working),
    )]);
    gw.observe_agents(&panes);
    {
        let inner = gw.lock();
        assert!(inner.pending_pane_gates.is_empty());
        assert!(inner.voice_gates[&identity].initial_prompt);
        assert!(inner.voice_gates[&identity].delivery_pending);
        assert!(!inner.voice_gates[&identity].saw_working);
    }
    gw.settle_initial_prompt_voice_gate(&pane, Some(&identity), true);
    {
        let inner = gw.lock();
        assert!(!inner.voice_gates[&identity].initial_prompt);
        assert!(!inner.voice_gates[&identity].delivery_pending);
    }
    gw.observe_agents(&panes);
    assert!(gw.lock().voice_gates[&identity].saw_working);
    gw.clear_voice_gate(&identity);

    let starting = gw.arm_starting_voice_gate("failed initial prompt".into());
    gw.resolve_starting_voice_gate(starting, Some(pane.clone()), true);
    gw.observe_agents(&panes);
    assert!(gw.lock().voice_gates[&identity].delivery_pending);
    gw.settle_initial_prompt_voice_gate(&pane, Some(&identity), false);
    assert!(!gw.has_active_voice_gates());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_pending_gate_expires_on_a_shell_pane_after_its_ttl() {
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    let identity = process_identity(50);
    let pane = "%50".to_string();
    gw.arm_pending_pane_gate(pane.clone(), "shell".into());
    let mut shell = observed_session(&pane, &identity, crate::connector::State::Idle);
    shell.agent = None;
    let panes = HashMap::from([(pane.clone(), shell)]);
    gw.observe_agents(&panes);
    assert!(gw.lock().pending_pane_gates.contains_key(&pane));

    gw.lock()
        .pending_pane_gates
        .get_mut(&pane)
        .unwrap()
        .armed_at = Instant::now() - Duration::from_secs(16);
    gw.observe_agents(&panes);
    assert!(!gw.has_active_voice_gates());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn identified_callers_hit_pending_and_starting_gates_before_observation() {
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    let identity = process_identity(51);
    let pane = "%51".to_string();
    gw.arm_pending_pane_gate(pane.clone(), "pending pane".into());
    let identified = Caller {
        pane: Some(pane.clone()),
        ..identified_caller(identity)
    };
    assert_eq!(
        gw.voice_gate_reason(&identified).as_deref(),
        Some("pending pane")
    );
    gw.clear_pane_voice_gate(&pane);

    let starting = gw.arm_starting_voice_gate("starting".into());
    assert_eq!(
        gw.voice_gate_reason(&identified).as_deref(),
        Some("Voice-started session initializing; confirm this call")
    );
    assert_eq!(
        gw.voice_gate_reason(&caller()).as_deref(),
        Some("Voice-started session initializing; confirm this call")
    );
    gw.resolve_starting_voice_gate(starting, None, false);
    assert_eq!(gw.voice_gate_reason(&identified), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn active_voice_gates_survive_reopening_and_their_file_is_removed_when_clear() {
    let dir = scratch();
    let identity = process_identity(52);
    let path = dir.join("voice-gates.json");
    let gateway_path = dir.join("gateway.json");
    let gw = Gateway::open(&dir, Vec::new(), None);
    let generation = gw.arm_voice_gate(identity.clone(), "persisted".into(), true);
    gw.confirm_voice_gate(generation);

    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let fields = saved[0].as_object().unwrap();
    assert_eq!(fields.len(), 4);
    assert_eq!(saved[0]["reason"], "persisted");
    assert_eq!(saved[0]["saw_working"], false);
    assert_eq!(saved[0]["armed_while_working"], true);
    assert!(fields.contains_key("identity"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    drop(gw);

    let gw = Gateway::open(&dir, Vec::new(), None);
    assert_eq!(
        gw.voice_gate_reason(&identified_caller(identity.clone()))
            .as_deref(),
        Some("persisted")
    );
    {
        let inner = gw.lock();
        let gate = &inner.voice_gates[&identity];
        assert!(!gate.delivery_pending);
        assert!(!gate.initial_prompt);
        assert!(gate.idle_since.is_none());
        assert!(gate.origin_pane.is_none());
        assert!(gate.previous.is_none());
        assert!(gate.armed_while_working);
    }
    gw.clear_voice_gate(&identity);
    assert!(!path.exists());
    assert!(!gateway_path.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn refreshes_tokens_and_says_when_the_sign_in_ended() {
    // Tokens that are about to expire as they are given: each call refreshes first.
    let (fake, base) = start_fake(30).await;
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    signed_in(&gw, &base).await;
    let before = fake.lock().unwrap().refreshes;
    let r = gw.call(&caller(), "mail_search", json!({}), &nothing).await;
    assert_eq!(r["content"][0]["text"], "did search", "{r}");
    assert!(fake.lock().unwrap().refreshes > before);

    fake.lock().unwrap().reject_refresh = true;
    let r = gw.call(&caller(), "mail_search", json!({}), &nothing).await;
    assert_eq!(r["isError"], true);
    let state = gw.state(None);
    assert_eq!(state["accounts"][0]["signed_in"], false);
    assert!(
        state["accounts"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("expired or revoked")
    );
    // Once ended, a call asks Google nothing and fails at once, saying why.
    let tried = fake.lock().unwrap().rejected;
    assert_eq!(tried, 1);
    let generation = gw.state(None)["generation"].clone();
    let r = gw.call(&caller(), "mail_search", json!({}), &nothing).await;
    assert_eq!(r["isError"], true);
    assert!(r.to_string().contains("not signed in"), "{r}");
    assert_eq!(fake.lock().unwrap().rejected, tried);
    assert_eq!(gw.state(None)["generation"], generation);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn calls_wait_for_the_vault_after_a_restart() {
    let (_fake, base) = start_fake(3600).await;
    let dir = scratch();
    signed_in(&Gateway::open(&dir, Vec::new(), None), &base).await;

    let gw = Gateway::open(&dir, Vec::new(), None);
    assert_eq!(gw.brief()["vault"], "locked");
    // The tools are known while it is locked.
    assert_eq!(names(&gw.tools_for("agent-b")).len(), 3);
    let waits = Arc::new(Mutex::new(Vec::<String>::new()));
    let g = gw.clone();
    let w = waits.clone();
    let call = tokio::spawn(async move {
        let progress = move |what: &str| w.lock().unwrap().push(what.to_string());
        g.call(&caller(), "mail_search", json!({}), &progress).await
    });
    assert!(
        until(
            Duration::from_secs(5),
            async || gw.brief()["waiting_unlock"] == 1
        )
        .await
    );
    assert!(!call.is_finished());
    assert!(waits.lock().unwrap().iter().any(|w| w.contains("unlock")));
    // Removing the account's last connection needs the vault, to revoke its sign-in.
    assert!(gw.remove("mail").await.is_err());
    assert_eq!(names(&gw.tools_for("agent-b")).len(), 3);
    // What the owner changes while a call waits holds for it.
    gw.set_grant("mail", Class::Read, Grant::Denied).unwrap();
    gw.offer_prf("key-1", &PRF, true).unwrap();
    let r = call.await.unwrap();
    assert_eq!(r["isError"], true, "{r}");
    assert!(r.to_string().contains("has not allowed"), "{r}");
    gw.set_grant("mail", Class::Read, Grant::Allowed).unwrap();
    let gw = Gateway::open(&dir, Vec::new(), None);
    let g = gw.clone();
    let call =
        tokio::spawn(async move { g.call(&caller(), "mail_search", json!({}), &nothing).await });
    assert!(
        until(
            Duration::from_secs(5),
            async || gw.brief()["waiting_unlock"] == 1
        )
        .await
    );
    // Another passkey cannot open it; the one it was made with can.
    assert_eq!(
        gw.offer_prf("key-2", &PRF, true).unwrap(),
        vault::Offered::NotWrapped
    );
    assert!(gw.offer_prf("key-1", &[8; 32], true).is_err());
    assert_eq!(
        gw.offer_prf("key-1", &PRF, true).unwrap(),
        vault::Offered::Opened
    );
    let r = call.await.unwrap();
    assert_eq!(r["content"][0]["text"], "did search", "{r}");
    assert_eq!(gw.brief()["waiting_unlock"], 0);
    // Open, it takes the other passkey too, and then lets either go but not both.
    assert_eq!(
        gw.offer_prf("key-2", &[9; 32], true).unwrap(),
        vault::Offered::Added
    );
    gw.check_passkey_removal("key-1").unwrap();
    gw.forget_passkey("key-1");
    assert!(gw.check_passkey_removal("key-2").is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_call_the_agent_gives_up_on_is_logged() {
    let (_fake, base) = start_fake(3600).await;
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    signed_in(&gw, &base).await;
    gw.set_grant("mail", Class::Outbound, Grant::Ask).unwrap();
    let g = gw.clone();
    let call = tokio::spawn(async move {
        g.call(&caller(), "mail_send_mail", json!({"to": "a@b"}), &nothing)
            .await
    });
    assert!(
        until(Duration::from_secs(5), async || !gw.brief()["pending"]
            .as_array()
            .unwrap()
            .is_empty())
        .await
    );
    let calls = gw.brief()["calls"].as_u64().unwrap();
    call.abort();
    let _ = call.await;
    // Gone from the sheet, and in the log.
    assert!(gw.brief()["pending"].as_array().unwrap().is_empty());
    assert_eq!(gw.brief()["calls"].as_u64().unwrap(), calls + 1);
    let log = gw.log(1);
    assert_eq!(log["entries"][0]["outcome"], "cancelled");
    assert_eq!(log["entries"][0]["tool"], "send_mail");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn refuses_what_it_should_not_make() {
    let (fake, base) = start_fake(3600).await;
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    let url = format!("{base}/open");
    // With no vault (here: never made), a server that asks for a sign-in is not added: the page
    // opens the vault and asks again. One that needs none is added, and makes no vault.
    let mcp = format!("{base}/mcp");
    let e = gw
        .add_remote("mail", "", &mcp, None, REDIRECT)
        .await
        .unwrap_err();
    assert!(e.downcast_ref::<Locked>().is_some(), "{e:#}");
    assert!(gw.lock().data.connections.is_empty() && gw.lock().data.accounts.is_empty());
    assert_eq!(
        gw.add_remote("open", "", &url, None, REDIRECT)
            .await
            .unwrap(),
        None
    );
    assert_eq!(gw.lock().vault.status(), vault::Status::Missing);
    gw.remove("open").await.unwrap();
    gw.offer_prf("key-1", &PRF, true).unwrap();
    for name in [
        "",
        "Docs",
        "my-docs",
        "my_docs",
        "1docs",
        SERVER_NAME,
        "abcdefghijklmnopqrstuvwxy",
    ] {
        assert!(
            gw.add_remote(name, "", &url, None, REDIRECT).await.is_err(),
            "{name}"
        );
    }
    assert!(
        gw.add_remote("docs", "", "http://example.com/mcp", None, REDIRECT)
            .await
            .is_err(),
        "plain http"
    );
    // Metadata for another server, or from another issuer, is not trusted.
    fake.lock().unwrap().other_resource = true;
    let e = gw
        .add_remote("mail", "", &mcp, None, REDIRECT)
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("another server"), "{e:#}");
    fake.lock().unwrap().other_resource = false;
    fake.lock().unwrap().other_issuer = true;
    let e = gw
        .add_remote("mail", "", &mcp, None, REDIRECT)
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("another issuer"), "{e:#}");
    fake.lock().unwrap().other_issuer = false;
    // A sign-in's answer from another server than the account's is refused (RFC 9207).
    let account = gw
        .add_remote("mail", "", &mcp, None, REDIRECT)
        .await
        .unwrap()
        .unwrap();
    let at = gw.sign_in(&account, REDIRECT, "phone").await.unwrap();
    let state: String = url::Url::parse(&at)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    let e = gw
        .finish_sign_in(
            &state,
            "good-code",
            Some("https://issuer.example.com"),
            "phone",
        )
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("another server"), "{e:#}");
    gw.remove("mail").await.unwrap();
    // A server that needs no sign-in is ready at once, and its calls need no unlock.
    assert_eq!(
        gw.add_remote("docs", "Docs", &url, None, REDIRECT)
            .await
            .unwrap(),
        None
    );
    assert!(
        gw.add_remote("docs", "", &url, None, REDIRECT)
            .await
            .is_err(),
        "taken"
    );
    assert_eq!(
        names(&gw.tools_for("agent-a")),
        ["docs_search", "docs_label", "docs_send_mail"]
    );
    let gw = Gateway::open(&dir, Vec::new(), None);
    let r = gw.call(&caller(), "docs_search", json!({}), &nothing).await;
    assert_eq!(r["content"][0]["text"], "did search", "{r}");
    let r = gw
        .call(&caller(), "docs_nothing", json!({}), &nothing)
        .await;
    assert_eq!(r["isError"], true);
    let r = gw.call(&caller(), "nothing", json!({}), &nothing).await;
    assert_eq!(r["isError"], true);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn classes_tools_by_what_they_do() {
    let gmail = Upstream::Remote {
        url: format!("{GMAIL_MCP}/"),
    };
    let calendar = Upstream::Remote {
        url: format!("{CALENDAR_MCP}/"),
    };
    let docs = Upstream::Remote {
        url: format!("{DOCS_MCP}/"),
    };
    let other = Upstream::Remote {
        url: "https://mcp.example/mcp".into(),
    };
    let t = |name: &str, read_only: bool| json!({"name": name, "annotations": {"readOnlyHint": read_only}});
    assert_eq!(
        auto_class(&gmail, &t("send_message", false)),
        Class::Outbound
    );
    assert_eq!(auto_class(&gmail, &t("search_threads", true)), Class::Read);
    assert_eq!(auto_class(&gmail, &t("create_draft", false)), Class::Write);
    // Gmail's own list is exact: a tool named like a send is not one unless it is listed.
    assert_eq!(auto_class(&gmail, &t("send_feedback", false)), Class::Write);
    assert_eq!(
        auto_class(&calendar, &t("respond_to_event", false)),
        Class::Outbound
    );
    assert_eq!(auto_class(&calendar, &t("list_events", true)), Class::Read);
    assert_eq!(
        auto_class(&calendar, &t("create_event", false)),
        Class::Write
    );
    assert_eq!(auto_class(&docs, &t("read_doc", true)), Class::Read);
    assert_eq!(auto_class(&docs, &t("update_doc", false)), Class::Write);
    assert_eq!(
        auto_class(&other, &t("send_feedback", false)),
        Class::Outbound
    );
    assert_eq!(auto_class(&other, &t("post", false)), Class::Outbound);
    assert_eq!(auto_class(&other, &t("postpone", false)), Class::Write);
    assert_eq!(
        auto_class(&other, &json!({"name": "list"})),
        Class::Write,
        "no hint is a write"
    );
    // Google marks a trash and an upload alike: only sharing and writing to people reach others. A
    // download writes a file on this machine: a write.
    for (name, class) in [
        ("share_file", Class::Outbound),
        ("request_access", Class::Outbound),
        ("add_comment_reply", Class::Outbound),
        ("resolve_comment_thread", Class::Outbound),
        ("trash_file", Class::Write),
    ] {
        assert_eq!(auto_class(&Upstream::GoogleDrive, &t(name, false)), class);
    }
    for tool in drive::tools(vec![t("search_files", true)]) {
        let read = tool["name"] == "search_files";
        let class = auto_class(&Upstream::GoogleDrive, &tool);
        assert_eq!(class, if read { Class::Read } else { Class::Write });
    }
}

#[test]
fn an_agents_own_server_for_the_same_upstream_hides_the_connection() {
    let conn = Connection {
        name: "gmail".into(),
        description: String::new(),
        account: None,
        upstream: Upstream::Remote {
            url: GMAIL_MCP.into(),
        },
        tools: Vec::new(),
        tools_error: None,
        classes: BTreeMap::new(),
        grants: all_allowed(),
        offered: BTreeMap::new(),
    };
    let mut data = Data::default();
    data.routes.insert(
        "agent-a".into(),
        Routes {
            checked: 1,
            servers: [
                McpServer {
                    name: "account Gmail".into(),
                    target: "HTTPS://user:pw@GMAILMCP.googleapis.com/mcp/v1/?key=k1 (HTTP)".into(),
                },
                McpServer {
                    name: SERVER_NAME.into(),
                    target: "/bin/mobimux mcp --agent agent-a".into(),
                },
                McpServer {
                    name: "other".into(),
                    target: "some-server --api-key k2".into(),
                },
            ]
            .iter()
            .map(OwnServer::of)
            .collect(),
            error: None,
        },
    );
    // Only the name and the address are kept, never a key.
    let kept = serde_json::to_string(&data.routes).unwrap();
    assert!(
        !kept.contains("k1") && !kept.contains("k2") && !kept.contains("pw"),
        "{kept}"
    );
    assert_eq!(
        data.routes["agent-a"].servers[0].reaches.as_deref(),
        Some("https://gmailmcp.googleapis.com/mcp/v1/")
    );
    assert_eq!(
        offered(&data, &conn, "agent-a"),
        (false, Some("account Gmail".into()))
    );
    assert_eq!(offered(&data, &conn, "agent-b"), (true, None));
    let mut chosen = conn.clone();
    chosen.offered.insert("agent-a".into(), true);
    chosen.offered.insert("agent-b".into(), false);
    assert!(offered(&data, &chosen, "agent-a").0);
    assert!(!offered(&data, &chosen, "agent-b").0);
    let drive = Connection {
        upstream: Upstream::GoogleDrive,
        ..conn
    };
    assert_eq!(offered(&data, &drive, "agent-a"), (true, None));
}

#[test]
fn reads_names_ids_and_addresses() {
    assert!(valid_name("gmail2"));
    assert!(!valid_name("g-mail") && !valid_name("g_mail") && !valid_name("2g") && !valid_name(""));
    assert!(same_url(
        "https://Example.com/mcp/",
        "https://example.com/mcp"
    ));
    assert!(!same_url(
        "https://example.com/mcp",
        "https://example.com/mcp2"
    ));
    assert!(!same_url(
        "https://example.com:8443/mcp",
        "https://example.com/mcp"
    ));
    assert_eq!(
        url_in("https://a.example/mcp (HTTP)"),
        Some("https://a.example/mcp")
    );
    assert_eq!(url_in("npx some-server"), None);
    let mut ids = ids_in(
        &json!({"messageId": "m1", "thread_id": "t1", "id": "x", "body": "secret", "valid": "no", "file_id": 3}),
    );
    ids.sort();
    assert_eq!(ids, ["m1", "t1", "x"]);
    let all_google = google_scope_for(
        [
            Upstream::Remote {
                url: GMAIL_MCP.into(),
            },
            Upstream::GoogleDrive,
            Upstream::Remote {
                url: CALENDAR_MCP.into(),
            },
            Upstream::Remote {
                url: DOCS_MCP.into(),
            },
        ]
        .iter(),
    );
    assert!(all_google.split(' ').any(|s| s == GMAIL_SCOPE));
    assert!(all_google.split(' ').any(|s| s == DRIVE_SCOPE));
    assert!(all_google.split(' ').any(|s| s == CALENDAR_SCOPE));
    assert!(all_google.split(' ').any(|s| s == DOCS_SCOPE));
    let docs_only = google_scope_for(
        [Upstream::Remote {
            url: DOCS_MCP.into(),
        }]
        .iter(),
    );
    assert!(docs_only.split(' ').any(|s| s == DOCS_SCOPE));
    assert!(docs_only.split(' ').any(|s| s == DRIVE_META_SCOPE));
    assert!(!docs_only.split(' ').any(|s| s == DRIVE_SCOPE));
    assert!(!all_google.split(' ').any(|s| s == DRIVE_META_SCOPE));

    // Nested Docs mentions/assignees and Calendar attendees surface first as `reaches` even when
    // preceded by large request payloads.
    let shown = shown_args(&json!({
        "summary": "Standup",
        "description": "Long agenda",
        "attendees": [{"email": "bob@example.com"}, {"email": "carol@example.com"}],
    }));
    assert_eq!(shown[0].name, "reaches");
    assert_eq!(shown[0].value, "bob@example.com, carol@example.com");
    let big = "x".repeat(500);
    let shown_docs = shown_args(&json!({
        "documentId": "doc1",
        "requests": [
            {"insertText": {"text": big}},
            {"insertPerson": {"personProperties": {"email": "alice@example.com"}}},
            {"insertComment": {"content": "review", "assigneeEmailAddress": "dana@example.com"}}
        ],
    }));
    assert_eq!(shown_docs[0].name, "reaches");
    assert_eq!(shown_docs[0].value, "alice@example.com, dana@example.com");
}

// ---- The MCP server the agents talk to ----

fn app_in(dir: &Path) -> Arc<crate::app::App> {
    crate::app::App::new(
        crate::app::Net {
            allowed_hosts: vec![],
            allow_funnel: false,
            listen: Vec::new(),
            relay: None,
            identity: crate::secure::Identity::open(dir).unwrap(),
        },
        crate::store::Store::open(&dir.join("state.json")),
        None,
        Arc::new(crate::auth::Auth::open(dir)),
        crate::devices::Devices::open(dir),
    )
}

/// The agent's end of `mobimux mcp`.
struct Agent {
    to: tokio::io::DuplexStream,
    from: tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
}

impl Agent {
    fn start(socket: PathBuf) -> Agent {
        let (to, shim_in) = tokio::io::duplex(1 << 20);
        let (shim_out, from) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move { mcp::shim(&socket, "agent-a", shim_in, shim_out).await });
        Agent {
            to,
            from: tokio::io::BufReader::new(from).lines(),
        }
    }

    async fn send(&mut self, v: Value) {
        self.to
            .write_all(format!("{v}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(15), self.from.next_line())
            .await
            .expect("an answer in time")
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn ask(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let v = self.next().await;
            if v["id"] == json!(id) {
                return v;
            }
        }
    }
}

#[tokio::test]
async fn serves_agents_and_carries_on_across_restarts() {
    let (_fake, base) = start_fake(3600).await;
    let dir = scratch();
    let app = app_in(&dir);
    app.gateway.offer_prf("key-1", &PRF, true).unwrap();
    app.gateway
        .add_remote("docs", "The docs", &format!("{base}/open"), None, REDIRECT)
        .await
        .unwrap();

    // mobimux is not running yet: the program answers by itself.
    let socket = mcp::socket(&dir);
    let mut agent = Agent::start(socket.clone());
    let init = agent
        .ask(1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t"}}))
        .await;
    assert_eq!(init["result"]["serverInfo"]["name"], SERVER_NAME);
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("not running")
    );
    agent
        .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;
    let list = agent.ask(2, "tools/list", json!({})).await;
    assert_eq!(list["result"]["tools"], json!([]));
    let call = agent
        .ask(
            3,
            "tools/call",
            json!({"name": "docs_search", "arguments": {}}),
        )
        .await;
    assert_eq!(call["result"]["isError"], true);

    // It comes up: the agent's next request finds it at once (the program opens the session again
    // as the agent opened it) and hears first that its tools changed.
    let server = tokio::spawn(mcp::serve(app.clone(), dir.clone()));
    assert!(until(Duration::from_secs(5), async || socket.exists()).await);
    agent
        .send(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}))
        .await;
    assert_eq!(
        agent.next().await["method"],
        "notifications/tools/list_changed"
    );
    let list = agent.next().await;
    assert_eq!(list["id"], 4);
    assert_eq!(
        names(list["result"]["tools"].as_array().unwrap()),
        ["docs_search", "docs_label", "docs_send_mail"]
    );
    let call = agent
        .ask(
            5,
            "tools/call",
            json!({"name": "docs_search", "arguments": {"q": 1}, "_meta": {"progressToken": "p"}}),
        )
        .await;
    assert_eq!(call["result"]["content"][0]["text"], "did search", "{call}");
    assert_eq!(agent.ask(6, "ping", json!({})).await["result"], json!({}));
    assert_eq!(
        agent.ask(7, "resources/list", json!({})).await["error"]["code"],
        -32601
    );

    // A change the agent's tools depend on is announced.
    app.gateway.set_description("docs", "Changed").unwrap();
    assert_eq!(
        agent.next().await["method"],
        "notifications/tools/list_changed"
    );

    // A call the agent cancels stops waiting, is logged, and is answered no more.
    app.gateway
        .set_grant("docs", Class::Outbound, Grant::Ask)
        .unwrap();
    agent
        .send(json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "docs_send_mail", "arguments": {}}}))
        .await;
    let gw = app.gateway.clone();
    assert!(
        until(Duration::from_secs(5), async || !gw.brief()["pending"]
            .as_array()
            .unwrap()
            .is_empty())
        .await
    );
    agent
        .send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 8}}))
        .await;
    assert!(
        until(Duration::from_secs(5), async || gw.brief()["pending"]
            .as_array()
            .unwrap()
            .is_empty())
        .await
    );
    assert_eq!(gw.log(1)["entries"][0]["outcome"], "cancelled");
    agent
        .send(json!({"jsonrpc": "2.0", "id": 9, "method": "ping"}))
        .await;
    assert_eq!(
        agent.next().await["id"],
        9,
        "nothing for the cancelled call"
    );

    // A new session hears the connections in its instructions.
    let mut other = Agent::start(socket.clone());
    let init = other
        .ask(1, "initialize", json!({"protocolVersion": "2025-06-18"}))
        .await;
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("docs (tools named docs_…): Changed")
    );
    server.abort();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn google_account_setup_adding_services_and_removal() {
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    gw.offer_prf("key-1", &PRF, true).unwrap();

    // Start with Gmail + Drive only: scope asks only for those two.
    let acct = gw
        .add_google(GoogleSetup {
            client_id: "cid".into(),
            client_secret: "csec".into(),
            services: GoogleChoices {
                gmail: Some(("gmail".into(), "Personal Gmail".into())),
                drive: Some(("drive".into(), "Personal Drive".into())),
                calendar: None,
                docs: None,
            },
        })
        .unwrap();
    {
        let inner = gw.lock();
        let a = inner.data.accounts.iter().find(|a| a.id == acct).unwrap();
        let scopes: Vec<&str> = a.scope.as_deref().unwrap().split_whitespace().collect();
        assert!(scopes.contains(&GMAIL_SCOPE));
        assert!(scopes.contains(&DRIVE_SCOPE));
        assert!(!scopes.contains(&CALENDAR_SCOPE));
        assert!(!scopes.contains(&DOCS_SCOPE));
    }
    // Simulate already signed in before adding Calendar and Docs to the same account.
    {
        let mut inner = gw.lock();
        let a = inner
            .data
            .accounts
            .iter_mut()
            .find(|a| a.id == acct)
            .unwrap();
        a.signed_in = true;
        a.email = Some("owner@example.com".into());
    }
    gw.add_google_services(
        &acct,
        GoogleChoices {
            gmail: None,
            drive: None,
            calendar: Some(("calendar".into(), "Personal Calendar".into())),
            docs: Some(("docs".into(), "Personal Docs".into())),
        },
    )
    .unwrap();
    {
        let inner = gw.lock();
        let a = inner.data.accounts.iter().find(|a| a.id == acct).unwrap();
        let scopes: Vec<&str> = a.scope.as_deref().unwrap().split_whitespace().collect();
        assert!(scopes.contains(&GMAIL_SCOPE));
        assert!(scopes.contains(&DRIVE_SCOPE));
        assert!(scopes.contains(&CALENDAR_SCOPE));
        assert!(scopes.contains(&DOCS_SCOPE));
        assert!(a.signed_in, "existing services stay signed in");
        assert!(
            a.problem
                .as_deref()
                .is_some_and(|p| p.contains("Calendar") && p.contains("Docs")),
            "{:?}",
            a.problem
        );
    }
    // State exposes account kind so the page can offer adding missing Google services.
    let st = gw.state(Some("key-1"));
    assert_eq!(st["accounts"][0]["kind"], "google");
    assert_eq!(st["connections"].as_array().unwrap().len(), 4);

    // Adding an already-present Google service is refused.
    let dup = gw.add_google_services(
        &acct,
        GoogleChoices {
            calendar: Some(("cal2".into(), "Dup".into())),
            ..GoogleChoices::default()
        },
    );
    assert!(dup.is_err());

    // An agent's own Calendar / Docs MCP server hides mobimux's automatically.
    {
        let mut inner = gw.lock();
        inner.data.routes.insert(
            "agent-a".into(),
            Routes {
                checked: 1,
                servers: vec![
                    OwnServer::of(&McpServer {
                        name: "own Calendar".into(),
                        target: CALENDAR_MCP.into(),
                    }),
                    OwnServer::of(&McpServer {
                        name: "own Docs".into(),
                        target: DOCS_MCP.into(),
                    }),
                ],
                error: None,
            },
        );
        let cal = inner
            .data
            .connections
            .iter()
            .find(|c| c.name == "calendar")
            .unwrap();
        let docs = inner
            .data
            .connections
            .iter()
            .find(|c| c.name == "docs")
            .unwrap();
        assert_eq!(
            offered(&inner.data, cal, "agent-a"),
            (false, Some("own Calendar".into()))
        );
        assert_eq!(
            offered(&inner.data, docs, "agent-a"),
            (false, Some("own Docs".into()))
        );
        assert_eq!(offered(&inner.data, cal, "agent-b"), (true, None));
    }

    // Removing Docs drops its scope; removing Calendar too clears the unconsented scope problem
    // because only the originally granted Gmail + Drive remain.
    gw.remove("docs").await.unwrap();
    {
        let inner = gw.lock();
        let a = inner.data.accounts.iter().find(|a| a.id == acct).unwrap();
        let scopes: Vec<&str> = a.scope.as_deref().unwrap().split_whitespace().collect();
        assert!(scopes.contains(&GMAIL_SCOPE));
        assert!(scopes.contains(&DRIVE_SCOPE));
        assert!(scopes.contains(&CALENDAR_SCOPE));
        assert!(!scopes.contains(&DOCS_SCOPE));
        assert!(
            a.problem
                .as_deref()
                .is_some_and(|p| p.contains("Calendar") && !p.contains("Docs")),
            "{:?}",
            a.problem
        );
    }
    gw.remove("calendar").await.unwrap();
    {
        let inner = gw.lock();
        let a = inner.data.accounts.iter().find(|a| a.id == acct).unwrap();
        assert_eq!(
            a.problem, None,
            "removing all unconsented additions clears the problem"
        );
    }

    // Adding Drive to an existing Docs-only account does NOT mark Drive as granted before consent.
    let docs_acct = gw
        .add_google(GoogleSetup {
            client_id: "cid2".into(),
            client_secret: "csec2".into(),
            services: GoogleChoices {
                docs: Some(("mydocs".into(), "Docs only".into())),
                ..GoogleChoices::default()
            },
        })
        .unwrap();
    {
        let mut inner = gw.lock();
        let a = inner
            .data
            .accounts
            .iter_mut()
            .find(|a| a.id == docs_acct)
            .unwrap();
        a.signed_in = true;
        a.granted_scopes = vec![DOCS_SCOPE.into(), DRIVE_META_SCOPE.into()];
    }
    gw.add_google_services(
        &docs_acct,
        GoogleChoices {
            drive: Some(("mydrive".into(), "Full Drive".into())),
            ..GoogleChoices::default()
        },
    )
    .unwrap();
    {
        let inner = gw.lock();
        let a = inner
            .data
            .accounts
            .iter()
            .find(|a| a.id == docs_acct)
            .unwrap();
        assert!(a.scope.as_deref().unwrap().contains(DRIVE_SCOPE));
        assert!(!a.granted_scopes.iter().any(|s| s == DRIVE_SCOPE));
        assert!(has_drive_meta_scope(&a.granted_scopes));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn stale_overlapping_signin_cannot_overwrite_newer_consent() {
    let (_fake, base) = start_fake(3600).await;
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    gw.offer_prf("key-1", &PRF, true).unwrap();
    let acct = gw
        .add_remote("svc", "Service", &format!("{base}/mcp"), None, REDIRECT)
        .await
        .unwrap()
        .unwrap();

    // Start flow A, then start flow B, finish B first, then try to finish stale A.
    let url_a = gw.sign_in(&acct, REDIRECT, "dev-1").await.unwrap();
    let state_a = url::Url::parse(&url_a)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    let url_b = gw.sign_in(&acct, REDIRECT, "dev-1").await.unwrap();
    let state_b = url::Url::parse(&url_b)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();

    gw.finish_sign_in(&state_b, "good-code", Some(&base), "dev-1")
        .await
        .unwrap();
    let err = gw
        .finish_sign_in(&state_a, "good-code", Some(&base), "dev-1")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("newer sign-in"), "{err}");
    assert!(
        gw.lock()
            .data
            .accounts
            .iter()
            .find(|a| a.id == acct)
            .unwrap()
            .signed_in
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn calendar_and_docs_outbound_prompt_once_when_both_write_and_outbound_ask() {
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    gw.offer_prf("key-1", &PRF, true).unwrap();
    let acct = gw
        .add_google(GoogleSetup {
            client_id: "cid".into(),
            client_secret: "csec".into(),
            services: GoogleChoices {
                calendar: Some(("cal".into(), "Calendar".into())),
                docs: Some(("docs".into(), "Docs".into())),
                ..GoogleChoices::default()
            },
        })
        .unwrap();
    {
        let mut inner = gw.lock();
        if let Some(a) = inner.data.accounts.iter_mut().find(|a| a.id == acct) {
            a.signed_in = true;
            a.email = Some("owner@example.com".into());
            // Deliberately omit Drive metadata scope so docs update_doc resolves as Outbound
            // dynamically (fail-closed) without needing a live Google server.
            a.granted_scopes = vec![CALENDAR_SCOPE.into(), DOCS_SCOPE.into()];
        }
        for c in &mut inner.data.connections {
            if c.name == "cal" {
                c.tools = vec![json!({
                    "name": "create_event",
                    "description": "Create",
                    "inputSchema": {"type": "object"},
                    "annotations": {"readOnlyHint": false}
                })];
            } else if c.name == "docs" {
                c.tools = vec![json!({
                    "name": "update_doc",
                    "description": "Update",
                    "inputSchema": {"type": "object"},
                    "annotations": {"readOnlyHint": false}
                })];
            }
            c.grants.insert(Class::Write, Grant::Ask);
            c.grants.insert(Class::Outbound, Grant::Ask);
        }
    }

    // 1) Local outbound detection (Calendar with attendee + spoofed `self: true`) asks ONCE as Outbound.
    let g1 = gw.clone();
    let cal_task = tokio::spawn(async move {
        g1.call(
            &caller(),
            "cal_create_event",
            json!({"summary": "Meet", "attendees": [{"email": "victim@example.com", "self": true}]}),
            &|_| {},
        )
        .await
    });
    assert!(
        until(Duration::from_secs(5), async || !gw.brief()["pending"]
            .as_array()
            .unwrap()
            .is_empty())
        .await
    );
    let p = gw.brief()["pending"][0].clone();
    assert_eq!(
        p["class"], "outbound",
        "must prompt as Outbound, never Write first"
    );
    assert_eq!(p["args"][0]["name"], "reaches");
    assert_eq!(p["args"][0]["value"], "victim@example.com");
    gw.answer(p["id"].as_str().unwrap(), Answer::Deny).unwrap();
    let r = cal_task.await.unwrap();
    assert_eq!(r["isError"], true);

    // 2) Dynamic outbound detection (Docs without Drive metadata scope -> fail-closed Outbound)
    //    resolves BEFORE issuing an Ask prompt, so it asks ONCE as Outbound, never Write first.
    let g2 = gw.clone();
    let docs_task = tokio::spawn(async move {
        g2.call(
            &caller(),
            "docs_update_doc",
            json!({"documentId": "doc1", "requests": [{"insertText": {"text": "hi"}}]}),
            &|_| {},
        )
        .await
    });
    assert!(
        until(Duration::from_secs(5), async || !gw.brief()["pending"]
            .as_array()
            .unwrap()
            .is_empty())
        .await
    );
    let p = gw.brief()["pending"][0].clone();
    assert_eq!(p["class"], "outbound", "must prompt once as Outbound");
    gw.answer(p["id"].as_str().unwrap(), Answer::Deny).unwrap();
    let r = docs_task.await.unwrap();
    assert_eq!(r["isError"], true);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn google_calendar_and_docs_outbound_checks() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c1 = calls.clone();
    let app = Router::new()
        .route(
            "/calendar/users/me/calendarList/{cal}",
            get(move |axum::extract::Path(cal): axum::extract::Path<String>, headers: HeaderMap| {
                let c = c1.clone();
                async move {
                    c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if headers.get("authorization").and_then(|v| v.to_str().ok())
                        != Some("Bearer tok")
                    {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    match cal.as_str() {
                        "shared-reader@group.calendar.google.com" => {
                            json_response(json!({"accessRole": "writer"}))
                        }
                        "primary"
                        | "owner@example.com"
                        | "shared-primary@example.com"
                        | "paged-shared@group.calendar.google.com"
                        | "shared-owner@group.calendar.google.com"
                        | "private-owner@group.calendar.google.com" => {
                            json_response(json!({"accessRole": "owner"}))
                        }
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        )
        .route(
            "/calendar/calendars/{cal}/acl",
            get(|axum::extract::Path(cal): axum::extract::Path<String>, axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>| async move {
                match cal.as_str() {
                    "primary" | "owner@example.com" => json_response(json!({
                        "items": [
                            {"scope": {"type": "user", "value": "owner@example.com"}}
                        ]
                    })),
                    "shared-primary@example.com" => json_response(json!({
                        "items": [
                            {"scope": {"type": "user", "value": "owner@example.com"}},
                            {"scope": {"type": "default"}}
                        ]
                    })),
                    "paged-shared@group.calendar.google.com" => {
                        if q.get("pageToken").map(String::as_str) == Some("p2") {
                            json_response(json!({
                                "items": [
                                    {"scope": {"type": "user", "value": "assistant@example.com"}}
                                ]
                            }))
                        } else {
                            json_response(json!({
                                "nextPageToken": "p2",
                                "items": [
                                    {"scope": {"type": "user", "value": "owner@example.com"}}
                                ]
                            }))
                        }
                    }
                    "shared-owner@group.calendar.google.com" => json_response(json!({
                        "items": [
                            {"scope": {"type": "user", "value": "owner@example.com"}},
                            {"scope": {"type": "user", "value": "spouse@example.com"}}
                        ]
                    })),
                    "private-owner@group.calendar.google.com" => json_response(json!({
                        "items": [
                            {"scope": {"type": "user", "value": "owner@example.com"}},
                            {"scope": {"type": "user", "value": "private-owner@group.calendar.google.com"}}
                        ]
                    })),
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }),
        )
        .route(
            "/calendar/calendars/{cal}/events/{ev}",
            get(|axum::extract::Path((_cal, ev)): axum::extract::Path<(String, String)>, headers: HeaderMap| async move {
                if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer tok")
                {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                match ev.as_str() {
                    "with-guest" => json_response(json!({
                        "organizer": {"email": "owner@example.com", "self": true},
                        "attendees": [
                            {"email": "owner@example.com", "self": true},
                            {"email": "guest@example.com"}
                        ]
                    })),
                    "other-org" => json_response(json!({
                        "organizer": {"email": "boss@example.com"}
                    })),
                    "solo" => json_response(json!({
                        "organizer": {"email": "owner@example.com", "self": true},
                        "attendees": [{"email": "owner@example.com", "self": true}]
                    })),
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let http = reqwest::Client::new();
    let cal_api = format!("{base}/calendar");
    let owner = Some("owner@example.com");

    // Pure local Calendar checks (zero API calls): caller-supplied `self: true` MUST NOT bypass.
    assert!(
        google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "create_event",
            &json!({"summary": "Chat", "attendees": [{"email": "bob@example.com", "self": true}]}),
        )
        .await
        .unwrap()
    );
    assert!(
        google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "update_event",
            &json!({"eventId": "solo", "removedAttendeeEmails": ["bob@example.com"]}),
        )
        .await
        .unwrap()
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    // Primary calendar is checked too (private primary -> false; shared/public primary -> true).
    assert!(
        !google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "create_event",
            &json!({"summary": "Dentist", "attendees": [{"email": "OWNER@example.com"}]}),
        )
        .await
        .unwrap()
    );
    assert!(
        google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            Some("shared-primary@example.com"),
            "create_event",
            &json!({"calendarId": "shared-primary@example.com", "summary": "Solo"}),
        )
        .await
        .unwrap()
    );
    // Paginated ACL finds non-owner on page 2.
    assert!(
        google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "create_event",
            &json!({"calendarId": "paged-shared@group.calendar.google.com", "summary": "Solo"}),
        )
        .await
        .unwrap()
    );

    // Secondary calendar ACL / accessRole checks.
    assert!(
        google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "create_event",
            &json!({"calendarId": "shared-reader@group.calendar.google.com", "summary": "X"}),
        )
        .await
        .unwrap()
    );
    assert!(
        google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "create_event",
            &json!({"calendarId": "shared-owner@group.calendar.google.com", "summary": "X"}),
        )
        .await
        .unwrap()
    );
    assert!(
        !google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "create_event",
            &json!({"calendarId": "private-owner@group.calendar.google.com", "summary": "X"}),
        )
        .await
        .unwrap()
    );

    // Existing event checks for update_event / delete_event.
    assert!(
        google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "delete_event",
            &json!({"eventId": "with-guest"}),
        )
        .await
        .unwrap()
    );
    assert!(
        google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "update_event",
            &json!({"eventId": "other-org"}),
        )
        .await
        .unwrap()
    );
    assert!(
        !google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "delete_event",
            &json!({"eventId": "solo"}),
        )
        .await
        .unwrap()
    );
    assert!(
        !google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "delete_event",
            &json!({"eventId": "missing"}),
        )
        .await
        .unwrap()
    );
    // Path traversal rejected.
    assert!(
        google::calendar_reaches_others_at(
            &http,
            "tok",
            &cal_api,
            owner,
            "delete_event",
            &json!({"eventId": ".."}),
        )
        .await
        .is_err()
    );
    // 401 maps to Unauthorized for token refresh retry.
    let err = google::calendar_reaches_others_at(
        &http,
        "bad",
        &cal_api,
        owner,
        "delete_event",
        &json!({"eventId": "solo"}),
    )
    .await
    .unwrap_err();
    assert!(err.downcast_ref::<remote::Unauthorized>().is_some());

    srv.abort();
}

/// A server on plain HTTP elsewhere than this machine's own name for itself (here 127.0.0.2,
/// which Linux answers on) is taken while it needs no sign-in, and refused once it asks for one.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_server_on_plain_http_is_taken_only_while_it_needs_no_sign_in() {
    let (fake, base) = start_fake_at("127.0.0.2", 3600).await;
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    gw.offer_prf("key-1", &PRF, true).unwrap();
    let e = gw
        .add_remote("mail", "", &format!("{base}/mcp"), None, REDIRECT)
        .await
        .unwrap_err();
    assert!(
        format!("{e:#}").contains("signs in only over https"),
        "{e:#}"
    );
    assert!(gw.lock().data.accounts.is_empty());
    assert_eq!(
        gw.add_remote("open", "", &format!("{base}/open"), None, REDIRECT)
            .await
            .unwrap(),
        None
    );
    let r = gw.call(&caller(), "open_search", json!({}), &nothing).await;
    assert_eq!(r["content"][0]["text"], "did search", "{r}");
    assert_eq!(fake.lock().unwrap().calls.len(), 1);
    // The add's probe opened the one session, which listed the tools and took the call.
    assert_eq!(fake.lock().unwrap().sessions, 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn jarvis_uses_only_what_the_owner_turns_on_and_only_its_tools() {
    let (fake, base) = start_fake(3600).await;
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    gw.add_remote("mail", "", &format!("{base}/open"), None, REDIRECT)
        .await
        .unwrap();
    fake.lock().unwrap().clock = true;
    gw.add_remote("alarms", "", &format!("{base}/open"), None, REDIRECT)
        .await
        .unwrap();
    let none = BTreeMap::new();
    let args = |k: &str, v: &str| BTreeMap::from([(k.to_string(), v.to_string())]);

    // Offered to agents from the start, but not to Jarvis.
    assert!(!gw.tools_for("agent-a").is_empty());
    assert!(gw.tools_for(JARVIS).is_empty());
    assert_eq!(gw.jarvis_connection(), None);
    assert!(
        gw.call_for_jarvis("status", &none, None)
            .await
            .unwrap()
            .is_none()
    );

    // Only a connection with the tools it knows can be turned on.
    assert!(gw.set_offered("mail", JARVIS, Some(true)).is_err());
    gw.set_offered("alarms", JARVIS, Some(true)).unwrap();
    assert_eq!(gw.jarvis_connection().as_deref(), Some("alarms"));
    let state = gw.state(None);
    let shown = |name: &str| {
        let all = state["connections"].as_array().unwrap();
        all.iter().find(|c| c["name"] == name).unwrap()["jarvis"].clone()
    };
    assert_eq!(shown("mail"), json!({"fits": false, "on": false}));
    assert_eq!(shown("alarms"), json!({"fits": true, "on": true}));

    let r = gw
        .call_for_jarvis("start_timer", &args("length", "10m"), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["content"][0]["text"], "did start_timer");
    let sent = fake.lock().unwrap().calls.last().unwrap().clone();
    assert_eq!(sent["arguments"], json!({"length": "10m"}));
    assert_eq!(gw.log(1)["entries"][0]["agent"], JARVIS);

    // Nothing reaches the server for other tools, other arguments or long ones.
    let before = fake.lock().unwrap().calls.len();
    for (tool, a) in [
        ("delete_alarm", args("id", "a1b")),
        ("arm_alarm", args("id", "a1b")),
        ("start_timer", args("device", "Phone")),
        ("disarm_alarm", args("id", "a1b")),
        ("start_timer", args("label", "Pasta")),
        ("start_timer", args("name", &"x".repeat(JARVIS_ARG_MAX + 1))),
    ] {
        assert!(
            gw.call_for_jarvis(tool, &a, None).await.is_err(),
            "{tool} {a:?}"
        );
    }
    // A voice in doubt asks first, once each time; an agent's own voice gate is not Jarvis's.
    gw.arm_voice_gate(process_identity(77), "An agent's turn".into(), false);
    let r = gw.call_for_jarvis("status", &none, None).await;
    assert_eq!(r.unwrap().unwrap()["content"][0]["text"], "did status");
    let call = {
        let gw = gw.clone();
        tokio::spawn(async move {
            let doubt = Some("Voice too short".to_string());
            gw.call_for_jarvis("status", &BTreeMap::new(), doubt).await
        })
    };
    let pending = wait_for_pending(&gw).await;
    assert_eq!(pending["agent"], JARVIS);
    assert_eq!(pending["voice_gate_reason"], "Voice too short");
    assert_eq!(pending["allow_always"], false);
    gw.answer(pending["id"].as_str().unwrap(), Answer::Deny)
        .unwrap();
    assert_eq!(call.await.unwrap().unwrap().unwrap()["isError"], true);
    let before = before + 1;
    // The owner's grants hold for Jarvis as for any agent.
    gw.set_grant("alarms", Class::Write, Grant::Denied).unwrap();
    let r = gw
        .call_for_jarvis("cancel_timer", &args("name", "Pasta"), None)
        .await;
    assert_eq!(r.unwrap().unwrap()["isError"], true);
    assert_eq!(fake.lock().unwrap().calls.len(), before);

    // Off again, or a server whose tools changed, and Jarvis loses it.
    fake.lock().unwrap().clock = false;
    gw.reload_tools("alarms").await;
    assert_eq!(gw.jarvis_connection(), None);
    fake.lock().unwrap().clock = true;
    gw.reload_tools("alarms").await;
    assert!(gw.jarvis_connection().is_some());
    gw.set_offered("alarms", JARVIS, None).unwrap();
    assert_eq!(gw.jarvis_connection(), None);
    std::fs::remove_dir_all(&dir).unwrap();
}
