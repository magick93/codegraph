//! Merges the workers' OpenAPI documents into the one the gateway serves
//! (issue #1130). Works on the JSON form, so it has no opinion about how a
//! document was built.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

const SCHEMA_REF: &str = "#/components/schemas/";
const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

/// One document to merge, named after its domain (or `gateway`).
pub struct Source {
    pub name: String,
    pub document: Value,
}

impl Source {
    /// What keeps this source's schemas apart where two sources disagree:
    /// `LeavePlanning` for `leave_planning`.
    fn prefix(&self) -> String {
        self.name
            .split(['_', '-'])
            .map(|word| {
                let mut chars = word.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                    .unwrap_or_default()
            })
            .collect()
    }
}

/// Merges `sources` in order under `info`.
///
/// - A schema or tag two sources define the same way is kept once. One they
///   define differently is kept once per source, under its
///   source's prefix, with
///   every reference rewritten.
/// - An `operationId` two operations share gets its source's prefix.
/// - A prefixed name that is already taken is an error.
/// - Two sources describing one operation is an error: only one of them can
///   be the route the gateway reaches.
pub fn merge(info: Value, sources: Vec<Source>) -> Result<Value, String> {
    let schema_names = conflicting_schemas(&sources);
    let tag_names = conflicting(&sources, |document| {
        array(&document["tags"])
            .iter()
            .filter_map(|tag| Some((tag["name"].as_str()?.to_string(), tag.clone())))
            .collect()
    });
    let operation_ids = shared_operation_ids(&sources);

    let mut merged = Map::new();
    merged.insert("openapi".into(), Value::Null);
    merged.insert("info".into(), info);
    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut schemas: BTreeMap<String, Value> = BTreeMap::new();
    let mut security_schemes = Map::new();
    let mut security = Value::Null;
    let mut tags: BTreeMap<String, Value> = BTreeMap::new();

    for source in sources {
        let prefix = source.prefix();
        let Source {
            name: source,
            mut document,
        } = source;
        rename_references(&mut document, &|name| {
            schema_names
                .contains(name)
                .then(|| format!("{prefix}{name}"))
        });
        if merged["openapi"].is_null() {
            merged.insert("openapi".into(), document["openapi"].clone());
        }
        if security.is_null() {
            security = document["security"].clone();
        }
        for (path, item) in take_object(&mut document["paths"]) {
            let target = paths.entry(path.clone()).or_default();
            for (key, mut value) in into_object(item) {
                if METHODS.contains(&key.as_str()) {
                    if target.contains_key(&key) {
                        return Err(format!(
                            "{} {path} is documented twice, the second time by `{source}`",
                            key.to_uppercase()
                        ));
                    }
                    rename_operation(&mut value, &source, &prefix, &tag_names, &operation_ids);
                }
                target.insert(key, value);
            }
        }
        let components = &mut document["components"];
        for (name, schema) in take_object(&mut components["schemas"]) {
            let name = renamed(&name, &prefix, &schema_names);
            insert_once(&mut schemas, "schema", name, schema, &source)?;
        }
        for (name, scheme) in take_object(&mut components["securitySchemes"]) {
            security_schemes.entry(name).or_insert(scheme);
        }
        for mut tag in array(&document["tags"]).to_vec() {
            if let Some(name) = tag["name"].as_str() {
                let name = renamed(name, &prefix, &tag_names);
                tag["name"] = Value::String(name.clone());
                insert_once(&mut tags, "tag", name, tag, &source)?;
            }
        }
    }

    ensure_unique_operation_ids(&paths)?;
    merged.insert("paths".into(), serde_json::json!(paths));
    merged.insert(
        "components".into(),
        serde_json::json!({ "schemas": schemas, "securitySchemes": security_schemes }),
    );
    if !security.is_null() {
        merged.insert("security".into(), security);
    }
    merged.insert("tags".into(), tags.into_values().collect());
    Ok(Value::Object(merged))
}

/// Adds a definition. A name that already holds a different one is refused: a
/// prefixed name can meet one a source declares itself (`leave`'s `Note` as
/// `LeaveNote`, beside a `LeaveNote`), and every reference would then point at
/// whichever came last.
fn insert_once(
    into: &mut BTreeMap<String, Value>,
    kind: &str,
    name: String,
    definition: Value,
    source: &str,
) -> Result<(), String> {
    match into.get(&name) {
        Some(existing) if *existing != definition => Err(format!(
            "{kind} `{name}` has two definitions, the second from `{source}`: rename the \
             class the name belongs to, or the one that takes its domain's prefix"
        )),
        Some(_) => Ok(()),
        None => {
            into.insert(name, definition);
            Ok(())
        }
    }
}

fn renamed(name: &str, prefix: &str, conflicts: &BTreeSet<String>) -> String {
    if conflicts.contains(name) {
        format!("{prefix}{name}")
    } else {
        name.to_string()
    }
}

/// The names two sources give different definitions.
fn conflicting(
    sources: &[Source],
    definitions: impl Fn(&Value) -> Vec<(String, Value)>,
) -> BTreeSet<String> {
    let mut seen: BTreeMap<String, Value> = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    for source in sources {
        for (name, definition) in definitions(&source.document) {
            match seen.get(&name) {
                Some(first) if *first != definition => {
                    conflicts.insert(name);
                }
                Some(_) => {}
                None => {
                    seen.insert(name, definition);
                }
            }
        }
    }
    conflicts
}

/// The schema names that need a prefix. A schema whose text is the same in
/// two sources still differs when it refers to one that does.
fn conflicting_schemas(sources: &[Source]) -> BTreeSet<String> {
    let schemas = |document: &Value| -> Vec<(String, Value)> {
        document["components"]["schemas"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, schema)| (name.clone(), schema.clone()))
            .collect()
    };
    let mut conflicts = conflicting(sources, schemas);
    let mut owners: BTreeMap<String, usize> = BTreeMap::new();
    let mut references: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for source in sources {
        for (name, schema) in schemas(&source.document) {
            *owners.entry(name.clone()).or_default() += 1;
            collect_references(&schema, references.entry(name).or_default());
        }
    }
    loop {
        let added: Vec<String> = references
            .iter()
            .filter(|(name, to)| {
                owners[*name] > 1 && !conflicts.contains(*name) && !to.is_disjoint(&conflicts)
            })
            .map(|(name, _)| name.clone())
            .collect();
        if added.is_empty() {
            return conflicts;
        }
        conflicts.extend(added);
    }
}

fn collect_references(value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            if let Some(name) = text.strip_prefix(SCHEMA_REF) {
                out.insert(name.to_string());
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect_references(item, out)),
        Value::Object(map) => map.values().for_each(|item| collect_references(item, out)),
        _ => {}
    }
}

/// Rewrites every `#/components/schemas/…` string (`$ref`s and discriminator
/// mappings) `rename` has a new name for.
fn rename_references(value: &mut Value, rename: &dyn Fn(&str) -> Option<String>) {
    match value {
        Value::String(text) => {
            if let Some(name) = text.strip_prefix(SCHEMA_REF).and_then(rename) {
                *text = format!("{SCHEMA_REF}{name}");
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| rename_references(item, rename)),
        Value::Object(map) => map
            .values_mut()
            .for_each(|item| rename_references(item, rename)),
        _ => {}
    }
}

fn operations(paths: &Value) -> impl Iterator<Item = &Value> {
    paths
        .as_object()
        .into_iter()
        .flat_map(|paths| paths.values())
        .filter_map(Value::as_object)
        .flat_map(|item| {
            item.iter()
                .filter(|(key, _)| METHODS.contains(&key.as_str()))
                .map(|(_, operation)| operation)
        })
}

fn shared_operation_ids(sources: &[Source]) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    sources
        .iter()
        .flat_map(|source| operations(&source.document["paths"]))
        .filter_map(|operation| operation["operationId"].as_str())
        .filter(|id| !seen.insert(id.to_string()))
        .map(str::to_string)
        .collect()
}

fn rename_operation(
    operation: &mut Value,
    source: &str,
    prefix: &str,
    tag_names: &BTreeSet<String>,
    operation_ids: &BTreeSet<String>,
) {
    let shared = operation["operationId"]
        .as_str()
        .filter(|id| operation_ids.contains(*id))
        .map(|id| format!("{source}_{id}"));
    if let Some(id) = shared {
        operation["operationId"] = Value::String(id);
    }
    if let Some(tags) = operation.get_mut("tags").and_then(Value::as_array_mut) {
        for tag in tags {
            if let Some(name) = tag.as_str() {
                *tag = Value::String(renamed(name, prefix, tag_names));
            }
        }
    }
}

/// A client generator turns every id into a method name, so a repeated one is
/// refused rather than served.
fn ensure_unique_operation_ids(paths: &BTreeMap<String, Map<String, Value>>) -> Result<(), String> {
    let mut seen: BTreeMap<&str, String> = BTreeMap::new();
    for (path, item) in paths {
        for (method, operation) in item {
            let Some(id) = operation["operationId"].as_str() else {
                continue;
            };
            let at = format!("{} {path}", method.to_uppercase());
            if let Some(first) = seen.insert(id, at.clone()) {
                return Err(format!("operationId `{id}` names both {first} and {at}"));
            }
        }
    }
    Ok(())
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn into_object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn take_object(value: &mut Value) -> Map<String, Value> {
    into_object(value.take())
}
