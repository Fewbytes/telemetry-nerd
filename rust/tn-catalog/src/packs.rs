//! Knowledge packs: curated, versioned facts about well-known exporters (port of
//! `catalog/packs.py`). A pack is a TOML file of `[[metric]]` entries; applying it yields `pack`
//! claims. The TOML files are the Python package's own (`src/telemetry_nerd/catalog/packs`),
//! compiled in: one source for both daemons.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::models::validate_value;
use crate::pyx::{repr_sorted, repr_str};
use crate::relations::validate_bound_params;
use crate::rules::ClaimSpec;
use crate::units::metric_names;

pub const PACK_CONFIDENCE: f64 = 0.85;

pub const ROLES: [&str; 18] = [
    "cpu-time",
    "load",
    "memory",
    "capacity",
    "saturation",
    "errors",
    "throughput",
    "operations",
    "utilization",
    "latency",
    "state",
    "timestamp",
    "info",
    "config",
    "frequency",
    "temperature",
    "power",
    "count",
];
pub const UNITS: [&str; 14] = [
    "s", "ms", "us", "ns", "B", "B/s", "bit", "count", "ratio", "%", "Hz", "°C", "W", "J",
];
const VALUE_FIELDS: [&str; 8] = [
    "type",
    "unit",
    "bounds",
    "additivity_series",
    "additivity_time",
    "role",
    "description",
    "statistic",
];

#[derive(Debug, Clone, PartialEq)]
pub struct PackError(pub String);

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PackError {}

fn err<T>(m: impl Into<String>) -> Result<T, PackError> {
    Err(PackError(m.into()))
}

/// A hard limit (`[[metric.limits]]`) or a threshold (`[[metric.thresholds]]`).
#[derive(Clone, Debug, PartialEq)]
pub struct BoundSpec {
    pub target: String,
    pub expr: Option<String>,
    pub join_on: Option<Vec<String>>,
    pub matchers: Option<Map<String, Value>>,
    pub applies_to: String,
    pub zero_is_unlimited: bool,
    pub tone: Option<String>,
    pub label: Option<String>,
}

impl BoundSpec {
    pub fn params(&self) -> Map<String, Value> {
        let mut out = Map::new();
        if let Some(e) = &self.expr {
            out.insert("expr".into(), json!(e));
        }
        if let Some(j) = &self.join_on {
            out.insert("join_on".into(), json!(j));
        }
        if let Some(m) = &self.matchers {
            out.insert("matchers".into(), Value::Object(m.clone()));
        }
        if let Some(t) = &self.tone {
            out.insert("tone".into(), json!(t));
        }
        if let Some(l) = &self.label {
            out.insert("label".into(), json!(l));
        }
        if self.applies_to != "level" {
            out.insert("applies_to".into(), json!(self.applies_to));
        }
        if self.zero_is_unlimited {
            out.insert("zero_is_unlimited".into(), json!(true));
        }
        out
    }

    /// Every metric this target needs from the source.
    pub fn metrics(&self) -> BTreeSet<String> {
        let mut s: BTreeSet<String> = self.expr.as_deref().map(metric_names).unwrap_or_default();
        s.insert(self.target.clone());
        s
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reframe {
    pub metric: String,
    pub replace_with: String,
    pub reason: String,
    pub title: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PackEntry {
    pub name: Option<String>,
    pub names: Option<Vec<String>>,
    pub r#match: Option<Regex>,
    /// validated values of VALUE_FIELDS, in that order
    pub values: Vec<(String, Value)>,
    pub bounded_by: Option<Vec<String>>,
    pub limits: Vec<BoundSpec>,
    pub thresholds: Vec<BoundSpec>,
}

impl PackEntry {
    pub fn matches(&self, metric: &str) -> bool {
        if let Some(n) = &self.name {
            return metric == n;
        }
        if let Some(ns) = &self.names {
            return ns.iter().any(|n| n == metric);
        }
        self.r#match.as_ref().is_some_and(|r| r.is_match(metric))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pack {
    pub name: String,
    pub version: String,
    pub citation: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RelationSpec {
    pub kind: String,
    pub object: String,
    pub confidence: f64,
    pub basis: String,
    pub params: Map<String, Value>,
    /// every metric the source must have for this relation to apply
    pub needs: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReframeRule {
    pub metric: String,
    pub replace_with: String,
    pub title: String,
    pub reason: String,
    pub basis: String,
}

#[derive(Clone, Debug)]
pub struct LoadedPack {
    pub pack: Pack,
    pub entries: Vec<PackEntry>,
    pub reframes: Vec<Reframe>,
}

impl LoadedPack {
    pub fn exact_names(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for e in &self.entries {
            out.extend(e.names.clone().unwrap_or_else(|| e.name.clone().into_iter().collect()));
        }
        out
    }

    fn cite(&self) -> String {
        format!("pack {}@{}: {}", self.pack.name, self.pack.version, self.pack.citation)
    }
}

type Table = toml::map::Map<String, toml::Value>;

fn check_keys(t: &Table, allowed: &[&str], what: &str) -> Result<(), PackError> {
    for k in t.keys() {
        if !allowed.contains(&k.as_str()) {
            return err(format!("{what}: extra field {}", repr_str(k)));
        }
    }
    Ok(())
}

fn opt_str(t: &Table, k: &str) -> Result<Option<String>, PackError> {
    match t.get(k) {
        None => Ok(None),
        Some(toml::Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => err(format!("{k}: Input should be a valid string")),
    }
}

fn opt_strs(t: &Table, k: &str) -> Result<Option<Vec<String>>, PackError> {
    match t.get(k) {
        None => Ok(None),
        Some(toml::Value::Array(a)) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(String::from)
                    .ok_or_else(|| PackError(format!("{k}: Input should be a valid string")))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => err(format!("{k}: Input should be a valid list")),
    }
}

fn bound_spec(v: &toml::Value) -> Result<BoundSpec, PackError> {
    let Some(t) = v.as_table() else {
        return err("bound spec must be a table");
    };
    check_keys(
        t,
        &[
            "target",
            "expr",
            "join_on",
            "matchers",
            "applies_to",
            "zero_is_unlimited",
            "tone",
            "label",
        ],
        "bound spec",
    )?;
    let Some(target) = opt_str(t, "target")? else {
        return err("target: Field required");
    };
    let applies_to = opt_str(t, "applies_to")?.unwrap_or_else(|| "level".into());
    if !matches!(applies_to.as_str(), "level" | "rate") {
        return err("applies_to: Input should be 'level' or 'rate'");
    }
    let tone = opt_str(t, "tone")?;
    if tone.as_deref().is_some_and(|x| !matches!(x, "bad" | "warn" | "info")) {
        return err("tone: Input should be 'bad', 'warn' or 'info'");
    }
    let matchers = match t.get("matchers") {
        None => None,
        Some(toml::Value::Table(m)) => Some(
            m.iter()
                .map(|(k, v)| match v {
                    toml::Value::String(s) => Ok((k.clone(), json!(s))),
                    _ => err("matchers: Input should be a valid string"),
                })
                .collect::<Result<Map<_, _>, _>>()?,
        ),
        Some(_) => return err("matchers: Input should be a valid dictionary"),
    };
    Ok(BoundSpec {
        target,
        expr: opt_str(t, "expr")?,
        join_on: opt_strs(t, "join_on")?,
        matchers,
        applies_to,
        zero_is_unlimited: t
            .get("zero_is_unlimited")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false),
        tone,
        label: opt_str(t, "label")?,
    })
}

fn entry(v: &toml::Value) -> Result<PackEntry, PackError> {
    let Some(t) = v.as_table() else {
        return err("metric entry must be a table");
    };
    let mut allowed = vec!["name", "names", "match", "bounded_by", "limits", "thresholds"];
    allowed.extend(VALUE_FIELDS);
    check_keys(t, &allowed, "metric entry")?;
    let name = opt_str(t, "name")?;
    let names = opt_strs(t, "names")?;
    let m = opt_str(t, "match")?;
    if [name.is_some(), names.is_some(), m.is_some()]
        .iter()
        .filter(|x| **x)
        .count()
        != 1
    {
        return err("exactly one of name, names, match is required");
    }
    let r#match = match &m {
        Some(p) => Some(
            Regex::new(&format!("^(?:{p})$"))
                .map_err(|e| PackError(format!("invalid match regex {}: {e}", repr_str(p))))?,
        ),
        None => None,
    };
    if let Some(u) = opt_str(t, "unit")?
        && !UNITS.contains(&u.as_str())
    {
        return err(format!(
            "unit {} is not canonical; expected one of {}",
            repr_str(&u),
            repr_sorted(UNITS)
        ));
    }
    if let Some(r) = opt_str(t, "role")?
        && !ROLES.contains(&r.as_str())
    {
        return err(format!(
            "role {} not in the role vocabulary {}",
            repr_str(&r),
            repr_sorted(ROLES)
        ));
    }
    let mut values = Vec::new();
    for f in VALUE_FIELDS {
        if let Some(v) = opt_str(t, f)? {
            let v = validate_value(f, &json!(v)).map_err(|e| PackError(e.to_string()))?;
            values.push((f.to_string(), v));
        }
    }
    let bounded_by = opt_strs(t, "bounded_by")?;
    if let Some(b) = &bounded_by
        && (b.is_empty() || b.iter().any(String::is_empty))
    {
        return err("bounded_by must be a non-empty list of metric names");
    }
    let specs = |k: &str| -> Result<Vec<BoundSpec>, PackError> {
        match t.get(k) {
            None => Ok(Vec::new()),
            Some(toml::Value::Array(a)) => a.iter().map(bound_spec).collect(),
            Some(_) => err(format!("{k}: Input should be a valid list")),
        }
    };
    let limits = specs("limits")?;
    let thresholds = specs("thresholds")?;
    for s in &limits {
        if s.tone.is_some() {
            return err("tone belongs on thresholds, not limits");
        }
        validate_bound_params("bounded_by", &s.params()).map_err(|e| PackError(e.to_string()))?;
    }
    for s in &thresholds {
        validate_bound_params("threshold_by", &s.params()).map_err(|e| PackError(e.to_string()))?;
    }
    Ok(PackEntry {
        name,
        names,
        r#match,
        values,
        bounded_by,
        limits,
        thresholds,
    })
}

fn reframe(v: &toml::Value) -> Result<Reframe, PackError> {
    let Some(t) = v.as_table() else {
        return err("reframe must be a table");
    };
    check_keys(t, &["metric", "replace_with", "reason", "title"], "reframe")?;
    let req = |k: &str| opt_str(t, k)?.ok_or_else(|| PackError(format!("{k}: Field required")));
    Ok(Reframe {
        metric: req("metric")?,
        replace_with: req("replace_with")?,
        reason: req("reason")?,
        title: opt_str(t, "title")?,
    })
}

pub fn parse_pack(text: &str) -> Result<LoadedPack, PackError> {
    let raw: Table = toml::from_str(text).map_err(|e| PackError(e.to_string()))?;
    let empty = toml::Value::Table(Table::new());
    let p = raw.get("pack").unwrap_or(&empty);
    let Some(pt) = p.as_table() else {
        return err("pack must be a table");
    };
    check_keys(pt, &["name", "version", "citation"], "pack")?;
    let req = |k: &str| opt_str(pt, k)?.ok_or_else(|| PackError(format!("{k}: Field required")));
    let pack = Pack {
        name: req("name")?,
        version: req("version")?,
        citation: req("citation")?,
    };
    let list = |k: &str| raw.get(k).and_then(toml::Value::as_array).cloned().unwrap_or_default();
    let entries = list("metric").iter().map(entry).collect::<Result<Vec<_>, _>>()?;
    let reframes = list("reframe").iter().map(reframe).collect::<Result<Vec<_>, _>>()?;
    let mut seen = BTreeSet::new();
    for e in &entries {
        for n in e.names.clone().unwrap_or_else(|| e.name.clone().into_iter().collect()) {
            if !seen.insert(n.clone()) {
                return err(format!(
                    "pack {}: duplicate exact entry for {}",
                    pack.name,
                    repr_str(&n)
                ));
            }
        }
    }
    Ok(LoadedPack {
        pack,
        entries,
        reframes,
    })
}

#[derive(Clone, Debug, Default)]
pub struct PackIndex {
    pub packs: Vec<LoadedPack>,
}

impl PackIndex {
    /// Relations a pack asserts for `metric`: the `bounded_by` shorthand, `limits` and
    /// `thresholds` (the first of equal keys wins).
    pub fn relations_for(&self, metric: &str) -> Vec<RelationSpec> {
        let mut out: IndexMap<(String, String, String, String), RelationSpec> = IndexMap::new();
        for lp in &self.packs {
            let cite = lp.cite();
            for e in lp.entries.iter().filter(|e| e.matches(metric)) {
                for target in e.bounded_by.iter().flatten() {
                    // Python keys the shorthand by (kind, target) and specs by (kind, target, applies_to, label):
                    // the two never collide, so a marker field keeps them apart here
                    out.entry(("bounded_by".into(), target.clone(), "\0".into(), String::new()))
                        .or_insert_with(|| RelationSpec {
                            kind: "bounded_by".into(),
                            object: target.clone(),
                            confidence: PACK_CONFIDENCE,
                            basis: cite.clone(),
                            params: Map::new(),
                            needs: [target.clone()].into_iter().collect(),
                        });
                }
                for (kind, specs) in [("bounded_by", &e.limits), ("threshold_by", &e.thresholds)] {
                    for s in specs {
                        let key = (
                            kind.to_string(),
                            s.target.clone(),
                            s.applies_to.clone(),
                            s.label.clone().unwrap_or_default(),
                        );
                        out.entry(key).or_insert_with(|| RelationSpec {
                            kind: kind.into(),
                            object: s.target.clone(),
                            confidence: PACK_CONFIDENCE,
                            basis: cite.clone(),
                            params: s.params(),
                            needs: s.metrics(),
                        });
                    }
                }
            }
        }
        out.into_values().collect()
    }

    pub fn reframes_for(&self, metric: &str) -> Vec<ReframeRule> {
        let mut out = Vec::new();
        for lp in &self.packs {
            let cite = lp.cite();
            for r in lp.reframes.iter().filter(|r| r.metric == metric) {
                out.push(ReframeRule {
                    metric: r.metric.clone(),
                    replace_with: r.replace_with.clone(),
                    title: r
                        .title
                        .clone()
                        .unwrap_or_else(|| format!("show {} instead", r.replace_with)),
                    reason: r.reason.clone(),
                    basis: cite.clone(),
                });
            }
        }
        out
    }

    /// Pack claims for a metric. Within a pack an exact entry beats a regex entry on the same
    /// field; across packs the first pack listed wins a field.
    pub fn claims_for(&self, metric: &str) -> Vec<ClaimSpec> {
        let mut out: IndexMap<String, ClaimSpec> = IndexMap::new();
        for lp in &self.packs {
            let cite = lp.cite();
            let mut exact: IndexMap<String, Value> = IndexMap::new();
            let mut loose: IndexMap<String, Value> = IndexMap::new();
            for e in lp.entries.iter().filter(|e| e.matches(metric)) {
                let target = if e.r#match.is_some() { &mut loose } else { &mut exact };
                for (f, v) in &e.values {
                    target.insert(f.clone(), v.clone());
                }
            }
            let mut merged = loose;
            for (f, v) in exact {
                merged.insert(f, v);
            }
            for (f, v) in merged {
                out.entry(f.clone())
                    .or_insert_with(|| ClaimSpec::new(&f, v, "pack", PACK_CONFIDENCE, Some(cite.clone())));
            }
        }
        out.into_values().collect()
    }
}

pub const BUILTIN: [(&str, &str); 4] = [
    (
        "node_exporter",
        include_str!("../../../src/telemetry_nerd/catalog/packs/node_exporter.toml"),
    ),
    (
        "kubernetes",
        include_str!("../../../src/telemetry_nerd/catalog/packs/kubernetes.toml"),
    ),
    (
        "otel_semconv",
        include_str!("../../../src/telemetry_nerd/catalog/packs/otel_semconv.toml"),
    ),
    (
        "ecs",
        include_str!("../../../src/telemetry_nerd/catalog/packs/ecs.toml"),
    ),
];

static BUILTIN_PACKS: LazyLock<PackIndex> = LazyLock::new(|| PackIndex {
    packs: BUILTIN
        .iter()
        .map(|(n, text)| parse_pack(text).unwrap_or_else(|e| panic!("builtin pack {n}: {e}")))
        .collect(),
});

pub fn builtin_packs() -> &'static PackIndex {
    &BUILTIN_PACKS
}
