//! Datasets pinned by the calls in flight (design section 7, spec `gc_no_pins`): a dataset a
//! call made or uses is safe from the dataset GC until the call ends, committed or refused, however
//! long it runs. Pins are in memory only: a restart drops them together with the calls.
//!
//! A call's pins travel like its cancel flag (`crate::cancel`): a task-local on the async side
//! ([`scope`], the MCP tool runner), copied into a thread-local on the blocking thread
//! ([`enter`]; `App::blocking` does it). Code outside any call (startup, a background job) pins
//! into a scope of its own for the length of the blocking section.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The pinned datasets of every call in flight, with a count per dataset.
#[derive(Default)]
pub struct Pins {
    held: Mutex<HashMap<String, usize>>,
}

impl Pins {
    pub fn is_pinned(&self, dataset: &str) -> bool {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(dataset)
    }

    /// Run `f` with the pin table locked: the GC's last check before it deletes, so no call can
    /// pin a dataset between the check and the delete.
    pub fn locked<R>(&self, f: impl FnOnce(&HashMap<String, usize>) -> R) -> R {
        f(&self.held.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn add(&self, dataset: &str) {
        *self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(dataset.to_string())
            .or_insert(0) += 1;
    }

    fn release(&self, datasets: &[String]) {
        let mut h = self.held.lock().unwrap_or_else(|e| e.into_inner());
        for d in datasets {
            if let Some(n) = h.get_mut(d) {
                *n -= 1;
                if *n == 0 {
                    h.remove(d);
                }
            }
        }
    }
}

/// One call's pins: released when the last clone drops.
#[derive(Clone)]
pub struct CallPins(Arc<Held>);

struct Held {
    pins: Arc<Pins>,
    mine: Mutex<Vec<String>>,
}

impl Drop for Held {
    fn drop(&mut self) {
        let mine = std::mem::take(&mut *self.mine.lock().unwrap_or_else(|e| e.into_inner()));
        self.pins.release(&mine);
    }
}

impl CallPins {
    pub fn new(pins: Arc<Pins>) -> CallPins {
        CallPins(Arc::new(Held {
            pins,
            mine: Mutex::new(Vec::new()),
        }))
    }

    pub fn pin(&self, dataset: &str) {
        let mut mine = self.0.mine.lock().unwrap_or_else(|e| e.into_inner());
        if !mine.iter().any(|d| d == dataset) {
            self.0.pins.add(dataset);
            mine.push(dataset.to_string());
        }
    }
}

tokio::task_local! {
    static TASK: CallPins;
}

thread_local! {
    static THREAD: RefCell<Option<CallPins>> = const { RefCell::new(None) };
}

/// Run `f` as one call whose pins are `pins`.
pub async fn scope<F: std::future::Future>(pins: CallPins, f: F) -> F::Output {
    TASK.scope(pins, f).await
}

/// The pins of the call this task serves (async side).
pub fn task_pins() -> Option<CallPins> {
    TASK.try_with(Clone::clone).ok()
}

pub struct ThreadGuard(Option<CallPins>);

impl Drop for ThreadGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        THREAD.with(|t| *t.borrow_mut() = prev);
    }
}

/// Make `pins` this thread's call pins until the guard drops (blocking side).
pub fn enter(pins: CallPins) -> ThreadGuard {
    let prev = THREAD.with(|t| (*t.borrow_mut()).replace(pins));
    ThreadGuard(prev)
}

/// The current call's pins: this thread's, else this task's.
pub fn current() -> Option<CallPins> {
    THREAD.with(|t| t.borrow().clone()).or_else(task_pins)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_holds_its_pins_until_it_ends() {
        let pins = Arc::new(Pins::default());
        let a = CallPins::new(pins.clone());
        let b = CallPins::new(pins.clone());
        a.pin("d_1");
        a.pin("d_1");
        b.pin("d_1");
        drop(a);
        assert!(pins.is_pinned("d_1"), "b still holds it");
        drop(b);
        assert!(!pins.is_pinned("d_1"));
        let c = CallPins::new(pins.clone());
        {
            let _g = enter(c.clone());
            current().unwrap().pin("d_2");
        }
        assert!(current().is_none());
        assert!(pins.is_pinned("d_2"));
        drop(c);
        assert!(!pins.is_pinned("d_2"));
    }
}
