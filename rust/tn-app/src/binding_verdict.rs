//! binding_verdict, daemon side (port of `core/verdict_ops.py` `VerdictOps.verdict` and
//! `TelemetryService.binding_verdict`, bead czt.4): a USE / RED / Little's law binding (or a
//! panel group) resolved and planned as show_binding does, each role fetched for now and for k
//! reference windows of the same length, the Little's law check run where the binding has all
//! three signals; the judging itself (`verdict.judge`, spec 2.7) runs in the compute process. A
//! panel group's roles get the verdict badges.

use std::sync::Arc;

use futures::future::join_all;
use serde_json::{Map, Value, json};
use tn_model::pyjson::py_str;
use tn_model::time::{TimeRange, iso, parse_time};

use crate::app::App;
use crate::binding_show::{Resolved, fetch, grid_step, plans, resolve, role_crash};
use crate::binding_view::{RolePlan, sel};
use crate::compute::{LONG_DEADLINE, Request};
use crate::dataset_store;
use crate::diagnostics::{cycle_shifts, default_k};
use crate::error::{AppError, Result};
use crate::littles::{LittlesArgs, check_littles_law};
use crate::objects;

const REFERENCES: [&str; 5] = ["auto", "previous", "day", "week", "profile"];
const LITTLES_ROLES: [&str; 3] = ["arrival_rate", "latency", "concurrency"];

/// What `binding_verdict` is asked to judge.
#[derive(Clone, Debug)]
pub struct VerdictArgs {
    pub source: String,
    pub kind: Option<String>,
    pub key: Option<String>,
    pub group: Option<String>,
    pub suggestion: Option<String>,
    pub start: String,
    pub end: String,
    pub step: String,
    pub reference: String,
    pub tz: String,
    /// in the order given
    pub matchers: Vec<(String, String)>,
    pub error_matcher: Option<String>,
    pub alpha: f64,
    pub actor: String,
}

/// One role's fetched datasets (`_Role`).
#[derive(Default)]
struct RoleState {
    now: Option<String>,
    refs: Vec<Option<String>>,
    error: Option<String>,
    notes: Vec<String>,
}

/// `_scheme`: the reference scheme and why it was chosen.
fn scheme(app: &App, reference: &str, source: &str, plans: &[RolePlan]) -> Result<(String, String)> {
    let asked = match reference {
        "previous" => Some("previous"),
        "day" => Some("1d"),
        "week" => Some("1w"),
        _ => None,
    };
    if let Some(s) = asked {
        return Ok((s.into(), format!("reference={reference} (asked)")));
    }
    let mut periods: Vec<String> = vec![];
    for p in plans {
        for e in [&p.expr, &p.den, &p.num].into_iter().flatten() {
            if !e.is_empty() {
                periods.extend(crate::profiles::periods(app, source, e)?);
            }
        }
    }
    let has = |x: &str| periods.iter().any(|p| p == x);
    if has("hour_of_week") {
        return Ok((
            "1w".into(),
            "the cached operating profile is weekly (hour_of_week)".into(),
        ));
    }
    if has("hour_of_day") {
        return Ok((
            "1d".into(),
            "the cached operating profile is daily (hour_of_day)".into(),
        ));
    }
    if reference == "profile" {
        return Err(AppError::invalid(
            "reference='profile' needs a seasonal operating profile of the roles' expressions and none is cached \
             (hint: operating_profile(<a role's expr>) first, or reference='previous' / 'day' / 'week')",
        ));
    }
    Ok((
        "previous".into(),
        "no seasonal operating profile cached: the preceding time ranges".into(),
    ))
}

/// `dataclasses.asdict(RolePlan)`.
fn plan_json(p: &RolePlan) -> Value {
    json!({
        "role": p.role, "metric": p.metric, "form": p.form, "question": p.question, "expr": p.expr,
        "selector": p.selector, "by": p.by, "num": p.num, "den": p.den, "notes": p.notes,
        "unresolved": p.unresolved, "unit": p.unit, "bounds": p.bounds.map(|(lo, hi)| vec![lo, hi]),
    })
}

/// A role's failure as the verdict reports it (ROLE_FAILURES: the message; else a crash). Not
/// ported fails the call: the Rust daemon never answers differently.
pub(crate) fn role_error(role: &str, e: AppError, doing: &str) -> Result<String> {
    match e {
        e @ AppError::NotPorted(_) => Err(e),
        e @ AppError::Internal(_) => Ok(role_crash(role, &e, doing)),
        e => Ok(e.message().to_string()),
    }
}

/// `BindingOps.check_littles`'s arguments: check_littles_law on a Little's law binding's
/// metrics over `rng`, by its join_on (show_binding's model panel, binding_verdict's
/// model_check).
pub(crate) fn littles_args(
    source: &str,
    b: &Resolved,
    infos: &[(String, crate::binding_view::MetricInfo)],
    mt: &[(String, String)],
    rng: TimeRange,
    actor: &str,
) -> Result<LittlesArgs> {
    let selector = |r: &str| -> Result<String> {
        let name = infos
            .iter()
            .find(|(x, _)| x == r)
            .map(|(_, i)| i.name.clone())
            .unwrap_or_default();
        sel(&name, mt, None)
    };
    Ok(LittlesArgs {
        source: source.into(),
        binding: None,
        arrival_rate: Some(selector(LITTLES_ROLES[0])?),
        latency: Some(selector(LITTLES_ROLES[1])?),
        concurrency: Some(selector(LITTLES_ROLES[2])?),
        concurrency_source: None,
        by: Some(b.join_on.clone()),
        start: rng.start_ms.to_string(),
        end: rng.end_ms.to_string(),
        window: "auto".into(),
        warmup: None,
        latency_unit: None,
        arrivals: "auto".into(),
        matchers: None,
        actor: actor.into(),
    })
}

/// `_littles`: check_littles_law over the binding's window, by its join_on (the concurrency
/// role's model_check).
#[allow(clippy::too_many_arguments)]
async fn littles_model(
    app: &Arc<App>,
    wid: &str,
    source: &str,
    b: &Resolved,
    infos: &[(String, crate::binding_view::MetricInfo)],
    mt: &[(String, String)],
    rng: TimeRange,
    actor: &str,
) -> Result<Value> {
    let args = littles_args(source, b, infos, mt, rng, actor);
    let out = match args {
        Ok(a) => check_littles_law(app, wid, a).await,
        Err(e) => Err(e),
    };
    let out = match out {
        Ok(o) => o,
        Err(e) => return Ok(json!({"error": role_error("check", e, "checking")?})),
    };
    let t = &out["total"];
    let get = |k: &str| t.get(k).cloned().unwrap_or(Value::Null);
    Ok(json!({
        "summary": out["summary"], "discrepancy": out["discrepancy"],
        "verdict": out["verdict"], "classification": out["classification"],
        "warnings": out["warnings"], "variation": out["variation"],
        "ratio": get("ratio"), "ci95": get("ci95"),
        "L": get("L"), "lambda_W": get("lambda_W"), "W_s": get("W_s"),
        "window": out["window"], "dataset": out["datasets"]["concurrency"],
        "evidence": t.get("evidence").cloned().unwrap_or_else(|| json!([])),
        "note": "check_littles_law (czt.2): the discrepancy L - λW with its measurement interval; systematic \
                 offset = measurement system, transient windows = special or common cause; its own 5% FWER, not a \
                 test in this family",
    }))
}

/// `VerdictOps.job_datasets`: every dataset a judge job reads.
fn job_datasets(roles: &[(String, RoleState)]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for (_, st) in roles {
        for d in st.now.iter().chain(st.refs.iter().flatten()) {
            if !out.contains(d) {
                out.push(d.clone());
            }
        }
    }
    out
}

/// `TelemetryService.binding_verdict` / `VerdictOps.verdict`: the verdict wire (compute's).
/// `wid`: the call's scope (the group's own workspace when `a.group` names one: R3).
pub async fn binding_verdict(app: &Arc<App>, wid: &str, mut a: VerdictArgs) -> Result<Value> {
    app.need_model("binding_verdict")?;
    crate::sources::ensure_resolution(app, &a.source).await?;
    if !REFERENCES.contains(&a.reference.as_str()) {
        return Err(AppError::invalid(format!(
            "reference is one of {}",
            REFERENCES.join(", ")
        )));
    }
    if !(0.0 < a.alpha && a.alpha <= 0.2) {
        return Err(AppError::invalid(
            "alpha is the family-wise error rate: 0 < alpha <= 0.2",
        ));
    }
    let wid = wid.to_string();
    let g: Option<Value> = match a.group.clone().filter(|g| !g.is_empty()) {
        Some(gid) => {
            let w = wid.clone();
            Some(app.blocking(move |app| app.group_get(&w, &gid)).await?)
        }
        None => None,
    };
    if let Some(g) = &g {
        a.source = py_str(&g["source"]);
        a.kind = g["kind"].as_str().map(String::from);
        a.key = g["key"].as_str().map(String::from);
        a.suggestion = if g["basis"].as_str() == Some("suggestion") {
            g["suggestion"].as_str().map(String::from)
        } else {
            None
        };
        a.matchers = g["matchers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), py_str(v)))
            .collect();
        a.error_matcher = g["error_matcher"].as_str().map(String::from);
    }
    let (source, kind, key, sid) = (a.source.clone(), a.kind.clone(), a.key.clone(), a.suggestion.clone());
    let b = app
        .blocking(move |app| resolve(app, &source, kind.as_deref(), key.as_deref(), sid.as_deref()))
        .await?;
    let mt = a.matchers.clone();
    let (source, b2, mt2, em) = (a.source.clone(), b.clone(), mt.clone(), a.error_matcher.clone());
    let (infos, plans) = app
        .blocking(move |app| plans(app, &source, &b2, &mt2, em.as_deref()))
        .await?;
    let res_ms = app.source(&a.source)?.resolution_ms();
    let (rng, step_ms) = match &g {
        Some(g) => (
            TimeRange::new(
                g["start_ms"].as_i64().unwrap_or_default(),
                g["end_ms"].as_i64().unwrap_or_default(),
            )?,
            g["step_ms"].as_i64().unwrap_or_default(),
        ),
        None => {
            let now = app.now_ms();
            let rng = TimeRange::new(parse_time(&a.start, now)?, parse_time(&a.end, now)?)?;
            (rng, grid_step(rng, &a.step, res_ms, &plans)?)
        }
    };
    let (source, ref_plans, reference) = (a.source.clone(), plans.clone(), a.reference.clone());
    let (scheme, basis) = app
        .blocking(move |app| scheme(app, &reference, &source, &ref_plans))
        .await?;
    let k = default_k(&scheme);
    let panels: Vec<(String, String)> = g
        .as_ref()
        .and_then(|g| g["roles"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let pid = r["panel"].as_str().filter(|p| !p.is_empty())?;
            Some((py_str(&r["role"]), pid.to_string()))
        })
        .collect();

    // now: each role's group panel dataset, else fetched as show_binding does
    let now_of = |p: &RolePlan| {
        let pid = panels.iter().find(|(r, _)| *r == p.role).map(|(_, pid)| pid.clone());
        let (app, wid, source, actor) = (app.clone(), wid.clone(), a.source.clone(), a.actor.clone());
        let p = p.clone();
        async move {
            match pid {
                Some(pid) => {
                    app.blocking(move |app| {
                        let panel = app.ws(&wid, |con| crate::panels::get(con, &pid))?;
                        panel
                            .datasets
                            .first()
                            .cloned()
                            .ok_or_else(|| AppError::Internal("list index out of range".into()))
                    })
                    .await
                }
                None => Ok(fetch(&app, &wid, &source, &p, rng, step_ms, &actor).await?.dataset),
            }
        }
    };
    let got = join_all(plans.iter().map(now_of)).await;
    let mut roles: Vec<(String, RoleState)> = vec![];
    for (p, x) in plans.iter().zip(got) {
        let mut st = RoleState::default();
        match x {
            Ok(d) => st.now = Some(d),
            Err(e) => st.error = Some(role_error(&p.role, e, "fetching")?),
        }
        roles.push((p.role.clone(), st));
    }
    let Some(first) = roles.iter().find_map(|(_, st)| st.now.clone()) else {
        let why: Vec<String> = roles
            .iter()
            .map(|(r, st)| format!("{r}: {}", st.error.clone().unwrap_or_else(|| "None".into())))
            .collect();
        return Err(AppError::invalid(format!(
            "no role could be fetched: {}",
            why.join("; ")
        )));
    };
    let f = first.clone();
    let m0 = app.blocking(move |app| dataset_store::meta(app, &f)).await?;
    let step = m0.step_ms;
    let n = if m0.end_ms >= m0.start_ms {
        (m0.end_ms - m0.start_ms) / step + 1
    } else {
        0
    };
    let (g0, glast) = (m0.start_ms, m0.start_ms + (n - 1) * step);
    let span = n * step;
    let shifts = cycle_shifts(g0, &scheme, k, &a.tz, span, step)?;
    let windows: Vec<Value> = shifts
        .iter()
        .map(|s| json!([iso(g0 - step - s), iso(glast - s)]))
        .collect();

    // the k reference windows of each fetched role (None where one could not be fetched)
    let ref_of = |p: RolePlan, shift: i64| {
        let (app, wid, source, actor) = (app.clone(), wid.clone(), a.source.clone(), a.actor.clone());
        async move {
            let r = match TimeRange::new(g0 - shift, glast - shift) {
                Ok(w) => fetch(&app, &wid, &source, &p, w, step, &actor).await,
                Err(e) => Err(AppError::from(e)),
            };
            match r {
                Ok(got) => Ok(Some(got.dataset)),
                Err(e @ AppError::NotPorted(_)) => Err(e),
                Err(e) => {
                    if matches!(e, AppError::Internal(_)) {
                        tracing::error!("fetching a reference window of the {} role failed: {e}", p.role);
                    }
                    Ok(None)
                }
            }
        }
    };
    let live: Vec<usize> = (0..roles.len()).filter(|&i| roles[i].1.now.is_some()).collect();
    let mut futs = vec![];
    for &i in &live {
        let p = plans.iter().find(|p| p.role == roles[i].0).cloned().unwrap_or_default();
        for &s in &shifts {
            futs.push(ref_of(p.clone(), s));
        }
    }
    let mut fetched = join_all(futs).await.into_iter();
    for &i in &live {
        let st = &mut roles[i].1;
        for _ in 0..shifts.len() {
            st.refs.push(fetched.next().transpose()?.flatten());
        }
        let missing = st.refs.iter().filter(|d| d.is_none()).count();
        if missing > 0 {
            st.notes
                .push(format!("{missing} of {k} reference time ranges could not be fetched"));
        }
    }

    let has = |r: &str| infos.iter().any(|(x, _)| x == r);
    let model = if b.kind == "littles_law" && LITTLES_ROLES.iter().all(|r| has(r)) {
        littles_model(app, &wid, &a.source, &b, &infos, &mt, rng, &a.actor).await?
    } else {
        Value::Null
    };
    let mut plans_json = Map::new();
    for p in &plans {
        plans_json.insert(p.role.clone(), plan_json(p));
    }
    let mut roles_json = Map::new();
    for (r, st) in &roles {
        roles_json.insert(
            r.clone(),
            json!({"now": st.now, "refs": st.refs, "error": st.error, "notes": st.notes}),
        );
    }
    let mut unfilled = Map::new();
    for (r, _) in &b.roles {
        if let Some(u) = b.unfilled.get(r) {
            unfilled.insert(r.clone(), Value::Object(u.clone()));
        }
    }
    let job = json!({
        "source": a.source, "first": first, "shifts": shifts, "k": k,
        "res_ms": res_ms, "scheme": scheme, "basis": basis, "tz": a.tz, "alpha": a.alpha,
        "windows": windows, "model": model, "group": g.as_ref().map(|g| g["id"].clone()),
        "order": plans.iter().map(|p| p.role.clone()).collect::<Vec<_>>(),
        "plans": plans_json,
        "roles": roles_json,
        "binding": {
            "kind": b.kind, "key": b.key, "basis": b.basis, "suggestion": b.suggestion,
            "roles": b.roles.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>(),
            "unfilled": unfilled,
        },
    });
    let inputs = job_datasets(&roles);
    let out = app
        .blocking(move |app| {
            let mut req = Request::new("verdict.judge", inputs, json!({"job": job}), "binding_verdict");
            req.deadline = Some(LONG_DEADLINE);
            req.parents = true;
            Ok(app.compute_call(req)?.0)
        })
        .await?;
    if let Some(g) = g {
        let (out2, alpha, actor) = (out.clone(), a.alpha, a.actor.clone());
        app.blocking(move |app| annotate(app, &wid, g, &out2, alpha, &actor))
            .await?;
    }
    Ok(out)
}

/// `_annotate`: the group's roles get their verdict badges, the group the summary.
fn annotate(app: &App, wid: &str, mut g: Value, out: &Value, alpha: f64, actor: &str) -> Result<()> {
    let roles = &out["roles"];
    if let Some(rs) = g["roles"].as_array_mut() {
        for r in rs.iter_mut() {
            let Some(d) = roles
                .get(py_str(&r["role"]))
                .filter(|d| d["status"].as_str() != Some("gap"))
            else {
                continue;
            };
            let text = match d.get("text").filter(|t| crate::pyjson::truthy(Some(t))) {
                Some(t) => t.clone(),
                None => d.get("error").cloned().unwrap_or(Value::Null),
            };
            let mut v = Map::new();
            v.insert("status".into(), d["status"].clone());
            v.insert("direction".into(), d.get("direction").cloned().unwrap_or(Value::Null));
            v.insert("pattern".into(), d.get("pattern").cloned().unwrap_or(Value::Null));
            v.insert("text".into(), text);
            v.insert("at_capacity".into(), json!(crate::pyjson::truthy(d.get("at_capacity"))));
            for k in ["source", "onset"] {
                if let Some(x) = d.get(k).filter(|x| crate::pyjson::truthy(Some(x))) {
                    v.insert(k.into(), x.clone());
                }
            }
            r["verdict"] = Value::Object(v);
        }
    }
    let summary = &out["summary"];
    g["verdict"] = json!({
        "text": summary["text"], "first": summary.get("first").cloned().unwrap_or(Value::Null),
        "moved": summary["moved"], "reference": out["reference"]["label"], "alpha": alpha,
        "at_ms": app.now_ms(),
    });
    let gid = py_str(&g["id"]);
    app.ws_tx(wid, |tx| {
        objects::update(tx, &gid, &g)?;
        app.log.append(
            tx,
            actor,
            "panel_group.updated",
            Some(&gid),
            json!({"verdict": summary["moved"]}),
        )?;
        Ok(())
    })
}
