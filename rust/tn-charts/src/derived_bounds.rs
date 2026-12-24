//! Natural bounds carried by derived expressions (port of `charts/derived_bounds.py`, bead
//! f2z): a small, conservative rule library; catalog facts reach it through callbacks.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::pyd::{is_py_space, py_strip};
use crate::pyre;
use crate::ycontext::{natural_range, selector_parts};

/// counters whose per-series rate is a fraction of wall time: each series is in [0,1]
pub const FRACTION_OF_TIME: &[&str] =
    &["node_cpu_seconds_total", "node_disk_io_time_seconds_total"];
pub const CONF_TIME: f64 = 0.7;
pub const CONF_PART: f64 = 0.6;
pub const CONF_NAME: f64 = 0.5;

static ERRORISH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|_)(?:errors?|failures?|failed|fail|timeouts?)(?:_|$)").expect("regex")
});
static RATE: LazyLock<Regex> =
    LazyLock::new(|| pyre::full(r"(?s)(rate|irate|increase)\(\s*(.+?)\s*\[([^\]]+)\]\s*\)"));
static AGG_HEAD: LazyLock<Regex> = LazyLock::new(|| {
    pyre::compile(r"(?i)\A(sum|avg|min|max)(?:\s+(?:by|without)\s*\([^()]*\))?\s*\(")
});
static AGG_TAIL: LazyLock<Regex> =
    LazyLock::new(|| pyre::compile(r"(?i)\A\)\s*((?:by|without)\s*\([^()]*\))\z"));
/// ASCII digits (Python's `\d` also takes other Unicode digits)
static NUMBER: LazyLock<Regex> = LazyLock::new(|| pyre::full(r"[0-9]+(?:\.[0-9]+)?"));
static WS_RUN: LazyLock<Regex> = LazyLock::new(|| pyre::compile(r"\s+"));
static UNDERSCORES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"_+").expect("regex"));

#[derive(Clone, Debug, PartialEq)]
pub struct Derived {
    pub lo: f64,
    pub hi: f64,
    /// the catalog notation: "[0,1]", "[0,100]"
    pub bounds: String,
    /// one line: which rule, so the badge can say where the bounds came from
    pub basis: String,
    /// "ratio" or "%": what the derived quantity is
    pub unit: String,
    pub confidence: f64,
}

impl Derived {
    pub fn of(bounds: &str, basis: String, confidence: f64) -> Derived {
        let (lo, hi) = natural_range(Some(bounds));
        let (lo, hi) = (lo.unwrap_or(f64::NAN), hi.unwrap_or(f64::NAN));
        Derived {
            lo,
            hi,
            bounds: bounds.into(),
            basis,
            unit: if hi == 100.0 { "%" } else { "ratio" }.into(),
            confidence,
        }
    }
}

/// Byte index of the bracket closing the one at byte `i`, or None.
fn matching(e: &str, i: usize) -> Option<usize> {
    let mut depth = 0i64;
    let mut quote: Option<char> = None;
    for (j, c) in e[i..].char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if matches!(c, '"' | '\'' | '`') {
            quote = Some(c);
        } else if matches!(c, '(' | '[' | '{') {
            depth += 1;
        } else if matches!(c, ')' | ']' | '}') {
            depth -= 1;
            if depth == 0 {
                return Some(i + j);
            }
        }
    }
    None
}

fn strip_parens(e: &str) -> &str {
    let mut e = py_strip(e);
    while e.starts_with('(') && matching(e, 0) == Some(e.len() - 1) {
        e = py_strip(&e[1..e.len() - 1]);
    }
    e
}

/// Top-level binary split at the operator characters: `[(operator before piece, piece)]`.
fn split<'a>(e: &'a str, ops: &str) -> Vec<(Option<char>, &'a str)> {
    let mut out = vec![];
    let mut depth = 0i64;
    let mut quote: Option<char> = None;
    let mut start = 0;
    let mut op: Option<char> = None;
    for (j, c) in e.char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if matches!(c, '"' | '\'' | '`') {
            quote = Some(c);
        } else if matches!(c, '(' | '[' | '{') {
            depth += 1;
        } else if matches!(c, ')' | ']' | '}') {
            depth -= 1;
        } else if depth == 0 && ops.contains(c) {
            let before = py_strip(&e[..j]);
            if let Some(last) = before.chars().last()
                && !"+-*/(".contains(last)
            {
                out.push((op, &e[start..j]));
                start = j + c.len_utf8();
                op = Some(c);
            }
        }
    }
    out.push((op, &e[start..]));
    out
}

fn collapse_ws_lower(s: &str) -> String {
    py_strip(&WS_RUN.replace_all(s, " ")).to_lowercase()
}

/// `(function, clause, inner)` for `sum by (x) (inner)` / `sum(inner) by (x)`, else None.
fn unwrap_agg(e: &str) -> Option<(String, String, &str)> {
    let e = strip_parens(e);
    let c = AGG_HEAD.captures(e)?;
    let m = c.get(0)?;
    let f = c.get(1)?.as_str();
    let close = matching(e, m.end() - 1)?;
    if close == e.len() - 1 {
        let clause = collapse_ws_lower(&e[f.len()..m.end() - 1]);
        return Some((f.to_lowercase(), clause, &e[m.end()..close]));
    }
    let t = AGG_TAIL.captures(&e[close..])?;
    Some((
        f.to_lowercase(),
        WS_RUN.replace_all(&t[1], " ").to_lowercase(),
        &e[m.end()..close],
    ))
}

fn matchers(m: &str) -> BTreeSet<String> {
    let s = py_strip(m);
    let body: &str = if s.is_empty() {
        ""
    } else {
        // s[1:-1] by characters
        let mut it = s.char_indices();
        let first = it.next().map_or(0, |(_, c)| c.len_utf8());
        let last = s.char_indices().last().map_or(s.len(), |(i, _)| i);
        if first > last { "" } else { &s[first..last] }
    };
    let mut parts = vec![];
    let mut quote: Option<char> = None;
    let mut cur = String::new();
    for c in body.chars() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if matches!(c, '"' | '\'' | '`') {
            quote = Some(c);
        } else if c == ',' {
            parts.push(std::mem::take(&mut cur));
            continue;
        }
        cur.push(c);
    }
    parts.push(cur);
    parts
        .into_iter()
        .filter(|p| !py_strip(p).is_empty())
        .map(|p| p.chars().filter(|c| !is_py_space(*c)).collect())
        .collect()
}

/// `re.sub(r"(?:^|_)requests?(?=_|$)", "_", name)`.
fn drop_request_token(s: &str) -> String {
    let ok = |p: usize| p == s.len() || s[p..].starts_with('_');
    let try_at = |i: usize| -> Option<usize> {
        let prefixes = [(i == 0).then_some(0), s[i..].starts_with('_').then_some(1)];
        for j in prefixes.into_iter().flatten().map(|p| i + p) {
            if s[j..].starts_with("request") {
                let k = j + "request".len();
                if s[k..].starts_with('s') && ok(k + 1) {
                    return Some(k + 1);
                }
                if ok(k) {
                    return Some(k);
                }
            }
        }
        None
    };
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if let Some(end) = try_at(i) {
            out.push('_');
            i = end;
        } else {
            let c = s[i..].chars().next().unwrap_or('_');
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// The metric's name without its error token, request token and `_total` suffix.
fn family(name: &str) -> String {
    let n = ERRORISH.replace_all(name, "_");
    let n = drop_request_token(&n);
    let n = n.strip_suffix("_total").unwrap_or(&n);
    UNDERSCORES
        .replace_all(n, "_")
        .trim_matches('_')
        .to_string()
}

fn is_number(s: &str, want: f64) -> bool {
    let t = py_strip(s);
    NUMBER.is_match(t) && t.parse::<f64>().ok() == Some(want)
}

type Side = (
    (Option<(String, String)>, Option<(String, String)>),
    Option<(String, String)>,
);

struct Rules<'a> {
    bounds_of: &'a dyn Fn(&str) -> Option<String>,
    nonneg: &'a dyn Fn(&str) -> bool,
    unit_of: &'a dyn Fn(&str) -> Option<String>,
    bounded_by: &'a dyn Fn(&str, &str) -> bool,
}

impl Rules<'_> {
    /// `(basis, confidence)` when `expr` is a [0,1] quantity.
    fn ratio01(&self, expr: &str) -> Option<(String, f64)> {
        let e = strip_parens(expr);
        if e.is_empty() {
            return None;
        }
        let add = split(e, "+-");
        if add.len() > 1 {
            if add.len() == 2 && add[1].0 == Some('-') && is_number(add[0].1, 1.0) {
                let inner = self.ratio01(add[1].1)?;
                return Some((format!("1 − ({})", inner.0), inner.1));
            }
            return None;
        }
        let mul = split(e, "*/");
        if mul.len() == 2 && mul[1].0 == Some('/') {
            return self.part_of(mul[0].1, mul[1].1);
        }
        if mul.len() > 1 {
            return None;
        }
        if let Some((f, _, inner)) = unwrap_agg(e) {
            if matches!(f.as_str(), "avg" | "min" | "max") {
                return self.ratio01(inner);
            }
            return None;
        }
        if let Some(c) = RATE.captures(e) {
            let parts = selector_parts(&c[2]);
            if &c[1] != "increase"
                && let Some((metric, _)) = parts
                && FRACTION_OF_TIME.contains(&metric.as_str())
            {
                return Some((
                    format!("{} of {metric} is a fraction of time per series", &c[1]),
                    CONF_TIME,
                ));
            }
            return None;
        }
        if let Some((metric, _)) = selector_parts(e)
            && (self.bounds_of)(&metric).as_deref() == Some("[0,1]")
        {
            return Some((format!("{metric} is a catalog [0,1] ratio"), CONF_PART));
        }
        None
    }

    fn side(&self, e: &str) -> Side {
        let agg = unwrap_agg(e);
        let (head, inner) = match &agg {
            Some((f, clause, inner)) => (Some((f.clone(), clause.clone())), *inner),
            None => (None, e),
        };
        if let Some(c) = RATE.captures(strip_parens(inner)) {
            let parts = selector_parts(&c[2]);
            let window: String = c[3].chars().filter(|c| !is_py_space(*c)).collect();
            return ((head, Some((c[1].to_string(), window))), parts);
        }
        ((head, None), selector_parts(inner))
    }

    fn part_of(&self, a: &str, b: &str) -> Option<(String, f64)> {
        let (ha, pa) = self.side(a);
        let (hb, pb) = self.side(b);
        let ((ma, xa), (mb, xb)) = (pa?, pb?);
        if ha != hb || ha.0.as_ref().is_some_and(|h| h.0 != "sum") {
            return None;
        }
        if !((self.nonneg)(&ma) && (self.nonneg)(&mb)) {
            return None;
        }
        let (ua, ub) = ((self.unit_of)(&ma), (self.unit_of)(&mb));
        let related = ha.1.is_none() && ma != mb && (self.bounded_by)(&ma, &mb);
        if ua != ub && !related {
            return None;
        }
        if ma == mb {
            let (sa, sb) = (matchers(&xa), matchers(&xb));
            if sb.len() < sa.len() && sb.is_subset(&sa) {
                return Some((
                    format!("{ma} narrowed by extra label matchers is a part of {ma}"),
                    CONF_PART,
                ));
            }
            return None;
        }
        if ha.1.is_none() && (self.bounded_by)(&ma, &mb) {
            return Some((
                format!("{ma} is bounded by {mb} (catalog bounded_by)"),
                CONF_PART,
            ));
        }
        if ERRORISH.is_match(&ma) && !ERRORISH.is_match(&mb) && family(&ma) == family(&mb) {
            return Some((
                format!("{ma} (errors) is a part of {mb} (same family, by name)"),
                CONF_NAME,
            ));
        }
        None
    }
}

/// Bounds of a derived expression, or None when no rule applies.
pub fn derive_bounds(
    expr: &str,
    bounds_of: &dyn Fn(&str) -> Option<String>,
    nonneg: &dyn Fn(&str) -> bool,
    unit_of: &dyn Fn(&str) -> Option<String>,
    bounded_by: &dyn Fn(&str, &str) -> bool,
) -> Option<Derived> {
    let rules = Rules {
        bounds_of,
        nonneg,
        unit_of,
        bounded_by,
    };
    let e = strip_parens(expr);
    let mul = if e.is_empty() { vec![] } else { split(e, "*/") };
    if mul.len() == 2 && mul[1].0 == Some('*') {
        for (k, x) in [(0, 1), (1, 0)] {
            if is_number(mul[k].1, 100.0)
                && let Some(inner) = rules.ratio01(mul[x].1)
            {
                return Some(Derived::of(
                    "[0,100]",
                    format!("100 × ({})", inner.0),
                    inner.1,
                ));
            }
        }
    }
    let r = rules.ratio01(e)?;
    Some(Derived::of("[0,1]", r.0, r.1))
}
