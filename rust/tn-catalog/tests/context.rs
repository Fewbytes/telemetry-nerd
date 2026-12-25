//! Port of tests/unit/test_context_extract.py (and the pure parts of test_context_ingest.py and
//! test_context_yaml.py): repo context extraction and the claims proposed from it.

use std::collections::{BTreeMap, HashSet};

use serde_json::json;
use tn_catalog::context::{
    CtxError, Definition, Extraction, Loose, call_args, extract, extract_dashboard, extract_go, extract_js,
    extract_markdown, extract_python, grafana_unit, otel_name, prom_name, series_names,
};
use tn_catalog::context_claims::propose_from_extraction;
use tn_catalog::context_yaml::{CONFIDENCE_PENALTY, NameTransform, confidence_of, variants};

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

const COLLECTOR: &str = r#"receivers:
  otlp: {protocols: {grpc: {}}}
processors:
  metricstransform/rename:
    transforms:
      - include: http.server.duration
        action: update
        new_name: http.server.request.duration
        operations:
          - action: experimental_scale_value
            experimental_scale: 0.001
      - include: ^queue\.(.*)$
        match_type: regexp
        action: update
        new_name: jobs.queue.$${1}
  transform:
    metric_statements:
      - context: metric
        statements:
          - set(unit, "s") where name == "db.client.latency"
          - set(name, "cache.hit.ratio") where name == "cache.ratio"
          - delete_key(attributes, "x")
exporters:
  prometheus:
    namespace: acme
  prometheusremotewrite:
    endpoint: http://x
    add_metric_suffixes: false
service: {}
"#;
const PROM: &str = r#"scrape_configs:
  - job_name: app
    metric_relabel_configs:
      - source_labels: [__name__]
        regex: "app_(.*)"
        target_label: __name__
        replacement: "acme_$1"
      - source_labels: [env]
        action: drop
        regex: dev
"#;
const GO_CODE: &str = r#"package m
func init() {
    meter.Float64Histogram("http.server.duration", metric.WithUnit("ms"), metric.WithDescription("Server latency."))
}
"#;

#[test]
fn collector_and_relabel_rules_are_read_and_the_rest_skipped_with_a_reason() {
    let out = extract([("otel.yaml", COLLECTOR)]).unwrap();
    type Rule<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Option<f64>, bool);
    let kinds: Vec<Rule> = out
        .transforms
        .iter()
        .map(|t| (t.kind, t.old.as_deref(), t.new.as_deref(), t.scale, t.regex.is_some()))
        .collect();
    assert!(kinds.contains(&(
        "rename",
        Some("http.server.duration"),
        Some("http.server.request.duration"),
        Some(0.001),
        false
    )));
    assert!(
        kinds
            .iter()
            .any(|k| k.0 == "rename" && k.4 && k.1 == Some(r"^queue\.(.*)$"))
    );
    assert!(kinds.contains(&("unit", Some("db.client.latency"), None, None, false)));
    assert!(kinds.contains(&("rename", Some("cache.ratio"), Some("cache.hit.ratio"), None, false)));
    let values = |k: &str| {
        out.transforms
            .iter()
            .filter(|t| t.kind == k)
            .map(|t| t.value.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(values("prefix"), [Some("acme".to_string())]);
    assert_eq!(values("suffixes"), [None]);
    assert_eq!(out.skipped.len(), 1);
    assert!(out.skipped[0].reason.contains("OTTL not understood") && out.skipped[0].reason.contains("delete_key"));
    assert!(out.transforms.iter().all(|t| t.path.contains("otel.yaml#")));
    let out = extract([("prometheus.yml", PROM)]).unwrap();
    let [t] = &out.transforms[..] else { panic!() };
    assert_eq!(
        (t.kind, t.old.as_deref(), t.new.as_deref(), t.stage),
        ("rename", Some("app_(.*)"), Some("acme_$1"), "prom")
    );
    assert_eq!(t.path, "prometheus.yml#scrape_configs[0].metric_relabel_configs[0]");
    let reason = |p: &str, t: &str| extract([(p, t)]).unwrap().skipped[0].reason.clone();
    assert_eq!(
        reason("a.yaml", "a: [unclosed"),
        "invalid YAML: while parsing a flow sequence"
    );
    assert!(reason("b.yml", "name: x\nreplicas: 3\n").contains("no collector or relabel rules"));
    assert_eq!(reason("c.yaml", "- a\n- b\n"), "YAML that is not a mapping");
}

#[test]
fn yaml_is_read_as_python_reads_it() {
    // YAML 1.1: `on` is True, `0o17` a string; a duplicate key keeps its last value
    let out = extract([(
        "p.yaml",
        "exporters:\n  prometheus: {namespace: a, namespace: b, add_metric_suffixes: off}\n  prometheus/2: {namespace: 0o17}\n",
    )])
    .unwrap();
    let got: Vec<(&str, Option<&str>)> = out.transforms.iter().map(|t| (t.kind, t.value.as_deref())).collect();
    assert_eq!(
        got,
        [("prefix", Some("b")), ("suffixes", None), ("prefix", Some("0o17"))]
    );
    // Python fails where its code meets an unexpected type, with its exception's text
    let Err(CtxError::Crash(m)) = extract([("p.yaml", "processors: [a]\n")]) else {
        panic!()
    };
    assert_eq!(m, "AttributeError: 'list' object has no attribute 'items'");
    let Err(CtxError::Crash(m)) = extract([("p.yaml", "processors: {1: x}\n")]) else {
        panic!()
    };
    assert_eq!(m, "AttributeError: 'int' object has no attribute 'split'");
    let Err(CtxError::Value(m)) = extract([("p.yaml", "a: 2001-02-30\n")]) else {
        panic!()
    };
    assert_eq!(m, "day 30 must be in range 1..28 for month 2 in year 2001");
    // an OTTL statement that is not a string reads as its str()
    let out = extract([(
        "t.yaml",
        "processors:\n  transform:\n    metric_statements: [{statements: [[1, yes, ~, 1.5e+20]]}]\n",
    )])
    .unwrap();
    assert_eq!(
        out.skipped[0].reason,
        "processors.transform: OTTL not understood: [1, True, None, 1.5e+20]"
    );
}

fn otel_def() -> Definition {
    extract([("m.go", GO_CODE)]).unwrap().definitions.remove(0)
}

fn rules() -> Vec<NameTransform> {
    extract([("otel.yaml", COLLECTOR)]).unwrap().transforms
}

#[test]
fn variants_follow_each_exporter_rename_scale_and_unit() {
    let d = otel_def();
    let both = variants(&d, &rules()).unwrap();
    // prometheus exporter (namespace acme) and remote write (no suffixes) are separate candidates
    assert_eq!(
        both.iter().map(|v| v.names[0].as_str()).collect::<Vec<_>>(),
        [
            "acme_http_server_request_duration_milliseconds_bucket",
            "http_server_request_duration_bucket"
        ]
    );
    let first = &both[0];
    assert!(
        first
            .how
            .contains("collector metricstransform otel.yaml#processors.metricstransform/rename.transforms[0]")
    );
    assert!(first.how.contains("exporter otel.yaml#exporters.prometheus.namespace"));
    // values were scaled by 0.001 but the name still says milliseconds: no unit is claimed
    assert!(first.unit.is_none() && both[1].unit.is_none());
    let rename = NameTransform::rename(
        "x#r",
        "collector metricstransform",
        "http.server.duration",
        "http.server.request.duration",
        None,
        Some(0.001),
    );
    let unit = NameTransform::unit("x#u", "collector transform", "http.server.duration", "s");
    let [v] = &variants(&d, &[rename, unit]).unwrap()[..] else {
        panic!()
    };
    assert_eq!(v.names[0], "http_server_request_duration_seconds_bucket");
    assert_eq!(v.unit.as_deref(), Some("s"));
    let only: Vec<NameTransform> = rules().into_iter().filter(|t| t.kind == "suffixes").collect();
    let [v] = &variants(&d, &only).unwrap()[..] else {
        panic!()
    };
    assert_eq!(v.unit.as_deref(), Some("ms")); // nothing was scaled: the code's unit stands
    assert_eq!(
        v.names,
        [
            "http_server_duration_bucket",
            "http_server_duration_sum",
            "http_server_duration_count"
        ]
    );
    let t = NameTransform::rename(
        "x#t",
        "collector metricstransform",
        "http.server.duration",
        "http.server.duration",
        None,
        Some(7.0),
    );
    let [v] = &variants(&d, &[t]).unwrap()[..] else {
        panic!()
    };
    assert!(v.unit.is_none());
    let prom_def = extract([(
        "app.py",
        "from prometheus_client import Counter\nC = Counter(\"app_jobs\", \"Jobs.\")\n",
    )])
    .unwrap()
    .definitions
    .remove(0);
    assert_eq!(prom_def.names, ["app_jobs_total"]);
    let relabel = extract([("prometheus.yml", PROM)]).unwrap().transforms;
    let [v] = &variants(&prom_def, &relabel).unwrap()[..] else {
        panic!()
    };
    assert!(v.names == ["acme_jobs_total"] && v.how.contains("prometheus relabel"));
    // the collector's namespace is for OTLP metrics only
    assert!(variants(&prom_def, &rules()).unwrap().is_empty());
    assert!(variants(&prom_def, &[]).unwrap().is_empty());
    let d = &by_base(&run(extract_markdown, "README.md", MD))["app_queue_depth"];
    assert_eq!(confidence_of(d, false), 0.6);
    assert_eq!(confidence_of(d, true), 0.6 - CONFIDENCE_PENALTY);
}

#[test]
fn a_pattern_the_rust_engine_cannot_run_refuses_once_matched() {
    let cfg = "scrape_configs:\n- metric_relabel_configs:\n  - {source_labels: [__name__], target_label: __name__, regex: '(?=a)(.*)'}\n";
    let found = extract([("p.yml", cfg)]).unwrap();
    assert_eq!(found.transforms.len(), 1); // Python compiles it: a rule
    let d = &by_base(&run(extract_markdown, "README.md", MD))["app_queue_depth"];
    let Err(CtxError::NotPorted(m)) = variants(d, &found.transforms) else {
        panic!()
    };
    assert!(
        m.contains("catalog_context of p.yml") && m.contains("a lookahead"),
        "{m}"
    );
}

#[test]
fn catalog_context_matches_code_through_the_pipeline() {
    let seconds = r#"processors:
  metricstransform:
    transforms:
      - include: http.server.duration
        action: update
        new_name: http.server.request.duration
        operations:
          - action: experimental_scale_value
            experimental_scale: 0.001
  transform:
    metric_statements:
      - context: metric
        statements:
          - set(unit, "s") where name == "http.server.duration"
exporters:
  prometheus:
    namespace: acme
"#;
    let known = [
        "acme_http_server_request_duration_seconds_bucket",
        "acme_http_server_request_duration_seconds_sum",
        "acme_http_server_request_duration_seconds_count",
        "acme_jobs_total",
    ];
    let mut has = |n: &str| Ok(known.contains(&n));
    let found = extract([("server.go", GO_CODE), ("otel.yaml", seconds)]).unwrap();
    assert_eq!(found.transforms.len(), 3);
    let p = propose_from_extraction(&found, &mut has, 1).unwrap();
    assert!(p.unmatched.is_empty() && p.via_pipeline == 1);
    let m = "acme_http_server_request_duration_seconds_sum".to_string();
    let d = &p.claims[&(m.clone(), "description".to_string())];
    let u = &p.claims[&(m, "unit".to_string())];
    assert_eq!(
        (d.value.as_str(), u.value.as_str()),
        (Some("Server latency."), Some("s"))
    );
    assert!((d.confidence - 0.80).abs() < 1e-9);
    let cite = d.citation.as_deref().unwrap();
    assert!(cite.contains("go opentelemetry") && cite.contains("through collector metricstransform"));
    let code = "from prometheus_client import Counter\nC = Counter(\"app_jobs\", \"Jobs run.\")\n";
    let found = extract([("app.py", code), ("prometheus.yml", PROM)]).unwrap();
    let p = propose_from_extraction(&found, &mut has, 1).unwrap();
    assert!(p.unmatched.is_empty());
    assert_eq!(
        p.claims[&("acme_jobs_total".to_string(), "type".to_string())]
            .value
            .as_str(),
        Some("counter")
    );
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

#[test]
fn dashboards_read_as_json_loads_reads_them_and_fail_where_python_does() {
    // NaN, a big int title, a duplicate key (the last value), surrogate pairs
    let text = r#"{"panels": [{"title": 12345678901234567890123, "x": NaN, "targets": [{"expr": "a_b"}]},
        {"title": "x", "title": "Dup \ud83d\ude00", "description": "d", "targets": [{"expr": "a_b"}]}]}"#;
    let mut out = Extraction::default();
    assert!(extract_dashboard("d.json", text, &mut out).unwrap());
    assert_eq!(
        out.panels.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(),
        ["12345678901234567890123", "Dup 😀"]
    );
    let dash = |panel: &str| format!(r#"{{"panels": [{panel}]}}"#);
    let mut has = |_: &str| Ok(true);
    let crash = |panel: &str, has: &mut dyn FnMut(&str) -> Result<bool, CtxError>| {
        let found = extract([("d.json", dash(panel).as_str())]);
        match found.and_then(|f| propose_from_extraction(&f, has, 1)) {
            Err(CtxError::Crash(m)) => m,
            other => panic!("{panel}: {:?}", other.map(|p| p.claims.len())),
        }
    };
    assert_eq!(
        crash(r#"{"description": 5, "targets": [{"expr": "a_b"}]}"#, &mut has),
        "AttributeError: 'int' object has no attribute 'strip'"
    );
    assert_eq!(
        crash(
            r#"{"fieldConfig": {"defaults": {"unit": ["s"]}}, "targets": [{"expr": "a_b"}]}"#,
            &mut has
        ),
        "TypeError: cannot use 'list' as a dict key (unhashable type: 'list')"
    );
    assert_eq!(
        crash(r#"{"fieldConfig": [1], "targets": [{"expr": "a_b"}]}"#, &mut has),
        "AttributeError: 'list' object has no attribute 'get'"
    );
    assert_eq!(
        crash(r#"{"panels": 3}"#, &mut has),
        "TypeError: 'int' object is not iterable"
    );
}

#[test]
fn go_buckets_in_any_decimal_digits_are_read() {
    let src = "promauto.NewHistogram(prometheus.HistogramOpts{Name: \"x_seconds\", Help: \"h\", Buckets: []float64{\u{660}.\u{665}, 1}})";
    let out = run(extract_go, "m.go", src);
    assert_eq!(out.definitions[0].buckets, Some(vec![0.5, 1.0]));
}
