//! Aggregate child operations on a CONTAINED collection (issue #1109).
//!
//! `children Timecard { … addTimecardItem(TimecardItem item) => items.add }`
//! over `contains TimecardItem[] items` acts on the rows of the ROOT's own
//! child table (`time.timecard_items`). The child class has no entity plane
//! (it is a value object of the aggregate), so the operation is emitted on
//! the ROOT's routes, item-addressed by the root id, and writes through the
//! root's repository. This module is the ONE derivation the repository
//! trait, both repository impls, the command plane and the route plane read,
//! so the planes cannot disagree about which operations exist.
//!
//! It also owns the route-gap report: every non-protected child operation
//! that gets no route is named (issue #1109 ask 2) — a child operation never
//! vanishes silently.

use codegraph_config::DomainConfig;
use codegraph_core::class_title::{leaf_class_name, names_title};
use codegraph_core::traits::GraphQuerier;

use super::routes::schema_title_for_class;
use super::types::{ChildAction, ExecutionKind, ServiceOpRoute};

/// One child operation over a contained collection of a root entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainedChildOp {
    /// The operation name as authored (`addTimecardItem`).
    pub op_name: String,
    /// The root design's class name (`Timecard`).
    pub root_class: String,
    pub action: ChildAction,
    /// The contained feature as authored (`items`).
    pub feature: String,
    /// The root DTO's field for the collection (`items`).
    pub field: String,
    /// The contained class's schema title (`TimecardItemType`).
    pub child_title: String,
    /// The child DTO stem (`TimecardTimecardItem` — the request type is
    /// `Create{child_struct}Request`, the row type `{child_struct}Response`).
    pub child_struct: String,
    /// The repository and command method that inserts one row
    /// (`add_items_item`).
    pub method: String,
}

impl ContainedChildOp {
    /// Only `add` is lowered (issue #1109); `save`/`remove` by row id are
    /// reported as route gaps.
    #[must_use]
    pub fn is_lowered(&self) -> bool {
        self.action == ChildAction::Add
    }
}

/// The repository/command method that inserts one row of `field`.
#[must_use]
pub fn contained_add_method(field: &str) -> String {
    format!("add_{field}_item")
}

/// Whether `child_title` is a CONTAINED collection of `root_title` reached
/// through the authored `feature`: an array property of the root whose
/// element is a non-entity schema. Returns the root DTO field name.
async fn contained_field(
    db: &dyn GraphQuerier,
    root_title: &str,
    feature: &str,
    child_title: &str,
) -> Option<String> {
    let props = db.get_properties(root_title).await.ok()?;
    let feature_snake = codegraph_naming::to_snake_case(feature);
    let prop = props
        .into_iter()
        .find(|p| p.name == feature || codegraph_naming::to_snake_case(&p.name) == feature_snake)?;
    if !prop.is_array {
        return None;
    }
    let target = db
        .get_array_item_schema(&prop.name, root_title)
        .await
        .ok()
        .flatten()?;
    if target.title != child_title || target.is_entity {
        return None;
    }
    Some(prop.rust_field_name().to_string())
}

/// Every non-protected child operation the ROOT `root_title`'s designs
/// declare over one of its contained collections, in declaration order.
pub async fn contained_child_ops(
    db: &dyn GraphQuerier,
    root_title: &str,
    type_suffix: &str,
) -> Vec<ContainedChildOp> {
    let Ok(models) = db.get_ddd_models().await else {
        return Vec::new();
    };
    let Ok(Some(root)) = db.get_schema(root_title).await else {
        return Vec::new();
    };
    let root_stem = codegraph_naming::strip_suffix(&root.rust_type_name(), type_suffix);
    let mut out: Vec<ContainedChildOp> = Vec::new();
    for model in &models {
        for design in &model.designs {
            if design.resolved_title.as_deref() != Some(root_title) {
                continue;
            }
            for op in &design.child_operations {
                if op.is_protected {
                    continue;
                }
                let Some(scope) = op.child_scope.as_ref() else {
                    continue;
                };
                let Some(action) = ChildAction::from_scope(&scope.action) else {
                    continue;
                };
                let Some(child_title) = schema_title_for_class(db, &scope.class, type_suffix).await
                else {
                    continue;
                };
                let Some(field) =
                    contained_field(db, root_title, &scope.feature, &child_title).await
                else {
                    continue;
                };
                if out.iter().any(|c| c.op_name == op.name) {
                    continue;
                }
                let child_stem = match db.get_schema(&child_title).await {
                    Ok(Some(child)) => {
                        codegraph_naming::strip_suffix(&child.rust_type_name(), type_suffix)
                    }
                    _ => codegraph_naming::strip_suffix(&child_title, type_suffix),
                };
                out.push(ContainedChildOp {
                    op_name: op.name.clone(),
                    root_class: design.class.clone(),
                    action,
                    feature: scope.feature.clone(),
                    method: contained_add_method(&field),
                    field,
                    child_title,
                    child_struct: format!("{root_stem}{child_stem}"),
                });
            }
        }
    }
    out
}

/// The lowered `add` operations of `root_title`, one per contained field
/// (two `add` ops over the same collection share the insert method).
pub async fn contained_adds(
    db: &dyn GraphQuerier,
    root_title: &str,
    type_suffix: &str,
) -> Vec<ContainedChildOp> {
    let mut adds: Vec<ContainedChildOp> = Vec::new();
    for op in contained_child_ops(db, root_title, type_suffix).await {
        if op.is_lowered() && !adds.iter().any(|a| a.method == op.method) {
            adds.push(op);
        }
    }
    adds
}

/// The route-gap report (issue #1109 ask 2): one message per non-protected
/// child operation that gets no route, naming the operation, the reason and
/// the fix. Read by the run-path validation pass and by doctor.
pub async fn child_op_route_gaps(db: &dyn GraphQuerier, config: &DomainConfig) -> Vec<String> {
    let Ok(models) = db.get_ddd_models().await else {
        return Vec::new();
    };
    let type_suffix = config.defaults.type_suffix.as_str();
    let mut gaps: Vec<String> = Vec::new();
    for model in &models {
        for design in &model.designs {
            for op in &design.child_operations {
                if op.is_protected {
                    continue;
                }
                let Some(scope) = op.child_scope.as_ref() else {
                    continue;
                };
                let head = format!("child operation `{}` of `{}`", op.name, design.class);
                let Some(action) = ChildAction::from_scope(&scope.action) else {
                    gaps.push(format!(
                        "{head}: unknown child action `{}` (the closed set is add, remove, \
                         save); no route is emitted",
                        scope.action
                    ));
                    continue;
                };
                let Some(child_title) = schema_title_for_class(db, &scope.class, type_suffix).await
                else {
                    gaps.push(format!(
                        "{head}: child class `{}` resolves to no ingested schema; no route is \
                         emitted",
                        scope.class
                    ));
                    continue;
                };
                let Some(root_title) = design.resolved_title.as_deref() else {
                    gaps.push(format!(
                        "{head}: the root class resolves to no ingested schema; no route is \
                         emitted"
                    ));
                    continue;
                };
                let child_is_entity = matches!(
                    db.get_schema(&child_title).await,
                    Ok(Some(ref s)) if s.is_entity
                );
                if !child_is_entity {
                    if contained_field(db, root_title, &scope.feature, &child_title)
                        .await
                        .is_some()
                    {
                        if action != ChildAction::Add {
                            gaps.push(format!(
                                "{head}: `{}` on the contained collection `{}` is not lowered \
                                 yet (only `add` is); no route is emitted — send the whole \
                                 collection through the update of `{}`",
                                action.as_str(),
                                scope.feature,
                                design.class
                            ));
                        }
                    } else {
                        gaps.push(format!(
                            "{head}: `{}` is neither an entity nor a contained collection of \
                             `{}` reached through `{}`; no route is emitted",
                            scope.class, design.class, scope.feature
                        ));
                    }
                    continue;
                }
                let Some(domain) =
                    crate::entity_domain::entity_domain(db, config, &child_title).await
                else {
                    continue;
                };
                let entity_cfg = config
                    .domains
                    .get(&domain)
                    .and_then(|d| d.get_entity_config(&child_title));
                let authored = crate::ddd::aggregate::authored_routing_parent(
                    db,
                    config,
                    &domain,
                    &child_title,
                )
                .await;
                if !is_nested_child_of(
                    entity_cfg,
                    root_title,
                    &design.class,
                    type_suffix,
                    authored.as_ref().map(|p| p.parent_title.as_str()),
                ) {
                    gaps.push(format!(
                        "{head}: child entity `{child_title}` is not declared as a nested child \
                         of `{root_title}` (domains.toml `role = \"child\"` + `parent = \
                         \"{root_title}\"` + `parent_ref`); no route is emitted"
                    ));
                }
            }
        }
    }
    gaps
}

/// The lowered `add` operations over this ROOT's contained collections
/// (issue #1109). Each is item-addressed on the root (`POST …/{id}/actions/
/// {op}`), loads (or locks, loads and guards — #1107) the root, and inserts
/// one row through the root's command plane. `save`/`remove` are not
/// lowered; `contained::child_op_route_gaps` names them.
pub(super) async fn contained_child_routes(
    ctx: super::routes::ChildOpCtx<'_>,
    seen: &mut std::collections::HashSet<String>,
    routes: &mut Vec<ServiceOpRoute>,
) -> Result<(), String> {
    let super::routes::ChildOpCtx {
        models,
        db,
        config,
        domain,
        entity_title,
        type_suffix,
        surface,
        fields,
        domain_types_crate,
        module_name,
        response_type,
        machine_states,
        raises,
        render_facts,
        row_lock,
        ..
    } = ctx;
    let contained = contained_child_ops(db, entity_title, type_suffix).await;
    if contained.is_empty() {
        return Ok(());
    }
    // Issue #1112: a contained add changes the root, so a versioned root's
    // `lock_version` moves with it (the command's own decision).
    let versioned = crate::lifecycle::EntityLifecycle::resolve(db, config, domain, entity_title)
        .await
        .map_err(|e| e.to_string())?
        .optimistic_lock;
    for model in models {
        for design in &model.designs {
            if design.resolved_title.as_deref() != Some(entity_title) {
                continue;
            }
            for op in &design.child_operations {
                let Some(plan) = contained
                    .iter()
                    .find(|c| c.op_name == op.name && c.is_lowered())
                else {
                    continue;
                };
                if !seen.insert(op.name.clone()) {
                    continue;
                }
                let reads_root = super::root_guard::reads_root(op);
                if op.condition.is_some() && !reads_root {
                    return Err(format!(
                        "child operation `{}` of `{}`: an `add` guard on the contained \
                         collection `{}` may read only the aggregate root through \
                         `root.<field>` — the row does not exist yet",
                        op.name, design.class, plan.feature
                    ));
                }
                let load =
                    super::routes::child_parent_load(db, config, domain, entity_title, &op.name)
                        .await?;
                let root_guard = if reads_root {
                    super::root_guard::plan_root_guard(
                        op,
                        super::root_guard::RootGuardInput {
                            db,
                            parent_title: entity_title,
                            child_title: &plan.child_title,
                            child_fields: &std::collections::HashMap::new(),
                            child_states: &[],
                            action: ChildAction::Add,
                            record_load: false,
                            row_lock,
                            load: load.clone(),
                        },
                    )
                    .await?
                    .map(Box::new)
                } else {
                    None
                };
                let execution = ExecutionKind::ContainedAdd {
                    feature: plan.feature.clone(),
                    method: plan.method.clone(),
                    request_type: format!(
                        "{domain_types_crate}::{domain}::{module_name}::Create{}Request",
                        plan.child_struct
                    ),
                    parent_load: load,
                    root_guard,
                    versioned,
                };
                // The capability gate: the authorize fn has no record (the
                // guard owns the `when`).
                let authorize_fn = if op.capabilities.is_empty() {
                    None
                } else {
                    super::policy::render_authorize_fn_with_states(
                        &codegraph_naming::to_snake_case(&op.name),
                        &op.name,
                        entity_title,
                        &op.capabilities,
                        None,
                        &format!(
                            "crate::domain::{domain}::{module_name}::dto_response::{response_type}"
                        ),
                        surface,
                        fields,
                        entity_title,
                        false,
                        machine_states,
                    )?
                };
                let snake = codegraph_naming::to_snake_case(&op.name);
                let throws: Vec<String> = op
                    .throws
                    .iter()
                    .filter_map(|json| json.get("name").and_then(serde_json::Value::as_str))
                    .map(str::to_string)
                    .collect();
                let covered = super::routes::covered_statuses(&execution);
                let raise_responses = super::routes::throws_responses(
                    raises,
                    &op.name,
                    &design.class,
                    &throws,
                    &covered,
                )?;
                let mut route = ServiceOpRoute {
                    service: leaf_class_name(&design.class).to_string(),
                    op_name: op.name.clone(),
                    fn_name: format!("service_op_{snake}"),
                    snake,
                    capabilities: op.capabilities.clone(),
                    authorize_fn,
                    execution,
                    record_load: false,
                    record_unread: false,
                    authorize_async: false,
                    authorize_unit: false,
                    self_guard_block: String::new(),
                    separation: None,
                    client_guard: None,
                    client_caller_guard: None,
                    api_key: super::policy::api_key_gate(surface, &op.capabilities),
                    injected_guard: None,
                    invariant_block: None,
                    create_guard_block: String::new(),
                    create_invariant_block: String::new(),
                    throws,
                    raise_responses,
                    render_facts: render_facts.clone(),
                    execution_block: String::new(),
                    publish_arg: None,
                    decision_calls: Vec::new(),
                    gather: None,
                    composite_step: false,
                    exec_in_block: String::new(),
                    in_block: String::new(),
                    job_fns: String::new(),
                    all_in: false,
                    decide_block: String::new(),
                    doc: Default::default(),
                };
                super::separation::attach(
                    &mut route,
                    &super::separation::AttachInput {
                        rbac: config.rbac.as_ref(),
                        record_type: &format!("{domain}.{module_name}"),
                        row_lock,
                        key_bypass: surface.is_none_or(|policy| policy.key_bypass),
                    },
                )?;
                route.execution_block = super::render::render_execution_block(&route);
                routes.push(route);
            }
        }
    }
    Ok(())
}

/// Whether the entity nests under `parent_title`: config `role = "child"`
/// with `parent` and `parent_ref` (the WS4 contract), or — since issue
/// #666 slice 4b — the design's AUTHORED aggregate membership naming this
/// root. Authored WINS over config; an authored parent that names a
/// DIFFERENT root leaves the config check to decide, and the WARN walker
/// records the disagreement.
pub(super) fn is_nested_child_of(
    entity_cfg: Option<&codegraph_config::EntityConfig>,
    parent_title: &str,
    parent_class: &str,
    type_suffix: &str,
    authored_parent_title: Option<&str>,
) -> bool {
    // Authored first: the authored root title is pre-resolved in-domain.
    if authored_parent_title == Some(parent_title) {
        return true;
    }
    let Some(cfg) = entity_cfg else {
        return false;
    };
    if cfg.role.as_deref() != Some("child") || cfg.parent_ref.is_none() {
        return false;
    }
    let Some(parent) = cfg.parent.as_deref() else {
        return false;
    };
    // The authored `parent` names the parent entity's title (the config
    // convention) but may use the bare class name — accept the class, its
    // `+type_suffix` spelling, and the resolved title.
    let parent_leaf = leaf_class_name(parent_class);
    names_title(parent, type_suffix, parent_title) || names_title(parent_leaf, type_suffix, parent)
}
