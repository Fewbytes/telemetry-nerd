//! Object ids made comparable: the snapshots the parity tests hold were recorded with counter
//! ids (`g1`, `cp2`); the daemon mints `<kind>_<16 base32>` ids now. Both forms become
//! `<kind#n>`, numbered per kind by first appearance, so two answers that differ only in the
//! ids they carry compare equal (and a reference to the wrong object still differs).
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

static ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(pg|ls|cp|w|p|d|h|f|a|g|t|m|c|n)(?:_[0-9a-hjkmnp-tv-z]{16}|\d+)\b").unwrap());

#[derive(Default)]
pub struct Ids(HashMap<String, HashMap<String, usize>>);

impl Ids {
    pub fn text(&mut self, s: &str) -> String {
        ID.replace_all(s, |c: &regex::Captures| {
            let kind = self.0.entry(c[1].to_string()).or_default();
            let n = kind.len() + 1;
            let n = *kind.entry(c[0].to_string()).or_insert(n);
            format!("<{}#{n}>", &c[1])
        })
        .into_owned()
    }

    pub fn value(&mut self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.text(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.value(x)).collect()),
            Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (self.text(k), self.value(x))).collect()),
            other => other.clone(),
        }
    }
}

/// `s` with its ids numbered from scratch.
pub fn text(s: &str) -> String {
    Ids::default().text(s)
}

pub fn value(v: &Value) -> Value {
    Ids::default().value(v)
}
