use serde_json::{Value, json};

use super::merge::{Source, merge};
use super::select::select;

fn document(paths: Value, schemas: Value, tags: Value) -> Value {
    json!({
        "openapi": "3.1.0",
        "info": { "title": "part", "version": "v1" },
        "paths": paths,
        "components": {
            "schemas": schemas,
            "securitySchemes": { "ApiKeyAuth": { "type": "http" } }
        },
        "security": [{ "ApiKeyAuth": [] }],
        "tags": tags,
    })
}

fn read(id: &str, schema: &str) -> Value {
    json!({ "get": {
        "operationId": id,
        "tags": ["Note"],
        "responses": { "200": { "content": { "application/json": {
            "schema": { "$ref": format!("#/components/schemas/{schema}") }
        }}}}
    }})
}

fn sources(second_note: Value) -> Vec<Source> {
    let error = json!({ "type": "object", "properties": { "code": { "type": "string" } } });
    vec![
        Source {
            name: "leave".into(),
            document: document(
                json!({ "/api/v1/leave/note/{id}": read("leave_note_read", "NoteList") }),
                json!({
                    "Error": error,
                    "Note": { "properties": { "text": { "type": "string" } } },
                    "NoteList": { "items": { "$ref": "#/components/schemas/Note" } },
                }),
                json!([{ "name": "Note", "description": "Leave / Note" }]),
            ),
        },
        Source {
            name: "time_sheets".into(),
            document: document(
                json!({ "/api/v1/time_sheets/note/{id}": read("time_note_read", "NoteList") }),
                json!({
                    "Error": error,
                    "Note": second_note,
                    "NoteList": { "items": { "$ref": "#/components/schemas/Note" } },
                }),
                json!([{ "name": "Note", "description": "Time / Note" }]),
            ),
        },
    ]
}

fn schema_names(document: &Value) -> Vec<&str> {
    document["components"]["schemas"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

#[test]
fn schemas_two_domains_define_differently_are_kept_apart() {
    let merged = merge(
        json!({ "title": "All" }),
        sources(json!({ "properties": { "minutes": { "type": "integer" } } })),
    )
    .unwrap();
    // `NoteList` reads the same in both, but means a different `Note`.
    assert_eq!(
        schema_names(&merged),
        [
            "Error",
            "LeaveNote",
            "LeaveNoteList",
            "TimeSheetsNote",
            "TimeSheetsNoteList"
        ]
    );
    let response = |path: &str| {
        merged["paths"][path]["get"]["responses"]["200"]["content"]["application/json"]["schema"]
            ["$ref"]
            .clone()
    };
    assert_eq!(
        response("/api/v1/time_sheets/note/{id}"),
        "#/components/schemas/TimeSheetsNoteList"
    );
    assert_eq!(
        merged["components"]["schemas"]["LeaveNoteList"]["items"]["$ref"],
        "#/components/schemas/LeaveNote"
    );
    assert_eq!(merged["info"]["title"], "All");
    assert_eq!(merged["openapi"], "3.1.0");
    // The tags describe different entities, so an SDK keeps two groups.
    assert_eq!(merged["tags"][0]["name"], "LeaveNote");
    assert_eq!(
        merged["paths"]["/api/v1/leave/note/{id}"]["get"]["tags"],
        json!(["LeaveNote"])
    );
}

#[test]
fn a_schema_two_domains_share_is_listed_once() {
    let merged = merge(
        json!({}),
        sources(json!({ "properties": { "text": { "type": "string" } } })),
    )
    .unwrap();
    assert_eq!(schema_names(&merged), ["Error", "Note", "NoteList"]);
}

/// `leave`'s own `Note` takes the prefix and meets the `LeaveNote` another
/// source declares.
#[test]
fn a_prefixed_name_that_is_already_taken_is_refused() {
    let different = json!({ "properties": { "minutes": { "type": "integer" } } });
    let mut taken = sources(different.clone());
    taken[0].document["components"]["schemas"]["LeaveNote"] =
        json!({ "properties": { "leave": { "type": "string" } } });
    let error = merge(json!({}), taken).unwrap_err();
    assert!(
        error.contains("schema `LeaveNote` has two definitions"),
        "{error}"
    );

    // The same collision between tags.
    let mut taken = sources(different.clone());
    taken[1].document["tags"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "name": "LeaveNote", "description": "Time / LeaveNote" }));
    let error = merge(json!({}), taken).unwrap_err();
    assert!(
        error.contains("tag `LeaveNote` has two definitions"),
        "{error}"
    );

    // An identical definition under the same name is not a collision.
    let mut same = sources(different);
    same[1].document["components"]["schemas"]["LeaveNote"] =
        same[0].document["components"]["schemas"]["Note"].clone();
    assert!(merge(json!({}), same).is_ok());
}

#[test]
fn operation_ids_are_unique_or_the_merge_fails() {
    let source = |name: &str, paths: Value| Source {
        name: name.into(),
        document: document(paths, json!({}), json!([])),
    };
    let merged = merge(
        json!({}),
        vec![
            source("a", json!({ "/a": read("quote", "X") })),
            source("b", json!({ "/b": read("quote", "X") })),
        ],
    )
    .unwrap();
    assert_eq!(merged["paths"]["/a"]["get"]["operationId"], "a_quote");
    assert_eq!(merged["paths"]["/b"]["get"]["operationId"], "b_quote");

    let twice = json!({ "/a": read("quote", "X"), "/b": read("quote", "X") });
    let error = merge(json!({}), vec![source("a", twice)]).unwrap_err();
    assert!(error.contains("`a_quote` names both"), "{error}");
}

#[test]
fn one_operation_described_by_two_sources_is_refused() {
    let source = |name: &str, id: &str| Source {
        name: name.into(),
        document: document(json!({ "/same": read(id, "X") }), json!({}), json!([])),
    };
    let error = merge(json!({}), vec![source("a", "one"), source("b", "two")]).unwrap_err();
    assert!(
        error.contains("GET /same") && error.contains("`b`"),
        "{error}"
    );
}

#[test]
fn a_selection_keeps_only_what_its_paths_use() {
    let merged = merge(
        json!({ "title": "All" }),
        sources(json!({ "properties": { "minutes": { "type": "integer" } } })),
    )
    .unwrap();
    let leave = select(merged, |path| path.starts_with("/api/v1/leave/"));
    assert_eq!(schema_names(&leave), ["LeaveNote", "LeaveNoteList"]);
    assert_eq!(leave["paths"].as_object().unwrap().len(), 1);
    assert_eq!(leave["tags"].as_array().unwrap().len(), 1);
}
