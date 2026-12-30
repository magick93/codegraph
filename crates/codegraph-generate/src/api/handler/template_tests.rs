//! The handler template + decision tests (moved out of `mod.rs` for the
//! #751 file budget).

/// Template pins for the `?sort=` list surface (issue #306): the
/// generated handler parses/validates `sort`/`order` against the plan's
/// allow-list and names the valid fields in the 400; flag-off renders no
/// sort surface at all.
#[cfg(test)]
mod ux_sort_handler_template_tests {
    use super::super::*;
    use serde_json::json;

    /// Bare context is a ROOT read+list handler, so its pre-rendered `Path(…)`
    /// bindings are the root shapes (see [`path_extractors`]).
    fn base_ctx(ux_sort_fields: Vec<&str>) -> serde_json::Value {
        let extractors = path_extractors("root", 0, "task_id");
        let mut ctx = json!({
            "entity_name": "Task",
            "module_name": "task",
            "domain": "common",
            "path_segment": "tasks",
            "tag": "Task",
            "operations": ["list", "read"],
            "has_create": false,
            "has_read": true,
            "has_update": false,
            "has_delete": false,
            "has_list": true,
            "role": "root",
            "param_name": "task_id",
            "path_extractor_item": extractors.item,
            "path_extractor_item_named": extractors.item_named,
            "path_extractor_collection": extractors.collection,
            "path_extractor_collection_unused": extractors.collection_unused,
            "path_extractor_item_unused_parent": extractors.item_unused_parent,
            "path_extractor_child_op_add": extractors.child_op_add,
            "children": [],
            "cross_refs": [],
            "status_field": null,
            "has_workflow": false,
            "has_fts": false,
            "fts_rest_mode": "query_param",
            "has_embeddings": false,
            "filter_fields": [],
            "nested_filter_fields": [],
            "filter_value_checks": [],
            "max_bulk_size": 100,
            "ancestor_path_params": 0,
            "hierarchy_field": null,
            "tree_include": false,
            "has_include": false,
            "include_paths": [],
            "handler_imports": [],
            "is_auditable": false,
            "ux_sort_fields": ux_sort_fields,
            // The `?include_deleted=` gate artifacts (issue #792) are
            // pre-rendered from Rust: the real serializer always emits the
            // keys (empty when inactive), so the key must exist here.
            "include_deleted_default": "false",
            "include_deleted_helper_fn": "",
            "include_deleted_guard_block": "",
        });
        ctx["path_params"] = json!({ "own": "task_id", "own_description": "Task ID" });
        ctx
    }

    fn render(ctx: &serde_json::Value) -> String {
        let tera = crate::template_engine::create_tera(std::path::Path::new("."))
            .expect("embedded templates");
        crate::render_template_with_project(
            &tera,
            "api/handler.tera",
            ctx,
            &ProjectConfig::default(),
        )
        .expect("handler renders")
    }

    #[test]
    fn flag_on_handler_validates_sort_params_against_allow_list() {
        let out = render(&base_ctx(vec!["name", "total_amount"]));

        // ListParams gains optional sort/order with serde defaults (absent
        // params keep the default created_at DESC ordering).
        assert!(
            out.contains("#[serde(default)]\n    pub sort: Option<String>,"),
            "{out}"
        );
        assert!(
            out.contains("#[serde(default)]\n    pub order: Option<String>,"),
            "{out}"
        );
        // The allow-list const carries the plan's sortable fields.
        assert!(
            out.contains("const ALLOWED_SORT_FIELDS: &[&str] = &["),
            "{out}"
        );
        assert!(out.contains("\"name\","), "{out}");
        assert!(out.contains("\"total_amount\","), "{out}");
        // 400 texts name the valid sortable fields (include-path style).
        assert!(
            out.contains("Unknown sort field: {sort}. Valid sortable fields: {}"),
            "{out}"
        );
        assert!(
            out.contains("order requires sort; valid sortable fields: {}"),
            "{out}"
        );
        // `order` is restricted to asc|desc.
        assert!(
            out.contains("Invalid order: {other}. Valid values: asc, desc"),
            "{out}"
        );
        // The validated spec threads into the query layer.
        assert!(out.contains("let ux_sort: Option<(String, bool)>"), "{out}");
        assert!(
            out.contains(
                "list_filtered_sparse_in(&unit, params.page, params.page_size, &filters, ux_sort, hydrate_children.as_ref())"
            ),
            "{out}"
        );
    }

    #[test]
    fn flag_off_handler_emits_no_sort_surface() {
        let out = render(&base_ctx(Vec::new()));
        for needle in [
            "ALLOWED_SORT_FIELDS",
            "pub sort:",
            "pub order:",
            "Unknown sort field",
            "Invalid order",
            "order requires sort",
            "ux_sort",
        ] {
            assert!(
                !out.contains(needle),
                "flag-off handler must not contain {needle:?}:\n{out}"
            );
        }
        // The pre-#306 call shape stays intact (plus the #1002 sparse fieldset).
        assert!(
            out.contains("list_filtered_sparse_in(&unit, params.page, params.page_size, &filters, hydrate_children.as_ref())"),
            "{out}"
        );
    }

    /// Issue #479: create/update bodies extract through a
    /// `serde_path_to_error`-wrapped extractor so 422s name
    /// `path.to.field: cause` instead of axum's opaque untagged-enum
    /// rejection. The create body branches on the payload shape BEFORE
    /// deserializing (the untagged enum discards per-variant serde
    /// errors, so path-tracking the enum is not enough); the extractor is
    /// emitted only when a write body exists.
    #[test]
    fn write_bodies_extract_through_serde_path_to_error() {
        // has_create renders the extractor + the create signature.
        let mut ctx = base_ctx(Vec::new());
        ctx["has_create"] = json!(true);
        let out = render(&ctx);
        for needle in [
            // The shared rejection mapper names the failing path + cause.
            "fn json_body_rejection(e: serde_path_to_error::Error<serde_json::Error>) -> AppError {",
            "field: e.path().to_string(),",
            "message: e.inner().to_string(),",
            // Non-JSON content types keep the 415 contract axum's Json had.
            "StatusCode::UNSUPPORTED_MEDIA_TYPE",
            "code: \"UNSUPPORTED_MEDIA_TYPE\"",
            // The create extractor branches on the payload shape and
            // path-tracks EACH attempt (Bulk|Single semantics preserved).
            "pub struct CreateBody(pub CreateTaskBody);",
            "let body = if value.is_array() {",
            "Vec<CreateTaskRequest> =\n                serde_path_to_error::deserialize(value)",
            "CreateTaskBody::Bulk(items)",
            "CreateTaskBody::Single(item)",
            "CreateBody(body): CreateBody,",
            "#[serde(untagged)]",
        ] {
            assert!(
                out.contains(needle),
                "handler must contain {needle:?}:\n{out}"
            );
        }
        // Update rides the generic path-tracked extractor.
        let mut ctx = base_ctx(Vec::new());
        ctx["has_update"] = json!(true);
        let out = render(&ctx);
        assert!(out.contains("pub struct JsonPathBody<T>(pub T);"), "{out}");
        assert!(
            out.contains("JsonPathBody(body): JsonPathBody<UpdateTaskRequest>,"),
            "{out}"
        );
        // Read-only entities emit neither extractor nor wrapper noise.
        let out = render(&base_ctx(Vec::new()));
        for needle in ["JsonPathBody", "CreateBody", "json_body_rejection"] {
            assert!(
                !out.contains(needle),
                "read-only handler must not emit {needle:?}:\n{out}"
            );
        }
    }

    /// Issue #1001: orderable keys take `filter[x][gte|lte|gt|lt]`, which the
    /// handler flattens into the repository filter map as `x[op]`; an
    /// operator on any other key, an unknown operator, or an unparseable
    /// operand is a 400.
    #[test]
    fn range_filters_are_validated_and_flattened() {
        let mut ctx = base_ctx(Vec::new());
        ctx["filter_fields"] = json!([{"field_name": "due_on"}, {"field_name": "owner_id"}]);
        ctx["filter_value_checks"] = json!([
            {"key": "due_on", "kind": "date", "orderable": true},
            {"key": "owner_id", "kind": "uuid", "orderable": false},
        ]);
        let out = render(&ctx);
        assert!(
            out.contains("const ORDERABLE_FILTER_KEYS: &[&str] = &[\n    \"due_on\",\n];"),
            "{out}"
        );
        for needle in [
            "pub filter: std::collections::HashMap<String, crate::qs_query::FilterParam>,",
            "if !ORDERABLE_FILTER_KEYS.contains(&key.as_str()) {",
            "does not support range operators",
            "matches!(op.as_str(), \"gte\" | \"lte\" | \"gt\" | \"lt\")",
            "entries.push((format!(\"{key}[{op}]\"), value));",
            "if invalid_filter_value(key, value) {",
            "filters.insert(filter_key, value.clone());",
        ] {
            assert!(out.contains(needle), "missing {needle:?}:\n{out}");
        }
    }

    /// Issue #1002: `?fields[task]=a,b` is validated against the response's
    /// members, gates child hydration and strips the rows; absent, the
    /// rows go out unchanged.
    #[test]
    fn sparse_fieldset_is_validated_gated_and_applied() {
        let out = render(&base_ctx(Vec::new()));
        for needle in [
            "pub fields: std::collections::HashMap<String, String>,",
            "(\"fields[task]\" = Option<String>, Query,",
            "let sparse_fields = sparse_fieldset(&params.fields)",
            "TaskResponse::CHILD_FIELDS",
            "if ty != \"task\" {",
            "if !TaskResponse::FIELD_NAMES.contains(&member) {",
            "map.retain(|k, _| k == \"id\" || fields.contains(k));",
            "let results = sparse_data(&results, sparse_fields.as_ref());",
        ] {
            assert!(out.contains(needle), "missing {needle:?}:\n{out}");
        }
    }
}

/// Template decisions resolved in Rust (issue #778 wave 1): the guard
/// presence flags and the `?include=` default-field dedup. These are
/// derivation tests — the template oracle (handler matrix) pins the rendered
/// bytes; this module pins the Rust values the template reads.
#[cfg(test)]
mod template_decisions_tests {
    use super::super::*;

    fn guard(operations: &[&str]) -> crate::ddd::rules::EligibilityGuard {
        crate::ddd::rules::EligibilityGuard {
            rule_name: "PositiveTotal".to_string(),
            fn_name: "task_positive_total".to_string(),
            call_path: "crate::domain::common::rules::task_positive_total".to_string(),
            operations: operations.iter().map(|op| op.to_string()).collect(),
        }
    }

    fn include_path(alias: &str, modules: &[&str]) -> ResolvedIncludePath {
        ResolvedIncludePath {
            alias: alias.to_string(),
            segments: modules
                .iter()
                .map(|module| super::super::super::include_path::IncludeSegment {
                    entity_name: module.to_string(),
                    schema_title: format!("{module}Type"),
                    module_name: module.to_string(),
                    domain: "common".to_string(),
                    table: format!("\"common\".\"{module}\""),
                    fk_column: format!("{module}_id"),
                    reverse_fk_column: "task_id".to_string(),
                    fk_is_required: false,
                    reverse_fk_is_required: false,
                    is_array: false,
                    child_table_override: None,
                })
                .collect(),
            response_rust_type: format!("{alias}Response"),
            fetch_method: format!("fetch_{alias}"),
            batch_fetch_method: format!("fetch_{alias}_batch"),
        }
    }

    #[test]
    fn guard_presence_flags_every_gated_operation() {
        let presence =
            GuardPresence::from_guards(&[guard(&["create", "read", "update", "delete"])]);
        assert_eq!(
            presence,
            GuardPresence {
                create: true,
                read: true,
                update: true,
                delete: true,
            }
        );
    }

    #[test]
    fn guard_presence_is_empty_without_guards() {
        assert_eq!(GuardPresence::from_guards(&[]), GuardPresence::default());
        assert!(!GuardPresence::default().create);
        assert!(!GuardPresence::default().read);
        assert!(!GuardPresence::default().update);
        assert!(!GuardPresence::default().delete);
    }

    #[test]
    fn guard_presence_unions_across_guards_and_ignores_unguarded_operations() {
        // Two rules, disjoint gates; `list`/`search` never guard (row
        // filtering is a documented follow-up) and must not leak a flag.
        let presence = GuardPresence::from_guards(&[
            guard(&["read", "list"]),
            guard(&["update", "delete", "search"]),
        ]);
        assert_eq!(
            presence,
            GuardPresence {
                create: false,
                read: true,
                update: true,
                delete: true,
            }
        );
    }

    #[test]
    fn included_default_fields_dedup_sibling_paths_in_first_occurrence_order() {
        // Two dot paths share the `assignee` first segment; the third is a
        // scalar path. One field per first segment, declaration order.
        let fields = included_default_fields(&[
            include_path("assignee.person", &["assignee", "person"]),
            include_path("assignee.organization", &["assignee", "organization"]),
            include_path("attachments", &["attachment"]),
        ]);
        assert_eq!(
            fields,
            vec!["assignee".to_string(), "attachment".to_string()]
        );
    }

    #[test]
    fn included_default_fields_are_empty_without_paths() {
        assert!(included_default_fields(&[]).is_empty());
        // Defensive: a path with no segments contributes no field.
        let no_segments = ResolvedIncludePath {
            segments: Vec::new(),
            ..include_path("broken", &["task"])
        };
        assert!(included_default_fields(&[no_segments]).is_empty());
    }

    // ── Pre-rendered `Path(…)` bindings (T1.3) ─────────────────────────

    /// The exact strings the template's removed conditional blocks produced,
    /// trailing blank lines included (the oracle pins the rendered bytes; these
    /// pin the derivation).
    #[test]
    fn path_extractors_item_shape_per_depth() {
        let root = path_extractors("root", 0, "task_id");
        assert_eq!(root.item, "\n    Path(id): Path<Uuid>,\n");

        let child = path_extractors("child", 1, "note_id");
        assert_eq!(
            child.item,
            "\n\n    Path((parent_id, id)): Path<(Uuid, Uuid)>,\n\n"
        );

        let grandchild = path_extractors("child", 2, "revision_id");
        assert_eq!(
            grandchild.item,
            "\n\n    Path((_grandparent_id, parent_id, id)): Path<(Uuid, Uuid, Uuid)>,\n\n"
        );

        // A non-`child` role takes the root branch, exactly like the template.
        assert_eq!(
            path_extractors("value_object", 2, "task_id").item,
            root.item
        );
    }

    #[test]
    fn path_extractors_named_item_substitutes_the_path_parameter() {
        assert_eq!(
            path_extractors("root", 0, "task_id").item_named,
            "\n    Path(task_id): Path<Uuid>,\n"
        );
        assert_eq!(
            path_extractors("child", 1, "task_note_id").item_named,
            "\n\n    Path((parent_id, task_note_id)): Path<(Uuid, Uuid)>,\n\n"
        );
        assert_eq!(
            path_extractors("child", 2, "task_note_revision_id").item_named,
            "\n\n    Path((_grandparent_id, parent_id, task_note_revision_id)): Path<(Uuid, Uuid, Uuid)>,\n\n"
        );
    }

    #[test]
    fn path_extractors_collection_is_empty_at_root() {
        // Root collection endpoints (`create`/`list`) bind no path at all, so
        // the template splices nothing and keeps its single blank line.
        let root = path_extractors("root", 0, "task_id");
        assert_eq!(root.collection, "");
        assert_eq!(root.collection_unused, "");

        let child = path_extractors("child", 1, "task_note_id");
        assert_eq!(child.collection, "\n\n    Path(parent_id): Path<Uuid>,\n\n");
        assert_eq!(
            path_extractors("child", 2, "task_note_id").collection,
            "\n\n    Path((_grandparent_id, parent_id)): Path<(Uuid, Uuid)>,\n\n"
        );
    }

    #[test]
    fn path_extractors_collection_unused_per_depth() {
        let child = path_extractors("child", 1, "task_note_id");
        assert_eq!(
            child.collection_unused,
            "\n\n    Path(_parent_id): Path<Uuid>,\n\n"
        );
        assert_eq!(
            path_extractors("child", 2, "task_note_id").collection_unused,
            "\n\n    Path((_grandparent_id, _parent_id)): Path<(Uuid, Uuid)>,\n\n"
        );
    }

    #[test]
    fn path_extractors_item_unused_parent_per_depth() {
        assert_eq!(
            path_extractors("root", 0, "task_id").item_unused_parent,
            "\n    Path(id): Path<Uuid>,\n"
        );
        assert_eq!(
            path_extractors("child", 1, "task_note_id").item_unused_parent,
            "\n\n    Path((_parent_id, id)): Path<(Uuid, Uuid)>,\n\n"
        );
        assert_eq!(
            path_extractors("child", 2, "task_note_id").item_unused_parent,
            "\n\n    Path((_grandparent_id, _parent_id, id)): Path<(Uuid, Uuid, Uuid)>,\n\n"
        );
    }

    #[test]
    fn path_extractors_child_op_add_carries_one_fewer_blank_line() {
        // The child-op `add` arm sits one nesting level deeper, so its own
        // control tags emit the outer blank line: the segment carries one
        // leading blank line, not two.
        assert_eq!(
            path_extractors("child", 1, "task_note_id").child_op_add,
            "\n    Path(parent_id): Path<Uuid>,\n"
        );
        assert_eq!(
            path_extractors("child", 2, "task_note_id").child_op_add,
            "\n    Path((_grandparent_id, parent_id)): Path<(Uuid, Uuid)>,\n"
        );
        // Never emitted for a root entity (the op plane nests the arm).
        assert_eq!(path_extractors("root", 0, "task_id").child_op_add, "");
    }
}
