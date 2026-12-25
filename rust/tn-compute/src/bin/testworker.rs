//! A stand-in compute worker for the pool tests (like `tests/unit/compute_testworker.py`, with no
//! Python): it speaks the protocol on fd 3 and runs no model.
//!
//! - `test.sleep {seconds}`: sleeps, cancellable (`$/cancelRequest` answers -32800 at once), then
//!   answers its pid; `{"seconds": s, "ignore_cancel": true}` never reads the cancel
//! - `test.crash`: exits at once (as a segfault or the OOM killer would end it)
//! - `test.pid`: answers its pid; `test.refuse`: a refusal (kind refused, NotApplicable)
//! - `test.env`: the thread-cap variables and its RLIMIT_AS
//!
//! `TN_TEST_HELLO_VERSION` / `TN_TEST_HELLO_SCHEMA` / `TN_TEST_HELLO_PROTOCOL` replace that field
//! of its hello (the version-mismatch tests); `TN_TEST_NO_HELLO=1` sends none.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tn_compute::protocol as P;

fn hello() -> Value {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    json!({
        "protocol": env("TN_TEST_HELLO_PROTOCOL").and_then(|p| p.parse::<i64>().ok()).unwrap_or(P::PROTOCOL),
        "package": P::PACKAGE,
        "version": env("TN_TEST_HELLO_VERSION").unwrap_or_else(|| "0.0.0-dev".into()),
        "schema": env("TN_TEST_HELLO_SCHEMA").unwrap_or_else(P::schema_hash),
        "methods": P::METHODS,
        "python": "0.0.0-test",
        "pid": std::process::id(),
    })
}

fn line(v: &Value) -> Vec<u8> {
    let mut out = serde_json::to_vec(v).expect("json");
    out.push(b'\n');
    out
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version") {
        println!("{}", hello());
        return;
    }
    if args.first().map(String::as_str) != Some("serve") {
        eprintln!("nothing to do: serve, or --version");
        std::process::exit(2);
    }
    // SAFETY: the daemon passed the socketpair's other end as fd 3 (TN_COMPUTE_FD)
    let sock = unsafe { UnixStream::from_raw_fd(3) };
    let out = Arc::new(Mutex::new(sock.try_clone().expect("clone")));
    let send = {
        let out = out.clone();
        move |v: &Value| {
            let _ = out.lock().expect("lock").write_all(&line(v));
        }
    };
    if std::env::var("TN_TEST_NO_HELLO").as_deref() != Ok("1") {
        send(&json!({"jsonrpc": "2.0", "method": "hello", "params": hello()}));
    }
    eprintln!("testworker {} up", std::process::id());
    let (tx, rx) = mpsc::channel::<Value>();
    let (ctx, crx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for l in BufReader::new(sock).lines() {
            let Ok(l) = l else { break };
            let Ok(v) = serde_json::from_str::<Value>(&l) else {
                continue;
            };
            if v["method"] == "$/cancelRequest" {
                let _ = ctx.send(v["params"]["id"].clone());
            } else if tx.send(v).is_err() {
                break;
            }
        }
        std::process::exit(0); // the daemon is gone
    });
    for msg in rx {
        let id = msg["id"].clone();
        if id.is_null() {
            continue;
        }
        let method = msg["method"].as_str().unwrap_or_default().to_string();
        let params = &msg["params"];
        let ok = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
        let err = |code: i64, message: &str, data: Value| json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message, "data": data}});
        let reply = match method.as_str() {
            "shutdown" => {
                send(&ok(Value::Null));
                return;
            }
            "ping" => ok(json!("pong")),
            "test.crash" => std::process::exit(9),
            "test.pid" => ok(json!({"value": {"pid": std::process::id()}})),
            "test.refuse" => err(
                P::HANDLER_ERROR,
                "not applicable here",
                json!({"kind": "refused", "type": "NotApplicable", "extra": {"condition": {"name": "x"}}}),
            ),
            "test.env" => {
                let mut lim = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                // SAFETY: plain syscall into a stack value
                unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut lim) };
                ok(json!({"value": {
                    "OMP_NUM_THREADS": std::env::var("OMP_NUM_THREADS").ok(),
                    "POLARS_MAX_THREADS": std::env::var("POLARS_MAX_THREADS").ok(),
                    "TN_COMPUTE_FD": std::env::var("TN_COMPUTE_FD").ok(),
                    "rlimit_as": lim.rlim_cur as u64,
                    "args": std::env::args().collect::<Vec<_>>(),
                }}))
            }
            "test.sleep" => {
                let secs = params["args"]["seconds"].as_f64().unwrap_or(0.0);
                let ignore = params["args"]["ignore_cancel"].as_bool().unwrap_or(false);
                let end = Instant::now() + Duration::from_secs_f64(secs);
                let mut cancelled = false;
                while Instant::now() < end {
                    match crx.recv_timeout(Duration::from_millis(10)) {
                        Ok(c) if !ignore && c == id => {
                            cancelled = true;
                            break;
                        }
                        _ => {}
                    }
                }
                if cancelled {
                    err(
                        P::CANCELLED,
                        "cancelled",
                        json!({"kind": "cancelled", "type": "Cancelled"}),
                    )
                } else {
                    ok(json!({"value": {"pid": std::process::id()}}))
                }
            }
            other => err(
                P::METHOD_NOT_FOUND,
                &format!("unknown method '{other}'"),
                Value::Null,
            ),
        };
        send(&reply);
    }
}
