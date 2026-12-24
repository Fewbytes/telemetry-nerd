//! Grafana and Kibana discovery against vectors recorded from the Python front doors
//! (`tests/fixtures/front_doors.json`, from `fixtures/gen/front_door_vectors.py`): the same
//! requests and the same listings or errors.

mod common;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tn_sources::SourceError;
use tn_sources::grafana::{discover_datasources, probe_backend};
use tn_sources::kibana::discover_index_patterns;
use tn_sources::spec::AuthRef;

use common::{Handler, Seen, fixture, start};

const PY_BASE: &str = "http://front.test";

fn bearer(env: &str) -> AuthRef {
    AuthRef {
        env: Some(env.into()),
        file: None,
        scheme: "bearer".into(),
        region: None,
    }
}

fn err_json(e: &SourceError) -> Value {
    json!({"error": {"class": e.class_name(), "message": e.message, "hint": e.hint}})
}

fn listing(r: tn_sources::Result<Vec<Value>>) -> Value {
    match r {
        Ok(v) => json!({"ok": v}),
        Err(e) => err_json(&e),
    }
}

async fn call(name: &str, base: &str) -> Value {
    let genv: HashMap<String, String> = [("GRAFANA_TOKEN".to_string(), "gtok".to_string())].into();
    let kenv: HashMap<String, String> = [("KIBANA_TOKEN".to_string(), "tok".to_string())].into();
    let none = HashMap::new();
    let ds = |r: tn_sources::Result<Vec<tn_sources::grafana::GrafanaDatasource>>| {
        listing(r.map(|v| v.iter().map(|d| d.describe()).collect()))
    };
    let kb = |r: tn_sources::Result<Vec<tn_sources::kibana::KibanaIndexPattern>>| {
        listing(r.map(|v| v.iter().map(|p| p.describe()).collect()))
    };
    let pb = |r: tn_sources::Result<(String, &'static str)>| match r {
        Ok((b, f)) => json!({"ok": [b, f]}),
        Err(e) => err_json(&e),
    };
    let oauth = [("Authorization".to_string(), "Bearer AT0".to_string())];
    let auth = bearer("GRAFANA_TOKEN");
    match name {
        "grafana_play"
        | "grafana_settings_no_map"
        | "grafana_404"
        | "grafana_403"
        | "grafana_non_json" => ds(discover_datasources(base, None, None, &none).await),
        "grafana_wikimedia" => {
            ds(discover_datasources(&format!("{base}/"), None, None, &none).await)
        }
        "grafana_api_auth" | "grafana_api_not_list" => {
            ds(discover_datasources(base, Some(&auth), None, &genv).await)
        }
        "grafana_api_oauth" => ds(discover_datasources(base, None, Some(&oauth), &none).await),
        "grafana_probe_play" => pb(probe_backend(
            &format!("{base}/api/datasources/proxy/uid/grafanacloud-prom"),
            None,
            None,
            &none,
            30.0,
        )
        .await),
        "grafana_probe_wikimedia" => pb(probe_backend(
            &format!("{base}/api/datasources/proxy/uid/000000026/"),
            None,
            None,
            &none,
            30.0,
        )
        .await),
        "grafana_probe_404" | "grafana_probe_no_data" => {
            pb(probe_backend(&format!("{base}/p"), None, None, &none, 30.0).await)
        }
        "grafana_probe_vm" => {
            pb(probe_backend(&format!("{base}/p"), Some(&auth), None, &genv, 30.0).await)
        }
        "kibana_ok" => {
            kb(
                discover_index_patterns(&format!("{base}/"), Some(&bearer("KIBANA_TOKEN")), &kenv)
                    .await,
            )
        }
        "kibana_401" | "kibana_500" | "kibana_non_json" | "kibana_unexpected" => {
            kb(discover_index_patterns(base, None, &none).await)
        }
        other => panic!("no call for {other}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn front_doors_match_the_python_recordings() {
    let mut problems = vec![];
    for case in fixture("front_doors.json").as_array().unwrap() {
        let name = case["name"].as_str().unwrap().to_string();
        let queue: Arc<Mutex<VecDeque<Value>>> = Arc::new(Mutex::new(
            case["exchanges"]
                .as_array()
                .unwrap()
                .iter()
                .cloned()
                .collect(),
        ));
        let diffs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
        let (q, d) = (queue.clone(), diffs.clone());
        let handler: Handler = Arc::new(move |s: &Seen| {
            let Some(want) = q.lock().unwrap().pop_front() else {
                d.lock()
                    .unwrap()
                    .push(format!("unexpected {} {}", s.method, s.path));
                return (500, String::new());
            };
            let query: Vec<(String, String)> = want["query"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| (p[0].as_str().unwrap().into(), p[1].as_str().unwrap().into()))
                .collect();
            if s.method != want["method"] || s.path != want["path"] || s.query != query {
                d.lock().unwrap().push(format!(
                    "request {} {} {:?} != {want}",
                    s.method, s.path, s.query
                ));
            }
            for h in ["authorization", "kbn-xsrf"] {
                let got = s.headers.get(h).map(|v| v.to_str().unwrap().to_string());
                if got.as_deref() != want["headers"][h].as_str() {
                    d.lock()
                        .unwrap()
                        .push(format!("header {h}: {got:?} != {}", want["headers"][h]));
                }
            }
            (
                want["status"].as_u64().unwrap() as u16,
                want["response"].as_str().unwrap().into(),
            )
        });
        let (base, _) = start(handler).await;
        let got = call(&name, &base).await;
        let want: Value =
            serde_json::from_str(&case["result"].to_string().replace(PY_BASE, &base)).unwrap();
        if got != want {
            problems.push(format!("{name}:\n  got  {got}\n  want {want}"));
        }
        problems.extend(diffs.lock().unwrap().iter().map(|d| format!("{name}: {d}")));
        if !queue.lock().unwrap().is_empty() {
            problems.push(format!("{name}: recorded requests never sent"));
        }
    }
    assert!(
        problems.is_empty(),
        "{} mismatches:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[tokio::test]
async fn unreachable_front_doors_are_source_unavailable() {
    // a port nothing listens on
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let e = discover_datasources(&base, None, None, &HashMap::new())
        .await
        .unwrap_err();
    assert_eq!(e.class_name(), "SourceUnavailable");
    assert!(
        e.message
            .starts_with(&format!("cannot reach {base}/api/frontend/settings: ")),
        "{}",
        e.message
    );
    assert_eq!(e.hint.as_deref(), Some("check the Grafana url"));
    let e = discover_index_patterns(&base, None, &HashMap::new())
        .await
        .unwrap_err();
    assert_eq!(e.hint.as_deref(), Some("check the Kibana url"));
    let got = probe_backend(&base, None, None, &HashMap::new(), 1.0)
        .await
        .unwrap();
    assert_eq!(got, ("prometheus".to_string(), "prometheus"));
    // a missing secret is the one error probe_backend raises
    let e = probe_backend(
        &base,
        Some(&bearer("NOPE_UNSET")),
        None,
        &HashMap::new(),
        1.0,
    )
    .await
    .unwrap_err();
    assert_eq!(e.class_name(), "MissingSecret");
}
