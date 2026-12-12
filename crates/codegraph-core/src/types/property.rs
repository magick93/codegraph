use serde::{Deserialize, Serialize};

use codegraph_type_contracts::{DddFieldProjection, RefClassificationKind, TypeExpr};

/// If props is empty and the entity is a codelist (enum-only JSON schema with
/// zero properties), inject synthetic PropertyNodes for the three columns that
/// the codelist DDL template creates: code, display_name, sort_order.
///
/// This ensures entity model, DTO, and repository generators produce the same
/// columns that exist in the actual database table.
pub fn inject_codelist_properties(props: &mut Vec<PropertyNode>, is_codelist: bool, domain: &str) {
    // Only inject for common-domain codelists that have _codelist.sql migrations
    // with actual code/display_name/sort_order columns. Non-common-domain codelists
    // are created by the entity DDL generator with id UUID PRIMARY KEY and no code column.
    if !props.is_empty() || !is_codelist || domain != "common" {
        return;
    }
    // Helper to create a synthetic PropertyNode for a codelist column.
    let make = |name: &str, rust_type: &str, pg_type: &str, is_required: bool| PropertyNode {
        name: name.to_string(),
        prop_type: "string".to_string(),
        description: None,
        format: None,
        is_required,
        is_nullable: !is_required,
        is_id: false,
        is_array: false,
        min_items: None,
        max_items: None,
        pattern: None,
        min_length: None,
        max_length: None,
        minimum: None,
        maximum: None,
        examples: vec![],
        render_strategy: "scalar".to_string(),
        ref_target: None,
        classification: None,
        projection: None,
        classification_kind: Some(RefClassificationKind::PrimitiveWrapper),
        ui_override_detail: None,
        ui_override_list_cell: None,
        ui_override_form: None,
        ui_override_inline: None,
        collection: Default::default(),
        type_expr: None,
        logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling(pg_type, rust_type),
        stores_key: false,
        open_end: false,
    };
    props.push(make("code", "String", "TEXT", true));
    props.push(make("display_name", "String", "TEXT", true));
    props.push(make("sort_order", "i32", "INTEGER", false));
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PropertyNode {
    pub name: String,
    pub prop_type: String,
    pub description: Option<String>,
    pub format: Option<String>,
    pub is_required: bool,
    pub is_nullable: bool,
    /// `true` for a class identity feature (the pherolang `id` modifier).
    /// Identity columns are never FKs — FK resolution must not match them
    /// by column-name convention. Serde-defaulted for backward compat.
    #[serde(default)]
    pub is_id: bool,
    pub is_array: bool,
    /// Array item-count bounds (JSON `minItems`/`maxItems`; Rosetta
    /// `(min..max)` when the attribute is an array). `None` = absent or
    /// unbounded. Serde-defaulted for backward compat — resolves
    /// gap-analysis defect #2 (issue #261).
    #[serde(default)]
    pub min_items: Option<u32>,
    #[serde(default)]
    pub max_items: Option<u32>,
    pub pattern: Option<String>,
    #[serde(default)]
    pub min_length: Option<u64>,
    #[serde(default)]
    pub max_length: Option<u64>,
    #[serde(default)]
    pub minimum: Option<rust_decimal::Decimal>,
    #[serde(default)]
    pub maximum: Option<rust_decimal::Decimal>,
    /// The `.mox` `example` values, in declaration order (strings, numbers,
    /// or an enum literal's name). Known-valid sample values: the hurl
    /// contract fixtures prefer them over generated ones (issue #1043).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<serde_json::Value>,
    pub render_strategy: String,
    pub ref_target: Option<String>,
    pub classification: Option<String>,

    // NEW: typed projection fields — optional for backward compat
    /// Pre-computed cross-layer projection. When Some, generators should read
    /// types from here instead of the string fields above.
    #[serde(default)]
    pub projection: Option<DddFieldProjection>,
    /// Typed classification kind. When Some, replaces render_strategy string matching.
    #[serde(default)]
    pub classification_kind: Option<RefClassificationKind>,
    /// Composable abstract type expression (issue #277). When Some, target
    /// types can be lowered structurally instead of matched from strings.
    /// Serde-defaulted for backward compat with pre-#277 payloads.
    #[serde(default)]
    pub type_expr: Option<TypeExpr>,
    /// The target-neutral type of this property (issue #1010, ADR 0001 D5),
    /// built at ingest from neutral inputs — never from a target spelling.
    /// Lowered to Postgres, Rust or any other target by that target's
    /// realisation. `type_expr` above keeps its pre-#1010 behaviour until
    /// generators move onto `logical_type`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_type: Option<TypeExpr>,
    /// Issue #1010: this reference is persisted as a key column on its
    /// owner, named `<name>_id` in every target. The `.mox` path decides
    /// that at ingest; the JSON Schema and rosetta paths leave key columns
    /// to generation time.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stores_key: bool,
    /// Issue #1055: a range-wrapper property whose upper bound may be left
    /// open (`[range_wrappers.X] open_end = true` in `classifier.toml`). The
    /// UI's date-range field then accepts an empty end. Only the JSON Schema
    /// path classifies range wrappers; `.mox` and rosetta leave it `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open_end: bool,

    // UI override fields — populated during ingestion from ui-overrides.toml
    /// UI override component for 'detail' render context (from ui-overrides.toml).
    #[serde(default)]
    pub ui_override_detail: Option<String>,
    /// UI override component for 'list-cell' render context.
    #[serde(default)]
    pub ui_override_list_cell: Option<String>,
    /// UI override component for 'form' render context.
    #[serde(default)]
    pub ui_override_form: Option<String>,
    /// UI override component for 'inline' render context.
    #[serde(default)]
    pub ui_override_inline: Option<String>,
    /// The collection kind of a many-valued property (issue #664, upstream
    /// DD6): an ordered list (the default), an ordered distinct list
    /// (`T[] { unique }`), or an unordered distinct set (`T[] { set }`).
    /// Serde-defaulted and omitted for a list, so pre-#664 payloads and
    /// list-only graphs are unchanged.
    #[serde(default, skip_serializing_if = "CollectionKind::is_list")]
    pub collection: CollectionKind,
}

/// The collection kind of a many-valued property (issue #664).
///
/// Mirrors the upstream contract (pherolang `docs/LANGUAGE.md`,
/// "Collections"): a **list** keeps insertion order and duplicates; a
/// **unique list** keeps insertion order and rejects duplicates; a **set** is
/// unordered and duplicate-free — equality is order-insensitive and it
/// serializes in element order (`std::collections::BTreeSet`). Every plane
/// reads this one field; `List` changes nothing anywhere.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionKind {
    /// Ordered, duplicates allowed (`T[]`).
    #[default]
    List,
    /// Ordered, pairwise distinct (`T[] { unique }`).
    UniqueList,
    /// Unordered, pairwise distinct (`T[] { set }`).
    Set,
}

impl CollectionKind {
    /// `true` for the default ordered list.
    pub fn is_list(&self) -> bool {
        matches!(self, Self::List)
    }

    /// `true` for an unordered set (`BTreeSet` in Rust).
    pub fn is_set(&self) -> bool {
        matches!(self, Self::Set)
    }

    /// `true` when elements must be pairwise distinct (unique list or set).
    pub fn is_distinct(&self) -> bool {
        !self.is_list()
    }

    /// The persisted tag (`None` for a list — the Grafeo prop is written only
    /// for a non-default kind).
    pub fn as_tag(&self) -> Option<&'static str> {
        match self {
            Self::List => None,
            Self::UniqueList => Some("unique_list"),
            Self::Set => Some("set"),
        }
    }

    /// Parse a persisted tag; anything unknown or absent is a list.
    pub fn from_tag(tag: Option<&str>) -> Self {
        match tag {
            Some("unique_list") => Self::UniqueList,
            Some("set") => Self::Set,
            _ => Self::List,
        }
    }
}

impl PropertyNode {
    /// The property's realised (Postgres column type, Rust field type,
    /// SeaORM type) — computed from the neutral `logical_type` and
    /// `stores_key` by `codegraph-targets` (issue #1010, M3a). A reference
    /// whose logical type carries no kind takes the property's effective
    /// classification kind. A property without a realisable logical type
    /// spells as empty strings.
    pub fn type_spelling(&self) -> (String, String, String) {
        let Some(ty) = self.storage_type() else {
            return Default::default();
        };
        let name = codegraph_targets::NameTokens::from_identifier(&self.name);
        codegraph_targets::property::realise(&name, &ty, self.stores_key)
            .map(|s| (s.pg_column_type, s.rust_field_type, s.sea_orm_type))
            .unwrap_or_default()
    }

    /// The property's logical type with any kind-less reference taking the
    /// property's effective classification kind: the type its storage is
    /// realised from.
    pub fn storage_type(&self) -> Option<TypeExpr> {
        let mut ty = self.logical_type.clone()?;
        if let Some(kind) = self.effective_kind() {
            fill_ref_kind(&mut ty, kind);
        }
        Some(ty)
    }

    /// The property's neutral name tokens.
    fn name_tokens(&self) -> codegraph_targets::NameTokens {
        codegraph_targets::NameTokens::from_identifier(&self.name)
    }

    /// The Postgres column name, realised from the property's name and
    /// `stores_key` (issue #1010, M3b).
    pub fn pg_column_name(&self) -> String {
        codegraph_targets::Postgres.column_name(&self.name_tokens(), self.stores_key)
    }

    /// The Rust field name, realised from the property's name, type and
    /// `stores_key` (issue #1010, M3b).
    pub fn rust_field_name(&self) -> String {
        let untyped = TypeExpr::Record { fields: vec![] };
        let ty = self.logical_type.as_ref().unwrap_or(&untyped);
        codegraph_targets::Rust.field_name(&self.name_tokens(), ty, self.stores_key)
    }

    /// The Postgres column type (see [`PropertyNode::type_spelling`]).
    pub fn pg_column_type(&self) -> String {
        self.type_spelling().0
    }

    /// The Rust field type (see [`PropertyNode::type_spelling`]).
    pub fn rust_field_type(&self) -> String {
        self.type_spelling().1
    }

    /// The SeaORM column type (see [`PropertyNode::type_spelling`]).
    pub fn sea_orm_type(&self) -> String {
        self.type_spelling().2
    }

    /// Returns the typed classification kind, falling back to parsing the
    /// `classification` string, then `render_strategy` string if neither
    /// typed field has been populated yet.
    pub fn effective_kind(&self) -> Option<RefClassificationKind> {
        // Priority 1: typed field
        if let Some(ref kind) = self.classification_kind {
            return Some(kind.clone());
        }
        // Priority 2: classification string
        if let Some(ref cls) = self.classification
            && let Some(kind) = parse_classification_str(cls)
        {
            return Some(kind);
        }
        // Priority 3: render_strategy string (fallback for legacy ingestion)
        parse_classification_str(&self.render_strategy)
    }

    /// Returns the composable type expression, mirroring `effective_kind()`:
    /// typed field first, then the projection-derived expression, then `None`
    /// (generators keep working from the legacy frozen strings).
    pub fn effective_type_expr(&self) -> Option<TypeExpr> {
        // Priority 1: populated type expression
        if let Some(ref expr) = self.type_expr {
            return Some(expr.clone());
        }
        // Priority 2: derived from the pre-computed projection
        if let Some(ref projection) = self.projection
            && let Some(expr) = TypeExpr::from_projection(projection)
        {
            return Some(expr);
        }
        None
    }
}

fn parse_classification_str(s: &str) -> Option<RefClassificationKind> {
    match s {
        "primitive_wrapper" => Some(RefClassificationKind::PrimitiveWrapper),
        "array_wrapper" => Some(RefClassificationKind::ArrayWrapper),
        "range_wrapper" => Some(RefClassificationKind::RangeWrapper),
        "codelist_reference" | "codelist" => Some(RefClassificationKind::CodelistReference),
        "codelist_check" => Some(RefClassificationKind::CodelistCheck),
        "inline_enum" => Some(RefClassificationKind::InlineEnum),
        "entity_reference" => Some(RefClassificationKind::EntityReference),
        "value_object" | "child_table" => Some(RefClassificationKind::ValueObject),
        "composite_wrapper" => Some(RefClassificationKind::CompositeWrapper),
        "structured_wrapper" => Some(RefClassificationKind::StructuredWrapper),
        "media_wrapper" => Some(RefClassificationKind::MediaWrapper),
        _ => None,
    }
}

/// Normalize a raw [`PropertyNode::ref_target`] into a candidate schema
/// title for title-based resolution (derived child schemas, issue #312).
///
/// Ref targets are stored verbatim from their producing source: the mox
/// bridge stores the bare target class name (== schema title), while the
/// JSON path stores the raw `$ref` string (`"common/json/Foo.json#"`,
/// `"#/definitions/Bar"`, a URL…). Both spellings must reduce to the same
/// candidate so graph engines (which resolve through `ItemsOf`/edges) and
/// edge-less stores (which match on `ref_target`) agree.
pub fn ref_target_candidate_title(ref_target: &str) -> &str {
    let mut candidate = ref_target;
    if let Some(pos) = candidate.rfind('/') {
        candidate = &candidate[pos + 1..];
    }
    let candidate = candidate.strip_suffix('#').unwrap_or(candidate);
    candidate.strip_suffix(".json").unwrap_or(candidate)
}

/// Give a kind-less reference (directly or as a list / optional element)
/// the property's classification kind.
fn fill_ref_kind(ty: &mut TypeExpr, new_kind: RefClassificationKind) {
    match ty {
        TypeExpr::Ref { kind, .. } if kind.is_none() => *kind = Some(new_kind),
        TypeExpr::List(inner) | TypeExpr::Optional(inner) => fill_ref_kind(inner, new_kind),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_property() -> PropertyNode {
        PropertyNode {
            name: "test".into(),
            prop_type: "string".into(),
            description: None,
            format: None,
            is_required: false,
            is_nullable: false,
            is_id: false,
            is_array: false,
            min_items: None,
            max_items: None,
            pattern: None,
            min_length: None,
            max_length: None,
            minimum: None,
            maximum: None,
            examples: vec![],
            render_strategy: "flat".into(),
            ref_target: None,
            classification: None,
            projection: None,
            classification_kind: None,
            ui_override_detail: None,
            ui_override_list_cell: None,
            ui_override_form: None,
            ui_override_inline: None,
            collection: Default::default(),
            type_expr: None,
            logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling(
                "TEXT", "String",
            ),
            stores_key: false,
            open_end: false,
        }
    }

    #[test]
    fn effective_kind_prefers_typed_field() {
        let mut prop = base_property();
        prop.classification = Some("value_object".into());
        prop.classification_kind = Some(RefClassificationKind::EntityReference);
        // typed field takes priority over string
        assert_eq!(
            prop.effective_kind(),
            Some(RefClassificationKind::EntityReference)
        );
    }

    #[test]
    fn effective_kind_falls_back_to_classification_string() {
        let cases = vec![
            ("primitive_wrapper", RefClassificationKind::PrimitiveWrapper),
            ("array_wrapper", RefClassificationKind::ArrayWrapper),
            ("range_wrapper", RefClassificationKind::RangeWrapper),
            ("codelist", RefClassificationKind::CodelistReference),
            (
                "codelist_reference",
                RefClassificationKind::CodelistReference,
            ),
            ("codelist_check", RefClassificationKind::CodelistCheck),
            ("inline_enum", RefClassificationKind::InlineEnum),
            ("entity_reference", RefClassificationKind::EntityReference),
            ("value_object", RefClassificationKind::ValueObject),
            ("composite_wrapper", RefClassificationKind::CompositeWrapper),
        ];

        for (input, expected) in cases {
            let mut prop = base_property();
            prop.classification = Some(input.into());
            assert_eq!(
                prop.effective_kind(),
                Some(expected),
                "failed for classification string: {input}"
            );
        }
    }

    #[test]
    fn effective_kind_returns_none_when_both_absent() {
        let prop = base_property();
        assert_eq!(prop.effective_kind(), None);
    }

    #[test]
    fn effective_kind_returns_none_for_unknown_string() {
        let mut prop = base_property();
        prop.classification = Some("unknown_thing".into());
        assert_eq!(prop.effective_kind(), None);
    }

    #[test]
    fn effective_kind_falls_back_to_render_strategy() {
        let mut prop = base_property();
        prop.render_strategy = "codelist".into();
        // classification is None, render_strategy has the classification string
        assert_eq!(
            prop.effective_kind(),
            Some(RefClassificationKind::CodelistReference),
        );
    }

    #[test]
    fn effective_kind_prefers_classification_kind_over_render_strategy() {
        let mut prop = base_property();
        prop.render_strategy = "codelist".into();
        prop.classification_kind = Some(RefClassificationKind::PrimitiveWrapper);
        // typed field takes priority over render_strategy string
        assert_eq!(
            prop.effective_kind(),
            Some(RefClassificationKind::PrimitiveWrapper),
        );
    }

    #[test]
    fn property_node_has_validation_fields() {
        let mut prop = base_property();
        prop.min_length = Some(1);
        prop.max_length = Some(255);
        prop.minimum = Some(rust_decimal::Decimal::ZERO);
        prop.maximum = Some(rust_decimal::Decimal::new(999, 0));
        assert_eq!(prop.min_length, Some(1));
        assert_eq!(prop.max_length, Some(255));
        assert_eq!(prop.minimum, Some(rust_decimal::Decimal::ZERO));
        assert_eq!(prop.maximum, Some(rust_decimal::Decimal::new(999, 0)));
    }

    #[test]
    fn effective_kind_render_strategy_all_variants() {
        let cases = vec![
            ("primitive_wrapper", RefClassificationKind::PrimitiveWrapper),
            ("entity_reference", RefClassificationKind::EntityReference),
            ("value_object", RefClassificationKind::ValueObject),
            ("composite_wrapper", RefClassificationKind::CompositeWrapper),
            ("inline_enum", RefClassificationKind::InlineEnum),
        ];
        for (strategy, expected) in cases {
            let mut prop = base_property();
            prop.render_strategy = strategy.into();
            assert_eq!(
                prop.effective_kind(),
                Some(expected),
                "failed for render_strategy: {strategy}"
            );
        }
    }

    #[test]
    fn effective_kind_parses_structured_wrapper() {
        let mut prop = base_property();
        prop.classification = Some("structured_wrapper".into());
        assert_eq!(
            prop.effective_kind(),
            Some(RefClassificationKind::StructuredWrapper)
        );
    }

    #[test]
    fn ref_target_candidate_reduces_to_schema_title() {
        // mox bridge: bare class name == title
        assert_eq!(ref_target_candidate_title("TodoItemType"), "TodoItemType");
        // JSON path: file-relative $ref with fragment marker
        assert_eq!(
            ref_target_candidate_title("common/json/TodoItemType.json#"),
            "TodoItemType"
        );
        // JSON path: inline definition fragment
        assert_eq!(
            ref_target_candidate_title("#/definitions/PersonName"),
            "PersonName"
        );
        // URL form
        assert_eq!(
            ref_target_candidate_title("https://example.org/schemas/TodoItemType.json#"),
            "TodoItemType"
        );
    }
}
