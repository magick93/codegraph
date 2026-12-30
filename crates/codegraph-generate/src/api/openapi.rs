use crate::ProjectConfig;
use crate::resolved_entity::ResolvedEntity;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::GenerationEntry;
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};
use codegraph_config::DomainConfig;
use codegraph_naming;

use super::api_model::{resolve_entity_operations, resolve_path_segment_with_config};

/// Context for the combined "All" OpenAPI spec (`openapi_all.tera`).
#[derive(Debug, Serialize)]
pub struct OpenApiContext {
    pub title: String,
    pub version: String,
    pub domains: Vec<OpenApiDomain>,
    /// Modeled DTO boundaries (DD3, issue #667) — registered as component
    /// schemas beside the entity DTOs. (NO skip_serializing_if — the Tera
    /// context needs the empty vec.)
    pub dto_boundaries: Vec<OpenApiBoundary>,
    /// The embedded cases (issue #874): non-empty ⇒ the case API paths and
    /// schemas register once (the routes take the case name as a path
    /// parameter). Monolith only — the case plane is not emitted under the
    /// workers topology. (NO skip_serializing_if.)
    pub cases: Vec<OpenApiCase>,
    /// The identity + API-key admin routes are mounted (issue #993).
    pub auth_routes: bool,
    /// The separation-of-duties routes (issue #968) are served with them.
    pub separation_of_duties: bool,
    /// The webhook management handlers, as paths below `crate::` (issue
    /// #1135). No domain owns them, so only this document lists them. Empty
    /// when the app does not mount them. (NO skip_serializing_if.)
    pub webhook_paths: Vec<String>,
}

/// One embedded case documented by the case API (issue #874).
#[derive(Debug, Clone, Serialize)]
pub struct OpenApiCase {
    /// The case name.
    pub name: String,
    /// The owning `.ddd` module — the domain document that registers it.
    pub module: String,
}

/// One modeled DTO boundary registered as a utoipa component schema.
#[derive(Debug, Clone, Serialize)]
pub struct OpenApiBoundary {
    /// The boundary name (the generated Rust type).
    pub name: String,
    /// The `.ddd` module's snake_case file stem in `src/dto/`.
    pub module: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenApiDomain {
    pub name: String,
    pub label: String,
    pub tier: String,
    pub entities: Vec<OpenApiEntity>,
    /// HTTP-exposed modeled functions (issue #337 B1) — registered as
    /// utoipa paths + schemas from `functions_api.rs`. Empty unless a
    /// `[functions]` binding sets `exposure = "http"` (byte-identity).
    /// (NO skip_serializing_if — the Tera context needs the empty vec.)
    pub functions: Vec<OpenApiFunction>,
    /// Service-op action endpoints (issue #590). Child entities register
    /// too — their utoipa paths nest under the parent. (NO
    /// skip_serializing_if — the Tera context needs the empty vec.)
    pub service_ops: Vec<OpenApiServiceOp>,
    /// Handlers to register beside the ones the entity flags name, as paths
    /// below `crate::` (issue #1135). (NO skip_serializing_if.)
    pub extra_paths: Vec<String>,
}

/// One HTTP-exposed function's OpenAPI registration context.
#[derive(Debug, Clone, Serialize)]
pub struct OpenApiFunction {
    /// The handler fn name (snake_case) in `functions_api.rs`.
    pub fn_name: String,
    /// The `{Fn}Request` schema struct.
    pub request: String,
    /// The `{Fn}Response` schema struct.
    pub response: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenApiEntity {
    pub entity_name: String,
    pub module_name: String,
    pub path_segment: String,
    pub tag: String,
    pub has_create: bool,
    pub has_read: bool,
    pub has_update: bool,
    pub has_delete: bool,
    pub has_list: bool,
    /// Media route fields that emit an app-plane handler module for this
    /// entity — `src/api/{domain}/media_{module_name}_{field}.rs` (issue
    /// #704). Resolved through the router's own `media_route_surface`, so
    /// the documented paths and the mounted ones cannot drift. Empty when
    /// the domain declares no `[media]`, or is `client-direct` (no
    /// app-plane route). (NO skip_serializing_if — the Tera context needs
    /// the empty vec.)
    pub media_fields: Vec<String>,
    /// The machine read-model route (issue #817): the entity binds an
    /// artifact machine, so the `get_machine` path + its schemas register
    /// in this document. Resolved through the router's own helper, so the
    /// documented paths and the mounted ones cannot drift.
    pub has_machine: bool,
    /// Restore/purge (issue #1049 slice B), registered as they mount (the
    /// router's `mounted_lifecycle_ops`, nested children since #1063).
    pub lifecycle_ops: crate::lifecycle_ops::LifecycleOps,
    /// `upload_mode = "presigned"` ⇒ the media module exposes `presign`;
    /// otherwise (`through-app`) it exposes the multipart `upload`. Both
    /// always expose `display`/`remove`. Resolved through
    /// `media_upload_mode`, the helper the router template branches on.
    pub media_mode_presigned: bool,
}

/// Context for a single-domain OpenAPI spec (`openapi_domain.tera`).
#[derive(Debug, Serialize)]
pub struct PerDomainOpenApiContext {
    pub title: String,
    pub version: String,
    pub domain_name: String,
    pub domain_label: String,
    pub entities: Vec<OpenApiEntity>,
    /// Modeled DTO boundaries (DD3, issue #667) — documented in every
    /// domain document because a boundary is application-scoped, not
    /// domain-scoped. (NO skip_serializing_if.)
    pub dto_boundaries: Vec<OpenApiBoundary>,
    /// HTTP-exposed modeled functions (issue #337 B1). Empty unless a
    /// `[functions]` binding opts in.
    /// (NO skip_serializing_if — the Tera context needs the empty vec.)
    pub functions: Vec<OpenApiFunction>,
    /// Service-op action endpoints (issue #590). Child entities register
    /// too — their utoipa paths nest under the parent. (NO
    /// skip_serializing_if — the Tera context needs the empty vec.)
    pub service_ops: Vec<OpenApiServiceOp>,
    /// The embedded cases this domain's module owns (issue #874). (NO
    /// skip_serializing_if.)
    pub cases: Vec<OpenApiCase>,
    /// The document lives at a worker crate's root (issue #1130) and brings
    /// its own security modifier.
    pub worker: bool,
    /// Handlers to register beside the ones the entity flags name, as paths
    /// below `crate::`.
    pub extra_paths: Vec<String>,
}

/// One service-op action endpoint registered in the per-domain OpenAPI
/// spec (paths only — the request body is empty; identity rides the path).
#[derive(Debug, Clone, Serialize)]
pub struct OpenApiServiceOp {
    /// Handler fn name (`service_op_{snake}`).
    pub fn_name: String,
    /// The owning entity's module (`pg_table_name`) — the handler module.
    pub module: String,
}

/// Context for the API catalog handler (`openapi_catalog.tera`).
#[derive(Debug, Serialize)]
pub struct ApiCatalogContext {
    pub domains: Vec<ApiCatalogDomain>,
}

#[derive(Debug, Serialize)]
pub struct ApiCatalogDomain {
    pub name: String,
    pub label: String,
    pub spec_url: String,
    pub docs_url: String,
    pub entity_count: usize,
}

pub struct OpenApiGenerator {
    output_dir: PathBuf,
    boundaries: crate::ddd::dto_boundaries::BoundaryIndexCache,
    /// The app mounts the webhook management API.
    webhooks: bool,
}

/// The media route surface an entity DOCUMENTS (issue #704): the publisher's
/// counterpart to `router.tera`'s mount. Both sides read the same two plan
/// helpers — `media_route_surface` (the mode-gated field list) and
/// `media_upload_mode` (presign vs multipart) — so the documented paths and
/// the served routes cannot drift. The run path already hard-failed a broken
/// media config in the driver's pre-generation pass, and the router treats a
/// plan error the same way (skip the surface), so this follows suit.
async fn resolve_media_surface(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain_name: &str,
    entity_title: &str,
) -> (Vec<String>, bool) {
    let surface = crate::media::plan::media_route_surface(db, config, domain_name, entity_title)
        .await
        .unwrap_or_default();
    let presigned = crate::media::plan::media_upload_mode(config, domain_name)
        .is_some_and(|mode| mode == codegraph_core::types::UploadMode::Presigned);
    (surface.fields, presigned)
}

impl OpenApiGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            boundaries: crate::ddd::dto_boundaries::BoundaryIndexCache::new(),
            output_dir: output_dir.to_path_buf(),
            webhooks: false,
        }
    }

    /// Document the webhook management routes (issue #1135). The registry
    /// passes the decision that mounts them.
    pub fn with_webhooks(mut self, webhooks: bool) -> Self {
        self.webhooks = webhooks;
        self
    }
}

#[async_trait]
impl GlobalGenerator for OpenApiGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::OpenApi
    }

    #[expect(
        clippy::too_many_lines,
        reason = "straight-line assembly of one render context"
    )]
    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        generation_order: &[GenerationEntry],
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        // A worker crate carries its own document, which the worker scaffold
        // emits (issue #1130): no crate compiles the output root there.
        if project.is_workers_topology() {
            return Ok(Vec::new());
        }

        let generation_order = &crate::plain_enum::with_api(db, generation_order).await?;

        // Build a per-domain set of entities from the generation order.
        // An entity listed in domains.toml for domain X is only included if the
        // generation order also places it in domain X (the graph may assign it to
        // a different domain based on the schema file's directory).
        let mut entities_per_domain: std::collections::HashMap<
            &str,
            std::collections::HashSet<&str>,
        > = std::collections::HashMap::new();
        for entry in generation_order {
            entities_per_domain
                .entry(entry.domain.as_str())
                .or_default()
                .insert(entry.schema_title.as_str());
        }

        let mut domains = Vec::new();

        // HTTP-exposed functions per domain (issue #337 B1). Empty unless a
        // `[functions]` binding opts in — the standing byte-identity default.
        let mut functions_per_domain: std::collections::BTreeMap<String, Vec<OpenApiFunction>> =
            Default::default();
        // Service-op action endpoints per domain (issue #590). Iterated in
        // GENERATION ORDER — not the config `entities` lists, which are
        // empty in mox-first runs (author-declarative mox), silently
        // registering no service ops there. Child entities register too
        // (their utoipa paths nest under the parent). Lowering refusals
        // propagate as config errors.
        let mut service_ops_per_domain: std::collections::BTreeMap<String, Vec<OpenApiServiceOp>> =
            Default::default();
        for entry in generation_order {
            if !config.domains.contains_key(entry.domain.as_str()) {
                continue;
            }
            for op in crate::ddd::service_ops::routes_for_entity(
                db,
                config,
                &entry.domain,
                &entry.schema_title,
                &crate::ddd::service_ops::BodyRenderContext::from_project(project)
                    .with_boundary_cache(self.boundaries.clone()),
            )
            .await
            .map_err(codegraph_core::error::Error::Config)?
            {
                let module = db
                    .get_schema_in_domain(&entry.schema_title, &entry.domain)
                    .await
                    .ok()
                    .flatten()
                    .map(|schema| schema.pg_table_name())
                    .unwrap_or_default();
                service_ops_per_domain
                    .entry(entry.domain.clone())
                    .or_default()
                    .push(OpenApiServiceOp {
                        fn_name: op.fn_name,
                        module,
                    });
            }
        }

        for (domain, function) in documented_functions(db, config).await? {
            functions_per_domain
                .entry(domain)
                .or_default()
                .push(function);
        }

        for (domain_name, domain_entry) in &config.domains {
            let domain_entities = entities_per_domain
                .get(domain_name.as_str())
                .cloned()
                .unwrap_or_default();
            let mut entities = Vec::new();
            let norm = |s: &str| -> String { s.chars().filter(|c| !c.is_whitespace()).collect() };
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
            for entity_name in &domain_entry.entities {
                // The generation-order titles may differ from the domains.toml
                // entity names only by whitespace (e.g. title "Campaign Type"
                // vs entity "CampaignType"). Match on a normalized key so every
                // configured entity gets an OpenAPI spec, and resolve the schema
                // by its real title (get_schema_in_domain is title-keyed).
                let Some(title) = domain_entities
                    .iter()
                    .find(|t| norm(t) == norm(entity_name.as_str()))
                else {
                    continue;
                };
                seen.insert(norm(title));
                if let Some(entity) = ResolvedEntity::find(db, config, domain_name, title).await? {
                    let schema = &entity.schema;
                    let entity_cfg = entity.config;
                    let operations = &entity.operations;
                    let (media_fields, media_mode_presigned) =
                        resolve_media_surface(db, config, domain_name, title).await;

                    entities.push(OpenApiEntity {
                        entity_name: schema.rust_type_name().clone(),
                        module_name: schema.pg_table_name().clone(),
                        path_segment: entity.path_segment.clone(),
                        tag: schema.rust_type_name().clone(),
                        has_create: operations.contains(&"create".to_string()),
                        has_read: operations.contains(&"read".to_string()),
                        has_update: operations.contains(&"update".to_string()),
                        has_delete: operations.contains(&"delete".to_string()),
                        has_list: operations.contains(&"list".to_string()),
                        media_fields,
                        // The router's own expression (issues #817 + #824):
                        // the `/machine` route exists only where the read
                        // model has a loader, so the
                        // document never lists a path the router does not
                        // mount.
                        has_machine: crate::machines::machine_read_model_surface_for_entity(
                            db,
                            config,
                            domain_name,
                            title,
                            entity_cfg
                                .and_then(|ec| ec.workflow.as_ref())
                                .map(|wf| wf.status_field.as_str()),
                        )
                        .await
                        .is_some(),
                        lifecycle_ops: crate::lifecycle_ops::mounted_lifecycle_ops(
                            db,
                            config,
                            domain_name,
                            title,
                        )
                        .await?,
                        media_mode_presigned,
                    });
                }
            }

            // Domains whose schemas are not listed in domains.toml `entities`
            // (e.g. VO/codelist-only domains like a `common` domain with
            // `entities = []`) still get scaffold routes, handlers and — per
            // server.tera's per-domain loop — an OpenAPI doc reference. Emit
            // entities for them from the generation order so the referenced
            // `{Domain}ApiDoc` actually exists; they run with default
            // entity config, mirroring how their handlers are generated.
            let mut unlisted: Vec<&str> = domain_entities
                .iter()
                .filter(|t| !seen.contains(&norm(t)))
                .copied()
                .collect();
            unlisted.sort_unstable();
            for title in unlisted {
                let Ok(Some(schema)) = db.get_schema_in_domain(title, domain_name).await else {
                    continue;
                };
                let operations = resolve_entity_operations(db, config, domain_name, title).await;
                let (media_fields, media_mode_presigned) =
                    resolve_media_surface(db, config, domain_name, title).await;
                entities.push(OpenApiEntity {
                    entity_name: schema.rust_type_name().clone(),
                    module_name: schema.pg_table_name().clone(),
                    path_segment: resolve_path_segment_with_config(None, &schema, config),
                    tag: schema.rust_type_name().clone(),
                    has_create: operations.contains(&"create".to_string()),
                    has_read: operations.contains(&"read".to_string()),
                    has_update: operations.contains(&"update".to_string()),
                    has_delete: operations.contains(&"delete".to_string()),
                    has_list: operations.contains(&"list".to_string()),
                    media_fields,
                    // The router's own expression (issues #817 + #824) — see
                    // the configured-entity arm above.
                    has_machine: crate::machines::machine_read_model_surface_for_entity(
                        db,
                        config,
                        domain_name,
                        title,
                        domain_entry
                            .get_entity_config(title)
                            .and_then(|ec| ec.workflow.as_ref())
                            .map(|wf| wf.status_field.as_str()),
                    )
                    .await
                    .is_some(),
                    lifecycle_ops: crate::lifecycle_ops::mounted_lifecycle_ops(
                        db,
                        config,
                        domain_name,
                        title,
                    )
                    .await?,
                    media_mode_presigned,
                });
            }

            let functions = functions_per_domain
                .remove(domain_name.as_str())
                .unwrap_or_default();
            let service_ops = service_ops_per_domain
                .remove(domain_name.as_str())
                .unwrap_or_default();
            if !entities.is_empty() || !functions.is_empty() || !service_ops.is_empty() {
                let router =
                    domain_router(db, config, generation_order, project, domain_name).await?;
                domains.push(OpenApiDomain {
                    name: domain_name.clone(),
                    label: domain_entry.label.clone(),
                    tier: domain_entry.tier.clone(),
                    entities,
                    functions,
                    service_ops,
                    extra_paths: unlisted_paths(domain_name, &router),
                });
            }
        }

        // Sort domains for deterministic output
        domains.sort_by(|a, b| a.name.cmp(&b.name));

        let dto_boundaries = documented_boundaries(db).await?;

        // The case API (issue #874): documented exactly where the case
        // runtime generator emits it.
        let cases: Vec<OpenApiCase> = crate::cases::collect_case_specs(db)
            .await?
            .into_iter()
            .map(|spec| OpenApiCase {
                name: spec.name,
                module: spec.module,
            })
            .collect();

        let openapi_dir = self.output_dir.join("src").join("api").join("openapi");
        let mut files = Vec::new();

        // 1. Shared security modifier
        let empty_ctx: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let security_content =
            render_template_with_project(tera, "api/openapi_security.tera", &empty_ctx, project)?;
        files.push(GeneratedFile {
            path: openapi_dir.join("security.rs"),
            content: security_content,
        });

        // 2. Combined "All" spec
        let all_ctx = OpenApiContext {
            title: project.identity.api_title.clone(),
            version: project.identity.api_version.clone(),
            domains: domains.clone(),
            dto_boundaries: dto_boundaries.clone(),
            cases: cases.clone(),
            auth_routes: project.auth_api_routes_enabled(),
            separation_of_duties: project.auth_api_routes_enabled()
                && !crate::separation_of_duties::rules(config.rbac.as_ref()).is_empty(),
            webhook_paths: if self.webhooks {
                webhook_paths()
            } else {
                Vec::new()
            },
        };
        let all_content =
            render_template_with_project(tera, "api/openapi_all.tera", &all_ctx, project)?;
        files.push(GeneratedFile {
            path: openapi_dir.join("all.rs"),
            content: all_content,
        });

        // 3. Per-domain specs
        for domain in &domains {
            let ctx = PerDomainOpenApiContext {
                title: format!("{} — {}", project.identity.api_title, domain.label),
                version: project.identity.api_version.clone(),
                domain_name: domain.name.clone(),
                domain_label: domain.label.clone(),
                entities: domain.entities.clone(),
                functions: domain.functions.clone(),
                service_ops: domain.service_ops.clone(),
                dto_boundaries: dto_boundaries.clone(),
                cases: cases
                    .iter()
                    .filter(|case| case.module == domain.name)
                    .cloned()
                    .collect(),
                worker: false,
                extra_paths: domain.extra_paths.clone(),
            };
            let content =
                render_template_with_project(tera, "api/openapi_domain.tera", &ctx, project)?;
            files.push(GeneratedFile {
                path: openapi_dir.join(format!("{}.rs", domain.name)),
                content,
            });
        }

        // 4. API catalog handler
        let catalog_ctx = ApiCatalogContext {
            domains: domains
                .iter()
                .map(|d| ApiCatalogDomain {
                    name: d.name.clone(),
                    label: d.label.clone(),
                    spec_url: format!("/api-docs/{}/openapi.json", d.name),
                    docs_url: format!("/swagger-ui/?urls.primaryName={}", d.label),
                    entity_count: d.entities.len(),
                })
                .collect(),
        };
        let catalog_content =
            render_template_with_project(tera, "api/openapi_catalog.tera", &catalog_ctx, project)?;
        files.push(GeneratedFile {
            path: openapi_dir.join("catalog.rs"),
            content: catalog_content,
        });

        // 5. Module declaration file (mod.rs)
        // Explicit rather than relying on generate_mod_files_recursive so the
        // generator is self-documenting about what it produces.
        let mut mod_lines = vec![
            "//! Per-domain OpenAPI specifications and API catalog.".to_string(),
            format!(
                "//! Generated by {} . DO NOT EDIT.",
                project.identity.generator_name
            ),
            String::new(),
            "pub mod all;".to_string(),
            "pub mod catalog;".to_string(),
            "pub mod security;".to_string(),
        ];
        for domain in &domains {
            mod_lines.push(format!("pub mod {};", domain.name));
        }
        mod_lines.push(String::new());
        files.push(GeneratedFile {
            path: openapi_dir.join("mod.rs"),
            content: mod_lines.join("\n"),
        });

        Ok(files)
    }
}

/// Modeled DTO boundaries (DD3, issue #667): application-scoped, so every
/// document registers the same component schemas.
async fn documented_boundaries(db: &dyn GraphQuerier) -> Result<Vec<OpenApiBoundary>> {
    Ok(
        crate::ddd::dto_boundaries::DtoBoundaryIndex::from_models(&db.get_ddd_models().await?)
            .shapes()
            .map(|shape| OpenApiBoundary {
                name: shape.name.clone(),
                module: codegraph_naming::to_snake_case(&shape.module),
            })
            .collect(),
    )
}

/// The HTTP-exposed modeled functions (issue #337 B1), each with its domain.
async fn documented_functions(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
) -> Result<Vec<(String, OpenApiFunction)>> {
    Ok(crate::ddd::functions_api::bound_functions(db, config)
        .await?
        .into_iter()
        .filter(|bound| bound.is_http())
        .filter_map(|bound| {
            let function = OpenApiFunction {
                fn_name: crate::ddd::functions_api::fn_snake(&bound.node.name),
                request: crate::ddd::functions_api::request_struct(&bound.node.name),
                response: crate::ddd::functions_api::response_struct(&bound.node.name),
            };
            Some((bound.node.domain?, function))
        })
        .collect())
}

/// The context the domain's router renders from. A document reads it, so a
/// route cannot be mounted and left out.
async fn domain_router(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    generation_order: &[GenerationEntry],
    project: &ProjectConfig,
    domain: &str,
) -> Result<super::router::RouterContext> {
    let titles: Vec<String> = generation_order
        .iter()
        .filter(|entry| entry.domain == domain)
        .map(|entry| entry.schema_title.clone())
        .collect();
    super::router::build_router_context(db, domain, &titles, config, &[], project).await
}

/// The webhook management handlers (`webhook/api_router.tera` and
/// `webhook/api_router_cornucopia.tera`).
/// The router's `/_dispatch` test pump is internal and stays out.
const WEBHOOK_HANDLERS: [&str; 11] = [
    "list_endpoints",
    "create_endpoint",
    "get_endpoint",
    "update_endpoint",
    "delete_endpoint",
    "rotate_secret",
    "list_subscriptions",
    "create_subscription",
    "delete_subscription",
    "list_deliveries",
    "retry_delivery",
];

/// One domain worker's document, `workers/{domain}/src/openapi.rs` (issue
/// #1130). `webhooks` adds the webhook management routes: the gateway forwards
/// them to one worker, which documents them.
pub(crate) async fn worker_document(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    generation_order: &[GenerationEntry],
    tera: &tera::Tera,
    project: &ProjectConfig,
    domain: &str,
    webhooks: bool,
) -> Result<String> {
    let router = domain_router(db, config, generation_order, project, domain).await?;

    let mut extra_paths = unlisted_paths(domain, &router);
    let mut service_ops = Vec::new();
    for entity in &router.entities {
        service_ops.extend(entity.service_ops.iter().map(|op| OpenApiServiceOp {
            fn_name: op.fn_name.clone(),
            module: entity.module_name.clone(),
        }));
    }
    if webhooks {
        extra_paths.extend(webhook_paths());
    }

    let label = config
        .domains
        .get(domain)
        .map_or(domain, |entry| entry.label.as_str());
    let ctx = PerDomainOpenApiContext {
        title: format!("{} — {label}", project.identity.api_title),
        version: project.identity.api_version.clone(),
        domain_name: domain.to_string(),
        domain_label: label.to_string(),
        entities: router.entities.iter().map(documented_entity).collect(),
        functions: documented_functions(db, config)
            .await?
            .into_iter()
            .filter(|(owner, _)| owner == domain)
            .map(|(_, function)| function)
            .collect(),
        service_ops,
        dto_boundaries: documented_boundaries(db).await?,
        // The case API is not Rust there (issue #917).
        cases: Vec::new(),
        worker: true,
        extra_paths,
    };
    render_template_with_project(tera, "api/openapi_domain.tera", &ctx, project)
}

fn webhook_paths() -> Vec<String> {
    WEBHOOK_HANDLERS
        .iter()
        .map(|handler| format!("webhook_api::{handler}"))
        .collect()
}

/// [`unlisted_handlers`] of every entity the domain mounts, as paths below
/// `crate::`.
fn unlisted_paths(domain: &str, router: &super::router::RouterContext) -> Vec<String> {
    router
        .entities
        .iter()
        .flat_map(|entity| {
            unlisted_handlers(entity)
                .into_iter()
                .map(move |handler| format!("api::{domain}::{}_{handler}", entity.module_name))
        })
        .chain(
            router
                .has_operations
                .then_some(["get_operation", "cancel_operation"])
                .into_iter()
                .flatten()
                .map(|handler| format!("api::{domain}::operations::{handler}")),
        )
        .collect()
}

/// The handlers `api/router.tera` mounts for an entity that no
/// [`OpenApiEntity`] flag names, as `{module suffix}::{fn}`.
fn unlisted_handlers(entity: &super::router::RouterEntity) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |mounted: bool, handlers: &[&str]| {
        if mounted {
            out.extend(handlers.iter().map(ToString::to_string));
        }
    };
    add(entity.hierarchy_field.is_some(), &["handler::tree"]);
    add(entity.has_embeddings, &["handler::semantic_search"]);
    add(
        entity.has_fts && entity.fts_rest_mode != "query_param",
        &["handler::search"],
    );
    add(
        entity.has_workflow,
        &[
            "workflow::transition",
            "workflow::delegate",
            "workflow::get_workflow_state",
            "workflow::get_process_history",
        ],
    );
    add(
        entity.has_workflow && entity.has_approval_status,
        &["workflow::approve", "workflow::reject"],
    );
    out.extend(
        entity
            .mox_ops
            .iter()
            .map(|op| format!("handler::mox_op_{}", op.snake)),
    );
    out
}

fn documented_entity(entity: &super::router::RouterEntity) -> OpenApiEntity {
    OpenApiEntity {
        entity_name: entity.entity_name.clone(),
        module_name: entity.module_name.clone(),
        path_segment: entity.path_segment.clone(),
        tag: entity.entity_name.clone(),
        has_create: entity.has_create,
        has_read: entity.has_read,
        has_update: entity.has_update,
        has_delete: entity.has_delete,
        has_list: entity.has_list,
        media_fields: entity.media_fields.clone(),
        has_machine: entity.has_machine,
        lifecycle_ops: entity.lifecycle_ops.clone(),
        media_mode_presigned: entity.media_mode_presigned,
    }
}
