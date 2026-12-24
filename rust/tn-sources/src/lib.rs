//! Telemetry Nerd sources (spec section 4.1, `tn-sources`; port of `sources/`): the adapters
//! that read a backend over HTTP and answer min/max/avg/count buckets, distributions and
//! discovery. reqwest over rustls; one shared client. Every adapter implements [`Source`].
//!
//! Module owners during the P4 port (69ix.24): `promql`, `semantics`, `spec`, `gate`, `http`,
//! `public` (the PromQL path); `elasticsearch`, `esquery`, `inflight`, `grafana`, `kibana`,
//! `oauth`, `sigv4` (the ES/discovery/auth path).

use std::any::Any;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tn_model::discovery::Discovery;
use tn_model::distribution::DistResult;
use tn_model::series::FetchResult;
use tn_model::time::TimeRange;

pub mod error;
pub mod gate;
pub mod http;
pub mod semantics;
pub mod spec;

pub mod elasticsearch;
pub mod esquery;
pub mod grafana;
pub mod inflight;
pub mod kibana;
pub mod oauth;
mod pending;
pub mod promql;
pub mod sigv4;

pub use error::{ErrorKind, Result, SourceError};

/// The backend's native query language (`promql`: Prometheus, Thanos, Mimir, VictoriaMetrics;
/// `es_dsl`: Elasticsearch/OpenSearch request bodies).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryLanguage {
    Promql,
    EsDsl,
}

impl QueryLanguage {
    pub fn as_str(&self) -> &'static str {
        match self {
            QueryLanguage::Promql => "promql",
            QueryLanguage::EsDsl => "es_dsl",
        }
    }
}

/// `sources/base.py Limits`.
#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    pub max_series: usize,
    pub max_points: usize,
    pub timeout_s: f64,
    pub max_metrics: usize,
    /// name/metadata listings are large (Wikimedia: ~9 MB)
    pub discover_timeout_s: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_series: 500,
            max_points: 2_000_000,
            timeout_s: 30.0,
            max_metrics: 200_000,
            discover_timeout_s: 120.0,
        }
    }
}

/// Bearer tokens that can expire (OAuth): the adapter asks for headers before each request and
/// reports a 401, after which it retries once if a refresh happened.
#[async_trait]
pub trait TokenSource: Send + Sync {
    async fn headers(&self) -> Result<Vec<(String, String)>>;
    /// The access token was rejected: refresh; true when a new token is ready to retry with.
    async fn on_401(&self, rejected_access_token: &str) -> bool;
    /// `on_401` with the refresh's own failure (Python raises it from `on_401`: a dead refresh
    /// token is MissingSecret "OAuth token exchange failed: HTTP 400", not a generic 401).
    async fn on_401_checked(&self, rejected_access_token: &str) -> Result<bool> {
        Ok(self.on_401(rejected_access_token).await)
    }
    async fn close(&self) {}
}

/// The source adapter contract (`sources/base.py Source`). Methods that only one adapter has are
/// reached through [`Source::as_any`] (downcast to the concrete adapter).
#[async_trait]
pub trait Source: Send + Sync + 'static {
    fn name(&self) -> &str;
    /// stable id of what this source reads (flavor, endpoint, resolution)
    fn identity(&self) -> String;
    fn resolution_ms(&self) -> i64;
    fn query_language(&self) -> QueryLanguage;
    /// `prometheus` | `victoriametrics` | `elasticsearch` | `opensearch`
    fn flavor(&self) -> &str;

    /// min/max/avg/count buckets of `expr`; `resolution_ms`: the query's series interval when it
    /// differs from the source's (the subquery step).
    async fn fetch(&self, expr: &str, rng: TimeRange, step_ms: i64, resolution_ms: Option<i64>) -> Result<FetchResult>;
    /// The expression's own value at each step (quantiles: never re-aggregated).
    async fn fetch_values(&self, expr: &str, rng: TimeRange, step_ms: i64) -> Result<FetchResult>;
    async fn fetch_histogram(&self, selector: &str, by: &[String], rng: TimeRange, step_ms: i64) -> Result<DistResult>;
    async fn probe(&self) -> Result<Value>;
    async fn discover(&self) -> Result<Discovery>;
    async fn scrape_interval(&self, selector: &str, at_ms: Option<i64>) -> Result<Option<i64>>;

    /// `resolution_info()`: the resolution in use and where it came from.
    fn resolution_info(&self) -> Value;
    /// `configured` | `learned` | `assumed`, for the adapters that learn one (PromQL).
    /// Whether `learn_resolution` measures anything (the Python `getattr(src, "learn_resolution")`).
    fn can_learn_resolution(&self) -> bool {
        false
    }

    /// Measure the scrape spacing (best effort: failures leave the resolution as it was) and
    /// return `resolution_info()`.
    async fn learn_resolution(&self, _candidates: &[String]) -> Value {
        self.resolution_info()
    }

    fn resolution_origin(&self) -> Option<String> {
        None
    }

    /// Release what the adapter holds (token providers).
    async fn close(&self) {}

    fn as_any(&self) -> &dyn Any;
}

pub type SourceRef = Arc<dyn Source>;
