//! Paginated catalog queries for the catalog view, done in SQL (port of `catalog/browse.py`).
//! "Winning" claims use the resolver's order (origin rank, confidence, recency).
//!
//! The queries read `catalog_findings` (workspace.db): run them on a workspace connection that
//! ATTACHes the catalog.

use rusqlite::types::ToSql;
use rusqlite::{Connection, Statement};

use crate::models::{ORIGIN_RANK, origin_rank};
use crate::pyx::{repr_list, repr_sorted, repr_str};
use crate::search::KEY_FIELDS;
use crate::store::like;
use crate::{CatalogError, Result};

pub const SORTS: [&str; 3] = ["name", "weakest", "conflicts"];
pub const MAX_PAGE: i64 = 100;

fn cte() -> String {
    let rank = ORIGIN_RANK
        .iter()
        .map(|(o, r)| format!("WHEN '{o}' THEN {r}"))
        .collect::<Vec<_>>()
        .join(" ");
    let keys = KEY_FIELDS
        .iter()
        .map(|f| format!("'{f}'"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "
WITH ranked AS (
  SELECT metric, field, origin, confidence, ROW_NUMBER() OVER (
    PARTITION BY metric, field
    ORDER BY CASE origin {rank} ELSE 0 END DESC, confidence DESC, ts_ms DESC, value DESC
  ) AS rn FROM catalog_claims WHERE source = :source),
win AS (SELECT metric, field, origin, confidence FROM ranked WHERE rn = 1),
keyed AS (SELECT * FROM win WHERE field IN ({keys})),
disagree AS (
  SELECT metric, COUNT(*) AS n FROM (
    SELECT metric, field FROM catalog_claims
    WHERE source = :source AND field != 'description'
    GROUP BY metric, field HAVING COUNT(DISTINCT value) > 1)
  GROUP BY metric),
interp AS (SELECT metric FROM win WHERE field = 'role' AND origin IN ('pack', 'claude', 'user')),
found AS (SELECT DISTINCT metric FROM catalog_findings WHERE source = :source)
"
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct Browse {
    pub q: Option<String>,
    pub prefix: Option<String>,
    pub origin: Option<String>,
    pub max_confidence: Option<f64>,
    pub conflicts: bool,
    pub findings: bool,
    pub reviewed: Option<bool>,
    pub removed: bool,
    /// list family members too (default: a family stands for its members)
    pub members: bool,
    /// only the members of this family
    pub family: Option<String>,
    pub sort: String,
    pub offset: i64,
    pub limit: i64,
}

impl Default for Browse {
    fn default() -> Self {
        Browse {
            q: None,
            prefix: None,
            origin: None,
            max_confidence: None,
            conflicts: false,
            findings: false,
            reviewed: None,
            removed: false,
            members: false,
            family: None,
            sort: "name".into(),
            offset: 0,
            limit: 50,
        }
    }
}

/// Bind the named parameters the statement has (sqlite3 ignores the others).
fn bind(st: &mut Statement<'_>, params: &[(&str, &dyn ToSql)]) -> rusqlite::Result<()> {
    for (name, v) in params {
        if let Some(i) = st.parameter_index(name)? {
            st.raw_bind_parameter(i, v)?;
        }
    }
    Ok(())
}

fn query_one<T: rusqlite::types::FromSql>(
    con: &Connection,
    sql: &str,
    params: &[(&str, &dyn ToSql)],
) -> rusqlite::Result<T> {
    let mut st = con.prepare(sql)?;
    bind(&mut st, params)?;
    let mut rows = st.raw_query();
    let r = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    r.get(0)
}

/// (total matching, metric names on the page, summary counts for the whole source).
/// (total rows matching, this page's metric names, counts per summary bucket)
pub type Page = (i64, Vec<String>, Vec<(&'static str, i64)>);

pub fn browse(con: &Connection, source: &str, b: &Browse) -> Result<Page> {
    if !SORTS.contains(&b.sort.as_str()) {
        return Err(CatalogError::invalid(format!(
            "unknown sort {}; expected one of {}",
            repr_str(&b.sort),
            repr_list(&SORTS)
        )));
    }
    if let Some(o) = &b.origin
        && origin_rank(o).is_none()
    {
        return Err(CatalogError::invalid(format!(
            "unknown origin {}; expected one of {}",
            repr_str(o),
            repr_sorted(ORIGIN_RANK.iter().map(|(o, _)| *o))
        )));
    }
    let limit = b.limit.clamp(1, MAX_PAGE);
    let mut conds: Vec<String> = vec!["m.source = :source".into()];
    if !b.removed {
        conds.push("m.present = 1".into());
    }
    let family = b.family.clone().filter(|f| !f.is_empty());
    if family.is_some() {
        conds.push("m.family = :family".into());
    } else if !b.members {
        conds.push("m.family IS NULL".into());
    }
    let prefix = b.prefix.as_deref().filter(|p| !p.is_empty()).map(|p| like(p) + "%");
    if prefix.is_some() {
        conds.push("m.metric LIKE :prefix ESCAPE '\\'".into());
    }
    let q =
        b.q.as_deref()
            .filter(|q| !q.is_empty())
            .map(|q| format!("%{}%", like(q)));
    if q.is_some() {
        conds.push(
            "(m.metric LIKE :q ESCAPE '\\' OR EXISTS (SELECT 1 FROM catalog_claims d \
             WHERE d.source = :source AND d.metric = m.metric AND d.field = 'description' \
             AND d.value LIKE :q ESCAPE '\\'))"
                .into(),
        );
    }
    let origin = b.origin.clone().filter(|o| !o.is_empty());
    if origin.is_some() {
        conds.push("EXISTS (SELECT 1 FROM keyed k WHERE k.metric = m.metric AND k.origin = :origin)".into());
    }
    if b.max_confidence.is_some() {
        conds.push("EXISTS (SELECT 1 FROM keyed k WHERE k.metric = m.metric AND k.confidence < :maxc)".into());
    }
    if b.conflicts {
        conds.push("m.metric IN (SELECT metric FROM disagree)".into());
    }
    if b.findings {
        conds.push("m.metric IN (SELECT metric FROM found)".into());
    }
    let done = "m.metric IN (SELECT metric FROM interp) AND m.metric NOT IN (SELECT metric FROM disagree)";
    match b.reviewed {
        Some(true) => conds.push(done.into()),
        Some(false) => conds.push(format!("NOT ({done})")),
        None => {}
    }
    let where_ = conds.join(" AND ");
    let order = match b.sort.as_str() {
        "weakest" => "COALESCE((SELECT MIN(confidence) FROM keyed k WHERE k.metric = m.metric), -1), m.metric",
        "conflicts" => "COALESCE((SELECT n FROM disagree d WHERE d.metric = m.metric), 0) DESC, m.metric",
        _ => "m.metric",
    };
    let cte = cte();
    let offset = b.offset.max(0);
    let maxc = b.max_confidence;
    let mut params: Vec<(&str, &dyn ToSql)> = vec![(":source", &source)];
    if let Some(f) = &family {
        params.push((":family", f));
    }
    if let Some(p) = &prefix {
        params.push((":prefix", p));
    }
    if let Some(q) = &q {
        params.push((":q", q));
    }
    if let Some(o) = &origin {
        params.push((":origin", o));
    }
    if let Some(m) = &maxc {
        params.push((":maxc", m));
    }
    let total: i64 = query_one(
        con,
        &format!("{cte} SELECT COUNT(*) FROM catalog_metrics m WHERE {where_}"),
        &params,
    )?;
    let page: Vec<String> = {
        let mut st = con.prepare(&format!(
            "{cte} SELECT m.metric FROM catalog_metrics m WHERE {where_} ORDER BY {order} LIMIT :limit OFFSET :offset"
        ))?;
        let mut all = params.clone();
        all.push((":limit", &limit));
        all.push((":offset", &offset));
        bind(&mut st, &all)?;
        let mut rows = st.raw_query();
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            out.push(r.get(0)?);
        }
        out
    };
    let live = "m.source = :source AND m.present = 1 AND m.family IS NULL";
    let counts: [Option<i64>; 5] = {
        let mut st = con.prepare(&format!(
            "{cte} SELECT
          COUNT(*),
          SUM(CASE WHEN {done} THEN 1 ELSE 0 END),
          SUM(CASE WHEN m.metric IN (SELECT metric FROM disagree) THEN 1 ELSE 0 END),
          SUM(CASE WHEN m.metric IN (SELECT metric FROM found) THEN 1 ELSE 0 END),
          SUM(m.is_family)
        FROM catalog_metrics m WHERE {live}"
        ))?;
        bind(&mut st, &[(":source", &source)])?;
        let mut rows = st.raw_query();
        let r = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        [r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?]
    };
    let mut summary: Vec<(&'static str, i64)> = ["metrics", "reviewed", "conflicts", "findings", "families"]
        .into_iter()
        .zip(counts.iter().map(|c| c.unwrap_or(0)))
        .collect();
    let members: i64 = con.query_row(
        "SELECT COUNT(*) FROM catalog_metrics WHERE source = ? AND present = 1 AND family IS NOT NULL",
        [source],
        |r| r.get(0),
    )?;
    summary.push(("family_members", members));
    Ok((total, page, summary))
}
