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

#[cfg(test)]
mod tests {
    //! Was tests/unit/test_gate.py and test_public_sources.py's politeness test (on real time
    //! with short intervals: the gate reads std's Instant, which tokio's paused clock does not
    //! move).

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn concurrency_is_bounded() {
        let gate = Arc::new(Gate::new(2, 0));
        let (active, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let work = (0..6).map(|_| {
            let (gate, active, peak) = (gate.clone(), active.clone(), peak.clone());
            tokio::spawn(async move {
                let _slot = gate.slot().await;
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                active.fetch_sub(1, Ordering::SeqCst);
            })
        });
        for w in work.collect::<Vec<_>>() {
            w.await.unwrap();
        }
        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn min_interval_spaces_request_starts() {
        let gate = Gate::new(4, 60);
        let t0 = Instant::now();
        let mut starts = vec![];
        for _ in 0..3 {
            let _slot = gate.slot().await;
            starts.push(t0.elapsed());
        }
        assert!(starts[0] < Duration::from_millis(30), "{starts:?}");
        for w in starts.windows(2) {
            assert!(w[1] - w[0] >= Duration::from_millis(60), "{starts:?}");
        }
        // a start after the interval has passed does not wait
        tokio::time::sleep(Duration::from_millis(80)).await;
        let t = Instant::now();
        let _slot = gate.slot().await;
        assert!(t.elapsed() < Duration::from_millis(30));
    }

    #[tokio::test]
    async fn zero_interval_never_waits_and_zero_concurrency_is_one() {
        let gate = Gate::new(0, 0);
        let t = Instant::now();
        for _ in 0..50 {
            let _slot = gate.slot().await;
        }
        assert!(t.elapsed() < Duration::from_millis(50));
        let _held = gate.slot().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(20), gate.slot())
                .await
                .is_err(),
            "max_concurrency 0 means one slot, not none and not unbounded"
        );
    }
}
