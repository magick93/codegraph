//! What a served OpenAPI document must hold for a client generated from it to
//! be right: every body it mentions has a schema, every error has the shared
//! one, and none of the generator's own notes are in it.
//!
//! [`Conformance`] compares the document with answers a running app gave.

#![allow(dead_code)]

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

const METHODS: [&str; 5] = ["get", "put", "post", "delete", "patch"];

/// `(end of the operation id, why the rule does not hold there)`.
pub type Exceptions<'a> = &'a [(&'a str, &'a str)];

/// Success responses that send no body.
const EMPTY_SUCCESS: Exceptions<'_> = &[("_workflow_delegate", "answers 200 with an empty body")];

/// Errors with a body of their own.
const OWN_ERROR_BODY: [(&str, &str); 2] = [
    (
        "WebhookError",
        "the webhook API answers `{\"error\": text}`",
    ),
    (
        "FunctionNotImplemented",
        "a modeled function names itself and the gap in its 501",
    ),
];

/// Every way `document` breaks the rules. `free_form` names the operations
/// whose request body really has no fixed shape.
pub fn violations(document: &Value, free_form: Exceptions<'_>) -> Vec<String> {
    let mut out = Vec::new();
    let excepted = |list: Exceptions<'_>, id: &str| list.iter().any(|(end, _)| id.ends_with(end));
    let mut used = BTreeSet::new();
    for (method, path, operation) in operations(document) {
        let id = operation["operationId"].as_str().unwrap_or("");
        let at = format!("{} {path} ({id})", method.to_uppercase());
        if let Some(body) = operation.get("requestBody") {
            for (_, content) in object(&body["content"]) {
                if says_nothing(document, &content["schema"]) {
                    match free_form.iter().find(|(end, _)| id.ends_with(end)) {
                        Some((end, _)) => {
                            used.insert(*end);
                        }
                        None => out.push(format!("{at}: the request schema is empty")),
                    }
                }
            }
        }
        // An operation served on QUERY reads its body as named values: each
        // has a type, or a client gets `unknown` for it.
        if operation["x-http-method"] == "QUERY" {
            for (name, schema) in body_members(document, operation) {
                if says_nothing(document, schema) {
                    out.push(format!("{at}: the body's `{name}` has no type"));
                }
            }
        }
        // A single read uses these and nothing else (issue #1138).
        if id.ends_with("_get_by_id") {
            for parameter in operation["parameters"].as_array().into_iter().flatten() {
                let name = parameter["name"].as_str().unwrap_or("");
                if parameter["in"] == "query" && !["include", "include_deleted"].contains(&name) {
                    out.push(format!("{at}: lists `{name}`, which a single read ignores"));
                }
            }
        }
        let responses = object(&operation["responses"]);
        if !responses.iter().any(|(status, _)| *status == "401") {
            out.push(format!("{at}: no 401"));
        }
        if !responses
            .iter()
            .any(|(status, _)| status.starts_with(['2', '3']))
            && !responses.iter().any(|(status, _)| *status == "501")
        {
            out.push(format!("{at}: neither a success nor a 501"));
        }
        for (status, response) in responses {
            let schemas: Vec<&Value> = object(&response["content"])
                .into_iter()
                .map(|(_, content)| &content["schema"])
                .collect();
            if status.starts_with('2') && status != "204" {
                let empty = schemas.is_empty() || schemas.iter().any(|s| says_nothing(document, s));
                if empty && !excepted(EMPTY_SUCCESS, id) {
                    out.push(format!("{at}: the {status} has no schema"));
                }
            }
            if status.starts_with(['4', '5']) && !plain_text(response) {
                let name = schemas
                    .first()
                    .and_then(|schema| schema["$ref"].as_str())
                    .and_then(|name| name.rsplit('/').next())
                    .unwrap_or("nothing");
                if name != "ErrorResponse" && !OWN_ERROR_BODY.iter().any(|(own, _)| *own == name) {
                    out.push(format!("{at}: the {status} is documented as {name}"));
                }
            }
        }
        for tag in operation["tags"].as_array().into_iter().flatten() {
            if tag.as_str().is_none_or(|tag| tag.contains("::")) {
                out.push(format!("{at}: tag {tag}"));
            }
        }
        if operation["summary"].as_str().is_none_or(str::is_empty) {
            out.push(format!("{at}: no summary"));
        }
    }
    for (end, _) in free_form {
        if !used.contains(end) {
            out.push(format!("`{end}` is excepted, but no operation needs it"));
        }
    }
    notes(document, "", &mut out);
    out
}

/// A refusal axum itself answers, in plain text: the request never reached the
/// handler, so it does not have the shared error's shape.
fn plain_text(response: &Value) -> bool {
    let content = object(&response["content"]);
    matches!(content.as_slice(), [("text/plain", text)] if text["schema"]["type"] == "string")
}

fn operations(document: &Value) -> Vec<(&str, &str, &Value)> {
    object(&document["paths"])
        .into_iter()
        .flat_map(|(path, item)| {
            object(item)
                .into_iter()
                .filter(|(method, _)| METHODS.contains(method))
                .map(move |(method, operation)| (method, path, operation))
        })
        .collect()
}

fn object(value: &Value) -> Vec<(&str, &Value)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.as_str(), value))
        .collect()
}

/// The members of an operation's JSON body, through a `null` alternative and a
/// reference.
pub fn body_members<'a>(document: &'a Value, operation: &'a Value) -> Vec<(&'a str, &'a Value)> {
    let mut schema = &operation["requestBody"]["content"]["application/json"]["schema"];
    if let Some(part) = schema["oneOf"]
        .as_array()
        .and_then(|parts| parts.iter().find(|part| part["type"] != "null"))
    {
        schema = part;
    }
    if let Some(name) = schema["$ref"].as_str() {
        schema = document
            .pointer(name.trim_start_matches('#'))
            .unwrap_or(&Value::Null);
    }
    object(&schema["properties"])
}

/// A schema that accepts anything, or any object.
fn says_nothing(document: &Value, schema: &Value) -> bool {
    if let Some(name) = schema["$ref"].as_str() {
        let target = document
            .pointer(name.trim_start_matches('#'))
            .unwrap_or(&Value::Null);
        return says_nothing(document, target);
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(parts) = schema[key].as_array() {
            return parts
                .iter()
                .filter(|part| part["type"] != "null")
                .all(|part| says_nothing(document, part));
        }
    }
    let shapeless = ["properties", "items", "enum", "additionalProperties"]
        .iter()
        .all(|key| schema.get(*key).is_none());
    let any_or_object = match &schema["type"] {
        Value::Null => true,
        Value::String(kind) => kind == "object",
        Value::Array(kinds) => kinds.iter().any(|kind| kind == "object"),
        _ => false,
    };
    shapeless && any_or_object
}

/// Issue numbers in any text the document shows.
fn notes(value: &Value, at: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let at = format!("{at}/{key}");
                match value {
                    Value::String(text) if key == "summary" || key == "description" => {
                        if names_an_issue(text) {
                            out.push(format!("{at}: `{text}`"));
                        }
                    }
                    _ => notes(value, &at, out),
                }
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                notes(value, &format!("{at}/{index}"), out);
            }
        }
        _ => {}
    }
}

fn names_an_issue(text: &str) -> bool {
    text.split('#')
        .skip(1)
        .any(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

/// One request a running app answered.
#[derive(Debug, Clone)]
pub struct Exchange {
    pub method: String,
    /// The path the client called, without the query string.
    pub path: String,
    pub request: Option<String>,
    pub status: u16,
    pub response: String,
}

/// Validates [`Exchange`]s against one served document.
pub struct Conformance {
    document: Value,
    /// The schemas, closed: a member the document does not list is a violation
    /// too.
    closed: Value,
    /// Operation id and status of every exchange that was checked.
    pub checked: BTreeSet<(String, u16)>,
}

impl Conformance {
    pub fn new(document: Value) -> Self {
        let mut closed = document["components"].clone();
        if let Some(schemas) = closed["schemas"].as_object_mut() {
            for schema in schemas.values_mut() {
                if let Value::Object(schema) = schema {
                    close_parts(schema);
                }
            }
        }
        Self {
            document,
            closed,
            checked: BTreeSet::new(),
        }
    }

    /// What is wrong with the answer, if anything.
    pub fn check(&mut self, exchange: &Exchange) -> Result<(), String> {
        let method = exchange.method.to_lowercase();
        // The document has no `query` method; such a route is listed as `post`.
        let method = if method == "query" {
            "post".into()
        } else {
            method
        };
        let at = format!("{method} {} -> {}", exchange.path, exchange.status);
        let operation = self
            .operation(&method, &exchange.path)
            .ok_or_else(|| format!("{at}: not in the document"))?;
        let id = operation["operationId"].as_str().unwrap_or("").to_string();
        let responses = &operation["responses"];
        let exact = &responses[exchange.status.to_string()];
        let response = if exact.is_null() {
            &responses[format!("{}XX", exchange.status / 100)]
        } else {
            exact
        };
        if response.is_null() {
            return Err(format!("{at}: the document lists no {}", exchange.status));
        }
        let schema = response["content"]["application/json"]["schema"].clone();
        if plain_text(response) {
            if serde_json::from_str::<Value>(&exchange.response).is_ok_and(|v| v.is_object()) {
                return Err(format!(
                    "{at}: documented as plain text, but the app sent {}",
                    exchange.response
                ));
            }
        } else if schema.is_null() {
            if !exchange.response.is_empty() {
                return Err(format!(
                    "{at}: no schema, but the app sent {}",
                    exchange.response
                ));
            }
        } else {
            let body: Value = serde_json::from_str(&exchange.response)
                .map_err(|e| format!("{at}: {e}: {}", exchange.response))?;
            self.validate(schema, &body)
                .map_err(|e| format!("{at}: {e}\n  {body}"))?;
        }
        // A body the app accepted is a body the document allows.
        if (200..300).contains(&exchange.status)
            && let Some(request) = &exchange.request
        {
            let schema = operation["requestBody"]["content"]["application/json"]["schema"].clone();
            let body: Value = serde_json::from_str(request).map_err(|e| e.to_string())?;
            if schema.is_null() && body != json!({}) {
                return Err(format!("{at}: no request body documented, sent {body}"));
            }
            if !schema.is_null() {
                self.validate(schema, &body)
                    .map_err(|e| format!("{at}: request: {e}\n  {body}"))?;
            }
        }
        self.checked.insert((id, exchange.status));
        Ok(())
    }

    fn validate(&self, mut schema: Value, body: &Value) -> Result<(), String> {
        close(&mut schema);
        schema["components"] = self.closed.clone();
        let root = schema;
        let validator = jsonschema::validator_for(&root).map_err(|e| e.to_string())?;
        let errors: Vec<String> = validator
            .iter_errors(body)
            .map(|e| format!("{} at `{}`", e, e.instance_path()))
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    /// The operation serving `path`: a literal segment beats a parameter.
    fn operation(&self, method: &str, path: &str) -> Option<Value> {
        let called: Vec<&str> = path.trim_matches('/').split('/').collect();
        operations(&self.document)
            .into_iter()
            .filter(|(m, _, _)| *m == method)
            .filter_map(|(_, template, operation)| {
                let segments: Vec<&str> = template.trim_matches('/').split('/').collect();
                let fits = segments.len() == called.len()
                    && segments
                        .iter()
                        .zip(&called)
                        .all(|(segment, called)| segment.starts_with('{') || segment == called);
                let parameters = segments.iter().filter(|s| s.starts_with('{')).count();
                fits.then_some((parameters, operation))
            })
            .min_by_key(|(parameters, _)| *parameters)
            .map(|(_, operation)| operation.clone())
    }
}

/// `unevaluatedProperties: false` wherever an object is used. A definition and
/// the parts of an `allOf` stay open: what uses them may add members.
fn close(schema: &mut Value) {
    let Value::Object(map) = schema else {
        return;
    };
    close_parts(map);
    let object = map.get("properties").is_some_and(Value::is_object)
        || map.contains_key("$ref")
        || map.contains_key("allOf");
    if object {
        map.insert("unevaluatedProperties".into(), Value::Bool(false));
    }
}

/// [`close`] on every schema inside this one.
fn close_parts(map: &mut Map<String, Value>) {
    for (key, value) in map.iter_mut() {
        match (key.as_str(), value) {
            ("properties", Value::Object(members)) => members.values_mut().for_each(close),
            ("items" | "additionalProperties", schema) => close(schema),
            ("oneOf" | "anyOf", Value::Array(parts)) => parts.iter_mut().for_each(close),
            ("allOf", Value::Array(parts)) => {
                for part in parts {
                    if let Value::Object(part) = part {
                        close_parts(part);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(status: u16, response: Value) -> Exchange {
        Exchange {
            method: "GET".into(),
            path: "/task/7".into(),
            request: None,
            status,
            response: response.to_string(),
        }
    }

    fn document() -> Value {
        json!({
            "paths": { "/task/{id}": { "get": {
                "operationId": "task_get",
                "responses": { "200": { "content": { "application/json": {
                    "schema": { "$ref": "#/components/schemas/Envelope" }
                }}}}
            }}},
            "components": { "schemas": {
                "Envelope": {
                    "type": "object",
                    "required": ["data"],
                    "properties": { "data": { "$ref": "#/components/schemas/Linked" } },
                },
                "Linked": { "allOf": [
                    { "$ref": "#/components/schemas/Task" },
                    { "type": "object", "properties": { "_links": {} } },
                ]},
                "Task": {
                    "type": "object",
                    "required": ["name"],
                    "properties": { "name": { "type": "string" } },
                },
            }}
        })
    }

    #[test]
    fn an_answer_is_held_to_the_document() {
        let mut conformance = Conformance::new(document());
        let good = json!({ "data": { "name": "a", "_links": {} } });
        conformance.check(&exchange(200, good.clone())).unwrap();
        for (status, wrong, why) in [
            (200, json!({ "name": "a" }), "no envelope"),
            (
                200,
                json!({ "data": { "_links": {} } }),
                "a member is missing",
            ),
            (
                200,
                json!({ "data": { "name": "a", "extra": 1 } }),
                "unlisted",
            ),
            (
                200,
                json!({ "data": { "name": "a" }, "meta": {} }),
                "unlisted",
            ),
            (404, good, "the status is not listed"),
        ] {
            assert!(
                conformance.check(&exchange(status, wrong)).is_err(),
                "{why}"
            );
        }
    }

    #[test]
    fn the_rules_find_what_they_name() {
        let error = json!({ "content": { "application/json": {
            "schema": { "$ref": "#/components/schemas/ErrorResponse" }
        }}});
        let mut document = json!({
            "paths": { "/a": { "post": {
                "operationId": "a",
                "summary": "Do a",
                "tags": ["A"],
                "requestBody": { "content": { "application/json": {
                    "schema": { "$ref": "#/components/schemas/Body" }
                }}},
                "responses": { "204": {}, "401": error },
            }}},
            "components": { "schemas": {
                "Body": { "type": "object", "properties": { "b": { "type": "string" } } }
            }}
        });
        assert_eq!(violations(&document, &[]), Vec::<String>::new());
        let operation = &mut document["paths"]["/a"]["post"];
        operation["summary"] = json!("Do a (issue #590)");
        operation["tags"] = json!(["crate::api::a"]);
        operation["requestBody"]["content"]["application/json"]["schema"] = json!({});
        operation["responses"] = json!({ "200": {}, "404": {} });
        assert_eq!(violations(&document, &[]).len(), 6, "{document}");
    }

    #[test]
    fn a_previews_override_needs_a_type_and_text_refusals_are_allowed() {
        let text =
            |kind: &str| json!({ "content": { "text/plain": { "schema": { "type": kind } } } });
        let mut document = json!({
            "paths": { "/a/{id}/actions/b": { "post": {
                "operationId": "b",
                "summary": "Do b",
                "x-http-method": "QUERY",
                "requestBody": { "content": { "application/json": { "schema": {
                    "oneOf": [{ "type": "null" }, { "$ref": "#/components/schemas/Body" }]
                }}}},
                "responses": { "204": {}, "400": text("string"), "401": { "content": {
                    "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } }
                }}},
            }}},
            "components": { "schemas": { "Body": { "type": "object", "properties": {
                "points": { "type": ["integer", "null"] }
            }}}}
        });
        assert_eq!(violations(&document, &[]), Vec::<String>::new());
        document["components"]["schemas"]["Body"]["properties"]["points"] = json!({});
        document["paths"]["/a/{id}/actions/b"]["post"]["responses"]["400"] = text("object");
        let found = violations(&document, &[]);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("`points` has no type"), "{found:?}");
    }
}
