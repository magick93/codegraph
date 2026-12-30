use crate::code_writer::{CodeWriter, wln};
use crate::filter_fields::NestedFilterFieldInfo;

use super::child::emit_child_reads;
use super::dto::{emit_child_field_population, emit_entity_to_dto_field};
use super::helpers::q;
use super::junction::{emit_junction_field_population, emit_junction_reads};
use super::{EntityTree, RepositoryImplEmitter, UxSortColumn};

/// Emit the sort-aware ORDER BY for the list query (issue #306): the
/// validated sort column — schema/table/column fully quoted through
/// `sea_query::Alias` — in the requested direction, followed by a
/// deterministic `, id ASC` tiebreaker so pagination is stable under
/// non-unique sort keys. The else arm is the default
/// `created_at DESC, id DESC` (rows of one transaction share `created_at`,
/// issue #1144).
pub(crate) fn emit_sort_ordering(
    tree: &EntityTree,
    sort_columns: &[UxSortColumn],
    code: &mut CodeWriter,
) {
    wln!(
        code,
        "        let query = if let Some((sort_field, sort_desc)) = sort {{"
    );
    wln!(code, "            let dir = if sort_desc {{");
    wln!(code, "                sea_orm::sea_query::Order::Desc");
    wln!(code, "            }} else {{");
    wln!(code, "                sea_orm::sea_query::Order::Asc");
    wln!(code, "            }};");
    wln!(code, "            let mut ordered = query;");
    wln!(code, "            match sort_field.as_str() {{");
    for col in sort_columns {
        wln!(code, "                \"{key}\" => {{", key = col.key);
        if let Some(bound) = col.range_bound {
            // A composite range bound (issue #1051): identifiers are
            // generator constants, quoted here because `Expr::cust` takes
            // raw SQL.
            wln!(
                code,
                "                    ordered = ordered.order_by(sea_orm::sea_query::Expr::cust(\"{bound}(\\\"{schema}\\\".\\\"{table}\\\".\\\"{column}\\\")\"), dir);",
                schema = tree.schema_name,
                table = tree.table_name,
                column = col.column
            );
        } else {
            wln!(
                code,
                "                    ordered = ordered.order_by(sea_orm::sea_query::Expr::col((sea_orm::sea_query::Alias::new(\"{schema}\"), sea_orm::sea_query::Alias::new(\"{table}\"), sea_orm::sea_query::Alias::new(\"{column}\"))), dir);",
                schema = tree.schema_name,
                table = tree.table_name,
                column = col.column
            );
        }
        wln!(code, "                }}");
    }
    wln!(code, "                _ => {{}}");
    wln!(code, "            }}");
    wln!(
        code,
        "            ordered.order_by_asc(sea_orm::sea_query::Expr::col((sea_orm::sea_query::Alias::new(\"{schema}\"), sea_orm::sea_query::Alias::new(\"{table}\"), sea_orm::sea_query::Alias::new(\"id\"))))",
        schema = tree.schema_name,
        table = tree.table_name
    );
    wln!(code, "        }} else {{");
    wln!(
        code,
        "            query.order_by_desc(crate::entity::{entity}::Column::CreatedAt).order_by_desc(crate::entity::{entity}::Column::Id)",
        entity = tree.entity_module
    );
    wln!(code, "        }};");
}

/// Emit type-safe value parsing for a nested filter field and return the
/// Rust expression that holds the parsed value (e.g. `"parsed"` or `"val.clone()"`).
///
/// Covers the same type surface as `typed_value_expr()` used for direct-column filters:
/// Uuid, i32, i64, f32, f64, bool, Decimal, NaiveDate, DateTime<Utc>, and String fallback.
fn emit_nested_filter_parse(code: &mut CodeWriter, nf: &NestedFilterFieldInfo) -> &'static str {
    emit_typed_filter_parse(code, &nf.filter_key, &nf.rust_type)
}

/// Emit type-safe parsing of `val` (the filter value for `key`, of the
/// column's `rust_type`) and return the expression holding the parsed value.
/// Shared by direct, range (issue #1001) and nested filters, so every one of
/// them binds a typed value — never a string compared to a date column.
fn emit_typed_filter_parse(code: &mut CodeWriter, key: &str, rust_type: &str) -> &'static str {
    // Strip Option<> wrapper for type matching — all FK columns are nullable.
    let base_type = rust_type
        .strip_prefix("Option<")
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(rust_type);
    match base_type {
        "Uuid" | "uuid::Uuid" => {
            wln!(
                code,
                "            let parsed = uuid::Uuid::parse_str(val).map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid UUID for filter '{key}': {{e}}\")))?;",
            );
            "parsed"
        }
        // Entity reference types (e.g. "OrganizationType") — always UUID FK columns.
        ty if ty.ends_with("Type") && ty.chars().next().is_some_and(|c| c.is_uppercase()) => {
            wln!(
                code,
                "            let parsed = uuid::Uuid::parse_str(val).map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid UUID for filter '{key}': {{e}}\")))?;",
            );
            "parsed"
        }
        "i32" => {
            wln!(
                code,
                "            let parsed: i32 = val.parse().map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid i32 for filter '{key}': {{e}}\")))?;",
            );
            "parsed"
        }
        "i64" => {
            wln!(
                code,
                "            let parsed: i64 = val.parse().map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid i64 for filter '{key}': {{e}}\")))?;",
            );
            "parsed"
        }
        "f32" => {
            wln!(
                code,
                "            let parsed: f32 = val.parse().map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid f32 for filter '{key}': {{e}}\")))?;",
            );
            "parsed"
        }
        "f64" => {
            wln!(
                code,
                "            let parsed: f64 = val.parse().map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid f64 for filter '{key}': {{e}}\")))?;",
            );
            "parsed"
        }
        "bool" => {
            wln!(
                code,
                "            let parsed: bool = val.parse().map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid bool for filter '{key}': {{e}}\")))?;",
            );
            "parsed"
        }
        "Decimal" | "rust_decimal::Decimal" => {
            wln!(
                code,
                "            let parsed: rust_decimal::Decimal = val.parse().map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid Decimal for filter '{key}': {{e}}\")))?;",
            );
            "parsed"
        }
        "NaiveDate" | "chrono::NaiveDate" => {
            wln!(
                code,
                "            let parsed = chrono::NaiveDate::parse_from_str(val, \"%Y-%m-%d\").map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid date for filter '{key}': {{e}}\")))?;",
            );
            "parsed"
        }
        "DateTime<Utc>" | "chrono::DateTime<chrono::Utc>" => {
            wln!(
                code,
                "            let parsed = val.parse::<chrono::DateTime<chrono::Utc>>().map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid datetime for filter '{key}': {{e}}\")))?;",
            );
            "parsed"
        }
        _ => {
            // String and everything else — pass through directly.
            "val.clone()"
        }
    }
}

impl RepositoryImplEmitter {
    pub(crate) fn emit_list_fn(
        &self,
        tree: &EntityTree,
        has_sort_plan: bool,
        sort_columns: &[UxSortColumn],
        code: &mut CodeWriter,
    ) {
        wln!(code);
        wln!(
            code,
            "    #[tracing::instrument(skip(self, db), fields(db.operation = \"select_list\", db.table = \"{}.{}\"))]",
            tree.schema_name,
            tree.table_name
        );
        wln!(code, "    async fn list(");
        wln!(code, "        &self,");
        wln!(code, "        db: &DatabaseTransaction,");
        wln!(code, "        page: u64,");
        wln!(code, "        page_size: u64,");
        wln!(
            code,
            "        filters: &std::collections::HashMap<String, String>,"
        );
        if tree.is_auditable {
            wln!(code, "        include_deleted: bool,");
        }
        // Issue #306: the trait (repository.tera), the query handler and
        // the cornucopia adapter carry the sort parameter whenever the ux
        // sort plan is non-empty — the impl must match, or the generated
        // crate diverges (trait 7 params vs impl 6). When no plan field
        // maps onto a direct column the ordering below degrades to the
        // `id` tiebreaker (unknown keys are ignored), mirroring the
        // cornucopia adapter's accept-and-ignore contract.
        if has_sort_plan {
            wln!(code, "        sort: Option<(String, bool)>,");
        }
        wln!(
            code,
            "        children: Option<&std::collections::HashSet<String>>,"
        );
        wln!(
            code,
            "    ) -> Result<(Vec<{}Response>, u64), Box<dyn std::error::Error + Send + Sync>> {{",
            tree.entity_name
        );

        // Build filter condition from JSON:API filter params.
        let has_any_filters = !tree.filter_fields.is_empty()
            || !tree.nested_filter_fields.is_empty()
            || tree.parent_ref.is_some();
        if has_any_filters {
            wln!(
                code,
                "        let mut condition = sea_orm::Condition::all();"
            );

            // --- Direct column filters ---
            for ff in &tree.filter_fields {
                // Strip r# raw identifier prefix before PascalCase conversion —
                // SeaORM Column variants use the bare name (e.g. `Type`, not `RType`).
                let bare_name = ff.field_name.strip_prefix("r#").unwrap_or(&ff.field_name);
                let pascal_col = codegraph_naming::to_pascal_case(bare_name);
                wln!(
                    code,
                    "        if let Some(val) = filters.get(\"{}\") {{",
                    ff.field_name
                );
                // Type-appropriate parsing (Optional types via their base type —
                // the column still stores a concrete value, filter values are
                // never null).
                let parsed = emit_typed_filter_parse(code, &ff.field_name, &ff.rust_type);
                wln!(
                    code,
                    "            condition = condition.add(crate::entity::{}::Column::{}.eq({parsed}));",
                    tree.entity_module,
                    pascal_col
                );
                wln!(code, "        }}");
                // Range operators (issue #1001): the handler sends
                // `filter[x][gte]=v` as the key `x[gte]`, only for orderable
                // kinds (numbers, decimals, dates, datetimes).
                if crate::db::cornucopia_list_filters::is_orderable_kind(
                    crate::db::cornucopia_list_filters::filter_value_kind(&ff.rust_type),
                ) {
                    for (op, _) in crate::db::cornucopia_list_filters::RANGE_OPERATORS {
                        let key = crate::db::cornucopia_list_filters::range_filter_key(
                            &ff.field_name,
                            op,
                        );
                        wln!(code, "        if let Some(val) = filters.get(\"{key}\") {{");
                        let parsed = emit_typed_filter_parse(code, &key, &ff.rust_type);
                        wln!(
                            code,
                            "            condition = condition.add(crate::entity::{}::Column::{}.{op}({parsed}));",
                            tree.entity_module,
                            pascal_col
                        );
                        wln!(code, "        }}");
                    }
                }
            }

            // --- Parent ref filter (child entity scoped to a parent) ---
            if let Some(ref parent_ref) = tree.parent_ref {
                let pascal_col = codegraph_naming::to_pascal_case(parent_ref);
                wln!(
                    code,
                    "        if let Some(val) = filters.get(\"{parent_ref}\") {{"
                );
                wln!(
                    code,
                    "            let parsed = uuid::Uuid::parse_str(val).map_err(|e| Box::<dyn std::error::Error + Send + Sync>::from(format!(\"Invalid UUID for filter '{parent_ref}': {{e}}\")))?;"
                );
                wln!(
                    code,
                    "            condition = condition.add(crate::entity::{}::Column::{}.eq(parsed));",
                    tree.entity_module,
                    pascal_col
                );
                wln!(code, "        }}");
            }

            // --- Nested (child / grandchild) filters via EXISTS subqueries ---
            // All identifiers (schema, table, column) are always double-quoted in the
            // generated SQL to guard against future names that match PG reserved words.
            for nf in &tree.nested_filter_fields {
                wln!(
                    code,
                    "        if let Some(val) = filters.get(\"{}\") {{",
                    nf.filter_key
                );

                // Type-safe value parsing — same patterns as direct filters.
                let val_expr = emit_nested_filter_parse(code, nf);

                if let Some(ref ij) = nf.intermediate_join {
                    // Grandchild: nested EXISTS through an intermediate child table.
                    //   EXISTS (SELECT 1 FROM intermediate WHERE intermediate.parent_fk = parent.id
                    //     AND EXISTS (SELECT 1 FROM grandchild WHERE grandchild.child_fk = intermediate.id
                    //       AND grandchild.column = $value))
                    wln!(
                        code,
                        "            condition = condition.add(sea_orm::Condition::any().add(sea_orm::sea_query::Expr::cust_with_values("
                    );
                    wln!(
                        code,
                        "                \"EXISTS (SELECT 1 FROM \\\"{}\\\".\\\"{}\\\" _intermediate WHERE _intermediate.\\\"{}\\\" = \\\"{}\\\".\\\"{}\\\".\\\"id\\\" AND EXISTS (SELECT 1 FROM \\\"{}\\\".\\\"{}\\\" _gc WHERE _gc.\\\"{}\\\" = _intermediate.\\\"id\\\" AND _gc.\\\"{}\\\" = $1))\",",
                        ij.sql_schema,
                        ij.sql_table_name,
                        ij.parent_fk_column,
                        tree.schema_name,
                        tree.table_name,
                        nf.sql_schema,
                        nf.sql_table_name,
                        nf.parent_fk_column,
                        nf.pg_column_name,
                    );
                    wln!(
                        code,
                        "                vec![sea_orm::Value::from({val_expr})],"
                    );
                    wln!(code, "            )));");
                } else {
                    // Direct child: single EXISTS subquery.
                    //   EXISTS (SELECT 1 FROM child WHERE child.parent_fk = parent.id AND child.column = $value)
                    wln!(
                        code,
                        "            condition = condition.add(sea_orm::Condition::any().add(sea_orm::sea_query::Expr::cust_with_values("
                    );
                    wln!(
                        code,
                        "                \"EXISTS (SELECT 1 FROM \\\"{}\\\".\\\"{}\\\" _child WHERE _child.\\\"{}\\\" = \\\"{}\\\".\\\"{}\\\".\\\"id\\\" AND _child.\\\"{}\\\" = $1)\",",
                        nf.sql_schema,
                        nf.sql_table_name,
                        nf.parent_fk_column,
                        tree.schema_name,
                        tree.table_name,
                        nf.pg_column_name,
                    );
                    wln!(
                        code,
                        "                vec![sea_orm::Value::from({val_expr})],"
                    );
                    wln!(code, "            )));");
                }

                wln!(code, "        }}");
            }
        }

        wln!(
            code,
            "        let{} query = crate::entity::{}::Entity::find()",
            if tree.is_auditable { " mut" } else { "" },
            tree.entity_module
        );
        let sort_aware = has_sort_plan;
        if has_any_filters {
            if tree.is_auditable || sort_aware {
                wln!(code, "            .filter(condition);");
            } else {
                wln!(code, "            .filter(condition)");
            }
        } else if tree.is_auditable || sort_aware {
            wln!(code, ";");
        }
        if tree.is_auditable {
            wln!(code, "        if !include_deleted {{");
            wln!(
                code,
                "            query = query.filter({});",
                tree.seaorm_live_filter()
            );
            wln!(code, "        }}");
        }
        if sort_aware {
            // Issue #306: `?sort=` orders by the validated column (quoted
            // through sea_query aliases) with a deterministic `, id`
            // tiebreaker so pagination is stable under non-unique keys.
            // Absent params keep the default `created_at DESC, id DESC`.
            emit_sort_ordering(tree, sort_columns, code);
        } else if tree.is_auditable {
            wln!(
                code,
                "        let query = query.order_by_desc(crate::entity::{entity}::Column::CreatedAt).order_by_desc(crate::entity::{entity}::Column::Id);",
                entity = tree.entity_module
            );
        } else {
            wln!(
                code,
                "            .order_by_desc(crate::entity::{entity}::Column::CreatedAt).order_by_desc(crate::entity::{entity}::Column::Id);",
                entity = tree.entity_module
            );
        }
        wln!(
            code,
            "        let paginator = query.paginate(db, page_size);"
        );
        wln!(code);
        wln!(code, "        let total = paginator.num_items().await?;");
        wln!(
            code,
            "        let rows = paginator.fetch_page(page).await?;"
        );
        wln!(code);
        wln!(
            code,
            "        let mut results = Vec::with_capacity(rows.len());"
        );
        wln!(code, "        for row in rows {{");

        // Query child tables for each parent row (recursively handles nested
        // children). Issue #1002: each top-level read is gated by the list's
        // sparse fieldset (`children`, `None` = all); a skipped collection
        // stays empty.
        emit_gated_list_reads(code, tree);

        wln!(
            code,
            "            results.push({}Response {{",
            tree.entity_name
        );
        wln!(code, "                id: row.id,");
        for col in &tree.direct_columns {
            if col.is_composite_range && col.range_bounds.is_none() {
                continue;
            }
            if col.field_name == "created_at" || col.field_name == "updated_at" {
                continue;
            }
            emit_entity_to_dto_field(code, col, "row", "                ");
        }
        emit_child_field_population(code, &tree.child_tables, "                ");
        emit_junction_field_population(code, &tree.junction_tables, "                ");
        if tree.has_workflow {
            wln!(code, "                workflow_state: None,");
        }
        wln!(code, "                created_at: row.created_at,");
        if !tree.append_only {
            wln!(code, "                updated_at: row.updated_at,");
        }
        super::dto::emit_lock_version_field(code, tree.optimistic_lock, "row", "                ");
        wln!(code, "                ..Default::default()");
        wln!(code, "            }});");
        wln!(code, "        }}");
        wln!(code);
        wln!(code, "        Ok((results, total))");
        wln!(code, "    }}");
    }

    /// Emit full-text search that returns ranked IDs and total count.
    pub(crate) fn emit_search_fn(&self, tree: &EntityTree, code: &mut CodeWriter) {
        wln!(code);
        wln!(
            code,
            "    #[tracing::instrument(skip(self, db), fields(db.operation = \"search_ids\", db.table = \"{}.{}\"  ))]",
            tree.schema_name,
            tree.table_name
        );
        wln!(code, "    async fn search_ids(");
        wln!(code, "        &self,");
        wln!(code, "        db: &DatabaseTransaction,");
        wln!(code, "        query: &str,");
        wln!(code, "        page: u64,");
        wln!(code, "        page_size: u64,");
        if tree.is_auditable {
            wln!(code, "        include_deleted: bool,");
        }
        wln!(
            code,
            "    ) -> Result<(Vec<uuid::Uuid>, u64), Box<dyn std::error::Error + Send + Sync>> {{"
        );
        wln!(
            code,
            "        let count_stmt = Statement::from_sql_and_values("
        );
        wln!(code, "            DatabaseBackend::Postgres,");
        if tree.is_auditable {
            wln!(
                code,
                "            if include_deleted {{ \"SELECT COUNT(*) AS count FROM {}.{} WHERE search_tsv @@ websearch_to_tsquery('{}', $1)\" }} else {{ \"SELECT COUNT(*) AS count FROM {}.{} WHERE search_tsv @@ websearch_to_tsquery('{}', $1) AND {live}\" }},",
                tree.schema_name,
                q(&tree.table_name),
                tree.fts_language,
                tree.schema_name,
                q(&tree.table_name),
                tree.fts_language,
                live = tree.sql_live_predicate(),
            );
        } else {
            wln!(
                code,
                "            \"SELECT COUNT(*) AS count FROM {}.{} WHERE search_tsv @@ websearch_to_tsquery('{}', $1)\",",
                tree.schema_name,
                q(&tree.table_name),
                tree.fts_language
            );
        }
        wln!(code, "            vec![query.into()],");
        wln!(code, "        );");
        wln!(
            code,
            "        let count_row = db.query_one_raw(count_stmt).await?"
        );
        wln!(
            code,
            "            .ok_or(\"count query returned no rows\")?;"
        );
        wln!(
            code,
            "        let total: i64 = count_row.try_get(\"\", \"count\")?;"
        );
        wln!(code, "        let total = total as u64;");
        wln!(code);
        wln!(code, "        let offset = page * page_size;");
        wln!(code, "        let stmt = Statement::from_sql_and_values(");
        wln!(code, "            DatabaseBackend::Postgres,");
        if tree.is_auditable {
            wln!(
                code,
                "            if include_deleted {{ \"SELECT id FROM {}.{} WHERE search_tsv @@ websearch_to_tsquery('{}', $1) ORDER BY ts_rank(search_tsv, websearch_to_tsquery('{}', $1)) DESC, id LIMIT $2 OFFSET $3\" }} else {{ \"SELECT id FROM {}.{} WHERE search_tsv @@ websearch_to_tsquery('{}', $1) AND {live} ORDER BY ts_rank(search_tsv, websearch_to_tsquery('{}', $1)) DESC, id LIMIT $2 OFFSET $3\" }},",
                tree.schema_name,
                q(&tree.table_name),
                tree.fts_language,
                tree.fts_language,
                tree.schema_name,
                q(&tree.table_name),
                tree.fts_language,
                tree.fts_language,
                live = tree.sql_live_predicate(),
            );
        } else {
            wln!(
                code,
                "            \"SELECT id FROM {}.{} WHERE search_tsv @@ websearch_to_tsquery('{}', $1) ORDER BY ts_rank(search_tsv, websearch_to_tsquery('{}', $1)) DESC, id LIMIT $2 OFFSET $3\",",
                tree.schema_name,
                q(&tree.table_name),
                tree.fts_language,
                tree.fts_language
            );
        }
        wln!(
            code,
            "            vec![query.into(), (page_size as i64).into(), (offset as i64).into()],"
        );
        wln!(code, "        );");
        wln!(code, "        let rows = db.query_all_raw(stmt).await?;");
        wln!(code, "        let ids: Vec<uuid::Uuid> = rows.iter()");
        wln!(
            code,
            "            .filter_map(|r| r.try_get::<uuid::Uuid>(\"\", \"id\").ok())"
        );
        wln!(code, "            .collect();");
        wln!(code);
        wln!(code, "        Ok((ids, total))");
        wln!(code, "    }}");
    }

    /// Emit semantic similarity search that returns IDs ordered by cosine similarity.
    pub(crate) fn emit_semantic_search_fn(&self, tree: &EntityTree, code: &mut CodeWriter) {
        wln!(code);
        wln!(
            code,
            "    #[tracing::instrument(skip(self, db, embedding), fields(db.operation = \"semantic_search_ids\", db.table = \"{}.{}\"  ))]",
            tree.schema_name,
            tree.table_name
        );
        wln!(code, "    async fn semantic_search_ids(");
        wln!(code, "        &self,");
        wln!(code, "        db: &DatabaseTransaction,");
        wln!(code, "        embedding: &[f32],");
        wln!(code, "        limit: u64,");
        if tree.is_auditable {
            wln!(code, "        include_deleted: bool,");
        }
        wln!(
            code,
            "    ) -> Result<Vec<uuid::Uuid>, Box<dyn std::error::Error + Send + Sync>> {{"
        );
        wln!(
            code,
            "        let vec_str = format!(\"[{{}}]\", embedding.iter().map(|f| f.to_string()).collect::<Vec<_>>().join(\",\"));"
        );
        wln!(code, "        let stmt = Statement::from_sql_and_values(");
        wln!(code, "            DatabaseBackend::Postgres,");
        let emb_col = format!("{}_embedding", tree.table_name);
        if tree.is_auditable {
            wln!(
                code,
                "            if include_deleted {{ \"SELECT id FROM {schema}.{table} ORDER BY {col} <=> $1::vector LIMIT $2\" }} else {{ \"SELECT id FROM {schema}.{table} WHERE {live} ORDER BY {col} <=> $1::vector LIMIT $2\" }},",
                schema = tree.schema_name,
                table = q(&tree.table_name),
                col = emb_col,
                live = tree.sql_live_predicate(),
            );
        } else {
            wln!(
                code,
                "            \"SELECT id FROM {schema}.{table} ORDER BY {col} <=> $1::vector LIMIT $2\",",
                schema = tree.schema_name,
                table = q(&tree.table_name),
                col = emb_col
            );
        }
        wln!(
            code,
            "            vec![vec_str.into(), (limit as i64).into()],"
        );
        wln!(code, "        );");
        wln!(code, "        let rows = db.query_all_raw(stmt).await?;");
        wln!(code, "        let ids: Vec<uuid::Uuid> = rows.iter()");
        wln!(
            code,
            "            .filter_map(|r| r.try_get::<uuid::Uuid>(\"\", \"id\").ok())"
        );
        wln!(code, "            .collect();");
        wln!(code);
        wln!(code, "        Ok(ids)");
        wln!(code, "    }}");
    }
}

/// Turn a `let {field}_rows = { … };` read block into
/// `let {field}_rows = if children.is_none_or(..) { … } else { Default::default() };`.
fn gate_read_block(block: &str, field: &str, pad: &str) -> String {
    let open = format!("let {field}_rows = {{");
    let close = format!("\n{pad}}};");
    let (Some(o), Some(c)) = (block.find(&open), block.rfind(&close)) else {
        return block.to_string();
    };
    let gate = format!(
        "let {field}_rows = if children.is_none_or(|c| c.contains(\"{}\")) {{",
        field.trim_start_matches("r#")
    );
    format!(
        "{}{gate}{}\n{pad}}} else {{\n{pad}    Default::default()\n{pad}}};{}",
        &block[..o],
        &block[o + open.len()..c],
        &block[c + close.len()..]
    )
}

/// The SeaORM list's per-row child and junction reads, each top-level one
/// gated by the sparse fieldset (issue #1002).
fn emit_gated_list_reads(code: &mut CodeWriter, tree: &EntityTree) {
    let pad = "    ".repeat(3);
    let mut gated_any = false;
    for child in &tree.child_tables {
        let mut block = CodeWriter::new();
        emit_child_reads(&mut block, std::slice::from_ref(child), "row.id", 3);
        let gated = gate_read_block(block.as_str(), &child.field_name, &pad);
        gated_any |= gated != block.as_str();
        code.push_str(&gated);
    }
    for j in &tree.junction_tables {
        let mut block = CodeWriter::new();
        emit_junction_reads(&mut block, std::slice::from_ref(j), "row.id", 3);
        let gated = gate_read_block(block.as_str(), &j.field_name, &pad);
        gated_any |= gated != block.as_str();
        code.push_str(&gated);
    }
    if !gated_any {
        wln!(code, "{pad}let _ = children;");
    }
}
