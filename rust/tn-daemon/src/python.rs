//! The Python compute server as a child process: `telemetry-nerd serve` on a loopback port of
//! its own, with `TN_PUBLIC_URL` set to the shell's URL so links in tool results point at the
//! shell, not at the internal port.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::process::{Child, Command};

pub struct PythonOptions {
    /// Command prefix that runs the CLI, e.g. `uv run telemetry-nerd` or `telemetry-nerd`.
    pub command: Vec<String>,
    /// Extra arguments after `serve` (data dir, source URL, ...).
    pub serve_args: Vec<String>,
    pub public_url: String,
    pub allowed_hosts: Vec<String>,
}

/// A free loopback TCP port (bound, then released for the child to take).
pub fn free_port() -> Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(l.local_addr()?.port())
}

pub fn spawn(opts: &PythonOptions, port: u16) -> Result<Child> {
    let (prog, rest) = opts.command.split_first().context("empty --python command")?;
    let mut cmd = Command::new(prog);
    cmd.args(rest)
        .arg("serve")
        .args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .args(&opts.serve_args);
    for h in &opts.allowed_hosts {
        cmd.arg(format!("--allowed-host={h}"));
    }
    cmd.env("TN_PUBLIC_URL", &opts.public_url)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    // The child must not outlive the shell, even when the shell is SIGKILLed.
    #[cfg(target_os = "linux")]
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn()
        .with_context(|| format!("cannot start the Python compute server ({prog})"))
}

pub async fn healthy(client: &reqwest::Client, url: &str) -> bool {
    match client
        .get(format!("{url}/api/health"))
        .timeout(Duration::from_secs(1))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r
            .json::<serde_json::Value>()
            .await
            .map(|v| v.get("ok").and_then(|o| o.as_bool()).unwrap_or(false))
            .unwrap_or(false),
        _ => false,
    }
}

pub async fn wait_healthy(client: &reqwest::Client, url: &str, child: &mut Child, wait: Duration) -> Result<()> {
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if healthy(client, url).await {
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            bail!("the Python compute server exited during startup ({status})");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("the Python compute server did not become healthy at {url} within {wait:?}")
}
