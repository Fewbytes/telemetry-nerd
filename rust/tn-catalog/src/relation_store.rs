//! SQLite persistence for relation and binding claims (port of `catalog/relation_store.py`).
//! Relations and bindings live in catalog.db; the gaps bindings raised in workspace.db
//! (`catalog_binding_gaps`).

use std::collections::BTreeMap;

use indexmap::IndexMap;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use crate::Result;
use crate::pyx::{dumps, dumps_sorted};
use crate::relations::{BindingClaim, RelationClaim, ResolvedBinding, ResolvedRelation, winner};

const REL_COLS: &str = "level, source, subject, kind, object, origin, confidence, retracted, params, basis, ts_ms";
const BIND_COLS: &str = "level, source, kind, key, origin, confidence, retracted, roles, join_on, basis, ts_ms";

fn rel(r: &rusqlite::Row<'_>) -> rusqlite::Result<RelationClaim> {
    let params: String = r.get(8)?;
    Ok(RelationClaim {
        level: r.get(0)?,
        source: r.get(1)?,
        subject: r.get(2)?,
        kind: r.get(3)?,
        object: r.get(4)?,
        origin: r.get(5)?,
        confidence: r.get(6)?,
        retracted: r.get::<_, i64>(7)? != 0,
        params: serde_json::from_str(&params).unwrap_or_default(),
        basis: r.get(9)?,
        ts_ms: r.get(10)?,
    })
}

fn bind(r: &rusqlite::Row<'_>) -> rusqlite::Result<BindingClaim> {
    let roles: String = r.get(7)?;
    let join: String = r.get(8)?;
    let roles: Map<String, Value> = serde_json::from_str(&roles).unwrap_or_default();
    Ok(BindingClaim {
        level: r.get(0)?,
        source: r.get(1)?,
        kind: r.get(2)?,
        key: r.get(3)?,
        origin: r.get(4)?,
        confidence: r.get(5)?,
        retracted: r.get::<_, i64>(6)? != 0,
        roles: roles
            .into_iter()
            .map(|(k, v)| (k, v.as_str().map(String::from)))
            .collect(),
        join_on: serde_json::from_str(&join).unwrap_or_default(),
        basis: r.get(9)?,
        ts_ms: r.get(10)?,
    })
}

/// Upsert claims; an identical claim keeps its timestamp. Returns rows written.
pub fn put_relations(con: &Connection, claims: &[RelationClaim]) -> Result<usize> {
    let mut st = con.prepare_cached(&format!(
        "INSERT INTO catalog_relations ({REL_COLS}) VALUES (?,?,?,?,?,?,?,?,?,?,?) \
         ON CONFLICT (level, source, subject, kind, object, origin) DO UPDATE SET \
         confidence = excluded.confidence, retracted = excluded.retracted, \
         params = excluded.params, basis = excluded.basis, ts_ms = excluded.ts_ms \
         WHERE confidence IS NOT excluded.confidence OR retracted IS NOT excluded.retracted \
         OR params IS NOT excluded.params OR basis IS NOT excluded.basis"
    ))?;
    let mut n = 0;
    for c in claims {
        n += st.execute(params![
            c.level,
            c.source,
            c.subject,
            c.kind,
            c.object,
            c.origin,
            c.confidence,
            c.retracted as i64,
            dumps_sorted(&Value::Object(c.params.clone())),
            c.basis,
            c.ts_ms
        ])?;
    }
    Ok(n)
}

/// Resolved relations of a level and source (sorted by subject, kind, object).
pub fn relations(
    con: &Connection,
    level: &str,
    source: &str,
    metric: Option<&str>,
    kind: Option<&str>,
    include_retracted: bool,
) -> Result<Vec<ResolvedRelation>> {
    let mut groups: BTreeMap<(String, String, String), Vec<RelationClaim>> = BTreeMap::new();
    {
        let mut st = con.prepare_cached(&format!(
            "SELECT {REL_COLS} FROM catalog_relations WHERE level = ? AND source = ?"
        ))?;
        let mut rows = st.query(params![level, source])?;
        while let Some(r) = rows.next()? {
            let c = rel(r)?;
            groups
                .entry((c.subject.clone(), c.kind.clone(), c.object.clone()))
                .or_default()
                .push(c);
        }
    }
    let mut out = Vec::new();
    for ((subj, k, obj), claims) in groups {
        if metric.is_some_and(|m| !m.is_empty() && m != subj && m != obj)
            || kind.is_some_and(|kd| !kd.is_empty() && kd != k)
        {
            continue;
        }
        let win = winner(&claims).expect("a group has a claim").clone();
        if win.retracted && !include_retracted {
            continue;
        }
        let contested = claims.iter().any(|c| c.retracted != win.retracted);
        out.push(ResolvedRelation {
            subject: subj,
            kind: k,
            object: obj,
            winner: win,
            contested,
            claims,
        });
    }
    Ok(out)
}

pub fn put_binding(con: &Connection, c: &BindingClaim) -> Result<()> {
    con.execute(
        &format!(
            "INSERT INTO catalog_bindings ({BIND_COLS}) VALUES (?,?,?,?,?,?,?,?,?,?,?) \
             ON CONFLICT (level, source, kind, key, origin) DO UPDATE SET \
             confidence = excluded.confidence, retracted = excluded.retracted, \
             roles = excluded.roles, join_on = excluded.join_on, basis = excluded.basis, \
             ts_ms = excluded.ts_ms"
        ),
        params![
            c.level,
            c.source,
            c.kind,
            c.key,
            c.origin,
            c.confidence,
            c.retracted as i64,
            dumps_sorted(&c.roles_json()),
            dumps(&serde_json::json!(c.join_on)),
            c.basis,
            c.ts_ms
        ],
    )?;
    Ok(())
}

fn same_roles(a: &[(String, Option<String>)], b: &[(String, Option<String>)]) -> bool {
    let m = |x: &[(String, Option<String>)]| x.iter().cloned().collect::<BTreeMap<_, _>>();
    m(a) == m(b)
}

/// Resolved bindings of a level and source (sorted by kind, key).
pub fn bindings(
    con: &Connection,
    level: &str,
    source: &str,
    kind: Option<&str>,
    key: Option<&str>,
    include_retracted: bool,
) -> Result<Vec<ResolvedBinding>> {
    let mut groups: BTreeMap<(String, String), Vec<BindingClaim>> = BTreeMap::new();
    {
        let mut st = con.prepare_cached(&format!(
            "SELECT {BIND_COLS} FROM catalog_bindings WHERE level = ? AND source = ?"
        ))?;
        let mut rows = st.query(params![level, source])?;
        while let Some(r) = rows.next()? {
            let c = bind(r)?;
            groups.entry((c.kind.clone(), c.key.clone())).or_default().push(c);
        }
    }
    let mut out = Vec::new();
    for ((k, ky), claims) in groups {
        if kind.is_some_and(|kd| !kd.is_empty() && kd != k) || key.is_some_and(|x| !x.is_empty() && x != ky) {
            continue;
        }
        let win = winner(&claims).expect("a group has a claim").clone();
        if win.retracted && !include_retracted {
            continue;
        }
        let contested = claims
            .iter()
            .any(|c| c.retracted != win.retracted || !same_roles(&c.roles, &win.roles));
        out.push(ResolvedBinding {
            kind: k,
            key: ky,
            winner: win,
            contested,
            claims,
        });
    }
    Ok(out)
}

pub fn binding_gap(
    con: &Connection,
    level: &str,
    source: &str,
    kind: &str,
    key: &str,
    role: &str,
) -> Result<Option<String>> {
    Ok(con
        .prepare_cached(
            "SELECT gap_id FROM catalog_binding_gaps \
             WHERE level = ? AND source = ? AND kind = ? AND key = ? AND role = ?",
        )?
        .query_row(params![level, source, kind, key, role], |r| r.get(0))
        .optional()?)
}

/// role -> gap id for the gaps this binding has raised.
pub fn binding_gaps(
    con: &Connection,
    level: &str,
    source: &str,
    kind: &str,
    key: &str,
) -> Result<IndexMap<String, String>> {
    let mut st = con.prepare_cached(
        "SELECT role, gap_id FROM catalog_binding_gaps \
         WHERE level = ? AND source = ? AND kind = ? AND key = ?",
    )?;
    Ok(st
        .query_map(params![level, source, kind, key], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn set_binding_gap(
    con: &Connection,
    level: &str,
    source: &str,
    kind: &str,
    key: &str,
    role: &str,
    gap_id: &str,
) -> Result<()> {
    con.execute(
        "INSERT OR REPLACE INTO catalog_binding_gaps VALUES (?, ?, ?, ?, ?, ?)",
        params![level, source, kind, key, role, gap_id],
    )?;
    Ok(())
}
