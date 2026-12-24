//! tools/list against the golden snapshot of the Python daemon (tests/golden/corpus/tools_list.json):
//! every tool, in order, with the same description and input schema. A ported tool's schema is
//! derived from its argument struct, so this is what keeps the two in step.

use serde_json::Value;

fn snapshot() -> Vec<Value> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/golden/corpus/tools_list.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("tools_list.json")).expect("json")
}

#[test]
fn tools_list_matches_the_python_snapshot() {
    let want = snapshot();
    let got = &tn_mcp::registry().tools;
    let names = |v: Vec<String>| v.join(" ");
    assert_eq!(
        names(got.iter().map(|t| t.name.to_string()).collect()),
        names(want.iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()),
        "tool names or order differ"
    );
    let mut bad = Vec::new();
    for (g, w) in got.iter().zip(&want) {
        let name = g.name.as_ref();
        if g.description.as_deref() != w["description"].as_str() {
            bad.push(format!("{name}: description differs"));
        }
        let schema = Value::Object((*g.input_schema).clone());
        if schema != w["input_schema"] {
            bad.push(format!(
                "{name}: input schema differs (ported: {})\n  got:  {schema}\n  want: {}",
                tn_mcp::is_ported(name),
                w["input_schema"]
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn ported_tools_have_no_seeded_schema() {
    // a ported tool's schema comes from its struct; a stale seeded copy would mislead
    for name in tn_mcp::ported_names() {
        let seeded = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tools/schemas/{name}.json"));
        assert!(!seeded.exists(), "{name} is ported: delete tools/schemas/{name}.json");
    }
}
