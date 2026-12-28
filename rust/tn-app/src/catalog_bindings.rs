//! Binding suggestions (port of `WorkspaceService.binding_suggest` / `binding_accept`): ranked
//! role -> metric proposals from what the catalog knows, and confirming one as a Claude binding.

use serde_json::{Map, Value};
use tn_catalog::binding_suggest::{find_suggestion, role_candidates, suggest_bindings};
use tn_catalog::pyx::{repr_list, repr_sorted, repr_str};
use tn_catalog::{relation_store as rs, store};

use crate::app::App;
use crate::error::{AppError, Result};

impl App {
    /// Ranked role->metric proposals for littles_law/RED/USE from what the catalog knows (names,
    /// types, packs, relations); pure, nothing is queried from the source.
    pub fn binding_suggest(
        &self,
        source: &str,
        kind: Option<&str>,
        key: Option<&str>,
        limit: i64,
        level: &str,
    ) -> Result<Value> {
        let scope = if level == "catalog" { source } else { "" };
        let (entries, rels, binds) = self.global(|con| {
            Ok((
                store::list_entries(con, source, true, false)?,
                rs::relations(con, level, scope, None, None, false)?,
                rs::bindings(con, level, scope, None, None, false)?,
            ))
        })?;
        Ok(suggest_bindings(&entries, &rels, &binds, kind, key, limit)?)
    }

    /// Confirm a suggestion as a Claude binding. `overrides` swaps a role's metric for one of its
    /// listed alternatives (or null to leave it unfilled).
    #[allow(clippy::too_many_arguments)]
    pub fn binding_accept(
        &self,
        wid: &str,
        source: &str,
        suggestion_id: &str,
        basis: Option<&str>,
        key: Option<&str>,
        overrides: Option<&Map<String, Value>>,
        join_on: Option<&[String]>,
        confidence: Option<f64>,
    ) -> Result<Value> {
        let res = self.binding_suggest(source, None, key, 1000, "catalog")?;
        let s = find_suggestion(&res, suggestion_id)?;
        let mut roles: Vec<(String, Option<String>)> = s["roles"]
            .as_object()
            .map(|o| {
                o.iter()
                    .map(|(r, m)| (r.clone(), m.as_str().map(String::from)))
                    .collect()
            })
            .unwrap_or_default();
        let kind = s["kind"].as_str().unwrap_or_default();
        for (role, metric) in overrides.into_iter().flatten() {
            let Some(slot) = roles.iter().position(|(r, _)| r == role) else {
                return Err(AppError::invalid(format!(
                    "{kind} has no role {}; roles: {}",
                    repr_str(role),
                    repr_sorted(roles.iter().map(|(r, _)| r.as_str()))
                )));
            };
            let offered: Vec<String> = role_candidates(&s, role)
                .iter()
                .filter_map(|c| c["metric"].as_str().map(String::from))
                .collect();
            let metric = metric.as_str().map(String::from);
            if let Some(m) = &metric
                && !offered.contains(m)
            {
                return Err(AppError::invalid(format!(
                    "{} is not a candidate for {role}; offered: {}. Use catalog_bind for a metric the suggester did \
                     not propose.",
                    repr_str(m),
                    repr_list(&offered)
                )));
            }
            roles[slot].1 = metric;
        }
        let join: Vec<String> = match join_on {
            Some(j) => j.to_vec(),
            None => s["join_on"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default(),
        };
        let conf = confidence.unwrap_or_else(|| s["confidence"].as_f64().unwrap_or(0.0).min(0.9));
        self.bind_claude(
            wid,
            source,
            kind,
            s["key"].as_str().unwrap_or_default(),
            &roles,
            &join,
            Some(conf),
            basis,
            false,
            "catalog",
        )
    }
}
