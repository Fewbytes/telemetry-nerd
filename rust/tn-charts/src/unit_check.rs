//! Verify a unit an agent asserts for a panel's y axis (port of `charts/unit_check.py`,
//! telemetry-nerd-lei): a scale or dimension conflict is refused, an uncheckable unit is
//! accepted but flagged.

use std::sync::LazyLock;

use regex::Regex;
use tn_model::pyjson::{format_g, repr_str};

use crate::pyd::py_strip;
use crate::pyre;

pub const FRACTION_TOLERANCE: f64 = 1e-9;

/// unit -> (dimension, size of one unit in the dimension's base)
fn scale_of(u: &str) -> Option<(&'static str, f64)> {
    Some(match u {
        "ratio" | "fraction" | "percentunit" | "1" | "s/s" => ("fraction", 1.0),
        "%" | "percent" | "pct" | "percentage" => ("fraction", 0.01),
        "count" | "req" | "reqs" | "requests" | "ops" | "operations" | "items" | "events"
        | "calls" | "errors" | "packets" | "messages" => ("count", 1.0),
        "ns" | "nanoseconds" => ("time", 1e-9),
        "us" | "µs" | "microseconds" => ("time", 1e-6),
        "ms" | "milliseconds" => ("time", 1e-3),
        "s" | "sec" | "seconds" => ("time", 1.0),
        "min" | "minutes" => ("time", 60.0),
        "h" | "hours" => ("time", 3600.0),
        "B" | "bytes" | "byte" => ("information", 8.0),
        "b" | "bit" | "bits" => ("information", 1.0),
        "kB" | "KB" => ("information", 8e3),
        "MB" => ("information", 8e6),
        "GB" => ("information", 8e9),
        "KiB" => ("information", 8.0 * 1024.0),
        "MiB" => ("information", 8.0 * 1024.0 * 1024.0),
        "GiB" => ("information", 8.0 * 1024.0 * 1024.0 * 1024.0),
        "kb" | "Kb" | "kbit" => ("information", 1e3),
        "Mb" | "Mbit" => ("information", 1e6),
        "Gb" | "Gbit" => ("information", 1e9),
        _ => return None,
    })
}

static PER_SECOND: LazyLock<Regex> =
    LazyLock::new(|| pyre::compile(r"\A(?P<num>.+?)\s*(?:/\s*s|/\s*sec|ps)\z"));

/// `(dimension, scale, per_second)`, or None when the unit is not one we can interpret.
fn parse(unit: &str) -> Option<(&'static str, f64, bool)> {
    let u = py_strip(unit);
    if let Some((d, s)) = scale_of(u) {
        return Some((d, s, false));
    }
    if let Some(c) = PER_SECOND.captures(u)
        && let Some((d, s)) = scale_of(py_strip(&c["num"]))
    {
        return Some((d, s, true));
    }
    let low = u.to_lowercase();
    if let Some((d, s)) = scale_of(&low)
        && matches!(d, "fraction" | "time")
    {
        return Some((d, s, false));
    }
    None
}

fn factor(a: f64, b: f64) -> String {
    let r = a / b;
    if r >= 1.0 {
        format_g(r, 6)
    } else {
        format!("1/{}", format_g(1.0 / r, 6))
    }
}

/// `math.isclose(a, b)` with its defaults (rel_tol=1e-09, abs_tol=0).
fn isclose(a: f64, b: f64) -> bool {
    if a == b {
        return true;
    }
    if a.is_infinite() || b.is_infinite() {
        return false;
    }
    let diff = (b - a).abs();
    diff <= (1e-9 * b).abs() || diff <= (1e-9 * a).abs()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitCheck {
    /// the refusal message (the asserted unit contradicts the evidence), else None
    pub problem: Option<String>,
    /// a warning to return with the panel (accepted but unverified, data look otherwise)
    pub warning: Option<String>,
    /// appended to "provided by <actor>" so the badge shows how far the unit was checked
    pub provenance_note: Option<String>,
}

/// Check `provided` against the `expected` unit (catalog / derived rule, with its basis) and
/// the finite (min, max) of the data, if known.
pub fn check_unit(
    provided: &str,
    expected: Option<&str>,
    expected_why: Option<&str>,
    data_range: Option<(f64, f64)>,
) -> UnitCheck {
    let expected = expected.filter(|e| !e.is_empty());
    let p = parse(provided);
    let e = expected.and_then(parse);
    let basis = match expected_why.filter(|w| !w.is_empty()) {
        Some(w) => format!(" ({w})"),
        None => String::new(),
    };
    if let (Some((pd, ps, pr)), Some((ed, es, er))) = (p, e) {
        let exp = expected.unwrap_or_default();
        if pd == ed && pr == er && isclose(ps, es) {
            return UnitCheck {
                provenance_note: Some(format!("agrees with {exp}{basis}")),
                ..UnitCheck::default()
            };
        }
        if pd == ed && pr == er {
            let mut hint = if pd == "fraction" && ps < es {
                "write 100 * (...) in the expression for percent, or pass unit='ratio'".to_string()
            } else {
                format!(
                    "rescale the expression by {} or pass unit={}",
                    factor(es, ps),
                    repr_str(exp)
                )
            };
            hint += &format!(
                "; if the catalog is wrong (the metric really is in {provided}), record that with catalog_write (unit, with a basis) and show again"
            );
            return UnitCheck {
                problem: Some(format!(
                    "unit {} contradicts what the expression returns: {exp}{basis}. A label does not rescale the data: to be {provided} the values would have to be multiplied by {}; {hint}",
                    repr_str(provided),
                    factor(es, ps)
                )),
                ..UnitCheck::default()
            };
        }
        return UnitCheck {
            problem: Some(format!(
                "unit {} contradicts what the expression returns: {exp}{basis}; one of the two is wrong. Fix the catalog claim (catalog_write with a basis) if the catalog is, else omit unit",
                repr_str(provided)
            )),
            ..UnitCheck::default()
        };
    }
    let note = expected.map(|exp| format!("unverified: the catalog says {exp}{basis}"));
    let mut warning = None;
    if let (Some((pd, ps, pr)), Some((lo, hi))) = (p, data_range)
        && pd == "fraction"
        && !pr
    {
        if ps < 1.0 && lo >= 0.0 && 0.0 < hi && hi <= 1.0 + FRACTION_TOLERANCE {
            warning = Some(format!(
                "unit {} is unverified and every value lies in [{}, {}]: if this is a fraction of a whole, it is a ratio (unit='ratio'), not percent; percent needs 100 * (...) in the expression",
                repr_str(provided),
                format_g(lo, 6),
                format_g(hi, 6)
            ));
        } else if ps == 1.0 && hi > 1.0 + FRACTION_TOLERANCE {
            warning = Some(format!(
                "unit {} is unverified and values reach {}: a fraction of a whole stays within [0, 1]; if this is percent, pass unit='%'",
                repr_str(provided),
                format_g(hi, 6)
            ));
        }
    }
    if let Some(exp) = expected
        && p.is_none()
    {
        warning = warning.or_else(|| {
            Some(format!(
                "unit {} could not be checked against the catalog's {exp}{basis}; make sure it is the same quantity at the same scale",
                repr_str(provided)
            ))
        });
    }
    UnitCheck {
        problem: None,
        warning,
        provenance_note: note,
    }
}
