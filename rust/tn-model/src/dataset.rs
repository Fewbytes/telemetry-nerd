//! `DatasetMeta` (port of `datasets/store.py`): what a stored dataset is. Pure data: the store
//! lives in tn-app (`dataset_store`), the summaries and bucket states read this.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{Result, ValueError};
use crate::series::FailedSpan;
use crate::time::{TimeRange, format_duration};

/// `DatasetMeta` (every field, in the dataclass's order).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DatasetMeta {
    pub id: String,
    pub source: String,
    pub expr: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub step_ms: i64,
    pub resolution_ms: i64,
    #[serde(default = "bucket_agg")]
    pub representation: String,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub partial: i64,
    #[serde(default)]
    pub quantile: Option<f64>,
    #[serde(default)]
    pub n_min: Option<i64>,
    #[serde(default)]
    pub scheme: Option<Value>,
    #[serde(default)]
    pub histogram: Option<Value>,
    #[serde(default)]
    pub source_caveats: Vec<String>,
    #[serde(default)]
    pub derived: Option<Value>,
    #[serde(default)]
    pub failed_spans: Vec<Value>,
    #[serde(default)]
    pub member_gaps: Vec<Value>,
    #[serde(default)]
    pub semantics_flags: Map<String, Value>,
    #[serde(default)]
    pub stale_ended_series: Option<Vec<String>>,
    #[serde(default)]
    pub reset_cells: Option<Vec<Value>>,
    #[serde(default)]
    pub producer: Option<Value>,
    #[serde(default)]
    pub parents: Vec<String>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub uncertainty: Option<Value>,
    #[serde(default)]
    pub fit: Option<Value>,
    #[serde(default = "promql")]
    pub query_language: String,
    #[serde(default)]
    pub calendar_step: Option<String>,
    #[serde(default)]
    pub series_interval: Option<Value>,
    #[serde(default)]
    pub table: Option<Value>,
}

fn bucket_agg() -> String {
    "bucket_agg".into()
}
fn promql() -> String {
    "promql".into()
}

/// the code node of data the caller supplied (plot_data, plot_csv)
pub const SUPPLIED_NODE: &str = "inline";

impl DatasetMeta {
    pub fn new(id: &str, source: &str, expr: &str, rng: TimeRange, step_ms: i64, resolution_ms: i64) -> DatasetMeta {
        DatasetMeta {
            id: id.into(),
            source: source.into(),
            expr: expr.into(),
            start_ms: rng.start_ms,
            end_ms: rng.end_ms,
            step_ms,
            resolution_ms,
            representation: bucket_agg(),
            created_at_ms: 0,
            partial: 0,
            quantile: None,
            n_min: None,
            scheme: None,
            histogram: None,
            source_caveats: vec![],
            derived: None,
            failed_spans: vec![],
            member_gaps: vec![],
            semantics_flags: Map::new(),
            stale_ended_series: None,
            reset_cells: None,
            producer: None,
            parents: vec![],
            unit: None,
            uncertainty: None,
            fit: None,
            query_language: promql(),
            calendar_step: None,
            series_interval: None,
            table: None,
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn from_json(v: &Value) -> Result<DatasetMeta> {
        serde_json::from_value(v.clone()).map_err(|e| ValueError::new(format!("dataset meta: {e}")))
    }

    pub fn code_node(&self) -> Option<String> {
        let p = self.producer.as_ref()?;
        if p.get("kind").and_then(Value::as_str) == Some("code") {
            return p.get("node").and_then(Value::as_str).map(String::from);
        }
        None
    }

    pub fn supplied(&self) -> bool {
        self.code_node().as_deref() == Some(SUPPLIED_NODE)
    }

    pub fn coverage_by_presence(&self) -> bool {
        self.representation == "quantile" || self.calendar_step.is_some() || self.supplied()
    }

    /// The step's label: the calendar cadence, else the step as a duration.
    pub fn step_label(&self) -> String {
        match &self.calendar_step {
            Some(c) => c.clone(),
            None => format_duration(self.step_ms),
        }
    }

    pub fn failed(&self) -> Vec<FailedSpan> {
        self.failed_spans
            .iter()
            .filter_map(|f| {
                let a = f.as_array()?;
                Some(FailedSpan {
                    start_ms: a.first()?.as_i64()?,
                    end_ms: a.get(1)?.as_i64()?,
                    reason: a.get(2)?.as_str()?.to_string(),
                })
            })
            .collect()
    }
}
