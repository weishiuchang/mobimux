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
    rejected: usize,
    revoked: Vec<String>,
    calls: Vec<Value>,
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
            json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "fake"}})
        }
        "tools/list" => json!({"tools": mcp_tools()}),
        "tools/call" => {
            f.lock().unwrap().calls.push(msg["params"].clone());
            json!({"content": [{"type": "text", "text": format!("did {}", msg["params"]["name"].as_str().unwrap())}]})
        }
        m => panic!("method {m}"),
    };
    let mut resp = json_response(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    resp.headers_mut()
        .insert("mcp-session-id", "sess-1".parse().unwrap());
    resp
}

async fn start_fake(expires_in: u64) -> (Shared, String) {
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
        .with_state(f.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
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
    }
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
    // Locked (here: never made), nothing is added.
    assert!(
        gw.add_remote("docs", "", &url, None, REDIRECT)
            .await
            .is_err()
    );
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
    let mcp = format!("{base}/mcp");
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
    assert_eq!(
        auto_class(&Upstream::GoogleDrive, &t("share", false)),
        Class::Outbound
    );
    for tool in drive::tools() {
        let name = tool["name"].as_str().unwrap();
        let class = auto_class(&Upstream::GoogleDrive, tool);
        // A download writes a file on this machine: a write.
        let read = matches!(
            name,
            "search" | "get" | "read" | "revisions" | "permissions"
        );
        assert_eq!(class == Class::Read, read, "{name}");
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
        )
        .route(
            "/drive/files/{id}",
            get(|axum::extract::Path(id): axum::extract::Path<String>, headers: HeaderMap| async move {
                if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer tok")
                {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                match id.as_str() {
                    "shared_doc" => json_response(json!({"shared": true})),
                    "team_doc" => json_response(json!({"shared": false, "driveId": "d1"})),
                    "private_doc" => json_response(json!({"shared": false})),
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
    let drive_api = format!("{base}/drive");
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

    // Docs checks: mentions/comments locally, shared doc via Drive when Drive scope is present.
    assert!(
        google::docs_reaches_others_at(
            &http,
            "tok",
            &drive_api,
            false,
            "update_doc",
            &json!({"documentId": "private_doc", "requests": [{"insertPerson": {"personProperties": {"email": "a@b"}}}]}),
        )
        .await
        .unwrap()
    );
    assert!(
        google::docs_reaches_others_at(
            &http,
            "tok",
            &drive_api,
            false,
            "update_doc",
            &json!({"documentId": "private_doc", "requests": [{"insertComment": {"content": "hi"}}]}),
        )
        .await
        .unwrap()
    );
    assert!(
        google::docs_reaches_others_at(
            &http,
            "tok",
            &drive_api,
            true,
            "update_doc",
            &json!({"documentId": "shared_doc", "requests": [{"insertText": {"text": "hi"}}]}),
        )
        .await
        .unwrap()
    );
    assert!(
        google::docs_reaches_others_at(
            &http,
            "tok",
            &drive_api,
            true,
            "update_doc",
            &json!({"documentId": "team_doc", "requests": [{"insertText": {"text": "hi"}}]}),
        )
        .await
        .unwrap()
    );
    assert!(
        !google::docs_reaches_others_at(
            &http,
            "tok",
            &drive_api,
            true,
            "update_doc",
            &json!({"documentId": "private_doc", "requests": [{"insertText": {"text": "hi"}}]}),
        )
        .await
        .unwrap()
    );
    // Without Drive metadata capability, Docs edits fail closed as Outbound.
    assert!(
        google::docs_reaches_others_at(
            &http,
            "tok",
            &drive_api,
            false,
            "update_doc",
            &json!({"documentId": "shared_doc", "requests": [{"insertText": {"text": "hi"}}]}),
        )
        .await
        .unwrap()
    );
    assert!(
        !google::docs_reaches_others_at(
            &http,
            "tok",
            &drive_api,
            true,
            "update_doc",
            &json!({"documentId": "missing_doc", "requests": [{"insertText": {"text": "hi"}}]}),
        )
        .await
        .unwrap()
    );
    assert!(
        google::docs_reaches_others_at(
            &http,
            "tok",
            &drive_api,
            true,
            "update_doc",
            &json!({"documentId": "../bad", "requests": [{"insertText": {"text": "hi"}}]}),
        )
        .await
        .is_err()
    );
    let err = google::docs_reaches_others_at(
        &http,
        "bad",
        &drive_api,
        true,
        "update_doc",
        &json!({"documentId": "private_doc", "requests": [{"insertText": {"text": "hi"}}]}),
    )
    .await
    .unwrap_err();
    assert!(err.downcast_ref::<remote::Unauthorized>().is_some());

    srv.abort();
}

#[tokio::test]
async fn alarm_syncs_group_is_read_from_and_moved_by_the_added_command() {
    use super::alarms::tests::stand_in;
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    // Given no command, with none added, it says so, and looks for none on PATH itself.
    let e = gw.alarm_sync_group(None).await.unwrap_err();
    assert!(e.to_string().contains("no alarm-sync command"), "{e}");
    // A stand-in that keeps its group in a file of its own, and warns on its error output as
    // the real one does when it can't read the time zone.
    let (_a, command) = stand_in(
        "f=\"$0.group\"; \
         echo '/etc/localtime: no such file: using UTC' >&2; \
         if [ \"$1\" = group ] && [ $# = 1 ]; then cat \"$f\" 2>/dev/null || echo 'Home Alarms'; \
         elif [ \"$1\" = group ] && [ \"$2\" = -- ]; then printf '%s\\n' \"$3\" > \"$f\"; \
         else echo \"$@\"; fi",
    );
    // Before it is added, the command found is used; after, the added one, whatever is found.
    assert_eq!(
        gw.alarm_sync_group(Some(command.clone())).await.unwrap(),
        "Home Alarms"
    );
    gw.add_alarm_sync(command).await.unwrap();
    let elsewhere = Some(PathBuf::from("/nonexistent/alarm-sync"));
    assert_eq!(
        gw.alarm_sync_group(elsewhere.clone()).await.unwrap(),
        "Home Alarms"
    );
    assert_eq!(
        gw.move_alarm_sync(None, " Up -- stairs ").await.unwrap(),
        "Up -- stairs"
    );
    assert_eq!(gw.alarm_sync_group(None).await.unwrap(), "Up -- stairs");
    let e = gw.move_alarm_sync(None, "  ").await.unwrap_err();
    assert!(e.to_string().contains("1 to 32 characters"), "{e}");
    assert_eq!(gw.alarm_sync_group(None).await.unwrap(), "Up -- stairs");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn alarm_sync_is_offered_at_the_limit_and_refused_as_any_connection_is() {
    use super::alarms::tests::stand_in;
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    {
        let mut inner = gw.lock();
        for n in 0..MAX_CONNECTIONS {
            inner.data.connections.push(Connection {
                name: format!("remote{n}"),
                description: String::new(),
                account: None,
                upstream: Upstream::Remote {
                    url: "https://example.com/mcp".into(),
                },
                tools: Vec::new(),
                tools_error: None,
                classes: BTreeMap::new(),
                grants: all_allowed(),
                offered: BTreeMap::new(),
            });
        }
        assert_eq!(Gateway::alarm_sync_name(&inner.data).unwrap(), "alarms");
    }
    // The limit is checked before the command runs: this one would fail the check.
    let (_a, command) = stand_in("echo ran >> \"$0.ran\"; exit 1");
    let e = gw.add_alarm_sync(command.clone()).await.unwrap_err();
    assert!(
        e.to_string()
            .contains("as many connections as mobimux keeps"),
        "{e}"
    );
    assert!(!command.with_extension("ran").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn alarm_sync_runs_its_command_and_needs_no_unlock() {
    use super::alarms::tests::stand_in;
    let dir = scratch();
    let gw = Gateway::open(&dir, Vec::new(), None);
    // A command named by a relative path isn't added: it would depend on mobimux's folder.
    let e = gw.add_alarm_sync("alarm-sync".into()).await.unwrap_err();
    assert!(e.to_string().contains("not a full path in UTF-8"), "{e}");
    // A command that can't reach its group isn't added.
    let (_a, unreachable) = stand_in("echo 'no answer from the peer' >&2; exit 1");
    let e = gw.add_alarm_sync(unreachable).await.unwrap_err();
    assert!(e.to_string().contains("no answer from the peer"), "{e}");
    assert!(gw.tools_for("agent-a").is_empty());

    // One that does is added with no vault, named for the agents without asking, and offers its
    // tools, none of them outbound.
    let (_b, command) = stand_in("echo \"$@\"");
    assert_eq!(gw.add_alarm_sync(command.clone()).await.unwrap(), "alarms");
    assert_eq!(gw.lock().vault.status(), vault::Status::Missing);
    let tools = names(&gw.tools_for("agent-a"));
    for t in ["alarms_status", "alarms_set_alarm", "alarms_stop_ringing"] {
        assert!(tools.contains(&t.to_string()), "{tools:?}");
    }
    assert!(gw.instructions_for("agent-a").contains(
        "- alarms (tools named alarms_…): The owner's alarms and timers in Google Clock"
    ));
    let state = gw.state(None);
    let classes: HashMap<&str, &str> = state["connections"][0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["name"].as_str().unwrap(), t["class"].as_str().unwrap()))
        .collect();
    assert_eq!(classes["status"], "read");
    assert_eq!(classes["ping"], "read");
    assert_eq!(classes["set_alarm"], "write");
    assert_eq!(classes["delete_alarm"], "write");
    assert!(!classes.values().any(|c| *c == "outbound"), "{classes:?}");
    let e = gw.add_alarm_sync(command.clone()).await.unwrap_err();
    assert!(
        e.to_string().contains("connected already, as alarms"),
        "{e}"
    );

    // A call runs the command; a label that looks like an option stays the label.
    let r = gw
        .call(
            &caller(),
            "alarms_set_alarm",
            json!({"time": "06:45", "label": "--device"}),
            &nothing,
        )
        .await;
    assert_eq!(
        r["content"][0]["text"], "alarm --label --device -- 06:45",
        "{r}"
    );
    // One without its time fails, and the log says so.
    let r = gw
        .call(&caller(), "alarms_set_alarm", json!({}), &nothing)
        .await;
    assert_eq!(r["isError"], true, "{r}");
    let outcomes: Vec<String> = gw.log(2)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["outcome"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(outcomes, ["failed", "ok"]);

    // After a restart, with the passkey's lock made and closed, calls still run at once.
    assert_eq!(
        gw.offer_prf("key-1", &PRF, true).unwrap(),
        vault::Offered::Created
    );
    drop(gw);
    let gw = Gateway::open(&dir, Vec::new(), None);
    assert_eq!(gw.lock().vault.status(), vault::Status::Locked);
    let r = gw
        .call(
            &caller(),
            "alarms_arm_alarm",
            json!({"id": "k7q"}),
            &nothing,
        )
        .await;
    assert_eq!(r["content"][0]["text"], "on -- k7q", "{r}");
    gw.remove("alarms").await.unwrap();
    assert!(gw.tools_for("agent-a").is_empty());
    // With `alarms` taken by another connection, it takes the next free name.
    {
        let mut inner = gw.lock();
        for name in ["alarms", "alarms2"] {
            inner.data.connections.push(Connection {
                name: name.into(),
                description: String::new(),
                account: None,
                upstream: Upstream::Remote {
                    url: "https://example.com/mcp".into(),
                },
                tools: Vec::new(),
                tools_error: None,
                classes: BTreeMap::new(),
                grants: all_allowed(),
                offered: BTreeMap::new(),
            });
        }
        assert_eq!(Gateway::alarm_sync_name(&inner.data).unwrap(), "alarms3");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
