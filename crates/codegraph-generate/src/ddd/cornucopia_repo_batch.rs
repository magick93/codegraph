//! The adapter methods of the ops that run on many records
//! (`db::statement_fns_batch`): the load of a list of ids and the bulk update,
//! each ONE statement, hydrated by the single methods' own emitters.

use crate::code_writer::{CodeWriter, wln};
use crate::db::statement_fns_batch::{bulk_update_query_name, get_all_query_name};

use super::cornucopia_repo::qmod;
use super::cornucopia_repo_aggregate::{emit_decode, emit_item_outcomes};
use super::cornucopia_repo_hydrate::emit_response_expr_from_aggregate;
use super::repository_emitter::EntityTree;

/// `find_all_by_id` and `bulk_update_aggregate`.
pub(crate) fn emit_adapter_batch(tree: &EntityTree, code: &mut CodeWriter) {
    let entity = &tree.entity_name;
    emit_load_all(
        tree,
        code,
        "find_all_by_id",
        &get_all_query_name(tree),
        &format!("{entity}Response"),
        "response",
        |code| {
            emit_decode(code, tree, "Aggregate");
            wln!(code, "        let row = aggregate.root;");
            emit_response_expr_from_aggregate(tree, code, "row", "        ", "let response = ");
            wln!(code, "        ;");
        },
    );
    wln!(code);
    wln!(code, "    #[allow(clippy::type_complexity)]");
    wln!(
        code,
        "    async fn bulk_update_aggregate(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       session: &str,\n\
         \x20       items: &[(Uuid, Update{entity}Request)],\n\
         \x20   ) -> Result<Vec<Result<Option<{entity}Response>, (Option<String>, String, Option<String>)>>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(
        code,
        "        let items = serde_json::Value::Array(\n\
         \x20           items.iter().map(|(id, cmd)| serde_json::json!({{ \"id\": id, \"patch\": {}(cmd) }})).collect(),\n\
         \x20       ).to_string();",
        super::update_patch::patch_fn_name(tree)
    );
    wln!(
        code,
        "        let value = {}::{}().bind(db, &session, &items).one().await.map_err(db_err)?;",
        qmod(tree),
        bulk_update_query_name(tree)
    );
    emit_item_outcomes(tree, code);
}

/// `{method}(db, session, ids)`: the query's row per id, in order, each
/// decoded by `decode` (which reads `value`) into `answer`.
pub(crate) fn emit_load_all(
    tree: &EntityTree,
    code: &mut CodeWriter,
    method: &str,
    query: &str,
    item: &str,
    answer: &str,
    decode: impl Fn(&mut CodeWriter),
) {
    wln!(code);
    wln!(
        code,
        "    async fn {method}(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       session: &str,\n\
         \x20       ids: &[Uuid],\n\
         \x20   ) -> Result<Vec<Option<{item}>>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(
        code,
        "        let ids = serde_json::json!(ids).to_string();"
    );
    wln!(
        code,
        "        let rows = {}::{query}().bind(db, &session, &ids).all().await.map_err(db_err)?;",
        qmod(tree)
    );
    wln!(
        code,
        "        let mut records = Vec::with_capacity(rows.len());"
    );
    wln!(code, "        for value in rows {{");
    wln!(code, "        let Some(value) = value else {{");
    wln!(code, "            records.push(None);");
    wln!(code, "            continue;");
    wln!(code, "        }};");
    decode(code);
    wln!(code, "        records.push(Some({answer}));");
    wln!(code, "        }}");
    wln!(code, "        Ok(records)");
    wln!(code, "    }}");
}
