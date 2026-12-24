//! `tn-shell`: the Rust front of Telemetry Nerd (prototype, bead 69ix.9).
//!
//! `tn-shell serve` binds the public port, starts the Python compute server
//! (`telemetry-nerd serve`) on a private loopback port (or uses `--upstream`), and serves:
//! MCP at `/mcp` (tools fetched from Python, calls forwarded), the UI's static files, the HTTP
//! API (proxied) and the `/ws` and `/ws/bridge` websockets (relayed).
//!
//! `tn-shell bridge` is the per-session stdio MCP bridge for Claude Code, in place of
//! `telemetry-nerd bridge`.

mod bridge;
mod http;
mod mcp;
mod python;
mod upstream;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::serve::ListenerExt;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "tn-shell", version, about = "Telemetry Nerd shell server (prototype)")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Serve the UI, HTTP API, websockets and MCP; Python runs as a child (compute server).
    Serve {
        #[arg(long, env = "TN_HOST", default_value = "127.0.0.1")]
        host: String,
        #[arg(long, env = "TN_PORT", default_value_t = 7070)]
        port: u16,
        /// UI build to serve (default: ui/dist under the current directory, if present).
        #[arg(long)]
        ui_dir: Option<PathBuf>,
        /// An already running Python daemon to front (no child is started).
        #[arg(long)]
        upstream: Option<String>,
        /// Command that runs the Python CLI (split on spaces).
        #[arg(long, env = "TN_SHELL_PYTHON", default_value = "uv run telemetry-nerd")]
        python: String,
        /// Extra Host/Origin accepted (repeatable), on top of loopback.
        #[arg(long = "allowed-host")]
        allowed_hosts: Vec<String>,
        /// Arguments after `--` go to `telemetry-nerd serve` (e.g. --data-dir, --source-url).
        #[arg(last = true)]
        serve_args: Vec<String>,
    },
    /// stdio MCP bridge for Claude Code: the daemon's tools plus channel delivery.
    Bridge {
        #[arg(long, env = "TN_DAEMON_URL", default_value = "http://127.0.0.1:7070")]
        daemon_url: String,
    },
}

fn consumer() -> String {
    if let Ok(c) = std::env::var("TN_CONSUMER")
        && !c.is_empty()
    {
        return c;
    }
    match std::env::var("CLAUDE_SESSION_ID") {
        Ok(sid) if !sid.is_empty() => format!("claude-{sid}"),
        _ => "claude".to_string(),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // stdout is the MCP channel in bridge mode: log to stderr only
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,rmcp=warn".into()),
        )
        .init();
    match Cli::parse().command {
        Cmd::Bridge { daemon_url } => {
            let channel = std::env::var("TN_CHANNEL").as_deref() == Ok("1");
            bridge::run(daemon_url, consumer(), channel).await
        }
        Cmd::Serve {
            host,
            port,
            ui_dir,
            upstream,
            python,
            allowed_hosts,
            serve_args,
        } => serve(host, port, ui_dir, upstream, python, allowed_hosts, serve_args).await,
    }
}

async fn serve(
    host: String,
    port: u16,
    ui_dir: Option<PathBuf>,
    upstream: Option<String>,
    python: String,
    extra_hosts: Vec<String>,
    serve_args: Vec<String>,
) -> Result<()> {
    let t0 = Instant::now();
    let public_host = match host.as_str() {
        "0.0.0.0" => "127.0.0.1",
        "::" => "[::1]",
        h => h,
    };
    let public_url = format!("http://{public_host}:{port}");
    let mut allowed: Vec<String> = ["127.0.0.1", "localhost", "::1"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    allowed.extend(extra_hosts.iter().cloned());
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .with_context(|| format!("cannot bind {host}:{port}"))?;
    let client = http::upstream_client();
    let mut child = None;
    let upstream_url = match upstream {
        Some(u) => u.trim_end_matches('/').to_string(),
        None => {
            let internal = python::free_port()?;
            let opts = python::PythonOptions {
                command: python.split_whitespace().map(String::from).collect(),
                serve_args,
                public_url: public_url.clone(),
                allowed_hosts: extra_hosts,
            };
            let mut c = python::spawn(&opts, internal)?;
            let url = format!("http://127.0.0.1:{internal}");
            python::wait_healthy(&client, &url, &mut c, Duration::from_secs(60)).await?;
            child = Some(c);
            url
        }
    };
    tracing::info!("compute server healthy at {upstream_url} after {:?}", t0.elapsed());
    let up = upstream::Upstream::new(&upstream_url);
    let tools = up.refresh().await;
    tracing::info!(
        "{} tools fetched from {upstream_url}/mcp after {:?}",
        tools.len(),
        t0.elapsed()
    );
    let handler = mcp::ShellHandler::new(up.clone(), up.instructions().await, "telemetry-nerd");
    let ui = ui_dir.or_else(|| Some(PathBuf::from("ui/dist")));
    let front = http::Front {
        upstream: upstream_url,
        client,
        allowed_hosts: Arc::new(allowed),
    };
    let app = http::router(front, handler, ui);
    tracing::info!("tn-shell: workspace UI at {public_url}, MCP at {public_url}/mcp");
    let shutdown = async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term.recv() => {},
        }
    };
    // Streamed proxy bodies go out in several writes: without TCP_NODELAY, Nagle plus the
    // client's delayed ACK adds ~40 ms to every proxied response.
    let listener = listener.tap_io(|tcp| {
        if let Err(e) = tcp.set_nodelay(true) {
            tracing::warn!("TCP_NODELAY: {e}");
        }
    });
    let served = axum::serve(listener, app).with_graceful_shutdown(shutdown).await;
    if let Some(mut c) = child {
        // SIGTERM lets uvicorn run its shutdown (kernels, DuckDB); kill after a grace period
        if let Some(pid) = c.id() {
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        }
        if tokio::time::timeout(Duration::from_secs(10), c.wait()).await.is_err() {
            let _ = c.kill().await;
        }
    }
    served.context("server error")
}
