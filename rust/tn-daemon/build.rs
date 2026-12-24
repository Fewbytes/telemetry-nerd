//! Bake in the product version (pyproject.toml), the git commit, and the UI build (`ui/dist`,
//! when it exists at build time; `--ui-dir` overrides it at run time).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo = manifest.join("../..");
    let pyproject = repo.join("pyproject.toml");
    println!("cargo::rerun-if-changed={}", pyproject.display());
    let version = std::fs::read_to_string(&pyproject)
        .ok()
        .and_then(|t| {
            t.lines()
                .find(|l| l.trim_start().starts_with("version") && l.contains('='))
                .and_then(|l| l.split('"').nth(1).map(String::from))
        })
        .unwrap_or_else(|| "unknown".into());
    println!("cargo::rustc-env=TN_VERSION={version}");
    println!("cargo::rerun-if-env-changed=TN_BUILD_COMMIT");
    let commit = std::env::var("TN_BUILD_COMMIT")
        .ok()
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| {
            Command::new("git")
                .args(["rev-parse", "--short", "HEAD"])
                .current_dir(&repo)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".into())
        });
    println!("cargo::rustc-env=TN_BUILD_COMMIT={commit}");

    // the UI, embedded when built first (TN_EMBED_UI=0 skips it)
    let dist = repo.join("ui/dist");
    println!("cargo::rerun-if-env-changed=TN_EMBED_UI");
    println!("cargo::rerun-if-changed={}", dist.join("index.html").display());
    let embed = std::env::var("TN_EMBED_UI").map(|v| v != "0").unwrap_or(true);
    let mut files = Vec::new();
    if embed && dist.join("index.html").exists() {
        walk(&dist, &dist, &mut files);
    }
    files.sort();
    let mut out = String::from("pub static UI_FILES: &[(&str, &[u8])] = &[\n");
    for (rel, abs) in &files {
        writeln!(out, "    ({rel:?}, include_bytes!({:?})),", abs.display().to_string()).unwrap();
    }
    out.push_str("];\n");
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("ui_files.rs");
    std::fs::write(dest, out).unwrap();
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push((rel.to_string_lossy().replace('\\', "/"), p.clone()));
        }
    }
}
