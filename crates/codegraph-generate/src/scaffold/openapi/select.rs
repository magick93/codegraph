//! Cuts an OpenAPI document down to some of its paths (issue #1130): one
//! domain's, or those of the workers a deployment binds.

use std::collections::BTreeSet;

use serde_json::Value;

const SCHEMA_REF: &str = "#/components/schemas/";

/// `document` with only the paths `keep` accepts, and only the schemas and
/// tags those paths use.
pub fn select(mut document: Value, keep: impl Fn(&str) -> bool) -> Value {
    if let Some(paths) = document["paths"].as_object_mut() {
        paths.retain(|path, _| keep(path));
    }

    let mut used = BTreeSet::new();
    let mut pending = Vec::new();
    references(&document["paths"], &mut pending);
    while let Some(name) = pending.pop() {
        if used.insert(name.clone()) {
            references(&document["components"]["schemas"][&name], &mut pending);
        }
    }
    if let Some(schemas) = document["components"]["schemas"].as_object_mut() {
        schemas.retain(|name, _| used.contains(name));
    }

    let tags: BTreeSet<String> = document["paths"]
        .as_object()
        .into_iter()
        .flat_map(|paths| paths.values())
        .filter_map(Value::as_object)
        .flat_map(|item| item.values())
        .filter_map(|operation| operation["tags"].as_array())
        .flatten()
        .filter_map(|tag| tag.as_str().map(str::to_string))
        .collect();
    if let Some(all) = document["tags"].as_array_mut() {
        all.retain(|tag| tag["name"].as_str().is_some_and(|name| tags.contains(name)));
    }
    document
}

fn references(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.extend(text.strip_prefix(SCHEMA_REF).map(str::to_string)),
        Value::Array(items) => items.iter().for_each(|item| references(item, out)),
        Value::Object(map) => map.values().for_each(|item| references(item, out)),
        _ => {}
    }
}
