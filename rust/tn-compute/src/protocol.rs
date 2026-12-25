//! The compute protocol (spec section 2): JSON-RPC 2.0, one JSON object per line, over a Unix
//! socketpair passed to the worker as fd 3.
//!
//! The params of every method are strict (unknown fields refused by the worker); results are
//! loose (`value` is free JSON) until the model port (spec 4.4). The protocol schema is the
//! committed `src/telemetry_nerd/compute/compute.schema.json` (the Python package writes it from
//! its msgspec structs); its sha256 is the handshake's `schema` (spec 2.5). The structs here are
//! checked against that file by a test, so the two sides cannot drift apart silently.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const PROTOCOL: i64 = 1;
pub const PACKAGE: &str = "telemetry-nerd-compute";

/// The committed protocol schema, built in (spec 4.4).
pub const SCHEMA: &[u8] = include_bytes!("../../../src/telemetry_nerd/compute/compute.schema.json");

/// `sha256:<hex>` of [`SCHEMA`]: what a `-dev` worker's hello must carry.
pub fn schema_hash() -> String {
    let digest = Sha256::digest(SCHEMA);
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

// JSON-RPC error codes (LSP's RequestCancelled is -32800)
pub const PARSE_ERROR: i64 = -32700;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const CANCELLED: i64 = -32800;
/// a handler refused or failed: `data.kind` says how (refused, not_found, cancelled, internal)
pub const HANDLER_ERROR: i64 = -32000;

/// The fourteen model methods (spec 2.7), in the schema's (sorted) order.
pub const METHODS: &[&str] = &[
    "diagnostics.summary",
    "fleet.summary",
    "littles.summary",
    "panel.analysis",
    "panel.filter",
    "panel.marginal",
    "panel.normal",
    "profile.compute",
    "profile.reference",
    "seasonal.summary",
    "seasonal_dist.compare",
    "signal.filter",
    "spectrum.summary",
    "verdict.judge",
];

// --- envelope ----------------------------------------------------------------------------------

/// A dataset handle the daemon exported (spec 3.3): a directory in the exchange format.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub dir: String,
}

/// A table compute wrote for the daemon to ingest (spec 2.6 `outputs`).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub name: String,
    pub dir: String,
}

/// charts.name_facts.Facts as the daemon resolved it from the catalog.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FactsWire {
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default, rename = "type")]
    pub type_: Option<String>,
    #[serde(default)]
    pub unit_provenance: Option<String>,
    #[serde(default)]
    pub statistic: Option<String>,
}

/// An operating profile as stored (spec 2.6 `args.profile`), and its hourly history as one more
/// input handle (None: the history is not cached).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProfileWire {
    pub id: String,
    pub json: Map<String, Value>,
    #[serde(default)]
    pub hourly: Option<String>,
}

/// What the sync half used to look up through a callable, resolved by the daemon before the call
/// (spec 2.6: zero callbacks). Empty maps and a missing profile are omitted on the wire.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Context {
    /// source -> metric -> catalog facts
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facts: BTreeMap<String, BTreeMap<String, FactsWire>>,
    /// metas of the inputs' ancestors that are not inputs (the uncertainty walk reads them)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metas: BTreeMap<String, Map<String, Value>>,
    /// dataset -> its live-sibling dataset (born counters)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub siblings: BTreeMap<String, Option<String>>,
    /// dataset -> (numerator, denominator) datasets of a ratio over a born counter
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ratios: BTreeMap<String, Option<Vec<String>>>,
    /// dataset -> its fetched earlier history (the departure test's longer baseline)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub history: BTreeMap<String, Option<String>>,
    /// the operating profile of the judged expression, when one is cached
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfileWire>,
    /// the cached profile's seasonal periods (compare_seasonal's `profile_period`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profile_period: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Params {
    #[serde(default)]
    pub inputs: BTreeMap<String, Input>,
    #[serde(default)]
    pub out_dir: Option<String>,
    #[serde(default)]
    pub now_ms: Option<i64>,
    #[serde(default)]
    pub ctx: Context,
    #[serde(default)]
    pub args: Map<String, Value>,
}

// --- per-method args (strict on the worker side; checked against the schema here) --------------

macro_rules! args {
    ($($(#[$m:meta])* $name:ident { $($(#[$fm:meta])* $f:ident : $t:ty),* $(,)? })*) => {$(
        $(#[$m])*
        #[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
        #[serde(deny_unknown_fields)]
        pub struct $name { $($(#[$fm])* pub $f: $t,)* }
    )*};
}

fn three() -> i64 {
    3
}
fn auto() -> String {
    "auto".into()
}
fn none_s() -> String {
    "none".into()
}
fn utc() -> String {
    "UTC".into()
}
fn width() -> i64 {
    800
}

args! {
    SpectrumArgs {
        dataset: String,
        #[serde(default = "three")] top: i64,
        #[serde(default)] min_period_ms: Option<i64>,
        #[serde(default)] max_period_ms: Option<i64>,
    }
    DiagnosticsArgs {
        dataset: String,
        #[serde(default)] start_ms: Option<i64>,
        #[serde(default)] end_ms: Option<i64>,
        #[serde(default, rename = "ref")] ref_: Option<Map<String, Value>>,
    }
    SeasonalArgs { dataset: String, cfg: Map<String, Value> }
    SeasonalDistArgs {
        dataset: String,
        plan: Map<String, Value>,
        #[serde(default)] threshold: Option<f64>,
    }
    FleetArgs {
        dataset: String,
        #[serde(default)] by: Option<Vec<String>>,
        #[serde(default = "auto")] scale: String,
        #[serde(default = "none_s")] normalise: String,
        #[serde(default)] band_window: Option<i64>,
    }
    FilterArgs {
        dataset: String,
        kind: String,
        period_ms: i64,
        reason: String,
        #[serde(default)] period_hi_ms: Option<i64>,
    }
    LittlesArgs { cfg: Map<String, Value> }
    VerdictArgs { job: Map<String, Value> }
    ProfileComputeArgs {
        history: String,
        start_ms: i64,
        end_ms: i64,
        step_ms: i64,
        extremes: bool,
        kind: String,
        #[serde(default = "utc")] tz: String,
    }
    ProfileReferenceArgs { dataset: String }
    PanelAnalysisArgs {
        dataset: String,
        layer: Map<String, Value>,
        #[serde(default = "width")] width_px: i64,
    }
    PanelFilterArgs { panel: Map<String, Value>, dataset: String, width_px: i64, labels: Map<String, Value> }
    PanelMarginalArgs { spec: Map<String, Value>, dataset: String }
    NormalSeries {
        labels: BTreeMap<String, String>,
        range: Map<String, Value>,
        #[serde(default)] seasonal: Option<Map<String, Value>>,
    }
    /// What the normal band reads of an operating profile (`panel_payloads.normal_payload`).
    NormalProfile { extremes: bool, stale: bool, series: Vec<NormalSeries> }
    PanelNormalArgs {
        series: Vec<Map<String, Value>>,
        step_ms: i64,
        window: String,
        #[serde(default)] profile: Option<NormalProfile>,
    }
}

// --- messages ----------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct ErrorData {
    pub kind: String,
    /// the exception class (NotApplicable, NotFound, ValueError, ...)
    #[serde(default = "value_error", rename = "type")]
    pub type_: String,
    /// extra attributes of that exception (NotApplicable.condition)
    #[serde(default)]
    pub extra: Option<Map<String, Value>>,
}

fn value_error() -> String {
    "ValueError".into()
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct Error {
    pub code: i64,
    pub message: String,
    #[serde(default)]
    pub data: Option<ErrorData>,
}

/// A method's answer (`P.Result`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CallResult {
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub outputs: Vec<Output>,
    #[serde(default)]
    pub notes: Vec<String>,
    /// evidence statistics the handler recorded; the daemon records them in its store
    #[serde(default)]
    pub statistics: Vec<Map<String, Value>>,
}

/// `Response` as the schema names it (only its field set is checked).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct Response {
    pub id: Option<Value>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<Error>,
    #[serde(default)]
    pub jsonrpc: Option<String>,
}

/// Any message read off the socket: a request, a notification or a response.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Message {
    #[serde(default)]
    pub id: Option<Value>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub params: Option<Value>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<Error>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct Hello {
    pub protocol: i64,
    pub package: String,
    pub version: String,
    pub schema: String,
    pub methods: Vec<String>,
    pub python: String,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub numpy: Option<String>,
    #[serde(default)]
    pub polars: Option<String>,
    #[serde(default)]
    pub tier2: bool,
    #[serde(default)]
    pub pid: Option<i64>,
}

/// One message as one line (the trailing newline frames it).
pub fn request(id: u64, method: &str, params: &Value) -> Vec<u8> {
    let mut out = serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0", "id": id, "method": method, "params": params,
    }))
    .expect("a JSON value encodes");
    out.push(b'\n');
    out
}

pub fn notification(method: &str, params: &Value) -> Vec<u8> {
    let mut out = serde_json::to_vec(
        &serde_json::json!({"jsonrpc": "2.0", "method": method, "params": params}),
    )
    .expect("a JSON value encodes");
    out.push(b'\n');
    out
}

/// A release build pins the exact compute version; a `-dev` build matches on the schema.
pub fn is_release(version: &str) -> bool {
    !version.contains("dev")
}

/// Why the daemon (at `ours`) must not use a worker that said `theirs` (spec 2.5), or None.
pub fn mismatch(theirs: &Hello, ours: &str) -> Option<String> {
    if theirs.protocol != PROTOCOL {
        return Some(format!(
            "protocol {}, this daemon speaks {PROTOCOL}",
            theirs.protocol
        ));
    }
    if is_release(ours) {
        if theirs.version != ours {
            return Some(format!("compute {}, this daemon is {ours}", theirs.version));
        }
    } else if theirs.schema != schema_hash() {
        let short = |s: &str| s.chars().take(19).collect::<String>();
        return Some(format!(
            "compute {} has protocol schema {}..., this daemon ({ours}) has {}...",
            theirs.version,
            short(&theirs.schema),
            short(&schema_hash())
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Value {
        serde_json::from_slice(SCHEMA).expect("the committed schema is JSON")
    }

    /// (sorted property names, sorted required names) of a schema object
    fn shape(obj: &Value) -> (Vec<String>, Vec<String>) {
        let mut props: Vec<String> = obj
            .get("properties")
            .and_then(Value::as_object)
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default();
        props.sort();
        let mut req: Vec<String> = obj
            .get("required")
            .and_then(Value::as_array)
            .map(|r| {
                r.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        req.sort();
        (props, req)
    }

    fn rust_shape<T: JsonSchema>() -> (Vec<String>, Vec<String>) {
        let s = serde_json::to_value(schemars::schema_for!(T)).expect("a schema");
        shape(&s)
    }

    /// The drift test (spec 4.4): every struct the daemon sends or reads has exactly the fields
    /// and required fields of the committed schema.
    #[test]
    fn the_structs_are_the_committed_schema() {
        let doc = schema();
        let defs = doc["$defs"].as_object().expect("$defs");
        type Shape = (Vec<String>, Vec<String>);
        let ours: Vec<(&str, Shape)> = vec![
            ("Params", rust_shape::<Params>()),
            ("Context", rust_shape::<Context>()),
            ("Input", rust_shape::<Input>()),
            ("FactsWire", rust_shape::<FactsWire>()),
            ("ProfileWire", rust_shape::<ProfileWire>()),
            ("Hello", rust_shape::<Hello>()),
            ("Error", rust_shape::<Error>()),
            ("ErrorData", rust_shape::<ErrorData>()),
            ("SpectrumArgs", rust_shape::<SpectrumArgs>()),
            ("DiagnosticsArgs", rust_shape::<DiagnosticsArgs>()),
            ("SeasonalArgs", rust_shape::<SeasonalArgs>()),
            ("SeasonalDistArgs", rust_shape::<SeasonalDistArgs>()),
            ("FleetArgs", rust_shape::<FleetArgs>()),
            ("FilterArgs", rust_shape::<FilterArgs>()),
            ("LittlesArgs", rust_shape::<LittlesArgs>()),
            ("VerdictArgs", rust_shape::<VerdictArgs>()),
            ("ProfileComputeArgs", rust_shape::<ProfileComputeArgs>()),
            ("ProfileReferenceArgs", rust_shape::<ProfileReferenceArgs>()),
            ("PanelAnalysisArgs", rust_shape::<PanelAnalysisArgs>()),
            ("PanelFilterArgs", rust_shape::<PanelFilterArgs>()),
            ("PanelMarginalArgs", rust_shape::<PanelMarginalArgs>()),
            ("NormalSeries", rust_shape::<NormalSeries>()),
            ("NormalProfile", rust_shape::<NormalProfile>()),
            ("PanelNormalArgs", rust_shape::<PanelNormalArgs>()),
        ];
        for (name, got) in &ours {
            let want = shape(
                defs.get(*name)
                    .unwrap_or_else(|| panic!("{name} is not in the schema")),
            );
            // the Response envelope's `id` is required there and optional here: reading only
            assert_eq!(
                got, &want,
                "{name}: the Rust struct and compute.schema.json differ"
            );
        }
        let response = shape(&defs["Response"]);
        assert_eq!(rust_shape::<Response>().0, response.0, "Response fields");
    }

    #[test]
    fn the_methods_are_the_schema_methods() {
        let doc = schema();
        let mut names: Vec<&str> = doc["methods"]
            .as_object()
            .expect("methods")
            .keys()
            .map(String::as_str)
            .collect();
        names.sort();
        assert_eq!(names, METHODS);
        assert_eq!(doc["protocol"], PROTOCOL);
        let arg = |m: &str| {
            doc["methods"][m]["args"]["$ref"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        assert_eq!(arg("spectrum.summary"), "#/$defs/SpectrumArgs");
        assert_eq!(arg("signal.filter"), "#/$defs/FilterArgs");
    }

    #[test]
    fn the_hash_is_of_the_committed_file() {
        let h = schema_hash();
        assert!(h.starts_with("sha256:") && h.len() == 71, "{h}");
    }

    fn hello(version: &str, schema: &str, protocol: i64) -> Hello {
        Hello {
            protocol,
            package: PACKAGE.into(),
            version: version.into(),
            schema: schema.into(),
            methods: vec![],
            python: "3.14.0".into(),
            commit: None,
            numpy: None,
            polars: None,
            tier2: false,
            pid: None,
        }
    }

    #[test]
    fn a_release_pins_the_version_and_a_dev_build_the_schema() {
        let h = schema_hash();
        assert_eq!(mismatch(&hello("0.3.0", "x", 1), "0.3.0"), None);
        assert_eq!(
            mismatch(&hello("0.2.9", &h, 1), "0.3.0").as_deref(),
            Some("compute 0.2.9, this daemon is 0.3.0")
        );
        assert_eq!(mismatch(&hello("0.2.9", &h, 1), "0.3.0-dev"), None);
        let why = mismatch(&hello("0.3.0-dev", "sha256:00000000000000", 1), "0.3.0-dev")
            .unwrap_or_default();
        assert!(
            why.starts_with(
                "compute 0.3.0-dev has protocol schema sha256:000000000000..., this daemon"
            ),
            "{why}"
        );
        assert_eq!(
            mismatch(&hello("0.3.0", &h, 2), "0.3.0").as_deref(),
            Some("protocol 2, this daemon speaks 1")
        );
    }
}
