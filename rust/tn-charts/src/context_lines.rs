//! Context lines on a time panel: hard bounds, thresholds and reference series (port of
//! `charts/context_lines.py`, bead 2as.15). Pure PromQL text helpers.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use tn_model::pyjson::py_str;

use crate::pyre;
use crate::units::metric_names;

pub const MAX_LINES: usize = 6;
pub const MAX_REFERENCES: usize = 2;

/// One piece of context resolved from the catalog, before any data is fetched.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextSpec {
    /// "limit" | "threshold" | "reference"
    pub kind: String,
    /// metric name (or the constant's label)
    pub target: String,
    pub origin: String,
    pub confidence: f64,
    pub basis: String,
    pub params: Map<String, Value>,
    pub label: Option<String>,
    /// "bad" | "warn" | "info"
    pub tone: Option<String>,
    /// a constant threshold: nothing to fetch
    pub value: Option<f64>,
}

static MATCHER: LazyLock<Regex> = LazyLock::new(|| {
    pyre::compile(
        r#"\A\s*([A-Za-z_][A-Za-z0-9_]*)\s*(=~|!~|!=|=)\s*("(?:[^"\\]|\\.)*")\s*(?:,|\z)"#,
    )
});

/// `{a="b",c=~"d"}` -> [(a, =, "b"), (c, =~, "d")] (value keeps its quotes); [] when empty or
/// not understood.
pub fn parse_matchers(matchers: &str) -> Vec<(String, String, String)> {
    let body = crate::pyd::py_strip(matchers);
    if !body.starts_with('{') || !body.ends_with('}') || body.len() < 2 {
        return vec![];
    }
    let body = &body[1..body.len() - 1];
    let end = body.trim_end_matches(crate::pyd::is_py_space).len();
    let mut out = vec![];
    let mut pos = 0;
    while pos < end {
        let Some(c) = MATCHER.captures(&body[pos..]) else {
            return vec![];
        };
        out.push((c[1].to_string(), c[2].to_string(), c[3].to_string()));
        pos += c.get(0).map_or(0, |m| m.end());
        if c.get(0).is_some_and(|m| m.is_empty()) {
            break;
        }
    }
    out
}

/// Label matchers for a context line: the panel's, narrowed to the labels both sides share
/// (`join_on`), plus the relation's own fixed ones (`matchers`).
pub fn line_matchers(panel_matchers: &str, params: &Map<String, Value>) -> String {
    let join_on: Option<Vec<String>> = match params.get("join_on") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => Some(a.iter().map(py_str).collect()),
        Some(other) => Some(vec![py_str(other)]),
    };
    let mut kept: Vec<(String, String, String)> = parse_matchers(panel_matchers)
        .into_iter()
        .filter(|m| join_on.as_ref().is_none_or(|j| j.contains(&m.0)))
        .collect();
    let given: BTreeSet<String> = kept.iter().map(|m| m.0.clone()).collect();
    if let Some(Value::Object(fixed)) = params.get("matchers") {
        for (k, v) in fixed {
            if !given.contains(k) {
                kept.push((k.clone(), "=".into(), format!("\"{}\"", py_str(v))));
            }
        }
    }
    if kept.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = kept
        .iter()
        .map(|(k, op, v)| format!("{k}{op}{v}"))
        .collect();
    format!("{{{}}}", parts.join(","))
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == ':'
}

/// `re.sub(r"(?<![A-Za-z0-9_:])(a|b|...)(?![<forbidden>])", repl, expr)` with the alternatives
/// tried in order; returns the text and the number of substitutions.
fn sub_names(
    expr: &str,
    alts: &[&str],
    forbid_after: &dyn Fn(char) -> bool,
    repl: &dyn Fn(&str) -> String,
) -> (String, usize) {
    let mut out = String::with_capacity(expr.len());
    let mut n = 0;
    let mut p = 0;
    loop {
        let prev_ok = expr[..p].chars().next_back().is_none_or(|c| !name_char(c));
        let hit = if prev_ok {
            alts.iter().find(|a| {
                expr[p..].starts_with(**a)
                    && expr[p + a.len()..]
                        .chars()
                        .next()
                        .is_none_or(|c| !forbid_after(c))
            })
        } else {
            None
        };
        match hit {
            Some(a) if !a.is_empty() => {
                out.push_str(&repl(a));
                n += 1;
                p += a.len();
                continue;
            }
            Some(_) => {
                out.push_str(&repl(""));
                n += 1;
            }
            None => {}
        }
        match expr[p..].chars().next() {
            Some(c) => {
                out.push(c);
                p += c.len_utf8();
            }
            None => break,
        }
    }
    (out, n)
}

/// `a / b` with `matchers` attached to each named metric: a derived target under the panel's
/// labels.
pub fn qualify(expr: &str, names: &BTreeSet<String>, matchers: &str) -> String {
    if matchers.is_empty() {
        return expr.to_string();
    }
    let mut alts: Vec<&str> = names.iter().map(String::as_str).collect();
    alts.sort_by_key(|a| std::cmp::Reverse(a.len()));
    if alts.is_empty() {
        alts.push(""); // Python's empty alternation matches the empty string
    }
    let forbid = |c: char| name_char(c) || c == '{' || c == '(';
    sub_names(expr, &alts, &forbid, &|m| format!("{m}{matchers}")).0
}

/// The PromQL that fetches a bound/threshold/reference target for this panel.
pub fn line_expr(target: &str, params: &Map<String, Value>, panel_matchers: &str) -> String {
    let matchers = line_matchers(panel_matchers, params);
    let out = match params.get("expr") {
        Some(e) if tn_model::pyjson::truthy(Some(e)) => {
            let expr = py_str(e);
            qualify(&expr, &metric_names(&expr), &matchers)
        }
        _ => format!("{target}{matchers}"),
    };
    // a zero (or, for a cAdvisor quota, -1) means "no limit": the series is dropped
    if tn_model::pyjson::truthy(params.get("zero_is_unlimited")) {
        format!("({out}) > 0")
    } else {
        out
    }
}

/// `100 * used / limit`, matched on the labels both share.
pub fn percent_of_limit(panel_expr: &str, bound_expr: &str, join_on: Option<&[String]>) -> String {
    let on = match join_on {
        Some(j) if !j.is_empty() => format!(" on({}) group_left()", j.join(", ")),
        _ => String::new(),
    };
    format!("100 * ({panel_expr}) /{on} ({bound_expr})")
}

/// `limit - used`: how much is left, matched on the labels both share.
pub fn headroom(panel_expr: &str, bound_expr: &str, join_on: Option<&[String]>) -> String {
    let on = match join_on {
        Some(j) if !j.is_empty() => format!(" on({}) group_right()", j.join(", ")),
        _ => String::new(),
    };
    format!("({bound_expr}) -{on} ({panel_expr})")
}

/// `expr` with metric `old` replaced by `new` (selectors keep their matchers); None if absent.
pub fn swap_metric(expr: &str, old: &str, new: &str) -> Option<String> {
    let (out, n) = sub_names(expr, &[old], &name_char, &|_| new.to_string());
    (n > 0).then_some(out)
}
