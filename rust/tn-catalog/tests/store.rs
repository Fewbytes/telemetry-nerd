//! The catalog store and catalog.db (ports of tests/unit/test_catalog.py and
//! test_catalog_db.py, catalog-only parts).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::Connection;
use serde_json::{Value, json};
use tn_catalog::db::{CATALOG_SCHEMA_VERSION, CATALOG_TABLES, open_catalog_db};
use tn_catalog::models::{Claim, ordered, resolve};
use tn_catalog::{CatalogError, store};

fn tmp(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "tn-catalog-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn mem() -> Connection {
    let con = Connection::open_in_memory().unwrap();
    tn_catalog::db::setup(&con, "main").unwrap();
    con
}

fn claim(field: &str, value: Value, origin: &str, confidence: f64, ts: i64) -> Claim {
    Claim::new(field, value, origin, confidence, None, ts)
}

#[test]
fn resolve_rank_then_confidence_then_recency() {
    assert!(resolve(std::iter::empty::<&Claim>()).is_none());
    let cs = [
        claim("unit", json!("a"), "rule", 1.0, 1),
        claim("unit", json!("b"), "claude", 0.2, 0),
    ];
    let o: Vec<String> = ordered(cs.iter().cloned()).into_iter().map(|c| c.origin).collect();
    assert_eq!(o, ["claude", "rule"]);
    let mut many = vec![
        claim("unit", json!("s"), "stats", 0.5, 1),
        claim("unit", json!("B"), "stats", 0.9, 1),
        claim("unit", json!("ratio"), "stats", 0.9, 3),
        claim("unit", json!("1"), "pack", 1.0, 9),
    ];
    for _ in 0..4 {
        many.rotate_left(1);
        let w = resolve(many.iter()).unwrap();
        assert_eq!((w.origin.as_str(), w.ts_ms), ("stats", 3));
    }
    many.push(claim("unit", json!("x"), "user", 0.0, 0));
    assert_eq!(resolve(many.iter()).unwrap().origin, "user");
}

#[test]
fn store_round_trips_claims_with_provenance() {
    let con = mem();
    let c = Claim::new(
        "histogram_family",
        json!(["lat_bucket", "lat_sum"]),
        "pack",
        0.9,
        Some("otel-semconv"),
        1,
    );
    store::put_claim(&con, "vm", "lat", &c).unwrap();
    let e = store::entry(&con, "vm", "lat").unwrap();
    assert_eq!(e.fields["histogram_family"], c);
    assert!(e.present);
    assert_eq!(e.first_seen_ms, 1);
}

#[test]
fn same_origin_replaces_other_origins_survive() {
    let con = mem();
    store::put_claim(&con, "vm", "m", &claim("unit", json!("bytes"), "rule", 0.5, 1)).unwrap();
    store::put_claim(&con, "vm", "m", &claim("unit", json!("seconds"), "claude", 0.5, 2)).unwrap();
    store::put_claim(&con, "vm", "m", &claim("unit", json!("ratio"), "rule", 0.5, 3)).unwrap();
    let e = store::entry(&con, "vm", "m").unwrap();
    assert_eq!(e.claims["unit"].len(), 2);
    assert_eq!(e.fields["unit"].value, json!("seconds"));
    let conflicts = e.conflicts();
    assert_eq!(conflicts.keys().collect::<Vec<_>>(), ["unit"]);
    assert_eq!(conflicts["unit"][0].origin, "rule");
    store::put_claim(
        &con,
        "vm",
        "d",
        &claim("description", json!("Seconds spent."), "metadata", 0.5, 1),
    )
    .unwrap();
    store::put_claim(
        &con,
        "vm",
        "d",
        &claim("description", json!("Time spent, in seconds."), "pack", 0.5, 1),
    )
    .unwrap();
    let d = store::entry(&con, "vm", "d").unwrap();
    assert_eq!(d.claims["description"].len(), 2);
    assert!(d.conflicts().is_empty());
}

#[test]
fn sources_are_isolated_and_unknown_entries_not_found() {
    let con = mem();
    store::put_claim(&con, "a", "m", &claim("unit", json!("bytes"), "rule", 0.5, 1)).unwrap();
    store::put_claim(&con, "b", "m", &claim("unit", json!("seconds"), "rule", 0.5, 1)).unwrap();
    assert_eq!(
        store::entry(&con, "a", "m").unwrap().fields["unit"].value,
        json!("bytes")
    );
    let names: Vec<String> = store::list_entries(&con, "b", true, false)
        .unwrap()
        .into_iter()
        .map(|e| e.metric)
        .collect();
    assert_eq!(names, ["m"]);
    match store::entry(&con, "vm", "nope") {
        Err(CatalogError::NotFound(m)) => {
            assert_eq!(m, "no catalog entry for 'nope' on source 'vm'")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn relearn_diff_new_removed_returned() {
    let con = mem();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let d1 = store::relearn(&con, "vm", &s(&["a", "b", "c"]), 10, true).unwrap();
    assert_eq!(
        (d1.new.clone(), d1.removed.len(), d1.returned.len()),
        (s(&["a", "b", "c"]), 0, 0)
    );
    let d2 = store::relearn(&con, "vm", &s(&["a", "c", "d"]), 20, true).unwrap();
    assert_eq!((d2.new, d2.removed, d2.returned), (s(&["d"]), s(&["b"]), vec![]));
    assert!(!store::entry(&con, "vm", "b").unwrap().present);
    let d3 = store::relearn(&con, "vm", &s(&["a", "b", "c", "d"]), 30, true).unwrap();
    assert_eq!((d3.new, d3.removed, d3.returned), (vec![], vec![], s(&["b"])));
    let a = store::entry(&con, "vm", "a").unwrap();
    assert_eq!((a.first_seen_ms, a.last_seen_ms), (10, 30));
    // a partial listing never removes
    store::put_claim(&con, "vm", "a", &claim("unit", json!("bytes"), "rule", 0.5, 1)).unwrap();
    let d = store::relearn(&con, "vm", &s(&["b"]), 40, false).unwrap();
    assert!(d.removed.is_empty() && store::entry(&con, "vm", "a").unwrap().present);
}

const LEGACY: &str = r#"
CREATE TABLE catalog_metrics (source TEXT NOT NULL, metric TEXT NOT NULL,
  first_seen_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL,
  present INTEGER NOT NULL DEFAULT 1, PRIMARY KEY (source, metric));
CREATE TABLE catalog_claims (source TEXT NOT NULL, metric TEXT NOT NULL, field TEXT NOT NULL,
  origin TEXT NOT NULL, value TEXT NOT NULL, confidence REAL NOT NULL, verified_by TEXT,
  citation TEXT, ts_ms INTEGER NOT NULL, PRIMARY KEY (source, metric, field, origin));
CREATE TABLE catalog_bindings (level TEXT NOT NULL, source TEXT NOT NULL, kind TEXT NOT NULL,
  key TEXT NOT NULL, origin TEXT NOT NULL, confidence REAL NOT NULL,
  retracted INTEGER NOT NULL DEFAULT 0, roles TEXT NOT NULL, join_on TEXT NOT NULL, basis TEXT,
  ts_ms INTEGER NOT NULL, PRIMARY KEY (level, source, kind, key, origin));
INSERT INTO catalog_metrics VALUES
  ('s', 'req_seconds_bucket', 10, 50, 1), ('s', 'req_seconds_count', 20, 40, 1),
  ('s', 'req_seconds_sum', 20, 40, 1), ('s', 'inflight', 10, 50, 1),
  ('s', 'odd_bucket', 10, 50, 1);
INSERT INTO catalog_claims VALUES
  ('s', 'inflight', 'type', 'rule', '"gauge"', 0.5, NULL, NULL, 10),
  ('s', 'odd_bucket', 'type', 'user', '"counter"', 1.0, NULL, NULL, 10);
INSERT INTO catalog_bindings VALUES
  ('catalog', 's', 'littles_law', 'api', 'user', 1.0, 0,
   '{"arrival_rate": null, "in_flight": "inflight", "latency": "req_seconds_bucket"}',
   '[]', NULL, 60),
  ('catalog', 's', 'littles_law', 'odd', 'user', 1.0, 0,
   '{"arrival_rate": null, "in_flight": "inflight", "latency": "odd_bucket"}', '[]', NULL, 60),
  ('workspace', '', 'littles_law', 'ds', 'user', 1.0, 0,
   '{"arrival_rate": null, "in_flight": "d1", "latency": "d2_bucket"}', '[]', NULL, 60);
"#;

fn version(path: &std::path::Path) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

fn roles(con: &Connection, key: &str) -> (Value, String) {
    let raw: String = con
        .query_row("SELECT roles FROM catalog_bindings WHERE key = ?1", [key], |r| r.get(0))
        .unwrap();
    (serde_json::from_str(&raw).unwrap(), raw)
}

#[test]
fn a_fresh_catalog_db_has_every_table_and_the_version() {
    let d = tmp("fresh");
    let path = d.join("catalog.db");
    let db = open_catalog_db(&path).unwrap();
    db.close();
    let con = Connection::open(&path).unwrap();
    let mut st = con
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let mut got: Vec<String> = st
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    got.sort();
    let mut want: Vec<String> = CATALOG_TABLES.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(got, want);
    assert_eq!(version(&path), CATALOG_SCHEMA_VERSION);
}

#[test]
fn opening_a_version_0_catalog_normalises_it_once() {
    let d = tmp("v0");
    let path = d.join("catalog.db");
    Connection::open(&path).unwrap().execute_batch(LEGACY).unwrap();
    assert_eq!(version(&path), 0);
    let db = open_catalog_db(&path).unwrap();
    db.with(|con| -> anyhow::Result<()> {
        let (r, raw) = roles(con, "api");
        assert_eq!(r["latency"], json!("req_seconds"));
        // json.dumps(sort_keys=True), as Python writes it
        assert_eq!(
            raw,
            r#"{"arrival_rate": null, "in_flight": "inflight", "latency": "req_seconds"}"#
        );
        assert!(store::has_metric(con, "s", "req_seconds")?);
        let e = store::entry(con, "s", "req_seconds")?;
        assert_eq!(e.fields["type"].value, json!("histogram"));
        assert_eq!(
            e.fields["histogram_family"].value,
            json!(["req_seconds_bucket", "req_seconds_sum", "req_seconds_count"])
        );
        assert_eq!((e.first_seen_ms, e.last_seen_ms), (10, 50));
        // a user typed odd_bucket a counter and there is no odd_count: not a histogram
        assert_eq!(roles(con, "odd").0["latency"], json!("odd_bucket"));
        assert!(!store::has_metric(con, "s", "odd")?);
        // workspace-level roles are dataset ids
        assert_eq!(roles(con, "ds").0["latency"], json!("d2_bucket"));
        Ok(())
    })
    .unwrap();
    db.close();
    assert_eq!(version(&path), CATALOG_SCHEMA_VERSION);
    let con = Connection::open(&path).unwrap();
    con.execute(
        "UPDATE catalog_bindings SET roles = ?1 WHERE key = 'api'",
        [r#"{"arrival_rate": null, "in_flight": "inflight", "latency": "x_bucket"}"#],
    )
    .unwrap();
    drop(con);
    let db = open_catalog_db(&path).unwrap();
    let latency = db.with(|con| -> anyhow::Result<Value> { Ok(roles(con, "api").0["latency"].clone()) });
    assert_eq!(latency.unwrap(), json!("x_bucket"));
}

#[test]
fn a_newer_catalog_is_refused() {
    let d = tmp("newer");
    let path = d.join("catalog.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch(&format!("PRAGMA user_version = {}", CATALOG_SCHEMA_VERSION + 1))
        .unwrap();
    let err = open_catalog_db(&path).map(|_| ()).expect_err("refused");
    assert!(format!("{err:#}").contains("newer"), "{err:#}");
}
