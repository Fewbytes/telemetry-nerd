//! Python semantics the catalog relies on: `==` between `json.loads` values, `json.dumps` with
//! `sort_keys=True` (the resolver's last tiebreak), `repr` of values in messages.

use serde_json::{Map, Value};

pub use tn_model::pyjson::{dumps, dumps_compact, py_repr, py_str, repr_str};

/// A JSON number (or bool, which Python compares as 0/1) as f64 for `==`.
fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Python `a == b` for the values `json.loads` gives (1 == 1.0 == True; dicts ignore order).
pub fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(p), Some(q)) => p == q,
            _ => match (x.as_u64(), y.as_u64()) {
                (Some(p), Some(q)) => p == q,
                _ => x.as_f64() == y.as_f64(),
            },
        },
        _ => match (num(a), num(b)) {
            (Some(p), Some(q)) => p == q,
            _ => false,
        },
    }
}

/// `v` with every object's keys sorted (recursively).
pub fn sort_keys(v: &Value) -> Value {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            let mut m = Map::new();
            for k in keys {
                m.insert(k.clone(), sort_keys(&o[k]));
            }
            Value::Object(m)
        }
        Value::Array(a) => Value::Array(a.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

/// `json.dumps(v, sort_keys=True)`.
pub fn dumps_sorted(v: &Value) -> String {
    dumps(&sort_keys(v))
}

/// `repr(sorted(xs))` of strings: `['a', 'b']`.
pub fn repr_sorted<S: AsRef<str>>(xs: impl IntoIterator<Item = S>) -> String {
    let mut v: Vec<String> = xs.into_iter().map(|s| s.as_ref().to_string()).collect();
    v.sort();
    repr_list(&v)
}

/// `repr(list_of_str)`.
pub fn repr_list<S: AsRef<str>>(xs: &[S]) -> String {
    format!(
        "[{}]",
        xs.iter().map(|s| repr_str(s.as_ref())).collect::<Vec<_>>().join(", ")
    )
}

/// Python `isinstance(v, int | float) and not isinstance(v, bool)`: a JSON number.
pub fn is_number(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Number(_)))
}

/// `-(-a // b)`: ceil division of non-negative integers.
pub fn ceil_div(a: i64, b: i64) -> i64 {
    -((-a).div_euclid(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn equality_is_pythons() {
        assert!(py_eq(&json!(1), &json!(1.0)));
        assert!(py_eq(&json!(true), &json!(1)));
        assert!(py_eq(&json!({"a": 1, "b": [2]}), &json!({"b": [2.0], "a": 1})));
        assert!(!py_eq(&json!("1"), &json!(1)));
        assert!(!py_eq(&json!(null), &json!(0)));
        assert_eq!(
            dumps_sorted(&json!({"b": 1, "a": {"d": 2, "c": "≥0"}})),
            r#"{"a": {"c": "\u22650", "d": 2}, "b": 1}"#
        );
        assert_eq!(
            repr_sorted(["none", "≥0", "[0,1]", "[0,100]"]),
            "['[0,100]', '[0,1]', 'none', '≥0']"
        );
    }
}
