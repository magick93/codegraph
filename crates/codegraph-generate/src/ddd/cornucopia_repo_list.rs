//! The `list` method of the cornucopia repository adapter, split out of
//! `cornucopia_repo.rs` (issue #751 file budget).

use super::cornucopia_repo::{emit_response_expr_prefetched, qmod};
use super::repository_emitter::EntityTree;
use crate::code_writer::{CodeWriter, wln};

/// The sort surface of an entity's `list`.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ListSort {
    /// The repository trait's `list` takes a `sort` (the ux sort plan is not
    /// empty).
    pub(super) param: bool,
    /// `list_{e}_sorted` exists: some sortable field maps to a column.
    pub(super) query: bool,
}

/// Emit list: paged rows + count.
pub(super) fn emit_adapter_list(tree: &EntityTree, code: &mut CodeWriter, sort: ListSort) {
    let entity_name = &tree.entity_name;
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn list(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       page: u64,\n\
         \x20       page_size: u64,\n\
         \x20       filters: &std::collections::HashMap<String, String>,"
    );
    if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
    }
    if sort.param {
        wln!(code, "        sort: Option<(String, bool)>,");
    }
    wln!(
        code,
        "        children: Option<&std::collections::HashSet<String>>,"
    );
    wln!(
        code,
        "    ) -> Result<(Vec<{entity_name}Response>, u64), Box<dyn std::error::Error + Send + Sync>> {{"
    );
    if sort.param && !sort.query {
        // No sortable field maps to a column: accepted and ignored, as on
        // SeaORM.
        wln!(code, "        let _ = sort;");
    }
    // Issue #999: `page` is 0-based (the handler's default, and SeaORM's
    // `fetch_page`) — page 0 is the first page.
    wln!(
        code,
        "        let offset = page.saturating_mul(page_size) as i64;"
    );
    wln!(code, "        let page_size_i = page_size as i64;");
    // Issue #999: every filter is an optional parameter of the list AND the
    // count, so paging and `total` describe the filtered set. One derivation
    // gives the SQL and these binds (cornucopia binds in first-occurrence
    // order: the WHERE parameters, then `page_size`, `offset`).
    let filters = crate::db::cornucopia_list_filters::list_filter_params(tree);
    for f in &filters {
        wln!(
            code,
            "        let {param}: Option<String> = filters.get(\"{key}\").cloned();",
            param = f.param,
            key = f.filter_key,
        );
    }
    if filters.is_empty() {
        wln!(code, "        let _ = filters;");
    }
    let filter_binds: String = filters.iter().map(|f| format!(", &{}", f.param)).collect();
    let snake = &tree.table_name;
    let count_call = |suffix: &str| {
        format!(
            "{qmod}::count_{snake}{suffix}().bind(db{filter_binds}).one().await.map_err(db_err)? as u64"
        )
    };
    // Append-only (#284): no deleted_at column — no include_deleted param,
    // single count/list query, no audit columns in the response.
    if tree.is_auditable {
        wln!(code, "        let total = if include_deleted {{");
        wln!(code, "            {}", count_call("_including_deleted"));
        wln!(code, "        }} else {{");
        wln!(code, "            {}", count_call(""));
        wln!(code, "        }};");
    } else {
        wln!(code, "        let total = {};", count_call(""));
    }
    wln!(code, "        let mut items = Vec::new();");
    if sort.query {
        emit_sorted_page(tree, code, &filter_binds);
    }
    if tree.is_auditable {
        wln!(code, "        if include_deleted {{");
        emit_list_page_loop_head(
            tree,
            code,
            "_including_deleted",
            &filter_binds,
            "            ",
        );
        emit_response_expr_prefetched(
            tree,
            code,
            "row",
            "                    ",
            "                    let resp = ",
        );
        wln!(code, "                    ;");
        wln!(code, "                    items.push(resp);");
        wln!(code, "            }}");
        wln!(code, "        }} else {{");
        emit_list_page_loop_head(tree, code, "", &filter_binds, "            ");
        emit_response_expr_prefetched(
            tree,
            code,
            "row",
            "                    ",
            "                    let resp = ",
        );
        wln!(code, "                    ;");
        wln!(code, "                    items.push(resp);");
        wln!(code, "            }}");
        wln!(code, "        }}");
    } else {
        emit_list_page_loop_head(tree, code, "", &filter_binds, "        ");
        emit_response_expr_prefetched(
            tree,
            code,
            "row",
            "                ",
            "                let resp = ",
        );
        wln!(code, "                ;");
        wln!(code, "                items.push(resp);");
        wln!(code, "            }}");
    }
    wln!(code, "        Ok((items, total))");
    wln!(code, "    }}");
}

/// Emit the sorted page (issue #1153): `list_{e}_sorted` binds in
/// first-occurrence order — filters, `include_deleted`, `sort`,
/// `descending`, `page_size`, `offset`.
fn emit_sorted_page(tree: &EntityTree, code: &mut CodeWriter, filter_binds: &str) {
    let qmod = qmod(tree);
    let snake = &tree.table_name;
    let deleted_bind = if tree.soft_delete().is_some() {
        ", &include_deleted"
    } else {
        ""
    };
    wln!(code, "        if let Some((sort, descending)) = sort {{");
    wln!(
        code,
        "            let rows = {qmod}::list_{snake}_sorted().bind(db{filter_binds}{deleted_bind}, &sort, &descending, &page_size_i, &offset).all().await.map_err(db_err)?;"
    );
    super::cornucopia_repo_hydrate::emit_rows_prefetch_gated(
        tree,
        code,
        "rows",
        "            ",
        "children",
    );
    wln!(code, "            for row in rows {{");
    emit_response_expr_prefetched(
        tree,
        code,
        "row",
        "                ",
        "                let resp = ",
    );
    wln!(code, "                ;");
    wln!(code, "                items.push(resp);");
    wln!(code, "            }}");
    wln!(code, "            return Ok((items, total));");
    wln!(code, "        }}");
}

/// Open a list page loop (issues #997/#999): load the FILTERED page and
/// every child level ONCE, then `for row in rows {`. The page's statement
/// count is constant in its row count.
fn emit_list_page_loop_head(
    tree: &EntityTree,
    code: &mut CodeWriter,
    suffix: &str,
    filter_binds: &str,
    pad: &str,
) {
    let qmod = qmod(tree);
    let snake = &tree.table_name;
    wln!(
        code,
        "{pad}let rows = {qmod}::list_{snake}{suffix}().bind(db{filter_binds}, &page_size_i, &offset).all().await.map_err(db_err)?;"
    );
    // Issue #1002: the list's sparse fieldset gates each child read.
    super::cornucopia_repo_hydrate::emit_rows_prefetch_gated(tree, code, "rows", pad, "children");
    wln!(code, "{pad}for row in rows {{");
}
