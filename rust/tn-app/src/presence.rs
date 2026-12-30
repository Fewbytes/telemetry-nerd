//! Which sessions are connected (port of `core/presence.py`), in memory only. Bridges report a
//! mode: `hook` (Claude Code: presence only, UI events reach it through the prompt hook) or
//! `channel` (the pi extension: takes pushed `deliver` frames once ready).
//!
//! An agent with any bridge connected is *online* ([`Online`]): only online agents are a
//! message's recipients, and a message none of whose recipients is online and bound to its
//! workspace any more is the pool's (design section 9). A session that ended (its bridge gone)
//! holds nothing back.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::clock::Clock;

pub const MODES: [&str; 2] = ["hook", "channel"];

/// `kind-session` consumers share a kind (the text before the first dash).
pub fn kind_of(consumer: &str) -> &str {
    consumer.split('-').next().unwrap_or(consumer)
}

#[derive(Clone, Debug)]
struct Bridge {
    conn: u64,
    consumer: String,
    mode: String,
    ready: bool,
    since_ms: i64,
}

impl Bridge {
    fn live(&self) -> bool {
        self.mode == "channel" && self.ready
    }
}

/// The agents with a bridge connected (agent id -> how many), shared with the event log, which
/// reads it when a message is sent (its recipients).
#[derive(Clone, Default)]
pub struct Online(Arc<Mutex<HashMap<String, usize>>>);

impl Online {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn contains(&self, agent: &str) -> bool {
        self.lock().contains_key(agent)
    }

    pub fn all(&self) -> HashSet<String> {
        self.lock().keys().cloned().collect()
    }

    fn up(&self, agent: &str) {
        *self.lock().entry(agent.to_string()).or_default() += 1;
    }

    fn down(&self, agent: &str) {
        let mut g = self.lock();
        if let Some(n) = g.get_mut(agent) {
            *n -= 1;
            if *n == 0 {
                g.remove(agent);
            }
        }
    }
}

pub struct Presence {
    clock: Clock,
    inner: Mutex<(u64, Vec<Bridge>)>,
    changes: broadcast::Sender<String>,
    online: Online,
}

impl Presence {
    pub fn new(clock: Clock, online: Online) -> Presence {
        let (changes, _) = broadcast::channel(100);
        Presence {
            clock,
            inner: Mutex::new((0, Vec::new())),
            changes,
            online,
        }
    }

    /// Who is online (any bridge connected).
    pub fn online(&self) -> &Online {
        &self.online
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (u64, Vec<Bridge>)> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.changes.subscribe()
    }

    pub fn changed(&self, consumer: &str) {
        let _ = self.changes.send(consumer.to_string());
    }

    pub fn connect(&self, consumer: &str, mode: &str) -> u64 {
        let conn = {
            let mut g = self.lock();
            g.0 += 1;
            let conn = g.0;
            g.1.push(Bridge {
                conn,
                consumer: consumer.into(),
                mode: mode.into(),
                ready: false,
                since_ms: self.clock.now_ms(),
            });
            self.online.up(consumer);
            conn
        };
        if consumer == "claude" {
            tracing::warn!(
                "a Claude Code bridge connected without a session id (no CLAUDE_CODE_SESSION_ID in \
                 its environment?): its MCP calls and its prompt hook's claims are not tied to one \
                 session, so per-session delivery is off for it (design section 9)"
            );
        }
        self.changed(consumer);
        conn
    }

    pub fn update(&self, conn: u64, mode: Option<&str>, ready: Option<bool>) {
        let consumer = {
            let mut g = self.lock();
            let Some(b) = g.1.iter_mut().find(|b| b.conn == conn) else {
                return;
            };
            if let Some(m) = mode {
                b.mode = m.into();
            }
            if let Some(r) = ready {
                b.ready = r;
            }
            b.consumer.clone()
        };
        self.changed(&consumer);
    }

    pub fn disconnect(&self, conn: u64) {
        let gone = {
            let mut g = self.lock();
            let i = g.1.iter().position(|b| b.conn == conn);
            let gone = i.map(|i| g.1.remove(i).consumer);
            if let Some(c) = &gone {
                self.online.down(c);
            }
            gone
        };
        if let Some(c) = gone {
            self.changed(&c);
        }
    }

    pub fn live_for_kind(&self, kind: &str) -> bool {
        self.lock().1.iter().any(|b| b.live() && kind_of(&b.consumer) == kind)
    }

    /// The earliest-connected live bridge of `consumer`: the one that receives deliveries.
    pub fn deliverer(&self, consumer: &str) -> Option<u64> {
        self.lock()
            .1
            .iter()
            .find(|b| b.consumer == consumer && b.live())
            .map(|b| b.conn)
    }

    pub fn snapshot(&self, consumer: &str) -> Value {
        let g = self.lock();
        let bridges: Vec<&Bridge> = g.1.iter().filter(|b| b.consumer == consumer).collect();
        let Some(first) = bridges.first() else {
            return json!({"status": "offline", "mode": null, "since_ms": null});
        };
        let best = bridges.iter().find(|b| b.live()).unwrap_or(first);
        let status = if best.live() { "live" } else { "terminal" };
        json!({"status": status, "mode": best.mode, "since_ms": best.since_ms})
    }

    pub fn sessions(&self) -> Vec<Value> {
        let consumers: Vec<String> = {
            let g = self.lock();
            let mut seen: Vec<String> = Vec::new();
            for b in &g.1 {
                if !seen.contains(&b.consumer) {
                    seen.push(b.consumer.clone());
                }
            }
            seen
        };
        consumers
            .into_iter()
            .map(|c| {
                let mut v = json!({"consumer": c, "kind": kind_of(&c)});
                if let (Some(o), Value::Object(s)) = (v.as_object_mut(), self.snapshot(&c)) {
                    o.extend(s);
                }
                v
            })
            .collect()
    }
}
