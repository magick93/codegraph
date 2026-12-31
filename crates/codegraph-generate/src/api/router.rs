use crate::ProjectConfig;
use crate::resolved_entity::ResolvedEntity;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{Access, ParentCandidate};
use serde::Serialize;

use crate::ddd::service_ops::BodyRenderContext;
use crate::error::Result;
use crate::render_template_with_project;
use crate::route_topology::{CHILD, NestingRules};
use crate::traits::{DomainGenerator, DomainGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

/// Route-auth skip decision (issue #279): an entity's routes mount WITHOUT
/// the permission layers only when the `public_operations_rls` feature is
/// ON, the schema carries `access = Public`, and the entity's
/// `public_operations` config covers its ENTIRE effective operation set —
/// a partially-public entity keeps auth on the remainder. Flag off, no
/// access flag, or `Private` all keep today's behavior (byte-identity).
pub fn route_auth_is_public(
    public_operations_rls: bool,
    access: Option<Access>,
    config_public_operations: Option<&[String]>,
    effective_operations: &[String],
) -> bool {
    if !public_operations_rls || access != Some(Access::Public) {
        return false;
    }
    let Some(public_ops) = config_public_operations else {
        return false;
    };
    effective_operations
        .iter()
        .all(|op| public_ops.contains(op))
}

#[derive(Debug, Clone, Serialize)]
pub struct ParentInfo {
    pub entity_name: String,
    pub module_name: String,
    pub path_segment: String,
    pub fk_column: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChildInfo {
    pub entity_name: String,
    pub module_name: String,
    pub path_segment: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CrossRefInfo {
    pub entity_name: String,
    pub module_name: String,
    pub domain: String,
    pub path_segment: String,
    pub fk_column: String,
    pub link_rel: String,
}

#[derive(Debug, Serialize)]
pub struct RouterContext {
    pub domain: String,
    pub entities: Vec<RouterEntity>,
    pub has_permission_middleware: bool,
    /// True when this entity-less domain delegates its router to a hand-written
    /// `handwritten_routes.rs` module (`custom_routes = true` in domains.toml).
    /// The rendered router then calls `handwritten_routes::router()` (sibling
    /// module declared by mod.rs) instead of returning a bare `Router::new()`.
    pub has_custom_routes: bool,
    /// True when the domain carries HTTP-exposed functions (issue #337 B1):
    /// the rendered router merges `functions_api::functions_routes()` so the
    /// modeled-function endpoints mount under `/api/{version}/{domain}`.
    pub has_functions_http: bool,
    /// True when some operation of the domain runs in the background: the
    /// router serves `GET /operations/{id}` from the sibling `operations.rs`.
    pub has_operations: bool,
}

/// The status route of a domain's background operations, beside its router.
const OPERATIONS_FILE: &str = "operations.rs";

#[derive(Debug, Serialize)]
pub struct RouterEntity {
    /// Mox op action routes (issue #508 R2) — POST `{id}/op/{snake}`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mox_ops: Vec<crate::api::handler::MoxOpRoute>,
    /// Service-op action routes (issue #590) — POST `{id}/actions/{snake}`,
    /// policy-gated in the handler. Child entities nest the route under the
    /// parent's router (the handler's scoped load enforces ownership).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub service_ops: Vec<crate::ddd::service_ops::ServiceOpRoute>,
    pub entity_name: String,
    pub module_name: String,
    pub path_segment: String,
    pub has_create: bool,
    pub has_update: bool,
    pub has_delete: bool,
    /// Whether the read (`GET /{id}`) route has a handler to point at —
    /// an empty design-mapped operation set (value designs, no-repository
    /// entities) emits no read handler, so the route must be gated too.
    pub has_read: bool,
    /// Whether the list (`GET /`) route has a handler to point at.
    pub has_list: bool,
    pub has_workflow: bool,
    /// The machine read-model route (issue #817): the entity's design
    /// binds an artifact machine, so `GET /{id}/machine` mounts with a
    /// handler to point at. Monolith-only (the media route tree's #703
    /// posture — workers compile no root `src/` tree); false elsewhere.
    pub has_machine: bool,
    /// Restore/purge (issue #1049 slice B), as they mount
    /// (`mounted_lifecycle_ops`; nested children since #1063).
    pub lifecycle_ops: crate::lifecycle_ops::LifecycleOps,
    pub has_approval_status: bool,
    pub has_embeddings: bool,
    /// Whether this entity has full-text search enabled.
    pub has_fts: bool,
    /// REST surface for full-text search: "query_param", "dedicated", or "both".
    pub fts_rest_mode: String,
    pub role: String,
    /// The entity's path parameter in its children's routes (e.g.
    /// `"worker_id"`).
    pub param_name: String,
    /// The parameter in the entity's own item routes: the same name, or `id`
    /// (see [`crate::route_topology::PathParams`]).
    pub path_param: String,
    pub parent: Option<ParentInfo>,
    pub children: Vec<ChildInfo>,
    pub cross_refs: Vec<CrossRefInfo>,
    pub media_fields: Vec<String>,
    /// The domain's `[media]` upload ceiling in bytes (issue #710), read from
    /// the SAME `MediaPlan` as the handler — the router scopes an axum
    /// `DefaultBodyLimit` to the upload method route so a configured limit
    /// above axum's 2 MiB default is reachable (with 64 KiB of multipart
    /// slack in the layer; the handler's `max_bytes` check stays the file
    /// cap). `None` when the entity has no app-plane media route (an empty
    /// `media_fields`), never `Some` without a route.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_max_bytes: Option<u64>,
    /// The domain's media upload mode needs presign issuance (issue #625
    /// PR-C): the router mounts `presign` instead of the multipart upload.
    /// False when no media routes exist or the mode is through-app.
    pub media_mode_presigned: bool,
    /// When set, this entity supports the /tree endpoint (self-referencing hierarchy).
    pub hierarchy_field: Option<String>,
    /// Middleware names from the Pipeline that applies to this entity's endpoints.
    pub pipeline_middleware: Vec<String>,
    /// True when a non-empty pipeline middleware list exists.
    pub has_pipeline_layer: bool,
    /// True when the entity has `permissions.scope` set (permission gating on).
    pub has_permissions: bool,
    /// Permission scope prefix, e.g. "support:support-plan". Ops are appended
    /// by the generated permission layer.
    pub permission_scope: String,
    /// Whether read-by-id / update / delete are record-scoped.
    pub permission_record_scoped: bool,
    /// Entity part of the API-key scope string (`{domain}.{entity}.read|write`)
    /// enforced by the generated route-level scope guard. Defaults to the
    /// entity's module name; overridable via `entity_config.<E>.api_key_scope`.
    pub api_key_scope: String,
}

/// The hand-owned route module a `custom_routes` domain router merges
/// (issue #1030). Write-once: never overwritten, never swept.
pub const HANDWRITTEN_ROUTES_FILE: &str = "handwritten_routes.rs";

pub struct RouterGenerator {
    output_dir: PathBuf,
    parent_candidates: Vec<ParentCandidate>,
    boundaries: crate::ddd::dto_boundaries::BoundaryIndexCache,
}

/// Derive a named path parameter from a URL path segment.
///
/// Singularises the segment and appends `_id`:
/// - `"workers"` → `"worker_id"`
/// - `"military-service"` → `"military_service_id"`
/// - `"employment-permits"` → `"employment_permit_id"`
/// - `"education"` → `"education_id"` (already singular)
pub fn param_name_from_path_segment(segment: &str) -> String {
    let s = segment.replace('-', "_");
    let singular = if s.ends_with("ies") && s.len() > 3 {
        format!("{}y", &s[..s.len() - 3])
    } else if s.ends_with("sses") {
        // addresses → address (strip "es")
        s[..s.len() - 2].to_string()
    } else if s.ends_with("ses") && s.len() > 3 {
        // statuses → status, processes → process (strip "es")
        s[..s.len() - 2].to_string()
    } else if s.ends_with('s') && !s.ends_with("ss") {
        s[..s.len() - 1].to_string()
    } else {
        s
    };
    format!("{singular}_id")
}

/// Strip a configurable suffix from schema titles (e.g. "PersonType" → "Person").
pub fn strip_suffix<'a>(title: &'a str, suffix: &str) -> &'a str {
    title.strip_suffix(suffix).unwrap_or(title)
}

/// Strip the "Type" suffix from schema titles (e.g. "PersonType" → "Person").
///
/// Convenience wrapper — prefer `strip_suffix(title, &config.defaults.type_suffix)` in generators.
pub fn strip_type_suffix(title: &str) -> &str {
    strip_suffix(title, "Type")
}

/// Calculate the nesting depth of an entity given its raw schema title.
pub(crate) fn calculate_nesting_depth(
    entity_name: &str,
    parent_candidates: &[ParentCandidate],
) -> usize {
    let parent_map: HashMap<&str, &str> = parent_candidates
        .iter()
        .map(|c| (c.child_title.as_str(), c.parent_title.as_str()))
        .collect();
    let mut depth = 1;
    let mut current = entity_name;
    let mut visited = std::collections::HashSet::new();
    visited.insert(current);
    while let Some(&parent) = parent_map.get(current) {
        if !visited.insert(parent) {
            break; // cycle detected — stop counting
        }
        depth += 1;
        current = parent;
    }
    depth
}

impl RouterGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            boundaries: crate::ddd::dto_boundaries::BoundaryIndexCache::new(),
            output_dir: output_dir.to_path_buf(),
            parent_candidates: Vec::new(),
        }
    }

    pub fn with_parent_candidates(mut self, candidates: Vec<ParentCandidate>) -> Self {
        self.parent_candidates = candidates;
        self
    }
}

#[async_trait]
impl DomainGenerator for RouterGenerator {
    fn kind(&self) -> DomainGeneratorKind {
        DomainGeneratorKind::Router
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        domain: &str,
        entity_titles: &[String],
        config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        // A `custom_routes` domain — with or without entities, either topology
        // — gets a router whose base is the hand-owned, write-once
        // `handwritten_routes.rs` (issue #1030).
        let ctx = router_context(
            db,
            domain,
            entity_titles,
            config,
            &self.parent_candidates,
            project,
            // Memoizes the DTO boundary index across this generator's domains.
            &BodyRenderContext::from_project(project).with_boundary_cache(self.boundaries.clone()),
        )
        .await?;

        // An entity whose design mounts no route still gets its (empty)
        // routes fn; its handler-module import is then unused.
        let content = crate::rust_usage::prune_imports_by(
            &render_template_with_project(tera, "api/router.tera", &ctx, project)?,
            crate::rust_usage::generated_import_used,
        );
        let api_dir = self.output_dir.join("src").join("api").join(domain);
        let mut files = vec![GeneratedFile {
            path: api_dir.join("router.rs"),
            content,
        }];
        // Issue #1030: the hand-owned seam a `custom_routes` router merges.
        // WRITE-ONCE (the `functions/manual.rs` rule): emitted only when
        // absent, so hand edits survive every regeneration; the filesystem-
        // scanned `mod.rs` declares it, and `clean_generated_output` never
        // sweeps it.
        let handwritten = api_dir.join(HANDWRITTEN_ROUTES_FILE);
        if ctx.has_custom_routes && !handwritten.exists() {
            files.push(GeneratedFile {
                path: handwritten,
                content: render_template_with_project(
                    tera,
                    "api/handwritten_routes.tera",
                    &ctx,
                    project,
                )?,
            });
        }
        let operations = api_dir.join(OPERATIONS_FILE);
        if ctx.has_operations {
            let retention = config
                .domains
                .get(domain)
                .map(|entry| entry.retention)
                .unwrap_or_default();
            files.push(GeneratedFile {
                path: operations,
                content: render_template_with_project(
                    tera,
                    "api/operations.tera",
                    &serde_json::json!({ "domain": domain, "kept": retention.describe() }),
                    project,
                )?,
            });
        } else if std::fs::read_to_string(&operations)
            .is_ok_and(|text| text.starts_with("//! Status of the background operations"))
        {
            // `mod.rs` declares every file it finds, and this one names a
            // module that is no longer emitted.
            std::fs::remove_file(&operations)?;
        }
        // Issue #671: the domain's embedded decision models, which its
        // service-op handlers call. Emitted beside the router (both serve
        // the same domain's handlers, in the same crate) so every plan that
        // routes the handlers carries the module they reference.
        files.extend(
            crate::ddd::decisions::domain_decision_files(
                db,
                config,
                entity_titles,
                tera,
                project,
                &self.output_dir.join("src").join("domain").join(domain),
            )
            .await?,
        );
        Ok(files)
    }
}

/// Build the [`RouterContext`] for a domain — the single source of truth for
/// which entities the domain's REST router mounts and at what URL path
/// segments.
///
/// Shared by the `router` generator (renders `src/api/{domain}/router.rs`)
/// and the `api_contract` generator (renders the machine-readable plugin API
/// contract under `api-contracts/{domain}.{ts,json}`) so the two can never
/// drift: both consume the exact same resolved entity + path_segment set.
pub async fn build_router_context(
    db: &dyn GraphQuerier,
    domain: &str,
    entity_titles: &[String],
    config: &DomainConfig,
    parent_candidates: &[ParentCandidate],
    project: &ProjectConfig,
) -> Result<RouterContext> {
    router_context(
        db,
        domain,
        entity_titles,
        config,
        parent_candidates,
        project,
        &BodyRenderContext::from_project(project),
    )
    .await
}

/// [`build_router_context`] with the caller's service-op render context, so
/// the router generator can share its boundary cache across domains.
async fn router_context(
    db: &dyn GraphQuerier,
    domain: &str,
    entity_titles: &[String],
    config: &DomainConfig,
    parent_candidates: &[ParentCandidate],
    project: &ProjectConfig,
    body: &BodyRenderContext,
) -> Result<RouterContext> {
    let mut entities = Vec::new();
    // The schema title of each entity, by the same index.
    let mut titles: Vec<&str> = Vec::new();
    // Maps pg_table_name → entity index (for dedup)
    let mut module_to_idx: HashMap<String, usize> = HashMap::new();
    // Maps schema title (e.g. "LER-RSType") → entity index.
    // Used in the second pass to look up child/parent entities by title
    // rather than by strip_type_suffix(title), which breaks for hyphenated
    // titles like "LER-RSType" where rust_type_name == "LERRS" != "LER-RS".
    let mut title_to_entity_idx: HashMap<String, usize> = HashMap::new();

    for title in entity_titles {
        let entity_cfg = config
            .domains
            .get(domain)
            .and_then(|d| d.get_entity_config(title));
        let generation_mode = entity_cfg
            .and_then(|ec| ec.generation_mode.as_deref())
            .unwrap_or(&config.defaults.generation_mode);
        if generation_mode == "handler_only" || generation_mode == "ddd_only" {
            continue;
        }

        if let Some(entity) = ResolvedEntity::find(db, config, domain, title).await?
            && !entity.schema.pg_table_name().is_empty()
            && !crate::plain_enum::is_plain_enum(db, domain, &entity.schema).await?
        {
            let schema = &entity.schema;
            // Dedup by module name to prevent duplicate route functions
            if let Some(&existing_idx) = module_to_idx.get(&schema.pg_table_name()) {
                title_to_entity_idx.insert(title.clone(), existing_idx);
                continue;
            }
            let entity_idx = entities.len();
            module_to_idx.insert(schema.pg_table_name().clone(), entity_idx);
            title_to_entity_idx.insert(title.clone(), entity_idx);
            titles.push(title.as_str());
            entities.push(router_entity(db, config, domain, title, &entity, project, body).await?);
        }
    }

    let authored =
        crate::ddd::aggregate::AuthoredBoundaryIndex::from_graph(db, &config.defaults.type_suffix)
            .await;
    nest_entities(
        &mut entities,
        &title_to_entity_idx,
        &NestingRules {
            config,
            domain,
            authored: &authored,
            candidates: parent_candidates,
        },
        entity_titles,
    );

    warn_deep_nesting(&entities, &titles, parent_candidates);

    let cross_refs =
        cross_aggregate_refs(db, &entities, &titles, domain, &config.defaults.type_suffix).await?;
    for (entity, refs) in entities.iter_mut().zip(cross_refs) {
        entity.cross_refs = refs;
    }

    let perms = db.get_permissions().await.unwrap_or_default();
    let has_permission_middleware = !perms.is_empty();

    let _pipelines = db.get_pipelines().await.unwrap_or_default();
    attach_pipelines(db, domain, &mut entities).await;

    Ok(RouterContext {
        domain: domain.to_string(),
        entities,
        has_permission_middleware,
        has_custom_routes: config
            .domains
            .get(domain)
            .map(|d| d.custom_routes)
            .unwrap_or(false),
        has_functions_http: crate::ddd::functions_api::domains_with_http(db, config)
            .await?
            .iter()
            .any(|d| d == domain),
        has_operations: crate::ddd::service_ops::job_targets(db, config)
            .await
            .iter()
            .any(|target| target.domain == domain),
    })
}

/// One entity's own routes; the parent, children and cross references are
/// filled in once every entity of the domain is known.
async fn router_entity(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    title: &str,
    entity: &ResolvedEntity<'_>,
    project: &ProjectConfig,
    body: &BodyRenderContext,
) -> Result<RouterEntity> {
    let schema = &entity.schema;
    let entity_cfg = entity.config;
    let entity_name = &schema.rust_type_name();
    let operations = &entity.operations;

    let workflow = entity_cfg.and_then(|ec| ec.workflow.as_ref());
    let has_workflow = workflow
        .map(|wf| wf.generate_action_endpoints)
        .unwrap_or(false);
    let has_approval_status = workflow.is_some_and(|wf| wf.has_approvals());

    // The machine read-model route (issue #817): monolith-only (the
    // #703 posture: workers compile no root `src/` tree), and only
    // where the read model has a loader (issue #824). The emission
    // site uses the same resolver, so the router never mounts a
    // module that was not emitted.
    let has_machine = !project.is_workers_topology()
        && crate::machines::machine_read_model_surface_for_entity(
            db,
            config,
            domain,
            title,
            workflow.as_ref().map(|wf| wf.status_field.as_str()),
        )
        .await
        .is_some();

    let has_embeddings = entity.has_embeddings();
    let fts_rest_mode = entity_cfg
        .map(|ec| ec.search.fts_rest_mode.clone())
        .unwrap_or_else(|| "query_param".to_string());

    // The handler's own answer (issue #1085), so the router mounts
    // `/search` exactly when the search handler is emitted.
    let has_fts = entity.has_fts();

    // Media route fields (issue #625 PR-C): plan-driven and
    // mode-gated (through-app | presigned). The driver's
    // pre-generation pass already hard-failed a broken media config,
    // so a plan error here cannot silently drop routes. The surface
    // carries the same `max_bytes` the handler checks (issue #710).
    // #703: the route generator is off under workers, so the worker
    // router must not reference `super::media_*` modules either.
    let media_surface = if project.is_workers_topology() {
        crate::media::plan::MediaRouteSurface::default()
    } else {
        crate::media::plan::media_route_surface(db, config, domain, title)
            .await
            .unwrap_or_default()
    };

    let permissions = entity_cfg
        .map(|ec| ec.permissions.clone())
        .unwrap_or_default();
    let permission_scope = permissions.scope.clone().unwrap_or_default();
    let public_skip = route_auth_is_public(
        project.integration.public_operations_rls,
        schema.access,
        entity_cfg.and_then(|ec| ec.public_operations.as_deref()),
        operations,
    );
    let has_permissions = !permission_scope.is_empty() && !public_skip;

    let role = entity_cfg
        .and_then(|ec| ec.role.clone())
        .unwrap_or_else(|| "root".into());
    let service_ops = crate::ddd::service_ops::routes_for_entity(db, config, domain, title, body)
        .await
        .map_err(|e| {
            codegraph_core::error::Error::Config(format!("service ops: entity '{title}': {e}"))
        })?;

    let param_name = param_name_from_path_segment(&entity.path_segment);
    let path_param =
        crate::route_topology::own_path_param(&param_name, &db.get_properties(title).await?);

    Ok(RouterEntity {
        mox_ops: crate::api::handler::routable_mox_ops(db, title, entity_name).await,
        service_ops,
        entity_name: entity_name.clone(),
        module_name: schema.pg_table_name().clone(),
        path_segment: entity.path_segment.clone(),
        has_create: operations.contains(&"create".to_string()),
        has_update: operations.contains(&"update".to_string()),
        has_delete: operations.contains(&"delete".to_string()),
        has_read: operations.contains(&"read".to_string()),
        has_list: operations.contains(&"list".to_string()),
        has_workflow,
        has_machine,
        lifecycle_ops: crate::lifecycle_ops::mounted_lifecycle_ops(db, config, domain, title)
            .await?,
        has_approval_status,
        has_embeddings,
        has_fts,
        fts_rest_mode,
        role,
        param_name,
        path_param,
        parent: None,
        children: vec![],
        cross_refs: vec![],
        media_fields: media_surface.fields,
        media_max_bytes: media_surface.max_bytes,
        media_mode_presigned: !project.is_workers_topology()
            && crate::media::plan::media_upload_mode(config, domain)
                .is_some_and(|m| m == codegraph_core::types::UploadMode::Presigned),
        hierarchy_field: entity_cfg.and_then(|ec| ec.hierarchy_field.clone()),
        pipeline_middleware: Vec::new(),
        has_pipeline_layer: false,
        has_permissions,
        permission_scope,
        permission_record_scoped: permissions.record_scoped,
        api_key_scope: entity_cfg
            .and_then(|ec| ec.api_key_scope.clone())
            .unwrap_or_else(|| schema.pg_table_name().clone()),
    })
}

/// Populates the parent/child relationships by the nesting rule
/// ([`NestingRules::parent_of`]) over the entities this router mounts.
fn nest_entities(
    entities: &mut [RouterEntity],
    title_to_entity_idx: &HashMap<String, usize>,
    rules: &NestingRules<'_>,
    entity_titles: &[String],
) {
    // Looked up by title: hyphenated schema titles like "LER-RSType"
    // (rust_type_name "LERRS") would fail via strip_type_suffix.
    let mut hops = Vec::new();
    for title in entity_titles {
        let Some(&ci) = title_to_entity_idx.get(title) else {
            continue;
        };
        // An authored boundary may prove a configured child an aggregate root.
        if entities[ci].role == CHILD {
            entities[ci].role = rules.declared_role(title).to_string();
        }
        if let Some(hop) = rules.parent_of(title, |parent| {
            title_to_entity_idx.get(parent).is_some_and(|&pi| pi != ci)
        }) {
            hops.push((ci, title_to_entity_idx[&hop.parent_title], hop));
        }
    }
    // A parent lists its children by the strength of their declaration, then
    // in generation (or candidate) order.
    hops.sort_by_key(|(_, _, hop)| hop.source);
    for (ci, pi, hop) in hops {
        if entities[ci].parent.is_none() {
            nest_child(entities, ci, pi, hop.fk_column);
        }
    }
}

/// Records entity `ci` as a child of entity `pi`, on both sides.
fn nest_child(entities: &mut [RouterEntity], ci: usize, pi: usize, fk_column: String) {
    entities[ci].role = "child".to_string();
    entities[ci].parent = Some(ParentInfo {
        entity_name: entities[pi].entity_name.clone(),
        module_name: entities[pi].module_name.clone(),
        path_segment: entities[pi].path_segment.clone(),
        fk_column,
    });
    let child = ChildInfo {
        entity_name: entities[ci].entity_name.clone(),
        module_name: entities[ci].module_name.clone(),
        path_segment: entities[ci].path_segment.clone(),
    };
    entities[pi].children.push(child);
}

/// Warns on entities with nesting depth > 3 (long URLs).
fn warn_deep_nesting(
    entities: &[RouterEntity],
    titles: &[&str],
    parent_candidates: &[ParentCandidate],
) {
    for (entity, title) in entities.iter().zip(titles) {
        if entity.role == "child" {
            let depth = calculate_nesting_depth(title, parent_candidates);
            if depth > 3 {
                tracing::warn!(
                    "Entity '{}' nesting depth is {} (max 3). URL will be long: consider restructuring.",
                    entity.entity_name,
                    depth
                );
            }
        }
    }
}

/// The cross-aggregate entity references, one list per entity in order: every
/// referenced entity of this domain that is not the entity itself, its parent
/// or one of its children.
async fn cross_aggregate_refs(
    db: &dyn GraphQuerier,
    entities: &[RouterEntity],
    titles: &[&str],
    domain: &str,
    type_suffix: &str,
) -> Result<Vec<Vec<CrossRefInfo>>> {
    let index: HashMap<String, usize> = entities
        .iter()
        .enumerate()
        .map(|(i, e)| (e.entity_name.clone(), i))
        .collect();

    let mut cross_refs = Vec::with_capacity(entities.len());
    for (entity, title) in entities.iter().zip(titles) {
        let is_nested_with = |name: &str| {
            entity
                .parent
                .as_ref()
                .is_some_and(|p| p.entity_name == name)
                || entity.children.iter().any(|c| c.entity_name == name)
        };
        let mut refs = Vec::new();
        for referenced in &db.get_referenced_schemas(title).await? {
            let name = strip_suffix(&referenced.title, type_suffix);
            if name == entity.entity_name || is_nested_with(name) {
                continue;
            }
            // Only link to entities present in this domain's entity list
            let Some(&ref_idx) = index.get(name) else {
                continue;
            };
            let ref_entity = &entities[ref_idx];
            let link_rel = codegraph_naming::to_snake_case(name);
            refs.push(CrossRefInfo {
                entity_name: ref_entity.entity_name.clone(),
                module_name: ref_entity.module_name.clone(),
                domain: domain.to_string(),
                path_segment: ref_entity.path_segment.clone(),
                fk_column: format!("{link_rel}_id"),
                link_rel,
            });
        }
        cross_refs.push(refs);
    }
    Ok(cross_refs)
}

/// Attaches the pipeline middleware modelled on an entity's endpoints.
async fn attach_pipelines(db: &dyn GraphQuerier, domain: &str, entities: &mut [RouterEntity]) {
    let endpoints = db.get_http_endpoints().await.unwrap_or_default();

    for entity in entities {
        let base_path = format!("/api/v1/{}/{}", domain, entity.path_segment);
        if let Some(endpoint) = endpoints
            .iter()
            .find(|ep| ep.path_template.starts_with(&base_path))
            && let Ok(Some(pipeline)) = db.get_pipeline_for_endpoint(&endpoint.path_template).await
        {
            entity.pipeline_middleware = pipeline.middleware.unwrap_or_default();
            entity.has_pipeline_layer = !entity.pipeline_middleware.is_empty();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::{DetectionSource, ParentCandidate};

    #[test]
    fn test_nesting_depth_calculation() {
        let candidates = vec![
            ParentCandidate {
                child_title: "BType".into(),
                parent_title: "AType".into(),
                field_name: "a_id".into(),
                source: DetectionSource::ScalarRef,
            },
            ParentCandidate {
                child_title: "CType".into(),
                parent_title: "BType".into(),
                field_name: "b_id".into(),
                source: DetectionSource::ScalarRef,
            },
            ParentCandidate {
                child_title: "DType".into(),
                parent_title: "CType".into(),
                field_name: "c_id".into(),
                source: DetectionSource::ScalarRef,
            },
        ];
        assert_eq!(calculate_nesting_depth("AType", &candidates), 1); // root
        assert_eq!(calculate_nesting_depth("BType", &candidates), 2); // child
        assert_eq!(calculate_nesting_depth("CType", &candidates), 3); // grandchild
        assert_eq!(calculate_nesting_depth("DType", &candidates), 4); // too deep
    }

    #[test]
    fn test_strip_suffix() {
        assert_eq!(strip_suffix("PersonType", "Type"), "Person");
        assert_eq!(strip_suffix("CompensationType", "Type"), "Compensation");
        assert_eq!(strip_suffix("Worker", "Type"), "Worker");
        assert_eq!(strip_suffix("Type", "Type"), "");
        assert_eq!(strip_suffix("", "Type"), "");
        assert_eq!(strip_suffix("PersonView", "View"), "Person");
        assert_eq!(strip_suffix("CustomEntitySuf", "Suf"), "CustomEntity");
    }

    #[allow(deprecated)]
    #[test]
    fn test_strip_type_suffix_backward_compat() {
        assert_eq!(strip_type_suffix("PersonType"), "Person");
        assert_eq!(strip_type_suffix("CompensationType"), "Compensation");
        assert_eq!(strip_type_suffix("Worker"), "Worker");
        assert_eq!(strip_type_suffix("Type"), "");
        assert_eq!(strip_type_suffix(""), "");
    }

    #[test]
    fn test_nesting_depth_root_entity() {
        let candidates = vec![];
        assert_eq!(calculate_nesting_depth("PersonType", &candidates), 1);
    }

    #[test]
    fn test_nesting_depth_no_cycle_on_unrelated() {
        let candidates = vec![ParentCandidate {
            child_title: "BType".into(),
            parent_title: "AType".into(),
            field_name: "a_id".into(),
            source: DetectionSource::ScalarRef,
        }];
        // Unrelated entity not in candidates
        assert_eq!(calculate_nesting_depth("XType", &candidates), 1);
    }

    #[test]
    fn test_parent_info_fields() {
        let info = ParentInfo {
            entity_name: "Compensation".into(),
            module_name: "compensation".into(),
            path_segment: "compensation".into(),
            fk_column: "compensation_type_id".into(),
        };
        assert_eq!(info.fk_column, "compensation_type_id");
    }

    #[test]
    fn test_child_info_fields() {
        let info = ChildInfo {
            entity_name: "Reward".into(),
            module_name: "reward".into(),
            path_segment: "reward".into(),
        };
        assert_eq!(info.path_segment, "reward");
    }

    #[test]
    fn test_cross_ref_info_fields() {
        let info = CrossRefInfo {
            entity_name: "Person".into(),
            domain: "common".into(),
            path_segment: "person".into(),
            fk_column: "person_id".into(),
            link_rel: "person".into(),
            module_name: "person_type".into(),
        };
        assert_eq!(info.link_rel, "person");
        assert_eq!(info.domain, "common");
    }

    #[test]
    fn test_nesting_depth_terminates_on_cycle() {
        let candidates = vec![
            ParentCandidate {
                child_title: "AType".into(),
                parent_title: "BType".into(),
                field_name: "b_id".into(),
                source: DetectionSource::ScalarRef,
            },
            ParentCandidate {
                child_title: "BType".into(),
                parent_title: "AType".into(),
                field_name: "a_id".into(),
                source: DetectionSource::ScalarRef,
            },
        ];
        // Must terminate (not infinite loop) and return a finite depth
        let depth = calculate_nesting_depth("AType", &candidates);
        assert!(
            depth <= 3,
            "Cycle should not produce depth > 3, got {depth}"
        );
    }

    #[test]
    fn param_name_simple_plural() {
        assert_eq!(param_name_from_path_segment("workers"), "worker_id");
    }

    #[test]
    fn param_name_kebab_case() {
        assert_eq!(
            param_name_from_path_segment("employment-permits"),
            "employment_permit_id"
        );
    }

    #[test]
    fn param_name_ies_suffix() {
        assert_eq!(param_name_from_path_segment("companies"), "company_id");
        assert_eq!(param_name_from_path_segment("policies"), "policy_id");
    }

    #[test]
    fn param_name_statuses() {
        assert_eq!(param_name_from_path_segment("statuses"), "status_id");
    }

    #[test]
    fn param_name_addresses() {
        assert_eq!(param_name_from_path_segment("addresses"), "address_id");
    }

    #[test]
    fn param_name_processes() {
        assert_eq!(param_name_from_path_segment("processes"), "process_id");
    }

    #[test]
    fn param_name_singular_passthrough() {
        assert_eq!(param_name_from_path_segment("person"), "person_id");
    }

    #[test]
    fn param_name_ss_suffix_kept() {
        assert_eq!(param_name_from_path_segment("access"), "access_id");
    }

    fn test_router_context() -> RouterContext {
        RouterContext {
            domain: "events".to_string(),
            entities: vec![RouterEntity {
                mox_ops: Vec::new(),
                service_ops: Vec::new(),
                entity_name: "PublicEvent".to_string(),
                module_name: "public_event".to_string(),
                path_segment: "public-event".to_string(),
                has_create: true,
                has_update: true,
                has_delete: true,
                has_read: true,
                has_list: true,
                has_workflow: false,
                has_machine: false,
                lifecycle_ops: Default::default(),
                has_approval_status: false,
                has_embeddings: false,
                has_fts: true,
                fts_rest_mode: "dedicated".to_string(),
                role: "root".to_string(),
                param_name: "public_event_id".to_string(),
                path_param: "public_event_id".to_string(),
                parent: None,
                children: vec![],
                cross_refs: vec![],
                media_fields: vec![],
                media_max_bytes: None,
                media_mode_presigned: false,
                hierarchy_field: None,
                pipeline_middleware: vec![],
                has_pipeline_layer: false,
                has_permissions: true,
                permission_scope: "events:public-event".to_string(),
                permission_record_scoped: false,
                api_key_scope: "public_event".to_string(),
            }],
            has_permission_middleware: true,
            has_custom_routes: false,
            has_functions_http: false,
            has_operations: false,
        }
    }

    /// Every entity router must mount the generated API-key scope guard wired to
    /// API-key scope enforcement is DB-level (#169): the router must NOT emit
    /// any per-route scope middleware — the RESTRICTIVE scope_enforced_* RLS
    /// policies raise P0403 INSUFFICIENT_SCOPE in-DB and the generated error
    /// mapper maps that to HTTP 403.
    #[test]
    fn router_omits_scope_guard_enforced_in_db() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig::default();

        let rendered = render_template_with_project(
            &tera,
            "api/router.tera",
            &test_router_context(),
            &project,
        )
        .unwrap();

        assert!(
            !rendered.contains("require_scope_for_request"),
            "router must not reference the retired scope guard"
        );
        assert!(
            !rendered.contains("scope_guard"),
            "router must not emit per-entity scope guard fns"
        );
        // Permission gating (JWT roles until phase 5 moves it into RLS) stays.
        assert!(
            rendered.contains("crate::middleware::permission::require_permission"),
            "permission middleware must survive"
        );
    }

    /// No scope middleware regardless of permission gating.
    #[test]
    fn router_renders_scope_guard_without_permissions() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig::default();

        let mut ctx = test_router_context();
        ctx.entities[0].has_permissions = false;
        ctx.has_permission_middleware = false;

        let rendered =
            render_template_with_project(&tera, "api/router.tera", &ctx, &project).unwrap();

        assert!(!rendered.contains("public_event_scope_guard"));
        assert!(!rendered.contains("require_scope_for_request"));
        assert!(!rendered.contains("public_event_permission"));
    }
}
