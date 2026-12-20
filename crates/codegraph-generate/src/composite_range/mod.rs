//! Composite ranges end to end (issues #1051, #1052, #1053).
//!
//! A `classifier.toml` `[[composite_ranges]]` entry collapses two modeled
//! features (`validFrom` + `validTo`) into ONE stored range column
//! (`effective_period DATERANGE`). The collapse is a storage mapping only:
//! the API keeps the modeled fields, and the repository converts between
//! them and the column through the generated `pg_range` codec (a two-way
//! `RangeBound` / `PgRange<T>` trait pair, [`codec_file`], generated once
//! into the domain-types crate).
//!
//! [`range_bounds`] is the ONE resolver every plane asks: the DTO plane
//! (whether the bounds are exposed), the repository planes (how the column
//! is written and read), and the sort plane (`lower(..)` / `upper(..)`).

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use codegraph_core::traits::GraphQuerier;

/// Each plane asks the resolver, so a warning prints once per process.
fn warn_once(key: &str, message: &str) {
    static WARNED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let set = WARNED.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut set) = set.lock()
        && set.insert(key.to_string())
    {
        eprintln!("warning: {message}");
    }
}

/// How the generated codec formats and parses one bound. Chosen from the
/// bound field's Rust type, so the codec always speaks the DTO's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundKind {
    Date,
    Timestamp,
    TimestampTz,
    Int4,
    Int8,
    Numeric,
    /// Any other spelling: the bound travels as its own text.
    Text,
}

impl BoundKind {
    /// The codec for a bound field of Rust type `rust_type`.
    #[must_use]
    pub fn for_rust_type(rust_type: &str) -> Self {
        match rust_type {
            "NaiveDate" | "chrono::NaiveDate" => Self::Date,
            "NaiveDateTime" | "chrono::NaiveDateTime" => Self::Timestamp,
            "DateTime<Utc>" | "chrono::DateTime<chrono::Utc>" => Self::TimestampTz,
            "i32" => Self::Int4,
            "i64" => Self::Int8,
            "Decimal" | "rust_decimal::Decimal" => Self::Numeric,
            _ => Self::Text,
        }
    }
}

/// The PostgreSQL element type of a range type (`daterange` → `date`), or
/// `None` for a type that is not a built-in range.
#[must_use]
pub fn range_element_type(pg_range: &str) -> Option<&'static str> {
    match pg_range {
        "daterange" => Some("date"),
        "tsrange" => Some("timestamp"),
        "tstzrange" => Some("timestamptz"),
        "int4range" => Some("integer"),
        "int8range" => Some("bigint"),
        "numrange" => Some("numeric"),
        _ => None,
    }
}

/// One modeled bound as the API carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeBoundField {
    /// The DTO field name (`valid_from`).
    pub dto_field: String,
    /// Whether the DTO field is required (`T`) or optional (`Option<T>`).
    pub required: bool,
}

/// How one composite range maps between the API and the stored column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeBounds {
    /// The stored range column (`effective_period`).
    pub column: String,
    /// The range type, lowercase (`daterange`).
    pub pg_range: String,
    /// Its element type (`date`), the cast the partial update binds with.
    pub element_type: String,
    /// The bound fields' Rust type (`chrono::NaiveDate`).
    pub bound_type: String,
    pub kind: BoundKind,
    pub start: RangeBoundField,
    pub end: RangeBoundField,
}

impl RangeBounds {
    /// The DTO bound field `field` names, with its range function
    /// (`lower` for the start, `upper` for the end).
    #[must_use]
    pub fn bound_for_field(&self, field: &str) -> Option<&'static str> {
        if self.start.dto_field.eq_ignore_ascii_case(field) {
            Some("lower")
        } else if self.end.dto_field.eq_ignore_ascii_case(field) {
            Some("upper")
        } else {
            None
        }
    }
}

/// The range mapping of `schema_title`, or `None` when it carries no
/// composite range. A range type outside the built-ins, or a range whose
/// start/end feature the graph lacks, also answers `None` (with a warning):
/// the planes then keep the pre-#1053 behaviour (the column is stored, the
/// bounds are not exposed) rather than expose fields nothing persists.
pub async fn range_bounds(db: &dyn GraphQuerier, schema_title: &str) -> Option<RangeBounds> {
    let range = db.get_composite_range(schema_title).await.ok().flatten()?;
    let pg_range = range.pg_type.trim().to_ascii_lowercase();
    let Some(element_type) = range_element_type(&pg_range) else {
        warn_once(
            &format!(
                "composite-range-type:{schema_title}:{}",
                range.pg_column_name
            ),
            &format!(
                "classifier: composite range `{}` of `{schema_title}` has type `{}`, \
                 which is not a built-in PostgreSQL range; its start/end fields are not exposed",
                range.pg_column_name, range.pg_type
            ),
        );
        return None;
    };
    let consumed = db
        .get_consumed_fields(schema_title)
        .await
        .unwrap_or_default();
    let find = |role: &str| {
        consumed
            .iter()
            .find(|(_, r)| r.eq_ignore_ascii_case(role))
            .map(|(p, _)| p.clone())
    };
    let (Some(start), Some(end)) = (find("start"), find("end")) else {
        return None;
    };
    let field = |p: &codegraph_core::types::PropertyNode| RangeBoundField {
        dto_field: codegraph_core::types::resolve_field(p).rust_field_name,
        required: p.is_required,
    };
    let bound_type = start.rust_field_type().clone();
    let kind = BoundKind::for_rust_type(&bound_type);
    if kind == BoundKind::Text && bound_type != "String" {
        warn_once(
            &format!(
                "composite-range-bound:{schema_title}:{}",
                range.pg_column_name
            ),
            &format!(
                "classifier: composite range `{}` of `{schema_title}` has bounds of type \
                 `{bound_type}`, which the range codec cannot convert; its start/end fields \
                 are not exposed",
                range.pg_column_name
            ),
        );
        return None;
    }
    Some(RangeBounds {
        column: range.pg_column_name.clone(),
        pg_range,
        element_type: element_type.to_string(),
        kind,
        bound_type,
        start: field(&start),
        end: field(&end),
    })
}

/// The source of `{domain_types}/src/pg_range.rs` (issue #1053): the
/// two-way `RangeBound` / `PgRange<T>` codec, emitted ONCE into the shared
/// domain-types crate (which the app and every worker crate depend on) when
/// the graph carries a composite range. Repository files import it as
/// `{domain_types}::pg_range`.
#[must_use]
pub fn codec_file() -> String {
    codec::file()
}

/// The `use` line a repository file needs when it reads or writes a
/// composite range.
#[must_use]
pub fn codec_import(domain_types_crate: &str) -> String {
    format!("use {domain_types_crate}::pg_range;")
}

/// The generated expression storing `bounds` read off `accessor` (`cmd`,
/// `item`, …): `pg_range::write::<T>(Some(acc.start), acc.end)?` — the
/// literal the create and child-row writers bind (issue #1053). A required
/// bound is wrapped in `Some`; a non-`Copy` bound type is cloned.
#[must_use]
pub fn write_expr(bounds: &RangeBounds, accessor: &str) -> String {
    let clone = if bounds.kind == BoundKind::Text {
        ".clone()"
    } else {
        ""
    };
    let side = |f: &RangeBoundField| {
        if f.required {
            format!("Some({accessor}.{}{clone})", f.dto_field)
        } else {
            format!("{accessor}.{}{clone}", f.dto_field)
        }
    };
    format!(
        "pg_range::write::<{}>({}, {})?",
        bounds.bound_type,
        side(&bounds.start),
        side(&bounds.end)
    )
}

/// The generated read of one bound out of a range literal held in
/// `literal` (an `Option<&str>` expression); a required bound over a NULL
/// column reads as the type's default (issue #1053).
#[must_use]
pub fn read_expr(bounds: &RangeBounds, field: &RangeBoundField, literal: &str) -> String {
    let side = if std::ptr::eq(field, &bounds.start) {
        "start"
    } else {
        "end"
    };
    let default = if field.required {
        ".unwrap_or_default()"
    } else {
        ""
    };
    format!(
        "pg_range::{side}::<{}>({literal})?{default}",
        bounds.bound_type
    )
}

/// Whether any schema in `titles` carries a composite range whose bounds
/// resolve — the domain-types scaffold's gate for `pub mod pg_range;`.
pub async fn any_range_bounds(db: &dyn GraphQuerier, titles: &[String]) -> bool {
    for title in titles {
        if range_bounds(db, title).await.is_some() {
            return true;
        }
    }
    false
}

mod codec;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_kinds_follow_the_dto_type() {
        assert_eq!(
            BoundKind::for_rust_type("chrono::NaiveDate"),
            BoundKind::Date
        );
        assert_eq!(
            BoundKind::for_rust_type("chrono::DateTime<chrono::Utc>"),
            BoundKind::TimestampTz
        );
        assert_eq!(BoundKind::for_rust_type("String"), BoundKind::Text);
    }

    #[test]
    fn element_types_cover_the_builtin_ranges() {
        assert_eq!(range_element_type("daterange"), Some("date"));
        assert_eq!(range_element_type("numrange"), Some("numeric"));
        assert_eq!(range_element_type("boxrange"), None);
    }
}

/// A tree carrying one composite range with resolved bounds — the shape the
/// provider KATs drive (`cornucopia_*_composite_range_tests`, the SeaORM
/// emitter tests).
#[cfg(test)]
pub(crate) mod fixtures {
    use super::{BoundKind, RangeBoundField, RangeBounds};
    use crate::ddd::repository_emitter::{EntityTree, TreeColumn};

    pub(crate) fn bounds() -> RangeBounds {
        RangeBounds {
            column: "effective_period".into(),
            pg_range: "daterange".into(),
            element_type: "date".into(),
            bound_type: "chrono::NaiveDate".into(),
            kind: BoundKind::Date,
            start: RangeBoundField {
                dto_field: "valid_from".into(),
                required: true,
            },
            end: RangeBoundField {
                dto_field: "valid_to".into(),
                required: false,
            },
        }
    }

    fn column(field: &str, rust_type: &str, pg_cast: Option<&str>) -> TreeColumn {
        TreeColumn {
            field_name: field.into(),
            pg_column_name: field.into(),
            dto_field_name: None,
            rust_type: rust_type.into(),
            is_nullable: pg_cast.is_some(),
            is_entity_ref: false,
            dto_rust_type: None,
            is_workflow_managed: false,
            is_array: false,
            pg_cast: pg_cast.map(str::to_string),
            is_composite_range: pg_cast.is_some(),
            range_bounds: pg_cast.map(|_| bounds()),
            is_structured_wrapper: false,
            is_media: false,
            collection: Default::default(),
        }
    }

    /// [`employment`] plus a nullable `note`, with `note` and the optional
    /// `valid_to` bound clearable (issue #1056).
    pub(crate) fn employment_clearable() -> EntityTree {
        let mut tree = employment();
        let mut note = column("note", "String", None);
        note.is_nullable = true;
        tree.direct_columns.push(note);
        tree.clearable_fields = ["note", "valid_to"].map(String::from).into_iter().collect();
        tree
    }

    /// `common.employment`: `effective_period DATERANGE` (from
    /// `valid_from`/`valid_to`) beside a plain `title`.
    pub(crate) fn employment() -> EntityTree {
        EntityTree {
            entity_name: "Employment".into(),
            module_name: "employment".into(),
            schema_name: "common".into(),
            table_name: "employment".into(),
            entity_module: "common_employment".into(),
            namespace: None,
            direct_columns: vec![
                column("effective_period", "String", Some("daterange")),
                column("title", "String", None),
            ],
            child_tables: vec![],
            junction_tables: vec![],
            has_create: true,
            has_read: true,
            has_update: true,
            has_delete: false,
            has_list: true,
            has_workflow: false,
            has_fts: false,
            has_embeddings: false,
            fts_language: "english".into(),
            is_auditable: false,
            soft_delete_override: None,
            deleted_visible_by_default: false,
            lifecycle_ops: Default::default(),
            contained_adds: Vec::new(),
            propagation: Default::default(),
            clearable_fields: Default::default(),
            optimistic_lock: false,
            pipelined_reads: false,
            append_only: false,
            filter_fields: vec![],
            nested_filter_fields: vec![],
            parent_ref: None,
            hierarchy_field: None,
            tree_include: vec![],
            design_finders: vec![],
        }
    }
}
