mod aggregate;
mod child;
mod context;
mod crud;
#[cfg(test)]
mod crud_golden_tests;
mod dto;
mod emitter;
mod finders;
mod helpers;
mod include_fields;
mod include_soft_delete;
mod junction;
mod lifecycle_ops;
mod lineage;
mod query_search;
#[cfg(test)]
mod tests;
mod tree;
mod types;

pub(crate) use child::flatten_child_tables;
pub(crate) use dto::{emit_child_field_population, emit_entity_to_dto_field};
pub use emitter::RepositoryImplEmitter;
pub(crate) use emitter::sort_columns_for_tree;
pub(crate) use finders::{FinderBinding, finder_columns, finder_param_binds_as_text};
#[cfg(test)]
pub(crate) use include_fields::IncludeTarget;
pub(crate) use include_soft_delete::include_soft_delete_marker;
pub use types::{
    ChildColumn, ChildTableInfo, ContainedAddMethod, DEDUPE_ORDERED, DtoValueKind, EntityTree,
    JunctionTableInfo, Lineage, LineageRoot, TreeColumn, TreeIncludeResolved, UxSortColumn,
};
