//! Evidence: hypotheses, gaps, the debugging graph and highlights (port of the matching parts
//! of `core/workspace_service.py`, `workspace/objects.py`, `workspace/graph.py` and
//! `core/evidence_discipline.py`). Findings are not ported yet: none can exist in a Rust data
//! dir, so a finding id is always "not found", as it would be in Python for an unknown id.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::events::Tx;
use crate::{objects, panels, workspaces};

pub const STATUSES: [&str; 4] = ["proposed", "supported", "refuted", "inconclusive"];

// graph ------------------------------------------------------------------------------------

pub const NODE_KINDS: [&str; 6] = ["symptom", "hypothesis", "assumption", "finding", "evidence", "gap"];
pub const RELATIONS: [&str; 5] = ["supports", "refutes", "depends_on", "explains", "blocked_by"];
const STALEABLE: [&str; 4] = ["proposed", "assumed", "confirmed", "inconclusive"];

fn statuses(kind: &str) -> &'static [&'static str] {
    match kind {
        "hypothesis" => &["proposed", "confirmed", "refuted", "inconclusive", "stale"],
        "assumption" => &["assumed", "confirmed", "refuted", "stale"],
        _ => &["recorded"],
    }
}

fn endpoints(relation: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match relation {
        "supports" => (&["evidence", "finding"], &["assumption", "finding", "hypothesis"]),
        "refutes" => (
            &["evidence", "finding"],
            &["assumption", "evidence", "finding", "hypothesis"],
        ),
        "depends_on" => (&["assumption", "hypothesis"], &["assumption"]),
        "explains" => (&["hypothesis"], &["hypothesis", "symptom"]),
        _ => (&["assumption", "hypothesis"], &["gap"]),
    }
}

/// A refused graph write: the message is the whole tool error (no hint).
fn graph_error(m: impl Into<String>) -> AppError {
    AppError::Tool(m.into())
}

fn problems(con: &Connection, wid: &str) -> Result<Vec<String>> {
    let mut st = con.prepare("SELECT from_id, to_id FROM edge WHERE workspace = ?1")?;
    let pairs: Vec<(String, String)> = st
        .query_map([wid], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut found = cycles(&pairs);
    let q = |sql: &str| -> Result<Vec<(String, String)>> {
        let mut st = con.prepare(sql)?;
        let rows = st
            .query_map([wid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    };
    for (h, _) in q(
        "SELECT id, NULL FROM node WHERE workspace = ?1 AND status = 'confirmed' AND kind = 'hypothesis' \
         AND NOT EXISTS (SELECT 1 FROM edge WHERE workspace = node.workspace AND to_id = node.id AND relation = 'supports') \
         ORDER BY id",
    )? {
        found.push(format!(
            "{h} is confirmed but nothing supports it: add a supports edge or change its status"
        ));
    }
    for (h, src) in q(
        "SELECT n.id, r.from_id FROM node n JOIN edge r ON r.workspace = n.workspace \
         AND r.to_id = n.id AND r.relation = 'refutes' \
         WHERE n.workspace = ?1 AND n.status = 'confirmed' AND n.kind = 'hypothesis' \
         AND NOT EXISTS (SELECT 1 FROM edge a WHERE a.workspace = n.workspace AND a.to_id = r.from_id AND a.relation = 'refutes') \
         ORDER BY n.id, r.from_id",
    )? {
        found.push(format!(
            "{h} is confirmed but {src} refutes it and nothing refutes {src}: refute {src} with a finding, or change the status"
        ));
    }
    for (n, a) in q("SELECT e.from_id, e.to_id FROM edge e \
         JOIN node f ON f.workspace = e.workspace AND f.id = e.from_id \
         JOIN node t ON t.workspace = e.workspace AND t.id = e.to_id \
         WHERE e.workspace = ?1 AND e.relation = 'depends_on' AND t.status = 'refuted' \
         AND f.status NOT IN ('refuted', 'stale') ORDER BY e.from_id, e.to_id")?
    {
        found.push(format!(
            "{n} depends_on {a}, which is refuted: depend on another assumption, or mark {n} stale"
        ));
    }
    Ok(found)
}

fn cycles(edges: &[(String, String)]) -> Vec<String> {
    let mut out: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
    for (a, b) in edges {
        out.entry(a.as_str()).or_default().push(b.as_str());
    }
    let mut cyclic = Vec::new();
    for start in out.keys() {
        let mut seen = std::collections::HashSet::new();
        let mut todo: Vec<&str> = out[start].clone();
        while let Some(n) = todo.pop() {
            if n == *start {
                cyclic.push(format!(
                    "{start} is on a cycle: the graph must stay acyclic, remove a link"
                ));
                break;
            }
            if seen.insert(n) {
                todo.extend(out.get(n).cloned().unwrap_or_default());
            }
        }
    }
    cyclic
}

pub fn graph_view(con: &Connection, wid: &str) -> Result<Value> {
    let mut st = con.prepare("SELECT id, kind, status FROM node WHERE workspace = ?1 ORDER BY id")?;
    let nodes: Vec<Value> = st
        .query_map([wid], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?, "status": r.get::<_, String>(2)?}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut st = con
        .prepare("SELECT from_id, to_id, relation FROM edge WHERE workspace = ?1 ORDER BY from_id, to_id, relation")?;
    let edges: Vec<Value> = st
        .query_map([wid], |r| {
            Ok(json!({"from": r.get::<_, String>(0)?, "to": r.get::<_, String>(1)?, "relation": r.get::<_, String>(2)?}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({"nodes": nodes, "edges": edges, "problems": problems(con, wid)?}))
}

fn node_kind(con: &Connection, wid: &str, id: &str, given: Option<&str>) -> Result<String> {
    let have: Option<String> = con
        .query_row(
            "SELECT kind FROM node WHERE workspace = ?1 AND id = ?2",
            params![wid, id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(k) = have {
        if let Some(g) = given
            && g != k
        {
            return Err(graph_error(format!("{id} is already a {k}, not a {g}")));
        }
        return Ok(k);
    }
    let kind = match given {
        Some(g) => g.to_string(),
        None => {
            let k: Option<String> = con
                .query_row("SELECT kind FROM objects WHERE id = ?1", [id], |r| r.get(0))
                .optional()?;
            match k {
                Some(k) if ["hypothesis", "finding", "gap"].contains(&k.as_str()) => k,
                _ => {
                    return Err(graph_error(format!(
                        "{id} is not in the graph and is not a hypothesis, finding or gap: pass its kind ({})",
                        NODE_KINDS.join(", ")
                    )));
                }
            }
        }
    };
    if !NODE_KINDS.contains(&kind.as_str()) {
        return Err(graph_error(format!(
            "kind must be one of {}; got {}",
            NODE_KINDS.join(", "),
            crate::pyjson::repr_str(&kind)
        )));
    }
    con.execute(
        "INSERT INTO node (workspace, id, kind, status) VALUES (?1, ?2, ?3, ?4)",
        params![wid, id, kind, statuses(&kind)[0]],
    )?;
    Ok(kind)
}

fn set_node_status(con: &Connection, wid: &str, id: &str, kind: &str, status: &str) -> Result<()> {
    if !statuses(kind).contains(&status) {
        return Err(graph_error(format!(
            "the status of kind {kind} is one of {}; got {}",
            statuses(kind).join(", "),
            crate::pyjson::repr_str(status)
        )));
    }
    con.execute(
        "UPDATE node SET status = ?1 WHERE workspace = ?2 AND id = ?3",
        params![status, wid, id],
    )?;
    if status == "refuted" {
        con.execute(
            "WITH RECURSIVE dependents(id) AS ( \
             SELECT from_id FROM edge WHERE workspace = ?1 AND relation = 'depends_on' AND to_id = ?2 \
             UNION SELECT e.from_id FROM edge e JOIN dependents d ON e.to_id = d.id \
             WHERE e.workspace = ?1 AND e.relation = 'depends_on') \
             UPDATE node SET status = 'stale' WHERE workspace = ?1 \
             AND status IN (?3, ?4, ?5, ?6) AND id IN (SELECT id FROM dependents)",
            params![wid, id, STALEABLE[0], STALEABLE[1], STALEABLE[2], STALEABLE[3]],
        )?;
    }
    Ok(())
}

/// Add an edge (a repeat is a no-op), creating nodes on first mention; refused, with nothing
/// changed, if it leaves the graph unsound.
#[allow(clippy::too_many_arguments)]
pub fn graph_link(
    con: &Connection,
    wid: &str,
    from_id: &str,
    to_id: &str,
    relation: &str,
    from_kind: Option<&str>,
    to_kind: Option<&str>,
    to_status: Option<&str>,
) -> Result<Value> {
    if !RELATIONS.contains(&relation) {
        return Err(graph_error(format!(
            "relation must be one of {}; got {}",
            RELATIONS.join(", "),
            crate::pyjson::repr_str(relation)
        )));
    }
    con.execute_batch("SAVEPOINT graph_link")?;
    let res = (|| {
        let frm = node_kind(con, wid, from_id, from_kind)?;
        let to = node_kind(con, wid, to_id, to_kind)?;
        let (af, at) = endpoints(relation);
        if !af.contains(&frm.as_str()) || !at.contains(&to.as_str()) {
            return Err(graph_error(format!(
                "{relation} links {} to {}; got {from_id} ({frm}) to {to_id} ({to})",
                af.join("/"),
                at.join("/")
            )));
        }
        con.execute(
            "INSERT OR IGNORE INTO edge (workspace, from_id, to_id, relation) VALUES (?1, ?2, ?3, ?4)",
            params![wid, from_id, to_id, relation],
        )?;
        if let Some(s) = to_status {
            set_node_status(con, wid, to_id, &to, s)?;
        }
        let p = problems(con, wid)?;
        if !p.is_empty() {
            return Err(graph_error(p.join("; ")));
        }
        Ok(())
    })();
    if res.is_err() {
        con.execute_batch("ROLLBACK TO graph_link")?;
    }
    con.execute_batch("RELEASE graph_link")?;
    res?;
    graph_view(con, wid)
}

// hypotheses -------------------------------------------------------------------------------

/// The scope of a hypothesis, as `HypothesisScope` dumps it.
pub fn scope_json(text: Option<&str>, sc: Option<&Map<String, Value>>) -> Value {
    match (text, sc) {
        (Some(t), _) => {
            json!({"text": t, "source": null, "selector": null, "time_range": null, "step": null, "aggregation": null})
        }
        (None, Some(s)) => json!({
            "text": null,
            "source": s.get("source").cloned().unwrap_or(Value::Null),
            "selector": s.get("selector").cloned().unwrap_or(Value::Null),
            "time_range": s.get("time_range").cloned().unwrap_or(Value::Null),
            "step": s.get("step").cloned().unwrap_or(Value::Null),
            "aggregation": s.get("aggregation").cloned().unwrap_or(Value::Null),
        }),
        _ => Value::Null,
    }
}

/// `model_dump(exclude_none=True)`.
pub fn exclude_none(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(_, x)| !x.is_null())
                .map(|(k, x)| (k.clone(), exclude_none(x)))
                .collect(),
        ),
        other => other.clone(),
    }
}

impl App {
    fn refuse_in_charts(&self, con: &Connection, wid: &str, what: &str) -> Result<()> {
        if workspaces::get(con, wid)?.kind == "charts" {
            return Err(AppError::invalid(format!(
                "{what} is not available on the Charts page (panels only): promote the panel with \
                 workspace_promote to start an investigation, then record it there"
            )));
        }
        Ok(())
    }

    pub fn hypothesis_create(&self, wid: &str, statement: &str, actor: &str, scope: Value) -> Result<Value> {
        self.tx(|tx| {
            self.refuse_in_charts(tx, wid, "a hypothesis")?;
            if statement.trim().is_empty() {
                return Err(AppError::tool(
                    "invalid arguments: statement: String should have at least 1 character (hint: fix the listed fields)",
                ));
            }
            let now = self.now_ms();
            let id = tn_store::workspace_db::next_id(tx, "h")?;
            let h = json!({
                "id": id, "statement": statement.trim(), "status": "proposed", "author": actor,
                "evidence_for": [], "evidence_against": [], "alternatives_considered": null,
                "status_reason": null, "hidden": false, "hidden_reason": null, "scope": scope,
                "created_at_ms": now, "updated_at_ms": now,
            });
            objects::insert(tx, wid, "hypothesis", &h, None)?;
            let mut payload = json!({"statement": h["statement"]});
            if !scope.is_null() {
                payload["scope"] = exclude_none(&scope);
            }
            self.log.append(tx, wid, actor, "hypothesis.created", Some(&id), payload)?;
            Ok(h)
        })
    }

    fn get_hypothesis(&self, con: &Connection, id: &str) -> Result<Value> {
        objects::with_evidence(con, objects::get(con, "hypothesis", id)?)
    }

    /// Set a hypothesis' status; Claude's verdicts are gated, the user's are theirs.
    #[allow(clippy::too_many_arguments)]
    pub fn hypothesis_status(
        &self,
        wid: &str,
        id: &str,
        status: &str,
        actor: &str,
        note: Option<&str>,
        alternatives: Option<&str>,
        reason: Option<&str>,
    ) -> Result<Value> {
        self.tx(|tx| {
            if alternatives.is_some_and(|a| a.trim().is_empty()) {
                return Err(AppError::invalid("alternatives_considered must not be empty"));
            }
            if reason.is_some_and(|r| r.trim().is_empty()) {
                return Err(AppError::invalid("reason must not be empty"));
            }
            if status == "supported" && actor != "user" {
                self.check_support(tx, wid, id, alternatives)?;
            }
            if (status == "refuted" || status == "inconclusive") && actor != "user" {
                let h = self.get_hypothesis(tx, id)?;
                let ids = |k: &str| -> Vec<String> {
                    h[k].as_array()
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                        .unwrap_or_default()
                };
                let p = ruled_out_problems(id, status, &ids("evidence_for"), &ids("evidence_against"), reason, note);
                if !p.is_empty() {
                    return Err(AppError::invalid(format!(
                        "cannot mark {id} {status}: {}.",
                        p.join("; ")
                    )));
                }
            }
            let said = note.map(str::trim).filter(|n| !n.is_empty());
            let stored = reason.or(if status == "refuted" || status == "inconclusive" {
                said
            } else {
                None
            });
            let mut h = self.get_hypothesis(tx, id)?;
            let old = h["status"].clone();
            h["status"] = json!(status);
            h["updated_at_ms"] = json!(self.now_ms());
            h["status_reason"] = json!(stored);
            if let Some(a) = alternatives {
                h["alternatives_considered"] = json!(a);
            }
            objects::update(tx, wid, id, &h)?;
            let mut payload = json!({"from": old, "to": status, "note": note});
            if let Some(a) = alternatives {
                payload["alternatives_considered"] = json!(a);
            }
            if let Some(r) = reason {
                payload["reason"] = json!(r);
            }
            self.log
                .append(tx, wid, actor, "hypothesis.status_changed", Some(id), payload)?;
            self.get_hypothesis(tx, id)
        })
    }

    fn check_support(&self, con: &Connection, wid: &str, id: &str, alternatives: Option<&str>) -> Result<()> {
        let h = self.get_hypothesis(con, id)?;
        let all = objects::hypotheses(con, wid)?;
        // a subject is an entity value or metric name the workspace has queried: proven absent
        // here, or refused as not ported (the PromQL matcher reading is not ported)
        self.no_subjects(&all)?;
        // others count when they have evidence against them or name a subject: neither can hold
        let others: Vec<(String, String)> = all
            .iter()
            .filter(|o| o["id"] != h["id"])
            .filter(|o| o["evidence_against"].as_array().is_some_and(|a| !a.is_empty()))
            .map(|o| {
                (
                    o["id"].as_str().unwrap_or_default().to_string(),
                    o["status"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        let evidence_for: Vec<String> = h["evidence_for"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let alts = alternatives
            .map(String::from)
            .or_else(|| h["alternatives_considered"].as_str().map(String::from));
        let mut out = vec![format!(
            "{id} names no concrete subject: a supported hypothesis says which service, resource or metric it \
             is about (a label value or metric the workspace has queried). Record a sharper hypothesis naming \
             it (hypothesis_create); a vague one does not count as a ruled-out alternative"
        )];
        if evidence_for.is_empty() {
            out.push(format!(
                "{id} has no finding for it: record one with finding_create(hypothesis=..., stance='for')"
            ));
        }
        let ruled = others.iter().any(|(_, st)| st == "refuted" || st == "inconclusive");
        if !ruled && alts.as_deref().map(str::trim).unwrap_or("").is_empty() {
            out.push(
                "no alternative considered: record the competing explanation as a hypothesis and refute it (or \
                 mark it inconclusive) with evidence, or pass alternatives_considered saying which alternatives \
                 you ruled out and how"
                    .into(),
            );
        }
        Err(AppError::invalid(format!(
            "cannot mark {id} supported: {}.",
            out.join("; ")
        )))
    }

    /// Prove that no hypothesis in `hs` names a concrete subject (`evidence_discipline.subjects`)
    /// without porting its PromQL and prose matching: the Rust daemon's datasets are inline or
    /// imported (code expressions, never read as queries, and no catalog has their source), so
    /// only an entity label value of their series can be a subject. A statement containing no
    /// spelling of any such value names none; anything else fails loudly as not yet ported.
    fn no_subjects(&self, hs: &[Value]) -> Result<()> {
        const ENTITY: [&str; 20] = [
            "service_name",
            "service",
            "job",
            "app",
            "application",
            "namespace",
            "deployment",
            "statefulset",
            "daemonset",
            "pod",
            "container",
            "instance",
            "host",
            "hostname",
            "node",
            "cluster",
            "k8s_deployment_name",
            "k8s_pod_name",
            "k8s_namespace_name",
            "service_namespace",
        ];
        let (labels, metas): (Vec<String>, Vec<String>) = self.duck.with(|con| {
            let mut st = con.prepare("SELECT labels FROM series")?;
            let labels = st
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<duckdb::Result<Vec<_>>>()?;
            let mut st = con.prepare("SELECT meta FROM datasets")?;
            let metas = st
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<duckdb::Result<Vec<_>>>()?;
            Ok::<_, AppError>((labels, metas))
        })?;
        let not_ported = || {
            AppError::NotPorted(
                "hypothesis subjects (entity values and metric names a statement names) are not yet ported to \
                 the Rust daemon (TN_DAEMON=rust) for this workspace's data (hint: unset TN_DAEMON)"
                    .into(),
            )
        };
        for m in &metas {
            let m: Value = serde_json::from_str(m)?;
            let source = m["source"].as_str().unwrap_or_default();
            let code = m["expr"].as_str().is_some_and(|e| e.trim().starts_with("code:"));
            if !(source == "inline" || source == "table") || !code && m["representation"] != "table" {
                return Err(not_ported());
            }
        }
        let mut values: Vec<String> = Vec::new();
        for l in &labels {
            if let Ok(map) = serde_json::from_str::<Map<String, Value>>(l) {
                for (k, v) in map {
                    if let Some(v) = v.as_str()
                        && ENTITY.contains(&k.as_str())
                        && v.len() >= 2
                    {
                        values.push(v.to_lowercase());
                    }
                }
            }
        }
        if values.is_empty() {
            return Ok(());
        }
        for h in hs {
            let mut text = h["statement"].as_str().unwrap_or_default().to_lowercase();
            if let Some(sel) = h["scope"]["selector"].as_str() {
                text.push(' ');
                text.push_str(&sel.to_lowercase());
            }
            let hit = values.iter().any(|v| {
                [v.clone(), v.replace('-', " "), v.replace('-', ""), v.replace('-', "_")]
                    .iter()
                    .any(|x| text.contains(x.as_str()))
            });
            if hit {
                return Err(not_ported());
            }
        }
        Ok(())
    }

    pub fn hypothesis_hide(
        &self,
        wid: &str,
        id: &str,
        hidden: bool,
        actor: &str,
        reason: Option<&str>,
    ) -> Result<Value> {
        self.tx(|tx| {
            if reason.is_some_and(|r| r.trim().is_empty()) {
                return Err(AppError::invalid("reason must not be empty"));
            }
            let mut h = self.get_hypothesis(tx, id)?;
            let stored = if hidden {
                reason.map(|r| json!(r)).unwrap_or_else(|| h["hidden_reason"].clone())
            } else {
                Value::Null
            };
            h["hidden"] = json!(hidden);
            h["hidden_reason"] = stored;
            h["updated_at_ms"] = json!(self.now_ms());
            objects::update(tx, wid, id, &h)?;
            let mut payload = json!({"hidden": hidden});
            if hidden && let Some(r) = reason.filter(|r| !r.is_empty()) {
                payload["reason"] = json!(r);
            }
            self.log
                .append(tx, wid, actor, "hypothesis.hidden", Some(id), payload)?;
            self.get_hypothesis(tx, id)
        })
    }

    /// Link an existing finding: findings are not ported, so the finding is never found.
    pub fn hypothesis_link_finding(&self, _wid: &str, _id: &str, finding: &str) -> Result<Value> {
        self.with(|con| objects::get(con, "finding", finding))
    }

    pub fn gap_create(&self, wid: &str, data: &Value, actor: &str) -> Result<String> {
        self.tx(|tx| {
            self.refuse_in_charts(tx, wid, "a gap")?;
            let id = tn_store::workspace_db::next_id(tx, "g")?;
            let g = json!({
                "missing_signal": data["missing_signal"], "needed_for": data["needed_for"],
                "suggestion": data.get("suggestion").cloned().unwrap_or(Value::Null),
                "id": id, "author": actor, "created_at_ms": self.now_ms(),
            });
            objects::insert(tx, wid, "gap", &g, None)?;
            self.log.append(
                tx,
                wid,
                actor,
                "gap.created",
                Some(&id),
                json!({"missing_signal": g["missing_signal"], "needed_for": g["needed_for"]}),
            )?;
            Ok(id)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn graph_link(
        &self,
        wid: &str,
        from_id: &str,
        to_id: &str,
        relation: &str,
        actor: &str,
        from_kind: Option<&str>,
        to_kind: Option<&str>,
        to_status: Option<&str>,
    ) -> Result<Value> {
        self.tx(|tx: &Tx<'_>| {
            self.refuse_in_charts(tx, wid, "the debugging graph")?;
            let view = graph_link(tx, wid, from_id, to_id, relation, from_kind, to_kind, to_status)?;
            let mut payload = json!({"relation": relation, "to": to_id});
            if let Some(s) = to_status {
                payload["to_status"] = json!(s);
            }
            self.log
                .append(tx, wid, actor, "graph.linked", Some(from_id), payload)?;
            Ok(view)
        })
    }

    /// `_check_anchor`: an existing p*/a*/h*/f*/g*/c* object id.
    fn check_anchor(&self, con: &Connection, wid: &str, anchor: &str) -> Result<()> {
        let mut cs = anchor.chars();
        let head = cs.next().unwrap_or(' ');
        let rest: String = cs.collect();
        let digits = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
        if !"pahfgc".contains(head) || !digits {
            return Err(AppError::invalid(format!(
                "invalid anchor {}; expected a p*/a*/h*/f*/g*/c* object id",
                crate::pyjson::repr_str(anchor)
            )));
        }
        match head {
            'p' => panels::get(con, anchor).map(|_| ()),
            'a' => objects::get(con, "annotation", anchor).map(|_| ()),
            'h' => objects::get(con, "hypothesis", anchor).map(|_| ()),
            'f' => objects::get(con, "finding", anchor).map(|_| ()),
            'c' => objects::get(con, "code", anchor).map(|_| ()),
            _ => {
                let found = objects::list(con, wid, "gap", true)?.iter().any(|g| g["id"] == anchor);
                if found {
                    Ok(())
                } else {
                    Err(AppError::not_found(format!("gap {anchor} not found")))
                }
            }
        }
    }

    pub fn highlight(
        &self,
        wid: &str,
        object: &str,
        actor: &str,
        note: Option<&str>,
        ttl_ms: Option<i64>,
    ) -> Result<()> {
        self.tx(|tx| {
            self.check_anchor(tx, wid, object)?;
            if ttl_ms.is_some_and(|t| t <= 0) {
                return Err(AppError::invalid("ttl_ms must be positive (or None for until cleared)"));
            }
            let note = note.filter(|n| !n.is_empty());
            self.log.append(
                tx,
                wid,
                actor,
                "object.highlighted",
                Some(object),
                json!({"note": note, "ttl_ms": ttl_ms}),
            )?;
            Ok(())
        })
    }

    pub fn unhighlight(&self, wid: &str, object: &str, actor: &str) -> Result<()> {
        self.tx(|tx| {
            self.check_anchor(tx, wid, object)?;
            self.log
                .append(tx, wid, actor, "object.unhighlighted", Some(object), json!({}))?;
            Ok(())
        })
    }
}

fn ruled_out_problems(
    id: &str,
    status: &str,
    evidence_for: &[String],
    evidence_against: &[String],
    reason: Option<&str>,
    note: Option<&str>,
) -> Vec<String> {
    if !reason.unwrap_or("").trim().is_empty() {
        return vec![];
    }
    // no finding is ever rejected here: findings are not ported
    if status == "refuted" {
        if !evidence_against.is_empty() {
            return vec![];
        }
        return vec![format!(
            "{id} has no finding against it: record the observation that rules it out with \
             finding_create(hypotheses=[{{\"id\": \"{id}\", \"stance\": \"against\"}}], ...) (one finding may also \
             back another hypothesis: add {{\"id\": ..., \"stance\": \"for\"}} to the same list), or pass reason \
             saying what rules it out and citing the findings it rests on"
        )];
    }
    if status == "inconclusive" {
        if !evidence_for.is_empty() || !evidence_against.is_empty() || !note.unwrap_or("").trim().is_empty() {
            return vec![];
        }
        return vec![format!(
            "{id} has no finding linked and no reason: say why it cannot be decided (reason or note), e.g. which \
             signal is missing"
        )];
    }
    vec![]
}

#[cfg(test)]
mod tests {
    use super::cycles;

    #[test]
    fn a_cycle_is_named_once_per_node() {
        let e = |a: &str, b: &str| (a.to_string(), b.to_string());
        let found = cycles(&[e("h1", "a1"), e("a1", "h1"), e("h2", "a1")]);
        assert_eq!(found.len(), 2);
        assert!(found[0].starts_with("a1 is on a cycle"));
    }
}
