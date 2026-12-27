//! The compute bridge (spec sections 2, 3, 5; card 69ix.25): the protocol to the Python compute
//! process (`telemetry-nerd-compute`), its worker pool with spawn limits, handshake, deadline,
//! cancel and crash-loop pause, and the Arrow IPC input cache the daemon writes from DuckDB.
//! Compute never opens the daemon's DuckDB or SQLite files: every input is an export here.

// DuckDB's extension archives and the C++ runtime come with tn-store's link flags; this crate
// (and its test worker binary) link libduckdb-sys, so it must link tn-store too.
extern crate tn_store;

pub mod config;
pub mod inputs;
pub mod kernel;
pub mod pool;
pub mod protocol;
pub mod spawn;

pub use config::PoolConfig;
pub use inputs::InputCache;
pub use kernel::{ExecResult, ExecStatus, KernelConfig, Kernels};
pub use pool::{CallError, Cancel, Pool, Reason, Status};
pub use protocol::{CallResult, Context, Hello};
