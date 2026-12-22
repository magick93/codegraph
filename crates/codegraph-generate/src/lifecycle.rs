//! Persistence lifecycle facts — the ONE source (issue #786, Option B).
//!
//! Whether an entity's table carries the soft-delete / audit band
//! (`deleted_at`, `deleted_by`, `updated_by`, …) and whether its reads
//! filter soft-deleted rows used to be re-derived in eight places. Some read a
//! `PolicyNode` plane that has had NO production producer since
//! `policy_ingest.rs` was deleted (#415). Others ignored the `.ddd` design
//! flag (the DDL) or the append-only rule (`workflow_action`, `ux/sort`).
//! Every plane now asks [`EntityLifecycle::resolve`]:
//!
//! - **append-only** (issue #284) = the explicit `entity_config.append_only`
//!   flag, or effective operations (design override included) with neither
//!   `update` nor `delete`. Insert-only tables carry no audit band.
//! - **auditable** = (the `.ddd` design's `flags.auditable` when a design
//!   exists for the title — Sculptor default ON, `!auditable` opts out —
//!   else the domain's `auditable`, default ON) AND NOT append-only.
//! - **soft-delete marker** = `deleted_at` exactly when auditable.
//!
//! Decision record: `docs/tdd/786-persistence-lifecycle-single-source.tdd.md`.

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{
    DddDeletedVisibility, DddDeletion, DddDeletionPropagation, DddLifecycle, DddMarkerKind,
};

use crate::error::Result;

/// The soft-delete marker column every auditable table carries.
pub const SOFT_DELETE_COLUMN: &str = "deleted_at";

/// The optimistic-locking column of a versioned entity (issue #1091). Not
/// `version`: a modeled `version` feature is common.
pub const LOCK_VERSION_COLUMN: &str = "lock_version";

/// What marks a soft-deleted row (issue #1049): the synthetic `deleted_at`
/// timestamp of the default lifecycle, or the feature a `.ddd`
/// `lifecycle { marker … }` names. Every plane spells its read filter and
/// its delete through these methods, so the predicate cannot drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoftDeleteMarker {
    /// The marked column (snake_case).
    pub column: String,
    /// The marker kind.
    pub kind: DddMarkerKind,
    /// The enum literal meaning "deleted" (status markers only).
    pub value: Option<String>,
    /// The synthetic `deleted_at` band column (the default lifecycle), as
    /// opposed to a modeled feature.
    pub synthetic: bool,
}

impl SoftDeleteMarker {
    /// The default lifecycle's synthetic `deleted_at` timestamp.
    pub fn synthetic() -> Self {
        Self {
            column: SOFT_DELETE_COLUMN.to_string(),
            kind: DddMarkerKind::Timestamp,
            value: None,
            synthetic: true,
        }
    }

    /// `true` for the synthetic `deleted_at` (every pre-#1049 tree).
    pub fn is_synthetic(&self) -> bool {
        self.synthetic
    }

    /// The SQL "row is live" predicate over `col` (the caller's own column
    /// reference, so each site keeps its quoting): `col IS NULL`,
    /// `col IS NOT TRUE` or `col IS DISTINCT FROM 'Deleted'`.
    pub fn sql_live(&self, col: &str) -> String {
        match self.kind {
            DddMarkerKind::Timestamp => format!("{col} IS NULL"),
            DddMarkerKind::Boolean => format!("{col} IS NOT TRUE"),
            DddMarkerKind::Status => {
                format!(
                    "{col} IS DISTINCT FROM {}",
                    sql_literal(self.status_value())
                )
            }
        }
    }

    /// The SQL "row is deleted" predicate (the negation of [`Self::sql_live`]).
    pub fn sql_deleted(&self, col: &str) -> String {
        match self.kind {
            DddMarkerKind::Timestamp => format!("{col} IS NOT NULL"),
            DddMarkerKind::Boolean => format!("{col} IS TRUE"),
            DddMarkerKind::Status => {
                format!(
                    "{col} IS NOT DISTINCT FROM {}",
                    sql_literal(self.status_value())
                )
            }
        }
    }

    /// Whether a timestamp marker stamps a calendar date, from the marker
    /// column's Rust type — the ONE test both providers' writers use.
    #[must_use]
    pub fn marks_date(&self, rust_type: &str) -> bool {
        self.kind == DddMarkerKind::Timestamp
            && rust_type.contains("NaiveDate")
            && !rust_type.contains("NaiveDateTime")
    }

    /// The SQL assignment that soft-deletes a row: `col = NOW()` (or
    /// `CURRENT_DATE` for a date column, given its Rust type), `col = TRUE`
    /// or `col = 'Deleted'`.
    pub fn sql_mark(&self, col: &str, rust_type: &str) -> String {
        match self.kind {
            DddMarkerKind::Timestamp if self.marks_date(rust_type) => {
                format!("{col} = CURRENT_DATE")
            }
            DddMarkerKind::Timestamp => format!("{col} = NOW()"),
            DddMarkerKind::Boolean => format!("{col} = TRUE"),
            DddMarkerKind::Status => format!("{col} = {}", sql_literal(self.status_value())),
        }
    }

    /// The SeaORM `Column` variant (DeriveEntityModel's PascalCase).
    pub fn seaorm_column(&self, entity_mod: &str) -> String {
        format!(
            "crate::entity::{entity_mod}::Column::{}",
            codegraph_naming::to_pascal_case(&self.column)
        )
    }

    /// The SeaORM "row is live" filter expression.
    pub fn seaorm_live(&self, entity_mod: &str) -> String {
        let col = self.seaorm_column(entity_mod);
        match self.kind {
            DddMarkerKind::Timestamp => format!("{col}.is_null()"),
            DddMarkerKind::Boolean => {
                format!("sea_orm::Condition::any().add({col}.eq(false)).add({col}.is_null())")
            }
            DddMarkerKind::Status => format!(
                "sea_orm::Condition::any().add({col}.ne({:?})).add({col}.is_null())",
                self.status_value()
            ),
        }
    }

    /// The SeaORM ActiveModel assignment that soft-deletes a row, given the
    /// entity column's Rust type (`Option<…>` when nullable).
    pub fn seaorm_mark(&self, rust_type: &str) -> String {
        if self.synthetic {
            return "active.deleted_at = sea_orm::ActiveValue::Set(Some(chrono::Utc::now().into()));"
                .to_string();
        }
        let optional = rust_type.trim_start().starts_with("Option<");
        let value = match self.kind {
            DddMarkerKind::Timestamp if self.marks_date(rust_type) => {
                "chrono::Utc::now().date_naive()".to_string()
            }
            DddMarkerKind::Timestamp => "chrono::Utc::now().into()".to_string(),
            DddMarkerKind::Boolean => "true".to_string(),
            DddMarkerKind::Status => format!("{:?}.to_string()", self.status_value()),
        };
        let value = if optional {
            format!("Some({value})")
        } else {
            value
        };
        format!(
            "active.{} = sea_orm::ActiveValue::Set({value});",
            self.column
        )
    }

    /// Whether restoring a row names its target state: a Status marker's
    /// field has no single "live" value (issue #1049 slice B).
    #[must_use]
    pub fn restore_takes_state(&self) -> bool {
        self.kind == DddMarkerKind::Status
    }

    /// The enum literal meaning "deleted" (Status markers only).
    #[must_use]
    pub fn deleted_literal(&self) -> Option<&str> {
        (self.kind == DddMarkerKind::Status).then(|| self.status_value())
    }

    /// The Rust boolean "this loaded row is soft-deleted" over `{var}.{col}`,
    /// given the column's Rust type (the synthetic band column is optional).
    #[must_use]
    pub fn seaorm_is_deleted(&self, var: &str, rust_type: &str) -> String {
        let optional = self.synthetic || rust_type.trim_start().starts_with("Option<");
        let field = format!("{var}.{}", self.column);
        match (self.kind, optional) {
            (DddMarkerKind::Timestamp, true) => format!("{field}.is_some()"),
            (DddMarkerKind::Timestamp, false) => "true".to_string(),
            (DddMarkerKind::Boolean, true) => format!("{field} == Some(true)"),
            (DddMarkerKind::Boolean, false) => field,
            (DddMarkerKind::Status, true) => {
                format!("{field}.as_deref() == Some({:?})", self.status_value())
            }
            (DddMarkerKind::Status, false) => format!("{field} == {:?}", self.status_value()),
        }
    }

    /// The SeaORM ActiveModel assignment that restores a row: the marker
    /// cleared, or (Status) set to the `state` variable.
    #[must_use]
    pub fn seaorm_restore(&self, rust_type: &str, state_var: &str) -> String {
        let optional = self.synthetic || rust_type.trim_start().starts_with("Option<");
        let value = match self.kind {
            DddMarkerKind::Timestamp => "None".to_string(),
            DddMarkerKind::Boolean if optional => "Some(false)".to_string(),
            DddMarkerKind::Boolean => "false".to_string(),
            DddMarkerKind::Status if optional => format!("Some({state_var})"),
            DddMarkerKind::Status => state_var.to_string(),
        };
        format!(
            "active.{} = sea_orm::ActiveValue::Set({value});",
            self.column
        )
    }

    /// The SQL assignment that restores a row: `col = NULL`, `col = FALSE`
    /// or (Status) `col = :state`.
    #[must_use]
    pub fn sql_restore(&self, col: &str, state_param: &str) -> String {
        match self.kind {
            DddMarkerKind::Timestamp => format!("{col} = NULL"),
            DddMarkerKind::Boolean => format!("{col} = FALSE"),
            DddMarkerKind::Status => format!("{col} = {state_param}"),
        }
    }

    fn status_value(&self) -> &str {
        self.value.as_deref().unwrap_or_default()
    }
}

/// A single-quoted SQL string literal.
fn sql_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// One entity's resolved persistence lifecycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityLifecycle {
    /// Insert-only snapshot semantics (issue #284).
    pub append_only: bool,
    /// The table carries the audit band (`deleted_by`, `updated_by`, the
    /// demo flag) and the API-key scope policies: the design flag, else the
    /// domain's `auditable`, AND not append-only. A `.ddd` lifecycle block
    /// never changes it (issue #1049).
    pub audit_band: bool,
    /// The entity soft-deletes: its delete marks the row and its reads
    /// filter deleted rows (`include_deleted`). Exactly
    /// `soft_delete.is_some()` — the name every read/delete plane already
    /// asks.
    pub auditable: bool,
    /// What marks a deleted row; `None` for a hard-deleting entity.
    pub soft_delete: Option<SoftDeleteMarker>,
    /// Whether reads see deleted rows by default (soft deletion only).
    pub visibility: DddDeletedVisibility,
    /// How a delete reaches contained records.
    pub propagation: DddDeletionPropagation,
    /// The design declared a `lifecycle { … }` block.
    pub declared: bool,
    /// The row carries `lock_version` and every update bumps it (issue
    /// #1091): see [`Self::optimistic_lock_for`].
    pub optimistic_lock: bool,
}

impl EntityLifecycle {
    /// The pure decision, for callers that already hold the inputs.
    ///
    /// `design_auditable` is the `.ddd` design's `flags.auditable` when a
    /// design exists for the title; `domain_auditable` is the domain's
    /// configured `auditable` (default ON).
    pub fn decide(
        explicit_append_only: bool,
        operations: &[String],
        design_auditable: Option<bool>,
        domain_auditable: Option<bool>,
    ) -> Self {
        Self::decide_with(
            explicit_append_only,
            operations,
            design_auditable,
            domain_auditable,
            None,
        )
    }

    /// [`Self::decide`] plus the design's `lifecycle { … }` block (issue
    /// #1049). Without a block the result is exactly the pre-#1049
    /// decision: the synthetic `deleted_at` marker whenever the audit band
    /// applies.
    pub fn decide_with(
        explicit_append_only: bool,
        operations: &[String],
        design_auditable: Option<bool>,
        domain_auditable: Option<bool>,
        lifecycle: Option<&DddLifecycle>,
    ) -> Self {
        // A declared soft deletion marks rows (an UPDATE), so it is never
        // INFERRED append-only from the operation set — a contained entity
        // has no repository of its own and is soft-deleted through its
        // root's propagation (issue #1049). The explicit flag still wins.
        let declares_soft = lifecycle.is_some_and(|block| block.deletion == DddDeletion::Soft);
        let append_only = explicit_append_only
            || (!declares_soft && !operations.iter().any(|op| op == "update" || op == "delete"));
        let audit_band =
            design_auditable.unwrap_or_else(|| domain_auditable.unwrap_or(true)) && !append_only;
        let soft_delete = match lifecycle {
            None => audit_band.then(SoftDeleteMarker::synthetic),
            Some(_) if append_only => None,
            Some(block) => match (block.deletion, &block.marker) {
                (DddDeletion::Soft, Some(marker)) => Some(SoftDeleteMarker {
                    column: codegraph_naming::to_snake_case(&marker.field),
                    kind: marker.kind,
                    value: marker.value.clone(),
                    synthetic: false,
                }),
                // A soft deletion always carries its marker upstream; a
                // marker-less one cannot mark rows, so it deletes hard.
                (DddDeletion::Soft, None) | (DddDeletion::Hard, _) => None,
            },
        };
        let visibility = lifecycle
            .and_then(|block| block.visibility)
            .unwrap_or(DddDeletedVisibility::ExcludeByDefault);
        let propagation = lifecycle
            .map(|block| block.propagation)
            .unwrap_or(DddDeletionPropagation::Restrict);
        Self {
            append_only,
            audit_band,
            auditable: soft_delete.is_some(),
            soft_delete,
            visibility,
            propagation,
            declared: lifecycle.is_some(),
            optimistic_lock: false,
        }
    }

    /// Whether an entity is versioned (issue #1091): an ENTITY design whose
    /// `optimisticLocking` flag is on (the Sculptor default), that is not
    /// append-only and whose effective operations update rows. Entities
    /// without a `.ddd` design are never versioned. The ONE rule every plane
    /// (DDL, entity, DTO, repository, command, handler, UI) reads.
    #[must_use]
    pub fn optimistic_lock_for(
        append_only: bool,
        operations: &[String],
        design: Option<&codegraph_core::types::DddDesignNode>,
    ) -> bool {
        design
            .is_some_and(|design| design.stereotype == "entity" && design.flags.optimistic_locking)
            && !append_only
            && operations.iter().any(|op| op == "update")
    }

    /// Resolve over the graph + config (the design surface and the effective,
    /// design-aware operation set).
    pub async fn resolve(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        domain: &str,
        title: &str,
    ) -> Result<Self> {
        let design_surface = crate::ddd::design::DddDesignSurface::from_graph(db).await?;
        let operations =
            crate::ddd::query::effective_operations(db, &design_surface, config, domain, title)
                .await;
        Ok(Self::of(
            config,
            domain,
            title,
            &operations,
            &design_surface,
        ))
    }

    /// The lifecycle of `title`, given its effective `operations` and the
    /// design surface.
    #[must_use]
    pub fn of(
        config: &DomainConfig,
        domain: &str,
        title: &str,
        operations: &[String],
        design_surface: &crate::ddd::design::DddDesignSurface,
    ) -> Self {
        let explicit_append_only = config
            .domains
            .get(domain)
            .and_then(|d| d.get_entity_config(title))
            .is_some_and(|ec| ec.is_append_only());
        let design = design_surface.design_for(title);
        let mut lifecycle = Self::decide_with(
            explicit_append_only,
            operations,
            design.map(|design| design.flags.auditable),
            config.domains.get(domain).and_then(|d| d.auditable),
            design.and_then(|design| design.lifecycle.as_ref()),
        );
        lifecycle.optimistic_lock =
            Self::optimistic_lock_for(lifecycle.append_only, operations, design);
        lifecycle
    }

    /// The marker column when the entity soft-deletes.
    pub fn soft_delete_marker(&self) -> Option<&str> {
        self.soft_delete.as_ref().map(|m| m.column.as_str())
    }

    /// The table carries the synthetic `deleted_at` band column.
    pub fn synthetic_soft_delete(&self) -> bool {
        self.soft_delete
            .as_ref()
            .is_some_and(SoftDeleteMarker::is_synthetic)
    }
}

/// The versioned entities whose model already declares a feature that
/// snake-cases to [`LOCK_VERSION_COLUMN`] (issue #1091): the generated column
/// would collide with it, so each is a named pre-generation refusal (check
/// `optimistic_lock`). The fix is renaming the feature, or `!optimisticLocking`
/// on the design.
pub async fn lock_version_refusals(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
) -> Result<Vec<String>> {
    let design_surface = crate::ddd::design::DddDesignSurface::from_graph(db).await?;
    let mut refusals = Vec::new();
    for entry in crate::ordering::compute_generation_order(db, config).await? {
        if design_surface.design_for(&entry.schema_title).is_none() {
            continue;
        }
        let lifecycle =
            EntityLifecycle::resolve(db, config, &entry.domain, &entry.schema_title).await?;
        if !lifecycle.optimistic_lock {
            continue;
        }
        for prop in db.get_properties(&entry.schema_title).await? {
            if codegraph_naming::to_snake_case(&prop.name) == LOCK_VERSION_COLUMN {
                refusals.push(format!(
                    "`{}` (domain `{}`) is versioned (`optimisticLocking`, the design default) but declares a feature `{}` — it collides with the generated `{LOCK_VERSION_COLUMN}` column; rename the feature or mark the design `!optimisticLocking`",
                    entry.schema_title, entry.domain, prop.name
                ));
            }
        }
    }
    Ok(refusals)
}

/// The `lock_version` member as the response JSON spells it (the project's
/// DTO casing): what the UI planes read and send back as `If-Match`.
#[must_use]
pub fn lock_version_json_key(project: &crate::ProjectConfig) -> String {
    if project.codegen.dto_key_casing == crate::project_config::DtoKeyCasing::Camel {
        "lockVersion".to_string()
    } else {
        LOCK_VERSION_COLUMN.to_string()
    }
}

/// Whether a table is global (not tenant-scoped). There is no tenancy
/// configuration for global tables yet: every table is tenant-scoped and
/// carries `platform_organization_id`. ONE stub for every plane, so the
/// future config lands in one place.
pub fn is_global_entity(_table_name: &str, _config: &DomainConfig) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ops(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    const CRUD: &[&str] = &["create", "read", "update", "delete", "list"];

    #[test]
    fn the_domain_default_is_auditable() {
        let lc = EntityLifecycle::decide(false, &ops(CRUD), None, None);
        assert!(lc.auditable && !lc.append_only);
        assert_eq!(lc.soft_delete_marker(), Some("deleted_at"));
    }

    #[test]
    fn a_domain_opt_out_is_honoured() {
        let lc = EntityLifecycle::decide(false, &ops(CRUD), None, Some(false));
        assert!(!lc.auditable);
        assert_eq!(lc.soft_delete_marker(), None);
    }

    #[test]
    fn append_only_is_never_auditable() {
        let explicit = EntityLifecycle::decide(true, &ops(&["create", "read"]), Some(true), None);
        assert!(explicit.append_only && !explicit.auditable);
        let inferred =
            EntityLifecycle::decide(false, &ops(&["create", "read", "list"]), None, None);
        assert!(inferred.append_only && !inferred.auditable);
    }

    #[test]
    fn the_design_flag_wins_over_the_domain_both_ways() {
        let on = EntityLifecycle::decide(false, &ops(CRUD), Some(true), Some(false));
        assert!(on.auditable);
        let off = EntityLifecycle::decide(false, &ops(CRUD), Some(false), Some(true));
        assert!(!off.auditable);
    }

    fn soft_block(kind: DddMarkerKind, field: &str, value: Option<&str>) -> DddLifecycle {
        DddLifecycle {
            deletion: DddDeletion::Soft,
            marker: Some(codegraph_core::types::DddDeletionMarker {
                kind,
                field: field.to_string(),
                value: value.map(str::to_string),
            }),
            visibility: Some(DddDeletedVisibility::IncludeByDefault),
            propagation: DddDeletionPropagation::SoftCascade,
        }
    }

    #[test]
    fn no_block_is_the_pre_1049_decision() {
        let lc = EntityLifecycle::decide_with(false, &ops(CRUD), Some(true), None, None);
        assert!(lc.audit_band && lc.auditable && !lc.declared);
        assert_eq!(lc.soft_delete, Some(SoftDeleteMarker::synthetic()));
        assert!(lc.synthetic_soft_delete());
        assert_eq!(lc.visibility, DddDeletedVisibility::ExcludeByDefault);
    }

    #[test]
    fn a_soft_block_marks_the_modeled_feature_and_keeps_the_band() {
        let block = soft_block(DddMarkerKind::Boolean, "isArchived", None);
        let lc = EntityLifecycle::decide_with(false, &ops(CRUD), Some(true), None, Some(&block));
        assert!(lc.audit_band && lc.auditable && lc.declared && !lc.synthetic_soft_delete());
        assert_eq!(lc.soft_delete_marker(), Some("is_archived"));
        assert_eq!(lc.visibility, DddDeletedVisibility::IncludeByDefault);
        assert_eq!(lc.propagation, DddDeletionPropagation::SoftCascade);
    }

    #[test]
    fn a_soft_block_is_never_inferred_append_only() {
        // A contained entity (no repository: an empty op set) soft-deletes
        // through its root's propagation; the explicit flag still wins.
        let block = soft_block(DddMarkerKind::Timestamp, "cancelledOn", None);
        let contained = EntityLifecycle::decide_with(false, &[], None, None, Some(&block));
        assert!(!contained.append_only && contained.auditable);
        assert_eq!(contained.soft_delete_marker(), Some("cancelled_on"));
        let explicit = EntityLifecycle::decide_with(true, &[], None, None, Some(&block));
        assert!(explicit.append_only && !explicit.auditable);
    }

    #[test]
    fn a_hard_block_deletes_hard_but_keeps_the_audit_band() {
        let block = DddLifecycle {
            deletion: DddDeletion::Hard,
            marker: None,
            visibility: None,
            propagation: DddDeletionPropagation::Cascade,
        };
        let lc = EntityLifecycle::decide_with(false, &ops(CRUD), Some(true), None, Some(&block));
        assert!(
            lc.audit_band,
            "the scope/audit band never follows the lifecycle"
        );
        assert!(!lc.auditable && lc.soft_delete.is_none());
    }

    fn entity_design(
        stereotype: &str,
        optimistic_locking: bool,
    ) -> codegraph_core::types::DddDesignNode {
        serde_json::from_value(serde_json::json!({
            "application": "Notes",
            "module": "notes",
            "class": "Note",
            "resolved_title": "Note",
            "stereotype": stereotype,
            "is_abstract": false,
            "ordinal": 0,
            "flags": {
                "scaffold": false,
                "auditable": true,
                "optimistic_locking": optimistic_locking,
                "non_persistent": false,
                "cache": false,
            },
        }))
        .expect("a design node")
    }

    #[test]
    fn the_lock_follows_the_entity_design_default() {
        let locked = entity_design("entity", true);
        assert!(EntityLifecycle::optimistic_lock_for(
            false,
            &ops(CRUD),
            Some(&locked)
        ));
        // `!optimisticLocking` opts out; a value design is never versioned.
        let opted_out = entity_design("entity", false);
        assert!(!EntityLifecycle::optimistic_lock_for(
            false,
            &ops(CRUD),
            Some(&opted_out)
        ));
        let value = entity_design("value", true);
        assert!(!EntityLifecycle::optimistic_lock_for(
            false,
            &ops(CRUD),
            Some(&value)
        ));
        // No design, no update, or append-only: nothing to version.
        assert!(!EntityLifecycle::optimistic_lock_for(
            false,
            &ops(CRUD),
            None
        ));
        assert!(!EntityLifecycle::optimistic_lock_for(
            false,
            &ops(&["create", "read", "delete"]),
            Some(&locked)
        ));
        assert!(!EntityLifecycle::optimistic_lock_for(
            true,
            &ops(CRUD),
            Some(&locked)
        ));
    }

    #[test]
    fn marker_predicates_follow_the_kind() {
        let ts = SoftDeleteMarker::synthetic();
        assert_eq!(ts.sql_live("deleted_at"), "deleted_at IS NULL");
        assert_eq!(ts.sql_mark("\"deleted_at\"", ""), "\"deleted_at\" = NOW()");
        assert_eq!(
            ts.seaorm_live("order"),
            "crate::entity::order::Column::DeletedAt.is_null()"
        );
        let flag = SoftDeleteMarker {
            column: "is_archived".into(),
            kind: DddMarkerKind::Boolean,
            value: None,
            synthetic: false,
        };
        assert_eq!(
            flag.sql_live("\"is_archived\""),
            "\"is_archived\" IS NOT TRUE"
        );
        assert_eq!(flag.sql_mark("is_archived", "bool"), "is_archived = TRUE");
        assert_eq!(
            flag.seaorm_mark("bool"),
            "active.is_archived = sea_orm::ActiveValue::Set(true);"
        );
        let status = SoftDeleteMarker {
            column: "state".into(),
            kind: DddMarkerKind::Status,
            value: Some("Archived".into()),
            synthetic: false,
        };
        assert_eq!(
            status.sql_live("state"),
            "state IS DISTINCT FROM 'Archived'"
        );
        assert_eq!(
            status.sql_deleted("state"),
            "state IS NOT DISTINCT FROM 'Archived'"
        );
        assert_eq!(
            status.seaorm_live("order"),
            "sea_orm::Condition::any().add(crate::entity::order::Column::State.ne(\"Archived\")).add(crate::entity::order::Column::State.is_null())"
        );
        let date = SoftDeleteMarker {
            column: "removed_on".into(),
            kind: DddMarkerKind::Timestamp,
            value: None,
            synthetic: false,
        };
        assert_eq!(
            date.seaorm_mark("Option<chrono::NaiveDate>"),
            "active.removed_on = sea_orm::ActiveValue::Set(Some(chrono::Utc::now().date_naive()));"
        );
        // Both providers stamp a date column with today's date.
        assert_eq!(
            date.sql_mark("removed_on", "Option<chrono::NaiveDate>"),
            "removed_on = CURRENT_DATE"
        );
        assert_eq!(
            date.sql_mark("removed_at", "Option<chrono::NaiveDateTime>"),
            "removed_at = NOW()"
        ); // Restore (slice B): the deleted test and the clearing write.
        assert_eq!(
            date.seaorm_is_deleted("model", "Option<chrono::NaiveDate>"),
            "model.removed_on.is_some()"
        );
        assert_eq!(
            date.seaorm_restore("Option<chrono::NaiveDate>", "state"),
            "active.removed_on = sea_orm::ActiveValue::Set(None);"
        );
        assert_eq!(flag.seaorm_is_deleted("model", "bool"), "model.is_archived");
        assert_eq!(
            flag.sql_restore("is_archived", ":state"),
            "is_archived = FALSE"
        );
        assert!(status.restore_takes_state());
        assert_eq!(status.deleted_literal(), Some("Archived"));
        assert_eq!(
            status.seaorm_is_deleted("model", "String"),
            "model.state == \"Archived\""
        );
        assert_eq!(
            status.seaorm_restore("String", "state"),
            "active.state = sea_orm::ActiveValue::Set(state);"
        );
        assert_eq!(
            status.sql_restore("\"state\"", ":state"),
            "\"state\" = :state"
        );
    }
}
