//! Project initialization: `codegraph init` / `doctor` / `add domain`.

pub mod commands;
pub mod context;
pub mod doctor;
pub mod dto_boundaries_check;
pub mod model_starter;
pub mod retired_generators;
pub mod rosetta_model;
pub mod support_matrix;
pub mod ui_packages;
pub mod wrapper_drift;

pub use context::{DomainSeed, ProjectFeatures, ProjectTemplateContext};
