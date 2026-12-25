//! The Python values `yaml.safe_load` and `json.loads` give, with the Python semantics the
//! context extractors rely on: truthiness, `==` and dict-key equality, `str()` / `repr()`, the
//! type names exception texts carry, and iteration (`for x in v`).
//!
//! Containers live in a [`Doc`]'s arena (`V::Obj` is an index), so a document may share them
//! (YAML aliases) or hold itself (a recursive alias), as Python's objects do.

use std::rc::Rc;

use crate::pyint::PyInt;
use tn_model::pyjson::{float_repr, repr_str};

/// A `datetime.datetime` (`tz`: the UTC offset in seconds, for an aware one).
#[derive(Clone, Debug, PartialEq)]
pub struct DateTime {
    pub y: i32,
    pub mo: u32,
    pub d: u32,
    pub h: u32,
    pub mi: u32,
    pub s: u32,
    pub us: u32,
    pub tz: Option<i64>,
}

#[derive(Clone, Debug)]
pub enum V {
    None,
    Bool(bool),
    Int(Rc<PyInt>),
    Float(f64),
    Str(Rc<str>),
    Bytes(Rc<[u8]>),
    /// `datetime.date`
    Date(i32, u32, u32),
    DateTime(Rc<DateTime>),
    /// a list, dict, set or tuple in the document's arena
    Obj(usize),
}

#[derive(Clone, Debug)]
pub enum Obj {
    List(Vec<V>),
    /// in insertion order, keys unique (Python `==`)
    Dict(Vec<(V, V)>),
    /// in insertion order (Python iterates a set in hash order: see [`Doc::iter`])
    Set(Vec<V>),
    Tuple(Vec<V>),
}

/// What reading a value as Python does cannot answer.
#[derive(Clone, Debug, PartialEq)]
pub enum PyErr {
    /// Python raises: "TypeName: message" (`internal error in <tool>: ...`)
    Crash(String),
    /// Python raises a ValueError (a tool answers "msg (hint: check the arguments)")
    Value(String),
    /// Python answers, but this port does not reproduce it (the why)
    NotPorted(String),
}

pub type PyResult<T> = Result<T, PyErr>;

pub fn crash(kind: &str, msg: impl AsRef<str>) -> PyErr {
    PyErr::Crash(format!("{kind}: {}", msg.as_ref()))
}

#[derive(Debug, Default)]
pub struct Doc {
    pub objs: Vec<Obj>,
}

impl V {
    pub fn str(s: &str) -> V {
        V::Str(Rc::from(s))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            V::Str(s) => Some(s),
            _ => None,
        }
    }
}

impl Doc {
    pub fn alloc(&mut self, o: Obj) -> V {
        self.objs.push(o);
        V::Obj(self.objs.len() - 1)
    }

    pub fn obj(&self, v: &V) -> Option<&Obj> {
        match v {
            V::Obj(i) => Some(&self.objs[*i]),
            _ => None,
        }
    }

    pub fn dict(&self, v: &V) -> Option<&[(V, V)]> {
        match self.obj(v) {
            Some(Obj::Dict(d)) => Some(d),
            _ => None,
        }
    }

    pub fn is_dict(&self, v: &V) -> bool {
        self.dict(v).is_some()
    }

    pub fn is_list(&self, v: &V) -> bool {
        matches!(self.obj(v), Some(Obj::List(_)))
    }

    /// `type(v).__name__` as exception texts spell it (`tp_name`).
    pub fn type_name(&self, v: &V) -> &'static str {
        match v {
            V::None => "NoneType",
            V::Bool(_) => "bool",
            V::Int(_) => "int",
            V::Float(_) => "float",
            V::Str(_) => "str",
            V::Bytes(_) => "bytes",
            V::Date(..) => "datetime.date",
            V::DateTime(_) => "datetime.datetime",
            V::Obj(i) => match &self.objs[*i] {
                Obj::List(_) => "list",
                Obj::Dict(_) => "dict",
                Obj::Set(_) => "set",
                Obj::Tuple(_) => "tuple",
            },
        }
    }

    /// `bool(v)`.
    pub fn truthy(&self, v: &V) -> bool {
        match v {
            V::None => false,
            V::Bool(b) => *b,
            V::Int(i) => !i.is_zero(),
            V::Float(f) => *f != 0.0,
            V::Str(s) => !s.is_empty(),
            V::Bytes(b) => !b.is_empty(),
            V::Date(..) | V::DateTime(_) => true,
            V::Obj(i) => match &self.objs[*i] {
                Obj::List(x) | Obj::Set(x) | Obj::Tuple(x) => !x.is_empty(),
                Obj::Dict(x) => !x.is_empty(),
            },
        }
    }

    /// `d.get(key)` of a dict, for a str key.
    pub fn get(&self, d: &V, key: &str) -> Option<&V> {
        self.dict(d)?
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
    }

    /// `(v or {}).<attr>(...)`: the dict's items; None (falsy) is empty; a truthy non-dict raises
    /// AttributeError.
    pub fn or_dict(&self, v: Option<&V>, attr: &str) -> PyResult<Vec<(V, V)>> {
        match v {
            Some(v) if self.truthy(v) => match self.dict(v) {
                Some(d) => Ok(d.to_vec()),
                None => Err(no_attr(self.type_name(v), attr)),
            },
            _ => Ok(vec![]),
        }
    }

    /// `(v or {}).get(key)`.
    pub fn or_dict_get(&self, v: Option<&V>, key: &str) -> PyResult<Option<V>> {
        Ok(self
            .or_dict(v, "get")?
            .into_iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v))
    }

    /// `for x in v`: a list's or tuple's items, a dict's keys, a str's characters, a bytes' ints;
    /// TypeError for what is not iterable. A set's order is its hashes' (randomized for strings):
    /// a set of two or more is not reproduced.
    pub fn iter(&self, v: &V) -> PyResult<Vec<V>> {
        match v {
            V::Str(s) => Ok(s.chars().map(|c| V::str(c.encode_utf8(&mut [0; 4]))).collect()),
            V::Bytes(b) => Ok(b
                .iter()
                .map(|x| V::Int(Rc::new(PyInt::from_i64(i64::from(*x)))))
                .collect()),
            V::Obj(i) => match &self.objs[*i] {
                Obj::List(x) | Obj::Tuple(x) => Ok(x.clone()),
                Obj::Dict(x) => Ok(x.iter().map(|(k, _)| k.clone()).collect()),
                Obj::Set(x) if x.len() < 2 => Ok(x.clone()),
                Obj::Set(_) => Err(set_order()),
            },
            _ => Err(crash(
                "TypeError",
                format!("'{}' object is not iterable", self.type_name(v)),
            )),
        }
    }

    /// `for x in (v or [])`.
    pub fn or_iter(&self, v: Option<&V>) -> PyResult<Vec<V>> {
        match v {
            Some(v) if self.truthy(v) => self.iter(v),
            _ => Ok(vec![]),
        }
    }

    /// `a == b`.
    pub fn eq(&self, a: &V, b: &V) -> bool {
        self.eq_depth(a, b, 0)
    }

    fn eq_depth(&self, a: &V, b: &V, depth: usize) -> bool {
        if depth > 200 {
            return false;
        }
        if let (Some(x), Some(y)) = (num(a), num(b)) {
            return x.eq(&y);
        }
        match (a, b) {
            (V::None, V::None) => true,
            (V::Str(x), V::Str(y)) => x == y,
            (V::Bytes(x), V::Bytes(y)) => x == y,
            (V::Date(a1, a2, a3), V::Date(b1, b2, b3)) => (a1, a2, a3) == (b1, b2, b3),
            (V::DateTime(x), V::DateTime(y)) => match (x.tz, y.tz) {
                (None, None) => x == y,
                (Some(_), Some(_)) => instant(x) == instant(y),
                _ => false,
            },
            (V::Obj(i), V::Obj(j)) => {
                if i == j {
                    return true;
                }
                match (&self.objs[*i], &self.objs[*j]) {
                    (Obj::List(x), Obj::List(y)) | (Obj::Tuple(x), Obj::Tuple(y)) => {
                        x.len() == y.len() && x.iter().zip(y).all(|(p, q)| self.eq_depth(p, q, depth + 1))
                    }
                    (Obj::Dict(x), Obj::Dict(y)) => {
                        x.len() == y.len()
                            && x.iter().all(|(k, v)| {
                                y.iter()
                                    .any(|(k2, v2)| self.eq_depth(k, k2, depth + 1) && self.eq_depth(v, v2, depth + 1))
                            })
                    }
                    (Obj::Set(x), Obj::Set(y)) => {
                        x.len() == y.len() && x.iter().all(|k| y.iter().any(|k2| self.eq_depth(k, k2, depth + 1)))
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// `isinstance(v, collections.abc.Hashable)` (a list, dict or set is not).
    pub fn hashable(&self, v: &V) -> bool {
        match self.obj(v) {
            Some(Obj::List(_) | Obj::Dict(_) | Obj::Set(_)) => false,
            Some(Obj::Tuple(x)) => x.iter().all(|e| self.hashable(e)),
            _ => true,
        }
    }

    /// `str(v)`.
    pub fn to_str(&self, v: &V) -> PyResult<String> {
        match v {
            V::Str(s) => Ok(s.to_string()),
            V::Date(y, m, d) => Ok(format!("{y:04}-{m:02}-{d:02}")),
            V::DateTime(dt) => Ok(dt_str(dt)),
            _ => self.repr(v),
        }
    }

    /// `repr(v)`.
    pub fn repr(&self, v: &V) -> PyResult<String> {
        let mut out = String::new();
        self.repr_into(v, &mut out, &mut Vec::new())?;
        Ok(out)
    }

    fn repr_into(&self, v: &V, out: &mut String, open: &mut Vec<usize>) -> PyResult<()> {
        match v {
            V::None => out.push_str("None"),
            V::Bool(true) => out.push_str("True"),
            V::Bool(false) => out.push_str("False"),
            V::Int(i) => out.push_str(&i.to_str().map_err(PyErr::Value)?),
            V::Float(f) => out.push_str(&py_float_repr(*f)),
            V::Str(s) => out.push_str(&repr_str(s)),
            V::Bytes(b) => out.push_str(&bytes_repr(b)),
            V::Date(y, m, d) => out.push_str(&format!("datetime.date({y}, {m}, {d})")),
            V::DateTime(dt) => out.push_str(&dt_repr(dt)),
            V::Obj(i) => {
                if open.len() > 200 {
                    return Err(PyErr::NotPorted("a value nested deeper than 200 levels".into()));
                }
                let (lo, hi, again) = match &self.objs[*i] {
                    Obj::List(_) => ("[", "]", "[...]"),
                    Obj::Dict(_) => ("{", "}", "{...}"),
                    Obj::Set(x) if x.is_empty() => {
                        out.push_str("set()");
                        return Ok(());
                    }
                    Obj::Set(x) if x.len() > 1 => return Err(set_order()),
                    Obj::Set(_) => ("{", "}", "{...}"),
                    Obj::Tuple(_) => ("(", ")", "(...)"),
                };
                if open.contains(i) {
                    out.push_str(again);
                    return Ok(());
                }
                open.push(*i);
                out.push_str(lo);
                match &self.objs[*i] {
                    Obj::List(x) | Obj::Set(x) | Obj::Tuple(x) => {
                        for (n, e) in x.iter().enumerate() {
                            if n > 0 {
                                out.push_str(", ");
                            }
                            self.repr_into(e, out, open)?;
                        }
                        if matches!(&self.objs[*i], Obj::Tuple(t) if t.len() == 1) {
                            out.push(',');
                        }
                    }
                    Obj::Dict(x) => {
                        for (n, (k, e)) in x.iter().enumerate() {
                            if n > 0 {
                                out.push_str(", ");
                            }
                            self.repr_into(k, out, open)?;
                            out.push_str(": ");
                            self.repr_into(e, out, open)?;
                        }
                    }
                }
                out.push_str(hi);
                open.pop();
            }
        }
        Ok(())
    }
}

pub fn set_order() -> PyErr {
    PyErr::NotPorted("a YAML !!set of two or more items, which Python orders by hash".into())
}

pub fn no_attr(type_name: &str, attr: &str) -> PyErr {
    crash(
        "AttributeError",
        format!("'{type_name}' object has no attribute '{attr}'"),
    )
}

/// A number for `==` (bool is 0/1): an int exactly, or a float.
#[derive(PartialEq)]
enum Num {
    Int(PyInt),
    Float(f64),
}

impl Num {
    fn eq(&self, o: &Num) -> bool {
        match (self, o) {
            (Num::Int(a), Num::Int(b)) => a == b,
            (Num::Float(a), Num::Float(b)) => a == b,
            (Num::Int(i), Num::Float(f)) | (Num::Float(f), Num::Int(i)) => {
                // exact: a float equals an int only when integral and the same value
                f.is_finite() && f.fract() == 0.0 && i.to_f64() == Some(*f) && {
                    let back = crate::pyint::int_from_str(&format!("{f:.0}"), 10);
                    back.is_ok_and(|b| &b == i)
                }
            }
        }
    }
}

fn num(v: &V) -> Option<Num> {
    match v {
        V::Bool(b) => Some(Num::Int(PyInt::from_i64(i64::from(*b)))),
        V::Int(i) => Some(Num::Int((**i).clone())),
        V::Float(f) => Some(Num::Float(*f)),
        _ => None,
    }
}

fn instant(d: &DateTime) -> (i64, u32) {
    let days = days_from_civil(d.y, d.mo, d.d);
    let secs = days * 86_400 + i64::from(d.h) * 3600 + i64::from(d.mi) * 60 + i64::from(d.s) - d.tz.unwrap_or(0);
    (secs, d.us)
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe
}

/// `repr(float)`.
pub fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        "nan".into()
    } else if f.is_infinite() {
        if f > 0.0 { "inf".into() } else { "-inf".into() }
    } else {
        float_repr(f)
    }
}

/// `repr(bytes)`.
pub fn bytes_repr(b: &[u8]) -> String {
    let quote = if b.contains(&b'\'') && !b.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from("b");
    out.push(quote);
    for &c in b {
        match c {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            c if c as char == quote => {
                out.push('\\');
                out.push(quote);
            }
            0x20..=0x7e => out.push(c as char),
            c => out.push_str(&format!("\\x{c:02x}")),
        }
    }
    out.push(quote);
    out
}

/// `timedelta(seconds=s)`'s repr (`datetime.timedelta(days=-1, seconds=66600)`).
pub fn timedelta_repr(secs: i64) -> String {
    let (days, s) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let mut parts = Vec::new();
    if days != 0 {
        parts.push(format!("days={days}"));
    }
    if s != 0 {
        parts.push(format!("seconds={s}"));
    }
    if parts.is_empty() {
        return "datetime.timedelta(0)".into();
    }
    format!("datetime.timedelta({})", parts.join(", "))
}

fn offset_str(secs: i64) -> String {
    let sign = if secs < 0 { '-' } else { '+' };
    let a = secs.abs();
    let (h, m, s) = (a / 3600, (a % 3600) / 60, a % 60);
    if s != 0 {
        format!("{sign}{h:02}:{m:02}:{s:02}")
    } else {
        format!("{sign}{h:02}:{m:02}")
    }
}

fn dt_str(d: &DateTime) -> String {
    let mut s = format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", d.y, d.mo, d.d, d.h, d.mi, d.s);
    if d.us != 0 {
        s.push_str(&format!(".{:06}", d.us));
    }
    if let Some(tz) = d.tz {
        s.push_str(&offset_str(tz));
    }
    s
}

fn dt_repr(d: &DateTime) -> String {
    let mut s = format!("datetime.datetime({}, {}, {}, {}, {}", d.y, d.mo, d.d, d.h, d.mi);
    if d.s != 0 || d.us != 0 {
        s.push_str(&format!(", {}", d.s));
    }
    if d.us != 0 {
        s.push_str(&format!(", {}", d.us));
    }
    match d.tz {
        None => {}
        Some(0) => s.push_str(", tzinfo=datetime.timezone.utc"),
        Some(tz) => s.push_str(&format!(", tzinfo=datetime.timezone({})", timedelta_repr(tz))),
    }
    s.push(')');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reprs_are_pythons() {
        let mut doc = Doc::default();
        let inner = doc.alloc(Obj::List(vec![V::Float(1e16), V::Float(f64::NAN), V::None]));
        let t = doc.alloc(Obj::Tuple(vec![V::str("a")]));
        let d = doc.alloc(Obj::Dict(vec![
            (V::str("k"), inner),
            (V::Bool(true), V::Bytes(Rc::from(&b"\x00'a"[..]))),
            (V::Int(Rc::new(PyInt::from_i64(-3))), t),
            (V::Date(2001, 2, 3), V::str("it's")),
        ]));
        assert_eq!(
            doc.repr(&d).unwrap(),
            "{'k': [1e+16, nan, None], True: b\"\\x00'a\", -3: ('a',), datetime.date(2001, 2, 3): \"it's\"}"
        );
        let dt = DateTime {
            y: 2001,
            mo: 1,
            d: 1,
            h: 1,
            mi: 2,
            s: 0,
            us: 0,
            tz: Some(-19_800),
        };
        assert_eq!(
            dt_repr(&dt),
            "datetime.datetime(2001, 1, 1, 1, 2, tzinfo=datetime.timezone(datetime.timedelta(days=-1, seconds=66600)))"
        );
        assert_eq!(dt_str(&dt), "2001-01-01 01:02:00-05:30");
        let l = doc.alloc(Obj::List(vec![]));
        if let V::Obj(i) = l {
            doc.objs[i] = Obj::List(vec![l.clone()]);
        }
        assert_eq!(doc.repr(&l).unwrap(), "[[...]]");
        assert!(doc.eq(&V::Bool(true), &V::Float(1.0)));
        assert!(!doc.eq(&V::str("1"), &V::Float(1.0)));
    }
}
