//! The pool's lifecycle against the stand-in worker (`src/bin/testworker.rs`): handshake, reuse,
//! refusals, crash and respawn, deadline, cancel, crash loop, queueing, idle exit, prewarm,
//! version mismatch, not installed, limits.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tn_compute::config::Command;
use tn_compute::{CallError, Pool, PoolConfig, Reason};

const WORKER: &str = env!("CARGO_BIN_EXE_tn-compute-testworker");

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tn-pool-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("scratch");
    d
}

fn config(name: &str) -> PoolConfig {
    PoolConfig::fixed(
        vec![WORKER.into()],
        scratch(name).join("compute.log"),
        "0.0.0-dev",
    )
}

fn pool(name: &str) -> Arc<Pool> {
    Pool::new(config(name))
}

fn call(p: &Arc<Pool>, method: &str, args: Value) -> Result<Value, CallError> {
    p.call(method, &json!({"args": args}), None, &())
        .map(|r| r.value)
}

fn pid(p: &Arc<Pool>) -> i64 {
    call(p, "test.pid", json!({})).expect("pid")["pid"]
        .as_i64()
        .expect("a pid")
}

fn reason(e: &CallError) -> Option<Reason> {
    match e {
        CallError::Unavailable { reason, .. } => Some(*reason),
        _ => None,
    }
}

fn alive(pid: i64) -> bool {
    // SAFETY: signal 0 checks existence only
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[test]
fn hello_then_calls_reuse_one_warm_worker() {
    let p = pool("reuse");
    let a = pid(&p);
    let b = pid(&p);
    assert_eq!(a, b, "the second call reuses the warm worker");
    assert_eq!(p.spawned.load(Ordering::Relaxed), 1);
    let st = p.status();
    assert_eq!(st.state, "ready");
    assert_eq!(st.version.as_deref(), Some("0.0.0-dev"));
    assert_eq!(st.python.as_deref(), Some("0.0.0-test"));
    assert_eq!(
        st.to_json(),
        json!({"busy": 0, "python": "0.0.0-test", "state": "ready", "version": "0.0.0-dev", "workers": 1})
    );
    p.close();
}

#[test]
fn refusals_and_unknown_methods_are_errors_not_crashes() {
    let p = pool("refuse");
    let a = pid(&p);
    match call(&p, "test.refuse", json!({})) {
        Err(CallError::Refused {
            message,
            type_,
            extra,
        }) => {
            assert_eq!(message, "not applicable here");
            assert_eq!(type_, "NotApplicable");
            assert_eq!(
                extra,
                Some(
                    json!({"condition": {"name": "x"}})
                        .as_object()
                        .cloned()
                        .expect("map")
                )
            );
        }
        other => panic!("{other:?}"),
    }
    match call(&p, "no.such", json!({})) {
        Err(CallError::Internal { type_, message }) => {
            assert_eq!(type_, "ComputeInternalError");
            assert_eq!(message, "unknown method 'no.such'");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(pid(&p), a, "the worker survived both");
    p.close();
}

#[test]
fn a_crash_fails_the_call_with_crashed_and_the_next_call_respawns() {
    let p = pool("crash");
    let a = pid(&p);
    let e = call(&p, "test.crash", json!({})).expect_err("crashed");
    assert_eq!(reason(&e), Some(Reason::Crashed), "{e:?}");
    if let CallError::Unavailable { detail, log, .. } = &e {
        assert!(
            detail
                .as_deref()
                .unwrap_or_default()
                .contains("died during test.crash"),
            "{detail:?}"
        );
        assert!(
            log.as_deref().unwrap_or_default().contains("testworker"),
            "the log tail: {log:?}"
        );
    }
    let b = pid(&p);
    assert_ne!(a, b);
    p.close();
}

#[test]
fn a_worker_killed_from_outside_mid_call() {
    let p = pool("killed");
    let a = pid(&p);
    let p2 = p.clone();
    let t = std::thread::spawn(move || call(&p2, "test.sleep", json!({"seconds": 5})));
    std::thread::sleep(Duration::from_millis(300));
    p.kill_all();
    let e = t.join().expect("join").expect_err("killed");
    assert_eq!(reason(&e), Some(Reason::Crashed));
    assert!(!alive(a));
    assert_ne!(pid(&p), a);
    p.close();
}

#[test]
fn the_deadline_kills_and_respawns() {
    let p = pool("deadline");
    let a = pid(&p);
    let t0 = Instant::now();
    let e = p
        .call(
            "test.sleep",
            &json!({"args": {"seconds": 30}}),
            Some(Duration::from_millis(400)),
            &(),
        )
        .expect_err("timeout");
    assert!(t0.elapsed() < Duration::from_secs(5));
    match &e {
        CallError::Unavailable { reason, detail, .. } => {
            assert_eq!(*reason, Reason::Timeout);
            assert_eq!(
                detail.as_deref(),
                Some("test.sleep ran past its 0.4 s deadline")
            );
        }
        other => panic!("{other:?}"),
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(!alive(a), "the worker was killed");
    assert_ne!(pid(&p), a);
    p.close();
}

#[test]
fn cancel_interrupts_the_handler_and_keeps_the_worker() {
    let p = pool("cancel");
    let a = pid(&p);
    let flag = AtomicBool::new(false);
    let t0 = Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::Relaxed);
        });
        let cancel = || flag.load(Ordering::Relaxed);
        let e = p
            .call(
                "test.sleep",
                &json!({"args": {"seconds": 30}}),
                None,
                &cancel,
            )
            .expect_err("cancelled");
        assert!(matches!(e, CallError::Cancelled(_)), "{e:?}");
    });
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert_eq!(pid(&p), a, "a cooperative cancel keeps the worker");
    p.close();
}

#[test]
fn a_worker_that_ignores_the_cancel_is_killed_after_two_seconds() {
    let p = pool("cancel-kill");
    let a = pid(&p);
    let flag = AtomicBool::new(true);
    let cancel = || flag.load(Ordering::Relaxed);
    let t0 = Instant::now();
    let e = p
        .call(
            "test.sleep",
            &json!({"args": {"seconds": 30, "ignore_cancel": true}}),
            None,
            &cancel,
        )
        .expect_err("cancelled");
    let took = t0.elapsed();
    assert!(
        took >= Duration::from_secs(2) && took < Duration::from_secs(4),
        "{took:?}"
    );
    assert_eq!(
        e,
        CallError::Cancelled("test.sleep cancelled (the worker was killed after 2 s)".into())
    );
    assert_ne!(pid(&p), a);
    p.close();
}

#[test]
fn three_crashes_in_a_minute_is_a_crash_loop() {
    let p = pool("loop");
    for i in 0..3 {
        let e = call(&p, "test.crash", json!({})).expect_err("crash");
        let want = if i == 2 {
            Reason::CrashLoop
        } else {
            Reason::Crashed
        };
        assert_eq!(reason(&e), Some(want), "crash {i}: {e:?}");
    }
    let e = call(&p, "test.pid", json!({})).expect_err("paused");
    match &e {
        CallError::Unavailable { reason, detail, .. } => {
            assert_eq!(*reason, Reason::CrashLoop);
            assert!(
                detail
                    .as_deref()
                    .unwrap_or_default()
                    .starts_with("3 compute crashes within 60 s; compute is off for"),
                "{detail:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(p.status().state, "crash_loop");
    p.close();
}

#[test]
fn two_run_at_once_and_the_third_queues() {
    let mut c = config("queue");
    c.workers = 2;
    let p = Pool::new(c);
    let t0 = Instant::now();
    let pids: Vec<i64> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..3)
            .map(|_| {
                s.spawn(|| {
                    call(&p, "test.sleep", json!({"seconds": 0.6})).expect("sleep")["pid"].as_i64()
                })
            })
            .collect();
        hs.into_iter()
            .map(|h| h.join().expect("join").expect("pid"))
            .collect()
    });
    let took = t0.elapsed();
    let mut distinct = pids.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), 2, "two workers: {pids:?}");
    assert!(
        took >= Duration::from_millis(1200),
        "the third waited: {took:?}"
    );
    p.close();
}

#[test]
fn a_queued_call_times_out_waiting_for_a_worker() {
    let mut c = config("queue-timeout");
    c.workers = 1;
    let p = Pool::new(c);
    std::thread::scope(|s| {
        s.spawn(|| call(&p, "test.sleep", json!({"seconds": 1.5})));
        std::thread::sleep(Duration::from_millis(300));
        let e = p
            .call(
                "test.pid",
                &json!({}),
                Some(Duration::from_millis(300)),
                &(),
            )
            .expect_err("no worker");
        assert_eq!(reason(&e), Some(Reason::Timeout), "{e:?}");
    });
    p.close();
}

#[test]
fn prewarm_spawns_one_in_the_background() {
    let p = pool("prewarm");
    p.prewarm();
    let end = Instant::now() + Duration::from_secs(10);
    while p.status().state != "ready" && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(p.status().workers, 1);
    let _ = pid(&p);
    assert_eq!(
        p.spawned.load(Ordering::Relaxed),
        1,
        "the call used the prewarmed worker"
    );
    p.prewarm(); // one is running: no second
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(p.spawned.load(Ordering::Relaxed), 1);
    p.close();
}

#[test]
fn an_idle_worker_exits() {
    let mut c = config("idle");
    c.idle = Duration::from_millis(300);
    let p = Pool::new(c);
    let a = pid(&p);
    let end = Instant::now() + Duration::from_secs(10);
    while alive(a) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!alive(a), "the idle worker exited");
    assert_eq!(p.status().state, "idle");
    assert_ne!(pid(&p), a, "the next call spawns");
    p.close();
}

#[test]
fn disabled_and_not_installed() {
    let mut c = config("disabled");
    c.enabled = false;
    let p = Pool::new(c);
    assert_eq!(
        reason(&call(&p, "test.pid", json!({})).expect_err("off")),
        Some(Reason::Disabled)
    );
    assert_eq!(
        p.status().to_json(),
        json!({"busy": 0, "detail": "TN_COMPUTE=off", "reason": "disabled", "state": "disabled", "workers": 0})
    );

    let mut c = config("missing");
    c.command = Command::Fixed(vec!["/nonexistent/telemetry-nerd-compute".into()]);
    let p = Pool::new(c);
    let e = call(&p, "test.pid", json!({})).expect_err("missing");
    assert_eq!(reason(&e), Some(Reason::NotInstalled), "{e:?}");
    assert_eq!(p.status().state, "not_installed");
    let e = p.probe().expect_err("missing");
    assert_eq!(reason(&e), Some(Reason::NotInstalled));
}

#[test]
fn the_probe_names_the_install() {
    let p = pool("probe");
    let h = p.probe().expect("installed");
    assert_eq!(h.version, "0.0.0-dev");
    assert_eq!(
        p.spawned.load(Ordering::Relaxed),
        0,
        "the probe spawns no worker"
    );
}

#[test]
fn a_mismatched_worker_is_refused() {
    let mut c = config("mismatch");
    c.extra_env = vec![("TN_TEST_HELLO_SCHEMA".into(), "sha256:feedface".into())];
    let p = Pool::new(c);
    let e = call(&p, "test.pid", json!({})).expect_err("mismatch");
    match &e {
        CallError::Unavailable { reason, detail, .. } => {
            assert_eq!(*reason, Reason::VersionMismatch);
            assert!(
                detail
                    .as_deref()
                    .unwrap_or_default()
                    .starts_with("compute 0.0.0-dev has protocol schema sha256:feedface"),
                "{detail:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(p.status().state, "version_mismatch");

    // a release pins the exact version
    let mut c = config("release");
    c.version = "9.9.9".into();
    let p = Pool::new(c);
    let e = call(&p, "test.pid", json!({})).expect_err("mismatch");
    match &e {
        CallError::Unavailable { reason, detail, .. } => {
            assert_eq!(*reason, Reason::VersionMismatch);
            assert_eq!(
                detail.as_deref(),
                Some("compute 0.0.0-dev, this daemon is 9.9.9")
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn no_hello_within_the_startup_time() {
    let mut c = config("nohello");
    c.startup = Duration::from_millis(300);
    c.extra_env = vec![("TN_TEST_NO_HELLO".into(), "1".into())];
    let p = Pool::new(c);
    let e = call(&p, "test.pid", json!({})).expect_err("no hello");
    assert_eq!(reason(&e), Some(Reason::Crashed));
}

#[test]
fn limits_reach_the_worker() {
    let mut c = config("limits");
    c.memory_mb = 3000;
    c.threads = 2;
    let p = Pool::new(c);
    let v = call(&p, "test.env", json!({})).expect("env");
    assert_eq!(v["OMP_NUM_THREADS"], "2");
    assert_eq!(v["POLARS_MAX_THREADS"], "2");
    assert_eq!(v["TN_COMPUTE_FD"], "3");
    if cfg!(target_os = "linux") {
        assert_eq!(v["rlimit_as"], 3000u64 * 1024 * 1024);
    }
    let args: Vec<String> = serde_json::from_value(v["args"].clone()).expect("args");
    assert_eq!(
        &args[1..],
        [
            "serve",
            "--parent-pid",
            &std::process::id().to_string(),
            "--memory-mb",
            "3000"
        ]
    );
    p.close();
}
