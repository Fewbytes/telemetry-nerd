//! ElasticsearchSource construction, auth (API key, SigV4, OAuth) and transport failures (port of
//! the from_spec/auth/transport parts of tests/unit/test_es_source.py).

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;
use tn_model::time::TimeRange;
use tn_sources::elasticsearch::{ElasticsearchSource, EsOptions};
use tn_sources::oauth::{TokenState, issuer_key, save_token, token_path};
use tn_sources::sigv4::{Credentials, SignRequest, Signer, sign_with};
use tn_sources::spec::{Auth, AuthRef, OAuthRef, SourceSpec};
use tn_sources::{Limits, Source};

use common::{Handler, Seen, start};

const START: i64 = 1_700_000_040_000;
const M: i64 = 60_000;

fn rng() -> TimeRange {
    TimeRange::new(START, START + 240_000).unwrap()
}

fn tmp(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!(
        "tn-es-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A minimal cluster: `/` (8.15.3), `_field_caps` with a date `@timestamp`, empty searches.
fn cluster(s: &Seen) -> (u16, String) {
    if s.path == "/" {
        return (200, json!({"version": {"number": "8.15.3"}}).to_string());
    }
    if s.path.ends_with("/_field_caps") {
        return (
            200,
            json!({"indices": ["tn-access-1"], "fields": {"@timestamp": {"date": {"type": "date", "aggregatable": true}}}})
                .to_string(),
        );
    }
    let empty = json!({"_shards": {"total": 1, "failed": 0}, "aggregations": {"__tn_time": {"buckets": []}}});
    if s.path == "/_msearch" {
        return (200, json!({"responses": [empty]}).to_string());
    }
    (200, empty.to_string())
}

fn spec(url: &str) -> SourceSpec {
    let mut s = SourceSpec::basic("logs", url, "elasticsearch");
    s.index_pattern = Some("tn-access-*".into());
    s.time_field = Some("@timestamp".into());
    s
}

fn oauth_spec(url: &str) -> SourceSpec {
    let mut s = spec(url);
    s.auth = Some(Auth::OAuth(OAuthRef {
        authorize_url: "https://idp.example.com/authorize".into(),
        token_url: format!("{url}/token"),
        client_id: "tn-client".into(),
        client_secret_env: None,
        scopes: vec![],
        flow: "authorization_code".into(),
    }));
    s
}

fn seed_token(dir: &std::path::Path, s: &SourceSpec) {
    let Some(Auth::OAuth(o)) = &s.auth else {
        panic!()
    };
    let state = TokenState {
        access_token: "AT0".into(),
        refresh_token: Some("RT0".into()),
        expires_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            + 3600.0,
        issuer_key: issuer_key(o, &s.url),
    };
    save_token(&token_path(dir, &s.name), &state).unwrap();
}

fn header(s: &Seen, name: &str) -> Option<String> {
    s.headers.get(name).map(|v| v.to_str().unwrap().to_string())
}

async fn fake(
    h: impl Fn(&Seen) -> (u16, String) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let handler: Handler = Arc::new(h);
    start(handler).await
}

#[tokio::test]
async fn identity_resolution_and_language() {
    let a = ElasticsearchSource::from_spec(&spec("http://es.test:9200"), &HashMap::new(), None)
        .unwrap();
    assert_eq!(
        a.identity(),
        "elasticsearch|http://es.test:9200|tn-access-*|@timestamp|1000"
    );
    assert_eq!(a.query_language().as_str(), "es_dsl");
    assert_eq!(a.semantics().backend, "elasticsearch");
    assert_eq!(
        (a.resolution_ms(), a.resolution_origin().as_deref()),
        (1_000, Some("assumed"))
    );
    assert!(
        a.resolution_info()["note"]
            .as_str()
            .unwrap()
            .contains("finest query step")
    );
    assert_eq!(
        a.resolution_info()["note"],
        "documents have no series interval: this is the finest query step the source accepts (assumed 1s; connect \
         with resolution=... to change it)"
    );
    let mut s = spec("http://es.test:9200");
    s.time_field = Some("event.created".into());
    s.resolution_ms = Some(10_000);
    let b = ElasticsearchSource::from_spec(&s, &HashMap::new(), None).unwrap();
    assert_ne!(a.identity(), b.identity());
    assert_eq!(
        (b.resolution_ms(), b.resolution_origin().as_deref()),
        (10_000, Some("configured"))
    );
    assert_eq!(
        a.scrape_interval("{\"query\": {}}", None).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn from_spec_sends_the_api_key_and_user_agent() {
    let (url, seen) = fake(cluster).await;
    let mut s = spec(&url);
    s.auth = Some(Auth::Static(AuthRef {
        env: Some("ES_KEY".into()),
        file: None,
        scheme: "apikey".into(),
        region: None,
    }));
    let env: HashMap<String, String> = [("ES_KEY".to_string(), "abc==".to_string())].into();
    ElasticsearchSource::from_spec(&s, &env, None)
        .unwrap()
        .probe()
        .await
        .unwrap();
    let first = seen.lock().unwrap()[0].clone();
    assert_eq!(
        header(&first, "authorization").as_deref(),
        Some("ApiKey abc==")
    );
    assert_eq!(
        header(&first, "user-agent"),
        Some(tn_sources::http::user_agent())
    );
    let e = ElasticsearchSource::from_spec(&s, &HashMap::new(), None)
        .err()
        .unwrap();
    assert_eq!(e.class_name(), "MissingSecret");
}

/// Recompute the signature from what the server received.
fn assert_signed(s: &Seen, base: &str, creds: &Credentials) {
    let auth = header(s, "authorization").unwrap();
    assert!(
        auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIAFAKE/"),
        "{auth}"
    );
    assert!(auth.contains("us-east-1/es/aws4_request"));
    let date = header(s, "x-amz-date").unwrap();
    let mut headers = vec![];
    if let Some(ct) = header(s, "content-type") {
        headers.push(("Content-Type".to_string(), ct));
    }
    let url = format!("{base}{}", s.path);
    let req = SignRequest {
        method: &s.method,
        url: &url,
        headers: &headers,
        body: s.body.as_bytes(),
        params: &s.query,
    };
    let secs = {
        let d = |a: usize, b: usize| date[a..b].parse::<i64>().unwrap();
        let days = tn_model::time::days_from_civil(d(0, 4), d(4, 6), d(6, 8));
        days * 86_400 + d(9, 11) * 3600 + d(11, 13) * 60 + d(13, 15)
    };
    let want = sign_with(creds, "us-east-1", &req, secs * 1000);
    assert_eq!(want.last().unwrap().1, auth, "{} {}", s.method, s.path);
}

#[tokio::test]
async fn sigv4_signs_every_request_the_server_receives() {
    let (url, seen) = fake(cluster).await;
    let mut s = spec(&url);
    s.auth = Some(Auth::Static(AuthRef {
        env: None,
        file: None,
        scheme: "sigv4".into(),
        region: Some("us-east-1".into()),
    }));
    let env: HashMap<String, String> = [
        ("AWS_ACCESS_KEY_ID".to_string(), "AKIAFAKE".to_string()),
        (
            "AWS_SECRET_ACCESS_KEY".to_string(),
            "secretfake".to_string(),
        ),
    ]
    .into();
    let src = ElasticsearchSource::from_spec(&s, &env, None).unwrap();
    src.probe().await.unwrap();
    src.fetch(
        "{\"query\": {\"match\": {\"m\": \"café\"}}}",
        rng(),
        M,
        None,
    )
    .await
    .unwrap();
    let creds = Credentials::new("AKIAFAKE", "secretfake", None);
    let all = seen.lock().unwrap().clone();
    assert_eq!(all.len(), 3);
    for r in &all {
        assert_signed(r, &url, &creds);
    }
    let search = &all[2];
    assert_eq!(
        header(search, "content-type").as_deref(),
        Some("application/json")
    );
    // the signed body is json.dumps(body, separators=(",", ":")) (ensure_ascii)
    assert!(search.body.contains("caf\\u00e9"), "{}", search.body);
    // _msearch: NDJSON signed with its own content type
    let opts = EsOptions {
        via_grafana_proxy: true,
        signer: Some(Signer::new("us-east-1", creds.clone())),
        ..EsOptions::default()
    };
    let (url, seen) = fake(cluster).await;
    let src = ElasticsearchSource::new("es", &url, "tn-access-*", "@timestamp", opts);
    src.fetch("{\"query\": {}}", rng(), M, None).await.unwrap();
    let all = seen.lock().unwrap().clone();
    let ms = all.iter().find(|r| r.path == "/_msearch").unwrap();
    assert_eq!(
        header(ms, "content-type").as_deref(),
        Some("application/x-ndjson")
    );
    assert_signed(ms, &url, &creds);
}

#[tokio::test]
async fn oauth_sources_need_data_dir_and_send_the_bearer() {
    let e = ElasticsearchSource::from_spec(&oauth_spec("http://es.test"), &HashMap::new(), None)
        .err()
        .unwrap();
    assert!(e.message.contains("data_dir"));
    let (url, seen) = fake(cluster).await;
    let dir = tmp("bearer");
    let s = oauth_spec(&url);
    seed_token(&dir, &s);
    ElasticsearchSource::from_spec(&s, &HashMap::new(), Some(&dir))
        .unwrap()
        .probe()
        .await
        .unwrap();
    assert_eq!(
        header(&seen.lock().unwrap()[0], "authorization").as_deref(),
        Some("Bearer AT0")
    );
}

fn es_401() -> (u16, String) {
    (
        401,
        json!({"error": {"type": "security_exception", "reason": "unauthorized"}, "status": 401})
            .to_string(),
    )
}

#[tokio::test]
async fn oauth_refreshes_and_retries_once_on_401() {
    let calls = Arc::new(Mutex::new((0, 0)));
    let c = calls.clone();
    let (url, _) = fake(move |s| {
        if s.path == "/token" {
            c.lock().unwrap().1 += 1;
            return (
                200,
                json!({"access_token": "AT1", "refresh_token": "RT1", "expires_in": 3600})
                    .to_string(),
            );
        }
        if s.path == "/" {
            c.lock().unwrap().0 += 1;
            if header(s, "authorization").as_deref() == Some("Bearer AT0") {
                return es_401();
            }
        }
        cluster(s)
    })
    .await;
    let dir = tmp("retry");
    let s = oauth_spec(&url);
    seed_token(&dir, &s);
    ElasticsearchSource::from_spec(&s, &HashMap::new(), Some(&dir))
        .unwrap()
        .probe()
        .await
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), (2, 1));
}

#[tokio::test]
async fn a_401_without_a_surviving_token_is_not_retried() {
    let dir = tmp("gone");
    let calls = Arc::new(AtomicUsize::new(0));
    let (c, d) = (calls.clone(), dir.clone());
    let (url, _) = fake(move |s| {
        assert_ne!(
            s.path, "/token",
            "on_401 must not refresh when there is no token at all"
        );
        c.fetch_add(1, Ordering::SeqCst);
        let _ = std::fs::remove_file(token_path(&d, "logs")); // revoked concurrently
        es_401()
    })
    .await;
    let s = oauth_spec(&url);
    seed_token(&dir, &s);
    let e = ElasticsearchSource::from_spec(&s, &HashMap::new(), Some(&dir))
        .unwrap()
        .probe()
        .await
        .unwrap_err();
    assert_eq!(
        e.message,
        format!("authentication failed (HTTP 401) querying {url}")
    );
    assert_eq!(
        e.hint.as_deref(),
        Some("re-run source_connect to log in again")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_dead_refresh_token_surfaces_the_exchange_failure() {
    let (url, _) = fake(|s| {
        if s.path == "/token" {
            (400, "{}".into())
        } else {
            es_401()
        }
    })
    .await;
    let dir = tmp("dead");
    let s = oauth_spec(&url);
    seed_token(&dir, &s);
    let e = ElasticsearchSource::from_spec(&s, &HashMap::new(), Some(&dir))
        .unwrap()
        .probe()
        .await
        .unwrap_err();
    assert_eq!(
        (e.class_name(), e.message.as_str()),
        ("MissingSecret", "OAuth token exchange failed: HTTP 400")
    );
}

#[tokio::test]
async fn a_static_401_is_the_generic_authentication_failure() {
    let (url, _) = fake(|_| (401, "Unauthorized".into())).await;
    let mut s = spec(&url);
    s.auth = Some(Auth::Static(AuthRef {
        env: Some("ES_KEY".into()),
        file: None,
        scheme: "apikey".into(),
        region: None,
    }));
    let env: HashMap<String, String> = [("ES_KEY".to_string(), "abc==".to_string())].into();
    let e = ElasticsearchSource::from_spec(&s, &env, None)
        .unwrap()
        .probe()
        .await
        .unwrap_err();
    assert_eq!(e.message, "authentication failed");
    assert!(e.hint.as_deref().unwrap().contains("apikey"));
    assert!(!e.hint.as_deref().unwrap().contains("source_connect"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_failures_are_source_unavailable() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let src = ElasticsearchSource::new(
        "es",
        &url,
        "tn-access-*",
        "@timestamp",
        EsOptions::default(),
    );
    let e = src.probe().await.unwrap_err();
    assert_eq!(e.class_name(), "SourceUnavailable");
    assert!(
        e.message.starts_with(&format!("cannot reach {url}: ")),
        "{}",
        e.message
    );
    assert_eq!(
        e.hint.as_deref(),
        Some("check the source url and that the cluster is up")
    );
    let (url, _) = fake(|_| {
        std::thread::sleep(std::time::Duration::from_millis(800));
        (200, "{}".into())
    })
    .await;
    let opts = EsOptions {
        limits: Limits {
            timeout_s: 0.2,
            ..Limits::default()
        },
        ..EsOptions::default()
    };
    let src = ElasticsearchSource::new("es", &url, "tn-access-*", "@timestamp", opts);
    let e = src.probe().await.unwrap_err();
    assert_eq!(
        (e.class_name(), e.message.as_str()),
        ("SourceUnavailable", "query timed out after 0.2s")
    );
}
