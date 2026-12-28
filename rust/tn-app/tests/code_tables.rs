//! run_code's table datasets (69ix.56): a table input exported as the kernel reads it
//! (`tables::export_rows`), a tn.put_table output stored from its IPC rows
//! (`tables::put_code_table`), and a code output's table summary (`summary_rows`: preview and a
//! ready citation of the first row).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use tn_app::clock::Clock;
use tn_app::dataset_store::Lineage;
use tn_app::{App, Settings, tables};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tn-code-tables-{name}-{}", std::process::id()));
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

const CSV: &str = "time,service,deploys,share,lo,hi\n\
2026-01-04T21:00:00Z,api,3,0.25,0.2,0.3\n\
2026-01-04T22:30:00Z,web,5,0.5,,\n";

#[test]
fn a_table_round_trips_through_the_exchange() {
    let d = dir("roundtrip");
    let app = open(&d.join("data"));
    let wid = tn_app::workspaces::binding(&app, "test").unwrap();
    let imported = tables::import_table(&app, &wid, "deploys", None, Some(CSV), Some("time"), None, None).unwrap();
    let id = imported["dataset"].as_str().unwrap().to_string();
    let out = d.join("exported");
    std::fs::create_dir_all(&out).unwrap();
    let (files, rows) = tables::export_rows(&app, &out, &id).unwrap();
    assert_eq!(rows, 2);
    assert_eq!(files["rows"], json!(format!("{id}.arrow")));

    // stored back as a code output: the same columns, types and rows; the lineage as given
    let mut info = Map::new();
    info.insert("name".into(), json!("per_service"));
    info.insert("key".into(), json!(["service"]));
    info.insert("intervals".into(), json!({"share": ["lo", "hi"]}));
    info.insert("exact".into(), json!(["deploys"]));
    info.insert("time_column".into(), Value::Null);
    let lineage = Lineage {
        producer: json!({"kind": "code", "description": "deploys per service"}),
        parents: vec![id.clone()],
        uncertainty: Some(json!({"method": "fixture", "level": 0.9, "kind": "confidence"})),
        caveats: vec!["no_uncertainty".into()],
        ..Default::default()
    };
    let meta = tables::put_code_table(
        &app,
        &out.join(files["rows"].as_str().unwrap()),
        "table",
        "code:c1/per_service",
        info,
        lineage,
        0,
        0,
    )
    .unwrap();
    assert_eq!(meta.representation, "table");
    assert_eq!(meta.parents, vec![id.clone()]);
    assert_eq!(meta.source_caveats, ["no_uncertainty"]);
    let (_, a) = tables::get_table(&app, &id).unwrap();
    let (back, b) = tables::get_table(&app, &meta.id).unwrap();
    assert_eq!(a.columns, b.columns);
    assert_eq!(a.rows, b.rows);
    assert_eq!(back.table.as_ref().unwrap()["rows"], json!(2));

    let s = tables::summary_rows(&back, Some(&b), true);
    assert_eq!(s["preview"].as_array().unwrap().len(), 2);
    assert_eq!(s["preview"][1]["lo"], Value::Null);
    assert_eq!(s["preview"][0]["time"], json!("2026-01-04 21:00:00+00:00"));
    assert_eq!(
        s["cite"],
        json!({"kind": "statistic", "dataset": meta.id, "name": "share", "value": 0.25,
               "interval": [0.2, 0.3], "method": "deploys per service",
               "params": {"row": {"service": "api"}}})
    );
    // without rows, the skeleton (what table_import answers)
    assert_eq!(
        tables::summary(&back)["cite"],
        json!({"kind": "statistic", "dataset": meta.id, "name": "share"})
    );
    let _ = std::fs::remove_dir_all(d);
}
