//! How a `.ddd` lifecycle's delete reaches the records an entity contains
//! (issue #1049 slice C, the `propagation` member).
//!
//! The contained records are the children the repository tree knows: the
//! value-object rows of `contains` features (their own child tables) and
//! the contained ENTITIES of a refers-wins `contains` (rows in the target's
//! own table, linked by the synthetic back-ref FK). The plan lowers each
//! child to steps the repository runs INSIDE the delete transaction, before
//! the parent row is marked or removed — on both providers, with no DDL
//! change (an entity without a lifecycle block plans nothing).
//!
//! | propagation | soft delete of the parent | hard delete / purge of the parent |
//! |---|---|---|
//! | `Restrict` | refuse (409) while a live contained entity exists | refuse while any contained entity exists |
//! | `Cascade` | soft-delete children that soft-delete, delete the rest; value rows stay with the parent | the FK cascade (unchanged) |
//! | `SoftCascade` | soft-delete every contained entity (one that cannot is a named refusal) | refused upstream (E0432) |
//! | `Ignore` | nothing | contained entities are detached (`fk = NULL`) |
//!
//! Value-object rows have no lifecycle of their own: under a soft delete
//! they stay with (and are hidden with) the parent; under a hard delete
//! they go with it by FK. No propagation acts on them — `Restrict` refuses
//! only over contained ENTITIES (issue #1062: a value object is part of the
//! aggregate, not a record it contains). Media references are owned by the
//! media plane and are skipped.

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::DddDeletionPropagation;

use crate::ddd::repository_emitter::ChildTableInfo;
use crate::error::Result;
use crate::lifecycle::EntityLifecycle;

/// The repository error a `Restrict` refusal raises (the command maps it to
/// Conflict, 409).
pub const CONTAINED_RECORDS_ERROR: &str = "Entity has contained records";

/// What one step does to a contained table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainedAction {
    /// Refuse while a row exists (`live` narrows to live rows).
    RefuseIfAny { live: Option<String> },
    /// Soft-delete the live rows: `SET {assignment} WHERE {live}`.
    Mark { assignment: String, live: String },
    /// Delete the rows.
    Delete,
    /// Detach the rows (`fk = NULL`).
    Detach,
}

/// One step over a contained table, keyed by the parent id (`$1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropagationStep {
    /// The schema-qualified, quoted table.
    pub table: String,
    /// The FK column naming the parent.
    pub fk: String,
    pub action: ContainedAction,
}

impl PropagationStep {
    /// The step's SQL with the parent id as `param` (`$1` / `:id`).
    #[must_use]
    pub fn sql(&self, param: &str) -> String {
        let (table, fk) = (&self.table, &self.fk);
        match &self.action {
            ContainedAction::RefuseIfAny { live } => format!(
                "SELECT EXISTS (SELECT 1 FROM {table} WHERE \"{fk}\" = {param}{}) AS found",
                live.as_deref()
                    .map(|l| format!(" AND {l}"))
                    .unwrap_or_default()
            ),
            ContainedAction::Mark { assignment, live } => {
                format!("UPDATE {table} SET {assignment} WHERE \"{fk}\" = {param} AND {live}")
            }
            ContainedAction::Delete => format!("DELETE FROM {table} WHERE \"{fk}\" = {param}"),
            ContainedAction::Detach => {
                format!("UPDATE {table} SET \"{fk}\" = NULL WHERE \"{fk}\" = {param}")
            }
        }
    }
}

/// The steps of a soft delete and of a hard delete (or purge).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PropagationPlan {
    pub soft: Vec<PropagationStep>,
    pub hard: Vec<PropagationStep>,
}

/// Plan the propagation of `lifecycle` over the tree's top-level children.
/// Errors are the named refusals ([`propagation_refusals`] surfaces them
/// before generation).
pub async fn propagation_plan(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    title: &str,
    lifecycle: &EntityLifecycle,
    children: &[ChildTableInfo],
) -> Result<std::result::Result<PropagationPlan, String>> {
    let mut plan = PropagationPlan::default();
    if !lifecycle.declared {
        return Ok(Ok(plan));
    }
    for child in children.iter().filter(|child| !child.is_media) {
        let table = format!("\"{}\".\"{}\"", child.sql_schema_name, child.sql_table_name);
        // Value-object rows are part of the aggregate, not contained
        // records with a lifecycle of their own: they go with the parent
        // under every propagation, `Restrict` included (issue #1062).
        if !child.is_back_ref {
            continue;
        }
        let contained = contained_entity_marker(db, config, domain, child).await?;
        if let Err(refusal) = plan_contained_entity(
            &mut plan,
            lifecycle.propagation,
            ContainedEntity {
                table,
                fk: child.parent_fk_column.clone(),
                label: &child.field_name,
                entity_table: &child.sql_table_name,
                marker: contained.as_ref(),
            },
            title,
            domain,
        ) {
            return Ok(Err(refusal));
        }
    }
    // Issue #1065: the members of an authored aggregate boundary (`entity X
    // aggregate Root`) that link to the root through a config/refers FK are
    // contained records too — one routed level, the members the router and
    // the invariant plane read (`AuthoredBoundaryIndex::members_of`).
    for (member, table, fk) in authored_members(db, config, domain, title, children).await? {
        let marker = entity_marker(db, config, domain, &member).await?;
        if let Err(refusal) = plan_contained_entity(
            &mut plan,
            lifecycle.propagation,
            ContainedEntity {
                table: format!("\"{}\".\"{}\"", domain, table),
                fk,
                label: &member,
                entity_table: &table,
                marker: marker.as_ref(),
            },
            title,
            domain,
        ) {
            return Ok(Err(refusal));
        }
    }
    if lifecycle.soft_delete.is_none() {
        plan.soft.clear();
    }
    Ok(Ok(plan))
}

/// A contained entity's table and marker, from either source (a back-ref
/// child of the tree or an authored aggregate member).
struct ContainedEntity<'a> {
    /// The schema-qualified, quoted table.
    table: String,
    /// The FK column naming the parent.
    fk: String,
    /// What the refusal calls the records (a field or a member class).
    label: &'a str,
    /// The bare table name the refusal names.
    entity_table: &'a str,
    /// Its soft-delete marker with the column's Rust type; `None` when it
    /// deletes hard.
    marker: Option<&'a (crate::lifecycle::SoftDeleteMarker, String)>,
}

/// Push the steps `propagation` takes over one contained entity. `Err` is
/// the named `SoftCascade`-over-a-hard-deleting-entity refusal.
fn plan_contained_entity(
    plan: &mut PropagationPlan,
    propagation: DddDeletionPropagation,
    entity: ContainedEntity<'_>,
    title: &str,
    domain: &str,
) -> std::result::Result<(), String> {
    let step = |action: ContainedAction| PropagationStep {
        table: entity.table.clone(),
        fk: entity.fk.clone(),
        action,
    };
    let live = entity
        .marker
        .map(|(marker, _)| marker.sql_live(&format!("\"{}\"", marker.column)));
    match propagation {
        DddDeletionPropagation::Restrict => {
            plan.soft.push(step(ContainedAction::RefuseIfAny { live }));
            plan.hard
                .push(step(ContainedAction::RefuseIfAny { live: None }));
        }
        DddDeletionPropagation::Cascade => plan.soft.push(step(match entity.marker {
            Some((marker, rust_type)) => mark(marker, rust_type),
            None => ContainedAction::Delete,
        })),
        DddDeletionPropagation::SoftCascade => match entity.marker {
            Some((marker, rust_type)) => plan.soft.push(step(mark(marker, rust_type))),
            None => {
                return Err(format!(
                    "lifecycle of `{title}` (domain `{domain}`): `propagation SoftCascade` \
                     soft-deletes the contained `{}` records, but `{}` does not soft-delete \
                     — give it a soft `lifecycle`, or use `Cascade` (issue #1049)",
                    entity.label, entity.entity_table
                ));
            }
        },
        DddDeletionPropagation::Ignore => plan.hard.push(step(ContainedAction::Detach)),
    }
    Ok(())
}

/// The authored aggregate members of `title` not already reached as a
/// back-ref child of its tree: `(member title, table, FK column)`, the FK
/// from the canonical resolver (config `parent_ref` → authored → graph
/// candidate). A member whose FK cannot be resolved is skipped (the router
/// mounts it flat, so there is no link to propagate along).
async fn authored_members(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    title: &str,
    children: &[ChildTableInfo],
) -> Result<Vec<(String, String, String)>> {
    let index =
        crate::ddd::aggregate::AuthoredBoundaryIndex::from_graph(db, &config.defaults.type_suffix)
            .await;
    if index.is_empty() {
        return Ok(Vec::new());
    }
    let members: Vec<String> = index
        .members_of(title, domain)
        .into_iter()
        .map(str::to_string)
        .collect();
    if members.is_empty() {
        return Ok(Vec::new());
    }
    let candidates = db.get_parent_candidates().await.unwrap_or_default();
    let mut out = Vec::new();
    for member in members {
        let Some(schema) = db.get_schema_in_domain(&member, domain).await? else {
            continue;
        };
        let table = schema.pg_table_name().to_string();
        if children.iter().any(|child| child.sql_table_name == table) {
            continue;
        }
        let entity_cfg = config
            .domains
            .get(domain)
            .and_then(|entry| entry.get_entity_config(&member));
        let Some(fk) = crate::fk::resolve_parent_fk_column_same_domain(
            &member,
            &candidates,
            entity_cfg,
            domain,
            config,
            db,
        )
        .await
        else {
            continue;
        };
        out.push((member, table, fk));
    }
    Ok(out)
}

/// The soft-delete step of a contained entity. `rust_type` is the marker
/// column's Rust type, so a date marker is stamped `CURRENT_DATE` exactly as
/// the entity's own delete stamps it (issue #1066).
fn mark(marker: &crate::lifecycle::SoftDeleteMarker, rust_type: &str) -> ContainedAction {
    let col = format!("\"{}\"", marker.column);
    ContainedAction::Mark {
        assignment: marker.sql_mark(&col, rust_type),
        live: marker.sql_live(&col),
    }
}

/// The soft-delete marker of a contained entity (its table is a generated
/// entity table of the domain) with the marker column's Rust type (empty
/// for the synthetic band column), `None` when it hard-deletes. The one
/// lookup behind the propagation steps.
async fn contained_entity_marker(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    child: &ChildTableInfo,
) -> Result<Option<(crate::lifecycle::SoftDeleteMarker, String)>> {
    for schema in db.list_schemas(Some(domain)).await? {
        if *schema.pg_table_name() == child.sql_table_name {
            return entity_marker(db, config, domain, &schema.title).await;
        }
    }
    Ok(None)
}

/// The soft-delete marker of the entity `title` with the marker column's
/// Rust type (empty for the synthetic band column), `None` when it
/// hard-deletes.
async fn entity_marker(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    title: &str,
) -> Result<Option<(crate::lifecycle::SoftDeleteMarker, String)>> {
    let Some(marker) = EntityLifecycle::resolve(db, config, domain, title)
        .await?
        .soft_delete
    else {
        return Ok(None);
    };
    let rust_type = if marker.synthetic {
        String::new()
    } else {
        db.get_properties(title)
            .await?
            .iter()
            .find(|p| codegraph_naming::to_snake_case(&p.name) == marker.column)
            .map(codegraph_core::types::PropertyNode::rust_field_type)
            .unwrap_or_default()
    };
    Ok(Some((marker, rust_type)))
}

/// The live predicate a root's read of a contained entity ANDs in (issue
/// #1059): the child's own marker, unless its lifecycle shows deleted rows
/// by default (`IncludeByDefault`) — the same rule `?include=` follows
/// (`include_soft_delete_marker`). `None` when the child hard-deletes.
pub(crate) async fn contained_entity_read_filter(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    child: &ChildTableInfo,
) -> Result<Option<String>> {
    for schema in db.list_schemas(Some(domain)).await? {
        if *schema.pg_table_name() == child.sql_table_name {
            let lifecycle = EntityLifecycle::resolve(db, config, domain, &schema.title).await?;
            if lifecycle.visibility == codegraph_core::types::DddDeletedVisibility::IncludeByDefault
            {
                return Ok(None);
            }
            return Ok(lifecycle
                .soft_delete
                .map(|marker| marker.sql_live(&format!("\"{}\"", marker.column))));
        }
    }
    Ok(None)
}

/// Every named propagation refusal over the graph (the validation pass's
/// `entity_lifecycle` check): each entity whose design declares a
/// lifecycle is planned over its own repository tree.
pub async fn propagation_refusals(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
) -> Result<Vec<String>> {
    let designs = crate::ddd::design::DddDesignSurface::from_graph(db).await?;
    let mut refusals = Vec::new();
    for schema in db.list_schemas(None).await? {
        let Some(domain) = schema.domain.as_deref() else {
            continue;
        };
        if designs
            .design_for(&schema.title)
            .and_then(|design| design.lifecycle.as_ref())
            .is_none()
        {
            continue;
        }
        let lifecycle = EntityLifecycle::resolve(db, config, domain, &schema.title).await?;
        let tree = crate::ddd::repository_emitter::RepositoryImplEmitter
            .query_entity_tree(db, &schema.title, domain, config, None)
            .await?;
        if let Err(refusal) = propagation_plan(
            db,
            config,
            domain,
            &schema.title,
            &lifecycle,
            &tree.child_tables,
        )
        .await?
        {
            refusals.push(refusal);
        }
    }
    Ok(refusals)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_render_parameterised_sql() {
        let refuse = PropagationStep {
            table: "\"shop\".\"order_lines\"".into(),
            fk: "order_id".into(),
            action: ContainedAction::RefuseIfAny { live: None },
        };
        assert_eq!(
            refuse.sql("$1"),
            "SELECT EXISTS (SELECT 1 FROM \"shop\".\"order_lines\" WHERE \"order_id\" = $1) AS found"
        );
        let mark = PropagationStep {
            action: ContainedAction::Mark {
                assignment: "\"deleted_at\" = NOW()".into(),
                live: "\"deleted_at\" IS NULL".into(),
            },
            ..refuse.clone()
        };
        assert_eq!(
            mark.sql(":id"),
            "UPDATE \"shop\".\"order_lines\" SET \"deleted_at\" = NOW() WHERE \"order_id\" = :id AND \"deleted_at\" IS NULL"
        );
        let detach = PropagationStep {
            action: ContainedAction::Detach,
            ..refuse
        };
        assert_eq!(
            detach.sql("$1"),
            "UPDATE \"shop\".\"order_lines\" SET \"order_id\" = NULL WHERE \"order_id\" = $1"
        );
    }
}
