//! Link DuckDB's official static libraries (scripts/duckdb-lib): libduckdb-sys links
//! libduckdb_static from DUCKDB_LIB_DIR (.cargo/config.toml; DUCKDB_STATIC=1), and this adds what
//! it leaves out: the extension archives the daemon registers (duck::register_static_extensions)
//! and the C++ runtime.
use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=DUCKDB_LIB_DIR");
    println!("cargo:rerun-if-env-changed=CXX");
    let dir = std::env::var("DUCKDB_LIB_DIR").unwrap_or_default();
    if dir.is_empty() || !Path::new(&dir).join("libduckdb_static.a").exists() {
        panic!(
            "tn-store: no DuckDB static library in DUCKDB_LIB_DIR={dir:?}. Run `just duckdb-lib` \
             (scripts/duckdb-lib --link) once in this checkout or worktree, or set DUCKDB_LIB_DIR \
             to `scripts/duckdb-lib <platform>`'s output."
        );
    }
    println!("cargo:rerun-if-changed={dir}/libduckdb_static.a");
    println!("cargo:rustc-link-search=native={dir}");
    // Bundled into this rlib, so they come before libduckdb-sys's libduckdb_static on the link
    // line, which resolves what they use.
    for ext in ["core_functions", "parquet", "icu", "json"] {
        println!("cargo:rustc-link-lib=static={ext}_extension");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-lib=dylib=c++");
        return;
    }
    // Static libstdc++ from the C++ compiler that matches the target's libc (Alpine's for musl):
    // the binary then needs only libc. GNU ld (aarch64 Linux, Alpine) resolves archives in link
    // order and rustc puts this crate's native libraries before libduckdb-sys's
    // libduckdb_static, so libduckdb_static is also linked here, whole, ahead of libstdc++: all of
    // DuckDB's core is then defined before anything needs it (--gc-sections drops what nothing
    // uses), and libduckdb-sys's own copy later adds nothing. lld would not need this.
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".into());
    let out = Command::new(&cxx).arg("-print-file-name=libstdc++.a").output();
    let path = out.ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    match path.as_deref().map(Path::new) {
        Some(p) if p.is_absolute() && p.exists() => {
            println!("cargo:rustc-link-lib=static:+whole-archive,-bundle=duckdb_static");
            println!("cargo:rustc-link-search=native={}", p.parent().unwrap().display());
            println!("cargo:rustc-link-lib=static:-bundle=stdc++");
        }
        _ => panic!("tn-store: no static libstdc++ from `{cxx} -print-file-name=libstdc++.a` (install g++)"),
    }
}
