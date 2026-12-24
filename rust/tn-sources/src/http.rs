//! The HTTP client every adapter shares: reqwest over rustls (the platform's roots).

use std::sync::OnceLock;

static VERSION: OnceLock<String> = OnceLock::new();

/// Set the version the user agent names (the daemon calls it once at startup).
pub fn set_version(version: &str) {
    let _ = VERSION.set(version.to_string());
}

/// `telemetry-nerd/<version> (+https://github.com/Fewbytes/telemtry-nerd)` (the URL's typo is the
/// Python daemon's, kept so both send the same agent).
pub fn user_agent() -> String {
    let ver = VERSION.get().map_or("dev", String::as_str);
    format!("telemetry-nerd/{ver} (+https://github.com/Fewbytes/telemtry-nerd)")
}

/// One client per process (connection pool shared by every source; per-request timeouts).
pub fn client() -> reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .build()
            .expect("the HTTP client builds (rustls, platform roots)")
    })
    .clone()
}
