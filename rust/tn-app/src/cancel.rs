//! Request cancellation for compute calls (spec 2.4): an MCP `notifications/cancelled` or a
//! closed HTTP request sets the request's flag; a compute call in flight polls it and sends the
//! worker `$/cancelRequest`.
//!
//! The flag travels with the request: a task-local on the async side ([`scope`]), copied into a
//! thread-local on the blocking thread that runs the request's store and compute work
//! ([`enter`]; `App::blocking` and the MCP tool runner do it), where the compute client reads it
//! ([`current`]).

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> CancelFlag {
        CancelFlag::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// A guard that cancels the flag when dropped: a request future dropped mid-flight (the
    /// client went away) cancels its compute call.
    pub fn on_drop(&self) -> CancelOnDrop {
        CancelOnDrop(Some(self.clone()))
    }
}

pub struct CancelOnDrop(Option<CancelFlag>);

impl CancelOnDrop {
    /// The request finished: nothing to cancel.
    pub fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f.cancel();
        }
    }
}

tokio::task_local! {
    static TASK: CancelFlag;
}

thread_local! {
    static THREAD: RefCell<Option<CancelFlag>> = const { RefCell::new(None) };
}

/// Run `f` with `flag` as its request's cancel flag.
pub async fn scope<F: std::future::Future>(flag: CancelFlag, f: F) -> F::Output {
    TASK.scope(flag, f).await
}

/// The flag of the request this task serves (async side).
pub fn task_flag() -> Option<CancelFlag> {
    TASK.try_with(Clone::clone).ok()
}

pub struct ThreadGuard(Option<CancelFlag>);

impl Drop for ThreadGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        THREAD.with(|t| *t.borrow_mut() = prev);
    }
}

/// Make `flag` this thread's request flag until the guard drops (blocking side).
pub fn enter(flag: Option<CancelFlag>) -> ThreadGuard {
    let prev = THREAD.with(|t| std::mem::replace(&mut *t.borrow_mut(), flag));
    ThreadGuard(prev)
}

/// The current request's flag: this thread's, else this task's.
pub fn current() -> Option<CancelFlag> {
    THREAD.with(|t| t.borrow().clone()).or_else(task_flag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_flag_is_scoped() {
        assert!(current().is_none());
        let f = CancelFlag::new();
        {
            let _g = enter(Some(f.clone()));
            assert!(current().is_some());
            f.cancel();
            assert!(current().is_some_and(|c| c.is_cancelled()));
        }
        assert!(current().is_none());
    }

    #[test]
    fn dropping_the_guard_cancels() {
        let f = CancelFlag::new();
        drop(f.on_drop());
        assert!(f.is_cancelled());
        let g = CancelFlag::new();
        g.on_drop().disarm();
        assert!(!g.is_cancelled());
    }
}
