//! The modeled CLI surface (issue #992, epic #578): IFML `command`
//! declarations, read from the ingested [`IfmlManifest`], resolved onto the
//! generated REST API.
//!
//! The pieces, in the order a generator uses them:
//!
//! - [`plan`]: [`CliCommandPlan::from_manifest`] rebuilds the command tree
//!   from `commands[].path` and attaches each command's `run` edge.
//! - [`types`]: maps a command input's `type_ref` onto a clap value type.
//! - [`facts`]: gathers, from the graph, the routes the API generators
//!   actually emit for each entity (service operations, mox operations,
//!   HTTP-exposed functions), so the resolver never re-derives a route.
//! - [`resolve`]: [`resolve_command_endpoint`] binds one command to one
//!   route and its parameters, or explains why it cannot.
//! - [`emit`] + [`generator`]: the `cli_commands` generator renders the
//!   resolved plan into the generated CLI (issue #995).
//! - [`docs`]: reference docs, help and shell completions rendered from the
//!   same plan (issue #735).
//!
//! Every failure is a [`CommandRejection`] naming the command path, the
//! action, the entity and what was tried. A generator collects all of them
//! and fails once; there is no CRUD-verb fallback and no silent skip.
//!
//! [`IfmlManifest`]: phero_ir::ifml_manifest::IfmlManifest

pub mod docs;
pub mod emit;
pub mod facts;
pub mod generator;
pub mod plan;
pub mod rejection;
pub mod resolve;
pub mod types;

pub use emit::ModeledRoot;
pub use facts::{ApiCatalog, EntityFacts, OpAddress, OpFacts, OpInput, OpKind, OpMethod};
pub use plan::{CliCommandNode, CliCommandPlan, RunEdge};
pub use rejection::{CommandRejection, RejectionReason};
pub use resolve::{
    BodyField, InputSource, ResolvedCall, check_collisions, resolve_command_endpoint, resolve_plan,
};
pub use types::{CliValueType, TypeUniverse};

#[cfg(test)]
mod tests;
