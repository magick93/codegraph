//! The realisations are the single producer of a property's legacy
//! Postgres / Rust / SeaORM spellings (issue #1010, M2.1–M2.2).
//!
//! Every ingest path computes the target-neutral `logical_type` first. Just
//! before a property is written to the graph, its legacy column type and
//! name, Rust field type and name, and SeaORM type are realised from that
//! neutral data by `codegraph_targets::property::realise`, so the ingest
//! paths can no longer drift apart and the neutral data is provably
//! sufficient.

use codegraph_core::types::PropertyNode;
use codegraph_targets::{Conventions, NameTokens};

/// Realise `prop`'s legacy spellings from its `logical_type` under the
/// ingest path's stored-spelling `conventions`. A property without a
/// logical type, or of a type the realisations do not cover yet, keeps the
/// spelling its ingest path computed.
pub(crate) fn realised(mut prop: PropertyNode, conventions: Conventions) -> PropertyNode {
    let Some(logical) = prop.logical_type.as_ref() else {
        return prop;
    };
    let name = NameTokens::from_identifier(&prop.name);
    if let Some(spelling) = codegraph_targets::property::realise(&name, logical, conventions) {
        debug_assert_path_parity(&prop, &spelling);
        prop.pg_column_name = spelling.pg_column_name;
        prop.pg_column_type = spelling.pg_column_type;
        prop.rust_field_name = spelling.rust_field_name;
        prop.rust_field_type = spelling.rust_field_type;
        prop.sea_orm_type = spelling.sea_orm_type;
    } else {
        prop.pg_column_name = codegraph_targets::Postgres.column_name(&name, logical, conventions);
        prop.rust_field_name = codegraph_targets::Rust.field_name(&name, logical, conventions);
    }
    prop
}

/// Parity gate (debug builds, so every test that ingests anything runs it):
/// the realised spelling must equal what the ingest path computed on its
/// own. The one intended difference is the SeaORM spelling of a scalar
/// array, which M2.1 converged on the JSON path's array spelling.
fn debug_assert_path_parity(prop: &PropertyNode, spelling: &codegraph_targets::PropertySpelling) {
    if !cfg!(debug_assertions) {
        return;
    }
    let converged_sea = prop.is_array && prop.render_strategy != "child_table";
    let path = (
        prop.pg_column_name.as_str(),
        prop.pg_column_type.as_str(),
        prop.rust_field_name.as_str(),
        prop.rust_field_type.as_str(),
        if converged_sea {
            spelling.sea_orm_type.as_str()
        } else {
            prop.sea_orm_type.as_str()
        },
    );
    let realised = (
        spelling.pg_column_name.as_str(),
        spelling.pg_column_type.as_str(),
        spelling.rust_field_name.as_str(),
        spelling.rust_field_type.as_str(),
        spelling.sea_orm_type.as_str(),
    );
    assert_eq!(
        path, realised,
        "issue #1010: property {:?} ({:?}) realises differently from its ingest path",
        prop.name, prop.logical_type
    );
}
