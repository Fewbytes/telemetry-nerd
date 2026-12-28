//! Evidence: hypotheses, gaps, the debugging graph and highlights (port of the matching parts
//! of `core/workspace_service.py`, `workspace/objects.py`, `workspace/graph.py` and
//! `core/evidence_discipline.py`). Findings are in `findings.rs`.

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
    let mut st = con.prepare("SELECT id, kind, status, label FROM node WHERE workspace = ?1 ORDER BY id")?;
    let nodes: Vec<Value> = st
        .query_map([wid], |r| {
            let mut n =
                json!({"id": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?, "status": r.get::<_, String>(2)?});
            if let Some(l) = r.get::<_, Option<String>>(3)? {
                n["label"] = json!(l);
            }
            Ok(n)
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

/// Kinds of node the caller names in its own words: each gets a minted `n_` id, and the
/// caller's text is its label (the same text names the same node again).
pub const NAMED_KINDS: [&str; 3] = ["symptom", "assumption", "evidence"];

fn check_kind(kind: &str) -> Result<()> {
    if NODE_KINDS.contains(&kind) {
        return Ok(());
    }
    Err(graph_error(format!(
        "kind must be one of {}; got {}",
        NODE_KINDS.join(", "),
        crate::pyjson::repr_str(kind)
    )))
}

fn insert_node(con: &Connection, wid: &str, id: &str, kind: &str, label: Option<&str>) -> Result<()> {
    con.execute(
        "INSERT INTO node (workspace, id, kind, status, label) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![wid, id, kind, statuses(kind)[0], label],
    )?;
    Ok(())
}

/// The node `text` names, made on first mention: its (id, kind). `text` is an object id (a
/// hypothesis, finding or gap is a node of that kind; a panel or dataset an evidence node), a
/// minted node id (`n_...`), or, with `given` one of [`NAMED_KINDS`], the caller's own words.
fn resolve_node(app: &App, con: &Connection, wid: &str, text: &str, given: Option<&str>) -> Result<(String, String)> {
    use tn_model::ids::{Kind, ObjRef};
    if let Some(g) = given {
        check_kind(g)?;
    }
    let mismatch = |id: &str, k: &str| -> Result<()> {
        match given {
            Some(g) if g != k => Err(graph_error(format!("{id} is already a {k}, not a {g}"))),
            _ => Ok(()),
        }
    };
    let have: Option<String> = con
        .query_row(
            "SELECT kind FROM node WHERE workspace = ?1 AND id = ?2",
            params![wid, text],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(k) = have {
        mismatch(text, &k)?;
        return Ok((text.to_string(), k));
    }
    let Ok(r) = ObjRef::parse(text) else {
        let label = text.trim();
        let Some(kind) = given.filter(|g| NAMED_KINDS.contains(g)) else {
            return Err(graph_error(format!(
                "{} is not a node id: name a new {} node by passing its kind, or pass a hypothesis, finding or gap id",
                crate::pyjson::repr_str(text),
                NAMED_KINDS.join(", ")
            )));
        };
        if label.is_empty() {
            return Err(graph_error(format!("a {kind} node needs a name")));
        }
        let named: Option<String> = con
            .query_row(
                "SELECT id FROM node WHERE workspace = ?1 AND kind = ?2 AND label = ?3",
                params![wid, kind, label],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = named {
            return Ok((id, kind.to_string()));
        }
        let id = app.mint(Kind::Node);
        insert_node(con, wid, &id, kind, Some(label))?;
        return Ok((id, kind.to_string()));
    };
    let kind = match r.kind() {
        Kind::Hypothesis | Kind::Finding | Kind::Gap => {
            let k = r.kind().name();
            let found: Option<String> = con
                .query_row("SELECT kind FROM objects WHERE id = ?1", [text], |r| r.get(0))
                .optional()?;
            if found.as_deref() != Some(k) {
                return Err(graph_error(format!("{k} {text} not found")));
            }
            k
        }
        Kind::Panel | Kind::Dataset => "evidence",
        Kind::Node => return Err(graph_error(format!("node {text} not found"))),
        other => {
            return Err(graph_error(format!(
                "{text} is a {other}, not a graph node: link hypotheses, findings, gaps, evidence (a panel or \
                 dataset), or symptom / assumption / evidence nodes named by kind"
            )));
        }
    };
    mismatch(text, kind)?;
    insert_node(con, wid, text, kind, None)?;
    Ok((text.to_string(), kind.to_string()))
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
    app: &App,
    con: &Connection,
    wid: &str,
    from: &str,
    to: &str,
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
        let (from_id, frm) = resolve_node(app, con, wid, from, from_kind)?;
        let (to_id, to) = resolve_node(app, con, wid, to, to_kind)?;
        let (from_id, to_id) = (from_id.as_str(), to_id.as_str());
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
        Ok((from_id.to_string(), to_id.to_string()))
    })();
    if res.is_err() {
        con.execute_batch("ROLLBACK TO graph_link")?;
    }
    con.execute_batch("RELEASE graph_link")?;
    let (from_id, to_id) = res?;
    let mut view = graph_view(con, wid)?;
    view["linked"] = json!({"from": from_id, "to": to_id, "relation": relation});
    Ok(view)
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
            let id = self.mint(tn_model::ids::Kind::Hypothesis);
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
                let rejected = self.rejected_findings(tx, wid)?;
                let p = ruled_out_problems(
                    id,
                    status,
                    &ids("evidence_for"),
                    &ids("evidence_against"),
                    &rejected,
                    reason,
                    note,
                );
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
        let rejected = self.rejected_findings(con, wid)?;
        let ids = |h: &Value, k: &str| -> Vec<String> {
            h[k].as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default()
        };
        // a ruled-out alternative counts when it is concrete (names a subject) or was ruled out
        // by evidence against it: a vague statement set aside is not an alternative considered
        let mut others: Vec<(String, String)> = vec![];
        for o in objects::hypotheses(con, wid)? {
            if o["id"] == h["id"] {
                continue;
            }
            let counts = !ids(&o, "evidence_against").is_empty()
                || !self
                    .hypothesis_subjects(
                        con,
                        o["statement"].as_str().unwrap_or_default(),
                        o["scope"]["selector"].as_str(),
                    )?
                    .is_empty();
            if counts {
                others.push((
                    o["id"].as_str().unwrap_or_default().to_string(),
                    o["status"].as_str().unwrap_or_default().to_string(),
                ));
            }
        }
        let subject = self.hypothesis_subjects(
            con,
            h["statement"].as_str().unwrap_or_default(),
            h["scope"]["selector"].as_str(),
        )?;
        let alts = alternatives
            .map(String::from)
            .or_else(|| h["alternatives_considered"].as_str().map(String::from));
        let problems = tn_model::evidence_discipline::support_problems(
            id,
            &subject,
            &ids(&h, "evidence_for"),
            &rejected,
            &others,
            alts.as_deref(),
        );
        if problems.is_empty() {
            return Ok(());
        }
        Err(AppError::invalid(format!(
            "cannot mark {id} supported: {}.",
            problems.join("; ")
        )))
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

    pub fn gap_create(&self, wid: &str, data: &Value, actor: &str) -> Result<String> {
        self.tx(|tx| {
            self.refuse_in_charts(tx, wid, "a gap")?;
            let id = self.mint(tn_model::ids::Kind::Gap);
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
        from: &str,
        to: &str,
        relation: &str,
        actor: &str,
        from_kind: Option<&str>,
        to_kind: Option<&str>,
        to_status: Option<&str>,
    ) -> Result<Value> {
        self.tx(|tx: &Tx<'_>| {
            self.refuse_in_charts(tx, wid, "the debugging graph")?;
            let view = graph_link(self, tx, wid, from, to, relation, from_kind, to_kind, to_status)?;
            let from_id = view["linked"]["from"].as_str().unwrap_or_default().to_string();
            let mut payload = json!({"relation": relation, "to": view["linked"]["to"]});
            if let Some(s) = to_status {
                payload["to_status"] = json!(s);
            }
            self.log
                .append(tx, wid, actor, "graph.linked", Some(&from_id), payload)?;
            Ok(view)
        })
    }

    /// `_check_anchor`: an existing panel, annotation, hypothesis, finding, gap or code run id.
    pub(crate) fn check_anchor(&self, con: &Connection, wid: &str, anchor: &str) -> Result<()> {
        use tn_model::ids::Kind;
        let kind = tn_model::ids::ObjRef::parse(anchor).map(|r| r.kind()).ok();
        let Some(kind) = kind.filter(|k| {
            matches!(
                k,
                Kind::Panel | Kind::Annotation | Kind::Hypothesis | Kind::Finding | Kind::Gap | Kind::Code
            )
        }) else {
            return Err(AppError::invalid(format!(
                "invalid anchor {}; expected a p_/a_/h_/f_/g_/c_ object id",
                crate::pyjson::repr_str(anchor)
            )));
        };
        match kind {
            Kind::Panel => panels::get(con, anchor).map(|_| ()),
            Kind::Annotation => objects::get(con, "annotation", anchor).map(|_| ()),
            Kind::Hypothesis => objects::get(con, "hypothesis", anchor).map(|_| ()),
            Kind::Finding => objects::get(con, "finding", anchor).map(|_| ()),
            Kind::Code => objects::get(con, "code", anchor).map(|_| ()),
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
    rejected: &std::collections::BTreeSet<String>,
    reason: Option<&str>,
    note: Option<&str>,
) -> Vec<String> {
    if !reason.unwrap_or("").trim().is_empty() {
        return vec![];
    }
    let against: Vec<&String> = evidence_against.iter().filter(|f| !rejected.contains(*f)).collect();
    if status == "refuted" {
        if !against.is_empty() {
            return vec![];
        }
        let rej = if evidence_against.is_empty() {
            ""
        } else {
            " the user has not rejected"
        };
        return vec![format!(
            "{id} has no finding against it{rej}: record the observation that rules it out with \
             finding_create(hypotheses=[{{\"id\": \"{id}\", \"stance\": \"against\"}}], ...) (one finding may also \
             back another hypothesis: add {{\"id\": ..., \"stance\": \"for\"}} to the same list), or pass reason \
             saying what rules it out and citing the findings it rests on"
        )];
    }
    if status == "inconclusive" {
        let standing = evidence_for
            .iter()
            .chain(evidence_against)
            .any(|f| !rejected.contains(f));
        if standing || !note.unwrap_or("").trim().is_empty() {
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
