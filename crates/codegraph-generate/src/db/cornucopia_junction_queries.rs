//! Junction-table queries for the cornucopia plane (issue #539), split out
//! of `cornucopia_queries.rs` (issue #751 file budget).

use super::cornucopia_queries::snake_name;
use crate::ddd::repository_emitter::{EntityTree, JunctionTableInfo};

/// Emit list/link/unlink queries for a junction (array-of-entity-ref `refers`)
/// table (issue #539). The cornucopia path previously had NO junction writer:
/// the DDL created the table, the DTO accepted the ids, and every create/update
/// silently dropped them. The adapter calls these on create (link per id),
/// update (unlink + re-link), and response construction (list).
pub(super) fn write_junction_queries(sql: &mut String, tree: &EntityTree, j: &JunctionTableInfo) {
    let entity_name = snake_name(tree);
    let table = format!("\"{}\".\"{}\"", j.sql_schema_name, j.sql_table_name);
    let pfk = &j.parent_fk_column;
    let cfk = &j.child_fk_column;
    sql.push_str(&format!(
        "--! list_{entity}_{junction} ({pfk}) : ({cfk})\n\
         --- Linked ids for {entity}.{field}.\n\
         SELECT \"{cfk}\"\n\
         FROM {table}\n\
         WHERE \"{pfk}\" = :{pfk}\n\
         ORDER BY \"created_at\";\n\n\
         --! list_{entity}_{junction}_batch (parent_ids) : (batch_parent_id, {cfk})\n\
         --- Linked ids for many {entity} rows in one round trip (issue #997).\n\
         SELECT \"{pfk}\" AS \"batch_parent_id\", \"{cfk}\"\n\
         FROM {table}\n\
         WHERE \"{pfk}\" = ANY(:parent_ids::uuid[])\n\
         ORDER BY \"created_at\";\n\n\
         --! link_{entity}_{junction} ({pfk}, {cfk})\n\
         --- Link one {cfk} to a {entity} row.\n\
         INSERT INTO {table} (\"{pfk}\", \"{cfk}\")\n\
         VALUES (:{pfk}, :{cfk}){on_conflict};\n\n\
         --! unlink_{entity}_{junction} ({pfk})\n\
         --- Unlink all ids from a {entity} row (update-replace).\n\
         DELETE FROM {table}\n\
         WHERE \"{pfk}\" = :{pfk};\n\n",
        entity = entity_name,
        junction = j.sql_table_name,
        field = j.field_name,
        table = table,
        pfk = pfk,
        cfk = cfk,
        // Issue #664: a set / unique-list link is set-aware (dedupe on write).
        on_conflict = if j.collection.is_distinct() {
            format!("\nON CONFLICT (\"{pfk}\", \"{cfk}\") DO NOTHING")
        } else {
            String::new()
        },
    ));
}
