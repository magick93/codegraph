//! What every service-op route of one entity shares: read from the graph once,
//! before any operation is planned ([`EntityRouteFacts::read`]).

use std::collections::HashMap;

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{DddModelGraph, PropertyNode, SchemaNode};
use codegraph_naming::to_snake_case;

use crate::ddd::aggregate::AuthoredParent;
use crate::ddd::body_lower::{IdentityKey, RaiseTable};
use crate::ddd::design::DddDesignSurface;
use crate::ddd::dto_boundaries::DtoBoundaryIndex;
use crate::ddd::repository_emitter::EntityTree;
use crate::resolved_entity::ResolvedEntity;

use super::policy::PolicySurface;
use super::routes::BodyRenderContext;
use super::types::{ExecutionRenderFacts, FieldInfo, fields_for};

/// One entity's side of its service-op routes.
pub(super) struct EntityRouteFacts<'a> {
    pub(super) schema: SchemaNode,
    pub(super) config: Option<&'a codegraph_config::EntityConfig>,
    pub(super) props: Vec<PropertyNode>,
    pub(super) fields: HashMap<String, FieldInfo>,
    /// `{Rust type}Response`.
    pub(super) response_type: String,
    pub(super) module_name: String,
    /// The entity's sole `id` business identity (issue #915).
    pub(super) identity: Option<IdentityKey>,
    /// The entity's routable mox operations (issue #912).
    pub(super) mox_ops: Vec<crate::api::handler::MoxOpRoute>,
    pub(super) boundaries: std::sync::Arc<DtoBoundaryIndex>,
    pub(super) manual_fns: Vec<crate::ddd::decisions::ManualFn>,
    pub(super) policy: Option<PolicySurface>,
    pub(super) authored_parent: Option<AuthoredParent>,
    /// `Some("parent_id")` for a nested child route.
    pub(super) scoped: Option<&'static str>,
    pub(super) design_surface: Option<DddDesignSurface>,
    /// The operations the entity's design exposes.
    pub(super) surface_ops: Vec<String>,
    pub(super) machine: Option<phero_ir::ddd::StateMachine>,
    /// The machine's kernel registry id (issue #818) — the same derivation
    /// the kernel emitter uses, so the emitted embed and the rendered probe
    /// share one key.
    pub(super) machine_id: Option<String>,
    pub(super) machine_states: Vec<String>,
    pub(super) returning: crate::db::statement_fns::ReturningWrites,
    pub(super) gather_tree: Option<EntityTree>,
    pub(super) raises: RaiseTable,
    pub(super) render_facts: ExecutionRenderFacts,
}

impl<'a> EntityRouteFacts<'a> {
    /// `None` when the title resolves to no schema.
    pub(super) async fn read(
        db: &dyn GraphQuerier,
        config: &'a DomainConfig,
        domain: &str,
        entity_title: &str,
        body: &BodyRenderContext,
        models: &[DddModelGraph],
    ) -> Result<Option<Self>, String> {
        // DD3 (issue #667): the body plane resolves a DTO-typed action
        // parameter to the generated boundary type; one index for the whole
        // pass.
        let boundaries = match &body.boundary_cache {
            Some(cache) => cache.get(db, config).await.map_err(|e| e.to_string())?,
            None => std::sync::Arc::new(
                DtoBoundaryIndex::from_graph(db, config)
                    .await
                    .map_err(|e| e.to_string())?,
            ),
        };
        let props = db
            .get_properties(entity_title)
            .await
            .map_err(|e| e.to_string())?;
        let fields = fields_for(&props);
        let manual_fns =
            crate::ddd::decisions::manual_functions(db, config, domain, models).await?;
        let policy = PolicySurface::from_graph(db, body.api_key_authz, config.rbac.as_ref())
            .await
            .map_err(|e| e.to_string())?;
        let Some(schema) = db
            .get_schema(entity_title)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        let entity_cfg = config
            .domains
            .get(domain)
            .and_then(|entry| entry.get_entity_config(entity_title));
        let (authored_parent, scoped) =
            route_anchor(db, config, domain, entity_title, entity_cfg).await;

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
        let machine_id = design_surface
            .as_ref()
            .and_then(|s| s.machine_kernel_id_for(entity_title));
        let machine_states: Vec<String> = machine
            .as_ref()
            .map(|m| m.states().into_iter().map(str::to_string).collect())
            .unwrap_or_default();
        // Issue #1091: the `*_returning` methods the command plane emits for this
        // entity — the command generator's own decision, so a returning call
        // never names a method that was not generated.
        let (returning, gather_tree) =
            returning_writes(db, config, domain, entity_title, &schema, body).await?;
        // Issue #778: the handler-template names (and judgements) a pre-rendered
        // execution block splices are the handler generator's OWN inputs — the
        // `id_param` rule below, plus the nested-child scoped reload and the
        // auditable query arity, exactly as the handler's `role`/`is_auditable`
        // decide them. So the `delete`/`update` arms render the same command
        // slots, reload and prose the template would.
        let render_facts = ExecutionRenderFacts {
            domain: domain.to_string(),
            entity_name: schema.rust_type_name().clone(),
            entity_table: schema.pg_table_name().clone(),
            // The handler's own names, derived from the SAME inputs the handler
            // generator uses (`resolve_path_segment` + the path-segment→param-name
            // rule) so a body plan's command/query calls line up with the route.
            id_param: crate::api::router::param_name_from_path_segment(
                &crate::api::api_model::resolve_path_segment(entity_cfg, &schema),
            ),
            domain_types_crate: body.domain_types_crate.clone(),
            nested_child: scoped.is_some(),
            auditable: crate::api::handler::resolve_is_auditable(db, entity_title, config, domain)
                .await
                .map_err(|e| e.to_string())?,
            ux_sort_fields: list_takes_sort(db, config, domain, entity_title, body, &surface_ops)
                .await?,
            pipelined_reads: body.pipelined_reads,
            update_returning: returning.update,
            create_returning: returning.create,
            optimistic_lock: returning.optimistic_lock,
        };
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
            RaiseTable::default()
        };
        // Issue #912: read only when a bodied op exists.
        let any_body = models.iter().any(|model| {
            model
                .services
                .iter()
                .any(|s| s.operations.iter().any(|op| !op.bodies.is_empty()))
        });
        let mox_ops = if any_body {
            crate::api::handler::routable_mox_ops(db, entity_title, &schema.rust_type_name()).await
        } else {
            Vec::new()
        };
        Ok(Some(Self {
            response_type: format!("{}Response", schema.rust_type_name()),
            module_name: schema.pg_table_name().clone(),
            identity: body_identity(&props),
            config: entity_cfg,
            schema,
            props,
            fields,
            mox_ops,
            boundaries,
            manual_fns,
            policy,
            authored_parent,
            scoped,
            design_surface,
            surface_ops,
            machine,
            machine_id,
            machine_states,
            returning,
            gather_tree,
            raises,
            render_facts,
        }))
    }

    /// Whether the design exposes the operation.
    pub(super) fn exposes(&self, operation: &str) -> bool {
        self.surface_ops.iter().any(|op| op == operation)
    }

    /// The fully qualified `{Entity}Response` path in the app crate.
    pub(super) fn response_path(&self) -> String {
        format!(
            "crate::domain::{}::{}::dto_response::{}",
            self.render_facts.domain, self.module_name, self.response_type
        )
    }
}

/// The route's parent anchor mirrors the ROUTER's Source-0/Source-1
/// precedence (issue #666 slice 4b): an authored member nests under its
/// authored root (authored wins over a config parent); a class PROVEN
/// root by a member's authored declaration stays top-level even when
/// config declares it a child. Undecided boundaries keep the config
/// shape exactly.
async fn route_anchor(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    entity_title: &str,
    entity_cfg: Option<&codegraph_config::EntityConfig>,
) -> (Option<AuthoredParent>, Option<&'static str>) {
    let authored =
        crate::ddd::aggregate::authored_routing_parent(db, config, domain, entity_title).await;
    if authored.is_some() {
        return (authored, Some("parent_id"));
    }
    let proven_root =
        crate::ddd::aggregate::authored_root_proven(db, &config.defaults.type_suffix, entity_title)
            .await;
    let config_child = entity_cfg.and_then(|cfg| cfg.role.as_deref()) == Some("child");
    (None, (config_child && !proven_root).then_some("parent_id"))
}

/// Issue #306/#768: the collection projection read calls the entity's
/// `list_filtered`, whose arity grows a `sort: Option<(String, bool)>`
/// argument exactly when the QUERY plane took it — `list` plus a non-empty
/// sort plan. Resolved through the query plane's own resolver
/// (`resolve_ux_sort_plan` reads only `project.ux.ux`), so the two planes
/// cannot drift; a ux-less project pays nothing.
async fn list_takes_sort(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    entity_title: &str,
    body: &BodyRenderContext,
    surface_ops: &[String],
) -> Result<bool, String> {
    if body.ux.is_none() || !surface_ops.iter().any(|op| op == "list") {
        return Ok(false);
    }
    let mut project = crate::ProjectConfig::default();
    project.ux.ux = body.ux.clone();
    let plan = crate::ux::sort::resolve_ux_sort_plan(db, config, &project, entity_title, domain)
        .await
        .map_err(|e| e.to_string())?;
    Ok(!plan.fields.is_empty())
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
    schema: &SchemaNode,
    body: &BodyRenderContext,
) -> Result<
    (
        crate::db::statement_fns::ReturningWrites,
        Option<EntityTree>,
    ),
    String,
> {
    if !body.statement_functions {
        return Ok((crate::db::statement_fns::ReturningWrites::default(), None));
    }
    let entity = ResolvedEntity::resolve(db, config, domain, entity_title)
        .await
        .map_err(|e| e.to_string())?;
    let entity_cfg = entity.config;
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
    let lifecycle = &entity.lifecycle;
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
            &entity.operations,
            lifecycle.optimistic_lock,
        ),
        gather_tree,
    ))
}

/// The declared `{Domain}Error` variants a body raise may name (DD7).
async fn raise_table(db: &dyn GraphQuerier, domain: &str) -> Result<RaiseTable, String> {
    let declared = crate::ddd::errors::declared_error_defs(db, domain)
        .await
        .map_err(|e| e.to_string())?;
    let mut table = RaiseTable::default();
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

/// The entity's sole `id` business identity, as a statement body names it.
fn body_identity(props: &[PropertyNode]) -> Option<IdentityKey> {
    crate::db::ddl::sole_identity_column(props).and_then(|column| {
        props
            .iter()
            .find(|p| p.is_id && (p.pg_column_name() == column || to_snake_case(&p.name) == column))
            .map(|p| IdentityKey {
                rust_name: if p.rust_field_name().is_empty() {
                    column.clone()
                } else {
                    p.rust_field_name().clone()
                },
                uuid: p.rust_field_type().contains("Uuid"),
            })
    })
}
