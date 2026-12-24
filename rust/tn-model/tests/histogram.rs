//! histogram / quantiles against `analysis/histogram.py` and `analysis/quantiles.py`
//! (fixture: tests/fixtures/histogram.json).

mod common;

use common::{check, f, finish, load, num, of, res};
use serde_json::{Value, json};
use tn_model::distribution::{ColumnRow, DistResult, DistRow};
use tn_model::histogram as h;
use tn_model::quantiles as q;

pub fn dist_json(d: &DistResult) -> Value {
    json!({
        "rows": d.rows.iter().map(|r| json!([r.ts_ms, r.series_id, f(r.bucket_lo), f(r.bucket_hi), f(r.count)])).collect::<Vec<_>>(),
        "columns": d.columns.iter().map(|c| json!([c.ts_ms, c.series_id, f(c.n)])).collect::<Vec<_>>(),
        "series": d.series.iter().map(|s| json!([s.series_id, s.labels])).collect::<Vec<_>>(),
        "scheme": {"kind": d.scheme.kind, "edges": d.scheme.edges.iter().map(|e| f(*e)).collect::<Vec<_>>(),
                   "schema": d.scheme.schema, "per_decade": d.scheme.per_decade,
                   "width": of(d.scheme.width), "offset": of(d.scheme.offset)},
        "expr": d.expr,
        "caveats": d.caveats,
    })
}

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

fn cols_of(v: &Value) -> Vec<ColumnRow> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| ColumnRow {
            ts_ms: r[0].as_i64().unwrap(),
            series_id: r[1].as_str().unwrap().into(),
            n: num(&r[2]),
        })
        .collect()
}

fn triples(v: &[(f64, f64, f64)]) -> Value {
    Value::Array(
        v.iter()
            .map(|(a, b, c)| json!([f(*a), f(*b), f(*c)]))
            .collect(),
    )
}

#[test]
fn from_matrix_matches_python() {
    let fx = load("histogram");
    let mut bad = vec![];
    for c in fx["from_matrix"].as_array().unwrap() {
        let result = c["result"].as_array().unwrap();
        let got = h::from_matrix(c["source"].as_str().unwrap(), result, "e");
        let got = match got {
            Ok(d) => json!({"ok": dist_json(&d)}),
            Err(e) if h::is_name_clash(&e) => json!({"err": format!("SourceError: {}", e.0)}),
            Err(e) => json!({"err": format!("ValueError: {}", e.0)}),
        };
        check("from_matrix", &c["result"], &got, &c["r"], &mut bad);
    }
    for c in fx["column_quantiles"].as_array().unwrap() {
        let qs: Vec<f64> = c["qs"].as_array().unwrap().iter().map(num).collect();
        let got = res(
            q::column_quantiles(&rows_of(&c["rows"]), &cols_of(&c["columns"]), &qs),
            |out| {
                let mut m = serde_json::Map::new();
                for (sid, tracks) in out {
                    let mut t = serde_json::Map::new();
                    for (k, tr) in tracks {
                        t.insert(
                        k,
                        json!({"ts": tr.ts, "lo": tr.lo.iter().map(|x| f(*x)).collect::<Vec<_>>(),
                               "hi": tr.hi.iter().map(|x| f(*x)).collect::<Vec<_>>()}),
                    );
                    }
                    m.insert(sid, Value::Object(t));
                }
                Value::Object(m)
            },
        );
        check("column_quantiles", &c["qs"], &got, &c["r"], &mut bad);
    }
    for c in fx["quantile_bucket"].as_array().unwrap() {
        let bs: Vec<(f64, f64, f64)> = c["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| (num(&b[0]), num(&b[1]), num(&b[2])))
            .collect();
        let got =
            json!({"ok": q::quantile_bucket(&bs, num(&c["q"])).map(|(a, b)| json!([f(a), f(b)]))});
        check("quantile_bucket", c, &got, &c["r"], &mut bad);
    }
    for c in fx["cumulative"].as_array().unwrap() {
        let cum: Vec<(f64, Option<f64>)> = c["cum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (num(&p[0]), common::onum(&p[1])))
            .collect();
        let got = json!({"ok": h::cumulative_to_buckets(&cum).map(|(b, n, p)| json!([triples(&b), f(n), p]))});
        check("cumulative_to_buckets", c, &got, &c["r"], &mut bad);
    }
    for c in fx["native_schema"].as_array().unwrap() {
        let ps: Vec<(f64, f64)> = c["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (num(&p[0]), num(&p[1])))
            .collect();
        check(
            "native_schema",
            c,
            &json!({"ok": h::native_schema(&ps)}),
            &c["r"],
            &mut bad,
        );
    }
    for c in fx["parse_vmrange"].as_array().unwrap() {
        let got = res(h::parse_vmrange(c["t"].as_str().unwrap()), |(a, b)| {
            json!([f(a), f(b)])
        });
        check("parse_vmrange", c, &got, &c["r"], &mut bad);
    }
    for c in fx["histogram_expr"].as_array().unwrap() {
        let by: Vec<String> = c["by"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_string())
            .collect();
        let got = res(
            h::histogram_expr(
                c["selector"].as_str().unwrap(),
                &by,
                c["step"].as_i64().unwrap(),
            ),
            |s| json!(s),
        );
        check("histogram_expr", c, &got, &c["r"], &mut bad);
    }
    finish(bad);
}
