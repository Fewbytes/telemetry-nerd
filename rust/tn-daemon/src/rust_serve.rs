//! `telemetry-nerd serve`: the daemon. Same flags and environment as the Python daemon's
//! `serve` had (the black-box harness contract, 69ix.32): `--port --data-dir --source-url
//! --source-flavor`, healthy once `GET /api/health` answers 200; `TN_TEST_NOW_MS` freezes every
//! wall-clock now; `TN_PUBLIC_URL` is the UI URL; the daemon never opens a browser itself.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::serve::ListenerExt;
use clap::Args;

use crate::settings::{self, DEFAULT_ALLOWED_HOSTS};

include!(concat!(env!("OUT_DIR"), "/ui_files.rs"));

#[derive(Args, Debug)]
pub struct ServeArgs {
    #[arg(long, env = "TN_HOST", default_value = "127.0.0.1")]
    host: String,
    /// Default: TN_PORT, else 7070.
    #[arg(long)]
    port: Option<u16>,
    /// Default: TN_DATA_DIR, else $XDG_DATA_HOME/telemetry-nerd (~/.local/share/telemetry-nerd),
    /// the Python daemon's data dir, carried over (spec section 7.2).
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long, env = "TN_SOURCE_URL", default_value = "http://127.0.0.1:8428")]
    source_url: String,
    #[arg(long, env = "TN_SOURCE_FLAVOR", default_value = "victoriametrics")]
    source_flavor: String,
    /// The UI build to serve (default: the one embedded at build time).
    #[arg(long)]
    ui_dir: Option<PathBuf>,
    /// Extra Host/Origin accepted (repeatable), on top of loopback.
    #[arg(long = "allowed-host")]
    allowed_hosts: Vec<String>,
}

fn env_off(name: &str, off: &[&str]) -> bool {
    std::env::var(name)
        .map(|v| off.contains(&v.trim().to_lowercase().as_str()))
        .unwrap_or(false)
}

pub async fn serve(args: ServeArgs) -> Result<()> {
    let s = settings::Settings::from_env().map_err(|e| anyhow::anyhow!("ValueError: {e}"))?;
    let port = match args.port {
        Some(p) => p,
        None => s.port.parse().context("TN_PORT")?,
    };
    let data_dir = args.data_dir.unwrap_or_else(|| s.data_path());
    let public_host = match args.host.as_str() {
        "0.0.0.0" => "127.0.0.1".to_string(),
        "::" => "[::1]".to_string(),
        h => h.to_string(),
    };
    let ui_url = s
        .public_url
        .clone()
        .unwrap_or_else(|| format!("http://{public_host}:{port}"));
    let clock = tn_app::clock::Clock::from_env().map_err(|e| anyhow::anyhow!(e))?;
    // the public-source registry and the user's file over it: a bad file refuses to start
    tn_app::sources::check_public_sources().map_err(|e| anyhow::anyhow!(e))?;
    let app_settings = tn_app::Settings {
        data_dir: data_dir.clone(),
        ui_url: ui_url.clone(),
        version: crate::build_info::VERSION.to_string(),
        commit: crate::build_info::commit(),
        compute_off: env_off("TN_COMPUTE", &["off", "0", "false", "no"]),
        catalog: !env_off("TN_CATALOG", &["0", "off", "false", "no"]),
        source_url: Some(args.source_url),
        source_flavor: Some(args.source_flavor),
        resolution_ms: match std::env::var("TN_RESOLUTION") {
            Ok(r) if !r.is_empty() => {
                Some(tn_app::time::parse_duration(&r).map_err(|e| anyhow::anyhow!("TN_RESOLUTION: {e}"))?)
            }
            _ => None,
        },
    };
    let listener = tokio::net::TcpListener::bind((args.host.as_str(), port))
        .await
        .with_context(|| format!("cannot bind {}:{port}", args.host))?;
    let app = tn_app::App::open(app_settings, clock).with_context(|| format!("cannot open {}", data_dir.display()))?;
    // only claim daemon.json once the stores opened (a loser never overwrites the winner's)
    let pid = std::process::id();
    write_state(&data_dir, &ui_url, pid)?;
    // is compute installed? (spec 5.2: off the request path; a miss is cached 10 s)
    app.compute.probe_in_background();
    // tier-2: fail runs a stopped daemon left running, GC run dirs
    {
        let a = app.clone();
        tokio::task::spawn_blocking(move || a.code_startup());
    }
    // the sources' scrape spacing, in the background: startup never waits on it
    let learning = tokio::spawn(tn_app::sources::learn_resolutions(app.clone()));

    let mut allowed: Vec<String> = DEFAULT_ALLOWED_HOSTS.iter().map(|h| h.to_string()).collect();
    allowed.extend(s.extra_allowed_hosts().cloned());
    allowed.extend(args.allowed_hosts);
    let ui = match args.ui_dir {
        Some(d) => tn_api::Ui::Dir(d),
        None if !UI_FILES.is_empty() => tn_api::Ui::Embedded(UI_FILES),
        None => tn_api::Ui::None,
    };
    let api_app = app.clone();
    let api = tn_api::Api {
        app,
        allowed_hosts: Arc::new(allowed),
    };
    let router = tn_api::router(api, ui);
    tracing::info!("telemetry-nerd: workspace UI at {ui_url}, MCP at {ui_url}/mcp");
    let shutdown = async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term.recv() => {},
        }
    };
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    let served = axum::serve(listener, router).with_graceful_shutdown(shutdown).await;
    learning.abort();
    api_app.compute.pool.close();
    api_app.compute.kernels.close();
    remove_state(&data_dir, pid);
    served.context("server error")
}

fn write_state(data_dir: &std::path::Path, url: &str, pid: u32) -> Result<()> {
    let path = crate::daemon::state_path(data_dir);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::json!({"url": url, "pid": pid}).to_string())?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Remove daemon.json if it is still ours.
fn remove_state(data_dir: &std::path::Path, pid: u32) {
    let path = crate::daemon::state_path(data_dir);
    let ours = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("pid").and_then(serde_json::Value::as_u64))
        == Some(pid as u64);
    if ours {
        let _ = std::fs::remove_file(path);
    }
}
