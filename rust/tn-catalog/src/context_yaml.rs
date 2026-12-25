//! Collector and relabel configs as context (port of `catalog/context_yaml.py`). Deterministic;
//! YAML is read as `yaml.safe_load` reads it ([`crate::pyyaml`]) and nothing in it is executed.
//!
//! Between the code and the source, a pipeline may rename a metric, scale its values, prefix it
//! or change how OTLP names become Prometheus names. A code definition then no longer matches the
//! series the source holds. This reads those rules and replays them over code definitions, so
//! `http.server.duration` registered in code still finds
//! `acme_http_server_request_duration_seconds`.
//!
//! Understood (everything else is reported as skipped, never guessed):
//! - OpenTelemetry Collector `metricstransform`: `update`/`insert` with `new_name` (strict or
//!   regexp `include`), `experimental_scale_value` operations.
//! - Collector `transform` (OTTL), only `set(name, "x") where name == "y"` and
//!   `set(unit, "u") where name == "y"`.
//! - `prometheus` / `prometheusremotewrite` exporters: `namespace`, `add_metric_suffixes`.
//! - Prometheus `metric_relabel_configs` / `write_relabel_configs`: `replace` on `__name__`.
//!
//! The config is read with Python's semantics throughout: a value of an unexpected type fails
//! where Python's would (`CtxError::Crash` with Python's exception text, a ValueError as
//! `CtxError::Value`), `str()` of a non-string is Python's, regexes are Python's `re`
//! ([`crate::pyre`]). What is not reproduced refuses (`CtxError::NotPorted`): a pattern the Rust
//! regex engine cannot run (lookarounds, backreferences, ...) once a definition is matched
//! against it, an invalid regex whose `re.error` text would be the answer, YAML [`pyyaml`] does
//! not read (lone surrogates, deep nesting), a `!!set` of two or more items where its order
//! shows.

use std::rc::Rc;
use std::sync::LazyLock;

use regex::Regex;

use crate::context::{CtxError, Definition, Extraction, Skipped, not_ported, otel_name, py_splitlines, py_strip};
use crate::pyre::{self, Compiled, Pattern};
use crate::pyval::{Doc, PyErr, V, crash};
use crate::pyyaml::{self, LoadError};
use crate::rules::normalize_unit;

/// a longer inference chain than a plain registration
pub const CONFIDENCE_PENALTY: f64 = 0.05;
const TIME: [(&str, f64); 4] = [("ns", 1e-9), ("us", 1e-6), ("ms", 1e-3), ("s", 1.0)];

/// A rule's regex as `re.compile` left it.
#[derive(Clone, Debug)]
pub enum Re {
    /// translated
    Ok(Rc<Pattern>),
    /// Python compiles it, the Rust engine does not run it (why)
    Untranslatable(String),
    /// Python's `re.error` (only a scale-only metricstransform rule keeps one, unchecked)
    Invalid,
    /// `re.compile` raises another error: (Python's exception, its message)
    Raises(PyErr),
    /// validity not decided here (why)
    Unknown(String),
}

fn compile(pattern: &str) -> Re {
    match pyre::compile(pattern) {
        Err(e) => Re::Raises(e),
        Ok(Compiled::Invalid) => Re::Invalid,
        Ok(Compiled::Unknown(why)) => Re::Unknown(why),
        Ok(Compiled::Ok(Ok(p))) => Re::Ok(Rc::new(p)),
        Ok(Compiled::Ok(Err(why))) => Re::Untranslatable(why),
    }
}

#[derive(Clone, Debug)]
pub struct NameTransform {
    /// rename | prefix | suffixes | unit
    pub kind: &'static str,
    /// file and key path, the citation
    pub path: String,
    /// "collector metricstransform", ...
    pub how: String,
    /// rename: exact name or regex
    pub old: Option<String>,
    /// rename: replacement (regex: `\1` / `$1` groups)
    pub new: Option<String>,
    /// a regex rename: its pattern
    pub regex: Option<Re>,
    /// prefix: the namespace; unit: the unit (suffixes: always False)
    pub value: Option<String>,
    /// rename: values are multiplied by this
    pub scale: Option<f64>,
    /// "otel": before OTLP->Prometheus naming; "prom": on exposed names
    pub stage: &'static str,
    /// exporter name: its namespace and suffix setting belong together
    pub group: String,
}

impl NameTransform {
    pub fn rename(path: &str, how: &str, old: &str, new: &str, regex: Option<Re>, scale: Option<f64>) -> NameTransform {
        NameTransform {
            kind: "rename",
            path: path.into(),
            how: how.into(),
            old: Some(old.into()),
            new: Some(new.into()),
            regex,
            value: None,
            scale,
            stage: "otel",
            group: String::new(),
        }
    }

    pub fn unit(path: &str, how: &str, old: &str, unit: &str) -> NameTransform {
        NameTransform {
            kind: "unit",
            old: Some(old.into()),
            new: None,
            value: Some(unit.into()),
            ..NameTransform::rename(path, how, old, old, None, None)
        }
    }

    /// An exporter's `prefix` (its namespace) or `suffixes` (`add_metric_suffixes: false`).
    pub fn exporter(kind: &'static str, path: &str, how: &str, value: Option<&str>, group: &str) -> NameTransform {
        NameTransform {
            kind,
            path: path.into(),
            how: how.into(),
            old: None,
            new: None,
            regex: None,
            value: value.map(String::from),
            scale: None,
            stage: "otel",
            group: group.into(),
        }
    }

    pub fn cite(&self) -> String {
        format!("{} {}", self.how, self.path)
    }
}

fn skip(out: &mut Extraction, path: &str, reason: String) {
    out.skipped.push(Skipped {
        path: path.into(),
        line: 0,
        reason,
    });
}

fn py(path: &str) -> impl Fn(PyErr) -> CtxError + '_ {
    move |e| match e {
        PyErr::Crash(m) => CtxError::Crash(m),
        PyErr::Value(m) => CtxError::Value(m),
        PyErr::NotPorted(why) => not_ported(&format!("catalog_context of {path}"), &why),
    }
}

// extraction ---------------------------------------------------------------------------------

pub fn extract_yaml(path: &str, text: &str, out: &mut Extraction) -> Result<(), CtxError> {
    let (doc, root) = match pyyaml::safe_load(text) {
        Ok(d) => d,
        Err(LoadError::Yaml(m)) => {
            let first = py_splitlines(&m).first().copied().unwrap_or("").to_string();
            skip(out, path, format!("invalid YAML: {first}"));
            return Ok(());
        }
        Err(LoadError::Value(m)) => return Err(CtxError::Value(m)),
        Err(LoadError::Crash(m)) => return Err(CtxError::Crash(m)),
        Err(LoadError::NotPorted(why)) => return Err(not_ported(&format!("catalog_context of {path}"), &why)),
    };
    if !doc.is_dict(&root) {
        skip(out, path, "YAML that is not a mapping".into());
        return Ok(());
    }
    let x = Reader { doc: &doc, path };
    let mut found = 0;
    if ["processors", "exporters", "receivers", "service"]
        .iter()
        .any(|k| doc.get(&root, k).is_some())
    {
        found += x.collector(&root, out).map_err(py(path))?;
    }
    if doc.get(&root, "scrape_configs").is_some() || doc.get(&root, "remote_write").is_some() {
        found += x.prometheus(&root, out).map_err(py(path))?;
    }
    if found == 0 {
        skip(out, path, "YAML with no collector or relabel rules this reads".into());
    }
    Ok(())
}

struct Reader<'a> {
    doc: &'a Doc,
    path: &'a str,
}

type R<T> = Result<T, PyErr>;

impl Reader<'_> {
    /// `name.split("/", 1)[0]` of a dict key.
    fn kind_of(&self, name: &V) -> R<String> {
        match name {
            V::Str(s) => Ok(s.split('/').next().unwrap_or("").to_string()),
            V::Bytes(_) => Err(crash("TypeError", "a bytes-like object is required, not 'str'")),
            other => Err(crate::pyval::no_attr(self.doc.type_name(other), "split")),
        }
    }

    /// `(cfg or {}).get(key)`
    fn get(&self, cfg: &V, key: &str) -> R<Option<V>> {
        self.doc.or_dict_get(Some(cfg), key)
    }

    fn collector(&self, root: &V, out: &mut Extraction) -> R<usize> {
        let d = self.doc;
        let mut n = 0;
        for (name, cfg) in d.or_dict(d.get(root, "processors"), "items")? {
            let kind = self.kind_of(&name)?;
            let name = d.to_str(&name)?;
            let at = format!("{}#processors.{name}", self.path);
            if kind == "metricstransform" {
                for (i, t) in d.or_iter(self.get(&cfg, "transforms")?.as_ref())?.iter().enumerate() {
                    n += self.metricstransform(&format!("{at}.transforms[{i}]"), t, out)?;
                }
            } else if kind == "transform" {
                for (ci, c) in d
                    .or_iter(self.get(&cfg, "metric_statements")?.as_ref())?
                    .iter()
                    .enumerate()
                {
                    for (si, stmt) in d
                        .or_iter(d.or_dict_get(Some(c), "statements")?.as_ref())?
                        .iter()
                        .enumerate()
                    {
                        let s = d.to_str(stmt)?;
                        let got = ottl(&format!("{at}.metric_statements[{ci}].statements[{si}]"), &s, out);
                        n += got;
                        if got == 0 {
                            let short: String = s.chars().take(80).collect();
                            skip(
                                out,
                                self.path,
                                format!("processors.{name}: OTTL not understood: {short}"),
                            );
                        }
                    }
                }
            }
        }
        for (name, cfg) in d.or_dict(d.get(root, "exporters"), "items")? {
            let kind = self.kind_of(&name)?;
            if kind != "prometheus" && kind != "prometheusremotewrite" {
                continue;
            }
            let name = d.to_str(&name)?;
            let at = format!("{}#exporters.{name}", self.path);
            let how = format!("collector {kind} exporter");
            if let Some(V::Str(ns)) = self.get(&cfg, "namespace")?
                && !ns.is_empty()
            {
                out.transforms.push(NameTransform::exporter(
                    "prefix",
                    &format!("{at}.namespace"),
                    &how,
                    Some(&ns),
                    &name,
                ));
                n += 1;
            }
            if let Some(V::Bool(false)) = self.get(&cfg, "add_metric_suffixes")? {
                out.transforms.push(NameTransform::exporter(
                    "suffixes",
                    &format!("{at}.add_metric_suffixes"),
                    &how,
                    None,
                    &name,
                ));
                n += 1;
            }
        }
        Ok(n)
    }

    fn metricstransform(&self, at: &str, t: &V, out: &mut Extraction) -> R<usize> {
        let d = self.doc;
        if !d.is_dict(t) {
            return Ok(0);
        }
        let Some(V::Str(include)) = d.get(t, "include") else {
            return Ok(0);
        };
        let regex = d.get(t, "match_type").and_then(V::as_str) == Some("regexp");
        let mut scale = None;
        for op in d.or_iter(d.get(t, "operations"))? {
            if d.is_dict(&op) && d.get(&op, "action").and_then(V::as_str) == Some("experimental_scale_value") {
                match d.get(&op, "experimental_scale") {
                    Some(V::Int(i)) if i.cmp_zero().is_gt() => {
                        scale = Some(
                            i.to_f64()
                                .ok_or_else(|| crash("OverflowError", "int too large to convert to float"))?,
                        );
                    }
                    Some(V::Float(f)) if *f > 0.0 => scale = Some(*f),
                    _ => {}
                }
            }
        }
        let action = d.get(t, "action").and_then(V::as_str);
        if matches!(action, Some("update" | "insert"))
            && let Some(V::Str(new)) = d.get(t, "new_name")
            && !new.is_empty()
        {
            let mut re = None;
            if regex {
                match compile(include) {
                    Re::Invalid => {
                        skip(out, at, "metricstransform: include is not a valid regex".into());
                        return Ok(0);
                    }
                    Re::Raises(e) => return Err(e),
                    Re::Unknown(why) => return Err(PyErr::NotPorted(why)),
                    ok => re = Some(ok),
                }
            }
            out.transforms.push(NameTransform::rename(
                at,
                "collector metricstransform",
                include,
                new,
                re,
                scale,
            ));
            return Ok(1);
        }
        if scale.is_some() {
            // Python compiles this pattern only when a name is matched against it
            let re = regex.then(|| compile(include));
            out.transforms.push(NameTransform::rename(
                at,
                "collector metricstransform",
                include,
                include,
                re,
                scale,
            ));
            return Ok(1);
        }
        Ok(0)
    }

    fn prometheus(&self, root: &V, out: &mut Extraction) -> R<usize> {
        let d = self.doc;
        let mut n = 0;
        let mut blocks: Vec<(String, Option<V>)> = Vec::new();
        for (i, sc) in d.or_iter(d.get(root, "scrape_configs"))?.iter().enumerate() {
            blocks.push((
                format!("scrape_configs[{i}].metric_relabel_configs"),
                d.or_dict_get(Some(sc), "metric_relabel_configs")?,
            ));
        }
        for (i, rw) in d.or_iter(d.get(root, "remote_write"))?.iter().enumerate() {
            blocks.push((
                format!("remote_write[{i}].write_relabel_configs"),
                d.or_dict_get(Some(rw), "write_relabel_configs")?,
            ));
        }
        for (key, rules) in blocks {
            for (j, r) in d.or_iter(rules.as_ref())?.iter().enumerate() {
                if !d.is_dict(r) || d.get(r, "target_label").and_then(V::as_str) != Some("__name__") {
                    continue;
                }
                if let Some(a) = d.get(r, "action")
                    && d.truthy(a)
                    && a.as_str() != Some("replace")
                {
                    continue;
                }
                let sl = d.get(r, "source_labels");
                let name_list = sl.is_some_and(|v| {
                    d.is_list(v)
                        && d.iter(v)
                            .is_ok_and(|x| x.len() == 1 && x[0].as_str() == Some("__name__"))
                });
                if !name_list && sl.and_then(V::as_str) != Some("__name__") {
                    continue;
                }
                let regex = match d.get(r, "regex") {
                    Some(v) => d.to_str(v)?,
                    None => "(.*)".into(),
                };
                let repl = match d.get(r, "replacement") {
                    Some(v) => d.to_str(v)?,
                    None => "$1".into(),
                };
                let re = match compile(&regex) {
                    Re::Invalid => continue,
                    Re::Raises(e) => return Err(e),
                    Re::Unknown(why) => return Err(PyErr::NotPorted(why)),
                    ok => ok,
                };
                out.transforms.push(NameTransform {
                    stage: "prom",
                    ..NameTransform::rename(
                        &format!("{}#{key}[{j}]", self.path),
                        "prometheus relabel",
                        &regex,
                        &repl,
                        Some(re),
                        None,
                    )
                });
                n += 1;
            }
        }
        Ok(n)
    }
}

static OTTL: LazyLock<Regex> = LazyLock::new(|| {
    let s = r"[\s\x1c-\x1f]";
    Regex::new(&format!(
        r#"\Aset\({s}*(?P<what>metric\.name|name|metric\.unit|unit){s}*,{s}*(?P<v>"[^"]*"){s}*\){s}*(?:where{s}+(?:metric\.)?name{s}*=={s}*(?P<w>"[^"]*"))?{s}*\z"#
    ))
    .unwrap()
});

fn ottl(at: &str, stmt: &str, out: &mut Extraction) -> usize {
    let Some(m) = OTTL.captures(py_strip(stmt)) else {
        return 0;
    };
    let Some(w) = m.name("w") else { return 0 };
    let (old, value) = (unquote(w.as_str()), unquote(&m["v"]));
    if m["what"].ends_with("name") {
        out.transforms
            .push(NameTransform::rename(at, "collector transform", old, value, None, None));
    } else {
        out.transforms
            .push(NameTransform::unit(at, "collector transform", old, value));
    }
    1
}

fn unquote(s: &str) -> &str {
    &s[1..s.len() - 1]
}

// replay -------------------------------------------------------------------------------------

/// `re.sub(r"\$\{?(\d+)\}?", r"\\\1", repl)`: `$1` and `${1}` become `\1`.
fn dollar_groups(repl: &str) -> String {
    let c: Vec<char> = repl.chars().collect();
    let digit = |ch: char| crate::pyint::decimal_value(ch).is_some();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '$' {
            let mut j = i + 1;
            if c.get(j) == Some(&'{') && c.get(j + 1).is_some_and(|ch| digit(*ch)) {
                j += 1;
            }
            let start = j;
            while c.get(j).is_some_and(|ch| digit(*ch)) {
                j += 1;
            }
            if j > start {
                out.push('\\');
                out.extend(&c[start..j]);
                if c.get(j) == Some(&'}') {
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

fn refuse(t: &NameTransform, why: &str) -> CtxError {
    not_ported(
        &format!("catalog_context of {}", t.path.split('#').next().unwrap_or(&t.path)),
        why,
    )
}

/// A relabel/collector rename on one name (full match; `$1` and `\1` both mean group 1).
fn sub(t: &NameTransform, name: &str) -> Result<Option<String>, CtxError> {
    let pattern = t.old.as_deref().unwrap_or("");
    let p = match t.regex.as_ref() {
        Some(Re::Ok(p)) => p,
        Some(Re::Raises(PyErr::Crash(m))) => return Err(CtxError::Crash(m.clone())),
        Some(Re::Raises(PyErr::Value(m))) => return Err(CtxError::Value(m.clone())),
        Some(Re::Untranslatable(why)) => {
            return Err(refuse(
                t,
                &format!("the regex {pattern:?} has {why}, which the Rust regex engine does not run"),
            ));
        }
        _ => {
            return Err(refuse(
                t,
                &format!("the regex {pattern:?} is not valid Python, and Python's re.error text is not reproduced"),
            ));
        }
    };
    let groups = match pyre::fullmatch(p, name) {
        Ok(Some(g)) => g,
        Ok(None) => return Ok(None),
        Err(why) => return Err(refuse(t, &format!("the regex {pattern:?} matched with {why}"))),
    };
    let r = dollar_groups(t.new.as_deref().unwrap_or(""));
    pyre::expand(p, &groups, &r).map(Some).map_err(|e| match e {
        PyErr::Crash(m) => CtxError::Crash(m),
        PyErr::Value(m) => CtxError::Value(m),
        PyErr::NotPorted(why) => refuse(t, &why),
    })
}

fn renamed(t: &NameTransform, name: &str) -> Result<Option<String>, CtxError> {
    if t.regex.is_some() {
        return sub(t, name);
    }
    Ok((t.old.as_deref() == Some(name)).then(|| t.new.clone().unwrap_or_default()))
}

/// The unit after values are multiplied by `factor`: only where it is again a canonical unit.
fn scaled_unit(unit: Option<&str>, factor: f64) -> Option<&'static str> {
    let (_, m) = TIME.iter().find(|(u, _)| Some(*u) == unit)?;
    let scaled = m * factor;
    TIME.iter()
        .find(|(_, m)| (m - scaled).abs() < 1e-12 * m.max(1.0))
        .map(|(u, _)| *u)
}

/// One config per exporter that sets something (an exporter's namespace and suffix setting go
/// together, and which exporter carries a metric is not known): [{}] when none does.
fn exporter_configs(transforms: &[NameTransform]) -> Vec<Vec<&NameTransform>> {
    let mut by: Vec<(&str, Vec<&NameTransform>)> = Vec::new();
    for t in transforms.iter().filter(|t| matches!(t.kind, "prefix" | "suffixes")) {
        let i = match by.iter().position(|(g, _)| *g == t.group) {
            Some(i) => i,
            None => {
                by.push((&t.group, vec![]));
                by.len() - 1
            }
        };
        let cfg = &mut by[i].1;
        match cfg.iter().position(|x| x.kind == t.kind) {
            Some(j) => cfg[j] = t,
            None => cfg.push(t),
        }
    }
    let out: Vec<Vec<&NameTransform>> = by.into_iter().map(|(_, c)| c).collect();
    if out.is_empty() { vec![vec![]] } else { out }
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == ':' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// What `d` would be called (and measure) after the pipeline's rules: one extra definition per
/// way the pipeline could carry it (each exporter), saying which rules produced it. The original
/// is not among them.
pub fn variants(d: &Definition, transforms: &[NameTransform]) -> Result<Vec<Definition>, CtxError> {
    if transforms.is_empty() {
        return Ok(vec![]);
    }
    let mut out: Vec<Definition> = Vec::new();
    let configs = if d.otel.is_some() {
        exporter_configs(transforms)
    } else {
        vec![vec![]]
    };
    for exporter in configs {
        let mut via: Vec<String> = Vec::new();
        let (mut unit, mut scale, mut unit_stated) = (d.unit.clone(), 1.0f64, false);
        let (mut base, mut names) = (d.base.clone(), d.names.clone());
        if let Some((raw_name, raw_unit)) = &d.otel {
            // collector rules work on the OTLP name; then the exporter turns it into a Prometheus name
            let original = raw_name.clone();
            let (mut raw_name, mut raw_unit) = (raw_name.clone(), raw_unit.clone());
            for t in transforms.iter().filter(|t| t.stage == "otel") {
                if t.kind == "unit" && (t.old.as_deref() == Some(&original) || t.old.as_deref() == Some(&raw_name)) {
                    raw_unit = t.value.clone();
                    unit = normalize_unit(t.value.as_deref()).map(String::from);
                    unit_stated = true;
                    via.push(t.cite());
                } else if t.kind == "rename"
                    && let Some(new) = renamed(t, &raw_name)?
                {
                    raw_name = new;
                    scale *= t.scale.filter(|s| *s != 0.0).unwrap_or(1.0);
                    via.push(t.cite());
                }
            }
            let suffixes = exporter.iter().find(|t| t.kind == "suffixes");
            let prefix = exporter.iter().find(|t| t.kind == "prefix");
            if let Some(s) = suffixes {
                base = sanitize(&raw_name);
                names = if d.kind == "histogram" {
                    ["_bucket", "_sum", "_count"]
                        .iter()
                        .map(|x| format!("{base}{x}"))
                        .collect()
                } else {
                    vec![base.clone()]
                };
                via.push(s.cite());
            } else {
                (base, names) = otel_name(&raw_name, raw_unit.as_deref(), d.kind);
            }
            if let Some(p) = prefix {
                // the exporter's namespace applies to OTLP metrics only
                let ns = p.value.as_deref().unwrap_or("");
                base = format!("{ns}_{base}");
                names = names.iter().map(|n| format!("{ns}_{n}")).collect();
                via.push(p.cite());
            }
        }
        // renames of exposed names: relabel rules, and collector rules on a metric that is not OTLP
        for t in transforms {
            if t.kind != "rename" || !(t.stage == "prom" || d.otel.is_none()) {
                continue;
            }
            let mut moved = Vec::new();
            for n in &names {
                moved.push((n.clone(), renamed(t, n)?));
            }
            if moved
                .iter()
                .any(|(_, new)| new.as_deref().is_some_and(|s| !s.is_empty()))
            {
                names = moved
                    .into_iter()
                    .map(|(n, new)| new.filter(|s| !s.is_empty()).unwrap_or(n))
                    .collect();
                base = renamed(t, &base)?.filter(|s| !s.is_empty()).unwrap_or(base);
                scale *= t.scale.filter(|s| *s != 0.0).unwrap_or(1.0);
                via.push(t.cite());
            }
        }
        if scale != 1.0 && !unit_stated {
            // values were scaled, but a name suffix still follows the instrument's unit metadata:
            // claim the new unit only where the name agrees with it, never against its own name
            let scaled = scaled_unit(unit.as_deref(), scale);
            let word = crate::context::ucum_suffix(scaled.unwrap_or(""));
            let agrees = d.otel.is_none() || word.is_some_and(|w| names.first().is_some_and(|n| n.contains(w)));
            unit = scaled.filter(|_| agrees).map(String::from);
        }
        if via.is_empty() || (names == d.names && unit == d.unit) {
            continue;
        }
        let mut seen: Vec<&str> = Vec::new();
        for v in &via {
            if !seen.contains(&v.as_str()) {
                seen.push(v);
            }
        }
        let v = Definition {
            base,
            names,
            unit,
            how: format!("{}; through {}", d.how, seen.join(", ")),
            otel: None,
            ..d.clone()
        };
        if out.iter().all(|o| v.names != o.names || v.unit != o.unit) {
            out.push(v);
        }
    }
    Ok(out)
}

/// A match through the pipeline's rules is a longer inference than a plain registration.
pub fn confidence_of(d: &Definition, via_pipeline: bool) -> f64 {
    if via_pipeline {
        d.confidence() - CONFIDENCE_PENALTY
    } else {
        d.confidence()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dollar_groups_are_backslash_groups() {
        assert_eq!(dollar_groups("acme_$1"), r"acme_\1");
        assert_eq!(dollar_groups("jobs.queue.$${1}"), r"jobs.queue.$\1");
        assert_eq!(dollar_groups("${1x$"), r"\1x$");
        assert_eq!(dollar_groups("${x}"), "${x}");
        assert_eq!(dollar_groups("$1}"), r"\1");
    }
}
