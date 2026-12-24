//! Stand-ins for tn-model modules being ported concurrently (observed, histogram); removed
//! once they land (69ix.24).

use serde_json::Value;
use tn_model::distribution::DistResult;

pub mod observed {
    pub fn observed_count_query(_expr: &str, _step: &str) -> Option<String> {
        None
    }
}

pub mod histogram {
    use super::*;
    pub fn histogram_expr(_selector: &str, _by: &[String], _step_ms: i64) -> tn_model::Result<String> {
        Err(tn_model::ValueError::new("histograms are not ported yet"))
    }
    pub fn from_matrix(_source: &str, _result: &[Value], _expr: &str) -> tn_model::Result<DistResult> {
        Err(tn_model::ValueError::new("histograms are not ported yet"))
    }
}
