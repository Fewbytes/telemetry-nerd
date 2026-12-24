//! Query a name-template family as one metric (port of `catalog/family_query.py`, bead
//! 2as.26): the template in a metric-name position selects every member and exposes the encoded
//! text as the `dimension` label.

use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::error::{Result, ValueError};
use crate::pyjson::repr_str;
use crate::pytext::{py_regex, re_escape, strip};

pub const DIMENSION_LABEL: &str = "dimension";
pub const SLOT: &str = "*";
const IDENT: &str = r"[A-Za-z_:][A-Za-z0-9_:]*\*[A-Za-z0-9_:*]*";

static STRING: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r#""(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`[^`]*`"#));
static RANGE_CALL: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(&format!(
        r"(?P<fn>[A-Za-z_][A-Za-z0-9_]*)\(\s*(?P<t>{IDENT})\s*(?P<m>\{{[^{{}}]*\}})?\s*(?P<r>\[[^\]]+\])\s*\)"
    ))
});
// `(?<![A-Za-z0-9_:"'\[])` is checked by hand (no lookbehind in this engine)
static INSTANT: LazyLock<Regex> =
    LazyLock::new(|| py_regex(&format!(r"\A(?P<t>{IDENT})\s*(?P<m>\{{[^{{}}]*\}})?")));
static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("\x00([0-9]+)\x00").expect("regex"));

/// (PromQL name matcher, capture regex) for a template with one slot; errors (Python's
/// `FamilyQueryRefused`, a ValueError) otherwise.
pub fn name_regex(template: &str) -> Result<(String, String)> {
    if template.matches(SLOT).count() != 1 {
        return Err(ValueError::new(format!(
            "{} must have exactly one slot ({SLOT})",
            repr_str(template)
        )));
    }
    let (pre, suf) = template.split_once(SLOT).expect("one slot");
    let (pre, suf) = (re_escape(pre), re_escape(suf));
    Ok((format!("{pre}.+{suf}"), format!("{pre}(.+){suf}")))
}

fn selector(template: &str, matchers: Option<&str>) -> Result<String> {
    let (m, _) = name_regex(template)?;
    let s = strip(matchers.unwrap_or(""));
    let inner = if s.chars().count() >= 2 {
        let mut c = s.chars();
        c.next();
        c.next_back();
        strip(c.as_str()).to_string()
    } else {
        String::new()
    };
    let extra = if inner.is_empty() {
        String::new()
    } else {
        format!(",{inner}")
    };
    Ok(format!("{{__name__=~\"{m}\"{extra}}}"))
}

fn replace(selector_or_call: &str, template: &str) -> Result<String> {
    let (_, cap) = name_regex(template)?;
    Ok(format!(
        "label_replace({selector_or_call}, \"{DIMENSION_LABEL}\", \"$1\", \"__name__\", \"{cap}\")"
    ))
}

/// `expr` with known family templates expanded, and the templates used. Text inside string
/// literals is never touched; a range function over a family errors unless `keeps_names`.
pub fn rewrite(
    expr: &str,
    is_family: &dyn Fn(&str) -> bool,
    keeps_names: bool,
) -> Result<(String, Vec<String>)> {
    let mut literals: Vec<String> = vec![];
    let masked = STRING.replace_all(expr, |m: &Captures| {
        literals.push(m[0].to_string());
        format!("\x00{}\x00", literals.len() - 1)
    });
    let mut used = vec![];
    let text = rewrite_code(&masked, is_family, keeps_names, &mut used)?;
    let out = PLACEHOLDER.replace_all(&text, |m: &Captures| {
        m[1].parse::<usize>()
            .ok()
            .and_then(|i| literals.get(i))
            .cloned()
            .unwrap_or_default()
    });
    Ok((out.into_owned(), used))
}

fn rewrite_code(
    text: &str,
    is_family: &dyn Fn(&str) -> bool,
    keeps_names: bool,
    used: &mut Vec<String>,
) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for m in RANGE_CALL.captures_iter(text) {
        let whole = m.get(0).expect("match");
        out.push_str(&text[last..whole.start()]);
        last = whole.end();
        let t = &m["t"];
        if !is_family(t) {
            out.push_str(whole.as_str());
            continue;
        }
        if !keeps_names {
            return Err(ValueError::new(format!(
                "{}({t}[...]) would drop the metric name, losing the {DIMENSION_LABEL} \
and merging members. A range function over a family needs MetricsQL \
(keep_metric_names): use a victoriametrics source, or query members one by one",
                &m["fn"]
            )));
        }
        used.push(t.to_string());
        let sel = selector(t, m.name("m").map(|x| x.as_str()))?;
        out.push_str(&replace(
            &format!("{}({sel}{}) keep_metric_names", &m["fn"], &m["r"]),
            t,
        )?);
    }
    out.push_str(&text[last..]);
    let text = out;
    let mut out = String::with_capacity(text.len());
    let (mut i, mut last) = (0usize, 0usize);
    while i < text.len() {
        let before = text[..i].chars().next_back();
        let blocked = before.is_some_and(|c| c.is_ascii_alphanumeric() || "_:\"'[".contains(c));
        if !blocked && let Some(m) = INSTANT.captures(&text[i..]) {
            let end = i + m.get(0).expect("match").end();
            let t = &m["t"];
            if is_family(t) {
                used.push(t.to_string());
                out.push_str(&text[last..i]);
                out.push_str(&replace(&selector(t, m.name("m").map(|x| x.as_str()))?, t)?);
                last = end;
            }
            i = end;
            continue;
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }
    out.push_str(&text[last..]);
    Ok(out)
}
