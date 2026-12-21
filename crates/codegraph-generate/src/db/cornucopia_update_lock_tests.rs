//! Unit KATs for the `update_{entity}` statement the cornucopia adapter's
//! parent-row lock rides on (issue #852).
//!
//! The adapter calls `update_{entity}` before every single-valued child
//! replace, so the statement must exist for EVERY updatable tree — including
//! one with no writable direct columns, where it is the no-op touch that
//! exists only to take the row lock. Append-only trees have no update path at
//! all, so they emit none.

use super::*;

fn tree(append_only: bool) -> EntityTree {
    EntityTree {
        entity_name: "Task".into(),
        module_name: "task".into(),
        schema_name: "common".into(),
        table_name: "task".into(),
        entity_module: "common_task".into(),
        namespace: None,
        direct_columns: vec![],
        child_tables: vec![],
        junction_tables: vec![],
        has_create: true,
        has_read: true,
        has_update: !append_only,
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
        append_only,
        filter_fields: vec![],
        nested_filter_fields: vec![],
        parent_ref: None,
        hierarchy_field: None,
        tree_include: vec![],
        design_finders: vec![],
    }
}

fn update_sql(tree: &EntityTree) -> String {
    let mut sql = String::new();
    write_update_query(
        &mut sql,
        "common.\"task\"",
        "task",
        tree,
        None,
        &std::collections::HashMap::new(),
    );
    sql
}

/// No writable column still yields an `update_task (id)` statement that
/// touches the row (and so takes its lock).
#[test]
fn scalar_less_tree_keeps_the_no_op_touch() {
    let sql = update_sql(&tree(false));
    assert!(sql.contains("--! update_task (id)"), "{sql}");
    assert!(sql.contains("WHERE \"id\" = :id;"), "{sql}");
}

/// Append-only trees never update, so they emit no statement.
#[test]
fn append_only_tree_emits_no_update() {
    assert_eq!(update_sql(&tree(true)), "");
}
