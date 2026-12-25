//! A metric set: caller-supplied series drawn together as one panel group, one line panel per
//! member on one shared time axis (port of `core/metric_set.py`,
//! `TelemetryService.plot_metric_set` and the MCP `group_summary`). Members keep their own step,
//! unit and y scale and are never resampled onto each other.

use serde_json::{Map, Value, json};
use tn_charts::spec::GroupRef;
use tn_model::calendar::{CalendarStep, calendar_slots, calendar_step};
use tn_model::time::{format_duration, iso};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::objects;
use crate::plot::{Asserted, inline_grid, show_inline};
use crate::plot_table::{
    InlineSeries, MAX_SERIES_PER_PANEL, check_label, check_line_series_count, csv_inline_series, over_limit,
    parse_inline_series, parse_plot_columns, parse_plot_matrix, refuse, with_time_axis,
};
use crate::pyjson::{py_str, repr_str};

pub const MAX_SET_MEMBERS: usize = 6;
pub const METRIC_SET_KIND: &str = "metric_set";
const ACTOR: &str = "claude";
const INLINE_SOURCE: &str = "inline";
/// `PlotReason` values: a refusal that opens with one is a PlotTableError
const REASONS: &[&str] = &[
    "empty",
    "ragged",
    "not_finite",
    "duplicate_label",
    "missing_label",
    "over_limit",
    "ts_not_increasing",
    "ts_unparseable",
    "csv_unsupported_delimiter",
    "csv_malformed",
    "kind_shape_mismatch",
    "unknown_kind",
    "refused_form",
    "compute_unavailable",
    "not_positive",
    "bad_interval",
];

struct SetMember {
    name: String,
    role: Option<Value>,
    unit: Option<String>,
    series: Vec<InlineSeries>,
    start_ms: i64,
    end_ms: i64,
    step_ms: i64,
    calendar: Option<CalendarStep>,
}

impl SetMember {
    fn step_label(&self) -> String {
        match &self.calendar {
            Some(c) => c.label.clone(),
            None => format_duration(self.step_ms),
        }
    }

    /// Role notes: role, then per series n and missing, then the member's step and coverage.
    fn describe(&self) -> Result<Vec<String>> {
        let mut notes = Vec::new();
        if let Some(r) = self.role.as_ref().filter(|r| crate::pyjson::truthy(Some(r))) {
            notes.push(format!("role: {}", py_str(r)));
        }
        if let Some(cal) = &self.calendar {
            let expected = calendar_slots(self.start_ms, self.end_ms, cal).map_err(|e| AppError::tool(e.0))?;
            for s in &self.series {
                let gone: Vec<i64> = expected.iter().copied().filter(|t| !s.ts_ms.contains(t)).collect();
                let at = if gone.is_empty() {
                    String::new()
                } else {
                    format!(
                        " (at {})",
                        gone.iter()
                            .map(|t| iso(*t)[..10].to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                notes.push(format!("{}: n={}, missing={}{at}", s.label, s.values.len(), gone.len()));
            }
        } else {
            let slots = (self.end_ms - self.start_ms) / self.step_ms + 1;
            for s in &self.series {
                notes.push(format!(
                    "{}: n={}, missing={}",
                    s.label,
                    s.values.len(),
                    slots - s.values.len() as i64
                ));
            }
        }
        notes.push(format!(
            "step {}, coverage {} to {}",
            self.step_label(),
            iso(self.start_ms),
            iso(self.end_ms)
        ));
        Ok(notes)
    }
}

/// The member's lines and every stamp it sampled, a null row included.
fn member_series(m: &Map<String, Value>, now_ms: i64) -> Result<(Vec<InlineSeries>, Vec<i64>)> {
    if let Some(raw) = m.get("series").filter(|v| !v.is_null()) {
        let list: Vec<Map<String, Value>> = match raw {
            Value::Array(items) => items
                .iter()
                .map(|i| i.as_object().cloned().unwrap_or_default())
                .collect(),
            _ => vec![],
        };
        let series = parse_inline_series(&list, now_ms)?;
        let stamps = series.iter().flat_map(|s| s.ts_ms.iter().copied()).collect();
        return Ok((series, stamps));
    }
    let table = match &m["data"] {
        Value::Object(cols) => parse_plot_columns(cols, None, true, MAX_SERIES_PER_PANEL, false)?,
        Value::Array(rows) => parse_plot_matrix(rows, None, None, true, MAX_SERIES_PER_PANEL)?,
        _ => return Err(refuse("empty", "matrix holds no rows")),
    };
    let table = with_time_axis(table)?;
    let stamps = table.time_ms.clone().unwrap_or_default();
    Ok((csv_inline_series(&table)?, stamps))
}

/// A member's refusal, named: "<reason>: set member 'x': ..." or "set member 'x': ...".
fn named(e: AppError, name: &str) -> AppError {
    let AppError::Tool(msg) = &e else { return e };
    for r in REASONS {
        if let Some(rest) = msg.strip_prefix(&format!("{r}: ")) {
            return AppError::tool(format!("{r}: set member {}: {rest}", repr_str(name)));
        }
    }
    AppError::tool(format!("set member {}: {msg}", repr_str(name)))
}

fn parse_metric_set(raw: &[Map<String, Value>], now_ms: i64) -> Result<Vec<SetMember>> {
    if raw.is_empty() {
        return Err(refuse("empty", "set must hold at least one member"));
    }
    if raw.len() > MAX_SET_MEMBERS {
        return Err(over_limit(
            "members per set (split into two sets)",
            MAX_SET_MEMBERS,
            raw.len(),
            None,
        ));
    }
    let mut members: Vec<SetMember> = Vec::new();
    for (i, m) in raw.iter().enumerate() {
        let name = m.get("name").map_or(String::new(), py_str).trim().to_string();
        let taken: Vec<&str> = members.iter().map(|x| x.name.as_str()).collect();
        check_label(&name, &format!("set member {i}"), &taken)?;
        let has = |k: &str| m.get(k).is_some_and(|v| !v.is_null());
        if has("series") == has("data") {
            return Err(refuse(
                "kind_shape_mismatch",
                format!("set member {}: pass exactly one of series or data", repr_str(&name)),
            ));
        }
        let (series, stamps) = member_series(m, now_ms).map_err(|e| named(e, &name))?;
        check_line_series_count(series.len()).map_err(|e| named(e, &name))?;
        let (start, end, step) = inline_grid(&stamps).map_err(|e| named(e, &name))?;
        members.push(SetMember {
            name,
            role: m.get("role").cloned().filter(|r| !r.is_null()),
            unit: m.get("unit").filter(|u| !u.is_null()).map(py_str),
            series,
            start_ms: start,
            end_ms: end,
            step_ms: step,
            calendar: calendar_step(&stamps),
        });
    }
    Ok(members)
}

fn shared_calendar_label(members: &[SetMember]) -> Option<String> {
    let mut labels: Vec<Option<String>> = members
        .iter()
        .map(|m| m.calendar.as_ref().map(|c| c.label.clone()))
        .collect();
    labels.sort();
    labels.dedup();
    if labels.len() == 1 {
        labels.pop().flatten()
    } else {
        None
    }
}

fn role_json(name: &str, members: usize, notes: &[String], panel: &str) -> Value {
    json!({
        "role": name,
        "metric": null,
        "panel": panel,
        "form": null,
        "view": "lines",
        "members": members,
        "notes": notes,
        "suggestion": null,
        "why": null,
        "where": null,
        "gap": null,
        "error": null,
        "verdict": null,
    })
}

/// `plot_metric_set`: every member is validated before anything is drawn. Returns the stored
/// panel group (as `PanelGroup.model_dump()`).
pub fn plot_metric_set(app: &App, wid: &str, question: &str, raw: &[Map<String, Value>]) -> Result<Value> {
    let parsed = parse_metric_set(raw, app.now_ms())?;
    let mut group = app.tx(|tx| {
        let id = tn_store::workspace_db::next_id(tx, "pg")?;
        let g = json!({
            "id": id,
            "kind": METRIC_SET_KIND,
            "key": question,
            "source": INLINE_SOURCE,
            "author": ACTOR,
            "created_at_ms": app.now_ms(),
            "start_ms": parsed.iter().map(|m| m.start_ms).min(),
            "end_ms": parsed.iter().map(|m| m.end_ms).max(),
            "step_ms": parsed.iter().map(|m| m.step_ms).min(),
            "calendar_step": shared_calendar_label(&parsed),
            "basis": "supplied",
            "binding_origin": null,
            "suggestion": null,
            "join_on": [],
            "matchers": {},
            "error_matcher": null,
            "roles": [],
            "notes": [],
            "closed": false,
            "reframed_from": null,
            "verdict": null,
        });
        objects::insert(tx, wid, "panel_group", &g, None)?;
        app.log.append(
            tx,
            wid,
            ACTOR,
            "panel_group.created",
            Some(&id),
            json!({"kind": METRIC_SET_KIND, "key": question, "panels": []}),
        )?;
        Ok(g)
    })?;
    let gid = group["id"].as_str().unwrap_or_default().to_string();
    let mut roles = Vec::new();
    for m in &parsed {
        let notes = m.describe()?;
        let gref = GroupRef {
            id: gid.clone(),
            role: m.name.clone(),
        };
        let res = show_inline(
            app,
            wid,
            question,
            &m.series,
            m.unit.as_deref(),
            &Asserted::default(),
            Some(&gref),
        )?;
        roles.push(role_json(&m.name, m.series.len(), &notes, &res.panel.id));
    }
    let mut notes = vec!["supplied by caller: not evidence about a system".to_string()];
    let mut shapes: Vec<(String, i64, i64)> = parsed.iter().map(|m| (m.step_label(), m.start_ms, m.end_ms)).collect();
    shapes.sort();
    shapes.dedup();
    if shapes.len() > 1 {
        notes.push(
            "members differ in step or coverage: each is drawn at its own step on the shared time axis, nothing is \
             resampled onto another member"
                .into(),
        );
    }
    group["roles"] = json!(roles);
    group["notes"] = json!(notes);
    app.tx(|tx| {
        objects::update(tx, wid, &gid, &group)?;
        app.log.append(
            tx,
            wid,
            ACTOR,
            "panel_group.updated",
            Some(&gid),
            json!({"roles": roles.len()}),
        )?;
        Ok(())
    })?;
    Ok(group)
}

fn group_basis(g: &Value) -> String {
    match g["basis"].as_str() {
        Some("suggestion") => py_str(&g["suggestion"]),
        Some("supplied") => "supplied by caller".into(),
        _ => format!("binding ({})", py_str(&g["binding_origin"])),
    }
}

/// The MCP `group_summary`: panel ids per role, how each is drawn, gaps.
pub fn group_summary(g: &Value, ui_url: &str) -> Value {
    let mut roles = Map::new();
    let mut gaps = Vec::new();
    for r in g["roles"].as_array().cloned().unwrap_or_default() {
        let role = py_str(&r["role"]);
        if r["view"] == "gap" {
            roles.insert(
                role.clone(),
                json!({"gap": r["gap"], "suggest": r["suggestion"], "why": r["why"]}),
            );
            gaps.push(json!(role));
            continue;
        }
        let mut d = Map::new();
        d.insert("metric".into(), r["metric"].clone());
        d.insert("form".into(), r["form"].clone());
        d.insert("view".into(), r["view"].clone());
        if crate::pyjson::truthy(r.get("panel")) {
            d.insert("panel".into(), r["panel"].clone());
        }
        if !r["members"].is_null() {
            d.insert("members".into(), r["members"].clone());
        }
        if crate::pyjson::truthy(r.get("error")) {
            d.insert("error".into(), r["error"].clone());
        }
        if crate::pyjson::truthy(r.get("notes")) {
            d.insert("notes".into(), r["notes"].clone());
        }
        roles.insert(role, Value::Object(d));
    }
    let mut out = Map::new();
    out.insert("group".into(), g["id"].clone());
    out.insert("url".into(), json!(format!("{ui_url}/#/group/{}", py_str(&g["id"]))));
    out.insert("kind".into(), g["kind"].clone());
    out.insert("key".into(), g["key"].clone());
    out.insert("basis".into(), json!(group_basis(g)));
    out.insert(
        "range".into(),
        json!({"start": iso(g["start_ms"].as_i64().unwrap_or(0)), "end": iso(g["end_ms"].as_i64().unwrap_or(0))}),
    );
    out.insert(
        "step".into(),
        json!(format_duration(g["step_ms"].as_i64().unwrap_or(0))),
    );
    out.insert("roles".into(), Value::Object(roles));
    out.insert("gaps".into(), json!(gaps));
    if crate::pyjson::truthy(g.get("notes")) {
        out.insert("notes".into(), g["notes"].clone());
    }
    Value::Object(out)
}
