//! distlod / resample / fraction / outcome against the Python modules
//! (fixtures: distlod.json, resample.json, fraction_outcome.json).

mod common;

use common::{check, f, finish, load, num, of, onum};
use serde_json::{Value, json};
use tn_model::distribution::{BucketScheme, ColumnRow, DistRow};
use tn_model::series::Bucket;
use tn_model::time::TimeRange;
use tn_model::{distlod as d, fraction as fr, outcome as o, resample as rs};

fn rows_of(v: &Value) -> Vec<DistRow> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| DistRow {
            ts_ms: r[0].as_i64().unwrap(),
            series_id: r[1].as_str().unwrap().into(),
            bucket_lo: num(&r[2]),
            bucket_hi: num(&r[3]),
            count: num(&r[4]),
        })
        .collect()
}

fn rows_json(rows: &[DistRow]) -> Value {
    Value::Array(
        rows.iter()
            .map(|r| {
                json!([
                    r.ts_ms,
                    r.series_id,
                    f(r.bucket_lo),
                    f(r.bucket_hi),
                    f(r.count)
                ])
            })
            .collect(),
    )
}

fn scheme_of(v: &Value) -> BucketScheme {
    let mut s = BucketScheme::of(v["kind"].as_str().unwrap());
    s.edges = v["edges"].as_array().unwrap().iter().map(num).collect();
    s.schema = v["schema"].as_i64();
    s.per_decade = v["per_decade"].as_i64();
    s.width = onum(&v["width"]);
    s.offset = onum(&v["offset"]);
    s
}

fn floats(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(num).collect()
}

fn fl(v: &[f64]) -> Value {
    Value::Array(v.iter().map(|x| f(*x)).collect())
}

#[test]
fn distlod_matches_python() {
    let fx = load("distlod");
    let mut bad = vec![];
    for c in fx["merge_values"].as_array().unwrap() {
        let got = match d::merge_values(
            &rows_of(&c["rows"]),
            &scheme_of(&c["scheme"]),
            c["max_rows"].as_i64().unwrap(),
        ) {
            Ok((rows, m)) => json!({"ok": [rows_json(&rows), m]}),
            Err(e) => json!({"err": format!("IndexError: {}", e.0)}),
        };
        check("merge_values", &c["scheme"], &got, &c["r"], &mut bad);
    }
    for c in fx["rebucket_time"].as_array().unwrap() {
        let cols: Vec<d::CoverColumn> = c["cols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| d::CoverColumn {
                ts_ms: x[0].as_i64().unwrap(),
                series_id: x[1].as_str().unwrap().into(),
                n: num(&x[2]),
                cover: x[3].as_i64().unwrap(),
            })
            .collect();
        let (rows, out) = d::rebucket_time(&rows_of(&c["rows"]), &cols, c["k"].as_i64().unwrap());
        // polars puts the group keys first: series_id, ts_ms
        let cj: Vec<Value> = out
            .iter()
            .map(|x| json!([x.series_id, x.ts_ms, f(x.n), x.cover]))
            .collect();
        let rj: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!([
                    r.series_id,
                    r.ts_ms,
                    f(r.bucket_lo),
                    f(r.bucket_hi),
                    f(r.count)
                ])
            })
            .collect();
        check(
            "rebucket_time",
            &c["k"],
            &json!({"ok": [rj, cj]}),
            &c["r"],
            &mut bad,
        );
    }
    for c in fx["window_histogram"].as_array().unwrap() {
        let cols: Vec<ColumnRow> = c["cols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| ColumnRow {
                ts_ms: x[0].as_i64().unwrap(),
                series_id: x[1].as_str().unwrap().into(),
                n: num(&x[2]),
            })
            .collect();
        let out = d::window_histogram(
            &rows_of(&c["rows"]),
            &cols,
            c["step"].as_i64().unwrap(),
            c["start"].as_i64().unwrap(),
            c["end"].as_i64().unwrap(),
        );
        let mut m = serde_json::Map::new();
        for (sid, h) in out {
            m.insert(
                sid,
                json!({"start_ms": h.start_ms, "end_ms": h.end_ms, "n": f(h.n), "columns": h.columns,
                       "lo": fl(&h.lo), "hi": fl(&h.hi), "c": fl(&h.c)}),
            );
        }
        check(
            "window_histogram",
            &c["start"],
            &json!({"ok": m}),
            &c["r"],
            &mut bad,
        );
    }
    finish(bad);
}

fn buckets_of(v: &Value) -> Vec<Bucket> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|b| Bucket {
            ts_ms: b["ts_ms"].as_i64().unwrap(),
            series_id: b["series_id"].as_str().unwrap().into(),
            avg: onum(&b["avg"]),
            min: onum(&b["min"]),
            max: onum(&b["max"]),
            count: b["count"].as_i64(),
        })
        .collect()
}

fn bucket_rows(bs: &[Bucket]) -> Value {
    Value::Array(
        bs.iter()
            .map(|b| {
                json!([
                    b.ts_ms,
                    b.series_id,
                    of(b.avg),
                    of(b.min),
                    of(b.max),
                    b.count
                ])
            })
            .collect(),
    )
}

fn cond_json(c: &rs::Condition) -> Value {
    json!({"condition": c.condition, "required": c.required, "observed": c.observed, "met": c.met})
}

#[test]
fn resample_matches_python() {
    let fx = load("resample");
    let mut bad = vec![];
    for c in fx["rebucket"].as_array().unwrap() {
        let got = common::res(
            rs::rebucket(
                &buckets_of(&c["buckets"]),
                c["k"].as_i64().unwrap(),
                c["kind"].as_str().unwrap(),
            ),
            |b| bucket_rows(&b),
        );
        check(
            "rebucket",
            &json!([c["kind"], c["k"]]),
            &got,
            &c["r"],
            &mut bad,
        );
    }
    for c in fx["lod"].as_array().unwrap() {
        let rng = TimeRange::new(c["start"].as_i64().unwrap(), c["end"].as_i64().unwrap()).unwrap();
        let got = common::res(
            rs::lod(
                &buckets_of(&c["buckets"]),
                c["step"].as_i64().unwrap(),
                &rng,
                c["w"].as_i64().unwrap(),
                c["kind"].as_str().unwrap(),
            ),
            |(b, s)| json!([bucket_rows(&b), s]),
        );
        check("lod", &c["kind"], &got, &c["r"], &mut bad);
    }
    for c in fx["conditions"].as_array().unwrap() {
        let rng = TimeRange::new(c["start"].as_i64().unwrap(), c["end"].as_i64().unwrap()).unwrap();
        let (step, kind, ck) = (
            c["step"].as_i64().unwrap(),
            c["kind"].as_str().unwrap(),
            c["ck"].as_bool().unwrap(),
        );
        check(
            "coarse_step",
            c,
            &json!(rs::coarse_step(step, &rng, c["w"].as_i64().unwrap())),
            &c["coarse"],
            &mut bad,
        );
        check(
            "mergeable_over_time",
            c,
            &cond_json(&rs::mergeable_over_time(kind, ck)),
            &c["cond"],
            &mut bad,
        );
        let got =
            match rs::require_mergeable("spc", kind, step, &rng, c["cap"].as_i64().unwrap(), ck) {
                Ok(cond) => json!({"ok": cond_json(&cond)}),
                Err(e) => json!({"na": e.message, "cond": cond_json(&e.condition)}),
            };
        check("require_mergeable", c, &got, &c["req"], &mut bad);
    }
    for c in fx["merge_ratio_parts"].as_array().unwrap() {
        let ts: Vec<i64> = c["ts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_i64().unwrap())
            .collect();
        let (t, a, b) = rs::merge_ratio_parts(
            &ts,
            &floats(&c["num"]),
            &floats(&c["den"]),
            c["k"].as_i64().unwrap(),
        );
        check(
            "merge_ratio_parts",
            &c["k"],
            &json!([t, fl(&a), fl(&b)]),
            &c["r"],
            &mut bad,
        );
    }
    finish(bad);
}

#[test]
fn fraction_and_outcome_match_python() {
    let fx = load("fraction_outcome");
    let mut bad = vec![];
    for c in fx["wilson"].as_array().unwrap() {
        let (a, b) = fr::wilson(num(&c["s"]), num(&c["n"]), num(&c["z"]));
        check("wilson", c, &json!([f(a), f(b)]), &c["r"], &mut bad);
    }
    for c in fx["fraction_over"].as_array().unwrap() {
        let got = fr::fraction_over(&floats(&c["lo"]), &floats(&c["hi"]), &floats(&c["c"]), num(&c["x"])).map_or(Value::Null, |o| {
            json!({"n": f(o.n), "above": f(o.above), "inside": f(o.inside),
                   "bucket": o.bucket.map(|(a, b)| json!([f(a), f(b)])), "exact": o.exact(), "lo": f(o.lo()), "hi": f(o.hi())})
        });
        check("fraction_over", c, &got, &c["r"], &mut bad);
    }
    for c in fx["classify_value"].as_array().unwrap() {
        let got = json!(o::classify_value(
            c["label"].as_str().unwrap(),
            c["value"].as_str().unwrap()
        ));
        check("classify_value", c, &got, &c["r"], &mut bad);
    }
    let strs = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_string())
            .collect()
    };
    for c in fx["classify"].as_array().unwrap() {
        let out = o::classify(c["label"].as_str().unwrap(), &strs(&c["values"]));
        let got = json!({"label": out.label, "success": out.success, "failure": out.failure, "excluded": out.excluded});
        check("classify", c, &got, &c["r"], &mut bad);
    }
    for c in fx["candidates"].as_array().unwrap() {
        check(
            "candidate_labels",
            c,
            &json!(o::candidate_labels(&strs(&c["names"]))),
            &c["r"],
            &mut bad,
        );
    }
    for c in fx["add_matcher"].as_array().unwrap() {
        let got = common::res(
            o::add_matcher(
                c["sel"].as_str().unwrap(),
                "status_code",
                &strs(&c["values"]),
            ),
            |s| json!(s),
        );
        check("add_matcher", c, &got, &c["r"], &mut bad);
    }
    for c in fx["selector_parts"].as_array().unwrap() {
        let got =
            o::selector_parts(c["e"].as_str().unwrap()).map_or(Value::Null, |(a, b)| json!([a, b]));
        check("selector_parts", c, &got, &c["r"], &mut bad);
    }
    assert_eq!(fr::comparison(true), ">=");
    finish(bad);
}
