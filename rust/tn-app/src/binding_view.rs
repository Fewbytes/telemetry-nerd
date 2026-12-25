//! Model views (port of `core/binding_view.py`, bead czt.3): how each role of a USE / RED /
//! Little's law binding is drawn. Pure.
//!
//! The chart form of a role follows its catalog semantics, never a generic line: a counter's
//! per-second rate; RED errors as errors / requests with a Wilson band; a histogram's latency as
//! the distribution itself; utilization on its natural 0..1 axis; saturation kept per series when
//! a `bounded_by` limit exists; concurrency as the gauge; USE errors as a rate of events.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use tn_model::exprkind::RATE_INTERVAL;
use tn_model::fraction::{Z95, wilson};
use tn_model::pytext::strip;
use tn_model::series::{Bucket, FetchResult, SeriesRow};

use crate::error::{AppError, Result};

/// a distribution with more members than this is merged (histograms merge exactly) into one
pub const DIST_FACETS_MAX: i64 = 4;
/// the Wilson interval drawn around an error ratio
pub const RATIO_LEVEL: f64 = 0.95;
pub const RATIO_METHOD: &str = "Wilson score on counts = mean rate x step";

static HINT_WINDOW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[5m\]").unwrap());
static LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
static BRACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([^{}]*)\}").unwrap());

/// What the catalog knows about a role's metric.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricInfo {
    pub name: String,
    /// counter | gauge | histogram | summary | None (unknown)
    pub r#type: Option<String>,
    /// a native histogram: no _bucket/_count series
    pub native: bool,
    /// the catalog has a bounded_by relation from it
    pub bounded: bool,
}

impl MetricInfo {
    fn is(&self, t: &str) -> bool {
        self.r#type.as_deref() == Some(t)
    }
}

/// A binding_suggest role detail: its form and expr hint (labels are conventions).
#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    pub form: String,
    pub expr: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RolePlan {
    pub role: String,
    pub metric: String,
    /// rate | error_ratio | errors | distribution | mean | value | utilization | saturation |
    /// concurrency
    pub form: String,
    pub question: String,
    /// line forms
    pub expr: Option<String>,
    /// distribution: the histogram selector
    pub selector: Option<String>,
    /// distribution: members
    pub by: Vec<String>,
    /// error_ratio: errors per second
    pub num: Option<String>,
    /// error_ratio: requests per second
    pub den: Option<String>,
    pub notes: Vec<String>,
    /// the role cannot be drawn as asked (e.g. an error split with no known status label)
    pub unresolved: Option<String>,
    pub unit: Option<String>,
    /// natural axis the role itself implies
    pub bounds: Option<(f64, f64)>,
}

impl RolePlan {
    fn new(role: &str, metric: &str, form: &str, question: &str) -> RolePlan {
        RolePlan {
            role: role.into(),
            metric: metric.into(),
            form: form.into(),
            question: question.into(),
            ..Default::default()
        }
    }
}

const ROLE_QUESTIONS: [((&str, &str), &str); 9] = [
    (("RED", "rate"), "How many requests per second does {key} serve?"),
    (("RED", "errors"), "What share of {key}'s requests fail?"),
    (("RED", "duration"), "How long do {key}'s requests take?"),
    (
        ("littles_law", "arrival_rate"),
        "How fast do requests arrive at {key} (λ)?",
    ),
    (
        ("littles_law", "latency"),
        "How long does a request spend in {key} (W)?",
    ),
    (
        ("littles_law", "concurrency"),
        "How many requests are in flight in {key} (L)?",
    ),
    (
        ("USE", "utilization"),
        "How busy is {key} (share of its capacity in use)?",
    ),
    (("USE", "saturation"), "How much work is waiting for {key}?"),
    (("USE", "errors"), "How often does {key} report errors?"),
];

pub fn role_question(kind: &str, role: &str, key: &str) -> String {
    match ROLE_QUESTIONS.iter().find(|((k, r), _)| *k == kind && *r == role) {
        Some((_, q)) => q.replace("{key}", key),
        None => format!("{kind} {role} of {key}"),
    }
}

/// `matcher_text`: `k="v"` pairs sorted by label; a key that is not a label name is refused.
pub fn matcher_text(matchers: &[(String, String)]) -> Result<String> {
    for (k, _) in matchers {
        if !LABEL.is_match(k) {
            return Err(AppError::invalid(format!(
                "matchers: {} is not a label name",
                tn_model::pyjson::repr_str(k)
            )));
        }
    }
    let mut sorted: Vec<&(String, String)> = matchers.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(sorted
        .iter()
        .map(|(k, v)| format!("{k}={}", tn_model::pyjson::dumps(&Value::String(v.clone()))))
        .collect::<Vec<_>>()
        .join(","))
}

pub fn sel(name: &str, matchers: &[(String, String)], extra: Option<&str>) -> Result<String> {
    let text = matcher_text(matchers)?;
    let inner: Vec<&str> = [text.as_str(), extra.unwrap_or("")]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect();
    Ok(if inner.is_empty() {
        name.to_string()
    } else {
        format!("{name}{{{}}}", inner.join(","))
    })
}

fn ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == ':'
}

/// Narrow every occurrence of the given metric names in `expr` to `matchers`, merging into an
/// existing `{...}`. Names are matched whole (not as a prefix of a longer name).
pub fn with_matchers(expr: &str, names: &BTreeSet<String>, matchers: &[(String, String)]) -> Result<String> {
    let text = matcher_text(matchers)?;
    if text.is_empty() {
        return Ok(expr.to_string());
    }
    let mut alts: Vec<&String> = names.iter().filter(|n| !n.is_empty()).collect();
    if names.iter().all(|n| n.is_empty()) {
        // Python: an empty alternation (no names) leaves the expression as it is
        return Ok(expr.to_string());
    }
    alts.sort_by_key(|n| std::cmp::Reverse(n.chars().count()));
    let mut out = String::new();
    let mut i = 0;
    let bytes = expr;
    while i < bytes.len() {
        let before_ok = bytes[..i].chars().next_back().is_none_or(|c| !ident(c));
        let hit = if before_ok {
            alts.iter().find(|n| {
                bytes[i..].starts_with(n.as_str()) && bytes[i + n.len()..].chars().next().is_none_or(|c| !ident(c))
            })
        } else {
            None
        };
        let Some(name) = hit else {
            let c = bytes[i..].chars().next().expect("a char");
            out.push(c);
            i += c.len_utf8();
            continue;
        };
        let mut j = i + name.len();
        let mut inner = String::new();
        if bytes[j..].starts_with('{')
            && let Some(close) = bytes[j + 1..].find(['{', '}'])
            && bytes[j + 1 + close..].starts_with('}')
        {
            inner = strip(&bytes[j + 1..j + 1 + close]).to_string();
            j += close + 2;
        }
        let sep = if inner.is_empty() { "" } else { "," };
        out.push_str(&format!("{name}{{{inner}{sep}{text}}}"));
        i = j;
    }
    Ok(out)
}

/// A usable query from a hint: no trailing comment, the suggester's fixed 5m window replaced by
/// the step-aware rate interval. Histogram/summary hints are descriptions, not queries.
pub fn hint_expr(hint: Option<&Hint>) -> Option<String> {
    let h = hint?;
    let expr = h.expr.as_deref().filter(|e| !e.is_empty())?;
    if h.form == "histogram" || h.form == "summary" {
        return None;
    }
    let head = strip(expr.split('#').next().unwrap_or(""));
    let out = HINT_WINDOW
        .replace_all(head, regex::NoExpand(&format!("[{RATE_INTERVAL}]")))
        .to_string();
    if out.is_empty() { None } else { Some(out) }
}

/// The status matcher of a label_split hint, e.g. `http_response_status_code=~"5.."`.
pub fn split_matcher(hint: Option<&Hint>) -> Option<String> {
    let expr = hint?.expr.as_deref().filter(|e| !e.is_empty())?;
    BRACES.captures(expr).map(|c| strip(&c[1]).to_string())
}

fn by(join_on: &[String]) -> String {
    if join_on.is_empty() {
        String::new()
    } else {
        format!(" by ({})", join_on.join(", "))
    }
}

/// Events per second of one metric (unaggregated): a counter's rate, a histogram's
/// observation-count rate; a gauge is taken as already per second.
pub fn per_second(m: &MetricInfo, matchers: &[(String, String)], extra: Option<&str>) -> Result<String> {
    let ri = RATE_INTERVAL;
    Ok(if m.is("histogram") && m.native {
        format!("histogram_count(rate({}[{ri}]))", sel(&m.name, matchers, extra)?)
    } else if m.is("histogram") || m.is("summary") {
        format!("rate({}[{ri}])", sel(&format!("{}_count", m.name), matchers, extra)?)
    } else if m.is("gauge") {
        sel(&m.name, matchers, extra)?
    } else {
        format!("rate({}[{ri}])", sel(&m.name, matchers, extra)?)
    })
}

pub fn summed(inner: &str, join_on: &[String]) -> String {
    format!("sum{} ({inner})", by(join_on))
}

fn assumed(role: &str) -> &'static str {
    match role {
        "rate" | "arrival_rate" | "errors" => "counter",
        "concurrency" | "utilization" | "saturation" => "gauge",
        _ => "value",
    }
}

/// What `plan_role` is given besides the role and its metric.
pub struct PlanCtx<'a> {
    pub key: &'a str,
    pub join_on: &'a [String],
    pub matchers: &'a [(String, String)],
    pub hint: Option<&'a Hint>,
    pub rate_metric: Option<&'a MetricInfo>,
    pub error_matcher: Option<&'a str>,
    /// catalogued metric names a hint expr may mention
    pub names: &'a [String],
}

/// How one bound role is drawn.
pub fn plan_role(kind: &str, role: &str, m: &MetricInfo, cx: &PlanCtx<'_>) -> Result<RolePlan> {
    let j = cx.join_on;
    let mt = cx.matchers;
    let q = role_question(kind, role, cx.key);
    let mut hexpr = hint_expr(cx.hint);
    if let Some(h) = &hexpr {
        let mut names: BTreeSet<String> = cx.names.iter().cloned().collect();
        names.insert(m.name.clone());
        hexpr = Some(with_matchers(h, &names, mt)?);
    }
    let mut notes: Vec<String> = vec![];
    if m.r#type.is_none() {
        notes.push(format!(
            "{}: type unknown to the catalog; drawn as a {}",
            m.name,
            assumed(role)
        ));
    }
    let ri = RATE_INTERVAL;
    let plan = |form: &str| RolePlan::new(role, &m.name, form, &q);

    if role == "rate" || role == "arrival_rate" {
        if m.is("histogram") || m.is("summary") {
            notes.push(format!("rate of {}'s observation count", m.name));
        }
        if m.is("gauge") {
            notes.push(format!("{} is a gauge: taken as already per second", m.name));
        }
        return Ok(RolePlan {
            expr: Some(summed(&per_second(m, mt, None)?, j)),
            notes,
            ..plan("rate")
        });
    }

    if role == "errors" && kind == "RED" {
        let split =
            cx.hint.is_some_and(|h| h.form == "label_split") || cx.rate_metric.is_some_and(|r| m.name == r.name);
        if split {
            let matcher = cx
                .error_matcher
                .filter(|e| !e.is_empty())
                .map(String::from)
                .or_else(|| split_matcher(cx.hint));
            let Some(matcher) = matcher.filter(|x| !x.is_empty() && !x.contains('<')) else {
                return Ok(RolePlan {
                    unresolved: Some(format!(
                        "errors are a split of {} by its status label, which the catalog does not name: pass \
                         error_matcher (e.g. status_code=~\"5..\")",
                        m.name
                    )),
                    ..plan("error_ratio")
                });
            };
            notes.push(format!(
                "errors: {} where {matcher} (label names are conventions)",
                m.name
            ));
            return Ok(RolePlan {
                num: Some(summed(&per_second(m, mt, Some(&matcher))?, j)),
                den: Some(summed(&per_second(m, mt, None)?, j)),
                notes,
                unit: Some("ratio".into()),
                bounds: Some((0.0, 1.0)),
                ..plan("error_ratio")
            });
        }
        let num = summed(&per_second(m, mt, None)?, j);
        let Some(rate) = cx.rate_metric else {
            notes.push("no request-rate role: errors are drawn as a rate, not a share".into());
            return Ok(RolePlan {
                expr: Some(num),
                notes,
                ..plan("errors")
            });
        };
        notes.push(format!("errors: {} over the requests of {}", m.name, rate.name));
        return Ok(RolePlan {
            num: Some(num),
            den: Some(summed(&per_second(rate, mt, None)?, j)),
            notes,
            unit: Some("ratio".into()),
            bounds: Some((0.0, 1.0)),
            ..plan("error_ratio")
        });
    }

    if role == "duration" || role == "latency" {
        if m.is("histogram") {
            let name = if m.native {
                m.name.clone()
            } else {
                format!("{}_bucket", m.name)
            };
            return Ok(RolePlan {
                selector: Some(sel(&name, mt, None)?),
                by: j.to_vec(),
                notes,
                ..plan("distribution")
            });
        }
        if m.is("summary") {
            notes.push(format!(
                "{} is a summary: its quantiles cannot be merged across instances, so its mean (sum / count) is drawn",
                m.name
            ));
            let b = by(j);
            let expr = format!(
                "sum{b} (rate({}[{ri}])) / sum{b} (rate({}[{ri}]))",
                sel(&format!("{}_sum", m.name), mt, None)?,
                sel(&format!("{}_count", m.name), mt, None)?
            );
            return Ok(RolePlan {
                expr: Some(expr),
                notes,
                ..plan("mean")
            });
        }
        notes.push(format!(
            "{} is not a histogram: drawn per series as reported, never averaged across series",
            m.name
        ));
        return Ok(RolePlan {
            expr: Some(sel(&m.name, mt, None)?),
            notes,
            ..plan("value")
        });
    }

    let plain = || -> Result<String> {
        Ok(if m.is("counter") {
            format!("rate({}[{ri}])", sel(&m.name, mt, None)?)
        } else {
            sel(&m.name, mt, None)?
        })
    };

    if role == "utilization" {
        let expr = match hexpr {
            Some(h) => h,
            None => plain()?,
        };
        return Ok(RolePlan {
            expr: Some(expr),
            notes,
            ..plan("utilization")
        });
    }

    if role == "saturation" {
        let plain = plain()?;
        if m.bounded {
            notes.push(format!(
                "{} has a bounded_by limit: kept per series so the limit lines up",
                m.name
            ));
            return Ok(RolePlan {
                expr: Some(plain),
                notes,
                ..plan("saturation")
            });
        }
        let expr = match hexpr {
            Some(h) => h,
            None if !j.is_empty() => summed(&plain, j),
            None => plain,
        };
        return Ok(RolePlan {
            expr: Some(expr),
            notes,
            ..plan("saturation")
        });
    }

    if role == "concurrency" {
        if let Some(t) = m.r#type.as_deref().filter(|t| *t != "gauge") {
            notes.push(format!("{} is a {t}, not a gauge of requests in flight", m.name));
        }
        let expr = match hexpr {
            Some(h) => h,
            None => summed(&sel(&m.name, mt, None)?, j),
        };
        return Ok(RolePlan {
            expr: Some(expr),
            notes,
            ..plan("concurrency")
        });
    }

    // USE errors (and anything else): a rate of events, or the gauge as reported
    let expr = match hexpr {
        Some(h) => h,
        None => {
            let inner = if !m.is("gauge") {
                format!("rate({}[{ri}])", sel(&m.name, mt, None)?)
            } else {
                sel(&m.name, mt, None)?
            };
            if j.is_empty() { inner } else { summed(&inner, j) }
        }
    };
    Ok(RolePlan {
        expr: Some(expr),
        notes,
        ..plan("errors")
    })
}

/// The natural upper bound of a utilization whose values span [lo, hi]: 1 for a share, 100 for
/// a percentage (by its expression), None when the data do not agree with either.
pub fn natural_bound(lo: f64, hi: f64, expr: &str) -> Option<f64> {
    if lo < -0.01 {
        return None;
    }
    if hi <= 1.05 {
        return Some(1.0);
    }
    if hi <= 105.0 && (expr.contains("percent") || expr.contains("100")) {
        return Some(100.0);
    }
    None
}

/// One row of an error-ratio dataset: the bucket and its Wilson interval.
#[derive(Clone, Debug, PartialEq)]
pub struct RatioRow {
    pub bucket: Bucket,
    pub lo: f64,
    pub hi: f64,
}

fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite())
}

/// `born_counters.fill_absent` as `_born_fill` uses it: the live-sibling steps before the
/// series' first row and after its last.
fn lead_trail(ts: &[i64], alive: &[i64]) -> Vec<i64> {
    let (Some(first), Some(last)) = (ts.first(), ts.last()) else {
        return vec![];
    };
    let mut out: Vec<i64> = alive.iter().copied().filter(|t| t < first).collect();
    out.extend(alive.iter().copied().filter(|t| t > last));
    out
}

fn uniq(mut v: Vec<i64>) -> Vec<i64> {
    v.sort_unstable();
    v.dedup();
    v
}

/// errors / requests per member and step with a Wilson interval (`error_ratio`).
///
/// Counts are the mean per-second rate times the step, so the interval is the sampling
/// uncertainty of a share of that many requests. A step with no requests has no share (left out,
/// never 0). A member whose error series is absent entirely reads as 0 errors, and so do the
/// steps before its error series' first point and after its last (born on the first error). A
/// step with no error value between observed points is lost data: excluded, disclosed.
pub fn error_ratio(num: &FetchResult, den: &FetchResult, step_ms: i64) -> (Vec<RatioRow>, Vec<SeriesRow>, Vec<String>) {
    let step_s = step_ms as f64 / 1000.0;
    let labels_of = |r: &FetchResult| -> HashMap<String, String> {
        r.series
            .iter()
            .map(|s| (s.series_id.clone(), s.labels.clone()))
            .collect()
    };
    let num_labels = labels_of(num);
    let den_labels = labels_of(den);
    let num_ids: HashSet<&String> = num_labels.values().collect();
    let mut num_vals: HashMap<(String, i64), f64> = HashMap::new();
    let mut num_rows: Vec<(String, Vec<i64>)> = vec![];
    for b in &num.buckets {
        let lab = num_labels.get(&b.series_id).cloned().unwrap_or_default();
        match num_rows.iter_mut().find(|(l, _)| *l == lab) {
            Some((_, ts)) => ts.push(b.ts_ms),
            None => num_rows.push((lab.clone(), vec![b.ts_ms])),
        }
        if let Some(v) = finite(b.avg) {
            num_vals.insert((lab, b.ts_ms), v);
        }
    }
    // _born_fill
    let mut alive: HashMap<String, Vec<i64>> = HashMap::new();
    for b in &den.buckets {
        if finite(b.avg).is_some() {
            let lab = den_labels.get(&b.series_id).cloned().unwrap_or_default();
            alive.entry(lab).or_default().push(b.ts_ms);
        }
    }
    let mut born = 0usize;
    for (lab, ts) in &num_rows {
        let Some(live) = alive.get(lab) else {
            continue;
        };
        let filled = lead_trail(&uniq(ts.clone()), &uniq(live.clone()));
        born += filled.len();
        for x in filled {
            num_vals.insert((lab.clone(), x), 0.0);
        }
    }
    let mut rows: Vec<RatioRow> = vec![];
    let mut absent: BTreeSet<String> = BTreeSet::new();
    let (mut clipped, mut gap_steps) = (0usize, 0usize);
    for b in &den.buckets {
        let Some(rate) = finite(b.avg).filter(|r| *r > 0.0) else {
            continue;
        };
        let lab = den_labels.get(&b.series_id).cloned().unwrap_or_default();
        let n = rate * step_s;
        let has_series = num_ids.contains(&lab);
        if !has_series {
            absent.insert(lab.clone());
        }
        let mut k = match num_vals.get(&(lab.clone(), b.ts_ms)) {
            Some(k) => *k,
            None if has_series => {
                gap_steps += 1; // the series exists but has no value here: lost data, not 0
                continue;
            }
            None => 0.0, // no error series at all for this member: 0, disclosed below
        };
        if k < 0.0 {
            k = 0.0;
        }
        k *= step_s;
        if k > n {
            clipped += 1;
            k = n;
        }
        let p = k / n;
        let (lo, hi) = wilson(k, n, Z95);
        // float noise at p = 0 or 1 (Python's min/max: the first unless the second is beyond)
        let lo = if p < lo { p } else { lo };
        let hi = if p > hi { p } else { hi };
        rows.push(RatioRow {
            bucket: Bucket {
                ts_ms: b.ts_ms,
                series_id: b.series_id.clone(),
                avg: Some(p),
                min: Some(p),
                max: Some(p),
                count: b.count,
            },
            lo,
            hi,
        });
    }
    let mut notes: Vec<String> = vec![];
    if !absent.is_empty() {
        let shown: Vec<&str> = absent.iter().take(3).map(String::as_str).collect();
        let more = if absent.len() > 3 {
            format!(" (+{})", absent.len() - 3)
        } else {
            String::new()
        };
        notes.push(format!(
            "{} member(s) report no error series: counted as 0 errors at steps where their requests report ({}{more}; \
             measurement-system assumption: error counters are born on their first error, born_counters)",
            absent.len(),
            shown.join(", ")
        ));
    }
    if born > 0 {
        notes.push(format!(
            "error series born inside the window: {born} member-steps before its first point or after its last \
             counted as 0 errors where requests report (measurement-system assumption: born on the first error, as \
             analyze reads it, born_counters)"
        ));
    }
    if gap_steps > 0 {
        notes.push(format!(
            "error series has no value at {gap_steps} member-steps: excluded, not counted as 0"
        ));
    }
    if clipped > 0 {
        notes.push(format!(
            "{clipped} step(s) had more errors than requests (rates sampled apart): clipped to 1"
        ));
    }
    if rows.is_empty() {
        notes.push("no step had any requests: there is no error share to draw".into());
    }
    let used: HashSet<&String> = rows.iter().map(|r| &r.bucket.series_id).collect();
    let series = den
        .series
        .iter()
        .filter(|s| used.contains(&s.series_id))
        .cloned()
        .collect();
    (rows, series, notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mt(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn selectors_sort_and_quote_matchers() {
        let m = mt(&[("z", "1"), ("a", "x\"y")]);
        assert_eq!(
            sel("m", &m, Some("code=~\"5..\"")).unwrap(),
            "m{a=\"x\\\"y\",z=\"1\",code=~\"5..\"}"
        );
        assert_eq!(sel("m", &[], None).unwrap(), "m");
        assert!(matcher_text(&mt(&[("bad-label", "x")])).is_err());
    }

    #[test]
    fn with_matchers_matches_whole_names_and_merges() {
        let names: BTreeSet<String> = ["foo", "foo_total"].iter().map(|s| s.to_string()).collect();
        let m = mt(&[("svc", "a")]);
        assert_eq!(
            with_matchers("rate(foo_total{x=\"1\"}[5m]) / foo + foo_bar + afoo", &names, &m).unwrap(),
            "rate(foo_total{x=\"1\",svc=\"a\"}[5m]) / foo{svc=\"a\"} + foo_bar + afoo"
        );
        assert_eq!(with_matchers("foo{ }", &names, &m).unwrap(), "foo{svc=\"a\"}");
        assert_eq!(with_matchers("foo", &names, &[]).unwrap(), "foo");
    }

    #[test]
    fn hints() {
        let h = Hint {
            form: "label_split".into(),
            expr: Some("sum(rate(x{code=~\"5..\"}[5m])) # errors".into()),
        };
        assert_eq!(
            hint_expr(Some(&h)).unwrap(),
            "sum(rate(x{code=~\"5..\"}[$__rate_interval]))"
        );
        assert_eq!(split_matcher(Some(&h)).unwrap(), "code=~\"5..\"");
    }

    #[test]
    fn ratio_counts_absent_members_as_zero() {
        let row = |sid: &str, ts: i64, v: f64| Bucket {
            ts_ms: ts,
            series_id: sid.into(),
            avg: Some(v),
            min: Some(v),
            max: Some(v),
            count: Some(1),
        };
        let den = FetchResult {
            buckets: vec![row("a", 0, 10.0), row("a", 60_000, 10.0), row("b", 0, 5.0)],
            series: vec![
                SeriesRow {
                    series_id: "a".into(),
                    labels: "{\"s\": \"a\"}".into(),
                },
                SeriesRow {
                    series_id: "b".into(),
                    labels: "{\"s\": \"b\"}".into(),
                },
            ],
            ..Default::default()
        };
        let num = FetchResult {
            buckets: vec![row("x", 60_000, 1.0)],
            series: vec![SeriesRow {
                series_id: "x".into(),
                labels: "{\"s\": \"a\"}".into(),
            }],
            ..Default::default()
        };
        let (rows, series, notes) = error_ratio(&num, &den, 60_000);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].bucket.avg, Some(0.0)); // born on its first error
        assert!((rows[1].bucket.avg.unwrap() - 0.1).abs() < 1e-12);
        assert_eq!(series.len(), 2);
        assert_eq!(notes.len(), 2);
    }
}
