use crate::code_writer::{CodeWriter, w, wln};

use super::child::{child_insert_sql, emit_child_col_write_value, emit_child_inserts};
use super::dto::emit_response_construction;
use super::helpers::{
    is_copy_type, is_vec_string, is_vec_type, null_value_for_type, q, typed_value_expr,
    vec_array_type_and_ctor,
};
use super::junction::{emit_junction_inserts, emit_junction_replace};
use super::{ChildTableInfo, EntityTree, RepositoryImplEmitter, TreeColumn};

/// The generated request parameter's name once the body reads it.
const CMD: &str = "cmd";
/// …and when nothing in the body does (a flat entity): an unused parameter
/// would warn, so it is bound under an underscore-prefixed name.
const CMD_UNUSED: &str = "_cmd";
/// The per-row binding inside a generated child-table loop.
const ITEM: &str = "item";

/// Which CRUD operation is being emitted.
/// Centralises column filtering and DTO field name resolution
/// so all paths stay consistent — adding a new variant forces
/// defining its filter and field name at compile time.
#[derive(Clone, Copy)]
pub(super) enum CrudOp {
    CreateActiveModel,
    CreateRawSql,
    Update,
}

impl CrudOp {
    /// The direct columns this operation writes from the request.
    pub(super) fn columns<'a>(&self, tree: &'a EntityTree) -> Vec<&'a TreeColumn> {
        tree.direct_columns
            .iter()
            .filter(|c| self.writes(c, tree))
            .collect()
    }

    /// Whether this operation writes `c`. No operation writes a
    /// workflow-managed, composite-range or media column. A create also
    /// leaves the parent FK alone — it arrives as `parent_id`, not in the
    /// request — while the update instead leaves cast columns to its range
    /// block.
    fn writes(&self, c: &TreeColumn, tree: &EntityTree) -> bool {
        if c.is_workflow_managed || c.is_composite_range || c.is_media {
            return false;
        }
        match self {
            CrudOp::CreateActiveModel | CrudOp::CreateRawSql => !Self::is_parent_fk(c, tree),
            CrudOp::Update => c.pg_cast.is_none(),
        }
    }

    /// The column carrying a child entity's parent FK, matched by field
    /// name, by PostgreSQL name, and by the `{parent}_id` convention.
    fn is_parent_fk(c: &TreeColumn, tree: &EntityTree) -> bool {
        let Some(parent_ref) = tree.parent_ref.as_deref() else {
            return false;
        };
        if c.field_name.eq_ignore_ascii_case(parent_ref)
            || c.pg_column_name.eq_ignore_ascii_case(parent_ref)
        {
            return true;
        }
        c.pg_column_name == format!("{}_id", codegraph_naming::to_snake_case(parent_ref))
    }
}

/// The columns the update's range block writes: the cast columns the
/// request carries. NOT [`EntityTree::has_range_columns`] — that one decides
/// which create path runs, and it does not exclude workflow-managed or media
/// columns.
pub(super) fn range_update_columns(tree: &EntityTree) -> Vec<&TreeColumn> {
    tree.direct_columns
        .iter()
        .filter(|c| {
            !c.is_workflow_managed && !c.is_composite_range && !c.is_media && c.pg_cast.is_some()
        })
        .collect()
}

/// The generated method's request parameter: `cmd` when `reads_cmd`, `_cmd`
/// otherwise.
pub(super) fn request_ident(reads_cmd: bool) -> &'static str {
    if reads_cmd { CMD } else { CMD_UNUSED }
}

/// Whether the create body reads the request: an insert column, a written
/// child, or a junction. This mirrors what the create emitters write; the
/// `debug_assert!` at the call site keeps the two honest.
pub(super) fn create_reads_cmd(op: CrudOp, tree: &EntityTree) -> bool {
    !op.columns(tree).is_empty()
        || tree.child_tables.iter().any(ChildTableInfo::is_written)
        || !tree.junction_tables.is_empty()
}

/// Whether the update body reads the request: a column assignment, a
/// junction replace, a range column, or a written child (the #852 lock and
/// the replace loop both read it).
pub(super) fn update_reads_cmd(tree: &EntityTree) -> bool {
    !CrudOp::Update.columns(tree).is_empty()
        || !tree.junction_tables.is_empty()
        || !range_update_columns(tree).is_empty()
        || tree.child_tables.iter().any(ChildTableInfo::is_written)
}

/// The pre-#763 emitter decided the request parameter's name by scanning
/// the rendered body for `cmd.`. The predicates above replace that; this
/// keeps the scan as a tripwire. A block that starts reading the request
/// without being reflected in the predicate would name the parameter
/// `_cmd` over a body that uses `cmd` — E0425 in the generated app. (A
/// schema literally named `cmd` also trips it, through a comment or an SQL
/// string: extend the predicate's callers, not the scan.)
fn assert_reads_cmd_agrees(method: &str, tree: &EntityTree, reads_cmd: bool, body: &str) {
    debug_assert_eq!(
        reads_cmd,
        body.contains("cmd."),
        "the `{method}` body's use of the request disagrees with the predicate for {}.{}",
        tree.schema_name,
        tree.table_name,
    );
}

/// The CRUD methods a repository impl can carry — the vocabulary
/// [`RepositoryImplEmitter::emit_crud_operations`] dispatches on. The
/// method list a tree implies is [`EntityTree::crud_actions`]; naming the
/// actions in one place makes the emitted order readable at the call site,
/// and the dispatcher's exhaustive match makes the compiler demand an arm
/// for any action added later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CrudAction {
    /// `create` — the plain insert.
    Create,
    /// `create_successor` — the insert with the lineage pointer (issue #284).
    CreateSuccessor,
    /// `find_by_id`, or `find_by_id_scoped` for a child entity.
    Read {
        scoped: bool,
    },
    Update,
    Delete,
}

impl RepositoryImplEmitter {
    /// Emit the given CRUD methods, in the given order. Each method owns
    /// its own leading blank line and doc comment, so the spacing between
    /// methods is the emitter's decision, never the caller's.
    pub(super) fn emit_crud_operations(
        &self,
        tree: &EntityTree,
        code: &mut CodeWriter,
        actions: &[CrudAction],
    ) {
        for action in actions {
            match *action {
                CrudAction::Create => self.emit_create_fn(tree, code),
                CrudAction::CreateSuccessor => self.emit_create_successor_fn(tree, code),
                CrudAction::Read { scoped } => self.emit_find_by_id_fn(tree, scoped, code),
                CrudAction::Update => self.emit_update_fn(tree, code),
                CrudAction::Delete => self.emit_delete_fn(tree, code),
            }
        }
    }

    pub(crate) fn emit_create_fn(&self, tree: &EntityTree, code: &mut CodeWriter) {
        self.emit_create_like_fn(tree, false, code);
    }

    /// `create_successor` (issue #284): the create path verbatim — children,
    /// junctions, range casts and all — with the lineage pointer
    /// (`predecessor_id`) set on the inserted row. Append-only tables have
    /// no UPDATE grant, so the pointer cannot be patched in afterwards.
    pub(crate) fn emit_create_successor_fn(&self, tree: &EntityTree, code: &mut CodeWriter) {
        wln!(code);
        wln!(
            code,
            "    /// Insert a successor snapshot of `predecessor_id` (append-only lineage)."
        );
        self.emit_create_like_fn(tree, true, code);
    }

    fn emit_create_like_fn(&self, tree: &EntityTree, successor: bool, code: &mut CodeWriter) {
        // Build the body first: the request parameter's name depends on
        // whether anything in it reads the request (flat entities emit an
        // insert that ignores it).
        let raw_sql = tree.has_range_columns();
        let op = if raw_sql {
            CrudOp::CreateRawSql
        } else {
            CrudOp::CreateActiveModel
        };
        let mut body = CodeWriter::new();

        if raw_sql {
            // Use raw SQL INSERT so range parameters get explicit casts
            self.emit_create_raw_sql(tree, successor, &mut body);
        } else {
            // Use SeaORM ActiveModel insert (no range columns)
            self.emit_create_active_model(tree, successor, &mut body);
        }

        // Insert child table rows (recursively handles nested children).
        emit_child_inserts(&mut body, &tree.child_tables, "id", CMD, 2);

        // Insert junction rows (many-to-many array-of-entity-ref fields).
        emit_junction_inserts(&mut body, &tree.junction_tables, "id", CMD, 2);

        let method = if successor {
            "create_successor"
        } else {
            "create"
        };
        let reads_cmd = create_reads_cmd(op, tree);
        assert_reads_cmd_agrees(method, tree, reads_cmd, body.as_str());
        let cmd_ident = request_ident(reads_cmd);

        wln!(
            code,
            "    #[tracing::instrument(skip(self, tx), fields(db.operation = \"insert\", db.table = \"{}.{}\"))]",
            tree.schema_name,
            tree.table_name
        );
        wln!(code, "    async fn {method}(");
        wln!(code, "        &self,");
        wln!(code, "        tx: &DatabaseTransaction,");
        if successor {
            wln!(code, "        predecessor_id: Uuid,");
        }
        wln!(
            code,
            "        {cmd_ident}: Create{}Request,",
            tree.entity_name
        );
        if tree.parent_ref.is_some() {
            wln!(code, "        parent_id: Uuid,");
        }
        wln!(
            code,
            "    ) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>> {{"
        );
        wln!(code, "        let id = Uuid::new_v4();");
        wln!(code);
        code.push_str(body.as_str());
        wln!(code);
        wln!(code, "        Ok(id)");
        wln!(code, "    }}");
    }

    /// Emit parent entity INSERT using SeaORM ActiveModel (no range columns).
    fn emit_create_active_model(&self, tree: &EntityTree, successor: bool, code: &mut CodeWriter) {
        wln!(
            code,
            "        // Insert into {}.{} (direct columns)",
            tree.schema_name,
            tree.table_name
        );
        wln!(
            code,
            "        let model = crate::entity::{}::ActiveModel {{",
            tree.entity_module
        );
        wln!(code, "            id: Set(id),");
        if let Some(ref parent_ref) = tree.parent_ref {
            let fk_field = codegraph_naming::to_snake_case(parent_ref);
            wln!(code, "            {fk_field}: Set(Some(parent_id)),");
        }
        if successor {
            wln!(
                code,
                "            {}: Set(Some(predecessor_id)),",
                crate::lineage::PREDECESSOR_COLUMN
            );
        }
        let op = CrudOp::CreateActiveModel;
        for col in op.columns(tree) {
            let entity_field = &col.field_name;
            let dto_field = col.dto_name();
            // StructuredWrapper must take priority — serde_json::to_value(), not .to_string().
            if col.is_structured_wrapper {
                // StructuredWrapper (scalar or array): DTO has typed struct/Vec, entity needs JSONB.
                if col.is_nullable {
                    if col.is_array {
                        wln!(
                            code,
                            "            {entity_field}: Set(cmd.{dto_field}.map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null))),",
                        );
                    } else {
                        wln!(
                            code,
                            "            {entity_field}: Set(cmd.{dto_field}.as_ref().and_then(|v| serde_json::to_value(v).ok())),",
                        );
                    }
                } else {
                    wln!(
                        code,
                        "            {entity_field}: Set(serde_json::to_value(cmd.{dto_field}).unwrap_or(serde_json::Value::Null)),",
                    );
                }
            } else if col.dto_rust_type.is_some() {
                if col.is_array {
                    // Vec<CodelistEnum> → Vec<String>
                    if col.is_nullable {
                        wln!(
                            code,
                            "            {entity_field}: Set(cmd.{dto_field}.map(|v| v.into_iter().map(|x| x.to_string()).collect())),",
                        );
                    } else {
                        wln!(
                            code,
                            "            {entity_field}: Set(cmd.{dto_field}.into_iter().map(|v| v.to_string()).collect()),",
                        );
                    }
                } else if col.is_nullable {
                    wln!(
                        code,
                        "            {entity_field}: Set(cmd.{dto_field}.map(|v| v.to_string())),",
                    );
                } else {
                    wln!(
                        code,
                        "            {entity_field}: Set(cmd.{dto_field}.to_string()),",
                    );
                }
            } else {
                wln!(
                    code,
                    "            {}: Set(cmd.{}),",
                    entity_field,
                    dto_field
                );
            }
        }
        wln!(code, "            ..Default::default()");
        wln!(code, "        }};");
        wln!(code, "        model.insert(tx).await?;");
    }

    /// Emit parent entity INSERT using raw SQL with explicit range casts.
    fn emit_create_raw_sql(&self, tree: &EntityTree, successor: bool, code: &mut CodeWriter) {
        wln!(
            code,
            "        // Insert into {}.{} via raw SQL (range columns need explicit casts)",
            tree.schema_name,
            tree.table_name
        );

        // Collect non-workflow columns for the INSERT (exclude composite range
        // columns which exist in DDL but not on DTOs, and exclude parent FK
        // for child entities since it's already set from the route)
        let op = CrudOp::CreateRawSql;
        let insert_cols = op.columns(tree);

        // Build column names: id + optional FK + direct columns (use PG column names for SQL, quoted)
        let mut col_names = vec!["id".to_string()];
        let mut placeholders = vec!["$1".to_string()];
        let mut param_offset = 2usize;
        if let Some(ref parent_ref) = tree.parent_ref {
            col_names.push(q(parent_ref));
            placeholders.push(format!("${param_offset}"));
            param_offset += 1;
        }
        if successor {
            col_names.push(q(crate::lineage::PREDECESSOR_COLUMN));
            placeholders.push(format!("${param_offset}"));
            param_offset += 1;
        }
        for col in &insert_cols {
            col_names.push(q(&col.pg_column_name));
        }

        // Build placeholders for direct columns with optional casts
        for (i, col) in insert_cols.iter().enumerate() {
            let idx = i + param_offset;
            if let Some(ref cast) = col.pg_cast {
                if crate::is_geometry_cast(cast) {
                    placeholders.push(format!("ST_GeomFromGeoJSON(${idx})"));
                } else {
                    placeholders.push(format!("${idx}::{cast}"));
                }
            } else {
                placeholders.push(format!("${idx}"));
            }
        }

        let sql = format!(
            "INSERT INTO {}.{} ({}) VALUES ({})",
            tree.schema_name,
            q(&tree.table_name),
            col_names.join(", "),
            placeholders.join(", "),
        );

        wln!(code, "        let stmt = Statement::from_sql_and_values(");
        wln!(code, "            DatabaseBackend::Postgres,");
        wln!(code, "            \"{}\",", sql);
        w!(code, "            vec![id.into()");
        if tree.parent_ref.is_some() {
            w!(code, ", parent_id.into()");
        }
        if successor {
            w!(code, ", predecessor_id.into()");
        }

        for col in &insert_cols {
            let dto_field = col.dto_name();
            let has_enum = col.dto_rust_type.is_some();
            let clone_suffix = if is_copy_type(&col.rust_type) {
                ""
            } else {
                ".clone()"
            };

            if col.is_structured_wrapper {
                // StructuredWrapper (scalar or array): serialize to JSONB Value.
                if col.is_nullable {
                    w!(
                        code,
                        ", cmd.{dto_field}.as_ref().and_then(|v| serde_json::to_value(v).ok().map(|j| sea_orm::Value::Json(Some(Box::new(j))))).unwrap_or(sea_orm::Value::Json(None))",
                    );
                } else {
                    w!(
                        code,
                        ", sea_orm::Value::Json(Some(Box::new(serde_json::to_value(&cmd.{dto_field}).unwrap_or_default())))",
                    );
                }
            } else if col.is_nullable {
                if is_vec_string(&col.rust_type) || (is_vec_type(&col.rust_type) && has_enum) {
                    let map_fn = if is_vec_string(&col.rust_type) {
                        "s"
                    } else {
                        "s.to_string()"
                    };
                    w!(
                        code,
                        ", cmd.{dto_field}.clone().map(|v| sea_orm::Value::Array(sea_orm::sea_query::ArrayType::String, Some(Box::new(v.into_iter().map(|s| sea_orm::Value::String(Some({map_fn}))).collect())))).unwrap_or({null})",
                        null = null_value_for_type("Vec<String>"),
                    );
                } else if is_vec_type(&col.rust_type) {
                    let (array_type, value_ctor) = vec_array_type_and_ctor(&col.rust_type);
                    w!(
                        code,
                        ", cmd.{dto_field}.clone().map(|v| sea_orm::Value::Array({array_type}, Some(Box::new(v.into_iter().map(|s| {value_ctor}).collect())))).unwrap_or(sea_orm::Value::Array({array_type}, None))",
                    );
                } else if has_enum {
                    w!(
                        code,
                        ", cmd.{dto_field}.as_ref().map(|v| sea_orm::Value::String(Some(v.to_string()))).unwrap_or({null})",
                        null = null_value_for_type(&col.rust_type),
                    );
                } else {
                    let typed_value = typed_value_expr(&col.rust_type, "v");
                    w!(
                        code,
                        ", cmd.{dto_field}{clone_suffix}.map(|v| {typed_value}).unwrap_or({null})",
                        null = null_value_for_type(&col.rust_type),
                    );
                }
            } else if is_vec_string(&col.rust_type) || (is_vec_type(&col.rust_type) && has_enum) {
                let map_fn = if is_vec_string(&col.rust_type) {
                    "s"
                } else {
                    "s.to_string()"
                };
                w!(
                    code,
                    ", sea_orm::Value::Array(sea_orm::sea_query::ArrayType::String, Some(Box::new(cmd.{dto_field}.clone().into_iter().map(|s| sea_orm::Value::String(Some({map_fn}))).collect())))",
                );
            } else if is_vec_type(&col.rust_type) {
                let (array_type, value_ctor) = vec_array_type_and_ctor(&col.rust_type);
                w!(
                    code,
                    ", sea_orm::Value::Array({array_type}, Some(Box::new(cmd.{dto_field}.clone().into_iter().map(|s| {value_ctor}).collect())))",
                );
            } else if has_enum {
                w!(
                    code,
                    ", sea_orm::Value::String(Some(cmd.{dto_field}.to_string()))",
                );
            } else {
                let item_expr = format!("cmd.{dto_field}{clone_suffix}");
                let typed_value = typed_value_expr(&col.rust_type, &item_expr);
                w!(code, ", {typed_value}");
            }
        }

        wln!(code, "],");
        wln!(code, "        );");
        wln!(code, "        tx.execute_raw(stmt).await?;");
    }

    /// `find_by_id` (`scoped == false`) and `find_by_id_scoped`: one load,
    /// the scoped form adding the parent-FK filter that is the child
    /// plane's ownership check. Everything else — the soft-delete switch,
    /// the row unwrap, the response construction — is shared.
    pub(crate) fn emit_find_by_id_fn(
        &self,
        tree: &EntityTree,
        scoped: bool,
        code: &mut CodeWriter,
    ) {
        let (operation, fn_name) = if scoped {
            ("select_scoped", "find_by_id_scoped")
        } else {
            ("select", "find_by_id")
        };
        // The scoped form exists only for a child entity (the caller's gate
        // is the trait's own `loaders.find_by_id_scoped`).
        let parent_col =
            scoped.then(|| codegraph_naming::to_pascal_case(tree.parent_ref.as_deref().unwrap()));

        wln!(code);
        wln!(
            code,
            "    #[tracing::instrument(skip(self, db), fields(db.operation = \"{operation}\", db.table = \"{}.{}\"))]",
            tree.schema_name,
            tree.table_name
        );
        wln!(code, "    async fn {fn_name}(");
        wln!(code, "        &self,");
        wln!(code, "        db: &DatabaseTransaction,");
        wln!(code, "        id: Uuid,");
        if scoped {
            wln!(code, "        parent_id: Uuid,");
        }
        if tree.is_auditable {
            wln!(code, "        include_deleted: bool,");
        }
        wln!(
            code,
            "    ) -> Result<Option<{}Response>, Box<dyn std::error::Error + Send + Sync>> {{",
            tree.entity_name
        );
        if tree.is_auditable {
            wln!(
                code,
                "        let mut query = crate::entity::{}::Entity::find()",
                tree.entity_module
            );
            // The unscoped filter chain ends on the id filter; the scoped
            // one continues with the parent filter.
            let chain_end = if scoped { "" } else { ";" };
            wln!(
                code,
                "            .filter(crate::entity::{}::Column::Id.eq(id)){chain_end}",
                tree.entity_module
            );
            if let Some(parent_col) = parent_col {
                wln!(
                    code,
                    "            .filter(crate::entity::{}::Column::{parent_col}.eq(parent_id));",
                    tree.entity_module
                );
            }
            wln!(code);
            if !tree.append_only {
                wln!(code, "        if !include_deleted {{");
                wln!(
                    code,
                    "            query = query.filter(crate::entity::{}::Column::DeletedAt.is_null());",
                    tree.entity_module
                );
                wln!(code, "        }}");
            }
            wln!(code);
            wln!(code, "        let row = query.one(db)");
            wln!(code, "            .await?;");
        } else {
            wln!(
                code,
                // Use find().filter() instead of find_by_id() because SeaORM's
                // find_by_id() requires the primary key type to impl Into<Value>,
                // which fails for composite keys and custom ID wrappers.
                "        let row = crate::entity::{}::Entity::find()",
                tree.entity_module
            );
            wln!(
                code,
                "            .filter(crate::entity::{}::Column::Id.eq(id))",
                tree.entity_module
            );
            if let Some(parent_col) = parent_col {
                wln!(
                    code,
                    "            .filter(crate::entity::{}::Column::{parent_col}.eq(parent_id))",
                    tree.entity_module
                );
            }
            wln!(code, "            .one(db)");
            wln!(code, "            .await?;");
        }
        wln!(code);
        wln!(code, "        let row = match row {{");
        wln!(code, "            Some(r) => r,");
        wln!(code, "            None => return Ok(None),");
        wln!(code, "        }};");
        emit_response_construction(code, tree);
    }

    pub(crate) fn emit_update_fn(&self, tree: &EntityTree, code: &mut CodeWriter) {
        // Build the body first: the request parameter's name depends on
        // whether anything in it reads the request.
        let mut body = CodeWriter::new();
        self.emit_update_body(tree, &mut body);
        let reads_cmd = update_reads_cmd(tree);
        assert_reads_cmd_agrees("update", tree, reads_cmd, body.as_str());
        let cmd_ident = request_ident(reads_cmd);

        wln!(code);
        wln!(
            code,
            "    #[tracing::instrument(skip(self, tx), fields(db.operation = \"update\", db.table = \"{}.{}\"))]",
            tree.schema_name,
            tree.table_name
        );
        wln!(code, "    async fn update(");
        wln!(code, "        &self,");
        wln!(code, "        tx: &DatabaseTransaction,");
        wln!(code, "        id: Uuid,");
        wln!(
            code,
            "        {cmd_ident}: Update{}Request,",
            tree.entity_name
        );
        wln!(
            code,
            "    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {{"
        );
        code.push_str(body.as_str());
        wln!(code);
        wln!(code, "        Ok(())");
        wln!(code, "    }}");
    }

    /// The update body, in its four stages: the `ActiveModel` with its
    /// column assignments, the junction replaces, the range `UPDATE`, and
    /// the child replaces (each stage emits nothing when it has nothing to
    /// write). The order here is the emitted order.
    fn emit_update_body(&self, tree: &EntityTree, code: &mut CodeWriter) {
        wln!(
            code,
            "        // Update {}.{} — only set fields present in the update request",
            tree.schema_name,
            tree.table_name
        );
        self.emit_update_columns(tree, code);

        // Replace junction rows when the update request carries the field.
        emit_junction_replace(code, &tree.junction_tables, 2);

        Self::emit_range_column_updates(tree, code);
        Self::emit_single_child_lock(tree, code);
        Self::emit_child_table_replacements(tree, code);
    }

    /// Stage 1: the `ActiveModel` with one conditional assignment per
    /// request column, then the update itself.
    fn emit_update_columns(&self, tree: &EntityTree, code: &mut CodeWriter) {
        // The same filter the assignments below run through: `mut` only
        // when at least one column is assigned.
        let update_columns = CrudOp::Update.columns(tree);
        let mut_kw = if update_columns.is_empty() {
            ""
        } else {
            "mut "
        };
        wln!(
            code,
            "        let {}model = crate::entity::{}::ActiveModel {{",
            mut_kw,
            tree.entity_module
        );
        wln!(code, "            id: Set(id),");
        wln!(code, "            ..Default::default()");
        wln!(code, "        }};");
        for col in update_columns {
            let entity_field = &col.field_name;
            if col.is_structured_wrapper {
                // StructuredWrapper (scalar or array): serialize to JSONB.
                if col.is_nullable {
                    if col.is_array {
                        wln!(
                            code,
                            "        if let Some(v) = cmd.{entity_field} {{ model.{entity_field} = Set(Some(serde_json::to_value(v).unwrap_or(serde_json::Value::Null))); }}",
                        );
                    } else {
                        wln!(
                            code,
                            "        if let Some(v) = cmd.{entity_field} {{ model.{entity_field} = Set(serde_json::to_value(v).ok()); }}",
                        );
                    }
                } else {
                    wln!(
                        code,
                        "        if let Some(v) = cmd.{entity_field} {{ model.{entity_field} = Set(serde_json::to_value(v).unwrap_or(serde_json::Value::Null)); }}",
                    );
                }
            } else {
                let value_expr = if col.dto_rust_type.is_some() && col.is_array {
                    "v.into_iter().map(|x| x.to_string()).collect()"
                } else if col.dto_rust_type.is_some() {
                    "v.to_string()"
                } else {
                    "v"
                };
                if col.is_nullable {
                    wln!(
                        code,
                        "        if let Some(v) = cmd.{entity_field} {{ model.{entity_field} = Set(Some({value_expr})); }}",
                    );
                } else {
                    wln!(
                        code,
                        "        if let Some(v) = cmd.{entity_field} {{ model.{entity_field} = Set({value_expr}); }}",
                    );
                }
            }
        }
        wln!(code, "        match model.update(tx).await {{");
        wln!(code, "            Ok(_) => {{}}");
        wln!(
            code,
            "            Err(sea_orm::DbErr::RecordNotUpdated) => {{ /* RLS hid the row — find_by_id will return 404 */ }}"
        );
        wln!(code, "            Err(e) => return Err(e.into()),");
        wln!(code, "        }}");
    }

    /// Stage 3: the range columns, as ONE raw-SQL `UPDATE` with explicit
    /// casts (one round trip instead of one per column). All update DTO
    /// fields are `Option<T>`, so a column joins the statement only when the
    /// request carries it, and the statement runs only when at least one did.
    fn emit_range_column_updates(tree: &EntityTree, code: &mut CodeWriter) {
        let range_cols = range_update_columns(tree);
        if range_cols.is_empty() {
            return;
        }
        wln!(code);
        wln!(
            code,
            "        // Range columns need explicit casts — build a single UPDATE"
        );
        wln!(code, "        {{");
        wln!(
            code,
            "            let mut set_clauses: Vec<String> = Vec::new();"
        );
        wln!(
            code,
            "            let mut values: Vec<sea_orm::Value> = Vec::new();"
        );
        for col in &range_cols {
            let cast = col.pg_cast.as_deref().unwrap();
            let dto_field = col.dto_name();
            let pg_col = q(&col.pg_column_name);
            let typed_value = typed_value_expr(&col.rust_type, "v");
            wln!(code, "            if let Some(v) = cmd.{dto_field} {{");
            let set_expr = if crate::is_geometry_cast(cast) {
                format!(
                    "                set_clauses.push(format!(\"{pg_col} = ST_GeomFromGeoJSON(${{}})\", values.len() + 1));"
                )
            } else {
                format!(
                    "                set_clauses.push(format!(\"{pg_col} = ${{}}::{cast}\", values.len() + 1));"
                )
            };
            wln!(code, "{set_expr}");
            wln!(code, "                values.push({typed_value});");
            wln!(code, "            }}");
        }
        wln!(code, "            if !set_clauses.is_empty() {{");
        wln!(
            code,
            "                let id_placeholder = format!(\"${{}}\", values.len() + 1);"
        );
        wln!(
            code,
            "                let sql = format!(\"UPDATE {schema}.{table} SET {{}} WHERE id = {{}}\", set_clauses.join(\", \"), id_placeholder);",
            schema = tree.schema_name,
            table = q(&tree.table_name),
        );
        wln!(
            code,
            "                values.push(sea_orm::Value::Uuid(Some(id)));"
        );
        wln!(
            code,
            "                let stmt = Statement::from_sql_and_values(DatabaseBackend::Postgres, &sql, values);"
        );
        wln!(code, "                tx.execute_raw(stmt).await?;");
        wln!(code, "            }}");
        wln!(code, "        }}");
    }

    /// A single-valued child is replaced with DELETE + INSERT, so the parent
    /// row is locked first (issue #852): two interleaved replaces would
    /// otherwise both delete nothing and both insert, and the child's UNIQUE
    /// parent-FK index would refuse the second as a 23505. The `ActiveModel`
    /// update above may issue no SQL — and so take no row lock — when the
    /// request carries no scalar field.
    fn emit_single_child_lock(tree: &EntityTree, code: &mut CodeWriter) {
        let single_children = super::child::single_row_replaced_children(&tree.child_tables);
        if single_children.is_empty() {
            return;
        }
        let present: Vec<String> = single_children
            .iter()
            .map(|c| format!("cmd.{}.is_some()", c.field_name))
            .collect();
        wln!(code);
        wln!(
            code,
            "        // Serialize single-valued child replaces on the parent row (issue #852)."
        );
        wln!(code, "        if {} {{", present.join(" || "));
        wln!(
            code,
            "            let lock = Statement::from_sql_and_values(DatabaseBackend::Postgres, \"SELECT id FROM {}.{} WHERE id = $1 FOR UPDATE\", vec![id.into()]);",
            tree.schema_name,
            q(&tree.table_name),
        );
        wln!(code, "            tx.query_one_raw(lock).await?;");
        wln!(code, "        }}");
    }

    /// Stage 4: replace each written child's rows — DELETE, then INSERT per
    /// supplied item — when the request carries the field.
    fn emit_child_table_replacements(tree: &EntityTree, code: &mut CodeWriter) {
        for child in tree.child_tables.iter().filter(|c| c.is_written()) {
            // Issue #707 — THE TRAP: this loop DELETEs every child row and
            // re-inserts it from the DTO. A media reference is written only by
            // the upload handler and is absent from the request DTO, so
            // skipping it on INSERT alone would make an ordinary `PUT` DELETE
            // the uploaded row. `is_written` skips the whole replace.
            let col_names: Vec<String> =
                child.columns.iter().map(|c| q(&c.pg_column_name)).collect();
            let placeholders: Vec<String> = child
                .columns
                .iter()
                .enumerate()
                .map(|(i, col)| {
                    let base = format!("${}", i + 3);
                    if let Some(ref cast) = col.pg_cast {
                        format!("{base}::{cast}")
                    } else {
                        base
                    }
                })
                .collect();
            let insert_sql =
                child_insert_sql(child, &col_names.join(", "), &placeholders.join(", "));
            let delete_sql = format!(
                "DELETE FROM {}.{} WHERE {} = $1",
                child.sql_schema_name,
                q(&child.sql_table_name),
                child.parent_fk_column,
            );

            wln!(code);
            // The array form iterates one level deeper than the optional
            // form; everything inside a row is shared.
            let level = if child.is_array { 3 } else { 2 };
            if child.is_array {
                wln!(
                    code,
                    "        // Replace child rows: {}.{}",
                    child.sql_schema_name,
                    child.sql_table_name
                );
                wln!(
                    code,
                    "        if let Some(ref items) = cmd.{} {{",
                    child.field_name
                );
            } else {
                wln!(
                    code,
                    "        // Replace optional child row: {}.{}",
                    child.sql_schema_name,
                    child.sql_table_name
                );
                wln!(
                    code,
                    "        if let Some(ref item) = cmd.{} {{",
                    child.field_name
                );
            }
            wln!(
                code,
                "            let del = Statement::from_sql_and_values(DatabaseBackend::Postgres, \"{}\", vec![id.into()]);",
                delete_sql
            );
            wln!(code, "            tx.execute_raw(del).await?;");
            if child.is_array {
                wln!(code, "            for item in items {{");
            }
            Self::emit_child_replace_row(code, child, &insert_sql, level);
            if child.is_array {
                wln!(code, "            }}");
            }
            wln!(code, "        }}");
        }
    }

    /// One child row's INSERT inside a replace, with its nested children.
    /// `level` is the indentation the statement sits at: 3 inside the array
    /// form's loop, 2 directly inside the optional form.
    fn emit_child_replace_row(
        code: &mut CodeWriter,
        child: &ChildTableInfo,
        insert_sql: &str,
        level: usize,
    ) {
        let pad = "    ".repeat(level);
        wln!(code, "{pad}    let child_id = Uuid::new_v4();");
        wln!(code, "{pad}    let stmt = Statement::from_sql_and_values(");
        wln!(code, "{pad}        DatabaseBackend::Postgres,");
        wln!(code, "{pad}        \"{insert_sql}\",");
        w!(code, "{pad}        vec![child_id.into(), id.into()");
        for col in &child.columns {
            emit_child_col_write_value(code, col);
        }
        wln!(code, "],");
        wln!(code, "{pad}    );");
        wln!(code, "{pad}    tx.execute_raw(stmt).await?;");
        emit_child_inserts(code, &child.child_tables, "child_id", ITEM, level + 1);
    }

    pub(crate) fn emit_delete_fn(&self, tree: &EntityTree, code: &mut CodeWriter) {
        wln!(code);
        wln!(
            code,
            "    #[tracing::instrument(skip(self, tx), fields(db.operation = \"delete\", db.table = \"{}.{}\"))]",
            tree.schema_name,
            tree.table_name
        );
        wln!(code, "    async fn delete(");
        wln!(code, "        &self,");
        wln!(code, "        tx: &DatabaseTransaction,");
        wln!(code, "        id: Uuid,");
        wln!(
            code,
            "    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {{"
        );
        if tree.is_auditable {
            wln!(
                code,
                "        let model = crate::entity::{}::Entity::find()",
                tree.entity_module
            );
            wln!(
                code,
                "            .filter(crate::entity::{}::Column::Id.eq(id))",
                tree.entity_module
            );
            wln!(
                code,
                "            .filter(crate::entity::{}::Column::DeletedAt.is_null())",
                tree.entity_module
            );
            wln!(code, "            .one(tx)");
            wln!(code, "            .await?");
            wln!(
                code,
                "            .ok_or_else(|| Box::<dyn std::error::Error + Send + Sync>::from(\"Entity not found or already deleted\"))?;"
            );
            wln!(
                code,
                "        let mut active: crate::entity::{}::ActiveModel = model.into();",
                tree.entity_module
            );
            wln!(
                code,
                "        active.deleted_at = sea_orm::ActiveValue::Set(Some(chrono::Utc::now().into()));"
            );
            wln!(code, "        match active.update(tx).await {{");
            wln!(code, "            Ok(_) => {{}}");
            wln!(
                code,
                "            Err(sea_orm::DbErr::RecordNotUpdated) => {{ /* RLS hid the row — find_by_id will return 404 */ }}"
            );
            wln!(code, "            Err(e) => return Err(e.into()),");
            wln!(code, "        }}");
        } else {
            wln!(
                code,
                "        // CASCADE handles child cleanup for {}.{}",
                tree.schema_name,
                tree.table_name
            );
            wln!(
                code,
                "        crate::entity::{}::Entity::delete_by_id(id)",
                tree.entity_module
            );
            wln!(code, "            .exec(tx)");
            wln!(code, "            .await?;");
        }
        wln!(code, "        Ok(())");
        wln!(code, "    }}");
    }
}
