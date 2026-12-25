//! Tier-2 kernels (spec 2026-12-24 sections 5.2, 7 P6; port of `kernels/manager.py`): one kernel
//! process per workspace, the compute install's exec loop (`telemetry-nerd-compute kernel`, the
//! Python `kernels/loop.py`), spoken to over a socketpair as fd 3 with the compute framing
//! (JSON-RPC 2.0, one message per line):
//!
//! - the kernel sends `hello` (the compute Hello; `methods` are `kernel.ingest`, `kernel.run`);
//! - `kernel.run {code, env, cwd}` answers `{status: ok|error, result, error, traceback}`; while
//!   it runs, `$/output {stream, text}` notifications carry what the cell writes, all of them
//!   before the answer;
//! - `kernel.ingest {run_dir, node}` answers the run's outputs read back as a plan the daemon
//!   stores (`exchange/plan.py`);
//! - `shutdown`.
//!
//! The same guarantees as the Python daemon's kernel manager:
//! - One run at a time per kernel; concurrent runs of one workspace queue in order (FIFO); the
//!   timeout clock starts when a run gets the kernel. Different workspaces run in parallel.
//! - Timeout: SIGINT to the kernel's process group, then `interrupt_grace` for the cell to stop:
//!   if it does, the kernel and its state survive (`timeout`, not restarted); else the kernel is
//!   killed and restarted.
//! - Crash (exit, signal, OOM kill): `crashed`, the kernel is restarted, the daemon unaffected.
//! - Memory (Linux): RLIMIT_AS and a cgroup v2 `memory.max` where one can be delegated, applied
//!   between fork and exec (`spawn`); a single oversized allocation is a catchable MemoryError, an
//!   OOM kill is `crashed`. PR_SET_PDEATHSIG and the kernel's own watchdog (`--parent-pid`) end it
//!   with the daemon.
//! - Idle kernels are stopped after `idle`; starting one stops the least recently used idle ones
//!   beyond `max_live`. stdout and stderr are bounded (head and tail kept, `truncated`).
//!
//! Everything here blocks: callers are on blocking threads.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::pool::{CallError, Cancel, Reason, Spawner};
use crate::protocol::{self as P, Hello, Message};
use crate::spawn;

pub const RUN: &str = "kernel.run";
pub const INGEST: &str = "kernel.ingest";
const POLL: Duration = Duration::from_millis(100);
/// a positive probe of the install is trusted this long (a negative one 10 s, as the pool's)
const PROBE_POSITIVE: Duration = Duration::from_secs(60);
const PROBE_NEGATIVE: Duration = Duration::from_secs(10);
/// reading a finished run's outputs back
const INGEST_DEADLINE: Duration = Duration::from_secs(600);

#[derive(Clone, Debug)]
pub struct KernelConfig {
    /// kernel logs and the kernels' initial working directories (`<data_dir>/kernels`)
    pub root: PathBuf,
    pub idle: Duration,
    pub run_timeout: Duration,
    pub interrupt_grace: Duration,
    pub startup: Duration,
    /// RLIMIT_AS and memory.max per kernel (Linux); 0 disables
    pub memory_mb: u64,
    /// characters kept per stream (stdout, stderr)
    pub output_limit: usize,
    /// a kernel log above this is rotated to `.1` when its kernel starts
    pub log_max_bytes: u64,
    /// live kernels kept, most recently used first; 0: no cap
    pub max_live: usize,
    /// delegate a cgroup v2 memory cap (the real daemon)
    pub cgroup: bool,
    /// the daemon's version (a release pins the kernel's exactly, as the compute worker's)
    pub version: String,
    pub extra_env: Vec<(String, String)>,
}

fn env_num(name: &str) -> Option<f64> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
}

impl KernelConfig {
    /// `KernelConfig.from_settings`: `TN_KERNEL_IDLE_TIMEOUT_S` (30 min), `TN_KERNEL_RUN_TIMEOUT_S`
    /// (120 s), `TN_KERNEL_MEMORY_LIMIT_MB` (4096), `TN_KERNEL_MAX_LIVE` (2).
    pub fn from_env(data_dir: &Path, version: &str, cgroup: bool) -> KernelConfig {
        let mut c = KernelConfig::new(data_dir.join("kernels"), version);
        c.cgroup = cgroup;
        if let Some(v) = env_num("TN_KERNEL_IDLE_TIMEOUT_S") {
            c.idle = Duration::from_secs_f64(v);
        }
        if let Some(v) = env_num("TN_KERNEL_RUN_TIMEOUT_S") {
            c.run_timeout = Duration::from_secs_f64(v);
        }
        if let Some(v) = env_num("TN_KERNEL_MEMORY_LIMIT_MB") {
            c.memory_mb = v as u64;
        }
        if let Some(v) = env_num("TN_KERNEL_MAX_LIVE") {
            c.max_live = v as usize;
        }
        c
    }

    /// The defaults (tests and tools): no cgroup.
    pub fn new(root: PathBuf, version: &str) -> KernelConfig {
        KernelConfig {
            root,
            idle: Duration::from_secs(30 * 60),
            run_timeout: Duration::from_secs(120),
            interrupt_grace: Duration::from_secs(5),
            startup: Duration::from_secs(60),
            memory_mb: 4096,
            output_limit: 32_000,
            log_max_bytes: 1_000_000,
            max_live: 2,
            cgroup: false,
            version: version.to_string(),
            extra_env: vec![],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecStatus {
    Ok,
    Error,
    Timeout,
    Crashed,
}

impl ExecStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ExecStatus::Ok => "ok",
            ExecStatus::Error => "error",
            ExecStatus::Timeout => "timeout",
            ExecStatus::Crashed => "crashed",
        }
    }
}

/// What one run gave (`ExecResult`).
#[derive(Clone, Debug, PartialEq)]
pub struct ExecResult {
    pub status: ExecStatus,
    pub stdout: String,
    pub stderr: String,
    /// repr of the cell's last expression
    pub result: Option<String>,
    pub error: Option<String>,
    pub traceback: Option<String>,
    pub duration_s: f64,
    /// the kernel was restarted: in-memory state is gone
    pub restarted: bool,
    /// stdout or stderr was cut to `output_limit`
    pub truncated: bool,
}

impl ExecResult {
    pub fn new(status: ExecStatus) -> ExecResult {
        ExecResult {
            status,
            stdout: String::new(),
            stderr: String::new(),
            result: None,
            error: None,
            traceback: None,
            duration_s: 0.0,
            restarted: false,
            truncated: false,
        }
    }

    pub fn failed(status: ExecStatus, error: impl Into<String>) -> ExecResult {
        ExecResult {
            error: Some(error.into()),
            ..ExecResult::new(status)
        }
    }

    pub fn ok(&self) -> bool {
        self.status == ExecStatus::Ok
    }
}

/// A run and, when it succeeded and one was asked for, the kernel's ingest plan of its outputs
/// (`Err`: why the plan could not be read).
#[derive(Debug)]
pub struct Exec {
    pub result: ExecResult,
    pub ingest: Option<Result<Value, String>>,
}

/// The run was abandoned by its caller (the cell was interrupted, or the kernel restarted).
#[derive(Debug, PartialEq)]
pub enum ExecError {
    Cancelled,
    /// the manager is closed (the daemon is shutting down)
    Closed,
}

/// `_Output`: bounded capture of one stream, head and tail kept (characters, as Python counts).
#[derive(Default)]
struct Output {
    limit: usize,
    head: String,
    head_len: usize,
    tail: Vec<char>,
    dropped: usize,
}

impl Output {
    fn new(limit: usize) -> Output {
        Output {
            limit,
            ..Default::default()
        }
    }

    fn write(&mut self, text: &str) {
        let mut chars = text.chars();
        let room = (self.limit / 2).saturating_sub(self.head_len);
        if room > 0 {
            let took: String = chars.by_ref().take(room).collect();
            self.head_len += took.chars().count();
            self.head.push_str(&took);
        }
        let rest: Vec<char> = chars.collect();
        if rest.is_empty() {
            return;
        }
        self.tail.extend(rest);
        let keep = self.limit - self.limit / 2;
        if self.tail.len() > keep {
            let cut = self.tail.len() - keep;
            self.dropped += cut;
            self.tail.drain(..cut);
        }
    }

    fn value(&self) -> String {
        let tail: String = self.tail.iter().collect();
        if self.dropped == 0 {
            format!("{}{tail}", self.head)
        } else {
            format!(
                "{}\n... [{} characters truncated] ...\n{tail}",
                self.head, self.dropped
            )
        }
    }
}

struct Capture {
    stdout: Output,
    stderr: Output,
}

impl Capture {
    fn apply(&self, mut r: ExecResult) -> ExecResult {
        r.stdout = self.stdout.value();
        r.stderr = self.stderr.value();
        r.truncated = self.stdout.dropped > 0 || self.stderr.dropped > 0;
        r
    }

    fn take(&mut self, msg: &Message) {
        let Some(p) = &msg.params else { return };
        let text = p.get("text").and_then(Value::as_str).unwrap_or("");
        if p.get("stream").and_then(Value::as_str) == Some("stderr") {
            self.stderr.write(text);
        } else {
            self.stdout.write(text);
        }
    }
}

// --- one kernel process ---------------------------------------------------------------------------

#[derive(Debug)]
struct Dead(String);

struct Kernel {
    child: Child,
    sock: UnixStream,
    buf: Vec<u8>,
    cgroup: Option<PathBuf>,
    seq: u64,
}

impl Kernel {
    fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn send(&mut self, method: &str, params: &Value) -> Result<u64, Dead> {
        self.seq += 1;
        self.sock
            .write_all(&P::request(self.seq, method, params))
            .map_err(|e| Dead(e.to_string()))?;
        Ok(self.seq)
    }

    /// The next message, or None when `timeout` passed first.
    fn read(&mut self, timeout: Duration) -> Result<Option<Message>, Dead> {
        let end = Instant::now() + timeout;
        let mut chunk = vec![0u8; 1 << 16];
        loop {
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                let line = &line[..line.len() - 1];
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                return serde_json::from_slice::<Message>(line)
                    .map(Some)
                    .map_err(|e| Dead(format!("unreadable message from the kernel: {e}")));
            }
            let now = Instant::now();
            if now >= end {
                return Ok(None);
            }
            self.sock
                .set_read_timeout(Some((end - now).max(Duration::from_millis(1))))
                .map_err(|e| Dead(e.to_string()))?;
            match self.sock.read(&mut chunk) {
                Ok(0) => return Err(Dead("the kernel closed its socket".into())),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(Dead(e.to_string())),
            }
        }
    }

    fn signal(&self, sig: i32) {
        // SAFETY: plain syscall; the kernel leads its own session and process group
        unsafe {
            libc::killpg(self.pid(), sig);
        }
    }

    /// SIGKILL to the process group (user subprocesses too), reaped; the cgroup leaf removed.
    fn stop(mut self) {
        if self.alive() {
            self.signal(libc::SIGKILL);
        }
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if !matches!(self.child.try_wait(), Ok(None)) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        if let Some(d) = self.cgroup.take() {
            spawn::cgroups::remove(&d);
        }
    }

    /// Why it died, once its exit status lands (the socket closes as the process dies).
    fn exit_reason(&mut self) -> String {
        for _ in 0..50 {
            if let Ok(Some(st)) = self.child.try_wait() {
                return exit_reason(st);
            }
            thread::sleep(Duration::from_millis(10));
        }
        "exit status unknown".into()
    }
}

fn exit_reason(st: std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    if let Some(sig) = st.signal() {
        return match signal_name(sig) {
            Some(n) => format!("killed by {n}"),
            None => format!("killed by signal {sig}"),
        };
    }
    match st.code() {
        Some(c) => format!("exit code {c}"),
        None => "exit status unknown".into(),
    }
}

/// `signal.Signals(n).name`
pub fn signal_name(sig: i32) -> Option<&'static str> {
    Some(match sig {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        libc::SIGSYS => "SIGSYS",
        _ => return None,
    })
}

/// Python's `f"{x:g}"` for the timeouts a message names (6 significant digits).
pub fn py_g(x: f64) -> String {
    if x == 0.0 {
        return "0".into();
    }
    let exp = x.abs().log10().floor() as i32;
    if !(-5..6).contains(&exp) {
        let s = format!("{:.5e}", x);
        let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
        let m = m.trim_end_matches('0').trim_end_matches('.');
        let e: i32 = e.parse().unwrap_or(0);
        return format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs());
    }
    let decimals = (5 - exp).max(0) as usize;
    let s = format!("{x:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// `safe_name`: a workspace id as a file name part.
pub fn safe_name(ws: &str) -> String {
    ws.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn rotate_log(path: &Path, max: u64) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > max) {
        let mut to = path.as_os_str().to_owned();
        to.push(".1");
        let _ = std::fs::rename(path, PathBuf::from(to));
    }
}

// --- a workspace's slot: FIFO turns, its kernel -------------------------------------------------

#[derive(Default)]
struct Turns {
    next: u64,
    serving: u64,
}

#[derive(Default)]
struct Slot {
    turns: Mutex<Turns>,
    cv: Condvar,
    /// touched only by the holder of the current turn
    kernel: Mutex<Option<Kernel>>,
    last_used: Mutex<Option<Instant>>,
}

struct Turn<'a>(&'a Slot);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut t = self.0.turns.lock().unwrap_or_else(|e| e.into_inner());
        t.serving += 1;
        self.0.cv.notify_all();
    }
}

impl Slot {
    fn turn(&self) -> Turn<'_> {
        let mut t = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        let mine = t.next;
        t.next += 1;
        while t.serving != mine {
            t = self.cv.wait(t).unwrap_or_else(|e| e.into_inner());
        }
        Turn(self)
    }

    /// A turn now, only when no run holds or waits for one.
    fn idle_turn(&self) -> Option<Turn<'_>> {
        let mut t = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        if t.next != t.serving {
            return None;
        }
        t.next += 1;
        Some(Turn(self))
    }

    fn kernel(&self) -> MutexGuard<'_, Option<Kernel>> {
        self.kernel.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn used(&self) -> Option<Instant> {
        *self.last_used.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn touch(&self) {
        *self.last_used.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }
}

type Resolve = Box<dyn Fn() -> Option<Vec<String>> + Send + Sync>;
/// The last probe: when, of which command, what it said.
type Probe = (Instant, Vec<String>, Result<Hello, CallError>);

/// The daemon's kernels, one per workspace.
pub struct Kernels {
    pub config: KernelConfig,
    resolve: Resolve,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    /// live kernel pids by workspace (read without a turn: kill_all, kernel_pid)
    pids: Mutex<HashMap<String, i32>>,
    spawner: Spawner,
    closed: AtomicBool,
    reaper: AtomicBool,
    seq: AtomicU64,
    probe: Mutex<Option<Probe>>,
    me: Weak<Kernels>,
}

impl Kernels {
    /// `resolve`: the compute command without its subcommand (None: not installed), looked up
    /// on every start, so an install made meanwhile is found.
    pub fn new(
        config: KernelConfig,
        resolve: impl Fn() -> Option<Vec<String>> + Send + Sync + 'static,
    ) -> Arc<Kernels> {
        Arc::new_cyclic(|me| Kernels {
            config,
            resolve: Box::new(resolve),
            slots: Mutex::new(HashMap::new()),
            pids: Mutex::new(HashMap::new()),
            spawner: Spawner::default(),
            closed: AtomicBool::new(false),
            reaper: AtomicBool::new(false),
            seq: AtomicU64::new(0),
            probe: Mutex::new(None),
            me: me.clone(),
        })
    }

    fn slot(&self, ws: &str) -> Arc<Slot> {
        let mut s = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        s.entry(ws.to_string()).or_default().clone()
    }

    fn pids(&self) -> MutexGuard<'_, HashMap<String, i32>> {
        self.pids.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn kernel_pid(&self, ws: &str) -> Option<i32> {
        self.pids().get(ws).copied()
    }

    /// Workspaces with a live kernel.
    pub fn workspaces(&self) -> Vec<String> {
        let mut out: Vec<String> = self.pids().keys().cloned().collect();
        out.sort();
        out
    }

    /// Whether a kernel can be started (spec 5.1): the compute install is found and answers
    /// `--version --json` as this daemon's (cached: a minute when it does, 10 s when not). A
    /// workspace with a live kernel needs no probe.
    pub fn available(&self, ws: &str) -> Result<(), CallError> {
        if self.kernel_pid(ws).is_some() {
            return Ok(());
        }
        let Some(argv) = (self.resolve)() else {
            return Err(CallError::Unavailable {
                reason: Reason::NotInstalled,
                detail: Some(format!("{} not found", crate::config::EXECUTABLE)),
                log: None,
            });
        };
        {
            let p = self.probe.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, a, r)) = &*p {
                let ttl = if r.is_ok() {
                    PROBE_POSITIVE
                } else {
                    PROBE_NEGATIVE
                };
                if *a == argv && at.elapsed() < ttl {
                    return r.clone().map(|_| ());
                }
            }
        }
        let r = probe(&argv, &self.config.version);
        *self.probe.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now(), argv, r.clone()));
        r.map(|_| ())
    }

    /// Run `code` in `ws`'s kernel (started on demand) with this run's `env` and `cwd`; when it
    /// succeeds and `ingest` names its run directory and code node, also read its outputs back
    /// (`kernel.ingest`) in the same turn. Always a result, unless the caller cancelled or the
    /// manager is closed.
    #[allow(clippy::too_many_arguments)]
    pub fn execute(
        &self,
        ws: &str,
        code: &str,
        env: &[(String, String)],
        cwd: Option<&Path>,
        timeout: Option<Duration>,
        ingest: Option<(&Path, &str)>,
        cancel: &dyn Cancel,
    ) -> Result<Exec, ExecError> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(ExecError::Closed);
        }
        let timeout = timeout.unwrap_or(self.config.run_timeout);
        let slot = self.slot(ws);
        let _turn = slot.turn();
        let t0 = Instant::now();
        let mut kernel = slot.kernel();
        let mut restarted = false;
        if let Some(k) = kernel.as_mut()
            && !k.alive()
        {
            self.stop_in(ws, &mut kernel); // died while idle (an OOM kill)
            restarted = true;
        }
        if kernel.is_none() {
            match self.start(ws) {
                Ok(k) => *kernel = Some(k),
                Err(e) => {
                    let mut r = ExecResult::failed(
                        ExecStatus::Crashed,
                        format!("kernel failed to start: {e}"),
                    );
                    r.duration_s = t0.elapsed().as_secs_f64();
                    r.restarted = restarted;
                    return Ok(Exec {
                        result: r,
                        ingest: None,
                    });
                }
            }
            self.evict(ws);
        }
        let env: serde_json::Map<String, Value> =
            env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        let params =
            json!({"code": code, "env": env, "cwd": cwd.map(|c| c.to_string_lossy().into_owned())});
        let out = self.run(ws, &mut kernel, &params, timeout, t0 + timeout, cancel);
        let mut res = match out {
            Ok(r) => r,
            Err(e) => {
                slot.touch();
                return Err(e);
            }
        };
        let plan = match ingest {
            Some((dir, node)) if res.ok() => Some(self.ingest(ws, &mut kernel, dir, node)),
            _ => None,
        };
        slot.touch();
        res.duration_s = t0.elapsed().as_secs_f64();
        res.restarted |= restarted;
        Ok(Exec {
            result: res,
            ingest: plan,
        })
    }

    fn run(
        &self,
        ws: &str,
        kernel: &mut Option<Kernel>,
        params: &Value,
        timeout: Duration,
        deadline: Instant,
        cancel: &dyn Cancel,
    ) -> Result<ExecResult, ExecError> {
        let limit = self.config.output_limit;
        let mut cap = Capture {
            stdout: Output::new(limit),
            stderr: Output::new(limit),
        };
        let Some(k) = kernel.as_mut() else {
            return Ok(ExecResult::failed(
                ExecStatus::Crashed,
                "kernel died (no kernel)",
            ));
        };
        let rid = match k.send(RUN, params) {
            Ok(id) => id,
            Err(Dead(e)) => return Ok(self.crashed(ws, kernel, Some(e), &cap)),
        };
        // wait for the answer, then (timed out or cancelled) interrupt and wait the grace
        let mut interrupted: Option<bool> = None; // Some(cancelled)
        let mut end = deadline;
        loop {
            let now = Instant::now();
            if now >= end {
                match interrupted {
                    None => {
                        k.signal(libc::SIGINT);
                        interrupted = Some(false);
                        end = Instant::now() + self.config.interrupt_grace;
                        continue;
                    }
                    Some(cancelled) => {
                        let restarted = self.restart(ws, kernel);
                        if cancelled {
                            return Err(ExecError::Cancelled);
                        }
                        let mut r = ExecResult::failed(
                            ExecStatus::Timeout,
                            format!(
                                "timed out after {}s; did not respond to interrupt, kernel {}",
                                py_g(timeout.as_secs_f64()),
                                if restarted { "restarted" } else { "killed" }
                            ),
                        );
                        r.restarted = restarted;
                        return Ok(cap.apply(r));
                    }
                }
            }
            if interrupted.is_none() && cancel.cancelled() {
                k.signal(libc::SIGINT);
                interrupted = Some(true);
                end = Instant::now() + self.config.interrupt_grace;
                continue;
            }
            match k.read(POLL.min(end - now)) {
                Ok(None) => {}
                Ok(Some(m)) if m.method.as_deref() == Some("$/output") => cap.take(&m),
                Ok(Some(m))
                    if m.method.is_none() && m.id.as_ref().and_then(Value::as_u64) == Some(rid) =>
                {
                    let r = cap.apply(from_reply(&m));
                    return match interrupted {
                        None => Ok(r),
                        Some(true) => Err(ExecError::Cancelled),
                        Some(false) => Ok(ExecResult {
                            status: ExecStatus::Timeout,
                            error: Some(format!(
                                "timed out after {}s; interrupted",
                                py_g(timeout.as_secs_f64())
                            )),
                            ..r
                        }),
                    };
                }
                Ok(Some(_)) => {}
                Err(Dead(_)) => {
                    let r = self.crashed(ws, kernel, None, &cap);
                    return if interrupted == Some(true) {
                        Err(ExecError::Cancelled)
                    } else {
                        Ok(r)
                    };
                }
            }
        }
    }

    fn ingest(
        &self,
        ws: &str,
        kernel: &mut Option<Kernel>,
        dir: &Path,
        node: &str,
    ) -> Result<Value, String> {
        let Some(k) = kernel.as_mut() else {
            return Err("no kernel".into());
        };
        let params = json!({"run_dir": dir.to_string_lossy(), "node": node});
        let rid = k.send(INGEST, &params).map_err(|Dead(e)| e)?;
        let end = Instant::now() + INGEST_DEADLINE;
        loop {
            let now = Instant::now();
            if now >= end {
                self.restart(ws, kernel);
                return Err(format!("no answer within {} s", INGEST_DEADLINE.as_secs()));
            }
            match k.read(end - now) {
                Ok(Some(m))
                    if m.method.is_none() && m.id.as_ref().and_then(Value::as_u64) == Some(rid) =>
                {
                    if let Some(e) = m.error {
                        return Err(e.message);
                    }
                    return Ok(m.result.unwrap_or(Value::Null));
                }
                Ok(_) => {}
                Err(Dead(e)) => {
                    let why = k.exit_reason();
                    self.restart(ws, kernel);
                    return Err(format!(
                        "the kernel died while reading the outputs back ({why}; {e})"
                    ));
                }
            }
        }
    }

    fn crashed(
        &self,
        ws: &str,
        kernel: &mut Option<Kernel>,
        reason: Option<String>,
        cap: &Capture,
    ) -> ExecResult {
        let reason = match (reason, kernel.as_mut()) {
            (Some(r), _) => r,
            (None, Some(k)) => k.exit_reason(),
            (None, None) => "exit status unknown".into(),
        };
        let restarted = self.restart(ws, kernel);
        let mut r = ExecResult::failed(ExecStatus::Crashed, format!("kernel died ({reason})"));
        r.restarted = restarted;
        cap.apply(r)
    }

    fn restart(&self, ws: &str, kernel: &mut Option<Kernel>) -> bool {
        self.stop_in(ws, kernel);
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        match self.start(ws) {
            Ok(k) => {
                *kernel = Some(k);
                true
            }
            Err(e) => {
                tracing::warn!("kernels: restart of {ws} failed: {e}");
                false
            }
        }
    }

    fn stop_in(&self, ws: &str, kernel: &mut Option<Kernel>) {
        if let Some(k) = kernel.take() {
            self.pids().remove(ws);
            k.stop();
        }
    }

    fn start(&self, ws: &str) -> Result<Kernel, String> {
        let argv =
            (self.resolve)().ok_or_else(|| format!("{} not found", crate::config::EXECUTABLE))?;
        let c = &self.config;
        let name = safe_name(ws);
        let home = c.root.join("home").join(&name);
        std::fs::create_dir_all(&home).map_err(|e| format!("{}: {e}", home.display()))?;
        let log = c.root.join(format!("kernel-{name}.log"));
        rotate_log(&log, c.log_max_bytes);
        let parent = std::process::id();
        let mut full = argv.clone();
        // the limits are applied here, between fork and exec: the kernel applies none itself
        full.extend(
            [
                "kernel",
                "--parent-pid",
                &parent.to_string(),
                "--memory-mb",
                "0",
            ]
            .map(String::from),
        );
        let mut env: Vec<(String, String)> = vec![
            ("MPLBACKEND".into(), "Agg".into()),
            ("PYTHONUNBUFFERED".into(), "1".into()),
            ("TN_WORKSPACE".into(), ws.into()),
        ];
        env.extend(c.extra_env.iter().cloned());
        env.push(("TN_COMPUTE_FD".into(), "3".into()));
        // daemon settings (TN_*) are not the kernel's business; the run sets its own
        let env_remove: Vec<String> = std::env::vars_os()
            .filter_map(|(k, _)| k.into_string().ok())
            .filter(|k| k.starts_with("TN_") || k.starts_with("JPY_"))
            .collect();
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let cgroup = (c.cgroup && c.memory_mb > 0).then(|| format!("kernel-{parent}-{seq}"));
        let (mem, log2, home2) = (c.memory_mb, log.clone(), home.clone());
        let spawned = self.spawner.run(move || {
            spawn::spawn(&spawn::SpawnSpec {
                argv: &full,
                log_path: &log2,
                env,
                env_remove,
                cwd: Some(&home2),
                memory_mb: mem,
                cgroup,
            })
        });
        let s = spawned.map_err(|e| format!("cannot start {}: {e}", argv[0]))?;
        let mut k = Kernel {
            child: s.child,
            sock: s.sock,
            buf: vec![],
            cgroup: s.cgroup,
            seq: 0,
        };
        let hello = match k.read(c.startup) {
            Ok(Some(m)) if m.method.as_deref() == Some("hello") => m.params.unwrap_or(Value::Null),
            Ok(_) => {
                k.stop();
                return Err(format!(
                    "no hello within {} s (see {})",
                    py_g(c.startup.as_secs_f64()),
                    log.display()
                ));
            }
            Err(Dead(_)) => {
                let why = k.exit_reason();
                k.stop();
                return Err(format!("the kernel exited ({why}) (see {})", log.display()));
            }
        };
        let why = match serde_json::from_value::<Hello>(hello) {
            Ok(h) => P::mismatch(&h, &c.version).or_else(|| {
                (!h.methods.iter().any(|m| m == RUN))
                    .then(|| format!("compute {} has no tier-2 kernel", h.version))
            }),
            Err(e) => Some(format!("unreadable hello: {e}")),
        };
        if let Some(why) = why {
            k.stop();
            return Err(why);
        }
        self.pids().insert(ws.to_string(), k.pid());
        self.ensure_reaper();
        tracing::info!("kernels: started kernel pid {} for {ws}", k.pid());
        Ok(k)
    }

    /// Stop the least recently used idle kernels beyond `max_live` (never `keep`'s, never one
    /// that runs or has a run waiting).
    fn evict(&self, keep: &str) {
        let cap = self.config.max_live;
        if cap == 0 {
            return;
        }
        let mut others: Vec<(Option<Instant>, String, Arc<Slot>)> = {
            let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let live = self.pids();
            slots
                .iter()
                .filter(|(ws, _)| ws.as_str() != keep && live.contains_key(*ws))
                .map(|(ws, s)| (s.used(), ws.clone(), s.clone()))
                .collect()
        };
        others.sort_by_key(|(used, ws, _)| (*used, ws.clone()));
        let mut evicted = vec![];
        for (_, ws, slot) in others {
            if self.pids().len() <= cap {
                break;
            }
            let Some(_turn) = slot.idle_turn() else {
                continue;
            };
            let mut k = slot.kernel();
            self.stop_in(&ws, &mut k);
            evicted.push(ws);
        }
        if !evicted.is_empty() {
            tracing::info!(
                "kernels: over {cap} live kernels; shut down {}",
                evicted.join(", ")
            );
        }
    }

    /// Stop kernels idle for `idle`; their workspaces.
    pub fn reap_idle(&self) -> Vec<String> {
        let slots: Vec<(String, Arc<Slot>)> = {
            let s = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            s.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        let mut reaped = vec![];
        for (ws, slot) in slots {
            if self.kernel_pid(&ws).is_none()
                || slot.used().is_some_and(|u| u.elapsed() < self.config.idle)
            {
                continue;
            }
            let Some(_turn) = slot.idle_turn() else {
                continue;
            };
            let mut k = slot.kernel();
            if k.is_some() {
                self.stop_in(&ws, &mut k);
                reaped.push(ws);
            }
        }
        reaped.sort();
        if !reaped.is_empty() {
            tracing::info!("kernels: shut down idle kernels for {}", reaped.join(", "));
        }
        reaped
    }

    fn ensure_reaper(&self) {
        if self.reaper.swap(true, Ordering::Relaxed) {
            return;
        }
        let me = self.me.clone();
        let every =
            Duration::from_secs_f64((self.config.idle.as_secs_f64() / 4.0).clamp(0.05, 60.0));
        thread::Builder::new()
            .name("tn-kernel-reaper".into())
            .spawn(move || {
                loop {
                    thread::sleep(every);
                    let Some(k) = me.upgrade() else { return };
                    if k.closed.load(Ordering::Relaxed) {
                        return;
                    }
                    k.reap_idle();
                }
            })
            .ok();
    }

    /// Stop `ws`'s kernel (if any) once its current run ends; the next run starts a fresh one.
    pub fn shutdown(&self, ws: &str) {
        let slot = self.slot(ws);
        let _turn = slot.turn();
        let mut k = slot.kernel();
        self.stop_in(ws, &mut k);
    }

    /// The daemon is stopping: no new runs; every kernel process group is killed now (a running
    /// cell's caller gets `crashed`, not restarted).
    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.kill_all();
    }

    /// SIGKILL every kernel's process group (the exit path).
    pub fn kill_all(&self) {
        for pid in self.pids().values() {
            // SAFETY: plain syscall on the kernel's own process group
            unsafe {
                libc::killpg(*pid, libc::SIGKILL);
            }
        }
    }
}

fn from_reply(m: &Message) -> ExecResult {
    if let Some(e) = &m.error {
        return ExecResult::failed(
            ExecStatus::Error,
            format!("kernel protocol error: {}", e.message),
        );
    }
    let r = m.result.clone().unwrap_or(Value::Null);
    let s = |k: &str| r.get(k).and_then(Value::as_str).map(String::from);
    let status = if r.get("status").and_then(Value::as_str) == Some("ok") {
        ExecStatus::Ok
    } else {
        ExecStatus::Error
    };
    ExecResult {
        result: s("result"),
        error: s("error"),
        traceback: s("traceback"),
        ..ExecResult::new(status)
    }
}

/// `--version --json` of the install: is it this daemon's, with a tier-2 kernel?
fn probe(argv: &[String], version: &str) -> Result<Hello, CallError> {
    let fail = |reason: Reason, d: String| CallError::Unavailable {
        reason,
        detail: Some(d),
        log: None,
    };
    let shown = argv.join(" ");
    let out = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .args(["--version", "--json"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| fail(Reason::NotInstalled, format!("{shown}: {e}")))?;
    if !out.status.success() {
        return Err(fail(
            Reason::NotInstalled,
            format!("{shown} --version --json failed: {}", out.status),
        ));
    }
    let h: Hello = serde_json::from_slice(out.stdout.trim_ascii()).map_err(|e| {
        fail(
            Reason::NotInstalled,
            format!("{shown} --version --json: {e}"),
        )
    })?;
    if let Some(why) = P::mismatch(&h, version) {
        return Err(fail(Reason::VersionMismatch, why));
    }
    if !h.tier2 {
        return Err(fail(
            Reason::VersionMismatch,
            format!("compute {} has no tier-2 kernel", h.version),
        ));
    }
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_keeps_head_and_tail() {
        let mut o = Output::new(10);
        o.write("abcdefghijklmn");
        o.write("opXYZ");
        assert_eq!(o.value(), "abcde\n... [9 characters truncated] ...\nopXYZ");
        let mut o = Output::new(10);
        o.write("héllo");
        o.write("wörld");
        assert_eq!((o.value().as_str(), o.dropped), ("héllowörld", 0));
    }

    #[test]
    fn g_formats_like_python() {
        assert_eq!(py_g(120.0), "120");
        assert_eq!(py_g(0.3), "0.3");
        assert_eq!(py_g(2.5), "2.5");
        assert_eq!(py_g(3600.0), "3600");
        assert_eq!(py_g(1e-7), "1e-07");
        assert_eq!(py_g(1234567.0), "1.23457e+06");
    }

    #[test]
    fn names_are_safe() {
        assert_eq!(safe_name("w1"), "w1");
        assert_eq!(safe_name("a/b c"), "a_b_c");
    }
}
