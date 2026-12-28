//! The datasets a workspace uses (`dataset_refs(dataset, by)` in its file; design section 7).
//!
//! Written in the same transaction as the row that names them: a panel (its spec and datasets),
//! an object (its data), an event (its object and payload). `by` is the row's id (an event:
//! `event:<seq>`). Dataset ids are recognised by their strict form (`tn_model::ids`), so no
//! other string can pass for one. The dataset GC ([`crate::datasets::gc`]) keeps every dataset
//! some workspace references, plus the ones a call in flight pins ([`crate::pins`]).

use rusqlite::{Connection, params};
use serde_json::Value;
use tn_model::ids::{Kind, is_id};

use crate::error::Result;

fn walk<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) if is_id(Kind::Dataset, s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
        Value::Object(o) => o.values().for_each(|x| walk(x, out)),
        _ => {}
    }
}

/// The dataset ids anywhere in `v`.
pub fn datasets_in(v: &Value) -> Vec<&str> {
    let mut out = Vec::new();
    walk(v, &mut out);
    out
}

/// Record that `by` uses every dataset named in `v` (`con` is on a workspace's file).
pub fn record(con: &Connection, by: &str, v: &Value) -> Result<()> {
    let found = datasets_in(v);
    if found.is_empty() {
        return Ok(());
    }
    let mut st = con.prepare_cached("INSERT OR IGNORE INTO main.dataset_refs (dataset, by) VALUES (?1, ?2)")?;
    for d in found {
        st.execute(params![d, by])?;
    }
    Ok(())
}

/// `by` now uses exactly the datasets named in `v` (an update of its row).
pub fn replace(con: &Connection, by: &str, v: &Value) -> Result<()> {
    con.execute("DELETE FROM main.dataset_refs WHERE by = ?1", [by])?;
    record(con, by, v)
}

/// Every dataset this workspace references.
pub fn referenced(con: &Connection) -> Result<Vec<String>> {
    let mut st = con.prepare("SELECT DISTINCT dataset FROM main.dataset_refs")?;
    let out = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_strict_dataset_ids_count() {
        let v = json!({"a": "d_01jh8k3m9q2rtxab", "b": ["dx", "d_short", {"c": "d_01jh8k3m9q2rtxac"}], "p": "p_01jh8k3m9q2rtxab"});
        let mut got = datasets_in(&v);
        got.sort();
        assert_eq!(got, vec!["d_01jh8k3m9q2rtxab", "d_01jh8k3m9q2rtxac"]);
    }
}
