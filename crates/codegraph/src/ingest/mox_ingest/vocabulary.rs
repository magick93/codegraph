//! Vocabularies as codelists (issue #1047).
//!
//! A `.mox` vocabulary is a closed set of keys vendored from an external
//! authority, so a feature typed with one is stored as a codelist reference,
//! like an enum. The compiler refuses a vocabulary whose snapshot is missing
//! or has no entries, so every vocabulary that arrives here has values.

use codegraph_core::types::EnumValue;
use codegraph_generate::codelist::rust_enum::sanitize_variant_name;
use phero_ir::{DefaultValue, Model, VocabularyDef, VocabularyEntry};
use std::collections::BTreeMap;

/// The facets that name an entry for people, in order of preference.
const DISPLAY_FACETS: [&str; 2] = ["name", "label"];

/// One codelist value per vendored entry, in snapshot order.
pub(super) fn codelist_values(vocabulary: &VocabularyDef) -> impl Iterator<Item = EnumValue> + '_ {
    vocabulary
        .entries
        .iter()
        .zip(0i32..)
        .map(|(entry, sort_order)| EnumValue {
            value: entry.key.clone(),
            display_name: Some(display_name(entry)),
            sort_order,
        })
}

fn display_name(entry: &VocabularyEntry) -> String {
    DISPLAY_FACETS
        .iter()
        .find_map(|facet| match entry.facets.get(*facet) {
            Some(DefaultValue::String(name)) => Some(name.clone()),
            _ => None,
        })
        .unwrap_or_else(|| entry.key.clone())
}

/// Vocabulary keys that name the same Rust enum variant (`Pa` and `PA`), one
/// message per clash. The generated enum would not compile.
pub(crate) fn variant_clashes(model: &Model) -> Vec<String> {
    let mut clashes = Vec::new();
    for package in &model.packages {
        for vocabulary in &package.vocabularies {
            let mut variants: BTreeMap<String, Vec<&str>> = BTreeMap::new();
            for entry in &vocabulary.entries {
                variants
                    .entry(sanitize_variant_name(&entry.key))
                    .or_default()
                    .push(&entry.key);
            }
            for (variant, keys) in variants.into_iter().filter(|(_, keys)| keys.len() > 1) {
                clashes.push(format!(
                    "vocabulary `{}.{}`: the keys {} all become the Rust enum variant \
                     `{variant}`; keep one of them in the snapshot",
                    package.name,
                    vocabulary.name,
                    keys.iter()
                        .map(|key| format!("{key:?}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
        }
    }
    clashes
}
