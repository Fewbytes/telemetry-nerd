//! The daemon side of every compute call (spec 2.6, 2.7; port of `compute/client.py`
//! `RemoteCompute.call`): the caller has prefetched; here the inputs are exported (the Arrow IPC
//! cache, written from DuckDB on the calling thread's own connection), the lookups the compute
//! side used to make through a callable are resolved into the request's `ctx` (catalog facts, the
//! ancestors' metas; the caller adds siblings, ratios, history and the profile), the request goes
//! to the worker pool, and the answer is post-processed: recorded statistics are stored, outputs
//! are read back, the request directory is deleted.
//!
//! Answers are remembered by request (method, input ids, args, ctx, now): inputs are immutable
//! datasets, so a panel refresh or a repeated call answers without a compute call. Entries naming
//! a deleted dataset are dropped with its export.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tn_compute::inputs::{self, InputCache};
pub use tn_compute::protocol::Context;
use tn_compute::protocol::FactsWire;
use tn_compute::{CallError, Pool, PoolConfig};
use tn_model::dataset::DatasetMeta;
use tn_model::series::FetchResult;

use crate::app::App;
use crate::cancel;
use crate::dataset_store;
use crate::error::{AppError, Result};

pub use tn_compute::config::LONG_DEADLINE;

/// answers kept (spec 1.3: compute keeps no state, so the daemon remembers)
pub const MEMO_ENTRIES: usize = 256;

/// An output table read back: the frame and its meta document.
pub type Output = (FetchResult, Map<String, Value>);

/// A call's value, its outputs and the statistics it recorded.
type Answer = (Value, HashMap<String, Output>, Vec<Map<String, Value>>);

struct MemoEntry {
    key: [u8; 32],
    value: Value,
    outputs: HashMap<String, Output>,
    stats: Vec<Map<String, Value>>,
    ids: Vec<String>,
}

#[derive(Default)]
struct Memo {
    entries: VecDeque<MemoEntry>,
    off: bool,
}

/// The compute bridge of one daemon: the pool, the input cache (made on the first call: a daemon
/// that never computes writes no scratch), the answer memo.
pub struct Compute {
    pub pool: Arc<Pool>,
    /// tier-2 kernels, one per workspace (run_code). On even with TN_COMPUTE=off: that disables
    /// models; the kernel runs the agent's own code, as the Python daemon's does.
    pub kernels: Arc<tn_compute::Kernels>,
    root: PathBuf,
    cache: OnceLock<std::result::Result<InputCache, String>>,
    memo: Mutex<Memo>,
    prewarmed: AtomicBool,
    /// what the last op on a dataset was run with (`diagnostics.remember`, `fleets.remember`,
    /// `seasonal`/`seasonal_dist`/`littles` `_last`): `show` draws its analysis marks with it.
    /// Keyed (op, dataset); process memory, as in the Python daemon.
    last: Mutex<HashMap<(String, String), Value>>,
}

impl Compute {
    /// The daemon's pool: its log in `<data_dir>/compute.log`, a cgroup v2 memory cap where one
    /// can be delegated; `off` (TN_COMPUTE=off) disables it.
    pub fn new(data_dir: &std::path::Path, version: &str, off: bool) -> Compute {
        let mut cfg = PoolConfig::from_env(data_dir.join("compute.log"), version, true);
        if off {
            cfg.enabled = false;
        }
        let search = cfg.clone();
        let kernels =
            tn_compute::Kernels::new(tn_compute::KernelConfig::from_env(data_dir, version, true), move || {
                search.resolve()
            });
        let root = std::env::var("TN_COMPUTE_SCRATCH")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("compute"));
        Compute {
            pool: Pool::new(cfg),
            kernels,
            root,
            cache: OnceLock::new(),
            memo: Mutex::new(Memo::default()),
            prewarmed: AtomicBool::new(false),
            last: Mutex::new(HashMap::new()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.pool.config.enabled
    }

    /// One worker imports in the background after a session's first query (spec 2.2).
    pub fn prewarm_once(&self) {
        if self.enabled() && !self.prewarmed.swap(true, Ordering::Relaxed) {
            self.pool.prewarm();
        }
    }

    /// `/api/health`'s `compute`.
    pub fn status(&self) -> Value {
        if !self.enabled() {
            return json!({"reason": "disabled", "state": "disabled", "workers": 0});
        }
        self.pool.status().to_json()
    }

    /// The probe at startup (spec 5.2), off the request path: a missing or mismatched install
    /// shows in /api/health and refuses calls for 10 s; an installed one is left to its first
    /// spawn.
    pub fn probe_in_background(self: &Arc<Self>) {
        if !self.enabled() || self.pool.config.attach.is_some() {
            return;
        }
        let pool = self.pool.clone();
        std::thread::Builder::new()
            .name("tn-compute-probe".into())
            .spawn(move || {
                if let Err(e) = pool.probe() {
                    tracing::info!("compute: {e}");
                }
            })
            .ok();
    }

    fn cache(&self, app: &App) -> Result<&InputCache> {
        self.cache
            .get_or_init(|| {
                let token = store_token(app).map_err(|e| e.to_string())?;
                let max = std::env::var("TN_COMPUTE_CACHE")
                    .map(|v| inputs::cache_bytes(&v))
                    .unwrap_or(inputs::DEFAULT_CACHE_BYTES);
                InputCache::open(&self.root, &token, max).map_err(|e| format!("{e:#}"))
            })
            .as_ref()
            .map_err(|e| AppError::Internal(format!("compute input cache: {e}")))
    }

    /// The input cache (made on first use), for exports outside a call (a profile's hourly frame).
    pub fn input_cache(&self, app: &App) -> Result<&InputCache> {
        self.cache(app)
    }

    /// Delete the exports and remembered answers of deleted datasets.
    pub fn forget(&self, ids: &[String]) {
        {
            let mut m = self.memo.lock().unwrap_or_else(|e| e.into_inner());
            m.entries.retain(|e| !e.ids.iter().any(|i| ids.contains(i)));
        }
        if let Some(Ok(c)) = self.cache.get() {
            c.forget(ids);
        }
    }

    /// Record what op `op` last ran on `dataset` with.
    pub fn remember(&self, op: &str, dataset: &str, config: Value) {
        let mut m = self.last.lock().unwrap_or_else(|e| e.into_inner());
        m.insert((op.to_string(), dataset.to_string()), config);
    }

    /// What op `op` last ran on `dataset` with (None: never in this process).
    pub fn last(&self, op: &str, dataset: &str) -> Option<Value> {
        let m = self.last.lock().unwrap_or_else(|e| e.into_inner());
        m.get(&(op.to_string(), dataset.to_string())).cloned()
    }

    /// Remember nothing from now on (tests).
    pub fn memo_off(&self) {
        let mut m = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        m.off = true;
        m.entries.clear();
    }

    fn memo_get(&self, key: &[u8; 32]) -> Option<Answer> {
        let mut m = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        let i = m.entries.iter().position(|e| &e.key == key)?;
        let e = m.entries.remove(i)?;
        let out = (e.value.clone(), e.outputs.clone(), e.stats.clone());
        m.entries.push_back(e);
        Some(out)
    }

    fn memo_put(&self, e: MemoEntry) {
        let mut m = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        if m.off {
            return;
        }
        m.entries.retain(|x| x.key != e.key);
        m.entries.push_back(e);
        while m.entries.len() > MEMO_ENTRIES {
            m.entries.pop_front();
        }
    }
}

/// `DatasetStore.token`: a random name of this store, made once and kept in it.
fn store_token(app: &App) -> Result<String> {
    app.duck.with(|con| {
        let get = |con: &duckdb::Connection| -> Result<Option<String>> {
            let mut st = con.prepare("SELECT value FROM store_facts WHERE key = 'token'")?;
            let mut rows = st.query([])?;
            Ok(match rows.next()? {
                Some(r) => Some(r.get::<_, String>(0)?),
                None => None,
            })
        };
        if let Some(t) = get(con)? {
            return Ok(t);
        }
        let seed = format!(
            "{}-{:?}-{:?}",
            std::process::id(),
            std::time::SystemTime::now(),
            std::thread::current().id()
        );
        let hex: String = Sha256::digest(seed.as_bytes())
            .iter()
            .take(6)
            .map(|b| format!("{b:02x}"))
            .collect();
        con.execute(
            "INSERT INTO store_facts VALUES ('token', ?) ON CONFLICT DO NOTHING",
            [&hex],
        )?;
        Ok(get(con)?.unwrap_or(hex))
    })
}

static STRING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`[^`]*`"#).expect("regex"));
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z_:][A-Za-z0-9_:.]*").expect("regex"));

/// Every name an expression could look a metric up by (string literals removed): its
/// identifiers, and the parts of a dotted field path (`client.expr_tokens`).
pub fn expr_tokens(expr: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let add = |t: &str, out: &mut Vec<String>| {
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    };
    let clean = STRING.replace_all(expr, " ");
    for m in TOKEN.find_iter(&clean) {
        let t = m.as_str();
        add(t, &mut out);
        if t.contains('.') {
            for p in t.split('.').filter(|p| !p.is_empty()) {
                add(p, &mut out);
            }
        }
    }
    out
}

/// What one compute call sends (the caller's half of `RemoteCompute.call`).
pub struct Request<'a> {
    pub method: &'a str,
    /// the datasets the call reads (exported first); empty ids are skipped
    pub inputs: Vec<String>,
    pub args: Value,
    /// siblings, ratios, history, profile, profile_period (facts and metas are added here)
    pub ctx: Context,
    /// the caller's feature, as compute_unavailable names it
    pub feature: &'a str,
    pub deadline: Option<Duration>,
    /// frame inputs for this request only (a profile's fetched history)
    pub frames: Vec<(String, FetchResult)>,
    pub now_ms: Option<i64>,
    /// the judge reads a ratio's parts through its parents (verdict error_ratio)
    pub parents: bool,
}

impl<'a> Request<'a> {
    pub fn new(method: &'a str, inputs: Vec<String>, args: Value, feature: &'a str) -> Request<'a> {
        Request {
            method,
            inputs,
            args,
            ctx: Context::default(),
            feature,
            deadline: None,
            frames: vec![],
            now_ms: None,
            parents: false,
        }
    }
}

fn dataset_names(app: &App, meta: &DatasetMeta) -> Result<Vec<String>> {
    let mut names = if meta.code_node().is_some() {
        vec![]
    } else {
        expr_tokens(&meta.expr)
    };
    let table = match meta.representation.as_str() {
        "distribution" => "dist_columns",
        "bucket_agg" | "sample" | "quantile" => "dataset_rows",
        _ => return Ok(names),
    };
    let label_names = app.datasets.names(&meta.id, || {
        let (labels, committed) = app.duck.with(|con| {
            let mut st = con.prepare_cached(&format!(
                "SELECT labels FROM series WHERE series_id IN (
                   SELECT DISTINCT series_id FROM {table} WHERE dataset_id = ?) ORDER BY series_id"
            ))?;
            let rows = st
                .query_map([&meta.id], |r| r.get::<_, String>(0))?
                .collect::<duckdb::Result<Vec<_>>>()?;
            Ok::<_, AppError>((rows, !app.duck.in_transaction()))
        })?;
        let mut out: Vec<String> = vec![];
        for l in labels {
            if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&l)
                && let Some(n) = m.get("__name__").and_then(Value::as_str)
                && !out.iter().any(|x| x == n)
            {
                out.push(n.to_string());
            }
        }
        Ok((out, committed))
    })?;
    for n in label_names.iter() {
        if !names.contains(n) {
            names.push(n.clone());
        }
    }
    Ok(names)
}

fn facts(app: &App, metas: &[DatasetMeta]) -> Result<BTreeMap<String, BTreeMap<String, FactsWire>>> {
    let mut out: BTreeMap<String, BTreeMap<String, FactsWire>> = BTreeMap::new();
    for meta in metas {
        let names = dataset_names(app, meta)?;
        let per = out.entry(meta.source.clone()).or_default();
        for name in names {
            if per.contains_key(&name) {
                continue;
            }
            let f = app.catalog_facts(&meta.source, &name)?;
            per.insert(
                name,
                FactsWire {
                    unit: f.unit,
                    type_: f.r#type,
                    unit_provenance: f.unit_provenance,
                    statistic: f.statistic,
                },
            );
        }
    }
    Ok(out)
}

/// The metas of the inputs' ancestors that are not inputs (the uncertainty walk reads them).
fn ancestors(app: &App, metas: &[DatasetMeta], have: &[String]) -> Result<BTreeMap<String, Map<String, Value>>> {
    let mut out = BTreeMap::new();
    let mut todo: Vec<String> = metas.iter().flat_map(|m| m.parents.clone()).collect();
    while let Some(pid) = todo.pop() {
        if have.contains(&pid) || out.contains_key(&pid) {
            continue;
        }
        let pm = match dataset_store::meta(app, &pid) {
            Ok(m) => m,
            Err(AppError::NotFound(_)) => continue,
            Err(e) => return Err(e),
        };
        todo.extend(pm.parents.clone());
        if let Value::Object(m) = pm.to_json() {
            out.insert(pid, m);
        }
    }
    Ok(out)
}

/// A pool error as the Python daemon raises it: compute_unavailable (with the caller's feature),
/// a refusal (verbatim), not found, cancelled, or an internal error.
pub fn app_error(e: CallError, feature: &str) -> AppError {
    match e {
        CallError::Unavailable { reason, detail, log } => {
            AppError::compute_unavailable_because(&[feature], "drop the compute opt-in", reason.as_str(), detail, log)
        }
        CallError::Refused { message, .. } => AppError::Invalid(message),
        CallError::NotFound(m) => AppError::NotFound(m),
        CallError::Cancelled(m) => AppError::Tool(m),
        CallError::Internal { type_, message } => AppError::Internal(format!("{type_}: {message}")),
    }
}

impl App {
    /// One compute call: its value and its outputs (read back; the request dir is gone).
    pub fn compute_call(&self, req: Request<'_>) -> Result<(Value, HashMap<String, Output>)> {
        let c = &self.compute;
        let mut ids: Vec<String> = vec![];
        for i in req.inputs.iter().filter(|i| !i.is_empty()) {
            if !ids.contains(i) {
                ids.push(i.clone());
            }
        }
        if req.parents {
            for did in ids.clone() {
                for p in dataset_store::meta(self, &did)?.parents {
                    if !ids.contains(&p) {
                        ids.push(p);
                    }
                }
            }
        }
        let cache = c.cache(self)?;
        let mut metas = vec![];
        let mut dirs: BTreeMap<String, PathBuf> = BTreeMap::new();
        for did in &ids {
            let meta = dataset_store::meta(self, did)?;
            let raw = match meta.to_json() {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            let d = self.duck.with(|con| {
                cache
                    .ensure(con, did, &raw)
                    .map_err(|e| AppError::Internal(format!("{e:#}")))
            })?;
            dirs.insert(did.clone(), d);
            metas.push(meta);
        }
        let mut ctx = req.ctx;
        ctx.facts = facts(self, &metas)?;
        ctx.metas = ancestors(self, &metas, &ids)?;
        if let Some(h) = ctx.profile.as_ref().and_then(|p| p.hourly.clone()) {
            dirs.insert(
                h.clone(),
                cache.path(&h).map_err(|e| AppError::Internal(e.to_string()))?,
            );
        }
        let key: Option<[u8; 32]> = req.frames.is_empty().then(|| {
            let handles: Vec<&String> = dirs.keys().collect();
            let doc = json!([req.method, handles, req.args, ctx, req.now_ms]);
            Sha256::digest(serde_json::to_vec(&doc).unwrap_or_default()).into()
        });
        if let Some(k) = &key
            && let Some((value, outputs, stats)) = c.memo_get(k)
        {
            if !stats.is_empty() {
                crate::uncertainty::record_statistics(self, &stats)?;
            }
            return Ok((value, outputs));
        }
        let rdir = cache
            .request_dir()
            .map_err(|e| AppError::Internal(format!("compute request dir: {e:#}")))?;
        let out = (|| -> Result<Answer> {
            let mut all = dirs.clone();
            for (handle, fr) in &req.frames {
                let d = cache
                    .request_frame(&rdir, handle, fr)
                    .map_err(|e| AppError::Internal(format!("{e:#}")))?;
                all.insert(handle.clone(), d);
            }
            let inputs: Map<String, Value> = all
                .iter()
                .map(|(h, d)| (h.clone(), json!({"dir": d.to_string_lossy()})))
                .collect();
            let params = json!({
                "inputs": inputs,
                "out_dir": rdir.join("out").to_string_lossy(),
                "now_ms": req.now_ms,
                "ctx": ctx,
                "args": req.args,
            });
            let flag = cancel::current();
            let cancelled = || flag.as_ref().is_some_and(cancel::CancelFlag::is_cancelled);
            let res = c
                .pool
                .call(req.method, &params, req.deadline, &cancelled)
                .map_err(|e| app_error(e, req.feature))?;
            if !res.statistics.is_empty() {
                crate::uncertainty::record_statistics(self, &res.statistics)?;
            }
            for n in &res.notes {
                if n.starts_with("facts_missed:") {
                    tracing::warn!("compute {}: {n}", req.method);
                }
            }
            let mut outputs = HashMap::new();
            for o in &res.outputs {
                let got = inputs::read_frame_output(std::path::Path::new(&o.dir), &o.name)
                    .map_err(|e| AppError::Internal(format!("{e:#}")))?;
                outputs.insert(o.name.clone(), got);
            }
            Ok((res.value, outputs, res.statistics))
        })();
        InputCache::done(&rdir);
        let (value, outputs, stats) = out?;
        if let Some(k) = key {
            c.memo_put(MemoEntry {
                key: k,
                value: value.clone(),
                outputs: outputs.clone(),
                stats,
                ids: dirs.keys().cloned().collect(),
            });
        }
        Ok((value, outputs))
    }

    /// `_need_compute` before a model runs: TN_COMPUTE=off refuses as agent-only mode.
    pub fn need_model(&self, tool: &str) -> Result<()> {
        if !self.compute.enabled() {
            return Err(AppError::compute_unavailable(
                &[tool],
                "show the dataset with a plain mark",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_skip_strings_and_split_dotted_paths() {
        assert_eq!(
            expr_tokens(r#"rate(http_requests_total{job="api.x"}[5m])"#),
            ["rate", "http_requests_total", "job", "m"]
        );
        assert_eq!(expr_tokens("event.duration"), ["event.duration", "event", "duration"]);
    }
}
