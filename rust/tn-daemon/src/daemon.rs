//! Daemon lifecycle, ported from `telemetry_nerd/daemon.py`: the `daemon.json` state file, the
//! health probe and `ensure_daemon` (check-then-spawn under an flock on `daemon.lock`).
//!
//! Same files, formats, command, environment and timeouts as the Python, so a Rust and a Python
//! caller racing on one data dir still yield one daemon: both take `flock(2)` on the same
//! `daemon.lock`, and only the daemon itself writes `daemon.json`.

use std::fs::OpenOptions;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::settings::{Settings, py_repr_str};

/// `ensure_daemon(settings, wait_s=15.0)`.
pub const ENSURE_WAIT: Duration = Duration::from_secs(15);
const LOCK_POLL: Duration = Duration::from_millis(50);
const HEALTH_POLL: Duration = Duration::from_millis(200);
/// `healthy(url, timeout=1.0)`.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(1);

/// Why `ensure_daemon` gave up. `Runtime` is Python's `RuntimeError` (reported: the hook prints
/// it, the bridge logs it and exits 1); `Os` is an uncaught `OSError` (the command crashes).
#[derive(Debug, PartialEq)]
pub enum EnsureError {
    Runtime(String),
    Os(String),
}

/// A client like the `httpx.get` calls in daemon.py and cli.py: no redirects followed.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .tcp_nodelay(true)
        .build()
        .expect("reqwest client")
}

pub fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("daemon.json")
}

pub fn lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join("daemon.lock")
}

/// `read_state(data_dir)["url"]`: a JSON object with a `url`, else `None`.
pub fn read_state_url(data_dir: &Path) -> Option<String> {
    let raw = std::fs::read(state_path(data_dir)).ok()?;
    let v: Value = serde_json::from_slice(&raw).ok()?;
    v.as_object()?.get("url")?.as_str().map(String::from)
}

/// Python truthiness of a JSON value.
pub fn py_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `healthy(url)`: `GET {url}/api/health` is 200 with a truthy `ok`.
pub async fn healthy(client: &reqwest::Client, url: &str) -> bool {
    let Ok(r) = client
        .get(format!("{url}/api/health"))
        .timeout(HEALTH_TIMEOUT)
        .send()
        .await
    else {
        return false;
    };
    if r.status() != reqwest::StatusCode::OK {
        return false;
    }
    match r.json::<Value>().await {
        Ok(Value::Object(o)) => o.get("ok").is_some_and(py_truthy),
        _ => false,
    }
}

/// `str(OSError)` as Python prints it: `[Errno 2] No such file or directory: 'path'`.
pub fn py_oserror(e: &io::Error, filename: &str) -> String {
    let full = e.to_string();
    let strerror = full.split(" (os error").next().unwrap_or(&full);
    match e.raw_os_error() {
        Some(n) => format!("[Errno {n}] {strerror}: {}", py_repr_str(filename)),
        None => full,
    }
}

/// The command prefix that runs the Python CLI. Python spawns `sys.executable -m
/// telemetry_nerd.cli`, i.e. its own install; the binary has none, so: `TN_SHELL_PYTHON` (split
/// on whitespace, e.g. `/venv/bin/python -m telemetry_nerd.cli`), else the plugin launcher
/// `TN_SHELL_LAUNCHER` (`sh <path>`; tn-launch sets it, and resolves the install as it would for
/// the Python bridge), else `telemetry-nerd` on PATH.
pub fn python_command() -> Vec<String> {
    if crate::settings::rust_daemon()
        && let Ok(exe) = std::env::current_exe()
    {
        // TN_DAEMON=rust: this binary's own `serve` (the `telemetry-nerd` bin sits beside us)
        let tn = exe.with_file_name("telemetry-nerd");
        let exe = if tn.exists() { tn } else { exe };
        return vec![exe.display().to_string()];
    }
    if let Ok(p) = std::env::var("TN_SHELL_PYTHON") {
        let parts: Vec<String> = p.split_whitespace().map(String::from).collect();
        if !parts.is_empty() {
            return parts;
        }
    }
    if let Ok(l) = std::env::var("TN_SHELL_LAUNCHER")
        && !l.is_empty()
    {
        return vec!["sh".into(), l];
    }
    vec!["telemetry-nerd".into()]
}

/// `_check_then_spawn`'s argv after the CLI prefix. No `--ui-dir`: Python passes its own
/// `default_ui_dir()`, which the spawned CLI computes identically when the flag is absent.
pub fn serve_args(s: &Settings) -> Vec<String> {
    let mut args: Vec<String> = [
        "serve",
        "--data-dir",
        &s.data_dir,
        "--source-url",
        &s.source_url,
        "--source-flavor",
        &s.source_flavor,
        "--host",
        &s.host,
        "--port",
        &s.port,
    ]
    .iter()
    .map(|a| a.to_string())
    .collect();
    args.extend(s.extra_allowed_hosts().map(|h| format!("--allowed-host={h}")));
    args
}

struct Lock(std::fs::File);

impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// `_acquire_lock_nb`: poll for the exclusive lock until `wait` runs out.
async fn acquire_lock(file: std::fs::File, wait: Duration) -> Result<Lock, std::fs::File> {
    let deadline = Instant::now() + wait;
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Lock(file));
        }
        if Instant::now() >= deadline {
            return Err(file);
        }
        tokio::time::sleep(LOCK_POLL).await;
    }
}

/// `ensure_daemon(settings)`: the URL of a healthy daemon for this data dir, spawning one if
/// needed. See daemon.py for the locking argument (beads au99, vrtd).
pub async fn ensure_daemon(client: &reqwest::Client, s: &Settings, wait: Duration) -> Result<String, EnsureError> {
    let data_dir = s.data_path();
    std::fs::create_dir_all(&data_dir).map_err(|e| EnsureError::Os(py_oserror(&e, &s.data_dir)))?;
    let lock = lock_path(&data_dir);
    // open(..., "a+"): created if missing, never truncated. std opens with O_CLOEXEC, so the
    // spawned daemon does not inherit (and hold) the lock.
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(&lock)
        .map_err(|e| EnsureError::Os(py_oserror(&e, &lock.to_string_lossy())))?;
    let _held = match acquire_lock(file, wait).await {
        Ok(l) => l,
        Err(_file) => {
            if let Some(url) = read_state_url(&data_dir)
                && healthy(client, &url).await
            {
                return Ok(url);
            }
            let url = s.daemon_url();
            if healthy(client, &url).await {
                return Ok(url);
            }
            return Err(EnsureError::Runtime(format!(
                "timed out waiting for daemon.lock in {} (the lock holder may be hung)",
                s.data_dir
            )));
        }
    };
    check_then_spawn(client, s, wait).await
}

async fn check_then_spawn(client: &reqwest::Client, s: &Settings, wait: Duration) -> Result<String, EnsureError> {
    let data_dir = s.data_path();
    if let Some(url) = read_state_url(&data_dir)
        && healthy(client, &url).await
    {
        return Ok(url);
    }
    let url = s.daemon_url();
    if healthy(client, &url).await {
        return Ok(url);
    }
    let mut child = spawn(s).map_err(EnsureError::Runtime)?;
    let deadline = Instant::now() + wait;
    let result = loop {
        if Instant::now() >= deadline {
            break Err(());
        }
        if healthy(client, &url).await {
            break Ok(url.clone());
        }
        // Not in the Python: a spawn that already failed (no Python CLI, bad flag) is reported
        // now instead of after the full wait. A clean exit 0 (lost the DuckDB lock to a daemon
        // started outside ensure_daemon) keeps waiting, as Python does, for that daemon.
        if let Ok(Some(status)) = child.try_wait()
            && !status.success()
        {
            break Err(());
        }
        tokio::time::sleep(HEALTH_POLL).await;
    };
    // reap the daemon if it ever exits while we live (a long-running bridge)
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    result.map_err(|()| {
        EnsureError::Runtime(format!(
            "daemon did not become healthy at {url}; see {}/daemon.log",
            s.data_dir
        ))
    })
}

/// `subprocess.Popen(cmd, stdin=DEVNULL, stdout=log, stderr=log, start_new_session=True)`.
fn spawn(s: &Settings) -> Result<std::process::Child, String> {
    let log_path = s.data_path().join("daemon.log");
    let log_name = format!("{}/daemon.log", s.data_dir);
    let fail =
        |e: io::Error, name: &str| format!("cannot write daemon log in {}: {}", s.data_dir, py_oserror(&e, name));
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .open(&log_path)
        .map_err(|e| fail(e, &log_name))?;
    let err_log = log.try_clone().map_err(|e| fail(e, &log_name))?;
    let prefix = python_command();
    let mut cmd = Command::new(&prefix[0]);
    cmd.args(&prefix[1..])
        .args(serve_args(s))
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err_log);
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().map_err(|e| fail(e, &prefix[0]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(dir: &str) -> Settings {
        Settings {
            data_dir: dir.into(),
            source_url: "http://src".into(),
            source_flavor: "prometheus".into(),
            host: "127.0.0.1".into(),
            port: "7071".into(),
            allowed_hosts: vec!["127.0.0.1".into(), "localhost".into(), "[::1]".into(), "box".into()],
            public_url: None,
        }
    }

    #[test]
    fn serve_args_match_check_then_spawn() {
        assert_eq!(
            serve_args(&settings("/d")),
            [
                "serve",
                "--data-dir",
                "/d",
                "--source-url",
                "http://src",
                "--source-flavor",
                "prometheus",
                "--host",
                "127.0.0.1",
                "--port",
                "7071",
                "--allowed-host=box"
            ]
        );
    }

    #[test]
    fn state_needs_an_object_with_url() {
        let dir = std::env::temp_dir().join(format!("tn-shell-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_state_url(&dir), None);
        std::fs::write(state_path(&dir), r#"{"url": "http://x:1", "pid": 3}"#).unwrap();
        assert_eq!(read_state_url(&dir).as_deref(), Some("http://x:1"));
        std::fs::write(state_path(&dir), "[1]").unwrap();
        assert_eq!(read_state_url(&dir), None);
        std::fs::write(state_path(&dir), "{not json").unwrap();
        assert_eq!(read_state_url(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn oserror_prints_like_python() {
        let e = io::Error::from_raw_os_error(2);
        assert_eq!(py_oserror(&e, "/x/y"), "[Errno 2] No such file or directory: '/x/y'");
    }

    #[test]
    fn truthiness() {
        use serde_json::json;
        for v in [
            json!(null),
            json!(false),
            json!(0),
            json!(0.0),
            json!(""),
            json!([]),
            json!({}),
        ] {
            assert!(!py_truthy(&v), "{v}");
        }
        for v in [
            json!(true),
            json!(1),
            json!(-0.5),
            json!("x"),
            json!([0]),
            json!({"a": 0}),
        ] {
            assert!(py_truthy(&v), "{v}");
        }
    }

    #[tokio::test]
    async fn spawn_failure_is_reported_before_the_wait_runs_out() {
        let dir = std::env::temp_dir().join(format!("tn-shell-spawn-{}", std::process::id()));
        let mut s = settings(dir.to_str().unwrap());
        s.port = crate::python::free_port().unwrap().to_string();
        // SAFETY: the only test touching TN_SHELL_PYTHON
        unsafe { std::env::set_var("TN_SHELL_PYTHON", "false") };
        let t0 = Instant::now();
        let r = ensure_daemon(&client(), &s, Duration::from_secs(15)).await;
        unsafe { std::env::remove_var("TN_SHELL_PYTHON") };
        assert_eq!(
            r,
            Err(EnsureError::Runtime(format!(
                "daemon did not become healthy at http://127.0.0.1:{}; see {}/daemon.log",
                s.port, s.data_dir
            )))
        );
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert!(lock_path(&dir).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
