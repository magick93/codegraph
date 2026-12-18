mod api_key_authz;
pub(crate) mod capabilities;
mod identity;
mod plan;
mod resolve;
mod types;

pub use api_key_authz::{ApiKeyAuthz, ApiKeyMode};
pub use capabilities::{
    CapabilityRegistry, GeneratorCapability, GeneratorKind, GeneratorTarget, RETIRED_GENERATORS,
    retired_generator_reason,
};
pub use identity::{IdentityProvider, IdentityTenancy, TenancyProvider};
pub use plan::BuildPlan;
pub use resolve::{
    IfmlFrameworkTarget, ProfileDef, ProfileIfmlConfig, ProfileMeta, ProfileScripts,
    ProfileSection, ProfileVariant, ProfilesConfig, ResolvedProfile, ResolvedSection,
    load_and_resolve_profile,
};
pub use types::{
    CaseWorkflowsRuntime, DependencyStrategy, DeploymentTopology, PersistenceProvider,
};

#[cfg(test)]
pub(crate) use resolve::resolve_profile;

#[cfg(test)]
use crate::error::Result;
#[cfg(test)]
use std::path::Path;

#[cfg(test)]
include!("tests.rs");
