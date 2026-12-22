use std::collections::{HashMap, HashSet};

use codegraph_core::traits::GraphQuerier;
use codegraph_type_contracts::RefClassificationKind;

use crate::db::ddl::accumulators::DdlAccumulators;
use crate::db::ddl::types::{ChildTableDef, ColumnDef, ForeignKeyDef, IndexDef};
use crate::error::{Error, Result};
use codegraph_config::DomainConfig;

use super::children::inject_child_tenant_columns;
use super::columns::column_info_to_ddl;
use super::enrich::is_global_entity;
use super::keywords::strip_rsharp;

pub(super) async fn add_parent_fk(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    schema_title: &str,
    entity_cfg: Option<&codegraph_config::EntityConfig>,
    parent_candidates: &[codegraph_core::types::ParentCandidate],
    artifacts: &mut DdlAccumulators,
) {
    if scalar_ref_inferred_parent(schema_title, entity_cfg, parent_candidates, config) {
        // Issue #1042: a graph-inferred parent found through the child's OWN
        // single reference is not a configured parent. The reference already
        // projects its `{name}_id` column and FK from the composition tree,
        // with the delete rule its multiplicity implies (`RESTRICT` when
        // required, `SET NULL` when optional — `entity_ref_on_delete`).
        // Re-adding the column here with `CASCADE` won the first-wins FK
        // dedup and made deleting the referenced row delete this one.
        return;
    }
    let ddl_props = db.get_properties(schema_title).await.unwrap_or_default();
    if let Some(fk_col) = crate::resolve_parent_fk_column(
        schema_title,
        parent_candidates,
        entity_cfg,
        &config.defaults.type_suffix,
    ) {
        let is_required = ddl_props.iter().any(|p| {
            codegraph_core::types::resolve_field(p).rust_field_name == fk_col
                || p.pg_column_name() == fk_col
        }) && ddl_props
            .iter()
            .find_map(|p| {
                let fd = codegraph_core::types::resolve_field(p);
                if fd.rust_field_name == fk_col || p.pg_column_name() == fk_col {
                    Some(p.is_required)
                } else {
                    None
                }
            })
            .unwrap_or(false);
        artifacts.columns.push(ColumnDef {
            name: fk_col.clone(),
            pg_type: "UUID".to_string(),
            nullable: !is_required,
            default: None,
            is_primary_key: false,
            is_array: false,
        });
        // Resolve the parent's schema and table for the FK constraint.
        // Manual config takes priority over graph detection.
        let mut fk_resolved = false;
        if let Some(ec) = entity_cfg
            && ec.role.as_deref() == Some("child")
            && let Some(ref parent_title) = ec.parent
            && let Ok(Some(parent_schema)) = db.get_schema_in_domain(parent_title, domain).await
        {
            let parent_domain = if config
                .domains
                .get(domain)
                .map(|d| d.entities.contains(parent_title))
                .unwrap_or(false)
            {
                domain
            } else {
                parent_schema.domain.as_deref().unwrap_or(domain)
            };
            artifacts.foreign_keys.push(ForeignKeyDef {
                column_name: strip_rsharp(&fk_col),
                column: fk_col.clone(),
                references_schema: parent_domain.to_string(),
                references_table: parent_schema.pg_table_name().clone(),
                references_column: "id".to_string(),
                on_delete: "CASCADE".to_string(),
                is_codelist: false,
            });
            fk_resolved = true;
        }
        if !fk_resolved {
            let stripped =
                crate::api::router::strip_suffix(schema_title, &config.defaults.type_suffix);
            if let Some(pc) = parent_candidates.iter().find(|pc| {
                crate::api::router::strip_suffix(&pc.child_title, &config.defaults.type_suffix)
                    == stripped
            }) && let Ok(Some(parent_schema)) =
                db.get_schema_in_domain(&pc.parent_title, domain).await
            {
                let parent_domain = if config
                    .domains
                    .get(domain)
                    .map(|d| d.entities.contains(&pc.parent_title))
                    .unwrap_or(false)
                {
                    domain
                } else {
                    parent_schema.domain.as_deref().unwrap_or(domain)
                };
                // `CASCADE` is ownership: a configured child or a `contains`
                // array. A `refers` array over a back-reference column the
                // child declares keeps the reference rule (issue #1046).
                let on_delete = if !parent_is_configured(entity_cfg)
                    && refers_array(db, &pc.parent_title, &pc.field_name).await
                {
                    codegraph_core::types::entity_ref_on_delete(is_required).to_string()
                } else {
                    "CASCADE".to_string()
                };
                artifacts.foreign_keys.push(ForeignKeyDef {
                    column_name: strip_rsharp(&fk_col),
                    column: fk_col,
                    references_schema: parent_domain.to_string(),
                    references_table: parent_schema.pg_table_name().clone(),
                    references_column: "id".to_string(),
                    on_delete,
                    is_codelist: false,
                });
            }
        }
    }
}

/// Whether the parent `resolve_parent_fk_column` would pick for this entity
/// is only a graph inference from the entity's own single reference
/// (`DetectionSource::ScalarRef`) — no `parent_ref`, and no `role = "child"`
/// with a `parent`, in `entity_config`. Such a reference stays an ordinary
/// FK column; `CASCADE` belongs to configured children and to the injected
/// back-reference of a one-to-many (`DetectionSource::ArrayItems`).
fn scalar_ref_inferred_parent(
    schema_title: &str,
    entity_cfg: Option<&codegraph_config::EntityConfig>,
    parent_candidates: &[codegraph_core::types::ParentCandidate],
    config: &DomainConfig,
) -> bool {
    if parent_is_configured(entity_cfg) {
        return false;
    }
    let suffix = &config.defaults.type_suffix;
    let stripped = crate::api::router::strip_suffix(schema_title, suffix);
    parent_candidates
        .iter()
        .find(|pc| crate::api::router::strip_suffix(&pc.child_title, suffix) == stripped)
        .is_some_and(|pc| pc.source == codegraph_core::types::DetectionSource::ScalarRef)
}

/// Whether `entity_config` names this entity's parent: a `parent_ref`, or
/// `role = "child"` with a `parent`.
fn parent_is_configured(entity_cfg: Option<&codegraph_config::EntityConfig>) -> bool {
    entity_cfg.is_some_and(|ec| {
        ec.parent_ref.is_some() || (ec.role.as_deref() == Some("child") && ec.parent.is_some())
    })
}

/// Whether `field_name` on `parent_title` is a many-valued plain reference
/// (`refers X[]`), as opposed to a containment.
async fn refers_array(db: &dyn GraphQuerier, parent_title: &str, field_name: &str) -> bool {
    db.get_properties(parent_title)
        .await
        .unwrap_or_default()
        .iter()
        .any(|p| {
            p.name == field_name
                && p.is_array
                && p.effective_kind() == Some(RefClassificationKind::EntityReference)
        })
}

pub(super) fn add_hierarchy_artifacts(
    entity_cfg: Option<&codegraph_config::EntityConfig>,
    artifacts: &mut DdlAccumulators,
    schema_name: &str,
    table_name: &str,
) {
    if let Some(ec) = entity_cfg
        && let Some(ref hierarchy_field) = ec.hierarchy_field
    {
        artifacts.columns.push(ColumnDef {
            name: hierarchy_field.clone(),
            pg_type: "UUID".to_string(),
            nullable: true,
            default: None,
            is_primary_key: false,
            is_array: false,
        });
        artifacts.foreign_keys.push(ForeignKeyDef {
            column: hierarchy_field.clone(),
            column_name: strip_rsharp(hierarchy_field),
            references_schema: schema_name.to_string(),
            references_table: table_name.to_string(),
            references_column: "id".to_string(),
            is_codelist: false,
            on_delete: "SET NULL".to_string(),
        });
        artifacts.indexes.push(IndexDef {
            name: format!("idx_{}_{}", table_name, hierarchy_field),
            columns: vec![hierarchy_field.clone()],
            unique: false,
        });
    }
}

/// Append-only lineage (issue #284): a nullable self-referencing
/// `predecessor_id` column + FK + index on every append-only table — the
/// pointer a successor snapshot row carries to the row it supersedes
/// (see [`crate::lineage`]). Table-prefixed index name: SQLite index
/// names are database-global.
pub(super) fn add_lineage_artifacts(
    append_only: bool,
    artifacts: &mut DdlAccumulators,
    schema_name: &str,
    table_name: &str,
) {
    if !append_only {
        return;
    }
    let column = crate::lineage::PREDECESSOR_COLUMN;
    artifacts.columns.push(ColumnDef {
        name: column.to_string(),
        pg_type: "UUID".to_string(),
        nullable: true,
        default: None,
        is_primary_key: false,
        is_array: false,
    });
    artifacts.foreign_keys.push(ForeignKeyDef {
        column: column.to_string(),
        column_name: column.to_string(),
        references_schema: schema_name.to_string(),
        references_table: table_name.to_string(),
        references_column: "id".to_string(),
        is_codelist: false,
        on_delete: "SET NULL".to_string(),
    });
    artifacts.indexes.push(IndexDef {
        name: format!("idx_{table_name}_{column}"),
        columns: vec![column.to_string()],
        unique: false,
    });
}

/// Sole-identity UNIQUE index (issue #821): a class with exactly ONE `id`
/// feature keeps it as its own column, and that column is a business
/// identity, so duplicates are refused. On a tenant-scoped table the index
/// is `(platform_organization_id, column)`: uniqueness per organization,
/// so a duplicate in another org can never act as an existence oracle.
/// The surrogate `id` stays the primary key and every FK's target.
///
/// Emitted only when the column is a real column of this table (a feature
/// projecting to a child table or JSONB gets none). The column is resolved
/// by [`crate::db::ddl::sole_identity_column`], the same derivation the
/// `sole_identity_fk_collision` WARN reads.
pub(super) async fn add_identity_unique_index(
    db: &dyn GraphQuerier,
    schema_title: &str,
    domain: &str,
    is_tenant_scoped: bool,
    artifacts: &mut DdlAccumulators,
    table_name: &str,
) {
    let props = match db.get_properties_in_domain(schema_title, domain).await {
        Ok(props) if !props.is_empty() => props,
        _ => db.get_properties(schema_title).await.unwrap_or_default(),
    };
    let Some(column) = crate::db::ddl::sole_identity_column(&props) else {
        return;
    };
    if !artifacts.columns.iter().any(|c| c.name == column) {
        return;
    }
    let mut columns = Vec::with_capacity(2);
    if is_tenant_scoped {
        columns.push("platform_organization_id".to_string());
    }
    columns.push(column.clone());
    artifacts.indexes.push(IndexDef {
        name: format!("uq_{table_name}_{column}"),
        columns,
        unique: true,
    });
}

pub(super) fn add_tree_columns(
    root: &codegraph_core::types::CompositionNode,
    table_name: &str,
    artifacts: &mut DdlAccumulators,
) {
    for col in &root.columns {
        if col.name == "id" {
            continue;
        }
        if let Some((cols, fks, checks, cmts)) = column_info_to_ddl(col, table_name) {
            artifacts.columns.extend(cols);
            artifacts.foreign_keys.extend(fks);
            artifacts.check_constraints.extend(checks);
            artifacts.comments.extend(cmts);
        }
    }

    // Deduplicate check constraints by name — duplicate ColumnInfo entries
    // from cross-domain schema merging produce duplicate constraints.
    {
        let mut seen = HashSet::new();
        artifacts
            .check_constraints
            .retain(|chk| seen.insert(chk.name.clone()));
    }
}

/// The set of (schema, table) pairs that will actually have migrations:
/// derived from [`compute_generation_order`] — the exact table universe the
/// DDL generator emits for (issue #448). The legacy config `entities` lists
/// ride inside the generation order, as does every graph schema with a
/// `pg_table_name` (mox/rosetta-first projects carry no `entities` key, and
/// their FK targets keep VO-shaped defaults until a classification pass
/// runs — the pre-#448 `is_entity`-only union dropped exactly those
/// targets, leaving reference columns constraint-less).
pub(super) async fn generated_table_set(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
) -> Result<GeneratedTables> {
    let order = crate::ordering::compute_generation_order(db, config).await?;
    let table_by_title: HashMap<String, String> = db
        .list_schemas(None)
        .await
        .map_err(|e| Error::Config(e.to_string()))?
        .into_iter()
        .filter(|s| !s.pg_table_name().is_empty())
        .map(|s| {
            let table = s.pg_table_name();
            (s.title, table)
        })
        .collect();
    Ok(GeneratedTables::from_pairs(order.into_iter().filter_map(
        |entry| {
            table_by_title
                .get(&entry.schema_title)
                .map(|table| (entry.domain, table.clone()))
        },
    )))
}

/// The emitted table universe: every `(schema, table)` pair that has a
/// migration, plus the schema each table name is emitted in when that is
/// unambiguous (issue #322).
///
/// A graph FK edge carries the domain the reference target was DECLARED in,
/// while the table is emitted in the domain that CLAIMED the title in
/// [`compute_generation_order`] (a config `entities` entry re-claims a
/// discovery-only title). The two disagree for a cross-domain-deduped
/// target; [`retain_generated_fks`] re-points such an FK at the schema the
/// table is actually emitted in instead of dropping it.
#[derive(Debug, Clone, Default)]
pub(in crate::db::ddl) struct GeneratedTables {
    pairs: HashSet<(String, String)>,
    /// table name → the single schema it is emitted in; `None` when the same
    /// table name is emitted in more than one schema (no remap is guessed).
    schema_by_table: HashMap<String, Option<String>>,
}

impl GeneratedTables {
    pub(in crate::db::ddl) fn from_pairs(
        pairs: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let mut out = Self::default();
        for (schema, table) in pairs {
            match out.schema_by_table.get_mut(&table) {
                None => {
                    out.schema_by_table
                        .insert(table.clone(), Some(schema.clone()));
                }
                Some(slot) => {
                    if slot.as_deref() != Some(schema.as_str()) {
                        *slot = None;
                    }
                }
            }
            out.pairs.insert((schema, table));
        }
        out
    }

    fn contains(&self, schema: &str, table: &str) -> bool {
        self.pairs
            .contains(&(schema.to_string(), table.to_string()))
    }

    /// Whether any schema emits `table` as an entity table.
    pub(in crate::db::ddl) fn emits_table(&self, table: &str) -> bool {
        self.schema_by_table.contains_key(table)
    }

    /// The schema `table` is emitted in, when exactly one schema emits it.
    fn emitted_schema(&self, table: &str) -> Option<&str> {
        self.schema_by_table.get(table).and_then(|s| s.as_deref())
    }
}

/// Keep only FKs whose target table is emitted, re-pointing an FK whose
/// declared schema differs from the table's emitted schema (issue #322).
/// Codelist FKs are kept unconditionally (codelists live in `common`).
pub(in crate::db::ddl) fn retain_generated_fks(
    foreign_keys: &mut Vec<ForeignKeyDef>,
    generated_tables: &GeneratedTables,
) {
    for fk in foreign_keys.iter_mut() {
        if fk.is_codelist || generated_tables.contains(&fk.references_schema, &fk.references_table)
        {
            continue;
        }
        if let Some(schema) = generated_tables.emitted_schema(&fk.references_table) {
            fk.references_schema = schema.to_string();
        }
    }
    foreign_keys.retain(|fk| {
        fk.is_codelist || generated_tables.contains(&fk.references_schema, &fk.references_table)
    });
}

pub(super) async fn add_property_ref_columns(
    db: &dyn GraphQuerier,
    schema_title: &str,
    schema_name: &str,
    generated_tables: &GeneratedTables,
    artifacts: &mut DdlAccumulators,
) {
    if let Ok(props) = db.get_properties(schema_title).await {
        let existing_names: std::collections::HashSet<String> =
            artifacts.columns.iter().map(|c| c.name.clone()).collect();

        for prop in &props {
            let kind = prop.effective_kind();
            if kind != Some(RefClassificationKind::EntityReference) {
                continue;
            }
            // Array entity refs are junction/FK-on-child relationships
            // materialized elsewhere (child tables, child-side FKs) — never
            // columns on this table.
            if prop.is_array {
                continue;
            }
            let field = prop.rust_field_name();
            let base = field.strip_prefix("r#").unwrap_or(&field);
            let col_name = if base.ends_with("_id") {
                base.to_string()
            } else {
                format!("{}_id", base)
            };
            if !existing_names.contains(col_name.as_str()) {
                // Try to resolve the FK target for the constraint.
                // Only emit the FK if the target schema is an entity
                // configured in some domain (has its own table/migration).
                // VOs, excluded types, and entity types not in any domain's
                // entities list don't have tables, so FK constraints to them
                // would fail with "undefined_table".
                if let Ok(Some(target)) = db.get_property_ref_target(&prop.name, schema_title).await
                    && !target.pg_table_name().is_empty()
                    && target.is_entity
                {
                    artifacts.columns.push(ColumnDef {
                        name: col_name.clone(),
                        pg_type: "UUID".to_string(),
                        nullable: true,
                        default: None,
                        is_primary_key: false,
                        is_array: false,
                    });
                    let fk_schema = target.domain.as_deref().unwrap_or(schema_name);
                    artifacts.foreign_keys.push(ForeignKeyDef {
                        column_name: strip_rsharp(&prop.rust_field_name()),
                        column: col_name,
                        references_schema: fk_schema.to_string(),
                        references_table: target.pg_table_name().clone(),
                        is_codelist: false,
                        references_column: "id".to_string(),
                        on_delete: "SET NULL".to_string(),
                    });
                }
            }
        }

        // Re-filter after adding cross-domain FKs (same logic as above)
        retain_generated_fks(&mut artifacts.foreign_keys, generated_tables);
    }
}

pub(super) fn add_timestamp_and_tenant_columns(
    columns: &mut Vec<ColumnDef>,
    child_tables: &mut [ChildTableDef],
    config: &DomainConfig,
    table_name: &str,
    append_only: bool,
) -> (bool, bool) {
    // Add standard timestamp columns
    columns.push(ColumnDef {
        name: "created_at".to_string(),
        pg_type: "TIMESTAMPTZ".to_string(),
        nullable: false,
        default: Some("now()".to_string()),
        is_primary_key: false,
        is_array: false,
    });
    // Append-only tables keep created_at (the row's birth) but never gain
    // an updated_at column — states are never mutated in place (#284).
    if !append_only {
        columns.push(ColumnDef {
            name: "updated_at".to_string(),
            pg_type: "TIMESTAMPTZ".to_string(),
            nullable: false,
            default: Some("now()".to_string()),
            is_primary_key: false,
            is_array: false,
        });
    }
    let has_updated_at = !append_only;

    // Determine tenancy
    let is_tenant_scoped = !is_global_entity(table_name, config);

    // Add platform_organization_id for tenant-scoped entities
    if is_tenant_scoped {
        columns.insert(
            1,
            ColumnDef {
                name: "platform_organization_id".to_string(),
                pg_type: "UUID".to_string(),
                nullable: false,
                default: Some("'00000000-0000-0000-0000-000000000000'::UUID".to_string()),
                is_primary_key: false,
                is_array: false,
            },
        );

        // Child tables (junction + VO) inherit the parent's tenancy: they
        // carry the same tenant column so org-isolation RLS policies can
        // be applied to them too. Nested children recurse.
        let tenant_col = ColumnDef {
            name: "platform_organization_id".to_string(),
            pg_type: "UUID".to_string(),
            nullable: false,
            default: Some("'00000000-0000-0000-0000-000000000000'::UUID".to_string()),
            is_primary_key: false,
            is_array: false,
        };
        inject_child_tenant_columns(child_tables, &tenant_col);
    }

    (has_updated_at, is_tenant_scoped)
}

pub(super) fn dedup_ddl_artifacts(artifacts: &mut DdlAccumulators) {
    // Deduplicate columns by name — CompositeWrapper expansion from
    // allOf-inherited properties can produce duplicate expanded columns.
    {
        let mut seen = std::collections::HashSet::new();
        artifacts
            .columns
            .retain(|col| seen.insert(col.name.clone()));
    }

    // Deduplicate foreign keys by constraint name — cross-domain
    // schema merging via allOf produces duplicate FK definitions.
    {
        let mut seen = std::collections::HashSet::new();
        artifacts
            .foreign_keys
            .retain(|fk| seen.insert(fk.column_name.clone()));
    }

    // Deduplicate comments by column name — same root cause.
    {
        let mut seen = std::collections::HashSet::new();
        artifacts.comments.retain(|c| seen.insert(c.column.clone()));
    }
}

/// The `(parent_title, projected_table)` pair when `schema_title`'s parent
/// projects a `{parent}_{feature}` child table equal to the schema's own
/// `pg_table_name` (the standalone emission renders the parent's child
/// shape and the parent skips its duplicate block).
pub(in crate::db::ddl) async fn composition_table_conflict(
    db: &dyn GraphQuerier,
    schema_title: &str,
) -> Result<Option<(String, String)>> {
    Ok(db.composition_table_conflict(schema_title).await?)
}
