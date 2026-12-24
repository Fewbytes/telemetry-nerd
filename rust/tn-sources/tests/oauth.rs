//! TokenProvider, the token file and the PKCE login (port of tests/unit/test_oauth.py and
//! test_oauth_listener.py) against a local fake IdP.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use sha2::{Digest, Sha256};
use tn_sources::TokenSource;
use tn_sources::oauth::{
    CallbackListener, TokenProvider, TokenState, generate_pkce, generate_state, issuer_key,
    load_token, oauth_login, save_token, token_path,
};
use tn_sources::spec::OAuthRef;

use common::{Handler, Seen, query_pairs, start};

const SOURCE_URL: &str = "https://prom.example.com";

fn tmp(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!(
        "tn-oauth-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn oauth_ref(token_url: &str) -> OAuthRef {
    OAuthRef {
        authorize_url: "https://idp.example.com/authorize".into(),
        token_url: token_url.into(),
        client_id: "tn-client".into(),
        client_secret_env: None,
        scopes: vec!["offline_access".into(), "metrics.read".into()],
        flow: "authorization_code".into(),
    }
}

fn now_s() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

type Forms = Arc<Mutex<Vec<HashMap<String, String>>>>;

/// A fake IdP: records each form posted and answers with `respond(form)`.
async fn idp(
    respond: impl Fn(&HashMap<String, String>) -> (u16, String) + Send + Sync + 'static,
) -> (String, Forms) {
    let forms: Forms = Arc::new(Mutex::new(vec![]));
    let f = forms.clone();
    let handler: Handler = Arc::new(move |s: &Seen| {
        let form: HashMap<String, String> = query_pairs(Some(&s.body)).into_iter().collect();
        f.lock().unwrap().push(form.clone());
        respond(&form)
    });
    let (base, _) = start(handler).await;
    (format!("{base}/token"), forms)
}

fn tokens(access: &str, refresh: Option<&str>) -> (u16, String) {
    let mut body = serde_json::json!({"access_token": access, "expires_in": 3600});
    if let Some(r) = refresh {
        body["refresh_token"] = r.into();
    }
    (200, body.to_string())
}

fn provider(oauth: &OAuthRef, dir: &std::path::Path) -> TokenProvider {
    TokenProvider::new(oauth, "sso", SOURCE_URL, dir, HashMap::new())
}

fn seed(p: &TokenProvider, oauth: &OAuthRef, expires_in_s: f64) {
    let state = TokenState {
        access_token: "AT0".into(),
        refresh_token: Some("RT0".into()),
        expires_at: now_s() + expires_in_s,
        issuer_key: issuer_key(oauth, SOURCE_URL),
    };
    save_token(p.path(), &state).unwrap();
}

#[test]
fn pkce_challenge_is_sha256_of_the_verifier_and_random() {
    let (verifier, challenge) = generate_pkce();
    assert!(verifier.len() >= 43);
    let want = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    assert_eq!(challenge, want);
    assert_ne!(generate_pkce().0, generate_pkce().0);
    assert_ne!(generate_state(), generate_state());
}

#[test]
fn token_file_is_pythons_and_private() {
    let dir = tmp("file");
    let path = token_path(&dir, "sso");
    assert_eq!(path, dir.join("oauth-tokens").join("sso.json"));
    assert!(path.parent().unwrap().is_dir());
    assert_eq!(load_token(&path), None);
    let state = TokenState {
        access_token: "a".into(),
        refresh_token: Some("r".into()),
        expires_at: 123.0,
        issuer_key: "k".into(),
    };
    save_token(&path, &state).unwrap();
    // json.dumps(asdict(state)): what the Python daemon writes and reads
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        r#"{"access_token": "a", "refresh_token": "r", "expires_at": 123.0, "issuer_key": "k"}"#
    );
    assert_eq!(load_token(&path), Some(state));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    // a file Python wrote with an int expiry and no refresh token
    std::fs::write(
        &path,
        r#"{"access_token": "a", "refresh_token": null, "expires_at": 5, "issuer_key": "k"}"#,
    )
    .unwrap();
    assert_eq!(load_token(&path).unwrap().expires_at, 5.0);
    std::fs::write(&path, "not json").unwrap();
    assert_eq!(load_token(&path), None);
    std::fs::write(&path, r#"{"access_token": "a"}"#).unwrap();
    assert_eq!(load_token(&path), None);
}

#[test]
fn login_url_carries_pkce_and_state() {
    let dir = tmp("url");
    let p = provider(&oauth_ref("https://idp.example.com/token"), &dir);
    let (url, state, verifier) = p.login_url("http://localhost:1234/callback");
    let (base, query) = url.split_once('?').unwrap();
    assert_eq!(base, "https://idp.example.com/authorize");
    let q: HashMap<String, String> = query_pairs(Some(query)).into_iter().collect();
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["client_id"], "tn-client");
    assert_eq!(q["redirect_uri"], "http://localhost:1234/callback");
    assert_eq!(q["scope"], "offline_access metrics.read");
    assert_eq!(q["state"], state);
    assert_eq!(q["code_challenge_method"], "S256");
    assert!(q["code_challenge"].len() >= 43 && verifier.len() >= 43);
    assert!(query.contains("redirect_uri=http%3A%2F%2Flocalhost%3A1234%2Fcallback"));
    assert!(query.contains("scope=offline_access+metrics.read"));
}

#[tokio::test]
async fn complete_login_exchanges_the_code_and_persists_the_token() {
    let (token_url, forms) = idp(|_| tokens("AT1", Some("RT1"))).await;
    let dir = tmp("login");
    let oauth = oauth_ref(&token_url);
    let p = provider(&oauth, &dir);
    p.complete_login("code123", "verifier123", "http://localhost:1234/callback")
        .await
        .unwrap();
    let f = forms.lock().unwrap()[0].clone();
    assert_eq!(f["grant_type"], "authorization_code");
    assert_eq!(f["code"], "code123");
    assert_eq!(f["code_verifier"], "verifier123");
    assert_eq!(f["redirect_uri"], "http://localhost:1234/callback");
    assert_eq!(f["client_id"], "tn-client");
    assert!(!f.contains_key("client_secret"));
    let s = load_token(p.path()).unwrap();
    assert_eq!(
        (s.access_token.as_str(), s.refresh_token.as_deref()),
        ("AT1", Some("RT1"))
    );
    assert!((s.expires_at - (now_s() + 3600.0)).abs() < 5.0);
    assert_eq!(s.issuer_key, issuer_key(&oauth, SOURCE_URL));
}

#[tokio::test]
async fn complete_login_sends_the_client_secret_when_configured() {
    let (token_url, forms) = idp(|_| tokens("AT1", Some("RT1"))).await;
    let dir = tmp("secret");
    let oauth = OAuthRef {
        client_secret_env: Some("IDP_SECRET".into()),
        ..oauth_ref(&token_url)
    };
    let env: HashMap<String, String> = [("IDP_SECRET".to_string(), "s3cr3t".to_string())].into();
    let p = TokenProvider::new(&oauth, "sso", SOURCE_URL, &dir, env);
    p.complete_login("c", "v", "http://localhost:1/callback")
        .await
        .unwrap();
    assert_eq!(forms.lock().unwrap()[0]["client_secret"], "s3cr3t");
}

#[tokio::test]
async fn exchange_failures_are_missing_secret() {
    let dir = tmp("fail");
    let (token_url, _) = idp(|_| (400, r#"{"error": "invalid_grant"}"#.into())).await;
    let e = provider(&oauth_ref(&token_url), &dir)
        .complete_login("c", "v", "http://x/callback")
        .await
        .unwrap_err();
    assert_eq!(
        (e.class_name(), e.message.as_str()),
        ("MissingSecret", "OAuth token exchange failed: HTTP 400")
    );
    assert_eq!(
        e.hint.as_deref(),
        Some("re-run source_connect to log in again")
    );
    let cc = OAuthRef {
        flow: "client_credentials".into(),
        client_secret_env: Some("S".into()),
        ..oauth_ref(&token_url)
    };
    let env: HashMap<String, String> = [("S".to_string(), "x".to_string())].into();
    let e = TokenProvider::new(&cc, "sso", SOURCE_URL, &dir, env)
        .client_credentials_login()
        .await
        .unwrap_err();
    assert!(e.hint.unwrap().contains("client_credentials enabled"));
    let (token_url, _) = idp(|_| tokens("AT1", None)).await;
    let e = provider(&oauth_ref(&token_url), &dir)
        .complete_login("c", "v", "http://x/callback")
        .await
        .unwrap_err();
    assert_eq!(
        e.message,
        "OAuth token endpoint did not return a refresh_token"
    );
    let (token_url, _) = idp(|_| (200, "{}".into())).await;
    let e = provider(&oauth_ref(&token_url), &dir)
        .complete_login("c", "v", "http://x/callback")
        .await
        .unwrap_err();
    assert_eq!(
        e.message,
        "OAuth token endpoint returned a malformed response"
    );
}

#[tokio::test]
async fn client_credentials_login_posts_its_grant_and_needs_the_secret() {
    let (token_url, forms) = idp(|_| tokens("AT1", None)).await;
    let dir = tmp("cc");
    let cc = OAuthRef {
        flow: "client_credentials".into(),
        client_secret_env: Some("IDP_SECRET".into()),
        ..oauth_ref(&token_url)
    };
    let e = TokenProvider::new(&cc, "sso", SOURCE_URL, &dir, HashMap::new())
        .client_credentials_login()
        .await
        .unwrap_err();
    assert_eq!(
        e.message,
        "client_secret_env 'IDP_SECRET' is unset or empty"
    );
    let env: HashMap<String, String> = [("IDP_SECRET".to_string(), "s3cret".to_string())].into();
    let p = TokenProvider::new(&cc, "sso", SOURCE_URL, &dir, env);
    p.client_credentials_login().await.unwrap();
    let f = forms.lock().unwrap()[0].clone();
    assert_eq!(f["grant_type"], "client_credentials");
    assert_eq!(f["client_secret"], "s3cret");
    assert!(!f.contains_key("code") && !f.contains_key("redirect_uri"));
    let s = p.load_current().unwrap();
    assert_eq!(
        (s.access_token.as_str(), s.refresh_token.as_deref()),
        ("AT1", None)
    );
    // a refresh re-posts the same grant (no refresh token)
    let mut expired = s.clone();
    expired.expires_at = now_s() - 10.0;
    save_token(p.path(), &expired).unwrap();
    p.headers().await.unwrap();
    let f = forms.lock().unwrap()[1].clone();
    assert_eq!(f["grant_type"], "client_credentials");
    assert!(!f.contains_key("refresh_token"));
}

#[tokio::test]
async fn headers_use_the_stored_token_and_refresh_near_expiry() {
    let (token_url, forms) = idp(|_| tokens("AT1", Some("RT1"))).await;
    let dir = tmp("headers");
    let oauth = oauth_ref(&token_url);
    let p = provider(&oauth, &dir);
    let e = p.headers().await.unwrap_err();
    assert_eq!(
        (e.class_name(), e.message.as_str()),
        ("MissingSecret", "source has no OAuth login yet")
    );
    seed(&p, &oauth, 3600.0);
    assert_eq!(
        p.headers().await.unwrap(),
        vec![("Authorization".to_string(), "Bearer AT0".to_string())]
    );
    seed(&p, &oauth, 30.0);
    assert_eq!(p.headers().await.unwrap()[0].1, "Bearer AT1");
    let f = forms.lock().unwrap()[0].clone();
    assert_eq!(
        (f["grant_type"].as_str(), f["refresh_token"].as_str()),
        ("refresh_token", "RT0")
    );
}

#[tokio::test]
async fn on_401_refreshes_and_reports_whether_it_could() {
    let (token_url, _) = idp(|_| tokens("AT1", Some("RT1"))).await;
    let dir = tmp("401");
    let oauth = oauth_ref(&token_url);
    let p = provider(&oauth, &dir);
    assert!(!p.on_401("AT0").await);
    seed(&p, &oauth, 3600.0);
    assert!(p.on_401("AT0").await);
    assert_eq!(p.headers().await.unwrap()[0].1, "Bearer AT1");
}

#[tokio::test]
async fn a_rejected_refresh_deletes_the_token_but_a_transient_failure_keeps_it() {
    let dir = tmp("rejected");
    let (token_url, _) = idp(|_| (400, "{}".into())).await;
    let oauth = oauth_ref(&token_url);
    let p = provider(&oauth, &dir);
    seed(&p, &oauth, 10.0);
    let e = p.headers().await.unwrap_err();
    assert_eq!(e.message, "OAuth token exchange failed: HTTP 400");
    assert_eq!(load_token(p.path()), None);
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let (token_url, _) = idp(move |_| {
        if c.fetch_add(1, Ordering::SeqCst) == 0 {
            (503, "{}".into())
        } else {
            tokens("AT1", Some("RT1"))
        }
    })
    .await;
    let oauth = oauth_ref(&token_url);
    let p = provider(&oauth, &dir);
    seed(&p, &oauth, 10.0);
    let e = p.headers().await.unwrap_err();
    assert!(e.message.contains("HTTP 503"));
    assert!(load_token(p.path()).is_some()); // the token survives a transient IdP outage
    assert_eq!(p.headers().await.unwrap()[0].1, "Bearer AT1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_refreshes_hit_the_token_endpoint_once() {
    let (token_url, forms) = idp(|_| tokens("AT1", Some("RT1"))).await;
    let dir = tmp("concurrent");
    let oauth = oauth_ref(&token_url);
    let p = Arc::new(provider(&oauth, &dir));
    seed(&p, &oauth, 30.0);
    let tasks: Vec<_> = (0..5)
        .map(|_| {
            let p = p.clone();
            tokio::spawn(async move { p.headers().await.unwrap() })
        })
        .collect();
    for t in tasks {
        assert_eq!(t.await.unwrap()[0].1, "Bearer AT1");
    }
    assert_eq!(forms.lock().unwrap().len(), 1);
    // two providers on the same file share the lock: staggered 401s refresh once
    let (token_url, forms) = idp(|_| tokens("AT1", Some("RT1"))).await;
    let dir = tmp("staggered");
    let oauth = oauth_ref(&token_url);
    let (a, b) = (
        Arc::new(provider(&oauth, &dir)),
        Arc::new(provider(&oauth, &dir)),
    );
    seed(&a, &oauth, 3600.0);
    let ta = tokio::spawn({
        let a = a.clone();
        async move { a.on_401("AT0").await }
    });
    let tb = tokio::spawn({
        let b = b.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            b.on_401("AT0").await
        }
    });
    assert!(ta.await.unwrap() && tb.await.unwrap());
    assert_eq!(forms.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_token_of_another_issuer_or_flow_is_absent() {
    let dir = tmp("issuer");
    let oauth = oauth_ref("https://idp.example.com/token");
    let p = provider(&oauth, &dir);
    let mut s = TokenState {
        access_token: "AT0".into(),
        refresh_token: Some("RT0".into()),
        expires_at: now_s() + 3600.0,
        issuer_key: "a-different-issuer-key".into(),
    };
    save_token(p.path(), &s).unwrap();
    assert_eq!(p.load_current(), None);
    assert!(
        p.headers()
            .await
            .unwrap_err()
            .message
            .contains("no OAuth login")
    );
    let cc = OAuthRef {
        flow: "client_credentials".into(),
        client_secret_env: Some("IDP_SECRET".into()),
        ..oauth.clone()
    };
    assert_ne!(issuer_key(&oauth, SOURCE_URL), issuer_key(&cc, SOURCE_URL));
    assert_eq!(
        issuer_key(&cc, SOURCE_URL),
        format!("https://idp.example.com/token|tn-client|{SOURCE_URL}|client_credentials")
    );
    let pc = provider(&cc, &dir);
    s.issuer_key = issuer_key(&oauth, SOURCE_URL);
    save_token(pc.path(), &s).unwrap();
    assert_eq!(pc.load_current(), None);
    s.issuer_key = issuer_key(&cc, SOURCE_URL);
    save_token(pc.path(), &s).unwrap();
    assert!(pc.load_current().is_some());
}

async fn fire(url: String) -> reqwest::Response {
    tn_sources::http::client().get(url).send().await.unwrap()
}

#[tokio::test]
async fn the_listener_captures_one_callback() {
    let listener = CallbackListener::new().await.unwrap();
    let uri = listener.redirect_uri();
    assert!(uri.starts_with("http://127.0.0.1:") && uri.ends_with("/callback"));
    let task = tokio::spawn(fire(format!("{uri}?code=abc&state=xyz")));
    assert_eq!(
        listener.wait_for_code(5.0).await.unwrap(),
        ("abc".to_string(), "xyz".to_string())
    );
    let resp = task.await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert!(
        resp.text()
            .await
            .unwrap()
            .to_lowercase()
            .contains("close this window")
    );
    let quiet = CallbackListener::new().await.unwrap();
    let e = quiet.wait_for_code(0.2).await.unwrap_err();
    assert_eq!(e.class_name(), "OAuthLoginTimeout");
    assert_eq!(e.message, "no OAuth callback received within 0.2s");
    let partial = CallbackListener::new().await.unwrap();
    tokio::spawn(fire(format!("{}?code=abc", partial.redirect_uri())));
    let e = partial.wait_for_code(5.0).await.unwrap_err();
    assert_eq!(
        (e.class_name(), e.message.as_str()),
        (
            "OAuthLoginFailed",
            "OAuth callback was missing code or state"
        )
    );
}

#[tokio::test]
async fn oauth_login_completes_against_a_fake_idp_and_callback() {
    let (token_url, _) = idp(|_| tokens("AT0", Some("RT0"))).await;
    let dir = tmp("flow");
    let oauth = oauth_ref(&token_url);
    let listener = Arc::new(CallbackListener::new().await.unwrap());
    let login = oauth_login(
        &oauth,
        "sso",
        SOURCE_URL,
        &dir,
        listener.clone(),
        None,
        300.0,
    );
    let q: HashMap<String, String> = query_pairs(login.url().split_once('?').map(|(_, q)| q))
        .into_iter()
        .collect();
    let task = tokio::spawn(fire(format!(
        "{}?code=code123&state={}",
        listener.redirect_uri(),
        q["state"]
    )));
    login.complete().await.unwrap();
    task.await.unwrap();
    assert_eq!(
        provider(&oauth, &dir).headers().await.unwrap()[0].1,
        "Bearer AT0"
    );
    // a mismatched state is refused
    let listener = Arc::new(CallbackListener::new().await.unwrap());
    let login = oauth_login(
        &oauth,
        "sso2",
        SOURCE_URL,
        &dir,
        listener.clone(),
        None,
        300.0,
    );
    tokio::spawn(fire(format!(
        "{}?code=c&state=wrong",
        listener.redirect_uri()
    )));
    let e = login.complete().await.unwrap_err();
    assert_eq!(e.class_name(), "OAuthLoginFailed");
    assert!(e.message.contains("did not match"));
    // a timeout names the login URL
    let listener = Arc::new(CallbackListener::new().await.unwrap());
    let login = oauth_login(&oauth, "sso3", SOURCE_URL, &dir, listener, None, 0.05);
    let e = login.complete().await.unwrap_err();
    assert_eq!(e.class_name(), "OAuthLoginTimeout");
    assert!(e.message.contains(login.url()), "{}", e.message);
    assert!(e.message.starts_with(
        "no OAuth callback received within 0.05s; if the browser did not open, log in at "
    ));
}
