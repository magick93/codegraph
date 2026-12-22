//! The graph-backed `ProducerSource` (issue #820 slice a) plus the static
//! source the KATs drive.
//!
//! The source owns every graph read; the planner stays pure. The run path
//! and the doctor diagnostic mode both hand a [`GraphProducerSource`] to
//! [`super::plan_with`], so the two surfaces cannot derive different names
//! (`build_dto_context`/`resolve_dto_fields` are the ONE response-surface
//! rule). A future compiled-artifact source implements the same trait.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use async_trait::async_trait;
use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;

use crate::db::dialect::{DatabaseTarget, dialect_for_target};
use crate::ddd::design::DddDesignSurface;
use crate::ddd::dto::build_dto_context;
use crate::ddd::service_ops::{BodyRenderContext, ExecutionKind, bind_entity, routes_for_entity};
use crate::entity_domain::entity_domain;
use crate::events::Transport;
use crate::events::model::PublicationSource;
use crate::events::naming::channel_enum_name;
use crate::project_config::DtoKeyCasing;

use super::planner::{
    EmissionArm, EmissionSite, ProducerChannel, ProducerEntitySurface, ProducerInputs,
    SurfaceChild, SurfaceField,
};

/// Where the planner's facts come from. The one seam a compiled-model /
/// artifact-backed source can implement later; the run path and doctor both
/// use [`GraphProducerSource`] today.
#[async_trait]
pub trait ProducerSource: Send + Sync {
    /// Assemble the planner inputs. An error means the analysis could not
    /// run (a graph/lowering failure); the caller surfaces it or stays
    /// silent — never a guessed diagnostic.
    async fn collect(&self) -> Result<ProducerInputs, String>;
}

/// Event → bound DSL channels (fanout targets). Trigger-only and
/// unbound channels never publish.
///
/// The second value names the events some Cloudflare Queue channel publishes.
fn publish_targets(
    channels: &[crate::events::model::EventChannel],
) -> (BTreeMap<String, Vec<ProducerChannel>>, BTreeSet<String>) {
    let mut publish_targets: BTreeMap<String, Vec<ProducerChannel>> = BTreeMap::new();
    let mut cf_events: BTreeSet<String> = BTreeSet::new();
    for channel in channels {
        if matches!(channel.transport, Transport::CloudflareQueues(_)) {
            cf_events.extend(
                channel
                    .publications
                    .iter()
                    .filter(|p| matches!(p.source, PublicationSource::Application))
                    .map(|p| p.event.clone()),
            );
        }
        let Transport::Pgmq(pgmq) = &channel.transport else {
            continue;
        };
        for publication in &channel.publications {
            if !matches!(publication.source, PublicationSource::Application) {
                continue;
            }
            let targets = publish_targets
                .entry(publication.event.clone())
                .or_default();
            if targets.iter().any(|target| target.name == channel.name) {
                continue;
            }
            targets.push(ProducerChannel {
                name: channel.name.clone(),
                name_snake: codegraph_naming::to_snake_case(&channel.name),
                enum_name: channel_enum_name(&channel.name),
                queue: pgmq.queue.clone(),
            });
        }
    }
    (publish_targets, cf_events)
}

/// The emission arm of a route, and for a composite the entities of its steps.
/// A statement body's assigned fields join `own_writes`.
fn arm_of_route(
    op: &codegraph_core::types::DddServiceOperation,
    execution: &ExecutionKind,
    own_writes: &mut BTreeSet<String>,
) -> (EmissionArm, Vec<(String, String)>) {
    match execution {
        ExecutionKind::Composite { plan } => {
            let entities = plan
                .steps
                .iter()
                .map(|step| (step.domain.clone(), step.entity_title.clone()))
                .collect();
            (
                EmissionArm::Composite(composite_emission(op, plan)),
                entities,
            )
        }
        execution => {
            if let ExecutionKind::Body { plan } = execution {
                own_writes.extend(
                    plan.assigned_fields
                        .iter()
                        .map(|field| codegraph_naming::to_snake_case(field)),
                );
            }
            (classify_arm(execution), Vec::new())
        }
    }
}

/// A source over a live [`GraphQuerier`].
pub struct GraphProducerSource<'a> {
    pub db: &'a dyn GraphQuerier,
    pub config: &'a DomainConfig,
    pub workers_topology: bool,
    /// The generation target — decides whether a channel is queue-bound
    /// (slice b's R12) through the same dialect the events generator uses.
    pub database_target: DatabaseTarget,
    /// The DSL channel substrate (issue #543) — the same selection the
    /// events generator binds with.
    pub transport: crate::events::TransportSelection,
}

impl<'a> GraphProducerSource<'a> {
    #[must_use]
    pub fn new(
        db: &'a dyn GraphQuerier,
        config: &'a DomainConfig,
        workers_topology: bool,
        database_target: DatabaseTarget,
    ) -> Self {
        Self {
            db,
            config,
            workers_topology,
            database_target,
            transport: crate::events::TransportSelection::default(),
        }
    }

    /// Bind channels under `transport` (issue #543).
    #[must_use]
    pub fn with_transport(mut self, transport: crate::events::TransportSelection) -> Self {
        self.transport = transport;
        self
    }

    /// Every operation that declares `emits`, with the arm its route takes.
    async fn raw_sites(
        &self,
        models: &[codegraph_core::types::DddModelGraph],
        type_suffix: &str,
        render_context: &BodyRenderContext,
    ) -> Vec<RawSite> {
        let db = self.db;
        let config = self.config;
        let mut raw_sites: Vec<RawSite> = Vec::new();
        // (domain, title) → the route set (one lowering pass per entity).
        let mut routes_cache: HashMap<(String, String), Result<Vec<_>, String>> = HashMap::new();

        for model in models {
            for service in &model.services {
                // The `.ddd` module is a grouping, not a domain: the bound
                // entity's own domain keys every lookup below (crewbase#101).
                // The module name stands in only when no entity is bound.
                let module = service.module.clone();
                for op in &service.operations {
                    if op.emits.is_empty() {
                        continue;
                    }
                    if op.is_protected {
                        raw_sites.push(RawSite {
                            service: service.name.clone(),
                            op: op.name.clone(),
                            domain: module.clone(),
                            emits: op.emits.clone(),
                            is_protected: true,
                            child_bound: false,
                            entity: None,
                            arm: EmissionArm::Unknown,
                            own_writes: BTreeSet::new(),
                            extra_entities: Vec::new(),
                        });
                        continue;
                    }
                    // A composite (issue #1104) routes on its first step's
                    // entity.
                    let bound_op = if op.is_composite() {
                        crate::ddd::service_ops::step_operation(model, &op.steps[0]).unwrap_or(op)
                    } else {
                        op
                    };
                    let entity = bind_entity(model, bound_op, db, type_suffix).await;
                    let mut extra_entities: Vec<(String, String)> = Vec::new();
                    let domain = match &entity {
                        Some(title) => entity_domain(db, config, title)
                            .await
                            .unwrap_or_else(|| module.clone()),
                        None => module.clone(),
                    };
                    let mut own_writes: BTreeSet<String> = op
                        .params
                        .iter()
                        .map(|param| codegraph_naming::to_snake_case(&param.name))
                        .collect();
                    let mut arm = EmissionArm::Unknown;
                    if let Some(title) = &entity {
                        let key = (domain.clone(), title.clone());
                        if !routes_cache.contains_key(&key) {
                            let routes =
                                routes_for_entity(db, config, &domain, title, render_context).await;
                            routes_cache.insert(key.clone(), routes);
                        }
                        let route = routes_cache[&key]
                            .as_ref()
                            .ok()
                            .and_then(|routes| routes_ref(routes, &op.name));
                        if let Some(route) = route {
                            (arm, extra_entities) =
                                arm_of_route(op, &route.execution, &mut own_writes);
                        }
                    }
                    raw_sites.push(RawSite {
                        service: service.name.clone(),
                        op: op.name.clone(),
                        domain: domain.clone(),
                        emits: op.emits.clone(),
                        is_protected: false,
                        child_bound: false,
                        entity,
                        arm,
                        own_writes,
                        extra_entities,
                    });
                }
            }
            // Aggregate child operations (`children <Root> { … }`) are
            // declared on the ROOT design but act on the child — v1 has no
            // child-scoped publishing site (R4 `child-bound`).
            for design in &model.designs {
                for op in &design.child_operations {
                    if op.emits.is_empty() {
                        continue;
                    }
                    raw_sites.push(RawSite {
                        service: design.class.clone(),
                        op: op.name.clone(),
                        domain: match design.resolved_title.as_deref() {
                            Some(title) => entity_domain(db, config, title)
                                .await
                                .unwrap_or_else(|| design.module.clone()),
                            None => design.module.clone(),
                        },
                        emits: op.emits.clone(),
                        is_protected: op.is_protected,
                        child_bound: true,
                        entity: None,
                        arm: EmissionArm::Unknown,
                        own_writes: BTreeSet::new(),
                        extra_entities: Vec::new(),
                    });
                }
            }
        }
        raw_sites
    }

    /// The response surface and the writable fields of every bound entity.
    #[allow(clippy::type_complexity)]
    async fn entity_surfaces(
        &self,
        raw_sites: &[RawSite],
    ) -> (
        BTreeMap<(String, String), ProducerEntitySurface>,
        BTreeMap<(String, String), BTreeSet<String>>,
    ) {
        let db = self.db;
        let config = self.config;
        let mut entities: BTreeMap<(String, String), ProducerEntitySurface> = BTreeMap::new();
        let mut writable: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
        let surface_keys: Vec<(String, String)> = raw_sites
            .iter()
            .flat_map(|site| {
                site.entity
                    .iter()
                    .map(|title| (site.domain.clone(), title.clone()))
                    .chain(site.extra_entities.iter().cloned())
            })
            .collect();
        for key in surface_keys {
            if entities.contains_key(&key) {
                continue;
            }
            let (site_domain, title) = (&key.0, key.1.as_str());
            let context = match build_dto_context(db, title, site_domain, config).await {
                Ok(context) => context,
                Err(error) => {
                    // The planner reports R9 for a missing surface; the cause
                    // must not vanish with it (issue #898).
                    crate::events::model::warn_once(
                        &format!("producer-surface:{site_domain}:{title}"),
                        &format!(
                            "events producer: `{title}` (domain `{}`) has no `{{Entity}}Response` \
                             surface — building its DTO context failed: {error}",
                            *site_domain
                        ),
                    );
                    continue;
                }
            };
            let mut surface = surface_from_context(&context, title, site_domain);
            // The natural-key / surrogate-identity alternatives (#821): the
            // graph's `id`-marked features (the DTO's synthetic `id` is the
            // storage key; W1 names the declared column).
            if let Ok(properties) = db.get_properties(title).await {
                surface.alt_identities = properties
                    .iter()
                    .filter(|prop| prop.is_id && prop.rust_field_name() != "id")
                    .map(|prop| prop.rust_field_name().clone())
                    .collect();
            }
            let mut can_write: BTreeSet<String> = context
                .fields
                .iter()
                .filter(|field| !context.immutable_fields.contains(&field.name))
                .map(|field| field.name.clone())
                .collect();
            for child in &context.child_dtos {
                if !child.is_media {
                    can_write.insert(child.field_name.clone());
                }
            }
            writable.insert(key.clone(), can_write);
            entities.insert(key, surface);
        }
        (entities, writable)
    }
}

/// A source over already-assembled inputs — the KATs, and the seam a future
/// compiled-model source slots into.
#[derive(Debug, Clone, Default)]
pub struct StaticProducerSource {
    pub inputs: ProducerInputs,
}

impl StaticProducerSource {
    #[must_use]
    pub fn new(inputs: ProducerInputs) -> Self {
        Self { inputs }
    }
}

#[async_trait]
impl ProducerSource for StaticProducerSource {
    async fn collect(&self) -> Result<ProducerInputs, String> {
        Ok(self.inputs.clone())
    }
}

/// One raw site before the response surfaces resolve the state facts.
struct RawSite {
    service: String,
    op: String,
    domain: String,
    emits: Vec<String>,
    is_protected: bool,
    child_bound: bool,
    entity: Option<String>,
    arm: EmissionArm,
    own_writes: BTreeSet<String>,
    /// More entity surfaces the site reads (a composite's steps, #1104).
    extra_entities: Vec<(String, String)>,
}

#[async_trait]
impl ProducerSource for GraphProducerSource<'_> {
    async fn collect(&self) -> Result<ProducerInputs, String> {
        let db = self.db;
        let config = self.config;
        let type_suffix = config.defaults.type_suffix.clone();
        let models = db.get_ddd_models().await.map_err(|e| e.to_string())?;
        if models.iter().all(|model| !model_has_emits(model)) {
            // No `emits` anywhere: zero diagnostics and no surface work.
            return Ok(ProducerInputs {
                type_suffix,
                ..Default::default()
            });
        }
        let events = crate::events::model::declared_events(db)
            .await
            .map_err(|e| e.to_string())?;
        let dialect = dialect_for_target(self.database_target);
        let channels =
            crate::events::model::declared_channels_with(db, dialect.as_ref(), &self.transport)
                .await
                .map_err(|e| e.to_string())?;
        let (publish_targets, mut cf_events) = publish_targets(&channels);
        let design_surface = DddDesignSurface::from_graph(db).await.ok();
        let render_context = BodyRenderContext {
            workers_topology: self.workers_topology,
            dto_casing: DtoKeyCasing::default(),
            ..Default::default()
        };

        let raw_sites = self.raw_sites(&models, &type_suffix, &render_context).await;

        let (mut entities, writable) = self.entity_surfaces(&raw_sites).await;

        // Machine facts (the state field + its DTO type) and the per-site
        // own-write/state joins.
        for ((_domain, title), surface) in entities.iter_mut() {
            if let Some(design) = design_surface.as_ref()
                && let Some(machine) = design.machine_for(title)
            {
                let field = codegraph_naming::to_snake_case(&machine.field);
                surface.state_type = surface
                    .fields
                    .iter()
                    .find(|f| f.name == field)
                    .map(|f| f.rust_type.clone());
                surface.state_field = Some(field);
            }
        }

        let mut sites = Vec::with_capacity(raw_sites.len());
        for raw in raw_sites {
            let key = raw
                .entity
                .as_ref()
                .map(|title| (raw.domain.clone(), title.clone()));
            let mut own_writes = raw.own_writes;
            let mut writable_fields = BTreeSet::new();
            if let Some(key) = &key {
                if let Some(surface) = entities.get(key)
                    && matches!(raw.arm, EmissionArm::Transition(_))
                    && let Some(state) = &surface.state_field
                {
                    own_writes.insert(state.clone());
                }
                if let Some(fields) = writable.get(key) {
                    writable_fields = fields.clone();
                }
            }
            sites.push(EmissionSite {
                service: raw.service,
                op: raw.op,
                domain: raw.domain,
                emits: raw.emits,
                is_protected: raw.is_protected,
                child_bound: raw.child_bound,
                entity: raw.entity,
                arm: raw.arm,
                own_writes,
                writable_fields,
            });
        }

        // An event is Cloudflare-only when no pgmq channel publishes it.
        cf_events.retain(|event| !publish_targets.contains_key(event));
        Ok(ProducerInputs {
            events,
            sites,
            entities,
            publish_targets,
            cf_only_events: cf_events,
            type_suffix,
        })
    }
}

fn model_has_emits(model: &codegraph_core::types::DddModelGraph) -> bool {
    model
        .services
        .iter()
        .any(|service| service.operations.iter().any(|op| !op.emits.is_empty()))
        || model.designs.iter().any(|design| {
            design
                .child_operations
                .iter()
                .any(|op| !op.emits.is_empty())
        })
}

fn routes_ref<'a>(
    routes: &'a [crate::ddd::service_ops::ServiceOpRoute],
    op: &str,
) -> Option<&'a crate::ddd::service_ops::ServiceOpRoute> {
    routes.iter().find(|route| route.op_name == op)
}

/// The publishing facts of a composite route (issue #1104): its steps and
/// the `emits` clause's payload bindings.
fn composite_emission(
    op: &codegraph_core::types::DddServiceOperation,
    plan: &crate::ddd::service_ops::CompositePlan,
) -> super::planner::CompositeEmission {
    super::planner::CompositeEmission {
        steps: plan
            .steps
            .iter()
            .map(|step| super::planner::CompositeStepSource {
                key: step.key.clone(),
                local: step.local.clone(),
                domain: step.domain.clone(),
                title: step.entity_title.clone(),
            })
            .collect(),
        payload: op
            .emitted_refs
            .iter()
            .map(|event| {
                (
                    event.name.clone(),
                    event
                        .payload
                        .iter()
                        .map(|binding| (binding.field.clone(), binding.expr.clone()))
                        .collect(),
                )
            })
            .collect(),
    }
}

fn classify_arm(execution: &ExecutionKind) -> EmissionArm {
    match execution {
        ExecutionKind::Update { state: Some(state) } => EmissionArm::Transition(state.clone()),
        ExecutionKind::Update { state: None } => EmissionArm::Patch,
        // A statement body publishes only when it has EXACTLY one write
        // site (issue #844): that site's transaction is the body's only one,
        // so the publish rides it. With 2+ sites each save is its own
        // transaction — one publish cannot be placed without contradicting a
        // later write, so the body stays refused by name.
        ExecutionKind::Body { plan } if plan.publishing_block.is_some() => match &plan.state {
            Some(state) => EmissionArm::Transition(state.clone()),
            None => EmissionArm::Patch,
        },
        ExecutionKind::Body { .. } => EmissionArm::NonPublishing("statement-body"),
        ExecutionKind::Create { .. } => EmissionArm::NonPublishing("create-shaped"),
        // The collector reads a composite's plan itself (`composite_emission`).
        ExecutionKind::Composite { .. } => EmissionArm::Unknown,
        ExecutionKind::Delete => EmissionArm::NonPublishing("delete"),
        // The generator cannot see what a hand-written body writes (#1115).
        ExecutionKind::Manual { .. } => EmissionArm::NonPublishing("hand-written"),
        ExecutionKind::Read
        | ExecutionKind::ProjectionRead { .. }
        | ExecutionKind::SqlRead { .. }
        | ExecutionKind::Evaluate { .. }
        | ExecutionKind::ChildOp { .. }
        | ExecutionKind::ContainedAdd { .. } => EmissionArm::NonPublishing("read-only"),
        ExecutionKind::Seam { .. } => EmissionArm::Seam,
    }
}

/// Project the DTO plane's own context into the planner surface. Field names
/// and types are the generated `{Entity}Response` members — never a second
/// naming rule.
fn surface_from_context(
    context: &crate::ddd::dto::DtoContext,
    title: &str,
    domain: &str,
) -> ProducerEntitySurface {
    let mut fields: Vec<SurfaceField> = Vec::new();
    fields.push(SurfaceField {
        name: "id".to_string(),
        rust_type: "uuid::Uuid".to_string(),
        is_optional: false,
        is_array: false,
        is_entity_ref: false,
        is_codelist: false,
    });
    for field in &context.fields {
        if field.name == "id" {
            continue;
        }
        fields.push(SurfaceField {
            name: field.name.clone(),
            rust_type: field.rust_type.clone(),
            is_optional: !field.is_required,
            is_array: field.is_array,
            is_entity_ref: field.is_entity_ref,
            is_codelist: field.render_strategy == "codelist",
        });
    }
    for child in &context.child_dtos {
        fields.push(SurfaceField {
            name: child.field_name.clone(),
            rust_type: format!("{}Response", child.struct_name),
            is_optional: !child.is_array,
            is_array: child.is_array,
            is_entity_ref: false,
            is_codelist: false,
        });
    }
    if context.has_workflow {
        fields.push(SurfaceField {
            name: "workflow_state".to_string(),
            rust_type: format!("{}WorkflowState", context.entity_name),
            is_optional: true,
            is_array: false,
            is_entity_ref: false,
            is_codelist: false,
        });
    }
    for extra in &context.mox_derived_extras {
        if let Some(rust_type) = &extra.rust_type {
            fields.push(SurfaceField {
                name: extra.name.clone(),
                rust_type: rust_type.clone(),
                is_optional: false,
                is_array: false,
                is_entity_ref: false,
                is_codelist: false,
            });
        }
    }
    fields.push(SurfaceField {
        name: "created_at".to_string(),
        rust_type: "chrono::DateTime<chrono::Utc>".to_string(),
        is_optional: false,
        is_array: false,
        is_entity_ref: false,
        is_codelist: false,
    });
    fields.push(SurfaceField {
        name: "updated_at".to_string(),
        rust_type: "chrono::DateTime<chrono::Utc>".to_string(),
        is_optional: false,
        is_array: false,
        is_entity_ref: false,
        is_codelist: false,
    });

    let children = context
        .all_child_dtos
        .iter()
        .map(|child| SurfaceChild {
            field_name: child.field_name.clone(),
            fields: child
                .fields
                .iter()
                .map(|field| SurfaceField {
                    name: field.name.clone(),
                    rust_type: field.rust_type.clone(),
                    is_optional: !field.is_required,
                    is_array: field.is_array,
                    is_entity_ref: field.is_entity_ref,
                    is_codelist: field.render_strategy == "codelist",
                })
                .collect(),
        })
        .collect();

    ProducerEntitySurface {
        domain: domain.to_string(),
        title: title.to_string(),
        rust_type_name: context.entity_name.clone(),
        fields,
        children,
        alt_identities: Vec::new(),
        state_field: None,
        state_type: None,
        has_read: context.operations.iter().any(|op| op == "read"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddd::body_lower::BodyPlan;

    fn body_plan(write_sites: usize) -> BodyPlan {
        BodyPlan {
            block: String::new(),
            params: Vec::new(),
            raises: Vec::new(),
            state: None,
            body_manages_state: None,
            saves: true,
            write_sites,
            publishing_block: (write_sites == 1).then(String::new),
            assigned_fields: Vec::new(),
            may_refuse: false,
            returns_value: false,
            responses: Vec::new(),
        }
    }

    /// Issue #844: a body with two or more write sites (each its own
    /// transaction) stays the named R4 refusal.
    #[test]
    fn multi_write_statement_bodies_are_not_publishing_arms() {
        assert!(matches!(
            classify_arm(&ExecutionKind::Body {
                plan: Box::new(body_plan(2))
            }),
            EmissionArm::NonPublishing("statement-body")
        ));
    }

    /// Issue #844: a single-write body publishes as a plain patch, or as the
    /// transition its inferred machine edge applies.
    #[test]
    fn single_write_statement_bodies_publish() {
        assert!(matches!(
            classify_arm(&ExecutionKind::Body {
                plan: Box::new(body_plan(1))
            }),
            EmissionArm::Patch
        ));
        let mut plan = body_plan(1);
        plan.state = Some(crate::ddd::service_ops::ServiceOpState {
            current_expr: "response.status".to_string(),
            wire_key: crate::ddd::service_ops::WireKey::new("status"),
            initial: crate::ddd::service_ops::StateName::new("Draft"),
            machine_id: "m".to_string(),
            all: Vec::new(),
            op: Vec::new(),
        });
        assert!(matches!(
            classify_arm(&ExecutionKind::Body {
                plan: Box::new(plan)
            }),
            EmissionArm::Transition(_)
        ));
    }
}
