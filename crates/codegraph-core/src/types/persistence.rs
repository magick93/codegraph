use codegraph_type_contracts::TypeExpr;
use serde::{Deserialize, Serialize};

/// ORM-agnostic persistence model for a single entity.
///
/// Captures the structural knowledge (columns, children, relations)
/// that every persistence backend needs, without backend-specific rendering details.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistenceEntity {
    pub title: String,
    pub table_name: String,
    pub schema_name: String,
    pub columns: Vec<PersistenceColumn>,
    pub child_tables: Vec<PersistenceChildTable>,
    pub relations: Vec<PersistenceEntityRelation>,
}

/// A column in the persistence model.
///
/// The column's type is neutral ([`PersistenceColumnType`]); a backend
/// realises its own spelling from it (issue #1010, M4a). The column's
/// Postgres type is [`PersistenceColumn::pg_type`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistenceColumn {
    pub field_name: String,
    pub column_name: String,
    pub column_type: PersistenceColumnType,
    pub is_primary_key: bool,
    pub is_nullable: bool,
    pub is_range: bool,
    pub role: PersistenceColumnRole,
}

impl PersistenceColumn {
    /// The column's Postgres type, realised from its neutral type.
    pub fn pg_type(&self) -> String {
        self.column_type.pg_type()
    }
}

/// The stored type of a persistence column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersistenceColumnType {
    /// A neutral logical type. `stores_key` marks a reference stored as
    /// the key of the entity it refers to.
    Logical {
        ty: TypeExpr,
        #[serde(default)]
        stores_key: bool,
    },
    /// A storage type taken verbatim from target-bound configuration: the
    /// `classifier.toml` composite columns and ranges, whose PostGIS
    /// geometry, vector and range spellings the neutral model does not
    /// express.
    Configured { pg_type: String },
    /// A property whose type no realisation covers.
    Unresolved,
}

impl PersistenceColumnType {
    /// A non-reference logical type.
    pub fn logical(ty: TypeExpr) -> Self {
        Self::Logical {
            ty,
            stores_key: false,
        }
    }

    /// The Postgres type, realised from the neutral type.
    pub fn pg_type(&self) -> String {
        match self {
            Self::Logical { ty, stores_key } => codegraph_targets::property::types(ty, *stores_key)
                .map(|(pg, _, _)| pg)
                .unwrap_or_default(),
            Self::Configured { pg_type } => pg_type.clone(),
            Self::Unresolved => String::new(),
        }
    }
}

/// The semantic role of a column in the persistence model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistenceColumnRole {
    Data,
    PrimaryKey,
    TenantScope,
    SoftDeleteMarker,
    AuditTimestamp { kind: AuditTimestampKind },
    AuditUser { kind: AuditUserKind },
    AuditFlag,
    ForeignKey { ref_entity: String },
    HierarchyParent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditTimestampKind {
    Created,
    Updated,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditUserKind {
    DeletedBy,
    UpdatedBy,
}

/// A child table derived from a ValueObject property.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistenceChildTable {
    pub table_name: String,
    pub struct_name: String,
    pub parent_fk: String,
    pub parent_fk_column: String,
    pub columns: Vec<PersistenceColumn>,
    pub child_tables: Vec<PersistenceChildTable>,
}

/// A relationship between two entities in the persistence model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistenceEntityRelation {
    pub name: String,
    pub relation_type: String,
    pub related_entity: String,
    pub from_column: String,
    pub to_column: String,
    pub is_self_ref: bool,
}
