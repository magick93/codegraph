//! The `codegraph.persistence/1` view: tables, columns, keys, column roles
//! and relations, built from the ORM-agnostic persistence IR.

use codegraph_targets::{NameKind, NameTokens, Postgres, TargetRealization};
use serde::{Deserialize, Serialize};

use super::{ViewName, ViewType, view_id};
use crate::types::{
    AuditTimestampKind, AuditUserKind, PersistenceColumn, PersistenceColumnRole,
    PersistenceColumnType, PersistenceEntity, PersistenceEntityRelation,
};

/// The `codegraph.persistence/1` view document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistenceView {
    pub view: String,
    pub tables: Vec<ViewTable>,
}

impl PersistenceView {
    pub const VIEW: &'static str = "codegraph.persistence/1";
}

/// One table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewTable {
    pub id: String,
    pub entity: String,
    pub name: ViewName,
    pub namespace: ViewName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_table: Option<String>,
    pub columns: Vec<ViewColumn>,
    pub primary_key: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<ViewRelation>,
}

/// One column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewColumn {
    pub id: String,
    pub property: String,
    pub name: ViewName,
    #[serde(rename = "type")]
    pub ty: ViewType,
    pub nullable: bool,
    pub role: ColumnRole,
}

/// A column's semantic role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ColumnRole {
    Data,
    PrimaryKey,
    TenantScope,
    SoftDeleteMarker,
    AuditFlag,
    HierarchyParent,
    AuditTimestamp {
        timestamp: String,
    },
    AuditUser {
        user: String,
    },
    ForeignKey {
        /// The referenced entity; absent when the reference is resolved
        /// at generation time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        references: Option<String>,
    },
}

/// A relation from this table to another (or itself).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewRelation {
    pub id: String,
    pub name: ViewName,
    pub kind: String,
    pub target: String,
    pub columns: Vec<String>,
}

/// Build the persistence view. Returns the view and a diagnostic for each
/// column left out because no realisation covers its type.
pub fn persistence_view<'a>(
    entities: impl IntoIterator<Item = &'a PersistenceEntity>,
) -> (PersistenceView, Vec<String>) {
    let mut diagnostics = Vec::new();
    let tables = entities
        .into_iter()
        .map(|entity| table_view(entity, &mut diagnostics))
        .collect();
    (
        PersistenceView {
            view: PersistenceView::VIEW.into(),
            tables,
        },
        diagnostics,
    )
}

fn table_view(entity: &PersistenceEntity, diagnostics: &mut Vec<String>) -> ViewTable {
    let ns = entity.schema_name.as_str();
    let title = entity.title.as_str();
    let entity_id = view_id("entity", &[title]);
    let column_id = |column: &str| view_id("column", &[ns, title, column]);

    // The table name's words; a table name the Postgres realisation does
    // not derive back from them is pinned verbatim.
    let tokens = NameTokens::from_identifier(&entity.table_name);
    let mut name = ViewName::from_identifier(&entity.table_name);
    if entity.table_name != Postgres.name(&tokens, NameKind::Table) {
        name = name.with_physical(entity.table_name.clone());
    }

    let mut columns = Vec::new();
    let mut primary_key = Vec::new();
    for column in &entity.columns {
        let Some(ty) = column_type(column) else {
            diagnostics.push(format!(
                "{entity_id}: column `{}` has no realisable type; left out",
                column.column_name
            ));
            continue;
        };
        let id = column_id(&column.column_name);
        if column.is_primary_key || column.role == PersistenceColumnRole::PrimaryKey {
            primary_key.push(id.clone());
        }
        columns.push(ViewColumn {
            id,
            property: view_id("property", &[title, &column.field_name]),
            name: ViewName::from_identifier(&column.column_name),
            ty,
            nullable: column.is_nullable,
            role: column_role(&column.role),
        });
    }

    let relations = entity
        .relations
        .iter()
        .map(|relation| relation_view(relation, entity, &entity_id, &column_id))
        .collect();

    ViewTable {
        id: view_id("table", &[ns, title]),
        entity: entity_id,
        name,
        namespace: ViewName::from_identifier(ns),
        parent_table: None,
        columns,
        primary_key,
        relations,
    }
}

fn column_type(column: &PersistenceColumn) -> Option<ViewType> {
    match &column.column_type {
        PersistenceColumnType::Logical { ty, stores_key } => Some(if *stores_key {
            // A reference stored as the referenced entity's key.
            ViewType::Uuid
        } else {
            ty.into()
        }),
        PersistenceColumnType::Configured { pg_type } => Some(ViewType::Native {
            dialect: "postgres".into(),
            spelling: pg_type.clone(),
        }),
        PersistenceColumnType::Unresolved => None,
    }
}

fn column_role(role: &PersistenceColumnRole) -> ColumnRole {
    match role {
        PersistenceColumnRole::Data => ColumnRole::Data,
        PersistenceColumnRole::PrimaryKey => ColumnRole::PrimaryKey,
        PersistenceColumnRole::TenantScope => ColumnRole::TenantScope,
        PersistenceColumnRole::SoftDeleteMarker => ColumnRole::SoftDeleteMarker,
        PersistenceColumnRole::AuditFlag => ColumnRole::AuditFlag,
        PersistenceColumnRole::HierarchyParent => ColumnRole::HierarchyParent,
        PersistenceColumnRole::AuditTimestamp { kind } => ColumnRole::AuditTimestamp {
            timestamp: match kind {
                AuditTimestampKind::Created => "created",
                AuditTimestampKind::Updated => "updated",
                AuditTimestampKind::Deleted => "deleted",
            }
            .into(),
        },
        PersistenceColumnRole::AuditUser { kind } => ColumnRole::AuditUser {
            user: match kind {
                AuditUserKind::DeletedBy => "deletedBy",
                AuditUserKind::UpdatedBy => "updatedBy",
            }
            .into(),
        },
        PersistenceColumnRole::ForeignKey { ref_entity } => ColumnRole::ForeignKey {
            references: (!ref_entity.is_empty()).then(|| view_id("entity", &[ref_entity])),
        },
    }
}

fn relation_view(
    relation: &PersistenceEntityRelation,
    entity: &PersistenceEntity,
    entity_id: &str,
    column_id: &impl Fn(&str) -> String,
) -> ViewRelation {
    // The IR names the relation's column in PascalCase (a SeaORM spelling);
    // the view points at the column itself.
    let columns = entity
        .columns
        .iter()
        .filter(|column| {
            codegraph_naming::to_pascal_case(&column.column_name) == relation.from_column
        })
        .map(|column| column_id(&column.column_name))
        .collect();
    let target = if relation.is_self_ref {
        entity_id.to_string()
    } else {
        view_id("entity", &[&relation.related_entity])
    };
    ViewRelation {
        id: view_id(
            "relation",
            &[&entity.schema_name, &entity.title, &relation.name],
        ),
        name: ViewName::from_identifier(&relation.name),
        kind: match relation.relation_type.as_str() {
            "has_one" => "oneToOne",
            "has_many" => "oneToMany",
            _ => "manyToOne",
        }
        .into(),
        target,
        columns,
    }
}
