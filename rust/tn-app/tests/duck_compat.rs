//! Decision 3 (spec 2026-12-24): duckdb-rs reads a series.duckdb the Python daemon wrote, and
//! the Python daemon reads what Rust writes. Opt-in: `TN_DUCK_COMPAT=<data dir>` holding a
//! series.duckdb written by the Python stores (see the 69ix.24 report for the script); the
//! expected meta is in `<data dir>/expected.json`.

use serde_json::{Value, json};
use tn_app::clock::Clock;
use tn_app::{App, Settings};
use tn_model::series::{Bucket, FetchResult, SeriesRow};
use tn_model::time::TimeRange;

#[test]
fn reads_and_writes_python_files() {
    let Ok(dir) = std::env::var("TN_DUCK_COMPAT") else {
        eprintln!("TN_DUCK_COMPAT not set: skipped");
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let expected: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("expected.json")).unwrap()).unwrap();
    let settings = Settings {
        data_dir: dir.clone(),
        ui_url: "http://127.0.0.1:1".into(),
        version: "t".into(),
        commit: "t".into(),
        compute_off: true,
        catalog: false,
        source_url: Some("http://127.0.0.1:1".into()),
        source_flavor: Some("prometheus".into()),
        resolution_ms: Some(15_000),
    };
    let app = App::open(settings, Clock::frozen(1_767_571_200_000)).unwrap();
    let (meta, result) = tn_app::dataset_store::get(&app, "d100").unwrap();
    assert_eq!(meta.to_json(), expected["meta"]);
    assert_eq!(result.series.len(), 2);
    assert_eq!(result.buckets.len(), 20);
    let nan = result.buckets.iter().filter(|b| b.avg.is_some_and(f64::is_nan)).count();
    let null = result.buckets.iter().filter(|b| b.avg.is_none()).count();
    let no_count = result.buckets.iter().filter(|b| b.count.is_none()).count();
    assert_eq!((nan, null, no_count), (2, 2, 2));
    let cached = tn_app::cache::read(
        &app,
        "abcd",
        TimeRange {
            start_ms: 0,
            end_ms: 540_000,
        },
        60_000,
        720,
    )
    .unwrap();
    assert_eq!(format!("{:?}", cached.buckets), format!("{:?}", result.buckets)); // NaN != NaN
    assert_eq!(cached.partial, 1);
    assert_eq!(cached.failed.len(), 1);
    assert_eq!(cached.reset_cells.as_ref().map(Vec::len), Some(1));
    // and a dataset written here, for the Python side to read back
    let sid = "0123456789abcdef".to_string();
    let r = FetchResult {
        buckets: vec![
            Bucket {
                ts_ms: 0,
                series_id: sid.clone(),
                avg: Some(f64::NAN),
                min: None,
                max: Some(2.0),
                count: Some(3),
            },
            Bucket {
                ts_ms: 60_000,
                series_id: sid.clone(),
                avg: Some(0.1),
                min: Some(0.1),
                max: Some(0.1),
                count: None,
            },
        ],
        series: vec![SeriesRow {
            series_id: sid,
            labels: "{\"job\":\"r\\u00e9\"}".into(),
        }],
        ..Default::default()
    };
    let m = tn_app::dataset_store::put(
        &app,
        "default",
        "rate(x[1m])",
        TimeRange {
            start_ms: 0,
            end_ms: 60_000,
        },
        60_000,
        15_000,
        &r,
        tn_app::dataset_store::PutOptions {
            quantile: Some(0.9),
            ..Default::default()
        },
    )
    .unwrap();
    std::fs::write(dir.join("rust_dataset.txt"), &m.id).unwrap();
    let _ = json!(null);
}
