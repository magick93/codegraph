//! Unit KATs for the batched child reads (issue #997): every child table, at
//! any depth, carries a `list_{e}_{child}_batch` twin keyed by
//! `batch_parent_id` over `= ANY(:parent_ids::uuid[])`, beside the unchanged
//! per-parent `list_{e}_{child}`.

use super::*;
use crate::ddd::repository_emitter::ChildColumn;

fn child(table: &str, fk: &str, grandchildren: Vec<ChildTableInfo>) -> ChildTableInfo {
    ChildTableInfo {
        field_name: "items".to_string(),
        struct_name: "TimecardItems".to_string(),
        sql_table_name: table.to_string(),
        sql_schema_name: "time".to_string(),
        parent_fk_column: fk.to_string(),
        is_array: true,
        columns: vec![ChildColumn {
            field_name: "note".to_string(),
            pg_column_name: "note".to_string(),
            rust_type: "String".to_string(),
            is_nullable: true,
            dto_rust_type: None,
            pg_cast: None,
            range_bounds: None,
        }],
        child_tables: grandchildren,
        is_back_ref: false,
        live_filter: None,
        is_media: false,
        collection: Default::default(),
    }
}

#[test]
fn every_child_level_carries_a_batched_read() {
    let grandchild = child("timecard_items_allowances", "timecard_items_id", vec![]);
    let items = child("timecard_items", "timecard_id", vec![grandchild]);
    let mut sql = String::new();
    write_child_queries(&mut sql, "time", "timecard", &items);

    for expected in [
        "--! list_timecard_timecard_items (timecard_id) : (id, note?)",
        "--! list_timecard_timecard_items_batch (parent_ids) : (id, batch_parent_id, note?)\n\
         --- Child rows for many timecard parents in one round trip.\n\
         SELECT \"id\", \"timecard_id\" AS \"batch_parent_id\", \"note\"::text\n\
         FROM \"time\".\"timecard_items\"\n\
         WHERE \"timecard_id\" = ANY(:parent_ids::uuid[]);",
        "--! list_timecard_timecard_items_allowances_batch (parent_ids) : (id, batch_parent_id, note?)",
        "WHERE \"timecard_items_id\" = ANY(:parent_ids::uuid[]);",
    ] {
        assert!(sql.contains(expected), "missing `{expected}`:\n{sql}");
    }
}

#[test]
fn column_less_child_batch_still_keys_by_parent() {
    let mut items = child(
        "timecard_items",
        "timecard_id",
        vec![child(
            "timecard_items_allowances",
            "timecard_items_id",
            vec![],
        )],
    );
    items.columns.clear();
    let mut sql = String::new();
    write_child_queries(&mut sql, "time", "timecard", &items);
    assert!(
        sql.contains(
            "--! list_timecard_timecard_items_batch (parent_ids) : (id, batch_parent_id)\n\
             --- Child rows for many timecard parents in one round trip.\n\
             SELECT \"id\", \"timecard_id\" AS \"batch_parent_id\"\n"
        ),
        "{sql}"
    );
}
