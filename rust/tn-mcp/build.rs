//! The tool table: every tool of `tools/order.txt` (the Python daemon's tools/list order) with
//! its description from `tools/<name>.md`, and, for a tool not yet ported, its input schema from
//! `tools/schemas/<name>.json` (a ported tool's schema is derived from its argument struct).

use std::fmt::Write as _;
use std::path::Path;

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools");
    println!("cargo::rerun-if-changed=tools");
    println!("cargo::rerun-if-changed=tools/schemas");
    let order = std::fs::read_to_string(dir.join("order.txt")).expect("tools/order.txt");
    let mut out = String::from("pub static TOOLS: &[ToolText] = &[\n");
    for name in order.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let md = dir.join(format!("{name}.md"));
        assert!(md.exists(), "tools/{name}.md is missing");
        let schema = dir.join("schemas").join(format!("{name}.json"));
        let schema = if schema.exists() {
            format!("Some(include_str!({:?}))", schema.display().to_string())
        } else {
            "None".to_string()
        };
        writeln!(
            out,
            "    ToolText {{ name: {name:?}, description: include_str!({:?}), seeded_schema: {schema} }},",
            md.display().to_string()
        )
        .unwrap();
    }
    out.push_str("];\n");
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("tools_gen.rs");
    std::fs::write(dest, out).unwrap();
}
