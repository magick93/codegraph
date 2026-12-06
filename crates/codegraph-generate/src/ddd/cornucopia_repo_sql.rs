//! DD10 checked SQL read models on the cornucopia repository adapter
//! (pherolang#505). The statement itself is rendered by
//! `db::cornucopia_queries` from the [`SqlPlan`] that
//! [`crate::ddd::repository_sql`] lowers; this module emits the adapter
//! method that binds its parameters and builds the DTO from each row.

use crate::code_writer::{CodeWriter, wln};
use crate::ddd::repository_emitter::EntityTree;
use crate::ddd::repository_sql::SqlPlan;

use super::cornucopia_repo::qmod;

/// Emit one DD10 checked SQL read model's adapter method: bind the
/// parameters in placeholder order and build the DTO from each row. The
/// statement (rendered by `db::cornucopia_queries`) already casts every
/// column to its member's type, so the row fields map one to one. A
/// one-column statement returns the bare scalar (cornucopia's single-column
/// rule), so a single-member DTO is built from the row value itself
/// (issue #984).
pub(crate) fn emit_adapter_sql_query(
    tree: &EntityTree,
    finder: &crate::ddd::design::DesignFinder,
    plan: &SqlPlan,
    code: &mut CodeWriter,
) {
    use crate::ddd::repository_sql::{bind_expr, field_expr, value_expr};

    let qmod = qmod(tree);
    let fn_name = format!(
        "{}_{}",
        finder.method_name,
        codegraph_naming::to_snake_case(&tree.entity_name)
    );
    wln!(code);
    wln!(
        code,
        "    /// Checked SQL read model `{}` ({}), declared in the .ddd design.",
        finder.name,
        plan.path
    );
    if !plan.capabilities.is_empty() {
        wln!(
            code,
            "    /// Read capability: {}.",
            plan.capabilities.join(", ")
        );
    }
    wln!(code, "    async fn {}(", finder.method_name);
    wln!(code, "        &self,");
    wln!(code, "        db: &C,");
    for param in &finder.params {
        wln!(code, "        {}: {},", param.name, param.rust_type);
    }
    let ret = if finder.returns_many {
        format!("Vec<{}>", finder.return_rust_type)
    } else {
        format!("Option<{}>", finder.return_rust_type)
    };
    wln!(
        code,
        "    ) -> Result<{ret}, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    let binds: Vec<String> = plan.binds.iter().map(bind_expr).collect();
    let bind_args = if binds.is_empty() {
        String::new()
    } else {
        format!(", {}", binds.join(", "))
    };
    let build = |code: &mut CodeWriter, pad: &str| {
        wln!(code, "{pad}{} {{", plan.dto);
        let scalar = plan.columns.len() == 1;
        for column in &plan.columns {
            let value = if scalar {
                value_expr(column, "row")
            } else {
                field_expr(column, "row")
            };
            wln!(code, "{pad}    {}: {value},", column.field);
        }
        wln!(code, "{pad}}}");
    };
    if finder.returns_many {
        wln!(
            code,
            "        let rows = {qmod}::{fn_name}().bind(db{bind_args}).all().await.map_err(db_err)?;"
        );
        wln!(
            code,
            "        let mut items = Vec::with_capacity(rows.len());"
        );
        wln!(code, "        for row in rows {{");
        wln!(code, "            items.push(");
        build(code, "                ");
        wln!(code, "            );");
        wln!(code, "        }}");
        wln!(code, "        Ok(items)");
    } else {
        wln!(
            code,
            "        let Some(row) = {qmod}::{fn_name}().bind(db{bind_args}).opt().await.map_err(db_err)? else {{"
        );
        wln!(code, "            return Ok(None);");
        wln!(code, "        }};");
        wln!(code, "        Ok(Some(");
        build(code, "            ");
        wln!(code, "        ))");
    }
    wln!(code, "    }}");
}
