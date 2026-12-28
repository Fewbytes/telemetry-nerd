//! Catalog tools (port of the catalog tools of `mcp/server.py`): search, get, write, propose,
//! families, relations and bindings.

use std::collections::BTreeMap;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tn_app::{App, AppError};
use tn_catalog::pyx::repr_str;

use super::{args, schema_of};
use crate::{BoxFuture, Cx, Handler, Ported};

macro_rules! ported {
    ($ty:ty, $f:expr) => {
        Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, _cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, a)
            }),
        }
    };
    ($ty:ty, reads $f:expr) => {
        Ported {
            scoping: crate::Scoping::Reads,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, cx, a)
            }),
        }
    };
    ($ty:ty, writes $f:expr) => {
        Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, cx, a)
            }),
        }
    };
}

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "catalog_search" => ported!(CatalogSearch, |app: &App, a: CatalogSearch| app.catalog_search(
            &a.source,
            a.query.as_deref(),
            a.prefix.as_deref(),
            a.needs_review,
            a.limit
        )),
        "catalog_get" => ported!(CatalogGet, |app: &App, a: CatalogGet| app
            .catalog_get(&a.source, &a.metric)),
        "catalog_write" => ported!(Claims, writes |app: &App, cx: &Cx, a: Claims| Ok(
            json!({"results": app.catalog_write_claude(cx.wid(), &a.source, &objects(a.claims))?})
        )),
        "catalog_propose" => ported!(Claims, writes |app: &App, cx: &Cx, a: Claims| Ok(
            json!({"results": app.catalog_propose(cx.wid(), &a.source, &objects(a.claims))?})
        )),
        "catalog_family" => ported!(CatalogFamily, writes catalog_family),
        "catalog_relate" => ported!(CatalogRelate, writes |app: &App, cx: &Cx, a: CatalogRelate| Ok(
            json!({"results": app.relate_claude(cx.wid(), &a.source, &objects(a.claims), &a.level)?})
        )),
        "catalog_bind" => ported!(CatalogBind, writes catalog_bind),
        "catalog_relations" => ported!(CatalogRelations, catalog_relations),
        "catalog_scan" => Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<CatalogScan>,
            handler: Handler::Async(|app, cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: CatalogScan = args(raw)?;
                    catalog_scan(app, &cx, a).await
                })
            }),
        },
        _ => return None,
    })
}

fn default_source() -> String {
    "default".into()
}

fn default_level() -> String {
    "catalog".into()
}

fn fifty() -> i64 {
    50
}

// argument structs (`//` comments only: see tools.rs)

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogSearch {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    needs_review: bool,
    #[serde(default = "fifty")]
    limit: i64,
    #[serde(default = "default_source")]
    source: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogGet {
    metric: String,
    #[serde(default = "default_source")]
    source: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Claims {
    claims: Vec<Map<String, Value>>,
    #[serde(default = "default_source")]
    source: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogFamily {
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    basis: Option<String>,
    #[serde(default = "default_source")]
    source: String,
    #[serde(default)]
    family: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogRelate {
    claims: Vec<Map<String, Value>>,
    #[serde(default = "default_level")]
    level: String,
    #[serde(default = "default_source")]
    source: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogBind {
    kind: String,
    key: String,
    // the role order is kept (it reaches the event payload); the schema is pydantic's dict
    #[schemars(with = "BTreeMap<String, Option<String>>")]
    roles: Map<String, Value>,
    confidence: f64,
    basis: String,
    #[serde(default)]
    join_on: Option<Vec<String>>,
    #[serde(default)]
    retract: bool,
    #[serde(default = "default_level")]
    level: String,
    #[serde(default = "default_source")]
    source: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogRelations {
    #[serde(default = "default_source")]
    source: String,
    #[serde(default)]
    metric: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default = "default_level")]
    level: String,
    #[serde(default)]
    include_retracted: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogScan {
    #[serde(default = "default_source")]
    source: String,
    #[serde(default)]
    metrics: Option<Vec<String>>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default = "twenty_five")]
    limit: i64,
    #[serde(default = "thirty_minutes")]
    window: String,
    #[serde(default)]
    refresh: bool,
}

fn twenty_five() -> i64 {
    25
}

fn thirty_minutes() -> String {
    "30m".into()
}

// handlers ---------------------------------------------------------------------------------

/// `roles` as pydantic reads `dict[str, str | None]`.
pub(crate) fn roles_of(roles: &Map<String, Value>) -> Result<Vec<(String, Option<String>)>, AppError> {
    roles
        .iter()
        .map(|(r, m)| match m {
            Value::Null => Ok((r.clone(), None)),
            Value::String(s) => Ok((r.clone(), Some(s.clone()))),
            _ => Err(AppError::tool(format!(
                "invalid arguments: roles.{r}.str: Input should be a valid string (hint: fix the listed fields)"
            ))),
        })
        .collect()
}

/// `catalog_scan`: SourceError and ValueError are the wrapper's refusals (`_source_error`,
/// `_fail`); NotFound is not caught (it would crash the call).
async fn catalog_scan(app: Arc<App>, cx: &Cx, a: CatalogScan) -> Result<Value, AppError> {
    let args = tn_app::scan::ScanArgs {
        source: a.source,
        metrics: a.metrics,
        prefix: a.prefix,
        limit: a.limit,
        window: a.window,
        refresh: a.refresh,
        actor: "system".into(),
    };
    tn_app::scan::scan_metrics(&app, cx.wid(), args)
        .await
        .map_err(|e| match e {
            AppError::NotFound(m) => AppError::Internal(format!("NotFound: {m}")),
            other => other,
        })
}

fn catalog_bind(app: &App, cx: &Cx, a: CatalogBind) -> Result<Value, AppError> {
    let roles = roles_of(&a.roles)?;
    app.bind_claude(
        cx.wid(),
        &a.source,
        &a.kind,
        &a.key,
        &roles,
        &a.join_on.unwrap_or_default(),
        Some(a.confidence),
        Some(&a.basis),
        a.retract,
        &a.level,
    )
}

fn catalog_relations(app: &App, a: CatalogRelations) -> Result<Value, AppError> {
    let (rels, binds) = app.catalog_relations(
        &a.source,
        a.metric.as_deref(),
        a.kind.as_deref(),
        &a.level,
        a.include_retracted,
    )?;
    Ok(json!({
        "relations": rels.iter().map(tn_app::catalog::rel_dict).collect::<Vec<_>>(),
        "bindings": binds.iter().map(tn_app::catalog::bind_dict).collect::<Vec<_>>(),
    }))
}

fn catalog_family(app: &App, cx: &Cx, a: CatalogFamily) -> Result<Value, AppError> {
    let source = a.source.as_str();
    let template = a
        .template
        .filter(|t| !t.is_empty())
        .or(a.family.filter(|f| !f.is_empty()));
    let known = app.families_list(source)?;
    let names: Vec<String> = known
        .iter()
        .filter_map(|f| f["template"].as_str().map(String::from))
        .collect();
    let usage = "catalog_family(family=\"<a name group>\") lists its metrics; \
                 catalog_family(template=\"<one of families[].template>\", \
                 action=\"confirm\"|\"split\", basis=\"what you checked\") decides a template";
    if a.action.as_deref().is_none_or(str::is_empty) {
        if let Some(t) = template.as_deref()
            && names.iter().any(|n| n == t)
        {
            return app.family_members(source, t, 0, 50);
        }
        if let Some(t) = template.as_deref() {
            let group = app.catalog_name_group(source, t, 100)?;
            if group["metrics"].as_array().is_some_and(|m| !m.is_empty()) {
                return Ok(group);
            }
        }
        let mut out = Map::new();
        out.insert("families".into(), json!(known));
        out.insert("name_groups".into(), json!(app.catalog_overview(source, 100)?));
        out.insert("usage".into(), json!(usage));
        if let Some(t) = template.as_deref() {
            out.insert(
                "note".into(),
                json!(format!(
                    "no name group or name-template family {} in source {} (searched {} templates and the \
                     name prefixes of every catalogued metric). The catalog holds what source_learn saw; it \
                     is not evidence that a signal is absent: try catalog_search with words, or `entities`.",
                    repr_str(t),
                    repr_str(source),
                    names.iter().collect::<std::collections::BTreeSet<_>>().len()
                )),
            );
        }
        return Ok(Value::Object(out));
    }
    let Some(template) = template else {
        return Err(AppError::invalid(
            "name the family: template=<one of families[].template>",
        ));
    };
    let basis = a.basis.as_deref().map(str::trim).unwrap_or("");
    if basis.is_empty() {
        return Err(AppError::invalid("basis is required: one line saying what you checked"));
    }
    if !names.contains(&template) {
        let stripped = template.trim_matches(['*', '_']);
        let mut near: Vec<&String> = names.iter().filter(|t| t.contains(stripped)).collect();
        near.sort();
        near.dedup();
        if near.is_empty()
            && app.catalog_name_group(source, &template, 100)?["metrics"]
                .as_array()
                .is_some_and(|m| !m.is_empty())
        {
            return Err(AppError::invalid(format!(
                "{} is a name group (a shared prefix), not a name-template family: there is nothing to \
                 confirm or split. List its metrics with catalog_family(family=\"{template}\")",
                repr_str(&template)
            )));
        }
        let hint = if near.is_empty() {
            "list them with no arguments".to_string()
        } else {
            format!(
                "did you mean {}",
                tn_catalog::pyx::repr_list(&near.iter().take(5).collect::<Vec<_>>())
            )
        };
        return Err(AppError::not_found(format!(
            "no family {} on {}; {hint}",
            repr_str(&template),
            repr_str(source)
        )));
    }
    app.catalog_family_decide(
        cx.wid(),
        source,
        &template,
        a.action.as_deref().unwrap_or(""),
        "claude",
        "claude",
        Some(basis),
    )
}

fn objects(items: Vec<Map<String, Value>>) -> Vec<Value> {
    items.into_iter().map(Value::Object).collect()
}
