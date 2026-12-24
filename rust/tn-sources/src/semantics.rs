//! Per-backend missing-data semantics (port of `sources/semantics.py`; evidence in
//! docs/data-source-quirks.md). Pure data: what each metrics backend does at the edges of its
//! data. Every property is a [`Fact`] that says how well it is established; consumers must not
//! trust a property below VERIFIED to produce `ok`.

use std::sync::OnceLock;

use regex::RegexBuilder;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Verified,
    Documented,
    Unknown,
}

impl Status {
    pub fn as_str(&self) -> &'static str {
        match self {
            Status::Verified => "verified",
            Status::Documented => "documented",
            Status::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fact<T> {
    pub value: T,
    pub status: Status,
    pub evidence: Vec<String>,
}

impl<T> Fact<T> {
    pub fn trusted(&self) -> bool {
        self.status == Status::Verified
    }
}

fn verified<T>(value: T, fixtures: &[&str]) -> Fact<T> {
    Fact {
        value,
        status: Status::Verified,
        evidence: fixtures.iter().map(|s| s.to_string()).collect(),
    }
}

fn documented<T>(value: T, urls: &[&str]) -> Fact<T> {
    Fact {
        value,
        status: Status::Documented,
        evidence: urls.iter().map(|s| s.to_string()).collect(),
    }
}

fn unknown<T>(value: T) -> Fact<T> {
    Fact {
        value,
        status: Status::Unknown,
        evidence: vec![],
    }
}

/// How far an instant selector evaluation reaches back for a sample (filling gaps).
#[derive(Clone, Debug, PartialEq)]
pub struct GapFill {
    /// "fixed" | "adaptive"
    pub kind: &'static str,
    /// fixed: the lookback delta; adaptive: None
    pub max_ms: Option<i64>,
    /// a gap of exactly `max_ms` is NOT filled (window is left-open)
    pub exclusive: bool,
}

/// A downsampled resolution tier served by the same endpoint.
#[derive(Clone, Debug, PartialEq)]
pub struct Tier {
    pub resolution_ms: i64,
    pub request: &'static str,
    pub count_is_downsampled_points: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LimitError {
    /// max_points | max_samples | max_series | range_too_long | timeout
    pub kind: &'static str,
    pub http_status: u16,
    pub pattern: &'static str,
}

impl LimitError {
    pub fn matches(&self, message: &str) -> bool {
        RegexBuilder::new(self.pattern)
            .case_insensitive(true)
            .build()
            .map(|r| r.is_match(message))
            .unwrap_or(false)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MissingDataSemantics {
    pub backend: &'static str,
    pub gap_fill: Fact<GapFill>,
    pub window_left_open: Fact<bool>,
    /// "absent" | "zero"
    pub empty_window: Fact<&'static str>,
    pub subquery_fills_gaps: Fact<bool>,
    pub stale_marker_on_scrape_failure: Fact<bool>,
    pub push_stale_markers: Fact<bool>,
    pub stale_marker_visible: Fact<bool>,
    /// "extrapolate" | "previous_sample"
    pub rate_edge: Fact<&'static str>,
    pub post_gap_increase_spike: Fact<bool>,
    pub rate_needs_two_samples_in_window: Fact<bool>,
    pub reset_visible_in_step_window: Fact<bool>,
    pub tiers: Fact<Vec<Tier>>,
    pub resolution_reported: Fact<bool>,
    pub partial_response_signal: Fact<Option<&'static str>>,
    pub dedup_hides_replica_gaps: Fact<bool>,
    /// "empty" | "error"
    pub retention_edge: Fact<&'static str>,
    /// "dropped" | "accepted"
    pub out_of_order_write: Fact<&'static str>,
    pub limit_errors: Fact<Vec<LimitError>>,
    pub notes: Vec<&'static str>,
}

impl MissingDataSemantics {
    /// (name, trusted) of every fact, in declaration order.
    pub fn facts(&self) -> Vec<(&'static str, bool)> {
        vec![
            ("gap_fill", self.gap_fill.trusted()),
            ("window_left_open", self.window_left_open.trusted()),
            ("empty_window", self.empty_window.trusted()),
            ("subquery_fills_gaps", self.subquery_fills_gaps.trusted()),
            (
                "stale_marker_on_scrape_failure",
                self.stale_marker_on_scrape_failure.trusted(),
            ),
            ("push_stale_markers", self.push_stale_markers.trusted()),
            ("stale_marker_visible", self.stale_marker_visible.trusted()),
            ("rate_edge", self.rate_edge.trusted()),
            ("post_gap_increase_spike", self.post_gap_increase_spike.trusted()),
            (
                "rate_needs_two_samples_in_window",
                self.rate_needs_two_samples_in_window.trusted(),
            ),
            (
                "reset_visible_in_step_window",
                self.reset_visible_in_step_window.trusted(),
            ),
            ("tiers", self.tiers.trusted()),
            ("resolution_reported", self.resolution_reported.trusted()),
            ("partial_response_signal", self.partial_response_signal.trusted()),
            ("dedup_hides_replica_gaps", self.dedup_hides_replica_gaps.trusted()),
            ("retention_edge", self.retention_edge.trusted()),
            ("out_of_order_write", self.out_of_order_write.trusted()),
            ("limit_errors", self.limit_errors.trusted()),
        ]
    }

    /// The fixed lookback that tells a stale-ended series from a lingering one, or None when the
    /// backend cannot say.
    pub fn stale_end_lookback(&self) -> Option<&GapFill> {
        let gap = &self.gap_fill.value;
        if gap.kind == "fixed"
            && gap.max_ms.is_some()
            && self.stale_marker_on_scrape_failure.value
            && !self.push_stale_markers.value
        {
            return Some(gap);
        }
        None
    }

    pub fn unverified(&self) -> Vec<&'static str> {
        self.facts().into_iter().filter(|(_, t)| !t).map(|(k, _)| k).collect()
    }

    /// One line per property for the source card / provenance footer.
    pub fn summary(&self) -> Vec<String> {
        let g = &self.gap_fill.value;
        let fill = match (g.kind, g.max_ms) {
            ("fixed", Some(m)) if m != 0 => format!("fills gaps up to {}s", m / 1000),
            _ => "fills gaps up to about one series interval".to_string(),
        };
        let edge = if self.rate_edge.value == "extrapolate" {
            "rate/increase extrapolate to query-window edges"
        } else if self.post_gap_increase_spike.value {
            "increase/delta/idelta use the previous sample (post-gap spike)"
        } else {
            "rate/increase use the previous sample"
        };
        let mut lines = vec![
            format!(
                "{}: raw selector {fill}; range functions (*_over_time) never fill",
                self.backend
            ),
            edge.to_string(),
            if self.stale_marker_on_scrape_failure.value {
                "scrape failures end series at once"
            } else {
                "no staleness markers"
            }
            .to_string(),
        ];
        if !self.push_stale_markers.value {
            lines.push("pushed (OTLP/remote-write) series linger for the fill window after a stop".into());
        }
        if !self.tiers.value.is_empty() {
            lines.push(format!(
                "downsampled tiers: {}",
                self.tiers
                    .value
                    .iter()
                    .map(|t| format!("{}m", t.resolution_ms / 60000))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let bad = self.unverified();
        if !bad.is_empty() {
            lines.push(format!("unverified: {}", bad.join(", ")));
        }
        lines
    }
}

/// What an Elasticsearch/OpenSearch source does at its data edges.
#[derive(Clone, Debug, PartialEq)]
pub struct ElasticsearchMissingDataSemantics {
    pub backend: &'static str,
    pub retention_edge: Fact<&'static str>,
    pub empty_window: Fact<&'static str>,
    pub settling: Fact<&'static str>,
    pub partial_response_signal: Fact<&'static str>,
    pub notes: Vec<&'static str>,
}

impl ElasticsearchMissingDataSemantics {
    pub fn unverified(&self) -> Vec<&'static str> {
        [
            ("retention_edge", self.retention_edge.trusted()),
            ("empty_window", self.empty_window.trusted()),
            ("settling", self.settling.trusted()),
            ("partial_response_signal", self.partial_response_signal.trusted()),
        ]
        .into_iter()
        .filter(|(_, t)| !t)
        .map(|(k, _)| k)
        .collect()
    }
}

const P: &str = "missing-data/prometheus";
const V: &str = "missing-data/victoriametrics";
const T: &str = "missing-data/thanos";
const M: &str = "missing-data/mimir";
const DOC_PROM_API: &str = "https://prometheus.io/docs/prometheus/latest/querying/api/#format-overview";
const DOC_PROM_STALE: &str = "https://prometheus.io/docs/prometheus/latest/querying/basics/#staleness";
const DOC_PROM_LEFT_OPEN: &str = "https://prometheus.io/docs/prometheus/latest/migration/#range-selectors-and-lookback-exclude-samples-coinciding-with-the-left-boundary";
const DOC_THANOS_PARTIAL: &str = "https://thanos.io/tip/components/query.md/#partial-response";
const DOC_MIMIR_LIMITS: &str = "https://grafana.com/docs/mimir/latest/references/http-api/#error-codes  (err-mimir-max-series-per-query, err-mimir-max-query-length)";
const DOC_MIMIR_OOO: &str = "https://grafana.com/docs/mimir/latest/configure/configure-out-of-order-samples-ingestion/";

fn ev(prefix: &str, ids: &[&str]) -> Vec<String> {
    ids.iter().map(|i| format!("{prefix}/{i}")).collect()
}

fn v_fact<T>(value: T, prefix: &str, ids: &[&str]) -> Fact<T> {
    Fact {
        value,
        status: Status::Verified,
        evidence: ev(prefix, ids),
    }
}

fn prom_limits() -> Vec<LimitError> {
    vec![
        LimitError {
            kind: "max_points",
            http_status: 400,
            pattern: r"exceeded maximum resolution of [\d,]+ points per timeseries",
        },
        LimitError {
            kind: "max_samples",
            http_status: 422,
            pattern: r"too many samples into memory",
        },
    ]
}

fn mimir_limits() -> Vec<LimitError> {
    vec![
        prom_limits()[0].clone(),
        LimitError {
            kind: "max_series",
            http_status: 422,
            pattern: r"err-mimir-max-(series|chunks)-per-query|maximum number of (series|chunks)",
        },
        LimitError {
            kind: "range_too_long",
            http_status: 422,
            pattern: r"err-mimir-max-query-length|query time range exceeds the limit",
        },
    ]
}

fn vm_limits() -> Vec<LimitError> {
    vec![
        LimitError {
            kind: "max_points",
            http_status: 422,
            pattern: r"too many points for the given start",
        },
        LimitError {
            kind: "max_series",
            http_status: 422,
            pattern: r"number of matching timeseries exceeds",
        },
        LimitError {
            kind: "max_samples",
            http_status: 422,
            pattern: r"search\.maxSamplesPerQuery|too many samples",
        },
    ]
}

fn fixed(ms: i64) -> GapFill {
    GapFill {
        kind: "fixed",
        max_ms: Some(ms),
        exclusive: true,
    }
}

fn prometheus() -> MissingDataSemantics {
    MissingDataSemantics {
        backend: "prometheus",
        gap_fill: v_fact(
            fixed(300_000),
            P,
            &[
                "prom__gapfill_i15_raw",
                "prom__gapfill_i15_samples",
                "prom__gapfill_i60_raw",
                "prom__gapfill_i60_samples",
            ],
        ),
        window_left_open: v_fact(true, P, &["prom__count_w15"]),
        empty_window: v_fact("absent", P, &["prom__count_selector_w60"]),
        subquery_fills_gaps: v_fact(true, P, &["prom__count_subquery_w60", "prom__count_selector_w60"]),
        stale_marker_on_scrape_failure: v_fact(true, P, &["prom__scrape_gauge_raw", "prom__scrape_up"]),
        push_stale_markers: v_fact(false, P, &["prom__scrape_rw_gauge_raw"]),
        stale_marker_visible: v_fact(false, P, &["prom__scrape_gauge_samples"]),
        rate_edge: v_fact("extrapolate", P, &["prom__increase_w300", "prom__increase_w30"]),
        post_gap_increase_spike: v_fact(false, P, &["prom__increase_w15", "prom__increase_w60"]),
        rate_needs_two_samples_in_window: v_fact(true, P, &["prom__increase_w15", "prom__rate_w15"]),
        reset_visible_in_step_window: v_fact(false, P, &["prom__resets_w15", "prom__resets_w30"]),
        tiers: documented(vec![], &[DOC_PROM_STALE]),
        resolution_reported: documented(false, &[DOC_PROM_API]),
        partial_response_signal: documented(Some("warnings"), &[DOC_PROM_API]),
        dedup_hides_replica_gaps: documented(false, &[DOC_PROM_STALE]),
        retention_edge: v_fact("empty", P, &["prometheus-demo__retention_edge"]),
        out_of_order_write: v_fact("dropped", P, &["prom__ooo_write"]),
        limit_errors: v_fact(
            prom_limits(),
            P,
            &["prom__limit_points", "prom-limits__limit_max_samples"],
        ),
        notes: vec![
            "Prometheus 3.x: query windows and lookback are left-open, so a gap of exactly 5 m is not filled",
            "a reset between the last sample of one query bucket and the first of the next is invisible to resets(x[step]); use a query window wider than the step to see it",
        ],
    }
}

fn thanos() -> MissingDataSemantics {
    MissingDataSemantics {
        backend: "thanos",
        gap_fill: v_fact(
            GapFill {
                kind: "fixed",
                max_ms: Some(300_000),
                exclusive: false,
            },
            T,
            &["cern-eos__eos_ended_samples", "cern-eos__eos_ended_raw"],
        ),
        window_left_open: unknown(true),
        empty_window: documented("absent", &[DOC_PROM_STALE]),
        subquery_fills_gaps: documented(true, &[DOC_PROM_STALE]),
        stale_marker_on_scrape_failure: v_fact(
            true,
            T,
            &["wikimedia-raw__wm_ended_samples", "wikimedia-raw__wm_ended_raw"],
        ),
        push_stale_markers: unknown(false),
        stale_marker_visible: v_fact(false, T, &["wikimedia-raw__wm_ended_samples"]),
        rate_edge: v_fact(
            "extrapolate",
            T,
            &[
                "wikimedia-raw__engine_samples",
                "wikimedia-raw__engine_increase_2m",
                "cern-eos__engine_samples",
                "cern-eos__engine_increase_2m",
            ],
        ),
        post_gap_increase_spike: documented(false, &[DOC_PROM_STALE]),
        rate_needs_two_samples_in_window: v_fact(
            true,
            T,
            &["wikimedia-raw__engine_count_30s", "wikimedia-raw__engine_increase_30s"],
        ),
        reset_visible_in_step_window: documented(false, &[DOC_PROM_STALE]),
        tiers: v_fact(
            vec![
                Tier {
                    resolution_ms: 300_000,
                    request: "max_source_resolution=5m",
                    count_is_downsampled_points: true,
                },
                Tier {
                    resolution_ms: 3_600_000,
                    request: "max_source_resolution=1h",
                    count_is_downsampled_points: true,
                },
            ],
            T,
            &[
                "wikimedia-1h__wikimedia-1h_samples_res5m",
                "wikimedia-1h__wikimedia-1h_samples_res1h",
                "wikimedia-1h__wikimedia-1h_count_over_time_res5m",
                "wikimedia-1h__wikimedia-1h_count_over_time_res1h",
            ],
        ),
        resolution_reported: v_fact(false, T, &["wikimedia-1h__wikimedia-1h_count_over_time_res5m"]),
        partial_response_signal: documented(Some("warnings"), &[DOC_THANOS_PARTIAL]),
        dedup_hides_replica_gaps: v_fact(true, T, &["wikimedia-raw__dedup_on", "wikimedia-raw__dedup_off"]),
        retention_edge: v_fact("empty", T, &["wikimedia-raw__retention_edge"]),
        out_of_order_write: unknown("dropped"),
        limit_errors: v_fact(
            prom_limits()[..1].to_vec(),
            T,
            &["wikimedia-raw__step_limit_over", "cern-eos__step_limit_over"],
        ),
        notes: vec![
            "a downsample datasource still serves raw data unless max_source_resolution is sent",
            "count_over_time on a tier counts downsampled points (12 per 1 h on 5 m), not raw samples",
            "min/max/avg from a tier differ from raw at window edges",
            "limit errors arrive as text/plain on some proxies (Wikimedia), JSON on others (CERN)",
            "/metadata returns a different subset per call",
        ],
    }
}

fn mimir() -> MissingDataSemantics {
    MissingDataSemantics {
        backend: "mimir",
        gap_fill: v_fact(
            fixed(300_000),
            M,
            &[
                "grafana-play__play_otlp_ended_samples",
                "grafana-play__play_otlp_ended_raw",
            ],
        ),
        window_left_open: documented(true, &[DOC_PROM_LEFT_OPEN]),
        empty_window: documented("absent", &[DOC_PROM_STALE]),
        subquery_fills_gaps: documented(true, &[DOC_PROM_STALE]),
        stale_marker_on_scrape_failure: v_fact(
            true,
            M,
            &[
                "grafana-play__grafana-play_scrape_ended_samples",
                "grafana-play__grafana-play_scrape_ended_raw",
            ],
        ),
        push_stale_markers: v_fact(
            false,
            M,
            &[
                "grafana-play__play_otlp_ended_samples",
                "grafana-play__play_otlp_ended_raw",
            ],
        ),
        stale_marker_visible: documented(false, &[DOC_PROM_STALE]),
        rate_edge: v_fact(
            "extrapolate",
            M,
            &[
                "grafana-play__engine_samples",
                "grafana-play__engine_increase_2m",
                "cern-openstack__engine_samples",
                "cern-openstack__engine_increase_2m",
            ],
        ),
        post_gap_increase_spike: documented(false, &[DOC_PROM_STALE]),
        rate_needs_two_samples_in_window: v_fact(
            true,
            M,
            &["grafana-play__engine_count_30s", "grafana-play__engine_increase_30s"],
        ),
        reset_visible_in_step_window: documented(false, &[DOC_PROM_STALE]),
        tiers: documented(vec![], &[DOC_MIMIR_LIMITS]),
        resolution_reported: documented(false, &[DOC_MIMIR_LIMITS]),
        partial_response_signal: documented(Some("warnings"), &[DOC_PROM_API]),
        dedup_hides_replica_gaps: documented(
            true,
            &["https://grafana.com/docs/mimir/latest/configure/configure-high-availability-deduplication/"],
        ),
        retention_edge: v_fact(
            "empty",
            M,
            &["grafana-play__retention_edge", "cern-openstack__retention_edge"],
        ),
        out_of_order_write: documented("dropped", &[DOC_MIMIR_OOO]),
        limit_errors: v_fact(
            mimir_limits(),
            M,
            &["grafana-play__step_limit_over", "cern-openstack__step_limit_over"],
        ),
        notes: vec![
            "only the max-points limit was reproduced; series/chunks/length patterns are from docs",
            "no seam at query-frontend split boundaries for step-aligned queries",
        ],
    }
}

fn victoriametrics() -> MissingDataSemantics {
    MissingDataSemantics {
        backend: "victoriametrics",
        gap_fill: v_fact(
            GapFill {
                kind: "adaptive",
                max_ms: None,
                exclusive: true,
            },
            V,
            &[
                "vm__gapfill_i15_raw",
                "vm__gapfill_i15_samples",
                "vm__gapfill_i60_raw",
                "vm__gapfill_i60_samples",
                "vm__gapfill_i60_step10",
                "vm__gapfill_i60_step30",
                "vm__gapfill_i60_step60",
            ],
        ),
        window_left_open: v_fact(true, V, &["vm__count_w15"]),
        empty_window: v_fact("absent", V, &["vm__count_selector_w60", "vm__rollup_w60"]),
        subquery_fills_gaps: v_fact(true, V, &["vm__count_subquery_w60", "vm__count_selector_w60"]),
        stale_marker_on_scrape_failure: v_fact(true, V, &["vm__scrape_gauge_raw", "vm__scrape_up"]),
        push_stale_markers: v_fact(false, V, &["vm__scrape_rw_gauge_raw"]),
        stale_marker_visible: v_fact(true, V, &["vm__scrape_gauge_samples"]),
        rate_edge: v_fact("previous_sample", V, &["vm__increase_w300", "vm__increase_w15"]),
        post_gap_increase_spike: v_fact(
            true,
            V,
            &[
                "vm__increase_w15",
                "vm__increase_w60",
                "vm__increase_w300",
                "vm__pg_counter_delta_w75",
                "vm__pg_counter_idelta_w15",
                "vm__pg_counter_increase_pure_w75",
                "vm__pg_gauge_delta_w75",
            ],
        ),
        rate_needs_two_samples_in_window: v_fact(false, V, &["vm__increase_w15"]),
        reset_visible_in_step_window: v_fact(true, V, &["vm__resets_w15", "vm__resets_w30"]),
        tiers: documented(
            vec![],
            &["https://docs.victoriametrics.com/#downsampling  (enterprise only)"],
        ),
        resolution_reported: documented(false, &["https://docs.victoriametrics.com/#downsampling"]),
        partial_response_signal: v_fact(
            Some("isPartial"),
            V,
            &["vm-playground__shape_range", "percona-pmm__shape_range"],
        ),
        dedup_hides_replica_gaps: unknown(false),
        retention_edge: v_fact(
            "empty",
            V,
            &["percona-pmm__retention_edge", "vm-limits__retention_write"],
        ),
        out_of_order_write: v_fact("accepted", V, &["vm__ooo_write"]),
        limit_errors: v_fact(
            vm_limits(),
            V,
            &[
                "vm-limits__limit_points",
                "vm-limits__limit_series",
                "vm__limit_points_default",
            ],
        ),
        notes: vec![
            "gap fill window is roughly one detected series interval (15 s series: ~22 s, 60 s: ~66 s)",
            "increase() inside a gap returns 0 for the first steps, then absent; the first step after the gap carries the whole gap's increase",
            "samples older than -retentionPeriod are dropped silently (204) and counted in vm_rows_ignored_total",
            "duplicate timestamps are stored twice; reads pick one",
            "raw range vectors (x[w]) contain NaN staleness markers: scrape_interval() sees them",
            "single node: no isPartial field; cluster (select/N): isPartial true when a node is down",
        ],
    }
}

const ES_TEST: &str = "tests/integration/test_es_missing_data.py";

pub fn elasticsearch() -> &'static ElasticsearchMissingDataSemantics {
    static S: OnceLock<ElasticsearchMissingDataSemantics> = OnceLock::new();
    S.get_or_init(|| ElasticsearchMissingDataSemantics {
        backend: "elasticsearch",
        retention_edge: Fact {
            value: "empty",
            status: Status::Verified,
            evidence: vec![format!("{ES_TEST}::test_retention_edge_is_empty_not_error")],
        },
        empty_window: verified(
            "zero_or_absent_by_form",
            &[
                "tests/integration/test_es_containers.py::test_rate_is_documents_per_second_with_an_interior_zero",
                "tests/integration/test_es_containers.py::test_stats_is_the_mean_latency_with_its_count",
            ],
        ),
        settling: Fact {
            value: "refresh_interval_unobserved",
            status: Status::Verified,
            evidence: vec![format!("{ES_TEST}::test_document_is_invisible_until_the_next_refresh")],
        },
        partial_response_signal: documented(
            "shards_failed_or_timed_out",
            &["https://www.elastic.co/guide/en/elasticsearch/reference/current/search-search.html"],
        ),
        notes: vec![
            "reproduced against Elasticsearch 8.15.3 and OpenSearch 2.17.1 single-node test clusters; both speak the same search API so one profile serves both flavors",
            "a healthy single-node test cluster cannot be made to fail a shard or time out on demand without destructive fault injection, so partial_response_signal's field shapes are confirmed live but an actual partial response was not reproduced here",
        ],
    })
}

/// The PromQL profiles, in Python's `PROFILES` order.
pub fn profiles() -> &'static [MissingDataSemantics] {
    static S: OnceLock<Vec<MissingDataSemantics>> = OnceLock::new();
    S.get_or_init(|| vec![prometheus(), thanos(), mimir(), victoriametrics()])
}

/// Profile of a registered backend; without one, the flavor's own engine.
pub fn semantics_for(backend: Option<&str>, flavor: &str) -> &'static MissingDataSemantics {
    let want = backend.unwrap_or(if flavor == "victoriametrics" {
        "victoriametrics"
    } else {
        "prometheus"
    });
    profiles().iter().find(|p| p.backend == want).unwrap_or(&profiles()[0])
}

/// Limit kind if `message` is a known server-side query limit (any backend), else None.
pub fn classify_limit_error(message: &str) -> Option<&'static str> {
    for p in profiles() {
        for e in &p.limit_errors.value {
            if e.matches(message) {
                return Some(e.kind);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_answer_as_python() {
        assert!(semantics_for(None, "prometheus").stale_end_lookback().is_some());
        assert!(semantics_for(None, "victoriametrics").stale_end_lookback().is_none());
        assert!(semantics_for(None, "victoriametrics").post_gap_increase_spike.value);
        assert_eq!(
            classify_limit_error("err-mimir-max-query-length: too long"),
            Some("range_too_long")
        );
        assert_eq!(
            classify_limit_error("Too Many Samples into memory"),
            Some("max_samples")
        );
        assert_eq!(classify_limit_error("syntax error"), None);
        assert_eq!(
            semantics_for(Some("thanos"), "prometheus").unverified(),
            vec![
                "window_left_open",
                "empty_window",
                "subquery_fills_gaps",
                "push_stale_markers",
                "post_gap_increase_spike",
                "reset_visible_in_step_window",
                "partial_response_signal",
                "out_of_order_write"
            ]
        );
    }
}
