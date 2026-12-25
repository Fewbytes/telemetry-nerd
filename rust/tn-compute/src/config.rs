//! What the pool runs and with which limits (spec 2.2, 2.3, 5.2): read from the environment the
//! way the Python daemon reads it (`PoolConfig.from_env`), plus where to look for the worker.

use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(120);
pub const DEFAULT_IDLE: Duration = Duration::from_secs(15 * 60);
pub const DEFAULT_MEMORY_MB: u64 = 4096;
/// tools with a longer deadline (binding_verdict, check_littles_law)
pub const LONG_DEADLINE: Duration = Duration::from_secs(600);
pub const EXECUTABLE: &str = "telemetry-nerd-compute";

/// Where the worker comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// `TN_COMPUTE` as a command line (split like a shell)
    Fixed(Vec<String>),
    /// look for `telemetry-nerd-compute` on every probe (spec 5.2): an install Claude just ran is
    /// found by the next call without a restart
    Search,
}

#[derive(Clone, Debug)]
pub struct PoolConfig {
    pub command: Command,
    pub enabled: bool,
    /// `TN_COMPUTE_ATTACH=unix:PATH`: a worker started by hand (`serve --listen`)
    pub attach: Option<String>,
    pub workers: usize,
    pub memory_mb: u64,
    pub threads: usize,
    pub idle: Duration,
    pub deadline: Duration,
    pub startup: Duration,
    pub log_path: PathBuf,
    /// delegate a cgroup v2 memory cap (moves the daemon into a `daemon` leaf: the real daemon)
    pub cgroup: bool,
    /// the daemon's version: a release pins the worker's exactly (spec 2.5)
    pub version: String,
    /// the source checkout (`TN_USE_SOURCE=1`: `uv run --directory <root> telemetry-nerd-compute`)
    pub source_root: Option<PathBuf>,
    pub extra_env: Vec<(String, String)>,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn env_secs(name: &str, default: Duration) -> Duration {
    env(name)
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map_or(default, Duration::from_secs_f64)
}

/// `TN_COMPUTE_MEM`: MiB, or with a k/m/g suffix.
pub fn memory_mb(raw: &str) -> u64 {
    let raw = raw.trim().to_lowercase();
    if raw.is_empty() {
        return DEFAULT_MEMORY_MB;
    }
    let (num, mult) = match raw.chars().last() {
        Some('g') => (&raw[..raw.len() - 1], 1024.0),
        Some('m') => (&raw[..raw.len() - 1], 1.0),
        Some('k') => (&raw[..raw.len() - 1], 1.0 / 1024.0),
        _ => (raw.as_str(), 1.0),
    };
    num.trim()
        .parse::<f64>()
        .map_or(DEFAULT_MEMORY_MB, |n| (n * mult) as u64)
}

/// A command line split as `shlex.split` does for the forms people write (quotes, backslashes).
pub fn split_command(raw: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut have = false;
    let mut chars = raw.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => match chars.next() {
                Some(n @ ('"' | '\\' | '$' | '`')) => cur.push(n),
                Some(n) => {
                    cur.push('\\');
                    cur.push(n);
                }
                None => cur.push('\\'),
            },
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                have = true;
            }
            (None, '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
                have = true;
            }
            (None, c) if c.is_whitespace() => {
                if have || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if have || !cur.is_empty() {
        out.push(cur);
    }
    out
}

impl PoolConfig {
    pub fn from_env(log_path: PathBuf, version: &str, cgroup: bool) -> PoolConfig {
        let raw = env("TN_COMPUTE").unwrap_or_default();
        let low = raw.to_lowercase();
        let (enabled, command) = if ["off", "0", "false", "no"].contains(&low.as_str()) {
            (false, Command::Search)
        } else if raw.is_empty() || ["on", "1", "true", "yes"].contains(&low.as_str()) {
            (true, Command::Search)
        } else {
            (true, Command::Fixed(split_command(&raw)))
        };
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        let workers = env("TN_COMPUTE_WORKERS")
            .and_then(|v| v.parse::<f64>().ok())
            .map_or((cpus / 2).clamp(1, 2), |n| n as usize)
            .max(1);
        let source_root = (env("TN_USE_SOURCE").as_deref() == Some("1"))
            .then(|| {
                env("TN_SOURCE_ROOT")
                    .map(PathBuf::from)
                    .or_else(source_checkout)
            })
            .flatten();
        PoolConfig {
            command,
            enabled,
            attach: env("TN_COMPUTE_ATTACH"),
            workers,
            memory_mb: memory_mb(&env("TN_COMPUTE_MEM").unwrap_or_default()),
            threads: env("TN_COMPUTE_THREADS")
                .and_then(|v| v.parse::<f64>().ok())
                .map_or(1, |n| n as usize)
                .max(1),
            idle: env_secs("TN_COMPUTE_IDLE", DEFAULT_IDLE),
            deadline: env_secs("TN_COMPUTE_DEADLINE", DEFAULT_DEADLINE),
            startup: Duration::from_secs(60),
            log_path,
            cgroup,
            version: version.to_string(),
            source_root,
            extra_env: vec![],
        }
    }

    /// A config for tests and tools: one fixed command, no cgroup.
    pub fn fixed(argv: Vec<String>, log_path: PathBuf, version: &str) -> PoolConfig {
        PoolConfig {
            command: Command::Fixed(argv),
            enabled: true,
            attach: None,
            workers: 2,
            memory_mb: DEFAULT_MEMORY_MB,
            threads: 1,
            idle: DEFAULT_IDLE,
            deadline: DEFAULT_DEADLINE,
            startup: Duration::from_secs(60),
            log_path,
            cgroup: false,
            version: version.to_string(),
            source_root: None,
            extra_env: vec![],
        }
    }

    /// The worker command without `serve` (spec 5.2, in order): `TN_COMPUTE`; on `PATH`;
    /// `$UV_TOOL_BIN_DIR` or `~/.local/bin` (uv's tool bin, often missing from the `PATH` Claude
    /// Code starts with); a source checkout with `TN_USE_SOURCE=1`. None: not installed.
    pub fn resolve(&self) -> Option<Vec<String>> {
        match &self.command {
            Command::Fixed(argv) if !argv.is_empty() => Some(argv.clone()),
            Command::Fixed(_) => None,
            Command::Search => {
                if let Some(p) = on_path(EXECUTABLE) {
                    return Some(vec![p.to_string_lossy().into_owned()]);
                }
                let mut dirs = vec![];
                if let Some(d) = env("UV_TOOL_BIN_DIR") {
                    dirs.push(PathBuf::from(d));
                }
                if let Some(h) = env("HOME") {
                    dirs.push(Path::new(&h).join(".local/bin"));
                }
                for d in dirs {
                    let p = d.join(EXECUTABLE);
                    if is_executable(&p) {
                        return Some(vec![p.to_string_lossy().into_owned()]);
                    }
                }
                let root = self.source_root.as_ref()?;
                let uv = on_path("uv")?;
                Some(vec![
                    uv.to_string_lossy().into_owned(),
                    "run".into(),
                    "--directory".into(),
                    root.to_string_lossy().into_owned(),
                    EXECUTABLE.into(),
                ])
            }
        }
    }
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
}

/// The checkout this binary was built in (`rust/target/<profile>/telemetry-nerd`), if it is one.
fn source_checkout() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let root = exe.parent()?.parent()?.parent()?.parent()?;
    root.join("pyproject.toml")
        .is_file()
        .then(|| root.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_split_like_shlex() {
        assert_eq!(
            split_command("uv run  --directory '/a b' x"),
            ["uv", "run", "--directory", "/a b", "x"]
        );
        assert_eq!(
            split_command(r#"python "-m" a\ b"#),
            ["python", "-m", "a b"]
        );
        assert_eq!(split_command("''"), [""]);
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn memory_takes_suffixes() {
        assert_eq!(memory_mb(""), 4096);
        assert_eq!(memory_mb("2g"), 2048);
        assert_eq!(memory_mb("512"), 512);
        assert_eq!(memory_mb("512M"), 512);
        assert_eq!(memory_mb("2048k"), 2);
    }
}
