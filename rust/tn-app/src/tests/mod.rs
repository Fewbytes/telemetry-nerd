//! Behaviour tests ported from the Python daemon's unit tests (mtew): workspace delete,
//! workspace isolation, the event log, the debugging graph, finding sources. In-crate so they
//! can reach crate-private state (a delete in flight).

mod events;
mod evidence_graph;
mod findings;
mod kit;
mod workspace_delete;
mod workspace_isolation;
mod workspace_ops;
mod workspace_service;
mod workspace_storage;
