//! Live sources by name (port of `sources/registry.py`, the source methods of `core/service.py`
//! and `sources/public.py`). Runtime-added specs persist in workspace.db `sources` and reload at
//! startup; `default` is owned by the daemon's settings, rebuilt on every start, never persisted.
//!
//! The registry's maps sit behind a std mutex that is never held across an await: a source is
//! cloned out (`SourceRef`) before it is probed or queried.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map, Value, json};
use tn_sources::spec::{self, Auth, Politeness, RESERVED_NAMES, SourceSpec, issues_text};
use tn_sources::{SourceError, SourceRef};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::pyjson;
use crate::time::parse_duration;

/// an unlearned source re-probes its scrape spacing at most this often
pub const RESOLUTION_RETRY_MS: i64 = 60_000;

#[derive(Default)]
struct Inner {
    /// live sources in insertion order (Python dict order)
    live: Vec<(String, SourceRef)>,
    specs: BTreeMap<String, SourceSpec>,
    /// settings-owned, never persisted
    attached: BTreeSet<String>,
    broken: BTreeMap<String, String>,
}

impl Inner {
    fn get(&self, name: &str) -> Option<SourceRef> {
        self.live.iter().find(|(n, _)| n == name).map(|(_, s)| s.clone())
    }

    fn put(&mut self, name: &str, s: SourceRef) -> Option<SourceRef> {
        match self.live.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => Some(std::mem::replace(&mut slot.1, s)),
            None => {
                self.live.push((name.to_string(), s));
                None
            }
        }
    }

    fn take(&mut self, name: &str) -> Option<SourceRef> {
        let i = self.live.iter().position(|(n, _)| n == name)?;
        Some(self.live.remove(i).1)
    }
}

/// The source registry and when each source's resolution was last probed.
#[derive(Default)]
pub struct Sources {
    inner: Mutex<Inner>,
    tried: Mutex<HashMap<String, i64>>,
    /// one restore per source name at a time: concurrent switches would probe it twice
    restoring: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

fn source_error(e: SourceError) -> AppError {
    AppError::Source(e)
}

fn invalid_spec(issues: &[spec::Issue]) -> AppError {
    AppError::tool(format!(
        "invalid arguments: {} (hint: fix the listed fields)",
        issues_text(issues)
    ))
}

/// The live adapter for a spec (resolves its secret reference now: MissingSecret).
pub fn build(spec: &SourceSpec, data_dir: &std::path::Path) -> std::result::Result<SourceRef, SourceError> {
    let environ = spec::environ();
    if spec.is_es() {
        let s = tn_sources::elasticsearch::ElasticsearchSource::from_spec(spec, &environ, Some(data_dir))?;
        return Ok(Arc::new(s));
    }
    let token_provider: Option<Arc<dyn tn_sources::TokenSource>> = match &spec.auth {
        Some(Auth::OAuth(oauth)) => Some(Arc::new(tn_sources::oauth::TokenProvider::new(
            oauth,
            &spec.name,
            &spec.url,
            data_dir,
            environ.clone(),
        ))),
        _ => None,
    };
    let s = tn_sources::promql::PromQlSource::from_spec(spec, &environ, token_provider)?;
    Ok(Arc::new(s))
}

/// `ensure_oauth_login`: no-op with a valid token for (oauth, name, url); otherwise the login
/// (client_credentials: a token POST; authorization_code: PKCE, the URL logged as
/// source.oauth_login_url and opened in a browser where one is available).
pub async fn ensure_oauth_login(
    app: &Arc<App>,
    oauth: &spec::OAuthRef,
    name: &str,
    url: &str,
    actor: &str,
) -> Result<()> {
    let (app2, name2, actor2) = (app.clone(), name.to_string(), actor.to_string());
    tn_sources::oauth::ensure_login(oauth, name, url, &app.settings.data_dir, |u| {
        let u2 = u.to_string();
        // the store is per thread: the entry is written on a blocking thread, not here
        tokio::spawn(async move {
            let _ = app2
                .blocking(move |a| {
                    let wid = a.active();
                    a.tx(|tx| {
                        a.log.append(
                            tx,
                            &wid,
                            &actor2,
                            "source.oauth_login_url",
                            Some(&name2),
                            json!({"url": u2}),
                        )?;
                        Ok(())
                    })
                })
                .await;
        });
        // best effort: a headless daemon falls back to the log entry and the timeout hint
        let _ = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" })
            .arg(u)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    })
    .await
    .map_err(source_error)
}

impl Sources {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, name: &str) -> Option<SourceRef> {
        self.lock().get(name)
    }

    pub fn spec(&self, name: &str) -> Option<SourceSpec> {
        self.lock().specs.get(name).cloned()
    }

    /// Live source names, in insertion order.
    pub fn names(&self) -> Vec<String> {
        self.lock().live.iter().map(|(n, _)| n.clone()).collect()
    }

    pub fn attach(&self, name: &str, source: SourceRef, spec: Option<SourceSpec>) {
        let mut g = self.lock();
        g.put(name, source);
        g.attached.insert(name.to_string());
        if let Some(s) = spec {
            g.specs.insert(name.to_string(), s);
        }
    }

    /// The lock a workspace switch holds while it restores `name`.
    pub fn restore_lock(&self, name: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut g = self.restoring.lock().unwrap_or_else(|e| e.into_inner());
        g.entry(name.to_string()).or_default().clone()
    }

    fn tried(&self) -> std::sync::MutexGuard<'_, HashMap<String, i64>> {
        self.tried.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn describe(&self) -> Vec<Map<String, Value>> {
        let g = self.lock();
        let env = spec::environ();
        let mut names: BTreeSet<String> = g.specs.keys().cloned().collect();
        names.extend(g.live.iter().map(|(n, _)| n.clone()));
        names
            .into_iter()
            .map(|name| {
                let mut entry = match g.specs.get(&name) {
                    Some(s) => match s.public(&env) {
                        Value::Object(o) => o,
                        _ => Map::new(),
                    },
                    None => {
                        let mut m = Map::new();
                        m.insert("name".into(), json!(name));
                        m
                    }
                };
                let managed = if g.attached.contains(&name) {
                    "settings"
                } else {
                    "runtime"
                };
                entry.insert("managed_by".into(), json!(managed));
                entry.insert("live".into(), json!(g.get(&name).is_some()));
                entry.insert("broken".into(), json!(g.broken.get(&name)));
                entry
            })
            .collect()
    }
}

/// Load runtime specs from workspace.db (at startup).
pub fn load(app: &App) -> Result<()> {
    let rows: Vec<(String, String)> = app.with(|con| {
        let mut st = con.prepare("SELECT name, spec FROM sources ORDER BY created_at_ms, name")?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;
    let mut g = app.sources.lock();
    for (name, raw) in rows {
        let value: Value = serde_json::from_str(&raw)?;
        let spec =
            spec::validate(&value).map_err(|i| AppError::Internal(format!("source {name}: {}", issues_text(&i))))?;
        g.specs.insert(name.clone(), spec.clone());
        match build(&spec, &app.settings.data_dir) {
            Ok(s) => {
                g.put(&name, s);
            }
            Err(e) => {
                g.broken.insert(name, e.message);
            }
        }
    }
    Ok(())
}

/// The settings-owned `default` source.
pub fn attach_default(app: &App) -> Result<()> {
    let raw = json!({
        "name": "default",
        "url": app.settings.source_url.clone().unwrap_or_else(|| "http://127.0.0.1:8428".into()),
        "flavor": app.settings.source_flavor.clone().unwrap_or_else(|| "victoriametrics".into()),
        "resolution_ms": app.settings.resolution_ms,
    });
    let spec = spec::validate(&raw).map_err(|i| AppError::Internal(format!("default source: {}", issues_text(&i))))?;
    let s = tn_sources::promql::PromQlSource::from_spec(&spec, &spec::environ(), None)?;
    app.sources.attach("default", Arc::new(s), Some(spec));
    Ok(())
}

fn refuse_reserved(name: &str) -> Result<()> {
    if RESERVED_NAMES.contains(&name) {
        return Err(source_error(SourceError::hinted(
            format!(
                "source name {} is reserved for the daemon's configured source",
                pyjson::repr_str(name)
            ),
            "choose another name, e.g. the host or Grafana datasource name",
        )));
    }
    Ok(())
}

fn exists(name: &str) -> AppError {
    source_error(SourceError::hinted(
        format!("source {} already exists", pyjson::repr_str(name)),
        "pass replace=true to reconfigure it, or choose another name",
    ))
}

impl App {
    /// `_source`: a live source, or the unknown-source refusal naming the live ones.
    pub fn source(&self, name: &str) -> Result<SourceRef> {
        self.sources.get(name).ok_or_else(|| {
            let mut names = self.sources.names();
            names.sort();
            let avail = if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            };
            source_error(SourceError::hinted(
                format!("unknown source {}", pyjson::repr_str(name)),
                format!("available sources: {avail}; connect one with source_connect"),
            ))
        })
    }

    pub fn check_connectable(&self, name: &str, replace: bool) -> Result<()> {
        refuse_reserved(name)?;
        if self.sources.spec(name).is_some() && !replace {
            return Err(exists(name));
        }
        Ok(())
    }

    pub fn source_list(&self) -> Vec<Value> {
        self.sources
            .describe()
            .into_iter()
            .map(|mut entry| {
                let name = entry.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                if let Some(s) = self.sources.get(&name) {
                    entry.insert("resolution".into(), s.resolution_info());
                }
                Value::Object(entry)
            })
            .collect()
    }

    fn source_names_for_learning(&self, name: &str) -> Vec<String> {
        // the catalog's first names (catalog.names(source, None, 5)), "up" excluded
        crate::sources::catalog_names(self, name, 5)
            .into_iter()
            .filter(|n| n != "up")
            .collect()
    }
}

/// Hook for the catalog's metric names of a source (filled in when the catalog is ported).
pub fn catalog_names(app: &App, source: &str, limit: usize) -> Vec<String> {
    match CATALOG_NAMES.get() {
        Some(f) => f(app, source, limit),
        None => vec![],
    }
}

type NamesHook = fn(&App, &str, usize) -> Vec<String>;
pub static CATALOG_NAMES: OnceLock<NamesHook> = OnceLock::new();

/// Measure the source's scrape spacing and use it as its resolution unless one is configured.
/// once: skip when already learned or tried. None for sources that cannot measure it.
pub async fn learn_resolution(app: &Arc<App>, name: &str, once: bool) -> Result<Option<Value>> {
    let Some(src) = app.sources.get(name) else {
        return Ok(None);
    };
    if !src.can_learn_resolution() {
        return Ok(None);
    }
    if once && app.sources.tried().contains_key(name) {
        return Ok(Some(src.resolution_info()));
    }
    app.sources.tried().insert(name.to_string(), app.now_ms());
    let owned = name.to_string();
    let names = app.blocking(move |a| Ok(a.source_names_for_learning(&owned))).await?;
    Ok(Some(src.learn_resolution(&names).await))
}

/// At daemon start: measure every live source whose resolution is not configured.
pub async fn learn_resolutions(app: Arc<App>) {
    for name in app.sources.names() {
        let assumed = app
            .sources
            .get(&name)
            .and_then(|s| s.resolution_origin())
            .is_some_and(|o| o == "assumed");
        if assumed {
            let _ = learn_resolution(&app, &name, false).await;
        }
    }
}

/// Before a query: a source whose resolution is still assumed re-probes, at most once a minute.
pub async fn ensure_resolution(app: &Arc<App>, name: &str) -> Result<()> {
    let Some(src) = app.sources.get(name) else {
        return Ok(());
    };
    if src.resolution_origin().as_deref() != Some("assumed") {
        return Ok(());
    }
    let last = app.sources.tried().get(name).copied();
    if let Some(last) = last
        && app.now_ms() - last < RESOLUTION_RETRY_MS
    {
        return Ok(());
    }
    learn_resolution(app, name, false).await?;
    Ok(())
}

pub async fn source_status(app: &Arc<App>, name: &str) -> Result<Value> {
    let Some(src) = app.sources.get(name) else {
        return Err(source_error(SourceError::hinted(
            format!("unknown source {}", pyjson::repr_str(name)),
            "see source_list for names",
        )));
    };
    let mut out = match src.probe().await {
        Ok(Value::Object(o)) => o,
        Ok(_) => Map::new(),
        Err(e) => return Ok(json!({"reachable": false, "error": e.message, "hint": e.hint})),
    };
    if src.resolution_origin().as_deref() == Some("assumed") {
        app.sources.tried().remove(name); // a status check is a good time to retry
    }
    if let Some(res) = learn_resolution(app, name, true).await? {
        out.insert("resolution".into(), res);
    }
    Ok(Value::Object(out))
}

/// Connect `spec` (probed before it is saved; an OAuth source logs in first).
pub async fn source_connect(app: &Arc<App>, spec: SourceSpec, replace: bool, actor: &str) -> Result<Value> {
    app.check_connectable(&spec.name, replace)?;
    if let Some(Auth::OAuth(oauth)) = &spec.auth {
        ensure_oauth_login(app, oauth, &spec.name, &spec.url, actor).await?;
    }
    let source = build(&spec, &app.settings.data_dir)?;
    let status = match source.probe().await {
        Ok(s) => s,
        Err(e) => {
            source.close().await;
            return Err(source_error(e));
        }
    };
    let (spec2, src2) = (spec.clone(), source.clone());
    let added = app
        .blocking(move |a| {
            // a concurrent connect may have taken the name while this one probed
            if a.sources.spec(&spec2.name).is_some() && !replace {
                return Err(exists(&spec2.name));
            }
            let dump = pyjson::dumps_pydantic(&spec2.dump());
            let now = a.now_ms();
            a.with(|con| {
                con.execute(
                    "INSERT INTO sources (name, spec, created_at_ms) VALUES (?1, ?2, ?3) \
                     ON CONFLICT (name) DO UPDATE SET spec = excluded.spec",
                    rusqlite::params![spec2.name, dump, now],
                )?;
                Ok(())
            })?;
            let mut g = a.sources.lock();
            let old = g.put(&spec2.name, src2);
            g.specs.insert(spec2.name.clone(), spec2.clone());
            g.broken.remove(&spec2.name);
            Ok(old)
        })
        .await;
    let old = match added {
        Ok(old) => old,
        Err(e) => {
            source.close().await;
            return Err(e);
        }
    };
    if let Some(old) = old {
        old.close().await;
    }
    app.sources.tried().remove(&spec.name);
    let res = learn_resolution(app, &spec.name, false).await?;
    let public = spec.public(&spec::environ());
    let (name, actor, p) = (spec.name.clone(), actor.to_string(), public.clone());
    app.blocking(move |a| {
        let wid = a.active();
        a.tx(|tx| {
            a.log
                .append(tx, &wid, &actor, "source.connected", Some(&name), json!({"source": p}))?;
            Ok(())
        })
    })
    .await?;
    let mut out = Map::new();
    out.insert("source".into(), public);
    out.insert("status".into(), status);
    if let Some(r) = res {
        out.insert("resolution".into(), r);
    }
    Ok(Value::Object(out))
}

pub async fn source_disconnect(app: &Arc<App>, name: &str, actor: &str) -> Result<()> {
    refuse_reserved(name)?;
    let (n, actor) = (name.to_string(), actor.to_string());
    let old = app
        .blocking(move |a| {
            {
                let g = a.sources.lock();
                if !g.specs.contains_key(&n) && g.get(&n).is_none() {
                    return Err(source_error(SourceError::hinted(
                        format!("unknown source {}", pyjson::repr_str(&n)),
                        "see source_list for names",
                    )));
                }
            }
            a.with(|con| {
                con.execute("DELETE FROM sources WHERE name = ?1", [&n])?;
                Ok(())
            })?;
            let old = {
                let mut g = a.sources.lock();
                g.specs.remove(&n);
                g.broken.remove(&n);
                g.attached.remove(&n);
                g.take(&n)
            };
            // an OAuth token file (no-op for others)
            let _ = std::fs::remove_file(a.settings.data_dir.join("oauth").join(format!("{n}.json")));
            let wid = a.active();
            a.tx(|tx| {
                a.log
                    .append(tx, &wid, &actor, "source.disconnected", Some(&n), json!({}))?;
                Ok(())
            })?;
            Ok(old)
        })
        .await?;
    if let Some(old) = old {
        old.close().await;
    }
    Ok(())
}

// public sources ----------------------------------------------------------------------------

const GRAFANA_PROXY: &str = "/api/datasources/proxy/uid/";
const REGISTRY_TOML: &str = include_str!("../../../src/telemetry_nerd/sources/public-sources.toml");

#[derive(Clone, Debug)]
pub struct PublicSource {
    pub name: String,
    pub url: String,
    pub backend: String,
    pub flavor: String,
    pub resolution_ms: i64,
    pub politeness: Politeness,
    pub max_range: String,
    pub suggested_use: String,
    pub index_pattern: Option<String>,
    pub time_field: Option<String>,
}

impl PublicSource {
    pub fn grafana_url(&self) -> Option<&str> {
        self.url.find(GRAFANA_PROXY).map(|i| &self.url[..i])
    }

    pub fn max_range_s(&self) -> i64 {
        parse_duration(&self.max_range).unwrap_or(0) / 1000
    }

    pub fn proxied_url(&self, grafana: &str) -> Result<String> {
        let Some(base) = self.grafana_url() else {
            return Err(AppError::invalid(format!(
                "{} is not behind a Grafana datasource proxy",
                pyjson::repr_str(&self.name)
            )));
        };
        Ok(format!("{}{}", grafana.trim_end_matches('/'), &self.url[base.len()..]))
    }

    /// The connectable spec; `grafana` overrides the Grafana base URL.
    pub fn to_spec(&self, grafana: Option<&str>) -> Result<SourceSpec> {
        let es = self.flavor == "elasticsearch";
        let url = match grafana {
            None => self.url.clone(),
            Some(g) => self.proxied_url(g)?,
        };
        let mut pol = self.politeness.to_json();
        pol["max_range_s"] = json!(self.max_range_s());
        let raw = json!({
            "name": self.name,
            "url": url,
            "flavor": self.flavor,
            "resolution_ms": if es { Value::Null } else { json!(self.resolution_ms) },
            "politeness": pol,
            "index_pattern": self.index_pattern,
            "time_field": self.time_field,
            "grafana_proxy": es && self.grafana_url().is_some(),
        });
        spec::validate(&raw).map_err(|i| invalid_spec(&i))
    }

    pub fn describe(&self) -> Value {
        let mut out = Map::new();
        out.insert("name".into(), json!(self.name));
        out.insert("url".into(), json!(self.url));
        out.insert("backend".into(), json!(self.backend));
        out.insert("flavor".into(), json!(self.flavor));
        out.insert("resolution_ms".into(), json!(self.resolution_ms));
        out.insert("politeness".into(), self.politeness.to_json());
        out.insert("max_range".into(), json!(self.max_range));
        out.insert("suggested_use".into(), json!(self.suggested_use));
        if let Some(p) = self.index_pattern.as_ref().filter(|p| !p.is_empty()) {
            out.insert("index_pattern".into(), json!(p));
        }
        Value::Object(out)
    }
}

const BACKENDS: [&str; 5] = ["prometheus", "thanos", "mimir", "victoriametrics", "elasticsearch"];
const FLAVORS: [&str; 3] = ["prometheus", "victoriametrics", "elasticsearch"];
const ENTRY_KEYS: [&str; 11] = [
    "name",
    "url",
    "backend",
    "flavor",
    "resolution_ms",
    "politeness",
    "max_range",
    "suggested_use",
    "fixtures",
    "index_pattern",
    "time_field",
];

/// One registry file (port of `load_public_sources`): every entry validated (pydantic's
/// `extra="forbid"`, the backend and flavor literals, the source name pattern), names unique.
fn parse_registry(text: &str, file: &str) -> std::result::Result<Vec<PublicSource>, String> {
    let raw: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let items = raw
        .get("source")
        .and_then(|s| s.as_array())
        .ok_or_else(|| "'source'".to_string())?;
    let mut out: Vec<PublicSource> = vec![];
    for item in items {
        let t = item.as_table().ok_or("a [[source]] entry is not a table")?;
        if let Some(k) = t.keys().find(|k| !ENTRY_KEYS.contains(&k.as_str())) {
            return Err(format!("{k}: Extra inputs are not permitted"));
        }
        let s = |k: &str| t.get(k).and_then(|v| v.as_str()).map(String::from);
        let need = |k: &str| s(k).ok_or_else(|| format!("{k}: Field required"));
        let one_of = |k: &str, v: String, allowed: &[&str]| {
            if allowed.contains(&v.as_str()) {
                Ok(v)
            } else {
                Err(format!(
                    "{k}: Input should be one of {}, got {}",
                    allowed.join(", "),
                    pyjson::repr_str(&v)
                ))
            }
        };
        let name = need("name")?;
        if !spec::name_ok(&name) {
            return Err(format!(
                "name: String should match pattern '{}', got {}",
                spec::NAME_PATTERN,
                pyjson::repr_str(&name)
            ));
        }
        let pol = t
            .get("politeness")
            .and_then(|p| p.as_table())
            .ok_or("politeness: Field required")?;
        let int = |k: &str, d: i64| pol.get(k).and_then(|v| v.as_integer()).unwrap_or(d);
        let timeout = pol
            .get("timeout_s")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            .unwrap_or(30.0);
        let max_range = need("max_range")?;
        if parse_duration(&max_range).is_err() {
            return Err(format!("max_range: not a duration: {}", pyjson::repr_str(&max_range)));
        }
        let entry = PublicSource {
            name,
            url: need("url")?,
            backend: one_of("backend", need("backend")?, &BACKENDS)?,
            flavor: one_of("flavor", s("flavor").unwrap_or_else(|| "prometheus".into()), &FLAVORS)?,
            resolution_ms: t.get("resolution_ms").and_then(|v| v.as_integer()).unwrap_or(15_000),
            politeness: Politeness {
                max_concurrency: int("max_concurrency", 4),
                min_interval_ms: int("min_interval_ms", 0),
                timeout_s: timeout,
                max_range_s: pol.get("max_range_s").and_then(|v| v.as_integer()),
            },
            max_range,
            suggested_use: need("suggested_use")?,
            index_pattern: s("index_pattern"),
            time_field: s("time_field"),
        };
        if out.iter().any(|e| e.name == entry.name) {
            return Err(format!(
                "duplicate public source {} in {file}",
                pyjson::repr_str(&entry.name)
            ));
        }
        out.push(entry);
    }
    Ok(out)
}

/// `$TN_SOURCES_FILE`, else `$XDG_CONFIG_HOME/telemetry-nerd/sources.toml` (default
/// `~/.config/telemetry-nerd/sources.toml`); `env` looks a variable up.
fn user_registry_file_in(env: impl Fn(&str) -> Option<String>) -> std::path::PathBuf {
    let set = |k: &str| env(k).filter(|v| !v.is_empty());
    if let Some(p) = set("TN_SOURCES_FILE") {
        return p.into();
    }
    let config = set("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env("HOME").unwrap_or_default()).join(".config"));
    config.join("telemetry-nerd").join("sources.toml")
}

/// The built-in registry with the user's file over it (a user entry with a built-in's name
/// wins). A missing user file is no user entries; one that does not parse or validate is an
/// error naming it, never skipped.
fn load_registry(builtin: &str, user: &std::path::Path) -> std::result::Result<Vec<PublicSource>, String> {
    let mut out = parse_registry(builtin, "public-sources.toml").map_err(|e| format!("public-sources.toml: {e}"))?;
    let text = match std::fs::read_to_string(user) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(format!("source registry {}: {e}", user.display())),
    };
    let name = user
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let entries = parse_registry(&text, &name).map_err(|e| format!("source registry {}: {e}", user.display()))?;
    for e in entries {
        match out.iter_mut().find(|x| x.name == e.name) {
            Some(slot) => *slot = e,
            None => out.push(e),
        }
    }
    Ok(out)
}

fn registry() -> &'static std::result::Result<Vec<PublicSource>, String> {
    static R: OnceLock<std::result::Result<Vec<PublicSource>, String>> = OnceLock::new();
    R.get_or_init(|| load_registry(REGISTRY_TOML, &user_registry_file_in(|k| std::env::var(k).ok())))
}

/// Read the registry (once): `serve` calls it at startup and refuses to start on an error, so
/// a bad user file is a message naming it, not a panic in the first tool call that lists it.
pub fn check_public_sources() -> std::result::Result<usize, String> {
    registry().as_ref().map(|r| r.len()).map_err(Clone::clone)
}

/// The built-in registry with the user's file over it (read once; see check_public_sources).
pub fn public_sources() -> &'static Vec<PublicSource> {
    match registry() {
        Ok(r) => r,
        // unreachable in the daemon: serve checked the registry before it took requests
        Err(e) => panic!("{e}"),
    }
}

pub fn public_source(name: &str) -> Option<&'static PublicSource> {
    public_sources().iter().find(|p| p.name == name)
}

#[cfg(test)]
mod registry_tests {
    //! The public-source registry and the user's file over it (was tests/unit/test_public_sources.py
    //! in-process: load_registry, user_registry_file, the Grafana override).

    use super::*;

    const USER: &str = r#"
[[source]]
name = "lab"
url = "https://lab.example/grafana/api/datasources/proxy/uid/lab-vm"
backend = "victoriametrics"
flavor = "victoriametrics"
resolution_ms = 15000
max_range = "15d"
suggested_use = "A lab's metrics behind its Grafana"
politeness = { max_concurrency = 1, min_interval_ms = 500, timeout_s = 30 }

[[source]]
name = "lab-logs"
url = "https://lab.example/grafana/api/datasources/proxy/uid/lab-es"
backend = "elasticsearch"
flavor = "elasticsearch"
index_pattern = "access-*"
time_field = "@timestamp"
max_range = "4d"
suggested_use = "The lab's access logs"
politeness = { max_concurrency = 1, min_interval_ms = 500, timeout_s = 30 }

[[source]]
name = "prometheus-demo"
url = "https://mirror.example/prometheus"
backend = "prometheus"
max_range = "1d"
suggested_use = "A user's own entry wins over the built-in one"
politeness = { max_concurrency = 1, min_interval_ms = 500, timeout_s = 30 }
"#;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("tn-registry-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn user_file(name: &str, text: &str) -> std::path::PathBuf {
        let p = tmp(name).join("sources.toml");
        std::fs::write(&p, text).unwrap();
        p
    }

    fn by_name(r: &[PublicSource], name: &str) -> PublicSource {
        r.iter()
            .find(|p| p.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name}"))
    }

    fn builtin() -> Vec<PublicSource> {
        parse_registry(REGISTRY_TOML, "public-sources.toml").unwrap()
    }

    #[test]
    fn the_built_in_registry_is_polite_and_every_entry_connects() {
        let r = builtin();
        assert!(r.len() >= 5);
        for p in &r {
            assert!(
                p.politeness.max_concurrency <= 2 && p.politeness.min_interval_ms >= 500,
                "{}",
                p.name
            );
            assert!(p.politeness.timeout_s >= 30.0, "{}", p.name);
            assert!(!p.suggested_use.trim().is_empty() && p.max_range_s() > 0, "{}", p.name);
            let spec = p.to_spec(None).unwrap_or_else(|e| panic!("{}: {e:?}", p.name));
            assert_eq!(spec.url, p.url);
            assert_eq!(spec.politeness.max_concurrency, p.politeness.max_concurrency);
            assert_eq!(spec.politeness.min_interval_ms, p.politeness.min_interval_ms);
            assert_eq!(spec.politeness.max_range_s, Some(p.max_range_s()));
            assert_eq!(
                p.flavor == "victoriametrics",
                p.backend == "victoriametrics",
                "{}",
                p.name
            );
        }
    }

    #[test]
    fn a_user_file_adds_and_overrides_entries() {
        let path = user_file("add", USER);
        let r = load_registry(REGISTRY_TOML, &path).unwrap();
        let base = builtin();
        assert_eq!(r.len(), base.len() + 2);
        // a built-in keeps its place; the user's entry replaces it
        assert_eq!(
            r.iter().position(|p| p.name == "prometheus-demo"),
            base.iter().position(|p| p.name == "prometheus-demo")
        );
        assert_eq!(by_name(&r, "prometheus-demo").url, "https://mirror.example/prometheus");
        let logs = by_name(&r, "lab-logs").to_spec(None).unwrap();
        assert_eq!(logs.flavor, "elasticsearch");
        assert!(logs.grafana_proxy);
        assert_eq!(logs.index_pattern.as_deref(), Some("access-*"));
        assert_eq!(logs.resolution_ms, None);
    }

    #[test]
    fn no_user_file_is_the_built_in_registry_alone() {
        let r = load_registry(REGISTRY_TOML, &tmp("none").join("none.toml")).unwrap();
        let names = |r: &[PublicSource]| r.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&r), names(&builtin()));
    }

    #[test]
    fn a_bad_user_file_is_an_error_naming_it_never_skipped() {
        for (case, text) in [
            ("missing", "[[source]]\nname = \"x\"\n"),
            ("toml", "[[source]\nname = "),
            (
                "backend",
                &USER.replace("backend = \"victoriametrics\"", "backend = \"influx\""),
            ),
            (
                "extra",
                &USER.replace("max_range = \"1d\"", "max_range = \"1d\"\nmax_rnage = \"2d\""),
            ),
            ("name", &USER.replace("name = \"lab\"", "name = \"Lab Metrics\"")),
            (
                "duplicate",
                &format!(
                    "{USER}{}",
                    &USER[USER.find("[[source]]").unwrap()..USER.find("[[source]]\nname = \"lab-logs\"").unwrap()]
                ),
            ),
            (
                "range",
                &USER.replace("max_range = \"15d\"", "max_range = \"two weeks\""),
            ),
        ] {
            let path = user_file(case, text);
            let e = load_registry(REGISTRY_TOML, &path).expect_err(case);
            assert!(e.contains(&path.display().to_string()), "{case}: {e}");
        }
        // a user file that cannot be read (a directory) is an error too, not an empty file
        let dir = tmp("dir");
        assert!(load_registry(REGISTRY_TOML, &dir).is_err());
    }

    #[test]
    fn the_user_file_is_tn_sources_file_else_under_xdg_config_home_else_home() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        };
        assert_eq!(
            user_registry_file_in(env(&[("TN_SOURCES_FILE", "/a/s.toml"), ("XDG_CONFIG_HOME", "/c")])),
            std::path::PathBuf::from("/a/s.toml")
        );
        assert_eq!(
            user_registry_file_in(env(&[
                ("TN_SOURCES_FILE", ""),
                ("XDG_CONFIG_HOME", "/c"),
                ("HOME", "/h")
            ])),
            std::path::PathBuf::from("/c/telemetry-nerd/sources.toml")
        );
        assert_eq!(
            user_registry_file_in(env(&[("XDG_CONFIG_HOME", ""), ("HOME", "/h")])),
            std::path::PathBuf::from("/h/.config/telemetry-nerd/sources.toml")
        );
    }

    #[test]
    fn the_grafana_override_keeps_the_datasource_path() {
        let r = load_registry(REGISTRY_TOML, &user_file("grafana", USER)).unwrap();
        let lab = by_name(&r, "lab");
        assert_eq!(lab.grafana_url(), Some("https://lab.example/grafana"));
        let spec = lab.to_spec(Some("http://127.0.0.1:8088/grafana/")).unwrap();
        assert_eq!(
            spec.url,
            "http://127.0.0.1:8088/grafana/api/datasources/proxy/uid/lab-vm"
        );
        assert_eq!(
            (spec.flavor.as_str(), spec.resolution_ms),
            ("victoriametrics", Some(15_000))
        );
        assert!(!spec.grafana_proxy, "a PromQL datasource proxy is a plain URL prefix");
        let logs = by_name(&r, "lab-logs").to_spec(Some("http://g:3000")).unwrap();
        assert_eq!(logs.url, "http://g:3000/api/datasources/proxy/uid/lab-es");
        assert!(logs.grafana_proxy);
        let e = by_name(&r, "prometheus-demo").to_spec(Some("http://g")).unwrap_err();
        assert!(format!("{e:?}").contains("not behind a Grafana"), "{e:?}");
    }
}
