use crate::code_writer::{CodeWriter, w, wln};

use super::child::{child_insert_sql, emit_child_inserts};
use super::dto::emit_response_construction;
use super::helpers::{
    DISPLAY_ARRAY, DISPLAY_SCALAR, RawBind, emit_child_raw_bind, emit_instrument, emit_raw_bind, q,
    typed_value_expr,
};
use super::junction::{emit_junction_inserts, emit_junction_replace};
use super::types::DEDUPE_ORDERED;
use super::{ChildTableInfo, DtoValueKind, EntityTree, RepositoryImplEmitter, TreeColumn};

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
    /// workflow-managed or media column, nor a composite-range column whose
    /// bounds did not resolve. A composite range WITH bounds is written by
    /// the raw-SQL create from its modeled start/end fields (issue #1053),
    /// and by the update's range block (a cast column). A create also
    /// leaves the parent FK alone — it arrives as `parent_id`, not in the
    /// request — while the update instead leaves cast columns to its range
    /// block.
    fn writes(&self, c: &TreeColumn, tree: &EntityTree) -> bool {
        if c.is_workflow_managed || c.is_media || (c.is_composite_range && c.range_bounds.is_none())
        {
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

/// The composite-range columns the update's range block rebuilds from the
/// modeled start/end fields (issue #1053).
pub(super) fn range_bound_update_columns(tree: &EntityTree) -> Vec<&TreeColumn> {
    tree.direct_columns
        .iter()
        .filter(|c| c.is_composite_range && c.range_bounds.is_some())
        .collect()
}

/// The `Option<T>` expression of a create-request bound: a required bound
/// is wrapped, an optional one already is an `Option`.
fn create_bound_expr(field: &crate::composite_range::RangeBoundField, bound_type: &str) -> String {
    let clone = if super::helpers::is_copy_type(bound_type) {
        ""
    } else {
        ".clone()"
    };
    if field.required {
        format!("Some({CMD}.{}{clone})", field.dto_field)
    } else {
        format!("{CMD}.{}{clone}", field.dto_field)
    }
}

/// The local holding a composite range column's literal in the create.
fn range_literal_var(col: &TreeColumn) -> String {
    format!("{}_literal", col.pg_column_name.trim_start_matches("r#"))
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
        || !range_bound_update_columns(tree).is_empty()
        || tree.child_tables.iter().any(ChildTableInfo::is_written)
}

/// The `Set(..)` payload of a clearable column for the request's
/// `v: Option<T>` (`None` = clear), or `None` when the column is not
/// clearable. Same per-kind conversion as the value form, applied inside the
/// option.
fn clearable_set_expr(tree: &EntityTree, col: &TreeColumn) -> Option<String> {
    if !tree.is_clearable(col) {
        return None;
    }
    Some(match col.dto_value_kind() {
        DtoValueKind::StructuredWrapper { .. } => {
            "v.and_then(|v| serde_json::to_value(v).ok())".to_string()
        }
        DtoValueKind::Display { .. } => "v.map(|v| v.to_string())".to_string(),
        DtoValueKind::Collection { .. } | DtoValueKind::Plain => "v".to_string(),
    })
}

/// `Some(expr)` for a nullable column's non-structured value, `expr`
/// otherwise. The update DTO always hands over an `Option<T>`, so it is the
/// entity column's own nullability that decides the `Set(..)` payload.
fn wrap_nullable(nullable: bool, value_expr: &str) -> String {
    if nullable {
        format!("Some({value_expr})")
    } else {
        value_expr.to_string()
    }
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

        emit_instrument(code, tree, "insert", "tx");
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
            // A required (`NOT NULL`) parent FK column is a bare `Uuid` on
            // the entity; the synthetic back-ref FK is nullable.
            let required = tree.direct_columns.iter().any(|c| {
                (c.pg_column_name == fk_field || c.field_name == fk_field)
                    && !c.is_nullable
                    && !c.rust_type.starts_with("Option<")
            });
            if required {
                wln!(code, "            {fk_field}: Set(parent_id),");
            } else {
                wln!(code, "            {fk_field}: Set(Some(parent_id)),");
            }
        }
        if successor {
            wln!(
                code,
                "            {}: Set(Some(predecessor_id)),",
                crate::lineage::PREDECESSOR_COLUMN
            );
        }
        for col in CrudOp::CreateActiveModel.columns(tree) {
            let entity_field = &col.field_name;
            let dto_field = col.dto_name();
            // StructuredWrapper must take priority — serde_json::to_value(), not .to_string().
            let expr = match col.dto_value_kind() {
                DtoValueKind::StructuredWrapper {
                    nullable: true,
                    array: true,
                } => format!(
                    "cmd.{dto_field}.map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null))"
                ),
                DtoValueKind::StructuredWrapper {
                    nullable: true,
                    array: false,
                } => format!("cmd.{dto_field}.as_ref().and_then(|v| serde_json::to_value(v).ok())"),
                DtoValueKind::StructuredWrapper {
                    nullable: false, ..
                } => format!(
                    "serde_json::to_value(cmd.{dto_field}).unwrap_or(serde_json::Value::Null)"
                ),
                DtoValueKind::Display {
                    nullable: true,
                    array: true,
                } => format!("cmd.{dto_field}.map(|v| {DISPLAY_ARRAY})"),
                DtoValueKind::Display {
                    nullable: false,
                    array: true,
                } => format!("cmd.{dto_field}.into_iter().map(|v| v.to_string()).collect()"),
                DtoValueKind::Display {
                    nullable: true,
                    array: false,
                } => format!("cmd.{dto_field}.map(|v| {DISPLAY_SCALAR})"),
                DtoValueKind::Display {
                    nullable: false,
                    array: false,
                } => format!("cmd.{dto_field}.to_string()"),
                DtoValueKind::Collection {
                    nullable: true,
                    set: true,
                } => format!("cmd.{dto_field}.map(|v| v.into_iter().collect())"),
                DtoValueKind::Collection {
                    nullable: false,
                    set: true,
                } => format!("cmd.{dto_field}.into_iter().collect()"),
                DtoValueKind::Collection {
                    nullable: true,
                    set: false,
                } => format!("cmd.{dto_field}.map(|v| {DEDUPE_ORDERED})"),
                DtoValueKind::Collection {
                    nullable: false,
                    set: false,
                } => format!("{{ let v = cmd.{dto_field}; {DEDUPE_ORDERED} }}"),
                DtoValueKind::Plain => format!("cmd.{dto_field}"),
            };
            wln!(code, "            {entity_field}: Set({expr}),");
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

        // A composite range is stored from its modeled bounds (issue #1053):
        // the codec builds — and validates — the literal before the INSERT.
        for col in &insert_cols {
            if let Some(bounds) = &col.range_bounds {
                wln!(
                    code,
                    "        let {var} = pg_range::write::<{ty}>({start}, {end})?;",
                    var = range_literal_var(col),
                    ty = bounds.bound_type,
                    start = create_bound_expr(&bounds.start, &bounds.bound_type),
                    end = create_bound_expr(&bounds.end, &bounds.bound_type),
                );
            }
        }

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
            if col.range_bounds.is_some() {
                w!(
                    code,
                    ", sea_orm::Value::String(Some({}))",
                    range_literal_var(col)
                );
            } else {
                emit_raw_bind(code, &RawBind::request(col));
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
        emit_instrument(code, tree, operation, "db");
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
            // Mutated only by the soft-delete filter below.
            let query_mut = if tree.append_only { "" } else { "mut " };
            wln!(
                code,
                "        let {query_mut}query = crate::entity::{}::Entity::find()",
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
                    "            query = query.filter({});",
                    tree.seaorm_live_filter()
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
        emit_instrument(code, tree, "update", "tx");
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
        if tree.optimistic_lock {
            Self::emit_bump_version_fn(tree, code);
        }
    }

    /// The optimistic-locking bump (issue #1091): ONE statement that
    /// increments `lock_version` on the live row, locks it, and returns the
    /// previous version (`crate::db::lock_version::bump_sql`).
    fn emit_bump_version_fn(tree: &EntityTree, code: &mut CodeWriter) {
        let table = format!("{}.{}", tree.schema_name, q(&tree.table_name));
        let live = tree
            .soft_delete()
            .map(|marker| marker.sql_live(&q(&marker.column)));
        let sql = crate::db::lock_version::bump_sql(&table, "$1", live.as_deref());
        wln!(code);
        wln!(code, "    async fn bump_version(");
        wln!(code, "        &self,");
        wln!(code, "        tx: &DatabaseTransaction,");
        wln!(code, "        id: Uuid,");
        wln!(
            code,
            "    ) -> Result<Option<i64>, Box<dyn std::error::Error + Send + Sync>> {{"
        );
        wln!(
            code,
            "        let stmt = Statement::from_sql_and_values(DatabaseBackend::Postgres, {sql:?}, vec![id.into()]);"
        );
        wln!(code, "        match tx.query_one_raw(stmt).await? {{");
        wln!(
            code,
            "            Some(row) => Ok(Some(row.try_get::<i64>(\"\", \"previous\")?)),"
        );
        wln!(code, "            None => Ok(None),");
        wln!(code, "        }}");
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
        // A versioned entity's row is already locked by `bump_version`,
        // which the command runs before every update (issue #1091).
        if !tree.optimistic_lock {
            Self::emit_single_child_lock(tree, code);
        }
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
            // Issue #1056: a clearable field is `Option<Option<T>>` — `null`
            // (`Some(None)`) stores NULL. A non-nullable column (never derived
            // today) only takes the value form.
            if let Some(inner) = clearable_set_expr(tree, col) {
                let line = if col.is_nullable {
                    format!(
                        "        if let Some(v) = cmd.{entity_field} {{ model.{entity_field} = Set({inner}); }}"
                    )
                } else {
                    format!(
                        "        if let Some(Some(v)) = cmd.{entity_field} {{ model.{entity_field} = Set(v); }}"
                    )
                };
                wln!(code, "{line}");
                continue;
            }
            // The expression inside `Set(..)` for a bound value `v`.
            let expr = match col.dto_value_kind() {
                // StructuredWrapper (scalar or array): serialize to JSONB.
                DtoValueKind::StructuredWrapper {
                    nullable: true,
                    array: true,
                } => "Some(serde_json::to_value(v).unwrap_or(serde_json::Value::Null))".to_string(),
                DtoValueKind::StructuredWrapper {
                    nullable: true,
                    array: false,
                } => "serde_json::to_value(v).ok()".to_string(),
                DtoValueKind::StructuredWrapper {
                    nullable: false, ..
                } => "serde_json::to_value(v).unwrap_or(serde_json::Value::Null)".to_string(),
                DtoValueKind::Display { array: true, .. } => {
                    wrap_nullable(col.is_nullable, DISPLAY_ARRAY)
                }
                DtoValueKind::Display { .. } => wrap_nullable(col.is_nullable, DISPLAY_SCALAR),
                DtoValueKind::Collection { set: true, .. } => {
                    wrap_nullable(col.is_nullable, "v.into_iter().collect()")
                }
                DtoValueKind::Collection { set: false, .. } => {
                    wrap_nullable(col.is_nullable, DEDUPE_ORDERED)
                }
                DtoValueKind::Plain => wrap_nullable(col.is_nullable, "v"),
            };
            wln!(
                code,
                "        if let Some(v) = cmd.{entity_field} {{ model.{entity_field} = Set({expr}); }}"
            );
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
        let bound_cols = range_bound_update_columns(tree);
        if range_cols.is_empty() && bound_cols.is_empty() {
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
            // Issue #1056: a clearable range column — `null` stores NULL.
            if tree.is_clearable(col) {
                wln!(code, "            if let Some(v) = cmd.{dto_field} {{");
                wln!(code, "                match v {{");
                wln!(
                    code,
                    "                    None => set_clauses.push(\"{pg_col} = NULL\".to_string()),"
                );
                wln!(code, "                    Some(v) => {{");
                let set_expr = if crate::is_geometry_cast(cast) {
                    format!(
                        "                        set_clauses.push(format!(\"{pg_col} = ST_GeomFromGeoJSON(${{}})\", values.len() + 1));"
                    )
                } else {
                    format!(
                        "                        set_clauses.push(format!(\"{pg_col} = ${{}}::{cast}\", values.len() + 1));"
                    )
                };
                wln!(code, "{set_expr}");
                wln!(code, "                        values.push({typed_value});");
                wln!(code, "                    }}");
                wln!(code, "                }}");
                wln!(code, "            }}");
                continue;
            }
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
        for col in &bound_cols {
            emit_range_bound_update(tree, col, code);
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
            emit_child_raw_bind(code, col);
        }
        wln!(code, "],");
        wln!(code, "{pad}    );");
        wln!(code, "{pad}    tx.execute_raw(stmt).await?;");
        emit_child_inserts(code, &child.child_tables, "child_id", ITEM, level + 1);
    }

    pub(crate) fn emit_delete_fn(&self, tree: &EntityTree, code: &mut CodeWriter) {
        wln!(code);
        emit_instrument(code, tree, "delete", "tx");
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
            wln!(code, "            .filter({})", tree.seaorm_live_filter());
            wln!(code, "            .one(tx)");
            wln!(code, "            .await?");
            wln!(
                code,
                "            .ok_or_else(|| Box::<dyn std::error::Error + Send + Sync>::from(\"Entity not found or already deleted\"))?;"
            );
            super::lifecycle_ops::emit_propagation_steps(&tree.propagation.soft, code);
            wln!(
                code,
                "        let mut active: crate::entity::{}::ActiveModel = model.into();",
                tree.entity_module
            );
            wln!(code, "        {}", tree.seaorm_mark_statement());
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
            super::lifecycle_ops::emit_propagation_steps(&tree.propagation.hard, code);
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

/// One composite range in the update's range block (issue #1053). A bound
/// the request leaves out keeps its stored value, so the column is rebuilt
/// in SQL from the request bounds and the stored ones (`lower(..)` /
/// `upper(..)`). A clearable bound (issue #1056, `Option<Option<T>>`) binds
/// a "present" flag beside its value, so `null` opens that side. Both
/// bounds given are validated by the codec first.
fn emit_range_bound_update(tree: &EntityTree, col: &TreeColumn, code: &mut CodeWriter) {
    let Some(bounds) = &col.range_bounds else {
        return;
    };
    let start = &bounds.start.dto_field;
    let end = &bounds.end.dto_field;
    let ty = &bounds.bound_type;
    let elem = &bounds.element_type;
    let pg_col = q(&col.pg_column_name);
    let start_clear = tree.clearable_fields.contains(start);
    let end_clear = tree.clearable_fields.contains(end);
    wln!(
        code,
        "            if {CMD}.{start}.is_some() || {CMD}.{end}.is_some() {{"
    );
    let pattern = |clear: bool, name: &str| {
        if clear {
            format!("Some(Some({name}))")
        } else {
            format!("Some({name})")
        }
    };
    wln!(
        code,
        "                if let ({}, {}) = (&{CMD}.{start}, &{CMD}.{end}) {{",
        pattern(start_clear, "s"),
        pattern(end_clear, "e"),
    );
    wln!(
        code,
        "                    pg_range::write::<{ty}>(Some(s.clone()), Some(e.clone()))?;"
    );
    wln!(code, "                }}");
    wln!(code, "                let n = values.len();");
    // Each bound's SQL and its bind values, in placeholder order.
    let mut next = 1usize;
    let mut bound_sql = |clear: bool, stored: &str| {
        if clear {
            let sql =
                format!("CASE WHEN ${{}}::boolean THEN ${{}}::{elem} ELSE {stored}({pg_col}) END");
            let args = format!("n + {}, n + {}", next, next + 1);
            next += 2;
            (sql, args)
        } else {
            let sql = format!("COALESCE(${{}}::{elem}, {stored}({pg_col}))");
            let args = format!("n + {next}");
            next += 1;
            (sql, args)
        }
    };
    let (start_sql, start_args) = bound_sql(start_clear, "lower");
    let (end_sql, end_args) = bound_sql(end_clear, "upper");
    wln!(
        code,
        "                set_clauses.push(format!(\"{pg_col} = {range}({start_sql}, {end_sql}, '[)')\", {start_args}, {end_args}));",
        range = bounds.pg_range,
    );
    for (field, clear) in [(start, start_clear), (end, end_clear)] {
        if clear {
            wln!(
                code,
                "                values.push(sea_orm::Value::from({CMD}.{field}.is_some()));"
            );
            wln!(
                code,
                "                values.push(sea_orm::Value::from({CMD}.{field}.clone().flatten()));"
            );
        } else {
            wln!(
                code,
                "                values.push(sea_orm::Value::from({CMD}.{field}.clone()));"
            );
        }
    }
    wln!(code, "            }}");
}
