//! OAuth for connections: the authorization code flow with PKCE (S256), refresh, revocation, and,
//! for MCP servers, finding their authorization server (RFC 9728, then RFC 8414 or OpenID
//! discovery) and registering mobimux as a client there when they allow it (RFC 7591).

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

/// The most of an answer from an OAuth server read.
const ANSWER_MAX: usize = 1024 * 1024;

/// An authorization server, as a connection's account knows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    /// Who signs in (RFC 8414's `issuer`), which a sign-in's answer may name (RFC 9207).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// The server always names itself in a sign-in's answer, so one that does not is refused.
    #[serde(default)]
    pub names_itself: bool,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
}

impl Server {
    /// Refuses a sign-in's answer that names another issuer than this server (RFC 9207), or
    /// names none from a server that always does: a sign-in started here and answered by
    /// another server (a mix-up) must not reach this server's token endpoint.
    pub fn check_answer(&self, iss: Option<&str>) -> Result<()> {
        match (iss, &self.issuer) {
            (Some(got), Some(want)) if !super::same_url(got, want) => {
                bail!("That sign-in came back from another server ({got}): start it again.")
            }
            (None, Some(_)) if self.names_itself => {
                bail!("That sign-in came back without naming its server: start it again.")
            }
            _ => Ok(()),
        }
    }
}

/// Google's endpoints (<https://accounts.google.com/.well-known/openid-configuration>).
pub fn google() -> Server {
    Server {
        issuer: Some("https://accounts.google.com".into()),
        names_itself: false,
        authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth".into(),
        token_endpoint: "https://oauth2.googleapis.com/token".into(),
        revocation_endpoint: Some("https://oauth2.googleapis.com/revoke".into()),
        registration_endpoint: None,
    }
}

/// An OAuth client: its id, and its secret when it has one (a public client registered with
/// PKCE alone has none). The secret is kept only in the vault.
#[derive(Clone, Serialize, Deserialize)]
pub struct Client {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
}

impl Drop for Client {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.client_secret.zeroize();
    }
}

/// A PKCE pair: the verifier mobimux keeps, the challenge sent with the authorization request.
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

pub fn random_text(bytes: usize) -> Result<String> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(|e| anyhow!("no randomness: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}

pub fn pkce() -> Result<Pkce> {
    let verifier = random_text(32)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    Ok(Pkce {
        verifier,
        challenge,
    })
}

/// Whether an address is fit to send secrets to: HTTPS, or HTTP to this machine (for tests and
/// servers on it).
pub fn secure_url(url: &str) -> Result<Url> {
    let u = Url::parse(url).with_context(|| format!("not an address: {url}"))?;
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    match u.scheme() {
        "https" => Ok(u),
        "http" if local => Ok(u),
        _ => bail!("{url} is not an https address"),
    }
}

/// What goes into an authorization request.
pub struct Authorize<'a> {
    pub server: &'a Server,
    pub client_id: &'a str,
    pub redirect_uri: &'a str,
    pub scope: Option<&'a str>,
    pub state: &'a str,
    pub challenge: &'a str,
    /// The MCP server the token is for (RFC 8707); None for Google.
    pub resource: Option<&'a str>,
    /// More parameters, such as Google's `access_type=offline`.
    pub extra: &'a [(&'a str, &'a str)],
}

/// The address the owner's browser opens to sign in and allow access.
pub fn authorize_url(a: &Authorize<'_>) -> Result<String> {
    let mut u = secure_url(&a.server.authorization_endpoint)?;
    {
        let mut q = u.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", a.client_id)
            .append_pair("redirect_uri", a.redirect_uri)
            .append_pair("state", a.state)
            .append_pair("code_challenge", a.challenge)
            .append_pair("code_challenge_method", "S256");
        if let Some(scope) = a.scope.filter(|s| !s.is_empty()) {
            q.append_pair("scope", scope);
        }
        if let Some(r) = a.resource {
            q.append_pair("resource", r);
        }
        for (k, v) in a.extra {
            q.append_pair(k, v);
        }
    }
    Ok(u.into())
}

/// A token endpoint's answer.
#[derive(Deserialize)]
pub struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

impl Drop for Tokens {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access_token.zeroize();
        self.refresh_token.zeroize();
        self.id_token.zeroize();
    }
}

/// The authorization server will not take this refresh token again: the owner must sign in.
#[derive(Debug)]
pub struct Rejected(pub String);

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the account's sign-in has ended ({}): sign in again",
            self.0
        )
    }
}

impl std::error::Error for Rejected {}

/// Reads at most `max` bytes of an answer.
pub async fn read_limited(mut resp: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)
        .context("reading the answer")?
    {
        if out.len() + chunk.len() > max {
            bail!("the answer is too large");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn form(pairs: &[(&str, &str)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

/// Posts a form to a token endpoint and reads its tokens.
async fn token_request(
    http: &reqwest::Client,
    server: &Server,
    client: &Client,
    pairs: &[(&str, &str)],
) -> Result<Tokens> {
    let url = secure_url(&server.token_endpoint)?;
    let mut all: Vec<(&str, &str)> = pairs.to_vec();
    all.push(("client_id", &client.client_id));
    if let Some(secret) = &client.client_secret {
        all.push(("client_secret", secret));
    }
    let resp = http
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form(&all))
        .send()
        .await
        .context("reaching the account's sign-in server")?;
    let status = resp.status();
    let body = read_limited(resp, ANSWER_MAX).await?;
    if !status.is_success() {
        #[derive(Deserialize)]
        struct Fail {
            error: String,
            #[serde(default)]
            error_description: Option<String>,
        }
        let fail: Option<Fail> = serde_json::from_slice(&body).ok();
        return match fail {
            Some(f) if f.error == "invalid_grant" => {
                Err(Rejected(f.error_description.unwrap_or_else(|| f.error.clone())).into())
            }
            Some(f) => bail!(
                "the sign-in server refused: {}{}",
                f.error,
                f.error_description
                    .map(|d| format!(" ({d})"))
                    .unwrap_or_default()
            ),
            None => bail!("the sign-in server answered {status}"),
        };
    }
    serde_json::from_slice(&body).context("the sign-in server's answer is not tokens")
}

/// Trades an authorization code for tokens.
pub async fn exchange(
    http: &reqwest::Client,
    server: &Server,
    client: &Client,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
    resource: Option<&str>,
) -> Result<Tokens> {
    let mut pairs = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", redirect_uri),
    ];
    if let Some(r) = resource {
        pairs.push(("resource", r));
    }
    token_request(http, server, client, &pairs).await
}

/// A fresh access token from a refresh token. A `Rejected` error means the owner must sign in
/// again.
pub async fn refresh(
    http: &reqwest::Client,
    server: &Server,
    client: &Client,
    refresh_token: &str,
    resource: Option<&str>,
) -> Result<Tokens> {
    let mut pairs = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ];
    if let Some(r) = resource {
        pairs.push(("resource", r));
    }
    token_request(http, server, client, &pairs).await
}

/// Asks the authorization server to end a token's access (RFC 7009), where it has an endpoint
/// for that.
pub async fn revoke(
    http: &reqwest::Client,
    server: &Server,
    client: &Client,
    token: &str,
) -> Result<()> {
    let Some(endpoint) = &server.revocation_endpoint else {
        return Ok(());
    };
    let url = secure_url(endpoint)?;
    let mut pairs = vec![("token", token), ("client_id", client.client_id.as_str())];
    if let Some(secret) = &client.client_secret {
        pairs.push(("client_secret", secret));
    }
    let resp = http
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form(&pairs))
        .send()
        .await
        .context("reaching the account's sign-in server")?;
    if !resp.status().is_success() && resp.status() != reqwest::StatusCode::BAD_REQUEST {
        bail!("revoking answered {}", resp.status());
    }
    Ok(())
}

/// Who signed in, from an OpenID ID token. The token came straight from the token endpoint over
/// TLS, which OpenID Connect Core (3.1.3.7) lets stand for checking its signature.
#[derive(Debug, Deserialize)]
pub struct Claims {
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
}

pub fn claims(id_token: &str) -> Result<Claims> {
    let payload = id_token.split('.').nth(1).context("a bad ID token")?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .context("a bad ID token")?;
    serde_json::from_slice(&bytes).context("a bad ID token")
}

/// What an MCP server's discovery found.
#[derive(Debug)]
pub struct Discovered {
    pub server: Server,
    /// The scopes to ask for: from the server's challenge, else all it lists.
    pub scope: Option<String>,
    /// The protected resource the tokens are for.
    pub resource: String,
}

/// A parameter of a `WWW-Authenticate: Bearer` challenge.
fn challenge_param(header: &str, name: &str) -> Option<String> {
    let at = header.find(&format!("{name}="))?;
    let rest = &header[at + name.len() + 1..];
    let value = if let Some(quoted) = rest.strip_prefix('"') {
        quoted.split('"').next()?
    } else {
        rest.split([',', ' ']).next()?
    };
    (!value.is_empty()).then(|| value.to_string())
}

async fn get_json(http: &reqwest::Client, url: &str) -> Result<Option<serde_json::Value>> {
    let url = secure_url(url)?;
    let resp = http
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .context("reaching the server")?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let body = read_limited(resp, ANSWER_MAX).await?;
    Ok(serde_json::from_slice(&body).ok())
}

/// The well-known addresses for `issuer`'s metadata, in the order RFC 8414 and OpenID say.
fn metadata_urls(issuer: &Url) -> Vec<String> {
    let origin = issuer.origin().ascii_serialization();
    let path = issuer.path().trim_end_matches('/');
    if path.is_empty() {
        vec![
            format!("{origin}/.well-known/oauth-authorization-server"),
            format!("{origin}/.well-known/openid-configuration"),
        ]
    } else {
        vec![
            format!("{origin}/.well-known/oauth-authorization-server{path}"),
            format!("{origin}/.well-known/openid-configuration{path}"),
            format!("{origin}{path}/.well-known/openid-configuration"),
        ]
    }
}

/// Refuses an address an MCP server's metadata names, unless it is https, or loopback for a
/// server that is itself on loopback: a server elsewhere cannot point mobimux at this machine.
fn named_by(u: &str, mcp: &Url) -> Result<()> {
    let named = secure_url(u)?;
    let local = |u: &Url| matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if local(&named) && !local(mcp) {
        bail!("the server's metadata names {u}, on this machine");
    }
    Ok(())
}

fn server_from(meta: &serde_json::Value) -> Option<Server> {
    let s = |k: &str| meta.get(k).and_then(|v| v.as_str()).map(str::to_string);
    if let Some(methods) = meta
        .get("code_challenge_methods_supported")
        .and_then(|v| v.as_array())
        && !methods.iter().any(|m| m == "S256")
    {
        return None;
    }
    Some(Server {
        issuer: s("issuer"),
        names_itself: meta
            .get("authorization_response_iss_parameter_supported")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        authorization_endpoint: s("authorization_endpoint")?,
        token_endpoint: s("token_endpoint")?,
        revocation_endpoint: s("revocation_endpoint"),
        registration_endpoint: s("registration_endpoint"),
    })
}

/// Finds the authorization server of the MCP server at `mcp_url`, which answered 401 with
/// `www_authenticate`.
pub async fn discover(
    http: &reqwest::Client,
    mcp_url: &str,
    www_authenticate: Option<&str>,
) -> Result<Discovered> {
    let mcp = secure_url(mcp_url)?;
    let origin = mcp.origin().ascii_serialization();
    let path = mcp.path().trim_end_matches('/');
    let mut candidates: Vec<String> = www_authenticate
        .and_then(|h| challenge_param(h, "resource_metadata"))
        .into_iter()
        .collect();
    if !path.is_empty() {
        candidates.push(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ));
    }
    candidates.push(format!("{origin}/.well-known/oauth-protected-resource"));
    let challenge_scope = www_authenticate.and_then(|h| challenge_param(h, "scope"));
    let mut resource_meta = None;
    for c in &candidates {
        named_by(c, &mcp)?;
        if let Some(meta) = get_json(http, c).await? {
            resource_meta = Some(meta);
            break;
        }
    }
    // Servers of the 2025-03-26 revision have no resource metadata: the authorization server is
    // their own origin.
    let (issuer, resource, listed) = match &resource_meta {
        Some(meta) => {
            let issuer = meta
                .get("authorization_servers")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .context("the server names no authorization server")?
                .to_string();
            // RFC 9728 §3.3: metadata for another resource is not this server's.
            let resource = meta
                .get("resource")
                .and_then(|v| v.as_str())
                .unwrap_or(mcp_url)
                .to_string();
            if !super::same_url(&resource, mcp_url) {
                bail!("the server's metadata is for another server ({resource})");
            }
            let listed: Vec<String> = meta
                .get("scopes_supported")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            (issuer, resource, listed)
        }
        None => (origin.clone(), mcp_url.to_string(), Vec::new()),
    };
    named_by(&issuer, &mcp)?;
    let issuer_url = secure_url(&issuer)?;
    let mut server = None;
    for u in metadata_urls(&issuer_url) {
        if let Some(meta) = get_json(http, &u).await? {
            // RFC 8414 §3.3: the metadata must be the issuer's own.
            let named = meta.get("issuer").and_then(|v| v.as_str());
            if !named.is_some_and(|n| super::same_url(n, &issuer)) {
                bail!(
                    "the sign-in server's metadata names another issuer ({})",
                    named.unwrap_or("none")
                );
            }
            server = server_from(&meta);
            if server.is_some() {
                break;
            }
        }
    }
    let server = match server {
        Some(s) => s,
        None if resource_meta.is_none() => Server {
            issuer: None,
            names_itself: false,
            authorization_endpoint: format!("{origin}/authorize"),
            token_endpoint: format!("{origin}/token"),
            revocation_endpoint: None,
            registration_endpoint: Some(format!("{origin}/register")),
        },
        None => {
            bail!("the server's sign-in server has no usable metadata (it needs PKCE with S256)")
        }
    };
    for u in [&server.authorization_endpoint, &server.token_endpoint]
        .into_iter()
        .chain(server.revocation_endpoint.iter())
        .chain(server.registration_endpoint.iter())
    {
        named_by(u, &mcp)?;
    }
    let scope = challenge_scope.or_else(|| (!listed.is_empty()).then(|| listed.join(" ")));
    Ok(Discovered {
        server,
        scope,
        resource,
    })
}

/// Registers mobimux as a public client (PKCE, no secret unless the server gives one).
pub async fn register(
    http: &reqwest::Client,
    server: &Server,
    redirect_uri: &str,
) -> Result<Client> {
    let endpoint = server
        .registration_endpoint
        .as_deref()
        .context("the sign-in server takes no new clients: give a client id from its owner")?;
    let url = secure_url(endpoint)?;
    let body = serde_json::json!({
        "client_name": "mobimux",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    let resp = http
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .body(body.to_string())
        .send()
        .await
        .context("reaching the sign-in server")?;
    let status = resp.status();
    let answer = read_limited(resp, ANSWER_MAX).await?;
    if !status.is_success() {
        bail!(
            "the sign-in server would not register mobimux ({status}): {}",
            String::from_utf8_lossy(&answer)
                .chars()
                .take(200)
                .collect::<String>()
        );
    }
    serde_json::from_slice(&answer).context("the sign-in server's answer names no client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_answer_must_come_from_its_server() {
        let mut s = google();
        assert!(s.check_answer(None).is_ok());
        assert!(s.check_answer(Some("https://accounts.google.com/")).is_ok());
        assert!(s.check_answer(Some("https://evil.example.com")).is_err());
        s.names_itself = true;
        assert!(s.check_answer(None).is_err());
    }

    #[test]
    fn metadata_cannot_point_at_this_machine() {
        let remote = Url::parse("https://mcp.example.com/mcp").unwrap();
        let local = Url::parse("http://127.0.0.1:9/mcp").unwrap();
        assert!(named_by("https://auth.example.com/token", &remote).is_ok());
        assert!(named_by("http://127.0.0.1:8080/token", &remote).is_err());
        assert!(named_by("https://localhost/token", &remote).is_err());
        assert!(named_by("http://auth.example.com/token", &remote).is_err());
        assert!(named_by("http://127.0.0.1:8080/token", &local).is_ok());
    }

    #[test]
    fn pkce_challenge_is_the_verifiers_hash() {
        let p = pkce().unwrap();
        assert_eq!(p.verifier.len(), 43);
        assert_eq!(
            p.challenge,
            URL_SAFE_NO_PAD.encode(Sha256::digest(p.verifier.as_bytes()))
        );
    }

    #[test]
    fn the_authorization_address_carries_every_parameter() {
        let url = authorize_url(&Authorize {
            server: &google(),
            client_id: "id-1",
            redirect_uri: "https://box.tail1.ts.net/oauth/callback",
            scope: Some("openid email"),
            state: "st",
            challenge: "ch",
            resource: None,
            extra: &[("access_type", "offline")],
        })
        .unwrap();
        let u = Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "id-1");
        assert_eq!(q["redirect_uri"], "https://box.tail1.ts.net/oauth/callback");
        assert_eq!(q["scope"], "openid email");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["access_type"], "offline");
        assert!(!q.contains_key("resource"));
    }

    #[test]
    fn only_https_or_this_machine() {
        assert!(secure_url("https://example.com/x").is_ok());
        assert!(secure_url("http://127.0.0.1:9/x").is_ok());
        assert!(secure_url("http://example.com/x").is_err());
        assert!(secure_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn challenges_are_read() {
        let h = r#"Bearer error="invalid_token", resource_metadata="https://mcp.example/.well-known/oauth-protected-resource", scope="files:read files:write""#;
        assert_eq!(
            challenge_param(h, "resource_metadata").as_deref(),
            Some("https://mcp.example/.well-known/oauth-protected-resource")
        );
        assert_eq!(
            challenge_param(h, "scope").as_deref(),
            Some("files:read files:write")
        );
        assert_eq!(challenge_param("Bearer", "scope"), None);
    }

    #[test]
    fn id_token_claims() {
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"123","email":"a@example.com"}"#);
        let c = claims(&format!("x.{payload}.y")).unwrap();
        assert_eq!(c.sub, "123");
        assert_eq!(c.email.as_deref(), Some("a@example.com"));
    }

    #[test]
    fn metadata_addresses() {
        let u = Url::parse("https://as.example/tenant").unwrap();
        assert_eq!(
            metadata_urls(&u)[0],
            "https://as.example/.well-known/oauth-authorization-server/tenant"
        );
        let u = Url::parse("https://as.example").unwrap();
        assert_eq!(
            metadata_urls(&u),
            [
                "https://as.example/.well-known/oauth-authorization-server",
                "https://as.example/.well-known/openid-configuration"
            ]
        );
    }
}
