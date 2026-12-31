//! The sole-identity column (issues #522 + #821).
//!
//! A class with exactly ONE `id` feature keeps that feature as its own
//! column (datatype forced to `UUID` at ingest). The generated surrogate
//! `id UUID` stays the primary key and the target of every FK; the feature
//! is a business identity, so the DDL makes it UNIQUE (per tenant on
//! tenant-scoped tables). Multiple `id` features are a composite natural
//! key and get no constraint.
//!
//! This is the ONE derivation of "which column is the sole identity": the
//! DDL index and the run-path `sole_identity_fk_collision` WARN both read
//! it, so they cannot disagree about the column.

use codegraph_core::types::PropertyNode;
use codegraph_type_contracts::RefClassificationKind;

/// The column of a class's sole `id` feature, or `None` when the class has
/// zero or several `id` features, or when the feature IS the surrogate `id`
/// column (already unique as the primary key).
pub fn sole_identity_column(props: &[PropertyNode]) -> Option<String> {
    let mut ids = props.iter().filter(|p| p.is_id);
    let sole = ids.next()?;
    if ids.next().is_some() {
        return None;
    }
    let column = sole.pg_column_name();
    (column != "id").then_some(column)
}

/// The record's own business id: the sole `id` feature as a UUID, unless it
/// names another record. It finds one record per tenant, so the list endpoint
/// always filters on it and the CLI takes it beside `id` (issue #1161).
pub fn business_id_property(props: &[PropertyNode]) -> Option<&PropertyNode> {
    let column = sole_identity_column(props)?;
    props
        .iter()
        .find(|p| p.is_id && p.pg_column_name() == column)
        .filter(|p| p.effective_kind() != Some(RefClassificationKind::EntityReference))
        .filter(|p| !p.is_array && p.rust_field_type().ends_with("Uuid"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prop(name: &str, is_id: bool) -> PropertyNode {
        PropertyNode {
            name: name.into(),
            prop_type: "string".into(),
            description: None,
            format: None,
            is_required: true,
            is_nullable: false,
            is_id,
            type_expr: None,
            logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling(
                "UUID",
                "uuid::Uuid",
            ),
            stores_key: false,
            open_end: false,
            is_array: false,
            min_items: None,
            max_items: None,
            pattern: None,
            min_length: None,
            max_length: None,
            minimum: None,
            maximum: None,
            examples: vec![],
            render_strategy: "scalar".into(),
            ref_target: None,
            classification: None,
            projection: None,
            classification_kind: None,
            ui_override_detail: None,
            ui_override_list_cell: None,
            ui_override_form: None,
            ui_override_inline: None,
            collection: Default::default(),
        }
    }

    #[test]
    fn no_id_feature_has_no_identity_column() {
        assert_eq!(sole_identity_column(&[prop("title", false)]), None);
    }

    #[test]
    fn one_id_feature_is_the_identity_column() {
        let props = [prop("title", false), prop("workerId", true)];
        assert_eq!(sole_identity_column(&props).as_deref(), Some("worker_id"));
    }

    #[test]
    fn composite_keys_have_no_sole_identity_column() {
        let props = [prop("a", true), prop("b", true)];
        assert_eq!(sole_identity_column(&props), None);
    }

    #[test]
    fn a_feature_named_id_is_the_primary_key_already() {
        assert_eq!(sole_identity_column(&[prop("id", true)]), None);
    }

    #[test]
    fn a_business_id_is_a_uuid_of_the_records_own() {
        let mut own = prop("workerId", true);
        assert_eq!(business_id_property(&[own.clone()]), Some(&own));
        own.classification_kind = Some(RefClassificationKind::EntityReference);
        assert_eq!(business_id_property(&[own]), None, "another record's id");
        let mut text = prop("code", true);
        text.logical_type =
            codegraph_type_contracts::TypeExpr::from_legacy_spelling("TEXT", "String");
        assert_eq!(business_id_property(&[text]), None);
    }
}
