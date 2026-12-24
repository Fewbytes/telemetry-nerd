//! Filtered/raw data views of a panel drawn from filter() (port of `charts/dataview.py`).

use serde_json::{Map, Value};
use tn_model::pyjson::repr_str;

use crate::lit_enum;
use crate::pyd::{self, Cx, ValidationError};

lit_enum!(DataView {
    Overlay = "overlay",
    Filtered = "filtered",
    Removed = "removed",
    Raw = "raw",
});

lit_enum!(FilterKind {
    Lowpass = "lowpass",
    Highpass = "highpass",
    Bandpass = "bandpass",
});

pub fn view_label(v: DataView) -> &'static str {
    match v {
        DataView::Overlay => "filtered over raw",
        DataView::Filtered => "filtered",
        DataView::Removed => "raw + removed part",
        DataView::Raw => "raw",
    }
}

pub fn offered_views(kind: &str) -> Vec<DataView> {
    if kind == "lowpass" {
        vec![DataView::Overlay, DataView::Filtered, DataView::Raw]
    } else {
        vec![DataView::Filtered, DataView::Removed, DataView::Raw]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SignalViews {
    /// "15m low-pass (Gaussian, zero-phase)"
    pub filter: String,
    pub kind: FilterKind,
    pub reason: String,
    pub offered: Vec<DataView>,
    pub default: DataView,
    pub selected: Option<DataView>,
}

const FIELDS: &[&str] = &["filter", "kind", "reason", "offered", "default", "selected"];

impl SignalViews {
    pub fn model_validate(v: &Value) -> Result<SignalViews, ValidationError> {
        pyd::run("SignalViews", |cx| SignalViews::validate(cx, v))
    }

    pub(crate) fn validate(cx: &mut Cx, v: &Value) -> Option<SignalViews> {
        let m = pyd::model(cx, v, "SignalViews")?;
        let before = cx.n_errors();
        let filter = pyd::req(cx, m, "filter", pyd::string);
        let kind = pyd::req(cx, m, "kind", FilterKind::validate);
        let reason = pyd::req(cx, m, "reason", |cx, v| {
            pyd::string_len(cx, v, false, Some(1), Some(160))
        });
        let offered = pyd::req(cx, m, "offered", |cx, v| {
            pyd::list(cx, v, None, None, DataView::validate)
        });
        let default = pyd::req(cx, m, "default", DataView::validate);
        let selected = pyd::opt(
            cx,
            m,
            "selected",
            || None,
            |cx, v| pyd::nullable(cx, v, DataView::validate),
        );
        pyd::forbid_extra(cx, m, FIELDS);
        if cx.n_errors() > before {
            return None;
        }
        let s = SignalViews {
            filter: filter?,
            kind: kind?,
            reason: reason?,
            offered: offered?,
            default: default?,
            selected: selected?,
        };
        if s.reason.contains('\n') {
            cx.err("value_error", "Value error, reason must be one line");
            return None;
        }
        for v in [Some(s.default), s.selected].into_iter().flatten() {
            if !s.offered.contains(&v) {
                let offered: Vec<&str> = s.offered.iter().map(|o| o.as_str()).collect();
                cx.err(
                    "value_error",
                    format!(
                        "Value error, view {} is not offered ({})",
                        repr_str(v.as_str()),
                        offered.join(", ")
                    ),
                );
                return None;
            }
        }
        Some(s)
    }

    pub fn model_dump(&self) -> Value {
        let mut m = Map::new();
        m.insert("filter".into(), Value::String(self.filter.clone()));
        m.insert("kind".into(), self.kind.into());
        m.insert("reason".into(), Value::String(self.reason.clone()));
        m.insert(
            "offered".into(),
            Value::Array(self.offered.iter().map(|v| (*v).into()).collect()),
        );
        m.insert("default".into(), self.default.into());
        m.insert(
            "selected".into(),
            self.selected.map_or(Value::Null, Value::from),
        );
        Value::Object(m)
    }
}

crate::serde_via_model!(SignalViews);
