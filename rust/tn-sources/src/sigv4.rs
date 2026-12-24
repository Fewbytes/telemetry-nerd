//! AWS SigV4 request signing for Amazon OpenSearch Service (port of `sources/sigv4.py`, which
//! uses botocore's `SigV4Auth`; this reproduces its canonical request byte for byte).
//!
//! Unlike AuthRef's bearer/basic/apikey schemes, a SigV4 signature is not a static header: it
//! depends on the method, url, headers and body of each individual request, and credentials come
//! from the standard AWS chain (env vars, shared config/credentials files, or a container/instance
//! role) rather than this project's single-secret env/file model.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tn_model::time::{civil_from_days, parse_iso_time};
use tokio::sync::Mutex;

use crate::error::{ErrorKind, Result, SourceError};
use crate::spec::{AuthRef, urlsplit};

/// Amazon OpenSearch Service's SigV4 service name (distinct from "opensearchserverless")
pub const SERVICE: &str = "es";
const BLACKLIST: [&str; 11] = [
    "connection",
    "expect",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "user-agent",
    "x-amzn-trace-id",
];
const NO_CREDENTIALS_HINT: &str = "export AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY (and AWS_SESSION_TOKEN if \
     temporary), set up ~/.aws/credentials, or run the daemon with an instance/task role that can reach OpenSearch";

#[derive(Clone, Debug, PartialEq)]
pub struct Credentials {
    pub access_key: String,
    pub secret_key: String,
    pub token: Option<String>,
    /// epoch ms the temporary credentials expire (container/instance roles)
    pub expires_at_ms: Option<i64>,
}

impl Credentials {
    pub fn new(access_key: &str, secret_key: &str, token: Option<&str>) -> Credentials {
        Credentials {
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            token: token.map(String::from),
            expires_at_ms: None,
        }
    }
}

/// Where temporary credentials come from when no static ones are configured.
#[derive(Clone, Debug, PartialEq)]
enum Remote {
    /// ECS/EKS container credentials: url and optional Authorization header value
    Container(String, Option<String>),
    /// EC2 instance metadata (IMDSv2)
    Imds,
}

enum Chain {
    Static(Credentials),
    Remote(Remote, Mutex<Option<Credentials>>),
}

/// Signs requests for one (region, credentials-chain) pair. Build once per source; sign per
/// request, since credentials can be temporary and rotate.
pub struct Signer {
    region: String,
    chain: Chain,
}

fn missing() -> SourceError {
    SourceError::hinted(
        "no AWS credentials found for scheme='sigv4'",
        NO_CREDENTIALS_HINT,
    )
    .with_kind(ErrorKind::MissingSecret)
}

// ---- hashing ------------------------------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// HMAC-SHA256 (RFC 2104).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.iter().map(|b| b ^ 0x36).collect::<Vec<u8>>());
    inner.update(msg);
    let ih = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(k.iter().map(|b| b ^ 0x5c).collect::<Vec<u8>>());
    outer.update(ih);
    outer.finalize().into()
}

// ---- canonical request ---------------------------------------------------------------------

/// `urllib.parse.quote(s, safe)`.
pub fn quote(s: &str, safe: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let c = b as char;
        if b.is_ascii_alphanumeric() || "_.-~".contains(c) || (b.is_ascii() && safe.contains(c)) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// botocore's `remove_dot_segments` (also drops empty segments).
fn remove_dot_segments(url: &str) -> String {
    if url.is_empty() {
        return String::new();
    }
    let mut out: Vec<&str> = vec![];
    for x in url.split('/') {
        if !x.is_empty() && x != "." {
            if x == ".." {
                out.pop();
            } else {
                out.push(x);
            }
        }
    }
    let first = if url.starts_with('/') { "/" } else { "" };
    let last = if url.ends_with('/') && !out.is_empty() {
        "/"
    } else {
        ""
    };
    format!("{first}{}{last}", out.join("/"))
}

fn canonical_path(path: &str) -> String {
    let p = if path.is_empty() {
        "/".to_string()
    } else {
        remove_dot_segments(path)
    };
    quote(&p, "/~")
}

/// botocore's `_host_from_url`: lowercase, without a default port or userinfo.
fn host_from_url(url: &str) -> String {
    let parts = urlsplit(url);
    let host = parts.hostname.unwrap_or_default();
    let host_port = parts
        .netloc
        .rsplit_once('@')
        .map_or(parts.netloc.as_str(), |(_, h)| h);
    let ipv6 = host_port.starts_with('[');
    let port = if ipv6 {
        host_port.rsplit_once("]:").map(|(_, p)| p)
    } else {
        host_port.rsplit_once(':').map(|(_, p)| p)
    };
    let host = if ipv6 { format!("[{host}]") } else { host };
    let default = match parts.scheme.as_str() {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    };
    match port.and_then(|p| p.parse::<u16>().ok()) {
        Some(p) if Some(p) != default => format!("{host}:{p}"),
        _ => host,
    }
}

fn canonical_query(url: &str, params: &[(String, String)]) -> String {
    let mut pairs: Vec<(String, String)> = if !params.is_empty() {
        params
            .iter()
            .map(|(k, v)| (quote(k, "-_.~"), quote(v, "-_.~")))
            .collect()
    } else {
        let q = urlsplit(url).query;
        if q.is_empty() {
            return String::new();
        }
        q.split('&')
            .map(|pair| match pair.split_once('=') {
                Some((k, v)) => (k.to_string(), v.to_string()),
                None => (pair.to_string(), String::new()),
            })
            .collect()
    };
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// One request to sign: `url` without its query; `params` are the query parameters sent.
pub struct SignRequest<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: &'a [(String, String)],
    pub body: &'a [u8],
    pub params: &'a [(String, String)],
}

/// `%Y%m%dT%H%M%SZ` of epoch ms (UTC).
pub fn amz_date(now_ms: i64) -> String {
    let secs = now_ms.div_euclid(1000);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let tod = secs.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        tod / 3600,
        tod % 3600 / 60,
        tod % 60
    )
}

/// The headers SigV4 adds (`X-Amz-Date`, `X-Amz-Security-Token` when temporary, then
/// `Authorization`), to merge into `headers`. `params` are the request's query parameters,
/// signed as part of the canonical request: pass the same ones the HTTP client sends.
pub fn sign_with(
    creds: &Credentials,
    region: &str,
    req: &SignRequest<'_>,
    now_ms: i64,
) -> Vec<(String, String)> {
    let url = req.url;
    let ts = amz_date(now_ms);
    let mut added = vec![("X-Amz-Date".to_string(), ts.clone())];
    if let Some(t) = &creds.token {
        added.push(("X-Amz-Security-Token".to_string(), t.clone()));
    }
    let drop = ["authorization", "x-amz-date", "x-amz-security-token"];
    let mut to_sign: Vec<(String, String)> = req
        .headers
        .iter()
        .filter(|(k, _)| !drop.contains(&k.to_lowercase().as_str()))
        .chain(added.iter())
        .map(|(k, v)| (k.to_lowercase(), v.clone()))
        .filter(|(k, _)| !BLACKLIST.contains(&k.as_str()))
        .collect();
    if !to_sign.iter().any(|(k, _)| k == "host") {
        to_sign.push(("host".into(), host_from_url(url)));
    }
    let mut names: Vec<String> = to_sign.iter().map(|(k, _)| k.clone()).collect();
    names.sort();
    names.dedup();
    let canonical_headers: Vec<String> = names
        .iter()
        .map(|n| {
            let values: Vec<String> = to_sign
                .iter()
                .filter(|(k, _)| k == n)
                .map(|(_, v)| v.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect();
            format!("{n}:{}", values.join(","))
        })
        .collect();
    let signed_headers = names.join(";");
    // botocore signs the payload over http and (payload_signing_enabled defaults on) https
    let payload = sha256_hex(req.body);
    let canonical_request = [
        req.method.to_uppercase(),
        canonical_path(&urlsplit(url).path),
        canonical_query(url, req.params),
        canonical_headers.join("\n") + "\n",
        signed_headers.clone(),
        payload,
    ]
    .join("\n");
    let date = &ts[..8];
    let scope = format!("{date}/{region}/{SERVICE}/aws4_request");
    let sts = format!(
        "AWS4-HMAC-SHA256\n{ts}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let k_date = hmac_sha256(
        format!("AWS4{}", creds.secret_key).as_bytes(),
        date.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, SERVICE.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex(&hmac_sha256(&k_signing, sts.as_bytes()));
    added.push((
        "Authorization".into(),
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            creds.access_key
        ),
    ));
    added
}

// ---- the credential chain -------------------------------------------------------------------

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Sections of an INI file: name -> {key: value}.
fn ini(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut out: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut section: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = Some(name.trim().to_string());
            out.entry(name.trim().to_string()).or_default();
            continue;
        }
        if let (Some(s), Some((k, v))) = (&section, line.split_once('=')) {
            out.entry(s.clone())
                .or_default()
                .insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    out
}

fn keys_in(section: Option<&HashMap<String, String>>) -> Option<Credentials> {
    let s = section?;
    let ak = s.get("aws_access_key_id").filter(|v| !v.is_empty())?;
    let sk = s.get("aws_secret_access_key").filter(|v| !v.is_empty())?;
    let token = s
        .get("aws_session_token")
        .or_else(|| s.get("aws_security_token"));
    Some(Credentials::new(ak, sk, token.map(String::as_str)))
}

/// Static credentials: the environment, then the shared credentials file, then the config file
/// (botocore's order for keys; assume-role, SSO and credential_process are not followed).
fn static_credentials(environ: &HashMap<String, String>) -> Option<Credentials> {
    let env = |k: &str| environ.get(k).filter(|v| !v.is_empty()).cloned();
    if let (Some(ak), Some(sk)) = (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY")) {
        let token = env("AWS_SESSION_TOKEN").or_else(|| env("AWS_SECURITY_TOKEN"));
        return Some(Credentials::new(&ak, &sk, token.as_deref()));
    }
    let profile = env("AWS_PROFILE")
        .or_else(|| env("AWS_DEFAULT_PROFILE"))
        .unwrap_or_else(|| "default".into());
    let creds_file = env("AWS_SHARED_CREDENTIALS_FILE")
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".aws/credentials")));
    if let Some(text) = creds_file.and_then(|p| std::fs::read_to_string(p).ok())
        && let Some(c) = keys_in(ini(&text).get(&profile))
    {
        return Some(c);
    }
    let config_file = env("AWS_CONFIG_FILE")
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".aws/config")));
    if let Some(text) = config_file.and_then(|p| std::fs::read_to_string(p).ok()) {
        let sections = ini(&text);
        let name = if profile == "default" {
            "default".to_string()
        } else {
            format!("profile {profile}")
        };
        if let Some(c) = keys_in(sections.get(&name)) {
            return Some(c);
        }
    }
    None
}

fn remote_source(environ: &HashMap<String, String>) -> Option<Remote> {
    let env = |k: &str| environ.get(k).filter(|v| !v.is_empty()).cloned();
    if let Some(rel) = env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI") {
        return Some(Remote::Container(
            format!("http://169.254.170.2{rel}"),
            None,
        ));
    }
    if let Some(full) = env("AWS_CONTAINER_CREDENTIALS_FULL_URI") {
        let token = env("AWS_CONTAINER_AUTHORIZATION_TOKEN").or_else(|| {
            env("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE")
                .and_then(|f| std::fs::read_to_string(f).ok())
                .map(|s| s.trim().to_string())
        });
        return Some(Remote::Container(full, token));
    }
    if env("AWS_EC2_METADATA_DISABLED").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        return None;
    }
    Some(Remote::Imds)
}

fn parse_role_credentials(body: &Value) -> Option<Credentials> {
    let ak = body.get("AccessKeyId")?.as_str()?;
    let sk = body.get("SecretAccessKey")?.as_str()?;
    let token = body.get("Token").and_then(Value::as_str);
    let mut c = Credentials::new(ak, sk, token);
    c.expires_at_ms = body
        .get("Expiration")
        .and_then(Value::as_str)
        .and_then(|e| parse_iso_time(e).ok());
    Some(c)
}

async fn fetch_remote(remote: &Remote) -> Option<Credentials> {
    let client = crate::http::client();
    let t = Duration::from_secs(1);
    match remote {
        Remote::Container(url, auth) => {
            let mut req = client.get(url).timeout(t);
            if let Some(a) = auth {
                req = req.header("Authorization", a);
            }
            let body: Value = req.send().await.ok()?.json().await.ok()?;
            parse_role_credentials(&body)
        }
        Remote::Imds => {
            let base = "http://169.254.169.254/latest";
            let token = client
                .put(format!("{base}/api/token"))
                .header("X-aws-ec2-metadata-token-ttl-seconds", "21600")
                .timeout(t)
                .send()
                .await
                .ok()?
                .text()
                .await
                .ok()?;
            let roles = client
                .get(format!("{base}/meta-data/iam/security-credentials/"))
                .header("X-aws-ec2-metadata-token", &token)
                .timeout(t)
                .send()
                .await
                .ok()?
                .text()
                .await
                .ok()?;
            let role = roles.lines().next()?.trim().to_string();
            let body: Value = client
                .get(format!("{base}/meta-data/iam/security-credentials/{role}"))
                .header("X-aws-ec2-metadata-token", &token)
                .timeout(t)
                .send()
                .await
                .ok()?
                .json()
                .await
                .ok()?;
            parse_role_credentials(&body)
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl Signer {
    pub fn new(region: &str, credentials: Credentials) -> Signer {
        Signer {
            region: region.into(),
            chain: Chain::Static(credentials),
        }
    }

    /// The standard AWS chain (`Signer.from_auth`): static keys now; a container or instance
    /// role is asked at the first request (MissingSecret then if it has none).
    pub fn from_auth(auth: &AuthRef, environ: &HashMap<String, String>) -> Result<Signer> {
        let region = auth.region.clone().unwrap_or_default();
        if let Some(c) = static_credentials(environ) {
            return Ok(Signer::new(&region, c));
        }
        match remote_source(environ) {
            Some(r) => Ok(Signer {
                region,
                chain: Chain::Remote(r, Mutex::new(None)),
            }),
            None => Err(missing()),
        }
    }

    pub fn region(&self) -> &str {
        &self.region
    }

    async fn credentials(&self) -> Result<Credentials> {
        match &self.chain {
            Chain::Static(c) => Ok(c.clone()),
            Chain::Remote(r, cache) => {
                let mut held = cache.lock().await;
                let fresh = held
                    .as_ref()
                    .is_some_and(|c| c.expires_at_ms.is_none_or(|e| e - 5 * 60_000 > now_ms()));
                if !fresh {
                    *held = Some(fetch_remote(r).await.ok_or_else(missing)?);
                }
                Ok(held.clone().expect("credentials just fetched"))
            }
        }
    }

    /// `Signer.sign`: the SigV4 headers for this request, signed now.
    pub async fn sign(&self, req: &SignRequest<'_>) -> Result<Vec<(String, String)>> {
        let creds = self.credentials().await?;
        Ok(sign_with(&creds, &self.region, req, now_ms()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc_4231_case_2() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn canonical_parts_follow_botocore() {
        assert_eq!(
            canonical_path("/tn-access-*/_field_caps"),
            "/tn-access-%2A/_field_caps"
        );
        assert_eq!(canonical_path(""), "/");
        assert_eq!(canonical_path("/a//b/../c/"), "/a/c/");
        assert_eq!(host_from_url("http://ES.test:9200/x"), "es.test:9200");
        assert_eq!(host_from_url("https://es.test:443/x"), "es.test");
        assert_eq!(amz_date(1_700_000_040_000), "20231114T221400Z");
    }

    #[test]
    fn static_chain_reads_env_then_files() {
        let dir = std::env::temp_dir().join(format!("tn-sigv4-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let creds = dir.join("credentials");
        std::fs::write(
            &creds,
            "[default]\naws_access_key_id = AKF\naws_secret_access_key = SKF\n",
        )
        .unwrap();
        let mut env: HashMap<String, String> = [
            (
                "AWS_SHARED_CREDENTIALS_FILE".to_string(),
                creds.display().to_string(),
            ),
            (
                "AWS_CONFIG_FILE".to_string(),
                "/nonexistent/config".to_string(),
            ),
        ]
        .into();
        assert_eq!(static_credentials(&env).unwrap().access_key, "AKF");
        env.insert("AWS_ACCESS_KEY_ID".into(), "AKE".into());
        env.insert("AWS_SECRET_ACCESS_KEY".into(), "SKE".into());
        assert_eq!(static_credentials(&env).unwrap().access_key, "AKE");
        env.clear();
        env.insert(
            "AWS_SHARED_CREDENTIALS_FILE".into(),
            "/nonexistent/c".into(),
        );
        env.insert("AWS_CONFIG_FILE".into(), "/nonexistent/config".into());
        env.insert("AWS_EC2_METADATA_DISABLED".into(), "true".into());
        let auth = AuthRef {
            env: None,
            file: None,
            scheme: "sigv4".into(),
            region: Some("us-east-1".into()),
        };
        let err = Signer::from_auth(&auth, &env).err().unwrap();
        assert_eq!(err.kind, ErrorKind::MissingSecret);
        assert!(err.message.contains("no AWS credentials"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
