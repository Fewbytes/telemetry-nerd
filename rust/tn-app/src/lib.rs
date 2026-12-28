//! Telemetry Nerd application layer (spec section 4.1, `tn-app`): what the MCP tools and HTTP
//! routes do. Every call names the workspace it acts in (`scope`; design-docs/workspace-scoping.md). Every function here is synchronous and runs on a blocking thread
//! (`tokio::task::spawn_blocking`): SQLite and DuckDB connections are per thread and never
//! cross an `.await` (tn-store).

pub mod app;
pub mod binding_show;
pub mod binding_verdict;
pub mod binding_view;
pub mod cache;
pub mod cancel;
pub mod card;
pub mod catalog;
pub mod catalog_bindings;
pub mod catalog_context;
pub mod catalog_hooks;
pub mod catalog_read;
pub mod catalog_wire;
pub mod channel;
pub mod clock;
pub mod code;
pub mod companions;
pub mod compute;
pub mod compute_ops;
pub mod dataset_store;
pub mod datasets;
pub mod describe;
pub mod diagnostics;
mod duck_schema;
pub mod entities;
pub mod error;
pub mod events;
pub mod evidence;
pub mod findings;
pub mod littles;
pub mod metric_set;
pub mod objects;
pub mod panel_ops;
pub mod panel_payload;
pub mod panels;
pub mod pins;
pub mod plot;
pub mod plot_samples;
pub mod plot_table;
pub mod presence;
pub mod profile_compute;
pub mod profiles;
pub mod pyjson;
pub mod query;
pub mod refs;
pub mod render;
pub mod retro;
pub mod sample_payload;
pub mod scan;
pub mod scope;
pub mod seasonal;
pub mod show;
pub mod sources;
pub mod summary;
pub mod tables;
pub mod threads;
pub mod time;
pub mod uncertainty;
pub mod workspaces;

#[cfg(test)]
mod tests;

pub use app::{App, Settings};
pub use error::{AppError, Result};
