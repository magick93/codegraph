//! The SeaORM repository's one-statement reads (issue #1091 slice 4): the
//! same generated statement functions the cornucopia adapter calls, decoded
//! and hydrated by the same emitter
//! (`ddd::cornucopia_repo_aggregate`, [`Plane::SeaOrm`]).

use crate::code_writer::CodeWriter;
use crate::db::statement_fns::FunctionNames;
use crate::ddd::cornucopia_repo_aggregate::{
    Plane, emit_adapter_bulk_create_aggregate, emit_adapter_create_aggregate,
    emit_adapter_delete_aggregate, emit_adapter_find_aggregate, emit_adapter_find_aggregate_scoped,
    emit_adapter_list_aggregate, emit_adapter_search_aggregate, emit_adapter_update_aggregate,
    emit_aggregate_struct, emit_list_aggregate_struct, emit_scoped_aggregate_struct,
    emit_seaorm_row_structs, emit_search_aggregate_struct,
};

use super::EntityTree;

/// The trait methods inside the impl block, one per served function.
pub(super) fn emit_methods(
    tree: &EntityTree,
    names: &FunctionNames,
    ux_sort: bool,
    code: &mut CodeWriter,
) {
    let plane = Plane::SeaOrm(names);
    if names.get.is_some() {
        emit_adapter_find_aggregate(plane, tree, code);
    }
    if names.get_scoped.is_some() {
        emit_adapter_find_aggregate_scoped(plane, tree, code);
    }
    if names.list.is_some() {
        emit_adapter_list_aggregate(plane, tree, code, ux_sort);
    }
    if names.search.is_some() {
        emit_adapter_search_aggregate(plane, tree, code);
    }
    if names.update.is_some() {
        emit_adapter_update_aggregate(plane, tree, code);
    }
    if names.create.is_some() {
        emit_adapter_create_aggregate(plane, tree, code);
    }
    if names.bulk_create.is_some() {
        emit_adapter_bulk_create_aggregate(plane, tree, code);
    }
    if names.delete.is_some() {
        emit_adapter_delete_aggregate(plane, tree, code);
    }
}

/// The decoded result structs and their row structs, after the impl block.
pub(super) fn emit_structs(tree: &EntityTree, names: &FunctionNames, code: &mut CodeWriter) {
    if *names == FunctionNames::default() {
        return;
    }
    let plane = Plane::SeaOrm(names);
    if names.update.is_some() {
        crate::ddd::update_patch::emit_update_patch(tree, code);
    }
    if names.create.is_some() {
        crate::ddd::update_patch::emit_create_body(tree, code);
    }
    if names.get.is_some() {
        emit_aggregate_struct(plane, tree, code);
    }
    if names.get_scoped.is_some() {
        emit_scoped_aggregate_struct(plane, tree, code);
    }
    if names.list.is_some() {
        emit_list_aggregate_struct(plane, tree, code);
    }
    if names.search.is_some() {
        emit_search_aggregate_struct(plane, tree, code);
    }
    emit_seaorm_row_structs(tree, code);
}
