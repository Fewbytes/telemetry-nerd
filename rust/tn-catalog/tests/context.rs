//! Port of tests/unit/test_context_extract.py (and the pure parts of test_context_ingest.py and
//! test_context_yaml.py): repo context extraction and the claims proposed from it.

use std::collections::{BTreeMap, HashSet};

use serde_json::json;
use tn_catalog::context::{
    CtxError, Definition, Extraction, Loose, call_args, extract, extract_dashboard, extract_go, extract_js,
    extract_markdown, extract_python, grafana_unit, otel_name, prom_name, series_names,
};
use tn_catalog::context_claims::propose_from_extraction;
use tn_catalog::context_yaml::{CONFIDENCE_PENALTY, confidence_of};

const PY: &str = r#"
import prometheus_client
from prometheus_client import Counter, Gauge, Histogram, Summary, Info, Enum

NS = "shop"
REQS = Counter("requests", "Requests served.", ["method", "code"], namespace=NS, subsystem="http")
DONE = Counter("jobs_done_total", "Jobs finished.")
DEPTH = Gauge("queue_depth", "Items waiting.", namespace="shop")
LAT = Histogram("latency", "Request latency.", ["route"], unit="seconds", buckets=(0.1, 0.5, 1, float("inf")))
SIZE = Summary("payload", "Payload sizes.", unit="bytes")
BUILD = Info("build", "Build information.")
STATE = Enum("state", "Service state.", states=["up", "down"])
DYN = Counter(f"dyn_{NS}", "dynamic")
def f(name):
    return Gauge(name, "from a variable")
"#;

const GO: &str = r#"
package metrics

var (
	requests = promauto.NewCounterVec(prometheus.CounterOpts{
		Namespace: "shop",
		Subsystem: "http",
		Name:      "requests_total",
		Help:      "Requests served.",
	}, []string{"method", "code"})

	depth = prometheus.NewGauge(prometheus.GaugeOpts{Name: "queue_depth", Help: "Items waiting."})

	latency = promauto.NewHistogram(prometheus.HistogramOpts{
		Name:    "request_duration_seconds",
		Help:    "Latency.",
		Buckets: []float64{0.05, 0.1, 0.5, 1},
	})

	dynamic = prometheus.NewCounter(prometheus.CounterOpts{Name: prefix + "_x", Help: "dyn"})
)

func init() {
	c, _ := meter.Int64Counter("jobs.done", metric.WithUnit("1"), metric.WithDescription("Jobs finished."))
	h, _ := meter.Float64Histogram("job.duration", metric.WithUnit("s"), metric.WithDescription("Job time."))
	_ = meter.Int64Counter(name)
}
"#;

const JS: &str = r#"
const meter = metrics.getMeter("app");
const c = meter.createCounter("orders.placed", { description: "Orders placed.", unit: "1" });
const h = meter.createHistogram('checkout.duration', { description: "Checkout time.", unit: "ms" });
const g = meter.createObservableGauge(`dyn.${x}`, { description: "dynamic" });
"#;

const MD: &str = "
# Metrics

| Metric | Type | Description |
|---|---|---|
| `app_requests_total` | counter | Requests served, by code. |
| `app_queue_depth` | Gauge | Items waiting in the queue |
| not a metric row | foo | bar |
| `up` | gauge | single word names are not matched |
";

fn dash() -> String {
    json!({
        "title": "Shop",
        "panels": [
            {"title": "Depth", "description": "Items waiting", "fieldConfig": {"defaults": {"unit": "short"}},
             "targets": [{"expr": "shop_queue_depth"}]},
            {"title": "Latency", "fieldConfig": {"defaults": {"unit": "s"}},
             "targets": [{"expr": "histogram_quantile(0.9, sum(rate(lat_bucket[5m])) by (le))"}]},
            {"type": "row", "panels": [
                {"title": "Old", "yaxes": [{"format": "bytes"}], "targets": [{"expr": "mem"}]}
            ]},
            {"title": "Text only"},
        ],
    })
    .to_string()
}

type Extractor = fn(&str, &str, &mut Extraction) -> Result<(), CtxError>;

fn run(f: Extractor, path: &str, text: &str) -> Extraction {
    let mut out = Extraction::default();
    f(path, text, &mut out).unwrap();
    out
}

fn by_base(out: &Extraction) -> BTreeMap<String, Definition> {
    out.definitions.iter().map(|d| (d.base.clone(), d.clone())).collect()
}

fn s(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|x| x.to_string()).collect()
}

#[test]
fn python_prometheus_client_names_follow_the_library() {
    let d = by_base(&run(extract_python, "app/metrics.py", PY));
    let bases: HashSet<&str> = d.keys().map(String::as_str).collect();
    assert_eq!(
        bases,
        HashSet::from([
            "shop_http_requests",
            "jobs_done_total",
            "shop_queue_depth",
            "latency_seconds",
            "payload_bytes",
            "build",
            "state"
        ])
    );
    assert_eq!(d["shop_http_requests"].names, s(&["shop_http_requests_total"]));
    assert_eq!(d["jobs_done_total"].names, s(&["jobs_done_total"]));
    assert_eq!(d["shop_queue_depth"].names, s(&["shop_queue_depth"]));
    assert_eq!(
        d["latency_seconds"].names,
        s(&["latency_seconds_bucket", "latency_seconds_sum", "latency_seconds_count"])
    );
    assert_eq!(
        d["payload_bytes"].names,
        s(&["payload_bytes_sum", "payload_bytes_count"])
    );
    assert_eq!(d["build"].names, s(&["build_info"]));
    assert_eq!(d["state"].kind, "enum");
}

#[test]
fn python_details_help_labels_unit_buckets_and_lines() {
    let d = by_base(&run(extract_python, "app/metrics.py", PY));
    let r = &d["shop_http_requests"];
    assert_eq!(
        (r.help.as_deref(), r.labels.clone(), r.unit.as_deref(), r.line),
        (Some("Requests served."), s(&["method", "code"]), None, 6)
    );
    let lat = &d["latency_seconds"];
    assert_eq!(lat.unit.as_deref(), Some("s"));
    assert_eq!(lat.buckets, Some(vec![0.1, 0.5, 1.0]));
    assert_eq!(lat.labels, s(&["route"]));
    assert_eq!(
        lat.citation(),
        "code: app/metrics.py:9 (python prometheus_client Histogram)"
    );
    assert_eq!(r.confidence(), 0.85);
}

#[test]
fn python_dynamic_names_are_skipped_and_said_so() {
    let out = run(extract_python, "app/metrics.py", PY);
    let reasons: Vec<&str> = out.skipped.iter().map(|s| s.reason.as_str()).collect();
    assert!(
        reasons
            .iter()
            .any(|r| r.contains("Counter: the name is not a plain string"))
    );
    assert!(
        reasons
            .iter()
            .any(|r| r.contains("Gauge: the name is not a plain string"))
    );
    assert_eq!(out.definitions.len(), 7);
}

#[test]
fn python_without_the_library_is_ignored_and_bad_syntax_refused() {
    assert!(
        run(extract_python, "x.py", "c = Counter(\"a_b\", \"h\")")
            .definitions
            .is_empty()
    );
    // Python reports a SyntaxError as skipped; its text is CPython's, so the port refuses
    let mut out = Extraction::default();
    let Err(CtxError::NotPorted(m)) = extract_python("x.py", "def (:", &mut out) else {
        panic!("not refused");
    };
    assert!(m.contains("x.py") && m.contains("not valid Python"), "{m}");
}

#[test]
fn python_opentelemetry_follows_the_otlp_translation() {
    let src = r#"
meter = get_meter("x")
a = meter.create_counter("http.server.requests", unit="1", description="Requests.")
b = meter.create_histogram("http.server.duration", unit="s", description="Latency.")
c = meter.create_up_down_counter("queue.size", unit="{item}", description="Items.")
d = meter.create_gauge(name="process.memory", unit="By", description="Resident memory.")
e = meter.create_counter(dynamic_name)
"#;
    let out = run(extract_python, "otel.py", src);
    let d = by_base(&out);
    assert_eq!(d["http_server_requests"].names, s(&["http_server_requests_total"]));
    assert_eq!(
        d["http_server_duration_seconds"].names[0],
        "http_server_duration_seconds_bucket"
    );
    assert_eq!(d["http_server_duration_seconds"].unit.as_deref(), Some("s"));
    assert!(d["queue_size"].kind == "gauge" && d["queue_size"].unit.is_none());
    assert_eq!(d["process_memory_bytes"].unit.as_deref(), Some("B"));
    assert_eq!(d["process_memory_bytes"].help.as_deref(), Some("Resident memory."));
    assert!(
        out.skipped
            .iter()
            .any(|s| s.reason.contains("name is not a plain string"))
    );
}

#[test]
fn otel_name_and_naming_helpers() {
    assert_eq!(
        otel_name("a.b", Some("ms"), "gauge"),
        ("a_b_milliseconds".into(), s(&["a_b_milliseconds"]))
    );
    assert_eq!(otel_name("a.b_seconds", Some("s"), "gauge").0, "a_b_seconds");
    assert_eq!(
        prom_name(&[Some("ns"), None, Some("x")], Some("seconds")),
        "ns_x_seconds"
    );
    assert_eq!(
        prom_name(&[None, None, Some("x_seconds")], Some("seconds")),
        "x_seconds"
    );
    assert_eq!(series_names("counter", "x_total", "go"), s(&["x_total"]));
    assert_eq!(series_names("counter", "x", "go"), s(&["x"]));
}

#[test]
fn go_client_and_otel() {
    let out = run(extract_go, "metrics/metrics.go", GO);
    let d = by_base(&out);
    let r = &d["shop_http_requests_total"];
    assert_eq!(r.names, s(&["shop_http_requests_total"]));
    assert_eq!(r.labels, s(&["method", "code"]));
    assert_eq!(r.help.as_deref(), Some("Requests served."));
    assert_eq!(d["queue_depth"].kind, "gauge");
    assert_eq!(d["request_duration_seconds"].buckets, Some(vec![0.05, 0.1, 0.5, 1.0]));
    assert_eq!(
        d["request_duration_seconds"].names[0],
        "request_duration_seconds_bucket"
    );
    assert_eq!(d["jobs_done"].names, s(&["jobs_done_total"]));
    assert_eq!(d["jobs_done"].help.as_deref(), Some("Jobs finished."));
    assert_eq!(d["job_duration_seconds"].unit.as_deref(), Some("s"));
    assert_eq!(d["queue_depth"].line, 12);
    let reasons: Vec<&str> = out.skipped.iter().map(|s| s.reason.as_str()).collect();
    assert!(reasons.iter().any(|r| r.contains("Name is not a plain string")));
    assert!(reasons.iter().any(|r| r.contains("name is not a plain string")));
}

#[test]
fn javascript_opentelemetry() {
    let out = run(extract_js, "src/metrics.ts", JS);
    let d = by_base(&out);
    assert_eq!(d["orders_placed"].names, s(&["orders_placed_total"]));
    assert_eq!(d["orders_placed"].help.as_deref(), Some("Orders placed."));
    assert_eq!(d["checkout_duration_milliseconds"].unit.as_deref(), Some("ms"));
    assert_eq!(out.definitions.len(), 2);
    assert!(out.skipped[0].reason.contains("not a plain string"));
}

#[test]
fn call_args_respects_strings_and_nesting() {
    let text = r#"f("a)b", g(1, [2, 3]), "x") rest"#;
    let close = 22 + text[22..].find(')').unwrap();
    assert_eq!(call_args(text, 1), Some((r#""a)b", g(1, [2, 3]), "x""#, close)));
    assert_eq!(call_args("f(unclosed", 1), None);
}

#[test]
fn dashboard_panels_with_units_and_nested_rows() {
    let mut out = Extraction::default();
    assert!(extract_dashboard("d.json", &dash(), &mut out).unwrap());
    let got: Vec<(String, Loose, Vec<String>)> = out
        .panels
        .iter()
        .map(|p| (p.title.clone(), p.unit_id.clone(), p.exprs.clone()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("Depth".into(), Loose::Str("short".into()), s(&["shop_queue_depth"])),
            (
                "Latency".into(),
                Loose::Str("s".into()),
                s(&["histogram_quantile(0.9, sum(rate(lat_bucket[5m])) by (le))"])
            ),
            ("Old".into(), Loose::Str("bytes".into()), s(&["mem"])),
        ]
    );
    assert_eq!(out.panels[0].description, Loose::Str("Items waiting".into()));
}

#[test]
fn json_that_is_not_a_dashboard() {
    for t in ["[1, 2]", "not json", "{\"panels\": 3}"] {
        assert!(
            !extract_dashboard("x.json", t, &mut Extraction::default()).unwrap(),
            "{t}"
        );
    }
}

#[test]
fn grafana_units_map_to_canonical_units_and_rates() {
    assert_eq!(grafana_unit("percentunit"), Some(("ratio", false)));
    assert_eq!(grafana_unit("reqps"), Some(("count", true)));
    assert_eq!(grafana_unit("bytes"), Some(("B", false)));
}

#[test]
fn markdown_tables() {
    let out = run(extract_markdown, "README.md", MD);
    let d = by_base(&out);
    assert_eq!(
        d.keys().map(String::as_str).collect::<Vec<_>>(),
        ["app_queue_depth", "app_requests_total"]
    );
    let r = &d["app_requests_total"];
    assert_eq!(
        (r.kind, r.help.as_deref(), r.line),
        ("counter", Some("Requests served, by code."), 6)
    );
    assert!(d["app_queue_depth"].kind == "gauge" && d["app_queue_depth"].confidence() == 0.6);
}

#[test]
fn dispatch_by_extension_and_content() {
    let d = dash();
    let files = [
        ("a.py", PY),
        ("b.go", GO),
        ("c.ts", JS),
        ("d.json", d.as_str()),
        ("e.json", "[]"),
        ("f.md", MD),
        ("g.rs", "fn main() {}"),
        ("Makefile", "all:"),
    ];
    let out = extract(files).unwrap();
    assert_eq!(out.definitions.len(), 7 + 5 + 2 + 2);
    assert_eq!(out.panels.len(), 3);
    let has = |s: &str| out.skipped.iter().any(|k| k.reason.contains(s));
    assert!(has("no extractor for .rs") && has("not a Grafana dashboard") && has("without an extension"));
}

#[test]
fn yaml_configs_refuse_until_a_yaml_parser_is_ported() {
    let Err(CtxError::NotPorted(m)) = extract([("otel/collector.yaml", "receivers: {}")]) else {
        panic!("not refused");
    };
    assert_eq!(
        m,
        "catalog_context of otel/collector.yaml is not yet ported to the Rust daemon (TN_DAEMON=rust): collector and \
         relabel YAML configs need a YAML parser (hint: unset TN_DAEMON to use the Python daemon for it)"
    );
    let d = &by_base(&run(extract_markdown, "README.md", MD))["app_queue_depth"];
    assert_eq!(confidence_of(d, false), 0.6);
    assert_eq!(confidence_of(d, true), 0.6 - CONFIDENCE_PENALTY);
}

#[test]
fn junk_never_crashes_an_extractor() {
    let extractors: [Extractor; 4] = [extract_python, extract_go, extract_js, extract_markdown];
    for junk in [
        "",
        "\x00\x01",
        "Counter(",
        &"'".repeat(50),
        "\u{feff}é = 1",
        "x = 1\r",
        "\t\n  \t",
    ] {
        for f in extractors {
            // an answer or a refusal, never a panic
            let _ = f("x", junk, &mut Extraction::default());
        }
    }
}

#[test]
fn proposals_keep_the_more_confident_claim_and_tell_the_clash() {
    let found = extract([
        ("README.md", MD),
        (
            "app.py",
            "from prometheus_client import Counter\nC = Counter(\"requests\", \"From code.\", namespace=\"app\")\n",
        ),
    ])
    .unwrap();
    let known = ["app_requests_total", "app_queue_depth"];
    let mut has = |n: &str| Ok(known.contains(&n));
    let p = propose_from_extraction(&found, &mut has, 7).unwrap();
    let c = &p.claims[&("app_requests_total".to_string(), "description".to_string())];
    assert_eq!((c.value.as_str(), c.confidence, c.ts_ms), (Some("From code."), 0.85, 7));
    assert_eq!(
        p.notes,
        [
            "app_requests_total description: docs: README.md:6 (markdown metric table) says 'Requests served, by \
          code.', code: app.py:2 (python prometheus_client Counter) says 'From code.'; kept the second"
        ]
    );
    assert_eq!(p.matched.len(), 2);
    assert!(p.unmatched.is_empty());
}

#[test]
fn a_panel_speaks_for_one_metric_and_its_unit_fits_the_form() {
    let d = json!({"panels": [
        {"title": "Memory", "description": "Resident memory.", "fieldConfig": {"defaults": {"unit": "bytes"}},
         "targets": [{"expr": "shop_memory_bytes"}]},
        {"title": "Rate", "fieldConfig": {"defaults": {"unit": "reqps"}},
         "targets": [{"expr": "rate(shop_http_requests_total[5m])"}]},
        {"title": "Plain reqps", "fieldConfig": {"defaults": {"unit": "reqps"}}, "targets": [{"expr": "app_requests_total"}]},
        {"title": "Mixed", "fieldConfig": {"defaults": {"unit": "s"}},
         "targets": [{"expr": "shop_queue_depth"}, {"expr": "app_queue_depth"}]},
        {"title": "Aggregated", "fieldConfig": {"defaults": {"unit": "s"}}, "targets": [{"expr": "sum(shop_queue_depth)"}]},
    ]})
    .to_string();
    let found = extract([("dash.json", d.as_str())]).unwrap();
    let mut has = |_: &str| Ok(true);
    let p = propose_from_extraction(&found, &mut has, 0).unwrap();
    let got: Vec<(String, String, String)> = p
        .claims
        .iter()
        .map(|((m, f), c)| (m.clone(), f.clone(), c.value.as_str().unwrap().to_string()))
        .collect();
    let t = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    assert_eq!(
        got,
        [
            t("shop_memory_bytes", "unit", "B"),
            t("shop_memory_bytes", "description", "Resident memory."),
            t("shop_http_requests_total", "unit", "count"),
        ]
    );
    let u = &p.claims[&("shop_memory_bytes".to_string(), "unit".to_string())];
    assert_eq!(
        u.citation.as_deref(),
        Some("dashboard: dash.json panel \"Memory\" (grafana unit 'bytes')")
    );
}
