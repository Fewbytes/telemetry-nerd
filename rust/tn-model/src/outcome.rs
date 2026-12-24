//! Split a latency histogram by outcome (port of `analysis/outcome.py`, bead 2as.19), with
//! `selector_parts` from `charts/ycontext.py`. Values it cannot classify are left out and
//! reported, never guessed.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::error::{Result, ValueError};
use crate::pyjson::repr_str;
use crate::pytext::{py_regex, strip};

/// label names that record how a request ended, in the order they are tried
pub const OUTCOME_LABELS: [&str; 9] = [
    "status_code",
    "http_response_status_code",
    "http_status_code",
    "status",
    "code",
    "outcome",
    "result",
    "success",
    "error",
];
const FAIL_WORDS: [&str; 17] = [
    "error",
    "errors",
    "fail",
    "failed",
    "failure",
    "exception",
    "timeout",
    "timed_out",
    "unavailable",
    "internal",
    "deadline_exceeded",
    "aborted",
    "cancelled",
    "canceled",
    "false",
    "err",
    "5xx",
];
const OK_WORDS: [&str; 8] = [
    "ok",
    "success",
    "succeeded",
    "successful",
    "true",
    "2xx",
    "3xx",
    "none",
];
static HTTP: LazyLock<Regex> = LazyLock::new(|| py_regex(r"^[1-5]\d\d$"));
// fullmatch with DOTALL (no `.` in it)
static SELECTOR: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"\A\s*([a-zA-Z_:][a-zA-Z0-9_:]*)\s*(\{[^{}]*\})?\s*\z"));

/// (metric, `{matchers}` or "") when the whole expression is one plain selector.
pub fn selector_parts(expr: &str) -> Option<(String, String)> {
    let m = SELECTOR.captures(expr)?;
    Some((
        m[1].to_string(),
        m.get(2).map_or("", |x| x.as_str()).to_string(),
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcomes {
    pub label: String,
    pub success: Vec<String>,
    pub failure: Vec<String>,
    /// values that are neither (client errors, unknown words): left out of both, said so
    pub excluded: Vec<String>,
}

/// "success", "failure" or None (unclassifiable).
pub fn classify_value(label: &str, value: &str) -> Option<&'static str> {
    let v = strip(value).to_lowercase();
    if label == "success" {
        return match v.as_str() {
            "true" | "1" => Some("success"),
            "false" | "0" => Some("failure"),
            _ => None,
        };
    }
    if label == "error" {
        return Some(if matches!(v.as_str(), "" | "false" | "0" | "none") {
            "success"
        } else {
            "failure"
        });
    }
    if HTTP.is_match(&v) {
        return match v.chars().next() {
            Some('5') => Some("failure"),
            Some('2' | '3') => Some("success"),
            _ => None,
        };
    }
    if OK_WORDS.contains(&v.as_str()) || v == "0" {
        return Some("success");
    }
    if FAIL_WORDS.contains(&v.as_str()) {
        return Some("failure");
    }
    None
}

pub fn classify(label: &str, values: &[String]) -> Outcomes {
    let (mut ok, mut bad, mut left) = (vec![], vec![], vec![]);
    let set: BTreeSet<&String> = values.iter().collect();
    for v in set {
        match classify_value(label, v) {
            Some("success") => ok.push(v.clone()),
            Some("failure") => bad.push(v.clone()),
            _ => left.push(v.clone()),
        }
    }
    Outcomes {
        label: label.into(),
        success: ok,
        failure: bad,
        excluded: left,
    }
}

/// The outcome-looking labels the source knows, in trial order.
pub fn candidate_labels(label_names: &[String]) -> Vec<String> {
    OUTCOME_LABELS
        .iter()
        .filter(|n| label_names.iter().any(|l| l == *n))
        .map(|n| n.to_string())
        .collect()
}

/// Python `re.escape`.
pub fn re_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "()[]{}?*+-|^$\\.&~# \t\n\r\u{b}\u{c}".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `selector` restricted to `label` in `values` (an exact alternation).
pub fn add_matcher(selector: &str, label: &str, values: &[String]) -> Result<String> {
    let Some((metric, matchers)) = selector_parts(selector) else {
        return Err(ValueError::new(format!(
            "cannot add a matcher to {}: not a plain selector",
            repr_str(selector)
        )));
    };
    let alts: Vec<String> = values.iter().map(|v| re_escape(v)).collect();
    let clause = format!("{label}=~\"{}\"", alts.join("|"));
    let m = strip(&matchers);
    let inner = if m.is_empty() {
        ""
    } else {
        strip(&m[1..m.len() - 1])
    };
    let sep = if inner.is_empty() { "" } else { "," };
    Ok(format!("{metric}{{{inner}{sep}{clause}}}"))
}
