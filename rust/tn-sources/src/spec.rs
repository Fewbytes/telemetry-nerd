//! What Claude may configure about a source at runtime (port of `sources/spec.py`).
//!
//! Secrets are references (an environment variable name or a file path) resolved inside the
//! daemon; a secret value is never an argument, stored, logged or returned.
//!
//! Validation answers as pydantic does: a list of `(loc, msg)` issues, which the tool layer joins
//! as `loc: msg; ...` (`mcp/server.py _issues`). Field checks run in field order and are all
//! reported; a model check (`<root>` or `auth.AuthRef`) runs only when its fields passed.

use std::collections::HashMap;
use std::path::Path;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::error::{ErrorKind, SourceError};

pub const NAME_PATTERN: &str = r"^[a-z][a-z0-9_-]{0,31}$";
pub const RESERVED_NAMES: &[&str] = &["default"];
pub const ES_FLAVORS: &[&str] = &["elasticsearch", "opensearch"];
const FLAVORS: &[&str] = &["prometheus", "victoriametrics", "elasticsearch", "opensearch"];

/// A pydantic issue: `(loc, msg)`; loc "" prints as `<root>`.
pub type Issue = (String, String);

pub fn issues_text(issues: &[Issue]) -> String {
    issues
        .iter()
        .map(|(loc, msg)| format!("{}: {msg}", if loc.is_empty() { "<root>" } else { loc }))
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn name_ok(s: &str) -> bool {
    Regex::new(NAME_PATTERN).map(|r| r.is_match(s)).unwrap_or(false)
}

fn env_ok(s: &str) -> bool {
    Regex::new(r"^[A-Z_][A-Z0-9_]{0,127}$")
        .map(|r| r.is_match(s))
        .unwrap_or(false)
}

/// The parts of `urllib.parse.urlsplit` the validators read.
pub struct UrlParts {
    pub scheme: String,
    pub netloc: String,
    pub hostname: Option<String>,
    pub has_userinfo: bool,
    pub query: String,
    pub fragment: String,
    pub path: String,
}

pub fn urlsplit(url: &str) -> UrlParts {
    let (scheme, rest) = match url.find(':') {
        Some(i)
            if i > 0
                && url[..i].chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                && url[..1].chars().all(|c| c.is_ascii_alphabetic()) =>
        {
            (url[..i].to_ascii_lowercase(), &url[i + 1..])
        }
        _ => (String::new(), url),
    };
    let (netloc, after) = if let Some(r) = rest.strip_prefix("//") {
        let end = r.find(['/', '?', '#']).unwrap_or(r.len());
        (r[..end].to_string(), &r[end..])
    } else {
        (String::new(), rest)
    };
    let (before_frag, fragment) = match after.split_once('#') {
        Some((a, f)) => (a, f.to_string()),
        None => (after, String::new()),
    };
    let (path, query) = match before_frag.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (before_frag.to_string(), String::new()),
    };
    let has_userinfo = netloc.contains('@');
    let host_port = netloc.rsplit_once('@').map_or(netloc.as_str(), |(_, h)| h);
    let host = if let Some(r) = host_port.strip_prefix('[') {
        r.split(']').next().unwrap_or("").to_string()
    } else {
        host_port.split(':').next().unwrap_or("").to_string()
    };
    UrlParts {
        scheme,
        netloc: netloc.clone(),
        hostname: (!host.is_empty()).then(|| host.to_lowercase()),
        has_userinfo,
        query,
        fragment,
        path,
    }
}

/// `check_timezone`: the IANA name if it is one.
pub fn check_timezone(tz: &str) -> Result<String, String> {
    if jiff::tz::TimeZone::get(tz).is_ok() {
        Ok(tz.to_string())
    } else {
        Err(format!(
            "unknown timezone {}: use an IANA name like Europe/Berlin or UTC",
            tn_model::pyjson::repr_str(tz)
        ))
    }
}

/// A static secret reference.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthRef {
    pub env: Option<String>,
    pub file: Option<String>,
    /// bearer | basic | apikey | sigv4
    pub scheme: String,
    /// AWS region (sigv4 only)
    pub region: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OAuthRef {
    pub authorize_url: String,
    pub token_url: String,
    pub client_id: String,
    /// NAME of an environment variable holding the client secret
    pub client_secret_env: Option<String>,
    pub scopes: Vec<String>,
    /// authorization_code | client_credentials
    pub flow: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Auth {
    Static(AuthRef),
    OAuth(OAuthRef),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Politeness {
    pub max_concurrency: i64,
    pub min_interval_ms: i64,
    pub timeout_s: f64,
    /// longest time range one query may span; None: no ceiling
    pub max_range_s: Option<i64>,
}

impl Default for Politeness {
    fn default() -> Self {
        Politeness {
            max_concurrency: 4,
            min_interval_ms: 0,
            timeout_s: 30.0,
            max_range_s: None,
        }
    }
}

impl Politeness {
    pub fn to_json(&self) -> Value {
        json!({
            "max_concurrency": self.max_concurrency,
            "min_interval_ms": self.min_interval_ms,
            "timeout_s": self.timeout_s,
            "max_range_s": self.max_range_s,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourceSpec {
    pub name: String,
    pub url: String,
    pub flavor: String,
    pub resolution_ms: Option<i64>,
    pub auth: Option<Auth>,
    pub politeness: Politeness,
    pub profile_source: Option<String>,
    pub timezone: String,
    pub index_pattern: Option<String>,
    pub time_field: Option<String>,
    pub grafana_proxy: bool,
}

impl SourceSpec {
    /// A spec with defaults for everything but name, url and flavor (no validation).
    pub fn basic(name: &str, url: &str, flavor: &str) -> SourceSpec {
        SourceSpec {
            name: name.into(),
            url: url.trim().trim_end_matches('/').into(),
            flavor: flavor.into(),
            resolution_ms: None,
            auth: None,
            politeness: Politeness::default(),
            profile_source: None,
            timezone: "UTC".into(),
            index_pattern: None,
            time_field: None,
            grafana_proxy: false,
        }
    }

    pub fn is_es(&self) -> bool {
        ES_FLAVORS.contains(&self.flavor.as_str())
    }
}

// ---- secrets ------------------------------------------------------------------------------

impl AuthRef {
    fn secret(&self, environ: &HashMap<String, String>) -> Option<String> {
        if let Some(e) = &self.env {
            return environ.get(e).filter(|v| !v.is_empty()).cloned();
        }
        if let Some(f) = &self.file {
            return std::fs::read_to_string(f)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
        None
    }

    pub fn is_set(&self, environ: &HashMap<String, String>) -> bool {
        self.scheme == "sigv4" || self.secret(environ).is_some()
    }

    /// The Authorization header (MissingSecret when the reference resolves to nothing).
    pub fn headers(&self, environ: &HashMap<String, String>) -> Result<Vec<(String, String)>, SourceError> {
        if self.scheme == "sigv4" {
            return Err(SourceError::new(
                "scheme='sigv4' has no static header: the signature depends on the method, url and body of each \
                 request; use sources.sigv4.Signer instead of .headers()",
                None,
            ));
        }
        let Some(secret) = self.secret(environ) else {
            let place = match (&self.env, &self.file) {
                (Some(e), _) => format!("environment variable {e}"),
                (_, Some(f)) => format!("file {f}"),
                _ => String::new(),
            };
            return Err(SourceError::hinted(
                format!("secret not found: {place} is unset or empty"),
                "ask the user to write the token to that file, or to export the variable in the daemon's environment \
                 (env vars need a daemon restart; files do not)",
            )
            .with_kind(ErrorKind::MissingSecret));
        };
        let value = match self.scheme.as_str() {
            "apikey" => format!("ApiKey {secret}"),
            "basic" => {
                use base64::Engine as _;
                format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(secret.as_bytes())
                )
            }
            _ => format!("Bearer {secret}"),
        };
        Ok(vec![("Authorization".into(), value)])
    }

    pub fn public(&self, environ: &HashMap<String, String>) -> Value {
        let mut out = Map::new();
        out.insert("env".into(), json!(self.env));
        out.insert("file".into(), json!(self.file));
        out.insert("scheme".into(), json!(self.scheme));
        out.insert("set".into(), json!(self.is_set(environ)));
        if let Some(r) = &self.region {
            out.insert("region".into(), json!(r));
        }
        Value::Object(out)
    }

    /// `model_dump()`.
    pub fn dump(&self) -> Value {
        json!({"env": self.env, "file": self.file, "scheme": self.scheme, "region": self.region})
    }
}

impl OAuthRef {
    pub fn client_secret(&self, environ: &HashMap<String, String>) -> Option<String> {
        self.client_secret_env
            .as_ref()
            .and_then(|e| environ.get(e))
            .filter(|v| !v.is_empty())
            .cloned()
    }

    pub fn public(&self) -> Value {
        json!({
            "authorize_url": self.authorize_url,
            "token_url": self.token_url,
            "client_id": self.client_id,
            "scopes": self.scopes,
            "client_secret_env": self.client_secret_env,
            "flow": self.flow,
        })
    }

    /// `model_dump()` (field order).
    pub fn dump(&self) -> Value {
        json!({
            "authorize_url": self.authorize_url,
            "token_url": self.token_url,
            "client_id": self.client_id,
            "client_secret_env": self.client_secret_env,
            "scopes": self.scopes,
            "flow": self.flow,
        })
    }
}

pub fn environ() -> HashMap<String, String> {
    std::env::vars().collect()
}

impl SourceSpec {
    /// `public()`: the dump with the secret reference described, never resolved.
    pub fn public(&self, environ: &HashMap<String, String>) -> Value {
        let mut out = self.dump();
        out["auth"] = match &self.auth {
            None => Value::Null,
            Some(Auth::Static(a)) => a.public(environ),
            Some(Auth::OAuth(o)) => o.public(),
        };
        out
    }

    /// `model_dump()` (the JSON the registry persists, field order).
    pub fn dump(&self) -> Value {
        json!({
            "name": self.name,
            "url": self.url,
            "flavor": self.flavor,
            "resolution_ms": self.resolution_ms,
            "auth": match &self.auth {
                None => Value::Null,
                Some(Auth::Static(a)) => a.dump(),
                Some(Auth::OAuth(o)) => o.dump(),
            },
            "politeness": self.politeness.to_json(),
            "profile_source": self.profile_source,
            "timezone": self.timezone,
            "index_pattern": self.index_pattern,
            "time_field": self.time_field,
            "grafana_proxy": self.grafana_proxy,
        })
    }
}

// ---- validation ---------------------------------------------------------------------------

struct V<'a> {
    obj: &'a Map<String, Value>,
    loc: String,
    issues: Vec<Issue>,
}

impl<'a> V<'a> {
    fn new(obj: &'a Map<String, Value>, loc: &str) -> V<'a> {
        V {
            obj,
            loc: loc.to_string(),
            issues: vec![],
        }
    }

    fn at(&self, field: &str) -> String {
        if self.loc.is_empty() {
            field.to_string()
        } else {
            format!("{}.{field}", self.loc)
        }
    }

    fn fail(&mut self, field: &str, msg: impl Into<String>) {
        let loc = self.at(field);
        self.issues.push((loc, msg.into()));
    }

    fn present(&self, field: &str) -> Option<&'a Value> {
        self.obj.get(field)
    }

    fn string(&mut self, field: &str, required: bool) -> Option<String> {
        match self.present(field) {
            None if required => {
                self.fail(field, "Field required");
                None
            }
            None | Some(Value::Null) if !required => None,
            Some(Value::String(s)) => Some(s.clone()),
            _ => {
                self.fail(field, "Input should be a valid string");
                None
            }
        }
    }

    fn opt_string(&mut self, field: &str) -> Option<String> {
        self.string(field, false)
    }

    fn int(&mut self, field: &str) -> Option<Option<i64>> {
        match self.present(field) {
            None | Some(Value::Null) => Some(None),
            Some(Value::Number(n)) => {
                if let Some(i) = n.as_i64() {
                    Some(Some(i))
                } else if let Some(f) = n.as_f64().filter(|f| f.fract() == 0.0 && f.is_finite()) {
                    Some(Some(f as i64))
                } else {
                    self.fail(
                        field,
                        "Input should be a valid integer, got a number with a fractional part",
                    );
                    None
                }
            }
            _ => {
                self.fail(field, "Input should be a valid integer");
                None
            }
        }
    }

    fn literal(&mut self, field: &str, allowed: &[&str], default: &str) -> Option<String> {
        match self.present(field) {
            None => Some(default.into()),
            Some(Value::String(s)) if allowed.contains(&s.as_str()) => Some(s.clone()),
            _ => {
                let quoted: Vec<String> = allowed.iter().map(|a| format!("'{a}'")).collect();
                let text = match quoted.len() {
                    1 => quoted[0].clone(),
                    n => format!("{} or {}", quoted[..n - 1].join(", "), quoted[n - 1]),
                };
                self.fail(field, format!("Input should be {text}"));
                None
            }
        }
    }

    fn forbid_extra(&mut self, known: &[&str]) {
        let extra: Vec<String> = self
            .obj
            .keys()
            .filter(|k| !known.contains(&k.as_str()))
            .cloned()
            .collect();
        for k in extra {
            self.fail(&k, "Extra inputs are not permitted");
        }
    }
}

fn bound_int(v: &mut V, field: &str, x: Option<i64>, ge: Option<i64>, le: Option<i64>, gt: Option<i64>) -> bool {
    let Some(x) = x else { return true };
    if let Some(g) = gt
        && x <= g
    {
        v.fail(field, format!("Input should be greater than {g}"));
        return false;
    }
    if let Some(g) = ge
        && x < g
    {
        v.fail(field, format!("Input should be greater than or equal to {g}"));
        return false;
    }
    if let Some(l) = le
        && x > l
    {
        v.fail(field, format!("Input should be less than or equal to {l}"));
        return false;
    }
    true
}

fn validate_auth_ref(raw: &Value, loc: &str) -> Result<AuthRef, Vec<Issue>> {
    let Some(obj) = raw.as_object() else {
        return Err(vec![(
            loc.to_string(),
            "Input should be a valid dictionary or instance of AuthRef".into(),
        )]);
    };
    let mut v = V::new(obj, loc);
    let env = v.opt_string("env");
    if let Some(e) = &env
        && !env_ok(e)
    {
        v.fail(
            "env",
            "Value error, auth env must be the NAME of an environment variable (e.g. GRAFANA_TOKEN) in the daemon's \
             environment, never the secret itself",
        );
    }
    let file = v.opt_string("file");
    if let Some(f) = &file
        && !Path::new(f).is_absolute()
    {
        v.fail(
            "file",
            "Value error, auth file must be an absolute path readable by the daemon",
        );
    }
    let scheme = v.literal("scheme", &["bearer", "basic", "apikey", "sigv4"], "bearer");
    let region = v.opt_string("region");
    v.forbid_extra(&["env", "file", "scheme", "region"]);
    if !v.issues.is_empty() {
        return Err(v.issues);
    }
    let a = AuthRef {
        env,
        file,
        scheme: scheme.unwrap_or_default(),
        region,
    };
    let model = |m: &str| Err(vec![(loc.to_string(), format!("Value error, {m}"))]);
    if a.scheme == "sigv4" {
        if a.env.is_some() || a.file.is_some() {
            return model(
                "scheme='sigv4' takes credentials from the standard AWS credential chain (env vars, shared \
                 config/credentials files, or an instance/task role), not env or file",
            );
        }
        if a.region.is_none() {
            return model("scheme='sigv4' needs region (e.g. region='us-east-1')");
        }
    } else {
        if a.env.is_none() == a.file.is_none() {
            return model("auth needs exactly one of env or file");
        }
        if a.region.is_some() {
            return model("region is sigv4-only");
        }
    }
    Ok(a)
}

fn https_endpoint(v: &mut V, field: &str, url: &Option<String>) {
    if let Some(u) = url {
        let p = urlsplit(u);
        if p.scheme != "https" || p.hostname.is_none() {
            v.fail(
                field,
                "Value error, OAuth endpoint urls must look like https://host[:port]/path",
            );
        }
    }
}

fn validate_oauth_ref(raw: &Value, loc: &str) -> Result<OAuthRef, Vec<Issue>> {
    let Some(obj) = raw.as_object() else {
        return Err(vec![(
            loc.to_string(),
            "Input should be a valid dictionary or instance of OAuthRef".into(),
        )]);
    };
    let mut v = V::new(obj, loc);
    let authorize_url = v.string("authorize_url", true);
    https_endpoint(&mut v, "authorize_url", &authorize_url);
    let token_url = v.string("token_url", true);
    https_endpoint(&mut v, "token_url", &token_url);
    let client_id = v.string("client_id", true);
    let client_secret_env = v.opt_string("client_secret_env");
    if let Some(e) = &client_secret_env
        && !env_ok(e)
    {
        v.fail(
            "client_secret_env",
            "Value error, client_secret_env must be the NAME of an environment variable (e.g. OKTA_CLIENT_SECRET) in \
             the daemon's environment, never the secret itself",
        );
    }
    let scopes = match obj.get("scopes") {
        None => Some(vec![]),
        Some(Value::Array(a)) => {
            let mut out = vec![];
            for (i, s) in a.iter().enumerate() {
                match s {
                    Value::String(s) => out.push(s.clone()),
                    _ => v.fail(&format!("scopes.{i}"), "Input should be a valid string"),
                }
            }
            Some(out)
        }
        _ => {
            v.fail("scopes", "Input should be a valid list");
            None
        }
    };
    let flow = v.literal(
        "flow",
        &["authorization_code", "client_credentials"],
        "authorization_code",
    );
    v.forbid_extra(&[
        "authorize_url",
        "token_url",
        "client_id",
        "client_secret_env",
        "scopes",
        "flow",
    ]);
    if !v.issues.is_empty() {
        return Err(v.issues);
    }
    let o = OAuthRef {
        authorize_url: authorize_url.unwrap_or_default(),
        token_url: token_url.unwrap_or_default(),
        client_id: client_id.unwrap_or_default(),
        client_secret_env,
        scopes: scopes.unwrap_or_default(),
        flow: flow.unwrap_or_default(),
    };
    if o.flow == "client_credentials" && o.client_secret_env.is_none() {
        return Err(vec![(
            loc.to_string(),
            "Value error, flow='client_credentials' requires client_secret_env: this grant has no PKCE and no \
             public-client option"
                .into(),
        )]);
    }
    Ok(o)
}

pub fn validate_oauth(raw: &Value) -> Result<OAuthRef, Vec<Issue>> {
    validate_oauth_ref(raw, "")
}

pub fn validate_auth(raw: &Value) -> Result<AuthRef, Vec<Issue>> {
    validate_auth_ref(raw, "")
}

fn validate_politeness(raw: Option<&Value>, loc: &str) -> Result<Politeness, Vec<Issue>> {
    let Some(raw) = raw else {
        return Ok(Politeness::default());
    };
    let Some(obj) = raw.as_object() else {
        return Err(vec![(
            loc.to_string(),
            "Input should be a valid dictionary or instance of Politeness".into(),
        )]);
    };
    let mut v = V::new(obj, loc);
    let mut p = Politeness::default();
    if let Some(Some(x)) = v.int("max_concurrency")
        && bound_int(&mut v, "max_concurrency", Some(x), Some(1), Some(32), None)
    {
        p.max_concurrency = x;
    }
    if let Some(Some(x)) = v.int("min_interval_ms")
        && bound_int(&mut v, "min_interval_ms", Some(x), Some(0), Some(60_000), None)
    {
        p.min_interval_ms = x;
    }
    match obj.get("timeout_s") {
        None => {}
        Some(x) => match x.as_f64() {
            Some(f) if f <= 0.0 => v.fail("timeout_s", "Input should be greater than 0"),
            Some(f) if f > 300.0 => v.fail("timeout_s", "Input should be less than or equal to 300"),
            Some(f) => p.timeout_s = f,
            None => v.fail("timeout_s", "Input should be a valid number"),
        },
    }
    if let Some(x) = v.int("max_range_s")
        && bound_int(&mut v, "max_range_s", x, None, None, Some(0))
    {
        p.max_range_s = x;
    }
    v.forbid_extra(&["max_concurrency", "min_interval_ms", "timeout_s", "max_range_s"]);
    if v.issues.is_empty() { Ok(p) } else { Err(v.issues) }
}

fn index_pattern_ok(p: &str) -> Result<(), &'static str> {
    if !(1..=255).contains(&p.chars().count()) {
        return Err("Value error, index_pattern must be 1-255 characters");
    }
    if p != p.to_lowercase() {
        return Err("Value error, index_pattern must be lowercase (index names are)");
    }
    if p.chars().any(|c| c.is_whitespace() || "/\\\"<>|#?".contains(c)) {
        return Err("Value error, index_pattern must not contain whitespace or / \\ \" < > | # ?");
    }
    if p.split(',').any(|part| part == "*" || part == "_all") {
        return Err(
            "Value error, index_pattern '*' / '_all' includes system indices: name the pattern, e.g. access-logs-*",
        );
    }
    Ok(())
}

/// `SourceSpec.model_validate(raw)`.
pub fn validate(raw: &Value) -> Result<SourceSpec, Vec<Issue>> {
    let Some(obj) = raw.as_object() else {
        return Err(vec![(
            String::new(),
            "Input should be a valid dictionary or instance of SourceSpec".into(),
        )]);
    };
    let mut v = V::new(obj, "");
    let name = v.string("name", true);
    if let Some(n) = &name
        && !name_ok(n)
    {
        v.fail("name", format!("String should match pattern '{NAME_PATTERN}'"));
    }
    let url = match v.string("url", true) {
        Some(u) => {
            let u = u.trim().to_string();
            let p = urlsplit(&u);
            if !(p.scheme == "http" || p.scheme == "https") || p.hostname.is_none() {
                v.fail("url", "Value error, url must look like http(s)://host[:port][/path]");
                None
            } else if p.has_userinfo {
                v.fail(
                    "url",
                    "Value error, credentials in the url are not allowed; put the secret in a file or env var and \
                     reference it with auth",
                );
                None
            } else if !p.query.is_empty() || !p.fragment.is_empty() {
                v.fail("url", "Value error, url must not contain a query string or fragment");
                None
            } else {
                Some(u.trim_end_matches('/').to_string())
            }
        }
        None => None,
    };
    let flavor = v.literal("flavor", FLAVORS, "prometheus");
    let resolution_ms = match v.int("resolution_ms") {
        Some(x) => {
            if bound_int(&mut v, "resolution_ms", x, Some(1_000), Some(3_600_000), None) {
                x
            } else {
                None
            }
        }
        None => None,
    };
    let auth = match obj.get("auth") {
        None | Some(Value::Null) => None,
        Some(a) => {
            let keys: Vec<&str> = a
                .as_object()
                .map(|o| o.keys().map(String::as_str).collect())
                .unwrap_or_default();
            // pydantic's smart union: the member that validates wins; when none does, both report
            match (
                validate_auth_ref(a, "auth.AuthRef"),
                validate_oauth_ref(a, "auth.OAuthRef"),
            ) {
                (Ok(x), _) => Some(Auth::Static(x)),
                (_, Ok(o)) => Some(Auth::OAuth(o)),
                (Err(e1), Err(e2)) => {
                    let _ = keys;
                    v.issues.extend(e1);
                    v.issues.extend(e2);
                    None
                }
            }
        }
    };
    let politeness = match validate_politeness(obj.get("politeness"), "politeness") {
        Ok(p) => p,
        Err(e) => {
            v.issues.extend(e);
            Politeness::default()
        }
    };
    let profile_source = v.opt_string("profile_source");
    if let Some(p) = &profile_source
        && !name_ok(p)
    {
        v.fail(
            "profile_source",
            format!("String should match pattern '{NAME_PATTERN}'"),
        );
    }
    let timezone = match v.opt_string("timezone") {
        None => "UTC".to_string(),
        Some(tz) => match check_timezone(&tz) {
            Ok(t) => t,
            Err(m) => {
                v.fail("timezone", format!("Value error, {m}"));
                tz
            }
        },
    };
    let index_pattern = v.opt_string("index_pattern");
    if let Some(p) = &index_pattern
        && let Err(m) = index_pattern_ok(p)
    {
        v.fail("index_pattern", m);
    }
    let time_field = v.opt_string("time_field");
    if let Some(t) = &time_field
        && (t.is_empty() || t.chars().any(char::is_whitespace))
    {
        v.fail(
            "time_field",
            "Value error, time_field must be a field path like @timestamp",
        );
    }
    let grafana_proxy = match obj.get("grafana_proxy") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            v.fail("grafana_proxy", "Input should be a valid boolean");
            false
        }
    };
    v.forbid_extra(&[
        "name",
        "url",
        "flavor",
        "resolution_ms",
        "auth",
        "politeness",
        "profile_source",
        "timezone",
        "index_pattern",
        "time_field",
        "grafana_proxy",
    ]);
    if !v.issues.is_empty() {
        return Err(v.issues);
    }
    let spec = SourceSpec {
        name: name.unwrap_or_default(),
        url: url.unwrap_or_default(),
        flavor: flavor.unwrap_or_default(),
        resolution_ms,
        auth,
        politeness,
        profile_source,
        timezone,
        index_pattern,
        time_field,
        grafana_proxy,
    };
    let root = |m: &str| Err(vec![(String::new(), format!("Value error, {m}"))]);
    if spec.profile_source.as_deref() == Some(spec.name.as_str()) {
        return root("profile_source must name another source, not the source itself");
    }
    if spec.is_es() {
        let missing: Vec<&str> = [
            ("index_pattern", spec.index_pattern.is_none()),
            ("time_field", spec.time_field.is_none()),
        ]
        .into_iter()
        .filter(|(_, m)| *m)
        .map(|(f, _)| f)
        .collect();
        if !missing.is_empty() {
            return root(&format!(
                "flavor {} needs {} (e.g. index_pattern='access-logs-*', time_field='@timestamp'; there is no \
                 default time field)",
                spec.flavor,
                missing.join(" and ")
            ));
        }
        if spec.profile_source.is_some() {
            return root(
                "profile_source is PromQL-only: operating profiles are not available on Elasticsearch/OpenSearch \
                 sources",
            );
        }
    } else if spec.index_pattern.is_some() || spec.time_field.is_some() {
        return root("index_pattern and time_field are for flavor elasticsearch/opensearch only");
    }
    if spec.grafana_proxy && !spec.is_es() {
        return root("grafana_proxy is for flavor elasticsearch/opensearch only");
    }
    Ok(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_as_pydantic() {
        let s = validate(&json!({"name": "fx", "url": "http://h:9090/"})).unwrap();
        assert_eq!(s.url, "http://h:9090");
        let e = validate(&json!({"name": "Bad", "url": "ftp://x"})).unwrap_err();
        assert_eq!(
            issues_text(&e),
            "name: String should match pattern '^[a-z][a-z0-9_-]{0,31}$'; url: Value error, url must look like \
             http(s)://host[:port][/path]"
        );
        let e = validate(&json!({"name": "es", "url": "http://h", "flavor": "elasticsearch"})).unwrap_err();
        assert!(
            issues_text(&e).starts_with("<root>: Value error, flavor elasticsearch needs index_pattern and time_field")
        );
        let s = validate(&json!({"name": "a", "url": "http://h", "auth": {"env": "TOK"}})).unwrap();
        assert!(matches!(s.auth, Some(Auth::Static(_))));
    }
}
