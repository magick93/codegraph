//! KATs for the one-statement update (issue #1091, Phase 2).

use super::*;
use crate::ddd::repository_emitter::{ChildColumn, JunctionTableInfo, TreeColumn};

fn column(field: &str, nullable: bool) -> TreeColumn {
    TreeColumn {
        field_name: field.into(),
        pg_column_name: field.into(),
        dto_field_name: None,
        rust_type: "String".into(),
        is_nullable: nullable,
        is_entity_ref: false,
        dto_rust_type: None,
        is_workflow_managed: false,
        is_array: false,
        pg_cast: None,
        is_composite_range: false,
        range_bounds: None,
        is_structured_wrapper: false,
        is_media: false,
        collection: Default::default(),
    }
}

fn child_column(name: &str) -> ChildColumn {
    ChildColumn {
        field_name: name.into(),
        pg_column_name: name.into(),
        rust_type: "String".into(),
        is_nullable: false,
        dto_rust_type: None,
        pg_cast: None,
        range_bounds: None,
    }
}

fn child(field: &str, table: &str, fk: &str, grandchildren: Vec<ChildTableInfo>) -> ChildTableInfo {
    ChildTableInfo {
        field_name: field.into(),
        struct_name: format!("Timecard{field}"),
        sql_table_name: table.into(),
        sql_schema_name: "time".into(),
        parent_fk_column: fk.into(),
        is_array: true,
        columns: vec![child_column("note")],
        child_tables: grandchildren,
        is_back_ref: false,
        live_filter: None,
        is_media: false,
        collection: Default::default(),
    }
}

/// `time.timecard`: a label, a clearable memo, items (with allowances) and a
/// project junction.
fn timecard() -> EntityTree {
    let mut tree = crate::composite_range::fixtures::employment();
    tree.entity_name = "Timecard".into();
    tree.schema_name = "time".into();
    tree.table_name = "timecard".into();
    tree.direct_columns = vec![column("label", false), column("memo", true)];
    tree.clearable_fields = ["memo"].map(String::from).into_iter().collect();
    tree.child_tables = vec![child(
        "items",
        "timecard_items",
        "timecard_id",
        vec![child(
            "allowances",
            "timecard_items_allowances",
            "timecard_items_id",
            vec![],
        )],
    )];
    tree.junction_tables = vec![JunctionTableInfo {
        field_name: "projects".into(),
        sql_table_name: "timecard_projects".into(),
        sql_schema_name: "time".into(),
        parent_fk_column: "timecard_id".into(),
        child_fk_column: "project_id".into(),
        is_required: false,
        collection: Default::default(),
    }];
    tree
}

const QUERIES: &str = "\
--! update_timecard (id, label?, memo?, memo_clear)
--- Update an existing timecard.
UPDATE \"time\".\"timecard\"
SET \"label\" = COALESCE(:label::text::text, \"label\"),
    \"memo\" = COALESCE(:memo::text::text, CASE WHEN :memo_clear::boolean THEN NULL ELSE \"memo\" END)
WHERE \"id\" = :id;

--! insert_timecard_timecard_items (id, timecard_id, note)
--- Insert a child row for timecard.
INSERT INTO \"time\".\"timecard_items\" (\"id\", \"timecard_id\", \"note\")
VALUES (:id, :timecard_id, :note::text::text);

--! delete_timecard_timecard_items (timecard_id)
--- Delete child rows for timecard.
DELETE FROM \"time\".\"timecard_items\"
WHERE \"timecard_id\" = :timecard_id;

--! insert_timecard_timecard_items_allowances (id, timecard_items_id, note)
--- Insert a child row for timecard.
INSERT INTO \"time\".\"timecard_items_allowances\" (\"id\", \"timecard_items_id\", \"note\")
VALUES (:id, :timecard_items_id, :note::text::text);

--! link_timecard_timecard_projects (timecard_id, project_id)
--- Link one project_id to a timecard row.
INSERT INTO \"time\".\"timecard_projects\" (\"timecard_id\", \"project_id\")
VALUES (:timecard_id, :project_id);

--! unlink_timecard_timecard_projects (timecard_id)
--- Unlink all ids from a timecard row (update-replace).
DELETE FROM \"time\".\"timecard_projects\"
WHERE \"timecard_id\" = :timecard_id;

";

#[test]
fn query_params_come_from_the_header_without_the_nullable_marker() {
    assert_eq!(
        query_params(QUERIES, "update_timecard").unwrap(),
        ["id", "label", "memo", "memo_clear"]
    );
    assert!(query_params(QUERIES, "update_missing").is_err());
    // The defaults-only create (`INSERT … DEFAULT VALUES`) has no parameter
    // list; a name that only prefixes another query's is not a match.
    let defaults_only =
        "--! create_status : (id)\nINSERT INTO t DEFAULT VALUES\nRETURNING \"id\";\n";
    assert_eq!(
        query_params(defaults_only, "create_status").unwrap(),
        Vec::<String>::new()
    );
    assert!(query_params(defaults_only, "create_stat").is_err());
}

#[test]
fn the_update_function_binds_every_parameter_from_the_patch() {
    let (name, create) =
        update_function(&timecard(), QUERIES, "\"time\".\"cg_get_timecard_v1\"").unwrap();
    assert!(
        name.starts_with("\"time\".\"cg_update_timecard_v"),
        "{name}"
    );
    // Scalars and the clear flag read their parameter's key; the row is the id.
    for bound in [
        "COALESCE((p_patch->>'label')::text::text",
        "(p_patch->>'memo_clear')::boolean",
        "WHERE \"id\" = p_id",
    ] {
        assert!(create.contains(bound), "missing `{bound}`:\n{create}");
    }
    // Every placeholder is bound.
    for placeholder in [
        ":label",
        ":memo",
        ":id",
        ":timecard_id",
        ":project_id",
        ":note",
    ] {
        assert!(
            !create.contains(&format!("{placeholder}:")),
            "{placeholder} left:\n{create}"
        );
        assert!(
            !create.contains(&format!("{placeholder},")),
            "{placeholder} left:\n{create}"
        );
        assert!(
            !create.contains(&format!("{placeholder})")),
            "{placeholder} left:\n{create}"
        );
    }
    // No row updated (missing, deleted or not visible) answers NULL.
    assert!(create.contains("GET DIAGNOSTICS v_n = ROW_COUNT;"));
    assert!(create.contains("IF v_n = 0 THEN\n        RETURN NULL;"));
    // A child table and a junction are replaced only when the patch carries them.
    assert!(create.contains("IF p_patch ? 'items' THEN"), "{create}");
    assert!(create.contains("IF p_patch ? 'projects' THEN"), "{create}");
    // Child rows get fresh ids; a grandchild hangs off its parent row's id.
    assert!(create.contains("v_c0 := gen_random_uuid();"), "{create}");
    assert!(
        create.contains("VALUES (v_c1, v_c0, (r1.value->>'note')::text::text)"),
        "{create}"
    );
    assert!(
        create.contains("VALUES (p_id, ((r2.value #>> '{}')::uuid))"),
        "{create}"
    );
    // The result is the GET function's aggregate of the updated row, with
    // the pre-write aggregate under `previous` when `p_previous` asked for it.
    assert!(
        create.contains(
            "RETURN \"time\".\"cg_get_timecard_v1\"(p_session, p_id, false)\n        \
             || CASE WHEN v_previous IS NULL THEN '{}'::jsonb\n                \
             ELSE jsonb_build_object('previous', v_previous) END;"
        ),
        "{create}"
    );
    assert!(create.contains("(p_session jsonb, p_id uuid, p_patch jsonb, p_previous boolean)"));
    let previous = create
        .find("IF p_previous THEN\n        v_previous := \"time\".\"cg_get_timecard_v1\"(p_session, p_id, false);")
        .expect("the pre-write read");
    assert!(
        previous < create.find("UPDATE").expect("the update"),
        "{create}"
    );
    // The session goes in first, as in every read.
    assert!(create.find("set_config('role', 'app_user', true)") < create.find("UPDATE"));
}

#[test]
fn an_update_the_json_transport_cannot_carry_keeps_the_expanded_path() {
    assert!(update_shape_supported(&timecard()));
    let mut ranged = timecard();
    ranged.direct_columns = crate::composite_range::fixtures::employment().direct_columns;
    assert!(!update_shape_supported(&ranged), "a composite range");
    let mut array = timecard();
    array.direct_columns[1].rust_type = "Vec<String>".into();
    assert!(!update_shape_supported(&array), "an array column");
    let mut wrapped = timecard();
    wrapped.direct_columns[0].is_structured_wrapper = true;
    assert!(!update_shape_supported(&wrapped), "a structured wrapper");
    let mut contained = timecard();
    contained.child_tables[0].is_back_ref = true;
    assert!(!update_shape_supported(&contained), "a contained entity");
    let mut append_only = timecard();
    append_only.append_only = true;
    assert!(!update_shape_supported(&append_only), "append-only");
    let mut no_update = timecard();
    no_update.has_update = false;
    assert!(!update_shape_supported(&no_update), "no update");
}

#[test]
fn the_patch_carries_the_update_queries_parameters() {
    let tree = timecard();
    let keys = crate::ddd::update_patch::patch_keys(&tree);
    let mut scalars = query_params(QUERIES, "update_timecard").unwrap();
    scalars.retain(|p| p != "id");
    assert_eq!(keys[..scalars.len()], scalars[..], "{keys:?}");
    assert_eq!(keys[scalars.len()..], ["items", "projects"]);
    let mut code = crate::code_writer::CodeWriter::new();
    crate::ddd::update_patch::emit_update_patch(&tree, &mut code);
    let rust = code.into_string();
    assert!(
        rust.contains("fn timecard_update_patch(cmd: &UpdateTimecardRequest)"),
        "{rust}"
    );
    // The adapter's own bind expressions, so both paths send the same text.
    assert!(
        rust.contains("if let Some(v) = cmd.label.as_ref().map(|v| v.to_string())"),
        "{rust}"
    );
    assert!(rust.contains("if matches!(cmd.memo, Some(None))"), "{rust}");
    assert!(
        rust.contains(
            "row.insert(\"note\".to_string(), serde_json::json!(item1.note.to_string()))"
        ),
        "{rust}"
    );
}

#[test]
fn a_versioned_update_checks_the_lock_before_writing() {
    // Issue #1091: the function reads the live row's version under a row
    // lock, returns `stale_version` (writing nothing) for a stale
    // `p_expected`, then runs the bump query's own body and the update.
    let mut tree = timecard();
    tree.optimistic_lock = true;
    let mut queries = QUERIES.to_string();
    queries.push_str(&format!(
        "--! bump_version_timecard (id) : (previous)\n--- Bump.\n{};\n\n",
        crate::db::lock_version::bump_sql("\"time\".\"timecard\"", ":id", None)
    ));
    let (_, create) = update_function(&tree, &queries, "\"time\".\"cg_get_timecard_v1\"")
        .expect("the update function");
    assert!(
        create.contains(
            "(p_session jsonb, p_id uuid, p_patch jsonb, p_expected bigint, p_previous boolean)"
        ),
        "{create}"
    );
    let lock = create
        .find("SELECT \"lock_version\" INTO v_prev FROM \"time\".\"timecard\" WHERE \"id\" = p_id FOR UPDATE;")
        .expect("the locked version read");
    let stale = create
        .find("IF p_expected IS NOT NULL AND p_expected <> v_prev THEN\n        RETURN jsonb_build_object('stale_version', v_prev);")
        .expect("the stale refusal");
    let bump = create
        .find("UPDATE \"time\".\"timecard\" SET \"lock_version\" = \"lock_version\" + 1 WHERE \"id\" = p_id RETURNING \"lock_version\" - 1 AS \"previous\" INTO v_prev;")
        .expect("the bump");
    let write = create
        .find("UPDATE \"time\".\"timecard\"\n")
        .expect("the update body");
    // The pre-write read follows the lock (and the stale refusal).
    let previous = create
        .find("IF p_previous THEN")
        .expect("the pre-write read");
    assert!(
        lock < stale && stale < previous && previous < bump && bump < write,
        "{create}"
    );
    // The unversioned function is unchanged: no expected version, no lock read.
    let (_, plain) = update_function(&timecard(), QUERIES, "\"time\".\"cg_get_timecard_v1\"")
        .expect("the update function");
    assert!(
        !plain.contains("p_expected") && !plain.contains("lock_version"),
        "{plain}"
    );
}

const CREATE_QUERIES: &str = "\
--! create_timecard (label, memo?) : (id)
--- Create a new timecard.
INSERT INTO \"time\".\"timecard\" (\"label\", \"memo\")
VALUES (:label::text::text, :memo::text::text)
RETURNING \"id\";

--! delete_timecard (id)
--- Delete a timecard.
DELETE FROM \"time\".\"timecard\"
WHERE \"id\" = :id;

";

#[test]
fn the_create_function_inserts_the_row_its_children_and_links() {
    let queries = format!("{QUERIES}{CREATE_QUERIES}");
    let (name, create) =
        create_function(&timecard(), &queries, "\"time\".\"cg_get_timecard_v1\"").unwrap();
    assert!(
        name.starts_with("\"time\".\"cg_create_timecard_v"),
        "{name}"
    );
    assert!(
        create.contains("(p_session jsonb, p_body jsonb)"),
        "{create}"
    );
    // The create query's own body, each parameter read from the body, the
    // new id captured.
    assert!(
        create.contains("VALUES ((p_body->>'label')::text::text, (p_body->>'memo')::text::text)"),
        "{create}"
    );
    assert!(create.contains("RETURNING \"id\" INTO v_id;"), "{create}");
    // Every child row and link hangs off the new id; nothing is guarded by a
    // patch key (a create writes what it carries).
    assert!(!create.contains("p_body ?"), "{create}");
    assert!(
        create.contains("VALUES (v_c0, v_id, (r0.value->>'note')::text::text)"),
        "{create}"
    );
    assert!(
        create.contains("VALUES (v_id, ((r2.value #>> '{}')::uuid))"),
        "{create}"
    );
    assert!(
        create.contains("RETURN \"time\".\"cg_get_timecard_v1\"(p_session, v_id, false);"),
        "{create}"
    );
    assert!(create.find("set_config('role', 'app_user', true)") < create.find("INSERT"));
}

/// Issue #1091: the bulk create runs the single create's steps per item,
/// each inside its own `BEGIN … EXCEPTION` block, after ONE session install.
#[test]
fn the_bulk_create_runs_each_item_in_its_own_subtransaction() {
    let queries = format!("{QUERIES}{CREATE_QUERIES}");
    let get = "\"time\".\"cg_get_timecard_v1\"";
    let (name, bulk) = bulk_create_function(&timecard(), &queries, get).unwrap();
    assert!(
        name.starts_with("\"time\".\"cg_bulk_create_timecard_v"),
        "{name}"
    );
    assert!(bulk.contains("(p_session jsonb, p_items jsonb)"), "{bulk}");
    assert_eq!(
        bulk.matches("set_config('role', 'app_user', true)").count(),
        1
    );
    assert!(bulk.contains("v_body := p_items->i;"), "{bulk}");
    // The single create's steps, reading the item instead of `p_body`.
    let (_, single) = create_function(&timecard(), &queries, get).unwrap();
    assert!(!bulk.contains("p_body"), "{bulk}");
    for step in [
        "(v_body->>'label')::text::text",
        "RETURNING \"id\" INTO v_id;",
        "VALUES (v_c0, v_id, (r0.value->>'note')::text::text)",
        "coalesce(v_body->'",
    ] {
        assert!(bulk.contains(step), "missing {step}: {bulk}");
    }
    assert!(
        single.contains("(p_body->>'label')::text::text"),
        "{single}"
    );
    let begin = bulk.find("        BEGIN\n").expect("per-item block");
    let insert = bulk.find("INSERT").expect("insert");
    let except = bulk.find("EXCEPTION WHEN OTHERS THEN").expect("handler");
    assert!(begin < insert && insert < except, "{bulk}");
    assert!(
        bulk.contains("GET STACKED DIAGNOSTICS v_code = RETURNED_SQLSTATE, v_msg = MESSAGE_TEXT, v_con = CONSTRAINT_NAME;"),
        "{bulk}"
    );
    assert!(
        bulk.contains(&format!(
            "jsonb_build_object('ok', {get}(p_session, v_id, false))"
        )),
        "{bulk}"
    );
    assert!(bulk.contains("RETURN v_out;"), "{bulk}");
}

#[test]
fn a_child_entity_create_takes_the_parent_id() {
    let mut tree = timecard();
    tree.parent_ref = Some("worker_id".into());
    let queries = format!(
        "{QUERIES}--! create_timecard (label, memo?, parent_id) : (id)\n--- Create.\n\
         INSERT INTO \"time\".\"timecard\" (\"label\", \"memo\", \"worker_id\")\n\
         VALUES (:label::text::text, :memo::text::text, :parent_id)\nRETURNING \"id\";\n\n"
    );
    let (_, create) = create_function(&tree, &queries, "\"time\".\"cg_get_timecard_v1\"").unwrap();
    assert!(
        create.contains("(p_session jsonb, p_body jsonb, p_parent_id uuid)"),
        "{create}"
    );
    assert!(
        create.contains("(p_body->>'memo')::text::text, p_parent_id)"),
        "{create}"
    );
}

#[test]
fn the_delete_function_reports_whether_a_row_was_deleted() {
    let queries = format!("{QUERIES}{CREATE_QUERIES}");
    let (name, create) = delete_function(&timecard(), &queries).unwrap();
    assert!(
        name.starts_with("\"time\".\"cg_delete_timecard_v"),
        "{name}"
    );
    assert!(create.contains("(p_session jsonb, p_id uuid)"), "{create}");
    assert!(create.contains("WHERE \"id\" = p_id;"), "{create}");
    assert!(
        create.contains("GET DIAGNOSTICS v_n = ROW_COUNT;"),
        "{create}"
    );
    assert!(create.contains("RETURN to_jsonb(v_n > 0);"), "{create}");
}

#[test]
fn create_and_delete_keep_the_expanded_path_for_shapes_they_cannot_carry() {
    assert!(create_shape_supported(&timecard()));
    let mut wrapped = timecard();
    wrapped.direct_columns[0].is_structured_wrapper = true;
    assert!(!create_shape_supported(&wrapped), "a structured wrapper");
    let mut no_create = timecard();
    no_create.has_create = false;
    assert!(!create_shape_supported(&no_create), "no create");
    // An append-only entity still creates in one statement.
    let mut append_only = timecard();
    append_only.append_only = true;
    assert!(create_shape_supported(&append_only));

    let mut deletable = timecard();
    deletable.has_delete = true;
    assert!(delete_shape_supported(&deletable));
    let mut no_delete = timecard();
    no_delete.has_delete = false;
    assert!(!delete_shape_supported(&no_delete), "no delete");
    let mut propagated = deletable;
    propagated
        .propagation
        .hard
        .push(crate::lifecycle_propagation::PropagationStep {
            table: "\"time\".\"shift\"".into(),
            fk: "timecard_id".into(),
            action: crate::lifecycle_propagation::ContainedAction::Delete,
        });
    assert!(!delete_shape_supported(&propagated), "a propagation step");
}

#[test]
fn the_create_body_carries_every_create_parameter() {
    let tree = timecard();
    let entries = crate::ddd::update_patch::create_bind_entries(&tree);
    let params: Vec<String> = entries.iter().map(|(p, _)| p.clone()).collect();
    let queries = format!("{QUERIES}{CREATE_QUERIES}");
    assert_eq!(params, query_params(&queries, "create_timecard").unwrap());
    let mut code = crate::code_writer::CodeWriter::new();
    crate::ddd::update_patch::emit_create_body(&tree, &mut code);
    let rust = code.into_string();
    assert!(
        rust.contains("fn timecard_create_body(cmd: &CreateTimecardRequest)"),
        "{rust}"
    );
    assert!(
        rust.contains(
            "body.insert(\"label\".to_string(), serde_json::json!(cmd.label.to_string()));"
        ),
        "{rust}"
    );
    assert!(
        rust.contains("body.insert(\"memo\".to_string(), serde_json::json!(cmd.memo.as_ref().map(|v| v.to_string())));"),
        "{rust}"
    );
    assert!(rust.contains("cmd.items.iter()"), "{rust}");
    assert!(
        rust.contains("if let Some(ids) = &cmd.projects {"),
        "{rust}"
    );
}

/// An entity with nothing to write (a codelist-shaped root: no columns,
/// children or links) still gets warning-free builders: no `mut`, the
/// request bound `_`.
#[test]
fn builders_for_an_entity_with_nothing_to_write_are_warning_free() {
    let mut tree = timecard();
    tree.direct_columns.clear();
    tree.child_tables.clear();
    tree.junction_tables.clear();
    for emit in [
        crate::ddd::update_patch::emit_update_patch as fn(&_, &mut _),
        crate::ddd::update_patch::emit_create_body,
    ] {
        let mut code = crate::code_writer::CodeWriter::new();
        emit(&tree, &mut code);
        let rust = code.into_string();
        assert!(rust.contains("    let _ = cmd;\n"), "{rust}");
        assert!(!rust.contains("let mut"), "{rust}");
    }
}

/// Many updates are the single update function per item, each rolling back
/// alone; a versioned entity's unconditional update passes no version.
#[test]
fn the_bulk_update_calls_the_update_function_per_item() {
    use crate::db::statement_fns_batch::{bulk_update_function, bulk_update_query_sql};
    let update = "\"time\".\"cg_update_timecard_v1\"";
    let mut tree = timecard();
    tree.optimistic_lock = false;
    let (name, plain) = bulk_update_function(&tree, update);
    tree.optimistic_lock = true;
    let (_, versioned) = bulk_update_function(&tree, update);

    assert!(
        name.starts_with("\"time\".\"cg_bulk_update_timecard_v"),
        "{name}"
    );
    assert!(
        plain.contains("(p_session, (p_items->i->>'id')::uuid, p_items->i->'patch', false)"),
        "{plain}"
    );
    assert!(
        versioned.contains("p_items->i->'patch', NULL, false)"),
        "{versioned}"
    );
    let begin = plain.find("        BEGIN\n").expect("per-item block");
    let call = plain.find(update).expect("the update");
    let except = plain.find("EXCEPTION WHEN OTHERS THEN").expect("handler");
    assert!(begin < call && call < except, "{plain}");
    assert!(plain.contains("RETURN v_out;"), "{plain}");
    let query = bulk_update_query_sql(&tree, &name);
    assert!(
        query.starts_with("--! cg_bulk_update_timecard (session, items) : (results)\n"),
        "{query}"
    );
}
