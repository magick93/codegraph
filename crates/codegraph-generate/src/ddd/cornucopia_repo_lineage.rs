//! Append-only lineage on the cornucopia repository adapter (issue #284
//! slice B part 2) — the twin of the SeaORM emitter's
//! `repository_emitter::lineage`. Both read the method set from
//! [`EntityTree::lineage`] and the SQL from
//! `db::cornucopia_queries::write_lineage_queries`, so the trait and both
//! impls cannot disagree. Semantics: [`crate::lineage`].

use crate::code_writer::{CodeWriter, wln};
use crate::ddd::repository_emitter::{EntityTree, Lineage};

use super::cornucopia_repo::{
    emit_adapter_create_like, emit_response_expr, emit_response_expr_prefetched,
    emit_rows_prefetch, qmod,
};

pub(crate) fn emit_adapter_lineage(tree: &EntityTree, code: &mut CodeWriter) {
    let Some(Lineage { root }) = tree.lineage() else {
        return;
    };
    let entity_name = &tree.entity_name;
    let snake = codegraph_naming::to_snake_case(entity_name);
    let qmod = qmod(tree);

    emit_adapter_create_like(tree, true, code);

    wln!(code);
    wln!(
        code,
        "    /// Snapshots superseding `predecessor_id`, oldest first (append-only lineage)."
    );
    wln!(code, "    async fn successors_of(");
    wln!(code, "        &self,");
    wln!(code, "        db: &C,");
    wln!(code, "        predecessor_id: Uuid,");
    wln!(
        code,
        "    ) -> Result<Vec<{entity_name}Response>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(code, "        let mut items = Vec::new();");
    wln!(
        code,
        "        let rows = {qmod}::successors_of_{snake}().bind(db, &predecessor_id).all().await.map_err(db_err)?;"
    );
    emit_rows_prefetch(tree, code, "rows", "        ");
    wln!(code, "        for row in rows {{");
    emit_response_expr_prefetched(tree, code, "row", "            ", "            let resp = ");
    wln!(code, "            ;");
    wln!(code, "            items.push(resp);");
    wln!(code, "        }}");
    wln!(code, "        Ok(items)");
    wln!(code, "    }}");

    let Some(root) = root else {
        return;
    };
    let param = &root.field_name;
    for as_of in [false, true] {
        wln!(code);
        if as_of {
            wln!(
                code,
                "    /// The newest snapshot for `{param}` created at or before `as_of` (append-only lineage)."
            );
            wln!(code, "    async fn as_of(");
        } else {
            wln!(
                code,
                "    /// The newest snapshot for `{param}` (append-only lineage)."
            );
            wln!(code, "    async fn latest_for_root(");
        }
        wln!(code, "        &self,");
        wln!(code, "        db: &C,");
        wln!(code, "        {param}: Uuid,");
        if as_of {
            wln!(code, "        as_of: chrono::DateTime<chrono::Utc>,");
        }
        wln!(
            code,
            "    ) -> Result<Option<{entity_name}Response>, Box<dyn std::error::Error + Send + Sync>> {{"
        );
        let (query, binds) = if as_of {
            // Bound as text and cast in SQL (`:as_of::text::timestamptz`),
            // so the adapter needs no chrono feature on the queries crate.
            wln!(code, "        let as_of_text = as_of.to_rfc3339();");
            (format!("as_of_{snake}"), format!("&{param}, &as_of_text"))
        } else {
            (format!("latest_for_root_{snake}"), format!("&{param}"))
        };
        wln!(
            code,
            "        let response = if let Some(row) = {qmod}::{query}().bind(db, {binds}).opt().await.map_err(db_err)? {{"
        );
        emit_response_expr(tree, code, "row", "            ", "            Some(");
        wln!(code, "            )");
        wln!(code, "        }} else {{");
        wln!(code, "            None");
        wln!(code, "        }};");
        wln!(code, "        Ok(response)");
        wln!(code, "    }}");
    }
}
