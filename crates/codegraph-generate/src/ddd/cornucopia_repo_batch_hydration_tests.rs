//! Unit KATs for batched child hydration (issue #997).
//!
//! On Workers + Hyperdrive every statement is a remote round trip, so a list
//! page that reads its children per parent row (and its grandchildren per
//! child row) costs minutes. The adapter must issue a number of statements
//! that does NOT grow with the row count: the page, then ONE `= ANY(...)`
//! statement per child table at any depth, grouped in memory. These KATs pin
//! that shape on a two-level tree (root → items → allowances).

use super::*;

fn column(name: &str) -> ChildColumn {
    ChildColumn {
        field_name: name.to_string(),
        pg_column_name: name.to_string(),
        rust_type: "String".to_string(),
        is_nullable: true,
        dto_rust_type: None,
        pg_cast: None,
        range_bounds: None,
    }
}

fn child(
    field: &str,
    table: &str,
    fk: &str,
    columns: Vec<ChildColumn>,
    grandchildren: Vec<ChildTableInfo>,
) -> ChildTableInfo {
    ChildTableInfo {
        field_name: field.to_string(),
        struct_name: format!("Timecard{field}"),
        sql_table_name: table.to_string(),
        sql_schema_name: "time".to_string(),
        parent_fk_column: fk.to_string(),
        is_array: true,
        columns,
        child_tables: grandchildren,
        is_back_ref: false,
        live_filter: None,
        is_media: false,
        collection: Default::default(),
    }
}

fn tree(children: Vec<ChildTableInfo>) -> EntityTree {
    EntityTree {
        entity_name: "Timecard".into(),
        module_name: "timecard".into(),
        schema_name: "time".into(),
        table_name: "timecard".into(),
        entity_module: "time_timecard".into(),
        namespace: None,
        direct_columns: vec![],
        child_tables: children,
        junction_tables: vec![],
        has_create: false,
        has_read: true,
        has_update: false,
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

/// root → items (note) → allowances (code); root → rates (label).
fn two_level_tree() -> EntityTree {
    let allowances = child(
        "allowances",
        "timecard_items_allowances",
        "timecard_items_id",
        vec![column("code")],
        vec![],
    );
    let items = child(
        "items",
        "timecard_items",
        "timecard_id",
        vec![column("note")],
        vec![allowances],
    );
    let rates = child(
        "rates",
        "timecard_rates",
        "timecard_id",
        vec![column("label")],
        vec![],
    );
    tree(vec![items, rates])
}

fn list_body(tree: &EntityTree) -> String {
    let mut code = CodeWriter::new();
    emit_adapter_list(tree, &mut code, ListSort::default());
    code.as_str().to_string()
}

fn find_by_id_body(tree: &EntityTree) -> String {
    let mut code = CodeWriter::new();
    emit_adapter_find_by_id(tree, &mut code);
    code.as_str().to_string()
}

const ITEMS_BATCH: &str =
    "timecard::list_timecard_timecard_items_batch().bind(db, &hydrate_ids).all().await";
const ALLOWANCES_BATCH: &str =
    "timecard::list_timecard_timecard_items_allowances_batch().bind(db, &child_ids).all().await";
const RATES_BATCH: &str =
    "timecard::list_timecard_timecard_rates_batch().bind(db, &hydrate_ids).all().await";

/// The page loop reads nothing: every child level is loaded ONCE before it,
/// so the statement count is 2 (count + page) + one per child table.
#[test]
fn list_page_statement_count_is_constant_in_the_row_count() {
    let body = list_body(&two_level_tree());
    let loop_at = body
        .find("for row in rows {")
        .unwrap_or_else(|| panic!("list iterates the loaded page:\n{body}"));
    let (before, inside) = body.split_at(loop_at);
    assert!(
        !inside.contains(".bind(db"),
        "no statement may run inside the row loop (issue #997):\n{body}"
    );
    for batch in [ITEMS_BATCH, ALLOWANCES_BATCH, RATES_BATCH] {
        assert_eq!(
            before.matches(batch).count(),
            1,
            "`{batch}` runs exactly once per page:\n{body}"
        );
    }
    assert_eq!(
        body.matches(".bind(db").count(),
        5,
        "count + page + three child tables:\n{body}"
    );
    assert!(
        !body.contains("list_timecard_timecard_items().bind")
            && !body.contains("list_timecard_timecard_items_allowances().bind"),
        "the per-parent child reads are gone from the list path:\n{body}"
    );
}

/// The grandchild level is keyed by the child rows and grouped in memory;
/// each response takes its own slice out of the prefetched maps.
#[test]
fn grandchildren_are_grouped_by_their_parent_child_row() {
    let body = list_body(&two_level_tree());
    for needle in [
        "let child_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();",
        "allowances_by_parent.entry(child_row.batch_parent_id).or_default().push(TimecardallowancesResponse {",
        "let allowances_rows = allowances_by_parent.remove(&child_row.id).unwrap_or_default();",
        "items_by_parent.entry(child_row.batch_parent_id).or_default().push(TimecarditemsResponse {",
        "let items_rows = items_by_parent.remove(&row.id).unwrap_or_default();",
        "let rates_rows = rates_by_parent.remove(&row.id).unwrap_or_default();",
        "let hydrate_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();",
    ] {
        assert!(body.contains(needle), "missing `{needle}`:\n{body}");
    }
}

/// A get of one aggregate reads each child table once, never once per child
/// row (issue #997 item 2).
#[test]
fn find_by_id_reads_each_child_table_once() {
    let body = find_by_id_body(&two_level_tree());
    assert!(
        body.contains("let hydrate_ids: Vec<Uuid> = Vec::from([row.id]);"),
        "{body}"
    );
    for batch in [ITEMS_BATCH, ALLOWANCES_BATCH, RATES_BATCH] {
        assert_eq!(body.matches(batch).count(), 1, "`{batch}`:\n{body}");
    }
    assert_eq!(
        body.matches(".bind(db").count(),
        4,
        "get + three child tables:\n{body}"
    );
    let child_loop = body.find("for child_row in rows {").expect("child loop");
    let rest = &body[child_loop..];
    let loop_end = rest.find("\n            }\n").unwrap_or(rest.len());
    assert!(
        !rest[..loop_end].contains(".bind(db"),
        "no statement inside a child-row loop:\n{body}"
    );
}

/// An entity with no children keeps its pre-#997 shape: no prefetch at all.
#[test]
fn childless_entity_emits_no_prefetch() {
    let empty = tree(vec![]);
    for body in [list_body(&empty), find_by_id_body(&empty)] {
        assert!(
            !body.contains("hydrate_ids") && !body.contains("_by_parent"),
            "{body}"
        );
    }
}

/// Issue #1002: a sparse-fieldset list reads only the child collections the
/// fieldset names. Each top-level batch is gated on `children` (`None` =
/// all); a grandchild level runs inside its parent's gate, so skipping
/// `items` skips `allowances` too. A get stays ungated.
#[test]
fn list_child_reads_are_gated_by_the_sparse_fieldset() {
    let list = list_body(&two_level_tree());
    assert!(
        list.contains("children: Option<&std::collections::HashSet<String>>,"),
        "{list}"
    );
    for field in ["items", "rates"] {
        let gate = format!(
            "if !hydrate_ids.is_empty() && children.is_none_or(|c| c.contains(\"{field}\")) {{"
        );
        assert_eq!(list.matches(&gate).count(), 1, "`{gate}`:\n{list}");
    }
    assert!(
        list.contains("if !child_ids.is_empty() {"),
        "the grandchild level is gated by its parent only:\n{list}"
    );
    let get = find_by_id_body(&two_level_tree());
    assert!(
        !get.contains("children"),
        "a get hydrates everything:\n{get}"
    );
}

/// A childless list has nothing to gate but still takes the parameter.
#[test]
fn childless_list_ignores_the_sparse_fieldset() {
    let list = list_body(&tree(vec![]));
    assert!(list.contains("let _ = children;"), "{list}");
}

/// Issue #1086: with `db_pipelining` on, the reads of one child level go out
/// together in ONE `try_join!` (one round trip); the next level follows. With
/// it off the level keeps its sequential statements byte for byte.
#[test]
fn a_child_level_reads_in_one_round_trip_when_pipelined() {
    let mut pipelined = two_level_tree();
    pipelined.pipelined_reads = true;
    let body = list_body(&pipelined);
    assert_eq!(body.matches("futures::try_join!(").count(), 1, "{body}");
    let join = &body[body.find("futures::try_join!(").unwrap()..];
    let join = &join[..join.find(").map_err(db_err)?;").unwrap()];
    assert!(
        join.contains("list_timecard_timecard_items_batch()"),
        "{join}"
    );
    assert!(
        join.contains("list_timecard_timecard_rates_batch()"),
        "{join}"
    );
    // The grandchild level depends on the item ids: read after, not joined.
    assert!(!join.contains("timecard_items_allowances"), "{join}");
    assert!(body.contains("if let Some(rows) = items_batch {"), "{body}");

    let sequential = list_body(&two_level_tree());
    assert!(!sequential.contains("try_join!"), "{sequential}");
    assert!(
        sequential.contains("let rows = timecard::list_timecard_timecard_items_batch()"),
        "{sequential}"
    );
}
