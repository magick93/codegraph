//! The realisations are the single producer of a property's legacy
//! Postgres / Rust / SeaORM spellings (issue #1010, M2.1).
//!
//! Every ingest path computes the target-neutral `logical_type` first. Just
//! before a property is written to the graph, its legacy column type, Rust
//! field type, SeaORM type, column name and Rust field name are realised
//! from that neutral data by `codegraph-targets`, so the three paths can no
//! longer drift apart and the neutral data is provably sufficient.
//!
//! References keep the spellings their ingest path computed: a reference's
//! stored types depend on reclassification (entity vs value object) and on
//! the stored-key projection, which later M2 areas move onto realisations.

use codegraph_core::types::PropertyNode;
use codegraph_targets::{Conventions, NameTokens, Postgres, Rust, SeaOrm, TargetRealization};
use codegraph_type_contracts::TypeExpr;

/// Realise `prop`'s legacy spellings from its `logical_type` under the
/// ingest path's stored-spelling `conventions`. A property without a
/// logical type is returned unchanged.
pub(crate) fn realised(mut prop: PropertyNode, conventions: Conventions) -> PropertyNode {
    let Some(logical) = prop.logical_type.as_ref() else {
        return prop;
    };
    let name = NameTokens::from_identifier(&prop.name);
    prop.pg_column_name = Postgres.column_name(&name, logical, conventions);
    prop.rust_field_name = Rust.field_name(&name, logical, conventions);

    let element = match logical {
        TypeExpr::List(inner) => inner.as_ref(),
        other => other,
    };
    if matches!(
        element,
        TypeExpr::Scalar(_) | TypeExpr::Range(_) | TypeExpr::Codelist { .. }
    ) {
        let types = (
            Postgres.column_ddl(logical),
            Rust.field_type(logical),
            SeaOrm.map_type(logical),
        );
        if let (Ok(pg), Ok(rust), Ok(sea)) = types {
            prop.pg_column_type = pg;
            prop.rust_field_type = rust;
            prop.sea_orm_type = sea;
        }
    }
    prop
}
