//! Starting one worker (spec 2.1, 2.2): a socketpair whose child end becomes the worker's fd 3,
//! stdout and stderr appended to compute.log, and the limits applied between fork and exec —
//! a new session (the worker is killed as a process group), `PR_SET_PDEATHSIG` (Linux; socket
//! EOF elsewhere), `RLIMIT_AS` and a cgroup v2 leaf with `memory.max` where one can be delegated
//! (the kernel launcher's mechanism, `kernels/launch.py` + `kernels/cgroups.py`), and the
//! thread caps in the environment (`69ix.15`).
//!
//! PR_SET_PDEATHSIG fires when the *thread* that forked the child exits, so the pool forks from
//! one long-lived thread of its own (`pool::Spawner`), never from a pooled one.

use std::ffi::CString;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;

use crate::config::PoolConfig;

pub const THREAD_VARS: &[&str] = &[
    "OMP_NUM_THREADS",
    "OPENBLAS_NUM_THREADS",
    "MKL_NUM_THREADS",
    "POLARS_MAX_THREADS",
    "RAYON_NUM_THREADS",
    "NUMEXPR_NUM_THREADS",
];

/// A started worker process: the daemon's end of the socketpair, the child, its cgroup leaf.
pub struct Spawned {
    pub sock: UnixStream,
    pub child: Child,
    pub cgroup: Option<PathBuf>,
}

/// One process to start: argv (the subcommand included), where its output goes, its environment
/// and limits.
pub struct SpawnSpec<'a> {
    pub argv: &'a [String],
    pub log_path: &'a Path,
    /// set in the child's environment (after `env_remove`)
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub cwd: Option<&'a Path>,
    /// RLIMIT_AS and the cgroup's memory.max, MiB; 0: none
    pub memory_mb: u64,
    /// the cgroup leaf's id under the delegated `kernels` directory (None: no cgroup)
    pub cgroup: Option<String>,
}

/// Fork and exec `argv serve ...` with the limits; the hello is read by the caller.
pub fn popen(cfg: &PoolConfig, argv: &[String], seq: u64) -> io::Result<Spawned> {
    let parent = std::process::id();
    let mut full: Vec<String> = argv.to_vec();
    full.extend([
        "serve".into(),
        "--parent-pid".into(),
        parent.to_string(),
        "--memory-mb".into(),
        cfg.memory_mb.to_string(),
    ]);
    let n = cfg.threads.to_string();
    let mut env: Vec<(String, String)> = vec![
        ("TN_COMPUTE_FD".into(), "3".into()),
        ("PYTHONUNBUFFERED".into(), "1".into()),
    ];
    env.extend(THREAD_VARS.iter().map(|v| (v.to_string(), n.clone())));
    env.extend(cfg.extra_env.iter().cloned());
    spawn(&SpawnSpec {
        argv: &full,
        log_path: &cfg.log_path,
        env,
        env_remove: vec!["TN_COMPUTE_ATTACH".into()],
        cwd: None,
        memory_mb: cfg.memory_mb,
        cgroup: (cfg.cgroup && cfg.memory_mb > 0).then(|| format!("compute-{parent}-{seq}")),
    })
}

/// Fork and exec `spec.argv` with the daemon's end of a socketpair as the child's fd 3, stdout
/// and stderr appended to `spec.log_path`, in a new session (killed as a process group), with
/// PR_SET_PDEATHSIG (Linux), RLIMIT_AS and a cgroup leaf applied between fork and exec.
pub fn spawn(spec: &SpawnSpec<'_>) -> io::Result<Spawned> {
    let (ours, theirs) = UnixStream::pair()?;
    if let Some(dir) = spec.log_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(spec.log_path)?;
    let parent = std::process::id();
    let mut cmd = Command::new(&spec.argv[0]);
    cmd.args(&spec.argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log));
    for k in &spec.env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    if let Some(d) = spec.cwd {
        cmd.current_dir(d);
    }
    let cgroup = match &spec.cgroup {
        Some(id) if spec.memory_mb > 0 => {
            cgroups::kernels_base().and_then(|base| cgroups::create(&base, id, spec.memory_mb))
        }
        _ => None,
    };
    let procs = cgroup
        .as_ref()
        .and_then(|d| CString::new(d.join("cgroup.procs").to_string_lossy().into_owned()).ok());
    let fd = theirs.as_raw_fd();
    let mem = spec.memory_mb.saturating_mul(1024 * 1024);
    // SAFETY: the closure runs in the forked child before exec and calls only async-signal-safe
    // functions (setsid, prctl, getppid, setrlimit, open/write/close, fcntl/dup2) on values
    // prepared before the fork; it allocates nothing.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            {
                libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGKILL as libc::c_ulong,
                    0,
                    0,
                    0,
                );
                if libc::getppid() as u32 != parent {
                    libc::_exit(1); // the daemon died before we got here
                }
            }
            if mem > 0 {
                #[cfg(target_os = "linux")]
                {
                    let lim = libc::rlimit {
                        rlim_cur: mem as libc::rlim_t,
                        rlim_max: mem as libc::rlim_t,
                    };
                    libc::setrlimit(libc::RLIMIT_AS, &lim);
                }
            }
            if let Some(p) = &procs {
                let f = libc::open(p.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                if f >= 0 {
                    libc::write(f, b"0".as_ptr().cast(), 1);
                    libc::close(f);
                }
            }
            if fd == 3 {
                let flags = libc::fcntl(3, libc::F_GETFD);
                if flags < 0 || libc::fcntl(3, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(io::Error::last_os_error());
                }
            } else if libc::dup2(fd, 3) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            if let Some(d) = &cgroup {
                cgroups::remove(d);
            }
            return Err(e);
        }
    };
    drop(theirs);
    Ok(Spawned {
        sock: ours,
        child,
        cgroup,
    })
}

/// cgroup v2 memory caps (port of `kernels/cgroups.py`): the daemon moves itself into a `daemon`
/// leaf once, so its original cgroup can delegate the memory controller to a `kernels` sibling;
/// each worker gets a leaf under `kernels` with `memory.max`. Any failure means RLIMIT_AS alone.
pub mod cgroups {
    use super::*;

    const ROOT: &str = "/sys/fs/cgroup";

    fn own_relative_path() -> Option<String> {
        let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        text.lines().find_map(|l| {
            let (hid, rest) = l.split_once(':')?;
            (hid == "0").then(|| rest.split_once(':').map(|(_, p)| p.to_string()))?
        })
    }

    fn own_base_dir() -> Option<PathBuf> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let controllers =
            std::fs::read_to_string(Path::new(ROOT).join("cgroup.controllers")).ok()?;
        if !controllers.split_whitespace().any(|c| c == "memory") {
            return None;
        }
        let rel = own_relative_path()?;
        if rel.is_empty() {
            return None;
        }
        Some(if rel == "/" {
            PathBuf::from(ROOT)
        } else {
            Path::new(ROOT).join(rel.trim_start_matches('/'))
        })
    }

    fn has_memory(subtree_control: &Path) -> bool {
        std::fs::read_to_string(subtree_control)
            .is_ok_and(|t| t.split_whitespace().any(|c| c == "memory"))
    }

    fn enable_memory(subtree_control: &Path) -> bool {
        if has_memory(subtree_control) {
            return true;
        }
        if std::fs::write(subtree_control, "+memory").is_err() {
            return false;
        }
        has_memory(subtree_control)
    }

    fn ensure_once() -> Option<PathBuf> {
        let base = own_base_dir()?;
        let kernels = base.join("kernels");
        if base.file_name().is_some_and(|n| n == "daemon") {
            let k = base.parent()?.join("kernels");
            return has_memory(&k.join("cgroup.subtree_control")).then_some(k);
        }
        let daemon = base.join("daemon");
        let ok = (|| -> io::Result<()> {
            std::fs::create_dir_all(&daemon)?;
            std::fs::write(daemon.join("cgroup.procs"), std::process::id().to_string())?;
            if !enable_memory(&base.join("cgroup.subtree_control")) {
                return Err(io::Error::other("memory controller not delegated to us"));
            }
            std::fs::create_dir_all(&kernels)?;
            if !kernels.join("memory.max").exists()
                || !enable_memory(&kernels.join("cgroup.subtree_control"))
            {
                return Err(io::Error::other(
                    "memory controller not delegated to the kernels subtree",
                ));
            }
            Ok(())
        })();
        match ok {
            Ok(()) => Some(kernels),
            Err(e) => {
                tracing::debug!("cgroup v2 memory caps unavailable: {e}");
                let _ = std::fs::remove_dir(&kernels);
                None
            }
        }
    }

    /// The delegated `kernels` directory (made once per daemon), or None.
    pub fn kernels_base() -> Option<PathBuf> {
        static BASE: OnceLock<Option<PathBuf>> = OnceLock::new();
        BASE.get_or_init(ensure_once).clone()
    }

    /// `kernels/tn-kernel-<id>` with `memory.max` set, or None (cleaned up).
    pub fn create(base: &Path, id: &str, memory_mb: u64) -> Option<PathBuf> {
        let child = base.join(format!("tn-kernel-{id}"));
        let ok = (|| -> io::Result<()> {
            std::fs::create_dir_all(&child)?;
            let max = child.join("memory.max");
            if !max.exists() {
                return Err(io::Error::other(
                    "cgroup v2 memory controller not delegated",
                ));
            }
            std::fs::write(max, (memory_mb * 1024 * 1024).to_string())
        })();
        match ok {
            Ok(()) => Some(child),
            Err(_) => {
                let _ = std::fs::remove_dir(&child);
                None
            }
        }
    }

    /// Best effort, once every process in it has exited (the kill races slightly with this).
    pub fn remove(dir: &Path) {
        for _ in 0..10 {
            match std::fs::remove_dir(dir) {
                Ok(()) => return,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
        let _ = std::fs::remove_dir(dir);
    }
}
