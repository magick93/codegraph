use crate::ProjectConfig;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::FieldDefinition;
use codegraph_core::types::resolve_field;
use codegraph_core::types::{
    AuditPolicy, PolicyKind, PropertyNode, SoftDeleteMarker, SoftDeletePolicy,
    SoftDeleteVisibility, TenantIsolationPolicy, TenantStrategy,
};
use codegraph_type_contracts::RefClassificationKind;
use serde::Serialize;

use crate::db::dialect::{DatabaseTarget, SqlDialect, db_template_for, dialect_for_target};
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

use crate::pg_cast_for_type;

#[derive(Debug, Serialize)]
pub struct EntityContext {
    pub module_name: String,
    pub struct_name: String,
    pub table_name: String,
    pub schema_name: String,
    pub columns: Vec<EntityColumn>,
    pub relations: Vec<EntityRelation>,
    /// Import paths for structured JSONB wrapper types used by columns.
    pub structured_imports: Vec<String>,
    pub has_soft_delete: bool,
    pub soft_delete_column: Option<String>,
    pub soft_delete_visibility: String,
}

#[derive(Debug, Serialize)]
pub struct EntityColumn {
    pub field_name: String,
    pub rust_type: String,
    pub sea_orm_type: String,
    pub column_name: String,
    pub is_primary_key: bool,
    pub is_nullable: bool,
    /// When this column is a PostgreSQL range type, holds the lowercased PG cast
    /// (e.g. `"tstzrange"`) for `column_type = "Custom(…)"` annotation.
    pub pg_cast: Option<String>,
    /// Extra `#[sea_orm(...)]` attribute content for structured JSONB columns
    /// (e.g. `column_type = "JsonBinary"`).
    #[serde(default)]
    pub sea_orm_attr: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EntityRelation {
    pub name: String,
    pub relation_type: String,
    pub related_entity: String,
    pub from_column: String,
    pub to_column: String,
    /// Whether this is a self-referential relation (same entity as from_column)
    #[serde(default)]
    pub is_self_ref: bool,
}

pub struct SeaOrmEntityGenerator {
    output_dir: PathBuf,
    parent_candidates: Vec<codegraph_core::types::ParentCandidate>,
    dialect: Box<dyn SqlDialect>,
}

impl SeaOrmEntityGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            parent_candidates: Vec::new(),
            dialect: dialect_for_target(DatabaseTarget::Postgres),
        }
    }

    pub fn with_dialect(mut self, dialect: Box<dyn SqlDialect>) -> Self {
        self.dialect = dialect;
        self
    }

    pub fn with_parent_candidates(
        mut self,
        candidates: Vec<codegraph_core::types::ParentCandidate>,
    ) -> Self {
        self.parent_candidates = candidates;
        self
    }
}

#[async_trait]
impl EntityGenerator for SeaOrmEntityGenerator {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::SeaOrmEntity
    }

    fn supported_targets(&self) -> Option<Vec<DatabaseTarget>> {
        Some(vec![DatabaseTarget::Postgres, DatabaseTarget::Sqlite])
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let schema = db
            .get_schema_in_domain(schema_title, domain)
            .await?
            .ok_or_else(|| crate::error::Error::SchemaNotFound(schema_title.into()))?;

        let table_name = &schema.pg_table_name;
        let schema_name = domain;
        let rust_type = &schema.rust_type_name;

        if table_name.is_empty() {
            return Ok(Vec::new());
        }

        let all_props = db.get_properties(schema_title).await?;
        let ddl_column_names = query_ddl_column_names(db, schema_title, table_name).await;

        let mut props = dedup_properties(all_props);
        // For codelist entities with no graph properties (enum-only JSON schema),
        // inject the three columns created by the codelist DDL template.
        codegraph_core::types::inject_codelist_properties(&mut props, schema.is_codelist, domain);

        // Query policies from the persistence metamodel.
        // When policies are present, they drive audit/tenant/soft-delete column decisions.
        // When empty, fall back to existing domains.toml-based behavior for backward compat.
        let policies = db.get_policies_for_schema(schema_title).await?;
        let (audit_policy, soft_delete_policy, tenant_policy) = split_policy_kinds(&policies);

        // Composite range: collapse start/end fields into a single range column
        let (composite_range, consumed_fields) = query_range_inputs(db, schema_title).await;

        let mut columns = initial_columns(composite_range.as_ref());

        // Inject FK column for parent-child relationships detected from the schema graph.
        // This ensures child entities have a `{parent}_id` UUID FK column even when the
        // relationship was detected via ArrayItems (parent's array property) rather than
        // a property on the child schema.
        let entity_cfg = config
            .domains
            .get(domain)
            .and_then(|d| d.get_entity_config(rust_type));
        if let Some(fk_field) = crate::resolve_parent_fk_column(
            schema_title,
            &self.parent_candidates,
            entity_cfg,
            &config.defaults.type_suffix,
        ) {
            push_parent_fk_column(&mut columns, &props, fk_field);
        }
        push_hierarchy_column(
            &mut columns,
            entity_cfg.and_then(|ec| ec.hierarchy_field.clone()),
        );

        // Collect entity titles for FK-on-VO detection (used in the VO match arm below).
        let entity_titles: std::collections::HashSet<String> = config
            .domains
            .values()
            .flat_map(|d| d.entities.iter().cloned())
            .collect();

        push_property_columns(
            db,
            &props,
            schema_title,
            &consumed_fields,
            &ddl_column_names,
            &entity_titles,
            &mut columns,
        )
        .await?;

        // Deduplicate columns by field_name — composite wrappers, allOf composition, and
        // EntityReference _id suffixes can produce duplicate column names. Keep the first.
        dedup_columns_by_field_name(&mut columns);

        // Add tenant column — policy-driven when TenantIsolationPolicy exists,
        // otherwise fall back to legacy config-based behavior.
        add_tenant_column(
            &*self.dialect,
            &mut columns,
            tenant_policy,
            table_name,
            config,
        );

        // Add timestamp columns — policy-driven when AuditPolicy exists,
        // otherwise unconditional (backward compat: all entities get timestamps).
        // Append-only snapshot entities (issue #284) never gain an updated_at
        // column — mirror the DDL inference in db/ddl.rs so the entity model
        // matches the emitted table exactly.
        let entity_cfg = config
            .domains
            .get(domain)
            .and_then(|d| d.get_entity_config(schema_title));
        let append_only = entity_cfg.as_ref().is_some_and(|ec| ec.is_append_only()) || {
            let ops =
                crate::api::api_model::resolve_entity_operations(db, config, domain, schema_title)
                    .await;
            !ops.iter().any(|op| op == "update" || op == "delete")
        };
        add_timestamp_columns(&mut columns, audit_policy, append_only);
        if append_only {
            // Issue #284: the synthetic lineage pointer the DDL emits on
            // every append-only table (see `crate::lineage`).
            columns.push(EntityColumn {
                field_name: crate::lineage::PREDECESSOR_COLUMN.to_string(),
                rust_type: "Option<Uuid>".to_string(),
                sea_orm_type: "Uuid".to_string(),
                column_name: crate::lineage::PREDECESSOR_COLUMN.to_string(),
                is_primary_key: false,
                is_nullable: true,
                pg_cast: None,
                sea_orm_attr: None,
            });
        }

        // Add soft-delete marker column from policy (before audit block).
        // The soft-delete policy takes precedence for the marker column name/type.
        // Track which field names are consumed by the soft-delete marker to avoid
        // adding them again in the audit block below.
        let soft_delete_marker_field = add_soft_delete_marker(&mut columns, soft_delete_policy);

        // Add soft-delete / audit columns for auditable root entities.
        // Append-only entities match the DDL gate (ddl.rs: auditable &&
        // !append_only) — no audit columns on insert-only tables (#284).
        let is_auditable = !append_only
            && audit_tracking_enabled(
                audit_policy,
                config.domains.get(domain).and_then(|d| d.auditable),
            );
        if is_auditable {
            push_audit_columns(&mut columns, soft_delete_marker_field.as_deref());
        }

        // Deduplicate columns by field_name — CompositeWrapper expansion from
        // allOf-inherited properties can produce duplicate expanded columns.
        dedup_columns_by_field_name(&mut columns);

        // Domain-prefix the entity module name to avoid cross-domain
        // collisions (e.g. common::PositionType vs screening::PositionType).
        let entity_module_name = format!("{}_{}", schema_name, table_name);

        // Issue #268 (namespace_layout): namespaced schemas emit under
        // namespace-derived directories (`cdm.base.datetime` →
        // `src/entity/cdm/base/datetime/{module}.rs`). None = flat
        // (gate off or namespace-less schema) — byte-identical.
        let ns_module = crate::namespace_module_dir(&schema, project);
        let entity_rel_path = match &ns_module {
            Some((dir, _)) => format!("{dir}/{entity_module_name}.rs"),
            None => format!("{entity_module_name}.rs"),
        };

        let import_prefix = &config.defaults.types_import_prefix;
        let structured_imports = structured_imports_for_columns(&columns, import_prefix);

        // Add self-referential relation for hierarchy if configured
        let relations = hierarchy_relations(
            entity_cfg.and_then(|ec| ec.hierarchy_field.clone()),
            &entity_module_name,
        );

        let ctx = EntityContext {
            module_name: entity_module_name.clone(),
            struct_name: rust_type.to_string(),
            table_name: table_name.to_string(),
            schema_name: schema_name.to_string(),
            columns,
            relations,
            structured_imports,
            has_soft_delete: soft_delete_policy.is_some(),
            soft_delete_column: soft_delete_policy.as_ref().map(|sd| match &sd.marker {
                SoftDeleteMarker::Timestamp(name) => name.clone(),
                SoftDeleteMarker::Boolean(name) => name.clone(),
                SoftDeleteMarker::Status(name) => name.clone(),
            }),
            soft_delete_visibility: soft_delete_policy
                .as_ref()
                .map(|sd| match sd.visibility {
                    SoftDeleteVisibility::ExcludeByDefault => "exclude_by_default",
                    SoftDeleteVisibility::IncludeByDefault => "include_by_default",
                    SoftDeleteVisibility::ExplicitOnly => "explicit_only",
                })
                .unwrap_or("exclude_by_default")
                .to_string(),
        };

        let content = render_template_with_project(
            tera,
            &db_template_for(&*self.dialect, "entity"),
            &ctx,
            project,
        )?;
        let mut files = vec![GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("entity")
                .join(&entity_rel_path),
            content,
        }];

        // Generate child entity files for ValueObject properties.
        // FK columns for VO→entity references are handled in the main column loop above.
        files.extend(
            build_child_entity_files(
                db,
                &props,
                schema_title,
                table_name,
                schema_name,
                rust_type,
                &self.output_dir,
                tera,
                config,
                project,
                &*self.dialect,
                &entity_titles,
            )
            .await?,
        );

        Ok(files)
    }
}

async fn query_ddl_column_names(
    db: &dyn GraphQuerier,
    schema_title: &str,
    table_name: &str,
) -> std::collections::HashSet<String> {
    // The DDL generator is the source of truth for which columns a table
    // has: it derives them from the composition tree via
    // `column_info_to_ddl` (which normalizes array entity-refs to junction
    // tables, collapses composite ranges, and expands composite wrappers).
    // Restrict the SeaORM model to exactly those column names so
    // SELECT/INSERT/RETURNING never reference a column the DDL did not
    // create (e.g. subject_id on screening."order").
    let mut ddl_column_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    match db.get_composition_tree(schema_title).await {
        Ok(tree) => {
            if let Some(range) = &tree.root.composite_range {
                ddl_column_names.insert(range.pg_column_name.clone());
            }
            for col in &tree.root.columns {
                if col.name == "id" {
                    continue;
                }
                if let Some((cols, _, _, _)) = crate::db::ddl::column_info_to_ddl(col, table_name) {
                    for c in cols {
                        ddl_column_names.insert(c.name);
                    }
                }
            }
        }
        Err(_) => {
            // No composition tree (plain codelist entities): no filter.
        }
    }
    ddl_column_names
}

fn dedup_properties(all_props: Vec<PropertyNode>) -> Vec<PropertyNode> {
    // Deduplicate properties by field name — allOf composition can produce
    // duplicate HasProperty edges (parent + child both contribute the same field).
    let mut seen = std::collections::HashSet::new();
    all_props
        .into_iter()
        .filter(|p| seen.insert(p.rust_field_name.clone()))
        .collect::<Vec<_>>()
}

fn split_policy_kinds(
    policies: &[codegraph_core::types::PolicyNode],
) -> (
    Option<&AuditPolicy>,
    Option<&SoftDeletePolicy>,
    Option<&TenantIsolationPolicy>,
) {
    let audit_policy: Option<&AuditPolicy> = policies.iter().find_map(|p| match &p.kind {
        PolicyKind::Audit(a) => Some(a),
        _ => None,
    });
    let soft_delete_policy: Option<&SoftDeletePolicy> =
        policies.iter().find_map(|p| match &p.kind {
            PolicyKind::SoftDelete(sd) => Some(sd),
            _ => None,
        });
    let tenant_policy: Option<&TenantIsolationPolicy> =
        policies.iter().find_map(|p| match &p.kind {
            PolicyKind::TenantIsolation(ti) => Some(ti),
            _ => None,
        });
    (audit_policy, soft_delete_policy, tenant_policy)
}

async fn query_range_inputs(
    db: &dyn GraphQuerier,
    schema_title: &str,
) -> (
    Option<codegraph_core::types::CompositeRange>,
    std::collections::HashSet<String>,
) {
    let composite_range = db.get_composite_range(schema_title).await.ok().flatten();
    let consumed_fields: std::collections::HashSet<String> = db
        .get_consumed_fields(schema_title)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(prop, _role)| prop.name)
        .collect();
    (composite_range, consumed_fields)
}

fn initial_columns(
    composite_range: Option<&codegraph_core::types::CompositeRange>,
) -> Vec<EntityColumn> {
    let mut columns = vec![EntityColumn {
        field_name: "id".to_string(),
        rust_type: "Uuid".to_string(),
        sea_orm_type: "Uuid".to_string(),
        column_name: "id".to_string(),
        is_primary_key: true,
        is_nullable: false,
        pg_cast: None,
        sea_orm_attr: None,
    }];

    // Emit the range column if present — uses Custom column type for correct PG casting
    if let Some(range) = composite_range {
        let pg_cast = pg_cast_for_type(&range.pg_type);
        columns.push(EntityColumn {
            field_name: range.pg_column_name.clone(),
            rust_type: "Option<String>".to_string(),
            sea_orm_type: "Text".to_string(),
            column_name: range.pg_column_name.clone(),
            is_primary_key: false,
            is_nullable: true,
            pg_cast,
            sea_orm_attr: None,
        });
    }

    columns
}

fn push_parent_fk_column(
    columns: &mut Vec<EntityColumn>,
    props: &[PropertyNode],
    fk_field: String,
) {
    // Honor the schema's `required` when the FK column corresponds to a
    // real property on this entity (JSON schema is the source of truth).
    // Only synthetic ArrayItems FKs (no child-side property) stay nullable.
    let is_required = props
        .iter()
        .any(|p| {
            let fd = codegraph_core::types::resolve_field(p);
            fd.rust_field_name == fk_field || p.pg_column_name == fk_field
        })
        .then(|| {
            props.iter().find_map(|p| {
                let fd = codegraph_core::types::resolve_field(p);
                if fd.rust_field_name == fk_field || p.pg_column_name == fk_field {
                    Some(p.is_required)
                } else {
                    None
                }
            })
        })
        .flatten()
        .unwrap_or(false);
    let (rust_type, is_nullable) = if is_required {
        ("Uuid".to_string(), false)
    } else {
        ("Option<Uuid>".to_string(), true)
    };
    columns.push(EntityColumn {
        field_name: fk_field.clone(),
        rust_type,
        sea_orm_type: "Uuid".to_string(),
        column_name: fk_field,
        is_primary_key: false,
        is_nullable,
        pg_cast: None,
        sea_orm_attr: None,
    });
}

fn push_hierarchy_column(columns: &mut Vec<EntityColumn>, hierarchy_field: Option<String>) {
    // Inject hierarchy field if configured (self-referential FK for tree/hierarchy support)
    if let Some(hf) = hierarchy_field {
        columns.push(EntityColumn {
            field_name: hf.clone(),
            rust_type: "Option<Uuid>".to_string(),
            sea_orm_type: "Uuid".to_string(),
            column_name: hf,
            is_primary_key: false,
            is_nullable: true,
            pg_cast: None,
            sea_orm_attr: None,
        });
    }
}

async fn push_property_columns(
    db: &dyn GraphQuerier,
    props: &[PropertyNode],
    schema_title: &str,
    consumed_fields: &std::collections::HashSet<String>,
    ddl_column_names: &std::collections::HashSet<String>,
    entity_titles: &std::collections::HashSet<String>,
    columns: &mut Vec<EntityColumn>,
) -> Result<()> {
    for prop in props {
        // Skip 'id' — hardcoded above as the UUID primary key
        if prop.rust_field_name == "id" {
            continue;
        }
        // Skip fields consumed by composite ranges
        if consumed_fields.contains(&prop.name) {
            continue;
        }
        let field_def = resolve_field(prop);
        match prop.effective_kind() {
            Some(RefClassificationKind::PrimitiveWrapper)
            | Some(RefClassificationKind::StructuredWrapper)
            | Some(RefClassificationKind::ArrayWrapper)
            | Some(RefClassificationKind::RangeWrapper)
            | Some(RefClassificationKind::InlineEnum) => {
                columns.push(wrapper_entity_column(prop, field_def));
            }
            Some(RefClassificationKind::CodelistReference) => {
                // Array codelist properties are child tables, not columns.
                if prop.is_array {
                    continue;
                }
                columns.push(codelist_string_column(prop, field_def));
            }
            Some(RefClassificationKind::CodelistCheck) => {
                // Array codelist properties are child tables, not columns.
                if prop.is_array {
                    continue;
                }
                columns.push(codelist_string_column(prop, field_def));
            }
            Some(RefClassificationKind::EntityReference) => {
                // Nullability honors the schema's `required` — the JSON schema is
                // the source of truth. A required entity ref produces a NOT NULL
                // FK column (Uuid, is_nullable: false) in both the DDL and the
                // model; an optional ref produces Option<Uuid>.
                // Array entity refs are junction child tables (persisted via
                // raw SQL in the repository), never columns on this model.
                if prop.is_array {
                    continue;
                }
                // The DDL is the source of truth for the column universe:
                // array entity-refs and `type: object` + `items` refs are
                // junction tables with no column. Skipping anything the DDL
                // does not have keeps SELECT/RETURNING off phantom columns.
                if !ddl_column_names.contains(&field_def.column_name) {
                    continue;
                }
                columns.push(entity_ref_column(prop, field_def));
            }
            Some(RefClassificationKind::CompositeWrapper)
            | Some(RefClassificationKind::MediaWrapper) => {
                let comp_cols =
                    composite_wrapper_columns(db, prop, schema_title, field_def).await;
                for col in comp_cols {
                    columns.push(col);
                }
            }
            Some(RefClassificationKind::ValueObject)
                // When a non-array VO property targets a known entity (directly
                // or through an allOf composition chain), emit an FK column on
                // this entity model. Uses the shared resolve_fk_column_name utility
                // — single source of truth for FK column naming across layers.
                if !prop.is_array => {
                    if let Some(column) =
                        value_object_fk_column(db, prop, schema_title, entity_titles).await?
                    {
                        columns.push(column);
                    }
                }
                // Child tables for non-entity VO targets are generated below
            _ => {}
        }
    }
    Ok(())
}

fn wrapper_entity_column(prop: &PropertyNode, field_def: FieldDefinition) -> EntityColumn {
    let is_structured = prop.effective_kind() == Some(RefClassificationKind::StructuredWrapper);
    let is_nullable = !prop.is_required;
    // Entity layer uses serde_json::Value for JSONB structured
    // wrappers — the typed struct is used at the DTO layer only.
    let base_type = if is_structured {
        "serde_json::Value".to_string()
    } else {
        prop.rust_field_type.clone()
    };
    let rust_type = if is_nullable {
        format!("Option<{base_type}>")
    } else {
        base_type
    };
    let pg_cast = if prop.effective_kind() == Some(RefClassificationKind::RangeWrapper) {
        pg_cast_for_type(&prop.pg_column_type)
    } else {
        None
    };
    let sea_orm_attr = if is_structured {
        Some(r#"column_type = "JsonBinary""#.to_string())
    } else {
        None
    };

    EntityColumn {
        field_name: field_def.rust_field_name,
        rust_type,
        sea_orm_type: if is_structured {
            "JsonBinary".to_string()
        } else {
            prop.sea_orm_type.clone()
        },
        column_name: field_def.column_name,
        is_primary_key: false,
        is_nullable,
        pg_cast,
        sea_orm_attr,
    }
}

fn codelist_string_column(prop: &PropertyNode, field_def: FieldDefinition) -> EntityColumn {
    let is_nullable = !prop.is_required;
    let rust_type = if is_nullable {
        "Option<String>".to_string()
    } else {
        "String".to_string()
    };
    EntityColumn {
        field_name: field_def.rust_field_name,
        rust_type,
        sea_orm_type: "String".to_string(),
        column_name: field_def.column_name,
        is_primary_key: false,
        is_nullable,
        pg_cast: None,
        sea_orm_attr: None,
    }
}

fn entity_ref_column(prop: &PropertyNode, field_def: FieldDefinition) -> EntityColumn {
    let is_nullable = !prop.is_required;
    EntityColumn {
        field_name: field_def.rust_field_name,
        rust_type: if is_nullable {
            "Option<Uuid>".to_string()
        } else {
            "Uuid".to_string()
        },
        sea_orm_type: "Uuid".to_string(),
        column_name: field_def.column_name,
        is_primary_key: false,
        is_nullable,
        pg_cast: None,
        sea_orm_attr: None,
    }
}

async fn composite_wrapper_columns(
    db: &dyn GraphQuerier,
    prop: &PropertyNode,
    schema_title: &str,
    field_def: FieldDefinition,
) -> Vec<EntityColumn> {
    let mut out = Vec::new();
    if let Ok(comp_cols) = db.get_composite_columns(&prop.name, schema_title).await {
        for col in &comp_cols {
            let field_name = format!("{}{}", field_def.rust_field_name, col.suffix);
            let column_name = format!("{}{}", field_def.column_name, col.suffix);
            let is_nullable = !prop.is_required;
            // Entity models always use the raw column type (e.g. String),
            // not the DTO enum type (e.g. CurrencyCodeList).
            let rust_type = if is_nullable {
                format!("Option<{}>", col.rust_type)
            } else {
                col.rust_type.clone()
            };
            out.push(EntityColumn {
                field_name,
                rust_type,
                sea_orm_type: col.sea_orm_type.clone(),
                column_name,
                is_primary_key: false,
                is_nullable,
                pg_cast: crate::pg_cast_for_type(&col.pg_type),
                sea_orm_attr: None,
            });
        }
    }
    out
}

async fn value_object_fk_column(
    db: &dyn GraphQuerier,
    prop: &PropertyNode,
    schema_title: &str,
    entity_titles: &std::collections::HashSet<String>,
) -> Result<Option<EntityColumn>> {
    let Some((fk_field, fk_col)) =
        codegraph_core::types::resolve_fk_column_name(db, prop, schema_title, entity_titles)
            .await?
    else {
        // The resolver returns None for non-resolving props; emitting from the
        // raw names would hallucinate columns for fields that merely end in
        // `_id` (e.g. screening."order".subject_id).
        return Ok(None);
    };
    // VO→entity FK columns are always nullable in the DDL
    // (the DTO/repository model the VO as a nested child
    // table and never populate the FK), so the model field
    // must be Option<Uuid> regardless of schema required.
    let is_nullable = true;
    Ok(Some(EntityColumn {
        field_name: fk_field,
        rust_type: if is_nullable {
            "Option<Uuid>".to_string()
        } else {
            "Uuid".to_string()
        },
        sea_orm_type: "Uuid".to_string(),
        column_name: fk_col,
        is_primary_key: false,
        is_nullable,
        pg_cast: None,
        sea_orm_attr: None,
    }))
}

fn dedup_columns_by_field_name(columns: &mut Vec<EntityColumn>) {
    let mut seen_fields = std::collections::HashSet::new();
    columns.retain(|c| seen_fields.insert(c.field_name.clone()));
}

fn add_tenant_column(
    dialect: &dyn SqlDialect,
    columns: &mut Vec<EntityColumn>,
    tenant_policy: Option<&TenantIsolationPolicy>,
    table_name: &str,
    config: &DomainConfig,
) {
    let (is_tenant_scoped, tenant_column_name): (bool, String) = if let Some(ti) = tenant_policy {
        match &ti.strategy {
            TenantStrategy::Column { property } => (true, property.clone()),
            _ => (true, String::new()),
        }
    } else {
        (
            !is_global_entity(table_name, config),
            "platform_organization_id".to_string(),
        )
    };
    if is_tenant_scoped && !tenant_column_name.is_empty() {
        columns.insert(
            1, // After id, before other columns
            EntityColumn {
                field_name: tenant_column_name.clone(),
                rust_type: "Uuid".to_string(),
                sea_orm_type: dialect
                    .map_sea_orm_type("Uuid")
                    .unwrap_or("Uuid".to_string()),
                column_name: tenant_column_name,
                is_primary_key: false,
                is_nullable: false,
                pg_cast: None,
                sea_orm_attr: None,
            },
        );
    }
}

fn add_timestamp_columns(
    columns: &mut Vec<EntityColumn>,
    audit_policy: Option<&AuditPolicy>,
    append_only: bool,
) {
    if let Some(audit) = audit_policy {
        if audit.track_created {
            columns.push(EntityColumn {
                field_name: "created_at".to_string(),
                rust_type: "chrono::DateTime<chrono::Utc>".to_string(),
                sea_orm_type: "TimestampWithTimeZone".to_string(),
                column_name: "created_at".to_string(),
                is_primary_key: false,
                is_nullable: false,
                pg_cast: None,
                sea_orm_attr: None,
            });
        }
        // Append-only tables keep created_at but never gain updated_at (#284).
        if audit.track_updated && !append_only {
            columns.push(EntityColumn {
                field_name: "updated_at".to_string(),
                rust_type: "chrono::DateTime<chrono::Utc>".to_string(),
                sea_orm_type: "TimestampWithTimeZone".to_string(),
                column_name: "updated_at".to_string(),
                is_primary_key: false,
                is_nullable: false,
                pg_cast: None,
                sea_orm_attr: None,
            });
        }
    } else {
        // Backward compat: always add timestamps when no AuditPolicy present
        columns.push(EntityColumn {
            field_name: "created_at".to_string(),
            rust_type: "chrono::DateTime<chrono::Utc>".to_string(),
            sea_orm_type: "TimestampWithTimeZone".to_string(),
            column_name: "created_at".to_string(),
            is_primary_key: false,
            is_nullable: false,
            pg_cast: None,
            sea_orm_attr: None,
        });
        // Append-only tables never gain an updated_at column (#284).
        if !append_only {
            columns.push(EntityColumn {
                field_name: "updated_at".to_string(),
                rust_type: "chrono::DateTime<chrono::Utc>".to_string(),
                sea_orm_type: "TimestampWithTimeZone".to_string(),
                column_name: "updated_at".to_string(),
                is_primary_key: false,
                is_nullable: false,
                pg_cast: None,
                sea_orm_attr: None,
            });
        }
    }
}

fn add_soft_delete_marker(
    columns: &mut Vec<EntityColumn>,
    soft_delete_policy: Option<&SoftDeletePolicy>,
) -> Option<String> {
    let mut soft_delete_marker_field: Option<String> = None;
    if let Some(sd) = soft_delete_policy {
        let (marker_name, marker_type) = match &sd.marker {
            SoftDeleteMarker::Timestamp(name) => (name.clone(), "chrono::DateTime<chrono::Utc>"),
            SoftDeleteMarker::Boolean(name) => (name.clone(), "bool"),
            SoftDeleteMarker::Status(name) => (name.clone(), "String"),
        };
        soft_delete_marker_field = Some(marker_name.clone());
        columns.push(EntityColumn {
            field_name: marker_name.clone(),
            rust_type: format!("Option<{}>", marker_type),
            sea_orm_type: "TimestampWithTimeZone".to_string(),
            column_name: marker_name,
            is_primary_key: false,
            is_nullable: true,
            pg_cast: None,
            sea_orm_attr: None,
        });
    }
    soft_delete_marker_field
}

fn audit_tracking_enabled(
    audit_policy: Option<&AuditPolicy>,
    config_auditable: Option<bool>,
) -> bool {
    if let Some(audit) = audit_policy {
        // Policy-driven: auditable only if the policy requests delete tracking
        audit.track_deleted
    } else {
        // Backward compat: use domain-level auditable flag
        config_auditable.unwrap_or(true)
    }
}

fn push_audit_columns(columns: &mut Vec<EntityColumn>, soft_delete_marker_field: Option<&str>) {
    // Only add deleted_at column if soft-delete marker is not already providing
    // a timestamp-based marker (avoid duplicate column).
    if soft_delete_marker_field != Some("deleted_at") {
        columns.push(EntityColumn {
            field_name: "deleted_at".to_string(),
            rust_type: "Option<chrono::DateTime<chrono::Utc>>".to_string(),
            sea_orm_type: "TimestampWithTimeZone".to_string(),
            column_name: "deleted_at".to_string(),
            is_primary_key: false,
            is_nullable: true,
            pg_cast: None,
            sea_orm_attr: None,
        });
    }
    columns.push(EntityColumn {
        field_name: "deleted_by".to_string(),
        rust_type: "Option<Uuid>".to_string(),
        sea_orm_type: "Uuid".to_string(),
        column_name: "deleted_by".to_string(),
        is_primary_key: false,
        is_nullable: true,
        pg_cast: None,
        sea_orm_attr: None,
    });
    columns.push(EntityColumn {
        field_name: "updated_by".to_string(),
        rust_type: "Option<Uuid>".to_string(),
        sea_orm_type: "Uuid".to_string(),
        column_name: "updated_by".to_string(),
        is_primary_key: false,
        is_nullable: true,
        pg_cast: None,
        sea_orm_attr: None,
    });
    columns.push(EntityColumn {
        field_name: "is_demo_data".to_string(),
        rust_type: "bool".to_string(),
        sea_orm_type: "Boolean".to_string(),
        column_name: "is_demo_data".to_string(),
        is_primary_key: false,
        is_nullable: false,
        pg_cast: None,
        sea_orm_attr: None,
    });
}

fn structured_imports_for_columns(columns: &[EntityColumn], import_prefix: &str) -> Vec<String> {
    columns
        .iter()
        .filter(|c| c.sea_orm_attr.as_deref() == Some(r#"column_type = "JsonBinary""#))
        .filter_map(|c| {
            let mut inner = c.rust_type.as_str();
            // Strip Option<> and Vec<> wrappers to get the base type
            if let Some(s) = inner
                .strip_prefix("Option<")
                .and_then(|s| s.strip_suffix('>'))
            {
                inner = s;
            }
            if let Some(s) = inner.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')) {
                inner = s;
            }
            if inner != "serde_json::Value" && !inner.is_empty() {
                Some(format!("use {import_prefix}::{inner};"))
            } else {
                None
            }
        })
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect()
}

fn hierarchy_relations(
    hierarchy_field: Option<String>,
    entity_module_name: &str,
) -> Vec<EntityRelation> {
    let mut relations = Vec::new();
    if let Some(hf) = hierarchy_field {
        relations.push(EntityRelation {
            name: "Parent".to_string(),
            relation_type: "belongs_to = \"Entity\"".to_string(),
            related_entity: entity_module_name.to_string(),
            from_column: codegraph_naming::to_pascal_case(&hf),
            to_column: "Id".to_string(),
            is_self_ref: true,
        });
    }
    relations
}

#[allow(clippy::too_many_arguments)]
async fn build_child_entity_files(
    db: &dyn GraphQuerier,
    props: &[PropertyNode],
    schema_title: &str,
    table_name: &str,
    schema_name: &str,
    rust_type: &str,
    output_dir: &Path,
    tera: &tera::Tera,
    config: &DomainConfig,
    project: &ProjectConfig,
    dialect: &dyn SqlDialect,
    entity_titles: &std::collections::HashSet<String>,
) -> Result<Vec<GeneratedFile>> {
    let mut files = Vec::new();
    for prop in props {
        if prop.effective_kind() == Some(RefClassificationKind::ValueObject) {
            // Non-array VOs targeting entities are already handled as FK columns
            // in the main column loop above — skip them here.
            if !prop.is_array
                && let Some(true) = db
                    .get_property_ref_target(&prop.name, schema_title)
                    .await
                    .ok()
                    .flatten()
                    .map(|t| entity_titles.contains(&t.title))
            {
                continue;
            }
            let mut visited = std::collections::HashSet::new();
            visited.insert(schema_title.to_string());
            let child_files = Box::pin(build_child_entity(
                db,
                prop,
                schema_title,
                table_name,
                schema_name,
                rust_type,
                output_dir,
                tera,
                config,
                &mut visited,
                0,
                project,
                dialect,
            ))
            .await?;
            files.extend(child_files);
        }

        // Codelist array properties → synthetic child entity with single "code" column.
        if prop.is_array
            && matches!(
                prop.effective_kind(),
                Some(RefClassificationKind::CodelistReference)
                    | Some(RefClassificationKind::CodelistCheck)
            )
        {
            let child_files = build_codelist_child_entity(
                prop,
                table_name,
                schema_name,
                rust_type,
                output_dir,
                tera,
                config,
                project,
                dialect,
            )?;
            files.extend(child_files);
        }
    }
    Ok(files)
}

/// Recursively build SeaORM entity files for a ValueObject child table.
///
/// Applies the same classification-aware column resolution as the parent entity:
/// PrimitiveWrapper/RangeWrapper become typed columns, CodelistReference becomes String,
/// EntityReference becomes UUID FK, CompositeWrapper expands into multiple columns,
/// and nested ValueObjects recurse.
#[allow(clippy::too_many_arguments)]
/// Maximum nesting depth for recursive child entity building.
const MAX_CHILD_ENTITY_DEPTH: usize = 10;

#[allow(clippy::too_many_arguments)]
async fn build_child_entity(
    db: &dyn GraphQuerier,
    prop: &PropertyNode,
    schema_title: &str,
    parent_table_name: &str,
    schema_name: &str,
    parent_rust_type: &str,
    output_dir: &Path,
    tera: &tera::Tera,
    config: &DomainConfig,
    visited: &mut std::collections::HashSet<String>,
    depth: usize,
    project: &ProjectConfig,
    dialect: &dyn SqlDialect,
) -> Result<Vec<GeneratedFile>> {
    if depth >= MAX_CHILD_ENTITY_DEPTH {
        return Ok(Vec::new());
    }

    // Resolve the target schema (handles array vs non-array)
    let target = if prop.is_array {
        db.get_array_item_schema(&prop.name, schema_title)
            .await
            .ok()
            .flatten()
    } else {
        db.get_property_ref_target(&prop.name, schema_title)
            .await
            .ok()
            .flatten()
    };

    let ts = match target {
        Some(ts) => ts,
        None => return Ok(Vec::new()),
    };

    // Cycle guard: skip schemas we've already visited in this recursion path
    if !visited.insert(ts.title.clone()) {
        return Ok(Vec::new());
    }

    let child_props_raw = match db.get_properties(&ts.title).await {
        Ok(props) => props,
        Err(_) => return Ok(Vec::new()),
    };

    // Deduplicate properties, skip "id" (we add our own)
    let child_props = {
        let mut seen = std::collections::HashSet::new();
        child_props_raw
            .into_iter()
            .filter(|p| p.rust_field_name != "id" && p.pg_column_name != "id")
            .filter(|p| seen.insert(p.rust_field_name.clone()))
            .collect::<Vec<_>>()
    };

    let child_table_name =
        codegraph_naming::child_table_name(parent_table_name, &prop.pg_column_name);
    let child_struct_name = format!(
        "{}{}",
        parent_rust_type,
        config.defaults.strip_suffix(&ts.rust_type_name)
    );

    let (mut columns, consumed_fields) =
        child_base_columns(db, &ts.title, dialect, parent_table_name).await;

    let mut nested_files = Vec::new();

    for child_prop in &child_props {
        // Skip fields consumed by composite ranges
        if consumed_fields.contains(&child_prop.name) {
            continue;
        }
        let child_field_def = resolve_field(child_prop);
        match child_prop.effective_kind() {
            Some(RefClassificationKind::PrimitiveWrapper)
            | Some(RefClassificationKind::StructuredWrapper)
            | Some(RefClassificationKind::ArrayWrapper)
            | Some(RefClassificationKind::RangeWrapper)
            | Some(RefClassificationKind::InlineEnum) => {
                columns.push(wrapper_entity_column(child_prop, child_field_def));
            }
            Some(RefClassificationKind::CodelistReference)
            | Some(RefClassificationKind::CodelistCheck) => {
                if child_prop.is_array {
                    // Array codelist → synthetic child entity with single "code" column.
                    // Same logic as root entity generator (lines 597-616).
                    let child_files = build_codelist_child_entity(
                        child_prop,
                        &child_table_name,
                        schema_name,
                        &child_struct_name,
                        output_dir,
                        tera,
                        config,
                        project,
                        dialect,
                    )?;
                    nested_files.extend(child_files);
                } else {
                    columns.push(codelist_string_column(child_prop, child_field_def));
                }
            }
            Some(RefClassificationKind::EntityReference) => {
                // Array entity refs (declared via items or `type: object` +
                // `items` $ref) are junction tables per the DDL generator —
                // never columns on the child model.
                if child_prop.is_array
                    || db
                        .get_array_item_schema(&child_prop.name, &ts.title)
                        .await
                        .ok()
                        .flatten()
                        .is_some()
                {
                    continue;
                }
                columns.push(EntityColumn {
                    field_name: child_field_def.rust_field_name,
                    rust_type: "Option<Uuid>".to_string(),
                    sea_orm_type: "Uuid".to_string(),
                    column_name: child_field_def.column_name,
                    is_primary_key: false,
                    is_nullable: true,
                    pg_cast: None,
                    sea_orm_attr: None,
                });
            }
            Some(RefClassificationKind::CompositeWrapper)
            | Some(RefClassificationKind::MediaWrapper) => {
                let comp_cols =
                    child_composite_wrapper_columns(db, child_prop, &ts.title, child_field_def)
                        .await;
                for col in comp_cols {
                    columns.push(col);
                }
            }
            Some(RefClassificationKind::ValueObject) => {
                // Recurse: nested ValueObject becomes a nested child entity
                let nested = Box::pin(build_child_entity(
                    db,
                    child_prop,
                    &ts.title,
                    &child_table_name,
                    schema_name,
                    &child_struct_name,
                    output_dir,
                    tera,
                    config,
                    visited,
                    depth + 1,
                    project,
                    dialect,
                ))
                .await?;
                nested_files.extend(nested);
            }
            None => {}
        }
    }

    // Deduplicate columns by field_name — composite wrappers, allOf composition, and
    // EntityReference _id suffixes can produce duplicate column names. Keep the first.
    dedup_columns_by_field_name(&mut columns);

    // Add timestamp columns
    child_timestamp_columns(&mut columns, dialect);

    // Deduplicate columns by field_name — same rationale as parent entity.
    dedup_columns_by_field_name(&mut columns);

    let entity_module_name = format!("{}_{}", schema_name, child_table_name);

    let import_prefix = &config.defaults.types_import_prefix;
    let structured_imports = structured_imports_for_columns(&columns, import_prefix);

    let ctx = EntityContext {
        module_name: entity_module_name.clone(),
        struct_name: child_struct_name,
        table_name: child_table_name,
        schema_name: schema_name.to_string(),
        columns,
        relations: Vec::new(),
        structured_imports,
        // Child tables carry the DDL's soft-delete column (see
        // child_timestamp_columns); the repository emitter's auditable
        // soft-delete filter relies on it.
        has_soft_delete: true,
        soft_delete_column: Some("deleted_at".to_string()),
        soft_delete_visibility: "exclude_by_default".to_string(),
    };

    let content =
        render_template_with_project(tera, &db_template_for(dialect, "entity"), &ctx, project)?;
    let mut files = vec![GeneratedFile {
        path: output_dir
            .join("src")
            .join("entity")
            .join(format!("{}.rs", entity_module_name)),
        content,
    }];
    files.extend(nested_files);

    Ok(files)
}

async fn child_base_columns(
    db: &dyn GraphQuerier,
    ts_title: &str,
    dialect: &dyn SqlDialect,
    parent_table_name: &str,
) -> (Vec<EntityColumn>, std::collections::HashSet<String>) {
    let mut columns = vec![
        EntityColumn {
            field_name: "id".to_string(),
            rust_type: "Uuid".to_string(),
            sea_orm_type: dialect
                .map_sea_orm_type("Uuid")
                .unwrap_or("Uuid".to_string()),
            column_name: "id".to_string(),
            is_primary_key: true,
            is_nullable: false,
            pg_cast: None,
            sea_orm_attr: None,
        },
        EntityColumn {
            field_name: super::ddl::child_parent_fk_column(parent_table_name),
            rust_type: "Uuid".to_string(),
            sea_orm_type: dialect
                .map_sea_orm_type("Uuid")
                .unwrap_or("Uuid".to_string()),
            column_name: super::ddl::child_parent_fk_column(parent_table_name),
            is_primary_key: false,
            is_nullable: false,
            pg_cast: None,
            sea_orm_attr: None,
        },
    ];

    // Composite range: collapse start/end fields into a single range column
    let composite_range = db.get_composite_range(ts_title).await.ok().flatten();
    let consumed_fields: std::collections::HashSet<String> = db
        .get_consumed_fields(ts_title)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(prop, _role)| prop.name)
        .collect();

    // Emit the range column if present — uses Custom column type for correct PG casting
    if let Some(ref range) = composite_range {
        let pg_cast = pg_cast_for_type(&range.pg_type);
        columns.push(EntityColumn {
            field_name: range.pg_column_name.clone(),
            rust_type: "Option<String>".to_string(),
            sea_orm_type: "Text".to_string(),
            column_name: range.pg_column_name.clone(),
            is_primary_key: false,
            is_nullable: true,
            pg_cast,
            sea_orm_attr: None,
        });
    }

    (columns, consumed_fields)
}

async fn child_composite_wrapper_columns(
    db: &dyn GraphQuerier,
    child_prop: &PropertyNode,
    ts_title: &str,
    child_field_def: FieldDefinition,
) -> Vec<EntityColumn> {
    let mut out = Vec::new();
    if let Ok(comp_cols) = db.get_composite_columns(&child_prop.name, ts_title).await {
        for col in &comp_cols {
            let field_name = format!("{}{}", child_field_def.rust_field_name, col.suffix);
            let column_name = format!("{}{}", child_field_def.column_name, col.suffix);
            let is_nullable = !child_prop.is_required;
            let rust_type = if is_nullable {
                format!("Option<{}>", col.rust_type)
            } else {
                col.rust_type.clone()
            };
            out.push(EntityColumn {
                field_name,
                rust_type,
                sea_orm_type: col.sea_orm_type.clone(),
                column_name,
                is_primary_key: false,
                is_nullable,
                pg_cast: None,
                sea_orm_attr: None,
            });
        }
    }
    out
}

fn child_timestamp_columns(columns: &mut Vec<EntityColumn>, dialect: &dyn SqlDialect) {
    columns.push(EntityColumn {
        field_name: "created_at".to_string(),
        rust_type: "chrono::DateTime<chrono::Utc>".to_string(),
        sea_orm_type: dialect
            .map_sea_orm_type("TimestampWithTimeZone")
            .unwrap_or("TimestampWithTimeZone".to_string()),
        column_name: "created_at".to_string(),
        is_primary_key: false,
        is_nullable: false,
        pg_cast: None,
        sea_orm_attr: None,
    });
    columns.push(EntityColumn {
        field_name: "updated_at".to_string(),
        rust_type: "chrono::DateTime<chrono::Utc>".to_string(),
        sea_orm_type: dialect
            .map_sea_orm_type("TimestampWithTimeZone")
            .unwrap_or("TimestampWithTimeZone".to_string()),
        column_name: "updated_at".to_string(),
        is_primary_key: false,
        is_nullable: false,
        pg_cast: None,
        sea_orm_attr: None,
    });
    // Child tables carry the same soft-delete column the DDL emits for
    // them — the repository emitter's auditable soft-delete filter
    // (`Column::DeletedAt.is_null()`) compiles only when the entity model
    // has the column. Omitting it here desynchronized the entity from the
    // DDL (E0599 in generated repositories).
    columns.push(EntityColumn {
        field_name: "deleted_at".to_string(),
        rust_type: "Option<chrono::DateTime<chrono::Utc>>".to_string(),
        sea_orm_type: dialect
            .map_sea_orm_type("TimestampWithTimeZone")
            .unwrap_or("TimestampWithTimeZone".to_string()),
        column_name: "deleted_at".to_string(),
        is_primary_key: false,
        is_nullable: true,
        pg_cast: None,
        sea_orm_attr: None,
    });
}

#[allow(clippy::too_many_arguments)]
/// Build a synthetic SeaORM entity for a codelist array property.
///
/// Codelist schemas are plain enums with no object properties, so we create
/// a child entity with a single `code TEXT NOT NULL` column instead of
/// recursing into the schema.
fn build_codelist_child_entity(
    prop: &PropertyNode,
    parent_table_name: &str,
    schema_name: &str,
    parent_rust_type: &str,
    output_dir: &Path,
    tera: &tera::Tera,
    config: &DomainConfig,
    project: &ProjectConfig,
    dialect: &dyn SqlDialect,
) -> Result<Vec<GeneratedFile>> {
    let child_table_name =
        codegraph_naming::child_table_name(parent_table_name, &prop.pg_column_name);
    let child_struct_name = format!(
        "{}{}",
        parent_rust_type,
        codegraph_naming::to_pascal_case(&prop.rust_field_name)
    );

    let mut columns = vec![
        EntityColumn {
            field_name: "id".to_string(),
            rust_type: "Uuid".to_string(),
            sea_orm_type: dialect
                .map_sea_orm_type("Uuid")
                .unwrap_or("Uuid".to_string()),
            column_name: "id".to_string(),
            is_primary_key: true,
            is_nullable: false,
            pg_cast: None,
            sea_orm_attr: None,
        },
        EntityColumn {
            field_name: super::ddl::child_parent_fk_column(parent_table_name),
            rust_type: "Uuid".to_string(),
            sea_orm_type: dialect
                .map_sea_orm_type("Uuid")
                .unwrap_or("Uuid".to_string()),
            column_name: super::ddl::child_parent_fk_column(parent_table_name),
            is_primary_key: false,
            is_nullable: false,
            pg_cast: None,
            sea_orm_attr: None,
        },
        EntityColumn {
            field_name: "code".to_string(),
            rust_type: "String".to_string(),
            sea_orm_type: "String".to_string(),
            column_name: "code".to_string(),
            is_primary_key: false,
            is_nullable: false,
            pg_cast: None,
            sea_orm_attr: None,
        },
    ];

    // Add platform_organization_id for tenant-scoped entities
    let is_tenant_scoped = !is_global_entity(&child_table_name, config);
    if is_tenant_scoped {
        columns.insert(
            1,
            EntityColumn {
                field_name: "platform_organization_id".to_string(),
                rust_type: "Uuid".to_string(),
                sea_orm_type: dialect
                    .map_sea_orm_type("Uuid")
                    .unwrap_or("Uuid".to_string()),
                column_name: "platform_organization_id".to_string(),
                is_primary_key: false,
                is_nullable: false,
                pg_cast: None,
                sea_orm_attr: None,
            },
        );
    }

    // Timestamp columns
    columns.push(EntityColumn {
        field_name: "created_at".to_string(),
        rust_type: "chrono::DateTime<chrono::Utc>".to_string(),
        sea_orm_type: dialect
            .map_sea_orm_type("TimestampWithTimeZone")
            .unwrap_or("TimestampWithTimeZone".to_string()),
        column_name: "created_at".to_string(),
        is_primary_key: false,
        is_nullable: false,
        pg_cast: None,
        sea_orm_attr: None,
    });
    columns.push(EntityColumn {
        field_name: "updated_at".to_string(),
        rust_type: "chrono::DateTime<chrono::Utc>".to_string(),
        sea_orm_type: dialect
            .map_sea_orm_type("TimestampWithTimeZone")
            .unwrap_or("TimestampWithTimeZone".to_string()),
        column_name: "updated_at".to_string(),
        is_primary_key: false,
        is_nullable: false,
        pg_cast: None,
        sea_orm_attr: None,
    });

    let entity_module_name = format!("{}_{}", schema_name, child_table_name);

    let ctx = EntityContext {
        module_name: entity_module_name.clone(),
        struct_name: child_struct_name,
        table_name: child_table_name,
        schema_name: schema_name.to_string(),
        columns,
        relations: Vec::new(),
        structured_imports: Vec::new(),
        has_soft_delete: false,
        soft_delete_column: None,
        soft_delete_visibility: "exclude_by_default".to_string(),
    };

    let content =
        render_template_with_project(tera, &db_template_for(dialect, "entity"), &ctx, project)?;
    Ok(vec![GeneratedFile {
        path: output_dir
            .join("src")
            .join("entity")
            .join(format!("{}.rs", entity_module_name)),
        content,
    }])
}

/// Whether a table is GLOBAL (visible to every organization, so it carries
/// no tenant column). The single tenancy rule the entity/child-table
/// emission consults (the DDL copy lives in `db/ddl/query.rs`; the media
/// plan calls THIS one — issue #690 — so a media field can never emit an
/// unscoped statement for a tenant-scoped parent).
pub(crate) fn is_global_entity(_table_name: &str, _config: &DomainConfig) -> bool {
    // TODO: check tenancy config for global tables
    false
}
