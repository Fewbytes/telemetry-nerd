//! Object ids made comparable: the snapshots the parity tests hold were recorded with counter
//! ids (`g1`, `cp2`); the daemon mints `<kind>_<16 base32>` ids now. Both forms become
//! `<kind#n>`, numbered per kind by first appearance, so two answers that differ only in the
//! ids they carry compare equal (and a reference to the wrong object still differs). The
//! `workspace_id` (and `workspace`) every scoped answer carries since the scoping design (R6)
//! is dropped first: the snapshots predate it.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

static ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(pg|ls|cp|w|p|d|h|f|a|g|t|m|c|n)(?:_[0-9a-hjkmnp-tv-z]{16}|\d+)\b").unwrap());

static STAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#",\s*"workspace_id":\s*"w_[0-9a-hjkmnp-tv-z]{16}"|,\s*"workspace":\s*\{"id":\s*"w_[0-9a-hjkmnp-tv-z]{16}",\s*"title":\s*"[^"]*"\}"#).unwrap()
});

#[derive(Default)]
pub struct Ids(HashMap<String, HashMap<String, usize>>);

impl Ids {
    pub fn text(&mut self, s: &str) -> String {
        let s = STAMP.replace_all(s, "");
        ID.replace_all(&s, |c: &regex::Captures| {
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

/// `s` without the workspace stamp of R6.
pub fn unstamp(s: &str) -> String {
    STAMP.replace_all(s, "").into_owned()
}

/// `s` with its ids numbered from scratch.
pub fn text(s: &str) -> String {
    Ids::default().text(s)
}

pub fn value(v: &Value) -> Value {
    Ids::default().value(v)
}
