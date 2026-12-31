//! Many records in one statement.
//!
//! A hand-written operation body (issue #1115) that runs a generated decision
//! op on N records made two statements per record: the gather and the update.
//! Behind Hyperdrive statements reach Postgres one after another however they
//! are sent (issue #1090), so the time grew with N. For the update ops of an
//! entity that has decision ops, in a domain that holds such a body, this
//! module adds the three statements `service_ops_{op}_in` needs:
//!
//! - `cg_gathers_{e}_{op}` / `cg_gets_{e}`: the op's gather function (or
//!   the GET function) called once per id inside ONE statement, in the ids'
//!   order. No second body: the rows are the single op's own.
//! - `cg_bulk_update_{e}(p_session, p_items)`: the update function per item,
//!   each in its own subtransaction, answering like the bulk create.
//!
//! Cornucopia only, like the gather (`BodyRenderContext::gather`).

use std::fmt::Write as _;

use super::statement_fns::{SESSION_INSTALL, definition_returning, function_name};
use super::statement_fns_gather::GatherPlan;
use crate::ddd::repository_emitter::EntityTree;

/// What the entity's service ops load in one statement (issue #1091): the
/// gather plans, and whether some op also runs on many records.
#[derive(Debug, Clone, Default)]
pub struct EntityGathers {
    pub plans: Vec<GatherPlan>,
    /// Some op of the entity has the many-record form.
    pub batch: bool,
}

/// The cornucopia query answering the GET aggregate of every id.
#[must_use]
pub fn get_all_query_name(tree: &EntityTree) -> String {
    format!("cg_gets_{}", tree.table_name)
}

/// The cornucopia query calling the bulk update function.
#[must_use]
pub fn bulk_update_query_name(tree: &EntityTree) -> String {
    format!("cg_bulk_update_{}", tree.table_name)
}

/// `function(session, id, false)` for every id of `:ids` (a JSON array of
/// ids), in their order; `NULL` for one the session cannot see.
fn per_id_query(query: &str, function: &str, what: &str) -> String {
    format!(
        "--! {query} (session, ids) : (aggregate?)\n\
         --- {what} of many records in one statement, in the order asked.\n\
         SELECT {function}(:session::text::jsonb, i.id::uuid, false) AS \"aggregate\"\n\
         FROM jsonb_array_elements_text(:ids::text::jsonb) WITH ORDINALITY AS i(id, place)\n\
         ORDER BY i.place;\n\n"
    )
}

/// The query running `plan`'s gather function for every id.
#[must_use]
pub fn gather_all_query_sql(tree: &EntityTree, plan: &GatherPlan, function: &str) -> String {
    per_id_query(
        &plan.many_query_name(tree),
        function,
        &format!("The gather of `{}`", plan.op_snake),
    )
}

/// The query running the GET function for every id.
#[must_use]
pub fn get_all_query_sql(tree: &EntityTree, function: &str) -> String {
    per_id_query(&get_all_query_name(tree), function, "The GET")
}

/// The bulk update function: `(p_session jsonb, p_items jsonb)`, items
/// `{"id", "patch"}`, → one entry per item, in order: `{"ok": <what the
/// update function returned>}` or `{"err": {"code", "message",
/// "constraint"}}`. An item that fails rolls back alone. Returns its
/// qualified name and definition.
#[must_use]
pub fn bulk_update_function(tree: &EntityTree, update_function: &str) -> (String, String) {
    let expected = if tree.optimistic_lock { "NULL, " } else { "" };
    let mut body = String::from(SESSION_INSTALL);
    let _ = write!(
        body,
        "    FOR i IN 0 .. coalesce(jsonb_array_length(p_items), 0) - 1 LOOP\n\
         \x20       BEGIN\n\
         \x20           v_out := v_out || jsonb_build_array(jsonb_build_object('ok', {update_function}(p_session, (p_items->i->>'id')::uuid, p_items->i->'patch', {expected}false)));\n\
         \x20       EXCEPTION WHEN OTHERS THEN\n\
         \x20           GET STACKED DIAGNOSTICS v_code = RETURNED_SQLSTATE, v_msg = MESSAGE_TEXT, v_con = CONSTRAINT_NAME;\n\
         \x20           v_out := v_out || jsonb_build_array(jsonb_build_object('err', jsonb_build_object('code', v_code, 'message', v_msg, 'constraint', nullif(v_con, ''))));\n\
         \x20       END;\n\
         \x20   END LOOP;\n"
    );
    let definition = definition_returning(
        "(p_session jsonb, p_items jsonb)",
        "    v_out jsonb := '[]'::jsonb;\n    v_code text;\n    v_msg text;\n    v_con text;\n",
        &body,
        "v_out",
    );
    (
        function_name(
            tree,
            &format!("cg_bulk_update_{}", tree.table_name),
            &definition,
        ),
        definition,
    )
}

/// The query calling the bulk update function.
#[must_use]
pub fn bulk_update_query_sql(tree: &EntityTree, function: &str) -> String {
    format!(
        "--! {query} (session, items) : (results)\n\
         --- Many updates in one statement, each in its own subtransaction; one result per item.\n\
         SELECT {function}(:session::text::jsonb, :items::text::jsonb) AS \"results\";\n\n",
        query = bulk_update_query_name(tree),
    )
}
