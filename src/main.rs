//! mobimux: coding agents running in tmux, as web pages built for phones.

mod actions;
mod agents;
mod app;
mod auth;
mod bell;
mod boards;
mod channel;
mod complete;
#[path = "connectors/mod.rs"]
mod connector;
mod devices;
mod files;
mod followups;
mod fswatch;
mod gateway;
mod git;
mod idle;
mod jarvishistory;
mod monitor;
mod notify;
mod printed;
mod procs;
mod push;
mod queue;
mod recovery;
mod relay;
mod render;
mod restore;
mod screen;
mod secure;
mod server;
mod store;
mod stuck;
mod suggest;
mod system;
#[cfg(test)]
mod testutil;
mod tls;
mod tmux;
mod uploads;
mod usage;
mod views;
mod voice;
mod voiceprint;

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

/// Shows the coding agents running in your tmux as web pages, with a chat view for phones.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Address to listen on over plain HTTP. Anything but loopback needs --allow-plain-http:
    /// passkeys need HTTPS, so put mobimux behind something that gives it, such as tailscale
    /// serve, or give it HTTPS of its own with --https.
    #[arg(long, default_value = "127.0.0.1")]
    bind: IpAddr,
    #[arg(long, default_value_t = 7820)]
    port: u16,
    /// A host name the server answers to besides localhost, such as the name tailscale serve
    /// uses. Repeat for several.
    #[arg(long = "allow-host", value_name = "NAME")]
    allow_hosts: Vec<String>,
    /// Listen on a non-loopback address over plain HTTP, for an HTTPS proxy on another machine.
    #[arg(long)]
    allow_plain_http: bool,
    /// Also listen on this address and port over HTTPS, with --tls-cert and --tls-key, such as
    /// `192.168.1.20:7821` for phones on the home network. Repeat for several. The plain HTTP
    /// port stays as it is, for tailscale serve.
    #[arg(long, value_name = "ADDRESS:PORT", requires_all = ["tls_cert", "tls_key"], conflicts_with = "no_listen")]
    https: Vec<SocketAddr>,
    /// The certificate --https serves: PEM, the server's own first, then any intermediates.
    #[arg(long, value_name = "FILE", requires = "https")]
    tls_cert: Option<PathBuf>,
    /// The private key of --tls-cert, PEM.
    #[arg(long, value_name = "FILE", requires = "https")]
    tls_key: Option<PathBuf>,
    /// Answer requests from the public internet through Tailscale Funnel. Without it they are
    /// refused, so turning Funnel on by mistake opens nothing. Passkeys are still set up only
    /// from the tailnet.
    #[arg(long)]
    allow_funnel: bool,
    /// Also reach phones through this relay (a Cloudflare Worker you deploy, see RELAY.md), such
    /// as `https://mobimux-relay.<your-subdomain>.workers.dev`. mobimux keeps a connection open to
    /// it whenever the network allows. For a relay behind Cloudflare Access, give it a service token
    /// its policy allows with --relay-access-stdin (or MOBIMUX_RELAY_ACCESS_CLIENT_ID and
    /// MOBIMUX_RELAY_ACCESS_CLIENT_SECRET).
    #[arg(long, value_name = "URL")]
    relay: Option<String>,
    /// Read the relay's Cloudflare Access service token from stdin: the client id on the first
    /// line, the secret on the second. Keeps both out of the environment and the process list.
    #[arg(long, requires = "relay")]
    relay_access_stdin: bool,
    /// Do not listen on a port of mobimux's own: phones reach it only through --relay.
    #[arg(long, requires = "relay")]
    no_listen: bool,
    /// Optional loopback URL of a local Jarvis voice daemon (e.g. `http://127.0.0.1:7878`).
    /// When omitted, Jarvis mode is hidden and Read aloud uses browser speech.
    #[arg(long, value_name = "URL")]
    voice_url: Option<String>,
    /// Optional path to a file holding the bearer token for `--voice-url` (also read from
    /// `MOBIMUX_VOICE_TOKEN_FILE` when set).
    #[arg(long, value_name = "PATH", requires = "voice_url")]
    voice_token_file: Option<std::path::PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Prints a one-time code that lets a new phone or computer set up a passkey for the running
    /// mobimux, and a QR code that opens mobimux with the code filled in.
    Enroll {
        /// The address the phone opens mobimux at, when it is not https:// and the first
        /// --allow-host (for example `https://box.tailnet.ts.net:8443`).
        #[arg(long)]
        url: Option<String>,
    },
    /// Prints the public half of mobimux's relay key (made on first use), for the relay's
    /// HOST_KEY secret.
    RelayKey,
    /// The MCP server through which an agent on this machine reaches the owner's connections
    /// (their accounts elsewhere), on standard input and output. Agents start it themselves once
    /// it is added from mobimux's Settings, Connections.
    Mcp {
        /// The agent that starts it, by its plugin's id.
        #[arg(long, default_value = "")]
        agent: String,
        /// The running mobimux's state folder, when not the usual one.
        #[arg(long)]
        state: Option<std::path::PathBuf>,
    },
    /// Internal: a tmux bell hook's message to the running mobimux.
    #[command(hide = true)]
    Bell {
        /// The running server's bell socket.
        #[arg(long)]
        socket: std::path::PathBuf,
        /// The tmux server's socket path.
        #[arg(long)]
        server: String,
        /// The tmux session id.
        #[arg(long)]
        session: String,
        /// The pane that was active when the bell rang.
        #[arg(long)]
        pane: String,
    },
}

/// Raises the soft limit on open files to the hard one. launchd starts a service with 256, which
/// a scan's tmux commands (two pipes each) and the pages' connections can use up, and every
/// command after that fails with "Too many open files". macOS refuses a soft limit above
/// `OPEN_MAX` when the hard one is unlimited, so that is the fallback.
fn raise_open_files() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    const OPEN_MAX: u64 = 10_240;
    let limit = getrlimit(Resource::Nofile);
    let set = |current| {
        setrlimit(
            Resource::Nofile,
            Rlimit {
                current,
                maximum: limit.maximum,
            },
        )
    };
    let fallback = limit.maximum.map_or(OPEN_MAX, |max| max.min(OPEN_MAX));
    let raised = if limit.current == limit.maximum || set(limit.maximum).is_ok() {
        Ok(limit.maximum)
    } else if limit.current.is_some_and(|current| current >= fallback) {
        Ok(limit.current)
    } else {
        set(Some(fallback)).map(|()| Some(fallback))
    };
    let shown = |n: Option<u64>| n.map_or("unlimited".to_string(), |n| n.to_string());
    match raised {
        Ok(n) => tracing::info!("open files: up to {}", shown(n)),
        Err(e) => tracing::warn!("open files stay at {}: {e}", shown(limit.current)),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    // A tmux hook: no logging, no state, and nothing to say if mobimux is not running.
    if let Some(Command::Bell {
        socket,
        server,
        session,
        pane,
    }) = &args.command
    {
        let event = bell::BellEvent {
            server: server.into(),
            session: session.clone(),
            pane: pane.clone(),
        };
        let _ = bell::send(socket, &event);
        return Ok(());
    }
    // Standard output is the agent's MCP channel: nothing else may be written there, so no logging.
    if let Some(Command::Mcp { agent, state }) = &args.command {
        let dir = state.clone().unwrap_or_else(store::default_dir);
        return gateway::mcp::stdio(&dir, agent).await;
    }
    // Before logging starts: the key alone on standard output, to pipe into `wrangler secret put`.
    if let Some(Command::RelayKey) = args.command {
        let state = store::Store::open_default();
        let dir = state
            .path()
            .parent()
            .context("the state file has no folder")?;
        println!("{}", relay::public_text(&relay::key(dir)?));
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mobimux=info".into()),
        )
        // Colours only on a terminal: the journal would keep their escape codes.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();
    raise_open_files();
    let store = store::Store::open_default();
    let state_dir = store
        .path()
        .parent()
        .map(std::path::Path::to_path_buf)
        .context("the state file has no folder")?;
    match args.command {
        Some(Command::Enroll { url }) => return auth::enroll(&state_dir, url.as_deref()),
        Some(Command::RelayKey) | Some(Command::Bell { .. }) | Some(Command::Mcp { .. }) | None => {
        }
    }
    if !args.bind.is_loopback() && !args.allow_plain_http {
        bail!(
            "refusing to listen on {} without HTTPS; use a private network proxy \
             (tailscale serve) to 127.0.0.1, or pass --allow-plain-http",
            args.bind
        );
    }
    let addr = SocketAddr::new(args.bind, args.port);
    let listen = (!args.no_listen).then_some(addr);
    let tls = match (&args.tls_cert, &args.tls_key) {
        (Some(cert), Some(key)) => Some(tls::acceptor(cert, key)?),
        _ => None,
    };
    // Every address mobimux listens on, for the status page.
    let listen_urls: Vec<String> = listen
        .iter()
        .map(|a| format!("http://{a}"))
        .chain(args.https.iter().map(|a| format!("https://{a}")))
        .collect();
    let identity = secure::Identity::open(&state_dir)?;
    let relay = match &args.relay {
        Some(url) => {
            let access = if args.relay_access_stdin {
                relay::Access::from_stdin()?
            } else {
                relay::Access::from_env()?
            };
            let relay = std::sync::Arc::new(relay::Relay::new(url, access)?);
            Some((relay, relay::key(&state_dir)?))
        }
        None => None,
    };
    let mut allowed_hosts = args.allow_hosts.clone();
    // The addresses a phone may open mobimux at, for `mobimux enroll`'s link: the relay first
    // when it is the only way in.
    let mut urls: Vec<String> = args
        .allow_hosts
        .iter()
        .map(|h| format!("https://{h}"))
        .collect();
    if let Some((r, _)) = &relay {
        allowed_hosts.push(r.host().to_string());
        let at = if listen_urls.is_empty() {
            0
        } else {
            urls.len()
        };
        urls.insert(at, r.url.clone());
    }
    let push = push::Push::open(&state_dir).map(Some).unwrap_or_else(|e| {
        tracing::warn!("notifications are off: {e:#}");
        None
    });
    let auth = std::sync::Arc::new(auth::Auth::open(&state_dir));
    let devices = devices::Devices::open(&state_dir);
    tokio::spawn(auth::serve_control(
        auth.clone(),
        state_dir.clone(),
        identity.public_text(),
        urls,
    ));
    tokio::spawn(auth::Auth::keep_saved(auth.clone()));
    let voice_client = match &args.voice_url {
        Some(url) => {
            let token_path = args
                .voice_token_file
                .clone()
                .or_else(|| std::env::var_os("MOBIMUX_VOICE_TOKEN_FILE").map(Into::into));
            let token = match token_path {
                Some(p) => Some(
                    std::fs::read_to_string(&p)
                        .with_context(|| {
                            format!("could not read voice token file {}", p.display())
                        })?
                        .trim()
                        .to_string(),
                ),
                None => None,
            };
            Some(std::sync::Arc::new(voice::VoiceClient::new(url, token)?))
        }
        None => None,
    };
    let app = app::App::new(
        app::Net {
            allowed_hosts,
            allow_funnel: args.allow_funnel,
            listen: listen_urls,
            relay: relay.as_ref().map(|(r, _)| r.clone()),
            identity,
        },
        store,
        push,
        auth.clone(),
        devices,
    );
    if let Some(vc) = voice_client {
        app.set_voice(vc.clone());
        tokio::spawn(vc.poll_loop(app.clone()));
    }
    let history = app.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(std::time::Duration::from_secs(60 * 60));
        loop {
            every.tick().await;
            if let Err(e) = history.jarvis_history.prune() {
                tracing::warn!("Jarvis's history: {e:#}");
            }
        }
    });
    tokio::spawn(gateway::mcp::serve(app.clone(), state_dir.clone()));
    tokio::spawn(bell::serve(app.clone(), state_dir));
    tokio::spawn(monitor::run(app.clone()));
    if let Some((r, key)) = relay {
        tokio::spawn(relay::run(app.clone(), r, key));
    }
    let mut servers = tokio::task::JoinSet::new();
    if let Some(addr) = listen {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .with_context(|| format!("listening on {addr}"))?;
        tracing::info!("mobimux listening on http://{addr}");
        let service =
            server::router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
        servers.spawn(async move { axum::serve(listener, service).await.context("serving HTTP") });
    }
    for &addr in &args.https {
        let tcp = tokio::net::TcpListener::bind(addr)
            .await
            .with_context(|| format!("listening on {addr}"))?;
        let acceptor = tls.clone().context("--https without a certificate")?;
        let listener = tls::Listener::new(tcp, acceptor)?;
        tracing::info!("mobimux listening on https://{addr}");
        let service =
            server::router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
        // A tap that does nothing: axum gives connection info (the client's address) for its own
        // TCP listener and for tapped ones, not for a listener of mobimux's own.
        use axum::serve::ListenerExt;
        servers.spawn(async move {
            axum::serve(listener.tap_io(|_| {}), service)
                .await
                .context("serving HTTPS")
        });
    }
    if servers.is_empty() {
        tracing::info!("mobimux listens on no port of its own: only through the relay");
    }
    let serve = async {
        match servers.join_next().await {
            Some(done) => done?,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        r = serve => r?,
        // Open pages hold their WebSockets for ever, so waiting for connections to end would hang
        // a stop: save what is only in memory and go.
        _ = stop_signal() => {
            tracing::info!("stopping");
            for connector in &app.connectors {
                connector.shutdown().await;
            }
            suggest::shutdown(&app).await;
            auth.flush();
            app.recovery
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .flush();
        }
    }
    std::process::exit(0)
}

/// Ctrl-C, or SIGTERM from `systemctl stop` and `restart`.
async fn stop_signal() {
    let mut term = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("cannot watch for SIGTERM: {e}");
            let _ = tokio::signal::ctrl_c().await;
            return;
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
