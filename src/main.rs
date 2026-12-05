//! mobimux: coding agents running in tmux, as web pages built for phones.

mod actions;
mod agents;
mod app;
mod auth;
mod complete;
mod devices;
mod files;
mod monitor;
mod notify;
mod procs;
mod push;
mod queue;
mod screen;
mod server;
mod store;
mod suggest;
mod system;
mod tmux;
mod uploads;
mod views;

use std::net::{IpAddr, SocketAddr};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

/// Shows the coding agents running in your tmux as web pages, with a chat view for phones.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Address to listen on. Anything but loopback needs --allow-plain-http: mobimux speaks plain
    /// HTTP and passkeys need HTTPS, so put it behind something that gives it, such as tailscale
    /// serve.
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
    /// Answer requests from the public internet through Tailscale Funnel. Without it they are
    /// refused, so turning Funnel on by mistake opens nothing. Passkeys are still set up only
    /// from the tailnet.
    #[arg(long)]
    allow_funnel: bool,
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
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mobimux=info".into()),
        )
        // Colours only on a terminal: the journal would keep their escape codes.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();
    let args = Args::parse();
    let store = store::Store::open_default();
    let state_dir = store
        .path()
        .parent()
        .map(std::path::Path::to_path_buf)
        .context("the state file has no folder")?;
    if let Some(Command::Enroll { url }) = args.command {
        return auth::enroll(&state_dir, url.as_deref());
    }
    if !args.bind.is_loopback() && !args.allow_plain_http {
        bail!(
            "refusing to listen on {} without HTTPS; use a private network proxy \
             (tailscale serve) to 127.0.0.1, or pass --allow-plain-http",
            args.bind
        );
    }
    let addr = SocketAddr::new(args.bind, args.port);
    let push = push::Push::open(&state_dir).map(Some).unwrap_or_else(|e| {
        tracing::warn!("notifications are off: {e:#}");
        None
    });
    let auth = std::sync::Arc::new(auth::Auth::open(&state_dir));
    let devices = devices::Devices::open(&state_dir);
    tokio::spawn(auth::serve_control(
        auth.clone(),
        state_dir,
        args.allow_hosts.clone(),
    ));
    tokio::spawn(auth::Auth::keep_saved(auth.clone()));
    let app = app::App::new(
        args.allow_hosts,
        args.allow_funnel,
        addr,
        store,
        push,
        auth.clone(),
        devices,
    );
    tokio::spawn(monitor::run(app.clone()));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("listening on {addr}"))?;
    tracing::info!("mobimux listening on http://{addr}");
    let serve = axum::serve(
        listener,
        server::router(app).into_make_service_with_connect_info::<SocketAddr>(),
    );
    tokio::select! {
        r = serve => r?,
        // Open pages hold their WebSockets for ever, so waiting for connections to end would hang
        // a stop: save what is only in memory and go.
        _ = stop_signal() => {
            tracing::info!("stopping");
            auth.flush();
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
