//! The cornucopia adapter's one-statement GET (issue #1091).
//!
//! `find_aggregate_by_id` calls the generated statement function
//! (`crate::db::statement_fns`) through the unit's function connection: one
//! statement that installs the session and returns the row with every child
//! level as JSON. The JSON decodes into cornucopia's own row structs (they
//! derive `Deserialize`), and the response is hydrated by the same emitter
//! as `find_by_id`, reading each child level from the decoded rows instead
//! of a batched query.

use crate::code_writer::{CodeWriter, wln};
use crate::db::statement_fns::{aggregate_reads, get_query_name, row_struct};

use super::cornucopia_repo::qmod;
use super::cornucopia_repo_hydrate::emit_response_expr_from_aggregate;
use super::repository_emitter::EntityTree;

/// The decoded statement function: the root row (`get_{e}`'s row struct)
/// and one field per batched read, named after its query.
pub(super) fn emit_aggregate_struct(tree: &EntityTree, code: &mut CodeWriter) {
    let qmod = qmod(tree);
    let entity = &tree.entity_name;
    wln!(code);
    wln!(
        code,
        "/// One-statement GET (issue #1091): the decoded `{}` result.",
        get_query_name(tree)
    );
    wln!(code, "#[derive(serde::Deserialize)]");
    wln!(code, "struct {entity}Aggregate {{");
    wln!(
        code,
        "    root: {qmod}::{},",
        row_struct(&format!("get_{}", tree.table_name))
    );
    for read in aggregate_reads(tree) {
        wln!(
            code,
            "    {}: Vec<{qmod}::{}>,",
            read.query,
            row_struct(&read.query)
        );
    }
    wln!(code, "}}");
}

/// `find_aggregate_by_id(db, session, id[, include_deleted])`.
pub(super) fn emit_adapter_find_aggregate(tree: &EntityTree, code: &mut CodeWriter) {
    let entity = &tree.entity_name;
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn find_aggregate_by_id(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       session: &str,\n\
         \x20       id: Uuid,"
    );
    let include_deleted = if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
        "include_deleted"
    } else {
        "false"
    };
    wln!(
        code,
        "    ) -> Result<Option<{entity}Response>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(
        code,
        "        let Some(value) = {qmod}::{}().bind(db, &session, &id, &{include_deleted}).one().await.map_err(db_err)? else {{",
        get_query_name(tree)
    );
    wln!(code, "            return Ok(None);");
    wln!(code, "        }};");
    let mutability = if aggregate_reads(tree).is_empty() {
        ""
    } else {
        "mut "
    };
    wln!(
        code,
        "        let {mutability}aggregate: {entity}Aggregate = serde_json::from_value(value)\n\
         \x20           .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {{ Box::new(e) }})?;"
    );
    wln!(code, "        let row = aggregate.root;");
    emit_response_expr_from_aggregate(tree, code, "row", "        ", "        Ok(Some(");
    wln!(code, "        ))");
    wln!(code, "    }}");
}
