//! Version and commit baked in at build time (build.rs): the product version is the Python
//! package's (pyproject.toml), so `/api/health` reports the same version from either daemon.

pub const VERSION: &str = env!("TN_VERSION");

/// `TN_COMMIT` at run time wins (a container says which build it is), else the commit built.
pub fn commit() -> String {
    match std::env::var("TN_COMMIT") {
        Ok(c) if !c.is_empty() => c,
        _ => env!("TN_BUILD_COMMIT").to_string(),
    }
}
