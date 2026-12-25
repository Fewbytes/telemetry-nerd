//! The part of `telemetry_nerd.config.Settings.from_env` the bridge and the hooks need: where the
//! data dir is, which URL the daemon is expected at, and what a spawned daemon is told. Same
//! environment variables, defaults and validation errors as the Python (a value Python rejects
//! with `ValueError` is rejected here too, so both fail on the same environments).

use std::path::PathBuf;

pub const DEFAULT_ALLOWED_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// As `str(settings.data_dir)` prints it (pathlib-normalized).
    pub data_dir: String,
    pub source_url: String,
    pub source_flavor: String,
    pub host: String,
    /// As `str(int(TN_PORT))` prints it.
    pub port: String,
    pub allowed_hosts: Vec<String>,
    pub public_url: Option<String>,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// `env` when set and non-empty (Python's `os.environ.get(name)` used as a truth value).
fn env_truthy(name: &str) -> Option<String> {
    env(name).filter(|v| !v.is_empty())
}

/// `str(pathlib.PurePosixPath(s))`: repeated slashes collapse (a leading `//` stays), `.`
/// components drop, a trailing slash goes, and an empty path is `.`.
pub fn py_path(s: &str) -> String {
    let lead = if s.starts_with("//") && !s.starts_with("///") {
        "//"
    } else if s.starts_with('/') {
        "/"
    } else {
        ""
    };
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    let joined = parts.join("/");
    match (lead, joined.is_empty()) {
        ("", true) => ".".to_string(),
        (l, _) => format!("{l}{joined}"),
    }
}

/// `repr()` of a str, for error messages that quote a value (`... got '7o7o'`).
pub fn py_repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `TN_DAEMON=rust`: the Rust daemon (`telemetry-nerd serve` of this binary) instead of the
/// Python one. Opt-in while the port is incomplete; it keeps its own data dir and default port
/// so it never opens (or migrates) a Python daemon's data.
pub fn rust_daemon() -> bool {
    env("TN_DAEMON").is_some_and(|v| v.trim().eq_ignore_ascii_case("rust"))
}

/// The Rust daemon's default port (beside a Python daemon on 7070).
pub const RUST_DEFAULT_PORT: &str = "7171";

pub fn default_data_dir() -> String {
    if let Some(d) = env_truthy("TN_DATA_DIR") {
        return py_path(&d);
    }
    let name = if rust_daemon() {
        "telemetry-nerd-rust"
    } else {
        "telemetry-nerd"
    };
    if let Some(x) = env_truthy("XDG_DATA_HOME") {
        return py_path(&format!("{x}/{name}"));
    }
    let home = env("HOME").unwrap_or_else(|| "/".to_string());
    py_path(&format!("{home}/.local/share/{name}"))
}

/// `float(raw)` as `_env_num` uses it: surrounding whitespace allowed, `inf`/`nan` accepted.
fn py_float(raw: &str) -> Option<f64> {
    let t = raw.trim();
    if t.contains('_') {
        // Python allows digit-group underscores ("1_000"); drop them where Python would
        let ok = !t.starts_with('_') && !t.ends_with('_') && !t.contains("__");
        return if ok { t.replace('_', "").parse().ok() } else { None };
    }
    t.parse().ok()
}

fn env_num(name: &str, integral: bool) -> Result<(), String> {
    let Some(raw) = env(name).filter(|r| !r.is_empty()) else {
        return Ok(());
    };
    match py_float(&raw) {
        None => Err(format!("{name} must be a number, got {}", py_repr_str(&raw))),
        // int(float('inf')) / int(float('nan')) raise in Python
        Some(v) if integral && v.is_nan() => Err("cannot convert float NaN to integer".into()),
        Some(v) if integral && v.is_infinite() => Err("cannot convert float infinity to integer".into()),
        Some(_) => Ok(()),
    }
}

fn env_switch(name: &str, off: &[&str], on: &[&str]) -> Result<(), String> {
    let raw = env(name).unwrap_or_default().trim().to_lowercase();
    if off.contains(&raw.as_str()) || on.contains(&raw.as_str()) {
        Ok(())
    } else {
        Err(format!("{name} must be on or off, got {}", py_repr_str(&raw)))
    }
}

/// `TN_COMPUTE`: on, off, or the compute command line (spec 5.2), whose program must exist.
fn compute_switch() -> Result<(), String> {
    let raw = env("TN_COMPUTE").unwrap_or_default().trim().to_string();
    let low = raw.to_lowercase();
    if ["off", "0", "false", "no", "", "on", "1", "true", "yes"].contains(&low.as_str()) {
        return Ok(());
    }
    let first = first_word(&raw);
    let found = if first.contains('/') {
        std::path::Path::new(&first).is_file()
    } else {
        std::path::Path::new(&first).is_file()
            || std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(&first).is_file()))
    };
    if found {
        Ok(())
    } else {
        Err(format!(
            "TN_COMPUTE must be on, off or the compute command line, got {} ({first} is not found)",
            py_repr_str(&raw)
        ))
    }
}

/// `shlex.split(raw)[0]`, for the quoting a command line uses (quotes, backslashes).
fn first_word(raw: &str) -> String {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut chars = raw.trim_start().chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, c) if c.is_whitespace() => break,
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None | Some('"'), '\\') => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            (_, c) => out.push(c),
        }
    }
    out
}

/// `int(raw)`: surrounding whitespace, a sign, leading zeros and digit underscores allowed.
fn py_int(raw: &str) -> Option<i64> {
    let t = raw.trim();
    let body = t.trim_start_matches(['+', '-']);
    if body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    t.replace('_', "").parse().ok()
}

impl Settings {
    /// `Settings.from_env()`; `Err` carries the message of the `ValueError` Python raises.
    pub fn from_env() -> Result<Settings, String> {
        let mut allowed_hosts: Vec<String> = DEFAULT_ALLOWED_HOSTS.iter().map(|s| s.to_string()).collect();
        if let Some(extra) = env_truthy("TN_ALLOWED_HOSTS") {
            allowed_hosts.extend(
                extra
                    .split(',')
                    .map(str::trim)
                    .filter(|h| !h.is_empty())
                    .map(String::from),
            );
        }
        env_num("TN_KERNEL_IDLE_TIMEOUT_S", false)?;
        env_num("TN_KERNEL_RUN_TIMEOUT_S", false)?;
        env_num("TN_KERNEL_MEMORY_LIMIT_MB", true)?;
        env_num("TN_KERNEL_MAX_LIVE", true)?;
        env_switch(
            "TN_CATALOG",
            &["0", "off", "false", "no"],
            &["", "1", "on", "true", "yes"],
        )?;
        compute_switch()?;
        let public_url = env_truthy("TN_PUBLIC_URL").map(|p| p.trim_end_matches('/').to_string());
        let port = match env("TN_PORT") {
            None if rust_daemon() => RUST_DEFAULT_PORT.to_string(),
            None => "7070".to_string(),
            Some(raw) => py_int(&raw)
                .ok_or_else(|| format!("TN_PORT must be an integer, got {}", py_repr_str(&raw)))?
                .to_string(),
        };
        Ok(Settings {
            data_dir: default_data_dir(),
            source_url: env("TN_SOURCE_URL").unwrap_or_else(|| "http://127.0.0.1:8428".into()),
            source_flavor: env("TN_SOURCE_FLAVOR").unwrap_or_else(|| "victoriametrics".into()),
            host: env("TN_HOST").unwrap_or_else(|| "127.0.0.1".into()),
            port,
            allowed_hosts,
            public_url,
        })
    }

    pub fn data_path(&self) -> PathBuf {
        PathBuf::from(&self.data_dir)
    }

    /// `Settings.ui_url` (= `daemon_url`): the public URL when fronted, else host and port, with
    /// a wildcard bind advertised as loopback.
    pub fn daemon_url(&self) -> String {
        if let Some(p) = &self.public_url {
            return p.clone();
        }
        let host = match self.host.as_str() {
            "0.0.0.0" => "127.0.0.1",
            "::" => "[::1]",
            h => h,
        };
        format!("http://{host}:{}", self.port)
    }

    /// The `--allowed-host=` flags `ensure_daemon` passes to a spawned daemon.
    pub fn extra_allowed_hosts(&self) -> impl Iterator<Item = &String> {
        self.allowed_hosts
            .iter()
            .filter(|h| !DEFAULT_ALLOWED_HOSTS.contains(&h.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compute_command_names_its_program_first() {
        assert_eq!(first_word("uv run telemetry-nerd-compute"), "uv");
        assert_eq!(first_word("  '/opt/my tools/tn' serve"), "/opt/my tools/tn");
        assert_eq!(first_word(r#"/a\ b c"#), "/a b");
    }

    #[test]
    fn paths_normalize_like_pathlib() {
        assert_eq!(py_path("/a//b/./c/"), "/a/b/c");
        assert_eq!(py_path("//a"), "//a");
        assert_eq!(py_path("///a"), "/a");
        assert_eq!(py_path("./x"), "x");
        assert_eq!(py_path("."), ".");
        assert_eq!(py_path(""), ".");
        assert_eq!(py_path("rel/dir/"), "rel/dir");
    }

    #[test]
    fn ints_and_floats_parse_like_python() {
        assert_eq!(py_int(" +07070 "), Some(7070));
        assert_eq!(py_int("7_070"), Some(7070));
        assert_eq!(py_int("7__070"), None);
        assert_eq!(py_int(""), None);
        assert_eq!(py_int("70.0"), None);
        assert_eq!(py_float(" 1e3 "), Some(1000.0));
        assert!(py_float("inf").unwrap().is_infinite());
        assert_eq!(py_float("x"), None);
    }

    #[test]
    fn repr_quotes_like_python() {
        assert_eq!(py_repr_str("abc"), "'abc'");
        assert_eq!(py_repr_str("it's"), "\"it's\"");
        assert_eq!(py_repr_str("a\nb"), "'a\\nb'");
    }

    #[test]
    fn daemon_url_maps_wildcards_and_prefers_public() {
        let mut s = Settings {
            data_dir: ".".into(),
            source_url: String::new(),
            source_flavor: String::new(),
            host: "0.0.0.0".into(),
            port: "7071".into(),
            allowed_hosts: vec![],
            public_url: None,
        };
        assert_eq!(s.daemon_url(), "http://127.0.0.1:7071");
        s.host = "::".into();
        assert_eq!(s.daemon_url(), "http://[::1]:7071");
        s.public_url = Some("http://front:1".into());
        assert_eq!(s.daemon_url(), "http://front:1");
    }
}
