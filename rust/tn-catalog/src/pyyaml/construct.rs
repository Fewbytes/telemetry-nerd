//! PyYAML's `Composer`, `Resolver` and `SafeConstructor` (yaml/composer.py, resolver.py,
//! constructor.py): events to a node graph, implicit tags, and nodes to Python values, in the
//! order Python builds them (containers are filled after the scalars around them: a generator
//! per container, run batch by batch).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::LazyLock;

use regex::Regex;
use tn_model::pyjson::repr_str;

use super::LoadError;
use super::parse::{Ev, Parser};
use crate::pyint::{PyInt, float_from_str, int_from_str};
use crate::pyval::{DateTime, Doc, Obj, V, crash, timedelta_repr};

const T: &str = "tag:yaml.org,2002:";
/// deeper nesting is refused: there Python's recursion limit decides, not the document
const MAX_DEPTH: usize = 200;

#[derive(Clone, Debug)]
enum NK {
    Scalar(String),
    Seq(Vec<usize>),
    Map(Vec<(usize, usize)>),
}

#[derive(Clone, Debug)]
struct Node {
    tag: String,
    kind: NK,
}

impl Node {
    /// `node.id`
    fn id(&self) -> &'static str {
        match self.kind {
            NK::Scalar(_) => "scalar",
            NK::Seq(_) => "sequence",
            NK::Map(_) => "mapping",
        }
    }
}

fn yerr(first_line: impl Into<String>) -> LoadError {
    LoadError::Yaml(first_line.into())
}

// composer -----------------------------------------------------------------------------------

struct Composer {
    p: Parser,
    nodes: Vec<Node>,
    anchors: Vec<(String, usize)>,
    depth: usize,
}

impl Composer {
    fn at_stream_end(&mut self) -> Result<bool, LoadError> {
        Ok(matches!(self.p.peek_event()?, Some(Ev::StreamEnd)))
    }

    fn get_single_node(&mut self) -> Result<Option<usize>, LoadError> {
        self.p.get_event()?;
        let mut document = None;
        if !self.at_stream_end()? {
            document = Some(self.compose_document()?);
        }
        if !self.at_stream_end()? {
            self.p.get_event()?;
            return Err(yerr("expected a single document in the stream"));
        }
        self.p.get_event()?;
        Ok(document)
    }

    fn compose_document(&mut self) -> Result<usize, LoadError> {
        self.p.get_event()?;
        let node = self.compose_node()?;
        self.p.get_event()?;
        self.anchors.clear();
        Ok(node)
    }

    fn compose_node(&mut self) -> Result<usize, LoadError> {
        if let Some(Ev::Alias(_)) = self.p.peek_event()? {
            let Some(Ev::Alias(a)) = self.p.get_event()? else {
                unreachable!()
            };
            return match self.anchors.iter().find(|(k, _)| *k == a) {
                Some((_, n)) => Ok(*n),
                None => Err(yerr(format!("found undefined alias {}", repr_str(&a)))),
            };
        }
        let anchor = match self.p.peek_event()? {
            Some(Ev::Scalar { anchor, .. } | Ev::SeqStart { anchor, .. } | Ev::MapStart { anchor, .. }) => {
                anchor.clone()
            }
            _ => None,
        };
        if let Some(a) = &anchor
            && self.anchors.iter().any(|(k, _)| k == a)
        {
            return Err(yerr(format!(
                "found duplicate anchor {}; first occurrence",
                repr_str(a)
            )));
        }
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(LoadError::NotPorted(format!(
                "YAML nested deeper than {MAX_DEPTH} levels"
            )));
        }
        let ev = self.p.get_event()?;
        let node = match ev {
            Some(Ev::Scalar {
                tag, implicit, value, ..
            }) => {
                let tag = match tag {
                    Some(t) if t != "!" => t,
                    _ => resolve_scalar(&value, implicit),
                };
                self.nodes.push(Node {
                    tag,
                    kind: NK::Scalar(value),
                });
                let n = self.nodes.len() - 1;
                if let Some(a) = anchor {
                    self.anchors.push((a, n));
                }
                n
            }
            Some(Ev::SeqStart { tag, .. }) => {
                let tag = match tag {
                    Some(t) if t != "!" => t,
                    _ => format!("{T}seq"),
                };
                self.nodes.push(Node {
                    tag,
                    kind: NK::Seq(vec![]),
                });
                let n = self.nodes.len() - 1;
                if let Some(a) = anchor {
                    self.anchors.push((a, n));
                }
                while !matches!(self.p.peek_event()?, Some(Ev::SeqEnd)) {
                    let child = self.compose_node()?;
                    if let NK::Seq(v) = &mut self.nodes[n].kind {
                        v.push(child);
                    }
                }
                self.p.get_event()?;
                n
            }
            Some(Ev::MapStart { tag, .. }) => {
                let tag = match tag {
                    Some(t) if t != "!" => t,
                    _ => format!("{T}map"),
                };
                self.nodes.push(Node {
                    tag,
                    kind: NK::Map(vec![]),
                });
                let n = self.nodes.len() - 1;
                if let Some(a) = anchor {
                    self.anchors.push((a, n));
                }
                while !matches!(self.p.peek_event()?, Some(Ev::MapEnd)) {
                    let k = self.compose_node()?;
                    let v = self.compose_node()?;
                    if let NK::Map(m) = &mut self.nodes[n].kind {
                        m.push((k, v));
                    }
                }
                self.p.get_event()?;
                n
            }
            other => unreachable!("compose_node at {other:?}"),
        };
        self.depth -= 1;
        Ok(node)
    }
}

// resolver -----------------------------------------------------------------------------------

fn re(p: &str) -> Regex {
    Regex::new(&format!(r"\A(?:{p})\z")).unwrap()
}

static BOOL: LazyLock<Regex> =
    LazyLock::new(|| re("yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF"));
static FLOAT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN)",
    )
});
static INT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"[-+]?0b[0-1_]+|[-+]?0[0-7_]+|[-+]?(?:0|[1-9][0-9_]*)|[-+]?0x[0-9a-fA-F_]+|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+")
});
static MERGE: LazyLock<Regex> = LazyLock::new(|| re("<<"));
static NULL: LazyLock<Regex> = LazyLock::new(|| re("~|null|Null|NULL|"));
static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]|[0-9][0-9][0-9][0-9]-[0-9][0-9]?-[0-9][0-9]?(?:[Tt]|[ \t]+)[0-9][0-9]?:[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?",
    )
});
static VALUE: LazyLock<Regex> = LazyLock::new(|| re("="));
static YAML: LazyLock<Regex> = LazyLock::new(|| re(r"!|&|\*"));

/// `regexp.match(value)` of a `^...$` pattern: `$` also matches before a final newline.
fn py_match(r: &Regex, value: &str) -> bool {
    r.is_match(value) || value.strip_suffix('\n').is_some_and(|v| r.is_match(v))
}

fn resolve_scalar(value: &str, implicit: (bool, bool)) -> String {
    if implicit.0 {
        let first = value.chars().next();
        let resolvers: &[(&str, &LazyLock<Regex>)] = match first {
            None => &[("null", &NULL)],
            Some('y' | 'Y' | 't' | 'T' | 'f' | 'F' | 'o' | 'O') => &[("bool", &BOOL)],
            Some('n' | 'N') => &[("bool", &BOOL), ("null", &NULL)],
            Some('-' | '+') => &[("float", &FLOAT), ("int", &INT)],
            Some('.') => &[("float", &FLOAT)],
            Some('0'..='9') => &[("float", &FLOAT), ("int", &INT), ("timestamp", &TIMESTAMP)],
            Some('<') => &[("merge", &MERGE)],
            Some('~') => &[("null", &NULL)],
            Some('=') => &[("value", &VALUE)],
            Some('!' | '&' | '*') => &[("yaml", &YAML)],
            _ => &[],
        };
        for (tag, r) in resolvers {
            if py_match(r, value) {
                return format!("{T}{tag}");
            }
        }
    }
    format!("{T}str")
}

// constructor --------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Fill {
    Seq,
    Map,
    Set,
    Omap,
    Pairs,
}

struct Ctor {
    nodes: Vec<Node>,
    doc: Doc,
    built: HashMap<usize, V>,
    pending: Vec<(usize, usize, Fill)>,
}

pub fn load(p: Parser) -> Result<(Doc, V), LoadError> {
    let mut c = Composer {
        p,
        nodes: vec![],
        anchors: vec![],
        depth: 0,
    };
    let root = c.get_single_node()?;
    let mut k = Ctor {
        nodes: c.nodes,
        doc: Doc::default(),
        built: HashMap::new(),
        pending: vec![],
    };
    let Some(root) = root else {
        return Ok((k.doc, V::None));
    };
    let data = k.construct_object(root)?;
    while !k.pending.is_empty() {
        for (node, obj, fill) in std::mem::take(&mut k.pending) {
            k.fill(node, obj, fill)?;
        }
    }
    Ok((k.doc, data))
}

fn int_v(i: PyInt) -> V {
    V::Int(Rc::new(i))
}

/// `str.replace('_', '')`, and Python raising IndexError on `value[0]` of an empty string.
fn first_char(value: &str) -> Result<char, LoadError> {
    value
        .chars()
        .next()
        .ok_or_else(|| crash("IndexError", "string index out of range").into())
}

impl Ctor {
    fn construct_object(&mut self, n: usize) -> Result<V, LoadError> {
        if let Some(v) = self.built.get(&n) {
            return Ok(v.clone());
        }
        let tag = self.nodes[n].tag.clone();
        let v = match tag.strip_prefix(T) {
            Some("null") => {
                self.construct_scalar(n)?;
                V::None
            }
            Some("bool") => {
                let s = self.construct_scalar(n)?.to_lowercase();
                match s.as_str() {
                    "yes" | "true" | "on" => V::Bool(true),
                    "no" | "false" | "off" => V::Bool(false),
                    _ => return Err(crash("KeyError", repr_str(&s)).into()),
                }
            }
            Some("int") => self.construct_int(n)?,
            Some("float") => self.construct_float(n)?,
            Some("binary") => self.construct_binary(n)?,
            Some("timestamp") => self.construct_timestamp(n)?,
            Some("str") => V::str(&self.construct_scalar(n)?),
            Some(kind @ ("seq" | "map" | "set" | "omap" | "pairs")) => {
                let (obj, fill) = match kind {
                    "seq" => (Obj::List(vec![]), Fill::Seq),
                    "map" => (Obj::Dict(vec![]), Fill::Map),
                    "set" => (Obj::Set(vec![]), Fill::Set),
                    "omap" => (Obj::List(vec![]), Fill::Omap),
                    _ => (Obj::List(vec![]), Fill::Pairs),
                };
                let v = self.doc.alloc(obj);
                let V::Obj(i) = v else { unreachable!() };
                self.pending.push((n, i, fill));
                v
            }
            _ => {
                return Err(yerr(format!(
                    "could not determine a constructor for the tag {}",
                    repr_str(&tag)
                )));
            }
        };
        self.built.insert(n, v.clone());
        Ok(v)
    }

    /// `SafeConstructor.construct_scalar`: a mapping with a `=` key gives that key's value.
    fn construct_scalar(&self, n: usize) -> Result<String, LoadError> {
        if let NK::Map(m) = &self.nodes[n].kind {
            for (k, v) in m {
                if self.nodes[*k].tag == format!("{T}value") {
                    return self.construct_scalar(*v);
                }
            }
        }
        match &self.nodes[n].kind {
            NK::Scalar(s) => Ok(s.clone()),
            _ => Err(yerr(format!(
                "expected a scalar node, but found {}",
                self.nodes[n].id()
            ))),
        }
    }

    fn construct_int(&self, n: usize) -> Result<V, LoadError> {
        let mut value = self.construct_scalar(n)?.replace('_', "");
        let mut neg = false;
        let c = first_char(&value)?;
        if c == '-' {
            neg = true;
        }
        if c == '+' || c == '-' {
            value.remove(0);
        }
        let v = if value == "0" {
            PyInt::zero()
        } else if let Some(b) = value.strip_prefix("0b") {
            int_from_str(b, 2).map_err(LoadError::Value)?
        } else if let Some(h) = value.strip_prefix("0x") {
            int_from_str(h, 16).map_err(LoadError::Value)?
        } else if first_char(&value)? == '0' {
            int_from_str(&value, 8).map_err(LoadError::Value)?
        } else if value.contains(':') {
            let mut digits = Vec::new();
            for part in value.split(':') {
                digits.push(int_from_str(part, 10).map_err(LoadError::Value)?);
            }
            let (mut base, mut acc) = (PyInt::from_i64(1), PyInt::zero());
            for d in digits.iter().rev() {
                acc = acc.add(&d.mul(&base));
                base = base.mul(&PyInt::from_i64(60));
            }
            acc
        } else {
            int_from_str(&value, 10).map_err(LoadError::Value)?
        };
        Ok(int_v(if neg { v.negated() } else { v }))
    }

    fn construct_float(&self, n: usize) -> Result<V, LoadError> {
        let mut value = self.construct_scalar(n)?.replace('_', "").to_lowercase();
        let c = first_char(&value)?;
        let sign = if c == '-' { -1.0 } else { 1.0 };
        if c == '+' || c == '-' {
            value.remove(0);
        }
        if value == ".inf" {
            return Ok(V::Float(sign * f64::INFINITY));
        }
        if value == ".nan" {
            return Ok(V::Float(f64::NAN));
        }
        if value.contains(':') {
            let mut digits = Vec::new();
            for part in value.split(':') {
                digits.push(float_from_str(part).map_err(LoadError::Value)?);
            }
            let mut base = PyInt::from_i64(1);
            let mut acc = 0.0f64;
            for d in digits.iter().rev() {
                let b = base
                    .to_f64()
                    .ok_or_else(|| LoadError::from(crash("OverflowError", "int too large to convert to float")))?;
                acc += d * b;
                base = base.mul(&PyInt::from_i64(60));
            }
            return Ok(V::Float(sign * acc));
        }
        Ok(V::Float(sign * float_from_str(&value).map_err(LoadError::Value)?))
    }

    fn construct_binary(&self, n: usize) -> Result<V, LoadError> {
        let s = self.construct_scalar(n)?;
        let chars: Vec<char> = s.chars().collect();
        if let Some(start) = chars.iter().position(|c| !c.is_ascii()) {
            let end = start + chars[start..].iter().take_while(|c| !c.is_ascii()).count();
            let what = if end - start == 1 {
                let x = chars[start] as u32;
                let esc = if x < 0x100 {
                    format!("\\x{x:02x}")
                } else if x < 0x10000 {
                    format!("\\u{x:04x}")
                } else {
                    format!("\\U{x:08x}")
                };
                format!("character '{esc}' in position {start}")
            } else {
                format!("characters in position {start}-{}", end - 1)
            };
            return Err(yerr(format!(
                "failed to convert base64 data into ascii: 'ascii' codec can't encode {what}: ordinal not in range(128)"
            )));
        }
        a2b_base64(s.as_bytes())
            .map(|b| V::Bytes(Rc::from(b)))
            .map_err(|e| yerr(format!("failed to decode base64 data: {e}")))
    }

    fn construct_timestamp(&self, n: usize) -> Result<V, LoadError> {
        static TS: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"\A(?P<year>[0-9][0-9][0-9][0-9])-(?P<month>[0-9][0-9]?)-(?P<day>[0-9][0-9]?)(?:(?:[Tt]|[ \t]+)(?P<hour>[0-9][0-9]?):(?P<minute>[0-9][0-9]):(?P<second>[0-9][0-9])(?:\.(?P<fraction>[0-9]*))?(?:[ \t]*(?P<tz>Z|(?P<tz_sign>[-+])(?P<tz_hour>[0-9][0-9]?)(?::(?P<tz_minute>[0-9][0-9]))?))?)?\z",
            )
            .unwrap()
        });
        self.construct_scalar(n)?;
        let NK::Scalar(value) = &self.nodes[n].kind else {
            // `timestamp_regexp.match(node.value)` of a mapping node (a `=` key) gets its list
            return Err(crash("TypeError", "expected string or bytes-like object, got 'list'").into());
        };
        let m = TS
            .captures(value)
            .or_else(|| value.strip_suffix('\n').and_then(|v| TS.captures(v)))
            .ok_or_else(|| {
                LoadError::from(crash(
                    "AttributeError",
                    "'NoneType' object has no attribute 'groupdict'",
                ))
            })?;
        let num = |k: &str| m.name(k).map(|g| g.as_str().parse::<i64>().unwrap_or(0));
        let (year, month, day) = (num("year").unwrap(), num("month").unwrap(), num("day").unwrap());
        let date_check = || -> Result<(), LoadError> {
            if !(1..=9999).contains(&year) {
                return Err(LoadError::Value(format!("year must be in 1..9999, not {year}")));
            }
            if !(1..=12).contains(&month) {
                return Err(LoadError::Value(format!("month must be in 1..12, not {month}")));
            }
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            let dim = match month {
                2 if leap => 29,
                2 => 28,
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            if !(1..=dim).contains(&day) {
                return Err(LoadError::Value(format!(
                    "day {day} must be in range 1..{dim} for month {month} in year {year}"
                )));
            }
            Ok(())
        };
        let Some(hour) = num("hour") else {
            date_check()?;
            return Ok(V::Date(year as i32, month as u32, day as u32));
        };
        let (minute, second) = (num("minute").unwrap(), num("second").unwrap());
        let mut fraction = 0u32;
        if let Some(f) = m.name("fraction").map(|g| g.as_str()).filter(|f| !f.is_empty()) {
            let mut f: String = f.chars().take(6).collect();
            while f.len() < 6 {
                f.push('0');
            }
            fraction = f.parse().unwrap_or(0);
        }
        let mut tz = None;
        if let Some(sign) = m.name("tz_sign") {
            let secs = num("tz_hour").unwrap() * 3600 + num("tz_minute").unwrap_or(0) * 60;
            let secs = if sign.as_str() == "-" { -secs } else { secs };
            if secs.abs() >= 86_400 {
                return Err(LoadError::Value(format!(
                    "offset must be a timedelta strictly between -timedelta(hours=24) and timedelta(hours=24), not {}",
                    timedelta_repr(secs)
                )));
            }
            tz = Some(secs);
        } else if m.name("tz").is_some() {
            tz = Some(0);
        }
        date_check()?;
        for (what, v, hi) in [("hour", hour, 23), ("minute", minute, 59), ("second", second, 59)] {
            if !(0..=hi).contains(&v) {
                return Err(LoadError::Value(format!("{what} must be in 0..{hi}, not {v}")));
            }
        }
        Ok(V::DateTime(Rc::new(DateTime {
            y: year as i32,
            mo: month as u32,
            d: day as u32,
            h: hour as u32,
            mi: minute as u32,
            s: second as u32,
            us: fraction,
            tz,
        })))
    }

    fn flatten_mapping(&mut self, n: usize) -> Result<(), LoadError> {
        let mut merge: Vec<(usize, usize)> = Vec::new();
        let mut index = 0;
        loop {
            let NK::Map(m) = &self.nodes[n].kind else { return Ok(()) };
            if index >= m.len() {
                break;
            }
            let (k, v) = m[index];
            if self.nodes[k].tag == format!("{T}merge") {
                if let NK::Map(m) = &mut self.nodes[n].kind {
                    m.remove(index);
                }
                match self.nodes[v].kind.clone() {
                    NK::Map(_) => {
                        self.flatten_mapping(v)?;
                        if let NK::Map(vm) = &self.nodes[v].kind {
                            merge.extend(vm.iter().copied());
                        }
                    }
                    NK::Seq(subs) => {
                        let mut submerge = Vec::new();
                        for sub in subs {
                            if !matches!(self.nodes[sub].kind, NK::Map(_)) {
                                return Err(yerr("while constructing a mapping"));
                            }
                            self.flatten_mapping(sub)?;
                            if let NK::Map(sm) = &self.nodes[sub].kind {
                                submerge.push(sm.clone());
                            }
                        }
                        for s in submerge.into_iter().rev() {
                            merge.extend(s);
                        }
                    }
                    NK::Scalar(_) => return Err(yerr("while constructing a mapping")),
                }
            } else {
                if self.nodes[k].tag == format!("{T}value") {
                    self.nodes[k].tag = format!("{T}str");
                }
                index += 1;
            }
        }
        if !merge.is_empty()
            && let NK::Map(m) = &mut self.nodes[n].kind
        {
            merge.extend(m.iter().copied());
            *m = merge;
        }
        Ok(())
    }

    /// `SafeConstructor.construct_mapping`: (key, value) pairs, keys unique as a dict's.
    fn construct_mapping(&mut self, n: usize) -> Result<Vec<(V, V)>, LoadError> {
        if matches!(self.nodes[n].kind, NK::Map(_)) {
            self.flatten_mapping(n)?;
        }
        let NK::Map(pairs) = self.nodes[n].kind.clone() else {
            return Err(yerr(format!(
                "expected a mapping node, but found {}",
                self.nodes[n].id()
            )));
        };
        let mut mapping: Vec<(V, V)> = Vec::new();
        for (kn, vn) in pairs {
            let key = self.construct_object(kn)?;
            if !self.doc.hashable(&key) {
                return Err(yerr("while constructing a mapping"));
            }
            let value = self.construct_object(vn)?;
            match mapping.iter().position(|(k, _)| self.doc.eq(k, &key)) {
                Some(i) => mapping[i].1 = value,
                None => mapping.push((key, value)),
            }
        }
        Ok(mapping)
    }

    fn fill(&mut self, n: usize, obj: usize, fill: Fill) -> Result<(), LoadError> {
        match fill {
            Fill::Seq => {
                let NK::Seq(kids) = self.nodes[n].kind.clone() else {
                    return Err(yerr(format!(
                        "expected a sequence node, but found {}",
                        self.nodes[n].id()
                    )));
                };
                let mut items = Vec::new();
                for k in kids {
                    items.push(self.construct_object(k)?);
                }
                self.doc.objs[obj] = Obj::List(items);
            }
            Fill::Map => {
                let m = self.construct_mapping(n)?;
                self.doc.objs[obj] = Obj::Dict(m);
            }
            Fill::Set => {
                let m = self.construct_mapping(n)?;
                self.doc.objs[obj] = Obj::Set(m.into_iter().map(|(k, _)| k).collect());
            }
            Fill::Omap | Fill::Pairs => {
                let ctx = if matches!(fill, Fill::Omap) {
                    "while constructing an ordered map"
                } else {
                    "while constructing pairs"
                };
                let NK::Seq(kids) = self.nodes[n].kind.clone() else {
                    return Err(yerr(ctx));
                };
                for sub in kids {
                    let NK::Map(m) = self.nodes[sub].kind.clone() else {
                        return Err(yerr(ctx));
                    };
                    if m.len() != 1 {
                        return Err(yerr(ctx));
                    }
                    let key = self.construct_object(m[0].0)?;
                    let value = self.construct_object(m[0].1)?;
                    let t = self.doc.alloc(Obj::Tuple(vec![key, value]));
                    if let Obj::List(items) = &mut self.doc.objs[obj] {
                        items.push(t);
                    }
                }
            }
        }
        Ok(())
    }
}

/// `binascii.a2b_base64(s)` (not strict): characters outside the alphabet are skipped, and a
/// pad ends the data once a quad has two characters.
fn a2b_base64(s: &[u8]) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Option<u8> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    }
    let mut out = Vec::new();
    let (mut quad_pos, mut leftchar, mut pads) = (0u8, 0u8, 0u8);
    for &c in s {
        if c == b'=' {
            if quad_pos >= 2 {
                pads += 1;
                if quad_pos + pads >= 4 {
                    return Ok(out);
                }
            }
            continue;
        }
        let Some(v) = val(c) else { continue };
        pads = 0;
        match quad_pos {
            0 => {
                quad_pos = 1;
                leftchar = v;
            }
            1 => {
                quad_pos = 2;
                out.push((leftchar << 2) | (v >> 4));
                leftchar = v & 0x0f;
            }
            2 => {
                quad_pos = 3;
                out.push((leftchar << 4) | (v >> 2));
                leftchar = v & 0x03;
            }
            _ => {
                quad_pos = 0;
                out.push((leftchar << 6) | v);
                leftchar = 0;
            }
        }
    }
    match quad_pos {
        0 => Ok(out),
        1 => Err(format!(
            "Invalid base64-encoded string: number of data characters ({}) cannot be 1 more than a multiple of 4",
            out.len() / 3 * 4 + 1
        )),
        _ => Err("Incorrect padding".into()),
    }
}
