//! The argument check the Python SDK runs before a tool (its `<tool>Arguments` model, made
//! strict by `_forbid_unknown_arguments`): unknown arguments first (a before-validator), then
//! each field in order, missing or of the wrong type. pydantic's lax coercions are applied to the
//! plain fields (`"5"` for a number, `1` for a bool), so the handler's serde read sees what the
//! Python tool would. A refusal reads as `str(ValidationError)`.

use serde_json::{Map, Value};
use tn_charts::pyd::{self, Cx};
use tn_model::pyjson::{py_repr, repr_str};

const DOCS: &str = "https://errors.pydantic.dev/2.13/v";

/// pydantic-core's `input_value` repr: over 50 bytes it keeps the first 25 and the last 24.
fn truncated_repr(v: &Value) -> String {
    let s = py_repr(v);
    if s.len() <= 50 {
        return s;
    }
    let mut head = 25;
    while !s.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = s.len() - 24;
    while !s.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}...{}", &s[..head], &s[tail..])
}

fn input_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

struct Issue {
    loc: Option<String>,
    kind: &'static str,
    msg: String,
    input: Value,
}

fn render(name: &str, issues: &[Issue]) -> String {
    let n = issues.len();
    let mut out = format!(
        "{n} validation error{} for {name}Arguments",
        if n == 1 { "" } else { "s" }
    );
    for i in issues {
        out.push('\n');
        if let Some(loc) = &i.loc {
            out.push_str(loc);
            out.push('\n');
        }
        out.push_str(&format!(
            "  {} [type={}, input_value={}, input_type={}]\n    For further information visit {DOCS}/{}",
            i.msg,
            i.kind,
            truncated_repr(&i.input),
            input_type(&i.input),
            i.kind
        ));
    }
    out
}

/// The plain type of a property schema (`type: T` or `anyOf [{type: T}, {type: null}]`) and
/// whether null is allowed; None for anything else (left to serde).
fn plain_type(prop: &Value) -> Option<(&str, bool)> {
    if let Some(t) = prop.get("type").and_then(Value::as_str) {
        return Some((t, false));
    }
    let alts = prop.get("anyOf")?.as_array()?;
    if alts.len() != 2 || alts[1].get("type").and_then(Value::as_str) != Some("null") || alts[0].as_object()?.len() != 1
    {
        return None;
    }
    Some((alts[0].get("type")?.as_str()?, true))
}

/// Validate (and coerce) `args` against `schema` as the Python argument model does.
pub fn check(name: &str, schema: &Map<String, Value>, args: &mut Map<String, Value>) -> Result<(), String> {
    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let whole = Value::Object(args.clone());
    let unknown: Vec<String> = args
        .keys()
        .filter(|k| !props.contains_key(*k))
        .map(|k| repr_str(k))
        .collect();
    if !unknown.is_empty() {
        let msg = format!(
            "Value error, {name} takes no argument {}; its arguments are {}",
            unknown.join(", "),
            props.keys().cloned().collect::<Vec<_>>().join(", ")
        );
        return Err(render(
            name,
            &[Issue {
                loc: None,
                kind: "value_error",
                msg,
                input: whole,
            }],
        ));
    }
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut issues = vec![];
    for (key, prop) in &props {
        let Some(v) = args.get(key).cloned() else {
            if required.contains(&key.as_str()) {
                issues.push(Issue {
                    loc: Some(key.clone()),
                    kind: "missing",
                    msg: "Field required".into(),
                    input: whole.clone(),
                });
            }
            continue;
        };
        let Some((typ, nullable)) = plain_type(prop) else {
            continue;
        };
        if nullable && v.is_null() {
            continue;
        }
        let mut cx = Cx::default();
        let coerced = match typ {
            "string" => pyd::string(&mut cx, &v).map(Value::String),
            "number" => pyd::float(&mut cx, &v).map(pyd::fv),
            "integer" => pyd::int(&mut cx, &v).map(Value::from),
            "boolean" => pyd::boolean(&mut cx, &v).map(Value::Bool),
            _ => continue,
        };
        match coerced {
            Some(c) => {
                args.insert(key.clone(), c);
            }
            None => {
                for e in cx.errors {
                    issues.push(Issue {
                        loc: Some(key.clone()),
                        kind: e.kind,
                        msg: e.msg,
                        input: v.clone(),
                    });
                }
            }
        }
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(render(name, &issues))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Map<String, Value> {
        json!({
            "properties": {
                "kind": {"type": "string"},
                "value": {"anyOf": [{"type": "number"}, {"type": "null"}]},
                "flag": {"type": "boolean"},
            },
            "required": ["kind"],
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    fn run(args: Value) -> (Result<(), String>, Map<String, Value>) {
        let mut a = args.as_object().cloned().unwrap();
        (check("t", &schema(), &mut a), a)
    }

    #[test]
    fn missing_and_unknown_read_as_pydantic_writes_them() {
        assert_eq!(
            run(json!({"value": 1})).0.unwrap_err(),
            "1 validation error for tArguments\nkind\n  Field required [type=missing, input_value={'value': 1}, \
             input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
        );
        assert!(
            run(json!({"kind": "x", "colour": "red"}))
                .0
                .unwrap_err()
                .starts_with("1 validation error for tArguments\n  Value error, t takes no argument 'colour'; its arguments are kind, value, flag [type=value_error")
        );
    }

    #[test]
    fn plain_fields_are_coerced_or_refused() {
        let (r, a) = run(json!({"kind": "x", "value": "2.5", "flag": 1}));
        assert!(r.is_ok());
        assert_eq!(a["value"], json!(2.5));
        assert_eq!(a["flag"], json!(true));
        let e = run(json!({"kind": 3, "value": "high"})).0.unwrap_err();
        assert!(e.starts_with("2 validation errors for tArguments\nkind\n  Input should be a valid string [type=string_type, input_value=3, input_type=int]"));
        assert!(e.contains("value\n  Input should be a valid number, unable to parse string as a number [type=float_parsing, input_value='high', input_type=str]"));
    }

    #[test]
    fn long_inputs_are_cut_in_the_middle() {
        assert_eq!(
            truncated_repr(&json!({"a": "x".repeat(100)})),
            "{'a': 'xxxxxxxxxxxxxxxxxx...xxxxxxxxxxxxxxxxxxxxxx'}"
        );
    }
}
