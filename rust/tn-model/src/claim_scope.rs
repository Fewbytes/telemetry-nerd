//! Which evidence series a finding's `scope.selector` names (port of `core/claim_scope.py`,
//! spec 2026-10-02 §4.4). Label matchers are applied with Prometheus semantics (a regex is
//! fully anchored and `.` matches a newline); an expression whose matchers cannot be tied to its
//! output series is not read (the scope is *undetermined*).
//!
//! The scanner works on characters, as Python does, so every offset and message matches.
//! Regex matchers compile with Rust's `regex` (RE2-like, as Prometheus): a pattern Python's `re`
//! accepts but RE2 does not (lookaround, backreferences) is refused here as invalid, and the
//! "is invalid (...)" text carries this engine's error, not Python's.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::pyjson::repr_str;
use crate::pytext::{is_space, py_regex};

/// Python's `Unreadable(ValueError)`: why the selector cannot be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreadable(pub String);

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unreadable {}

type R<T> = std::result::Result<T, Unreadable>;

fn unreadable<T>(m: impl Into<String>) -> R<T> {
    Err(Unreadable(m.into()))
}

static MODIFIERS: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(r"(?i)\boffset\s+-?[0-9a-zA-Z.]+|@\s*(?:start\s*\(\s*\)|end\s*\(\s*\)|[0-9.eE+-]+)")
});
static GROUPING: LazyLock<Regex> = LazyLock::new(|| py_regex(r"(?i)\b(?:by|without)\s*\([^()]*\)"));
static COMBINES: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(concat!(
        r"(?i)[-+*/%^<>=!]|\b(?:and|or|unless|on|ignoring|group_left|group_right|label_replace|label_join",
        r"|count_values|absent|absent_over_time|vector|scalar)\b"
    ))
});
static RE2_ONLY: LazyLock<Regex> = LazyLock::new(|| py_regex(r"\[:\^?[a-z]+:\]|\\[pP]"));
static MATCHING: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(concat!(
        r"(?i)^\s*(?P<bool>bool\b)?\s*(?:(?P<kind>on|ignoring)\s*\((?P<labels>[^()]*)\))?",
        r"\s*(?:(?P<group>group_left|group_right)\s*(?:\((?P<extra>[^()]*)\))?)?"
    ))
});
static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(r"(?i)^[+-]?(?:0x[0-9a-f]+|inf|nan|(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)$")
});
static CALL: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(r"^([A-Za-z_:][A-Za-z0-9_:]*)\s*(?:(?:by|without)\s*\([^()]*\)\s*)?\(")
});
static TRAILING: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"(?i)^\s*(?:(?:by|without)\s*\([^()]*\))?\s*$"));
static LABEL_AT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*").expect("regex"));
static OP_AT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:=~|!~|!=|=)").expect("regex"));
static MANTISSA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A\d+\.?\d*[eE]\n?\z").expect("regex"));
static LOOSE_HEAD: LazyLock<Regex> = LazyLock::new(|| py_regex(r"(?i)^(by|without)\s+"));

const KEYWORDS: [&str; 6] = ["by", "without", "bool", "inf", "nan", "offset"];
const REWRITES: [&str; 6] = [
    "label_replace",
    "label_join",
    "count_values",
    "absent",
    "absent_over_time",
    "scalar",
];

fn s(c: &[char]) -> String {
    c.iter().collect()
}

fn strip(c: &[char]) -> &[char] {
    let a = c.iter().position(|x| !is_space(*x)).unwrap_or(c.len());
    let b = c.iter().rposition(|x| !is_space(*x)).map_or(a, |i| i + 1);
    &c[a..b.max(a)]
}

fn rstrip(c: &[char]) -> &[char] {
    let b = c.iter().rposition(|x| !is_space(*x)).map_or(0, |i| i + 1);
    &c[..b]
}

fn ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == ':'
}

fn ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == ':'
}

/// A label matcher; equality and hashing ignore the compiled regex, as in Python.
#[derive(Clone, Debug)]
pub struct Matcher {
    pub label: String,
    pub op: String,
    pub value: String,
    re: Option<Regex>,
}

impl PartialEq for Matcher {
    fn eq(&self, o: &Self) -> bool {
        self.label == o.label && self.op == o.op && self.value == o.value
    }
}

impl Eq for Matcher {}

impl Matcher {
    /// An `=`/`!=` matcher, or a regex one (`=~`/`!~`) compiled as `_matcher` does.
    pub fn new(label: &str, op: &str, value: &str) -> R<Matcher> {
        let mut m = Matcher {
            label: label.into(),
            op: op.into(),
            value: value.into(),
            re: None,
        };
        if op != "=~" && op != "!~" {
            return Ok(m);
        }
        if RE2_ONLY.is_match(value) {
            return unreadable(format!(
                "regex {} uses RE2 syntax (POSIX class or \\p) this check does not evaluate",
                repr_str(value)
            ));
        }
        match Regex::new(&format!("(?s)\\A(?:{value})\\z")) {
            Ok(re) => m.re = Some(re),
            Err(e) => {
                let why = e
                    .to_string()
                    .lines()
                    .last()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                return unreadable(format!("regex {} is invalid ({why})", repr_str(value)));
            }
        }
        Ok(m)
    }

    fn eq_name(name: &str) -> Matcher {
        Matcher {
            label: "__name__".into(),
            op: "=".into(),
            value: name.into(),
            re: None,
        }
    }

    pub fn matches(&self, v: &str) -> bool {
        match self.op.as_str() {
            "=" => v == self.value,
            "!=" => v != self.value,
            op => {
                let hit = self.re.as_ref().is_some_and(|r| r.is_match(v));
                if op == "=~" { hit } else { !hit }
            }
        }
    }
}

impl std::fmt::Display for Matcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = self.value.replace('\\', "\\\\").replace('"', "\\\"");
        write!(f, "{}{}\"{}\"", self.label, self.op, value)
    }
}

fn escape(c: char) -> Option<char> {
    Some(match c {
        'n' => '\n',
        't' => '\t',
        'r' => '\r',
        '\\' => '\\',
        '"' => '"',
        '\'' => '\'',
        '`' => '`',
        _ => return None,
    })
}

/// PromQL string literal at s[i] -> (value, end).
fn string_at(s: &[char], i: usize) -> R<(String, usize)> {
    let q = s[i];
    let mut out = String::new();
    let mut j = i + 1;
    while j < s.len() {
        let c = s[j];
        if c == q {
            return Ok((out, j + 1));
        }
        if c == '\\' && q != '`' && j + 1 < s.len() {
            match escape(s[j + 1]) {
                Some(e) => out.push(e),
                None => {
                    out.push('\\');
                    out.push(s[j + 1]);
                }
            }
            j += 2;
            continue;
        }
        out.push(c);
        j += 1;
    }
    unreadable("unterminated string")
}

fn is_quote(c: char) -> bool {
    matches!(c, '"' | '\'' | '`')
}

/// Matchers inside one `{...}` (without the braces).
fn body(s: &[char]) -> R<Vec<Matcher>> {
    let mut out = vec![];
    let (mut i, n) = (0usize, s.len());
    loop {
        while i < n && " \t\n,".contains(s[i]) {
            i += 1;
        }
        if i >= n {
            return Ok(out);
        }
        let label;
        if is_quote(s[i]) {
            (label, i) = string_at(s, i)?;
        } else {
            let rest = self::s(&s[i..]);
            match LABEL_AT.find(&rest) {
                Some(m) => {
                    label = m.as_str().to_string();
                    i += m.as_str().chars().count();
                }
                None => return unreadable(format!("cannot read a label at {}", repr_str(&rest))),
            }
        }
        while i < n && " \t\n".contains(s[i]) {
            i += 1;
        }
        let rest = self::s(&s[i..]);
        let Some(op) = OP_AT.find(&rest) else {
            out.push(Matcher::eq_name(&label)); // a bare quoted name: {"metric.name"}
            continue;
        };
        let op = op.as_str().to_string();
        i += op.len();
        while i < n && " \t\n".contains(s[i]) {
            i += 1;
        }
        if i >= n || !is_quote(s[i]) {
            return unreadable("matcher value must be a string");
        }
        let value;
        (value, i) = string_at(s, i)?;
        out.push(Matcher::new(&label, &op, &value)?);
    }
}

type Found = Vec<(Option<String>, Vec<char>)>;

/// (metric name before it or None, body) of every `{...}`, and expr with strings, selectors
/// and `[...]` ranges blanked out.
fn selectors(expr: &[char]) -> R<(Found, Vec<char>)> {
    let mut found: Found = vec![];
    let mut rest: Vec<char> = vec![];
    let (mut i, n) = (0usize, expr.len());
    while i < n {
        let c = expr[i];
        if is_quote(c) {
            (_, i) = string_at(expr, i)?;
            rest.push(' ');
        } else if c == '{' {
            let (mut j, mut depth) = (i + 1, 1i64);
            while depth != 0 {
                if j >= n {
                    return unreadable("unbalanced braces");
                }
                if is_quote(expr[j]) {
                    (_, j) = string_at(expr, j)?;
                    continue;
                }
                depth += match expr[j] {
                    '{' => 1,
                    '}' => -1,
                    _ => 0,
                };
                j += 1;
            }
            let head = rstrip(&rest).to_vec();
            // re.search(rf"({IDENT})$", head): the first ident start in the trailing ident run
            let run = head
                .iter()
                .rposition(|c| !ident_char(*c))
                .map_or(0, |p| p + 1);
            let start = (run..head.len()).find(|&p| ident_start(head[p]));
            let name = start.map(|p| s(&head[p..]));
            if let Some(p) = start {
                rest = head[..p].to_vec();
            }
            found.push((name, expr[i + 1..j - 1].to_vec()));
            rest.push(' ');
            i = j;
        } else if c == '[' {
            let Some(j) = (i..n).find(|&k| expr[k] == ']') else {
                return unreadable("unbalanced brackets");
            };
            rest.push(' ');
            i = j + 1;
        } else {
            rest.push(c);
            i += 1;
        }
    }
    Ok((found, rest))
}

/// `_BARE` matches: identifiers not preceded by `[0-9.A-Za-z_:]` -> (start, end) char spans.
fn bare_spans(rest: &[char]) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut i = 0;
    while i < rest.len() {
        let blocked = i > 0 && (ident_char(rest[i - 1]) || rest[i - 1] == '.');
        if !blocked && ident_start(rest[i]) {
            let mut j = i + 1;
            while j < rest.len() && ident_char(rest[j]) {
                j += 1;
            }
            out.push((i, j));
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

fn bare_names(rest: &[char]) -> Vec<String> {
    bare_spans(rest)
        .into_iter()
        .filter(|&(a, b)| {
            let w = s(&rest[a..b]).to_lowercase();
            let after = rest[b..].iter().find(|c| !is_space(**c));
            !KEYWORDS.contains(&w.as_str()) && after != Some(&'(')
        })
        .map(|(a, b)| s(&rest[a..b]))
        .collect()
}

/// `_LOOSE_GROUPING.finditer`: `\b(by|without)\s+(IDENT(?:\s*,\s*IDENT)*)(?!\s*\()` with
/// Python's backtracking: the longest list end whose next non-space is not `(`.
/// -> (start, end, keyword, labels)
fn loose_groupings(rest: &[char]) -> Vec<(usize, usize, String, String)> {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let label_start = |c: char| c.is_ascii_alphabetic() || c == '_';
    let label_char = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = vec![];
    let mut p = 0;
    while p < rest.len() {
        let at_b = (p == 0 || !word(rest[p - 1])) && word(rest[p]);
        let head = if at_b {
            LOOSE_HEAD
                .find(&s(&rest[p..]))
                .map(|m| m.as_str().to_string())
        } else {
            None
        };
        let Some(head) = head else {
            p += 1;
            continue;
        };
        let kw_len = head.trim_end_matches(is_space).chars().count();
        let mut q = p + head.chars().count();
        // the maximal identifier list and every char position an end may take
        let mut ends: Vec<usize> = vec![];
        let first = q;
        if q < rest.len() && label_start(rest[q]) {
            loop {
                let id_start = q;
                q += 1;
                while q < rest.len() && label_char(rest[q]) {
                    q += 1;
                }
                ends.extend(id_start + 1..=q);
                let mut k = q;
                while k < rest.len() && is_space(rest[k]) {
                    k += 1;
                }
                if k < rest.len() && rest[k] == ',' {
                    k += 1;
                    while k < rest.len() && is_space(rest[k]) {
                        k += 1;
                    }
                    if k < rest.len() && label_start(rest[k]) {
                        q = k;
                        continue;
                    }
                }
                break;
            }
        }
        let hit = ends
            .iter()
            .rev()
            .copied()
            .find(|&e| rest[e..].iter().find(|c| !is_space(**c)) != Some(&'('));
        match hit {
            Some(e) => {
                out.push((p, e, s(&rest[p..p + kw_len]), s(&rest[first..e])));
                p = e;
            }
            None => p += 1,
        }
    }
    out
}

/// How a selector was read: `matchers` None means not read (the scope is undetermined).
#[derive(Clone, Debug, PartialEq)]
pub struct SelectorRead {
    pub matchers: Option<Vec<Matcher>>,
    pub why: Option<String>,
    pub notes: Vec<String>,
}

fn sub_spans(text: &[char], re: &Regex) -> Vec<char> {
    re.replace_all(&s(text), " ").chars().collect()
}

pub fn read_selector(selector: &str) -> SelectorRead {
    let chars: Vec<char> = selector.chars().collect();
    let mut notes = vec![];
    let attempt = (|| -> R<Vec<Matcher>> {
        let (found, rest) = selectors(&chars)?;
        let mut rest = sub_spans(&sub_spans(&rest, &MODIFIERS), &GROUPING);
        let loose = loose_groupings(&rest);
        if !loose.is_empty() {
            for (_, _, kw, labels) in &loose {
                notes.push(format!(
                    "scope.selector is not PromQL ('{kw} {labels}' needs parentheses); read as grouping {} ({labels})",
                    kw.to_lowercase()
                ));
            }
            let mut out = vec![];
            let mut last = 0;
            for (a, b, _, _) in &loose {
                out.extend_from_slice(&rest[last..*a]);
                out.push(' ');
                last = *b;
            }
            out.extend_from_slice(&rest[last..]);
            rest = out;
        }
        let names = bare_names(&rest);
        if found.len() + names.len() > 1 {
            return unreadable("several selectors");
        }
        if COMBINES.is_match(&s(&rest)) {
            return unreadable("operators or label rewriting");
        }
        let Some((name, b)) = found.into_iter().next() else {
            return Ok(names.iter().map(|n| Matcher::eq_name(n)).collect());
        };
        let ms = body(&b)?;
        let mut out: Vec<Matcher> = name
            .filter(|n| !n.is_empty())
            .map(|n| Matcher::eq_name(&n))
            .into_iter()
            .collect();
        out.extend(ms);
        Ok(out)
    })();
    match attempt {
        Ok(ms) => SelectorRead {
            matchers: Some(ms),
            why: None,
            notes,
        },
        Err(e) => SelectorRead {
            matchers: None,
            why: Some(e.0),
            notes: vec![],
        },
    }
}

/// Label matchers (not `__name__`) every series of an evidence expression satisfies.
pub fn pinned_matchers(expr: Option<&str>) -> Vec<Matcher> {
    let Some(expr) = expr.filter(|e| !e.is_empty()) else {
        return vec![];
    };
    let read = read_expr(expr);
    let Some(alts) = read.alternatives.filter(|a| !a.is_empty()) else {
        return vec![];
    };
    let (first, others) = alts.split_first().expect("non-empty");
    first
        .iter()
        .filter(|m| m.label != "__name__" && others.iter().all(|o| o.contains(m)))
        .cloned()
        .collect()
}

pub fn undetermined_note(why: Option<&str>) -> String {
    format!(
        "scope undetermined: scope.selector could not be read into label matchers ({}); \
coverage was checked over every evidence series instead, so which series the claim \
is about is not established",
        why.unwrap_or("None")
    )
}

/// `info` | `warn` and the note's text.
pub type Note = (String, String);

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ClaimSeries {
    pub ids: Vec<String>,
    pub notes: Vec<Note>,
    pub mismatch: Option<String>,
    /// `metric` | `labels`
    pub mismatch_kind: Option<String>,
    pub labels_unchecked: bool,
    pub undetermined: bool,
}

/// Evidence series label sets by id.
pub type EvidenceLabels = BTreeMap<String, BTreeMap<String, String>>;

/// Evidence series (ids of `labels`) the selector names.
pub fn claim_series(
    selector: Option<&str>,
    labels: &EvidenceLabels,
    metric: Option<&str>,
    pinned: &[Matcher],
) -> ClaimSeries {
    let ids: Vec<String> = labels.keys().cloned().collect();
    let Some(selector) = selector else {
        return ClaimSeries {
            ids,
            ..Default::default()
        };
    };
    let read = read_expr(selector);
    let Some(alternatives) = read.alternatives else {
        return ClaimSeries {
            ids,
            notes: vec![("warn".into(), undetermined_note(read.why.as_deref()))],
            undetermined: true,
            ..Default::default()
        };
    };
    let notes: Vec<Note> = read
        .notes
        .iter()
        .map(|n| ("info".to_string(), n.clone()))
        .collect();
    let mut results: Vec<ClaimSeries> = alternatives
        .iter()
        .map(|a| claim_one(a, labels, metric, pinned))
        .collect();
    if results.len() == 1 {
        let mut r = results.pop().expect("one");
        r.notes = notes.into_iter().chain(r.notes).collect();
        return r;
    }
    let hits: Vec<&ClaimSeries> = results.iter().filter(|r| r.mismatch.is_none()).collect();
    if hits.is_empty() {
        let at = results
            .iter()
            .position(|x| x.mismatch_kind.as_deref() == Some("labels"))
            .unwrap_or(0);
        let mut r = results.swap_remove(at);
        r.notes = notes.into_iter().chain(r.notes).collect();
        return r;
    }
    let mut chosen: Vec<String> = hits.iter().flat_map(|r| r.ids.iter().cloned()).collect();
    chosen.sort();
    chosen.dedup();
    // `notes + list(dict.fromkeys(...))`: only the alternatives' notes are deduplicated
    let mut all = notes;
    let mut extra: Vec<Note> = vec![];
    for n in hits.iter().flat_map(|r| r.notes.iter()) {
        if !extra.contains(n) {
            extra.push(n.clone());
        }
    }
    all.extend(extra);
    ClaimSeries {
        ids: chosen,
        notes: all,
        labels_unchecked: hits.iter().all(|r| r.labels_unchecked),
        ..Default::default()
    }
}

fn joined(ms: &[&Matcher]) -> String {
    ms.iter()
        .map(|m| m.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn claim_one(
    matchers: &[Matcher],
    labels: &EvidenceLabels,
    metric: Option<&str>,
    pinned: &[Matcher],
) -> ClaimSeries {
    let ids: Vec<String> = labels.keys().cloned().collect();
    let mut notes: Vec<Note> = vec![];
    let carried: std::collections::HashSet<&String> =
        labels.values().flat_map(|lb| lb.keys()).collect();
    let mut applied: Vec<&Matcher> = vec![];
    let mismatch = |notes: Vec<Note>, why: String, kind: &str| ClaimSeries {
        ids: vec![],
        notes,
        mismatch: Some(why),
        mismatch_kind: Some(kind.into()),
        ..Default::default()
    };
    for m in matchers {
        let pins: Vec<&Matcher> = if carried.contains(&m.label) {
            vec![]
        } else {
            pinned.iter().filter(|p| p.label == m.label).collect()
        };
        if pins.contains(&m) {
            applied.push(m);
            continue;
        }
        let eq: Vec<&Matcher> = pins.iter().copied().filter(|p| p.op == "=").collect();
        if !eq.is_empty() {
            if eq.iter().all(|p| m.matches(&p.value)) {
                applied.push(m);
                continue;
            }
            let why = format!(
                "scope.selector names {m}; this evidence's expression fixes {}",
                joined(&eq)
            );
            return mismatch(notes, why, "labels");
        }
        if !pins.is_empty() && !m.matches("") {
            let why = format!(
                "{m} not checked: this evidence's expression restricts {} by {}, which this check does not compare",
                repr_str(&m.label),
                joined(&pins)
            );
            notes.push(("warn".into(), why));
            continue;
        }
        if m.label == "__name__" && !carried.contains(&m.label) {
            match metric {
                None => notes.push((
                    "warn".into(),
                    format!(
                        "{m} not checked: the evidence series carry no metric name, so the claim's metric is not confirmed"
                    ),
                )),
                Some(mt) if !m.matches(mt) => {
                    let why = format!("scope.selector names {m}; this evidence is metric {}", repr_str(mt));
                    return mismatch(notes, why, "metric");
                }
                _ => {}
            }
        } else if carried.contains(&m.label) {
            applied.push(m);
        } else if !m.matches("") {
            notes.push((
                "warn".into(),
                format!(
                    "{m} not applied: no evidence series carries label {} (aggregated away?), so the claim's scope is not checked against it",
                    repr_str(&m.label)
                ),
            ));
        }
    }
    let on_series: Vec<&Matcher> = applied
        .iter()
        .copied()
        .filter(|m| carried.contains(&m.label))
        .collect();
    let chosen: Vec<String> = ids
        .into_iter()
        .filter(|sid| {
            on_series
                .iter()
                .all(|m| m.matches(labels[sid].get(&m.label).map(String::as_str).unwrap_or("")))
        })
        .collect();
    if chosen.is_empty() {
        let why = format!(
            "no evidence series matches {} from scope.selector",
            joined(&on_series)
        );
        return mismatch(notes, why, "labels");
    }
    let wanted: Vec<&Matcher> = matchers
        .iter()
        .filter(|m| m.label != "__name__" && !m.matches(""))
        .collect();
    let unchecked = !wanted.is_empty() && !wanted.iter().any(|m| applied.contains(m));
    ClaimSeries {
        ids: chosen,
        notes,
        labels_unchecked: unchecked,
        ..Default::default()
    }
}

// --- whole expressions ---------------------------------------------------------------------------

fn prec(op: &str) -> i64 {
    match op {
        "or" => 1,
        "and" | "unless" => 2,
        "==" | "!=" | "<=" | ">=" | "<" | ">" => 3,
        "+" | "-" => 4,
        "*" | "/" | "%" | "atan2" => 5,
        "^" => 6,
        _ => 0,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Leaf {
        expr: String,
        matchers: Vec<Matcher>,
    },
    /// a number or a function of no series: restricts nothing
    Num,
    Opaque {
        why: String,
    },
    BinOp {
        /// lower-case; "," for a list of selectors (read as `or`)
        op: String,
        left: Box<Node>,
        right: Box<Node>,
        on: Option<Vec<String>>,
        ignoring: Option<Vec<String>>,
        /// group_left | group_right
        group: Option<String>,
    },
}

impl Node {
    /// Is `label` matched across a BinOp (both sides agree on its value)?
    pub fn matched(&self, label: &str) -> bool {
        match self {
            Node::BinOp { on: Some(on), .. } => on.iter().any(|l| l == label),
            Node::BinOp {
                ignoring: Some(ig), ..
            } => !ig.iter().any(|l| l == label),
            _ => true,
        }
    }
}

/// s with strings, `{...}` and `[...]` blanked out, and the paren depth at each char.
fn mask(s: &[char]) -> R<(Vec<char>, Vec<i64>)> {
    let mut out: Vec<char> = Vec::with_capacity(s.len());
    let mut depth: Vec<i64> = Vec::with_capacity(s.len());
    let (mut d, mut i, n) = (0i64, 0usize, s.len());
    while i < n {
        let c = s[i];
        if is_quote(c) {
            let (_, j) = string_at(s, i)?;
            out.extend(std::iter::repeat_n(' ', j - i));
            depth.extend(std::iter::repeat_n(d, j - i));
            i = j;
            continue;
        }
        if c == '{' || c == '[' {
            let close = if c == '{' { '}' } else { ']' };
            let mut j = i + 1;
            while j < n && s[j] != close {
                if is_quote(s[j]) {
                    (_, j) = string_at(s, j)?;
                    continue;
                }
                j += 1;
            }
            if j >= n {
                return unreadable(if c == '{' {
                    "unbalanced braces"
                } else {
                    "unbalanced brackets"
                });
            }
            out.extend(std::iter::repeat_n(' ', j + 1 - i));
            depth.extend(std::iter::repeat_n(d, j + 1 - i));
            i = j + 1;
            continue;
        }
        if c == ')' {
            d -= 1;
            if d < 0 {
                return unreadable("unbalanced parentheses");
            }
        }
        out.push(c);
        depth.push(d);
        if c == '(' {
            d += 1;
        }
        i += 1;
    }
    if d != 0 {
        return unreadable("unbalanced parentheses");
    }
    Ok((out, depth))
}

/// Is the +/- at flat[i] a sign?
fn unary(flat: &[char], i: usize) -> bool {
    let head = &flat[..i];
    // re.search(r"(?<![A-Za-z0-9_:.])\d+\.?\d*[eE]$", flat[:i])
    for p in 0..head.len() {
        let blocked = p > 0 && (ident_char(head[p - 1]) || head[p - 1] == '.');
        if !blocked && MANTISSA.is_match(&s(&head[p..])) {
            return true;
        }
    }
    let before = rstrip(head);
    match before.last() {
        None => return true,
        Some(c) if "(,+-*/%^<>=!".contains(*c) => return true,
        _ => {}
    }
    let w = before
        .iter()
        .rposition(|c| !(c.is_ascii_alphabetic() || *c == '_'))
        .map_or(0, |p| p + 1);
    let word = s(&before[w..]).to_lowercase();
    !word.is_empty() && ["or", "and", "unless", "atan2", "bool", "offset"].contains(&word.as_str())
}

fn operators(flat: &[char], depth: &[i64]) -> Vec<(usize, String)> {
    let mut found: Vec<(usize, String)> = vec![];
    // _WORD_OP: (?<![A-Za-z0-9_:])(or|and|unless|atan2)(?![A-Za-z0-9_:]), case-insensitive
    let mut p = 0;
    while p < flat.len() {
        if p == 0 || !ident_char(flat[p - 1]) {
            let hit = ["or", "and", "unless", "atan2"].into_iter().find(|w| {
                let n = w.chars().count();
                p + n <= flat.len()
                    && s(&flat[p..p + n]).to_lowercase() == *w
                    && !flat.get(p + n).is_some_and(|c| ident_char(*c))
            });
            if let Some(w) = hit {
                if depth[p] == 0 {
                    found.push((p, w.to_string()));
                }
                p += w.chars().count();
                continue;
            }
        }
        p += 1;
    }
    let (mut i, n) = (0usize, flat.len());
    while i < n {
        if depth[i] != 0 {
            i += 1;
            continue;
        }
        let two = s(&flat[i..(i + 2).min(n)]);
        if ["==", "!=", "<=", ">="].contains(&two.as_str()) {
            found.push((i, two));
            i += 2;
            continue;
        }
        let c = flat[i];
        if "<>*/%^".contains(c) || ("+-".contains(c) && !unary(flat, i)) {
            found.push((i, c.to_string()));
        }
        i += 1;
    }
    found.sort();
    found
}

fn split_commas(sx: &[char]) -> R<Vec<Vec<char>>> {
    let (flat, depth) = mask(sx)?;
    let mut bounds: Vec<i64> = vec![-1];
    bounds.extend(
        (0..flat.len())
            .filter(|&i| flat[i] == ',' && depth[i] == 0)
            .map(|i| i as i64),
    );
    bounds.push(sx.len() as i64);
    Ok(bounds
        .windows(2)
        .map(|w| sx[(w[0] + 1) as usize..w[1] as usize].to_vec())
        .collect())
}

fn labels_of(text: Option<&str>) -> Vec<String> {
    text.unwrap_or("")
        .split(',')
        .map(crate::pytext::strip)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect()
}

fn close_at(flat: &[char], depth: &[i64], at: usize) -> Option<usize> {
    (at + 1..flat.len()).find(|&j| flat[j] == ')' && depth[j] == depth[at])
}

/// Read a PromQL expression (or a comma-separated list of selectors) into a tree.
pub fn parse_expr(expr: &str) -> R<Node> {
    let chars: Vec<char> = expr.chars().collect();
    parse(&chars, true)
}

fn parse(expr: &[char], top: bool) -> R<Node> {
    let sx = strip(expr);
    if sx.is_empty() {
        return unreadable("empty expression");
    }
    let (flat, depth) = mask(sx)?;
    if top && (0..flat.len()).any(|i| flat[i] == ',' && depth[i] == 0) {
        let parts: Vec<Node> = split_commas(sx)?
            .iter()
            .map(|p| parse(p, false))
            .collect::<R<_>>()?;
        let mut it = parts.into_iter();
        let mut node = it.next().expect("one part");
        for p in it {
            node = Node::BinOp {
                op: ",".into(),
                left: Box::new(node),
                right: Box::new(p),
                on: None,
                ignoring: None,
                group: None,
            };
        }
        return Ok(node);
    }
    let ops = operators(&flat, &depth);
    if !ops.is_empty() {
        let low = ops.iter().map(|(_, o)| prec(o)).min().expect("ops");
        let at: Vec<&(usize, String)> = ops.iter().filter(|x| prec(&x.1) == low).collect();
        let (i, op) = if at[0].1 == "^" {
            at[0]
        } else {
            at[at.len() - 1]
        };
        let (i, oplen) = (*i, op.chars().count());
        let left = &sx[..i];
        let right = &sx[i + oplen..];
        let right_s = s(right);
        let m = MATCHING.captures(&right_s).expect("all optional");
        let mend = right_s[..m.get(0).expect("match").end()].chars().count();
        let rest = &right[mend..];
        if strip(left).is_empty() {
            return unreadable(format!("operator {} has no left side", repr_str(op)));
        }
        let kind = m
            .name("kind")
            .map(|x| x.as_str().to_lowercase())
            .unwrap_or_default();
        let labels = labels_of(m.name("labels").map(|x| x.as_str()));
        let group = m
            .name("group")
            .map(|x| x.as_str().to_lowercase())
            .filter(|g| !g.is_empty());
        return Ok(Node::BinOp {
            op: op.clone(),
            left: Box::new(parse(left, false)?),
            right: Box::new(parse(rest, false)?),
            on: (kind == "on").then(|| labels.clone()),
            ignoring: (kind == "ignoring").then_some(labels),
            group,
        });
    }
    if sx[0] == '+' || sx[0] == '-' {
        return parse(&sx[1..], false);
    }
    if sx[0] == '(' && close_at(&flat, &depth, 0) == Some(sx.len() - 1) {
        return parse(&sx[1..sx.len() - 1], false);
    }
    let text = s(sx);
    if NUMBER.is_match(&text) || is_quote(sx[0]) {
        return Ok(Node::Num);
    }
    if let Some(call) = CALL.captures(&text) {
        let open_at = text[..call.get(0).expect("match").end()].chars().count() - 1;
        let close = close_at(&flat, &depth, open_at);
        let trailing_ok = close
            .is_some_and(|c| TRAILING.is_match(&MODIFIERS.replace_all(&s(&flat[c + 1..]), " ")));
        let Some(close) = close.filter(|_| trailing_ok) else {
            return unreadable(format!("cannot read {}", repr_str(&text)));
        };
        let name = call[1].to_lowercase();
        if REWRITES.contains(&name.as_str()) {
            return Ok(Node::Opaque {
                why: format!("{name} rewrites or drops series labels"),
            });
        }
        let inner = &sx[open_at + 1..close];
        let args: Vec<Node> = if strip(inner).is_empty() {
            vec![]
        } else {
            split_commas(inner)?
                .iter()
                .map(|a| parse(a, false))
                .collect::<R<_>>()?
        };
        let mut vectors: Vec<Node> = args.into_iter().filter(|a| *a != Node::Num).collect();
        if vectors.is_empty() {
            return Ok(Node::Num);
        }
        if vectors.len() > 1 {
            return Ok(Node::Opaque {
                why: format!("{name} takes several series arguments"),
            });
        }
        return Ok(vectors.remove(0));
    }
    let read = read_selector(&text);
    match read.matchers {
        Some(ms) => Ok(Node::Leaf {
            expr: text,
            matchers: ms,
        }),
        None => unreadable(
            read.why
                .unwrap_or_else(|| format!("cannot read {}", repr_str(&text))),
        ),
    }
}

/// The selector leaves of a tree, left to right.
pub fn leaves(node: &Node) -> Vec<&Node> {
    match node {
        Node::Leaf { .. } => vec![node],
        Node::BinOp { left, right, .. } => {
            let mut v = leaves(left);
            v.extend(leaves(right));
            v
        }
        _ => vec![],
    }
}

/// Every matcher of every selector in expr; [] when the expression cannot be read.
pub fn leaf_matchers(expr: &str) -> Vec<Matcher> {
    match parse_expr(expr) {
        Ok(n) => leaves(&n)
            .into_iter()
            .flat_map(|l| match l {
                Node::Leaf { matchers, .. } => matchers.clone(),
                _ => vec![],
            })
            .collect(),
        Err(_) => vec![],
    }
}

fn alternatives(node: &Node) -> R<Vec<Vec<Matcher>>> {
    match node {
        Node::Leaf { matchers, .. } => Ok(vec![matchers.clone()]),
        Node::Num => Ok(vec![vec![]]),
        Node::Opaque { why } => unreadable(why.clone()),
        Node::BinOp {
            op,
            left,
            right,
            group,
            ..
        } => {
            let (l, r) = (alternatives(left)?, alternatives(right)?);
            if op == "or" || op == "," {
                return Ok(l.into_iter().chain(r).collect());
            }
            if op == "unless" {
                return Ok(l);
            }
            let keep_name = ["and", "unless", "or", ",", "==", "!=", "<=", ">=", "<", ">"]
                .contains(&op.as_str());
            let many_right = group.as_deref() == Some("group_right");
            let mut out = vec![];
            for a in &l {
                for b in &r {
                    let (many, one) = if many_right { (b, a) } else { (a, b) };
                    let mut ms: Vec<Matcher> = many
                        .iter()
                        .filter(|m| m.label != "__name__" || (keep_name && !many_right))
                        .cloned()
                        .collect();
                    ms.extend(
                        one.iter()
                            .filter(|m| m.label != "__name__" && node.matched(&m.label))
                            .cloned(),
                    );
                    let mut dedup: Vec<Matcher> = vec![];
                    for m in ms {
                        if !dedup.contains(&m) {
                            dedup.push(m);
                        }
                    }
                    out.push(dedup);
                }
            }
            Ok(out)
        }
    }
}

/// The matchers an expression's output series satisfy, per alternative; None: not read.
#[derive(Clone, Debug, PartialEq)]
pub struct ExprRead {
    pub alternatives: Option<Vec<Vec<Matcher>>>,
    pub why: Option<String>,
    pub notes: Vec<String>,
}

/// Like `read_selector`, for any expression `parse_expr` reads.
pub fn read_expr(expr: &str) -> ExprRead {
    let one = read_selector(expr);
    if let Some(ms) = one.matchers {
        return ExprRead {
            alternatives: Some(vec![ms]),
            why: None,
            notes: one.notes,
        };
    }
    let node = match parse_expr(expr) {
        Ok(n) => n,
        Err(e) => {
            return ExprRead {
                alternatives: None,
                why: Some(e.0),
                notes: vec![],
            };
        }
    };
    let alts = match alternatives(&node) {
        Ok(a) => a,
        Err(e) => {
            return ExprRead {
                alternatives: None,
                why: Some(e.0),
                notes: vec![],
            };
        }
    };
    let mut notes = vec![];
    if matches!(&node, Node::BinOp { op, .. } if op == ",") {
        notes.push("scope.selector lists several selectors: read as any of them".to_string());
    }
    ExprRead {
        alternatives: Some(alts),
        why: None,
        notes,
    }
}
