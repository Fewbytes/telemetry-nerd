//! Fixture helpers: the Python generators (`enc`) write non-finite floats as "NaN" /
//! "Infinity" / "-Infinity" and results as {"ok": value} or {"err": "Class: message"}.
#![allow(dead_code)]

use serde_json::{Value, json};
use tn_model::ValueError;

pub fn load(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&path).expect("fixture")).expect("json")
}

pub fn f(v: f64) -> Value {
    if v.is_nan() {
        json!("NaN")
    } else if v.is_infinite() {
        json!(if v > 0.0 { "Infinity" } else { "-Infinity" })
    } else {
        json!(v)
    }
}

pub fn of(v: Option<f64>) -> Value {
    v.map_or(Value::Null, f)
}

pub fn num(v: &Value) -> f64 {
    match v {
        Value::String(s) if s == "NaN" => f64::NAN,
        Value::String(s) if s == "Infinity" => f64::INFINITY,
        Value::String(s) if s == "-Infinity" => f64::NEG_INFINITY,
        other => other.as_f64().expect("number"),
    }
}

pub fn onum(v: &Value) -> Option<f64> {
    if v.is_null() { None } else { Some(num(v)) }
}

pub fn ok(v: Value) -> Value {
    json!({ "ok": v })
}

pub fn res<T>(r: Result<T, ValueError>, conv: impl FnOnce(T) -> Value) -> Value {
    match r {
        Ok(v) => json!({ "ok": conv(v) }),
        Err(e) => json!({ "err": format!("ValueError: {}", e.0) }),
    }
}

/// Float-exact equality of two JSON values (numbers compared as f64 bits; ints == floats only
/// when Python wrote the same kind).
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.is_f64() != y.is_f64() {
                return false;
            }
            x.as_f64().map(f64::to_bits) == y.as_f64().map(f64::to_bits) || x == y
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

#[track_caller]
pub fn check(what: &str, input: &Value, got: &Value, want: &Value, failures: &mut Vec<String>) {
    if !same(got, want) {
        failures.push(format!("{what} {input}\n  got  {got}\n  want {want}"));
    }
}

#[track_caller]
pub fn finish(failures: Vec<String>) {
    if !failures.is_empty() {
        let n = failures.len();
        let shown: Vec<String> = failures.into_iter().take(25).collect();
        panic!("{n} mismatches:\n{}", shown.join("\n"));
    }
}
