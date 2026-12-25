//! The tier-2 kernels against the real exec loop (`telemetry-nerd-compute kernel`): state across
//! runs, notebook-like answers, timeouts, and a kernel that runs out of memory or is killed
//! (as the OOM killer would) while this process, the daemon, stays up.
//!
//! Needs the compute install: `TN_TEST_COMPUTE` (the command), else the checkout's
//! `.venv/bin/telemetry-nerd-compute`; skipped (with a note) when neither exists.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tn_compute::{ExecStatus, KernelConfig, Kernels};

fn command() -> Option<Vec<String>> {
    if let Ok(c) = std::env::var("TN_TEST_COMPUTE")
        && !c.is_empty()
    {
        return Some(c.split_whitespace().map(String::from).collect());
    }
    let venv =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.venv/bin/telemetry-nerd-compute");
    venv.exists()
        .then(|| vec![venv.to_string_lossy().into_owned()])
}

fn kernels(name: &str, tune: impl FnOnce(&mut KernelConfig)) -> Option<Arc<Kernels>> {
    let Some(argv) = command() else {
        eprintln!("skipped: no compute install (set TN_TEST_COMPUTE)");
        return None;
    };
    let root = std::env::temp_dir().join(format!("tn-kernels-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut c = KernelConfig::new(root, "0.0.0-dev");
    tune(&mut c);
    Some(Kernels::new(c, move || Some(argv.clone())))
}

fn run(k: &Kernels, ws: &str, code: &str) -> tn_compute::ExecResult {
    k.execute(ws, code, &[], None, None, None, &())
        .expect("a run")
        .result
}

/// Exited (a zombie not yet reaped counts as gone).
fn gone(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(s) => s
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
    }
}

#[test]
fn state_persists_and_answers_read_like_a_notebook() {
    let Some(k) = kernels("state", |_| {}) else {
        return;
    };
    k.available("a").expect("the install answers");
    let r = run(&k, "a", "x = 41\nprint('hi')\nx + 1");
    assert_eq!(
        (r.status, r.stdout.as_str(), r.result.as_deref()),
        (ExecStatus::Ok, "hi\n", Some("42"))
    );
    let r = run(&k, "a", "x");
    assert_eq!(r.result.as_deref(), Some("41"));
    let r = run(&k, "a", "x;");
    assert_eq!(r.result, None, "a trailing ';' hides the value");
    let r = run(&k, "a", "1/0");
    assert_eq!(r.status, ExecStatus::Error);
    assert_eq!(
        r.error.as_deref(),
        Some("ZeroDivisionError: division by zero")
    );
    assert!(
        r.traceback.as_deref().unwrap_or("").contains("<cell"),
        "{:?}",
        r.traceback
    );
    // workspaces do not share a kernel
    let r = run(&k, "b", "'x' in globals()");
    assert_eq!(r.result.as_deref(), Some("False"));
    k.close();
}

#[test]
fn a_timeout_interrupts_the_cell_and_keeps_the_kernel() {
    let Some(k) = kernels("timeout", |_| {}) else {
        return;
    };
    let pid = {
        run(&k, "a", "y = 1");
        k.kernel_pid("a").expect("live")
    };
    let r = k
        .execute(
            "a",
            "import time\ntime.sleep(30)",
            &[],
            None,
            Some(Duration::from_millis(500)),
            None,
            &(),
        )
        .expect("a run")
        .result;
    assert_eq!(r.status, ExecStatus::Timeout);
    assert!(!r.restarted);
    assert_eq!(
        k.kernel_pid("a"),
        Some(pid),
        "SIGINT was enough: same kernel"
    );
    assert_eq!(run(&k, "a", "y").result.as_deref(), Some("1"));
    k.close();
}

#[test]
fn a_kernel_out_of_memory_leaves_the_daemon_up() {
    // RLIMIT_AS (applied before exec, as the daemon does): an allocation past the cap is a
    // MemoryError in the cell, and the kernel lives on
    let Some(k) = kernels("oom", |c| c.memory_mb = 2048) else {
        return;
    };
    run(&k, "a", "keep = 7");
    let r = run(&k, "a", "b = bytearray(8 * 1024**3)");
    assert_eq!(r.status, ExecStatus::Error, "{r:?}");
    assert!(
        r.error.as_deref().unwrap_or("").starts_with("MemoryError"),
        "{r:?}"
    );
    assert_eq!(run(&k, "a", "keep").result.as_deref(), Some("7"));

    // the OOM killer's way (SIGKILL; a cgroup memory.max does the same): the run is crashed,
    // the kernel restarted fresh, and this process carries on
    let before = k.kernel_pid("a").expect("live");
    let r = run(
        &k,
        "a",
        "import os, signal\nos.kill(os.getpid(), signal.SIGKILL)",
    );
    assert_eq!(r.status, ExecStatus::Crashed, "{r:?}");
    assert_eq!(r.error.as_deref(), Some("kernel died (killed by SIGKILL)"));
    assert!(r.restarted);
    let after = k.kernel_pid("a").expect("restarted");
    assert_ne!(before, after);
    let r = run(&k, "a", "'keep' in globals()");
    assert_eq!(
        r.result.as_deref(),
        Some("False"),
        "state is gone after a restart"
    );

    // a native crash (segfault) is the same story
    let r = run(&k, "a", "import ctypes\nctypes.string_at(0)");
    assert_eq!(r.status, ExecStatus::Crashed, "{r:?}");
    assert_eq!(run(&k, "a", "2 + 2").result.as_deref(), Some("4"));
    k.close();
}

#[test]
fn a_kernel_that_died_idle_says_restarted_on_the_next_run() {
    let Some(k) = kernels("idle-death", |_| {}) else {
        return;
    };
    run(&k, "a", "z = 3");
    let pid = k.kernel_pid("a").expect("live");
    // SAFETY: plain syscall on the kernel's own process group
    unsafe { libc::killpg(pid, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(200));
    let r = run(&k, "a", "'z' in globals()");
    assert_eq!(
        (r.status, r.restarted, r.result.as_deref()),
        (ExecStatus::Ok, true, Some("False"))
    );
    k.close();
}

#[test]
fn close_kills_every_kernel() {
    let Some(k) = kernels("close", |_| {}) else {
        return;
    };
    run(&k, "a", "1");
    run(&k, "b", "1");
    let pids = [k.kernel_pid("a").unwrap(), k.kernel_pid("b").unwrap()];
    k.close();
    std::thread::sleep(Duration::from_millis(300));
    for p in pids {
        assert!(gone(p), "kernel {p} outlived close()");
    }
    assert!(k.execute("a", "1", &[], None, None, None, &()).is_err());
}
