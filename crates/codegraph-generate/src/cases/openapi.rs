//! The OpenAPI document of the cases worker (issue #1130). That worker is
//! TypeScript, so its document is written here, beside the two templates it
//! describes (`workflows/index_compiled.tera` and `workflows/index.tera`): a
//! route or answer changed there changes here.

use serde_json::{Map, Value, json};

/// The document for the cases in `names`. `compiled` selects the runtime
/// (`case_workflows_runtime`): the two answer commands differently.
#[must_use]
pub fn document(api_version: &str, names: &[String], compiled: bool) -> Value {
    let base = format!("/api/{api_version}/cases");
    let mut paths = Map::new();
    let mut add = |method: &str, path: &str, operation: Value| {
        let item = paths
            .entry(format!("{base}{path}"))
            .or_insert_with(|| json!({}));
        item[method] = operation;
    };

    add(
        "get",
        "/worklist",
        json!({
            "tags": ["cases"],
            "summary": "List the open tasks the caller may complete",
            "operationId": "case_worklist",
            "responses": responses(&[
                (200, ok("The open tasks", list("CaseWorkItem"))),
                (501, error("The case engine is not part of this deployment")),
            ]),
        }),
    );
    add(
        "post",
        "/{case}",
        json!({
            "tags": ["cases"],
            "summary": "Start a case",
            "operationId": "case_start",
            "parameters": [case_name(names)],
            "requestBody": {
                "required": false,
                "content": { "application/json": { "schema": reference("StartCaseRequest") } },
            },
            "responses": responses(&[
                (201, with_headers(
                    ok("Started", data(reference("StartedCase"))),
                    &[("Location", "string", "Where to read the case")],
                )),
                (404, error("No such case")),
                (422, error("The body is not a JSON object")),
            ]),
        }),
    );
    add(
        "get",
        "/{case}/{id}",
        json!({
            "tags": ["cases"],
            "summary": "Get a case",
            "description": if compiled {
                "The status of a command: a completed task is closed here once the case has \
                 taken the command."
            } else {
                "The case's state, plan items and case file."
            },
            "operationId": "case_get",
            "parameters": [case_name(names), case_id()],
            "responses": responses(&[
                (200, ok("The case", data(reference("CaseView")))),
                (404, error("No such case")),
            ]),
        }),
    );
    let history = if compiled {
        json!({
            "type": "object",
            "required": ["data", "tasks"],
            "properties": {
                "data": array("CaseHistoryEntry"),
                "tasks": array("CaseTask"),
            },
        })
    } else {
        list("CaseHistoryEntry")
    };
    add(
        "get",
        "/{case}/{id}/history",
        json!({
            "tags": ["cases"],
            "summary": "List what happened in a case",
            "operationId": "case_history",
            "parameters": [case_name(names), case_id()],
            "responses": responses(&[
                (200, ok("The history, oldest first", history)),
                (404, error("No such case")),
            ]),
        }),
    );

    let mut item_action = Vec::new();
    let mut plan = Vec::new();
    if compiled {
        item_action.push((
            200,
            ok(
                "Claimed, started or activated: the task is the caller's",
                data(reference("CaseTask")),
            ),
        ));
        item_action.push((
            202,
            accepted(
                "Accepted: the case completes the task next",
                "Where to read the case",
                data(reference("AcceptedCaseCommand")),
            ),
        ));
        plan.push((
            202,
            accepted(
                "Accepted: the case adds the item next",
                "Where to read the case",
                data(reference("AcceptedCaseCommand")),
            ),
        ));
    } else {
        for answers in [&mut item_action, &mut plan] {
            answers.push((
                200,
                ok(
                    "Done. The body is `null`; read the case for its new state",
                    json!({ "type": "null" }),
                ),
            ));
            answers.push((
                202,
                accepted(
                    "Accepted: the case has not answered yet",
                    "Where to read the command's outcome",
                    data(reference("AcceptedCaseCommand")),
                ),
            ));
        }
    }
    for answers in [&mut item_action, &mut plan] {
        answers.push((404, error("No such case or item")));
        answers.push((
            409,
            error("Not possible in the case's current state, or another session holds the task"),
        ));
    }
    add(
        "post",
        "/{case}/{id}/items/{item}/{action}",
        json!({
            "tags": ["cases"],
            "summary": "Act on a task",
            "description": "`claim` takes the task, `complete` finishes it.",
            "operationId": "case_item_action",
            "parameters": [
                case_name(names),
                case_id(),
                path_parameter("item", "The task's name in the case model", json!({ "type": "string" })),
                path_parameter("action", "What to do with it", json!({
                    "type": "string",
                    "enum": ["claim", "start", "complete", "terminate", "activate"],
                })),
            ],
            "responses": responses(&item_action),
        }),
    );
    add(
        "post",
        "/{case}/{id}/discretionary/{item}/plan",
        json!({
            "tags": ["cases"],
            "summary": "Add a discretionary item to a case",
            "operationId": "case_plan_item",
            "parameters": [
                case_name(names),
                case_id(),
                path_parameter("item", "The item's name in the case model", json!({ "type": "string" })),
            ],
            "responses": responses(&plan),
        }),
    );
    if !compiled {
        add(
            "get",
            "/{case}/{id}/commands/{command}",
            json!({
                "tags": ["cases"],
                "summary": "Get the outcome of a command",
                "description": "Answers what the command itself would have answered.",
                "operationId": "case_command_outcome",
                "parameters": [
                    case_name(names),
                    case_id(),
                    path_parameter(
                        "command",
                        "The `commandId` of the 202",
                        json!({ "type": "string", "format": "uuid" }),
                    ),
                ],
                "responses": responses(&item_action),
            }),
        );
    }

    json!({
        "openapi": "3.1.0",
        "info": { "title": "Cases", "version": api_version },
        "paths": paths,
        "components": { "schemas": schemas(compiled) },
        "security": [{ "ApiKeyAuth": [] }],
        "tags": [{
            "name": "cases",
            "description": "Case management: start, read, history, worklist, task actions",
        }],
    })
}

fn reference(name: &str) -> Value {
    json!({ "$ref": format!("#/components/schemas/{name}") })
}

fn array(name: &str) -> Value {
    json!({ "type": "array", "items": reference(name) })
}

fn data(schema: Value) -> Value {
    json!({ "type": "object", "required": ["data"], "properties": { "data": schema } })
}

fn list(name: &str) -> Value {
    data(array(name))
}

fn ok(description: &str, schema: Value) -> Value {
    json!({
        "description": description,
        "content": { "application/json": { "schema": schema } },
    })
}

/// The shared error envelope. Every domain worker defines it, so the merged
/// document holds it.
fn error(description: &str) -> Value {
    ok(description, reference("ErrorResponse"))
}

fn with_headers(mut response: Value, headers: &[(&str, &str, &str)]) -> Value {
    for (name, ty, description) in headers {
        response["headers"][*name] =
            json!({ "description": description, "schema": { "type": ty } });
    }
    response
}

fn accepted(description: &str, location: &str, schema: Value) -> Value {
    with_headers(
        ok(description, schema),
        &[
            ("Location", "string", location),
            (
                "Retry-After",
                "integer",
                "Seconds to wait before reading it",
            ),
        ],
    )
}

/// `answers` plus what every route may answer.
fn responses(answers: &[(u16, Value)]) -> Value {
    let mut all: Map<String, Value> = [
        (401, "Not signed in"),
        (403, "Not permitted for the caller"),
        (500, "Internal error"),
    ]
    .iter()
    .map(|(status, description)| (status.to_string(), error(description)))
    .collect();
    all.extend(
        answers
            .iter()
            .map(|(status, answer)| (status.to_string(), answer.clone())),
    );
    Value::Object(all)
}

fn path_parameter(name: &str, description: &str, schema: Value) -> Value {
    json!({
        "name": name,
        "in": "path",
        "required": true,
        "description": description,
        "schema": schema,
    })
}

fn case_name(names: &[String]) -> Value {
    path_parameter(
        "case",
        "The case's name",
        json!({ "type": "string", "enum": names }),
    )
}

fn case_id() -> Value {
    path_parameter(
        "id",
        "The case's id",
        json!({ "type": "string", "format": "uuid" }),
    )
}

/// An object schema; a property whose name ends in `?` may be absent.
fn object(properties: &[(&str, Value)]) -> Value {
    let required: Vec<&str> = properties
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !name.ends_with('?'))
        .collect();
    let properties: Map<String, Value> = properties
        .iter()
        .map(|(name, schema)| (name.trim_end_matches('?').to_string(), schema.clone()))
        .collect();
    json!({ "type": "object", "required": required, "properties": properties })
}

fn schemas(compiled: bool) -> Value {
    let text = json!({ "type": "string" });
    let optional = json!({ "type": ["string", "null"] });
    let time = json!({ "type": "string", "format": "date-time" });
    let optional_time = json!({ "type": ["string", "null"], "format": "date-time" });
    let any = |description: &str| json!({ "description": description });

    let mut view = vec![
        ("id", json!({ "type": "string", "format": "uuid" })),
        ("caseName", text.clone()),
        ("definitionVersion", text.clone()),
        (
            "organizationId",
            json!({ "type": "string", "format": "uuid" }),
        ),
        (
            "state",
            json!({
                "type": "string",
                "description": "`Active` while the case runs",
            }),
        ),
        ("sequence", json!({ "type": "integer" })),
        ("createdAt", time.clone()),
        ("planItems", array("CasePlanItem")),
        ("caseFile", array("CaseFileItem")),
        ("history", array("CaseHistoryEntry")),
    ];
    let mut work_item = vec![
        ("case", text.clone()),
        ("instanceId", json!({ "type": "string", "format": "uuid" })),
        ("item", text.clone()),
        ("state", text.clone()),
        ("performer", optional.clone()),
        ("claimedBy", optional.clone()),
    ];
    let command = if compiled {
        view.push(("tasks", array("CaseTask")));
        view.push(("workflow", any("The Cloudflare Workflow's own status")));
        work_item.push(("path", text.clone()));
        object(&[
            ("item", text.clone()),
            ("path?", text.clone()),
            ("stage?", text.clone()),
            ("status", json!({ "type": "string", "enum": ["accepted"] })),
        ])
    } else {
        work_item.push(("name", text.clone()));
        object(&[
            ("commandId", json!({ "type": "string", "format": "uuid" })),
            ("status", json!({ "type": "string", "enum": ["accepted"] })),
        ])
    };

    let mut out = json!({
        "StartCaseRequest": object(&[(
            "case_file?",
            json!({
                "type": "object",
                "additionalProperties": true,
                "description": "The first values of the case file, by item name",
            }),
        )]),
        "StartedCase": object(&[
            ("id", json!({ "type": "string", "format": "uuid" })),
            ("case", text.clone()),
            ("version", text.clone()),
        ]),
        "AcceptedCaseCommand": command,
        "CaseView": object(&view),
        "CaseWorkItem": object(&work_item),
        "CasePlanItem": object(&[
            ("id", text.clone()),
            ("definitionId", text.clone()),
            ("parentId", optional.clone()),
            ("name", text.clone()),
            ("kind", text.clone()),
            ("state", text.clone()),
            ("performer", optional.clone()),
            ("claimedBy", optional.clone()),
        ]),
        "CaseFileItem": object(&[
            ("id", text.clone()),
            ("definitionId", text.clone()),
            ("value", any("The item's value")),
            ("state", optional.clone()),
        ]),
        "CaseHistoryEntry": object(&[
            ("sequence", json!({ "type": "integer" })),
            ("eventType", text.clone()),
            ("occurredAt", time.clone()),
            ("actor", optional.clone()),
            ("action", optional.clone()),
            ("detail", any("The event itself")),
        ]),
    });
    if compiled {
        out["CaseTask"] = object(&[
            ("instanceId", json!({ "type": "string", "format": "uuid" })),
            ("caseName", text.clone()),
            ("definitionVersion", text.clone()),
            ("path", text.clone()),
            ("item", text),
            ("role", optional.clone()),
            (
                "state",
                json!({ "type": "string", "enum": ["open", "claimed", "closed"] }),
            ),
            ("claimedBy", optional.clone()),
            ("closedBy", optional),
            ("openedAt", time),
            ("closedAt", optional_time),
        ]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPILED: &str = include_str!("../../templates/cases/workflows/index_compiled.tera");
    const INTERPRETED: &str = include_str!("../../templates/cases/workflows/index.tera");

    fn references(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                if let Some(Value::String(name)) = map.get("$ref") {
                    out.push(name.rsplit('/').next().unwrap_or_default().to_string());
                }
                map.values().for_each(|value| references(value, out));
            }
            Value::Array(items) => items.iter().for_each(|value| references(value, out)),
            _ => {}
        }
    }

    #[test]
    fn every_reference_is_defined_or_the_shared_error() {
        for compiled in [true, false] {
            let document = document("v1", &["RefundDesk".to_string()], compiled);
            let mut found = Vec::new();
            references(&document, &mut found);
            for name in found {
                assert!(
                    name == "ErrorResponse" || !document["components"]["schemas"][&name].is_null(),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn a_202_says_where_to_look_in_the_document_and_in_the_worker() {
        for (compiled, source) in [(true, COMPILED), (false, INTERPRETED)] {
            let document = document("v1", &["RefundDesk".to_string()], compiled);
            for item in document["paths"].as_object().unwrap().values() {
                for operation in item.as_object().unwrap().values() {
                    let accepted = &operation["responses"]["202"];
                    if !accepted.is_null() {
                        assert!(!accepted["headers"]["Location"].is_null(), "{operation}");
                        assert!(!accepted["headers"]["Retry-After"].is_null(), "{operation}");
                    }
                }
            }
            assert_eq!(
                source.matches("json(202").count(),
                1,
                "a 202 goes through accepted()"
            );
            assert!(source.contains("return accepted("));
        }
    }

    #[test]
    fn only_the_interpreted_runtime_reads_a_command_by_id() {
        let path = "/api/v1/cases/{case}/{id}/commands/{command}";
        assert!(document("v1", &[], true)["paths"][path].is_null());
        assert!(!document("v1", &[], false)["paths"][path].is_null());
        assert!(!COMPILED.contains("\"commands\"") && INTERPRETED.contains("\"commands\""));
    }
}
