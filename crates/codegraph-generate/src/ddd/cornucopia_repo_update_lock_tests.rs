//! Unit KATs for the cornucopia half of the single-valued child invariant
//! (issue #852).
//!
//! The SeaORM leg takes an explicit `SELECT … FOR UPDATE` before replacing a
//! single-valued child. The cornucopia adapter needs none, for one reason:
//! its parent `update_{entity}` statement runs unconditionally BEFORE the
//! child DELETE + INSERT and takes the parent's row lock (it is a no-op touch
//! when nothing is updatable). These KATs pin that ordering, because a
//! refactor that moved the child replace above the parent UPDATE, or skipped
//! the UPDATE for a scalar-less request, would bring the race back without
//! failing anything else.

use super::*;

fn child(field: &str, is_array: bool) -> ChildTableInfo {
    ChildTableInfo {
        field_name: field.to_string(),
        struct_name: format!("Task{field}"),
        sql_table_name: format!("task_{field}"),
        sql_schema_name: "common".to_string(),
        parent_fk_column: "task_id".to_string(),
        is_array,
        columns: vec![ChildColumn {
            field_name: "note".to_string(),
            pg_column_name: "note".to_string(),
            rust_type: "String".to_string(),
            is_nullable: true,
            dto_rust_type: None,
            pg_cast: None,
            range_bounds: None,
        }],
        child_tables: vec![],
        is_back_ref: false,
        live_filter: None,
        is_media: false,
        collection: Default::default(),
    }
}

/// A tree with NO updatable direct columns — the shape where the SeaORM
/// ActiveModel update issues no SQL, and so the shape the cornucopia leg must
/// still lock on.
fn tree(children: Vec<ChildTableInfo>) -> EntityTree {
    EntityTree {
        entity_name: "Task".into(),
        module_name: "task".into(),
        schema_name: "common".into(),
        table_name: "task".into(),
        entity_module: "common_task".into(),
        namespace: None,
        direct_columns: vec![],
        child_tables: children,
        junction_tables: vec![],
        has_create: true,
        has_read: true,
        has_update: true,
        has_delete: false,
        has_list: true,
        has_workflow: false,
        has_fts: false,
        has_embeddings: false,
        fts_language: "english".into(),
        is_auditable: false,
        soft_delete_override: None,
        deleted_visible_by_default: false,
        lifecycle_ops: Default::default(),
        contained_adds: Vec::new(),
        propagation: Default::default(),
        clearable_fields: Default::default(),
        optimistic_lock: false,
        pipelined_reads: false,
        append_only: false,
        filter_fields: vec![],
        nested_filter_fields: vec![],
        parent_ref: None,
        hierarchy_field: None,
        tree_include: vec![],
        design_finders: vec![],
    }
}

fn update_body(tree: &EntityTree) -> String {
    let mut code = CodeWriter::new();
    emit_adapter_update(tree, &mut code);
    code.as_str().to_string()
}

/// The parent UPDATE (the row lock) is emitted for a scalar-less request and
/// precedes every child DELETE, the single-valued one included.
#[test]
fn parent_update_precedes_every_child_replace() {
    let body = update_body(&tree(vec![child("items", true), child("profile", false)]));
    let update = body
        .find("task::update_task().bind(tx, &id).await")
        .unwrap_or_else(|| panic!("unconditional parent UPDATE:\n{body}"));
    let first_delete = body
        .find("::delete_task_")
        .unwrap_or_else(|| panic!("child delete:\n{body}"));
    let single_delete = body
        .find("task::delete_task_task_profile().bind(tx, &id)")
        .unwrap_or_else(|| panic!("single-valued child delete:\n{body}"));
    assert!(update < first_delete, "{body}");
    assert!(update < single_delete, "{body}");
    // The single-valued replace stays DELETE + INSERT (grandchildren hang off
    // the child id, so an upsert keeping the old id is not the fix).
    let insert = body
        .find("task::insert_task_task_profile().bind(")
        .unwrap_or_else(|| panic!("single-valued child insert:\n{body}"));
    assert!(single_delete < insert, "{body}");
}
