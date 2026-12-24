//! The wall clock, or the frozen one of the black-box harness (`TN_TEST_NOW_MS`, 69ix.32):
//! every "now" in the daemon (relative times, `created_at_ms` stamps) reads it. Durations use
//! monotonic clocks and never read this.

use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    frozen: Option<i64>,
}

impl Clock {
    /// `TN_TEST_NOW_MS` when set (an integer, else an error), else the wall clock.
    pub fn from_env() -> Result<Clock, String> {
        match std::env::var("TN_TEST_NOW_MS") {
            Ok(raw) if !raw.trim().is_empty() => raw
                .trim()
                .parse::<i64>()
                .map(|v| Clock { frozen: Some(v) })
                .map_err(|_| format!("TN_TEST_NOW_MS must be an integer, got {raw:?}")),
            _ => Ok(Clock { frozen: None }),
        }
    }

    pub fn frozen(at_ms: i64) -> Clock {
        Clock { frozen: Some(at_ms) }
    }

    pub fn wall() -> Clock {
        Clock { frozen: None }
    }

    pub fn now_ms(&self) -> i64 {
        self.frozen.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0)
        })
    }
}
