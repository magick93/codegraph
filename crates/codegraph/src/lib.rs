pub mod artifact;
pub mod classify;
pub mod doctor_cases;
pub mod doctor_child_ops;
pub mod doctor_dependencies;
pub mod doctor_events;
pub mod doctor_extras;
pub mod doctor_graph;
pub mod doctor_lifecycle;
pub mod driver;
pub mod error;
pub mod expr_json;
pub mod ifml_actor_import;
pub mod ifml_compile;
pub mod ifml_control_inference;
pub mod ifml_derive;
pub mod ifml_scaffold;
pub mod ingest;
pub mod init;
pub mod lsp;
pub mod migrate;
pub mod policy_sources;
pub mod rev;
pub mod validate;

/// Compatibility re-export: the generation engine now lives in the
/// `codegraph-generate` crate. `crate::generate::…` and
/// `codegraph::generate::…` paths resolve unchanged through this alias.
pub use codegraph_generate as generate;

/// Compatibility re-export: profile loading / BuildPlan now lives in the
/// `codegraph-generate` crate.
pub use codegraph_generate::profile;
