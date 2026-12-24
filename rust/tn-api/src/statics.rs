//! The UI's static files: a directory (`--ui-dir`), or the files the binary embeds at build
//! time (`ui/dist`, when it was built first). `index.html` answers `/`.

use std::path::PathBuf;
use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use tower::ServiceExt;
use tower_http::services::ServeDir;

pub enum Ui {
    Dir(PathBuf),
    Embedded(&'static [(&'static str, &'static [u8])]),
    None,
}

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

pub async fn serve(Extension(ui): Extension<Arc<Ui>>, req: Request) -> Response {
    match &*ui {
        Ui::Dir(dir) if dir.join("index.html").exists() => match ServeDir::new(dir).oneshot(req).await {
            Ok(r) => r.map(Body::new),
            Err(never) => match never {},
        },
        Ui::Embedded(files) => {
            let path = req.uri().path().trim_start_matches('/');
            let path = if path.is_empty() || path.ends_with('/') {
                format!("{path}index.html")
            } else {
                path.to_string()
            };
            match files.iter().find(|(p, _)| *p == path) {
                Some((p, bytes)) => ([(header::CONTENT_TYPE, mime(p))], *bytes).into_response(),
                None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
            }
        }
        _ => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}
