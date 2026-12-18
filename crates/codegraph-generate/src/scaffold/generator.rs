use crate::ProjectConfig;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::GenerationEntry;
use crate::api::api_model::resolve_entity_operations;
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};
use codegraph_config::DomainConfig;

#[derive(Debug, Serialize)]
pub struct ScaffoldContext {
    pub app_name: String,
    pub domains: Vec<ScaffoldDomain>,
    /// Schemas the generated API role (`app_user`) needs DML access to:
    /// every configured domain's postgres schema plus `common` (codelists)
    /// and the `platform` infra schema. Rendered into the grant migrations.
    pub grant_schemas: Vec<String>,
    pub codegraph_workflow_path: String,
    pub type_contracts_path: String,
    pub domain_types_path: String,
    pub hooks_api_path: String,
    pub extensions_path: String,
    pub app_config_path: String,
    pub decision_engine_path: String,
    pub has_webhooks: bool,
    pub has_reports: bool,
    pub has_grpc: bool,
    pub has_atproto: bool,
    pub has_fern: bool,
    pub has_cli: bool,
    pub has_test_gen: bool,
    pub has_auth_rate_limit: bool,
    pub has_admin_cli: bool,
    /// Whether the labels substrate (atproto.label table + SubscribeLabels
    /// consumer + selfLabels bridge) is enabled (issue #33).
    pub has_labels: bool,
    /// Whether the `seed_provision` capability is active — gates the
    /// `hr-seed` dependency and the `seed` `[[bin]]` entry in Cargo.toml
    /// plus `pub mod seed;` in lib.rs.
    pub has_seed: bool,
    /// Whether the graph carries a semantic event architecture (.evt,
    /// issues #454/#455) — gates `pub mod events;` in lib.rs and the
    /// `anyhow` dependency the events consumers use. Skipped from the
    /// serialized context when false, keeping every template rendering
    /// byte-identical on flag-off runs.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_events: bool,
    /// Whether the graph carries compiled `.cmmn` case artifacts
    /// (pherolang#436, issue #873) — gates `pub mod cases;` and the
    /// `AppState::case_runtime` slot. Skipped when false (byte-identity).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_cases: bool,
    /// The identity + API-key admin routes are mounted (issue #993).
    pub has_auth_routes: bool,
    /// Whether a case decision task is bound (issue #875) — gates the
    /// `phero-ir`/`phero-backend-dmn` dependencies. Skipped when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_case_decisions: bool,
    /// Whether a `.ddd` service op invokes a `.dmn` decision service (issue
    /// #671) — gates the same dependencies outside the case block. Skipped
    /// when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_ddd_decisions: bool,
    /// Whether any modeled function carries `exposure = "event"`
    /// (issue #450 slice D) — widens the server.rs drain spawn without
    /// the webhook CRUD surface. Skipped when false (byte-identity).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_function_events: bool,
    /// Whether any domain declares `[media]` (issue #625 PR-B) — gates
    /// `pub mod media;` in lib.rs. Skipped when false (byte-identity).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_media: bool,
    /// Whether any machine IR names a guard (issue #816) — the AppState's
    /// workflow service registers the generated machines module's
    /// `DefaultMachineGuards` so implemented guards evaluate. Skipped when
    /// false (byte-identity).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_machine_guards: bool,
    /// Resolved path (relative to the output dir when possible) of the
    /// `hr-seed` crate, discovered by walking up from the output dir and
    /// CWD looking for a sibling `hr-seed` directory.
    pub seed_crate_path: String,
    pub migration_strategy: String,
}

#[derive(Debug, Serialize)]
pub struct ScaffoldEntity {
    pub name: String,
    pub module_name: String,
    pub domain: String,
    /// Physical table name in Postgres (from the graph, e.g. "case").
    pub table_name: String,
    /// Whether any command operations (create/update/delete) are enabled for
    /// this entity — hook-only entities get no command handler usage, so the
    /// AppState field would otherwise be dead code.
    pub has_commands: bool,
    /// True when the entity's operations exclude update AND delete (append-only
    /// event streams): app_user must not be granted UPDATE/DELETE on the table.
    pub append_only: bool,
    /// Whether the generated query handler takes a hooks argument — exactly
    /// when it emits `find_by_id` (`ddd::loaders::QueryLoaders`, issue #869).
    pub has_query_hooks: bool,
}

/// One domain's media storage wiring (issue #625 PR-B): the AppState slot +
/// boot construction facts, resolved from the domain's `[media]` plan.
/// `None` (byte-identical flag-off) when the domain declares no media.
#[derive(Debug, Clone, Serialize)]
pub struct ScaffoldMedia {
    /// The configured provider (`supabase` | `r2`) — the adapter module +
    /// constructor selection is generation-time (never runtime branching).
    pub provider: String,
    /// The adapter struct (`SupabaseStorage` | `R2Storage`).
    pub adapter_struct: String,
    /// Generation-known bucket name — the object-key template's consumer.
    pub bucket: String,
    /// Public-bucket posture (R8 default false — private + signed display).
    pub public_read: bool,
    pub display_ttl_secs: u64,
    pub presign_ttl_secs: u64,
    /// The wrangler `[[r2_buckets]]` binding (provider r2 only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r2_binding: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ScaffoldDomain {
    pub name: String,
    pub label: String,
    pub postgres_schema: String,
    pub entities: Vec<ScaffoldEntity>,
    /// True for entity-less domains flagged `custom_routes` — the domain gets
    /// a router scaffold + (workers topology) a worker crate/gateway binding
    /// even though it has zero entities. The server template nests such
    /// domains at `/api/{version}/{name}` even with an empty entity list.
    pub has_custom_routes: bool,
    /// The `community.os.*` (or authority-scoped) NSIDs of the domain's
    /// portable-record entities, in generation order. Used by server.tera to
    /// build Jetstream `?wantedCollections=` filters per domain consumer.
    pub atproto_nsids: Vec<String>,
    /// True when the domain carries a hand-owned AND HTTP-exposed function
    /// (issues #450/#337): app_state.tera emits the
    /// `{domain}_manual_impls: Option<Arc<dyn ...::ManualImpls>>` slot and
    /// server.tera constructs it `None`. Flag-off = byte-identical.
    pub has_manual_functions: bool,
    /// External-bound function domains (issue #450 slice C / #339):
    /// app_state.tera emits the `{domain}_external_impls` provider slot +
    /// the `{domain}_service_base_url` config slot; server.tera constructs
    /// them `None` / env-read. Flag-off = byte-identical.
    pub has_external_functions: bool,
    /// Media storage wiring (issue #625 PR-B): `None` when the domain
    /// declares no `[media]` — every template block it gates is absent,
    /// keeping flag-off output byte-identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<ScaffoldMedia>,
}

pub struct ScaffoldGenerator {
    output_dir: PathBuf,
    has_webhooks: bool,
    has_reports: bool,
    has_grpc: bool,
    has_atproto: bool,
    has_fern: bool,
    has_cli: bool,
    has_test_gen: bool,
    has_auth_rate_limit: bool,
    has_admin_cli: bool,
    has_labels: bool,
    has_seed: bool,
    migration_strategy: String,
}

impl ScaffoldGenerator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        output_dir: &Path,
        has_webhooks: bool,
        has_reports: bool,
        has_grpc: bool,
        has_atproto: bool,
        has_cli: bool,
        has_test_gen: bool,
        has_fern: bool,
        has_auth_rate_limit: bool,
        has_admin_cli: bool,
        has_labels: bool,
        migration_strategy: &str,
    ) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            has_webhooks,
            has_reports,
            has_grpc,
            has_atproto,
            has_fern,
            has_cli,
            has_test_gen,
            has_auth_rate_limit,
            has_admin_cli,
            has_labels,
            has_seed: false,
            migration_strategy: migration_strategy.to_string(),
        }
    }

    /// Enable seed-provisioning output (hr-seed dependency, `seed` `[[bin]]`,
    /// `pub mod seed;`). Opt-in via the `seed_provision` capability.
    pub fn with_seed(mut self, has_seed: bool) -> Self {
        self.has_seed = has_seed;
        self
    }
}

/// Resolve a base path (relative to CWD or absolute) to a path relative
/// to the output directory. Returns empty string if `base` is empty.
pub(crate) fn resolve_path(base: &str, abs_output: &Path) -> String {
    if base.is_empty() {
        return String::new();
    }
    let abs_base = abs_output.join(base);
    pathdiff::diff_paths(&abs_base, abs_output)
        .unwrap_or_else(|| PathBuf::from(base))
        .to_string_lossy()
        .into_owned()
}

/// Locate the `hr-seed` crate for the `seed_provision` capability: walk up
/// from the output directory (then from CWD) looking for a sibling `hr-seed`
/// directory with a Cargo.toml, and express it relative to the output when
/// possible. Falls back to the hr-specs workspace layout convention
/// (`../../hr-seed`) when nothing is found.
pub(crate) fn resolve_seed_crate_path(abs_output: &Path) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    for start in [abs_output.to_path_buf(), cwd] {
        let mut dir: Option<&Path> = Some(start.as_path());
        while let Some(d) = dir {
            let candidate = d.join("hr-seed");
            if candidate.join("Cargo.toml").exists() {
                if let Some(rel) = pathdiff::diff_paths(&candidate, abs_output) {
                    let rel_str = rel.to_string_lossy().into_owned();
                    // Deep `../` climbs resolve but produce unreadable
                    // manifests (e.g. /tmp outputs) — prefer absolute there.
                    let ups = rel
                        .components()
                        .take_while(|c| c.as_os_str() == "..")
                        .count();
                    if ups <= 2 {
                        return rel_str;
                    }
                }
                return candidate.to_string_lossy().into_owned();
            }
            dir = d.parent();
        }
    }
    "../../hr-seed".to_string()
}

/// Group the generation order into per-domain scaffold domains (entities with
/// resolved operation flags), exactly as the monolith `ScaffoldGenerator` does.
///
/// Shared with the workers-topology `WorkerScaffoldGenerator` so both
/// topologies produce the same domain groupings. Only domains that actually
/// have entities in the generation order are returned.
pub async fn build_scaffold_domains(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    generation_order: &[GenerationEntry],
) -> crate::error::Result<Vec<ScaffoldDomain>> {
    // Hand-owned + HTTP-exposed function domains (issues #450/#337) — the
    // AppState `{domain}_manual_impls` provider slots.
    let manual_domains: std::collections::HashSet<String> =
        match crate::ddd::functions_api::domains_with_manual_http(db, config).await {
            Ok(domains) => domains.into_iter().collect(),
            Err(_) => Default::default(),
        };
    // External-bound function domains (issue #450 slice C / issue #339) —
    // the `{domain}_external_impls` provider + `{domain}_service_base_url`
    // config slots.
    let external_domains: std::collections::HashSet<String> =
        match crate::ddd::functions_api::domains_with_external(db, config).await {
            Ok(domains) => domains.into_iter().collect(),
            Err(_) => Default::default(),
        };
    // Media storage plans (issue #625 PR-B): the AppState slot facts. A
    // broken media config fails here too — the scaffold is the emission
    // surface for the slots, so it shares the run path's validation.
    let media_plans = crate::media::build_media_plans(db, config).await?;
    let mut domain_entity_map: std::collections::HashMap<String, Vec<ScaffoldEntity>> =
        std::collections::HashMap::new();
    let mut domain_nsids: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut seen_scaffold_entities = std::collections::HashSet::new();
    // The graph parent candidates the query generator resolves `parent_ref`
    // through (issue #869) — read once for the whole scaffold.
    let parent_candidates = db.get_parent_candidates().await.unwrap_or_default();
    for entry in generation_order {
        let stripped = config.defaults.strip_suffix(&entry.schema_title);
        // Titles may contain spaces (e.g. "Review Decision") — sanitize to
        // PascalCase so generated Rust identifiers compile. Prefer the graph's
        // canonical rust_type_name so emitted identifiers match hr-domain-types
        // exactly (acronym titles like "...LER-RSType" -> "...LERRS...").
        let type_name = db
            .get_schema_in_domain(&entry.schema_title, &entry.domain)
            .await
            .ok()
            .flatten()
            .map(|s| s.rust_type_name())
            .unwrap_or_else(|| codegraph_naming::to_pascal_case(&stripped));
        let entity_name = codegraph_naming::to_pascal_case(&stripped);
        let module_name = codegraph_naming::to_snake_case(&stripped);
        // Dedup by (domain, module_name) to prevent cross-domain name collisions
        if !seen_scaffold_entities.insert((entry.domain.clone(), module_name.clone())) {
            continue;
        }
        if let Ok(Some(lexicon)) = db.get_lexicon_by_schema(&entry.schema_title).await {
            domain_nsids
                .entry(entry.domain.clone())
                .or_default()
                .push(lexicon.nsid.clone());
        }
        let operations = resolve_entity_operations(db, config, &entry.domain, &entity_name).await;
        let has_commands = operations
            .iter()
            .any(|op| op == "create" || op == "update" || op == "delete");
        let has_create = operations.iter().any(|op| op == "create");
        let has_read = operations.iter().any(|op| op == "read");
        let has_update = operations.iter().any(|op| op == "update");
        let has_delete = operations.iter().any(|op| op == "delete");
        let table_name = db
            .get_schema_in_domain(&stripped, &entry.domain)
            .await
            .ok()
            .flatten()
            .map(|s| s.pg_table_name())
            .unwrap_or_else(|| module_name.clone());
        // The query handler's `new()` takes the hooks argument exactly when
        // it emits `find_by_id` (issue #869): the SAME derivation and the
        // SAME graph-resolved parent reference the query generator reads, so
        // the AppState construction and the handler arity cannot disagree.
        let has_parent_ref = crate::resolve_parent_fk_column_same_domain(
            &entry.schema_title,
            &parent_candidates,
            config
                .domains
                .get(&entry.domain)
                .and_then(|d| d.get_entity_config(&entry.schema_title)),
            &entry.domain,
            config,
            db,
        )
        .await
        .is_some();
        let has_query_hooks = crate::ddd::loaders::QueryLoaders::for_ops(
            has_create,
            has_read,
            has_update,
            has_delete,
            has_parent_ref,
        )
        .find_by_id;
        domain_entity_map
            .entry(entry.domain.clone())
            .or_default()
            .push(ScaffoldEntity {
                module_name: module_name.clone(),
                name: type_name,
                domain: entry.domain.clone(),
                table_name,
                has_commands,
                append_only: !has_update && !has_delete,
                has_query_hooks,
            });
    }

    let mut domains: Vec<ScaffoldDomain> = config
        .domains
        .iter()
        .filter_map(|(name, entry)| {
            // Domains with entities in the generation order get their scaffold
            // entities; entity-less custom-routes domains are included with an
            // empty entity list so the monolith nests their router and the
            // workers scaffold emits a worker crate + gateway binding.
            let entities = match domain_entity_map.remove(name.as_str()) {
                Some(entities) => entities,
                None if entry.custom_routes => Vec::new(),
                None => return None,
            };
            let media = media_plans.get(name.as_str()).map(|p| ScaffoldMedia {
                provider: p.provider.as_str().to_string(),
                adapter_struct: match p.provider {
                    codegraph_core::types::MediaProvider::Supabase => "SupabaseStorage".to_string(),
                    codegraph_core::types::MediaProvider::R2 => "R2Storage".to_string(),
                    codegraph_core::types::MediaProvider::S3 => "S3Storage".to_string(),
                },
                bucket: p.bucket.clone(),
                public_read: p.visibility == codegraph_core::types::MediaVisibility::Public,
                display_ttl_secs: p.display_ttl_secs,
                presign_ttl_secs: p
                    .provider_settings
                    .presign_ttl_secs()
                    .unwrap_or(crate::media::DEFAULT_PRESIGN_TTL_SECS),
                r2_binding: match &p.provider_settings {
                    codegraph_core::types::MediaProviderSettings::R2 { binding, .. } => {
                        Some(binding.clone())
                    }
                    _ => None,
                },
            });
            Some(ScaffoldDomain {
                name: name.clone(),
                label: entry.label.clone(),
                // Issue #702: the DOMAIN key is the single Postgres schema
                // source of truth. The struct field (and the
                // `db/app_user_grants.tera` variable) keep the name
                // `postgres_schema`, but the value is the domain key — the
                // schema the DDL actually created the tables in, so the
                // grants cannot drift onto a schema no migration created.
                // The declared `postgres_schema` is validated equal to it
                // (the consistency gate + `codegraph doctor`).
                postgres_schema: name.clone(),
                entities,
                has_custom_routes: entry.custom_routes,
                atproto_nsids: domain_nsids.remove(name.as_str()).unwrap_or_default(),
                has_manual_functions: manual_domains.contains(name.as_str()),
                has_external_functions: external_domains.contains(name.as_str()),
                media,
            })
        })
        .collect();
    domains.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(domains)
}

#[async_trait]
impl GlobalGenerator for ScaffoldGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::Scaffold
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        generation_order: &[GenerationEntry],
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let domains = build_scaffold_domains(db, config, generation_order).await?;
        let has_media = domains.iter().any(|d| d.media.is_some());
        // The guard seam (issue #816): any machine IR naming a guard wires
        // the generated `DefaultMachineGuards` into the AppState's workflow
        // service (`with_guards`).
        let has_machine_guards = crate::machines::graph_has_machine_guards(db).await;

        // Compute absolute output dir (shared by all path calculations)
        let abs_output = if self.output_dir.is_absolute() {
            self.output_dir.clone()
        } else {
            std::env::current_dir()
                .expect("current_dir should be accessible")
                .join(&self.output_dir)
        };

        let codegraph_workflow_path =
            resolve_path(&project.paths.codegraph_workflow_base, &abs_output);
        let type_contracts_path = resolve_path(&project.paths.type_contracts_base, &abs_output);
        let domain_types_path = resolve_path(&project.paths.domain_types_base, &abs_output);
        let hooks_api_path = resolve_path(&project.paths.hooks_api_base, &abs_output);
        let extensions_path = resolve_path(&project.paths.extensions_base, &abs_output);
        let app_config_path = resolve_path(&project.paths.app_config_base, &abs_output);
        let decision_engine_path = resolve_path(&project.paths.decision_engine_base, &abs_output);
        let seed_crate_path = resolve_seed_crate_path(&abs_output);

        // Physical Postgres schemas that need app_user grants: every domain
        // schema plus "common" (codelists) and the platform infra schema.
        // Sorted + deduped for stable SQL.
        let mut grant_schemas: Vec<String> = domains
            .iter()
            .map(|d| d.postgres_schema.clone())
            .chain(["common".to_string(), "platform".to_string()])
            .collect();
        grant_schemas.sort();
        grant_schemas.dedup();

        // Semantic event architecture (.evt, issues #454/#455): the flag
        // is GRAPH-driven, not build-plan-driven — the `evt_events`
        // generator registers unconditionally and emits the `src/events/`
        // module only when the architecture is non-empty, so lib.rs must
        // declare it under exactly the same condition.
        let architecture = crate::evt_events::architecture_for(db, project, config).await?;
        let has_events = !architecture.is_empty();
        // Issue #450 slice D: event-exposed functions widen the drain
        // spawn (server.rs) without the webhook CRUD surface.
        let has_function_events = !architecture.function_consumers.is_empty();
        // Embedded case runtime (issue #873): graph-driven, like the events
        // module — the generator embeds definitions only when the compiled
        // `.cmmn` artifacts carry cases.
        let has_cases = crate::cases::graph_has_cases(db).await?;
        let has_case_decisions = has_cases && crate::cases::graph_has_case_decisions(db).await?;
        let has_ddd_decisions = crate::ddd::decisions::graph_has_ddd_decisions(db).await;

        let ctx = ScaffoldContext {
            app_name: project.identity.app_name.clone(),
            domains,
            grant_schemas,
            codegraph_workflow_path,
            type_contracts_path,
            domain_types_path,
            hooks_api_path,
            extensions_path,
            app_config_path,
            decision_engine_path,
            has_webhooks: self.has_webhooks,
            has_reports: self.has_reports,
            has_grpc: self.has_grpc,
            has_atproto: self.has_atproto,
            has_fern: self.has_fern,
            has_cli: self.has_cli,
            has_test_gen: self.has_test_gen,
            has_auth_rate_limit: self.has_auth_rate_limit,
            has_admin_cli: self.has_admin_cli,
            has_labels: self.has_labels,
            has_seed: self.has_seed,
            has_events,
            has_cases,
            has_auth_routes: project.auth_api_routes_enabled() && !self.has_atproto,
            has_case_decisions,
            has_ddd_decisions,
            has_function_events,
            has_media,
            has_machine_guards,
            seed_crate_path,
            migration_strategy: self.migration_strategy.clone(),
        };

        let mut files = Vec::new();

        let main_rs = render_template_with_project(tera, "scaffold/main.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("src").join("main.rs"),
            content: main_rs,
        });

        let server_rs = render_template_with_project(tera, "scaffold/server.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("src").join("server.rs"),
            content: server_rs,
        });

        if self.has_admin_cli {
            let config_rs =
                render_template_with_project(tera, "scaffold/config.tera", &ctx, project)?;
            files.push(GeneratedFile {
                path: self.output_dir.join("src").join("config.rs"),
                content: config_rs,
            });

            let doctor_rs =
                render_template_with_project(tera, "scaffold/doctor.tera", &ctx, project)?;
            files.push(GeneratedFile {
                path: self.output_dir.join("src").join("doctor.rs"),
                content: doctor_rs,
            });

            let migration_rs =
                render_template_with_project(tera, "scaffold/migration.tera", &ctx, project)?;
            files.push(GeneratedFile {
                path: self.output_dir.join("src").join("migration.rs"),
                content: migration_rs,
            });
        } else {
            // Issue #756: the CLI-less boot runner. It shares ONE tracking
            // table with the ops harness band and (by adoption) legacy
            // CLI/SeaORM bands, so a boot over an already-migrated database
            // applies nothing.
            let boot_migrate_rs =
                render_template_with_project(tera, "scaffold/boot_migrate.tera", &ctx, project)?;
            files.push(GeneratedFile {
                path: self.output_dir.join("src").join("boot_migrate.rs"),
                content: boot_migrate_rs,
            });
        }

        let app_state =
            render_template_with_project(tera, "scaffold/app_state.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("src").join("app_state.rs"),
            content: app_state,
        });

        let cargo_toml =
            render_template_with_project(tera, "scaffold/cargo_toml.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("Cargo.toml"),
            content: cargo_toml,
        });

        let build_rs = render_template_with_project(tera, "scaffold/build_rs.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("build.rs"),
            content: build_rs,
        });

        let lib_rs = render_template_with_project(tera, "scaffold/lib.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("src").join("lib.rs"),
            content: lib_rs,
        });

        // Cornucopia client plumbing for the monolith: the per-domain worker
        // scaffold emits its own `db_client.rs` (see worker.rs); the monolith
        // needs the same ClientSource/DbTx abstraction at the crate root when
        // the cornucopia repositories are selected. `db_client.tera` only
        // interpolates `worker_name` / `name` in comments, so a synthetic
        // context is sufficient.
        if project.is_cornucopia() {
            let db_client = render_template_with_project(
                tera,
                "scaffold/db_client.tera",
                &serde_json::json!({
                    "worker_name": project.identity.app_name,
                    "name": "monolith",
                }),
                project,
            )?;
            files.push(GeneratedFile {
                path: self.output_dir.join("src").join("db_client.rs"),
                content: db_client,
            });
        }

        // Request unit of work (issue #1086): one transaction per request,
        // both providers.
        let uow = render_template_with_project(tera, "scaffold/uow.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("src").join("uow.rs"),
            content: uow,
        });

        // Lifecycle-hook handle adapters (issue #509): adapt the provider's
        // native transaction/connection handles to the hooks crate's
        // persistence-agnostic SPI. Emitted whenever the hooks surface is
        // configured, both providers.
        if !project.identity.hooks_api_crate.is_empty() {
            let hook_adapters =
                render_template_with_project(tera, "scaffold/hook_adapters.tera", &ctx, project)?;
            files.push(GeneratedFile {
                path: self.output_dir.join("src").join("hook_adapters.rs"),
                content: hook_adapters,
            });
        }

        let error_rs = render_template_with_project(tera, "scaffold/error.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("src").join("error.rs"),
            content: error_rs,
        });

        let middleware_rs =
            render_template_with_project(tera, "scaffold/middleware.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("middleware")
                .join("mod.rs"),
            content: middleware_rs,
        });

        // Issue #239: the HTTP permission guard reads the SAME hierarchy and
        // per-operation minima as the DB `role_enforced_*` RLS policies.
        let permission_ctx = PermissionContext {
            base: &ctx,
            roles_hierarchy: crate::authz::hierarchy(config.rbac.as_ref()),
            default_hierarchy: config
                .rbac
                .as_ref()
                .and_then(|r| r.roles_hierarchy.as_ref())
                .is_none_or(|h| *h == codegraph_config::config::default_roles_hierarchy()),
            default_minima: codegraph_config::config::default_min_roles()
                .into_iter()
                .map(|(op, role)| (op.to_string(), role.to_string()))
                .collect(),
            resource_minima: configured_resource_minima(db, config, generation_order).await?,
        };
        let permission_rs = render_template_with_project(
            tera,
            "scaffold/permission_middleware.tera",
            &permission_ctx,
            project,
        )?;
        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("middleware")
                .join("permission.rs"),
            content: permission_rs,
        });

        let metrics_middleware_rs =
            render_template_with_project(tera, "scaffold/metrics_middleware.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("src").join("metrics_middleware.rs"),
            content: metrics_middleware_rs,
        });

        let qs_query_rs =
            render_template_with_project(tera, "scaffold/qs_query.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("src").join("qs_query.rs"),
            content: qs_query_rs,
        });

        let meta_content = render_template_with_project(
            tera,
            "scaffold/meta.tera",
            &serde_json::json!({}),
            project,
        )?;
        files.push(GeneratedFile {
            path: self.output_dir.join("src").join("api").join("meta.rs"),
            content: meta_content,
        });

        // API-key scope enforcement is DB-level (#169): the RESTRICTIVE
        // scope_enforced_* RLS policies raise P0403 INSUFFICIENT_SCOPE and
        // the generated error mapper turns that into HTTP 403. The former
        // per-route scope guard (api/scope.tera) is retired.

        let integrations_rs = render_template_with_project(
            tera,
            "scaffold/integrations_handler.tera",
            &ctx,
            project,
        )?;
        files.push(GeneratedFile {
            path: self.output_dir.join("src").join("integrations.rs"),
            content: integrations_rs,
        });

        let api_key_migration =
            render_template_with_project(tera, "db/api_key_migration.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: crate::db::migrations_root(&self.output_dir).join("0002_api_key_management.sql"),
            content: api_key_migration,
        });
        // Issue #1092: the active-organization resolution the auth
        // middleware calls (0002 is an applied file).
        files.push(GeneratedFile {
            path: crate::db::migrations_root(&self.output_dir)
                .join(crate::db::ACTIVE_ORG_MIGRATION),
            content: render_template_with_project(
                tera,
                "db/active_org_migration.tera",
                &ctx,
                project,
            )?,
        });
        // Issue #1097: the identity mapping + session resolver the auth
        // middleware calls, and the directory tenancy when selected.
        files.extend(crate::db::identity_migrations(
            tera,
            project,
            &self.output_dir,
            config.rbac.as_ref(),
        )?);
        // Issue #993: the identity + API-key admin routes, and their SQL
        // (list / revoke / mint with the scope-subset check) as their own
        // migration — 0002 is an applied file.
        if ctx.has_auth_routes {
            let admin_roles = crate::authz::admin_roles(config.rbac.as_ref());
            let routes = render_template_with_project(
                tera,
                "api/auth_routes.tera",
                &serde_json::json!({ "admin_roles": admin_roles }),
                project,
            )?;
            files.push(GeneratedFile {
                path: self
                    .output_dir
                    .join("src")
                    .join("api")
                    .join("auth_routes.rs"),
                content: routes,
            });
            let admin = render_template_with_project(
                tera,
                "db/api_key_admin_migration.tera",
                &ctx,
                project,
            )?;
            files.push(GeneratedFile {
                path: crate::db::migrations_root(&self.output_dir).join("0011_api_keys_admin.sql"),
                content: admin,
            });
        }
        // Issue #857: the key-kind stamp + delegated-principal resolution
        // ships as its OWN migration (0002 is an applied file), only for the
        // modes that need it — every other mode is byte-identical.
        if project.api_key_authz().mode.has_delegated_keys() {
            let kinds = render_template_with_project(
                tera,
                "db/api_key_kinds_migration.tera",
                &ctx,
                project,
            )?;
            files.push(GeneratedFile {
                path: crate::db::migrations_root(&self.output_dir).join("0012_api_key_kinds.sql"),
                content: kinds,
            });
        }

        // SeaORM migration crate: applies the raw SQL files in migrations/ via
        // the Migrator (run with `sea-orm-cli migrate up` or `cargo run
        // --manifest-path migration/Cargo.toml -- up`), and on app boot.
        let migration_cargo_toml = render_template_with_project(
            tera,
            "scaffold/migration_cargo_toml.tera",
            &ctx,
            project,
        )?;
        files.push(GeneratedFile {
            path: self.output_dir.join("migration").join("Cargo.toml"),
            content: migration_cargo_toml,
        });

        let migration_lib =
            render_template_with_project(tera, "scaffold/migration_lib.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("migration").join("src").join("lib.rs"),
            content: migration_lib,
        });

        let migration_main =
            render_template_with_project(tera, "scaffold/migration_main.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("migration")
                .join("src")
                .join("main.rs"),
            content: migration_main,
        });

        let migration_migrator =
            render_template_with_project(tera, "scaffold/migration_migrator.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("migration")
                .join("src")
                .join("migrator.rs"),
            content: migration_migrator,
        });

        if self.has_fern {
            let dump_openapi =
                render_template_with_project(tera, "scaffold/dump_openapi.tera", &ctx, project)?;
            files.push(GeneratedFile {
                path: self
                    .output_dir
                    .join("src")
                    .join("bin")
                    .join("dump_openapi.rs"),
                content: dump_openapi,
            });
        }

        // Late-binding app_user grants: 0002 runs before entity DDL, so its
        // IF EXISTS-guarded grants never fire on a fresh database. This
        // migration sorts after every codelist/entity band and derives its
        // schema list + append-only revokes from the project config.
        let app_user_grants =
            render_template_with_project(tera, "db/app_user_grants.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("migrations")
                .join("9000_app_user_grants.sql"),
            content: app_user_grants,
        });

        // Late-binding app_user grants: 0002 runs before entity DDL, so its
        // IF EXISTS-guarded grants never fire on a fresh database. This
        // migration sorts after every codelist/entity band and derives its
        // schema list + append-only revokes from the project config.
        let app_user_grants =
            render_template_with_project(tera, "db/app_user_grants.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("migrations")
                .join("9000_app_user_grants.sql"),
            content: app_user_grants,
        });

        Ok(files)
    }
}

/// The permission middleware's render context (issue #239): the scaffold
/// context plus the RBAC tables the generated `role_allows` ranks with.
#[derive(serde::Serialize)]
struct PermissionContext<'a> {
    #[serde(flatten)]
    base: &'a ScaffoldContext,
    roles_hierarchy: Vec<String>,
    default_hierarchy: bool,
    default_minima: Vec<(String, String)>,
    resource_minima: Vec<ResourceMinimum>,
}

/// One configured `permissions.min_roles` entry, keyed by the guard's
/// resource string (`{domain}:{path_segment}`, the router's own segment).
#[derive(serde::Serialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResourceMinimum {
    pub resource: String,
    pub action: String,
    pub min_role: String,
}

/// Every entity that configures `permissions.min_roles`, projected onto the
/// guard's resource strings (sorted, deterministic). Entities without the
/// table use the defaults and need no entry.
pub(crate) async fn configured_resource_minima(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    generation_order: &[GenerationEntry],
) -> Result<Vec<ResourceMinimum>> {
    let mut minima = Vec::new();
    for entry in generation_order {
        let Some(ec) = config
            .domains
            .get(&entry.domain)
            .and_then(|d| d.get_entity_config(&entry.schema_title))
        else {
            continue;
        };
        if ec.permissions.min_roles.is_none() {
            continue;
        }
        let Some(schema) = db.get_schema(&entry.schema_title).await? else {
            continue;
        };
        let segment = crate::api::api_model::resolve_path_segment(Some(ec), &schema);
        for (action, min_role) in ec.permissions.role_minima() {
            minima.push(ResourceMinimum {
                resource: format!("{}:{segment}", entry.domain),
                action,
                min_role,
            });
        }
    }
    minima.sort_by(|a, b| (&a.resource, &a.action).cmp(&(&b.resource, &b.action)));
    minima.dedup();
    Ok(minima)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx() -> ScaffoldContext {
        ScaffoldContext {
            app_name: "onboarding-app".to_string(),
            grant_schemas: vec![
                "common".to_string(),
                "compliance".to_string(),
                "core".to_string(),
            ],
            domains: vec![ScaffoldDomain {
                name: "core".to_string(),
                label: "Core".to_string(),
                postgres_schema: "core".to_string(),
                entities: vec![ScaffoldEntity {
                    name: "CaseStatusChanged".to_string(),
                    module_name: "case_status_changed".to_string(),
                    domain: "core".to_string(),
                    table_name: "case_status_changed".to_string(),
                    has_commands: true,
                    append_only: true,
                    has_query_hooks: true,
                }],
                has_custom_routes: false,
                atproto_nsids: vec![],
                has_manual_functions: false,
                has_external_functions: false,
                media: None,
            }],
            codegraph_workflow_path: String::new(),
            type_contracts_path: String::new(),
            domain_types_path: String::new(),
            hooks_api_path: String::new(),
            extensions_path: String::new(),
            app_config_path: String::new(),
            decision_engine_path: String::new(),
            has_webhooks: false,
            has_reports: false,
            has_grpc: false,
            has_atproto: false,
            has_fern: false,
            has_cli: false,
            has_test_gen: false,
            has_auth_rate_limit: false,
            has_admin_cli: false,
            has_labels: false,
            has_seed: false,
            has_events: false,
            has_cases: false,
            has_auth_routes: false,
            has_case_decisions: false,
            has_ddd_decisions: false,
            has_function_events: false,
            has_media: false,
            has_machine_guards: false,
            seed_crate_path: String::new(),
            migration_strategy: "sea-orm".to_string(),
        }
    }

    fn tera() -> tera::Tera {
        crate::template_engine::create_tera(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("templates"),
        )
        .unwrap()
    }

    #[test]
    fn api_key_migration_schema_list_is_dynamic() {
        let sql = render_template_with_project(
            &tera(),
            "db/api_key_migration.tera",
            &test_ctx(),
            &crate::ProjectConfig::default(),
        )
        .unwrap();
        assert!(sql.contains("'compliance'"), "dynamic schema list");
        assert!(sql.contains("'core'"));
        assert!(
            !sql.contains("'recruiting'"),
            "hardcoded HR schema list must be gone"
        );
    }

    #[test]
    fn app_user_grants_cover_schemas_and_pgmq() {
        let sql = render_template_with_project(
            &tera(),
            "db/app_user_grants.tera",
            &test_ctx(),
            &crate::ProjectConfig::default(),
        )
        .unwrap();
        for schema in ["common", "compliance", "core"] {
            assert!(
                sql.contains(&format!("'{}'", schema)),
                "missing schema {schema} in grant_schemas array"
            );
        }
        assert!(sql.contains("GRANT USAGE ON SCHEMA %I TO app_user"));
        assert!(sql.contains("GRANT USAGE ON SCHEMA pgmq TO app_user"));
        assert!(sql.contains("pgmq.q_events_core"));
    }

    #[test]
    fn app_user_grants_revoke_mutation_for_append_only() {
        let sql = render_template_with_project(
            &tera(),
            "db/app_user_grants.tera",
            &test_ctx(),
            &crate::ProjectConfig::default(),
        )
        .unwrap();
        assert!(sql.contains("REVOKE UPDATE, DELETE ON core.case_status_changed FROM app_user"));
    }

    /// The emitted `build.rs` must put the protobuf well-known-types include
    /// dir on `tonic_build`'s include path (issue #793): the generated protos
    /// import `google/protobuf/{timestamp,struct,empty}.proto`, and a distro
    /// protoc only ships those under its own include dir.
    #[test]
    fn grpc_build_rs_puts_the_well_known_types_include_on_the_compile_path() {
        let mut ctx = test_ctx();
        ctx.has_grpc = true;
        let script = render_template_with_project(
            &tera(),
            "scaffold/build_rs.tera",
            &ctx,
            &crate::ProjectConfig::default(),
        )
        .unwrap();
        assert!(
            script.contains("well_known_types_include()"),
            "build.rs must discover the WKT include dir:\n{script}"
        );
        assert!(
            script.contains("\"/usr/include\"") && script.contains("\"/usr/local/include\""),
            "build.rs must fall back to the standard include dirs:\n{script}"
        );
        assert!(
            script.contains("PROTOC_INCLUDE"),
            "build.rs must honour PROTOC_INCLUDE:\n{script}"
        );
        assert!(
            script.contains("tonic_prost_build::configure()")
                && script.contains("compile_protos(&protos, &includes)"),
            "the discovered include must reach tonic_prost_build:\n{script}"
        );

        // Flag-off: the grpc branch is not rendered at all.
        let off = render_template_with_project(
            &tera(),
            "scaffold/build_rs.tera",
            &test_ctx(),
            &crate::ProjectConfig::default(),
        )
        .unwrap();
        assert!(!off.contains("well_known_types_include"));
        assert!(!off.contains("tonic_prost_build"));
    }

    /// Issue #857: the key-kind migration renders per mode, and the live DB
    /// leg (`codegraph-ops` `authz_contract`) applies exactly the delegated
    /// render from a committed fixture, held byte-equal here. Re-bless with
    /// `API_KEY_KINDS_BLESS=1`.
    #[test]
    fn api_key_kinds_migration_mints_per_mode_and_matches_the_live_fixture() {
        let render = |mode: crate::profile::ApiKeyMode| {
            let mut project = crate::ProjectConfig::default();
            project.codegen.api_key_mode = mode;
            render_template_with_project(
                &tera(),
                "db/api_key_kinds_migration.tera",
                &test_ctx(),
                &project,
            )
            .unwrap()
        };
        let delegated = render(crate::profile::ApiKeyMode::Delegated);
        let per_key = render(crate::profile::ApiKeyMode::PerKey);
        assert!(
            delegated
                .contains("p_organization_id, p_name, p_scopes, p_expires_at,\n        'human'")
        );
        assert!(
            per_key.contains("p_organization_id, p_name, p_scopes, p_expires_at,\n        'agent'")
        );
        for sql in [&delegated, &per_key] {
            assert!(sql.contains("ADD COLUMN IF NOT EXISTS session_kind"));
            assert!(sql.contains("FUNCTION public.verify_api_key_context(p_key TEXT)"));
        }
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codegraph-ops/tests/fixtures/api_key_kinds_delegated.sql");
        if std::env::var_os("API_KEY_KINDS_BLESS").is_some() {
            std::fs::write(&fixture, &delegated).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(&fixture).unwrap_or_default(),
            delegated,
            "the authz_contract key-kind fixture drifted from \
             db/api_key_kinds_migration.tera (re-bless with API_KEY_KINDS_BLESS=1)"
        );
    }

    /// Issue #1092: the active-organization migration — the two-argument
    /// `resolve_jwt_context`, the deterministic default org and the
    /// memberships list — is the file the `authz_contract` live lane
    /// applies; the committed fixture cannot drift from the template.
    #[test]
    fn active_org_migration_matches_the_live_fixture() {
        let sql = render_template_with_project(
            &tera(),
            "db/active_org_migration.tera",
            &test_ctx(),
            &crate::ProjectConfig::default(),
        )
        .unwrap();
        for function in [
            "FUNCTION public.resolve_user_org(p_user_id uuid)",
            "FUNCTION public.resolve_jwt_context_for_org(p_user_id uuid, p_org_id uuid)",
            "FUNCTION public.list_user_memberships()",
            "REVOKE ALL ON FUNCTION public.resolve_jwt_context_for_org(uuid, uuid) FROM PUBLIC",
        ] {
            assert!(sql.contains(function), "missing {function}");
        }
        // The default org no longer depends on the role (the `'member'`
        // tie-break moved a user's requests on a role change) and ends on a
        // unique key.
        assert!(!sql.contains("account_role = 'member'"), "{sql}");
        assert!(sql.contains("a.created_at ASC,\n    a.id ASC"), "{sql}");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codegraph-ops/tests/fixtures/active_org.sql");
        if std::env::var_os("ACTIVE_ORG_BLESS").is_some() {
            std::fs::write(&fixture, &sql).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(&fixture).unwrap_or_default(),
            sql,
            "the authz_contract active-org fixture drifted from \
             db/active_org_migration.tera (re-bless with ACTIVE_ORG_BLESS=1)"
        );
    }

    /// Issue #1097: the identity migration (`0017`) and the directory
    /// tenancy migration (`0018`) are the files the `authz_contract` live
    /// lane applies — the committed fixtures cannot drift from the templates.
    #[test]
    fn identity_migrations_match_the_live_fixtures() {
        let rbac: codegraph_config::config::RbacConfig =
            toml::from_str("roles_hierarchy = [\"owner\", \"manager\", \"member\", \"employee\"]")
                .unwrap();
        let mut project = crate::ProjectConfig::default();
        project.codegen.tenancy_provider = crate::profile::TenancyProvider::Directory;
        let files = crate::db::identity_migrations(
            &tera(),
            &project,
            std::path::Path::new("out"),
            Some(&rbac),
        )
        .unwrap();
        assert_eq!(files.len(), 2, "directory emits 0017 and 0018");
        assert!(files[0].path.ends_with(crate::db::IDENTITY_MIGRATION));
        assert!(
            files[1]
                .path
                .ends_with(crate::db::TENANCY_DIRECTORY_MIGRATION)
        );
        assert!(files[0].content.contains(
            "FUNCTION platform.resolve_session(\n    p_issuer text,\n    p_subject text,"
        ));
        assert!(
            files[1]
                .content
                .contains("CHECK (role IN ('owner', 'manager', 'member', 'employee'))")
        );
        // The default provider emits 0017 only.
        let basejump = crate::db::identity_migrations(
            &tera(),
            &crate::ProjectConfig::default(),
            std::path::Path::new("out"),
            None,
        )
        .unwrap();
        assert_eq!(basejump.len(), 1);
        assert_eq!(basejump[0].content, files[0].content);

        let bless = std::env::var_os("IDENTITY_BLESS").is_some();
        for (file, name) in [
            (&files[0], "identity.sql"),
            (&files[1], "tenancy_directory.sql"),
        ] {
            let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../codegraph-ops/tests/fixtures")
                .join(name);
            if bless {
                std::fs::write(&fixture, &file.content).unwrap();
            }
            assert_eq!(
                std::fs::read_to_string(&fixture).unwrap_or_default(),
                file.content,
                "the authz_contract fixture {name} drifted from its template \
                 (re-bless with IDENTITY_BLESS=1)"
            );
        }
    }

    /// Issue #993: the API-key admin migration (list / revoke / mint with
    /// the scope-subset check) is the file the `authz_contract` live lane
    /// applies — the committed fixture cannot drift from the template.
    #[test]
    fn api_key_admin_migration_matches_the_live_fixture() {
        let sql = render_template_with_project(
            &tera(),
            "db/api_key_admin_migration.tera",
            &test_ctx(),
            &crate::ProjectConfig::default(),
        )
        .unwrap();
        for function in [
            "FUNCTION public.list_api_keys()",
            "FUNCTION public.revoke_api_key(p_id UUID)",
            "FUNCTION public.mint_api_key(",
            "FUNCTION api_keys_private.scope_covered(p_held JSONB, p_scope JSONB)",
        ] {
            assert!(sql.contains(function), "missing {function}");
        }
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codegraph-ops/tests/fixtures/api_key_admin.sql");
        if std::env::var_os("API_KEY_ADMIN_BLESS").is_some() {
            std::fs::write(&fixture, &sql).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(&fixture).unwrap_or_default(),
            sql,
            "the authz_contract API-key admin fixture drifted from \
             db/api_key_admin_migration.tera (re-bless with API_KEY_ADMIN_BLESS=1)"
        );
    }
}

#[cfg(test)]
mod postgres_schema_source_tests {
    use super::*;

    /// Issue #702: the domain key is the single Postgres schema source of
    /// truth. The scaffold context's `postgres_schema` field keeps its name
    /// (template variable unchanged), but it is populated from the DOMAIN
    /// key — the grants SQL must grant on the schema the DDL actually
    /// created the tables in.
    #[tokio::test]
    async fn scaffold_domains_carry_the_domain_key_as_the_postgres_schema() {
        let config: DomainConfig = toml::from_str(
            r#"
[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core_legacy"
custom_routes = true
"#,
        )
        .expect("config");
        let engine = codegraph_core::mock::MockEngine::builder().build();
        let empty: Vec<GenerationEntry> = vec![];

        let domains = build_scaffold_domains(&engine, &config, &empty)
            .await
            .expect("scaffold domains");
        let core = domains
            .iter()
            .find(|d| d.name == "core")
            .expect("the custom-routes domain is included");
        assert_eq!(
            core.postgres_schema, "core",
            "the DOMAIN key wins (#702) — the grants plane must not grant on a schema \
             the DDL never created"
        );
        assert_ne!(core.postgres_schema, "core_legacy");
    }
}
