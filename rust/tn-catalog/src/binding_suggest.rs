//! Binding proposals (port of `catalog/binding_suggest.py`, bead czt.1): which catalogued metrics
//! fill the roles of a littles_law / RED / USE model, so Claude can confirm one with
//! `catalog_bind` instead of hand-assembling it.
//!
//! Pure and deterministic: the input is what the catalog already knows about a source (metric
//! names, resolved type/unit/role/histogram_family fields, relations, existing bindings). Nothing
//! is queried from the source, so label names are *conventions*, never verified: every suggestion
//! carries them as hints (`join_on`) and says so.
//!
//! A `Scope` is one instrumentation family that identifies one entity per label value (OTel HTTP
//! server -> a service, node_exporter CPU -> an instance, ...). It declares *signals*
//! (request_rate, request_latency, in_flight, utilization, ...) as ranked `Rule`s; each binding
//! kind maps its roles onto signals. Fixed scopes know exact names (knowledge packs); generic
//! scopes group `<prefix>_requests_total`-style names by prefix.
//!
//! Every pattern is a Python `re.fullmatch` pattern without lookaround; the regex crate's
//! leftmost-first semantics give the same `p` group (the lazy `.+?` of `_STEM`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::models::native_family;
use crate::pyx::{dumps, repr_list, repr_sorted, repr_str};
use crate::relations::{BINDING_ROLES, ResolvedBinding, ResolvedRelation, binding_roles, suggestion};
use crate::{CatalogEntry, CatalogError, Result};

/// a role is never reported above this: nothing here has looked at the data
pub const MAX_CONFIDENCE: f64 = 0.9;
/// penalty when the catalog does not know the metric's type (a pack/metadata claim would)
pub const UNKNOWN_TYPE_PENALTY: f64 = 0.15;
/// penalty when a capacity metric the expression divides by is not in the catalog
pub const MISSING_NEED_PENALTY: f64 = 0.15;
pub const RELATION_BOOST: f64 = 0.05;
pub const ROLE_CLAIM_BOOST: f64 = 0.05;
pub const MIN_FILLED: usize = 2;

const HIST: &[&str] = &["histogram"];
const COUNTER: &[&str] = &["counter"];
const GAUGE: &[&str] = &["gauge"];
const SUMMARY: &[&str] = &["summary"];

/// One way a metric can carry a signal. `pattern` fullmatches the metric name; a `p` group is the
/// entity prefix of a generic scope. `{m}` in `expr` is the metric name.
#[derive(Clone, Debug)]
pub struct Rule {
    pub pattern: String,
    re: Regex,
    pub types: &'static [&'static str],
    pub confidence: f64,
    /// counter_rate | histogram_count | histogram | label_split | gauge | ratio | summary | es_*
    pub form: &'static str,
    pub expr: String,
    /// pack: a known exact name; naming: a generic convention
    pub basis: &'static str,
    pub note: Option<String>,
    pub needs: Vec<&'static str>,
    /// expected catalog `role` claim (pack vocabulary) that corroborates the match
    pub role_claim: Option<&'static str>,
    /// the unit the name implies, reported when the catalog has no resolved unit of its own
    pub unit: Option<&'static str>,
}

fn r(
    pattern: impl Into<String>,
    types: &'static [&'static str],
    conf: f64,
    form: &'static str,
    expr: impl Into<String>,
) -> Rule {
    let pattern = pattern.into();
    let re = Regex::new(&format!("^(?:{pattern})$")).expect("static binding rule pattern");
    Rule {
        pattern,
        re,
        types,
        confidence: conf,
        form,
        expr: expr.into(),
        basis: "pack",
        note: None,
        needs: Vec::new(),
        role_claim: None,
        unit: None,
    }
}

impl Rule {
    fn note(mut self, n: impl Into<String>) -> Rule {
        self.note = Some(n.into());
        self
    }
    fn needs(mut self, n: &[&'static str]) -> Rule {
        self.needs = n.to_vec();
        self
    }
    fn role(mut self, r: &'static str) -> Rule {
        self.role_claim = Some(r);
        self
    }
    fn unit(mut self, u: &'static str) -> Rule {
        self.unit = Some(u);
        self
    }
    fn naming(mut self) -> Rule {
        self.basis = "naming";
        self
    }
}

type Signals = Vec<(&'static str, Vec<Rule>)>;

#[derive(Clone, Debug)]
pub struct Scope {
    pub id: &'static str,
    pub label: &'static str,
    /// default binding key (the entity kind), overridable by the caller
    pub key: &'static str,
    pub join_on: Vec<&'static str>,
    signals: Signals,
    pub kinds: &'static [&'static str],
    pub generic: bool,
    pub caveat: Option<&'static str>,
}

impl Scope {
    fn new(
        id: &'static str,
        label: &'static str,
        key: &'static str,
        join_on: &[&'static str],
        signals: Signals,
        kinds: &'static [&'static str],
    ) -> Scope {
        Scope {
            id,
            label,
            key,
            join_on: join_on.to_vec(),
            signals,
            kinds,
            generic: false,
            caveat: None,
        }
    }
    fn caveat(mut self, c: &'static str) -> Scope {
        self.caveat = Some(c);
        self
    }
    fn signal(&self, name: &str) -> Option<&[Rule]> {
        self.signals.iter().find(|(s, _)| *s == name).map(|(_, r)| r.as_slice())
    }
}

fn exact(names: &[&str]) -> String {
    names.iter().map(|n| regex::escape(n)).collect::<Vec<_>>().join("|")
}

/// role -> signal per binding kind (USE roles are signals themselves)
pub const KIND_SIGNALS: [(&str, [(&str, &str); 3]); 3] = [
    (
        "RED",
        [
            ("rate", "request_rate"),
            ("errors", "request_errors"),
            ("duration", "request_latency"),
        ],
    ),
    (
        "littles_law",
        [
            ("arrival_rate", "request_rate"),
            ("latency", "request_latency"),
            ("concurrency", "in_flight"),
        ],
    ),
    (
        "USE",
        [
            ("utilization", "utilization"),
            ("saturation", "saturation"),
            ("errors", "errors"),
        ],
    ),
];

fn kind_signals(kind: &str) -> &'static [(&'static str, &'static str); 3] {
    &KIND_SIGNALS.iter().find(|(k, _)| *k == kind).expect("known kind").1
}

const LABEL_UNVERIFIED: &str = "label names are conventions; check the series' labels before using the expr";

fn otel_http_rules() -> Signals {
    let svc = "service_name";
    let count = format!("sum by ({svc}) (rate({{m}}_count[5m]))");
    vec![
        (
            "request_rate",
            vec![
                r(
                    exact(&["http_server_requests_total"]),
                    COUNTER,
                    0.8,
                    "counter_rate",
                    format!("sum by ({svc}) (rate({{m}}[5m]))"),
                ),
                r(
                    exact(&["http_server_request_duration_seconds"]),
                    HIST,
                    0.75,
                    "histogram_count",
                    &count,
                )
                .note("rate of the histogram's observation count"),
                r(
                    exact(&["http_server_duration_seconds", "http_server_duration_milliseconds"]),
                    HIST,
                    0.6,
                    "histogram_count",
                    &count,
                )
                .note("pre-stable semconv name"),
            ],
        ),
        (
            "request_errors",
            vec![
                r(
                    exact(&["http_server_requests_total"]),
                    COUNTER,
                    0.5,
                    "label_split",
                    format!("sum by ({svc}) (rate({{m}}{{http_response_status_code=~\"5..\"}}[5m]))"),
                )
                .note(LABEL_UNVERIFIED),
                r(
                    exact(&["http_server_request_duration_seconds"]),
                    HIST,
                    0.45,
                    "label_split",
                    format!("sum by ({svc}) (rate({{m}}_count{{http_response_status_code=~\"5..\"}}[5m]))"),
                )
                .note(format!(
                    "{LABEL_UNVERIFIED}; errors are 5xx by the semconv status label"
                )),
            ],
        ),
        (
            "request_latency",
            vec![
                r(
                    exact(&["http_server_request_duration_seconds"]),
                    HIST,
                    0.9,
                    "histogram",
                    "histogram",
                )
                .role("latency"),
                r(
                    exact(&["http_server_duration_seconds"]),
                    HIST,
                    0.7,
                    "histogram",
                    "histogram",
                )
                .note("pre-stable semconv name"),
                r(
                    exact(&["http_server_duration_milliseconds"]),
                    HIST,
                    0.65,
                    "histogram",
                    "histogram",
                )
                .note("unit is milliseconds, not seconds"),
            ],
        ),
        (
            "in_flight",
            vec![
                r(
                    exact(&["http_server_active_requests"]),
                    GAUGE,
                    0.85,
                    "gauge",
                    format!("sum by ({svc}) ({{m}})"),
                )
                .note("semconv UpDownCounter: requests in flight"),
            ],
        ),
    ]
}

fn otel_rpc_rules() -> Signals {
    let svc = "service_name";
    let count = format!("sum by ({svc}) (rate({{m}}_count[5m]))");
    let errs = format!("sum by ({svc}) (rate({{m}}_count{{rpc_grpc_status_code!=\"0\"}}[5m]))");
    vec![
        (
            "request_rate",
            vec![
                r(
                    exact(&["rpc_server_call_duration_seconds"]),
                    HIST,
                    0.75,
                    "histogram_count",
                    &count,
                )
                .note("rate of the histogram's observation count"),
                r(
                    exact(&["rpc_server_duration_milliseconds"]),
                    HIST,
                    0.6,
                    "histogram_count",
                    &count,
                )
                .note("pre-stable semconv name"),
            ],
        ),
        (
            "request_errors",
            vec![
                r(
                    exact(&["rpc_server_call_duration_seconds"]),
                    HIST,
                    0.5,
                    "label_split",
                    &errs,
                )
                .note(format!(
                    "{LABEL_UNVERIFIED}; gRPC status codes, other RPC systems differ"
                )),
                r(
                    exact(&["rpc_server_duration_milliseconds"]),
                    HIST,
                    0.45,
                    "label_split",
                    &errs,
                )
                .note(LABEL_UNVERIFIED),
            ],
        ),
        (
            "request_latency",
            vec![
                r(
                    exact(&["rpc_server_call_duration_seconds"]),
                    HIST,
                    0.9,
                    "histogram",
                    "histogram",
                )
                .role("latency"),
                r(
                    exact(&["rpc_server_duration_milliseconds"]),
                    HIST,
                    0.65,
                    "histogram",
                    "histogram",
                )
                .note("unit is milliseconds, not seconds"),
            ],
        ),
    ]
}

fn spanmetrics_rules() -> Signals {
    let svc = "service_name";
    let calls = exact(&["traces_spanmetrics_calls_total", "traces_span_metrics_calls_total"]);
    let lat_s = exact(&[
        "traces_spanmetrics_latency", // Tempo metrics-generator
        "traces_spanmetrics_duration_seconds",
        "traces_span_metrics_duration_seconds",
    ]);
    // the OTel Collector spanmetrics connector's default histogram unit is ms: its current
    // namespace (traces.span.metrics, the OTel demo) and Alloy's (traces.spanmetrics)
    let lat_ms = exact(&[
        "traces_span_metrics_duration_milliseconds",
        "traces_spanmetrics_duration_milliseconds",
    ]);
    let rate = format!("sum by ({svc}) (rate({{m}}[5m]))");
    vec![
        (
            "request_rate",
            vec![
                r(&calls, COUNTER, 0.85, "counter_rate", &rate),
                r("calls_total", COUNTER, 0.55, "counter_rate", &rate)
                    .naming()
                    .note("bare span-metrics-connector name: confirm it comes from spans"),
            ],
        ),
        (
            "request_errors",
            vec![
                r(
                    &calls,
                    COUNTER,
                    0.8,
                    "label_split",
                    format!("sum by ({svc}) (rate({{m}}{{status_code=\"STATUS_CODE_ERROR\"}}[5m]))"),
                )
                .note(format!("span status is the error signal; {LABEL_UNVERIFIED}")),
            ],
        ),
        (
            "request_latency",
            vec![
                r(&lat_s, HIST, 0.85, "histogram", "histogram")
                    .role("latency")
                    .unit("s")
                    .note("span duration; on Grafana Play exposed only as a native histogram"),
                r(&lat_ms, HIST, 0.85, "histogram", "histogram")
                    .role("latency")
                    .unit("ms")
                    .note("span duration; unit is milliseconds, not seconds"),
                r("duration_milliseconds", HIST, 0.55, "histogram", "histogram")
                    .naming()
                    .unit("ms")
                    .note(
                        "bare span-metrics-connector name (empty namespace): confirm it comes from spans; unit is \
                         milliseconds",
                    ),
            ],
        ),
    ]
}

/// An Elasticsearch `expr` (sources/esquery.py): the one metric aggregation named `agg_name`,
/// grouped by service.name, under an optional filter `query`; `{m}` is the field name.
fn es_agg(query: Option<Value>, agg_name: &str, agg: Value) -> String {
    let mut doc = Map::new();
    if let Some(q) = query {
        doc.insert("query".into(), q);
    }
    let mut inner = Map::new();
    inner.insert(agg_name.into(), agg);
    doc.insert(
        "aggs".into(),
        json!({"by_service": {"terms": {"field": "service.name"}, "aggs": Value::Object(inner)}}),
    );
    dumps(&Value::Object(doc))
}

fn ecs_rules() -> Signals {
    let dur = exact(&["event.duration"]);
    let rate_expr = es_agg(None, "rate", json!({"value_count": {"field": "{m}"}}));
    let status_err_expr = es_agg(
        Some(json!({"range": {"http.response.status_code": {"gte": 500}}})),
        "n",
        json!({"value_count": {"field": "{m}"}}),
    );
    let latency_expr = es_agg(None, "lat", json!({"stats": {"field": "{m}"}}));
    vec![
        (
            "request_rate",
            vec![
                r(&dur, HIST, 0.75, "es_field_rate", rate_expr)
                    .note("documents per second via value_count, one series per service.name"),
            ],
        ),
        (
            "request_errors",
            vec![r(&dur, HIST, 0.6, "es_label_split", status_err_expr).note(format!(
                "ECS http.response.status_code >= 500 (try event.outcome=\"failure\" instead where there is no HTTP \
                 status code); {LABEL_UNVERIFIED}"
            ))],
        ),
        (
            "request_latency",
            vec![r(&dur, HIST, 0.85, "es_stats", latency_expr).role("latency").note(
                "mean W via stats; quantiles need a percentiles aggregation instead (exactly one percents value, \
                     e.g. {\"percents\": [99]})",
            )],
        ),
    ]
}

const STEM: &str = r"(?:(?P<p>.+?)_)?(?:http_)?";

fn generic_app_rules() -> Signals {
    let s = |p: &str| format!("{STEM}{p}");
    let dur = r"(?:request|response|call|rpc|handler)_(?:duration|latency)_(?:seconds|milliseconds)";
    vec![
        (
            "request_rate",
            vec![
                r(
                    s(r"(?:requests|calls|rpcs|queries)_total"),
                    COUNTER,
                    0.6,
                    "counter_rate",
                    "sum(rate({m}[5m]))",
                )
                .naming(),
                r(s(dur), HIST, 0.5, "histogram_count", "sum(rate({m}_count[5m]))")
                    .naming()
                    .note("rate of the histogram's observation count"),
            ],
        ),
        (
            "request_errors",
            vec![
                r(
                    s(r"(?:request_|response_)?(?:errors|failures|failed_requests|failed)_total"),
                    COUNTER,
                    0.55,
                    "counter_rate",
                    "sum(rate({m}[5m]))",
                )
                .naming(),
                r(
                    s(r"(?:requests|calls|rpcs)_total"),
                    COUNTER,
                    0.4,
                    "label_split",
                    "sum(rate({m}{<status-label>=~\"5..\"}[5m]))",
                )
                .naming()
                .note(
                    "no dedicated error counter: split the request counter by its status label (name unknown to the \
                     catalog)",
                ),
            ],
        ),
        (
            "request_latency",
            vec![
                r(s(dur), HIST, 0.6, "histogram", "histogram").naming(),
                r(s(r"(?:duration|latency)_seconds"), HIST, 0.45, "histogram", "histogram")
                    .naming()
                    .note("generic duration name: confirm it times requests"),
                r(s(dur), SUMMARY, 0.3, "summary", "summary").naming().note(
                    "a summary carries precomputed quantiles: not mergeable across instances and unusable for \
                     Little's law mean latency",
                ),
            ],
        ),
        (
            "in_flight",
            vec![
                r(
                    s(concat!(
                        r"(?:requests_in_flight|requests_inflight|in_flight_requests|",
                        r"inflight_requests|active_requests|requests_active|concurrent_requests|",
                        r"current_requests|requests_current)"
                    )),
                    GAUGE,
                    0.6,
                    "gauge",
                    "sum({m})",
                )
                .naming(),
            ],
        ),
    ]
}

const USE: &[&str] = &["USE"];
const RL: &[&str] = &["RED", "littles_law"];

fn node_rules() -> Vec<Scope> {
    let inst = ["instance"];
    let cpu = vec![
        (
            "utilization",
            vec![
                r(
                    exact(&["node_cpu_seconds_total"]),
                    COUNTER,
                    0.9,
                    "ratio",
                    "1 - avg by (instance) (rate({m}{mode=\"idle\"}[5m]))",
                )
                .note("busy fraction across cores (1 - idle)")
                .role("cpu-time"),
            ],
        ),
        (
            "saturation",
            vec![
                r(
                    exact(&["node_pressure_cpu_waiting_seconds_total"]),
                    COUNTER,
                    0.8,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .note("PSI: share of time tasks waited for CPU"),
                r(
                    exact(&["node_schedstat_waiting_seconds_total"]),
                    COUNTER,
                    0.7,
                    "counter_rate",
                    "sum by (instance) (rate({m}[5m]))",
                )
                .note("run-queue wait seconds per second"),
                r(
                    exact(&["node_load1"]),
                    GAUGE,
                    0.6,
                    "ratio",
                    "node_load1 / count by (instance) (node_cpu_seconds_total{mode=\"idle\"})",
                )
                .needs(&["node_cpu_seconds_total"])
                .note("Linux load also counts tasks blocked on IO: an ambiguous saturation signal")
                .role("saturation"),
                r(
                    exact(&["node_cpu_core_throttles_total", "node_cpu_package_throttles_total"]),
                    COUNTER,
                    0.3,
                    "counter_rate",
                    "sum by (instance) (rate({m}[5m]))",
                )
                .note("thermal throttling: a different saturation mechanism"),
            ],
        ),
    ];
    let mem = vec![
        (
            "utilization",
            vec![
                r(
                    exact(&["node_memory_MemAvailable_bytes"]),
                    GAUGE,
                    0.9,
                    "ratio",
                    "1 - {m} / node_memory_MemTotal_bytes",
                )
                .needs(&["node_memory_MemTotal_bytes"]),
                r(
                    exact(&["node_memory_MemFree_bytes"]),
                    GAUGE,
                    0.4,
                    "ratio",
                    "1 - {m} / node_memory_MemTotal_bytes",
                )
                .needs(&["node_memory_MemTotal_bytes"])
                .note("counts reclaimable cache as used: prefer MemAvailable"),
            ],
        ),
        (
            "saturation",
            vec![
                r(
                    exact(&["node_pressure_memory_waiting_seconds_total"]),
                    COUNTER,
                    0.85,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .note("PSI: share of time tasks waited on memory"),
                r(
                    exact(&["node_vmstat_pswpin", "node_vmstat_pswpout"]),
                    COUNTER,
                    0.65,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .note("swap activity (pages/s)"),
                r(
                    exact(&["node_vmstat_pgmajfault"]),
                    COUNTER,
                    0.5,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .note("major page faults (pages/s)"),
            ],
        ),
        (
            "errors",
            vec![r(
                exact(&["node_vmstat_oom_kill"]),
                COUNTER,
                0.85,
                "counter_rate",
                "rate({m}[5m])",
            )],
        ),
    ];
    let disk = vec![
        (
            "utilization",
            vec![
                r(
                    exact(&["node_disk_io_time_seconds_total"]),
                    COUNTER,
                    0.9,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .note("fraction of time the device was busy; saturates early on parallel (NVMe) devices")
                .role("utilization"),
            ],
        ),
        (
            "saturation",
            vec![
                r(
                    exact(&["node_disk_io_time_weighted_seconds_total"]),
                    COUNTER,
                    0.8,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .note("average queue length")
                .role("saturation"),
                r(exact(&["node_disk_io_now"]), GAUGE, 0.6, "gauge", "{m}").note("instantaneous queue"),
                r(
                    exact(&["node_pressure_io_waiting_seconds_total"]),
                    COUNTER,
                    0.7,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .note("PSI is per host, not per device"),
            ],
        ),
    ];
    let fs = vec![
        (
            "utilization",
            vec![
                r(
                    exact(&["node_filesystem_avail_bytes"]),
                    GAUGE,
                    0.9,
                    "ratio",
                    "1 - {m} / node_filesystem_size_bytes",
                )
                .needs(&["node_filesystem_size_bytes"]),
                r(
                    exact(&["node_filesystem_free_bytes"]),
                    GAUGE,
                    0.5,
                    "ratio",
                    "1 - {m} / node_filesystem_size_bytes",
                )
                .needs(&["node_filesystem_size_bytes"])
                .note("includes root-reserved blocks: avail is what users can use"),
                r(
                    exact(&["node_filesystem_files_free"]),
                    GAUGE,
                    0.45,
                    "ratio",
                    "1 - {m} / node_filesystem_files",
                )
                .needs(&["node_filesystem_files"])
                .note("inode utilization, a different capacity than bytes"),
            ],
        ),
        (
            "errors",
            vec![r(exact(&["node_filesystem_device_error"]), GAUGE, 0.6, "gauge", "{m}")],
        ),
    ];
    let net = vec![
        (
            "utilization",
            vec![
                r(
                    exact(&["node_network_receive_bytes_total"]),
                    COUNTER,
                    0.75,
                    "ratio",
                    "rate({m}[5m]) / node_network_speed_bytes",
                )
                .needs(&["node_network_speed_bytes"])
                .note("receive direction; transmit may saturate first"),
                r(
                    exact(&["node_network_transmit_bytes_total"]),
                    COUNTER,
                    0.7,
                    "ratio",
                    "rate({m}[5m]) / node_network_speed_bytes",
                )
                .needs(&["node_network_speed_bytes"])
                .note("transmit direction"),
            ],
        ),
        (
            "saturation",
            vec![
                r(
                    exact(&["node_network_transmit_drop_total", "node_network_receive_drop_total"]),
                    COUNTER,
                    0.7,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .note("drops are the observable symptom of a full queue/ring"),
                r(
                    exact(&["node_softnet_dropped_total", "node_softnet_times_squeezed_total"]),
                    COUNTER,
                    0.5,
                    "counter_rate",
                    "sum by (instance) (rate({m}[5m]))",
                )
                .note("softirq backlog, per host not per device"),
            ],
        ),
        (
            "errors",
            vec![
                r(
                    exact(&["node_network_receive_errs_total", "node_network_transmit_errs_total"]),
                    COUNTER,
                    0.85,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .role("errors"),
            ],
        ),
    ];
    vec![
        Scope::new("node_cpu", "node_exporter CPU", "node:cpu", &inst, cpu, USE),
        Scope::new("node_memory", "node_exporter memory", "node:memory", &inst, mem, USE),
        Scope::new(
            "node_disk",
            "node_exporter disk",
            "node:disk",
            &["instance", "device"],
            disk,
            USE,
        ),
        Scope::new(
            "node_filesystem",
            "node_exporter filesystem",
            "node:filesystem",
            &["instance", "mountpoint"],
            fs,
            USE,
        ),
        Scope::new(
            "node_network",
            "node_exporter network",
            "node:network",
            &["instance", "device"],
            net,
            USE,
        ),
    ]
}

fn k8s_and_runtime_rules() -> Vec<Scope> {
    let ctr = ["namespace", "pod", "container"];
    let cpu = vec![
        (
            "utilization",
            vec![
                r(
                    exact(&["container_cpu_usage_seconds_total"]),
                    COUNTER,
                    0.85,
                    "ratio",
                    "rate({m}[5m]) / (container_spec_cpu_quota / container_spec_cpu_period)",
                )
                .needs(&["container_spec_cpu_quota", "container_spec_cpu_period"])
                .note("cores used over the CPU limit (no limit: compare with node capacity)"),
            ],
        ),
        (
            "saturation",
            vec![
                r(
                    exact(&["container_cpu_cfs_throttled_periods_total"]),
                    COUNTER,
                    0.9,
                    "ratio",
                    "rate({m}[5m]) / rate(container_cpu_cfs_periods_total[5m])",
                )
                .needs(&["container_cpu_cfs_periods_total"])
                .note("CFS throttling: share of periods in which the container hit its CPU limit"),
                r(
                    exact(&["container_cpu_cfs_throttled_seconds_total"]),
                    COUNTER,
                    0.7,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .note("seconds throttled per second (not normalised by period count)"),
            ],
        ),
    ];
    let lim = "{m} / container_spec_memory_limit_bytes";
    let mem = vec![
        (
            "utilization",
            vec![
                r(exact(&["container_memory_working_set_bytes"]), GAUGE, 0.9, "ratio", lim)
                    .needs(&["container_spec_memory_limit_bytes"])
                    .note("what the kubelet evicts on; a 0 limit means unlimited"),
                r(exact(&["container_memory_usage_bytes"]), GAUGE, 0.5, "ratio", lim)
                    .needs(&["container_spec_memory_limit_bytes"])
                    .note("includes page cache: prefer working_set"),
                r(exact(&["container_memory_rss"]), GAUGE, 0.4, "ratio", lim)
                    .needs(&["container_spec_memory_limit_bytes"])
                    .note("anonymous memory only"),
            ],
        ),
        (
            "errors",
            vec![
                r(
                    exact(&["container_oom_events_total"]),
                    COUNTER,
                    0.85,
                    "counter_rate",
                    "rate({m}[5m])",
                ),
                r(
                    exact(&["container_memory_failcnt", "container_memory_failures_total"]),
                    COUNTER,
                    0.6,
                    "counter_rate",
                    "rate({m}[5m])",
                )
                .note("memory limit hits / allocation failures"),
            ],
        ),
    ];
    let jvm = vec![
        (
            "utilization",
            vec![
                r(
                    exact(&["jvm_memory_used_bytes"]),
                    GAUGE,
                    0.75,
                    "ratio",
                    "sum({m}{jvm_memory_type=\"heap\"}) / sum(jvm_memory_limit_bytes{jvm_memory_type=\"heap\"})",
                )
                .needs(&["jvm_memory_limit_bytes"])
                .note(format!("heap use over the configured maximum; {LABEL_UNVERIFIED}")),
            ],
        ),
        (
            "saturation",
            vec![
                r(
                    exact(&["jvm_gc_duration_seconds"]),
                    HIST,
                    0.7,
                    "ratio",
                    "rate({m}_sum[5m])",
                )
                .note("share of wall time spent in GC (seconds per second)"),
            ],
        ),
    ];
    let go = vec![
        (
            "utilization",
            vec![
                r(
                    exact(&["process_runtime_go_mem_heap_inuse_bytes"]),
                    GAUGE,
                    0.6,
                    "ratio",
                    "{m} / process_runtime_go_mem_heap_sys_bytes",
                )
                .needs(&["process_runtime_go_mem_heap_sys_bytes"])
                .note("heap in use over heap obtained from the OS (the Go runtime has no hard cap)"),
            ],
        ),
        (
            "saturation",
            vec![
                r(
                    exact(&["process_runtime_go_gc_pause_ns_total"]),
                    COUNTER,
                    0.6,
                    "ratio",
                    "rate({m}[5m]) / 1e9",
                )
                .note("unit is nanoseconds: share of time paused for GC"),
            ],
        ),
    ];
    vec![
        Scope::new(
            "k8s_cpu",
            "Kubernetes container CPU",
            "k8s:container-cpu",
            &ctr,
            cpu,
            USE,
        ),
        Scope::new(
            "k8s_memory",
            "Kubernetes container memory",
            "k8s:container-memory",
            &ctr,
            mem,
            USE,
        ),
        Scope::new("jvm_memory", "JVM memory", "jvm:memory", &["service_name"], jvm, USE),
        Scope::new(
            "go_runtime",
            "Go runtime memory",
            "go:runtime",
            &["service_name"],
            go,
            USE,
        ),
    ]
}

/// Every scope, in the order suggestions are assembled.
pub static SCOPES: LazyLock<Vec<Scope>> = LazyLock::new(|| {
    let mut out = vec![
        Scope::new(
            "otel_http",
            "OTel HTTP server",
            "http.server",
            &["service_name"],
            otel_http_rules(),
            RL,
        ),
        Scope::new(
            "otel_rpc",
            "OTel RPC server",
            "rpc.server",
            &["service_name"],
            otel_rpc_rules(),
            RL,
        ),
        Scope::new(
            "spanmetrics",
            "span-metrics (traces_spanmetrics_* / traces_span_metrics_*)",
            "spanmetrics",
            &["service_name"],
            spanmetrics_rules(),
            RL,
        )
        .caveat("derived from spans: counts only sampled traces if the pipeline samples"),
        Scope::new(
            "ecs_http",
            "ECS-conformant access log (Elasticsearch/OpenSearch)",
            "ecs.http",
            &["service.name"],
            ecs_rules(),
            RL,
        )
        .caveat(
            "ECS field semantics are a convention (catalog/packs/ecs.toml), not read from the index mapping; \
             event.duration is a per-document field, not a pre-bucketed histogram, so percentile accuracy depends on \
             the aggregation chosen",
        ),
    ];
    out.extend(node_rules());
    out.extend(k8s_and_runtime_rules());
    let mut app = Scope::new("app", "naming convention", "app", &[], generic_app_rules(), RL);
    app.generic = true;
    out.push(app);
    out
});

#[derive(Clone, Debug)]
struct Meta {
    name: String,
    r#type: Option<String>,
    role: Option<String>,
    native: bool,
    /// the catalog's resolved unit (pack, metadata or name rule)
    unit: Option<String>,
    /// a repo location catalog_context already found for this metric (telemetry-nerd-012)
    citation: Option<String>,
}

/// A `context`-origin claim's citation (any claim, not only the winner), a `code:` one first.
fn citation(e: &CatalogEntry) -> Option<String> {
    let mut fields: Vec<&String> = e.claims.keys().collect();
    fields.sort();
    let cites: Vec<&str> = fields
        .iter()
        .flat_map(|f| e.claims[*f].iter())
        .filter(|c| c.origin == "context")
        .filter_map(|c| c.citation.as_deref().filter(|s| !s.is_empty()))
        .collect();
    cites
        .iter()
        .find(|c| c.starts_with("code:"))
        .or(cites.first())
        .map(|s| s.to_string())
}

fn str_field(e: &CatalogEntry, f: &str) -> Option<String> {
    e.fields.get(f).and_then(|c| c.value.as_str()).map(String::from)
}

fn metas(entries: &[CatalogEntry]) -> BTreeMap<String, Meta> {
    let mut out = BTreeMap::new();
    for e in entries.iter().filter(|e| !e.is_family) {
        let native = e.fields.get("histogram_family").is_some_and(|h| {
            let members: Vec<String> = h
                .value
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            native_family(&members)
        });
        out.insert(
            e.metric.clone(),
            Meta {
                name: e.metric.clone(),
                r#type: str_field(e, "type"),
                role: str_field(e, "role"),
                native,
                unit: str_field(e, "unit"),
                citation: citation(e),
            },
        );
    }
    out
}

/// Python `round(x, 3)`: correctly rounded on the exact binary value, an exact tie to even.
pub fn round3(x: f64) -> f64 {
    let k = x * 2000.0;
    // an exact tie is x = k/2000 with k an odd integer: x*2000 exact (no residual) and odd
    if k.fract() == 0.0 && (k as i64) % 2 != 0 && x.mul_add(2000.0, -k) == 0.0 {
        let lower = (x * 1000.0).floor();
        let n = if (lower as i64) % 2 == 0 { lower } else { lower + 1.0 };
        return format!("{:.3}", n / 1000.0).parse().unwrap_or(x);
    }
    format!("{x:.3}").parse().unwrap_or(x)
}

fn conf(c: &Map<String, Value>) -> f64 {
    c["confidence"].as_f64().unwrap_or(0.0)
}

fn metric(c: &Map<String, Value>) -> &str {
    c["metric"].as_str().unwrap_or("")
}

/// `sort(key=lambda x: (-x["confidence"], x["metric"]))`
fn sort_cands(cs: &mut [Map<String, Value>]) {
    cs.sort_by(|a, b| {
        conf(b)
            .partial_cmp(&conf(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| metric(a).cmp(metric(b)))
    });
}

fn candidate(m: &Meta, rule: &Rule, metas: &BTreeMap<String, Meta>) -> Option<Map<String, Value>> {
    let mut c = rule.confidence;
    let mut caveats: Vec<String> = Vec::new();
    match &m.r#type {
        None => {
            c -= UNKNOWN_TYPE_PENALTY;
            caveats.push("metric type unknown to the catalog".into());
        }
        Some(t) if !rule.types.contains(&t.as_str()) => return None,
        Some(_) => {}
    }
    let missing: Vec<&str> = rule.needs.iter().copied().filter(|n| !metas.contains_key(*n)).collect();
    if !missing.is_empty() {
        c -= MISSING_NEED_PENALTY;
        caveats.push(format!("expr needs {}, not in the catalog", missing.join(", ")));
    }
    if rule.role_claim.is_some() && m.role.as_deref() == rule.role_claim {
        c += ROLE_CLAIM_BOOST;
    }
    let mut template = rule.expr.clone();
    if m.native && template.contains("{m}_count") {
        // native histograms have no _count series
        let simple = "rate({m}_count[5m])";
        if template.contains(simple) {
            template = template.replace(simple, "histogram_count(rate({m}[5m]))");
        } else {
            caveats.push("native histogram: wrap the rate in histogram_count(...), no _count".into());
        }
    }
    let mut expr = template.replace("{m}", &m.name);
    if rule.form == "histogram" {
        let n = &m.name;
        expr = if m.native {
            format!("histogram_avg(rate({n}[5m]))  # mean W; quantiles: histogram_quantile(q, rate({n}[5m]))")
        } else {
            format!(
                "rate({n}_sum[5m]) / rate({n}_count[5m])  # mean W; quantiles: histogram_quantile(q, sum by (le) \
                 (rate({n}_bucket[5m])))"
            )
        };
    }
    let mut out = Map::new();
    out.insert("metric".into(), json!(m.name));
    out.insert("confidence".into(), json!(round3(c.clamp(0.05, MAX_CONFIDENCE))));
    out.insert("basis".into(), json!([rule.basis]));
    out.insert("form".into(), json!(rule.form));
    out.insert("expr".into(), json!(expr));
    if let Some(u) = m.unit.as_deref().filter(|u| !u.is_empty()).or(rule.unit) {
        out.insert("unit".into(), json!(u));
    }
    if m.native {
        out.insert("histogram".into(), json!("native"));
    } else if m.r#type.as_deref() == Some("histogram") {
        out.insert("histogram".into(), json!("classic"));
    }
    if let Some(n) = rule.note.as_deref().filter(|n| !n.is_empty()) {
        out.insert("note".into(), json!(n));
    }
    if !caveats.is_empty() {
        out.insert("caveats".into(), json!(caveats));
    }
    Some(out)
}

type Cands = Vec<Map<String, Value>>;

/// prefix ('' for fixed scopes) -> candidates, best first, one per metric.
fn signal_candidates(
    scope: &Scope,
    signal: &str,
    metas: &BTreeMap<String, Meta>,
    exclude: &BTreeSet<String>,
) -> BTreeMap<String, Cands> {
    let mut by_prefix: BTreeMap<String, BTreeMap<String, Map<String, Value>>> = BTreeMap::new();
    for rule in scope.signal(signal).unwrap_or(&[]) {
        for (name, m) in metas {
            if scope.generic && (exclude.contains(name) || name.contains("_client_")) {
                continue;
            }
            let Some(caps) = rule.re.captures(name) else {
                continue;
            };
            let p = if scope.generic {
                caps.name("p").map_or("", |g| g.as_str()).to_string()
            } else {
                String::new()
            };
            let Some(cand) = candidate(m, rule, metas) else {
                continue;
            };
            let slot = by_prefix.entry(p).or_default();
            if slot.get(name).is_none_or(|cur| conf(&cand) > conf(cur)) {
                slot.insert(name.clone(), cand);
            }
        }
    }
    by_prefix
        .into_iter()
        .map(|(p, c)| {
            let mut v: Cands = c.into_values().collect();
            sort_cands(&mut v);
            (p, v)
        })
        .collect()
}

/// Never offer a precomputed-percentile summary while a histogram is available.
fn drop_summary_if_histogram(cands: Cands) -> Cands {
    if cands.iter().any(|c| c["form"] == "histogram") {
        cands.into_iter().filter(|c| c["form"] != "summary").collect()
    } else {
        cands
    }
}

fn add_basis(c: &mut Map<String, Value>, basis: &str, why: &str) {
    if c["basis"].as_array().is_some_and(|b| b.iter().any(|x| x == basis)) {
        return;
    }
    if let Some(b) = c.get_mut("basis").and_then(Value::as_array_mut) {
        b.push(json!(basis));
    }
    let v = round3((conf(c) + RELATION_BOOST).min(MAX_CONFIDENCE));
    c.insert("confidence".into(), json!(v));
    match c.get_mut("relations").and_then(Value::as_array_mut) {
        Some(r) => r.push(json!(why)),
        None => {
            c.insert("relations".into(), json!([why]));
        }
    }
}

type Roles = Vec<(&'static str, Cands)>;

fn role_mut<'a>(roles: &'a mut Roles, role: &str) -> Option<&'a mut Cands> {
    roles.iter_mut().find(|(r, _)| *r == role).map(|(_, v)| v)
}

/// Corroborate with catalog relations: `errors part_of requests` ties the two roles together; an
/// error-looking part_of child of the rate metric is offered even without a naming match.
fn boost_with_relations(kind: &str, roles: &mut Roles, relations: &[ResolvedRelation], metas: &BTreeMap<String, Meta>) {
    if kind != "RED" && kind != "littles_law" {
        return;
    }
    static ERRORISH: LazyLock<Regex> = LazyLock::new(|| Regex::new("err|fail|5xx").unwrap());
    let rate_role = if kind == "RED" { "rate" } else { "arrival_rate" };
    let rate_names: BTreeSet<String> = role_mut(roles, rate_role)
        .map(|cs| cs.iter().map(|c| metric(c).to_string()).collect())
        .unwrap_or_default();
    for rel in relations.iter().filter(|r| r.kind == "part_of") {
        let (child, parent) = (rel.subject.as_str(), rel.object.as_str());
        if !rate_names.contains(parent) {
            continue;
        }
        let why = format!("{child} part_of {parent}");
        if let Some(cs) = role_mut(roles, rate_role) {
            for c in cs.iter_mut().filter(|c| metric(c) == parent) {
                add_basis(c, "relation", &why);
            }
        }
        if kind != "RED" {
            continue;
        }
        if role_mut(roles, "errors").is_none() {
            roles.push(("errors", Vec::new()));
        }
        let errs = role_mut(roles, "errors").expect("just added");
        if let Some(hit) = errs.iter_mut().find(|c| metric(c) == child) {
            add_basis(hit, "relation", &why);
        } else if metas
            .get(child)
            .is_some_and(|m| matches!(m.r#type.as_deref(), Some("counter") | None))
            && ERRORISH.is_match(child)
        {
            let mut c = Map::new();
            c.insert("metric".into(), json!(child));
            c.insert("confidence".into(), json!(0.55));
            c.insert("basis".into(), json!(["relation"]));
            c.insert("form".into(), json!("counter_rate"));
            c.insert("expr".into(), json!(format!("sum(rate({child}[5m]))")));
            c.insert("note".into(), json!(format!("catalog relation: {why}")));
            errs.push(c);
        }
        sort_cands(errs);
    }
}

/// A `bounded_by` relation from the candidate to a capacity metric corroborates a ratio form.
fn apply_bounded_by(cands: &mut [Map<String, Value>], relations: &[ResolvedRelation]) {
    for c in cands.iter_mut() {
        if c["form"] != "ratio" {
            continue;
        }
        for r in relations {
            if r.kind == "bounded_by" && r.subject == metric(c) {
                add_basis(c, "relation", &format!("{} bounded_by {}", r.subject, r.object));
            }
        }
    }
}

/// Ranked binding candidates from catalog state (see the module docs).
///
/// `key`: if it names a suggested scope key (`http.server`, `node:cpu`, ...) only those scopes are
/// returned; otherwise it is the entity (a service/instance name) the binding is for and every
/// matching scope is returned under that key.
pub fn suggest_bindings(
    entries: &[CatalogEntry],
    relations: &[ResolvedRelation],
    bindings: &[ResolvedBinding],
    kind: Option<&str>,
    key: Option<&str>,
    limit: i64,
) -> Result<Value> {
    if let Some(k) = kind
        && binding_roles(k).is_none()
    {
        return Err(CatalogError::Invalid(format!(
            "unknown binding kind {}; expected one of {}",
            repr_str(k),
            repr_sorted(BINDING_ROLES.iter().map(|(k, _)| *k))
        )));
    }
    let metas = metas(entries);
    let mut existing: BTreeMap<(String, String), &ResolvedBinding> = BTreeMap::new();
    for b in bindings {
        existing.insert((b.kind.clone(), b.key.clone()), b);
    }
    let key_matches_scope = key.is_some_and(|k| SCOPES.iter().any(|sc| sc.key == k));
    let kinds: Vec<&str> = match kind {
        Some(k) => vec![k],
        None => BINDING_ROLES.iter().map(|(k, _)| *k).collect(),
    };

    // names a fixed request-oriented scope already explains: the generic scope leaves them be
    let mut fixed_names: BTreeSet<String> = BTreeSet::new();
    for sc in SCOPES.iter().filter(|sc| !sc.generic && sc.kinds.contains(&"RED")) {
        for (sig, _) in &sc.signals {
            for cands in signal_candidates(sc, sig, &metas, &BTreeSet::new()).values() {
                fixed_names.extend(cands.iter().map(|c| metric(c).to_string()));
            }
        }
    }

    let mut out: Vec<Map<String, Value>> = Vec::new();
    for sc in SCOPES.iter() {
        if key_matches_scope && Some(sc.key) != key {
            continue;
        }
        for k in &kinds {
            if !sc.kinds.contains(k) {
                continue;
            }
            let signals: BTreeSet<&str> = kind_signals(k).iter().map(|(_, s)| *s).collect();
            let per_signal: BTreeMap<&str, BTreeMap<String, Cands>> = signals
                .into_iter()
                .filter(|s| sc.signal(s).is_some())
                .map(|s| (s, signal_candidates(sc, s, &metas, &fixed_names)))
                .collect();
            let mut prefixes: Vec<String> = per_signal
                .values()
                .flat_map(|d| d.keys().cloned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            if let Some(key) = key
                && sc.generic
                && !key.is_empty()
                && !key_matches_scope
                && prefixes.iter().any(|p| p == key)
            {
                prefixes = vec![key.to_string()]; // the caller named the entity and it is a prefix
            }
            for p in &prefixes {
                let mut roles: Roles = kind_signals(k)
                    .iter()
                    .map(|(role, sig)| {
                        let cs = per_signal.get(sig).and_then(|d| d.get(p)).cloned().unwrap_or_default();
                        (*role, drop_summary_if_histogram(cs))
                    })
                    .collect();
                boost_with_relations(k, &mut roles, relations, &metas);
                for (_, cs) in roles.iter_mut() {
                    apply_bounded_by(cs, relations);
                    sort_cands(cs);
                }
                let ctx = Ctx {
                    key_arg: key,
                    key_is_scope: key_matches_scope,
                    existing: &existing,
                    metas: &metas,
                };
                if let Some(s) = assemble(sc, k, p, &roles, &ctx) {
                    out.push(s);
                }
            }
        }
    }
    out.sort_by(|a, b| {
        conf_of(b, "score")
            .partial_cmp(&conf_of(a, "score"))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    let total = out.len();
    let shown: Vec<Value> = out
        .iter()
        .take(limit.max(1) as usize)
        .cloned()
        .map(Value::Object)
        .collect();
    let mut res = Map::new();
    let empty = shown.is_empty();
    res.insert("suggestions".into(), Value::Array(shown));
    res.insert("total".into(), json!(total));
    res.insert(
        "note".into(),
        json!(
            "Label names in join_on/expr are conventions, not read from the source. Check them (and the \
             alternatives) before confirming with catalog_bind."
        ),
    );
    if key.is_some_and(|k| !k.is_empty()) && empty {
        let keys: BTreeSet<&str> = out.iter().filter_map(|s| s["key"].as_str()).collect();
        res.insert("keys".into(), json!(keys.into_iter().collect::<Vec<_>>()));
    }
    Ok(Value::Object(res))
}

fn conf_of(c: &Map<String, Value>, k: &str) -> f64 {
    c[k].as_f64().unwrap_or(0.0)
}

/// Which service/component an unfilled role belongs to, plus a lead on where in the code when a
/// sibling metric of the same scope has a catalog_context citation.
fn where_of(entity: &str, scope: &Scope, detail: &Map<String, Value>, metas: &BTreeMap<String, Meta>) -> String {
    let mut w = format!("{entity} ({})", scope.label);
    let cite = detail.values().find_map(|d| {
        d["metric"]
            .as_str()
            .and_then(|m| metas.get(m))
            .and_then(|m| m.citation.clone())
    });
    match cite {
        Some(c) if c.starts_with("code:") => {
            w.push_str(&format!(
                "; near {c}, where a sibling metric of this scope is registered"
            ));
        }
        Some(c) => {
            w.push_str(&format!(
                "; a sibling metric of this scope is documented at {c} (not a code location)"
            ));
        }
        None => {}
    }
    w
}

struct Ctx<'a> {
    key_arg: Option<&'a str>,
    key_is_scope: bool,
    existing: &'a BTreeMap<(String, String), &'a ResolvedBinding>,
    metas: &'a BTreeMap<String, Meta>,
}

fn assemble(sc: &Scope, kind: &str, prefix: &str, roles: &Roles, ctx: &Ctx<'_>) -> Option<Map<String, Value>> {
    let role_names = binding_roles(kind).expect("known kind");
    let mut chosen = Map::new();
    let mut detail = Map::new();
    let mut ambiguous: Vec<&str> = Vec::new();
    for role in role_names {
        let cs = roles
            .iter()
            .find(|(r, _)| r == role)
            .map(|(_, c)| c.as_slice())
            .unwrap_or(&[]);
        let Some((best, rest)) = cs.split_first() else {
            chosen.insert(role.to_string(), Value::Null);
            continue;
        };
        chosen.insert(role.to_string(), best["metric"].clone());
        let amb = rest.first().is_some_and(|r| conf(r) >= conf(best) - 0.15);
        let mut d = best.clone();
        d.insert(
            "alternatives".into(),
            Value::Array(rest.iter().cloned().map(Value::Object).collect()),
        );
        d.insert("ambiguous".into(), json!(amb));
        detail.insert(role.to_string(), Value::Object(d));
        if amb {
            ambiguous.push(role);
        }
    }
    let filled: Vec<&Value> = detail.values().collect();
    let distinct: BTreeSet<&str> = filled.iter().filter_map(|d| d["metric"].as_str()).collect();
    if filled.len() < MIN_FILLED || (sc.generic && distinct.len() < 2) {
        return None; // generic names alone must show two different metrics
    }
    let entity = if prefix.is_empty() { sc.key } else { prefix };
    let key = match ctx.key_arg {
        Some(k) if !k.is_empty() && !ctx.key_is_scope => k,
        _ => entity,
    };
    let unfilled: Vec<Value> = role_names
        .iter()
        .filter(|role| chosen[**role].is_null())
        .map(|role| {
            let hint = suggestion(kind, role).expect("a suggestion per role");
            json!({
                "role": role,
                "suggest_instrumentation": {
                    "name": hint.metric_name(entity),
                    "type": hint.r#type,
                    "why": hint.why,
                    "where": where_of(entity, sc, &detail, ctx.metas),
                },
            })
        })
        .collect();
    let n = role_names.len() as f64;
    let score = filled
        .iter()
        .map(|d| d["confidence"].as_f64().unwrap_or(0.0))
        .fold(0.0, |a, b| a + b)
        / n;
    let id = if prefix.is_empty() {
        format!("{kind}:{}", sc.id)
    } else {
        format!("{kind}:{}:{prefix}", sc.id)
    };
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("kind".into(), json!(kind));
    out.insert("key".into(), json!(key));
    out.insert("scope".into(), json!(sc.label));
    out.insert("confidence".into(), json!(round3(score)));
    out.insert("score".into(), json!(round3(score)));
    out.insert("roles".into(), Value::Object(chosen));
    out.insert("detail".into(), Value::Object(detail));
    out.insert("unfilled".into(), json!(unfilled));
    out.insert("ambiguous_roles".into(), json!(ambiguous));
    out.insert("join_on".into(), json!(sc.join_on));
    out.insert("join_on_basis".into(), json!("convention, not read from the source"));
    if let Some(c) = sc.caveat {
        out.insert("caveat".into(), json!(c));
    }
    if let Some(b) = ctx.existing.get(&(kind.to_string(), key.to_string())) {
        out.insert(
            "already_bound".into(),
            json!({"origin": b.winner.origin, "roles": b.winner.roles_json()}),
        );
    }
    Some(out)
}

/// A suggestion's pick for `role` and its alternatives, best first ([] when unfilled).
pub fn role_candidates(suggestion: &Value, role: &str) -> Vec<Value> {
    match suggestion["detail"].get(role) {
        None => Vec::new(),
        Some(d) => {
            let mut out = vec![d.clone()];
            out.extend(d["alternatives"].as_array().cloned().unwrap_or_default());
            out
        }
    }
}

pub fn find_suggestion(result: &Value, suggestion_id: &str) -> Result<Value> {
    let all = result["suggestions"].as_array().cloned().unwrap_or_default();
    if let Some(s) = all.iter().find(|s| s["id"] == suggestion_id) {
        return Ok(s.clone());
    }
    let ids: Vec<String> = all.iter().filter_map(|s| s["id"].as_str().map(String::from)).collect();
    Err(CatalogError::Invalid(format!(
        "no suggestion {}; ids now: {}",
        repr_str(suggestion_id),
        repr_list(&ids)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round3_is_pythons_round() {
        assert_eq!(round3(0.0625), 0.062);
        assert_eq!(round3(0.0005), 0.001);
        assert_eq!(round3(0.75 + 0.05), 0.8);
        assert_eq!(round3(0.6 - 0.15), 0.45);
        assert_eq!(round3(1.0 / 3.0), 0.333);
    }

    #[test]
    fn stem_prefix_is_lazy_as_in_python() {
        let rule = r(
            format!("{STEM}(?:requests|calls|rpcs|queries)_total"),
            COUNTER,
            0.6,
            "x",
            "x",
        );
        let c = rule.re.captures("checkout_http_requests_total").unwrap();
        assert_eq!(c.name("p").unwrap().as_str(), "checkout");
        let c = rule.re.captures("my_app_requests_total").unwrap();
        assert_eq!(c.name("p").unwrap().as_str(), "my_app");
        assert!(rule.re.captures("requests_total").unwrap().name("p").is_none());
        assert_eq!(SCOPES.len(), 14);
    }
}
