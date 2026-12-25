//! Collector and relabel configs as context (port of `catalog/context_yaml.py`): not ported.
//!
//! The Python daemon reads `.yaml`/`.yml` files with `yaml.safe_load` and replays the renames,
//! scaling, prefixes and suffix settings of OpenTelemetry Collector and Prometheus relabel
//! configs over code definitions. This crate has no YAML parser, so a call that sends one
//! refuses as a whole rather than answering without its pipeline rules. Without rules, a
//! definition has no pipeline variants and keeps its own confidence (`confidence_of`).

use crate::context::{CtxError, Definition, Extraction, not_ported};

/// a longer inference chain than a plain registration
pub const CONFIDENCE_PENALTY: f64 = 0.05;

pub fn extract_yaml(path: &str, _text: &str, _out: &mut Extraction) -> Result<(), CtxError> {
    Err(not_ported(
        &format!("catalog_context of {path}"),
        "collector and relabel YAML configs need a YAML parser",
    ))
}

pub fn confidence_of(d: &Definition, via_pipeline: bool) -> f64 {
    if via_pipeline {
        d.confidence() - CONFIDENCE_PENALTY
    } else {
        d.confidence()
    }
}
