//! The plugin hooks, ported from `telemetry_nerd/cli.py` (`_cmd_ensure`, `_cmd_pending`): they
//! run on every session start / prompt with a 2 s budget that Python spends mostly importing.
//! stdout is hook context, so it must be byte-identical to the Python; both exit 0 unless the
//! environment is invalid (Python crashes on it too).

use std::io::{IsTerminal, Read, Write};
use std::time::Duration;

use serde_json::{Value, json};

use crate::daemon::{self, EnsureError, healthy, py_truthy};
use crate::settings::{Settings, py_repr_str};

/// `_HOOK_HTTP_TIMEOUT_S`.
const HOOK_HTTP_TIMEOUT: Duration = Duration::from_secs(1);

/// `str(v)` of the Python value `json.loads` gives for `v`.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// `repr(v)` of the Python value `json.loads` gives for `v`.
pub fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap_or(0.0);
            if f.fract() == 0.0 && f.abs() < 1e16 {
                format!("{f:.1}")
            } else {
                // shortest round-trip, as Python's float repr; exponents differ in rare cases
                format!("{f:?}")
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => py_repr_str(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", py_repr_str(k), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `isinstance(v, int) and v > 0` (a JSON `true` is a Python int, too).
fn positive_int(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().is_some_and(|i| i > 0) || n.as_u64().is_some_and(|u| u > 0),
        _ => false,
    }
}

/// `_retro_lines(url)`: lesson counts and proposals awaiting review; silent on any error.
pub fn retro_lines(data: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(Value::Object(counts)) = data.get("lessons")
        && !counts.is_empty()
    {
        let per = counts
            .iter()
            .map(|(src, n)| format!("{src} ({})", py_str(n)))
            .collect::<Vec<_>>()
            .join(", ");
        out.push(format!(
            "Telemetry Nerd lessons on file for {per}: call lessons_for(source, services) once \
             the investigation's source and services are known; they apply only within their scope."
        ));
    }
    if let Some(p) = data.get("pending")
        && positive_int(p)
    {
        out.push(format!(
            "Telemetry Nerd: {} retrospective proposal(s) await the user's review in the UI \
             (Proposals view).",
            py_str(p)
        ));
    }
    out
}

async fn fetch_retro(client: &reqwest::Client, url: &str) -> Vec<String> {
    let Ok(r) = client
        .get(format!("{url}/api/proposals/summary"))
        .timeout(HOOK_HTTP_TIMEOUT)
        .send()
        .await
    else {
        return vec![];
    };
    if r.status() != reqwest::StatusCode::OK {
        return vec![];
    }
    match r.json::<Value>().await {
        Ok(data) => retro_lines(&data),
        Err(_) => vec![],
    }
}

/// `INSTALL_DOC` and `REASONS` of `core/panel_compute.py` (tn-app's error.rs has the same).
const INSTALL_DOC: &str = "https://github.com/Fewbytes/telemetry-nerd/blob/master/docs/install.md#compute";

/// `_compute_line(url)`: one line of session context when compute cannot answer, from the
/// `/api/health` compute block; silent while it is ready or not yet probed, and on any error.
pub fn compute_line(health: &Value) -> Option<String> {
    let reason = health.get("compute")?.as_object()?.get("reason")?.as_str()?;
    let why = match reason {
        "disabled" => {
            return Some(
                "Telemetry Nerd compute is off (agent-only mode): the models (analyze, spectrum, \
                 compare_seasonal, fleet, ...) answer compute_unavailable; plain charts work."
                    .into(),
            );
        }
        "not_installed" => "the Telemetry Nerd compute package (Python) is not installed on this machine",
        "version_mismatch" => "the installed compute package is not the version this daemon needs",
        "crash_loop" => "the compute process keeps crashing, so compute is paused for a minute",
        _ => return None,
    };
    Some(format!(
        "Telemetry Nerd compute: {why}. The models (analyze, spectrum, compare_seasonal, fleet, \
         ...) answer compute_unavailable until it is fixed; ask the user before installing \
         anything ({INSTALL_DOC})."
    ))
}

async fn fetch_compute_line(client: &reqwest::Client, url: &str) -> Option<String> {
    let r = client
        .get(format!("{url}/api/health"))
        .timeout(HOOK_HTTP_TIMEOUT)
        .send()
        .await
        .ok()?;
    if r.status() != reqwest::StatusCode::OK {
        return None;
    }
    compute_line(&r.json::<Value>().await.ok()?)
}

fn remote_daemon_url() -> Option<String> {
    std::env::var("TN_DAEMON_URL").ok().filter(|u| !u.is_empty())
}

fn emit(lines: &[String]) {
    let mut out = std::io::stdout().lock();
    for l in lines {
        let _ = writeln!(out, "{l}");
    }
    let _ = out.flush();
}

/// `telemetry-nerd ensure` (SessionStart). `Err` only for what crashes the Python command.
pub async fn ensure(settings: Settings) -> Result<(), String> {
    let client = daemon::client();
    let url = match remote_daemon_url() {
        Some(remote) if healthy(&client, &remote).await => Ok(remote),
        Some(remote) => Err(format!("no healthy daemon at TN_DAEMON_URL={remote}")),
        None => match daemon::ensure_daemon(&client, &settings, daemon::ENSURE_WAIT).await {
            Ok(url) => Ok(url),
            Err(EnsureError::Runtime(e)) => Err(e),
            Err(EnsureError::Os(e)) => return Err(e),
        },
    };
    match url {
        Err(e) => emit(&[format!("Telemetry Nerd daemon not running: {e}")]),
        Ok(url) => {
            emit(&[format!("Telemetry Nerd workspace: {url}")]);
            emit(&fetch_retro(&client, &url).await);
            if let Some(line) = fetch_compute_line(&client, &url).await {
                emit(&[line]);
            }
        }
    }
    Ok(())
}

/// `_hook_session_id`: Claude Code passes hook input JSON (with `session_id`) on stdin.
fn hook_session_id() -> Option<String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return None;
    }
    let mut buf = Vec::new();
    stdin.lock().read_to_end(&mut buf).ok()?;
    let data: Value = serde_json::from_slice(&buf).ok()?;
    let sid = data.as_object()?.get("session_id")?;
    py_truthy(sid).then(|| py_str(sid))
}

/// `_hook_consumer`: explicit flag, then TN_CONSUMER, then `claude-<session>`, else `claude`.
pub fn hook_consumer(explicit: Option<String>) -> String {
    if let Some(c) = explicit.filter(|c| !c.is_empty()) {
        return c;
    }
    if let Ok(c) = std::env::var("TN_CONSUMER")
        && !c.is_empty()
    {
        return c;
    }
    match hook_session_id() {
        Some(sid) => format!("claude-{sid}"),
        None => "claude".into(),
    }
}

/// `_daemon_url`: TN_DAEMON_URL alone when set, else the state file's URL, then the default.
async fn hook_daemon_url(client: &reqwest::Client, s: &Settings) -> Option<String> {
    if let Some(remote) = remote_daemon_url() {
        return healthy(client, &remote).await.then_some(remote);
    }
    let mut urls: Vec<String> = daemon::read_state_url(&s.data_path()).into_iter().collect();
    let default = s.daemon_url();
    if !urls.contains(&default) {
        urls.push(default);
    }
    for url in urls {
        if healthy(client, &url).await {
            return Some(url);
        }
    }
    None
}

/// The `<telemetry-nerd-ui-events>` block for a claim response, if it has content.
pub fn pending_block(data: &Value) -> Option<String> {
    let content = data.as_object()?.get("content").filter(|c| py_truthy(c))?;
    let seqs: Vec<String> = match data.get("seqs") {
        None => vec![],
        Some(v) if !py_truthy(v) => vec![],
        Some(Value::Array(a)) => a.iter().map(py_str).collect(),
        Some(Value::String(s)) => s.chars().map(String::from).collect(),
        Some(Value::Object(o)) => o.keys().cloned().collect(),
        // a number or `true` is not iterable: Python's join raises
        Some(_) => return None,
    };
    Some(format!(
        "<telemetry-nerd-ui-events seqs=\"{}\">\n{}\n</telemetry-nerd-ui-events>",
        seqs.join(","),
        py_str(content)
    ))
}

/// `telemetry-nerd pending` (UserPromptSubmit): print the pending UI events and advance the cursor.
pub async fn pending(settings: Settings, consumer: String) {
    let client = daemon::client();
    let Some(url) = hook_daemon_url(&client, &settings).await else {
        return;
    };
    let claim = client
        .post(format!("{url}/api/channel/claim"))
        .json(&json!({"consumer": consumer}))
        .timeout(HOOK_HTTP_TIMEOUT)
        .send()
        .await;
    let Ok(claim) = claim else { return };
    let Ok(data) = claim.json::<Value>().await else { return };
    if let Some(block) = pending_block(&data) {
        emit(&[block]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retro_lines_match_cli_text() {
        let data = json!({"lessons": {"vm": 2, "prom": 1}, "pending": 3});
        assert_eq!(
            retro_lines(&data),
            [
                "Telemetry Nerd lessons on file for vm (2), prom (1): call lessons_for(source, services) \
                 once the investigation's source and services are known; they apply only within their scope.",
                "Telemetry Nerd: 3 retrospective proposal(s) await the user's review in the UI (Proposals view).",
            ]
        );
        assert!(retro_lines(&json!({"lessons": {}, "pending": 0})).is_empty());
        assert!(retro_lines(&json!({"pending": 2.0})).is_empty());
        assert_eq!(retro_lines(&json!({"pending": true})).len(), 1);
    }

    #[test]
    fn pending_block_wraps_content() {
        assert_eq!(
            pending_block(&json!({"content": "a\nb", "seqs": [3, 4]})).as_deref(),
            Some("<telemetry-nerd-ui-events seqs=\"3,4\">\na\nb\n</telemetry-nerd-ui-events>")
        );
        assert_eq!(pending_block(&json!({"content": null, "live": true})), None);
        assert_eq!(pending_block(&json!({"content": "", "seqs": [1]})), None);
        assert_eq!(
            pending_block(&json!({"content": "x"})).as_deref(),
            Some("<telemetry-nerd-ui-events seqs=\"\">\nx\n</telemetry-nerd-ui-events>")
        );
    }

    #[test]
    fn python_reprs() {
        assert_eq!(py_str(&json!(3)), "3");
        assert_eq!(py_str(&json!(3.0)), "3.0");
        assert_eq!(py_str(&json!(0.5)), "0.5");
        assert_eq!(py_str(&json!(null)), "None");
        assert_eq!(py_str(&json!([1, "a", {"k": false}])), "[1, 'a', {'k': False}]");
    }
}
