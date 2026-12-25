//! Metric context from a repo's code, docs and dashboards (port of `catalog/context.py`). Pure:
//! text in, definitions out.
//!
//! The daemon never reads the filesystem: Claude reads files in its own session and sends their
//! text. Extractors are deterministic and conservative: a name that is not a plain string (an
//! f-string, a concatenation) is reported as skipped, never guessed.
//!
//! Where the Python extractor depends on a library this crate does not have (a YAML parser for
//! collector configs), or on reading source it cannot read with certainty (Python syntax outside
//! what `pyast` parses, including invalid Python, whose SyntaxError text it cannot reproduce), or
//! where Python would crash on the input, it refuses (`CtxError::NotPorted`) instead of answering
//! differently.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use tn_model::pyjson::truthy;

use crate::CatalogError;
use crate::pyast::{self, K, Node};
use crate::rules::normalize_unit;

pub const MAX_FILES: usize = 50;
pub const MAX_BYTES: usize = 1_000_000;

/// `SOURCE_CONFIDENCE`
pub fn source_confidence(kind: &str) -> f64 {
    match kind {
        "code" => 0.85,
        "dashboard" => 0.7,
        _ => 0.6, // docs
    }
}

/// Why context ingestion did not answer.
#[derive(Debug)]
pub enum CtxError {
    /// the input needs what is not ported (the message says what and why)
    NotPorted(String),
    Catalog(CatalogError),
}

impl From<CatalogError> for CtxError {
    fn from(e: CatalogError) -> Self {
        CtxError::Catalog(e)
    }
}

/// `<what> is not yet ported to the Rust daemon (TN_DAEMON=rust): <why> (hint: ...)`.
pub fn not_ported(what: &str, why: &str) -> CtxError {
    CtxError::NotPorted(format!(
        "{what} is not yet ported to the Rust daemon (TN_DAEMON=rust): {why} (hint: unset TN_DAEMON to use the \
         Python daemon for it)"
    ))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Definition {
    pub kind: &'static str,
    /// the registered name as exposed, before type suffixes
    pub base: String,
    /// series names this definition produces (histogram: bucket/sum/count)
    pub names: Vec<String>,
    pub help: Option<String>,
    /// canonical, or None
    pub unit: Option<String>,
    pub labels: Vec<String>,
    pub buckets: Option<Vec<f64>>,
    pub path: String,
    pub line: usize,
    pub source_kind: &'static str,
    /// e.g. "python prometheus_client Counter"
    pub how: String,
}

impl Definition {
    pub fn confidence(&self) -> f64 {
        source_confidence(self.source_kind)
    }

    pub fn citation(&self) -> String {
        format!("{}: {}:{} ({})", self.source_kind, self.path, self.line, self.how)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Skipped {
    pub path: String,
    pub line: usize,
    pub reason: String,
}

/// A JSON value Python reads as `x or None`: None when falsy, the string, or another value.
#[derive(Clone, Debug, PartialEq)]
pub enum Loose {
    None,
    Str(String),
    /// a truthy non-string (`unhashable`: a list or dict)
    Other {
        unhashable: bool,
    },
}

impl Loose {
    fn of(v: Option<&Value>) -> Loose {
        match v {
            _ if !truthy(v) => Loose::None,
            Some(Value::String(s)) => Loose::Str(s.clone()),
            Some(v) => Loose::Other {
                unhashable: v.is_array() || v.is_object(),
            },
            None => Loose::None,
        }
    }
}

/// A dashboard panel: what it calls itself and the unit Grafana shows for its expressions.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelInfo {
    pub title: String,
    pub description: Loose,
    /// the unit id as the dashboard holds it (`fieldConfig.defaults.unit`, else `yaxes[0].format`)
    pub unit_id: Loose,
    pub exprs: Vec<String>,
    pub path: String,
}

#[derive(Debug, Default)]
pub struct Extraction {
    /// collector / relabel rules (context_yaml): always empty here, YAML is not ported
    pub transforms: Vec<()>,
    pub definitions: Vec<Definition>,
    pub panels: Vec<PanelInfo>,
    pub skipped: Vec<Skipped>,
}

// Python's character classes --------------------------------------------------------------

/// `str.isspace()` (and `\s` of a `str` pattern).
pub fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `str.strip()`.
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(py_space)
}

/// `\s` of a `str` pattern, for a regex.
const S: &str = r"[\s\x1c-\x1f]";
/// `\w` of a `str` pattern: `str.isalnum()` or `_`.
const W: &str = r"[\p{L}\p{N}_]";

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^{W}$")).unwrap());

fn py_word(c: char) -> bool {
    let mut b = [0u8; 4];
    WORD.is_match(c.encode_utf8(&mut b))
}

/// `\b` before `at`, where the pattern goes on with a word character.
fn boundary_before(text: &str, at: usize) -> bool {
    !text[..at].chars().next_back().is_some_and(py_word)
}

/// The first match of `re` at or after `from` that starts at a word boundary (a pattern that
/// began with `\b`).
fn find_b<'t>(re: &Regex, text: &'t str, mut from: usize) -> Option<regex::Captures<'t>> {
    loop {
        let c = re.captures_at(text, from)?;
        let start = c.get(0).unwrap().start();
        if boundary_before(text, start) {
            return Some(c);
        }
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
    }
}

// naming -------------------------------------------------------------------------------------

const HIST: [&str; 3] = ["_bucket", "_sum", "_count"];
const SUMMARY: [&str; 2] = ["_sum", "_count"];

/// prometheus_client / Go: namespace_subsystem_name, plus `_unit` when not already there.
pub fn prom_name(parts: &[Option<&str>], unit: Option<&str>) -> String {
    let mut name = parts
        .iter()
        .filter_map(|p| p.filter(|s| !s.is_empty()))
        .collect::<Vec<_>>()
        .join("_");
    if let Some(u) = unit.filter(|u| !u.is_empty())
        && !name.ends_with(&format!("_{u}"))
    {
        name = format!("{name}_{u}");
    }
    name
}

fn total(base: &str) -> String {
    format!("{}_total", base.strip_suffix("_total").unwrap_or(base))
}

/// The exposed series names of a registered metric. Python's client appends `_total` to
/// counters (Go's does not); histograms and summaries expose members; Info appends `_info`.
pub fn series_names(kind: &str, base: &str, client: &str) -> Vec<String> {
    match kind {
        "counter" if client == "python" => vec![total(base)],
        "histogram" => HIST.iter().map(|s| format!("{base}{s}")).collect(),
        "summary" => SUMMARY.iter().map(|s| format!("{base}{s}")).collect(),
        "info" => vec![format!("{}_info", base.strip_suffix("_info").unwrap_or(base))],
        _ => vec![base.to_string()],
    }
}

fn ucum_suffix(unit: &str) -> Option<&'static str> {
    Some(match unit {
        "s" => "seconds",
        "ms" => "milliseconds",
        "us" => "microseconds",
        "ns" => "nanoseconds",
        "By" => "bytes",
        "KiBy" => "kibibytes",
        "MiBy" => "mebibytes",
        "GiBy" => "gibibytes",
        "Hz" => "hertz",
        "Cel" => "celsius",
        "W" => "watts",
        "J" => "joules",
        "V" => "volts",
        "A" => "amperes",
        "%" => "percent",
        _ => return None,
    })
}

fn otel_kind(k: &str) -> Option<&'static str> {
    Some(match k {
        "counter" | "observable_counter" => "counter",
        "up_down_counter" | "gauge" | "observable_up_down_counter" | "observable_gauge" => "gauge",
        "histogram" => "histogram",
        _ => return None,
    })
}

/// OTLP -> Prometheus (the collector's translation): (base, series names).
pub fn otel_name(name: &str, unit: Option<&str>, kind: &str) -> (String, Vec<String>) {
    let mut base: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == ':' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if let Some(suffix) = ucum_suffix(py_strip(unit.unwrap_or("")))
        && !base.ends_with(&format!("_{suffix}"))
    {
        base = format!("{base}_{suffix}");
    }
    let names = match kind {
        "counter" => vec![total(&base)],
        "histogram" => HIST.iter().map(|s| format!("{base}{s}")).collect(),
        _ => vec![base.clone()],
    };
    (base, names)
}

fn norm_unit(u: Option<&str>) -> Option<String> {
    normalize_unit(u).map(String::from)
}

// Python -------------------------------------------------------------------------------------

fn prom_class(name: &str) -> Option<&'static str> {
    Some(match name {
        "Counter" => "counter",
        "Gauge" => "gauge",
        "Histogram" => "histogram",
        "Summary" => "summary",
        "Info" => "info",
        "Enum" => "enum",
        _ => return None,
    })
}

type Consts = std::collections::HashMap<String, String>;

fn py_s<'a>(node: Option<&'a Node>, consts: &'a Consts) -> Option<&'a str> {
    match &node?.k {
        K::Str(s) => Some(s),
        K::Name(id) => consts.get(id).map(String::as_str),
        _ => None,
    }
}

fn py_strings(node: Option<&Node>, consts: &Consts) -> Option<Vec<String>> {
    let n = node?;
    if !matches!(n.k, K::List | K::Tuple) {
        return None;
    }
    n.kids.iter().map(|e| py_s(Some(e), consts).map(String::from)).collect()
}

fn py_numbers(node: Option<&Node>) -> Option<Vec<f64>> {
    let n = node?;
    if !matches!(n.k, K::List | K::Tuple) {
        return None;
    }
    let mut out = Vec::new();
    for e in &n.kids {
        match e.k {
            K::Num(v) => out.push(v),
            // float("inf") / math.inf / INF: the +Inf bucket is implicit
            K::Attribute(_) | K::Name(_) | K::Call { .. } => continue,
            _ => return None,
        }
    }
    Some(out)
}

fn keyword<'a>(call: &'a Node, name: &str) -> Option<&'a Node> {
    call.keywords()
        .iter()
        .find(|k| k.k == K::Keyword(Some(name.to_string())))
        .map(|k| &k.kids[0])
}

/// `_arg`: the keyword by name, else the positional argument.
fn arg<'a>(call: &'a Node, pos: usize, name: &str) -> Option<&'a Node> {
    keyword(call, name).or_else(|| call.args().get(pos))
}

pub fn extract_python(path: &str, text: &str, out: &mut Extraction) -> Result<(), CtxError> {
    let tree = pyast::parse(text).map_err(|e| {
        not_ported(
            &format!("catalog_context of {path}"),
            &format!(
                "its Python (line {}) uses syntax the Rust reader does not parse, or is not valid Python, whose \
                 SyntaxError the Rust daemon cannot reproduce",
                e.line
            ),
        )
    })?;
    let uses_prom = text.contains("prometheus_client");
    let uses_otel = text.contains(".create_");
    let consts = pyast::module_strings(&tree);
    for node in pyast::walk(&tree) {
        if !matches!(node.k, K::Call { .. }) {
            continue;
        }
        let fname = match &node.kids[0].k {
            K::Attribute(a) => Some(a.as_str()),
            K::Name(id) => Some(id.as_str()),
            _ => None,
        };
        let Some(fname) = fname else { continue };
        if uses_prom && let Some(kind) = prom_class(fname) {
            python_prom(path, node, kind, fname, &consts, out);
        } else if uses_otel
            && let Some(k) = fname.strip_prefix("create_")
            && let Some(kind) = otel_kind(k)
        {
            python_otel(path, node, fname, kind, &consts, out);
        }
    }
    Ok(())
}

fn python_prom(path: &str, call: &Node, kind: &'static str, cls: &str, consts: &Consts, out: &mut Extraction) {
    let skip = |out: &mut Extraction, reason: String| {
        out.skipped.push(Skipped {
            path: path.into(),
            line: call.line,
            reason,
        })
    };
    let Some(name) = py_s(arg(call, 0, "name"), consts) else {
        return skip(out, format!("{cls}: the name is not a plain string"));
    };
    let mut parts: Vec<Option<&str>> = Vec::new();
    for key in ["namespace", "subsystem"] {
        let node = keyword(call, key);
        let val = node.and_then(|n| py_s(Some(n), consts));
        if node.is_some() && val.is_none() {
            return skip(out, format!("{cls} {name}: {key} is not a plain string"));
        }
        parts.push(val);
    }
    let unit = py_s(keyword(call, "unit"), consts).filter(|u| !u.is_empty());
    let base = prom_name(&[parts[0], parts[1], Some(name)], unit);
    out.definitions.push(Definition {
        kind,
        names: series_names(kind, &base, "python"),
        help: py_s(arg(call, 1, "documentation"), consts).map(String::from),
        unit: norm_unit(unit),
        labels: py_strings(arg(call, 2, "labelnames"), consts).unwrap_or_default(),
        buckets: py_numbers(keyword(call, "buckets")),
        path: path.into(),
        line: call.line,
        source_kind: "code",
        how: format!("python prometheus_client {cls}"),
        base,
    });
}

fn python_otel(path: &str, call: &Node, fname: &str, kind: &'static str, consts: &Consts, out: &mut Extraction) {
    let Some(name) = py_s(arg(call, 0, "name"), consts) else {
        out.skipped.push(Skipped {
            path: path.into(),
            line: call.line,
            reason: format!("{fname}: the name is not a plain string"),
        });
        return;
    };
    let unit = py_s(arg(call, 1, "unit"), consts);
    let (base, names) = otel_name(name, unit, kind);
    out.definitions.push(Definition {
        kind,
        base,
        names,
        help: py_s(arg(call, 2, "description"), consts).map(String::from),
        unit: norm_unit(unit),
        labels: vec![],
        buckets: None,
        path: path.into(),
        line: call.line,
        source_kind: "code",
        how: format!("python opentelemetry {fname}"),
    });
}

// calls in C-like languages (Go, JS/TS) ----------------------------------------------------

/// The text between a call's parentheses (strings and nesting respected), and where it ends.
pub fn call_args(text: &str, open_paren: usize) -> Option<(&str, usize)> {
    let b = text.as_bytes();
    let (mut depth, mut i, mut quote) = (0i64, open_paren, 0u8);
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == b'\\' && quote != b'`' {
                // skips one character (a multi-byte one's continuation bytes match nothing)
                i += 1;
            } else if c == quote {
                quote = 0;
            }
        } else if matches!(c, b'"' | b'\'' | b'`') {
            quote = c;
        } else if matches!(c, b'(' | b'[' | b'{') {
            depth += 1;
        } else if matches!(c, b')' | b']' | b'}') {
            depth -= 1;
            if depth == 0 {
                return Some((&text[open_paren + 1..i], i));
            }
        }
        i += 1;
    }
    None
}

fn line_at(text: &str, pos: usize) -> usize {
    text[..pos].matches('\n').count() + 1
}

static GO_LIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r#"^{S}*"((?:[^"\\]|\\.)*)"{S}*$"#)).unwrap());
static GO_RAW: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"^{S}*`([^`]*)`{S}*$")).unwrap());

/// (value, present): `Key: "literal"` gives the literal; any other expression is present but
/// dynamic.
fn go_field(args: &str, key: &str) -> (Option<String>, bool) {
    static FIELDS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
        ["Name", "Namespace", "Subsystem", "Help"]
            .into_iter()
            .map(|k| (k, Regex::new(&format!(r"{k}{S}*:{S}*([^,\n}}]+)")).unwrap()))
            .collect()
    });
    let re = &FIELDS.iter().find(|(k, _)| *k == key).expect("a Go field key").1;
    let Some(m) = find_b(re, args, 0) else {
        return (None, false);
    };
    let v = &m[1];
    let lit = GO_LIT.captures(v).or_else(|| GO_RAW.captures(v));
    (lit.map(|c| c[1].to_string()), true)
}

static GO_PROM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?:prometheus|promauto)\.(?:{W}+\.)?New(Counter|Gauge|Histogram|Summary)(Vec)?{S}*\("
    ))
    .unwrap()
});
static GO_OTEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\.(?:Int64|Float64)(Counter|UpDownCounter|Histogram|Gauge|ObservableCounter|ObservableUpDownCounter|ObservableGauge){S}*\("
    ))
    .unwrap()
});
static GO_LABELS: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"\[\]string{S}*\{{([^}}]*)\}}")).unwrap());
static GO_QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""([^"]+)""#).unwrap());
static GO_BUCKETS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"Buckets{S}*:{S}*\[\]float64{S}*\{{([^}}]*)\}}")).unwrap());
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-?\d+(?:\.\d+)?(?:e-?\d+)?").unwrap());
static GO_FIRST: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r#"^{S}*"((?:[^"\\]|\\.)*)""#)).unwrap());
static GO_UNIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r#"WithUnit\({S}*"([^"]*)""#)).unwrap());
static GO_DESC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r#"WithDescription\({S}*"((?:[^"\\]|\\.)*)""#)).unwrap());

fn go_kind(k: &str) -> &'static str {
    match k {
        "Counter" | "ObservableCounter" => "counter",
        "Histogram" => "histogram",
        _ => "gauge",
    }
}

pub fn extract_go(path: &str, text: &str, out: &mut Extraction) -> Result<(), CtxError> {
    let mut from = 0;
    while let Some(m) = find_b(&GO_PROM, text, from) {
        let whole = m.get(0).unwrap();
        from = whole.end();
        let Some((args, _)) = call_args(text, whole.end() - 1) else {
            continue;
        };
        let cls = &m[1];
        let kind = match cls {
            "Counter" => "counter",
            "Gauge" => "gauge",
            "Histogram" => "histogram",
            _ => "summary",
        };
        let line = line_at(text, whole.start());
        let skip = |out: &mut Extraction, reason: String| {
            out.skipped.push(Skipped {
                path: path.into(),
                line,
                reason,
            })
        };
        let (name, has) = go_field(args, "Name");
        let Some(name) = name.filter(|_| has) else {
            skip(out, format!("New{cls}: the Name is not a plain string"));
            continue;
        };
        let (ns, ns_has) = go_field(args, "Namespace");
        let (sub, sub_has) = go_field(args, "Subsystem");
        if (ns_has && ns.is_none()) || (sub_has && sub.is_none()) {
            skip(
                out,
                format!("New{cls} {name}: Namespace/Subsystem is not a plain string"),
            );
            continue;
        }
        let (help, _) = go_field(args, "Help");
        let labels = GO_LABELS
            .captures(args)
            .map(|c| {
                GO_QUOTED
                    .captures_iter(c.get(1).unwrap().as_str())
                    .map(|q| q[1].to_string())
                    .collect()
            })
            .unwrap_or_default();
        let buckets = match GO_BUCKETS.captures(args) {
            None => None,
            Some(c) => {
                let mut v = Vec::new();
                for n in NUMBER.find_iter(c.get(1).unwrap().as_str()) {
                    if !n.as_str().is_ascii() {
                        return Err(not_ported(
                            &format!("catalog_context of {path}"),
                            "Go buckets written in non-ASCII digits",
                        ));
                    }
                    v.push(n.as_str().parse::<f64>().unwrap_or(f64::NAN));
                }
                Some(v)
            }
        };
        let base = prom_name(&[ns.as_deref(), sub.as_deref(), Some(&name)], None);
        out.definitions.push(Definition {
            kind,
            names: series_names(kind, &base, "go"),
            help,
            unit: None,
            labels,
            buckets,
            path: path.into(),
            line,
            source_kind: "code",
            how: format!("go prometheus New{cls}{}", m.get(2).map_or("", |g| g.as_str())),
            base,
        });
    }
    for m in GO_OTEL.captures_iter(text) {
        let whole = m.get(0).unwrap();
        let Some((args, _)) = call_args(text, whole.end() - 1) else {
            continue;
        };
        let line = line_at(text, whole.start());
        let inst = &m[1];
        let Some(first) = GO_FIRST.captures(args) else {
            out.skipped.push(Skipped {
                path: path.into(),
                line,
                reason: format!("{inst}: the name is not a plain string"),
            });
            continue;
        };
        let unit = GO_UNIT.captures(args).map(|c| c[1].to_string());
        let desc = GO_DESC.captures(args).map(|c| c[1].to_string());
        let kind = go_kind(inst);
        let (base, names) = otel_name(&first[1], unit.as_deref(), kind);
        out.definitions.push(Definition {
            kind,
            base,
            names,
            help: desc,
            unit: norm_unit(unit.as_deref()),
            labels: vec![],
            buckets: None,
            path: path.into(),
            line,
            source_kind: "code",
            how: format!("go opentelemetry {inst}"),
        });
    }
    Ok(())
}

static JS_OTEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\.create(Counter|UpDownCounter|Histogram|Gauge|ObservableCounter|ObservableUpDownCounter|ObservableGauge){S}*\("
    ))
    .unwrap()
});

fn skip_spaces(s: &str, mut i: usize) -> usize {
    while let Some(c) = s[i..].chars().next().filter(|c| py_space(*c)) {
        i += c.len_utf8();
    }
    i
}

/// From the character after an opening quote: the end of `(?:[^<stop>\\]|\\.)*` (or of
/// `[^<stop>]*` when `escapes` is false).
fn run_end(s: &str, mut i: usize, stop: &[char], escapes: bool) -> usize {
    let mut it = s[i..].chars().peekable();
    while let Some(&c) = it.peek() {
        if stop.contains(&c) {
            break;
        }
        if escapes && c == '\\' {
            let mut ahead = it.clone();
            ahead.next();
            match ahead.peek() {
                Some(&n) if n != '\n' => {
                    i += 1 + n.len_utf8();
                    it.next();
                    it.next();
                    continue;
                }
                _ => break,
            }
        }
        i += c.len_utf8();
        it.next();
    }
    i
}

/// `\s*(['"`])((?:[^'"`\\]|\\.)*)\1` at the start of `args`: the string's text.
fn js_first(args: &str) -> Option<&str> {
    let i = skip_spaces(args, 0);
    let q = args[i..].chars().next().filter(|c| matches!(c, '\'' | '"' | '`'))?;
    let end = run_end(args, i + 1, &['\'', '"', '`', '\\'], true);
    (args[end..].starts_with(q)).then(|| &args[i + 1..end])
}

/// `\b<key>\s*:\s*(['"])(<content>)\1`, searched: the content of the first match.
fn js_field<'a>(args: &'a str, key: &str, escapes: bool) -> Option<&'a str> {
    let mut from = 0;
    while let Some(off) = args[from..].find(key) {
        let start = from + off;
        from = start + 1;
        if !boundary_before(args, start) {
            continue;
        }
        let mut i = skip_spaces(args, start + key.len());
        if !args[i..].starts_with(':') {
            continue;
        }
        i = skip_spaces(args, i + 1);
        let Some(q) = args[i..].chars().next().filter(|c| matches!(c, '\'' | '"')) else {
            continue;
        };
        let stop: &[char] = if escapes { &['\'', '"', '\\'] } else { &['\'', '"'] };
        let end = run_end(args, i + 1, stop, escapes);
        if args[end..].starts_with(q) {
            return Some(&args[i + 1..end]);
        }
    }
    None
}

pub fn extract_js(path: &str, text: &str, out: &mut Extraction) -> Result<(), CtxError> {
    for m in JS_OTEL.captures_iter(text) {
        let whole = m.get(0).unwrap();
        let Some((args, _)) = call_args(text, whole.end() - 1) else {
            continue;
        };
        let line = line_at(text, whole.start());
        let inst = &m[1];
        let Some(name) = js_first(args).filter(|n| !n.contains("${")) else {
            out.skipped.push(Skipped {
                path: path.into(),
                line,
                reason: format!("create{inst}: the name is not a plain string"),
            });
            continue;
        };
        let unit = js_field(args, "unit", false);
        let desc = js_field(args, "description", true);
        let kind = go_kind(inst);
        let (base, names) = otel_name(name, unit, kind);
        out.definitions.push(Definition {
            kind,
            base,
            names,
            help: desc.map(String::from),
            unit: norm_unit(unit),
            labels: vec![],
            buckets: None,
            path: path.into(),
            line,
            source_kind: "code",
            how: format!("javascript opentelemetry create{inst}"),
        });
    }
    Ok(())
}

// Grafana dashboards -------------------------------------------------------------------------

/// Python iterating `x or []` (a list's items; a string's characters and a dict's keys, which
/// are never dicts); None where Python raises (a number, `true`).
fn items(v: Option<&Value>) -> Option<Vec<&Value>> {
    if !truthy(v) {
        return Some(vec![]);
    }
    match v? {
        Value::Array(a) => Some(a.iter().collect()),
        Value::String(_) | Value::Object(_) => Some(vec![]),
        _ => None,
    }
}

/// `(x or {}).get(key)`; Err where Python raises (a truthy non-dict).
fn get_or_empty<'a>(v: Option<&'a Value>, key: &str) -> Result<Option<&'a Value>, ()> {
    if !truthy(v) {
        return Ok(None);
    }
    match v {
        Some(Value::Object(o)) => Ok(o.get(key)),
        _ => Err(()),
    }
}

fn walk_panels<'a>(panels: Vec<&'a Value>, out: &mut Vec<&'a serde_json::Map<String, Value>>) -> Result<(), ()> {
    for p in panels {
        let Some(o) = p.as_object() else { continue };
        out.push(o);
        walk_panels(items(o.get("panels")).ok_or(())?, out)?;
    }
    Ok(())
}

/// `str(p.get("title") or "")`, where this reproduces it.
fn title_of(v: Option<&Value>) -> Option<String> {
    if !truthy(v) {
        return Some(String::new());
    }
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Bool(_) => Some("True".into()),
        Value::Number(n) if n.is_i64() || n.is_u64() => Some(n.to_string()),
        _ => None, // a float (or an int past 64 bits) and lists/dicts: not reproduced
    }
}

/// True if `text` is a Grafana dashboard (a JSON object with panels).
pub fn extract_dashboard(path: &str, text: &str, out: &mut Extraction) -> Result<bool, CtxError> {
    let refuse = |why: &str| not_ported(&format!("catalog_context of {path}"), why);
    let doc: Value = match serde_json::from_str(text) {
        Ok(d) => d,
        Err(e) => {
            let msg = e.to_string();
            // what Python's json.loads reads and serde_json does not
            if text.contains("NaN")
                || text.contains("Infinity")
                || text.contains("\\u")
                || msg.contains("recursion limit")
                || msg.contains("out of range")
            {
                return Err(refuse(
                    "JSON with NaN, Infinity, \\u escapes, huge numbers or deep nesting, which Python reads and \
                     the Rust reader may not",
                ));
            }
            return Ok(false);
        }
    };
    let Some(panels) = doc.as_object().and_then(|o| o.get("panels")).and_then(Value::as_array) else {
        return Ok(false);
    };
    let crash = || refuse("a dashboard the Python daemon fails on (a panel field of an unexpected type)");
    let mut all = Vec::new();
    walk_panels(panels.iter().collect(), &mut all).map_err(|_| crash())?;
    for p in all {
        let targets: Vec<String> = items(p.get("targets"))
            .ok_or_else(crash)?
            .into_iter()
            .filter_map(|t| t.as_object()?.get("expr")?.as_str().map(String::from))
            .collect();
        if targets.is_empty() {
            continue;
        }
        let defaults = get_or_empty(p.get("fieldConfig"), "defaults").map_err(|_| crash())?;
        let mut unit = get_or_empty(defaults, "unit").map_err(|_| crash())?;
        if unit.is_none_or(Value::is_null)
            && let Some(Value::Array(y)) = p.get("yaxes")
            && let Some(first) = y.first()
        {
            unit = get_or_empty(Some(first), "format").map_err(|_| crash())?;
        }
        let title = title_of(p.get("title")).ok_or_else(|| refuse("a dashboard panel title that is not a string"))?;
        out.panels.push(PanelInfo {
            title,
            description: Loose::of(p.get("description")),
            unit_id: Loose::of(unit),
            exprs: targets,
            path: path.into(),
        });
    }
    Ok(true)
}

/// Grafana unit id -> (canonical unit, per second). A "per second" unit applies to a rate: the
/// metric's own unit is the numerator.
pub fn grafana_unit(id: &str) -> Option<(&'static str, bool)> {
    Some(match id {
        "s" => ("s", false),
        "ms" => ("ms", false),
        "µs" => ("us", false),
        "ns" => ("ns", false),
        "bytes" | "decbytes" => ("B", false),
        "bits" => ("bit", false),
        "percent" => ("%", false),
        "percentunit" => ("ratio", false),
        "hertz" => ("Hz", false),
        "celsius" => ("°C", false),
        "watt" => ("W", false),
        "joule" => ("J", false),
        "reqps" | "ops" | "cps" | "pps" => ("count", true),
        "Bps" | "binBps" => ("B", true),
        _ => return None,
    })
}

// Markdown tables ----------------------------------------------------------------------------

/// `str.splitlines()`.
pub fn py_splitlines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = text.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let brk = matches!(
            c,
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        );
        if !brk {
            continue;
        }
        out.push(&text[start..i]);
        let mut end = i + c.len_utf8();
        if c == '\r' && it.peek().is_some_and(|(_, n)| *n == '\n') {
            it.next();
            end += 1;
        }
        start = end;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-zA-Z_:][a-zA-Z0-9_:]*$").unwrap());

fn md_type(c: &str) -> Option<String> {
    let l = c.to_lowercase();
    matches!(l.as_str(), "counter" | "gauge" | "histogram" | "summary").then_some(l)
}

pub fn extract_markdown(path: &str, text: &str, out: &mut Extraction) -> Result<(), CtxError> {
    for (i, raw) in py_splitlines(text).into_iter().enumerate() {
        let line = py_strip(raw);
        if !line.starts_with('|') || line.chars().all(|c| "|-: ".contains(c)) {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(py_strip).collect();
        let name = cells
            .iter()
            .map(|c| c.trim_matches('`'))
            .find(|n| NAME.is_match(n) && n.contains('_'));
        let kind = cells.iter().find_map(|c| md_type(c));
        let (Some(name), Some(kind)) = (name, kind) else {
            continue;
        };
        let rest: Vec<&str> = cells
            .iter()
            .copied()
            .filter(|c| c.trim_matches('`') != name && md_type(c).is_none() && !c.is_empty())
            .collect();
        // max(rest, key=len): the first of the longest
        let mut help: Option<&str> = None;
        for c in rest {
            if help.is_none_or(|h| c.chars().count() > h.chars().count()) {
                help = Some(c);
            }
        }
        let kind: &'static str = match kind.as_str() {
            "counter" => "counter",
            "gauge" => "gauge",
            "histogram" => "histogram",
            _ => "summary",
        };
        out.definitions.push(Definition {
            kind,
            base: name.into(),
            names: vec![name.into()],
            help: help.filter(|h| !h.is_empty()).map(String::from),
            unit: None,
            labels: vec![],
            buckets: None,
            path: path.into(),
            line: i + 1,
            source_kind: "docs",
            how: "markdown metric table".into(),
        });
    }
    Ok(())
}

// dispatch -----------------------------------------------------------------------------------

/// Run every extractor that applies to each `(path, text)` (by extension, and by content for
/// JSON dashboards).
pub fn extract<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<Extraction, CtxError> {
    let mut out = Extraction::default();
    for (path, text) in files {
        let ext = match path.rsplit_once('.') {
            Some((_, e)) => e.to_lowercase(),
            None => String::new(),
        };
        match ext.as_str() {
            "py" => extract_python(path, text, &mut out)?,
            "go" => extract_go(path, text, &mut out)?,
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => extract_js(path, text, &mut out)?,
            "json" => {
                if !extract_dashboard(path, text, &mut out)? {
                    out.skipped.push(Skipped {
                        path: path.into(),
                        line: 0,
                        reason: "JSON that is not a Grafana dashboard".into(),
                    });
                }
            }
            "md" | "markdown" => extract_markdown(path, text, &mut out)?,
            "yaml" | "yml" => crate::context_yaml::extract_yaml(path, text, &mut out)?,
            _ => out.skipped.push(Skipped {
                path: path.into(),
                line: 0,
                reason: format!(
                    "no extractor for .{}",
                    if ext.is_empty() {
                        "files without an extension"
                    } else {
                        &ext
                    }
                ),
            }),
        }
    }
    Ok(out)
}
