//! Kibana discovery front door (port of `sources/kibana.py`): list the index patterns / data
//! views a Kibana instance knows about, so a human or Claude can connect the underlying
//! Elasticsearch/OpenSearch cluster directly with source_connect(url=..., index_pattern=...,
//! time_field=...). Discovery only: queries never go through Kibana.
//!
//! Uses the saved-objects API (`/api/saved_objects/_find?type=index-pattern`): its response
//! inlines each pattern's `timeFieldName`, which the Data Views list endpoint omits.

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use tn_model::pyjson::{py_str, truthy};

use crate::error::{Result, SourceError};
use crate::grafana::front_door_get;
use crate::spec::AuthRef;

/// Kibana's saved-objects API requires this header on state-changing requests; harmless (and
/// on some versions required) on GET too, so it is sent unconditionally.
pub const XSRF_HEADER: (&str, &str) = ("kbn-xsrf", "true");
pub const FIND_PATH: &str = "/api/saved_objects/_find?type=index-pattern&per_page=1000";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KibanaIndexPattern {
    pub id: String,
    /// the index pattern string this entry resolves to, e.g. "logs-*"
    pub title: String,
    /// the date field Kibana has configured for this pattern (attributes.timeFieldName)
    pub time_field: Option<String>,
}

impl KibanaIndexPattern {
    pub fn describe(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), json!(self.id));
        out.insert("title".into(), json!(self.title));
        if let Some(t) = self.time_field.as_ref().filter(|t| !t.is_empty()) {
            out.insert("time_field".into(), json!(t));
        }
        Value::Object(out)
    }
}

fn entry(obj: &Value) -> Option<KibanaIndexPattern> {
    let obj = obj.as_object()?;
    let attrs = obj.get("attributes").and_then(Value::as_object)?;
    let id = obj.get("id");
    if !truthy(id) {
        return None;
    }
    let title = attrs.get("title");
    if !truthy(title) {
        return None;
    }
    let tf = attrs.get("timeFieldName");
    Some(KibanaIndexPattern {
        id: py_str(id.expect("truthy")),
        title: py_str(title.expect("truthy")),
        time_field: truthy(tf).then(|| py_str(tf.expect("truthy"))),
    })
}

fn parse(body: &Value, base: &str) -> Result<Vec<KibanaIndexPattern>> {
    let Some(objects) = body.get("saved_objects").and_then(Value::as_array) else {
        return Err(SourceError::hinted(
            format!(
                "Kibana's /api/saved_objects/_find response from {base} has no saved_objects list"
            ),
            "check the url points at a Kibana instance, not a login page or proxy",
        ));
    };
    let mut out: Vec<KibanaIndexPattern> = objects.iter().filter_map(entry).collect();
    out.sort_by(|a, b| a.title.cmp(&b.title));
    Ok(out)
}

/// Index patterns Kibana at `url` (its own origin) has saved objects for, each with the index
/// pattern string (`title`) and configured time field (`time_field`), when set.
pub async fn discover_index_patterns(
    url: &str,
    auth: Option<&AuthRef>,
    environ: &HashMap<String, String>,
) -> Result<Vec<KibanaIndexPattern>> {
    let base = url.trim_end_matches('/');
    let mut headers = vec![(XSRF_HEADER.0.to_string(), XSRF_HEADER.1.to_string())];
    if let Some(a) = auth {
        headers.extend(a.headers(environ)?);
    }
    let text = front_door_get(&format!("{base}{FIND_PATH}"), &headers, "Kibana").await?;
    let body: Value = serde_json::from_str(&text).map_err(|_| {
        SourceError::unavailable(
            format!("non-JSON response from {base}"),
            "check the url points at a Kibana instance, not a proxy page",
        )
    })?;
    parse(&body, base)
}
