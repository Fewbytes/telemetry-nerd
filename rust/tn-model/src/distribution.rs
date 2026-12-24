//! Distribution datasets (port of `model/distribution.py`): per-step histogram counts, never
//! quantiles.

use serde_json::{Value, json};

use crate::pyjson::format_g;
use crate::series::{FailedSpan, SeriesRow};

/// min_samples(0.5): with fewer observations a column's shape is noise
pub const DIST_N_MIN: i64 = 20;
/// VictoriaMetrics vmrange buckets: log-uniform, 18 per decade
pub const VM_PER_DECADE: i64 = 18;
const LIST_EDGES: usize = 16;
pub const QUANTILE_CHOICES: [f64; 5] = [0.5, 0.9, 0.95, 0.99, 0.999];
pub const DEFAULT_QUANTILES: [f64; 3] = [0.5, 0.9, 0.99];

/// One row of `DIST_SCHEMA`: `ts_ms` ends the step window `(ts - step, ts]`; edges may be ±inf.
#[derive(Clone, Debug, PartialEq)]
pub struct DistRow {
    pub ts_ms: i64,
    pub series_id: String,
    pub bucket_lo: f64,
    pub bucket_hi: f64,
    pub count: f64,
}

/// One row of `COLUMN_SCHEMA`: a (series, step) with data; `n` may be 0.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnRow {
    pub ts_ms: i64,
    pub series_id: String,
    pub n: f64,
}

/// `none` | `classic` | `native` | `vmrange` | `custom` | `linear`.
#[derive(Clone, Debug, PartialEq)]
pub struct BucketScheme {
    pub kind: String,
    /// classic/custom: finite edges, ascending
    pub edges: Vec<f64>,
    /// native exponential schema: growth 2^(2^-schema)
    pub schema: Option<i64>,
    /// vmrange
    pub per_decade: Option<i64>,
    /// linear: bucket width chosen by the query
    pub width: Option<f64>,
    /// linear: edges are offset + k * width
    pub offset: Option<f64>,
}

impl BucketScheme {
    pub fn none() -> BucketScheme {
        BucketScheme::of("none")
    }

    pub fn of(kind: &str) -> BucketScheme {
        BucketScheme {
            kind: kind.into(),
            edges: vec![],
            schema: None,
            per_decade: None,
            width: None,
            offset: None,
        }
    }

    pub fn growth(&self) -> Option<f64> {
        if let Some(s) = self.schema {
            return Some(2f64.powf(2f64.powf(-(s as f64))));
        }
        match self.per_decade {
            Some(p) if p != 0 => Some(10f64.powf(1.0 / p as f64)),
            _ => None,
        }
    }

    /// `[lo, hi)` buckets (Elasticsearch histogram) vs Prometheus' `(lo, hi]`.
    pub fn lower_inclusive(&self) -> bool {
        self.kind == "linear"
    }

    pub fn describe(&self) -> String {
        if self.kind == "linear"
            && let Some(w) = self.width
        {
            return format!(
                "fixed-width buckets of {} (offset {}), chosen by the query; each [lo, hi)",
                format_g(w, 6),
                format_g(self.offset.unwrap_or(0.0), 6)
            );
        }
        if self.kind == "native"
            && let Some(s) = self.schema
        {
            return format!(
                "native exponential, schema {s} (each bucket x{})",
                format_g(self.growth().unwrap_or(0.0), 3)
            );
        }
        if self.kind == "vmrange" {
            return format!(
                "VictoriaMetrics vmrange, {} per decade (each bucket x{})",
                self.per_decade.map_or("None".to_string(), |p| p.to_string()),
                self.growth().map_or("None".to_string(), |g| format_g(g, 3))
            );
        }
        if (self.kind == "classic" || self.kind == "custom") && !self.edges.is_empty() {
            let name = if self.kind == "classic" { "classic le" } else { "custom" };
            if self.edges.len() <= LIST_EDGES {
                let list: Vec<String> = self.edges.iter().map(|e| format_g(*e, 6)).collect();
                return format!("{name} buckets: {}", list.join(", "));
            }
            return format!(
                "{name} buckets: {} edges {}..{}",
                self.edges.len(),
                format_g(self.edges[0], 6),
                format_g(self.edges[self.edges.len() - 1], 6)
            );
        }
        "no buckets".into()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "edges": self.edges,
            "schema": self.schema,
            "per_decade": self.per_decade,
            "width": self.width,
            "offset": self.offset,
            "description": self.describe(),
        })
    }

    pub fn from_json(d: &Value) -> BucketScheme {
        if d.as_object().is_none_or(|o| o.is_empty()) {
            return BucketScheme::none();
        }
        BucketScheme {
            kind: d["kind"].as_str().unwrap_or("none").into(),
            edges: d["edges"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_f64).collect())
                .unwrap_or_default(),
            schema: d["schema"].as_i64(),
            per_decade: d["per_decade"].as_i64(),
            width: d["width"].as_f64(),
            offset: d["offset"].as_f64(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DistResult {
    /// only buckets with count > 0
    pub rows: Vec<DistRow>,
    /// one row per (series, step) with data
    pub columns: Vec<ColumnRow>,
    pub series: Vec<SeriesRow>,
    pub scheme: BucketScheme,
    pub expr: String,
    pub caveats: Vec<String>,
    /// fetch spans the source answered only partially: inclusive step-ts span, "Class: message"
    pub failed: Vec<FailedSpan>,
}
