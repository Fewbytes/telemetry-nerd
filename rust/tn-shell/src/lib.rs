//! The bridge, hooks and daemon autostart, shared by the `tn-shell` binary and the
//! `telemetry-nerd` binary (crate `tn-daemon`, which adds `serve`, the daemon). No DuckDB, no
//! stores, no C dependencies: the `tn-shell` binary is small and builds static musl (69ix.43).
//!
//! `tn-shell bridge` is the per-session stdio MCP bridge for Claude Code, daemon autostart
//! included (`daemon.rs`: it starts the `telemetry-nerd` beside its own executable).
//!
//! `tn-shell hook ensure|pending` are the plugin hooks (SessionStart, UserPromptSubmit).
//!
//! `tn-shell serve` is the front of the 69ix.9 prototype, kept for its e2e job: it binds the
//! public port, runs a daemon (`telemetry-nerd serve`) as its child on a private loopback port
//! (or fronts `--upstream`), and serves MCP at `/mcp` (tools fetched from the daemon, calls
//! forwarded), the UI's static files, the HTTP API (proxied) and the `/ws` and `/ws/bridge`
//! websockets (relayed).

pub mod bridge;
pub mod child;
pub mod daemon;
pub mod hooks;
pub mod http;
pub mod mcp;
pub mod settings;
pub mod upstream;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::serve::ListenerExt;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "tn-shell", version, about = "Telemetry Nerd bridge and plugin hooks")]
pub struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Front a daemon: serve the UI and MCP, proxy the HTTP API and websockets to a daemon child.
    Serve {
        #[arg(long, env = "TN_HOST", default_value = "127.0.0.1")]
        host: String,
        #[arg(long, env = "TN_PORT", default_value_t = 7070)]
        port: u16,
        /// UI build to serve (default: ui/dist under the current directory, if present).
        #[arg(long)]
        ui_dir: Option<PathBuf>,
        /// An already running daemon to front (no child is started).
        #[arg(long)]
        upstream: Option<String>,
        /// Command that runs the daemon binary (split on spaces).
        #[arg(long, env = "TN_DAEMON_CMD", default_value = "telemetry-nerd")]
        daemon: String,
        /// Extra Host/Origin accepted (repeatable), on top of loopback.
        #[arg(long = "allowed-host")]
        allowed_hosts: Vec<String>,
        /// Arguments after `--` go to `telemetry-nerd serve` (e.g. --data-dir, --source-url).
        #[arg(last = true)]
        serve_args: Vec<String>,
    },
    /// stdio MCP bridge for Claude Code: the daemon's tools plus session presence.
    Bridge {
        /// Daemon URL (default from settings; skips autostart). TN_DAEMON_URL works too.
        #[arg(long)]
        daemon_url: Option<String>,
        /// Do not spawn the daemon if it is not running.
        #[arg(long)]
        no_autostart: bool,
    },
    /// Plugin hooks (stdout is session context; same output as `telemetry-nerd hook <hook>`).
    Hook {
        #[command(subcommand)]
        hook: HookCmd,
    },
}

#[derive(Subcommand)]
pub enum HookCmd {
    /// SessionStart: make sure the daemon is running and print the workspace URL.
    Ensure,
    /// UserPromptSubmit: print pending user workspace events.
    Pending {
        /// Delivery consumer (default: per session).
        #[arg(long)]
        consumer: Option<String>,
    },
}

/// The environment variables Claude Code gives the session's id in, first found wins:
/// `CLAUDE_CODE_SESSION_ID` (what Claude Code exports; the hook's stdin `session_id` has the same
/// value), then `CLAUDE_SESSION_ID` (older releases, and set by hand).
pub const SESSION_ID_VARS: [&str; 2] = ["CLAUDE_CODE_SESSION_ID", "CLAUDE_SESSION_ID"];

/// The Claude Code session id from the environment ([`SESSION_ID_VARS`]), if any.
pub fn env_session_id() -> Option<String> {
    SESSION_ID_VARS
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))
}

/// The delivery consumer of this session's bridge (and its agent id, [`upstream::agent_id`]):
/// `TN_CONSUMER`, else `claude-<session id>`, else the bare `claude` (no session id: the daemon
/// then cannot tell this session's bridge and its hook's claims apart from others').
pub(crate) fn consumer() -> String {
    if let Ok(c) = std::env::var("TN_CONSUMER")
        && !c.is_empty()
    {
        return c;
    }
    match env_session_id() {
        Some(sid) => format!("claude-{sid}"),
        None => "claude".to_string(),
    }
}

/// Settings from the environment, or exit 1 as Python's `Settings.from_env()` raising would.
fn settings_or_exit() -> settings::Settings {
    settings::Settings::from_env().unwrap_or_else(|e| {
        eprintln!("tn-shell: ValueError: {e}");
        std::process::exit(1)
    })
}

/// `_bridge_url`: an explicit URL (flag or TN_DAEMON_URL) must be healthy and is never spawned;
/// otherwise `ensure_daemon` unless `--no-autostart`. With autostart, also how to start the
/// daemon again should it die while the session lasts (69ix.13).
async fn bridge_url(explicit: Option<String>, no_autostart: bool) -> (String, Option<upstream::Revive>) {
    // evaluated first, as `_bridge_url(args, Settings.from_env(), log)` does
    let s = settings_or_exit();
    let explicit = explicit.or_else(|| std::env::var("TN_DAEMON_URL").ok().filter(|u| !u.is_empty()));
    let client = daemon::client();
    if let Some(url) = explicit {
        if !daemon::healthy(&client, &url).await {
            tracing::error!(
                "daemon not healthy at {url} (hint: start it, e.g. `telemetry-nerd serve` or the \
                 container image, or unset TN_DAEMON_URL / drop --daemon-url to autostart one)"
            );
            std::process::exit(1);
        }
        return (url, None);
    }
    if no_autostart {
        return (s.daemon_url(), None);
    }
    match daemon::ensure_daemon(&client, &s, daemon::ENSURE_WAIT).await {
        Ok(url) => (url, Some(revive(client, s))),
        Err(daemon::EnsureError::Runtime(e) | daemon::EnsureError::Os(e)) => {
            tracing::error!("cannot start telemetry-nerd daemon: {e}");
            std::process::exit(1);
        }
    }
}

fn revive(client: reqwest::Client, s: settings::Settings) -> upstream::Revive {
    Box::new(move || {
        let (client, s) = (client.clone(), s.clone());
        Box::pin(async move {
            daemon::ensure_daemon(&client, &s, daemon::ENSURE_WAIT)
                .await
                .map_err(|(daemon::EnsureError::Runtime(e) | daemon::EnsureError::Os(e))| e)
        })
    })
}

/// `tn-shell <command>`.
pub fn shell_main() -> Result<()> {
    init_logging();
    run(Cli::parse().command)
}

pub fn init_logging() {
    // stdout is the MCP channel in bridge mode and hook context in hook mode: log to stderr only
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,rmcp=warn".into()),
        )
        .init();
}

/// Run a shell command (`serve` here is the prototype front over a daemon child).
pub fn run(command: Cmd) -> Result<()> {
    if let Cmd::Hook { hook } = command {
        // a hook is a handful of sequential requests: no worker pool to start
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        // Settings first, as `_cmd_pending(Settings.from_env(), _hook_consumer(...))` evaluates
        let s = settings_or_exit();
        return rt.block_on(async {
            match hook {
                HookCmd::Ensure => {
                    if let Err(e) = hooks::ensure(s).await {
                        eprintln!("tn-shell: OSError: {e}");
                        std::process::exit(1);
                    }
                }
                HookCmd::Pending { consumer } => hooks::pending(s, hooks::hook_consumer(consumer)).await,
            }
            Ok(())
        });
    }
    // 69ix.13: the bridge serves one client and the front a handful (the UI, an MCP client): a
    // worker per core buys only threads (the bridge: 11 threads, 13.8 MB -> 3 threads, 12.7 MB)
    let rt = match command {
        Cmd::Bridge { .. } => tokio::runtime::Builder::new_current_thread().enable_all().build()?,
        _ => tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?,
    };
    rt.block_on(async {
        match command {
            Cmd::Bridge {
                daemon_url,
                no_autostart,
            } => {
                let (url, revive) = bridge_url(daemon_url, no_autostart).await;
                bridge::run(url, consumer(), revive).await
            }
            Cmd::Serve {
                host,
                port,
                ui_dir,
                upstream,
                daemon,
                allowed_hosts,
                serve_args,
            } => serve(host, port, ui_dir, upstream, daemon, allowed_hosts, serve_args).await,
            Cmd::Hook { .. } => unreachable!(),
        }
    })
}

async fn serve(
    host: String,
    port: u16,
    ui_dir: Option<PathBuf>,
    upstream: Option<String>,
    daemon: String,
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
            let internal = child::free_port()?;
            let opts = child::ChildOptions {
                command: daemon.split_whitespace().map(String::from).collect(),
                serve_args,
                public_url: public_url.clone(),
                allowed_hosts: extra_hosts,
            };
            let mut c = child::spawn(&opts, internal)?;
            let url = format!("http://127.0.0.1:{internal}");
            child::wait_healthy(&client, &url, &mut c, Duration::from_secs(60)).await?;
            child = Some(c);
            url
        }
    };
    tracing::info!("daemon healthy at {upstream_url} after {:?}", t0.elapsed());
    let up = upstream::Upstream::new(&upstream_url);
    let tools = up.refresh().await;
    tracing::info!(
        "{} tools fetched from {upstream_url}/mcp after {:?}",
        tools.len(),
        t0.elapsed()
    );
    let handler = mcp::ShellHandler::front(up.clone(), up.instructions().await, "telemetry-nerd");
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
        // SIGTERM lets the daemon run its shutdown (kernels, DuckDB); kill after a grace period
        if let Some(pid) = c.id() {
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        }
        if tokio::time::timeout(Duration::from_secs(10), c.wait()).await.is_err() {
            let _ = c.kill().await;
        }
    }
    served.context("server error")
}
