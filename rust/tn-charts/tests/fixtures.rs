//! Python parity: every fixture was written by the Python modules (`charts/*.py`) over the
//! unit tests' inputs and many generated ones; the Rust port must give the same outputs.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;
use tn_charts::name_facts::{Facts, facts_from_name, name_unit};
use tn_charts::pyd::{Loc, ValidationError};
use tn_charts::spec::{ChartSpec, YContext, auto_spec, validate};
use tn_charts::yview::YView;
use tn_charts::*;
use tn_model::pyjson::dumps;
use tn_model::series::{Bucket, Labels};

fn load(name: &str) -> Value {
    let p = format!("{}/tests/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(p).expect("fixture")).expect("json")
}

fn s(v: &Value) -> Option<&str> {
    v.as_str()
}

fn os(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

/// A float the generator encoded (NaN/inf as strings).
fn fl(v: &Value) -> Option<f64> {
    match v {
        Value::Null => None,
        Value::String(t) => Some(match t.as_str() {
            "NaN" => f64::NAN,
            "inf" => f64::INFINITY,
            "-inf" => f64::NEG_INFINITY,
            other => panic!("float {other}"),
        }),
        other => Some(other.as_f64().expect("number")),
    }
}

fn same_f(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan()) || x == y,
        _ => false,
    }
}

fn buckets(v: &Value) -> Vec<Bucket> {
    v.as_array()
        .expect("rows")
        .iter()
        .map(|r| Bucket {
            ts_ms: r["ts_ms"].as_i64().expect("ts"),
            series_id: r["series_id"].as_str().expect("sid").into(),
            avg: fl(&r["avg"]),
            min: fl(&r["min"]),
            max: fl(&r["max"]),
            count: r["count"].as_i64(),
        })
        .collect()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .expect("list")
        .iter()
        .map(|x| x.as_str().expect("str").to_string())
        .collect()
}

fn facts_of(v: &Value) -> Facts {
    Facts {
        unit: os(&v["unit"]),
        kind: os(&v["type"]),
        unit_provenance: os(&v["unit_provenance"]),
        statistic: os(&v["statistic"]),
    }
}

fn opt_pair(v: &Value) -> (Option<String>, Option<String>) {
    (os(&v[0]), os(&v[1]))
}

/// `[{"loc", "type", "msg"}]` of a pydantic error, as the generator wrote it.
fn errors_json(e: &ValidationError) -> Value {
    Value::Array(
        e.errors
            .iter()
            .map(|d| {
                serde_json::json!({
                    "loc": d.loc.iter().map(|l| match l {
                        Loc::Key(k) => Value::String(k.clone()),
                        Loc::Index(i) => Value::from(*i),
                    }).collect::<Vec<_>>(),
                    "type": d.kind,
                    "msg": d.msg,
                })
            })
            .collect(),
    )
}

#[test]
fn names() {
    for row in load("names").as_array().unwrap() {
        let name = row["name"].as_str().unwrap();
        assert_eq!(facts_from_name(name), facts_of(&row["facts"]), "{name}");
        let (u, r) = name_unit(&name.replace('.', "_"));
        assert_eq!(
            (u.map(str::to_string), r),
            opt_pair(&row["name_unit"]),
            "{name}"
        );
    }
}

#[test]
fn mergeability_table() {
    let fx = load("mergeability");
    for row in fx["checks"].as_array().unwrap() {
        let r = mergeability::check_aggregation(
            s(&row["statistic"]).unwrap(),
            s(&row["op"]).unwrap(),
            row["override"].as_bool().unwrap(),
        );
        match r {
            Ok(c) => {
                let ok = &row["ok"];
                assert_eq!(c.forbidden, ok["forbidden"].as_bool().unwrap(), "{row}");
                assert_eq!(c.reason, os(&ok["reason"]), "{row}");
                assert_eq!(c.caveat, os(&ok["caveat"]), "{row}");
            }
            Err(e) => assert_eq!(e.0, row["err"].as_str().unwrap(), "{row}"),
        }
    }
    for row in fx["kinds"].as_array().unwrap() {
        match mergeability::mergeability(s(&row["statistic"]).unwrap()) {
            Ok(k) => assert_eq!(k.as_str(), row["ok"].as_str().unwrap()),
            Err(e) => assert_eq!(e.0, row["err"].as_str().unwrap()),
        }
    }
    for (op, want) in fx["normalize"].as_object().unwrap() {
        assert_eq!(mergeability::normalize_op(op), want.as_str().unwrap());
    }
}

fn catalog(fx: &Value) -> HashMap<String, Facts> {
    fx["catalog"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), facts_of(v)))
        .collect()
}

fn violations_json(r: Result<Vec<units::AggregationViolation>, tn_model::ValueError>) -> Value {
    match r {
        Ok(vs) => serde_json::json!({"ok": vs.iter().map(|v| serde_json::json!({
            "metric": v.metric, "op": v.op, "statistic": v.statistic, "reason": v.reason,
            "caveat": v.caveat,
        })).collect::<Vec<_>>()}),
        Err(e) => serde_json::json!({"err": e.0}),
    }
}

#[test]
fn units_inference_and_walks() {
    let fx = load("units");
    let cat = catalog(&fx);
    let cat_lookup = |m: &str| cat.get(m).cloned().unwrap_or_else(|| facts_from_name(m));
    for row in fx["rows"].as_array().unwrap() {
        let e = row["expr"].as_str().unwrap();
        for (tag, lk) in [
            ("rule", &facts_from_name as units::Lookup),
            ("cat", &cat_lookup as units::Lookup),
        ] {
            let w = &row[tag];
            assert_eq!(
                units::infer_unit_with_provenance(e, lk),
                opt_pair(&w["infer"]),
                "{tag} {e}"
            );
            assert_eq!(
                units::raw_counters(e, lk),
                strings(&w["raw_counters"]),
                "{e}"
            );
            assert_eq!(
                units::nonaggregatable_metrics(e, lk),
                strings(&w["nonagg"]),
                "{e}"
            );
            assert_eq!(
                dumps(&violations_json(units::nonmergeable_uses(e, lk, false))),
                dumps(&w["uses"]),
                "{tag} {e}"
            );
            assert_eq!(
                dumps(&violations_json(units::nonmergeable_uses(e, lk, true))),
                dumps(&w["uses_override"]),
                "{tag} {e}"
            );
        }
        let names: Vec<String> = units::metric_names(e).into_iter().collect();
        assert_eq!(names, strings(&row["metric_names"]), "{e}");
    }
}

#[test]
fn cautious_rules() {
    let fx = load("cautious");
    let cat = catalog(&load("units"));
    let cat_lookup = |m: &str| cat.get(m).cloned().unwrap_or_else(|| facts_from_name(m));
    for row in fx["rows"].as_array().unwrap() {
        let lk: Option<units::Lookup> = match row["lookup"].as_str() {
            Some("cat") => Some(&cat_lookup),
            Some("rule") => Some(&facts_from_name),
            _ => None,
        };
        let c = cautious::type_caution(
            s(&row["asserted"]),
            s(&row["rep"]).unwrap(),
            s(&row["expr"]),
            s(&row["merge"]).unwrap(),
            lk,
        );
        assert_eq!(
            c.undetermined,
            row["undetermined"].as_bool().unwrap(),
            "{row}"
        );
        assert_eq!(c.basis, row["basis"].as_str().unwrap(), "{row}");
        assert_eq!(c.mergeable, row["mergeable"].as_bool().unwrap(), "{row}");
        let msgs =
            cautious::caution_messages(&c, row["merge"] == "unknown", row["rep"] == "quantile");
        let want: Vec<(String, String)> = row["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| (m[0].as_str().unwrap().into(), m[1].as_str().unwrap().into()))
            .collect();
        assert_eq!(msgs, want);
    }
    for row in fx["only_rises"].as_array().unwrap() {
        let series: Vec<Vec<Option<f64>>> = row["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|xs| xs.as_array().unwrap().iter().map(fl).collect())
            .collect();
        assert_eq!(
            cautious::only_rises(series),
            row["rises"].as_bool().unwrap(),
            "{row}"
        );
    }
}

#[test]
fn unit_checks() {
    for row in load("unit_check").as_array().unwrap() {
        let range = row["range"]
            .as_array()
            .map(|r| (r[0].as_f64().unwrap(), r[1].as_f64().unwrap()));
        let c = unit_check::check_unit(
            s(&row["provided"]).unwrap(),
            s(&row["expected"]),
            s(&row["why"]),
            range,
        );
        assert_eq!(c.problem, os(&row["problem"]), "{row}");
        assert_eq!(c.warning, os(&row["warning"]), "{row}");
        assert_eq!(c.provenance_note, os(&row["note"]), "{row}");
    }
}

fn pair_json(p: Option<(Option<f64>, Option<f64>)>) -> Value {
    p.map_or(Value::Null, |(a, b)| {
        Value::Array(vec![tn_charts::pyd::ofv(a), tn_charts::pyd::ofv(b)])
    })
}

#[test]
fn ycontext_bounds_and_selectors() {
    let fx = load("ycontext");
    for row in fx["bounds"].as_array().unwrap() {
        let t = row["text"].as_str().unwrap();
        let p = ycontext::parse_bounds(t);
        // the fixture encodes inf as a string: compare through the same encoding
        let enc = |x: Option<f64>| match x {
            Some(v) if v.is_infinite() => {
                Value::String(if v > 0.0 { "inf" } else { "-inf" }.into())
            }
            other => tn_charts::pyd::ofv(other),
        };
        let got = p.map_or(Value::Null, |(a, b)| Value::Array(vec![enc(a), enc(b)]));
        assert_eq!(dumps(&got), dumps(&row["parse"]), "{t}");
        assert_eq!(ycontext::canonical_bounds(t), os(&row["canonical"]), "{t}");
        let (a, b) = ycontext::natural_range(Some(t));
        assert_eq!(
            dumps(&Value::Array(vec![enc(a), enc(b)])),
            dumps(&row["natural"]),
            "{t}"
        );
    }
    let _ = pair_json(None);
    for row in fx["selectors"].as_array().unwrap() {
        let e = row["expr"].as_str().unwrap();
        let tup = |p: Option<(String, String)>| p.map(|(a, b)| vec![a, b]);
        let want = |v: &Value| v.as_array().map(|_| strings(v));
        assert_eq!(
            tup(ycontext::selector_parts(e)),
            want(&row["parts"]),
            "{e:?}"
        );
        assert_eq!(
            tup(ycontext::counter_rate_parts(e)),
            want(&row["rate"]),
            "{e:?}"
        );
    }
}

#[test]
fn derived_bounds_rules() {
    let fx = load("derived_bounds");
    let bounds: HashMap<String, Option<String>> = fx["bounds"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), os(v)))
        .collect();
    let nonneg = strings(&fx["nonneg"]);
    let units_: HashMap<String, String> = fx["units"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().into()))
        .collect();
    let bounded: Vec<(String, String)> = fx["bounded_by"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p[0].as_str().unwrap().into(), p[1].as_str().unwrap().into()))
        .collect();
    for row in fx["rows"].as_array().unwrap() {
        let e = row["expr"].as_str().unwrap();
        let got = derived_bounds::derive_bounds(
            e,
            &|m| bounds.get(m).cloned().flatten(),
            &|m| nonneg.iter().any(|n| n == m),
            &|m| units_.get(m).cloned(),
            &|a, b| bounded.iter().any(|(x, y)| x == a && y == b),
        );
        let want = &row["derived"];
        match got {
            None => assert!(want.is_null(), "{e}: want {want}"),
            Some(d) => {
                assert_eq!(d.lo, want["lo"].as_f64().unwrap(), "{e}");
                assert_eq!(d.hi, want["hi"].as_f64().unwrap(), "{e}");
                assert_eq!(d.bounds, want["bounds"].as_str().unwrap(), "{e}");
                assert_eq!(d.basis, want["basis"].as_str().unwrap(), "{e}");
                assert_eq!(d.unit, want["unit"].as_str().unwrap(), "{e}");
                assert_eq!(d.confidence, want["confidence"].as_f64().unwrap(), "{e}");
            }
        }
    }
}

#[test]
fn context_line_exprs() {
    let fx = load("context_lines");
    for row in fx["rows"].as_array().unwrap() {
        let m = row["matchers"].as_str().unwrap();
        let parsed: Vec<Vec<String>> = context_lines::parse_matchers(m)
            .into_iter()
            .map(|(a, b, c)| vec![a, b, c])
            .collect();
        let want: Vec<Vec<String>> = row["parsed"]
            .as_array()
            .unwrap()
            .iter()
            .map(strings)
            .collect();
        assert_eq!(parsed, want, "{m:?}");
        for l in row["lines"].as_array().unwrap() {
            let p = l["params"].as_object().unwrap();
            assert_eq!(
                context_lines::line_matchers(m, p),
                l["line_matchers"].as_str().unwrap(),
                "{m:?} {p:?}"
            );
            assert_eq!(
                context_lines::line_expr("tgt_metric", p, m),
                l["line_expr"].as_str().unwrap(),
                "{m:?} {p:?}"
            );
        }
    }
    for q in fx["qualify"].as_array().unwrap() {
        let names = strings(&q["names"]).into_iter().collect();
        assert_eq!(
            context_lines::qualify(
                q["expr"].as_str().unwrap(),
                &names,
                q["matchers"].as_str().unwrap()
            ),
            q["out"].as_str().unwrap(),
            "{q}"
        );
    }
    for w in fx["swap"].as_array().unwrap() {
        assert_eq!(
            context_lines::swap_metric(
                w["expr"].as_str().unwrap(),
                w["old"].as_str().unwrap(),
                w["new"].as_str().unwrap()
            ),
            os(&w["out"]),
            "{w}"
        );
    }
    for p in fx["percent"].as_array().unwrap() {
        let j = p["join_on"].as_array().map(|_| strings(&p["join_on"]));
        assert_eq!(
            context_lines::percent_of_limit("p", "b", j.as_deref()),
            p["pct"].as_str().unwrap()
        );
        assert_eq!(
            context_lines::headroom("p", "b", j.as_deref()),
            p["head"].as_str().unwrap()
        );
    }
}

fn result_matches(
    got: Result<Vec<String>, tn_model::ValueError>,
    row: &Value,
    what: &impl std::fmt::Display,
) {
    match got {
        Ok(ws) => assert_eq!(
            Value::Array(ws.into_iter().map(Value::String).collect()),
            row["ok"],
            "{what}: {row}"
        ),
        Err(e) => assert_eq!(e.0, row["err"].as_str().unwrap_or("<no error>"), "{what}"),
    }
}

#[test]
fn y_views_and_value_stats() {
    for row in load("yview").as_array().unwrap() {
        let b = buckets(&row["buckets"]);
        let st = yview::value_stats(&b, row["rep"].as_str().unwrap(), row["n_min"].as_i64());
        let w = &row["stats"];
        assert!(same_f(st.lo, fl(&w["lo"])), "{row}");
        assert!(same_f(st.hi, fl(&w["hi"])), "{row}");
        assert_eq!(st.quantile, w["quantile"].as_bool().unwrap());
        assert!(same_f(st.meaningful_lo, fl(&w["meaningful_lo"])), "{row}");
        assert!(same_f(st.meaningful_hi, fl(&w["meaningful_hi"])), "{row}");
        assert_eq!(st.low_n, w["low_n"].as_i64().unwrap());
        for c in row["checks"].as_array().unwrap() {
            let view = YView::model_validate(&c["view"]).expect("view");
            let ctx = (!c["ctx"].is_null()).then(|| YContext::model_validate(&c["ctx"]).unwrap());
            result_matches(
                yview::check_view(&view, &st, ctx.as_ref()),
                c,
                &"check_view",
            );
        }
    }
}

fn model_case(model: &str, input: &Value) -> Result<(Value, Value), ValidationError> {
    use tn_charts::dataview::SignalViews;
    use tn_charts::spec::*;
    macro_rules! go {
        ($t:ty) => {
            <$t>::model_validate(input).map(|m| {
                let d = m.model_dump();
                (d.clone(), tn_charts::pyd::exclude_none(d))
            })
        };
    }
    match model {
        "BarSpec" => go!(BarSpec),
        "Window" => go!(Window),
        "Layer" => go!(Layer),
        "YLimit" => go!(YLimit),
        "YReframe" => go!(YReframe),
        "YProfile" => go!(YProfile),
        "YTypical" => go!(YTypical),
        "YContext" => go!(YContext),
        "AssertedBounds" => go!(AssertedBounds),
        "AssertedMetricType" => go!(AssertedMetricType),
        "YAxis" => go!(YAxis),
        "Reference" => go!(Reference),
        "Marginal" => go!(Marginal),
        "Overlays" => go!(Overlays),
        "AutoForm" => go!(AutoForm),
        "GroupRef" => go!(GroupRef),
        "ChartSpec" => go!(ChartSpec),
        "YView" => go!(YView),
        "SignalViews" => go!(SignalViews),
        other => panic!("model {other}"),
    }
}

/// Non-finite floats cannot live in a `serde_json::Value`: the dump has `null` where the
/// fixture has the "NaN"/"inf" strings.
fn has_nonfinite(v: &Value) -> bool {
    match v {
        Value::String(s) => matches!(s.as_str(), "NaN" | "inf" | "-inf"),
        Value::Array(a) => a.iter().any(has_nonfinite),
        Value::Object(o) => o.values().any(has_nonfinite),
        _ => false,
    }
}

#[test]
fn models_validate_and_dump_like_pydantic() {
    let mut checked = 0;
    let mut bad = vec![];
    for case in load("models").as_array().unwrap() {
        let model = case["model"].as_str().unwrap();
        if case["input"].to_string().contains("9223372036854775808") {
            continue; // Python ints have no size limit; i64 is the Rust bound (deviation)
        }
        let got = model_case(model, &case["input"]);
        match (got, case.get("dump")) {
            (Ok((dump, exn)), Some(want)) => {
                if has_nonfinite(want) {
                    continue;
                }
                assert_eq!(dumps(&dump), dumps(want), "{model} {}", case["input"]);
                if let Some(w) = case.get("dump_exclude_none") {
                    assert_eq!(dumps(&exn), dumps(w), "{model} {}", case["input"]);
                }
                checked += 1;
            }
            (Err(e), None) => {
                assert_eq!(
                    dumps(&errors_json(&e)),
                    dumps(&case["errors"]),
                    "{model} {}",
                    case["input"]
                );
                assert_eq!(e.title, model);
                checked += 1;
            }
            (Ok((dump, _)), None) => bad.push(format!(
                "{model} {}: Python refused ({}), Rust accepted {}",
                case["input"], case["errors"], dump
            )),
            (Err(e), Some(_)) => bad.push(format!(
                "{model} {}: Python accepted, Rust refused: {}",
                case["input"],
                e.issues()
            )),
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    assert!(checked > 1000, "{checked}");
}

#[test]
fn auto_spec_and_validate() {
    let fx = load("spec");
    let cat = catalog(&load("units"));
    let cat_lookup = |m: &str| cat.get(m).cloned().unwrap_or_else(|| facts_from_name(m));
    for row in fx["auto"].as_array().unwrap() {
        let lk: units::Lookup = if row["lookup"] == "rule" {
            &facts_from_name
        } else {
            &cat_lookup
        };
        let spec = auto_spec(
            "d1",
            s(&row["expr"]),
            s(&row["unit"]),
            s(&row["prov"]),
            row["rep"].as_str().unwrap(),
            lk,
        );
        assert_eq!(dumps(&spec.model_dump()), dumps(&row["dump"]), "{row}");
        assert_eq!(spec.dump_json(), dumps(&row["dump"]));
    }
    for row in fx["validate"].as_array().unwrap() {
        let spec = ChartSpec::model_validate(&row["spec"]).expect("spec");
        let counts: HashMap<String, i64> = row["counts"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_i64().unwrap()))
            .collect();
        let reps: Option<HashMap<String, String>> = row["reps"].as_object().map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().into()))
                .collect()
        });
        let issues = validate(&spec, &counts, reps.as_ref());
        let got = Value::Array(issues.iter().map(|i| i.model_dump()).collect());
        assert_eq!(dumps(&got), dumps(&row["issues"]), "{row}");
    }
    for (k, want) in fx["offered"].as_object().unwrap() {
        let got: Vec<String> = dataview::offered_views(k)
            .iter()
            .map(|v| v.as_str().to_string())
            .collect();
        assert_eq!(got, strings(want));
    }
}

fn labels(v: &Value) -> Labels {
    v.as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect()
}

fn same_buckets(got: &[Bucket], want: &[Bucket]) -> bool {
    got.len() == want.len()
        && got.iter().zip(want).all(|(a, b)| {
            a.ts_ms == b.ts_ms
                && a.series_id == b.series_id
                && same_f(a.avg, b.avg)
                && same_f(a.min, b.min)
                && same_f(a.max, b.max)
                && a.count == b.count
        })
}

#[test]
fn series_cut_parity() {
    let fx = load("series_cut");
    for row in fx["members"].as_array().unwrap() {
        let ls: Vec<Labels> = row["labels"]
            .as_array()
            .unwrap()
            .iter()
            .map(labels)
            .collect();
        assert_eq!(
            series_cut::member_label(&ls).map(str::to_string),
            os(&row["member"]),
            "{row}"
        );
    }
    for row in fx["rank"].as_array().unwrap() {
        let b = buckets(&row["buckets"]);
        assert_eq!(
            series_cut::rank(&b, &strings(&row["sids"])),
            strings(&row["rank"]),
            "{row}"
        );
    }
    for row in fx["names"].as_array().unwrap() {
        let ls: BTreeMap<String, Labels> = row["labels"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), labels(v)))
            .collect();
        assert_eq!(
            series_cut::names(&strings(&row["sids"]), &ls),
            strings(&row["names"]),
            "{row}"
        );
    }
    for row in fx["notes"].as_array().unwrap() {
        let (k, o) = (strings(&row["keep"]), strings(&row["other"]));
        assert_eq!(
            series_cut::cut_note(&k, &o, 5),
            row["note"].as_str().unwrap()
        );
        assert_eq!(series_cut::listed(&o), row["listed"].as_str().unwrap());
    }
    for row in fx["fold"].as_array().unwrap() {
        let got = series_cut::fold(&buckets(&row["buckets"]), &strings(&row["keep"]));
        assert!(same_buckets(&got, &buckets(&row["out"])), "{row}\n{got:?}");
    }
    for row in fx["split"].as_array().unwrap() {
        // the input rows hold "NaN" strings for NaN: the Rust payload holds no number there,
        // which split skips as Python skips NaN
        let series: Vec<Value> = row["series"].as_array().unwrap().to_vec();
        let got = series_cut::split(&series, &strings(&row["keep"]), &strings(&row["other"]));
        assert_eq!(dumps(&Value::Array(got)), dumps(&row["out"]), "{row}");
    }
}

#[test]
fn indexed_parity() {
    let fx = load("indexed");
    for row in fx["window"].as_array().unwrap() {
        let got = indexed::window_baselines(&buckets(&row["buckets"]));
        let want = row["out"].as_object().unwrap();
        assert_eq!(got.len(), want.len(), "{row}");
        for (k, v) in want {
            assert!(same_f(got[k], fl(v)), "{k}: {:?} vs {v}", got[k]);
        }
    }
    for row in fx["check"].as_array().unwrap() {
        let names: HashMap<String, String> = row["names"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().into()))
            .collect();
        let refb = (!row["ref"].is_null()).then(|| buckets(&row["ref"]));
        let got = indexed::check_index(
            row["baseline"].as_str().unwrap(),
            row["rep"].as_str().unwrap(),
            row["n_min"].as_i64(),
            &buckets(&row["cur"]),
            refb.as_deref(),
            &names,
        );
        result_matches(got, row, &"check_index");
    }
    let sh = &fx["shifted"];
    assert!(same_buckets(
        &indexed::shifted(&buckets(&sh["in"]), 7),
        &buckets(&sh["out"])
    ));
}
