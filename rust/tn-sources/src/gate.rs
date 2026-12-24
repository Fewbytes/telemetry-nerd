//! Per-source politeness (port of `sources/gate.py`): bounded concurrency and minimum spacing
//! between request starts.

use std::time::{Duration, Instant};

use tokio::sync::{Mutex, Semaphore, SemaphorePermit};

pub struct Gate {
    sem: Semaphore,
    interval: Duration,
    next_start: Mutex<Option<Instant>>,
}

impl Default for Gate {
    fn default() -> Self {
        Gate::new(4, 0)
    }
}

impl Gate {
    pub fn new(max_concurrency: usize, min_interval_ms: u64) -> Gate {
        Gate {
            sem: Semaphore::new(max_concurrency.max(1)),
            interval: Duration::from_millis(min_interval_ms),
            next_start: Mutex::new(None),
        }
    }

    /// Wait for a slot; the request runs while the permit lives.
    pub async fn slot(&self) -> SemaphorePermit<'_> {
        let permit = self.sem.acquire().await.expect("gate semaphore is never closed");
        if !self.interval.is_zero() {
            let mut next = self.next_start.lock().await;
            if let Some(t) = *next {
                let now = Instant::now();
                if t > now {
                    tokio::time::sleep(t - now).await;
                }
            }
            *next = Some(Instant::now() + self.interval);
        }
        permit
    }
}
