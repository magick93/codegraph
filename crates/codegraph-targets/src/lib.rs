//! Target realisations (issue #1010, ADR 0001).
//!
//! codegraph's core model is target-neutral: a property carries a
//! [`TypeExpr`] and a schema or property name is a list of [`NameTokens`].
//! A *realisation* turns that neutral data into one target's spelling — a
//! Postgres column type, a Rust field type, a SeaORM column type, a table
//! or field identifier.
//!
//! The in-tree generators target Postgres, Rust and SeaORM, so those three
//! realisations live here. Out-of-tree generator modules (ADR 0001) realise
//! the same neutral data for their own targets.
//!
//! Every realisation reproduces the spellings codegraph has always
//! produced, quirks included; `codegraph/tests/neutral_parity_tests.rs`
//! pins that against every fixture corpus.

pub mod postgres;
pub mod rust;
pub mod sea_orm;

pub use codegraph_naming::NameTokens;
pub use codegraph_type_contracts::{TypeExpr, TypeExprError};
pub use postgres::Postgres;
pub use rust::Rust;
pub use sea_orm::{ArraySpelling, SeaOrm};

/// What a realised name identifies. Targets case and escape each kind
/// differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NameKind {
    /// A table, or the type-level storage unit of a target.
    Table,
    /// A stored column.
    Column,
    /// A type (struct, class, record).
    Type,
    /// A field or member of a type.
    Field,
    /// An enum variant.
    Variant,
    /// A module, package or namespace segment.
    Module,
    /// A URL path segment.
    Route,
}

/// A target's identifier rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentifierPolicy {
    /// The longest identifier the target accepts, when it has a limit.
    pub max_length: Option<usize>,
    /// Whether the target distinguishes identifiers by case.
    pub case_sensitive: bool,
}

/// One target's spelling of the neutral core.
pub trait TargetRealization {
    /// The target's type representation.
    type Type;

    /// A stable identifier for the target, e.g. `"postgres"`.
    fn id(&self) -> &'static str;

    /// Realise a neutral type.
    fn map_type(&self, ty: &TypeExpr) -> Result<Self::Type, TypeExprError>;

    /// Realise a neutral name. A pinned physical name always wins.
    fn name(&self, name: &NameTokens, kind: NameKind) -> String;

    /// The target's identifier rules.
    fn identifier_policy(&self) -> IdentifierPolicy;
}

/// Whether a property of this type is stored as a foreign-key column: a
/// single (non-list) reference to an entity.
pub fn is_stored_foreign_key(ty: &TypeExpr) -> bool {
    matches!(
        ty,
        TypeExpr::Ref {
            kind: Some(codegraph_type_contracts::RefClassificationKind::EntityReference),
            ..
        }
    )
}

/// The stored-spelling conventions of one ingest path.
///
/// The three ingest paths have always disagreed on two spellings that the
/// generators then reconcile at generation time. A realisation reproduces
/// the stored spelling of whichever path produced the data, until generated
/// output is allowed to change and the paths converge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conventions {
    /// How a scalar-array column's SeaORM type is spelled.
    pub arrays: sea_orm::ArraySpelling,
    /// Whether a stored foreign key's column and field carry the `_id`
    /// suffix.
    pub foreign_key_id_suffix: bool,
}

impl Conventions {
    /// JSON Schema ingest: array SeaORM spelling, bare reference names.
    pub const JSON_SCHEMA: Self = Self {
        arrays: sea_orm::ArraySpelling::Array,
        foreign_key_id_suffix: false,
    };
    /// `.mox` ingest: element SeaORM spelling, `_id`-suffixed foreign keys.
    pub const MOX: Self = Self {
        arrays: sea_orm::ArraySpelling::Element,
        foreign_key_id_suffix: true,
    };
    /// Rosetta ingest: element SeaORM spelling, bare reference names.
    pub const ROSETTA: Self = Self {
        arrays: sea_orm::ArraySpelling::Element,
        foreign_key_id_suffix: false,
    };
}

impl Default for Conventions {
    fn default() -> Self {
        Self::JSON_SCHEMA
    }
}

/// The snake-case base of a property's stored name: under the mox
/// convention a stored foreign key carries the `_id` suffix.
pub(crate) fn property_snake(name: &NameTokens, ty: &TypeExpr, conventions: Conventions) -> String {
    let snake = name.snake();
    if conventions.foreign_key_id_suffix && is_stored_foreign_key(ty) {
        format!("{snake}_id")
    } else {
        snake
    }
}

/// Strip one `List` layer, reporting whether there was one.
pub(crate) fn element(ty: &TypeExpr) -> (&TypeExpr, bool) {
    match ty {
        TypeExpr::List(inner) => (inner, true),
        other => (other, false),
    }
}
