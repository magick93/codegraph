//! `[workers]`: deploy settings for the Cloudflare Workers topology
//! (crewbase#111, #116).
//!
//! The generated `wrangler.toml` keeps its top level for local development
//! (`wrangler dev`). Each `[workers.environments.<env>]` entry renders an
//! `[env.<env>]` section into every deployed worker's and the gateway's
//! `wrangler.toml`, deployed with `wrangler deploy --env <env>`. Wrangler does
//! not inherit bindings into an environment, so the section repeats them:
//! Hyperdrive, service bindings, queues, R2 buckets and vars.
//!
//! Secrets never appear here. Set them per environment with
//! `wrangler secret put <NAME> --env <env>`.

use std::collections::BTreeMap;

use serde::Deserialize;

/// The default `compatibility_date` of a generated worker.
pub const DEFAULT_COMPATIBILITY_DATE: &str = "2026-11-01";

/// The secret names the generated workers read. They may not be set as
/// plain vars: a deployed var shadows the secret, and an empty one defeats
/// the `SUPABASE_JWT_SECRET` → `JWT_SECRET` fallback.
pub const WORKER_SECRETS: &[&str] = &["SUPABASE_JWT_SECRET", "JWT_SECRET", "DATABASE_URL"];

/// `[workers]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkersConfig {
    /// `compatibility_date` for every generated worker. Default
    /// [`DEFAULT_COMPATIBILITY_DATE`].
    pub compatibility_date: Option<String>,
    /// `[observability] head_sampling_rate` (0 to 1) for every worker with
    /// observability on. Default 1.
    pub head_sampling_rate: Option<f64>,
    /// Deploy environments by name (`staging`, `production`).
    pub environments: BTreeMap<String, WorkersEnvironment>,
}

impl WorkersConfig {
    /// The resolved compatibility date.
    pub fn compatibility_date(&self) -> &str {
        self.compatibility_date
            .as_deref()
            .unwrap_or(DEFAULT_COMPATIBILITY_DATE)
    }

    /// The resolved observability head sampling rate.
    pub fn head_sampling_rate(&self) -> f64 {
        self.head_sampling_rate.unwrap_or(1.0)
    }
}

/// `[workers.environments.<env>]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkersEnvironment {
    /// Appended to every worker name and to every service-binding target.
    /// Default `-<env>` (wrangler's own default). An empty string keeps the
    /// top-level names, for a production environment that owns them.
    pub name_suffix: Option<String>,
    /// The domains this environment deploys. Absent: every generated domain.
    /// Only these get an `[env.<env>]` section, and the gateway binds only
    /// these, so an undeployed domain answers 404 there.
    pub domains: Option<Vec<String>>,
    /// The Hyperdrive config id for every worker's database binding and the
    /// gateway's `PLATFORM_DB`.
    pub hyperdrive_id: Option<String>,
    /// Per-worker Hyperdrive ids that override `hyperdrive_id`, keyed by
    /// domain name (`gateway` for the gateway's `PLATFORM_DB`).
    pub hyperdrive_ids: BTreeMap<String, String>,
    /// The cache-disabled Hyperdrive config id for the `<binding>_NOCACHE`
    /// binding of every worker that drains webhooks or events (issue #1082).
    pub hyperdrive_nocache_id: Option<String>,
    /// Per-worker cache-disabled ids that override `hyperdrive_nocache_id`,
    /// keyed by domain name.
    pub hyperdrive_nocache_ids: BTreeMap<String, String>,
    /// Plain vars for every worker and the gateway.
    pub vars: BTreeMap<String, String>,
    /// Plain vars for the gateway only (`CORS_ALLOWED_ORIGINS`).
    pub gateway_vars: BTreeMap<String, String>,
    /// The gateway's custom domain in this environment.
    pub gateway_custom_domain: Option<String>,
    /// Domain workers' custom domains in this environment, keyed by domain.
    /// A domain's top-level `custom_domain` is never inherited.
    pub custom_domains: BTreeMap<String, String>,
    /// Run the workers' cron triggers in this environment. Default true.
    pub crons: Option<bool>,
}

impl WorkersEnvironment {
    /// The resolved worker-name suffix for environment `name`.
    pub fn name_suffix(&self, name: &str) -> String {
        self.name_suffix
            .clone()
            .unwrap_or_else(|| format!("-{name}"))
    }

    /// Whether this environment deploys `domain`.
    pub fn deploys(&self, domain: &str) -> bool {
        self.domains
            .as_ref()
            .is_none_or(|domains| domains.iter().any(|d| d == domain))
    }

    /// The Hyperdrive id for `worker` (a domain name, or `gateway`).
    pub fn hyperdrive_id_for(&self, worker: &str) -> Option<&str> {
        self.hyperdrive_ids
            .get(worker)
            .or(self.hyperdrive_id.as_ref())
            .map(String::as_str)
    }

    /// The cache-disabled Hyperdrive id for `worker` (a domain name).
    pub fn hyperdrive_nocache_id_for(&self, worker: &str) -> Option<&str> {
        self.hyperdrive_nocache_ids
            .get(worker)
            .or(self.hyperdrive_nocache_id.as_ref())
            .map(String::as_str)
    }

    /// Whether cron triggers run in this environment.
    pub fn crons(&self) -> bool {
        self.crons.unwrap_or(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(toml_text: &str) -> WorkersConfig {
        toml::from_str(toml_text).expect("valid [workers]")
    }

    #[test]
    fn defaults() {
        let config = WorkersConfig::default();
        assert_eq!(config.compatibility_date(), DEFAULT_COMPATIBILITY_DATE);
        assert_eq!(config.head_sampling_rate(), 1.0);
        assert!(config.environments.is_empty());
    }

    #[test]
    fn environment_defaults_and_overrides() {
        let config = parse(
            r#"
compatibility_date = "2026-12-01"
head_sampling_rate = 0.25

[environments.staging]
domains = ["core", "payroll"]
hyperdrive_id = "hd-shared"
hyperdrive_ids = { payroll = "hd-payroll" }
crons = false

[environments.production]
name_suffix = ""
"#,
        );
        assert_eq!(config.compatibility_date(), "2026-12-01");
        assert_eq!(config.head_sampling_rate(), 0.25);
        let staging = &config.environments["staging"];
        assert_eq!(staging.name_suffix("staging"), "-staging");
        assert!(staging.deploys("core"));
        assert!(!staging.deploys("leave"));
        assert_eq!(staging.hyperdrive_id_for("core"), Some("hd-shared"));
        assert_eq!(staging.hyperdrive_id_for("payroll"), Some("hd-payroll"));
        assert!(!staging.crons());
        let production = &config.environments["production"];
        assert_eq!(production.name_suffix("production"), "");
        assert!(production.deploys("leave"));
        assert_eq!(production.hyperdrive_id_for("core"), None);
        assert!(production.crons());
    }

    #[test]
    fn unknown_keys_are_refused() {
        let err = toml::from_str::<WorkersConfig>("[environments.staging]\nhyperdrive = \"x\"\n")
            .unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");
    }
}
