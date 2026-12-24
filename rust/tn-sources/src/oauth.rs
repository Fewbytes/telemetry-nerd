//! OAuth2 Authorization Code + PKCE and client_credentials (port of `sources/oauth.py`), shared
//! by the PromQL and Elasticsearch adapters and Grafana discovery in place of AuthRef's static
//! secret for sources behind interactive SSO.
//!
//! The token lives in `<data_dir>/oauth-tokens/<source name>.json`, written atomically with mode
//! 0600 as `json.dumps(asdict(TokenState))` (the same file the Python daemon reads and writes).

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tn_model::pyjson::{dumps, format_g, py_str, repr_str};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, oneshot};

use crate::TokenSource;
use crate::error::{ErrorKind, Result, SourceError};
use crate::spec::OAuthRef;

const EXPIRY_MARGIN_S: f64 = 60.0;
const CALLBACK_BODY: &[u8] = b"<html><body>Logged in. You can close this window.</body></html>";

/// refresh locks shared across providers for the same token file: two can be live at once
/// (source_connect(replace=True) while the old adapter is still in use) and a per-instance lock
/// would let them refresh concurrently, risking an IdP's rotation-reuse detection
fn lock_for(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS
        .get_or_init(Default::default)
        .lock()
        .expect("oauth lock table")
        .entry(path.to_path_buf())
        .or_default()
        .clone()
}

fn missing(message: impl Into<String>, hint: &str) -> SourceError {
    SourceError::hinted(message, hint).with_kind(ErrorKind::MissingSecret)
}

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn random_bytes(n: usize) -> Vec<u8> {
    use std::io::Read as _;
    let mut buf = vec![0u8; n];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .expect("/dev/urandom is readable");
    buf
}

/// (code_verifier, code_challenge) per RFC 7636, S256 method.
pub fn generate_pkce() -> (String, String) {
    let verifier = b64url(&random_bytes(32));
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

pub fn generate_state() -> String {
    b64url(&random_bytes(16))
}

fn now_s() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

#[derive(Clone, Debug, PartialEq)]
pub struct TokenState {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// epoch seconds
    pub expires_at: f64,
    /// which (IdP, client, source) this token belongs to; a stored token whose issuer_key doesn't
    /// match the current spec is treated as absent everywhere
    pub issuer_key: String,
}

impl TokenState {
    /// `asdict(state)` (field order).
    pub fn to_json(&self) -> Value {
        json!({
            "access_token": self.access_token,
            "refresh_token": self.refresh_token,
            "expires_at": self.expires_at,
            "issuer_key": self.issuer_key,
        })
    }
}

pub fn issuer_key(oauth: &OAuthRef, source_url: &str) -> String {
    let base = format!("{}|{}|{source_url}", oauth.token_url, oauth.client_id);
    if oauth.flow == "authorization_code" {
        base
    } else {
        format!("{base}|{}", oauth.flow)
    }
}

/// `<data_dir>/oauth-tokens/<name>.json` (creates the directory).
pub fn token_path(data_dir: &Path, name: &str) -> PathBuf {
    let d = data_dir.join("oauth-tokens");
    let _ = std::fs::create_dir_all(&d);
    d.join(format!("{name}.json"))
}

/// The stored token, or None when the file is missing, not JSON or not a TokenState.
pub fn load_token(path: &Path) -> Option<TokenState> {
    let text = std::fs::read_to_string(path).ok()?;
    let Value::Object(raw) = serde_json::from_str::<Value>(&text).ok()? else {
        return None;
    };
    let keys = ["access_token", "refresh_token", "expires_at", "issuer_key"];
    if raw.len() != keys.len() || !keys.iter().all(|k| raw.contains_key(*k)) {
        return None; // TokenState(**raw) raises TypeError
    }
    Some(TokenState {
        access_token: raw["access_token"].as_str()?.to_string(),
        refresh_token: match &raw["refresh_token"] {
            Value::Null => None,
            v => Some(v.as_str()?.to_string()),
        },
        expires_at: raw["expires_at"].as_f64()?,
        issuer_key: raw["issuer_key"].as_str()?.to_string(),
    })
}

/// Atomic, 0o600 from creation: a crash mid-write never leaves a corrupt or world-readable token
/// file in place.
pub fn save_token(path: &Path, state: &TokenState) -> std::io::Result<()> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!("{name}.{}.tmp", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(dumps(&state.to_json()).as_bytes())?;
        drop(f);
        std::fs::rename(&tmp, path)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// `urllib.parse.urlencode` of string pairs (quote_plus).
pub fn urlencode(pairs: &[(&str, &str)]) -> String {
    let q = |s: &str| {
        let mut out = String::new();
        for &b in s.as_bytes() {
            match b {
                b' ' => out.push('+'),
                b if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) => out.push(b as char),
                b => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    };
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", q(k), q(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// A failed token exchange, with the HTTP status when the IdP answered.
struct ExchangeError {
    error: SourceError,
    status: Option<u16>,
}

impl From<SourceError> for ExchangeError {
    fn from(error: SourceError) -> Self {
        ExchangeError {
            error,
            status: None,
        }
    }
}

/// Owns one source's OAuth token: login, refresh, and the on-disk token file. Cheap to construct
/// for a one-shot login (the token file is the source of truth, not instance state).
pub struct TokenProvider {
    oauth: OAuthRef,
    path: PathBuf,
    issuer_key: String,
    client: reqwest::Client,
    environ: HashMap<String, String>,
    lock: Arc<Mutex<()>>,
}

impl TokenProvider {
    pub fn new(
        oauth: &OAuthRef,
        name: &str,
        source_url: &str,
        data_dir: &Path,
        environ: HashMap<String, String>,
    ) -> TokenProvider {
        let path = token_path(data_dir, name);
        TokenProvider {
            oauth: oauth.clone(),
            lock: lock_for(&path),
            path,
            issuer_key: issuer_key(oauth, source_url),
            client: crate::http::client(),
            environ,
        }
    }

    pub fn with_client(mut self, client: reqwest::Client) -> TokenProvider {
        self.client = client;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// (login url, state, verifier) for the authorization_code flow.
    pub fn login_url(&self, redirect_uri: &str) -> (String, String, String) {
        let (verifier, challenge) = generate_pkce();
        let state = generate_state();
        let scope = self.oauth.scopes.join(" ");
        let query = urlencode(&[
            ("response_type", "code"),
            ("client_id", &self.oauth.client_id),
            ("redirect_uri", redirect_uri),
            ("scope", &scope),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        (
            format!("{}?{query}", self.oauth.authorize_url),
            state,
            verifier,
        )
    }

    fn secret(&self) -> Option<String> {
        self.oauth.client_secret(&self.environ)
    }

    fn secret_missing(&self) -> SourceError {
        let env = self
            .oauth
            .client_secret_env
            .as_deref()
            .map_or("None".to_string(), repr_str);
        missing(
            format!("client_secret_env {env} is unset or empty"),
            "export that environment variable in the daemon's environment",
        )
    }

    fn save(&self, state: &TokenState) -> Result<()> {
        save_token(&self.path, state)
            .map_err(|e| SourceError::new(format!("cannot write the OAuth token file: {e}"), None))
    }

    pub async fn complete_login(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<()> {
        let mut data = vec![
            ("grant_type", "authorization_code".to_string()),
            ("code", code.into()),
            ("redirect_uri", redirect_uri.into()),
            ("client_id", self.oauth.client_id.clone()),
            ("code_verifier", verifier.into()),
        ];
        if let Some(s) = self.secret() {
            data.push(("client_secret", s));
        }
        let state = self.exchange(&data, None).await.map_err(|e| e.error)?;
        let _guard = self.lock.lock().await;
        self.save(&state)
    }

    pub async fn client_credentials_login(&self) -> Result<()> {
        let Some(secret) = self.secret() else {
            return Err(self.secret_missing());
        };
        let data = vec![
            ("grant_type", "client_credentials".to_string()),
            ("client_id", self.oauth.client_id.clone()),
            ("client_secret", secret),
        ];
        let state = self.exchange(&data, None).await.map_err(|e| e.error)?;
        let _guard = self.lock.lock().await;
        self.save(&state)
    }

    async fn exchange(
        &self,
        data: &[(&str, String)],
        prior_refresh_token: Option<&str>,
    ) -> std::result::Result<TokenState, ExchangeError> {
        let resp = self
            .client
            .post(&self.oauth.token_url)
            .form(data)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| {
                SourceError::unavailable(
                    format!("cannot reach the OAuth token endpoint: {e}"),
                    "check token_url and that the IdP is reachable",
                )
            })?;
        let status = resp.status().as_u16();
        if status != 200 {
            let hint = if self.oauth.flow == "client_credentials" {
                "check client_id and client_secret, or that the IdP app has client_credentials enabled for this client"
            } else {
                "re-run source_connect to log in again"
            };
            return Err(ExchangeError {
                error: missing(format!("OAuth token exchange failed: HTTP {status}"), hint),
                status: Some(status),
            });
        }
        let malformed = || {
            missing(
                "OAuth token endpoint returned a malformed response",
                "check token_url points at the IdP's token endpoint",
            )
        };
        let bytes = resp.bytes().await.map_err(|_| malformed())?;
        let body: Map<String, Value> = match serde_json::from_slice(&bytes) {
            Ok(Value::Object(m)) => m,
            _ => return Err(malformed().into()),
        };
        let access = body.get("access_token").ok_or_else(malformed)?;
        let refresh = match body.get("refresh_token") {
            None => prior_refresh_token.map(String::from),
            Some(Value::Null) => None,
            Some(v) => Some(py_str(v)),
        };
        let expires_in = match body.get("expires_in") {
            None => 3600.0,
            Some(Value::Number(n)) => n.as_f64().ok_or_else(malformed)?,
            Some(Value::String(s)) => s.trim().parse::<f64>().map_err(|_| malformed())?,
            Some(Value::Bool(b)) => f64::from(u8::from(*b)),
            Some(_) => return Err(malformed().into()),
        };
        if refresh.is_none() && self.oauth.flow == "authorization_code" {
            return Err(missing(
                "OAuth token endpoint did not return a refresh_token",
                "the IdP app must be configured for offline access / refresh tokens",
            )
            .into());
        }
        Ok(TokenState {
            access_token: py_str(access),
            refresh_token: refresh,
            expires_at: now_s() + expires_in,
            issuer_key: self.issuer_key.clone(),
        })
    }

    /// The stored token, or None if there is none or it belongs to a different IdP/client/source.
    pub fn load_current(&self) -> Option<TokenState> {
        load_token(&self.path).filter(|s| s.issuer_key == self.issuer_key)
    }

    pub async fn bearer(&self) -> Result<Vec<(String, String)>> {
        let Some(mut state) = self.load_current() else {
            return Err(missing(
                "source has no OAuth login yet",
                "run source_connect to log in",
            ));
        };
        if state.expires_at - EXPIRY_MARGIN_S <= now_s() {
            state = self.refresh(&state, None).await?;
        }
        Ok(vec![(
            "Authorization".into(),
            format!("Bearer {}", state.access_token),
        )])
    }

    /// The access token was rejected: refresh (errors are the refresh's own).
    pub async fn refresh_after_401(&self, rejected_access_token: &str) -> Result<bool> {
        let Some(state) = self.load_current() else {
            return Ok(false);
        };
        self.refresh(&state, Some(rejected_access_token)).await?;
        Ok(true)
    }

    async fn refresh(&self, state: &TokenState, rejected: Option<&str>) -> Result<TokenState> {
        let _guard = self.lock.lock().await;
        let current = self.load_current();
        let check_against = rejected
            .filter(|r| !r.is_empty())
            .unwrap_or(&state.access_token);
        if let Some(c) = current
            && c.access_token != check_against
        {
            return Ok(c); // another caller already refreshed while we waited
        }
        let (data, prior) = if self.oauth.flow == "client_credentials" {
            let Some(secret) = self.secret() else {
                return Err(self.secret_missing());
            };
            let data = vec![
                ("grant_type", "client_credentials".to_string()),
                ("client_id", self.oauth.client_id.clone()),
                ("client_secret", secret),
            ];
            (data, None)
        } else {
            let mut data = vec![("grant_type", "refresh_token".to_string())];
            // httpx form-encodes a None refresh token as an empty value
            data.push((
                "refresh_token",
                state.refresh_token.clone().unwrap_or_default(),
            ));
            data.push(("client_id", self.oauth.client_id.clone()));
            if let Some(s) = self.secret() {
                data.push(("client_secret", s));
            }
            (data, state.refresh_token.as_deref())
        };
        match self.exchange(&data, prior).await {
            Ok(new_state) => {
                self.save(&new_state)?;
                Ok(new_state)
            }
            Err(e) => {
                // only a real rejection (invalid_grant: 400/401) means the refresh token is dead;
                // a transient IdP failure must not force a fresh interactive login. Never delete
                // a token a concurrent fresh login already wrote in our place.
                if matches!(e.status, Some(400 | 401)) {
                    let current = self.load_current();
                    if current.is_none_or(|c| c.access_token == state.access_token) {
                        let _ = std::fs::remove_file(&self.path);
                    }
                }
                Err(e.error)
            }
        }
    }
}

#[async_trait]
impl TokenSource for TokenProvider {
    async fn headers(&self) -> Result<Vec<(String, String)>> {
        self.bearer().await
    }

    async fn on_401(&self, rejected_access_token: &str) -> bool {
        self.refresh_after_401(rejected_access_token)
            .await
            .unwrap_or(false)
    }

    async fn on_401_checked(&self, rejected_access_token: &str) -> Result<bool> {
        self.refresh_after_401(rejected_access_token).await
    }
}

/// `urllib.parse.parse_qs` (blank values dropped), first value per name.
fn parse_qs_first(query: &str) -> HashMap<String, String> {
    let unquote = |s: &str| {
        let s = s.replace('+', " ");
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
        String::from_utf8_lossy(&out).to_string()
    };
    let mut out = HashMap::new();
    for part in query.split(['&', ';']) {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        if v.is_empty() {
            continue;
        }
        out.entry(unquote(k)).or_insert_with(|| unquote(v));
    }
    out
}

type CodeResult = Result<(String, String)>;

/// A local HTTP server that lives only for one OAuth login: it answers every GET, captures
/// code+state from the first, and stops when dropped. One route, raw enough to parse by hand.
pub struct CallbackListener {
    host: String,
    port: u16,
    rx: Mutex<Option<oneshot::Receiver<CodeResult>>>,
    task: tokio::task::JoinHandle<()>,
}

impl CallbackListener {
    pub async fn bind(host: &str) -> std::io::Result<CallbackListener> {
        let listener = TcpListener::bind((host, 0)).await?;
        let port = listener.local_addr()?.port();
        let (tx, rx) = oneshot::channel::<CodeResult>();
        let tx = Arc::new(StdMutex::new(Some(tx)));
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let tx = tx.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stream);
                    let mut request_line = String::new();
                    if reader.read_line(&mut request_line).await.is_err() {
                        return;
                    }
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) if line == "\r\n" || line == "\n" => break,
                            Ok(_) => {}
                        }
                    }
                    let parts: Vec<&str> = request_line.split_whitespace().collect();
                    let path = parts.get(1).copied().unwrap_or("/");
                    let query = path.split_once('?').map_or("", |(_, q)| q);
                    let query = query.split('#').next().unwrap_or("");
                    let params = parse_qs_first(query);
                    let mut stream = reader.into_inner();
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        CALLBACK_BODY.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(CALLBACK_BODY).await;
                    let _ = stream.flush().await;
                    if let Some(tx) = tx.lock().expect("callback sender").take() {
                        let got = match (params.get("code"), params.get("state")) {
                            (Some(c), Some(s)) => Ok((c.clone(), s.clone())),
                            _ => Err(SourceError::hinted(
                                "OAuth callback was missing code or state",
                                "try source_connect again",
                            )
                            .with_kind(ErrorKind::OAuth)),
                        };
                        let _ = tx.send(got);
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });
        Ok(CallbackListener {
            host: host.into(),
            port,
            rx: Mutex::new(Some(rx)),
            task,
        })
    }

    /// `CallbackListener()` (127.0.0.1, a free port).
    pub async fn new() -> std::io::Result<CallbackListener> {
        CallbackListener::bind("127.0.0.1").await
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://{}:{}/callback", self.host, self.port)
    }

    pub async fn wait_for_code(&self, timeout_s: f64) -> CodeResult {
        let timeout = || {
            SourceError::hinted(
                format!(
                    "no OAuth callback received within {}s",
                    format_g(timeout_s, 6)
                ),
                "the login page was never completed; run source_connect again",
            )
            .with_kind(ErrorKind::OAuthTimeout)
        };
        let mut guard = self.rx.lock().await;
        let Some(rx) = guard.as_mut() else {
            return Err(timeout());
        };
        match tokio::time::timeout(Duration::from_secs_f64(timeout_s), rx).await {
            Ok(Ok(got)) => {
                *guard = None;
                got
            }
            Ok(Err(_)) | Err(_) => Err(timeout()),
        }
    }
}

impl Drop for CallbackListener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Drives one PKCE login against an already-open listener. Two-phase: `url()` returns the login
/// URL at once (no network call), then `complete()` awaits the callback and the token exchange.
pub struct OAuthLogin {
    provider: TokenProvider,
    listener: Arc<CallbackListener>,
    timeout_s: f64,
    url: String,
    state: String,
    verifier: String,
}

impl OAuthLogin {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub async fn complete(&self) -> Result<()> {
        let (code, got_state) = match self.listener.wait_for_code(self.timeout_s).await {
            Ok(x) => x,
            Err(e) if e.kind == ErrorKind::OAuthTimeout => {
                return Err(SourceError {
                    message: format!(
                        "{}; if the browser did not open, log in at {}",
                        e.message, self.url
                    ),
                    ..e
                });
            }
            Err(e) => return Err(e),
        };
        if got_state != self.state {
            return Err(SourceError::hinted(
                "OAuth callback state did not match (possible CSRF)",
                "run source_connect again to get a fresh login URL",
            )
            .with_kind(ErrorKind::OAuth));
        }
        self.provider
            .complete_login(&code, &self.verifier, &self.listener.redirect_uri())
            .await
    }
}

/// `oauth_login(...)`: `timeout_s` defaults to 300 in Python.
pub fn oauth_login(
    oauth: &OAuthRef,
    name: &str,
    source_url: &str,
    data_dir: &Path,
    listener: Arc<CallbackListener>,
    client: Option<reqwest::Client>,
    timeout_s: f64,
) -> OAuthLogin {
    let mut provider =
        TokenProvider::new(oauth, name, source_url, data_dir, crate::spec::environ());
    if let Some(c) = client {
        provider = provider.with_client(c);
    }
    let (url, state, verifier) = provider.login_url(&listener.redirect_uri());
    OAuthLogin {
        provider,
        listener,
        timeout_s,
        url,
        state,
        verifier,
    }
}

/// `TelemetryService.ensure_oauth_login` minus the event log and the browser: no-op when a token
/// for (oauth, name, source_url) exists; client_credentials logs in directly; authorization_code
/// opens a listener, hands the login URL to `on_url` (log it, open a browser) and waits.
pub async fn ensure_login(
    oauth: &OAuthRef,
    name: &str,
    source_url: &str,
    data_dir: &Path,
    on_url: impl FnOnce(&str),
) -> Result<()> {
    let state = load_token(&token_path(data_dir, name));
    if state.is_some_and(|s| s.issuer_key == issuer_key(oauth, source_url)) {
        return Ok(());
    }
    if oauth.flow == "client_credentials" {
        let provider =
            TokenProvider::new(oauth, name, source_url, data_dir, crate::spec::environ());
        return provider.client_credentials_login().await;
    }
    let listener = Arc::new(CallbackListener::new().await.map_err(|e| {
        SourceError::new(
            format!("cannot open the OAuth callback listener: {e}"),
            None,
        )
    })?);
    let login = oauth_login(oauth, name, source_url, data_dir, listener, None, 300.0);
    on_url(login.url());
    login.complete().await
}
