//! The `telemetry-nerd` binary (the Rust daemon, spec section 4.1): `serve` is the daemon itself
//! (stores, DuckDB, the API and MCP: tn-store, tn-app, tn-mcp, tn-api); `bridge`, `hook` and
//! `proxy` are the `tn-shell` crate's, which this binary links.
//!
//! The bridge, hooks and daemon autostart live in `tn-shell` (crate `rust/tn-shell`) so that the
//! `tn-shell` binary the plugin launches every session and every prompt links neither DuckDB nor
//! the stores: a small, pure-Rust, static musl executable (69ix.43).

pub mod build_info;
pub mod rust_serve;

// rust_serve reads settings and the daemon state path from the shell crate
pub use tn_shell::{Cmd, HookCmd, daemon, init_logging, run, settings};

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

/// `telemetry-nerd <command>`: `serve` is the Rust daemon; `proxy` is the legacy front over the
/// Python daemon (`tn-shell serve`).
#[derive(Parser)]
#[command(name = "telemetry-nerd", version = build_info::VERSION, about = "Telemetry Nerd daemon (Rust)")]
pub struct TnCli {
    #[command(subcommand)]
    command: TnCmd,
}

#[derive(Subcommand)]
enum TnCmd {
    /// Serve the workspace (UI, HTTP API, websockets, MCP) from the Rust daemon.
    Serve(rust_serve::ServeArgs),
    /// The legacy front: serve MCP and the UI, proxy the API to a Python daemon child.
    Proxy {
        #[arg(long, env = "TN_HOST", default_value = "127.0.0.1")]
        host: String,
        #[arg(long, env = "TN_PORT", default_value_t = 7070)]
        port: u16,
        #[arg(long)]
        ui_dir: Option<PathBuf>,
        #[arg(long)]
        upstream: Option<String>,
        #[arg(long, env = "TN_SHELL_PYTHON", default_value = "uv run telemetry-nerd")]
        python: String,
        #[arg(long = "allowed-host")]
        allowed_hosts: Vec<String>,
        #[arg(last = true)]
        serve_args: Vec<String>,
    },
    /// stdio MCP bridge for Claude Code: the daemon's tools plus session presence.
    Bridge {
        #[arg(long)]
        daemon_url: Option<String>,
        #[arg(long)]
        no_autostart: bool,
    },
    /// Plugin hooks (stdout is session context).
    Hook {
        #[command(subcommand)]
        hook: HookCmd,
    },
    /// Exit 0 when the daemon answers `GET /api/health` with `ok` (the container HEALTHCHECK:
    /// no Python, no curl).
    Health {
        /// Default: TN_DAEMON_URL, else http://127.0.0.1:<TN_PORT> (a wildcard TN_HOST is
        /// probed on loopback; TN_PUBLIC_URL is not used).
        #[arg(long)]
        url: Option<String>,
    },
}

/// The URL `telemetry-nerd health` probes.
fn health_url(url: Option<String>) -> Result<String> {
    let explicit = url.or_else(|| std::env::var("TN_DAEMON_URL").ok().filter(|u| !u.trim().is_empty()));
    if let Some(u) = explicit {
        return Ok(u.trim().trim_end_matches('/').to_string());
    }
    let s = settings::Settings::from_env().map_err(|e| anyhow::anyhow!("ValueError: {e}"))?;
    let host = match s.host.as_str() {
        "" | "0.0.0.0" => "127.0.0.1",
        "::" => "[::1]",
        h => h,
    };
    Ok(format!("http://{host}:{}", s.port))
}

pub fn tn_main() -> Result<()> {
    init_logging();
    match TnCli::parse().command {
        TnCmd::Serve(args) => {
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
            rt.block_on(rust_serve::serve(args))
        }
        TnCmd::Proxy {
            host,
            port,
            ui_dir,
            upstream,
            python,
            allowed_hosts,
            serve_args,
        } => run(Cmd::Serve {
            host,
            port,
            ui_dir,
            upstream,
            python,
            allowed_hosts,
            serve_args,
        }),
        TnCmd::Bridge {
            daemon_url,
            no_autostart,
        } => run(Cmd::Bridge {
            daemon_url,
            no_autostart,
        }),
        TnCmd::Hook { hook } => run(Cmd::Hook { hook }),
        TnCmd::Health { url } => {
            let url = health_url(url)?;
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            if rt.block_on(daemon::healthy(&daemon::client(), &url)) {
                println!("ok: {url}");
                Ok(())
            } else {
                anyhow::bail!("daemon not healthy at {url}")
            }
        }
    }
}
