//! Deploy environments for the workers topology (crewbase#111, #116).
//!
//! `[workers.environments.<env>]` in `domains.toml` renders an
//! `[env.<env>]` section into each deployed worker's and the gateway's
//! `wrangler.toml`; `wrangler deploy --env <env>` deploys it. The top level
//! of the file stays the local-development config.
//!
//! Wrangler inherits only a few keys into an environment (`main`,
//! `compatibility_date`, `build`, `observability`, `triggers`, `routes`).
//! Bindings are not inherited, so every section repeats them:
//!
//! - **Hyperdrive** with the environment's config id;
//! - **service bindings**, retargeted to the suffixed worker names, and only
//!   between workers the environment deploys;
//! - **queues** and **R2 buckets** under suffixed names, so two
//!   environments in one account never consume each other's messages or
//!   share media;
//! - **vars**, the environment's plain values only (secrets go through
//!   `wrangler secret put --env`).
//!
//! `routes` is always set, because a top-level route would otherwise be
//! claimed by every environment. `triggers` is emptied when the
//! environment turns crons off.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use codegraph_config::{DomainConfig, WORKER_SECRETS};

use super::worker::WorkerDomain;

/// The gateway's facts the environment sections need.
pub struct GatewayEnvFacts<'a> {
    pub gateway_name: &'a str,
    /// The gateway carries the `PLATFORM_DB` Hyperdrive binding (the
    /// integration catalog surface, issue #521).
    pub platform_db: bool,
    /// The cases worker the gateway binds as `CASES` (issue #917).
    pub cases_worker: Option<&'a str>,
}

/// Refuse an environment set the sections could only render wrong: an
/// unknown domain, a var that is really a secret, a deployed worker with no
/// Hyperdrive id, or a deployed worker bound to one the environment does not
/// deploy. The message names the environment and the fix.
pub fn validate(config: &DomainConfig, domains: &[WorkerDomain]) -> Result<(), String> {
    let known = |name: &str| domains.iter().any(|d| d.name == name);
    for (env, settings) in &config.workers.environments {
        let at = format!("[workers.environments.{env}]");
        if env.is_empty()
            || !env
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "{at}: an environment name may use letters, digits, `-` and `_` only"
            ));
        }
        for domain in settings.domains.iter().flatten() {
            if !known(domain) {
                return Err(format!(
                    "{at}: `domains` names `{domain}`, which is not a generated domain"
                ));
            }
        }
        for domain in settings.hyperdrive_ids.keys() {
            if domain != "gateway" && !known(domain) {
                return Err(format!(
                    "{at}: `hyperdrive_ids` names `{domain}`, which is neither a generated domain nor `gateway`"
                ));
            }
        }
        for domain in settings.hyperdrive_nocache_ids.keys() {
            if domain != "gateway" && !known(domain) {
                return Err(format!(
                    "{at}: `hyperdrive_nocache_ids` names `{domain}`, which is neither a generated domain nor `gateway`"
                ));
            }
        }
        for domain in settings.custom_domains.keys() {
            if !known(domain) {
                return Err(format!(
                    "{at}: `custom_domains` names `{domain}`, which is not a generated domain"
                ));
            }
        }
        for key in settings.vars.keys().chain(settings.gateway_vars.keys()) {
            if WORKER_SECRETS.contains(&key.as_str()) {
                return Err(format!(
                    "{at}: `{key}` is a secret, not a var; set it with \
                     `wrangler secret put {key} --env {env}`"
                ));
            }
        }
        for domain in domains.iter().filter(|d| settings.deploys(&d.name)) {
            if settings.hyperdrive_id_for(&domain.name).is_none() {
                return Err(format!(
                    "{at}: no Hyperdrive id for the `{}` worker; set `hyperdrive_id` \
                     (or `hyperdrive_ids.{}`)",
                    domain.name, domain.name
                ));
            }
            if domain.needs_fresh_reads()
                && settings.hyperdrive_nocache_id_for(&domain.name).is_none()
            {
                return Err(format!(
                    "{at}: no cache-disabled Hyperdrive id for the `{}` worker, whose auth checks, \
                     webhook or event drain, or generated write function, must not run through \
                     the query cache (issues #1082, #1091, #1106); create \
                     one with `wrangler hyperdrive create <name> --caching-disabled` and set \
                     `hyperdrive_nocache_id` (or `hyperdrive_nocache_ids.{}`)",
                    domain.name, domain.name
                ));
            }
            if domain.operation_queue.is_some() && !settings.crons() {
                return Err(format!(
                    "{at}: `crons = false`, but the `{}` worker runs background operations \
                     (issue #1115), whose cron re-sends a lost or retried job; without it a \
                     record could stay in its running state",
                    domain.name
                ));
            }
            for binding in &domain.service_bindings {
                if !settings.deploys(&binding.domain) {
                    return Err(format!(
                        "{at}: the `{}` worker binds `{}`, which this environment does not \
                         deploy; add it to `domains`",
                        domain.name, binding.domain
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The `[env.*]` sections of one domain worker's `wrangler.toml`, one per
/// environment that deploys it. Empty without environments.
pub fn worker_env_sections(config: &DomainConfig, domain: &WorkerDomain) -> String {
    let mut out = String::new();
    for (env, settings) in &config.workers.environments {
        if !settings.deploys(&domain.name) {
            continue;
        }
        let suffix = settings.name_suffix(env);
        let mut section = EnvSection::new(env);
        section.key("name", &str_lit(&format!("{}{suffix}", domain.worker_name)));
        section.key(
            "routes",
            &routes_lit(
                settings
                    .custom_domains
                    .get(&domain.name)
                    .map(String::as_str),
            ),
        );
        if !settings.crons() && !domain.cron_triggers.is_empty() {
            section.table("triggers", &[("crons", "[]".to_string())]);
        }
        section.vars(&settings.vars);
        if let Some(id) = settings.hyperdrive_id_for(&domain.name) {
            section.array_table(
                "hyperdrive",
                &[
                    ("binding", str_lit(&domain.hyperdrive_binding)),
                    ("id", str_lit(id)),
                ],
            );
        }
        if domain.needs_fresh_reads()
            && let Some(id) = settings.hyperdrive_nocache_id_for(&domain.name)
        {
            section.array_table(
                "hyperdrive",
                &[
                    ("binding", str_lit(&domain.hyperdrive_nocache_binding())),
                    ("id", str_lit(id)),
                ],
            );
        }
        if domain.has_webhooks {
            let queue = format!("{}{suffix}", domain.queue_name);
            section.array_table(
                "queues.producers",
                &[
                    ("binding", str_lit(&domain.queue_binding)),
                    ("queue", str_lit(&queue)),
                ],
            );
            let mut consumer = vec![
                ("queue", str_lit(&queue)),
                ("max_batch_size", "10".to_string()),
                ("max_retries", domain.queue_max_retries.to_string()),
            ];
            if let Some(concurrency) = domain.queue_max_concurrency {
                consumer.push(("max_concurrency", concurrency.to_string()));
            }
            section.array_table("queues.consumers", &consumer);
        }
        for queue in &domain.cf_event_producers {
            section.array_table(
                "queues.producers",
                &[
                    ("binding", str_lit(&queue.binding)),
                    ("queue", str_lit(&format!("{}{suffix}", queue.queue_name))),
                ],
            );
        }
        for queue in &domain.cf_event_consumers {
            let name = format!("{}{suffix}", queue.queue_name);
            section.array_table(
                "queues.consumers",
                &[
                    ("queue", str_lit(&name)),
                    ("max_batch_size", "10".to_string()),
                    ("max_retries", queue.max_retries.to_string()),
                    ("dead_letter_queue", str_lit(&format!("{name}-dlq"))),
                ],
            );
        }
        if let Some(queue) = &domain.operation_queue {
            let name = format!("{queue}{suffix}");
            section.array_table(
                "queues.producers",
                &[
                    ("binding", str_lit(domain.operation_queue_binding)),
                    ("queue", str_lit(&name)),
                ],
            );
            section.array_table(
                "queues.consumers",
                &[
                    ("queue", str_lit(&name)),
                    ("max_batch_size", "1".to_string()),
                    ("max_retries", "0".to_string()),
                ],
            );
            section.table("limits", &[("cpu_ms", "300000".to_string())]);
        }
        for binding in &domain.service_bindings {
            section.array_table(
                "services",
                &[
                    ("binding", str_lit(&binding.binding)),
                    (
                        "service",
                        str_lit(&format!("{}{suffix}", binding.service_name)),
                    ),
                ],
            );
        }
        if let Some(r2) = &domain.media_r2 {
            section.array_table(
                "r2_buckets",
                &[
                    ("binding", str_lit(&r2.binding)),
                    ("bucket_name", str_lit(&format!("{}{suffix}", r2.bucket))),
                ],
            );
        }
        out.push_str(&section.finish());
    }
    out
}

/// The `[env.*]` sections of the gateway's `wrangler.toml`. The gateway
/// binds only the domains the environment deploys (and the `.deploy` model
/// leaves bound), so an undeployed domain answers 404.
pub fn gateway_env_sections(
    config: &DomainConfig,
    domains: &[WorkerDomain],
    gateway: &GatewayEnvFacts<'_>,
) -> String {
    let mut out = String::new();
    for (env, settings) in &config.workers.environments {
        let suffix = settings.name_suffix(env);
        let mut section = EnvSection::new(env);
        section.key(
            "name",
            &str_lit(&format!("{}{suffix}", gateway.gateway_name)),
        );
        section.key(
            "routes",
            &routes_lit(settings.gateway_custom_domain.as_deref()),
        );
        let mut vars = settings.vars.clone();
        vars.extend(settings.gateway_vars.clone());
        section.vars(&vars);
        if gateway.platform_db
            && let Some(id) = settings.hyperdrive_id_for("gateway")
        {
            section.array_table(
                "hyperdrive",
                &[("binding", str_lit("PLATFORM_DB")), ("id", str_lit(id))],
            );
        }
        // The auth checks' cache-disabled binding (issue #1106).
        if gateway.platform_db
            && let Some(id) = settings.hyperdrive_nocache_id_for("gateway")
        {
            section.array_table(
                "hyperdrive",
                &[
                    ("binding", str_lit("PLATFORM_DB_NOCACHE")),
                    ("id", str_lit(id)),
                ],
            );
        }
        for domain in domains
            .iter()
            .filter(|d| d.in_gateway && settings.deploys(&d.name))
        {
            section.array_table(
                "services",
                &[
                    ("binding", str_lit(&domain.binding)),
                    (
                        "service",
                        str_lit(&format!("{}{suffix}", domain.worker_name)),
                    ),
                ],
            );
        }
        if let Some(cases) = gateway.cases_worker {
            section.array_table(
                "services",
                &[
                    ("binding", str_lit("CASES")),
                    ("service", str_lit(&format!("{cases}{suffix}"))),
                ],
            );
        }
        out.push_str(&section.finish());
    }
    out
}

/// One `[env.<env>]` section under construction. Plain keys come first (TOML
/// closes a table at the next header), then sub-tables and arrays of tables.
struct EnvSection {
    env: String,
    keys: Vec<String>,
    tables: Vec<String>,
}

impl EnvSection {
    fn new(env: &str) -> Self {
        Self {
            env: env.to_string(),
            keys: Vec::new(),
            tables: Vec::new(),
        }
    }

    fn key(&mut self, key: &str, value: &str) {
        self.keys.push(format!("{key} = {value}"));
    }

    fn table(&mut self, name: &str, entries: &[(&str, String)]) {
        let mut block = format!("[env.{}.{name}]\n", self.env);
        for (key, value) in entries {
            let _ = writeln!(block, "{key} = {value}");
        }
        self.tables.push(block);
    }

    fn array_table(&mut self, name: &str, entries: &[(&str, String)]) {
        let mut block = format!("[[env.{}.{name}]]\n", self.env);
        for (key, value) in entries {
            let _ = writeln!(block, "{key} = {value}");
        }
        self.tables.push(block);
    }

    fn vars(&mut self, vars: &BTreeMap<String, String>) {
        if vars.is_empty() {
            return;
        }
        let entries: Vec<(&str, String)> = vars
            .iter()
            .map(|(key, value)| (key.as_str(), str_lit(value)))
            .collect();
        self.table("vars", &entries);
    }

    fn finish(self) -> String {
        let mut out = format!(
            "\n# Deploy environment `{env}` (crewbase#111): `wrangler deploy --env {env}`.\n\
             # Secrets: `wrangler secret put <NAME> --env {env}`.\n[env.{env}]\n",
            env = self.env
        );
        for key in &self.keys {
            out.push_str(key);
            out.push('\n');
        }
        for table in &self.tables {
            out.push('\n');
            out.push_str(table);
        }
        out
    }
}

/// A TOML basic string (JSON string escaping is a subset of TOML's).
fn str_lit(value: &str) -> String {
    serde_json::Value::String(value.to_string()).to_string()
}

/// An environment's `routes`: its custom domain, or none.
fn routes_lit(custom_domain: Option<&str>) -> String {
    match custom_domain {
        Some(pattern) => format!(
            "[{{ pattern = {}, custom_domain = true }}]",
            str_lit(pattern)
        ),
        None => "[]".to_string(),
    }
}
