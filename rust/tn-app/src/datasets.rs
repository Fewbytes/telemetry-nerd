//! Immutable datasets in DuckDB (`series.duckdb`; port of the parts of `datasets/store.py` the
//! P3 slice uses): metadata, lineage, delete. Every call runs on the calling thread's own DuckDB
//! connection (tn-store).

use std::collections::HashMap;

use serde_json::Value;

use crate::app::App;
use crate::error::{AppError, Result};

pub use crate::duck_schema::SCHEMA;

/// Create or migrate the schema, in one transaction.
pub fn setup(con: &duckdb::Connection) -> anyhow::Result<()> {
    con.execute_batch("BEGIN")?;
    for s in SCHEMA {
        if let Err(e) = con.execute_batch(s) {
            let _ = con.execute_batch("ROLLBACK");
            return Err(e.into());
        }
    }
    con.execute_batch("COMMIT")?;
    Ok(())
}

fn table_id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Every dataset id -> its parents.
pub fn lineage(app: &App) -> Result<HashMap<String, Vec<String>>> {
    app.duck.with(|con| {
        let mut st = con.prepare("SELECT id, meta FROM datasets")?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>(
            rows.into_iter()
                .map(|(id, meta)| {
                    let parents = serde_json::from_str::<Value>(&meta)
                        .ok()
                        .and_then(|m| m.get("parents").and_then(Value::as_array).cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|p| p.as_str().map(String::from))
                        .collect();
                    (id, parents)
                })
                .collect(),
        )
    })
}

pub fn meta(app: &App, id: &str) -> Result<Value> {
    app.duck.with(|con| {
        let mut st = con.prepare("SELECT meta FROM datasets WHERE id = ?")?;
        let mut rows = st.query([id])?;
        match rows.next()? {
            Some(r) => Ok(serde_json::from_str(&r.get::<_, String>(0)?)?),
            None => Err(AppError::not_found(format!("dataset {id} not found"))),
        }
    })
}

/// Remove `ids` and their rows, values and statistics in one transaction; returns how many
/// datasets were removed (an id already gone is skipped).
pub fn delete_many(app: &App, ids: &[String]) -> Result<i64> {
    let mut ids: Vec<String> = ids.to_vec();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Ok(0);
    }
    app.compute.forget(&ids);
    app.duck.transaction(|con| {
        let list = format!(
            "[{}]",
            ids.iter()
                .map(|i| format!("'{}'", i.replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let n: i64 = con.query_row(
            &format!("SELECT count(*) FROM datasets WHERE list_contains({list}, id)"),
            [],
            |r| r.get(0),
        )?;
        for id in &ids {
            if table_id_ok(id) {
                con.execute_batch(&format!("DROP TABLE IF EXISTS \"tbl_{id}\""))?;
            }
        }
        for (table, column) in [
            ("dataset_rows", "dataset_id"),
            ("dist_rows", "dataset_id"),
            ("dist_columns", "dataset_id"),
            ("sample_values", "dataset_id"),
            ("op_statistics", "dataset"),
            ("datasets", "id"),
        ] {
            con.execute_batch(&format!("DELETE FROM {table} WHERE list_contains({list}, {column})"))?;
        }
        Ok(n)
    })
}
