//! The slice of pydantic v2's lax (Python-mode) validation the chart models need: what a
//! `model_validate` of a `json.loads` value accepts, coerces and refuses, and its error `loc`,
//! `type` and `msg` (the texts `mcp.server._issues` and the API's `issues` show).
//!
//! Not reproduced: `input_value`/`input_type`, integers beyond i64 (Python accepts any size),
//! and non-finite floats in a dump (`serde_json` cannot hold NaN/inf: they dump as `null`).

use std::fmt;

use serde_json::{Map, Value};

/// One step of an error location: a field/dict key or a list index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Loc {
    Key(String),
    Index(usize),
}

impl fmt::Display for Loc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Loc::Key(k) => f.write_str(k),
            Loc::Index(i) => write!(f, "{i}"),
        }
    }
}

/// One entry of pydantic's `ValidationError.errors()`.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrorDetail {
    pub loc: Vec<Loc>,
    /// pydantic's error `type` (`missing`, `literal_error`, `value_error`, ...)
    pub kind: &'static str,
    pub msg: String,
}

/// pydantic's `ValidationError`: `title` is the model validated.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidationError {
    pub title: String,
    pub errors: Vec<ErrorDetail>,
}

impl ValidationError {
    /// `mcp.server._issues(e)`: `loc: msg` joined by `; ` (`<root>` for an empty loc).
    pub fn issues(&self) -> String {
        self.errors
            .iter()
            .map(|e| {
                let loc = e
                    .loc
                    .iter()
                    .map(|l| l.to_string())
                    .collect::<Vec<_>>()
                    .join(".");
                format!(
                    "{}: {}",
                    if loc.is_empty() { "<root>" } else { &loc },
                    e.msg
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// The API's `issues` list: `[{"loc": [...], "msg": ...}]`.
    pub fn issues_json(&self) -> Value {
        Value::Array(
            self.errors
                .iter()
                .map(|e| {
                    let loc = e
                        .loc
                        .iter()
                        .map(|l| match l {
                            Loc::Key(k) => Value::String(k.clone()),
                            Loc::Index(i) => Value::from(*i),
                        })
                        .collect();
                    let mut m = Map::new();
                    m.insert("loc".into(), Value::Array(loc));
                    m.insert("msg".into(), Value::String(e.msg.clone()));
                    Value::Object(m)
                })
                .collect(),
        )
    }
}

impl fmt::Display for ValidationError {
    /// The first line of pydantic's `str(e)`, then the issues.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.errors.len();
        write!(
            f,
            "{n} validation error{} for {}: {}",
            if n == 1 { "" } else { "s" },
            self.title,
            self.issues()
        )
    }
}

impl std::error::Error for ValidationError {}

/// Accumulates errors at the current location while a model is validated.
#[derive(Default)]
pub struct Cx {
    pub errors: Vec<ErrorDetail>,
    path: Vec<Loc>,
}

impl Cx {
    pub fn err(&mut self, kind: &'static str, msg: impl Into<String>) {
        self.errors.push(ErrorDetail {
            loc: self.path.clone(),
            kind,
            msg: msg.into(),
        });
    }

    pub fn at<T>(&mut self, loc: Loc, f: impl FnOnce(&mut Cx) -> Option<T>) -> Option<T> {
        self.path.push(loc);
        let r = f(self);
        self.path.pop();
        r
    }

    pub fn key<T>(&mut self, k: &str, f: impl FnOnce(&mut Cx) -> Option<T>) -> Option<T> {
        self.at(Loc::Key(k.to_string()), f)
    }

    pub fn n_errors(&self) -> usize {
        self.errors.len()
    }
}

/// Runs a model validator at the root: `Ok` when no error was recorded.
pub fn run<T>(title: &str, f: impl FnOnce(&mut Cx) -> Option<T>) -> Result<T, ValidationError> {
    let mut cx = Cx::default();
    let r = f(&mut cx);
    match r {
        Some(v) if cx.errors.is_empty() => Ok(v),
        _ => Err(ValidationError {
            title: title.to_string(),
            errors: cx.errors,
        }),
    }
}

/// The input as a model's dict, or `model_type`.
pub fn model<'a>(cx: &mut Cx, v: &'a Value, name: &str) -> Option<&'a Map<String, Value>> {
    match v {
        Value::Object(m) => Some(m),
        _ => {
            cx.err(
                "model_type",
                format!("Input should be a valid dictionary or instance of {name}"),
            );
            None
        }
    }
}

/// A required field.
pub fn req<T>(
    cx: &mut Cx,
    m: &Map<String, Value>,
    k: &str,
    f: impl FnOnce(&mut Cx, &Value) -> Option<T>,
) -> Option<T> {
    match m.get(k) {
        None => cx.key(k, |cx| {
            cx.err("missing", "Field required");
            None
        }),
        Some(v) => cx.key(k, |cx| f(cx, v)),
    }
}

/// A field with a default.
pub fn opt<T>(
    cx: &mut Cx,
    m: &Map<String, Value>,
    k: &str,
    default: impl FnOnce() -> T,
    f: impl FnOnce(&mut Cx, &Value) -> Option<T>,
) -> Option<T> {
    match m.get(k) {
        None => Some(default()),
        Some(v) => cx.key(k, |cx| f(cx, v)),
    }
}

/// `extra="forbid"`: every key that is not a field.
pub fn forbid_extra(cx: &mut Cx, m: &Map<String, Value>, fields: &[&str]) {
    for k in m.keys() {
        if !fields.contains(&k.as_str()) {
            cx.key(k, |cx| {
                cx.err("extra_forbidden", "Extra inputs are not permitted");
                None::<()>
            });
        }
    }
}

/// Python's `str.strip()` whitespace.
pub fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

pub fn string(cx: &mut Cx, v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        _ => {
            cx.err("string_type", "Input should be a valid string");
            None
        }
    }
}

/// `str_strip_whitespace=True` plus `min_length`/`max_length` (in characters).
pub fn string_len(
    cx: &mut Cx,
    v: &Value,
    strip: bool,
    min: Option<usize>,
    max: Option<usize>,
) -> Option<String> {
    let s = string(cx, v)?;
    let s = if strip { py_strip(&s).to_string() } else { s };
    let n = s.chars().count();
    if let Some(lo) = min
        && n < lo
    {
        cx.err(
            "string_too_short",
            format!(
                "String should have at least {lo} character{}",
                if lo == 1 { "" } else { "s" }
            ),
        );
        return None;
    }
    if let Some(hi) = max
        && n > hi
    {
        cx.err(
            "string_too_long",
            format!(
                "String should have at most {hi} character{}",
                if hi == 1 { "" } else { "s" }
            ),
        );
        return None;
    }
    Some(s)
}

fn digits_ok(s: &str) -> bool {
    // digits with single underscores between them (Python's int()/float() spelling)
    !s.is_empty()
        && !s.starts_with('_')
        && !s.ends_with('_')
        && !s.contains("__")
        && s.chars().all(|c| c.is_ascii_digit() || c == '_')
}

/// A float string as pydantic parses it: stripped; underscores anywhere but first, last or
/// doubled are dropped; then Python's float grammar (with inf/infinity/nan).
pub fn parse_float_str(s: &str) -> Option<f64> {
    let t = py_strip(s);
    if t.starts_with('_') || t.ends_with('_') || t.contains("__") {
        return None;
    }
    let t: String = t.chars().filter(|c| *c != '_').collect();
    let (sign, body) = match t.strip_prefix('-') {
        Some(b) => (-1.0, b),
        None => (1.0, t.strip_prefix('+').unwrap_or(&t)),
    };
    let low = body.to_ascii_lowercase();
    if low == "inf" || low == "infinity" {
        return Some(sign * f64::INFINITY);
    }
    if low == "nan" {
        return Some(f64::NAN);
    }
    let (mant, exp) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let (int, frac) = match mant.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (mant, None),
    };
    let all_digits = |x: &str| x.chars().all(|c| c.is_ascii_digit());
    let has_digit = !int.is_empty() || frac.is_some_and(|f| !f.is_empty());
    let exp_ok = exp.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && all_digits(e)
    });
    if !(all_digits(int) && frac.is_none_or(all_digits) && has_digit && exp_ok) {
        return None;
    }
    body.parse::<f64>().ok().map(|x| sign * x)
}

pub fn float(cx: &mut Cx, v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(x) => Some(x),
            None => {
                cx.err("float_type", "Input should be a valid number");
                None
            }
        },
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => match parse_float_str(s) {
            Some(x) => Some(x),
            None => {
                cx.err(
                    "float_parsing",
                    "Input should be a valid number, unable to parse string as a number",
                );
                None
            }
        },
        _ => {
            cx.err("float_type", "Input should be a valid number");
            None
        }
    }
}

/// `Field(allow_inf_nan=False)`.
pub fn finite_float(cx: &mut Cx, v: &Value) -> Option<f64> {
    let x = float(cx, v)?;
    if !x.is_finite() {
        cx.err("finite_number", "Input should be a finite number");
        return None;
    }
    Some(x)
}

pub fn int(cx: &mut Cx, v: &Value) -> Option<i64> {
    let parsing = |cx: &mut Cx| {
        cx.err(
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        );
        None
    };
    let size = |cx: &mut Cx| {
        cx.err(
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size",
        );
        None
    };
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return Some(i);
            }
            if n.is_u64() {
                return size(cx); // Python takes any size; i64 is the Rust bound
            }
            let x = n.as_f64().unwrap_or(f64::NAN);
            if !x.is_finite() {
                cx.err("finite_number", "Input should be a finite number");
                None
            } else if x.fract() != 0.0 {
                cx.err(
                    "int_from_float",
                    "Input should be a valid integer, got a number with a fractional part",
                );
                None
            } else if x.abs() >= 9.223_372_036_854_776e18 {
                size(cx)
            } else {
                Some(x as i64)
            }
        }
        Value::Bool(b) => Some(*b as i64),
        Value::String(s) => {
            let t = py_strip(s);
            let body = t.strip_prefix(['+', '-']).unwrap_or(t);
            let (whole, frac) = match body.split_once('.') {
                Some((a, b)) => (a, Some(b)),
                None => (body, None),
            };
            if !digits_ok(whole)
                || frac.is_some_and(|f| f.is_empty() || !f.chars().all(|c| c == '0'))
            {
                return parsing(cx);
            }
            let clean: String = whole.chars().filter(|c| *c != '_').collect();
            let neg = t.starts_with('-');
            match format!("{}{clean}", if neg { "-" } else { "" }).parse::<i64>() {
                Ok(i) => Some(i),
                Err(_) => size(cx),
            }
        }
        _ => {
            cx.err("int_type", "Input should be a valid integer");
            None
        }
    }
}

pub fn boolean(cx: &mut Cx, v: &Value) -> Option<bool> {
    let parsing = |cx: &mut Cx| {
        cx.err(
            "bool_parsing",
            "Input should be a valid boolean, unable to interpret input",
        );
        None
    };
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return match i {
                    0 => Some(false),
                    1 => Some(true),
                    _ => parsing(cx),
                };
            }
            match n.as_f64() {
                Some(0.0) => Some(false),
                Some(1.0) => Some(true),
                _ => {
                    cx.err("bool_type", "Input should be a valid boolean");
                    None
                }
            }
        }
        Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
            _ => parsing(cx),
        },
        _ => {
            cx.err("bool_type", "Input should be a valid boolean");
            None
        }
    }
}

/// `Literal["a", "b", ...]` of strings: exact match only (never stripped).
pub fn literal(cx: &mut Cx, v: &Value, choices: &[&'static str]) -> Option<&'static str> {
    if let Value::String(s) = v
        && let Some(c) = choices.iter().find(|c| **c == s.as_str())
    {
        return Some(c);
    }
    cx.err(
        "literal_error",
        format!("Input should be {}", expected(choices)),
    );
    None
}

/// `'a', 'b' or 'c'` (pydantic's literal_error expectation).
pub fn expected(choices: &[&str]) -> String {
    let q: Vec<String> = choices.iter().map(|c| format!("'{c}'")).collect();
    match q.len() {
        0 => String::new(),
        1 => q[0].clone(),
        n => format!("{} or {}", q[..n - 1].join(", "), q[n - 1]),
    }
}

/// `X | None`.
pub fn nullable<T>(
    cx: &mut Cx,
    v: &Value,
    f: impl FnOnce(&mut Cx, &Value) -> Option<T>,
) -> Option<Option<T>> {
    match v {
        Value::Null => Some(None),
        _ => f(cx, v).map(Some),
    }
}

/// `list[X]` with optional `min_length`/`max_length` (checked after the items).
pub fn list<T>(
    cx: &mut Cx,
    v: &Value,
    min: Option<usize>,
    max: Option<usize>,
    mut f: impl FnMut(&mut Cx, &Value) -> Option<T>,
) -> Option<Vec<T>> {
    let Value::Array(a) = v else {
        cx.err("list_type", "Input should be a valid list");
        return None;
    };
    let before = cx.n_errors();
    let mut out = Vec::with_capacity(a.len());
    for (i, x) in a.iter().enumerate() {
        if let Some(y) = cx.at(Loc::Index(i), |cx| f(cx, x)) {
            out.push(y);
        }
    }
    if cx.n_errors() > before {
        return None;
    }
    let item = |n: usize| if n == 1 { "item" } else { "items" };
    if let Some(lo) = min
        && out.len() < lo
    {
        cx.err(
            "too_short",
            format!(
                "List should have at least {lo} {} after validation, not {}",
                item(lo),
                out.len()
            ),
        );
        return None;
    }
    if let Some(hi) = max
        && out.len() > hi
    {
        cx.err(
            "too_long",
            format!(
                "List should have at most {hi} {} after validation, not {}",
                item(hi),
                out.len()
            ),
        );
        return None;
    }
    Some(out)
}

/// `dict[str, X]`, in the input's key order.
pub fn dict<T>(
    cx: &mut Cx,
    v: &Value,
    mut f: impl FnMut(&mut Cx, &Value) -> Option<T>,
) -> Option<Vec<(String, T)>> {
    let Value::Object(m) = v else {
        cx.err("dict_type", "Input should be a valid dictionary");
        return None;
    };
    let before = cx.n_errors();
    let mut out = Vec::with_capacity(m.len());
    for (k, x) in m {
        if let Some(y) = cx.key(k, |cx| f(cx, x)) {
            out.push((k.clone(), y));
        }
    }
    (cx.n_errors() == before).then_some(out)
}

/// A bare `dict` field: any JSON object, kept as given.
pub fn any_dict(cx: &mut Cx, v: &Value) -> Option<Map<String, Value>> {
    match v {
        Value::Object(m) => Some(m.clone()),
        _ => {
            cx.err("dict_type", "Input should be a valid dictionary");
            None
        }
    }
}

/// `tuple[float, float]`.
pub fn float_pair(cx: &mut Cx, v: &Value) -> Option<(f64, f64)> {
    let Value::Array(a) = v else {
        cx.err("tuple_type", "Input should be a valid tuple");
        return None;
    };
    let before = cx.n_errors();
    let mut xs = [0.0; 2];
    for (i, slot) in xs.iter_mut().enumerate() {
        match a.get(i) {
            Some(x) => {
                if let Some(y) = cx.at(Loc::Index(i), |cx| float(cx, x)) {
                    *slot = y;
                }
            }
            None => {
                cx.at(Loc::Index(i), |cx| {
                    cx.err("missing", "Field required");
                    None::<()>
                });
            }
        }
    }
    if a.len() > 2 {
        cx.err(
            "too_long",
            format!(
                "Tuple should have at most 2 items after validation, not {}",
                a.len()
            ),
        );
    }
    (cx.n_errors() == before).then_some((xs[0], xs[1]))
}

/// A float as `model_dump` gives it (non-finite values cannot live in a `serde_json::Value`).
pub fn fv(x: f64) -> Value {
    serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number)
}

pub fn ofv(x: Option<f64>) -> Value {
    x.map_or(Value::Null, fv)
}

pub fn osv(x: &Option<String>) -> Value {
    x.as_ref().map_or(Value::Null, |s| Value::String(s.clone()))
}

pub fn oiv(x: Option<i64>) -> Value {
    x.map_or(Value::Null, Value::from)
}

/// `model_dump(exclude_none=True)`: drops `None` members of every dict, at any depth.
pub fn exclude_none(v: Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.into_iter()
                .filter(|(_, x)| !x.is_null())
                .map(|(k, x)| (k, exclude_none(x)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.into_iter().map(exclude_none).collect()),
        other => other,
    }
}

/// A string-valued `Literal` as a Rust enum: `as_str`, `parse`, `ALL`.
#[macro_export]
macro_rules! lit_enum {
    ($(#[$m:meta])* $name:ident { $($var:ident = $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name { $($var),+ }
        impl $name {
            pub const ALL: &'static [&'static str] = &[$($s),+];
            pub fn as_str(self) -> &'static str {
                match self { $($name::$var => $s),+ }
            }
            pub fn parse(s: &str) -> Option<$name> {
                match s { $($s => Some($name::$var),)+ _ => None }
            }
            #[allow(dead_code)]
            pub(crate) fn validate(cx: &mut $crate::pyd::Cx, v: &serde_json::Value) -> Option<$name> {
                $crate::pyd::literal(cx, v, Self::ALL).and_then($name::parse)
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
        impl From<$name> for serde_json::Value {
            fn from(x: $name) -> serde_json::Value { serde_json::Value::String(x.as_str().into()) }
        }
    };
}

/// `Serialize` as `model_dump()`, `Deserialize` as `model_validate` (lax, pydantic's errors).
#[macro_export]
macro_rules! serde_via_model {
    ($t:ty) => {
        impl serde::Serialize for $t {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                serde::Serialize::serialize(&self.model_dump(), s)
            }
        }
        impl<'de> serde::Deserialize<'de> for $t {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let v = <serde_json::Value as serde::Deserialize>::deserialize(d)?;
                <$t>::model_validate(&v).map_err(serde::de::Error::custom)
            }
        }
    };
}
