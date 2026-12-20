use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::PropertyNode;
use codegraph_naming::to_snake_case;

use crate::ddd::design::DddDesignSurface;
use crate::project_config::DtoKeyCasing;

use super::contained::is_nested_child_of;
use super::execution::{RouteShape, execution_for, seam};
use super::policy::{
    PolicySurface, render_authorize_fn_with_injected, render_authorize_fn_with_states,
};
use super::render::render_execution_block;
use super::transitions::short_class_name;
use super::types::{
    ChildAction, ChildParentLoad, ExecutionKind, ExecutionRenderFacts, ServiceOpRoute, fields_for,
};
use super::when_lower::{InjectedMachine, InjectedScope};

// ── Graph resolution ───────────────────────────────────────────────────

/// The project-side render context a body-carrying route needs (issue #662):
/// the domain-types crate name its command/query calls spell, and the
/// Update-DTO wire-key casing its patch keys.
#[derive(Debug, Clone)]
pub struct BodyRenderContext {
    /// The generated domain-types crate (`domain_types`).
    pub domain_types_crate: String,
    /// The Update-DTO wire-key casing.
    pub dto_casing: DtoKeyCasing,
    /// The deployment topology is `workers` (issue #663): an injected-scope
    /// `when` guard refuses. The #590 action handlers run in per-domain
    /// worker crates whose `AppState` carries only its OWN domain's query
    /// slots, so a cross-domain injected load (`state.{other_domain}_…`)
    /// renders a field no worker crate has — E0599 at consumer build time,
    /// silently. Same-domain loads would compile, but the plane refuses
    /// both until the worker media/async story exists (#338's "guards stay
    /// doc-only under workers" conservatism). Default `false`.
    pub workers_topology: bool,
    /// The per-run boundary-index memo (issue #767 review): the generators
    /// that call [`routes_for_entity`] once per entity thread ONE cache, so
    /// the graph-backed boundary samples are built once per generation pass
    /// instead of once per call. `None` (tests, plan-less callers) rebuilds —
    /// correct, just not memoized.
    pub boundary_cache: Option<crate::ddd::dto_boundaries::BoundaryIndexCache>,
    /// The project's ux-rules document (issue #306), when the feature is on.
    /// [`crate::ux::sort::resolve_ux_sort_plan`] reads NOTHING else from the
    /// project, so the context carries just this and the collection
    /// projection read's `list_filtered` arity is resolved through the one
    /// resolver the query plane uses — never a second inference. `None`
    /// (ux off, plan-less callers) ⇒ no route takes the sort argument.
    pub ux: Option<codegraph_config::UxRules>,
    /// API-key authorization modes (issue #635): `api_key_mode` selects
    /// whether key sessions bypass the actor-policy gates or authorize as
    /// agent principals; `unmodified_grants` is what a kind-less grant
    /// admits. Default = today's bypass, byte-identical.
    pub api_key_authz: crate::profile::ApiKeyAuthz,
    /// Independent reads may go out together (issue #1086): cornucopia with
    /// `db_pipelining` on. Default `false`.
    pub pipelined_reads: bool,
    /// `db_statement_functions` on a Postgres target (issue #1091): service-op
    /// writes call the command plane's one-statement `*_returning` methods.
    pub statement_functions: bool,
    /// Decision ops load their record and checked-SQL read models in one
    /// gather function call (issue #1091 Phase 3): `statement_functions` on
    /// the cornucopia provider, with no lifecycle-hooks crate (whose
    /// `on_query` the expanded load runs). Default `false`.
    pub gather: bool,
    /// How a child operation's parent-state guard (issue #1107) spells its
    /// parent row lock on the request's unit of work.
    pub row_lock: super::types::RowLock,
}

impl Default for BodyRenderContext {
    /// The plane's default names — the fallback for the read-side callers
    /// (IFML e2e planning, router registration) that never emit the body
    /// block itself.
    fn default() -> Self {
        Self {
            domain_types_crate: "domain_types".to_string(),
            dto_casing: DtoKeyCasing::default(),
            workers_topology: false,
            boundary_cache: None,
            ux: None,
            api_key_authz: crate::profile::ApiKeyAuthz::default(),
            pipelined_reads: false,
            statement_functions: false,
            gather: false,
            row_lock: super::types::RowLock::default(),
        }
    }
}

impl BodyRenderContext {
    /// The context of one project configuration.
    #[must_use]
    pub fn from_project(project: &crate::ProjectConfig) -> Self {
        Self {
            domain_types_crate: project.identity.domain_types_crate.clone(),
            dto_casing: project.codegen.dto_key_casing,
            workers_topology: project.is_workers_topology(),
            boundary_cache: None,
            ux: project.ux.ux.clone(),
            api_key_authz: project.api_key_authz(),
            pipelined_reads: project.is_cornucopia() && project.codegen.db_pipelining,
            statement_functions: crate::db::statement_fns::statement_fns_target(project),
            gather: crate::db::statement_fns::statement_fns_target(project)
                && project.is_cornucopia()
                && project.identity.hooks_api_crate.is_empty(),
            row_lock: super::types::RowLock::for_project(project),
        }
    }

    /// Thread one per-run boundary-index memo (issue #767 review).
    #[must_use]
    pub fn with_boundary_cache(
        mut self,
        cache: crate::ddd::dto_boundaries::BoundaryIndexCache,
    ) -> Self {
        self.boundary_cache = Some(cache);
        self
    }
}

/// [`crate::db::statement_fns::ReturningWrites`] for one entity, decided
/// over the same inputs the command generator reads (the effective
/// operations, the parent reference, the lifecycle). Free when the flag is
/// off.
async fn returning_writes(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    entity_title: &str,
    schema: &codegraph_core::types::SchemaNode,
    body: &BodyRenderContext,
) -> Result<
    (
        crate::db::statement_fns::ReturningWrites,
        Option<crate::ddd::repository_emitter::EntityTree>,
    ),
    String,
> {
    if !body.statement_functions {
        return Ok((crate::db::statement_fns::ReturningWrites::default(), None));
    }
    let design_surface = DddDesignSurface::from_graph(db)
        .await
        .map_err(|e| e.to_string())?;
    let operations = crate::ddd::query::effective_operations(
        db,
        &design_surface,
        config,
        domain,
        entity_title,
        &schema.rust_type_name(),
    )
    .await;
    let entity_cfg = config
        .domains
        .get(domain)
        .and_then(|entry| entry.get_entity_config(&schema.rust_type_name()));
    let parent_candidates = db
        .get_parent_candidates()
        .await
        .map_err(|e| e.to_string())?;
    let parent_ref = crate::fk::resolve_parent_fk_column_same_domain(
        entity_title,
        &parent_candidates,
        entity_cfg,
        domain,
        config,
        db,
    )
    .await;
    let (served, tree) = crate::db::statement_fns::served_writes_tree(
        db,
        entity_title,
        domain,
        config,
        parent_ref.as_deref(),
    )
    .await
    .map_err(|e| e.to_string())?;
    let lifecycle = crate::lifecycle::EntityLifecycle::resolve(db, config, domain, entity_title)
        .await
        .map_err(|e| e.to_string())?;
    // The gather (issue #1091 Phase 3) runs the GET body: only where the
    // query plane serves the GET, and never for an entity whose mox derived
    // fields the expanded load populates.
    let gather_tree = if body.gather && tree.query_loaders().find_by_id {
        let derived = db
            .get_mox_derived_features()
            .await
            .unwrap_or_default()
            .iter()
            .any(|d| d.class == entity_title || d.class == schema.rust_type_name());
        (!derived).then_some(tree)
    } else {
        None
    };
    Ok((
        crate::db::statement_fns::ReturningWrites::decide(
            served,
            &operations,
            lifecycle.optimistic_lock,
        ),
        gather_tree,
    ))
}

/// The declared `{Domain}Error` variants a body raise may name (DD7).
async fn raise_table(
    db: &dyn GraphQuerier,
    domain: &str,
) -> Result<crate::ddd::body_lower::RaiseTable, String> {
    let declared = crate::ddd::errors::declared_error_defs(db, domain)
        .await
        .map_err(|e| e.to_string())?;
    let mut table = crate::ddd::body_lower::RaiseTable::default();
    for error in declared {
        table.declared.insert(
            error.variant_name.clone(),
            crate::ddd::body_lower::DeclaredError {
                variant: error.variant_name,
                code: error.code,
                status: error.http_status.max(0) as u16,
                fields: error
                    .fields
                    .iter()
                    .map(|field| crate::ddd::body_lower::DeclaredErrorField {
                        name: field.name.clone(),
                    })
                    .collect(),
            },
        );
    }
    Ok(table)
}

/// The declared statuses one action surface's utoipa base set already
/// documents (issue #665): 403 (policy) and 404 (record load) on every
/// action route, 409 for a machine-bound update, 422 for a child payload,
/// 501 for a seam. A declared status inside this set needs NO extra utoipa
/// entry (duplicate statuses are not documented twice). The #666
/// invariant-409 arm documents 409 too, but its block attaches only at the
/// handler's construction site — that site filters `raise_responses`
/// itself (handler.rs), so this list stays the routes-level truth.
pub(super) fn covered_statuses(execution: &ExecutionKind) -> Vec<u16> {
    let mut covered = vec![403u16];
    match execution {
        // Issue #767: the collection-level create documents 201 + the DTO's
        // validation 422, and there is no record-load 404.
        ExecutionKind::Create { .. } => covered.extend([201u16, 422]),
        // Issue #768: the item-addressed projection read keeps the record
        // load (404); the collection-addressed read loads none — an empty
        // collection is a 200 with `[]`.
        ExecutionKind::ProjectionRead { plan } => {
            if !plan.collection {
                covered.push(404);
            }
        }
        // Issue #977: the checked-SQL read documents its parameter 422; a
        // single-row read answers 404 for an absent row.
        ExecutionKind::SqlRead { plan } => {
            covered.push(422);
            if !plan.returns_many {
                covered.push(404);
            }
        }
        // Issue #980: the evaluation loads the record (404) and a failed
        // decision answers 422.
        ExecutionKind::Evaluate { .. } => covered.extend([404u16, 422]),
        ExecutionKind::Seam { .. } => covered.extend([404u16, 501]),
        ExecutionKind::ChildOp { .. } => covered.extend([404u16, 422]),
        // Issue #1109: the contained add documents 201, the parent 404 and
        // the row's 422.
        ExecutionKind::ContainedAdd { .. } => covered.extend([201u16, 404, 422]),
        _ => covered.push(404),
    }
    if execution
        .transition_state()
        .is_some_and(|state| !state.op.is_empty())
    {
        covered.push(409);
    }
    covered
}

/// Resolve one op's `throws` set against the shared error derivation (DD7,
/// issue #665): every entry must name a prelude error or a declared
/// variant the generated `{Domain}Error` plane actually carries — the
/// closed-subset posture, surfaced as a named refusal. Returns the
/// documented responses (one per DISTINCT status, base-set-covered
/// statuses filtered out).
pub(super) fn throws_responses(
    table: &crate::ddd::body_lower::RaiseTable,
    op_name: &str,
    service_name: &str,
    throws: &[String],
    covered: &[u16],
) -> Result<Vec<crate::ddd::body_lower::BodyRaiseResponse>, String> {
    let mut responses: Vec<crate::ddd::body_lower::BodyRaiseResponse> = Vec::new();
    for name in throws {
        let Some((status, declared_name)) = table.resolve_entry(name) else {
            let declared = if table.declared.is_empty() {
                "no declared errors are in scope".to_string()
            } else {
                format!(
                    "declared: {}",
                    table
                        .declared
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            return Err(format!(
                "service op `{op_name}` of service `{service_name}`: `throws` names \
                 `{name}`, which maps to no generated error (the prelude is \
                 `NotFound`/`Conflict`; {declared}) — declare it with \
                 `error {name}` in the `.ddd` model or drop the entry"
            ));
        };
        if covered.contains(&status) {
            continue;
        }
        match responses.iter_mut().find(|entry| entry.status == status) {
            Some(entry) => {
                entry.errors.push_str(", ");
                entry.errors.push_str(&declared_name);
            }
            None => responses.push(crate::ddd::body_lower::BodyRaiseResponse {
                status,
                errors: declared_name,
            }),
        }
    }
    Ok(responses)
}

/// Resolve a class name (possibly `pkg::Name` or `pkg.Name`) to a schema
/// title: exact first, then the configured type suffix (the
/// `schema_for_class` convention).
pub(crate) async fn schema_title_for_class(
    db: &dyn GraphQuerier,
    class: &str,
    type_suffix: &str,
) -> Option<String> {
    let unqualified = short_class_name(class);
    if let Ok(Some(schema)) = db.get_schema(&unqualified).await {
        return Some(schema.title);
    }
    let suffixed = format!("{unqualified}{type_suffix}");
    if let Ok(Some(schema)) = db.get_schema(&suffixed).await {
        return Some(schema.title);
    }
    None
}

/// Resolve the service operations bound to one entity. Deterministic: models
/// in readback order, module-major, declaration order; ops binding the same
/// entity under one snake name dedup keeping the first.
pub async fn routes_for_entity(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    entity_title: &str,
    body: &BodyRenderContext,
) -> Result<Vec<ServiceOpRoute>, String> {
    let models = db.get_ddd_models().await.map_err(|e| e.to_string())?;
    // A model may carry aggregate child operations with no service at all
    // (issue #661) — the presence gate must see both planes.
    if models
        .iter()
        .all(|m| m.services.is_empty() && m.designs.iter().all(|d| d.child_operations.is_empty()))
    {
        return Ok(Vec::new());
    }
    let type_suffix = config.defaults.type_suffix.clone();
    // DD3 (issue #667): the body plane resolves a DTO-typed action parameter
    // to the generated boundary type; one index for the whole pass.
    let boundary_index = match &body.boundary_cache {
        Some(cache) => cache.get(db, config).await.map_err(|e| e.to_string())?,
        None => std::sync::Arc::new(
            crate::ddd::dto_boundaries::DtoBoundaryIndex::from_graph(db, config)
                .await
                .map_err(|e| e.to_string())?,
        ),
    };
    let props = db
        .get_properties(entity_title)
        .await
        .map_err(|e| e.to_string())?;
    let fields = fields_for(&props);
    let manual_fns = crate::ddd::decisions::manual_functions(db, config, domain, &models).await?;
    let surface = PolicySurface::from_graph(db, body.api_key_authz, config.rbac.as_ref())
        .await
        .map_err(|e| e.to_string())?;
    let Some(schema) = db
        .get_schema(entity_title)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(Vec::new());
    };
    let response_type = format!("{}Response", schema.rust_type_name());
    let module_name = schema.pg_table_name().clone();
    let entity_cfg = config
        .domains
        .get(domain)
        .and_then(|entry| entry.get_entity_config(entity_title));
    // The handler's own names, derived from the SAME inputs the handler
    // generator uses (`resolve_path_segment` + the path-segment→param-name
    // rule) so a body plan's command/query calls line up with the route.
    let id_param = crate::api::router::param_name_from_path_segment(
        &crate::api::api_model::resolve_path_segment(entity_cfg, &schema),
    );
    // The route's parent anchor mirrors the ROUTER's Source-0/Source-1
    // precedence (issue #666 slice 4b): an authored member nests under its
    // authored root (authored wins over a config parent); a class PROVEN
    // root by a member's authored declaration stays top-level even when
    // config declares it a child. Undecided boundaries keep the config
    // shape exactly.
    let authored_routing =
        crate::ddd::aggregate::authored_routing_parent(db, config, domain, entity_title).await;
    let authored_proven_root = authored_routing.is_none()
        && crate::ddd::aggregate::authored_root_proven(
            db,
            &config.defaults.type_suffix,
            entity_title,
        )
        .await;
    let scoped = if authored_proven_root {
        None
    } else if authored_routing.is_some() {
        Some("parent_id")
    } else {
        (entity_cfg.and_then(|cfg| cfg.role.as_deref()) == Some("child")).then_some("parent_id")
    };
    let auditable = crate::api::handler::resolve_is_auditable(db, entity_title, config, domain)
        .await
        .map_err(|e| e.to_string())?;

    // The design surface gates the execution legs: delegation targets must
    // survive the #449 op-set mapping (delete → commands.delete, findById
    // → queries.find_by_id) to lower. The same surface carries the machine
    // (P0.5): `save`/`update` delegations bind a transition when the op
    // matches one, and the op-level `when` lowering binds declared states.
    let design_surface = DddDesignSurface::from_graph(db).await.ok();
    let surface_ops = design_surface
        .as_ref()
        .and_then(|s| s.operations_for(entity_title))
        .unwrap_or_default();
    let machine = design_surface
        .as_ref()
        .and_then(|s| s.machine_for(entity_title));
    // The machine's kernel registry id (issue #818) — the same derivation
    // the kernel emitter uses, so the emitted embed and the rendered probe
    // share one key.
    let machine_id = design_surface
        .as_ref()
        .and_then(|s| s.machine_kernel_id_for(entity_title));
    // Issue #306/#768: the collection projection read calls the entity's
    // `list_filtered`, whose arity grows a `sort: Option<(String, bool)>`
    // argument exactly when the QUERY plane took it — `list` plus a non-empty
    // sort plan. Resolved through the query plane's own resolver
    // (`resolve_ux_sort_plan` reads only `project.ux.ux`), so the two planes
    // cannot drift; a ux-less project pays nothing.
    let ux_sort_fields = match &body.ux {
        Some(_) if surface_ops.iter().any(|op| op == "list") => {
            let mut project = crate::ProjectConfig::default();
            project.ux.ux = body.ux.clone();
            !crate::ux::sort::resolve_ux_sort_plan(db, config, &project, entity_title, domain)
                .await
                .map_err(|e| e.to_string())?
                .fields
                .is_empty()
        }
        _ => false,
    };
    // Issue #778: the handler-template names (and judgements) a pre-rendered
    // execution block splices are the handler generator's OWN inputs — the
    // `id_param` comment above, plus the nested-child scoped reload and the
    // auditable query arity, exactly as the handler's `role`/`is_auditable`
    // decide them. So the `delete`/`update` arms render the same command
    // slots, reload and prose the template would.
    // Issue #1091: the `*_returning` methods the command plane emits for this
    // entity — the command generator's own decision, so a returning call
    // never names a method that was not generated.
    let (returning, gather_tree) =
        returning_writes(db, config, domain, entity_title, &schema, body).await?;
    let render_facts = ExecutionRenderFacts {
        domain: domain.to_string(),
        entity_name: schema.rust_type_name().clone(),
        entity_table: module_name.clone(),
        id_param: id_param.clone(),
        domain_types_crate: body.domain_types_crate.clone(),
        nested_child: scoped.is_some(),
        auditable,
        ux_sort_fields,
        pipelined_reads: body.pipelined_reads,
        update_returning: returning.update,
        create_returning: returning.create,
        optimistic_lock: returning.optimistic_lock,
    };
    let machine_states: Vec<String> = machine
        .as_ref()
        .map(|m| m.states().into_iter().map(str::to_string).collect())
        .unwrap_or_default();
    // The declared raise vocabulary a statement body lowers against (issue
    // #662). Read only when a bodied op exists OR any op (service or
    // aggregate-child, issue #665) declares a `throws` vocabulary — a
    // throws-only model still needs the declared-error table to resolve
    // its vocabulary against. Otherwise the model pays no extra graph read.
    let raises = if models.iter().any(|model| {
        model.services.iter().any(|service| {
            service
                .operations
                .iter()
                .any(|op| !op.bodies.is_empty() || !op.throws.is_empty())
        }) || model.designs.iter().any(|design| {
            design
                .child_operations
                .iter()
                .any(|op| !op.throws.is_empty())
        })
    }) {
        raise_table(db, domain).await?
    } else {
        crate::ddd::body_lower::RaiseTable::default()
    };

    // Issues #912/#915: the body plane's identity key and the entity's
    // routable mox operations (read only when a bodied op exists).
    let any_body = models.iter().any(|model| {
        model
            .services
            .iter()
            .any(|s| s.operations.iter().any(|op| !op.bodies.is_empty()))
    });
    let identity = crate::db::ddl::sole_identity_column(&props).and_then(|column| {
        props
            .iter()
            .find(|p| p.is_id && (p.pg_column_name() == column || to_snake_case(&p.name) == column))
            .map(|p| crate::ddd::body_lower::IdentityKey {
                rust_name: if p.rust_field_name().is_empty() {
                    column.clone()
                } else {
                    p.rust_field_name().clone()
                },
                uuid: p.rust_field_type().contains("Uuid"),
            })
    });
    let mox_ops = if any_body {
        crate::api::handler::routable_mox_ops(db, entity_title, &schema.rust_type_name()).await
    } else {
        Vec::new()
    };
    let mut routes: Vec<ServiceOpRoute> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for model in &models {
        for service in &model.services {
            for op in &service.operations {
                if op.is_protected {
                    continue;
                }
                let Some(bound) = bind_entity(model, op, db, &type_suffix).await else {
                    continue;
                };
                if bound != entity_title || !seen.insert(op.name.clone()) {
                    continue;
                }
                let snake = to_snake_case(&op.name);
                // The route's record load rides the #449 invariant: the
                // entity's query plane carries `find_by_id` iff its design
                // surface exposes `read`. Capability clauses can bind
                // non-root entities (e.g. a PaySlip/`Coverage` noun), which
                // expose no read — those routes render without the record
                // load and with a response-less authorize fn (crewbase#71;
                // #595 follow-up). `when`-conditioned ops on such entities
                // are a generation error (fail closed).
                // Issue #767: a create-shaped op (no body, no record load, a
                // return slot resolving to the bound entity, one modeled INPUT
                // boundary parameter) is COLLECTION-level — there is no record
                // to load, so the route carries no id path and the gate takes
                // no response.
                // Issue #980: an abstract op that invokes decision services
                // and returns an output DTO evaluates over the loaded record.
                let evaluate = super::sql_read::evaluate_plan(op, model, body.dto_casing);
                let create_shape = evaluate.is_none()
                    && create_shape_candidate(op, model, entity_title, &surface_ops, scoped);
                let projection_shape = if evaluate.is_some() {
                    None
                } else {
                    super::projection::projection_shape_candidate(
                        op,
                        model,
                        entity_title,
                        scoped,
                        &boundary_index,
                    )
                };
                // Issue #977: a delegation to a DD10 checked-SQL repository
                // operation is a collection-level read — no record to load.
                let sql_target = if create_shape {
                    None
                } else {
                    super::sql_read::sql_read_target(op, model, entity_title)
                };
                let record_load = !create_shape
                    && sql_target.is_none()
                    && !projection_shape.unwrap_or(false)
                    && surface_ops.iter().any(|o| o == "read");
                // Issue #663: resolve the op's injected-scope `when` paths
                // into the per-scope plans the rendered gate loads (schema,
                // domain, query slot, FK) plus the class fields the
                // comparison lowers over. Unresolvable shapes are named
                // generation errors — never a silently narrower guard.
                let injected = resolve_injected_scopes(
                    db,
                    config,
                    entity_title,
                    op,
                    &props,
                    &design_surface,
                    body.workers_topology,
                )
                .await?;
                let injected_guard = super::injected_guard::injected_guard_facts(op, &injected);
                let authorize_fn = render_authorize_fn_with_injected(
                    &snake,
                    &op.name,
                    &service.name,
                    &op.capabilities,
                    op.condition.as_deref(),
                    &format!(
                        "crate::domain::{domain}::{module_name}::dto_response::{response_type}"
                    ),
                    surface.as_ref(),
                    &fields,
                    entity_title,
                    record_load,
                    &machine_states,
                    &injected,
                )?;
                // Issue #767: the create-shaped op's boundary IS the
                // collection-level create payload, so its body resolves too.
                let params = if op.bodies.is_empty() && !create_shape {
                    Vec::new()
                } else {
                    crate::ddd::body_lower::body_params(
                        &op.name,
                        &op.params,
                        &boundary_index,
                        &body.domain_types_crate,
                        body.dto_casing,
                    )
                    .map_err(|refusal| refusal.0)?
                };
                let throws: Vec<String> = op
                    .throws
                    .iter()
                    .filter_map(|json| json.get("name").and_then(serde_json::Value::as_str))
                    .map(str::to_string)
                    .collect();
                let shape = RouteShape {
                    domain,
                    entity_title,
                    entity_name: &schema.rust_type_name(),
                    entity_table: &module_name,
                    id_param: &id_param,
                    scoped,
                    auditable,
                    returning,
                    domain_types_crate: &body.domain_types_crate,
                    dto_casing: body.dto_casing,
                    fields: &fields,
                    identity: identity.as_ref(),
                    mox_ops: &mox_ops,
                    surface_ops: &surface_ops,
                    record_load,
                    machine: machine.as_ref(),
                    machine_id: machine_id.as_deref(),
                    raises: &raises,
                    params: &params,
                    throws: &throws,
                };
                if create_shape && op.delegation_target.is_some() {
                    // The predicate's widened `save`-delegation arm changes the
                    // op's lowering from an item-addressed update to a
                    // collection-level create; name it so a consumer can see
                    // the reclassification (unreachable through the pinned
                    // compiler, reachable through a hand-built artifact).
                    crate::ddd::design::warn_once(
                        &format!("create-shape:{}::{}", service.name, op.name),
                        &format!(
                            "service op `{}` returns the bound entity with a lone input \
                             boundary and delegates to `save` — it lowers as a \
                             COLLECTION-level create (201) rather than an item-addressed \
                             update",
                            op.name
                        ),
                    );
                }
                let execution = if let Some(plan) = evaluate {
                    ExecutionKind::Evaluate { plan }
                } else if create_shape {
                    create_execution(
                        db,
                        config,
                        domain,
                        entity_title,
                        op,
                        &params,
                        &boundary_index,
                    )
                    .await?
                } else if let Some((repo, repo_op)) = sql_target {
                    super::sql_read::sql_read_execution(op, repo, repo_op, design_surface.as_ref())?
                } else if let Some(collection) = projection_shape {
                    super::projection::projection_read_execution(
                        op,
                        entity_title,
                        &boundary_index,
                        collection,
                        body.dto_casing,
                        &surface_ops,
                    )
                    .await?
                } else {
                    execution_for(op, model, config, &service.name, &shape)?
                };
                let covered = covered_statuses(&execution);
                let raise_responses =
                    throws_responses(&raises, &op.name, &service.name, &throws, &covered)?;
                // Issue #671: the op's `invokes`, resolved and checked.
                let decision_calls = crate::ddd::decisions::route_decision_calls(
                    op,
                    model,
                    &service.name,
                    entity_title,
                    &fields,
                    &manual_fns,
                    body.dto_casing,
                    &execution,
                    record_load,
                )?;
                let mut route = ServiceOpRoute {
                    service: service.name.clone(),
                    op_name: op.name.clone(),
                    fn_name: format!("service_op_{snake}"),
                    snake,
                    capabilities: op.capabilities.clone(),
                    authorize_fn,
                    execution,
                    record_load,
                    record_unread: false,
                    authorize_async: !injected.is_empty(),
                    authorize_unit: injected.iter().any(|scope| scope.direct_load.is_some()),
                    self_guard_block: String::new(),
                    client_guard: None,
                    api_key: super::policy::api_key_gate(surface.as_ref(), &op.capabilities),
                    injected_guard,
                    invariant_block: None,
                    // The create arm's two post-pass blocks (the handler
                    // generator attaches them like `invariant_block`; the
                    // pre-wiring routes carry none).
                    create_guard_block: String::new(),
                    create_invariant_block: String::new(),
                    throws,
                    raise_responses,
                    render_facts: render_facts.clone(),
                    execution_block: String::new(),
                    publish_arg: None,
                    gather: None,
                    decision_calls,
                };
                // Issue #1113 ask 3: the guard the page can decide from the
                // record it holds hides the action button it would refuse.
                if injected.is_empty() && record_load {
                    route.client_guard = op.condition.as_deref().and_then(|condition| {
                        super::client_guard::lower_client_guard(
                            condition,
                            &fields,
                            &machine_states,
                            body.dto_casing,
                        )
                    });
                }
                // Issue #1113: the configured caller guard, rendered over
                // the loaded record.
                if let Some(block) =
                    super::self_guard::plan_self_guard(super::self_guard::SelfGuardInput {
                        db,
                        config,
                        service: &service.name,
                        op: &op.name,
                        entity_title,
                        props: &props,
                        record_load,
                        row_lock: body.row_lock,
                        key_bypass: surface.as_ref().is_none_or(|policy| policy.key_bypass),
                    })
                    .await?
                {
                    route.self_guard_block = block;
                }
                // Issue #1091 Phase 3: the record and the op's read models
                // in one gather function call.
                route.gather = gather_tree.as_ref().and_then(|tree| {
                    crate::db::statement_fns_gather::plan_for_route(
                        tree,
                        &route.snake,
                        &route.decision_calls,
                        route.record_load,
                        scoped.is_some(),
                    )
                });
                // Issue #778: the pre-rendered execution body (seam/read/
                // delete here; the remaining arms stay template-owned).
                route.execution_block = render_execution_block(&route);
                routes.push(route);
            }
        }
    }

    let child_ctx = ChildOpCtx {
        models: &models,
        db,
        config,
        domain,
        entity_title,
        type_suffix: &type_suffix,
        is_entity: schema.is_entity,
        entity_cfg,
        surface: surface.as_ref(),
        fields: &fields,
        module_name: &module_name,
        response_type: &response_type,
        machine_states: &machine_states,
        raises: &raises,
        boundaries: &boundary_index,
        domain_types_crate: &body.domain_types_crate,
        dto_casing: body.dto_casing,
        authored_parent: authored_routing.as_ref(),
        surface_ops: &surface_ops,
        render_facts: &render_facts,
        row_lock: body.row_lock,
    };
    child_op_routes(child_ctx, &mut seen, &mut routes).await?;
    // Issue #1109: child operations over the root's CONTAINED collections
    // act on the root's own child table, so they mount on the root.
    if schema.is_entity {
        super::contained::contained_child_routes(child_ctx, &mut seen, &mut routes).await?;
    }

    Ok(routes)
}

// ── Injected-scope `when` guards (issue #663) ──────────────────────────

/// Resolve an op's injected-scope `when` paths (issue #663) into the
/// per-scope plans the rendered gate loads: the injected class's schema
/// (exact → `+type_suffix`), its owning domain and query slot, the
/// auditable `find_by_id` arity, and the own-record FK carrying the id.
/// Every unresolvable shape is a named generation error — the closed
/// subset refuses, it never silently narrows. An op with no injected
/// paths resolves to an empty vec without touching the graph again.
#[allow(clippy::too_many_arguments)]
async fn resolve_injected_scopes(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    entity_title: &str,
    op: &codegraph_core::types::DddServiceOperation,
    props: &[PropertyNode],
    design_surface: &Option<DddDesignSurface>,
    workers_topology: bool,
) -> Result<Vec<InjectedScope>, String> {
    let type_suffix = config.defaults.type_suffix.clone();
    // Distinct injected scopes, in the condition's declaration order.
    let mut requested: Vec<(String, String)> = Vec::new();
    for path in &op.condition_paths {
        if let codegraph_core::types::DddConditionScope::Injected { repository, class } =
            &path.scope
            && !requested.iter().any(|(r, c)| r == repository && c == class)
        {
            requested.push((repository.clone(), class.clone()));
        }
    }
    if requested.is_empty() {
        return Ok(Vec::new());
    }
    let mut scopes = Vec::with_capacity(requested.len());
    for (repository, class) in &requested {
        let Some(title) = schema_title_for_class(db, class, &type_suffix).await else {
            return Err(format!(
                "service op `{}`: the `when` guard's injected path `{repository}.…` names \
                 class `{class}`, which resolves to no schema in the graph — the injected \
                 repository's design must bind a modeled class",
                op.name
            ));
        };
        let Some(injected_schema) = db.get_schema(&title).await.map_err(|e| e.to_string())? else {
            return Err(format!(
                "service op `{}`: the injected class `{class}` resolved to `{title}`, \
                 which is not in the graph",
                op.name
            ));
        };
        let Some(injected_domain) = injected_schema.domain.clone() else {
            return Err(format!(
                "service op `{}`: the injected class `{class}` (`{title}`) carries no \
                 domain on its schema — the AppState query slot cannot be resolved",
                op.name
            ));
        };
        // A child-role injected entity exposes no plain `find_by_id` (its
        // plane is parent-scoped) — refuse with the modeling fix named.
        // The AUTHORED child (issue #666 slice 4b) is parent-scoped too:
        // its query plane carries the parent-scoped read through the same
        // authored nesting the router and handler consume.
        let injected_cfg = config
            .domains
            .get(&injected_domain)
            .and_then(|entry| entry.get_entity_config(&title));
        let injected_authored =
            crate::ddd::aggregate::authored_routing_parent(db, config, &injected_domain, &title)
                .await;
        if injected_cfg.and_then(|cfg| cfg.role.as_deref()) == Some("child")
            || injected_authored.is_some()
        {
            return Err(format!(
                "service op `{}`: the injected repository `{repository}` binds `{title}`, a \
                 child-role entity whose query plane is parent-scoped (`find_by_id_scoped`) — \
                 an injected `when` path cannot address it; bind the guard on the root \
                 aggregate's service operation instead",
                op.name
            ));
        }
        // The injected plane must expose `read` — the guard's load rides
        // the repository plane's own query (the #449 invariant).
        let surface_ops = design_surface
            .as_ref()
            .and_then(|s| s.operations_for(&title))
            .unwrap_or_default();
        if !surface_ops.iter().any(|o| o == "read") {
            return Err(format!(
                "service op `{}`: the injected repository `{repository}` binds `{title}`, \
                 whose design surface exposes no `read` — the guard's load has no query to \
                 ride; declare `findById` on the injected repository",
                op.name
            ));
        }
        // The id source: exactly ONE scalar entity-ref feature on the op's
        // entity targeting the injected class. Zero or ambiguous is a
        // named error — the guard has no honest record to load.
        let class_leaf = short_class_name(class);
        let fks: Vec<&PropertyNode> = props
            .iter()
            .filter(|p| {
                !p.is_array
                    && p.effective_kind()
                        == Some(codegraph_type_contracts::RefClassificationKind::EntityReference)
                    && p.ref_target.as_deref().is_some_and(|target| {
                        // A JSON-ingested ref keeps its raw `$ref` path
                        // (`dom/json/X.json`): compare its file stem.
                        let target = ref_target_stem(target);
                        target == title
                            || target == class_leaf
                            || format!("{class_leaf}{type_suffix}") == target
                    })
            })
            .collect();
        let fk = match fks.as_slice() {
            [] => {
                return Err(format!(
                    "service op `{}`: the `when` guard reads `{repository}.…` (class \
                     `{class_leaf}`), but its bound entity `{entity_title}` carries no \
                     `{class_leaf}`-typed reference — the guard has no id source; add a \
                     `refers {class_leaf} timecard`-style feature to `{entity_title}`",
                    op.name
                ));
            }
            [only] => (only.rust_field_name().clone(), only.is_nullable),
            many => {
                let names: Vec<String> = many.iter().map(|p| p.rust_field_name().clone()).collect();
                return Err(format!(
                    "service op `{}`: `{entity_title}` carries more than one \
                     `{class_leaf}`-typed reference (`{}`) — the injected guard's id source is \
                     ambiguous; point the guard at exactly one reference (or a dedicated \
                     service parameter, a recorded follow-up)",
                    op.name,
                    names.join("`, `")
                ));
            }
        };
        let injected_fields = db.get_properties(&title).await.map_err(|e| e.to_string())?;
        let machine = design_surface.as_ref().and_then(|s| s.machine_for(&title));
        let scope_fields = fields_for(&injected_fields);
        // Issue #1113: under workers the worker crate holds no other
        // domain's query slot, so the related row is read with one
        // statement on the request's own unit (same transaction, same RLS
        // session — every domain shares the database).
        let direct_load = if workers_topology {
            Some(
                direct_load(
                    db,
                    config,
                    op,
                    repository,
                    &title,
                    &injected_domain,
                    &injected_schema,
                    &injected_fields,
                    &scope_fields,
                )
                .await?,
            )
        } else {
            None
        };
        scopes.push(InjectedScope {
            root: repository.clone(),
            local: to_snake_case(repository),
            slot: format!("{injected_domain}_{}", injected_schema.pg_table_name()),
            auditable: crate::api::handler::resolve_is_auditable(
                db,
                &title,
                config,
                &injected_domain,
            )
            .await
            .map_err(|e| e.to_string())?,
            fk_field: fk.0,
            fk_optional: fk.1,
            fields: scope_fields,
            machine: machine.map(|m| InjectedMachine {
                states: m.states().into_iter().map(str::to_string).collect(),
                field: m.field,
                initial: m.initial,
            }),
            direct_load,
        });
    }
    Ok(scopes)
}

/// The title a `ref_target` names: the target itself, or the file stem of a
/// raw JSON `$ref` path (`compensation/json/CompensationType.json` →
/// `CompensationType`).
pub(crate) fn ref_target_stem(target: &str) -> &str {
    let leaf = target.rsplit('/').next().unwrap_or(target);
    leaf.strip_suffix(".json").unwrap_or(leaf)
}

/// The Workers load of one injected scope (issue #1113): the columns the
/// guard's condition reads from that scope, the schema-qualified table, and
/// its live predicate. A field the condition reads that has no column is a
/// named error (never a silently narrower guard).
#[allow(clippy::too_many_arguments)]
async fn direct_load(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    op: &codegraph_core::types::DddServiceOperation,
    repository: &str,
    title: &str,
    domain: &str,
    schema: &codegraph_core::types::SchemaNode,
    props: &[PropertyNode],
    fields: &std::collections::HashMap<String, super::types::FieldInfo>,
) -> Result<super::when_lower::DirectLoad, String> {
    let mut columns: Vec<super::when_lower::DirectColumn> = Vec::new();
    for path in &op.condition_paths {
        let codegraph_core::types::DddConditionScope::Injected {
            repository: root, ..
        } = &path.scope
        else {
            continue;
        };
        if root != repository {
            continue;
        }
        let name = path.field.split('.').next().unwrap_or(&path.field);
        let (Some(field), Some(prop)) = (
            fields.get(name),
            props
                .iter()
                .find(|p| p.name == name || to_snake_case(&p.name) == name),
        ) else {
            return Err(format!(
                "service op `{}`: the `when` guard reads `{repository}.{name}`, which is \
                 not a stored field of `{title}`",
                op.name
            ));
        };
        if columns.iter().any(|c| c.rust_name == field.rust_name) {
            continue;
        }
        if let Some(column) =
            super::when_lower::DirectColumn::for_field(field, &prop.pg_column_name())
        {
            columns.push(column);
        }
    }
    let live = crate::lifecycle::EntityLifecycle::resolve(db, config, domain, title)
        .await
        .map_err(|e| e.to_string())?
        .soft_delete
        .map(|marker| marker.sql_live(&format!("\"{}\"", marker.column)));
    Ok(super::when_lower::DirectLoad {
        table: format!("\"{domain}\".\"{}\"", schema.pg_table_name()),
        live,
        columns,
    })
}

/// The execution lowering for one aggregate child operation (issue #661).
///
/// A child action drives the CHILD entity's command plane:
///
/// - `add` → the child's create command (create-and-link into the parent's
///   child collection: the command writes the parent back-ref from the path);
/// - `save` → the child's update command over the parent-scoped record;
/// - `remove` → the child's delete command over the parent-scoped record.
///
/// Shapes that cannot be bound FAITHFULLY answer the 501 seam naming the
/// fix — never a silently broader write, never a patch of the parent row.
/// The #767 create-shaped predicate (see [`create_execution`]).
///
/// A create-shaped op declares no statement body and no machine transition,
/// binds the route entity, exposes the entity's `create` op, and has exactly
/// one parameter that is a modeled INPUT boundary — with a return slot that
/// resolves to the bound entity's designed class. A nested child entity is
/// NOT create-shaped: its create rides the child-op plane (the parent anchor
/// is the route), so a child's abstract op keeps its 501 seam.
///
/// A `save` DELEGATION is also accepted (the issue's widened predicate), even
/// though the pinned compiler cannot express one: a delegating service member
/// declares no parameter list (`name => Repository.save;`), so the shape is
/// reachable only through a hand-built/stale artifact. The arm stays for that
/// class rather than silently lowering it as an update.
pub(super) fn create_shape_candidate(
    op: &codegraph_core::types::DddServiceOperation,
    model: &codegraph_core::types::DddModelGraph,
    entity_title: &str,
    surface_ops: &[String],
    scoped: Option<&str>,
) -> bool {
    if !op.bodies.is_empty()
        || op.transition.is_some()
        || op.condition.is_some()
        || scoped.is_some()
    {
        // A `when` guard evaluates over the LOADED record; a collection-level
        // create has none, so a guarded op keeps its pre-#767 item-addressed
        // 501 seam instead of becoming a hard authorize-lowering error (a
        // guard over the CREATED record — what the CRUD create's eligibility
        // plane does — is a recorded follow-up).
        return false;
    }
    if !surface_ops.iter().any(|o| o == "create") {
        return false;
    }
    if op.params.len() != 1 {
        return false;
    }
    // No delegation, or the repository `save` (create-or-update) builtin.
    match op.delegation_operation.as_deref() {
        None => {}
        Some(operation) if operation.eq_ignore_ascii_case("save") => {}
        Some(_) => return false,
    }
    // The lone parameter must be a modeled DTO boundary.
    if crate::ddd::signature::signature_type(&op.params[0].type_json)
        .dto_name()
        .is_none()
    {
        return false;
    }
    // The return slot must resolve to the bound entity's designed class.
    let Some(return_name) = crate::ddd::signature::signature_type_opt(op.return_type.as_ref())
        .and_then(|slot| slot.class_name().map(str::to_string))
    else {
        return false;
    };
    let Some(entity_class) = model
        .designs
        .iter()
        .find(|d| d.resolved_title.as_deref() == Some(entity_title))
        .map(|d| d.class.as_str())
    else {
        return false;
    };
    short_class_name(&return_name) == short_class_name(entity_class)
}

/// Lower a create-shaped op (issue #767) into the collection-level create
/// body: the lone modeled boundary parameter becomes the entity's
/// `Create{Entity}Request` through the shared field-identity mapping
/// ([`crate::ddd::boundary_map::plan_boundary_request`]). Every unmappable
/// member is a NAMED generation error — never a silently dropped field.
async fn create_execution(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    entity_title: &str,
    op: &codegraph_core::types::DddServiceOperation,
    params: &[crate::ddd::body_params::BodyParam],
    boundaries: &crate::ddd::dto_boundaries::DtoBoundaryIndex,
) -> Result<ExecutionKind, String> {
    let Some(param) = params.first() else {
        return Err(format!(
            "service op `{}` is create-shaped (returns the bound entity with one modeled \
             boundary parameter) but the body plane resolved no parameter — regenerate \
             the graph",
            op.name
        ));
    };
    if !param.direct_body {
        return Err(format!(
            "service op `{}` is create-shaped, but its body resolves to more than one \
             parameter — a create-shaped op takes exactly ONE input boundary",
            op.name
        ));
    }
    if param.optional {
        // An optional boundary extracts to `Option<Boundary>`, and the mapped
        // construction reads the boundary's FIELDS — a create body is always
        // present by definition, so an optional one is refused by name rather
        // than emitting a handler that dereferences an Option.
        return Err(format!(
            "service op `{}` is create-shaped and its boundary parameter is OPTIONAL \
             (`0..1`); a collection-level create body is always present — declare the \
             parameter required",
            op.name
        ));
    }
    let boundary_name = crate::ddd::signature::signature_type(&op.params[0].type_json)
        .dto_name()
        .unwrap_or_default()
        .to_string();
    let Some(shape) = boundaries.get(&boundary_name) else {
        return Err(format!(
            "service op `{}`: boundary `{boundary_name}` resolves to no modeled DTO shape",
            op.name
        ));
    };
    let plan = crate::ddd::boundary_map::plan_boundary_request(
        crate::ddd::boundary_map::BoundaryTarget {
            db,
            config,
            domain,
            entity_title,
        },
        shape,
        crate::ddd::boundary_map::BoundaryShapeSet {
            shapes: boundaries.shape_map(),
            module_of: boundaries.module_of(),
        },
        crate::ddd::boundary_map::RequestDtoKind::Create,
        param,
    )
    .await
    .map_err(|reason| format!("service op `{}`: {reason}", op.name))?;
    Ok(ExecutionKind::Create {
        plan: super::types::BoundaryPayloadPlan {
            dto_prefix: "Create".to_string(),
            extraction: plan.extraction,
            construct: plan.construct,
            defaulted: plan.defaulted,
            server_defaults: plan.server_defaults,
            request_body: param.request_body.clone(),
            sample: param.sample.clone(),
            required_class_refs: plan.required_class_refs,
        },
    })
}

/// Lower one aggregate child operation (issue #661), binding a modeled INPUT
/// boundary whose source class IS the child (issue #767) instead of WARNing
/// about it.
///
/// A boundary for ANOTHER class — or one whose source does not resolve to the
/// child — keeps the pre-#767 behavior: the child's generated request DTO is
/// bound and the source-class mismatch is WARNed once, naming it.
#[allow(clippy::too_many_arguments)]
async fn child_execution(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    child_title: &str,
    type_suffix: &str,
    boundaries: &crate::ddd::dto_boundaries::DtoBoundaryIndex,
    domain_types_crate: &str,
    dto_casing: crate::project_config::DtoKeyCasing,
    op: &codegraph_core::types::DddServiceOperation,
    action: ChildAction,
    scope: &codegraph_core::types::DddChildRef,
    surface_ops: &[String],
    record_load: bool,
) -> Result<ExecutionKind, String> {
    let required = match action {
        ChildAction::Add => "create",
        ChildAction::Save => "update",
        ChildAction::Remove => "delete",
    };
    if !surface_ops.iter().any(|o| o == required) {
        return Ok(seam(format!(
            "child operation `{}` (action `{}`) needs the child's `{}` operation, but the \
             child's design exposes no `{}` — its repository must declare `{}` for the \
             action to lower",
            op.name,
            action.as_str(),
            required,
            required,
            match action {
                ChildAction::Add => "save",
                ChildAction::Save => "save",
                ChildAction::Remove => "delete",
            }
        )));
    }
    // A child action binds its input from the request BODY: zero parameters,
    // or exactly one object-shaped carrier (the child class or a DTO
    // boundary). A scalar/collection parameter has no honest binding — the
    // child id rides the route path, and everything else is a payload.
    if let Some(param) = op.params.first()
        && (op.params.len() > 1 || !is_body_carrier(param, &scope.class))
    {
        return Ok(seam(format!(
            "child operation `{}` declares parameter `{}` ({}), which has no executable \
             binding: a child action takes its payload from the request body — write \
             the parameter as the child class or a DTO boundary, and let the child id \
             ride the route path",
            op.name,
            param.name,
            body_carrier_hint(&param.type_json)
        )));
    }
    // Issue #767: a modeled DTO boundary is an accepted carrier, and — when
    // its source class resolves to THIS child — it now IS the child's
    // request DTO: the handler deserializes the boundary and constructs the
    // generated `Create{Child}Request` / `Update{Child}Request` from it.
    let mut payload = None;
    if let Some(param) = op.params.first()
        && let Some(boundary_name) = param
            .type_json
            .get("dto")
            .and_then(serde_json::Value::as_str)
        && action != ChildAction::Remove
    {
        let shape = boundaries.get(boundary_name);
        let source_name = shape.and_then(|s| s.source_json.as_ref()).and_then(|json| {
            crate::ddd::signature::signature_type_opt(Some(json))
                .and_then(|slot| slot.class_name().map(str::to_string))
        });
        let resolves_to_child = match source_name {
            Some(class) => {
                schema_title_for_class(db, &class, type_suffix)
                    .await
                    .as_deref()
                    == Some(child_title)
            }
            None => false,
        };
        if let (true, Some(shape)) = (resolves_to_child, shape) {
            // An optional carrier extracts to `Option<Boundary>`, which the
            // mapped construction cannot read (it accesses the boundary's
            // fields). Refuse by name.
            let optional = param
                .multiplicity
                .as_ref()
                .and_then(|json| {
                    serde_json::from_value::<phero_ir::Multiplicity>(json.clone()).ok()
                })
                .is_some_and(|m| m.lower == 0);
            if optional {
                return Err(format!(
                    "child operation `{}` of `{}`: the modeled boundary parameter is \
                     OPTIONAL (`0..1`); a child action's payload is always present — \
                     declare the parameter required",
                    op.name, scope.class
                ));
            }
            let kind = match action {
                ChildAction::Add => crate::ddd::boundary_map::RequestDtoKind::Create,
                _ => crate::ddd::boundary_map::RequestDtoKind::Update,
            };
            let params = crate::ddd::body_lower::body_params(
                &op.name,
                &op.params,
                boundaries,
                domain_types_crate,
                dto_casing,
            )
            .map_err(|refusal| refusal.0)?;
            let Some(param) = params.first() else {
                return Err(format!(
                    "child operation `{}`: the modeled boundary parameter resolved to \
                     nothing — regenerate the graph",
                    op.name
                ));
            };
            let plan = crate::ddd::boundary_map::plan_boundary_request(
                crate::ddd::boundary_map::BoundaryTarget {
                    db,
                    config,
                    domain,
                    entity_title: child_title,
                },
                shape,
                crate::ddd::boundary_map::BoundaryShapeSet {
                    shapes: boundaries.shape_map(),
                    module_of: boundaries.module_of(),
                },
                kind,
                param,
            )
            .await
            .map_err(|reason| {
                format!(
                    "child operation `{}` of `{}`: {reason}",
                    op.name, scope.class
                )
            })?;
            payload = Some(super::types::BoundaryPayloadPlan {
                dto_prefix: kind.dto_prefix().to_string(),
                extraction: plan.extraction,
                construct: plan.construct,
                defaulted: plan.defaulted,
                server_defaults: plan.server_defaults,
                request_body: param.request_body.clone(),
                sample: param.sample.clone(),
                required_class_refs: plan.required_class_refs,
            });
        } else {
            crate::ddd::design::warn_once(
                &format!("child-dto-payload:{}::{}", scope.class, op.name),
                &format!(
                    "child operation `{}` declares modeled DTO boundary `{boundary_name}`, \
                     but its source class does not resolve to the child entity `{child_title}`; \
                     the operation binds the child's generated request DTO (declare the \
                     boundary `from {child_title}` to carry its members instead)",
                    op.name
                ),
            );
        }
    }
    // Issue #1107: a guard that reads the aggregate root (`root.<field>`)
    // has a record to evaluate — the parent — so it is planned by the
    // child loop's root-guard pass instead of seamed here.
    if op.condition.is_some() && !super::root_guard::reads_root(op) {
        if action == ChildAction::Add {
            return Ok(seam(format!(
                "child operation `{}` declares a `when` guard, but `add` runs before the \
                 child row exists — the guard types against a record that is not there \
                 (guard a `save`/`remove` action, or validate in the payload)",
                op.name
            )));
        }
        if !record_load {
            return Ok(seam(format!(
                "child operation `{}` declares a `when` guard, but the child entity exposes \
                 no `read` operation — the guard has no loaded record to evaluate",
                op.name
            )));
        }
    }
    Ok(ExecutionKind::ChildOp {
        action,
        feature: scope.feature.clone(),
        child_class: scope.class.clone(),
        read_back: surface_ops.iter().any(|o| o == "read"),
        // The parent load rides the child-op loop in `routes_for_entity`
        // (issue #692) — it resolves the parent's query slot with graph
        // access this sync lowering does not have, and only for a LOWERED
        // add (a seamed add renders the 501 arm, never the create).
        parent_load: None,
        payload,
        root_guard: None,
    })
}

/// The parent load-or-404 plan for one lowered collection-level child
/// `add` (issue #692). The `add` writes the child row with the parent's FK
/// taken from the path, so the handler renders a parent load-or-404 BEFORE
/// the create: the parent's own RLS-scoped query plane answers `None` for
/// a bogus or foreign-org parent, and the route turns that into 404 —
/// never Postgres `23503` as a 500 (the domain error classifier maps only
/// scope/role/RLS markers).
///
/// Fail closed, the #663 refusal posture: the plan resolves the parent's
/// query slot AT GENERATION TIME with the exact rule the query plane uses
/// to emit `find_by_id` (`ddd::loaders::QueryLoaders`, issue #869 — the
/// derivation `templates/ddd/query.tera` renders from). A
/// parent whose resolved op set exposes no plain by-id load, and a
/// cross-domain parent (child ops are same-domain by construction), are
/// NAMED generation errors — never a handler that references a method the
/// query plane does not carry.
pub(super) async fn child_parent_load(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    parent_title: &str,
    op_name: &str,
) -> Result<super::types::ChildParentLoad, String> {
    let Some(parent_schema) = db
        .get_schema(parent_title)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Err(format!(
            "child operation `{op_name}`: the aggregate root `{parent_title}` resolves to no \
             schema in the graph — the collection add's parent load has no query slot to ride"
        ));
    };
    let parent_domain = parent_schema
        .domain
        .clone()
        .unwrap_or_else(|| domain.to_string());
    if parent_domain != domain {
        return Err(format!(
            "child operation `{op_name}`: the aggregate root `{parent_title}` lives in domain \
             `{parent_domain}`, but the child op routes in `{domain}` — child ops are \
             same-domain by construction, and the worker AppState carries only its own \
             domain's query slots (the #663 posture); declare the child under the root's \
             domain"
        ));
    }
    // The parent's resolved op set — the SAME resolver the query plane's
    // context builds from (`resolve_entity_operations`, which applies the
    // #449 design-surface override internally, title- and rust-name-keyed).
    let parent_ops = crate::api::api_model::resolve_entity_operations(
        db,
        config,
        &parent_domain,
        &parent_schema.title,
    )
    .await;
    let parent_cfg = config
        .domains
        .get(&parent_domain)
        .and_then(|entry| entry.get_entity_config(&parent_schema.title));
    let parent_candidates = db
        .get_parent_candidates()
        .await
        .map_err(|e| e.to_string())?;
    let parent_ref = crate::fk::resolve_parent_fk_column_same_domain(
        &parent_schema.title,
        &parent_candidates,
        parent_cfg,
        &parent_domain,
        config,
        db,
    )
    .await;
    // The query plane's own loader rule (issue #869) — never a hand-copied
    // mirror of the template gate.
    let has_find_by_id =
        crate::ddd::loaders::QueryLoaders::for_operations(&parent_ops, parent_ref.is_some())
            .find_by_id;
    if !has_find_by_id {
        return Err(format!(
            "child operation `{op_name}`: the collection add loads the parent aggregate \
             `{}` before its create (a bogus or foreign-org parent must answer 404, never \
             a 500), but the parent `{parent_title}`'s query plane exposes no plain \
             `find_by_id` — it emits only when the parent resolves `create` or `update`, \
             or `read`/`delete` without a parent-scoped FK. Declare `findById` (or `save`) \
             on the parent's repository",
            parent_schema.rust_type_name()
        ));
    }
    Ok(ChildParentLoad {
        entity: parent_schema.rust_type_name().clone(),
        module: parent_schema.pg_table_name().clone(),
        domain: parent_domain.clone(),
        auditable: crate::api::handler::resolve_is_auditable(
            db,
            &parent_schema.title,
            config,
            &parent_domain,
        )
        .await
        .map_err(|e| e.to_string())?,
    })
}

/// Whether a child operation's parameter is a request-body carrier: the
/// child class itself (a domain class reference) or a DTO boundary.
fn is_body_carrier(param: &codegraph_core::types::DddParam, child_class: &str) -> bool {
    if param.type_json.get("dto").is_some() {
        return true;
    }
    let Some(kind) = param.type_json.get("type").and_then(|t| t.as_str()) else {
        return false;
    };
    if kind != "class" {
        return false;
    }
    param
        .type_json
        .get("value")
        .and_then(|v| v.get("name"))
        .and_then(|n| n.as_str())
        .is_some_and(|name| name == short_class_name(child_class))
}

/// A human-readable spelling of a parameter's declared type for a refusal
/// (`a DTO boundary` / `the class X` / a primitive).
fn body_carrier_hint(type_json: &serde_json::Value) -> String {
    if let Some(dto) = type_json.get("dto").and_then(|d| d.as_str()) {
        return format!("the DTO boundary `{dto}`");
    }
    match type_json.get("type").and_then(|t| t.as_str()) {
        Some("class") => {
            let name = type_json
                .get("value")
                .and_then(|v| v.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("<unnamed>");
            format!("the class `{name}`")
        }
        Some("primitive") => "a primitive".to_string(),
        Some(other) => format!("a `{other}`"),
        None => "an unresolved type".to_string(),
    }
}

/// The entity title an operation binds to, if any (resolution order in the
/// module doc).
pub(crate) async fn bind_entity(
    model: &codegraph_core::types::DddModelGraph,
    op: &codegraph_core::types::DddServiceOperation,
    db: &dyn GraphQuerier,
    type_suffix: &str,
) -> Option<String> {
    // 0. An authored transition binding names a machine on the DELEGATION
    //    target's designed class (issue #660), so that class is the entity
    //    the operation acts on — it wins over a capability binding, whose
    //    class only GATES the route. Without this an op that both binds a
    //    capability elsewhere and a transition would route to the wrong
    //    aggregate and be refused downstream.
    if op.transition.is_some()
        && let Some(target) = op.delegation_target.as_deref()
        && let Some(repo) = model.repositories.iter().find(|r| r.name == target)
        && let Some(title) = schema_title_for_class(db, &repo.design_class, type_suffix).await
    {
        return Some(title);
    }
    // 1. Capability class binding.
    if !op.capabilities.is_empty()
        && let Ok(capabilities) = db.get_capabilities().await
    {
        for capability in &op.capabilities {
            if let Some(node) = capabilities.iter().find(|c| &c.name == capability)
                && let Some(title) = schema_title_for_class(db, &node.class, type_suffix).await
            {
                return Some(title);
            }
        }
    }
    // 2. Delegation to a repository of this model.
    if let (Some(target), _) = (&op.delegation_target, &op.delegation_operation)
        && let Some(repo) = model.repositories.iter().find(|r| &r.name == target)
        && let Some(title) = schema_title_for_class(db, &repo.design_class, type_suffix).await
    {
        return Some(title);
    }
    // 3. The statement body's `=> <Repository>` receiver (issue #662): a
    //    bodied op declares no delegation, so the primary repository the
    //    body orchestrates is its entity binding.
    if !op.bodies.is_empty()
        && let Some(receiver) = op.body_receiver.as_deref()
        && let Some(repo) = model.repositories.iter().find(|r| r.name == receiver)
        && let Some(title) = schema_title_for_class(db, &repo.design_class, type_suffix).await
    {
        return Some(title);
    }
    // 3. Signature: first class-typed param, then the return type. The slot is
    //    a `DddTypeRef` (DD3) — the shared classifier reads the adjacently
    //    tagged domain `TypeRef` and reports a DTO boundary as "no domain
    //    class" rather than misreading it.
    let class_of = |json: Option<&serde_json::Value>| -> Option<String> {
        match crate::ddd::signature::signature_type_opt(json)?.as_domain()? {
            phero_ir::TypeRef::Class { package, name } if package.is_empty() => Some(name.clone()),
            phero_ir::TypeRef::Class { package, name } => Some(format!("{package}::{name}")),
            _ => None,
        }
    };
    for param in &op.params {
        if let Some(class) = class_of(Some(&param.type_json))
            && let Some(title) = schema_title_for_class(db, &class, type_suffix).await
        {
            return Some(title);
        }
    }
    if let Some(class) = class_of(op.return_type.as_ref())
        && let Some(title) = schema_title_for_class(db, &class, type_suffix).await
    {
        return Some(title);
    }
    // Issue #768: a PROJECTION return binds through the boundary's source
    // class — a stateless projection read (`BookSummary allSummaries();`)
    // has no class-typed parameter, so the boundary's `from Book` IS the
    // entity binding.
    if let Some(return_json) = op.return_type.as_ref()
        && let Some(boundary) = crate::ddd::signature::signature_type(return_json).dto_name()
        && let Some(shape) = model.dto_shapes.iter().find(|s| s.name == boundary)
        && let Some(class) = crate::ddd::boundary_derive::shape_source_class(shape)
        && let Some(title) = schema_title_for_class(db, &class, type_suffix).await
    {
        return Some(title);
    }
    None
}

/// The child-op plane's inputs (issue #661): the resolved route context
/// `routes_for_entity` already gathered, grouped so the child loop can live
/// in its own function (the #751 line budget).
#[derive(Clone, Copy)]
pub(super) struct ChildOpCtx<'a> {
    pub(super) models: &'a [codegraph_core::types::DddModelGraph],
    pub(super) db: &'a dyn GraphQuerier,
    pub(super) config: &'a DomainConfig,
    pub(super) domain: &'a str,
    pub(super) entity_title: &'a str,
    pub(super) type_suffix: &'a str,
    pub(super) is_entity: bool,
    pub(super) entity_cfg: Option<&'a codegraph_config::EntityConfig>,
    pub(super) surface: Option<&'a PolicySurface>,
    pub(super) fields: &'a std::collections::HashMap<String, super::types::FieldInfo>,
    pub(super) module_name: &'a str,
    pub(super) response_type: &'a str,
    pub(super) machine_states: &'a [String],
    pub(super) raises: &'a crate::ddd::body_lower::RaiseTable,
    pub(super) boundaries: &'a crate::ddd::dto_boundaries::DtoBoundaryIndex,
    pub(super) domain_types_crate: &'a str,
    pub(super) dto_casing: crate::project_config::DtoKeyCasing,
    pub(super) authored_parent: Option<&'a crate::ddd::aggregate::AuthoredParent>,
    pub(super) surface_ops: &'a [String],
    /// The handler-template names a pre-rendered execution block splices
    /// (issue #778) — the CHILD's own, since the ctx entity IS the child.
    pub(super) render_facts: &'a ExecutionRenderFacts,
    /// The parent-state guard's row-lock spelling (issue #1107).
    pub(super) row_lock: super::types::RowLock,
}

/// Collect the aggregate child operations (issue #661) that resolve to THIS
/// entity, plus the #767 boundary payload each binds.
async fn child_op_routes(
    ctx: ChildOpCtx<'_>,
    seen: &mut std::collections::HashSet<String>,
    routes: &mut Vec<ServiceOpRoute>,
) -> Result<(), String> {
    let ChildOpCtx {
        models,
        db,
        config,
        domain,
        entity_title,
        type_suffix,
        is_entity,
        entity_cfg,
        surface,
        fields,
        module_name,
        response_type,
        machine_states,
        raises,
        boundaries,
        domain_types_crate,
        dto_casing,
        authored_parent,
        surface_ops,
        render_facts,
        row_lock,
    } = ctx;
    // ── Aggregate child operations (issue #661) ─────────────────────────
    //
    // A `children <Root> { <op> => <feature>.<action> }` block is declared on
    // the ROOT's design but ACTS on the child: `add` appends to the root's
    // child collection, `remove` deletes one element, `save` updates one.
    // The route is therefore emitted into the CHILD entity's router — the
    // parent nests that router (`POST …/{parent}/{parent_id}/{child}/…`), so
    // the parent ownership load and the nested path are the SAME WS4 shape
    // the child CRUD plane already generates; nothing here invents a second
    // nesting. This pass collects the ops whose `childScope` resolves to the
    // entity being generated.
    for model in models {
        for design in &model.designs {
            for op in &design.child_operations {
                let Some(scope) = op.child_scope.as_ref() else {
                    continue;
                };
                let Some(action) = ChildAction::from_scope(&scope.action) else {
                    crate::ddd::design::warn_once(
                        &format!("child-op-action:{}::{}", design.class, op.name),
                        &format!(
                            "child operation `{}` of `{}`: unknown child action `{}` (the \
                             closed set is add, remove, save); no route emitted",
                            op.name, design.class, scope.action
                        ),
                    );
                    continue;
                };
                // Resolution may be exact, `+type_suffix`, or a miss (the
                // class is not a schema in the graph).
                let Some(child_title) = schema_title_for_class(db, &scope.class, type_suffix).await
                else {
                    crate::ddd::design::warn_once(
                        &format!("child-op-class:{}::{}", design.class, op.name),
                        &format!(
                            "child operation `{}` of `{}`: child class `{}` resolves to no \
                             ingested schema; no route emitted",
                            op.name, design.class, scope.class
                        ),
                    );
                    continue;
                };
                if child_title != entity_title {
                    continue;
                }
                if !seen.insert(op.name.clone()) {
                    continue;
                }
                let Some(parent_title) = design.resolved_title.as_deref() else {
                    continue;
                };
                // `protected` is a valid, intentional visibility (issue
                // #619): the op emits no route, and an op nobody bound is by
                // design — no warning here. A protected child op an `.ifml`
                // action binds is reported, once, by the pre-generation
                // dead-trigger scan (`service_ops::ifml_dead_triggers`).
                if op.is_protected {
                    continue;
                }
                if !is_entity {
                    continue;
                }
                // The child's plane only nests under the parent when the
                // MODEL says so: config `role = "child"` + `parent` +
                // `parent_ref`, or — since issue #666 slice 4b — the AUTHORED
                // aggregate boundary (an authored membership naming this
                // root; authored wins over config). The parent ownership
                // load, the two-uuid path, and the scoped read all derive
                // from it. Without either there is no aggregated route to
                // emit — warn (never a top-level route that silently drops
                // the parent anchor).
                if !is_nested_child_of(
                    entity_cfg,
                    parent_title,
                    &design.class,
                    type_suffix,
                    authored_parent.map(|p| p.parent_title.as_str()),
                ) {
                    crate::ddd::design::warn_once(
                        &format!("child-op-nesting:{}::{}", design.class, op.name),
                        &format!(
                            "child operation `{}` of `{}`: child entity `{}` is not declared \
                             as a nested child of `{}` (domains.toml `role = \"child\"` + \
                             `parent = \"{}\"` + `parent_ref`); no route emitted",
                            op.name, design.class, entity_title, parent_title, parent_title
                        ),
                    );
                    continue;
                }
                let record_load = match action {
                    // `add` addresses the collection, not a child row.
                    ChildAction::Add => false,
                    ChildAction::Remove | ChildAction::Save => {
                        surface_ops.iter().any(|o| o == "read")
                    }
                };
                let execution = child_execution(
                    db,
                    config,
                    domain,
                    entity_title,
                    type_suffix,
                    boundaries,
                    domain_types_crate,
                    dto_casing,
                    op,
                    action,
                    scope,
                    surface_ops,
                    record_load,
                )
                .await?;
                // Issue #692: a lowered collection-level `add` resolves the
                // parent's by-id load at planning — the handler renders a
                // parent load-or-404 before the create, so the plan must
                // carry the parent's query slot, auditable arity and the
                // fail-closed proof that the method exists (a parent whose
                // query plane exposes no plain `find_by_id`, and a
                // cross-domain parent, are NAMED generation errors raised
                // by `child_parent_load` — never a handler referencing a
                // method that does not exist). Seamed adds render the 501
                // arm and never reach the create, so they pay no parent
                // resolution.
                let execution = match execution {
                    ExecutionKind::ChildOp {
                        action,
                        feature,
                        child_class,
                        read_back,
                        payload,
                        root_guard,
                        ..
                    } if action == ChildAction::Add => ExecutionKind::ChildOp {
                        action,
                        feature,
                        child_class,
                        read_back,
                        parent_load: Some(
                            child_parent_load(db, config, domain, parent_title, &op.name).await?,
                        ),
                        payload,
                        root_guard,
                    },
                    ExecutionKind::ChildOp {
                        action,
                        feature,
                        child_class,
                        read_back,
                        payload,
                        root_guard,
                        ..
                    } => ExecutionKind::ChildOp {
                        action,
                        feature,
                        child_class,
                        read_back,
                        parent_load: None,
                        payload,
                        root_guard,
                    },
                    other => other,
                };
                // Issue #663: injected-scope guards are a SERVICE-op plane
                // lowering — a child op's `when` types against the CHILD
                // class as `self`, so an injected path there has no id
                // source (the child's own path is the route anchor). A
                // named generation error, never a silently narrower guard.
                if op.condition_paths.iter().any(|path| {
                    matches!(
                        path.scope,
                        codegraph_core::types::DddConditionScope::Injected { .. }
                    )
                }) {
                    return Err(format!(
                        "child operation `{}` of `{}` carries an injected-scope \
                         `when` path — the child plane lowers own-record guards \
                         only (the child row IS the guard's record); bind the \
                         cross-entity guard on a root service operation instead",
                        op.name, design.class
                    ));
                }
                // Issue #1107 (pherolang#528): a guard that reads the
                // aggregate root locks and loads the parent and evaluates
                // the whole condition over it; the authorize fn below then
                // gates the capability only.
                let reads_root = super::root_guard::reads_root(op);
                let mut execution = execution;
                if reads_root && let ExecutionKind::ChildOp { root_guard, .. } = &mut execution {
                    let load =
                        child_parent_load(db, config, domain, parent_title, &op.name).await?;
                    *root_guard = super::root_guard::plan_root_guard(
                        op,
                        super::root_guard::RootGuardInput {
                            db,
                            parent_title,
                            child_title: entity_title,
                            child_fields: fields,
                            child_states: machine_states,
                            action,
                            record_load,
                            row_lock,
                            load,
                        },
                    )
                    .await?
                    .map(Box::new);
                }
                // The policy surface (capability membership + the op-level
                // `when`, which types against the CHILD class as `self`).
                // `add` carries no loaded record, so a guard there was seamed
                // out above; the response-less authorize fn still gates the
                // capability.
                let authorize_fn = if !op.capabilities.is_empty() || op.condition.is_some() {
                    render_authorize_fn_with_states(
                        &to_snake_case(&op.name),
                        &op.name,
                        parent_title,
                        &op.capabilities,
                        if record_load && !reads_root {
                            op.condition.as_deref()
                        } else {
                            None
                        },
                        &format!(
                            "crate::domain::{domain}::{module_name}::dto_response::{response_type}"
                        ),
                        surface,
                        fields,
                        entity_title,
                        record_load,
                        machine_states,
                    )?
                } else {
                    None
                };
                let snake = to_snake_case(&op.name);
                let throws: Vec<String> = op
                    .throws
                    .iter()
                    .filter_map(|json| json.get("name").and_then(serde_json::Value::as_str))
                    .map(str::to_string)
                    .collect();
                let covered = covered_statuses(&execution);
                let raise_responses =
                    throws_responses(raises, &op.name, &design.class, &throws, &covered)?;
                let mut route = ServiceOpRoute {
                    // The declaration site: a child op's `service` names the
                    // aggregate ROOT design whose `children` block declared
                    // it (there is no `service` in the artifact).
                    service: short_class_name(&design.class),
                    op_name: op.name.clone(),
                    fn_name: format!("service_op_{snake}"),
                    snake,
                    capabilities: op.capabilities.clone(),
                    authorize_fn,
                    execution,
                    record_load,
                    record_unread: false,
                    authorize_async: false,
                    authorize_unit: false,
                    self_guard_block: String::new(),
                    client_guard: None,
                    api_key: super::policy::api_key_gate(surface, &op.capabilities),
                    injected_guard: None,
                    invariant_block: None,
                    // The create arm's two post-pass blocks (the handler
                    // generator attaches them like `invariant_block`; the
                    // pre-wiring routes carry none).
                    create_guard_block: String::new(),
                    create_invariant_block: String::new(),
                    throws,
                    raise_responses,
                    render_facts: render_facts.clone(),
                    execution_block: String::new(),
                    publish_arg: None,
                    decision_calls: Vec::new(),
                    gather: None,
                };
                // Issue #778: the pre-rendered execution body (a child op
                // whose lowering is a seam/read/delete renders here too).
                route.execution_block = render_execution_block(&route);
                routes.push(route);
            }
        }
    }
    Ok(())
}
