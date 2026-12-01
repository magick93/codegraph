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

use crate::error::Result;

/// The soft-delete marker column every auditable table carries.
pub const SOFT_DELETE_COLUMN: &str = "deleted_at";

/// One entity's resolved persistence lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityLifecycle {
    /// Insert-only snapshot semantics (issue #284).
    pub append_only: bool,
    /// The table carries the soft-delete/audit band and reads filter
    /// soft-deleted rows (`include_deleted`).
    pub auditable: bool,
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
        let append_only =
            explicit_append_only || !operations.iter().any(|op| op == "update" || op == "delete");
        let auditable =
            design_auditable.unwrap_or_else(|| domain_auditable.unwrap_or(true)) && !append_only;
        Self {
            append_only,
            auditable,
        }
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
        let mut operations =
            crate::api::api_model::resolve_entity_operations(db, config, domain, title).await;
        if let Some(design_ops) = design_surface.operations_for(title) {
            operations = design_ops;
        }
        let explicit_append_only = config
            .domains
            .get(domain)
            .and_then(|d| d.get_entity_config(title))
            .is_some_and(|ec| ec.is_append_only());
        Ok(Self::decide(
            explicit_append_only,
            &operations,
            design_surface
                .design_for(title)
                .map(|design| design.flags.auditable),
            config.domains.get(domain).and_then(|d| d.auditable),
        ))
    }

    /// `Some("deleted_at")` exactly when the entity is auditable.
    pub fn soft_delete_marker(&self) -> Option<&'static str> {
        self.auditable.then_some(SOFT_DELETE_COLUMN)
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
}
