//! The realisations are the single producer of a property's legacy
//! Postgres / Rust names (issue #1010, M2.1–M3a).
//!
//! Every ingest path computes the target-neutral `logical_type` first. Just
//! before a property is written to the graph, its legacy column and field
//! names are realised from that neutral data by
//! `codegraph_targets::property::realise`. Its types are not stored at all:
//! `PropertyNode::pg_column_type()` and friends realise them on demand.

use codegraph_core::types::PropertyNode;
use codegraph_targets::NameTokens;

/// Realise `prop`'s legacy column and field names from its name tokens,
/// `logical_type` and `stores_key`. Its types are no longer stored: the
/// `PropertyNode` accessors realise them on demand (M3a). A property without
/// a logical type keeps the names its ingest path computed.
pub(crate) fn realised(mut prop: PropertyNode) -> PropertyNode {
    let Some(logical) = prop.logical_type.as_ref() else {
        return prop;
    };
    let name = NameTokens::from_identifier(&prop.name);
    if let Some(spelling) = codegraph_targets::property::realise(&name, logical, prop.stores_key) {
        prop.pg_column_name = spelling.pg_column_name;
        prop.rust_field_name = spelling.rust_field_name;
    } else {
        prop.pg_column_name = codegraph_targets::Postgres.column_name(&name, prop.stores_key);
        prop.rust_field_name = codegraph_targets::Rust.field_name(&name, logical, prop.stores_key);
    }
    prop
}
