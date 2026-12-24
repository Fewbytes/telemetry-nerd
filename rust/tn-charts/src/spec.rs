//! Declarative chart spec + validator (port of `charts/spec.py`). Rules are errors, not taste
//! (spec §6.3).
//!
//! Every model has `model_validate(&Value)` (pydantic's lax Python-mode validation of a
//! `json.loads` value: defaults, coercions, `extra` ignored or forbidden as in Python, the
//! errors' loc/type/msg) and `model_dump() -> Value` (pydantic's field order; dump it with
//! `tn_model::pyjson::dumps` for Python's `json.dumps` text). `Serialize`/`Deserialize` go
//! through the two.

use std::collections::HashMap;

use serde_json::{Map, Value};
use tn_model::distribution::{DEFAULT_QUANTILES, QUANTILE_CHOICES};
use tn_model::pyjson::format_g;

use crate::dataview::SignalViews;
use crate::lit_enum;
use crate::pyd::{self, Cx, ValidationError, fv, oiv, osv};
use crate::units::{Lookup, infer_unit_with_provenance};
use crate::yview::{Author, MAX_SUGGESTIONS, YView};

pub const LINE_SERIES_BUDGET: usize = 5;
pub const MAX_QUANTILES: usize = 4;
pub const FACET_BUDGET: i64 = 12;
pub const MAX_WINDOWS: usize = 4;

lit_enum!(Mark {
    LineEnvelope = "line+envelope",
    Heatmap = "heatmap",
    Percentiles = "percentiles",
    Histogram = "histogram",
    Ecdf = "ecdf",
    QuantileCurve = "quantile_curve",
    Ccdf = "ccdf",
    Qq = "qq",
    Spectrum = "spectrum",
    Spectrogram = "spectrogram",
    Spc = "spc",
    Seasonal = "seasonal",
    Fleet = "fleet",
    Littles = "littles",
    Bar = "bar",
});

pub const SPECTRAL_MARKS: &[Mark] = &[Mark::Spectrum, Mark::Spectrogram];
pub const WINDOW_MARKS: &[Mark] = &[
    Mark::Histogram,
    Mark::Ecdf,
    Mark::QuantileCurve,
    Mark::Ccdf,
    Mark::Qq,
];
/// marks that draw a windowless sample dataset (representation "samples")
pub const SAMPLE_MARKS: &[Mark] = &[
    Mark::Ecdf,
    Mark::QuantileCurve,
    Mark::Ccdf,
    Mark::Qq,
    Mark::Histogram,
    Mark::Heatmap,
    Mark::Bar,
];
pub const DISTRIBUTION_MARKS: &[Mark] = &[
    Mark::Heatmap,
    Mark::Percentiles,
    Mark::Histogram,
    Mark::Ecdf,
    Mark::QuantileCurve,
    Mark::Ccdf,
    Mark::Qq,
];

/// `model/discovery.py` MetricType
pub const METRIC_TYPES: &[&str] = &[
    "counter",
    "gauge",
    "histogram",
    "summary",
    "gaugehistogram",
    "info",
    "stateset",
];

lit_enum!(BarOrder {
    Descending = "descending",
    Given = "given",
});
lit_enum!(BarScale {
    Linear = "linear",
    Log = "log",
});
lit_enum!(HeatColor {
    Count = "count",
    Density = "density",
});
lit_enum!(Role {
    Main = "main",
    Context = "context",
});
lit_enum!(LineKind {
    Limit = "limit",
    Threshold = "threshold",
    Reference = "reference",
});
lit_enum!(Tone {
    Bad = "bad",
    Warn = "warn",
    Info = "info",
});
lit_enum!(ReframeKind {
    Substitute = "substitute",
    PercentOfLimit = "percent_of_limit",
    Headroom = "headroom",
});
lit_enum!(RangeMode {
    Data = "data",
    Reference = "reference",
    Semantic = "semantic",
});
lit_enum!(RefMode {
    Previous = "previous",
    Week = "week",
    Profile = "profile",
});
lit_enum!(AutoTransform {
    Rate = "rate",
    Reframe = "reframe",
    Rescope = "rescope",
});
lit_enum!(PointSize {
    S = "S",
    M = "M",
    L = "L",
    Xl = "XL",
});
lit_enum!(Severity {
    Error = "error",
    Warning = "warning",
});

/// An ordered `dict[str, T]` (Python's insertion order is the dump order).
#[derive(Clone, Debug, PartialEq)]
pub struct Dict<T>(pub Vec<(String, T)>);

impl<T> Default for Dict<T> {
    fn default() -> Dict<T> {
        Dict(Vec::new())
    }
}

impl<T> Dict<T> {
    pub fn get(&self, k: &str) -> Option<&T> {
        self.0.iter().find(|(a, _)| a == k).map(|(_, v)| v)
    }

    /// `d[k] = v`: replaces in place, else appends.
    pub fn insert(&mut self, k: &str, v: T) {
        match self.0.iter_mut().find(|(a, _)| a == k) {
            Some(slot) => slot.1 = v,
            None => self.0.push((k.to_string(), v)),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn dump(&self, f: impl Fn(&T) -> Value) -> Value {
        Value::Object(self.0.iter().map(|(k, v)| (k.clone(), f(v))).collect())
    }
}

fn str_list(cx: &mut Cx, v: &Value) -> Option<Vec<String>> {
    pyd::list(cx, v, None, None, pyd::string)
}

fn nstr(cx: &mut Cx, v: &Value) -> Option<Option<String>> {
    pyd::nullable(cx, v, pyd::string)
}

fn nfloat(cx: &mut Cx, v: &Value) -> Option<Option<f64>> {
    pyd::nullable(cx, v, pyd::float)
}

fn nint(cx: &mut Cx, v: &Value) -> Option<Option<i64>> {
    pyd::nullable(cx, v, pyd::int)
}

fn ndict(cx: &mut Cx, v: &Value) -> Option<Option<Map<String, Value>>> {
    pyd::nullable(cx, v, pyd::any_dict)
}

fn odict(x: &Option<Map<String, Value>>) -> Value {
    x.as_ref().map_or(Value::Null, |m| Value::Object(m.clone()))
}

fn strs(x: &[String]) -> Value {
    Value::Array(x.iter().map(|s| Value::String(s.clone())).collect())
}

/// Builds a model's dump in field order.
struct Dump(Map<String, Value>);

impl Dump {
    fn new() -> Dump {
        Dump(Map::new())
    }
    fn f(mut self, k: &str, v: impl Into<Value>) -> Dump {
        self.0.insert(k.into(), v.into());
        self
    }
    fn done(self) -> Value {
        Value::Object(self.0)
    }
}

/// Validates a model's fields: `$body` evaluates each field to an `Option`; any recorded error
/// fails the model before its after-validator runs.
macro_rules! fields_ok {
    ($cx:ident, $before:ident) => {
        if $cx.n_errors() > $before {
            return None;
        }
    };
}

/// One row's `[lo, hi]` whisker of a bar column, None where there is none.
pub type Interval = Option<(f64, f64)>;

/// Bar mark rules of spec section 3: amounts from a zero baseline on a linear scale, or
/// declared ratios from 1 on a log scale (`validate` refuses any other form).
#[derive(Clone, Debug, PartialEq)]
pub struct BarSpec {
    pub order: BarOrder,
    pub baseline: f64,
    pub scale: BarScale,
    /// per column, the caller's [lo, hi] per row (None where there is none)
    pub intervals: Option<Dict<Vec<Interval>>>,
    pub suspected_ratio: bool,
}

impl Default for BarSpec {
    fn default() -> BarSpec {
        BarSpec {
            order: BarOrder::Descending,
            baseline: 0.0,
            scale: BarScale::Linear,
            intervals: None,
            suspected_ratio: false,
        }
    }
}

impl BarSpec {
    /// `RATIO_BARS`: baseline 1 on a log scale.
    pub fn ratio_bars() -> BarSpec {
        BarSpec {
            baseline: 1.0,
            scale: BarScale::Log,
            ..BarSpec::default()
        }
    }

    pub fn ratio(&self) -> bool {
        self.baseline == 1.0 && self.scale == BarScale::Log
    }

    pub fn model_validate(v: &Value) -> Result<BarSpec, ValidationError> {
        pyd::run("BarSpec", |cx| BarSpec::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<BarSpec> {
        let m = pyd::model(cx, v, "BarSpec")?;
        let before = cx.n_errors();
        let d = BarSpec::default();
        let order = pyd::opt(cx, m, "order", || d.order, BarOrder::validate);
        let baseline = pyd::opt(cx, m, "baseline", || 0.0, pyd::float);
        let scale = pyd::opt(cx, m, "scale", || d.scale, BarScale::validate);
        let intervals = pyd::opt(
            cx,
            m,
            "intervals",
            || None,
            |cx, v| {
                pyd::nullable(cx, v, |cx, v| {
                    pyd::dict(cx, v, |cx, v| {
                        pyd::list(cx, v, None, None, |cx, v| {
                            pyd::nullable(cx, v, pyd::float_pair)
                        })
                    })
                    .map(Dict)
                })
            },
        );
        let suspected_ratio = pyd::opt(cx, m, "suspected_ratio", || false, pyd::boolean);
        fields_ok!(cx, before);
        Some(BarSpec {
            order: order?,
            baseline: baseline?,
            scale: scale?,
            intervals: intervals?,
            suspected_ratio: suspected_ratio?,
        })
    }

    pub fn model_dump(&self) -> Value {
        let intervals = self.intervals.as_ref().map_or(Value::Null, |d| {
            d.dump(|rows| {
                Value::Array(
                    rows.iter()
                        .map(|r| r.map_or(Value::Null, |(a, b)| Value::Array(vec![fv(a), fv(b)])))
                        .collect(),
                )
            })
        });
        Dump::new()
            .f("order", self.order)
            .f("baseline", fv(self.baseline))
            .f("scale", self.scale)
            .f("intervals", intervals)
            .f("suspected_ratio", self.suspected_ratio)
            .done()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub start_ms: i64,
    pub end_ms: i64,
    pub label: String,
}

impl Window {
    pub fn new(start_ms: i64, end_ms: i64, label: &str) -> Window {
        Window {
            start_ms,
            end_ms,
            label: label.into(),
        }
    }

    pub fn model_validate(v: &Value) -> Result<Window, ValidationError> {
        pyd::run("Window", |cx| Window::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<Window> {
        let m = pyd::model(cx, v, "Window")?;
        let before = cx.n_errors();
        let start_ms = pyd::req(cx, m, "start_ms", pyd::int);
        let end_ms = pyd::req(cx, m, "end_ms", pyd::int);
        let label = pyd::opt(cx, m, "label", String::new, pyd::string);
        fields_ok!(cx, before);
        Some(Window {
            start_ms: start_ms?,
            end_ms: end_ms?,
            label: label?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("start_ms", self.start_ms)
            .f("end_ms", self.end_ms)
            .f("label", self.label.clone())
            .done()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub mark: Mark,
    pub data: String,
    /// histogram/ecdf: windows compared
    pub windows: Vec<Window>,
    /// samples: the columns compared, no time
    pub columns: Vec<String>,
    /// heatmap colour
    pub color: HeatColor,
    /// percentiles: which bands (also the initial chips of a heatmap's percentile view)
    pub quantiles: Vec<f64>,
    /// context: the raw series behind a filtered panel
    pub role: Role,
    /// spectrogram window (explicit in provenance)
    pub segment_ms: Option<i64>,
    /// `ge=0, lt=0.95`
    pub overlap: Option<f64>,
    pub min_period_ms: Option<i64>,
    pub max_period_ms: Option<i64>,
    pub seasonal: Option<Map<String, Value>>,
    pub spc: Option<Map<String, Value>>,
    pub fleet: Option<Map<String, Value>>,
    pub littles: Option<Map<String, Value>>,
    /// over the line budget (14y): {"keep": [...], "total": n, "rank": ..., "note": ...}
    pub top: Option<Map<String, Value>>,
    /// read only by the bar mark
    pub bar: BarSpec,
}

impl Layer {
    pub fn new(mark: Mark, data: &str) -> Layer {
        Layer {
            mark,
            data: data.into(),
            windows: vec![],
            columns: vec![],
            color: HeatColor::Count,
            quantiles: DEFAULT_QUANTILES.to_vec(),
            role: Role::Main,
            segment_ms: None,
            overlap: None,
            min_period_ms: None,
            max_period_ms: None,
            seasonal: None,
            spc: None,
            fleet: None,
            littles: None,
            top: None,
            bar: BarSpec::default(),
        }
    }

    pub fn model_validate(v: &Value) -> Result<Layer, ValidationError> {
        pyd::run("Layer", |cx| Layer::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<Layer> {
        let m = pyd::model(cx, v, "Layer")?;
        let before = cx.n_errors();
        let mark = pyd::req(cx, m, "mark", Mark::validate);
        let data = pyd::req(cx, m, "data", pyd::string);
        let windows = pyd::opt(cx, m, "windows", Vec::new, |cx, v| {
            pyd::list(cx, v, None, None, Window::validate)
        });
        let columns = pyd::opt(cx, m, "columns", Vec::new, str_list);
        let color = pyd::opt(cx, m, "color", || HeatColor::Count, HeatColor::validate);
        let quantiles = pyd::opt(
            cx,
            m,
            "quantiles",
            || DEFAULT_QUANTILES.to_vec(),
            |cx, v| pyd::list(cx, v, None, None, pyd::float),
        );
        let role = pyd::opt(cx, m, "role", || Role::Main, Role::validate);
        let segment_ms = pyd::opt(cx, m, "segment_ms", || None, nint);
        let overlap = pyd::opt(
            cx,
            m,
            "overlap",
            || None,
            |cx, v| {
                pyd::nullable(cx, v, |cx, v| {
                    let x = pyd::float(cx, v)?;
                    if x.partial_cmp(&0.0).is_none_or(|o| o.is_lt()) {
                        cx.err(
                            "greater_than_equal",
                            "Input should be greater than or equal to 0",
                        );
                        return None;
                    }
                    if x.partial_cmp(&0.95).is_none_or(|o| o.is_ge()) {
                        cx.err("less_than", "Input should be less than 0.95");
                        return None;
                    }
                    Some(x)
                })
            },
        );
        let min_period_ms = pyd::opt(cx, m, "min_period_ms", || None, nint);
        let max_period_ms = pyd::opt(cx, m, "max_period_ms", || None, nint);
        let seasonal = pyd::opt(cx, m, "seasonal", || None, ndict);
        let spc = pyd::opt(cx, m, "spc", || None, ndict);
        let fleet = pyd::opt(cx, m, "fleet", || None, ndict);
        let littles = pyd::opt(cx, m, "littles", || None, ndict);
        let top = pyd::opt(cx, m, "top", || None, ndict);
        let bar = pyd::opt(cx, m, "bar", BarSpec::default, BarSpec::validate);
        fields_ok!(cx, before);
        Some(Layer {
            mark: mark?,
            data: data?,
            windows: windows?,
            columns: columns?,
            color: color?,
            quantiles: quantiles?,
            role: role?,
            segment_ms: segment_ms?,
            overlap: overlap?,
            min_period_ms: min_period_ms?,
            max_period_ms: max_period_ms?,
            seasonal: seasonal?,
            spc: spc?,
            fleet: fleet?,
            littles: littles?,
            top: top?,
            bar: bar?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("mark", self.mark)
            .f("data", self.data.clone())
            .f(
                "windows",
                Value::Array(self.windows.iter().map(Window::model_dump).collect()),
            )
            .f("columns", strs(&self.columns))
            .f("color", self.color)
            .f(
                "quantiles",
                Value::Array(self.quantiles.iter().map(|q| fv(*q)).collect()),
            )
            .f("role", self.role)
            .f("segment_ms", oiv(self.segment_ms))
            .f("overlap", pyd::ofv(self.overlap))
            .f("min_period_ms", oiv(self.min_period_ms))
            .f("max_period_ms", oiv(self.max_period_ms))
            .f("seasonal", odict(&self.seasonal))
            .f("spc", odict(&self.spc))
            .f("fleet", odict(&self.fleet))
            .f("littles", odict(&self.littles))
            .f("top", odict(&self.top))
            .f("bar", self.bar.model_dump())
            .done()
    }
}

/// A line drawn on a panel from catalog context (bead 2as.15): a hard limit, a threshold or a
/// reference series.
#[derive(Clone, Debug, PartialEq)]
pub struct YLimit {
    pub metric: String,
    /// time dataset of the target; None for a constant
    pub dataset: Option<String>,
    /// the largest value on the line: what the y range must include for a limit
    pub hi: f64,
    /// how the context was derived, shown on hover
    pub basis: String,
    pub kind: LineKind,
    pub label: Option<String>,
    pub origin: Option<String>,
    pub confidence: Option<f64>,
    pub tone: Option<Tone>,
    /// a constant threshold
    pub value: Option<f64>,
}

impl YLimit {
    pub fn new(metric: &str, hi: f64) -> YLimit {
        YLimit {
            metric: metric.into(),
            dataset: None,
            hi,
            basis: "bounded_by".into(),
            kind: LineKind::Limit,
            label: None,
            origin: None,
            confidence: None,
            tone: None,
            value: None,
        }
    }

    pub fn model_validate(v: &Value) -> Result<YLimit, ValidationError> {
        pyd::run("YLimit", |cx| YLimit::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<YLimit> {
        let m = pyd::model(cx, v, "YLimit")?;
        let before = cx.n_errors();
        let metric = pyd::req(cx, m, "metric", pyd::string);
        let dataset = pyd::opt(cx, m, "dataset", || None, nstr);
        let hi = pyd::req(cx, m, "hi", pyd::float);
        let basis = pyd::opt(cx, m, "basis", || "bounded_by".into(), pyd::string);
        let kind = pyd::opt(cx, m, "kind", || LineKind::Limit, LineKind::validate);
        let label = pyd::opt(cx, m, "label", || None, nstr);
        let origin = pyd::opt(cx, m, "origin", || None, nstr);
        let confidence = pyd::opt(cx, m, "confidence", || None, nfloat);
        let tone = pyd::opt(
            cx,
            m,
            "tone",
            || None,
            |cx, v| pyd::nullable(cx, v, Tone::validate),
        );
        let value = pyd::opt(cx, m, "value", || None, nfloat);
        fields_ok!(cx, before);
        Some(YLimit {
            metric: metric?,
            dataset: dataset?,
            hi: hi?,
            basis: basis?,
            kind: kind?,
            label: label?,
            origin: origin?,
            confidence: confidence?,
            tone: tone?,
            value: value?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("metric", self.metric.clone())
            .f("dataset", osv(&self.dataset))
            .f("hi", fv(self.hi))
            .f("basis", self.basis.clone())
            .f("kind", self.kind)
            .f("label", osv(&self.label))
            .f("origin", osv(&self.origin))
            .f("confidence", pyd::ofv(self.confidence))
            .f("tone", self.tone.map_or(Value::Null, Value::from))
            .f("value", pyd::ofv(self.value))
            .done()
    }
}

/// A proposed way to show this metric so the picture carries its own context.
#[derive(Clone, Debug, PartialEq)]
pub struct YReframe {
    pub title: String,
    pub reason: String,
    pub basis: String,
    /// the replacement expression over the same window and step
    pub expr: String,
    pub kind: ReframeKind,
    pub unit: Option<String>,
}

impl YReframe {
    pub fn model_validate(v: &Value) -> Result<YReframe, ValidationError> {
        pyd::run("YReframe", |cx| YReframe::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<YReframe> {
        let m = pyd::model(cx, v, "YReframe")?;
        let before = cx.n_errors();
        let title = pyd::req(cx, m, "title", pyd::string);
        let reason = pyd::req(cx, m, "reason", pyd::string);
        let basis = pyd::req(cx, m, "basis", pyd::string);
        let expr = pyd::req(cx, m, "expr", pyd::string);
        let kind = pyd::req(cx, m, "kind", ReframeKind::validate);
        let unit = pyd::opt(cx, m, "unit", || None, nstr);
        fields_ok!(cx, before);
        Some(YReframe {
            title: title?,
            reason: reason?,
            basis: basis?,
            expr: expr?,
            kind: kind?,
            unit: unit?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("title", self.title.clone())
            .f("reason", self.reason.clone())
            .f("basis", self.basis.clone())
            .f("expr", self.expr.clone())
            .f("kind", self.kind)
            .f("unit", osv(&self.unit))
            .done()
    }
}

/// Operating range (robust, long window); filled by the T1 operating profile.
#[derive(Clone, Debug, PartialEq)]
pub struct YProfile {
    pub lo: f64,
    pub hi: f64,
    pub label: String,
}

impl YProfile {
    pub fn model_validate(v: &Value) -> Result<YProfile, ValidationError> {
        pyd::run("YProfile", |cx| YProfile::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<YProfile> {
        let m = pyd::model(cx, v, "YProfile")?;
        let before = cx.n_errors();
        let lo = pyd::req(cx, m, "lo", pyd::float);
        let hi = pyd::req(cx, m, "hi", pyd::float);
        let label = pyd::opt(cx, m, "label", || "normal range".into(), pyd::string);
        fields_ok!(cx, before);
        Some(YProfile {
            lo: lo?,
            hi: hi?,
            label: label?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("lo", fv(self.lo))
            .f("hi", fv(self.hi))
            .f("label", self.label.clone())
            .done()
    }
}

/// Observed characteristic range from a sample scan: descriptive, never a bound.
#[derive(Clone, Debug, PartialEq)]
pub struct YTypical {
    pub lo: f64,
    pub hi: f64,
    pub label: String,
    /// one line: window, quantiles, samples, when
    pub basis: String,
}

impl YTypical {
    pub fn model_validate(v: &Value) -> Result<YTypical, ValidationError> {
        pyd::run("YTypical", |cx| YTypical::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<YTypical> {
        let m = pyd::model(cx, v, "YTypical")?;
        let before = cx.n_errors();
        let lo = pyd::req(cx, m, "lo", pyd::float);
        let hi = pyd::req(cx, m, "hi", pyd::float);
        let label = pyd::opt(cx, m, "label", || "typical range".into(), pyd::string);
        let basis = pyd::req(cx, m, "basis", pyd::string);
        fields_ok!(cx, before);
        Some(YTypical {
            lo: lo?,
            hi: hi?,
            label: label?,
            basis: basis?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("lo", fv(self.lo))
            .f("hi", fv(self.hi))
            .f("label", self.label.clone())
            .f("basis", self.basis.clone())
            .done()
    }
}

/// Catalog-derived inputs to the y range. A reference exists when a limit or profile does.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct YContext {
    pub natural_lo: Option<f64>,
    pub natural_hi: Option<f64>,
    /// the catalog claim the natural bounds came from
    pub bounds: Option<String>,
    /// catalog origin, "rule" (derived), or "claude" (asserted)
    pub bounds_origin: Option<String>,
    /// one line: why the bounds hold
    pub bounds_basis: Option<String>,
    /// of a derived bound; None = the catalog's own claim
    pub bounds_confidence: Option<f64>,
    /// every context line: limits, thresholds, references
    pub lines: Vec<YLimit>,
    pub reframes: Vec<YReframe>,
    pub profile: Option<YProfile>,
    /// the catalog's observed range (scan), not a bound
    pub typical: Option<YTypical>,
    /// honest gaps, shown to the user
    pub notes: Vec<String>,
}

impl YContext {
    /// The strongest hard limit (largest value; the first of equals): the computed `limit`.
    pub fn limit(&self) -> Option<&YLimit> {
        let mut best: Option<&YLimit> = None;
        for ln in self.lines.iter().filter(|l| l.kind == LineKind::Limit) {
            // Python's max(key=...): a later item replaces only when strictly greater
            if best.is_none_or(|b| ln.hi > b.hi) {
                best = Some(ln);
            }
        }
        best
    }

    pub fn has_reference(&self) -> bool {
        self.limit().is_some() || self.profile.is_some()
    }

    pub fn model_validate(v: &Value) -> Result<YContext, ValidationError> {
        pyd::run("YContext", |cx| YContext::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<YContext> {
        // before-validator: panels stored before context lines carried one `limit`
        let migrated;
        let v = match v {
            Value::Object(m)
                if tn_model::pyjson::truthy(m.get("limit"))
                    && !tn_model::pyjson::truthy(m.get("lines")) =>
            {
                let mut m = m.clone();
                let limit = m.get("limit").cloned().unwrap_or(Value::Null);
                m.insert("lines".into(), Value::Array(vec![limit]));
                migrated = Value::Object(m);
                &migrated
            }
            _ => v,
        };
        let m = pyd::model(cx, v, "YContext")?;
        let before = cx.n_errors();
        let natural_lo = pyd::opt(cx, m, "natural_lo", || None, nfloat);
        let natural_hi = pyd::opt(cx, m, "natural_hi", || None, nfloat);
        let bounds = pyd::opt(cx, m, "bounds", || None, nstr);
        let bounds_origin = pyd::opt(cx, m, "bounds_origin", || None, nstr);
        let bounds_basis = pyd::opt(cx, m, "bounds_basis", || None, nstr);
        let bounds_confidence = pyd::opt(cx, m, "bounds_confidence", || None, nfloat);
        let lines = pyd::opt(cx, m, "lines", Vec::new, |cx, v| {
            pyd::list(cx, v, None, None, YLimit::validate)
        });
        let reframes = pyd::opt(cx, m, "reframes", Vec::new, |cx, v| {
            pyd::list(cx, v, None, None, YReframe::validate)
        });
        let profile = pyd::opt(
            cx,
            m,
            "profile",
            || None,
            |cx, v| pyd::nullable(cx, v, YProfile::validate),
        );
        let typical = pyd::opt(
            cx,
            m,
            "typical",
            || None,
            |cx, v| pyd::nullable(cx, v, YTypical::validate),
        );
        let notes = pyd::opt(cx, m, "notes", Vec::new, str_list);
        fields_ok!(cx, before);
        Some(YContext {
            natural_lo: natural_lo?,
            natural_hi: natural_hi?,
            bounds: bounds?,
            bounds_origin: bounds_origin?,
            bounds_basis: bounds_basis?,
            bounds_confidence: bounds_confidence?,
            lines: lines?,
            reframes: reframes?,
            profile: profile?,
            typical: typical?,
            notes: notes?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("natural_lo", pyd::ofv(self.natural_lo))
            .f("natural_hi", pyd::ofv(self.natural_hi))
            .f("bounds", osv(&self.bounds))
            .f("bounds_origin", osv(&self.bounds_origin))
            .f("bounds_basis", osv(&self.bounds_basis))
            .f("bounds_confidence", pyd::ofv(self.bounds_confidence))
            .f(
                "lines",
                Value::Array(self.lines.iter().map(YLimit::model_dump).collect()),
            )
            .f(
                "reframes",
                Value::Array(self.reframes.iter().map(YReframe::model_dump).collect()),
            )
            .f(
                "profile",
                self.profile
                    .as_ref()
                    .map_or(Value::Null, YProfile::model_dump),
            )
            .f(
                "typical",
                self.typical
                    .as_ref()
                    .map_or(Value::Null, YTypical::model_dump),
            )
            .f("notes", strs(&self.notes))
            .f(
                "limit",
                self.limit().map_or(Value::Null, YLimit::model_dump),
            )
            .done()
    }
}

/// Natural bounds Claude vouches for on a derived expression. None = open side.
#[derive(Clone, Debug, PartialEq)]
pub struct AssertedBounds {
    pub lo: Option<f64>,
    pub hi: Option<f64>,
    pub by: String,
}

impl AssertedBounds {
    pub fn model_validate(v: &Value) -> Result<AssertedBounds, ValidationError> {
        pyd::run("AssertedBounds", |cx| AssertedBounds::validate(cx, v))
    }

    /// `AssertedBounds(lo=..., hi=..., by=...)`.
    pub fn new(
        lo: Option<f64>,
        hi: Option<f64>,
        by: &str,
    ) -> Result<AssertedBounds, ValidationError> {
        let mut m = Map::new();
        m.insert("lo".into(), pyd::ofv(lo));
        m.insert("hi".into(), pyd::ofv(hi));
        m.insert("by".into(), Value::String(by.into()));
        AssertedBounds::model_validate(&Value::Object(m))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<AssertedBounds> {
        let m = pyd::model(cx, v, "AssertedBounds")?;
        let before = cx.n_errors();
        let lo = pyd::opt(
            cx,
            m,
            "lo",
            || None,
            |cx, v| pyd::nullable(cx, v, pyd::finite_float),
        );
        let hi = pyd::opt(
            cx,
            m,
            "hi",
            || None,
            |cx, v| pyd::nullable(cx, v, pyd::finite_float),
        );
        let by = pyd::opt(cx, m, "by", || "claude".into(), pyd::string);
        pyd::forbid_extra(cx, m, &["lo", "hi", "by"]);
        fields_ok!(cx, before);
        let b = AssertedBounds {
            lo: lo?,
            hi: hi?,
            by: by?,
        };
        let problem = match (b.lo, b.hi) {
            (None, None) => Some("bounds need bounds_lo, bounds_hi or both"),
            (Some(lo), Some(hi)) if lo.partial_cmp(&hi).is_none_or(|o| o.is_ge()) => {
                Some("bounds need bounds_lo < bounds_hi")
            }
            _ => None,
        };
        if let Some(p) = problem {
            cx.err("value_error", format!("Value error, {p}"));
            return None;
        }
        Some(b)
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("lo", pyd::ofv(self.lo))
            .f("hi", pyd::ofv(self.hi))
            .f("by", self.by.clone())
            .done()
    }
}

/// The metric type the caller vouches for (counter, gauge, histogram...), with who said so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssertedMetricType {
    /// one of `METRIC_TYPES`
    pub kind: String,
    pub by: String,
}

impl AssertedMetricType {
    pub fn model_validate(v: &Value) -> Result<AssertedMetricType, ValidationError> {
        pyd::run("AssertedMetricType", |cx| {
            AssertedMetricType::validate(cx, v)
        })
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<AssertedMetricType> {
        let m = pyd::model(cx, v, "AssertedMetricType")?;
        let before = cx.n_errors();
        let kind = pyd::req(cx, m, "type", |cx, v| pyd::literal(cx, v, METRIC_TYPES));
        let by = pyd::opt(cx, m, "by", || "claude".into(), pyd::string);
        pyd::forbid_extra(cx, m, &["type", "by"]);
        fields_ok!(cx, before);
        Some(AssertedMetricType {
            kind: kind?.to_string(),
            by: by?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("type", self.kind.clone())
            .f("by", self.by.clone())
            .done()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct YAxis {
    pub range_mode: RangeMode,
    pub unit: Option<String>,
    /// where `unit` came from; None means an unknown unit (UI labels that honestly)
    pub unit_provenance: Option<String>,
    pub label: Option<String>,
    /// Claude's suggestions (at most `MAX_SUGGESTIONS`)
    pub views: Vec<YView>,
    /// the user's pick; None = auto
    pub selected: Option<YView>,
    pub context: Option<YContext>,
    /// kept so a refreshed context re-applies it
    pub asserted_bounds: Option<AssertedBounds>,
    /// caller-supplied provenance, as for unit
    pub asserted_type: Option<AssertedMetricType>,
}

impl Default for YAxis {
    fn default() -> YAxis {
        YAxis {
            range_mode: RangeMode::Data,
            unit: None,
            unit_provenance: None,
            label: None,
            views: vec![],
            selected: None,
            context: None,
            asserted_bounds: None,
            asserted_type: None,
        }
    }
}

impl YAxis {
    pub fn model_validate(v: &Value) -> Result<YAxis, ValidationError> {
        pyd::run("YAxis", |cx| YAxis::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<YAxis> {
        let m = pyd::model(cx, v, "YAxis")?;
        let before = cx.n_errors();
        let range_mode = pyd::opt(cx, m, "range_mode", || RangeMode::Data, RangeMode::validate);
        let unit = pyd::opt(cx, m, "unit", || None, nstr);
        let unit_provenance = pyd::opt(cx, m, "unit_provenance", || None, nstr);
        let label = pyd::opt(cx, m, "label", || None, nstr);
        let views = pyd::opt(cx, m, "views", Vec::new, |cx, v| {
            pyd::list(cx, v, None, Some(MAX_SUGGESTIONS), YView::validate)
        });
        let selected = pyd::opt(
            cx,
            m,
            "selected",
            || None,
            |cx, v| pyd::nullable(cx, v, YView::validate),
        );
        let context = pyd::opt(
            cx,
            m,
            "context",
            || None,
            |cx, v| pyd::nullable(cx, v, YContext::validate),
        );
        let asserted_bounds = pyd::opt(
            cx,
            m,
            "asserted_bounds",
            || None,
            |cx, v| pyd::nullable(cx, v, AssertedBounds::validate),
        );
        let asserted_type = pyd::opt(
            cx,
            m,
            "asserted_type",
            || None,
            |cx, v| pyd::nullable(cx, v, AssertedMetricType::validate),
        );
        fields_ok!(cx, before);
        Some(YAxis {
            range_mode: range_mode?,
            unit: unit?,
            unit_provenance: unit_provenance?,
            label: label?,
            views: views?,
            selected: selected?,
            context: context?,
            asserted_bounds: asserted_bounds?,
            asserted_type: asserted_type?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("range_mode", self.range_mode)
            .f("unit", osv(&self.unit))
            .f("unit_provenance", osv(&self.unit_provenance))
            .f("label", osv(&self.label))
            .f(
                "views",
                Value::Array(self.views.iter().map(YView::model_dump).collect()),
            )
            .f(
                "selected",
                self.selected
                    .as_ref()
                    .map_or(Value::Null, YView::model_dump),
            )
            .f(
                "context",
                self.context
                    .as_ref()
                    .map_or(Value::Null, YContext::model_dump),
            )
            .f(
                "asserted_bounds",
                self.asserted_bounds
                    .as_ref()
                    .map_or(Value::Null, AssertedBounds::model_dump),
            )
            .f(
                "asserted_type",
                self.asserted_type
                    .as_ref()
                    .map_or(Value::Null, AssertedMetricType::model_dump),
            )
            .done()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reference {
    pub mode: RefMode,
    pub label: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub shift_ms: i64,
    /// time dataset over the reference window (same expr, step, source)
    pub series: String,
    /// distribution over the reference window (histogram-backed panels)
    pub dist: Option<String>,
    /// distribution over the panel window
    pub dist_current: Option<String>,
}

impl Reference {
    pub fn model_validate(v: &Value) -> Result<Reference, ValidationError> {
        pyd::run("Reference", |cx| Reference::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<Reference> {
        let m = pyd::model(cx, v, "Reference")?;
        let before = cx.n_errors();
        let mode = pyd::req(cx, m, "mode", RefMode::validate);
        let label = pyd::req(cx, m, "label", pyd::string);
        let start_ms = pyd::req(cx, m, "start_ms", pyd::int);
        let end_ms = pyd::req(cx, m, "end_ms", pyd::int);
        let shift_ms = pyd::req(cx, m, "shift_ms", pyd::int);
        let series = pyd::req(cx, m, "series", pyd::string);
        let dist = pyd::opt(cx, m, "dist", || None, nstr);
        let dist_current = pyd::opt(cx, m, "dist_current", || None, nstr);
        fields_ok!(cx, before);
        Some(Reference {
            mode: mode?,
            label: label?,
            start_ms: start_ms?,
            end_ms: end_ms?,
            shift_ms: shift_ms?,
            series: series?,
            dist: dist?,
            dist_current: dist_current?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("mode", self.mode)
            .f("label", self.label.clone())
            .f("start_ms", self.start_ms)
            .f("end_ms", self.end_ms)
            .f("shift_ms", self.shift_ms)
            .f("series", self.series.clone())
            .f("dist", osv(&self.dist))
            .f("dist_current", osv(&self.dist_current))
            .done()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Marginal {
    pub reference: RefMode,
    pub author: Author,
    /// at most 160 characters
    pub reason: Option<String>,
}

impl Marginal {
    pub fn model_validate(v: &Value) -> Result<Marginal, ValidationError> {
        pyd::run("Marginal", |cx| Marginal::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<Marginal> {
        let m = pyd::model(cx, v, "Marginal")?;
        let before = cx.n_errors();
        let reference = pyd::req(cx, m, "reference", RefMode::validate);
        let author = pyd::opt(cx, m, "author", || Author::User, Author::validate);
        let reason = pyd::opt(
            cx,
            m,
            "reason",
            || None,
            |cx, v| {
                pyd::nullable(cx, v, |cx, v| {
                    pyd::string_len(cx, v, false, None, Some(160))
                })
            },
        );
        fields_ok!(cx, before);
        Some(Marginal {
            reference: reference?,
            author: author?,
            reason: reason?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("reference", self.reference)
            .f("author", self.author)
            .f("reason", osv(&self.reason))
            .done()
    }
}

/// Reference layers drawn under/over the data (bead 2as.11). Each is drawn only if it exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overlays {
    /// seasonal normal band from the operating profile: a compute feature, off unless opted in
    pub normal: bool,
    /// physical limit line from a bounded_by relation
    pub limit: bool,
    /// the same window last week (costs a source fetch, so opt-in)
    pub ghost: bool,
}

impl Default for Overlays {
    fn default() -> Overlays {
        Overlays {
            normal: false,
            limit: true,
            ghost: false,
        }
    }
}

impl Overlays {
    pub fn model_validate(v: &Value) -> Result<Overlays, ValidationError> {
        pyd::run("Overlays", |cx| Overlays::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<Overlays> {
        let m = pyd::model(cx, v, "Overlays")?;
        let before = cx.n_errors();
        let normal = pyd::opt(cx, m, "normal", || false, pyd::boolean);
        let limit = pyd::opt(cx, m, "limit", || true, pyd::boolean);
        let ghost = pyd::opt(cx, m, "ghost", || false, pyd::boolean);
        fields_ok!(cx, before);
        Some(Overlays {
            normal: normal?,
            limit: limit?,
            ghost: ghost?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("normal", self.normal)
            .f("limit", self.limit)
            .f("ghost", self.ghost)
            .done()
    }
}

/// The panel shows a different form of the signal than the dataset it was asked to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoForm {
    pub transform: AutoTransform,
    /// what was asked for
    pub source_dataset: String,
    pub reason: String,
}

impl AutoForm {
    pub fn model_validate(v: &Value) -> Result<AutoForm, ValidationError> {
        pyd::run("AutoForm", |cx| AutoForm::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<AutoForm> {
        let m = pyd::model(cx, v, "AutoForm")?;
        let before = cx.n_errors();
        let transform = pyd::req(cx, m, "transform", AutoTransform::validate);
        let source_dataset = pyd::req(cx, m, "source_dataset", pyd::string);
        let reason = pyd::req(cx, m, "reason", pyd::string);
        fields_ok!(cx, before);
        Some(AutoForm {
            transform: transform?,
            source_dataset: source_dataset?,
            reason: reason?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("transform", self.transform)
            .f("source_dataset", self.source_dataset.clone())
            .f("reason", self.reason.clone())
            .done()
    }
}

/// The panel is one role of a panel group (bead czt.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupRef {
    pub id: String,
    pub role: String,
}

impl GroupRef {
    pub fn model_validate(v: &Value) -> Result<GroupRef, ValidationError> {
        pyd::run("GroupRef", |cx| GroupRef::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<GroupRef> {
        let m = pyd::model(cx, v, "GroupRef")?;
        let before = cx.n_errors();
        let id = pyd::req(cx, m, "id", pyd::string);
        let role = pyd::req(cx, m, "role", pyd::string);
        fields_ok!(cx, before);
        Some(GroupRef {
            id: id?,
            role: role?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("id", self.id.clone())
            .f("role", self.role.clone())
            .done()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChartSpec {
    /// at least one
    pub layers: Vec<Layer>,
    pub y: YAxis,
    pub references: Dict<Reference>,
    pub marginal: Option<Marginal>,
    /// filtered/raw data views (4ok.9)
    pub signal: Option<SignalViews>,
    pub overlays: Overlays,
    pub auto: Option<AutoForm>,
    pub group: Option<GroupRef>,
    /// the user's marker size; None = automatic
    pub point_size: Option<PointSize>,
    /// distribution panel: the question each view was drawn to answer
    pub view_questions: Dict<String>,
}

impl ChartSpec {
    /// A spec with these layers and every other field at its default (not validated: Python's
    /// `ChartSpec(layers=[])` is refused, see `model_validate`).
    pub fn new(layers: Vec<Layer>) -> ChartSpec {
        ChartSpec {
            layers,
            y: YAxis::default(),
            references: Dict::default(),
            marginal: None,
            signal: None,
            overlays: Overlays::default(),
            auto: None,
            group: None,
            point_size: None,
            view_questions: Dict::default(),
        }
    }

    pub fn model_validate(v: &Value) -> Result<ChartSpec, ValidationError> {
        pyd::run("ChartSpec", |cx| ChartSpec::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<ChartSpec> {
        let m = pyd::model(cx, v, "ChartSpec")?;
        let before = cx.n_errors();
        let layers = pyd::req(cx, m, "layers", |cx, v| {
            pyd::list(cx, v, Some(1), None, Layer::validate)
        });
        let y = pyd::opt(cx, m, "y", YAxis::default, YAxis::validate);
        let references = pyd::opt(cx, m, "references", Dict::default, |cx, v| {
            pyd::dict(cx, v, Reference::validate).map(Dict)
        });
        let marginal = pyd::opt(
            cx,
            m,
            "marginal",
            || None,
            |cx, v| pyd::nullable(cx, v, Marginal::validate),
        );
        let signal = pyd::opt(
            cx,
            m,
            "signal",
            || None,
            |cx, v| pyd::nullable(cx, v, SignalViews::validate),
        );
        let overlays = pyd::opt(cx, m, "overlays", Overlays::default, Overlays::validate);
        let auto = pyd::opt(
            cx,
            m,
            "auto",
            || None,
            |cx, v| pyd::nullable(cx, v, AutoForm::validate),
        );
        let group = pyd::opt(
            cx,
            m,
            "group",
            || None,
            |cx, v| pyd::nullable(cx, v, GroupRef::validate),
        );
        let point_size = pyd::opt(
            cx,
            m,
            "point_size",
            || None,
            |cx, v| pyd::nullable(cx, v, PointSize::validate),
        );
        let view_questions = pyd::opt(cx, m, "view_questions", Dict::default, |cx, v| {
            pyd::dict(cx, v, pyd::string).map(Dict)
        });
        fields_ok!(cx, before);
        Some(ChartSpec {
            layers: layers?,
            y: y?,
            references: references?,
            marginal: marginal?,
            signal: signal?,
            overlays: overlays?,
            auto: auto?,
            group: group?,
            point_size: point_size?,
            view_questions: view_questions?,
        })
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f(
                "layers",
                Value::Array(self.layers.iter().map(Layer::model_dump).collect()),
            )
            .f("y", self.y.model_dump())
            .f("references", self.references.dump(Reference::model_dump))
            .f(
                "marginal",
                self.marginal
                    .as_ref()
                    .map_or(Value::Null, Marginal::model_dump),
            )
            .f(
                "signal",
                self.signal
                    .as_ref()
                    .map_or(Value::Null, SignalViews::model_dump),
            )
            .f("overlays", self.overlays.model_dump())
            .f(
                "auto",
                self.auto.as_ref().map_or(Value::Null, AutoForm::model_dump),
            )
            .f(
                "group",
                self.group
                    .as_ref()
                    .map_or(Value::Null, GroupRef::model_dump),
            )
            .f(
                "point_size",
                self.point_size.map_or(Value::Null, Value::from),
            )
            .f(
                "view_questions",
                self.view_questions.dump(|s| Value::String(s.clone())),
            )
            .done()
    }

    /// `json.dumps(spec.model_dump())`.
    pub fn dump_json(&self) -> String {
        tn_model::pyjson::dumps(&self.model_dump())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationIssue {
    pub rule: String,
    pub message: String,
    pub severity: Severity,
}

impl ValidationIssue {
    pub fn new(rule: &str, severity: Severity, message: impl Into<String>) -> ValidationIssue {
        ValidationIssue {
            rule: rule.into(),
            message: message.into(),
            severity,
        }
    }

    pub fn model_dump(&self) -> Value {
        Dump::new()
            .f("rule", self.rule.clone())
            .f("message", self.message.clone())
            .f("severity", self.severity)
            .done()
    }
}

crate::serde_via_model!(BarSpec);
crate::serde_via_model!(Window);
crate::serde_via_model!(Layer);
crate::serde_via_model!(YLimit);
crate::serde_via_model!(YReframe);
crate::serde_via_model!(YProfile);
crate::serde_via_model!(YTypical);
crate::serde_via_model!(YContext);
crate::serde_via_model!(AssertedBounds);
crate::serde_via_model!(AssertedMetricType);
crate::serde_via_model!(YAxis);
crate::serde_via_model!(Reference);
crate::serde_via_model!(Marginal);
crate::serde_via_model!(Overlays);
crate::serde_via_model!(AutoForm);
crate::serde_via_model!(GroupRef);
crate::serde_via_model!(ChartSpec);

/// Units come from the metric catalog via `lookup` (`name_facts::facts_from_name` for the
/// rule-only default). An explicit `unit` always wins, with the given provenance.
pub fn auto_spec(
    dataset_id: &str,
    expr: Option<&str>,
    unit: Option<&str>,
    unit_provenance: Option<&str>,
    representation: &str,
    lookup: Lookup,
) -> ChartSpec {
    let mut y = YAxis::default();
    if let Some(u) = unit.filter(|u| !u.is_empty()) {
        y.unit = Some(u.to_string());
        y.unit_provenance = unit_provenance.map(str::to_string);
    } else if let Some(e) = expr {
        let (inferred, why) = infer_unit_with_provenance(e, lookup);
        if let Some(u) = inferred.filter(|u| !u.is_empty()) {
            y.unit = Some(u);
            y.unit_provenance = why;
        }
    }
    let mark = if representation == "distribution" {
        Mark::Heatmap
    } else {
        Mark::LineEnvelope
    };
    let mut spec = ChartSpec::new(vec![Layer::new(mark, dataset_id)]);
    spec.y = y;
    spec
}

fn sorted_marks(marks: &[Mark]) -> String {
    let mut names: Vec<&str> = marks.iter().map(|m| m.as_str()).collect();
    names.sort_unstable();
    names.join(", ")
}

/// A windowless sample has columns, not time ranges: a window would be a faked timestamp.
fn sample_layer_issues(layer: &Layer) -> Vec<ValidationIssue> {
    if !SAMPLE_MARKS.contains(&layer.mark) {
        return vec![ValidationIssue::new(
            "mark_representation",
            Severity::Error,
            format!(
                "{} cannot draw {} (a supplied sample with no time axis): it is drawn as {}",
                layer.mark,
                layer.data,
                sorted_marks(SAMPLE_MARKS)
            ),
        )];
    }
    let mut issues = vec![];
    if !layer.windows.is_empty() {
        issues.push(ValidationIssue::new(
            "windows",
            Severity::Error,
            "a supplied sample has no time axis: compare its columns, not time ranges",
        ));
    }
    if !matches!(layer.mark, Mark::Heatmap | Mark::Bar)
        && !(1..=MAX_WINDOWS).contains(&layer.columns.len())
    {
        issues.push(ValidationIssue::new(
            "windows",
            Severity::Error,
            format!("{} needs 1 to {MAX_WINDOWS} columns to compare", layer.mark),
        ));
    }
    if layer.mark == Mark::Qq && layer.columns.len() != 2 {
        issues.push(ValidationIssue::new(
            "windows",
            Severity::Error,
            "qq plots the quantiles of one column against another: it needs exactly 2",
        ));
    }
    issues
}

fn g(x: f64) -> String {
    format_g(x, 6)
}

/// The spec's rule violations: errors refuse the chart, warnings go back with it.
/// `series_counts`: series per dataset id; `representations`: representation per dataset id.
pub fn validate(
    spec: &ChartSpec,
    series_counts: &HashMap<String, i64>,
    representations: Option<&HashMap<String, String>>,
) -> Vec<ValidationIssue> {
    let mut issues: Vec<ValidationIssue> = vec![];
    let mut datasets: Vec<&str> = vec![];
    for layer in &spec.layers {
        if !series_counts.contains_key(&layer.data) {
            if !issues
                .iter()
                .any(|i| i.rule == "unknown_dataset" && i.message.contains(&layer.data))
            {
                issues.push(ValidationIssue::new(
                    "unknown_dataset",
                    Severity::Error,
                    format!(
                        "dataset {} is not known; cannot count its series",
                        layer.data
                    ),
                ));
            }
        } else if layer.role == Role::Main
            && matches!(layer.mark, Mark::LineEnvelope | Mark::Spectrum | Mark::Spc)
            && !datasets.contains(&layer.data.as_str())
        {
            datasets.push(&layer.data);
        }
    }
    let empty = HashMap::new();
    let reps = representations.unwrap_or(&empty);
    for layer in &spec.layers {
        let rep = reps.get(&layer.data).map(String::as_str);
        if rep == Some("samples") {
            issues.extend(sample_layer_issues(layer));
            continue;
        }
        if let Some(rep) = rep
            && DISTRIBUTION_MARKS.contains(&layer.mark) != (rep == "distribution")
        {
            issues.push(ValidationIssue::new(
                "mark_representation",
                Severity::Error,
                format!(
                    "{} cannot draw {} ({rep}): distributions (query_distribution) are drawn as heatmap, percentiles, histogram, ecdf, quantile_curve or ccdf; series datasets as lines",
                    layer.mark, layer.data
                ),
            ));
        }
        let amounts = layer.bar.baseline == 0.0 && layer.bar.scale == BarScale::Linear;
        if layer.mark == Mark::Bar && !(amounts || layer.bar.ratio()) {
            issues.push(ValidationIssue::new(
                "bar_axis",
                Severity::Error,
                format!(
                    "bars encode length: for amounts the baseline is always zero and the scale linear; ratios are drawn from 1 on a log scale (got baseline {}, {} scale)",
                    g(layer.bar.baseline),
                    layer.bar.scale
                ),
            ));
        }
        if layer.mark == Mark::Percentiles
            && (!(1..=MAX_QUANTILES).contains(&layer.quantiles.len())
                || layer
                    .quantiles
                    .iter()
                    .any(|q| !QUANTILE_CHOICES.contains(q)))
        {
            let choices: Vec<String> = QUANTILE_CHOICES.iter().map(|q| g(*q)).collect();
            issues.push(ValidationIssue::new(
                "quantiles",
                Severity::Error,
                format!(
                    "percentiles takes 1 to {MAX_QUANTILES} of {}",
                    choices.join(", ")
                ),
            ));
        }
        if WINDOW_MARKS.contains(&layer.mark) && !(1..=MAX_WINDOWS).contains(&layer.windows.len()) {
            issues.push(ValidationIssue::new(
                "windows",
                Severity::Error,
                format!(
                    "{} needs 1 to {MAX_WINDOWS} time ranges to compare",
                    layer.mark
                ),
            ));
        }
        if layer.mark == Mark::Qq && layer.windows.len() != 2 {
            issues.push(ValidationIssue::new(
                "windows",
                Severity::Error,
                "qq plots the quantiles of one time range against another: it needs exactly 2",
            ));
        }
        let n = series_counts.get(&layer.data).copied().unwrap_or(0);
        if DISTRIBUTION_MARKS.contains(&layer.mark) && n > FACET_BUDGET {
            issues.push(ValidationIssue::new(
                "series_budget",
                Severity::Error,
                format!(
                    "{n} series would be {n} small multiples; at most {FACET_BUDGET}: group by fewer labels (by=[...])"
                ),
            ));
        }
    }
    // a cut layer draws its kept lines and one "others" band (14y); the last one per dataset
    // wins, as in Python's dict comprehension
    let mut tops: HashMap<&str, &Map<String, Value>> = HashMap::new();
    for layer in &spec.layers {
        if let Some(top) = &layer.top
            && !top.is_empty()
            && layer.role == Role::Main
        {
            tops.insert(&layer.data, top);
        }
    }
    let total: i64 = datasets
        .iter()
        .map(|d| match tops.get(d) {
            Some(top) => {
                top.get("keep")
                    .and_then(Value::as_array)
                    .map_or(0, |k| k.len() as i64)
                    + 1
            }
            None => series_counts[*d],
        })
        .sum();
    if total > LINE_SERIES_BUDGET as i64 {
        issues.push(ValidationIssue::new(
            "series_budget",
            Severity::Error,
            format!(
                "chart has {total} line series across {}; line charts allow at most {LINE_SERIES_BUDGET}; aggregate across series (e.g. sum by / avg by a coarser label) or filter to the series that answer the question; for many members of one metric (pods, nodes) use fleet(dataset) and show(dataset, question, mark=\"fleet\"): group band + outliers.",
                datasets.join(", ")
            ),
        ));
    }
    // caller-supplied samples have no metric, so there is no catalog to supply a unit
    let drawn_from_source = spec
        .layers
        .iter()
        .any(|l| reps.get(&l.data).map(String::as_str) != Some("samples"));
    if spec.y.unit.is_none() && drawn_from_source {
        issues.push(ValidationIssue::new(
            "units",
            Severity::Warning,
            "y-axis unit unknown; pass unit to label the axis",
        ));
    }
    issues
}
