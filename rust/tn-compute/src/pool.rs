//! The daemon's pool of single-threaded compute workers (spec 2.2-2.5; port of
//! `compute/pool.py`).
//!
//! - Spawned on demand by the first call, or prewarmed (after a session's first query).
//! - One request per worker; requests wait for an idle worker in one FIFO queue.
//! - Kept warm; an idle worker exits after `TN_COMPUTE_IDLE` (default 15 min).
//! - A worker that exits fails its in-flight request with `crashed` and the tail of compute.log;
//!   the next call spawns a new one. Three crashes in 60 s mark compute `crash_loop` for 60 s.
//! - A per-request deadline (default 120 s): on it the worker is killed and respawned. Cancel sends
//!   `$/cancelRequest`; a worker that does not answer within 2 s is killed.
//! - `hello` is checked (protocol; a release pins the version, a -dev build the schema hash).
//! - No command found, or a mismatched one, is remembered for 10 s only (spec 5.2), so an install
//!   is found by the next call after it.
//!
//! Everything here blocks: callers are on blocking threads (the tools' and routes' store work
//! already is), never on the async runtime.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::config::PoolConfig;
use crate::protocol::{self as P, CallResult, Hello, Message};
use crate::spawn;

pub const CANCEL_GRACE: Duration = Duration::from_secs(2);
pub const CRASHES: usize = 3;
pub const CRASH_WINDOW: Duration = Duration::from_secs(60);
pub const CRASH_LOOP: Duration = Duration::from_secs(60);
pub const PROBE_NEGATIVE: Duration = Duration::from_secs(10);

/// Why compute could not answer (spec 5.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Disabled,
    NotInstalled,
    VersionMismatch,
    Crashed,
    CrashLoop,
    Timeout,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Disabled => "disabled",
            Reason::NotInstalled => "not_installed",
            Reason::VersionMismatch => "version_mismatch",
            Reason::Crashed => "crashed",
            Reason::CrashLoop => "crash_loop",
            Reason::Timeout => "timeout",
        }
    }
}

/// What a call can fail with (the worker's error kinds, spec 2.6, and every reason compute could
/// not answer, spec 5.1).
#[derive(Clone, Debug, PartialEq)]
pub enum CallError {
    Unavailable {
        reason: Reason,
        detail: Option<String>,
        log: Option<String>,
    },
    /// a refusal Claude must read (`ValueError`, `NotApplicable` with its condition): verbatim
    Refused {
        message: String,
        type_: String,
        extra: Option<Map<String, Value>>,
    },
    NotFound(String),
    Cancelled(String),
    /// a handler crashed inside compute (its traceback is in compute.log), or a protocol error
    Internal {
        type_: String,
        message: String,
    },
}

impl CallError {
    fn unavailable(reason: Reason, detail: impl Into<String>) -> CallError {
        CallError::Unavailable {
            reason,
            detail: Some(detail.into()),
            log: None,
        }
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Unavailable { reason, detail, .. } => {
                write!(f, "compute unavailable ({})", reason.as_str())?;
                if let Some(d) = detail {
                    write!(f, ": {d}")?;
                }
                Ok(())
            }
            CallError::Refused { message, .. }
            | CallError::NotFound(message)
            | CallError::Cancelled(message) => f.write_str(message),
            CallError::Internal { type_, message } => write!(f, "{type_}: {message}"),
        }
    }
}

impl std::error::Error for CallError {}

/// The tail of compute.log (the crash message carries it).
pub fn log_tail(path: &Path, lines: usize) -> String {
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(16384);
    let mut buf = vec![];
    use std::io::Seek;
    if f.seek(io::SeekFrom::Start(start)).is_err() || f.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

// --- one worker ---------------------------------------------------------------------------------

#[derive(Debug)]
struct Dead(String);

pub struct Worker {
    sock: UnixStream,
    child: Option<Child>,
    buf: Vec<u8>,
    hello: Option<Hello>,
    last_used: Instant,
    cgroup: Option<PathBuf>,
}

impl Worker {
    fn pid(&self) -> Option<i32> {
        match &self.child {
            Some(c) => Some(c.id() as i32),
            None => self.hello.as_ref().and_then(|h| h.pid).map(|p| p as i32),
        }
    }

    fn send(&mut self, data: &[u8]) -> Result<(), Dead> {
        self.sock.write_all(data).map_err(|e| Dead(e.to_string()))
    }

    /// The next message, or None when `timeout` passed first.
    fn read(&mut self, timeout: Option<Duration>) -> Result<Option<Message>, Dead> {
        let end = timeout.map(|t| Instant::now() + t);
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
                    .map_err(|e| Dead(format!("unreadable message from the worker: {e}")));
            }
            let left = match end {
                Some(e) => {
                    let now = Instant::now();
                    if now >= e {
                        return Ok(None);
                    }
                    Some((e - now).max(Duration::from_millis(1)))
                }
                None => None,
            };
            self.sock
                .set_read_timeout(left)
                .map_err(|e| Dead(e.to_string()))?;
            match self.sock.read(&mut chunk) {
                Ok(0) => return Err(Dead("the compute worker closed its socket".into())),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if end.is_some_and(|e| Instant::now() >= e) {
                        return Ok(None);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Dead(e.to_string())),
            }
        }
    }

    fn kill(&mut self) {
        if let Some(c) = &mut self.child
            && c.try_wait().ok().flatten().is_none()
        {
            // SAFETY: plain syscall; the worker is the leader of its own session/group
            let rc = unsafe { libc::killpg(c.id() as i32, libc::SIGKILL) };
            if rc != 0 {
                let _ = c.kill();
            }
        }
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
        if let Some(c) = &mut self.child {
            let end = Instant::now() + Duration::from_secs(5);
            while Instant::now() < end {
                if c.try_wait().ok().flatten().is_some() {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        if let Some(d) = self.cgroup.take() {
            spawn::cgroups::remove(&d);
        }
    }

    fn shutdown(&mut self) {
        if self.send(&P::request(0, "shutdown", &Value::Null)).is_ok()
            && let Some(c) = &mut self.child
        {
            let end = Instant::now() + Duration::from_secs(2);
            while Instant::now() < end {
                if c.try_wait().ok().flatten().is_some() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        self.kill();
    }
}

// --- the spawner thread ---------------------------------------------------------------------------

type SpawnJob = Box<dyn FnOnce() + Send>;

/// One long-lived thread that forks every worker (PR_SET_PDEATHSIG is per forking thread).
#[derive(Default)]
pub struct Spawner {
    tx: Mutex<Option<mpsc::Sender<SpawnJob>>>,
}

impl Spawner {
    /// Run `f` (a fork) on the spawner thread, made on first use; its answer.
    pub fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        let (rtx, rrx) = mpsc::channel();
        let job: SpawnJob = Box::new(move || {
            let _ = rtx.send(f());
        });
        let mut guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let (tx, rx) = mpsc::channel::<SpawnJob>();
            thread::Builder::new()
                .name("tn-compute-spawner".into())
                .spawn(move || {
                    for job in rx {
                        job();
                    }
                })
                .expect("the compute spawner thread starts");
            *guard = Some(tx);
        }
        guard
            .as_ref()
            .expect("set above")
            .send(job)
            .expect("the spawner thread is alive");
        drop(guard);
        rrx.recv().expect("the spawner answers")
    }
}

// --- the pool -------------------------------------------------------------------------------------

#[derive(Default)]
struct Waiter {
    got: Mutex<Option<Option<Worker>>>, // Some(Some(w)): handed a worker; Some(None): spawn
    cv: Condvar,
}

#[derive(Default)]
struct State {
    idle: Vec<Worker>,
    busy: usize,
    /// live + spawning
    count: usize,
    waiters: VecDeque<Arc<Waiter>>,
    crashes: VecDeque<Instant>,
    loop_until: Option<Instant>,
    refusal: Option<(Instant, Reason, String)>,
    seq: u64,
    spawn_seq: u64,
    closed: bool,
    hello: Option<Hello>,
    reaper: bool,
    busy_pids: Vec<i32>,
}

/// `/api/health`'s compute block (spec 5.1).
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub state: String,
    pub version: Option<String>,
    pub python: Option<String>,
    pub workers: usize,
    pub busy: usize,
    pub reason: Option<String>,
    pub detail: Option<String>,
}

impl Status {
    fn new(state: &str) -> Status {
        Status {
            state: state.into(),
            version: None,
            python: None,
            workers: 0,
            busy: 0,
            reason: None,
            detail: None,
        }
    }

    /// As the Python daemon's `compute_status`: the fields that are set, sorted by name.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("busy".into(), json!(self.busy));
        if let Some(d) = &self.detail {
            m.insert("detail".into(), json!(d));
        }
        if let Some(p) = &self.python {
            m.insert("python".into(), json!(p));
        }
        if let Some(r) = &self.reason {
            m.insert("reason".into(), json!(r));
        }
        m.insert("state".into(), json!(self.state));
        if let Some(v) = &self.version {
            m.insert("version".into(), json!(v));
        }
        m.insert("workers".into(), json!(self.workers));
        Value::Object(m)
    }
}

pub struct Pool {
    pub config: PoolConfig,
    state: Mutex<State>,
    spawner: Spawner,
    /// workers spawned and calls made (for tests and measurements)
    pub spawned: std::sync::atomic::AtomicU64,
    pub calls: std::sync::atomic::AtomicU64,
}

/// What a caller polls to cancel its request (an MCP cancel, a closed HTTP request).
pub trait Cancel: Sync {
    fn cancelled(&self) -> bool;
}

impl Cancel for () {
    fn cancelled(&self) -> bool {
        false
    }
}

impl<F: Fn() -> bool + Sync> Cancel for F {
    fn cancelled(&self) -> bool {
        self()
    }
}

impl Pool {
    pub fn new(config: PoolConfig) -> Arc<Pool> {
        Arc::new(Pool {
            config,
            state: Mutex::new(State::default()),
            spawner: Spawner::default(),
            spawned: Default::default(),
            calls: Default::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn log_tail(&self) -> Option<String> {
        Some(log_tail(&self.config.log_path, 12)).filter(|t| !t.is_empty())
    }

    // --- status ---------------------------------------------------------------------------------

    pub fn status(&self) -> Status {
        if !self.config.enabled {
            let mut s = Status::new("disabled");
            s.reason = Some("disabled".into());
            s.detail = Some("TN_COMPUTE=off".into());
            return s;
        }
        let now = Instant::now();
        let st = self.lock();
        let live = st.idle.len() + st.busy;
        if st.loop_until.is_some_and(|u| now < u) {
            let mut s = Status::new("crash_loop");
            s.reason = Some("crash_loop".into());
            s.workers = live;
            s.busy = st.busy;
            return s;
        }
        if let Some((until, reason, detail)) = &st.refusal
            && now < *until
        {
            let mut s = Status::new(reason.as_str());
            s.reason = Some(reason.as_str().into());
            s.detail = Some(detail.clone());
            s.workers = live;
            return s;
        }
        let mut s = Status::new(if live > 0 { "ready" } else { "idle" });
        if live > 0 {
            s.version = st.hello.as_ref().map(|h| h.version.clone());
            s.python = st.hello.as_ref().map(|h| h.python.clone());
        }
        s.workers = live;
        s.busy = st.busy;
        s
    }

    fn refuse(&self, reason: Reason, detail: &str) -> CallError {
        self.lock().refusal = Some((Instant::now() + PROBE_NEGATIVE, reason, detail.to_string()));
        CallError::unavailable(reason, detail)
    }

    /// The worker command, or `not_installed` (remembered for 10 s).
    fn argv(&self) -> Result<Vec<String>, CallError> {
        match self.config.resolve() {
            Some(a) => Ok(a),
            None => Err(self.refuse(
                Reason::NotInstalled,
                &format!("{} not found", crate::config::EXECUTABLE),
            )),
        }
    }

    /// `--version --json` (spec 2.5): installed, missing or mismatched, without a spawn (~50 ms);
    /// a negative answer is remembered for 10 s.
    pub fn probe(&self) -> Result<Hello, CallError> {
        if !self.config.enabled {
            return Err(CallError::unavailable(Reason::Disabled, "TN_COMPUTE=off"));
        }
        if let Some(a) = &self.config.attach {
            return Err(CallError::unavailable(
                Reason::Disabled,
                format!("attach {a}"),
            ));
        }
        let argv = self.argv()?;
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .args(["--version", "--json"])
            .stdin(std::process::Stdio::null())
            .output();
        let shown = argv.join(" ");
        let out = match out {
            Ok(o) => o,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(self.refuse(Reason::NotInstalled, &format!("{} not found", argv[0])));
            }
            Err(e) => {
                return Err(self.refuse(Reason::NotInstalled, &format!("{shown} failed: {e}")));
            }
        };
        if !out.status.success() {
            return Err(self.refuse(
                Reason::NotInstalled,
                &format!("{shown} --version --json failed: {}", out.status),
            ));
        }
        let hello: Hello = match serde_json::from_slice(out.stdout.trim_ascii()) {
            Ok(h) => h,
            Err(e) => {
                return Err(self.refuse(
                    Reason::NotInstalled,
                    &format!("{shown} --version --json: {e}"),
                ));
            }
        };
        if let Some(why) = P::mismatch(&hello, &self.config.version) {
            return Err(self.refuse(Reason::VersionMismatch, &why));
        }
        Ok(hello)
    }

    // --- spawning ---------------------------------------------------------------------------------

    fn crashed(&self) {
        let now = Instant::now();
        let mut st = self.lock();
        st.crashes.push_back(now);
        while st
            .crashes
            .front()
            .is_some_and(|t| now.duration_since(*t) > CRASH_WINDOW)
        {
            st.crashes.pop_front();
        }
        if st.crashes.len() >= CRASHES {
            st.loop_until = Some(now + CRASH_LOOP);
            st.crashes.clear();
        }
    }

    fn spawn(&self) -> Result<Worker, CallError> {
        let c = &self.config;
        let mut w = if let Some(a) = &c.attach {
            let path = a.strip_prefix("unix:").unwrap_or(a);
            let sock = UnixStream::connect(path).map_err(|e| {
                CallError::unavailable(Reason::Crashed, format!("cannot attach to {a}: {e}"))
            })?;
            Worker {
                sock,
                child: None,
                buf: vec![],
                hello: None,
                last_used: Instant::now(),
                cgroup: None,
            }
        } else {
            let argv = self.argv()?;
            let seq = {
                let mut st = self.lock();
                st.spawn_seq += 1;
                st.spawn_seq
            };
            let cfg = c.clone();
            let argv2 = argv.clone();
            let got = self.spawner.run(move || spawn::popen(&cfg, &argv2, seq));
            match got {
                Ok(s) => Worker {
                    sock: s.sock,
                    child: Some(s.child),
                    buf: vec![],
                    hello: None,
                    last_used: Instant::now(),
                    cgroup: s.cgroup,
                },
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        || e.kind() == io::ErrorKind::PermissionDenied =>
                {
                    return Err(
                        self.refuse(Reason::NotInstalled, &format!("{} not found", argv[0]))
                    );
                }
                Err(e) => {
                    return Err(CallError::unavailable(
                        Reason::Crashed,
                        format!("cannot start {}: {e}", argv[0]),
                    ));
                }
            }
        };
        let msg = match w.read(Some(c.startup)) {
            Ok(m) => m,
            Err(Dead(e)) => {
                w.kill();
                self.crashed();
                return Err(CallError::Unavailable {
                    reason: Reason::Crashed,
                    detail: Some(format!("the compute worker exited before its hello ({e})")),
                    log: self.log_tail(),
                });
            }
        };
        let Some(msg) = msg.filter(|m| m.method.as_deref() == Some("hello")) else {
            w.kill();
            return Err(CallError::Unavailable {
                reason: Reason::Crashed,
                detail: Some(format!(
                    "no hello from the compute worker within {} s",
                    c.startup.as_secs_f64()
                )),
                log: self.log_tail(),
            });
        };
        let hello: Hello = match serde_json::from_value(msg.params.unwrap_or(Value::Null)) {
            Ok(h) => h,
            Err(e) => {
                w.kill();
                return Err(self.refuse(Reason::VersionMismatch, &format!("unreadable hello: {e}")));
            }
        };
        if let Some(why) = P::mismatch(&hello, &c.version) {
            w.kill();
            return Err(self.refuse(Reason::VersionMismatch, &why));
        }
        w.hello = Some(hello.clone());
        self.lock().hello = Some(hello);
        self.spawned
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(w)
    }

    // --- acquire / release ------------------------------------------------------------------------

    fn acquire(self: &Arc<Self>, deadline: Instant) -> Result<Worker, CallError> {
        let size = if self.config.attach.is_some() {
            1
        } else {
            self.config.workers
        };
        let waiter = {
            let mut st = self.lock();
            if st.closed {
                return Err(CallError::unavailable(Reason::Disabled, "shut down"));
            }
            if let Some(w) = st.idle.pop() {
                st.busy += 1;
                return Ok(w);
            }
            if st.count < size {
                st.count += 1;
                None
            } else {
                let w = Arc::new(Waiter::default());
                st.waiters.push_back(w.clone());
                Some(w)
            }
        };
        if let Some(waiter) = waiter {
            let mut got = waiter.got.lock().unwrap_or_else(|e| e.into_inner());
            while got.is_none() {
                let now = Instant::now();
                if now >= deadline {
                    drop(got);
                    let mut st = self.lock();
                    if let Some(i) = st.waiters.iter().position(|x| Arc::ptr_eq(x, &waiter)) {
                        st.waiters.remove(i);
                        return Err(CallError::unavailable(
                            Reason::Timeout,
                            format!(
                                "no compute worker became free within {} s",
                                fmt_secs(self.config.deadline)
                            ),
                        ));
                    }
                    drop(st);
                    got = waiter.got.lock().unwrap_or_else(|e| e.into_inner());
                    while got.is_none() {
                        got = waiter.cv.wait(got).unwrap_or_else(|e| e.into_inner());
                    }
                    break;
                }
                got = waiter
                    .cv
                    .wait_timeout(got, deadline - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            if let Some(Some(w)) = got.take() {
                return Ok(w);
            }
            // a worker died: its slot passed to this waiter, which spawns into it
        }
        let w = match self.spawn() {
            Ok(w) => w,
            Err(e) => {
                self.slot_free();
                return Err(e);
            }
        };
        self.lock().busy += 1;
        self.start_reaper();
        Ok(w)
    }

    fn slot_free(&self) {
        let mut st = self.lock();
        if let Some(waiter) = st.waiters.pop_front() {
            drop(st);
            *waiter.got.lock().unwrap_or_else(|e| e.into_inner()) = Some(None);
            waiter.cv.notify_one(); // the slot stays counted: the waiter spawns into it
        } else {
            st.count = st.count.saturating_sub(1);
        }
    }

    fn release(&self, mut w: Worker) {
        w.last_used = Instant::now();
        let mut st = self.lock();
        st.busy = st.busy.saturating_sub(1);
        if st.closed {
            drop(st);
            w.shutdown();
            self.slot_free();
            return;
        }
        if let Some(waiter) = st.waiters.pop_front() {
            st.busy += 1;
            drop(st);
            *waiter.got.lock().unwrap_or_else(|e| e.into_inner()) = Some(Some(w));
            waiter.cv.notify_one();
            return;
        }
        st.idle.push(w);
    }

    fn discard(&self, mut w: Worker) {
        w.kill();
        {
            let mut st = self.lock();
            st.busy = st.busy.saturating_sub(1);
        }
        self.slot_free();
    }

    fn start_reaper(self: &Arc<Self>) {
        {
            let mut st = self.lock();
            if st.reaper {
                return;
            }
            st.reaper = true;
        }
        let me = Arc::downgrade(self);
        let tick = (self.config.idle / 4).clamp(Duration::from_millis(50), Duration::from_secs(5));
        thread::Builder::new()
            .name("tn-compute-idle".into())
            .spawn(move || {
                loop {
                    thread::sleep(tick);
                    let Some(pool) = me.upgrade() else { return };
                    let now = Instant::now();
                    let old: Vec<Worker> = {
                        let mut st = pool.lock();
                        if st.closed {
                            return;
                        }
                        let idle = pool.config.idle;
                        let (old, keep): (Vec<Worker>, Vec<Worker>) = st
                            .idle
                            .drain(..)
                            .partition(|w| now.duration_since(w.last_used) >= idle);
                        st.idle = keep;
                        st.busy += old.len();
                        old
                    };
                    for mut w in old {
                        w.shutdown();
                        pool.lock().busy -= 1;
                        pool.slot_free();
                    }
                }
            })
            .expect("the compute idle thread starts");
    }

    // --- calls ------------------------------------------------------------------------------------

    /// Spawn one worker in the background when none is running (spec 2.2).
    pub fn prewarm(self: &Arc<Self>) {
        if !self.config.enabled {
            return;
        }
        {
            let mut st = self.lock();
            if st.count > 0 || st.closed {
                return;
            }
            if st
                .refusal
                .as_ref()
                .is_some_and(|(u, _, _)| Instant::now() < *u)
            {
                return;
            }
            st.count += 1;
        }
        let me = self.clone();
        thread::Builder::new()
            .name("tn-compute-prewarm".into())
            .spawn(move || match me.spawn() {
                Ok(w) => {
                    me.lock().busy += 1;
                    me.start_reaper();
                    me.release(w);
                }
                Err(e) => {
                    tracing::info!("compute prewarm failed: {e}");
                    me.slot_free();
                }
            })
            .expect("the prewarm thread starts");
    }

    /// One request on an idle worker (spec 2.6). `deadline` None: the configured one.
    pub fn call(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
        deadline: Option<Duration>,
        cancel: &dyn Cancel,
    ) -> Result<CallResult, CallError> {
        let c = &self.config;
        if !c.enabled {
            return Err(CallError::Unavailable {
                reason: Reason::Disabled,
                detail: None,
                log: None,
            });
        }
        let now = Instant::now();
        let (looping, refusal) = {
            let st = self.lock();
            (st.loop_until.filter(|u| now < *u), st.refusal.clone())
        };
        if let Some(until) = looping {
            return Err(CallError::Unavailable {
                reason: Reason::CrashLoop,
                detail: Some(format!(
                    "{CRASHES} compute crashes within {} s; compute is off for {:.0} s more",
                    fmt_secs(CRASH_WINDOW),
                    (until - now).as_secs_f64()
                )),
                log: self.log_tail(),
            });
        }
        if let Some((until, reason, detail)) = refusal
            && now < until
        {
            return Err(CallError::unavailable(reason, detail));
        }
        let budget = deadline.unwrap_or(c.deadline);
        let deadline = now + budget;
        let mut w = self.acquire(deadline)?;
        let rid = {
            let mut st = self.lock();
            st.seq += 1;
            if let Some(p) = w.pid() {
                st.busy_pids.push(p);
            }
            st.seq
        };
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let got = self.exchange(&mut w, rid, method, params, deadline, budget, cancel);
        if let Some(p) = w.pid() {
            let mut st = self.lock();
            if let Some(i) = st.busy_pids.iter().position(|x| *x == p) {
                st.busy_pids.remove(i);
            }
        }
        let msg = match got {
            Ok(m) => m,
            Err(e) => {
                self.discard(w);
                return Err(e);
            }
        };
        self.release(w);
        if let Some(err) = msg.error {
            return Err(map_error(err));
        }
        serde_json::from_value(msg.result.unwrap_or(Value::Null)).map_err(|e| CallError::Internal {
            type_: "ComputeInternalError".into(),
            message: format!("unreadable result of {method}: {e}"),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn exchange(
        &self,
        w: &mut Worker,
        rid: u64,
        method: &str,
        params: &Value,
        deadline: Instant,
        budget: Duration,
        cancel: &dyn Cancel,
    ) -> Result<Message, CallError> {
        let dead = |pool: &Pool, e: Dead| {
            pool.crashed();
            let looping = pool.lock().loop_until.is_some_and(|u| Instant::now() < u);
            CallError::Unavailable {
                reason: if looping {
                    Reason::CrashLoop
                } else {
                    Reason::Crashed
                },
                detail: Some(format!("the compute worker died during {method} ({})", e.0)),
                log: pool.log_tail(),
            }
        };
        if let Err(e) = w.send(&P::request(rid, method, params)) {
            return Err(dead(self, e));
        }
        let mut cancelled_at: Option<Instant> = None;
        loop {
            let now = Instant::now();
            let mut left = deadline.saturating_duration_since(now);
            if let Some(at) = cancelled_at {
                left = left.min((at + CANCEL_GRACE).saturating_duration_since(now));
            }
            let slice = if cancelled_at.is_none() {
                left.min(Duration::from_millis(50))
            } else {
                left
            };
            match w.read(Some(slice)) {
                Err(e) => return Err(dead(self, e)),
                Ok(None) => {
                    let now = Instant::now();
                    if cancelled_at.is_some_and(|at| now >= at + CANCEL_GRACE) {
                        return Err(CallError::Cancelled(format!(
                            "{method} cancelled (the worker was killed after 2 s)"
                        )));
                    }
                    if now >= deadline {
                        return Err(CallError::unavailable(
                            Reason::Timeout,
                            format!("{method} ran past its {} s deadline", fmt_secs(budget)),
                        ));
                    }
                    if cancelled_at.is_none() && cancel.cancelled() {
                        if let Err(e) =
                            w.send(&P::notification("$/cancelRequest", &json!({"id": rid})))
                        {
                            return Err(dead(self, e));
                        }
                        cancelled_at = Some(now);
                    }
                }
                Ok(Some(msg)) => {
                    if msg.id.is_none() {
                        if msg.method.as_deref() == Some("$/log") {
                            let p = msg.params.unwrap_or(Value::Null);
                            let text = p.get("message").and_then(Value::as_str).unwrap_or_default();
                            tracing::info!("compute: {text}");
                        }
                        continue;
                    }
                    if msg.id.as_ref().and_then(Value::as_u64) == Some(rid) {
                        return Ok(msg);
                    }
                }
            }
        }
    }

    pub fn close(&self) {
        let workers: Vec<Worker> = {
            let mut st = self.lock();
            st.closed = true;
            std::mem::take(&mut st.idle)
        };
        for mut w in workers {
            w.shutdown();
        }
    }

    /// Test hook: SIGKILL every live worker (the next call respawns).
    pub fn kill_all(&self) {
        for p in self.pids() {
            // SAFETY: plain syscall on a worker's process group
            unsafe {
                libc::killpg(p, libc::SIGKILL);
            }
        }
    }

    /// The pids of the live workers (idle and busy).
    pub fn pids(&self) -> Vec<i32> {
        let st = self.lock();
        let mut out: Vec<i32> = st.idle.iter().filter_map(Worker::pid).collect();
        out.extend(st.busy_pids.iter().copied());
        out
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let st = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        st.closed = true;
        for mut w in st.idle.drain(..) {
            w.shutdown();
        }
    }
}

/// `120` for 120 s, `0.5` for half a second (Python's `{:g}`).
pub fn fmt_secs(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s.fract() == 0.0 {
        format!("{}", s as u64)
    } else {
        format!("{s}")
    }
}

/// What the worker's error means (spec 2.6; `pool._raise_error`).
fn map_error(err: P::Error) -> CallError {
    let kind = err.data.as_ref().map(|d| d.kind.as_str());
    if err.code == P::CANCELLED || kind == Some("cancelled") {
        return CallError::Cancelled(err.message);
    }
    if kind == Some("not_found") {
        return CallError::NotFound(err.message);
    }
    if kind == Some("refused") {
        let d = err.data.expect("kind is set");
        return CallError::Refused {
            message: err.message,
            type_: d.type_,
            extra: d.extra,
        };
    }
    let typ = err
        .data
        .map(|d| d.type_)
        .unwrap_or_else(|| "ComputeInternalError".into());
    let prefix = format!("{typ}: ");
    let message = err
        .message
        .strip_prefix(&prefix)
        .map(String::from)
        .unwrap_or(err.message);
    CallError::Internal {
        type_: typ,
        message,
    }
}
