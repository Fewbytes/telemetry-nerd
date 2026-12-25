//! Spec 2026-12-24 section 7.2, decision 3: a data dir's series.duckdb is used as is when this
//! DuckDB reads it and its schema migrates; otherwise it is set aside as series.duckdb.pre-0.3
//! and an empty cache starts. (A file DuckDB 1.5 wrote: tests/unit/test_data_dir_carry_over.py.)

use std::path::{Path, PathBuf};

use tn_app::clock::Clock;
use tn_app::{App, Settings};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tn-carry-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn open(data_dir: &Path) -> std::sync::Arc<App> {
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

fn datasets(app: &App) -> i64 {
    app.duck
        .with(|c| anyhow::Ok(c.query_row("SELECT COUNT(*) FROM datasets", [], |r| r.get(0))?))
        .unwrap()
}

#[test]
fn a_file_with_the_oldest_python_schema_is_kept_and_migrated() {
    let d = dir("old");
    {
        // datasets/db.py of 0.1.x: no cache_chunks.stale_ended/reset_cells, no sample_values,
        // no store_facts
        let c = duckdb::Connection::open(d.join("series.duckdb")).unwrap();
        c.execute_batch(
            "CREATE TABLE series (series_id VARCHAR PRIMARY KEY, labels VARCHAR NOT NULL);
             CREATE TABLE cache_chunks (qkey VARCHAR, chunk_start BIGINT, fetched_at BIGINT, immutable BOOLEAN,
               partial BIGINT DEFAULT 0, failed VARCHAR, notes VARCHAR, covered_to BIGINT,
               PRIMARY KEY (qkey, chunk_start));
             CREATE TABLE datasets (id VARCHAR PRIMARY KEY, meta VARCHAR NOT NULL);
             INSERT INTO datasets VALUES ('d1', '{}');",
        )
        .unwrap();
    }
    let app = open(&d);
    assert_eq!(datasets(&app), 1);
    assert!(!d.join("series.duckdb.pre-0.3").exists());
    let cols: i64 = app
        .duck
        .with(|c| {
            anyhow::Ok(c.query_row(
                "SELECT COUNT(*) FROM information_schema.columns WHERE table_name = 'cache_chunks' \
                 AND column_name IN ('stale_ended', 'reset_cells')",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(cols, 2);
}

#[test]
fn a_file_duckdb_cannot_read_is_set_aside_with_its_wal() {
    let d = dir("garbage");
    std::fs::write(
        d.join("series.duckdb"),
        b"not a duckdb file, e.g. a future storage version",
    )
    .unwrap();
    std::fs::write(d.join("series.duckdb.wal"), b"its wal").unwrap();
    // a previous set-aside keeps its name
    std::fs::write(d.join("series.duckdb.pre-0.3"), b"older").unwrap();
    let app = open(&d);
    assert_eq!(datasets(&app), 0);
    assert_eq!(std::fs::read(d.join("series.duckdb.pre-0.3")).unwrap(), b"older");
    assert!(
        std::fs::read(d.join("series.duckdb.pre-0.3.2"))
            .unwrap()
            .starts_with(b"not a duckdb")
    );
    assert_eq!(
        std::fs::read(d.join("series.duckdb.pre-0.3.2.wal")).unwrap(),
        b"its wal"
    );
}

#[test]
fn a_file_whose_schema_does_not_match_is_set_aside() {
    let d = dir("mismatch");
    {
        let c = duckdb::Connection::open(d.join("series.duckdb")).unwrap();
        c.execute_batch("CREATE TABLE datasets (id INTEGER, meta INTEGER); INSERT INTO datasets VALUES (1, 2);")
            .unwrap();
    }
    let app = open(&d);
    assert_eq!(datasets(&app), 0);
    assert!(d.join("series.duckdb.pre-0.3").exists());
    // the new cache is the current schema: a dataset meta is text
    app.duck
        .with(|c| anyhow::Ok(c.execute("INSERT INTO datasets VALUES ('d1', '{}')", [])?))
        .unwrap();
}
