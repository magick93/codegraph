use std::fmt;

use crate::error::{Error, Result};

/// The persistence provider backend for code generation.
///
/// Selects which ORM/query framework generates entity models and repository
/// implementations. The DDL generator is provider-agnostic and always runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistenceProvider {
    #[default]
    SeaOrm,
    Cornucopia,
}

impl PersistenceProvider {
    pub fn from_config(s: &str) -> Self {
        match s {
            "cornucopia" => Self::Cornucopia,
            _ => Self::SeaOrm,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SeaOrm => "sea_orm",
            Self::Cornucopia => "cornucopia",
        }
    }
}

impl fmt::Display for PersistenceProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The deployment topology for the generated application.
///
/// Determines whether the generated backend is a single monolithic axum
/// server (today's default) or a set of Cloudflare Workers — one per
/// bounded-context domain — behind a gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentTopology {
    /// Today's single-crate axum server.
    #[default]
    Monolith,
    /// One Cloudflare Worker per domain + gateway.
    Workers,
}

impl DeploymentTopology {
    /// Parse from the profiles.toml `deployment_topology` feature value.
    ///
    /// Unknown values are a configuration error (unlike `PersistenceProvider`,
    /// which silently defaults) because a typo here would silently generate
    /// the wrong deployment shape.
    pub fn from_config(s: &str) -> Result<Self> {
        match s {
            "monolith" => Ok(Self::Monolith),
            "workers" => Ok(Self::Workers),
            other => Err(Error::Config(format!(
                "unknown deployment_topology \"{other}\" in profile features; \
                 expected \"monolith\" (default) or \"workers\""
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Monolith => "monolith",
            Self::Workers => "workers",
        }
    }
}

impl fmt::Display for DeploymentTopology {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The case runtime on the Cloudflare Workflows edge (issue #971): the
/// case plan compiled to native Workflow code, OR the cmmn-rs engine
/// interpreted inside a generic run loop (#917) — never both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseWorkflowsRuntime {
    /// Each case version compiles to a Workflow whose steps, waits and
    /// sleeps are the plan items; cmmn-rs stays the validator and oracle.
    #[default]
    Compiled,
    /// The #917 shell: cmmn-rs in wasm, one generic loop, full projection.
    Interpreted,
}

impl CaseWorkflowsRuntime {
    /// Parse the profiles.toml `case_workflows_runtime` feature value.
    pub fn from_config(s: &str) -> Result<Self> {
        match s {
            "compiled" => Ok(Self::Compiled),
            "interpreted" => Ok(Self::Interpreted),
            other => Err(Error::Config(format!(
                "unknown case_workflows_runtime \"{other}\" in profile features; \
                 expected \"compiled\" (default) or \"interpreted\""
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Compiled => "compiled",
            Self::Interpreted => "interpreted",
        }
    }
}

impl fmt::Display for CaseWorkflowsRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How the generated app's Cargo.toml references codegraph crates (issue #347).
///
/// `Rev` (default) pins `git = "…/magick93/codegraph.git"` + `rev` deps;
/// `Path` emits absolute `path` deps into the checkout that ran generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyStrategy {
    /// Git + rev pins (the historical contract).
    #[default]
    Rev,
    /// Absolute path deps into the generating checkout.
    Path,
}

impl DependencyStrategy {
    /// Parse from the profiles.toml `dependency_strategy` feature value.
    ///
    /// Unknown values are a configuration error (the `deployment_topology`
    /// precedent): a typo must not silently flip the emitted dependency
    /// shape. A non-string value is also a hard error.
    pub fn from_config(s: &str) -> Result<Self> {
        match s {
            "rev" => Ok(Self::Rev),
            "path" => Ok(Self::Path),
            other => Err(Error::Config(format!(
                "unknown dependency_strategy \"{other}\" in profile features; \
                 expected \"rev\" (default) or \"path\""
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rev => "rev",
            Self::Path => "path",
        }
    }
}

impl fmt::Display for DependencyStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
