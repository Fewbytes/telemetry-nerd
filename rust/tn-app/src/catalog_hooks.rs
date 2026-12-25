//! Narrow hooks for the catalog facts the query pipeline reads, until the catalog (tn-catalog)
//! is wired in. Each is a `OnceLock`'d function pointer; unset, it answers what the Python
//! daemon answers with an EMPTY catalog:
//!
//! - [`CATALOG_FACTS`] (`ws.catalog_facts(source, metric)`): the catalog's winning claims, else
//!   the name rules. Default: `facts_from_name(metric)` (no claims).
//! - [`FAMILY_KNOWN`] (`ws.families.info(source, template) is not None`): whether a name
//!   template is a catalog family. Default: false (no families), so a SLOT-bearing expression
//!   is passed through unexpanded and the source refuses it, as Python's would.

use std::sync::OnceLock;

use tn_charts::name_facts::{Facts, facts_from_name};

use crate::app::App;

pub type FactsHook = fn(&App, &str, &str) -> Facts;
pub type FamilyHook = fn(&App, &str, &str) -> bool;

/// `(app, source, metric) -> Facts`; runs on a blocking thread (it may read workspace.db).
pub static CATALOG_FACTS: OnceLock<FactsHook> = OnceLock::new();
/// `(app, source, template) -> is a known family`; runs on a blocking thread.
pub static FAMILY_KNOWN: OnceLock<FamilyHook> = OnceLock::new();

pub fn catalog_facts(app: &App, source: &str, metric: &str) -> Facts {
    match CATALOG_FACTS.get() {
        Some(f) => f(app, source, metric),
        None => facts_from_name(metric),
    }
}

pub fn family_known(app: &App, source: &str, template: &str) -> bool {
    match FAMILY_KNOWN.get() {
        Some(f) => f(app, source, template),
        None => false,
    }
}
