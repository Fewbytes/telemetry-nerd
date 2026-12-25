//! Telemetry Nerd catalog (spec section 4.1; port of `catalog/`): the learned catalog in
//! `catalog.db`, claims and their resolution, the T0 rules, search, browse, name-template
//! families, knowledge packs, relations and bindings, repo context, sample scans.
//!
//! Every store function takes a `&rusqlite::Connection` (the calling thread's own, from
//! `tn_store::SqliteDb::with`): nothing here opens, keeps or shares a connection. The tables are
//! named unqualified, so the same code runs on a `catalog.db` of its own and on a workspace
//! connection that ATTACHes it as schema `catalog` (as the Python daemon does).

pub mod binding_suggest;
pub mod browse;
pub mod context;
pub mod context_claims;
pub mod context_yaml;
pub mod db;
pub mod families;
pub mod models;
pub mod name_facts;
pub mod packs;
pub mod profiles;
pub mod pyast;
pub mod pyint;
pub mod pyjson_load;
pub mod pyre;
pub mod pyval;
pub mod pyx;
pub mod pyyaml;
pub mod relation_store;
pub mod relations;
pub mod rules;
pub mod sample_store;
pub mod search;
pub mod store;
pub mod units;
pub mod ycontext;

pub use models::{CatalogEntry, Claim, RelearnDiff};
pub use name_facts::Facts;

/// A catalog error as the Python code raises it: `NotFound` or `ValueError` (the text is the
/// contract), or a store failure.
#[derive(Debug)]
pub enum CatalogError {
    NotFound(String),
    Invalid(String),
    Store(anyhow::Error),
}

pub type Result<T> = std::result::Result<T, CatalogError>;

impl CatalogError {
    pub fn invalid(m: impl Into<String>) -> Self {
        CatalogError::Invalid(m.into())
    }
    pub fn not_found(m: impl Into<String>) -> Self {
        CatalogError::NotFound(m.into())
    }
}

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CatalogError::NotFound(m) | CatalogError::Invalid(m) => f.write_str(m),
            CatalogError::Store(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for CatalogError {}

impl From<rusqlite::Error> for CatalogError {
    fn from(e: rusqlite::Error) -> Self {
        CatalogError::Store(e.into())
    }
}

impl From<anyhow::Error> for CatalogError {
    fn from(e: anyhow::Error) -> Self {
        CatalogError::Store(e)
    }
}

impl From<serde_json::Error> for CatalogError {
    fn from(e: serde_json::Error) -> Self {
        CatalogError::Store(e.into())
    }
}
