//! 69ix.53: dataset metas and recorded statistics are kept in memory until the dataset is
//! deleted; a delete forgets them, a read inside a transaction is not kept, and a batch of
//! statistics stores the first of each key, as one INSERT OR IGNORE per row did.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tn_app::clock::Clock;
use tn_app::{App, AppError, Settings};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tn-dscache-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn open(data_dir: &Path) -> Arc<App> {
    let settings = Settings {
        data_dir: data_dir.to_path_buf(),
        ui_url: "http://127.0.0.1:1".into(),
        version: "t".into(),
        commit: "t".into(),
        compute_off: true,
        catalog: false,
        source_url: Some("http://127.0.0.1:1".into()),
        source_flavor: Some("prometheus".into()),
        resolution_ms: Some(15_000),
    };
    App::open(settings, Clock::frozen(1_767_571_200_000)).unwrap()
}

fn insert(app: &App, id: &str) {
    app.duck
        .with(|c| {
            anyhow::Ok(c.execute(
                "INSERT INTO datasets VALUES (?, ?)",
                [id, &json!({"id": id, "expr": "up"}).to_string()],
            )?)
        })
        .unwrap();
}

fn stat(dataset: &str, name: &str, value: f64, lo: f64) -> Map<String, Value> {
    let Value::Object(m) = json!({
        "kind": "statistic", "dataset": dataset, "name": name, "value": value,
        "method": "m", "source": "s", "interval": [lo, lo + 1.0],
    }) else {
        unreachable!()
    };
    m
}

fn stats(app: &App, dataset: &str) -> Vec<(String, f64, f64)> {
    app.duck
        .with(|c| {
            let mut st = c.prepare("SELECT name, value, lo FROM op_statistics WHERE dataset = ? ORDER BY rowid")?;
            let rows = st
                .query_map([dataset], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<duckdb::Result<Vec<_>>>()?;
            anyhow::Ok(rows)
        })
        .unwrap()
}

#[test]
fn a_meta_is_kept_until_its_dataset_is_deleted() {
    let d = dir("meta");
    let app = open(&d);
    insert(&app, "d1");
    assert_eq!(tn_app::datasets::meta(&app, "d1").unwrap()["expr"], "up");
    // the row changes behind the cache's back (never done by the daemon): the cached read wins
    app.duck
        .with(|c| anyhow::Ok(c.execute("UPDATE datasets SET meta = '{\"expr\": \"x\"}' WHERE id = 'd1'", [])?))
        .unwrap();
    assert_eq!(tn_app::datasets::meta(&app, "d1").unwrap()["expr"], "up");
    assert_eq!(tn_app::datasets::delete_many(&app, &["d1".into()]).unwrap(), 1);
    assert!(matches!(tn_app::datasets::meta(&app, "d1"), Err(AppError::NotFound(_))));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_read_inside_a_rolled_back_transaction_is_not_kept() {
    let d = dir("tx");
    let app = open(&d);
    let r: Result<(), AppError> = app.duck.transaction(|c| {
        c.execute("INSERT INTO datasets VALUES ('d2', '{\"expr\": \"up\"}')", [])?;
        assert_eq!(tn_app::datasets::meta(&app, "d2")?["expr"], "up");
        Err(AppError::Internal("roll back".into()))
    });
    assert!(r.is_err());
    assert!(matches!(tn_app::datasets::meta(&app, "d2"), Err(AppError::NotFound(_))));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn statistics_keep_the_first_of_a_key_their_order_and_are_stored_again_after_a_delete() {
    let d = dir("stats");
    let app = open(&d);
    insert(&app, "d3");
    // 40 names in an order no hash keeps, and a repeat of the first with other bounds
    let names: Vec<String> = (0..40).map(|i| format!("s{:02}", (i * 17) % 40)).collect();
    let mut batch: Vec<_> = names.iter().map(|n| stat("d3", n, 1.0, 0.0)).collect();
    batch.push(stat("d3", &names[0], 1.0, 9.0));
    let want: Vec<_> = names.iter().map(|n| (n.clone(), 1.0, 0.0)).collect();
    tn_app::uncertainty::record_statistics(&app, &batch).unwrap();
    assert_eq!(stats(&app, "d3"), want);
    // again (a memo hit records the same statistics): nothing new
    tn_app::uncertainty::record_statistics(&app, &batch).unwrap();
    assert_eq!(stats(&app, "d3"), want);
    // a key already in the table (stored by another process) is ignored, as INSERT OR IGNORE does
    app.duck
        .with(|c| {
            anyhow::Ok(c.execute(
                "INSERT INTO op_statistics (dataset, name, method, value, source, lo) VALUES ('d3', 'x', 'm', 3.0, 's', 7.0)",
                [],
            )?)
        })
        .unwrap();
    tn_app::uncertainty::record_statistics(&app, &[stat("d3", "x", 3.0, 0.0), stat("d3", "y", 4.0, 0.0)]).unwrap();
    let got = stats(&app, "d3");
    assert_eq!(got.len(), 42);
    assert_eq!(got[40], ("x".to_string(), 3.0, 7.0));
    assert_eq!(got[41], ("y".to_string(), 4.0, 0.0));
    tn_app::datasets::delete_many(&app, &["d3".into()]).unwrap();
    assert!(stats(&app, "d3").is_empty());
    // the same id again (a new store reuses ids): stored, not remembered as already there
    insert(&app, "d3");
    tn_app::uncertainty::record_statistics(&app, &batch).unwrap();
    assert_eq!(stats(&app, "d3"), want);
    let _ = std::fs::remove_dir_all(&d);
}
