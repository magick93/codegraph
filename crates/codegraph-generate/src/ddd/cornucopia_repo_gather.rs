//! The gather methods of the cornucopia repository adapter (issue #1091,
//! Phase 3 part A): `gather_{op}` calls the op's generated gather function
//! (`db::statement_fns_gather`) and decodes the record — hydrated by the
//! one-statement GET's emitter — and each read model's row, built into its
//! DTO by the expanded adapter's own expressions.

use crate::code_writer::{CodeWriter, wln};
use crate::db::statement_fns::aggregate_reads;
use crate::db::statement_fns_gather::GatherPlan;

use super::cornucopia_repo::qmod;
use super::cornucopia_repo_hydrate::emit_response_expr_from_aggregate;
use super::repository_emitter::EntityTree;

/// One `gather_{op}` adapter method per plan.
pub(crate) fn emit_adapter_gathers(tree: &EntityTree, plans: &[GatherPlan], code: &mut CodeWriter) {
    let entity = &tree.entity_name;
    for plan in plans {
        let gathered = plan.struct_name(entity);
        wln!(code);
        wln!(
            code,
            "    /// `{}` as ONE generated statement function call (issue #1091): the\n\
             \x20   /// record, its children and the read models `{}` evaluates over.\n\
             \x20   async fn {}(\n\
             \x20       &self,\n\
             \x20       db: &C,\n\
             \x20       session: &str,\n\
             \x20       id: Uuid,\n\
             \x20   ) -> Result<Option<({entity}Response, super::repository::{gathered})>, Box<dyn std::error::Error + Send + Sync>> {{",
            plan.method(),
            plan.op_snake,
            plan.method(),
        );
        wln!(
            code,
            "        let Some(value) = {}::{}().bind(db, &session, &id).one().await.map_err(db_err)? else {{",
            qmod(tree),
            plan.query_name(tree)
        );
        wln!(code, "            return Ok(None);");
        wln!(code, "        }};");
        emit_decode_gather(tree, plan, code);
        wln!(code, "        Ok(Some((response, gathered)))");
        wln!(code, "    }}");
        if plan.all {
            super::cornucopia_repo_batch::emit_load_all(
                tree,
                code,
                &plan.many_method(),
                &plan.many_query_name(tree),
                &format!("({entity}Response, super::repository::{gathered})"),
                "(response, gathered)",
                |code| emit_decode_gather(tree, plan, code),
            );
        }
    }
}

/// Decode `value` into `response` and `gathered`.
fn emit_decode_gather(tree: &EntityTree, plan: &GatherPlan, code: &mut CodeWriter) {
    let gathered = plan.struct_name(&tree.entity_name);
    let mutability = if aggregate_reads(tree).is_empty() {
        ""
    } else {
        "mut "
    };
    wln!(
        code,
        "        let {mutability}aggregate: {} = serde_json::from_value(value)\n\
         \x20           .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {{ Box::new(e) }})?;",
        decode_struct(tree, plan)
    );
    wln!(code, "        let row = aggregate.root;");
    emit_response_expr_from_aggregate(tree, code, "row", "        ", "let response = ");
    wln!(code, "        ;");
    wln!(
        code,
        "        let gathered = super::repository::{gathered} {{"
    );
    for read in &plan.reads {
        wln!(
            code,
            "            {}: match aggregate.rm_{} {{",
            read.method,
            read.method
        );
        wln!(code, "                Some(row) => Some({} {{", read.dto);
        for (field, expr) in &read.build {
            wln!(code, "                    {field}: {expr},");
        }
        wln!(code, "                }}),");
        wln!(code, "                None => None,");
        wln!(code, "            }},");
    }
    wln!(code, "        }};");
}

/// The decoded gather of `plan`.
fn decode_struct(tree: &EntityTree, plan: &GatherPlan) -> String {
    format!(
        "{}{}Gather",
        tree.entity_name,
        codegraph_naming::to_pascal_case(&plan.op_snake)
    )
}

/// The decoded row of a read model (its columns as the JSON carries them).
fn row_struct(tree: &EntityTree, method: &str) -> String {
    format!(
        "{}{}GatherRow",
        tree.entity_name,
        codegraph_naming::to_pascal_case(method)
    )
}

/// The decode structs: one per gather (the GET aggregate's fields plus each
/// read model's row) and one row struct per distinct read model.
pub(crate) fn emit_gather_structs(tree: &EntityTree, plans: &[GatherPlan], code: &mut CodeWriter) {
    let mut rows: Vec<&crate::db::statement_fns_gather::GatherRead> = Vec::new();
    for plan in plans {
        wln!(code);
        wln!(
            code,
            "/// One-statement gather (issue #1091): the decoded `{}` result.",
            plan.query_name(tree)
        );
        wln!(code, "#[derive(serde::Deserialize)]");
        wln!(code, "struct {} {{", decode_struct(tree, plan));
        wln!(
            code,
            "    root: {}::{},",
            qmod(tree),
            crate::db::statement_fns::row_struct(&format!("get_{}", tree.table_name))
        );
        for read in aggregate_reads(tree) {
            wln!(
                code,
                "    {}: Vec<{}::{}>,",
                read.query,
                qmod(tree),
                crate::db::statement_fns::row_struct(&read.query)
            );
        }
        for read in &plan.reads {
            wln!(
                code,
                "    rm_{}: Option<{}>,",
                read.method,
                row_struct(tree, &read.method)
            );
            if !rows.iter().any(|r| r.method == read.method) {
                rows.push(read);
            }
        }
        wln!(code, "}}");
    }
    for read in rows {
        wln!(code);
        wln!(
            code,
            "/// A `{}` row inside a gather (issue #1091).",
            read.method
        );
        wln!(code, "#[derive(serde::Deserialize)]");
        wln!(code, "struct {} {{", row_struct(tree, &read.method));
        for (field, ty) in &read.fields {
            wln!(code, "    {field}: {ty},");
        }
        wln!(code, "}}");
    }
}
