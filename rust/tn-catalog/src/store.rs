//! SQLite persistence for catalog claims, the metric inventory and name-template families
//! (port of `catalog/store.py`). Every function runs on the caller's connection.

use std::collections::{BTreeSet, HashMap};

use indexmap::IndexMap;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::families::Detection;
use crate::models::{CatalogEntry, Claim, RelearnDiff, ordered};
use crate::pyx::{dumps, repr_str};
use crate::{CatalogError, Result};

pub const CLAIM_COLS: &str = "field, value, origin, confidence, verified_by, citation, ts_ms";

fn claim_of(r: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<Claim> {
    let raw: String = r.get(at + 1)?;
    Ok(Claim {
        field: r.get(at)?,
        value: serde_json::from_str(&raw).unwrap_or(Value::Null),
        origin: r.get(at + 2)?,
        confidence: r.get(at + 3)?,
        verified_by: r.get(at + 4)?,
        citation: r.get(at + 5)?,
        ts_ms: r.get(at + 6)?,
    })
}

/// The claims stored for one metric in `table` (no family inheritance).
pub fn claims_rows(con: &Connection, table: &str, source: &str, metric: &str) -> rusqlite::Result<Vec<Claim>> {
    let mut st = con.prepare_cached(&format!(
        "SELECT {CLAIM_COLS} FROM {table} WHERE source = ? AND metric = ?"
    ))?;
    st.query_map(params![source, metric], |r| claim_of(r, 0))?.collect()
}

const UPSERT: &str = "INSERT INTO catalog_claims \
    (source, metric, field, origin, value, confidence, verified_by, citation, ts_ms) \
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
    ON CONFLICT (source, metric, field, origin) DO UPDATE SET \
    value = excluded.value, confidence = excluded.confidence, \
    verified_by = excluded.verified_by, citation = excluded.citation, \
    ts_ms = excluded.ts_ms";

/// Insert or replace this origin's claim on the field; other origins are untouched.
pub fn put_claim(con: &Connection, source: &str, metric: &str, claim: &Claim) -> Result<()> {
    con.execute(
        "INSERT INTO catalog_metrics (source, metric, first_seen_ms, last_seen_ms, present) \
         VALUES (?, ?, ?, ?, 1) ON CONFLICT (source, metric) DO NOTHING",
        params![source, metric, claim.ts_ms, claim.ts_ms],
    )?;
    con.execute(
        UPSERT,
        params![
            source,
            metric,
            claim.field,
            claim.origin,
            dumps(&claim.value),
            claim.confidence,
            claim.verified_by,
            claim.citation,
            claim.ts_ms
        ],
    )?;
    Ok(())
}

/// Upsert many claims; one whose value, confidence and citation are unchanged is left alone
/// (its timestamp stays). Metrics must already be in the inventory. Returns rows changed.
pub fn put_claims_bulk<'a>(
    con: &Connection,
    source: &str,
    rows: impl IntoIterator<Item = (&'a str, &'a Claim)>,
) -> Result<usize> {
    let mut st = con.prepare_cached(&format!(
        "{UPSERT} WHERE value IS NOT excluded.value OR confidence IS NOT excluded.confidence \
         OR citation IS NOT excluded.citation"
    ))?;
    let mut n = 0;
    for (metric, c) in rows {
        n += st.execute(params![
            source,
            metric,
            c.field,
            c.origin,
            dumps(&c.value),
            c.confidence,
            c.verified_by,
            c.citation,
            c.ts_ms
        ])?;
    }
    Ok(n)
}

/// `LIKE` with its wildcards escaped (ESCAPE '\').
pub fn like(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// Present metric names (optionally under a prefix), alphabetical, without loading claims.
pub fn names(con: &Connection, source: &str, prefix: Option<&str>, limit: i64) -> Result<Vec<String>> {
    let pat = like(prefix.unwrap_or("")) + "%";
    let mut st = con.prepare_cached(
        "SELECT metric FROM catalog_metrics WHERE source = ? AND present = 1 \
         AND metric LIKE ? ESCAPE '\\' ORDER BY metric LIMIT ?",
    )?;
    Ok(st
        .query_map(params![source, pat, limit], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn has_metric(con: &Connection, source: &str, metric: &str) -> Result<bool> {
    Ok(con
        .prepare_cached("SELECT 1 FROM catalog_metrics WHERE source = ? AND metric = ?")?
        .query_row(params![source, metric], |_| Ok(()))
        .optional()?
        .is_some())
}

fn family_of(con: &Connection, source: &str, metric: &str) -> Result<Option<String>> {
    Ok(con
        .prepare_cached("SELECT family FROM catalog_metrics WHERE source = ? AND metric = ?")?
        .query_row(params![source, metric], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten())
}

/// The metric's claims; a family member with none of its own inherits its family's.
pub fn claims_for(con: &Connection, source: &str, metric: &str) -> Result<Vec<Claim>> {
    let rows = claims_rows(con, "catalog_claims", source, metric)?;
    if rows.is_empty()
        && let Some(fam) = family_of(con, source, metric)?.filter(|f| !f.is_empty())
    {
        return Ok(claims_rows(con, "catalog_claims", source, &fam)?);
    }
    Ok(rows)
}

fn entry_of(source: &str, metric: &str, first: i64, last: i64, present: bool, claims: Vec<Claim>) -> CatalogEntry {
    let mut by_field: IndexMap<String, Vec<Claim>> = IndexMap::new();
    for c in claims {
        by_field.entry(c.field.clone()).or_default().push(c);
    }
    let ranked: IndexMap<String, Vec<Claim>> = by_field.into_iter().map(|(f, cs)| (f, ordered(cs))).collect();
    CatalogEntry {
        source: source.into(),
        metric: metric.into(),
        present,
        first_seen_ms: first,
        last_seen_ms: last,
        fields: ranked.iter().map(|(f, cs)| (f.clone(), cs[0].clone())).collect(),
        claims: ranked,
        family: None,
        dimension: None,
        is_family: false,
        family_members: None,
        inherited_from: None,
    }
}

type Meta = (i64, i64, bool, Option<String>, Option<String>, bool);

/// One metric's entry; NotFound when the catalog has never seen it.
pub fn entry(con: &Connection, source: &str, metric: &str) -> Result<CatalogEntry> {
    let meta: Option<Meta> = con
        .prepare_cached(
            "SELECT first_seen_ms, last_seen_ms, present, family, dimension, is_family \
             FROM catalog_metrics WHERE source = ? AND metric = ?",
        )?
        .query_row(params![source, metric], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })
        .optional()?;
    let Some((first, last, present, family, dimension, is_family)) = meta else {
        return Err(CatalogError::not_found(format!(
            "no catalog entry for {} on source {}",
            repr_str(metric),
            repr_str(source)
        )));
    };
    let claims = claims_for(con, source, metric)?;
    let has_claims = !claims.is_empty();
    let mut e = entry_of(source, metric, first, last, present, claims);
    e.family = family;
    e.dimension = dimension;
    e.is_family = is_family;
    if e.is_family {
        e.family_members = Some(con.query_row(
            "SELECT COUNT(*) FROM catalog_metrics WHERE source = ? AND family = ?",
            params![source, metric],
            |r| r.get(0),
        )?);
    } else if e.family.as_deref().is_some_and(|f| !f.is_empty())
        && has_claims
        && con
            .query_row(
                "SELECT 1 FROM catalog_claims WHERE source = ? AND metric = ? LIMIT 1",
                params![source, metric],
                |_| Ok(()),
            )
            .optional()?
            .is_none()
    {
        e.inherited_from = e.family.clone();
    }
    Ok(e)
}

/// Entries without family members by default: a family stands for its members.
pub fn list_entries(
    con: &Connection,
    source: &str,
    present_only: bool,
    include_members: bool,
) -> Result<Vec<CatalogEntry>> {
    let metas: Vec<(String, i64, i64, bool)> = {
        let mut st = con.prepare(&format!(
            "SELECT metric, first_seen_ms, last_seen_ms, present FROM catalog_metrics \
             WHERE source = ? {} ORDER BY metric",
            if include_members { "" } else { "AND family IS NULL" }
        ))?;
        st.query_map([source], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut claims: HashMap<String, Vec<Claim>> = HashMap::new();
    {
        let mut st = con.prepare(&format!(
            "SELECT metric, {CLAIM_COLS} FROM catalog_claims WHERE source = ?"
        ))?;
        let mut rows = st.query([source])?;
        while let Some(r) = rows.next()? {
            let m: String = r.get(0)?;
            claims.entry(m).or_default().push(claim_of(r, 1)?);
        }
    }
    Ok(metas
        .into_iter()
        .filter(|m| m.3 || !present_only)
        .map(|(m, first, last, present)| {
            let cs = claims.remove(&m).unwrap_or_default();
            entry_of(source, &m, first, last, present, cs)
        })
        .collect())
}

/// Reconcile the metric inventory with a fresh listing. `complete=false` (a partial
/// discovery) never marks metrics removed: absence from a partial listing proves nothing.
pub fn relearn(con: &Connection, source: &str, names: &[String], now_ms: i64, complete: bool) -> Result<RelearnDiff> {
    let seen: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let known: HashMap<String, bool> = {
        let mut st = con.prepare("SELECT metric, present FROM catalog_metrics WHERE source = ? AND is_family = 0")?;
        st.query_map([source], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    let new: Vec<String> = seen
        .iter()
        .filter(|m| !known.contains_key(**m))
        .map(|m| m.to_string())
        .collect();
    let returned: Vec<String> = seen
        .iter()
        .filter(|m| known.get(**m) == Some(&false))
        .map(|m| m.to_string())
        .collect();
    let mut removed: Vec<String> = if complete {
        known
            .iter()
            .filter(|(m, p)| **p && !seen.contains(m.as_str()))
            .map(|(m, _)| m.clone())
            .collect()
    } else {
        Vec::new()
    };
    removed.sort();
    {
        let mut ins = con.prepare_cached(
            "INSERT INTO catalog_metrics (source, metric, first_seen_ms, last_seen_ms, present) VALUES (?, ?, ?, ?, 1)",
        )?;
        for m in &new {
            ins.execute(params![source, m, now_ms, now_ms])?;
        }
        let mut upd = con.prepare_cached(
            "UPDATE catalog_metrics SET present = 1, last_seen_ms = ? WHERE source = ? AND metric = ?",
        )?;
        for m in seen.iter().filter(|m| known.contains_key(**m)) {
            upd.execute(params![now_ms, source, m])?;
        }
        let mut gone = con.prepare_cached("UPDATE catalog_metrics SET present = 0 WHERE source = ? AND metric = ?")?;
        for m in &removed {
            gone.execute(params![source, m])?;
        }
    }
    Ok(RelearnDiff { new, removed, returned })
}

// name-template families -----------------------------------------------------------------

fn strings(con: &Connection, sql: &str, source: &str) -> Result<BTreeSet<String>> {
    let mut st = con.prepare_cached(sql)?;
    Ok(st.query_map([source], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

pub fn rejected(con: &Connection, source: &str) -> Result<BTreeSet<String>> {
    strings(
        con,
        "SELECT template FROM catalog_family_rejections WHERE source = ?",
        source,
    )
}

pub fn confirmed(con: &Connection, source: &str) -> Result<BTreeSet<String>> {
    strings(
        con,
        "SELECT template FROM catalog_families WHERE source = ? AND status = 'confirmed'",
        source,
    )
}

/// `FamilyStore.apply` counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Applied {
    pub families: usize,
    pub members: usize,
    pub rejected: usize,
}

fn drop_family(con: &Connection, source: &str, t: &str) -> Result<()> {
    con.execute(
        "UPDATE catalog_metrics SET family = NULL, dimension = NULL WHERE source = ? AND family = ?",
        params![source, t],
    )?;
    con.execute(
        "DELETE FROM catalog_metrics WHERE source = ? AND metric = ? AND is_family = 1",
        params![source, t],
    )?;
    con.execute(
        "DELETE FROM catalog_claims WHERE source = ? AND metric = ?",
        params![source, t],
    )?;
    con.execute(
        "DELETE FROM catalog_families WHERE source = ? AND template = ?",
        params![source, t],
    )?;
    Ok(())
}

/// Record detected families and memberships. Rejected templates are ignored; confirmed
/// families keep their status. Members no longer in a detected family are released, except
/// those of confirmed families.
pub fn families_apply(con: &Connection, source: &str, detection: &Detection, now_ms: i64) -> Result<Applied> {
    let rejected = rejected(con, source)?;
    let confirmed = confirmed(con, source)?;
    let fams: Vec<_> = detection
        .families
        .iter()
        .filter(|f| !rejected.contains(&f.template))
        .collect();
    let keep: BTreeSet<&str> = fams.iter().map(|f| f.template.as_str()).collect();
    let assign: Vec<(&String, &(String, String))> = detection
        .assignment
        .iter()
        .filter(|(_, ta)| keep.contains(ta.0.as_str()))
        .collect();
    let old = strings(con, "SELECT template FROM catalog_families WHERE source = ?", source)?;
    for t in old
        .iter()
        .filter(|t| !keep.contains(t.as_str()) && !confirmed.contains(*t))
    {
        drop_family(con, source, t)?;
    }
    for f in &fams {
        con.execute(
            "INSERT INTO catalog_metrics (source, metric, first_seen_ms, last_seen_ms, present, is_family) \
             VALUES (?, ?, ?, ?, 1, 1) ON CONFLICT (source, metric) DO UPDATE SET \
             last_seen_ms = excluded.last_seen_ms, present = 1, is_family = 1",
            params![source, f.template, now_ms, now_ms],
        )?;
        con.execute(
            "INSERT INTO catalog_families (source, template, members, distinct_dims, status, ts_ms) \
             VALUES (?, ?, ?, ?, 'detected', ?) ON CONFLICT (source, template) DO UPDATE SET \
             members = excluded.members, distinct_dims = excluded.distinct_dims, ts_ms = excluded.ts_ms",
            params![source, f.template, f.members as i64, f.distinct as i64, now_ms],
        )?;
    }
    con.execute(
        "UPDATE catalog_metrics SET family = NULL, dimension = NULL \
         WHERE source = ? AND family IS NOT NULL AND family IN \
         (SELECT template FROM catalog_families WHERE source = ? AND status != 'confirmed')",
        params![source, source],
    )?;
    {
        let mut st =
            con.prepare_cached("UPDATE catalog_metrics SET family = ?, dimension = ? WHERE source = ? AND metric = ?")?;
        for (n, (t, d)) in &assign {
            st.execute(params![t, d, source, n])?;
        }
    }
    Ok(Applied {
        families: fams.len(),
        members: assign.len(),
        rejected: detection
            .families
            .iter()
            .map(|f| &f.template)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|t| rejected.contains(*t))
            .count(),
    })
}

/// `FamilyStore.list`: undecided first, then by size.
pub fn families_list(con: &Connection, source: &str) -> Result<Vec<Value>> {
    let mut st = con.prepare_cached(
        "SELECT template, members, distinct_dims, status, decided_by FROM catalog_families \
         WHERE source = ? ORDER BY (status = 'confirmed'), members DESC, template",
    )?;
    Ok(st
        .query_map([source], |r| {
            Ok(json!({
                "template": r.get::<_, String>(0)?,
                "members": r.get::<_, i64>(1)?,
                "distinct": r.get::<_, i64>(2)?,
                "status": r.get::<_, String>(3)?,
                "decided_by": r.get::<_, Option<String>>(4)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// `FamilyStore.info`.
pub fn family_info(con: &Connection, source: &str, template: &str) -> Result<Option<serde_json::Map<String, Value>>> {
    Ok(con
        .prepare_cached(
            "SELECT members, distinct_dims, status, decided_by, basis FROM catalog_families \
             WHERE source = ? AND template = ?",
        )?
        .query_row(params![source, template], |r| {
            let v = json!({
                "template": template,
                "members": r.get::<_, i64>(0)?,
                "distinct": r.get::<_, i64>(1)?,
                "status": r.get::<_, String>(2)?,
                "decided_by": r.get::<_, Option<String>>(3)?,
                "basis": r.get::<_, Option<String>>(4)?,
            });
            Ok(match v {
                Value::Object(o) => o,
                _ => unreachable!(),
            })
        })
        .optional()?)
}

pub fn family_confirm(
    con: &Connection,
    source: &str,
    template: &str,
    decided_by: &str,
    basis: Option<&str>,
    now_ms: i64,
) -> Result<()> {
    con.execute(
        "UPDATE catalog_families SET status = 'confirmed', decided_by = ?, basis = ?, ts_ms = ? \
         WHERE source = ? AND template = ?",
        params![decided_by, basis, now_ms, source, template],
    )?;
    Ok(())
}

/// Dissolve a family for good: members become ordinary metrics and the template is never
/// proposed again. Returns the number of members released.
pub fn family_split(con: &Connection, source: &str, template: &str, decided_by: &str, now_ms: i64) -> Result<i64> {
    let n: i64 = con.query_row(
        "SELECT COUNT(*) FROM catalog_metrics WHERE source = ? AND family = ?",
        params![source, template],
        |r| r.get(0),
    )?;
    drop_family(con, source, template)?;
    con.execute(
        "INSERT OR REPLACE INTO catalog_family_rejections VALUES (?, ?, ?, ?)",
        params![source, template, decided_by, now_ms],
    )?;
    Ok(n)
}

pub fn family_members(
    con: &Connection,
    source: &str,
    template: &str,
    offset: i64,
    limit: i64,
) -> Result<Vec<(String, Option<String>)>> {
    let mut st = con.prepare_cached(
        "SELECT metric, dimension FROM catalog_metrics WHERE source = ? AND family = ? \
         ORDER BY metric LIMIT ? OFFSET ?",
    )?;
    Ok(st
        .query_map(params![source, template, limit, offset], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}
