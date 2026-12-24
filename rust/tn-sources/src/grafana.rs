//! Grafana front door (port of `sources/grafana.py`): list the datasources a Grafana URL
//! exposes, and the backend/flavor detection `source_connect(grafana=..., uid=...)` uses to
//! query one as Prometheus-compatible.
//!
//! Grafana is not itself a metrics backend. Discovery only reports what Grafana says about a
//! datasource (its plugin type, jsonData.prometheusType when an admin set it): unverified hints.
//! The real backend is established once connected, from the datasource's own buildinfo
//! (`detect_backend`).

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tn_model::pyjson::{py_str, repr_str, truthy};

use crate::error::{Result, SourceError};
use crate::spec::AuthRef;

/// Grafana datasource plugin ids this project can query as PromQL/MetricsQL (Grafana's built-in
/// "prometheus" plugin is also how Thanos, Mimir and VictoriaMetrics are added).
pub const SUPPORTED_TYPES: [&str; 1] = ["prometheus"];
/// Grafana datasource plugin ids for Elasticsearch/OpenSearch, queried through Grafana's proxy
/// via `_msearch`.
pub const ES_TYPES: [&str; 2] = ["elasticsearch", "grafana-opensearch-datasource"];
pub const UNSUPPORTED_HINT: &str = "not Prometheus/MetricsQL-compatible and not Elasticsearch/OpenSearch, so it \
     cannot be queried through Grafana yet (see telemetry-nerd-sgb for other adapters)";

/// The Prometheus-compatible API base of datasource `uid`, through Grafana's proxy.
pub fn proxy_url(grafana_url: &str, uid: &str) -> String {
    format!(
        "{}/api/datasources/proxy/uid/{uid}",
        grafana_url.trim_end_matches('/')
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrafanaDatasource {
    pub uid: String,
    pub name: String,
    /// Grafana plugin id, e.g. "prometheus", "loki", "influxdb"
    pub kind: String,
    pub is_default: bool,
    /// jsonData.prometheusType (Prometheus, Cortex, Mimir, Thanos) when an admin set it
    pub backend_hint: Option<String>,
    /// Elasticsearch/OpenSearch only: jsonData.database (the index pattern)
    pub index_pattern: Option<String>,
    /// Elasticsearch/OpenSearch only: jsonData.timeField
    pub time_field: Option<String>,
}

impl GrafanaDatasource {
    /// A datasource with only uid, name and type (the rest default).
    pub fn new(uid: &str, name: &str, kind: &str) -> GrafanaDatasource {
        GrafanaDatasource {
            uid: uid.into(),
            name: name.into(),
            kind: kind.into(),
            is_default: false,
            backend_hint: None,
            index_pattern: None,
            time_field: None,
        }
    }

    pub fn supported(&self) -> bool {
        SUPPORTED_TYPES.contains(&self.kind.as_str()) || ES_TYPES.contains(&self.kind.as_str())
    }

    pub fn is_es(&self) -> bool {
        ES_TYPES.contains(&self.kind.as_str())
    }

    pub fn proxy_url(&self, grafana_url: &str) -> String {
        proxy_url(grafana_url, &self.uid)
    }

    pub fn describe(&self) -> Value {
        let mut out = Map::new();
        out.insert("uid".into(), json!(self.uid));
        out.insert("name".into(), json!(self.name));
        out.insert("type".into(), json!(self.kind));
        out.insert("is_default".into(), json!(self.is_default));
        out.insert("supported".into(), json!(self.supported()));
        for (k, v) in [
            ("backend_hint", &self.backend_hint),
            ("index_pattern", &self.index_pattern),
            ("time_field", &self.time_field),
        ] {
            if let Some(v) = v.as_ref().filter(|v| !v.is_empty()) {
                out.insert(k.into(), json!(v));
            }
        }
        if !self.supported() {
            out.insert(
                "reason".into(),
                json!(format!(
                    "datasource type {} is {UNSUPPORTED_HINT}",
                    repr_str(&self.kind)
                )),
            );
        }
        Value::Object(out)
    }
}

fn opt_str(v: Option<&Value>) -> Option<String> {
    truthy(v).then(|| py_str(v.expect("truthy")))
}

fn entry(uid: Option<&Value>, name: &Value, raw: &Map<String, Value>) -> Option<GrafanaDatasource> {
    // Grafana's built-in pseudo-entries (--Dashboard--, --Mixed--) have no uid
    if !truthy(uid) {
        return None;
    }
    let json_data = raw.get("jsonData").and_then(Value::as_object);
    let jd = |k: &str| opt_str(json_data.and_then(|j| j.get(k)));
    Some(GrafanaDatasource {
        uid: py_str(uid.expect("truthy")),
        name: py_str(name),
        kind: raw.get("type").map_or(String::new(), py_str),
        is_default: truthy(raw.get("isDefault")),
        backend_hint: jd("prometheusType"),
        index_pattern: jd("database"),
        time_field: jd("timeField"),
    })
}

fn sorted(mut v: Vec<GrafanaDatasource>) -> Vec<GrafanaDatasource> {
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

fn from_frontend_settings(body: &Value) -> Result<Vec<GrafanaDatasource>> {
    let Some(datasources) = body.get("datasources").and_then(Value::as_object) else {
        return Err(SourceError::hinted(
            "Grafana's /api/frontend/settings response has no datasources map",
            "check the url points at a Grafana instance, not a login page or proxy",
        ));
    };
    let key_name = |k: &String| Value::String(k.clone());
    Ok(sorted(
        datasources
            .iter()
            .filter_map(|(name, raw)| {
                let raw = raw.as_object()?;
                let n = raw.get("name").cloned().unwrap_or_else(|| key_name(name));
                entry(raw.get("uid"), &n, raw)
            })
            .collect(),
    ))
}

fn from_datasources_api(body: &Value) -> Result<Vec<GrafanaDatasource>> {
    let Some(list) = body.as_array() else {
        return Err(SourceError::hinted(
            "Grafana's /api/datasources response is not a list",
            "check the token has at least Viewer access",
        ));
    };
    Ok(sorted(
        list.iter()
            .filter_map(|raw| {
                let raw = raw.as_object()?;
                entry(raw.get("uid"), raw.get("name").unwrap_or(&Value::Null), raw)
            })
            .collect(),
    ))
}

/// The innermost cause of a transport error (closest to Python's httpx message).
pub(crate) fn transport_text(e: &reqwest::Error) -> String {
    let mut cur: &dyn std::error::Error = e;
    while let Some(next) = cur.source() {
        cur = next;
    }
    cur.to_string()
}

/// GET `url` the way grafana.py and kibana.py do: 401/403 is a SourceError naming `what`, any
/// other non-200 SourceUnavailable; the body as text.
pub(crate) async fn front_door_get(
    url: &str,
    headers: &[(String, String)],
    what: &str,
) -> Result<String> {
    let mut req = crate::http::client()
        .get(url)
        .timeout(Duration::from_secs(30))
        .header("User-Agent", crate::http::user_agent());
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let unreachable = |e: reqwest::Error| {
        SourceError::unavailable(
            format!("cannot reach {url}: {}", transport_text(&e)),
            format!("check the {what} url"),
        )
    };
    let resp = req.send().await.map_err(unreachable)?;
    let status = resp.status().as_u16();
    if status == 401 || status == 403 {
        return Err(SourceError::hinted(
            format!("{what} returned HTTP {status} from {url}"),
            "the token lacks access, or anonymous access is disabled; pass auth_env/auth_file",
        ));
    }
    if status != 200 {
        return Err(SourceError::unavailable(
            format!("{what} returned HTTP {status} from {url}"),
            format!("check the {what} url and that the server is reachable"),
        ));
    }
    resp.text().await.map_err(unreachable)
}

fn parse_json(text: &str, base: &str, what: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|_| {
        SourceError::unavailable(
            format!("non-JSON response from {base}"),
            format!("check the url points at a {what} instance, not a proxy page"),
        )
    })
}

fn auth_headers(
    auth: Option<&AuthRef>,
    oauth_headers: Option<&[(String, String)]>,
    environ: &HashMap<String, String>,
) -> Result<Vec<(String, String)>> {
    match (oauth_headers, auth) {
        (Some(h), _) => Ok(h.to_vec()),
        (None, Some(a)) => a.headers(environ),
        (None, None) => Ok(vec![]),
    }
}

/// Datasources Grafana at `url` (its own origin, not a datasource proxy path) exposes.
///
/// With `auth` (a Grafana API or service account token) or `oauth_headers` (resolved by the
/// caller from an OAuth TokenProvider): /api/datasources, the authoritative list. Without
/// either: /api/frontend/settings, what an anonymous visitor's browser loads.
pub async fn discover_datasources(
    url: &str,
    auth: Option<&AuthRef>,
    oauth_headers: Option<&[(String, String)]>,
    environ: &HashMap<String, String>,
) -> Result<Vec<GrafanaDatasource>> {
    let base = url.trim_end_matches('/');
    let headers = auth_headers(auth, oauth_headers, environ)?;
    let authed = auth.is_some() || oauth_headers.is_some();
    let path = if authed {
        "/api/datasources"
    } else {
        "/api/frontend/settings"
    };
    let text = front_door_get(&format!("{base}{path}"), &headers, "Grafana").await?;
    let body = parse_json(&text, base, "Grafana")?;
    if authed {
        from_datasources_api(&body)
    } else {
        from_frontend_settings(&body)
    }
}

/// application names (lowercased, substring match) a buildinfo response self-identifies with
const APPLICATION_BACKEND: [(&str, &str); 4] = [
    ("victoria", "victoriametrics"),
    ("mimir", "mimir"),
    ("cortex", "mimir"),
    ("thanos", "thanos"),
];

/// (backend, query flavor) from a /api/v1/status/buildinfo response's `data`. Mimir
/// self-identifies; VictoriaMetrics' buildinfo is just `version`; anything else with the full
/// Prometheus-shaped fields is prometheus-flavor (Prometheus and Thanos look alike).
pub fn detect_backend(data: &Map<String, Value>) -> (String, &'static str) {
    let app = data
        .get("application")
        .map_or(String::new(), py_str)
        .trim()
        .to_lowercase();
    if !app.is_empty() {
        for (needle, backend) in APPLICATION_BACKEND {
            if app.contains(needle) {
                let flavor = if backend == "victoriametrics" {
                    "victoriametrics"
                } else {
                    "prometheus"
                };
                return (backend.into(), flavor);
            }
        }
        return (app, "prometheus");
    }
    if data.contains_key("version") && data.keys().all(|k| k == "version") {
        return ("victoriametrics".into(), "victoriametrics");
    }
    ("prometheus".into(), "prometheus")
}

/// Ask the datasource's own buildinfo endpoint, through the Grafana proxy, which backend and
/// query flavor to connect it with. Best effort: unreachable or hidden falls back to
/// prometheus/prometheus. Only a missing secret is an error.
pub async fn probe_backend(
    proxy_url: &str,
    auth: Option<&AuthRef>,
    oauth_headers: Option<&[(String, String)]>,
    environ: &HashMap<String, String>,
    timeout_s: f64,
) -> Result<(String, &'static str)> {
    let headers = auth_headers(auth, oauth_headers, environ)?;
    let mut req = crate::http::client()
        .get(format!(
            "{}/api/v1/status/buildinfo",
            proxy_url.trim_end_matches('/')
        ))
        .timeout(Duration::from_secs_f64(timeout_s))
        .header("User-Agent", crate::http::user_agent());
    for (k, v) in &headers {
        req = req.header(k, v);
    }
    if let Ok(resp) = req.send().await
        && resp.status().as_u16() == 200
        && let Ok(text) = resp.text().await
        && let Ok(body) = serde_json::from_str::<Value>(&text)
        && let Some(data) = body.get("data").and_then(Value::as_object)
    {
        return Ok(detect_backend(data));
    }
    Ok(("prometheus".into(), "prometheus"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn detect_backend_from_buildinfo_shapes() {
        let mimir =
            d(json!({"application": "Grafana Mimir", "version": "r411", "goVersion": "go1.26.7"}));
        assert_eq!(detect_backend(&mimir), ("mimir".into(), "prometheus"));
        assert_eq!(
            detect_backend(&d(json!({"version": "2.24.0"}))),
            ("victoriametrics".into(), "victoriametrics")
        );
        assert_eq!(
            detect_backend(&d(json!({"application": "VictoriaMetrics Cluster"}))),
            ("victoriametrics".into(), "victoriametrics")
        );
        let prom = d(json!({"version": "3.13.0", "revision": "40af9c2c", "branch": "HEAD"}));
        assert_eq!(detect_backend(&prom), ("prometheus".into(), "prometheus"));
        assert_eq!(
            detect_backend(&d(json!({"application": "Cortex"}))),
            ("mimir".into(), "prometheus")
        );
        assert_eq!(
            detect_backend(&d(json!({"application": "SomeFutureEngine"}))),
            ("somefutureengine".into(), "prometheus")
        );
    }

    #[test]
    fn describe_marks_unsupported_types() {
        let ds = GrafanaDatasource::new("u", "AWS IoT SiteWise", "grafana-iot-sitewise-datasource");
        let out = ds.describe();
        assert_eq!(out["supported"], json!(false));
        assert!(
            out["reason"]
                .as_str()
                .unwrap()
                .starts_with("datasource type 'grafana-iot-sitewise-datasource' is not Prometheus")
        );
        assert_eq!(
            ds.proxy_url("https://play.grafana.org/"),
            "https://play.grafana.org/api/datasources/proxy/uid/u"
        );
    }
}
