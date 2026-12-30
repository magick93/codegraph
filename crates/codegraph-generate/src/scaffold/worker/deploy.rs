//! Worker names, and the wiring a `.deploy` model decides.

use codegraph_config::DomainConfig;
use codegraph_core::types::{DeployComponentNode, DeployConnectionNode, DeployModelGraph};

/// Conventional default worker name for a domain: `{app_name}-{domain}`.
pub fn default_worker_name(app_name: &str, domain: &str) -> String {
    format!("{app_name}-{domain}")
}

/// Conventional service-binding name for a domain: uppercase, hyphens as
/// underscores (matches the binding strings used in code and wrangler.toml).
pub fn worker_binding_name(domain: &str) -> String {
    domain.replace('-', "_").to_ascii_uppercase()
}

/// Resolved deployed worker name for `domain`: the explicit `worker_name`
/// from config, or the `{app_name}-{domain}` convention.
pub(crate) fn resolved_worker_name(app_name: &str, config: &DomainConfig, domain: &str) -> String {
    config
        .domains
        .get(domain)
        .map(|e| e.worker_name_or(&default_worker_name(app_name, domain)))
        .unwrap_or_else(|| default_worker_name(app_name, domain))
}

/// The Workers-relevant projection of the ingested `.deploy` model(s): the
/// application deployed through the first `cloudflareWorkers` profile,
/// reduced to its components and `connects` edges.
///
/// When a shape exists it — not `domains.toml` `depends_on` — decides the
/// topology wiring: a component named like a domain (kind `api`/`worker`)
/// represents that domain's worker and its outgoing `connects` edges become
/// the domain's service bindings, and a `gateway` component's edges decide
/// which domains the gateway binds. Without a shape (no deploy file, or no
/// CloudflareWorkers deployment in it) the scaffold keeps the purely
/// config-derived behavior.
#[derive(Debug, Clone)]
pub struct DeployShape {
    /// Components of the deployed application, in declaration order.
    pub components: Vec<DeployComponentNode>,
    /// `connects` edges of the deployed application, in declaration order.
    pub connections: Vec<DeployConnectionNode>,
}

impl DeployShape {
    /// Resolve the shape from the ingested models: the first model carrying
    /// a `cloudflareWorkers` profile, that profile's first deployment, and
    /// that deployment's application. Profile/deployment/application
    /// references are intra-file names, so all three resolve within the same
    /// model (models arrive in `source_path` order). `None` when no model
    /// completes the profile → deployment → application chain, which the
    /// scaffold treats exactly as "no deploy file".
    pub fn from_models(models: &[DeployModelGraph]) -> Option<Self> {
        models.iter().find_map(|model| {
            let profile = model
                .profiles
                .iter()
                .find(|p| p.target == "cloudflareWorkers")?;
            let deployment = model
                .deployments
                .iter()
                .find(|d| d.profile == profile.name)?;
            let application = model
                .applications
                .iter()
                .find(|a| a.name == deployment.application)?;
            Some(Self {
                components: application.components.clone(),
                connections: application.connections.clone(),
            })
        })
    }

    /// Whether the application declares the conventional shared entry
    /// point: an `api` component named `gateway`. Its `connects` edges then
    /// decide which domains the gateway wrangler binds (vs bind-all when
    /// absent).
    pub(super) fn has_gateway(&self) -> bool {
        self.components
            .iter()
            .any(|c| c.kind == "api" && c.name == "gateway")
    }
}
