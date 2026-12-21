use crate::ddd::design::DesignFinder;
use crate::filter_fields::{FilterFieldInfo, NestedFilterFieldInfo};

use super::crud::CrudAction;

/// One validated `?sort=` key mapped to its ORDER BY column (issue #306).
///
/// The `key` is the response-field name the API allow-list accepts (the
/// same keys the list page's sort buttons emit); the `column` is the
/// entity's PostgreSQL column, emitted double-quoted through
/// `sea_query::Alias` so reserved words stay safe.
#[derive(Debug, Clone)]
pub struct UxSortColumn {
    /// The `?sort=` key (response field name).
    pub key: String,
    /// The PostgreSQL column name backing the field.
    pub column: String,
    /// `Some("lower")` / `Some("upper")` when the field is a bound of a
    /// composite range (issue #1051): the ORDER BY reads that bound of the
    /// range column, since the field itself has no column.
    pub range_bound: Option<&'static str>,
}

/// Resolved tree_include entry with concrete table/column names.
#[derive(Debug)]
pub struct TreeIncludeResolved {
    /// Response field alias (e.g. "deployed_worker").
    pub alias: String,
    /// Schema-qualified via table name (e.g. "common.deployment").
    pub via_table: String,
    /// FK column on via_entity referencing the hierarchy entity (e.g. "position_id").
    pub via_fk_column: String,
    /// Schema-qualified parent table name (e.g. "common.worker").
    pub parent_table: String,
    /// FK column on via_entity referencing its parent (e.g. "worker_type_id").
    pub parent_ref_column: String,
    /// Worker detail JOIN chain: (schema.table, fk_column_on_child, referenced_column_on_parent).
    /// Built from the composition tree of the parent entity.
    pub worker_detail_joins: Vec<(String, String, String)>,
}

/// One contained-collection insert method (issue #1109): `method` inserts
/// one row of the child table behind `field`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainedAddMethod {
    pub method: String,
    pub field: String,
    /// The child DTO stem (`TimecardTimecardItem`).
    pub child_struct: String,
}

impl ContainedAddMethod {
    /// The fully qualified child request type.
    #[must_use]
    pub fn request_type(&self, domain_types_crate: &str, domain: &str, module: &str) -> String {
        format!(
            "{domain_types_crate}::{domain}::{module}::Create{}Request",
            self.child_struct
        )
    }
}

/// Tree representation of an entity's value object structure.
#[allow(dead_code)]
#[derive(Debug)]
pub struct EntityTree {
    pub entity_name: String,
    pub module_name: String,
    pub schema_name: String,
    pub table_name: String,
    /// Domain-prefixed entity module name: `{schema_name}_{table_name}`.
    pub entity_module: String,
    /// The schema's namespace (issue #268). `None` for namespace-less
    /// schemas and when the graph carries no namespaces; drives the
    /// namespace-derived module references under `namespace_layout`.
    pub namespace: Option<String>,
    pub direct_columns: Vec<TreeColumn>,
    pub child_tables: Vec<ChildTableInfo>,
    /// Junction (many-to-many) tables for array-of-entity-ref properties that
    /// lack a back-reference column on the target schema.
    pub junction_tables: Vec<JunctionTableInfo>,
    pub has_create: bool,
    pub has_read: bool,
    pub has_update: bool,
    pub has_delete: bool,
    /// Whether the trait declares `list` — both repository impls gate their
    /// list emission on this so they never carry a method the trait lacks
    /// (a `.ddd` design without `findAll` maps to no list operation).
    pub has_list: bool,
    pub has_workflow: bool,
    pub has_fts: bool,
    pub has_embeddings: bool,
    pub fts_language: String,
    /// The entity soft-deletes (its delete marks the row, its reads filter
    /// deleted rows and take `include_deleted`) — the lifecycle's
    /// `auditable` (issue #786/#1049).
    pub is_auditable: bool,
    /// A `.ddd` lifecycle's modeled soft-delete marker (issue #1049);
    /// `None` keeps the synthetic `deleted_at` of the default lifecycle.
    /// Read through [`EntityTree::soft_delete`].
    pub soft_delete_override: Option<crate::lifecycle::SoftDeleteMarker>,
    /// The lifecycle's visibility is `IncludeByDefault` (issue #1049):
    /// includes hydrate deleted rows too.
    pub deleted_visible_by_default: bool,
    /// The restore/purge operations a `.ddd` lifecycle's scoped
    /// capabilities unlock (issue #1049 slice B).
    pub lifecycle_ops: crate::lifecycle_ops::LifecycleOps,
    /// The one-row inserts into contained collections the root's child
    /// operations need (issue #1109,
    /// [`crate::ddd::service_ops::contained::contained_adds`]).
    pub contained_adds: Vec<ContainedAddMethod>,
    /// The lifecycle's propagation over the contained records (issue #1049
    /// slice C): steps the delete/purge run before the parent row moves.
    pub propagation: crate::lifecycle_propagation::PropagationPlan,
    /// The update DTO fields a request may clear (issue #1056) — the DTO
    /// plane's own [`crate::ddd::dto::clearable_update_fields`], keyed by the
    /// DTO field name ([`TreeColumn::dto_name`], a range bound's
    /// `dto_field`). Each is an `Option<Option<T>>` in the update DTO.
    pub clearable_fields: std::collections::BTreeSet<String>,
    /// The row carries `lock_version` and every update bumps it (issue
    /// #1091): `EntityLifecycle::optimistic_lock`.
    pub optimistic_lock: bool,
    /// The cornucopia adapter pipelines each child level's independent batch
    /// reads in one round trip (issue #1086, `db_pipelining`). Set by the
    /// cornucopia generator; `false` everywhere else.
    pub pipelined_reads: bool,
    /// Append-only snapshot semantics (issue #284): explicit entity-config
    /// flag or inferred from effective operations excluding update AND
    /// delete. Mirrors the DDL inference (ddl.rs) — when true the table has
    /// no `updated_at` column, so emitted repositories must not reference it.
    pub append_only: bool,
    pub filter_fields: Vec<FilterFieldInfo>,
    pub nested_filter_fields: Vec<NestedFilterFieldInfo>,
    /// FK column for parent-scoped lookups (child entities only).
    pub parent_ref: Option<String>,
    /// Self-referential FK column for tree/hierarchy queries (e.g. "parent_id").
    pub hierarchy_field: Option<String>,
    /// Resolved tree_include entries for JOIN-ing related data into tree responses.
    pub tree_include: Vec<TreeIncludeResolved>,
    /// Declared `.ddd` design finders (issue #449), column-validated for
    /// this entity. Empty when no design applies — the emitters gate on it,
    /// keeping flag-off output byte-identical.
    pub design_finders: Vec<DesignFinder>,
}

/// The append-only lineage read/write surface of an entity (issue #284 —
/// see [`crate::lineage`]). Present exactly when the entity is append-only
/// and creatable; `root` is present when the entity has a scalar
/// entity-reference column to scope `latest_for_root` / `as_of` by.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Lineage {
    pub root: Option<LineageRoot>,
}

/// The root scope column of a lineage: the entity's first scalar
/// entity-reference column (a child entity's parent FK excluded).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LineageRoot {
    /// Entity field name (`trade_id`) — also the trait parameter name.
    pub field_name: String,
    /// PostgreSQL column name.
    pub pg_column_name: String,
    /// SeaORM `Column` variant (`TradeId`).
    pub variant: String,
}

impl EntityTree {
    /// What marks a deleted row of this entity: `None` when it does not
    /// soft-delete, else the lifecycle's marker (the synthetic `deleted_at`
    /// by default).
    /// The SeaORM "row is live" filter over this entity's marker (the
    /// synthetic `Column::DeletedAt.is_null()` by default).
    pub fn seaorm_live_filter(&self) -> String {
        self.soft_delete()
            .unwrap_or_else(crate::lifecycle::SoftDeleteMarker::synthetic)
            .seaorm_live(&self.entity_module)
    }

    /// The SeaORM ActiveModel statement that soft-deletes a row (the
    /// marker column's own Rust type decides the value's shape).
    pub fn seaorm_mark_statement(&self) -> String {
        let marker = self
            .soft_delete()
            .unwrap_or_else(crate::lifecycle::SoftDeleteMarker::synthetic);
        let rust_type = self.marker_rust_type(&marker);
        marker.seaorm_mark(&rust_type)
    }

    /// The Rust type of the marker's column (`Option<…>` when nullable), or
    /// empty when the tree has no such column (the synthetic band column).
    #[must_use]
    pub fn marker_rust_type(&self, marker: &crate::lifecycle::SoftDeleteMarker) -> String {
        self.direct_columns
            .iter()
            .find(|c| c.pg_column_name == marker.column || c.field_name == marker.column)
            .map(|c| {
                if c.is_nullable && !c.rust_type.starts_with("Option<") {
                    format!("Option<{}>", c.rust_type)
                } else {
                    c.rust_type.clone()
                }
            })
            .unwrap_or_default()
    }

    /// The raw-SQL "row is live" predicate over the bare marker column
    /// (`deleted_at IS NULL` by default).
    pub fn sql_live_predicate(&self) -> String {
        let marker = self
            .soft_delete()
            .unwrap_or_else(crate::lifecycle::SoftDeleteMarker::synthetic);
        marker.sql_live(&marker.column)
    }

    pub fn soft_delete(&self) -> Option<crate::lifecycle::SoftDeleteMarker> {
        self.is_auditable.then(|| {
            self.soft_delete_override
                .clone()
                .unwrap_or_else(crate::lifecycle::SoftDeleteMarker::synthetic)
        })
    }

    /// Whether the update DTO carries `col` as a clearable
    /// `Option<Option<T>>` (issue #1056): the tree's clearable set names it,
    /// and it is single-valued.
    #[must_use]
    pub fn is_clearable(&self, col: &TreeColumn) -> bool {
        !col.is_array
            && (self.clearable_fields.contains(col.dto_name())
                || self.clearable_fields.contains(&col.field_name))
    }

    /// The append-only lineage surface (issue #284) — the ONE derivation
    /// the repository trait and both repository impls read, so the planes
    /// cannot disagree on which methods exist.
    #[must_use]
    pub fn lineage(&self) -> Option<Lineage> {
        if !(self.append_only && self.has_create) {
            return None;
        }
        let parent_fk = self
            .parent_ref
            .as_deref()
            .map(codegraph_naming::to_snake_case);
        let root = self
            .direct_columns
            .iter()
            .filter(|c| c.is_entity_ref && !c.is_array && !c.is_media)
            .filter(|c| matches!(c.rust_type.as_str(), "Uuid" | "uuid::Uuid"))
            .find(|c| {
                parent_fk.as_deref().is_none_or(|fk| {
                    c.pg_column_name != fk
                        && c.pg_column_name != format!("{fk}_id")
                        && c.field_name != fk
                })
            })
            .map(|c| {
                let bare = c.field_name.strip_prefix("r#").unwrap_or(&c.field_name);
                LineageRoot {
                    field_name: c.field_name.clone(),
                    pg_column_name: c.pg_column_name.clone(),
                    variant: codegraph_naming::to_pascal_case(bare),
                }
            });
        Some(Lineage { root })
    }

    /// The by-id loaders this entity's query handler exposes (issue #869) —
    /// the ONE derivation every plane reads ([`crate::ddd::loaders`]).
    #[must_use]
    pub fn query_loaders(&self) -> crate::ddd::loaders::QueryLoaders {
        crate::ddd::loaders::QueryLoaders::for_ops(
            self.has_create,
            self.has_read,
            self.has_update,
            self.has_delete,
            self.parent_ref.is_some(),
        )
    }

    /// The CRUD methods this entity's repository impl carries, in the order
    /// the impl declares them — the ONE list the SeaORM emitter dispatches
    /// on (`RepositoryImplEmitter::emit_crud_operations`).
    ///
    /// The reads follow the query handler's loaders (issue #869): the
    /// repository keeps a `find_by_id` the handler never calls only while
    /// FTS or embedding search hydrates results through it.
    #[must_use]
    pub(super) fn crud_actions(&self) -> Vec<CrudAction> {
        let loaders = self.query_loaders();
        let mut actions = Vec::new();
        if self.has_create {
            actions.push(CrudAction::Create);
        }
        if loaders.repository_find_by_id(self.has_fts, self.has_embeddings) {
            actions.push(CrudAction::Read { scoped: false });
        }
        if loaders.find_by_id_scoped {
            actions.push(CrudAction::Read { scoped: true });
        }
        if self.has_update {
            actions.push(CrudAction::Update);
        }
        if self.has_delete {
            actions.push(CrudAction::Delete);
        }
        actions
    }

    /// The bound kinds of this entity's composite ranges with resolved
    /// bounds (issue #1053) — its own and its child tables' (any depth). Non
    /// empty ⇒ the repository file imports the shared `pg_range` codec.
    #[must_use]
    pub fn range_kinds(&self) -> Vec<crate::composite_range::BoundKind> {
        fn walk(children: &[ChildTableInfo], out: &mut Vec<crate::composite_range::BoundKind>) {
            for child in children {
                out.extend(
                    child
                        .columns
                        .iter()
                        .filter_map(|c| c.range_bounds.as_ref().map(|b| b.kind)),
                );
                walk(&child.child_tables, out);
            }
        }
        let mut out: Vec<_> = self
            .direct_columns
            .iter()
            .filter_map(|c| c.range_bounds.as_ref().map(|b| b.kind))
            .collect();
        walk(&self.child_tables, &mut out);
        out
    }

    /// Whether any direct column needs an explicit PostgreSQL cast in the
    /// INSERT — a range or geometry column; a composite-range collapse only
    /// once its modeled bounds resolve (issue #1053), since the create then
    /// writes it. The ONE predicate behind the create dispatch and the
    /// header's raw-SQL import decision.
    ///
    /// Deliberately NOT the update's range filter
    /// (`crud::range_update_columns`): that one also skips workflow-managed
    /// and media columns, and the create path must keep choosing the raw-SQL
    /// INSERT on the strength of a cast column even when the INSERT then
    /// drops that column (issue #763 — the two predicates look alike and
    /// are not).
    #[must_use]
    pub fn has_range_columns(&self) -> bool {
        self.direct_columns
            .iter()
            .any(|c| c.pg_cast.is_some() && (!c.is_composite_range || c.range_bounds.is_some()))
    }
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct TreeColumn {
    /// Entity model field name (e.g. `gender_code` for codelist refs).
    pub field_name: String,
    /// PostgreSQL column name (e.g. `gender_code`). May differ from `field_name`
    /// when the snake_case name is a Rust keyword (field gets `r#` prefix).
    pub pg_column_name: String,
    /// DTO field name — the API-facing name (e.g. `gender`).
    /// When None, same as `field_name`.
    pub dto_field_name: Option<String>,
    pub rust_type: String,
    pub is_nullable: bool,
    /// Whether this column is an entity reference FK (excluded from Response DTO construction)
    pub is_entity_ref: bool,
    /// When the DTO uses a different type than the entity column (e.g. codelist enum
    /// `CurrencyCodeList` vs entity `String`), this holds the DTO type name.
    /// The emitter uses `.to_string()` for DTO→entity and `.parse()` for entity→DTO.
    pub dto_rust_type: Option<String>,
    /// Whether this column is a workflow-managed field (status, approval_status).
    /// These are excluded from create/update but included in responses.
    pub is_workflow_managed: bool,
    /// Whether this is an array column (Vec<T>). When true AND dto_rust_type is set,
    /// conversion needs .into_iter().map(|v| v.to_string()).collect() instead of .to_string().
    pub is_array: bool,
    /// When this column is a PostgreSQL range type, holds the lowercased PG cast
    /// (e.g. `"tstzrange"`) so INSERT/UPDATE SQL can include `$N::tstzrange`.
    pub pg_cast: Option<String>,
    /// True when this column was synthesised by composite-range collapsing
    /// (start/end → TSTZRANGE). These columns exist in the entity model and DDL
    /// but are NOT DTO fields: with `range_bounds` the planes convert them to
    /// and from the modeled start/end fields, without they are skipped.
    pub is_composite_range: bool,
    /// The modeled start/end fields a composite range column stores
    /// (issue #1053) — `Some` exactly on a composite-range column whose
    /// bounds the resolver could map. The write paths build the stored
    /// literal from them; the read paths split it back into both fields.
    pub range_bounds: Option<crate::composite_range::RangeBounds>,
    /// True when this column is a StructuredWrapper field stored as JSONB.
    /// The entity model holds `serde_json::Value` but the DTO may use
    /// `Vec<serde_json::Value>` when the property is an array. Emits
    /// serialization/deserialization conversions between the two.
    pub is_structured_wrapper: bool,
    /// True when this column is a media URL/MIME-type field managed by the
    /// dedicated upload/download handlers. Included in responses but excluded
    /// from create/update commands since media is set via separate endpoints.
    pub is_media: bool,
    /// The collection kind of an array (issue #664): a `set` hydrates into
    /// the DTO's `BTreeSet`; a distinct kind (`set` / unique list) dedupes on
    /// write. `List` for every scalar and every list — byte-identical.
    pub collection: codegraph_core::types::CollectionKind,
}

impl TreeColumn {
    /// Returns the DTO field name (falls back to `field_name`).
    pub fn dto_name(&self) -> &str {
        self.dto_field_name.as_deref().unwrap_or(&self.field_name)
    }

    /// How this column's DTO value becomes the value a write path stores.
    /// Every write path reads this one classification, so "which branch
    /// wins" is decided in one place: a structured wrapper first (it
    /// serializes to JSONB), then a differing DTO type (a codelist or other
    /// custom type, stored as its `Display` text), then a plain copy.
    #[must_use]
    pub fn dto_value_kind(&self) -> DtoValueKind {
        if self.is_structured_wrapper {
            DtoValueKind::StructuredWrapper {
                nullable: self.is_nullable,
                array: self.is_array,
            }
        } else if self.dto_rust_type.is_some() {
            DtoValueKind::Display {
                nullable: self.is_nullable,
                array: self.is_array,
            }
        } else if self.is_array && self.collection.is_distinct() {
            DtoValueKind::Collection {
                nullable: self.is_nullable,
                set: self.collection.is_set(),
            }
        } else {
            DtoValueKind::Plain
        }
    }
}

/// How a column's DTO value becomes the value a write path stores — the
/// ONE classification behind the create's `ActiveModel` assignments, the
/// update's assignments, and the head of a raw-SQL bind (issue #763).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DtoValueKind {
    /// A structured wrapper: the DTO carries a typed struct or vector, the
    /// column stores JSONB.
    StructuredWrapper { nullable: bool, array: bool },
    /// A codelist or other custom DTO type: stored as its `Display` text.
    Display { nullable: bool, array: bool },
    /// A distinct array (issue #664): a set (`BTreeSet` DTO → `Vec` column,
    /// already sorted and duplicate-free) collects; a unique list dedupes in
    /// order — the first occurrence wins.
    Collection { nullable: bool, set: bool },
    /// The same type on both sides.
    Plain,
}

/// Order-preserving dedupe of a `Vec` bound to `v` (issue #664 unique
/// lists): the first occurrence wins. `PartialEq` only — a unique list of
/// doubles (the documented float-set fallback) has no `Hash`.
pub const DEDUPE_ORDERED: &str = "{ let mut out = Vec::with_capacity(v.len()); for x in v { if !out.contains(&x) { out.push(x); } } out }";

/// Tracks a child (value object) table that the repository must persist and read.
#[allow(dead_code)]
#[derive(Debug)]
pub struct ChildTableInfo {
    /// Rust field name on parent DTO (e.g. "person_name")
    pub field_name: String,
    /// DTO struct name prefix (e.g. "CandidatePersonName")
    pub struct_name: String,
    /// SQL table name (e.g. "candidate_person_name")
    pub sql_table_name: String,
    /// SQL schema name (e.g. "recruiting")
    pub sql_schema_name: String,
    /// Parent FK column (e.g. "candidate_id")
    pub parent_fk_column: String,
    /// Whether this child is an array (Vec) or single (Option)
    pub is_array: bool,
    /// Columns in the child table (excluding id and parent FK)
    pub columns: Vec<ChildColumn>,
    /// Nested child tables (ValueObject properties within this child table)
    pub child_tables: Vec<ChildTableInfo>,
    /// Back-ref projection (issue #460): the contains-target is an entity,
    /// so rows live in the target entity's OWN table (`sql_table_name` is
    /// that table) linked by the synthetic `parent_fk_column` the DDL puts
    /// on it — never in a `{parent}_{feature}` child table.
    pub is_back_ref: bool,
    /// A MEDIA reference whose row the app writes (issue #707):
    /// `media::plan::media_upload_owned_fields` names this child's field for
    /// `through-app` domains, where the dedicated upload handler is the
    /// row's only writer. The READ path keeps the child (the response tree
    /// and the media handlers address the row) but every WRITE path —
    /// create's insert and update's delete-then-reinsert — must skip it, or
    /// an ordinary `PUT` would wipe the uploaded reference. Always `false`
    /// without `[media]`, and for `presigned` / client-direct (the client IS
    /// the writer there) — byte-identical.
    pub is_media: bool,
    /// The collection kind of an array (issue #664): a `set` hydrates into
    /// the DTO's `BTreeSet`; a distinct kind (`set` / unique list) dedupes on
    /// write. `List` for every scalar and every list — byte-identical.
    pub collection: codegraph_core::types::CollectionKind,
    /// The live predicate of a back-ref child whose entity soft-deletes
    /// (issue #1059), e.g. `"cancelled_on" IS NULL`: every read of the
    /// contained rows ANDs it in, so a soft-deleted contained entity never
    /// hydrates into its root. `None` for value-object rows (they have no
    /// lifecycle of their own) and for contained entities that hard-delete
    /// — byte-identical.
    pub live_filter: Option<String>,
}

impl ChildTableInfo {
    /// Whether the write paths emit SQL for this child — the ONE skip rule
    /// behind create's child inserts, update's delete-and-reinsert loop and
    /// the #852 lock selection. A media reference is written only by the
    /// upload handler (issue #707 — the request DTOs omit it, so an ordinary
    /// `PUT` must not delete it), and a child with neither data columns nor
    /// nested children has nothing to write.
    #[must_use]
    pub fn is_written(&self) -> bool {
        !self.is_media && !(self.columns.is_empty() && self.child_tables.is_empty())
    }
}

/// Tracks a junction (many-to-many) table persisted and read via raw SQL.
#[allow(dead_code)]
#[derive(Debug)]
pub struct JunctionTableInfo {
    /// Rust field name on parent DTO — raw junction property name, no `_id`
    /// suffix (e.g. "settlor_ids" → Vec<uuid::Uuid>).
    pub field_name: String,
    /// SQL table name — `<parent_table>_<raw_field>` (e.g. "trust_settlor_ids"),
    /// matching the DDL junction-table formula exactly.
    pub sql_table_name: String,
    /// SQL schema name (e.g. "core")
    pub sql_schema_name: String,
    /// Parent FK column (e.g. "case_id")
    pub parent_fk_column: String,
    /// Child FK column (e.g. "party_id")
    pub child_fk_column: String,
    /// Whether the schema marks the array property as required
    pub is_required: bool,
    /// The collection kind of an array (issue #664): a `set` hydrates into
    /// the DTO's `BTreeSet`; a distinct kind (`set` / unique list) dedupes on
    /// write. `List` for every scalar and every list — byte-identical.
    pub collection: codegraph_core::types::CollectionKind,
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct ChildColumn {
    pub field_name: String,
    pub pg_column_name: String,
    pub rust_type: String,
    pub is_nullable: bool,
    /// When the DTO uses a different type than the entity column (e.g. codelist enum
    /// `GenderCodeList` vs entity `String`), this holds the DTO type name.
    pub dto_rust_type: Option<String>,
    /// When this column is a PostgreSQL range type, holds the lowercased PG cast
    /// (e.g. `"tstzrange"`) so INSERT SQL can include `$N::tstzrange`.
    pub pg_cast: Option<String>,
    /// The modeled start/end fields a child table's composite range stores
    /// (issue #1053) — the child twin of `TreeColumn::range_bounds`.
    pub range_bounds: Option<crate::composite_range::RangeBounds>,
}
