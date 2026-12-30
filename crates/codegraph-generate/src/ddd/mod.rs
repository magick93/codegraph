pub mod aggregate;
pub mod body_lower;
pub mod body_params;
pub mod boundary_derive;
pub mod boundary_map;
pub mod command;
pub mod cornucopia_repo;
mod cornucopia_repo_aggregate;
mod cornucopia_repo_batch;
mod cornucopia_repo_contained;
mod cornucopia_repo_gather;
mod cornucopia_repo_hydrate;
pub mod cornucopia_repo_include;
mod cornucopia_repo_lifecycle_ops;
mod cornucopia_repo_lineage;
mod cornucopia_repo_list;
mod cornucopia_repo_sql;
pub mod decisions;
pub(crate) mod decisions_typed;
pub mod design;
pub mod dto;
pub mod dto_boundaries;
mod dto_fields;
pub(crate) use dto_fields::array_ref_carries_dto_field;
pub mod errors;
pub mod event;
pub mod functions;
pub mod functions_api;
pub mod functions_sql;
pub mod invariants;
pub mod kernel_probe;
pub mod loaders;
pub mod machine_field;
pub mod mox_ops;
pub mod query;
pub mod regulatory_report;
pub mod repository;
pub mod repository_emitter;
pub mod repository_query;
pub mod repository_sql;
mod repository_sql_check_text;
pub mod rules;
pub mod service_ops;
pub mod signature;
pub mod update_patch;
pub mod validations;

#[cfg(test)]
mod design_generation_tests;

#[cfg(test)]
mod refers_junction_tests;

#[cfg(test)]
mod repository_error_type_tests;
