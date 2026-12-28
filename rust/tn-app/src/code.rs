//! Tier-2 runs (spec 2026-12-24 section 7 P6; port of `core/code_ops.py` and the daemon half of
//! `exchange/run.py`): `run_code` turns a snippet into a `code` node with lineage.
//!
//! ```text
//! node (running) -> prepare the run dir (inputs exported) -> the workspace's kernel runs the
//! code (TN_RUN_DIR=run_dir, cwd=run_dir) and reads its outputs back as a plan
//! (kernel.ingest) -> the plan is stored -> node ok | failed, outputs = datasets
//! ```
//!
//! The kernel is the compute install's exec loop (`tn_compute::kernel`); with no install,
//! `run_code` answers compute_unavailable before any node is made. `TN_COMPUTE=off` (models
//! off, agent-only mode) leaves tier-2 on, as the Python daemon does: the kernel is the agent's
//! own code.
//!
//! Nodes are immutable once finished: a re-run is a new node with `rerun_of`. Events: the caller
//! starts a run (`code.started`); what the run produced is the code's doing (actor `code`:
//! `dataset.created` per output, `code.finished`).
//!
//! Run directories (`<data_dir>/runs/<node>`) are kept while their node runs, among the 20 newest
//! nodes of each workspace, or when one of the node's outputs is drawn, cited, or a parent of
//! another dataset; GC removes the rest after every run and at startup.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tn_compute::inputs;
use tn_compute::kernel::{Exec, ExecError, ExecResult, ExecStatus};
use tn_model::dataset::DatasetMeta;
use tn_model::distribution::{BucketScheme, DistResult};
use tn_model::series::FetchResult;
use tn_model::time::{TimeRange, format_duration, iso};

use crate::app::App;
use crate::dataset_store::{self, Lineage, PutOptions};
use crate::error::{AppError, Result};
use crate::{objects, panels, pyjson, tables};

pub const MAX_CODE_CHARS: usize = 100_000;
pub const MAX_TIMEOUT_S: f64 = 3600.0;
const SHORT_OUTPUT: usize = 1200;
const SHORT_TRACEBACK: usize = 2000;
const TOP_SERIES: usize = 3;
pub const PAGE_DEFAULT: i64 = 4000;
pub const PAGE_MAX: i64 = 20000;
const CODE_PARTS: [&str; 5] = ["all", "stdout", "stderr", "traceback", "code"];
const KEEP_RECENT: usize = 20;
/// a bucket's declared [lo, hi]
type LoHi = (Option<f64>, Option<f64>);
const EXPORTABLE: [&str; 5] = ["bucket_agg", "sample", "distribution", "estimate", "table"];
const UNCERTAINTY_STATUS: [&str; 3] = crate::uncertainty::UNCERTAINTY_STATUS;
const FORMAT_VERSION: i64 = 1;

/// Runs in flight (recovery and GC leave them alone).
#[derive(Default)]
pub struct CodeState {
    running: Mutex<HashSet<String>>,
}

impl CodeState {
    fn running(&self) -> HashSet<String> {
        self.running.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, id: &str, on: bool) {
        let mut r = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if on {
            r.insert(id.to_string());
        } else {
            r.remove(id);
        }
    }
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

fn char_slice(s: &str, start: usize, end: usize) -> String {
    s.chars().skip(start).take(end.saturating_sub(start)).collect()
}

/// `_short`: head and tail of a long text, and where to read the rest.
fn short(text: &str, limit: usize) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let n = chars(text);
    if n <= limit {
        return Some(text.to_string());
    }
    let half = limit / 2;
    Some(format!(
        "{}\n... [{} characters cut; read the rest with code_get] ...\n{}",
        char_slice(text, 0, half),
        n - limit,
        char_slice(text, n - half, n)
    ))
}

/// `_tail`
fn tail(text: &str, limit: usize) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let n = chars(text);
    if n <= limit {
        return Some(text.to_string());
    }
    Some(format!(
        "... [{} characters cut] ...\n{}",
        n - limit,
        char_slice(text, n - limit, n)
    ))
}

fn round6(x: Option<f64>) -> Value {
    match x {
        None => Value::Null,
        Some(v) => json!(pyjson::round_sig(v, 6)),
    }
}

/// `exchange.fmt.check_id`
fn check_id(id: &str, what: &str) -> Result<()> {
    inputs::check_id(id).map(|_| ()).map_err(|_| {
        AppError::invalid(format!(
            "{what} {} is not a valid id (letters, digits, _ or -)",
            pyjson::repr_str(id)
        ))
    })
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// A run's outputs as `ingest_run` gives them.
#[derive(Clone, Default)]
struct Ingest {
    outputs: Vec<Value>,
    issues: Vec<Value>,
}

fn issue(name: &str, code: &str, message: &str) -> Value {
    json!({"name": name, "code": code, "message": message})
}

/// `_scan`: committed output names (meta file present) and issues for everything else.
fn scan(out_dir: &Path) -> (Vec<String>, Vec<Value>) {
    let Ok(rd) = std::fs::read_dir(out_dir) else {
        return (vec![], vec![]);
    };
    let mut names: Vec<String> = rd.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
    names.sort();
    let (mut committed, mut issues, mut data) = (vec![], vec![], std::collections::BTreeSet::new());
    for n in names {
        if n.starts_with(inputs::TMP_PREFIX) {
            issues.push(issue(&n, "partial_write", "half-written file (writer died)"));
        } else if let Some(stem) = n.strip_suffix(".meta.json") {
            committed.push(stem.to_string());
        } else if n.ends_with(".arrow") {
            data.insert(n.split('.').next().unwrap_or_default().to_string());
        }
    }
    for n in data {
        if !committed.contains(&n) {
            issues.push(issue(
                &n,
                "uncommitted",
                "data without a meta file: tn.put did not finish",
            ));
        }
    }
    (committed, issues)
}

fn write_json_atomic(path: &Path, v: &Value) -> std::io::Result<()> {
    let tmp = path.with_file_name(format!(
        "{}{}",
        inputs::TMP_PREFIX,
        path.file_name().and_then(|n| n.to_str()).unwrap_or("x")
    ));
    std::fs::write(&tmp, pyjson::dumps(v))?;
    std::fs::rename(tmp, path)
}

impl App {
    /// `<data_dir>/workspaces/<wid>/runs`: a workspace's run dirs go with it when it is deleted.
    fn runs_root(&self, wid: &str) -> PathBuf {
        self.workspace_dir(wid).join("runs")
    }

    pub fn run_dir(&self, wid: &str, node: &str) -> Result<PathBuf> {
        check_id(node, "code node id")?;
        Ok(self.runs_root(wid).join(node))
    }

    /// `make_unit_of`: an input's unit, declared or as the catalog infers it.
    fn unit_of(&self, meta: &DatasetMeta) -> Option<String> {
        if meta.unit.as_deref().is_some_and(|u| !u.is_empty()) || meta.producer.is_some() {
            return meta.unit.clone();
        }
        let lookup = |m: &str| crate::catalog_read::catalog().facts(self, &meta.source, m);
        tn_charts::units::infer_unit(&meta.expr, &lookup)
    }

    /// `_export`: one input in the exchange format.
    fn export_input(&self, dir: &Path, handle: &str) -> Result<()> {
        let meta = dataset_store::meta(self, handle)?;
        let rep = meta.representation.as_str();
        if !EXPORTABLE.contains(&rep) {
            return Err(AppError::invalid(format!(
                "{handle} is a {rep} dataset; tier-2 inputs can be {}",
                EXPORTABLE.join(", ")
            )));
        }
        let Value::Object(raw) = meta.to_json() else {
            return Err(AppError::Internal(format!("{handle}: unreadable meta")));
        };
        let (files, rows) = if rep == tables::TABLE {
            // a table input: its rows, as stored (tn.table reads them)
            let (files, n) = tables::export_rows(self, dir, handle)?;
            (files, Some(n))
        } else {
            self.duck.with(|con| {
                inputs::write_dataset_tables(con, dir, handle, &raw).map_err(|e| AppError::Internal(format!("{e:#}")))
            })?
        };
        let mut doc = raw.clone();
        doc.remove("id");
        doc.insert("version".into(), json!(FORMAT_VERSION));
        doc.insert("handle".into(), json!(handle));
        doc.insert("unit".into(), json!(self.unit_of(&meta)));
        let mut caveats: Vec<String> = meta.source_caveats.clone();
        if meta.partial != 0 {
            caveats.push("partial".into());
        }
        if !meta.failed_spans.is_empty() {
            caveats.push("failed_spans".into());
        }
        doc.insert("caveats".into(), json!(dataset_store::union(&[&caveats])));
        doc.insert("tables".into(), Value::Object(files));
        doc.insert("rows".into(), json!(rows.unwrap_or(0)));
        write_json_atomic(&dir.join(inputs::meta_file(handle)), &Value::Object(doc))
            .map_err(|e| AppError::Internal(format!("{handle}: {e}")))?;
        Ok(())
    }

    /// `prepare_run`: a fresh run dir with the declared inputs exported; run.json last.
    fn prepare_run(&self, wid: &str, node: &str, handles: &[String]) -> Result<PathBuf> {
        for h in handles {
            check_id(h, "input handle")?;
        }
        let run = self.run_dir(wid, node)?;
        let io = |e: std::io::Error| AppError::Internal(e.to_string());
        if run.exists() {
            std::fs::remove_dir_all(&run).map_err(io)?;
        }
        std::fs::create_dir_all(run.join("inputs")).map_err(io)?;
        std::fs::create_dir_all(run.join("outputs")).map_err(io)?;
        let made = (|| -> Result<()> {
            for h in handles {
                self.export_input(&run.join("inputs"), h)?;
            }
            write_json_atomic(
                &run.join("run.json"),
                &json!({"version": FORMAT_VERSION, "code_node": node, "inputs": handles}),
            )
            .map_err(io)
        })();
        if let Err(e) = made {
            let _ = std::fs::remove_dir_all(&run);
            return Err(e);
        }
        Ok(run)
    }

    fn check_code_inputs(&self, inputs: &[String]) -> Result<Vec<String>> {
        let mut handles: Vec<String> = vec![];
        for h in inputs {
            if !handles.contains(h) {
                handles.push(h.clone());
            }
        }
        for h in &handles {
            let meta = dataset_store::meta(self, h)?;
            if !EXPORTABLE.contains(&meta.representation.as_str()) {
                return Err(AppError::invalid(format!(
                    "{h} is a {} dataset; run_code inputs can be {} (query the histogram or the underlying \
                     series instead of a percentile)",
                    meta.representation,
                    EXPORTABLE.join(", ")
                )));
            }
        }
        Ok(handles)
    }

    /// `CodeOps.run`: validation problems refuse (no node); everything after that, including a
    /// failing, timed-out or crashing run, ends as a finished node (its JSON).
    pub fn code_run(
        &self,
        wid: &str,
        code: &str,
        inputs: &[String],
        timeout_s: Option<f64>,
        actor: &str,
        rerun_of: Option<&str>,
    ) -> Result<Value> {
        if let Err(e) = self.compute.kernels.available(wid) {
            return Err(crate::compute::app_error(e, "run_code").retarget(&["run_code"], "use the tier-1 tools"));
        }
        if code.trim().is_empty() {
            return Err(AppError::invalid("code is empty"));
        }
        let n = chars(code);
        if n > MAX_CODE_CHARS {
            return Err(AppError::invalid(format!(
                "code is {n} characters; the limit is {MAX_CODE_CHARS}"
            )));
        }
        if let Some(t) = timeout_s
            && !(t > 0.0 && t <= MAX_TIMEOUT_S)
        {
            return Err(AppError::invalid("timeout_s must be in (0, 3600]"));
        }
        let handles = self.check_code_inputs(inputs)?;
        let node = self.ws_tx(wid, |tx| {
            let id = self.mint(tn_model::ids::Kind::Code);
            let node = json!({
                "id": id, "code": code, "inputs": handles, "status": "running", "author": actor,
                "created_at_ms": self.now_ms(), "finished_at_ms": null, "timeout_s": timeout_s,
                "rerun_of": rerun_of, "exec_status": null, "duration_s": null, "stdout": "",
                "stderr": "", "result": null, "error": null, "traceback": null, "restarted": false,
                "truncated": false, "outputs": [], "issues": [],
            });
            objects::insert(tx, "code", &node, None)?;
            self.log.append(
                tx,
                actor,
                "code.started",
                Some(&id),
                json!({"inputs": handles, "rerun_of": rerun_of, "lines": code.matches('\n').count() + 1}),
            )?;
            Ok(node)
        })?;
        let id = s(&node, "id");
        self.code.set(&id, true);
        let out = self.code_execute(wid, &node);
        self.code.set(&id, false);
        self.code_gc_quietly(wid);
        out
    }

    /// `CodeOps.rerun`: a node's code again on the same inputs, as a new node.
    /// `wid`: the node's own workspace (R3); the new node is made there.
    pub fn code_rerun(&self, wid: &str, node_id: &str, timeout_s: Option<f64>, actor: &str) -> Result<Value> {
        let old = self.ws(wid, |con| objects::get(con, "code", node_id))?;
        let inputs: Vec<String> = old["inputs"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let timeout = timeout_s.or_else(|| old["timeout_s"].as_f64());
        self.code_run(wid, &s(&old, "code"), &inputs, timeout, actor, Some(node_id))
    }

    fn code_execute(&self, wid: &str, node: &Value) -> Result<Value> {
        let id = s(node, "id");
        let handles: Vec<String> = node["inputs"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let run_dir = match self.prepare_run(wid, &id, &handles) {
            Ok(d) => d,
            Err(e) => {
                return self.code_finish(
                    wid,
                    node,
                    &ExecResult::failed(ExecStatus::Error, format!("inputs: {}", e.message())),
                    None,
                    "not_run",
                );
            }
        };
        let flag = crate::cancel::current();
        let cancelled = || flag.as_ref().is_some_and(crate::cancel::CancelFlag::is_cancelled);
        let env = [(String::from("TN_RUN_DIR"), run_dir.to_string_lossy().into_owned())];
        let timeout = node["timeout_s"].as_f64().map(Duration::from_secs_f64);
        let exec = self.compute.kernels.execute(
            wid,
            &s(node, "code"),
            &env,
            Some(&run_dir),
            timeout,
            Some((&run_dir, &id)),
            &cancelled,
        );
        let Exec { result: res, ingest } = match exec {
            Ok(x) => x,
            Err(ExecError::Closed) => {
                return self.code_finish(
                    wid,
                    node,
                    &ExecResult::failed(ExecStatus::Error, "kernel manager is closed"),
                    None,
                    "not_run",
                );
            }
            Err(ExecError::Cancelled) => {
                // the caller went away: never leave the node running
                self.code_finish(
                    wid,
                    node,
                    &ExecResult::failed(ExecStatus::Error, "cancelled: the request was abandoned"),
                    None,
                    "cancelled",
                )?;
                return Err(AppError::tool("cancelled"));
            }
        };
        let status = res.status.as_str();
        let stored = if res.ok() {
            match ingest {
                Some(Ok(plan)) => self.store_plan(&id, &plan),
                Some(Err(e)) => Err(AppError::Internal(e)),
                None => Ok(Ingest::default()),
            }
        } else {
            let (committed, mut issues) = scan(&run_dir.join("outputs"));
            issues.extend(
                committed
                    .iter()
                    .map(|n| issue(n, "run_failed", "the run failed; its outputs are not ingested")),
            );
            Ok(Ingest {
                outputs: vec![],
                issues,
            })
        };
        match stored {
            Ok(ing) => self.code_finish(wid, node, &res, Some(ing), status),
            Err(e) => {
                tracing::warn!("run_code: ingest of {id} failed: {e}");
                let failed = ExecResult {
                    status: ExecStatus::Error,
                    error: Some(format!("ingest failed: {}", e.message())),
                    traceback: None,
                    ..res.clone()
                };
                self.code_finish(wid, node, &failed, None, status)
            }
        }
    }

    /// Store the kernel's ingest plan (`exchange/plan.py`): fits first, so a prediction's `@fit`
    /// parent is a dataset id by the time it is stored.
    fn store_plan(&self, node: &str, plan: &Value) -> Result<Ingest> {
        let mut out = Ingest::default();
        if let Some(issues) = plan["issues"].as_array() {
            out.issues.extend(issues.iter().cloned());
        }
        let mut done: HashMap<String, String> = HashMap::new();
        for o in plan["outputs"].as_array().into_iter().flatten() {
            let name = s(o, "name");
            let swap = |v: &Value| -> Vec<String> {
                v.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|p| match p.strip_prefix('@') {
                        Some(n) => done.get(n).cloned().unwrap_or_else(|| p.to_string()),
                        None => p.to_string(),
                    })
                    .collect()
            };
            let a = &o["args"];
            let l = &a["lineage"];
            let lineage = Lineage {
                producer: l["producer"].clone(),
                parents: swap(&l["parents"]),
                unit: l["unit"].as_str().map(String::from),
                caveats: l["caveats"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c.as_str().map(String::from))
                    .collect(),
                uncertainty: Some(l["uncertainty"].clone()).filter(|u| !u.is_null()),
                fit: Some(l["fit"].clone()).filter(|f| !f.is_null()),
            };
            let rng = TimeRange {
                start_ms: a["rng"][0].as_i64().unwrap_or(0),
                end_ms: a["rng"][1].as_i64().unwrap_or(0),
            };
            let table = |t: &str| -> Result<PathBuf> {
                o["tables"][t]
                    .as_str()
                    .map(PathBuf::from)
                    .ok_or_else(|| AppError::Internal(format!("{name}: the plan has no {t} table")))
            };
            let read = |e: anyhow::Error| AppError::Internal(format!("{name}: {e:#}"));
            let stored = match o["op"].as_str() {
                Some("put") => {
                    let (buckets, interval) = inputs::read_bucket_rows(&table("rows")?).map_err(read)?;
                    let series = inputs::read_series(&table("series")?).map_err(read)?;
                    dataset_store::put(
                        self,
                        &s(a, "source"),
                        &s(a, "expr"),
                        rng,
                        a["step_ms"].as_i64().unwrap_or(0),
                        a["resolution_ms"].as_i64().unwrap_or(0),
                        &FetchResult {
                            buckets,
                            series,
                            ..Default::default()
                        },
                        PutOptions {
                            representation: a["representation"].as_str().map(String::from),
                            semantics_flags: a["semantics_flags"].as_object().cloned().unwrap_or_default(),
                            lineage: Some(lineage),
                            interval,
                            ..Default::default()
                        },
                    )?
                }
                Some("put_distribution") => {
                    let dist = DistResult {
                        rows: inputs::read_dist_rows(&table("rows")?).map_err(read)?,
                        columns: inputs::read_dist_columns(&table("columns")?).map_err(read)?,
                        series: inputs::read_series(&table("series")?).map_err(read)?,
                        scheme: BucketScheme::from_json(&a["scheme"]),
                        expr: s(a, "expr"),
                        caveats: vec![],
                        failed: vec![],
                    };
                    dataset_store::put_distribution_with(
                        self,
                        &s(a, "source"),
                        rng,
                        a["step_ms"].as_i64().unwrap_or(0),
                        a["resolution_ms"].as_i64().unwrap_or(0),
                        &dist,
                        Some(a["histogram"].clone()).filter(|h| !h.is_null()),
                        a["n_min"].as_i64().unwrap_or(1),
                        "promql",
                        None,
                        Some(lineage),
                    )?
                }
                Some("put_table") => tables::put_code_table(
                    self,
                    &table("rows")?,
                    &s(a, "source"),
                    &s(a, "expr"),
                    a["info"].as_object().cloned().unwrap_or_default(),
                    lineage,
                    a["start_ms"].as_i64().unwrap_or(0),
                    a["end_ms"].as_i64().unwrap_or(0),
                )?,
                other => return Err(AppError::Internal(format!("{name}: unknown plan op {other:?}"))),
            };
            done.insert(name.clone(), stored.id.clone());
            let uncertainty = stored
                .source_caveats
                .iter()
                .find(|c| UNCERTAINTY_STATUS.contains(&c.as_str()))
                .cloned();
            out.outputs.push(json!({
                "name": name, "dataset": stored.id, "representation": stored.representation,
                "rows": o["rows"].as_i64().unwrap_or(0), "caveats": stored.source_caveats,
                "evidence_ok": true, "uncertainty": uncertainty,
            }));
        }
        let _ = node;
        Ok(out)
    }

    /// `_finish`: the node's outcome, its outputs' events and `code.finished`, in one transaction.
    fn code_finish(
        &self,
        wid: &str,
        node: &Value,
        res: &ExecResult,
        ingest: Option<Ingest>,
        exec_status: &str,
    ) -> Result<Value> {
        // a run in flight when its workspace was closed (the close stops its kernel) still
        // records how it ended: that is bookkeeping, like a delivery cursor (R7, ukbj.17), not
        // a change of the closed workspace's content, so it never stays `running`
        let content = self.state(wid)? != "closed";
        match self.code_finish_in(wid, content, node, res, ingest.clone(), exec_status) {
            Err(e) if content && self.state(wid)? == "closed" => {
                tracing::debug!("run_code: {wid} closed while finishing ({})", e.message());
                self.code_finish_in(wid, false, node, res, ingest, exec_status)
            }
            out => out,
        }
    }

    /// `content` false: the startup recovery's write, which a closed workspace accepts too (a
    /// run the daemon lost is no change of the workspace's content).
    fn code_finish_in(
        &self,
        wid: &str,
        content: bool,
        node: &Value,
        res: &ExecResult,
        ingest: Option<Ingest>,
        exec_status: &str,
    ) -> Result<Value> {
        let id = s(node, "id");
        let ok = res.ok() && exec_status == "ok";
        let ing = ingest.unwrap_or_default();
        let mut error = res.error.clone();
        if res.status == ExecStatus::Timeout && error.is_none() {
            let t = node["timeout_s"]
                .as_f64()
                .map_or("the default".into(), pyjson::float_repr);
            error = Some(format!("timed out after {t} s"));
        }
        let write = |tx: &crate::events::Tx<'_>| {
            let mut done = objects::get(tx, "code", &id)?;
            if done["status"] != "running" {
                return Err(AppError::invalid(format!(
                    "code node {id} already finished ({})",
                    s(&done, "status")
                )));
            }
            let duration = (res.duration_s * 1000.0).round() / 1000.0;
            let fields = json!({
                "status": if ok { "ok" } else { "failed" },
                "finished_at_ms": self.now_ms(),
                "exec_status": exec_status,
                "duration_s": duration,
                "stdout": res.stdout, "stderr": res.stderr, "result": res.result,
                "error": if ok { None } else { Some(error.clone().unwrap_or_else(|| res.status.as_str().into())) },
                "traceback": res.traceback, "restarted": res.restarted, "truncated": res.truncated,
                "outputs": ing.outputs, "issues": ing.issues,
            });
            for (k, v) in fields.as_object().into_iter().flatten() {
                done[k] = v.clone();
            }
            objects::update(tx, &id, &done)?;
            for o in &ing.outputs {
                let ds = s(o, "dataset");
                self.log.append(
                    tx,
                    "code",
                    "dataset.created",
                    Some(&ds),
                    json!({"expr": format!("code:{id}/{}", s(o, "name")), "code_node": id}),
                )?;
            }
            self.log.append(
                tx,
                "code",
                "code.finished",
                Some(&id),
                json!({
                    "status": done["status"], "exec_status": exec_status, "duration_s": done["duration_s"],
                    "outputs": ing.outputs.iter().map(|o| o["dataset"].clone()).collect::<Vec<_>>(),
                    "issues": ing.issues.len(), "restarted": done["restarted"], "error": done["error"],
                }),
            )?;
            Ok(done)
        };
        if content {
            self.ws_tx(wid, write)
        } else {
            self.ws_tx_bookkeeping(wid, write)
        }
    }

    // --- recovery and GC ---------------------------------------------------------------------

    /// Every workspace's id (open and closed).
    fn workspace_ids(&self) -> Result<Vec<String>> {
        Ok(self
            .global(crate::workspaces::all)?
            .into_iter()
            .map(|w| w.id.into_string())
            .collect())
    }

    /// `recover`: nodes left running by a daemon that stopped mid-run (startup only).
    pub fn code_recover(&self) -> Result<Vec<String>> {
        let running = self.code.running();
        let mut failed = vec![];
        for wid in self.workspace_ids()? {
            let stale: Vec<Value> = self
                .ws(&wid, |con| objects::list(con, "code", false))?
                .into_iter()
                .filter(|c| c["status"] == "running" && !running.contains(&s(c, "id")))
                .collect();
            for c in stale {
                let r = ExecResult::failed(ExecStatus::Crashed, "interrupted: the daemon stopped during this run");
                self.code_finish_in(&wid, false, &c, &r, None, "interrupted")?;
                failed.push(s(&c, "id"));
            }
        }
        Ok(failed)
    }

    fn referenced_datasets(&self, con: &rusqlite::Connection, _wid: &str) -> Result<HashSet<String>> {
        let mut refs = HashSet::new();
        let ps = panels::list(con, true)?;
        let by_id: HashMap<&str, &panels::Panel> = ps.iter().map(|p| (p.id.as_str(), p)).collect();
        for p in &ps {
            refs.extend(p.datasets.iter().cloned());
        }
        for f in objects::list(con, "finding", false)? {
            for ev in f["evidence"].as_array().into_iter().flatten() {
                match ev["kind"].as_str() {
                    Some("statistic") => {
                        refs.insert(s(ev, "dataset"));
                    }
                    Some("panel") => {
                        if let Some(p) = by_id.get(s(ev, "panel").as_str()) {
                            refs.extend(p.datasets.iter().cloned());
                        } else if let Ok(p) = panels::get(con, &s(ev, "panel")) {
                            refs.extend(p.datasets);
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(refs)
    }

    /// `keep`: the node ids whose run dirs stay.
    /// The run dirs of workspace `wid` to keep: running nodes, its KEEP_RECENT newest, and
    /// nodes whose outputs something still references (in any workspace: a promoted copy).
    fn code_keep(&self, wid: &str) -> Result<HashSet<String>> {
        let mut keep: HashSet<String> = self.code.running();
        let mut refs: HashSet<String> = HashSet::new();
        let nodes = self.ws(wid, |con| objects::list(con, "code", false))?;
        // ids sort by creation time
        let mut ids: Vec<String> = nodes.iter().map(|c| s(c, "id")).collect();
        ids.sort();
        keep.extend(ids.iter().rev().take(KEEP_RECENT).cloned());
        for w in self.workspace_ids()? {
            refs.extend(self.ws(&w, |con| self.referenced_datasets(con, &w))?);
        }
        for parents in crate::datasets::lineage(self)?.into_values() {
            refs.extend(parents);
        }
        for c in &nodes {
            let referenced = c["outputs"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|o| refs.contains(&s(o, "dataset")));
            if c["status"] == "running" || referenced {
                keep.insert(s(c, "id"));
            }
        }
        Ok(keep)
    }

    /// Remove the run dirs GC does not keep; the removed node ids.
    pub fn code_gc(&self, wid: &str) -> Result<Vec<String>> {
        let root = self.runs_root(wid);
        let Ok(rd) = std::fs::read_dir(&root) else {
            return Ok(vec![]);
        };
        let keep = self.code_keep(wid)?;
        let mut dirs: Vec<(String, PathBuf)> = rd
            .filter_map(|e| {
                let e = e.ok()?;
                e.file_type()
                    .ok()?
                    .is_dir()
                    .then(|| (e.file_name().to_string_lossy().into_owned(), e.path()))
            })
            .collect();
        dirs.sort();
        let mut removed = vec![];
        for (name, path) in dirs {
            if !keep.contains(&name) {
                let _ = std::fs::remove_dir_all(path);
                removed.push(name);
            }
        }
        Ok(removed)
    }

    fn code_gc_quietly(&self, wid: &str) {
        match self.code_gc(wid) {
            Ok(r) if !r.is_empty() => tracing::info!("run_code: removed run dirs {}", r.join(", ")),
            Ok(_) => {}
            Err(e) => tracing::warn!("run_code: run dir GC failed: {e}"),
        }
    }

    /// Daemon start: fail interrupted runs, then GC run directories.
    pub fn code_startup(&self) {
        match self.code_recover() {
            Ok(f) if !f.is_empty() => tracing::warn!("run_code: marked interrupted runs failed: {}", f.join(", ")),
            Ok(_) => {}
            Err(e) => tracing::warn!("run_code: recovery failed: {e}"),
        }
        match self.workspace_ids() {
            Ok(ids) => ids.iter().for_each(|w| self.code_gc_quietly(w)),
            Err(e) => tracing::warn!("run_code: run dir GC failed: {e}"),
        }
    }

    // --- reads --------------------------------------------------------------------------------

    pub fn code_get(&self, wid: &str, node_id: &str) -> Result<Value> {
        self.ws(wid, |con| objects::get(con, "code", node_id))
    }

    pub fn code_list(&self, wid: &str) -> Result<Vec<Value>> {
        self.ws(wid, |con| objects::list(con, "code", false))
    }

    /// `text_page`: one bounded page of a node's stored text.
    pub fn code_text_page(&self, wid: &str, node_id: &str, part: &str, offset: i64, limit: i64) -> Result<Value> {
        if !CODE_PARTS.contains(&part) {
            return Err(AppError::invalid(format!(
                "part {} must be one of {}",
                pyjson::repr_str(part),
                CODE_PARTS.join(", ")
            )));
        }
        if offset < 0 {
            return Err(AppError::invalid("offset must be >= 0"));
        }
        if !(0 < limit && limit <= PAGE_MAX) {
            return Err(AppError::invalid(format!(
                "limit must be between 1 and {PAGE_MAX} characters"
            )));
        }
        let node = self.code_get(wid, node_id)?;
        let texts = [
            ("code", s(&node, "code")),
            ("stdout", s(&node, "stdout")),
            ("stderr", s(&node, "stderr")),
            ("traceback", s(&node, "traceback")),
        ];
        let text = if part == "all" {
            let mut sections: Vec<(String, String)> = texts
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect();
            if let Some(e) = node["error"].as_str().filter(|e| !e.is_empty()) {
                sections.push(("error".into(), e.into()));
            }
            if let Some(r) = node["result"].as_str() {
                sections.push(("result".into(), r.into()));
            }
            sections
                .iter()
                .map(|(k, v)| format!("## {k}\n{v}"))
                .collect::<Vec<_>>()
                .join("\n\n")
        } else {
            texts
                .iter()
                .find(|(k, _)| *k == part)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let total = chars(&text);
        let start = (offset as usize).min(total);
        let page = char_slice(&text, start, start + limit as usize);
        let end = offset as usize + chars(&page);
        let mut out = json!({
            "code_node": node["id"], "part": part, "status": node["status"], "offset": offset,
            "total_chars": total, "text": page,
            "next_offset": if end < total { json!(end) } else { Value::Null },
        });
        if pyjson::truthy(node.get("truncated")) && ["all", "stdout", "stderr"].contains(&part) {
            out["note"] = json!("the kernel cut stdout/stderr (head and tail kept) before it was stored");
        }
        Ok(out)
    }

    /// `result`: the compact run_code answer, never bulk data.
    pub fn code_result(&self, node: &Value) -> Result<Value> {
        let mut out = Map::new();
        for k in ["code_node", "status", "exec_status", "duration_s", "inputs"] {
            let src = if k == "code_node" { "id" } else { k };
            out.insert(k.into(), node[src].clone());
        }
        let failed = node["status"] == "failed";
        if let Some(r) = node["rerun_of"].as_str() {
            out.insert("rerun_of".into(), json!(r));
        }
        if let Some(t) = short(&s(node, "stdout"), SHORT_OUTPUT) {
            out.insert("stdout".into(), json!(t));
        }
        if failed && let Some(t) = short(&s(node, "stderr"), SHORT_OUTPUT) {
            out.insert("stderr".into(), json!(t));
        }
        if let Some(r) = node["result"].as_str() {
            out.insert("result".into(), json!(short(r, SHORT_OUTPUT / 2)));
        }
        if pyjson::truthy(node.get("truncated")) {
            out.insert("truncated".into(), json!(true));
        }
        let mut outputs = vec![];
        for o in node["outputs"].as_array().into_iter().flatten() {
            outputs.push(self.output_summary(o));
        }
        out.insert("outputs".into(), Value::Array(outputs));
        if let Some(issues) = node["issues"].as_array().filter(|i| !i.is_empty()) {
            out.insert("issues".into(), json!(issues));
        }
        if failed {
            out.insert("error".into(), node["error"].clone());
            if let Some(tb) = tail(&s(node, "traceback"), SHORT_TRACEBACK) {
                out.insert("traceback".into(), json!(tb));
            }
        }
        if pyjson::truthy(node.get("restarted")) {
            out.insert("restarted".into(), json!(true));
            out.insert(
                "note".into(),
                json!(
                    "the kernel restarted: variables and imports from earlier runs are gone; datasets are safe \
                     (re-create state from inputs)"
                ),
            );
        }
        Ok(Value::Object(out))
    }

    fn output_summary(&self, o: &Value) -> Value {
        let did = s(o, "dataset");
        let Ok(meta) = dataset_store::meta(self, &did) else {
            return json!({"dataset": did, "name": o["name"], "missing": true});
        };
        let mut base = Map::new();
        base.insert("dataset".into(), json!(did));
        base.insert("name".into(), o["name"].clone());
        base.insert("representation".into(), o["representation"].clone());
        base.insert("rows".into(), o["rows"].clone());
        if let Some(u) = meta.unit.as_ref().filter(|u| !u.is_empty())
            && meta.representation != "table"
        {
            base.insert("unit".into(), json!(u));
        }
        if let Some(u) = meta.uncertainty.as_ref().filter(|u| pyjson::truthy(Some(u))) {
            base.insert("uncertainty".into(), u.clone());
        }
        if let Some(u) = o["uncertainty"].as_str() {
            base.insert("uncertainty_status".into(), json!(u));
        }
        base.insert("caveats".into(), o["caveats"].clone());
        if !meta.parents.is_empty() {
            base.insert("parents".into(), json!(meta.parents));
        }
        if tables::is_table_derived(&meta) && meta.representation != tables::TABLE {
            // a table in its lineage: cited under the table's scope (nc0n); a table output's
            // summary says so itself
            base.insert("source".into(), json!(meta.source));
            base.insert("scope".into(), tables::scope_hint(&meta));
        }
        let more = match meta.representation.as_str() {
            tables::TABLE => tables::get_table(self, &did).map(|(meta, rows)| {
                let Value::Object(sm) = tables::summary_rows(&meta, Some(&rows), true) else {
                    return Map::new();
                };
                sm.into_iter()
                    .filter(|(k, _)| k != "dataset" && !base.contains_key(k))
                    .collect()
            }),
            "estimate" => Ok(fit_summary(&meta)),
            "distribution" => dataset_store::get_distribution(self, &did).and_then(|(_, dist)| {
                let sm = tn_model::summary::summarize_distribution(&meta, &dist, self.now_ms(), 0, 2)?;
                Ok(["range", "step", "buckets", "series"]
                    .iter()
                    .filter_map(|k| sm.get(*k).map(|v| (k.to_string(), v.clone())))
                    .collect())
            }),
            _ => self.series_summary(&meta),
        };
        match more {
            Ok(m) => base.extend(m),
            Err(e) => {
                tracing::warn!("run_code: summary of {did} failed: {e}");
                base.insert("summary_error".into(), json!(format!("Error: {}", e.message())));
            }
        }
        Value::Object(base)
    }

    /// `_series_summary`: per series n, min/max of avg, the last value and its interval.
    fn series_summary(&self, meta: &DatasetMeta) -> Result<Map<String, Value>> {
        let (_, res) = dataset_store::get(self, &meta.id)?;
        let interval: Option<HashMap<(String, i64), LoHi>> = dataset_store::interval(self, meta)?.map(|rows| {
            rows.into_iter()
                .map(|(ts, sid, lo, hi)| ((sid, ts), (lo, hi)))
                .collect()
        });
        let labels: HashMap<&str, &str> = res
            .series
            .iter()
            .map(|r| (r.series_id.as_str(), r.labels.as_str()))
            .collect();
        let mut out = Map::new();
        out.insert("range".into(), json!([iso(meta.start_ms), iso(meta.end_ms)]));
        out.insert("step".into(), json!(format_duration(meta.step_ms)));
        out.insert("series_count".into(), json!(labels.len()));
        if res.buckets.is_empty() {
            return Ok(out);
        }
        // group_by(maintain_order) over the rows sorted (stably) by time: series in order of
        // their first bucket
        let mut rows: Vec<&tn_model::series::Bucket> = res.buckets.iter().collect();
        rows.sort_by_key(|b| b.ts_ms);
        let mut order: Vec<&str> = vec![];
        let mut groups: HashMap<&str, Vec<&tn_model::series::Bucket>> = HashMap::new();
        for b in rows {
            let g = groups.entry(b.series_id.as_str()).or_insert_with(|| {
                order.push(b.series_id.as_str());
                vec![]
            });
            g.push(b);
        }
        let mut series = vec![];
        for sid in order {
            let g = &groups[sid];
            let vals: Vec<f64> = g.iter().filter_map(|b| b.avg).collect();
            if vals.is_empty() {
                continue;
            }
            let last = g.iter().rev().find(|b| b.avg.is_some()).expect("a value");
            let lab: Value = serde_json::from_str(labels.get(sid).copied().unwrap_or("{}")).unwrap_or(json!({}));
            let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
            let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let mut e = json!({
                "labels": lab, "n": vals.len(), "min": round6(Some(min)), "max": round6(Some(max)),
                "last": round6(last.avg),
            });
            if let Some(iv) = &interval
                && let Some((Some(lo), hi)) = iv.get(&(sid.to_string(), last.ts_ms))
            {
                e["last_interval"] = json!([round6(Some(*lo)), round6(*hi)]);
            }
            series.push(e);
        }
        let n = series.len();
        out.insert(
            "series".into(),
            json!(series.into_iter().take(TOP_SERIES).collect::<Vec<_>>()),
        );
        if n > TOP_SERIES {
            out.insert("more_series".into(), json!(n - TOP_SERIES));
        }
        Ok(out)
    }
}

/// `_fit_summary`
fn fit_summary(meta: &DatasetMeta) -> Map<String, Value> {
    let fit = meta.fit.clone().unwrap_or(json!({}));
    let mut params = Map::new();
    for (name, p) in fit["params"].as_object().into_iter().flatten() {
        let mut e = Map::new();
        e.insert("value".into(), p["value"].clone());
        if !p["interval"].is_null() && p.get("interval").is_some() {
            e.insert("interval".into(), p["interval"].clone());
        }
        if pyjson::truthy(p.get("exact")) {
            e.insert("exact".into(), json!(true));
        }
        params.insert(name.clone(), Value::Object(e));
    }
    let mut out = Map::new();
    out.insert("model".into(), fit["model"].clone());
    out.insert("method".into(), fit["method"].clone());
    out.insert("params".into(), Value::Object(params));
    if pyjson::truthy(fit.get("goodness")) {
        out.insert("goodness".into(), fit["goodness"].clone());
    }
    let mut diag: Vec<String> = fit["diagnostics"]
        .as_object()
        .map(|d| d.keys().cloned().collect())
        .unwrap_or_default();
    diag.sort();
    out.insert("diagnostics".into(), json!(diag));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_and_tail_cut_in_characters() {
        assert_eq!(short("", 10), None);
        assert_eq!(short("abc", 10).as_deref(), Some("abc"));
        assert_eq!(
            short("abcdefghijkl", 4).as_deref(),
            Some("ab\n... [8 characters cut; read the rest with code_get] ...\nkl")
        );
        assert_eq!(tail("abcdef", 2).as_deref(), Some("... [4 characters cut] ...\nef"));
    }

    #[test]
    fn scan_reports_partial_and_uncommitted_writes() {
        let d = std::env::temp_dir().join(format!("tn-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for f in ["a.meta.json", "a.arrow", "b.arrow", ".tmp-c.arrow"] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        let (committed, issues) = scan(&d);
        assert_eq!(committed, ["a"]);
        let codes: Vec<String> = issues.iter().map(|i| s(i, "code")).collect();
        assert_eq!(codes, ["partial_write", "uncommitted"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    // --- the run dir (was tests/unit/test_exchange.py's export/GC/store cases) ---------------

    use std::sync::Arc;

    use tn_model::series::{Bucket, SeriesRow};

    use crate::app::Settings;
    use crate::clock::Clock;

    const STEP: i64 = 60_000;

    fn open(name: &str) -> Arc<App> {
        let dir = std::env::temp_dir().join(format!("tn-app-code-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = Settings {
            data_dir: dir,
            ui_url: "http://x".into(),
            version: "0".into(),
            commit: "0".into(),
            compute_off: true,
            catalog: false,
            source_url: None,
            source_flavor: None,
            resolution_ms: None,
        };
        App::open(settings, Clock::frozen(6_000_000_000)).unwrap()
    }

    fn fetched() -> FetchResult {
        let b = |ts, sid: &str, avg: Option<f64>, count| Bucket {
            ts_ms: ts,
            series_id: sid.into(),
            avg,
            min: avg,
            max: avg,
            count: Some(count),
        };
        FetchResult {
            buckets: vec![
                b(STEP, "s0", Some(1.5), 4),
                b(2 * STEP, "s0", None, 0),
                b(STEP, "s1", Some(3.0), 4),
                b(2 * STEP, "s1", Some(4.0), 4),
            ],
            series: vec![
                SeriesRow {
                    series_id: "s0".into(),
                    labels: r#"{"pod":"a"}"#.into(),
                },
                SeriesRow {
                    series_id: "s1".into(),
                    labels: r#"{"pod":"b"}"#.into(),
                },
            ],
            partial: 1,
            ..FetchResult::default()
        }
    }

    fn put(app: &App, o: PutOptions) -> Result<DatasetMeta> {
        let rng = TimeRange::new(0, 2 * STEP).unwrap();
        dataset_store::put(app, "vm", "rate(x[1m])", rng, STEP, 15_000, &fetched(), o)
    }

    fn read(p: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn prepare_run_writes_the_inputs_and_run_json_last() {
        let app = open("prepare");
        let w = crate::workspaces::binding(&app, "test").unwrap();
        let d = put(&app, PutOptions::default()).unwrap().id;
        let run = app.prepare_run(&w, "c1", std::slice::from_ref(&d)).unwrap();
        assert_eq!(run, app.workspace_dir(&w).join("runs").join("c1"));
        assert_eq!(
            read(&run.join("run.json")),
            json!({"version": 1, "code_node": "c1", "inputs": [d]})
        );
        let meta = read(&run.join("inputs").join(format!("{d}.meta.json")));
        assert_eq!(meta["handle"], json!(d));
        assert_eq!(meta["version"], json!(1));
        assert_eq!(meta["expr"], json!("rate(x[1m])"));
        assert_eq!(
            (meta["step_ms"].as_i64(), meta["representation"].as_str()),
            (Some(STEP), Some("bucket_agg"))
        );
        assert_eq!(meta["caveats"], json!(["partial"]));
        assert_eq!(meta["rows"], json!(4));
        assert_eq!(
            meta["tables"],
            json!({"rows": format!("{d}.arrow"), "series": format!("{d}.series.arrow")})
        );
        assert!(meta.get("id").is_none(), "the handle names the dataset, not id");
        let mut files: Vec<String> = std::fs::read_dir(run.join("inputs"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        assert_eq!(
            files,
            [
                format!("{d}.arrow"),
                format!("{d}.meta.json"),
                format!("{d}.series.arrow")
            ]
        );
        // Arrow IPC *file* format (random access), not a stream
        let head = std::fs::read(run.join("inputs").join(format!("{d}.arrow"))).unwrap();
        assert_eq!(&head[..6], b"ARROW1");
        assert!(run.join("outputs").is_dir());
    }

    #[test]
    fn prepare_run_refuses_bad_ids_and_unexportable_inputs_leaving_no_run_dir() {
        let app = open("refuse");
        let w = crate::workspaces::binding(&app, "test").unwrap();
        let e = app.prepare_run(&w, "../etc", &[]).unwrap_err();
        assert!(e.message().contains("not a valid id"), "{}", e.message());
        let e = app.prepare_run(&w, "c1", &["../d1".to_string()]).unwrap_err();
        assert!(e.message().contains("not a valid id"), "{}", e.message());
        let odd = put(
            &app,
            PutOptions {
                representation: Some("spectrum".into()),
                ..PutOptions::default()
            },
        )
        .unwrap()
        .id;
        let e = app.prepare_run(&w, "c2", std::slice::from_ref(&odd)).unwrap_err();
        assert!(e.message().contains("spectrum dataset"), "{}", e.message());
        assert!(
            !app.workspace_dir(&w).join("runs").join("c2").exists(),
            "no half-prepared run"
        );
        // run_code's own check refuses it before a node is made
        let e = app.check_code_inputs(&[odd]).unwrap_err();
        assert!(e.message().contains("spectrum dataset"), "{}", e.message());
        assert!(app.check_code_inputs(&["d999".into()]).is_err());
    }

    #[test]
    fn a_run_finishing_after_its_workspace_closed_records_its_result() {
        let app = open("closed-finish");
        let w = crate::workspaces::binding(&app, "test").unwrap();
        let node = app
            .ws_tx(&w, |tx| {
                let node = json!({"id": "c_0000000000000001", "status": "running", "timeout_s": null});
                objects::insert(tx, "code", &node, None)?;
                Ok(node)
            })
            .unwrap();
        app.workspace_close(&w, "user").unwrap();
        let res = ExecResult::failed(ExecStatus::Crashed, "the kernel was stopped: workspace closed");
        let done = app.code_finish(&w, &node, &res, None, "error").unwrap();
        assert_eq!(done["status"], "failed");
        let stored = app
            .ws(&w, |con| objects::get(con, "code", "c_0000000000000001"))
            .unwrap();
        assert_eq!(stored["status"], "failed", "not left running");
        assert_eq!(app.state(&w).unwrap(), "closed", "and the workspace stays closed");
    }

    #[test]
    fn a_re_prepared_run_starts_with_no_outputs() {
        let app = open("rerun");
        let w = crate::workspaces::binding(&app, "test").unwrap();
        let d = put(&app, PutOptions::default()).unwrap().id;
        let run = app.prepare_run(&w, "c1", std::slice::from_ref(&d)).unwrap();
        std::fs::write(run.join("outputs").join("out1.arrow"), "x").unwrap();
        std::fs::write(run.join("outputs").join("out1.meta.json"), "{}").unwrap();
        std::fs::create_dir_all(run.join(".ingest")).unwrap();
        let again = app.prepare_run(&w, "c1", &[d]).unwrap();
        assert_eq!(std::fs::read_dir(again.join("outputs")).unwrap().count(), 0);
        assert!(!again.join(".ingest").exists());
    }

    #[test]
    fn gc_removes_run_dirs_no_node_keeps_and_spares_running_ones() {
        let app = open("gc");
        let w = crate::workspaces::binding(&app, "test").unwrap();
        let d = put(&app, PutOptions::default()).unwrap().id;
        for n in ["c1", "c2", "c3"] {
            app.prepare_run(&w, n, std::slice::from_ref(&d)).unwrap();
        }
        // a stray file in runs/ is not a run dir
        std::fs::write(app.workspace_dir(&w).join("runs").join("notes.txt"), "x").unwrap();
        app.code.set("c2", true);
        assert_eq!(app.code_gc(&w).unwrap(), ["c1", "c3"]);
        let mut left: Vec<String> = std::fs::read_dir(app.workspace_dir(&w).join("runs"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["c2", "notes.txt"]);
        app.code.set("c2", false);
        assert_eq!(app.code_gc(&w).unwrap(), ["c2"]);
        assert!(app.code_gc(&w).unwrap().is_empty());
    }

    #[test]
    fn the_store_refuses_an_interval_mismatch() {
        let app = open("interval");
        let code = || Lineage {
            producer: json!({"kind": "code"}),
            ..Lineage::default()
        };
        // a declared interval uncertainty without lo/hi
        let e = put(
            &app,
            PutOptions {
                lineage: Some(Lineage {
                    uncertainty: Some(json!({"method": "m"})),
                    ..code()
                }),
                ..PutOptions::default()
            },
        )
        .unwrap_err();
        assert!(e.message().contains("lo/hi"), "{}", e.message());
        // lo/hi without a declared interval (none, or exact)
        let iv = || Some(vec![(Some(1.0), Some(2.0)); 4]);
        for uncertainty in [None, Some(json!({"exact": true}))] {
            let e = put(
                &app,
                PutOptions {
                    lineage: Some(Lineage { uncertainty, ..code() }),
                    interval: iv(),
                    ..PutOptions::default()
                },
            )
            .unwrap_err();
            assert!(e.message().contains("lo/hi"), "{}", e.message());
        }
        // both: stored, and the interval reads back per bucket
        let m = put(
            &app,
            PutOptions {
                lineage: Some(Lineage {
                    uncertainty: Some(json!({"method": "m", "level": 0.95})),
                    ..code()
                }),
                interval: iv(),
                ..PutOptions::default()
            },
        )
        .unwrap();
        assert_eq!(dataset_store::interval(&app, &m).unwrap().map(|r| r.len()), Some(4));
        assert!(dataset_store::meta(&app, &m.id).is_ok());
    }
}
