//! The `telemetry-nerd` binary (the Rust daemon, spec section 4.1): `serve` is the daemon itself
//! (stores, DuckDB, the API and MCP: tn-store, tn-app, tn-mcp, tn-api); `bridge` and `hook` are
//! the `tn-shell` crate's, which this binary links.
//!
//! The bridge, hooks and daemon autostart live in `tn-shell` (crate `rust/tn-shell`) so that the
//! `tn-shell` binary the plugin launches every session and every prompt links neither DuckDB nor
//! the stores: a small, pure-Rust, static musl executable (69ix.43).

pub mod build_info;
pub mod rust_serve;

// rust_serve reads settings and the daemon state path from the shell crate
pub use tn_shell::{Cmd, HookCmd, daemon, init_logging, run, settings};

use anyhow::Result;
use clap::{Parser, Subcommand};

/// `telemetry-nerd <command>`: `serve` is the daemon; `bridge` and `hook` are the plugin's.
#[derive(Parser)]
#[command(name = "telemetry-nerd", version = build_info::VERSION, about = "Telemetry Nerd daemon")]
pub struct TnCli {
    #[command(subcommand)]
    command: TnCmd,
}

#[derive(Subcommand)]
enum TnCmd {
    /// Serve the workspace (UI, HTTP API, websockets, MCP): the daemon.
    Serve(rust_serve::ServeArgs),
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
