//! Y-views: switchable y ranges for time-series panels (port of `charts/yview.py`, spec §6.2).

use serde_json::{Map, Value};
use tn_model::ValueError;
use tn_model::pyjson::format_g;
use tn_model::series::Bucket;

use crate::lit_enum;
use crate::pyd::{self, Cx, ValidationError};
use crate::spec::YContext;

lit_enum!(YMode {
    Auto = "auto",
    Zero = "zero",
    Data = "data",
    Reference = "reference",
    Semantic = "semantic",
    Meaningful = "meaningful",
    Band = "band",
    Log = "log",
    Indexed = "indexed",
    Typical = "typical",
});

lit_enum!(IndexBaseline {
    Window = "window",
    Previous = "previous",
    Week = "week",
});

lit_enum!(Author {
    Claude = "claude",
    User = "user",
});

pub const MAX_SUGGESTIONS: usize = 4;

pub fn builtin_label(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "auto" => "auto",
        "zero" => "from zero",
        "data" => "y zoomed to data",
        "reference" => "reference range",
        "semantic" => "natural bounds",
        "meaningful" => "meaningful buckets only",
        "band" => "y band",
        "log" => "log scale",
        "indexed" => "indexed",
        "typical" => "typical range",
        _ => return None,
    })
}

pub fn index_label(baseline: &str) -> Option<&'static str> {
    Some(match baseline {
        "window" => "÷ own mean",
        "previous" => "÷ previous window",
        "week" => "÷ last week",
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct YView {
    pub mode: YMode,
    pub label: String,
    pub reason: Option<String>,
    pub lo: Option<f64>,
    pub hi: Option<f64>,
    /// indexed views only
    pub baseline: Option<IndexBaseline>,
    /// "v1".. for suggestions
    pub id: Option<String>,
    pub author: Author,
}

const YVIEW_FIELDS: &[&str] = &[
    "mode", "label", "reason", "lo", "hi", "baseline", "id", "author",
];

impl YView {
    /// A view with the defaults for every field but `mode` and `label` (not validated).
    pub fn new(mode: YMode, label: &str) -> YView {
        YView {
            mode,
            label: label.into(),
            reason: None,
            lo: None,
            hi: None,
            baseline: None,
            id: None,
            author: Author::User,
        }
    }

    pub fn model_validate(v: &Value) -> Result<YView, ValidationError> {
        pyd::run("YView", |cx| YView::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<YView> {
        let m = pyd::model(cx, v, "YView")?;
        let before = cx.n_errors();
        let mode = pyd::req(cx, m, "mode", YMode::validate);
        let label = pyd::req(cx, m, "label", |cx, v| {
            pyd::string_len(cx, v, true, Some(1), Some(40))
        });
        let reason = pyd::opt(
            cx,
            m,
            "reason",
            || None,
            |cx, v| pyd::nullable(cx, v, |cx, v| pyd::string_len(cx, v, true, None, Some(160))),
        );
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
        let baseline = pyd::opt(
            cx,
            m,
            "baseline",
            || None,
            |cx, v| pyd::nullable(cx, v, IndexBaseline::validate),
        );
        let id = pyd::opt(
            cx,
            m,
            "id",
            || None,
            |cx, v| pyd::nullable(cx, v, |cx, v| pyd::string_len(cx, v, true, None, None)),
        );
        let author = pyd::opt(cx, m, "author", || Author::User, Author::validate);
        pyd::forbid_extra(cx, m, YVIEW_FIELDS);
        if cx.n_errors() > before {
            return None;
        }
        let view = YView {
            mode: mode?,
            label: label?,
            reason: reason?,
            lo: lo?,
            hi: hi?,
            baseline: baseline?,
            id: id?,
            author: author?,
        };
        match view.shape() {
            Ok(()) => Some(view),
            Err(e) => {
                cx.err("value_error", format!("Value error, {e}"));
                None
            }
        }
    }

    fn shape(&self) -> Result<(), &'static str> {
        if self.reason.as_deref().is_some_and(|r| r.contains('\n')) {
            return Err("reason must be one line");
        }
        if self.mode == YMode::Band {
            match (self.lo, self.hi) {
                (Some(lo), Some(hi)) if lo < hi => {}
                _ => return Err("band views need finite lo < hi"),
            }
        } else if self.lo.is_some() || self.hi.is_some() {
            return Err("lo/hi are only for band views");
        }
        if (self.mode == YMode::Indexed) != self.baseline.is_some() {
            return Err(
                "indexed views need a baseline (window, previous or week); other views take none",
            );
        }
        if self.author == Author::Claude && self.reason.as_deref().is_none_or(str::is_empty) {
            return Err("a suggested view needs a one-line reason");
        }
        Ok(())
    }

    pub fn model_dump(&self) -> Value {
        let mut m = Map::new();
        m.insert("mode".into(), self.mode.into());
        m.insert("label".into(), Value::String(self.label.clone()));
        m.insert("reason".into(), pyd::osv(&self.reason));
        m.insert("lo".into(), pyd::ofv(self.lo));
        m.insert("hi".into(), pyd::ofv(self.hi));
        m.insert(
            "baseline".into(),
            self.baseline.map_or(Value::Null, Value::from),
        );
        m.insert("id".into(), pyd::osv(&self.id));
        m.insert("author".into(), self.author.into());
        Value::Object(m)
    }
}

crate::serde_via_model!(YView);

#[derive(Clone, Debug, PartialEq)]
pub struct ValueStats {
    pub lo: Option<f64>,
    pub hi: Option<f64>,
    pub quantile: bool,
    pub meaningful_lo: Option<f64>,
    pub meaningful_hi: Option<f64>,
    pub low_n: i64,
}

/// min/max over values that are neither null nor NaN.
fn ext(xs: impl Iterator<Item = Option<f64>>) -> (Option<f64>, Option<f64>) {
    let mut lo: Option<f64> = None;
    let mut hi: Option<f64> = None;
    for x in xs.flatten().filter(|x| !x.is_nan()) {
        lo = Some(lo.map_or(x, |l| l.min(x)));
        hi = Some(hi.map_or(x, |h| h.max(x)));
    }
    (lo, hi)
}

pub fn value_stats(buckets: &[Bucket], representation: &str, n_min: Option<i64>) -> ValueStats {
    if representation != "quantile" {
        let (lo, hi) = ext(buckets
            .iter()
            .map(|b| b.avg)
            .chain(buckets.iter().map(|b| b.min))
            .chain(buckets.iter().map(|b| b.max)));
        return ValueStats {
            lo,
            hi,
            quantile: false,
            meaningful_lo: None,
            meaningful_hi: None,
            low_n: 0,
        };
    }
    let drawn: Vec<&Bucket> = buckets
        .iter()
        .filter(|b| b.avg.is_some_and(|a| !a.is_nan()))
        .collect();
    let (lo, hi) = ext(drawn.iter().map(|b| b.avg));
    let Some(n_min) = n_min else {
        return ValueStats {
            lo,
            hi,
            quantile: true,
            meaningful_lo: lo,
            meaningful_hi: hi,
            low_n: 0,
        };
    };
    let ok = |b: &Bucket| b.count.unwrap_or(0) >= n_min;
    let (mlo, mhi) = ext(drawn.iter().filter(|b| ok(b)).map(|b| b.avg));
    ValueStats {
        lo,
        hi,
        quantile: true,
        meaningful_lo: mlo,
        meaningful_hi: mhi,
        low_n: drawn.iter().filter(|b| !ok(b)).count() as i64,
    }
}

fn g(x: f64) -> String {
    format_g(x, 6)
}

/// Refusals are `Err` (they reach Claude/the user as errors); warnings are returned.
pub fn check_view(
    view: &YView,
    st: &ValueStats,
    ctx: Option<&YContext>,
) -> Result<Vec<String>, ValueError> {
    if matches!(view.mode, YMode::Auto | YMode::Indexed) {
        return Ok(vec![]);
    }
    if view.mode == YMode::Semantic
        && ctx.is_none_or(|c| c.natural_lo.is_none() && c.natural_hi.is_none())
    {
        return Err(ValueError::new(
            "no natural bounds are known for this metric (no catalog bounds claim); semantic needs them: learn the source or record a bounds claim",
        ));
    }
    if view.mode == YMode::Typical && ctx.is_none_or(|c| c.typical.is_none()) {
        return Err(ValueError::new(
            "no typical range is known for this metric; catalog_scan observes one (p1-p99 of a short time range) for a plain selector of a non-counter metric",
        ));
    }
    let (Some(lo), Some(hi)) = (st.lo, st.hi) else {
        return Err(ValueError::new(
            "the panel has no drawn values; only the auto view applies",
        ));
    };
    if view.mode == YMode::Log && lo <= 0.0 {
        return Err(ValueError::new(format!(
            "log scale needs every drawn value > 0 (min is {})",
            g(lo)
        )));
    }
    if view.mode == YMode::Meaningful {
        if !st.quantile {
            return Err(ValueError::new(
                "meaningful-only applies to percentile panels (it hides buckets with n < n_min)",
            ));
        }
        if st.meaningful_lo.is_none() {
            return Err(ValueError::new(
                "no bucket has enough observations (n ≥ n_min); nothing meaningful to range over",
            ));
        }
    }
    if view.mode == YMode::Band {
        let (vlo, vhi) = (view.lo.unwrap_or(f64::NAN), view.hi.unwrap_or(f64::NAN));
        if vhi < lo || vlo > hi {
            return Err(ValueError::new(format!(
                "band [{}, {}] contains no data (data spans {}–{})",
                g(vlo),
                g(vhi),
                g(lo),
                g(hi)
            )));
        }
        let mut out = vec![];
        if vlo < lo {
            out.push(format!("band extends below the data (min {})", g(lo)));
        }
        if vhi > hi {
            out.push(format!("band extends above the data (max {})", g(hi)));
        }
        return Ok(out);
    }
    Ok(vec![])
}
