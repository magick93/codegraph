//! What an `?include=` fetch copies from a related row into the response.
//!
//! One [`IncludeField`] per response field; [`resolve_include_fields`] reads
//! them off the graph and [`emit_include_fields`] writes the assignments.

use std::collections::{HashMap, HashSet};

use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{PropertyNode, resolve_field};
use codegraph_type_contracts::RefClassificationKind;

use super::EntityTree;
use crate::api::include_path::ResolvedIncludePath;
use crate::code_writer::{CodeWriter, wln};
use crate::composite_range::RangeBounds;
use crate::error::Result;

/// How the entity column's value becomes the response field's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FieldRead {
    /// The types match.
    Copy,
    /// A JSONB column decoded into a structured type.
    FromJson,
    /// A text column parsed into the field's type.
    Parse,
    /// One bound of a composite range column (issue #1053), read by this
    /// codec function (`pg_range::start::<T>`).
    RangeBound(String),
}

/// One field an include response takes from the related row.
#[derive(Debug, Clone)]
pub(crate) struct IncludeField {
    /// The response field.
    pub dto_field: String,
    /// The entity model's field. It is the column name, so a configured FK
    /// column (`person_type_id`) is found.
    pub column: String,
    pub read: FieldRead,
    pub nullable: bool,
}

impl IncludeField {
    /// Whether the emitted file needs the range codec import.
    pub(super) fn reads_range(&self) -> bool {
        matches!(self.read, FieldRead::RangeBound(_))
    }
}

/// One include path with everything its fetch methods read.
pub(crate) struct IncludeTarget<'a> {
    pub path: &'a ResolvedIncludePath,
    /// The fields each segment hydrates, in segment order.
    pub fields: Vec<Vec<IncludeField>>,
    /// The LAST segment's entity; `None` when its tree cannot be built.
    pub tree: Option<EntityTree>,
    /// A dot path's first hop; `None` for a single-segment path.
    pub intermediate_tree: Option<EntityTree>,
}

impl IncludeTarget<'_> {
    pub(super) fn segment_fields(&self, segment: usize) -> &[IncludeField] {
        self.fields.get(segment).map_or(&[], Vec::as_slice)
    }
}

/// Write the assignments that fill a response from `row_var`.
pub(super) fn emit_include_fields(code: &mut CodeWriter, row_var: &str, fields: &[IncludeField]) {
    for field in fields {
        let value = format!("{row_var}.{}", field.column);
        let value = match (&field.read, field.nullable) {
            (FieldRead::Copy, _) => value,
            (FieldRead::FromJson, true) => {
                format!("{value}.and_then(|v| serde_json::from_value(v).ok())")
            }
            (FieldRead::FromJson, false) => {
                format!("serde_json::from_value({value}).unwrap_or_default()")
            }
            (FieldRead::Parse, true) => format!("{value}.and_then(|v| v.parse().ok())"),
            (FieldRead::Parse, false) => format!("{value}.parse().unwrap_or_default()"),
            (FieldRead::RangeBound(reader), true) => format!("{reader}({value}.as_deref())?"),
            (FieldRead::RangeBound(reader), false) => {
                format!("{reader}({value}.as_deref())?.unwrap_or_default()")
            }
        };
        wln!(code, "                {}: {value},", field.dto_field);
    }
}

/// The fields every segment of every include path hydrates, in path and
/// segment order.
pub(super) async fn resolve_include_fields(
    db: &dyn GraphQuerier,
    include_paths: &[ResolvedIncludePath],
) -> Result<Vec<Vec<Vec<IncludeField>>>> {
    let all_props = db.list_all_properties().await?;
    let mut paths = Vec::with_capacity(include_paths.len());
    for path in include_paths {
        let mut segments = Vec::with_capacity(path.segments.len());
        for index in 0..path.segments.len() {
            segments.push(segment_fields(db, path, index, &all_props).await);
        }
        paths.push(segments);
    }
    Ok(paths)
}

/// The fields one segment hydrates: the properties that are one direct
/// column of its entity model, each once.
async fn segment_fields(
    db: &dyn GraphQuerier,
    path: &ResolvedIncludePath,
    index: usize,
    all_props: &HashMap<String, Vec<PropertyNode>>,
) -> Vec<IncludeField> {
    // `schema_title` is already the canonical title; looking the segment up
    // again could return a shared parent's properties.
    let segment = &path.segments[index];
    let consumed: HashSet<String> = db
        .get_consumed_fields(&segment.schema_title)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(p, _)| p.name)
        .collect();
    // A value object stored in a child table hydrates the value object's
    // properties, which are not the range's schema.
    let (title, range) = match &segment.child_table_override {
        Some(over) => (&over.vo_title, None),
        None => (
            &segment.schema_title,
            crate::composite_range::range_bounds(db, &segment.schema_title).await,
        ),
    };
    let next_module = path.segments.get(index + 1).map(|s| &s.module_name);

    let mut seen = HashSet::new();
    let mut fields = Vec::new();
    for prop in all_props.get(title).into_iter().flatten() {
        if next_module.is_some_and(|module| references_module(prop, module))
            || prop.pg_column_name().is_empty()
            || prop.is_array
        {
            continue;
        }
        let field = if consumed.contains(&prop.name) {
            // Stored in the range column, never in one of its own.
            range.as_ref().map(|bounds| range_field(prop, bounds))
        } else if is_direct_column(prop)
            && !targets_value_object(db, prop, &segment.schema_title).await
        {
            Some(column_field(prop))
        } else {
            None
        };
        // `list_all_properties` repeats a property inherited twice.
        fields.extend(field.filter(|f| seen.insert(f.dto_field.clone())));
    }
    fields
}

/// Whether `prop` is the reference to a dot path's next segment. The
/// combined response nests that entity instead of carrying its id.
fn references_module(prop: &PropertyNode, module: &str) -> bool {
    let name = prop.rust_field_name();
    matches!(
        prop.effective_kind(),
        Some(RefClassificationKind::EntityReference)
    ) && (name == module || name.strip_suffix("_id") == Some(module))
}

/// Whether the entity generator gives `prop` one column of its own.
fn is_direct_column(prop: &PropertyNode) -> bool {
    !matches!(
        prop.rust_field_name().as_str(),
        "id" | "created_at" | "updated_at"
    ) && matches!(
        prop.effective_kind(),
        Some(
            RefClassificationKind::PrimitiveWrapper
                | RefClassificationKind::StructuredWrapper
                | RefClassificationKind::CodelistReference
                | RefClassificationKind::CodelistCheck
                | RefClassificationKind::EntityReference
                | RefClassificationKind::RangeWrapper
                | RefClassificationKind::InlineEnum
        )
    )
}

/// Whether `prop` refers to a class stored without a table of its own: the
/// entity model has no column for it.
async fn targets_value_object(db: &dyn GraphQuerier, prop: &PropertyNode, title: &str) -> bool {
    matches!(
        db.get_property_ref_target(&prop.name, title).await,
        Ok(Some(target)) if !target.is_entity || target.pg_table_name().is_empty()
    )
}

fn column_field(prop: &PropertyNode) -> IncludeField {
    let resolved = resolve_field(prop);
    let read = match prop.effective_kind() {
        Some(RefClassificationKind::StructuredWrapper) => FieldRead::FromJson,
        Some(RefClassificationKind::CodelistReference | RefClassificationKind::CodelistCheck)
            if crate::ddd::dto::codelist_enum_name_from_ref(&prop.ref_target).is_some() =>
        {
            FieldRead::Parse
        }
        _ => FieldRead::Copy,
    };
    IncludeField {
        dto_field: resolved.rust_field_name.clone(),
        column: resolved.column_name.clone(),
        read,
        nullable: prop.is_nullable,
    }
}

fn range_field(prop: &PropertyNode, bounds: &RangeBounds) -> IncludeField {
    let (side, bound) = if bounds.start.dto_field == resolve_field(prop).rust_field_name {
        ("start", &bounds.start)
    } else {
        ("end", &bounds.end)
    };
    IncludeField {
        dto_field: bound.dto_field.clone(),
        column: bounds.column.clone(),
        read: FieldRead::RangeBound(format!("pg_range::{side}::<{}>", bounds.bound_type)),
        nullable: !bound.required,
    }
}
