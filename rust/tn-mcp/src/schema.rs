//! Input schemas in the shape the Python daemon's tools/list has (pydantic's): the snapshot in
//! `tests/golden/corpus/tools_list.json` is the contract. A ported tool's schema is derived from
//! its argument struct with schemars, then normalised here: no `$schema`/`format`/descriptions,
//! nullable types as `anyOf [T, null]` with `default: null`, a Title-Case `title` per property,
//! `<tool>Arguments` as the root title and `additionalProperties: false`.

use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value, json};

/// pydantic's field title: `name.replace("_", " ").title()`.
pub fn title(name: &str) -> String {
    let mut out = String::new();
    let mut prev_alpha = false;
    for c in name.replace('_', " ").chars() {
        if c.is_alphabetic() {
            if prev_alpha {
                out.extend(c.to_lowercase());
            } else {
                out.extend(c.to_uppercase());
            }
            prev_alpha = true;
        } else {
            out.push(c);
            prev_alpha = false;
        }
    }
    out
}

fn normalize(v: &mut Value) {
    match v {
        Value::Bool(true) => *v = json!({}),
        Value::Array(a) => a.iter_mut().for_each(normalize),
        Value::Object(o) => {
            for k in ["format", "description", "title", "$schema", "minimum"] {
                if k == "minimum"
                    && o.get("format")
                        .and_then(Value::as_str)
                        .is_none_or(|f| !f.starts_with('u'))
                {
                    continue;
                }
                o.remove(k);
            }
            for (k, x) in o.iter_mut() {
                // `additionalProperties: true` (a free-form dict) stays as pydantic writes it
                if k != "default" && k != "enum" && k != "const" && !(k == "additionalProperties" && x.is_boolean()) {
                    normalize(x);
                }
            }
            // anyOf [anyOf [A, B], null] (Option of an untagged enum) -> anyOf [A, B, null]
            if let Some(Value::Array(alts)) = o.get_mut("anyOf") {
                let flat: Vec<Value> = alts
                    .drain(..)
                    .flat_map(|a| match a {
                        Value::Object(inner) if inner.len() == 1 && inner.contains_key("anyOf") => {
                            inner["anyOf"].as_array().cloned().unwrap_or_default()
                        }
                        other => vec![other],
                    })
                    .collect();
                *alts = flat;
            }
            // ["T", "null"] -> anyOf [{T...}, {null}]
            let nullable = match o.get("type") {
                Some(Value::Array(ts)) if ts.iter().any(|t| t == "null") => ts.iter().find(|t| *t != "null").cloned(),
                _ => None,
            };
            if let Some(t) = nullable {
                let mut inner = o.clone();
                inner.insert("type".into(), t);
                inner.remove("default");
                if let Some(Value::Array(e)) = inner.get_mut("enum") {
                    e.retain(|x| !x.is_null());
                }
                let default = o.remove("default");
                o.clear();
                o.insert("anyOf".into(), json!([Value::Object(inner), {"type": "null"}]));
                if let Some(d) = default {
                    o.insert("default".into(), d);
                }
            }
            // schemars writes {"const": x}, pydantic adds the type
            if let Some(c) = o.get("const").cloned()
                && !o.contains_key("type")
                && c.is_string()
            {
                o.insert("type".into(), json!("string"));
            }
            // an enum of strings
            if let Some(Value::Array(e)) = o.get("enum")
                && !o.contains_key("type")
                && e.iter().all(Value::is_string)
            {
                o.insert("type".into(), json!("string"));
            }
        }
        _ => {}
    }
}

/// The pydantic-shaped input schema of tool `tool` with arguments `T`.
pub fn input_schema<T: JsonSchema>(tool: &str) -> Map<String, Value> {
    let settings = SchemaSettings::draft2020_12().with(|s| s.inline_subschemas = true);
    let schema = settings.into_generator().into_root_schema_for::<T>();
    let mut root = schema.as_value().clone();
    let props = root
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .cloned()
        .unwrap_or_default();
    let required: Vec<String> = root
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let mut out_props = Map::new();
    for (name, mut sub) in props {
        normalize(&mut sub);
        if let Value::Object(o) = &mut sub {
            o.insert("title".into(), json!(title(&name)));
            let nullable = o
                .get("anyOf")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|x| x.get("type") == Some(&json!("null"))));
            if !required.contains(&name) && !o.contains_key("default") && nullable {
                o.insert("default".into(), Value::Null);
            }
        }
        out_props.insert(name, sub);
    }
    let mut out = Map::new();
    out.insert("additionalProperties".into(), json!(false));
    out.insert("properties".into(), Value::Object(out_props));
    if !required.is_empty() {
        out.insert("required".into(), json!(required));
    }
    out.insert("title".into(), json!(format!("{tool}Arguments")));
    out.insert("type".into(), json!("object"));
    out
}

#[cfg(test)]
mod tests {
    use super::title;

    #[test]
    fn titles_like_pydantic() {
        assert_eq!(title("bounds_lo"), "Bounds Lo");
        assert_eq!(title("include_archived"), "Include Archived");
        assert_eq!(title("id"), "Id");
    }
}
