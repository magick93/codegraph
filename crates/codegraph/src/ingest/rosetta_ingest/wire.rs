//! The Rune wire shapes the rosetta ingest persists (pherolang RN19).
//!
//! Since pherolang ff6dd74 `phero_rune_model` carries no serde: the only
//! serializable form of a resolved model is the versioned wire root
//! `phero_ir::rune::RuneModel` (adjacently tagged `{"type","value"}`,
//! camelCase), produced by `phero_rune_resolve::wire`. Expressions convert
//! one at a time through [`phero_rune_resolve::wire::expr`]; the other
//! payloads (annotations, labels, rule and doc references) have no public
//! per-item converter, so they are read from the compilation's wire model.
//!
//! [`WireIndex`] pairs each model element with its wire twin: `to_wire`
//! renders the user files in compile order and every file's elements in
//! declaration order, one wire element per model element, so the pairing is
//! positional. The index keys on the model payload's address — every model
//! value the bridge holds is borrowed from the one `Resolution` the wire
//! model was rendered from.

use std::collections::HashMap;

use phero_ir::rune as w;
use phero_rune_model::{ModelFile, SemanticElement};

/// The persisted JSON of one expression: the wire `RuneExpr`.
pub(crate) fn expr_json(expr: &phero_rune_model::expr::Expr) -> String {
    serde_json::to_string(&phero_rune_resolve::wire::expr(expr)).unwrap_or_default()
}

/// The wire `RuneExpr` of one expression as a JSON value.
pub(crate) fn expr_value(expr: &phero_rune_model::expr::Expr) -> serde_json::Value {
    to_value(&phero_rune_resolve::wire::expr(expr))
}

/// Model element payload → its wire twin.
#[derive(Default)]
pub(crate) struct WireIndex<'w> {
    data: HashMap<usize, &'w w::Data>,
    functions: HashMap<usize, &'w w::Function>,
    schemas: HashMap<usize, &'w w::Schema>,
}

fn key<T>(value: &T) -> usize {
    std::ptr::from_ref(value) as usize
}

impl<'w> WireIndex<'w> {
    /// Pair `user_files` (the resolution's user files) with `model.files`.
    /// A file or element count that disagrees is an error: the pairing
    /// would be wrong, never silently partial.
    pub(crate) fn new(user_files: &[ModelFile], model: &'w w::RuneModel) -> Result<Self, String> {
        if user_files.len() != model.files.len() {
            return Err(format!(
                "the Rune wire model carries {} file(s) for {} resolved user file(s)",
                model.files.len(),
                user_files.len()
            ));
        }
        let mut index = WireIndex::default();
        for (file, wire) in user_files.iter().zip(&model.files) {
            if file.elements.len() != wire.elements.len() {
                return Err(format!(
                    "the Rune wire model of '{}' carries {} element(s) for {} resolved \
                     element(s)",
                    file.name,
                    wire.elements.len(),
                    file.elements.len()
                ));
            }
            for (element, wire) in file.elements.iter().zip(&wire.elements) {
                match (element, wire) {
                    (
                        SemanticElement::Data(data),
                        w::RuneElement::Data(wire) | w::RuneElement::Choice(wire),
                    ) => {
                        index.data.insert(key(data), wire);
                    }
                    (SemanticElement::Function(function), w::RuneElement::Function(wire)) => {
                        index.functions.insert(key(function), wire);
                    }
                    (SemanticElement::Schema(schema), w::RuneElement::Schema(wire)) => {
                        index.schemas.insert(key(schema), wire);
                    }
                    _ => {}
                }
            }
        }
        Ok(index)
    }

    pub(crate) fn data(&self, data: &phero_rune_model::Data) -> Option<&'w w::Data> {
        self.data.get(&key(data)).copied()
    }

    pub(crate) fn function(
        &self,
        function: &phero_rune_model::Function,
    ) -> Option<&'w w::Function> {
        self.functions.get(&key(function)).copied()
    }

    pub(crate) fn schema(&self, schema: &phero_rune_model::Schema) -> Option<&'w w::Schema> {
        self.schemas.get(&key(schema)).copied()
    }
}

/// A wire value as JSON (wire types always serialize).
pub(crate) fn to_value<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}
