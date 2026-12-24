//! A local fake HTTP server for the adapter tests: replays recorded (request, response)
//! exchanges in order and records every request that differs from the recording.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

pub fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("fixture JSON")
}

/// `urllib.parse.unquote` (and `unquote_plus` when `plus`).
pub fn unquote(s: &str, plus: bool) -> String {
    let s = if plus {
        s.replace('+', " ")
    } else {
        s.to_string()
    };
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn query_pairs(q: Option<&str>) -> Vec<(String, String)> {
    q.unwrap_or("")
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (unquote(k, true), unquote(v, true))
        })
        .collect()
}

/// What one request looked like, as the fake saw it.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: HeaderMap,
    pub body: String,
}

/// A handler answering one request: status, body, content type.
pub type Handler = Arc<dyn Fn(&Seen) -> (u16, String) + Send + Sync>;

#[derive(Clone)]
pub struct Fake {
    pub seen: Arc<Mutex<Vec<Seen>>>,
    handler: Handler,
}

async fn serve(
    State(fake): State<Fake>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let seen = Seen {
        method: method.to_string(),
        path: unquote(uri.path(), false),
        query: query_pairs(uri.query()),
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    let (status, text) = (fake.handler)(&seen);
    fake.seen.lock().unwrap().push(seen);
    (
        StatusCode::from_u16(status).unwrap(),
        [("content-type", "application/json")],
        text,
    )
        .into_response()
}

/// Start a fake on 127.0.0.1; returns its base url and the request log.
pub async fn start(handler: Handler) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let fake = Fake {
        seen: Arc::new(Mutex::new(vec![])),
        handler,
    };
    let seen = fake.seen.clone();
    let app = Router::new().fallback(serve).with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

/// One recorded exchange from the Python adapter.
#[derive(Clone, Debug)]
pub struct Exchange {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub content_type: Option<String>,
    pub body: String,
    pub status: u16,
    pub response: String,
}

impl Exchange {
    pub fn from_json(v: &Value) -> Exchange {
        Exchange {
            method: v["method"].as_str().unwrap().into(),
            path: v["path"].as_str().unwrap().into(),
            query: v["query"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| (p[0].as_str().unwrap().into(), p[1].as_str().unwrap().into()))
                .collect(),
            content_type: v["content_type"].as_str().map(String::from),
            body: v["body"].as_str().unwrap().into(),
            status: v["status"].as_u64().unwrap() as u16,
            response: v["response"].as_str().unwrap().into(),
        }
    }
}

/// A replaying fake: answers each request with the next recorded response and notes how the
/// request differed from the recorded one.
pub async fn replay(
    exchanges: Vec<Exchange>,
) -> (
    String,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<VecDeque<Exchange>>>,
) {
    let queue = Arc::new(Mutex::new(VecDeque::from(exchanges)));
    let diffs = Arc::new(Mutex::new(vec![]));
    let (q, d) = (queue.clone(), diffs.clone());
    let handler: Handler = Arc::new(move |s: &Seen| {
        let Some(want) = q.lock().unwrap().pop_front() else {
            d.lock()
                .unwrap()
                .push(format!("unexpected request {} {}", s.method, s.path));
            return (500, "{}".into());
        };
        let mut diff = vec![];
        if s.method != want.method {
            diff.push(format!("method {} != {}", s.method, want.method));
        }
        if s.path != want.path {
            diff.push(format!("path {} != {}", s.path, want.path));
        }
        if s.query != want.query {
            diff.push(format!("query {:?} != {:?}", s.query, want.query));
        }
        let ct = s
            .headers
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_string());
        if ct != want.content_type {
            diff.push(format!("content-type {ct:?} != {:?}", want.content_type));
        }
        if s.body != want.body {
            diff.push(format!("body\n  {}\n!=\n  {}", s.body, want.body));
        }
        if !diff.is_empty() {
            d.lock().unwrap().push(format!(
                "{} {}: {}",
                want.method,
                want.path,
                diff.join("; ")
            ));
        }
        (want.status, want.response)
    });
    let (url, _) = start(handler).await;
    (url, diffs, queue)
}
