//! Cedar case authorization (issue #877, epic #872 C5): the generated
//! `src/cases/policies.cedar` and the facts the generated
//! `cases::authz::authorize` evaluates it with.
//!
//! The policy file is two layers, both evaluated by the REAL Cedar engine
//! (`cedar-policy` 4) in the generated app:
//!
//! 1. **The actor policy** — the `<Block>.cedar` sets the ONE upstream
//!    lowering (`phero_backend_cedar::generate`) emitted at ingest over the
//!    compiled `.actor` model ([`CaseModelGraph::cedar_policies`]), verbatim:
//!    `permit(principal is Support::Agent, action ==
//!    Support::Action::"RaiseRefund", resource is Support::Ticket) when {
//!    (resource.refundCents > 0) … }`. Grant `when` guards are therefore
//!    Cedar conditions over the bound record — the case-file item whose
//!    type is the capability's class (the gate builds the resource entity
//!    from its value).
//! 2. **The case-action policies** codegraph emits behind ONE function,
//!    [`case_action_policies`] (upstream has no case-level Cedar —
//!    `phero_backend_cedar` knows actors and capabilities, not CMMN
//!    verbs): per case verb (start_case, read, history, claim, start,
//!    complete, terminate, activate, plan) a permit naming the actor types
//!    that perform the item's role (`Role.actorRef` + every `extends`
//!    descendant, upstream's exact-type convention) guarded by
//!    `context.held` (the capabilities layer 1 granted), the static
//!    `never_both` forbids over `context.granted`, the PER-INSTANCE
//!    `never_both` forbids over `context.completed` (the capabilities the
//!    acting session exercised completing earlier items of THIS instance,
//!    read from `case_sentry_history`), and the System principal's
//!    enumerated permits.
//!
//! The **System principal** (`Cases::System::"case-runtime"`) is the
//! authority a task runs with when no acting session launched it (the B3
//! dispatcher's launcher-less task, B4's event-triggered case-file
//! updates). It is NOT a bypass: it may `invoke` only the operations bound
//! to automated tasks that declare NO capability (it holds no actor
//! capability — a capability-gated operation needs a launching actor),
//! `settle` the bound tasks, and `case_file_update` the case-file items
//! a design references by identity. Everything else is Cedar's default deny.

use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{CaseCedarPolicyNode, GrantSessionKind};
use serde::Serialize;

use super::authz::API_KEY_ROLE;
use super::executor::{CaseExecutorPlan, TaskTarget};
use super::spec::CaseSpec;
use crate::ddd::service_ops::PolicySurface;

/// The Cedar namespace of the case-action layer.
pub const CASES_NAMESPACE: &str = "Cases";

/// The System principal's entity id.
pub const SYSTEM_PRINCIPAL_ID: &str = "case-runtime";

/// The item verbs a case-action permit covers (the wire names
/// `CaseVerb::as_str` stamps).
pub const ITEM_VERBS: [&str; 6] = [
    "claim",
    "start",
    "complete",
    "terminate",
    "activate",
    "plan",
];

/// The item verbs a per-instance `never_both` forbid covers: acting on the
/// item at all (claiming or starting it would only fail at completion).
pub const SOD_VERBS: [&str; 3] = ["claim", "start", "complete"];

/// The read verbs (participation).
pub const READ_VERBS: [&str; 2] = ["read", "history"];

/// One capability as a Cedar request target: the upstream action and the
/// resource type (the capability's class in its block's namespace).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CapabilityTarget {
    /// The capability name.
    pub name: String,
    /// The action entity type (`Support::Action`).
    pub action_type: String,
    /// The resource entity type (`Support::Ticket`).
    pub resource_type: String,
    /// Some grant of it carries a `when` (the denial names the condition).
    pub conditional: bool,
}

/// The case-file item a case binds as a capability's record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecordBinding {
    /// The case.
    pub case: String,
    /// The capability.
    pub capability: String,
    /// The ONE case-file item whose type is the capability's class; `None`
    /// when none or several are (a conditional grant then fails closed —
    /// the resource carries no attributes).
    pub item: Option<String>,
}

/// The actor types that perform one case role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RolePerformers {
    /// The case.
    pub case: String,
    /// The role.
    pub role: String,
    /// The role binds an actor.
    pub bound: bool,
    /// The bound actor and its `extends` descendants as Cedar types; EMPTY
    /// for a role binding no actor — performed by nobody (fail closed).
    pub types: Vec<String>,
    /// The role binds the BASE actor of an `extends` ladder (one extending
    /// nothing that others extend): every actor of the ladder performs it.
    /// Such a role reads as "a person" (`newHire as Employee`) but
    /// authorizes "anyone", so it never confers the right to start a case
    /// and is reported (issue #970 §4).
    pub self_service: bool,
}

/// One automated task the System principal may act on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SystemTask {
    /// The case.
    pub case: String,
    /// The plan item.
    pub item: String,
    /// Why the System principal may NOT invoke it (`None` = it may).
    pub invoke_refused: Option<String>,
}

/// Everything the Cedar plane is generated from.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CaseCedarPlan {
    /// The upstream actor-policy sets, one per block.
    pub upstream: Vec<CaseCedarPolicyNode>,
    /// The upstream lowering's refusal (a named generation refusal).
    pub refusal: Option<String>,
    /// `(session role, actor types)` — the principals a session evaluates
    /// as (the API-key role only under `api_key_mode = "agent"`).
    pub role_types: Vec<(String, Vec<String>)>,
    /// `(session role, capabilities)` its actors hold ANY permit for
    /// (conditional included) — the static `never_both` input.
    pub granted: Vec<(String, Vec<String>)>,
    /// Every capability of the actor policy as a request target.
    pub capabilities: Vec<CapabilityTarget>,
    /// Per case, the record each capability binds.
    pub records: Vec<RecordBinding>,
    /// Per case role, its performing actor types.
    pub performers: Vec<RolePerformers>,
    /// The `never_both` groups.
    pub never_both: Vec<Vec<String>>,
    /// The `[rbac.separation_of_duties]` pairs (issue #968): one session may
    /// hold both sides, so only the PER-INSTANCE forbids read them.
    pub per_record_pairs: Vec<Vec<String>>,
    /// `(case, item, capabilities)` completing the item EXERCISES: the
    /// item's `requires` plus a bound operation's declared capabilities
    /// (the per-instance separation-of-duties input).
    pub acts_with: Vec<(String, String, Vec<String>)>,
    /// The automated tasks the System principal acts on.
    pub system_tasks: Vec<SystemTask>,
    /// `(case, case-file item)` the System principal may update (the items
    /// a design references by identity — aggregate triggers).
    pub system_case_file: Vec<(String, String)>,
    /// `(case, item)` the System principal may START the case on (issue
    /// #910): the `start on <item>.create` item of a case started by its
    /// aggregate's creation.
    pub system_starts: Vec<(String, String)>,
    /// `(case, timer event listener)` the System principal may fire (issue
    /// #878 — the timer worker; read from the lowered definitions).
    pub system_timers: Vec<(String, String)>,
    /// `(case, host-raised listener)` the System principal may raise
    /// (pherolang#452 — the domain-event listeners the in-host runtime
    /// raises; read from the events plan).
    pub system_listeners: Vec<(String, String)>,
}

impl CaseCedarPlan {
    /// Whether `role` of `case` binds the base actor of a ladder
    /// ([`RolePerformers::self_service`]).
    pub fn is_self_service(&self, case: &str, role: &str) -> bool {
        self.performers
            .iter()
            .any(|p| p.case == case && p.role == role && p.self_service)
    }

    /// One advisory line per self-service role that performs a plan item:
    /// any actor of the ladder may act on it, not only the person the role
    /// names (issue #970 §4 — an instance binding needs upstream grammar).
    pub fn self_service_warnings(&self, specs: &[CaseSpec]) -> Vec<String> {
        let mut out = Vec::new();
        for spec in specs {
            for role in &spec.roles {
                if !self.is_self_service(&spec.name, &role.name) {
                    continue;
                }
                let items: Vec<&str> = spec
                    .items
                    .iter()
                    .filter(|item| item.performer.as_deref() == Some(role.name.as_str()))
                    .map(|item| item.item.as_str())
                    .collect();
                if items.is_empty() {
                    continue;
                }
                out.push(format!(
                    "case '{}': role `{}` binds `{}`, the base of its actor ladder, so EVERY \
                     actor may perform {} — not only the person the role names; the case has \
                     no instance binding for the role yet",
                    spec.name,
                    role.name,
                    role.actor.as_deref().unwrap_or_default(),
                    items.join(", ")
                ));
            }
        }
        out
    }

    /// The capabilities a session may not HOLD beside `capability`
    /// (`never_both`).
    pub fn partners(&self, capability: &str) -> Vec<String> {
        Self::partners_in(self.never_both.iter(), capability)
    }

    /// The capabilities a session may not have EXERCISED in the same case
    /// instance: `never_both` and the per-record pairs (issue #968).
    pub fn instance_partners(&self, capability: &str) -> Vec<String> {
        Self::partners_in(
            self.never_both.iter().chain(&self.per_record_pairs),
            capability,
        )
    }

    fn partners_in<'g>(
        groups: impl Iterator<Item = &'g Vec<String>>,
        capability: &str,
    ) -> Vec<String> {
        let mut partners: Vec<String> = Vec::new();
        for group in groups.filter(|g| g.iter().any(|c| c == capability)) {
            for member in group.iter().filter(|m| *m != capability) {
                if !partners.contains(member) {
                    partners.push(member.clone());
                }
            }
        }
        partners
    }

    /// The capabilities completing `item` of `case` exercises.
    pub fn exercised(&self, case: &str, item: &str) -> &[String] {
        self.acts_with
            .iter()
            .find(|(c, i, _)| c == case && i == item)
            .map_or(&[], |(_, _, caps)| caps.as_slice())
    }
}

/// The last segment of a qualified name (`a.b::C` / `a.b.C` → `C`).
fn bare(name: &str) -> &str {
    let tail = name.rsplit("::").next().unwrap_or(name);
    tail.rsplit('.').next().unwrap_or(tail)
}

/// Resolve the Cedar plan over the graph.
pub async fn case_cedar_plan(
    db: &dyn GraphQuerier,
    authz: crate::profile::ApiKeyAuthz,
    rbac: Option<&codegraph_config::config::RbacConfig>,
    specs: &[CaseSpec],
    executors: &CaseExecutorPlan,
) -> Result<CaseCedarPlan, GraphError> {
    let models = db.get_case_models().await?;
    case_cedar_plan_for(db, authz, rbac, specs, executors, &models).await
}

/// [`case_cedar_plan`] over explicit case models — the generator passes the
/// VERSIONED models (issue #881): an older deployed definition's items are
/// Cedar resources under its surface key (`{case}:{hash}/{item}`).
pub async fn case_cedar_plan_for(
    db: &dyn GraphQuerier,
    authz: crate::profile::ApiKeyAuthz,
    rbac: Option<&codegraph_config::config::RbacConfig>,
    specs: &[CaseSpec],
    executors: &CaseExecutorPlan,
    models: &[codegraph_core::types::CaseModelGraph],
) -> Result<CaseCedarPlan, GraphError> {
    let mut plan = CaseCedarPlan::default();
    for model in models {
        if plan.refusal.is_none() {
            plan.refusal = model.cedar_refusal.clone();
        }
        for set in &model.cedar_policies {
            if set.block == CASES_NAMESPACE && plan.refusal.is_none() {
                plan.refusal = Some(format!(
                    "the actors block `{CASES_NAMESPACE}` collides with the case-action \
                     policies' Cedar namespace — rename the block"
                ));
            }
            match plan.upstream.iter().find(|known| known.block == set.block) {
                None => plan.upstream.push(set.clone()),
                Some(known) if known.policies == set.policies => {}
                Some(_) => {
                    if plan.refusal.is_none() {
                        plan.refusal = Some(format!(
                            "the actors block `{}` is declared by two policy files with \
                             different content — one Cedar namespace cannot carry both (keeping \
                             one would drop the other's grants and forbids)",
                            set.block
                        ));
                    }
                }
            }
        }
    }
    let actors = db.get_actors().await?;
    let grants = db.get_grants().await?;
    let actor_names: Vec<String> = actors.iter().map(|actor| actor.name.clone()).collect();
    let actor_type = |name: &str| -> Option<String> {
        actors
            .iter()
            .find(|actor| actor.name == name)
            .and_then(|actor| actor.block.as_ref())
            .map(|block| format!("{block}::{name}"))
    };
    let agent_mode = authz.mode.has_agent_keys();
    for role in crate::authz::session_roles(rbac) {
        let role = role.as_str();
        let types: Vec<String> = if authz.admits(GrantSessionKind::Any, GrantSessionKind::Human) {
            crate::authz::role_actors(rbac, role, &actor_names)
                .iter()
                .filter_map(|actor| actor_type(actor))
                .collect()
        } else {
            Vec::new()
        };
        plan.role_types.push((role.to_string(), types));
    }
    if agent_mode {
        let types: Vec<String> = if authz.admits(GrantSessionKind::Any, GrantSessionKind::Agent) {
            actor_names
                .iter()
                .filter_map(|actor| actor_type(actor))
                .collect()
        } else {
            Vec::new()
        };
        plan.role_types.push((API_KEY_ROLE.to_string(), types));
    }
    if let Some(surface) = PolicySurface::from_graph(db, authz, rbac).await? {
        for (role, permits) in &surface.roles {
            plan.granted
                .push((role.clone(), permits.keys().cloned().collect()));
        }
        plan.never_both = surface.never_both.clone();
        plan.per_record_pairs = surface.per_record_pairs.clone();
    }
    let capabilities = db.get_capabilities().await?;
    for capability in &capabilities {
        let Some(block) = &capability.block else {
            continue;
        };
        plan.capabilities.push(CapabilityTarget {
            name: capability.name.clone(),
            action_type: format!("{block}::Action"),
            resource_type: format!("{block}::{}", bare(&capability.class)),
            conditional: grants
                .iter()
                .any(|grant| grant.capability == capability.name && grant.when.is_some()),
        });
    }
    // The extends descendants of an actor (itself first), cycle-safe.
    let descendants = |root: &str| -> Vec<String> {
        let mut out: Vec<String> = vec![root.to_string()];
        let mut index = 0;
        while index < out.len() {
            let parent = out[index].clone();
            for actor in &actors {
                if actor.extends.as_deref() == Some(parent.as_str()) && !out.contains(&actor.name) {
                    out.push(actor.name.clone());
                }
            }
            index += 1;
        }
        out
    };
    for model in models {
        for case in &model.cases {
            for capability in &capabilities {
                let class = bare(&capability.class);
                let matching: Vec<&str> = case
                    .case_file
                    .iter()
                    .filter(|item| bare(&item.type_name) == class)
                    .map(|item| item.name.as_str())
                    .collect();
                plan.records.push(RecordBinding {
                    case: case.name.clone(),
                    capability: capability.name.clone(),
                    item: (matching.len() == 1).then(|| matching[0].to_string()),
                });
            }
            for item in &case.case_file {
                if item
                    .design
                    .as_ref()
                    .is_some_and(|design| design.by_identity)
                {
                    plan.system_case_file
                        .push((case.name.clone(), item.name.clone()));
                }
            }
            if let Ok(Some(item)) = crate::cases::events::create_start_item(case)
                && case.case_file.iter().any(|file| {
                    file.name == item && file.design.as_ref().is_some_and(|d| d.by_identity)
                })
            {
                plan.system_starts.push((case.name.clone(), item));
            }
        }
    }
    for spec in specs {
        for role in &spec.roles {
            plan.performers.push(RolePerformers {
                case: spec.name.clone(),
                role: role.name.clone(),
                bound: role.actor.is_some(),
                self_service: role.actor.as_ref().is_some_and(|bound| {
                    actors
                        .iter()
                        .any(|actor| actor.name == *bound && actor.extends.is_none())
                        && actors
                            .iter()
                            .any(|actor| actor.extends.as_deref() == Some(bound.as_str()))
                }),
                types: role
                    .actor
                    .as_ref()
                    .map(|bound| {
                        descendants(bound)
                            .iter()
                            .filter_map(|actor| actor_type(actor))
                            .collect()
                    })
                    .unwrap_or_default(),
            });
        }
        for item in &spec.items {
            let mut caps: Vec<String> = item.requires.iter().cloned().collect();
            if let Some(binding) = executors
                .bindings
                .iter()
                .find(|binding| binding.case == spec.name && binding.item == item.item)
                && let TaskTarget::Operation(operation) = &binding.target
            {
                for capability in &operation.capabilities {
                    if !caps.contains(capability) {
                        caps.push(capability.clone());
                    }
                }
            }
            if !caps.is_empty() {
                plan.acts_with
                    .push((spec.name.clone(), item.item.clone(), caps));
            }
        }
    }
    for binding in &executors.bindings {
        let invoke_refused = match &binding.target {
            TaskTarget::Operation(operation) if !operation.capabilities.is_empty() => {
                Some(format!(
                    "operation `{}.{}` requires `{}`, and the case plane's System principal holds \
                 no actor capability — a capability-gated task needs a launching session",
                    operation.service,
                    operation.operation,
                    operation.capabilities.join("`, `")
                ))
            }
            _ => None,
        };
        plan.system_tasks.push(SystemTask {
            case: binding.case.clone(),
            item: binding.item.clone(),
            invoke_refused,
        });
    }
    Ok(plan)
}

/// A Cedar string literal.
fn lit(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn uid(entity_type: &str, id: &str) -> String {
    format!("{entity_type}::{}", lit(id))
}

fn actions(verbs: &[&str]) -> String {
    if let [verb] = verbs {
        return format!("action == {}", uid("Cases::Action", verb));
    }
    let list: Vec<String> = verbs
        .iter()
        .map(|verb| uid("Cases::Action", verb))
        .collect();
    format!("action in [{}]", list.join(", "))
}

fn set(values: &[String]) -> String {
    let list: Vec<String> = values.iter().map(|value| lit(value)).collect();
    format!("[{}]", list.join(", "))
}

/// The permits of one target: one per performing principal scope, each
/// guarded by the capabilities the target requires.
fn push_permits(
    out: &mut Vec<String>,
    scopes: &[Option<String>],
    verbs: &[&str],
    resource: &str,
    required: &[String],
) {
    for scope in scopes {
        let principal = match scope {
            Some(entity_type) => format!("principal is {entity_type}"),
            None => "principal".to_string(),
        };
        let mut policy = format!(
            "permit({principal}, {}, resource == {resource})",
            actions(verbs)
        );
        if !required.is_empty() {
            let held: Vec<String> = required
                .iter()
                .map(|capability| format!("context.held.contains({})", lit(capability)))
                .collect();
            policy.push_str(&format!(" when {{ {} }}", held.join(" && ")));
        }
        policy.push(';');
        out.push(policy);
    }
}

/// The principal scopes performing `role` of `case`. FAIL CLOSED: an
/// unknown role, or one binding no actor, has no scope — no permit.
fn role_scopes(plan: &CaseCedarPlan, case: &str, role: &str) -> Vec<Option<String>> {
    plan.performers
        .iter()
        .find(|performers| performers.case == case && performers.role == role)
        .map(|performers| performers.types.iter().cloned().map(Some).collect())
        .unwrap_or_default()
}

/// A comment line's text: newlines folded so a name or reason can never
/// end the comment and inject a policy.
fn comment(text: &str) -> String {
    text.replace(['\n', '\r'], " ")
}

/// Participation: performing any case role, or (via a separate permit)
/// holding the case capability; a case with neither is open.
fn push_participation(
    out: &mut Vec<String>,
    plan: &CaseCedarPlan,
    spec: &CaseSpec,
    verbs: &[&str],
    resource: &str,
    extra: &[String],
) {
    if spec.requires.is_none() && spec.roles.is_empty() {
        push_permits(out, &[None], verbs, resource, extra);
        return;
    }
    let mut scopes: Vec<Option<String>> = Vec::new();
    for role in &spec.roles {
        for scope in role_scopes(plan, &spec.name, &role.name) {
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
    }
    push_permits(out, &scopes, verbs, resource, extra);
    if let Some(capability) = &spec.requires {
        let mut required = vec![capability.clone()];
        required.extend(extra.iter().filter(|c| *c != capability).cloned());
        push_permits(out, &[None], verbs, resource, &required);
    }
}

/// The static `never_both` forbids of a target requiring `capability`.
fn push_static_sod(
    out: &mut Vec<String>,
    plan: &CaseCedarPlan,
    capability: &str,
    verbs: &[&str],
    resource: &str,
) {
    for partner in plan.partners(capability) {
        out.push(format!(
            "@reason({})\nforbid(principal, {}, resource == {resource}) when {{ \
             context.granted.contains({}) && context.granted.contains({}) }};",
            lit(&format!(
                "separation of duties: the session holds `{partner}`, which is `never_both` \
                 with `{capability}`"
            )),
            actions(verbs),
            lit(capability),
            lit(&partner),
        ));
    }
}

/// THE case-action policy emitter (issue #877): every Cedar policy the
/// case plane needs beyond the upstream actor policy — upstream
/// `phero_backend_cedar` has no case-level Cedar, so codegraph emits it
/// here and nowhere else.
pub fn case_action_policies(plan: &CaseCedarPlan, specs: &[CaseSpec]) -> String {
    let mut out: Vec<String> = vec![
        "// generated by codegraph from the embedded cases — do not edit\n\
         // case-action policies (issue #877): who may act on which case or plan item;\n\
         // `context.held` = the capabilities the actor policy granted for this request,\n\
         // `context.granted` = every capability the session holds any grant of,\n\
         // `context.completed` = the capabilities this session exercised completing\n\
         // earlier items of THIS case instance (case_sentry_history)"
            .to_string(),
    ];
    for spec in specs {
        out.push(format!("// case {}", comment(&spec.name)));
        let case_uid = uid("Cases::Case", &spec.name);
        let start_required: Vec<String> = spec.requires.iter().cloned().collect();
        if spec.requires.is_some() || spec.roles.is_empty() {
            // An explicit start capability (or a role-less, open case).
            push_permits(
                &mut out,
                &[None],
                &["start_case"],
                &case_uid,
                &start_required,
            );
        } else {
            // Issue #970 §4: absent a start capability, the case is started
            // by the roles its first stage's human work is for — never by a
            // self-service role (performed by every actor of the ladder).
            let mut scopes: Vec<Option<String>> = Vec::new();
            for role in &spec.start_roles {
                if plan.is_self_service(&spec.name, role) {
                    continue;
                }
                for scope in role_scopes(plan, &spec.name, role) {
                    if !scopes.contains(&scope) {
                        scopes.push(scope);
                    }
                }
            }
            if scopes.is_empty() {
                out.push(format!(
                    "// no human start for case {}: no organisational role performs its first \
                     stage (declare `requires` to grant one)",
                    comment(&spec.name)
                ));
            }
            push_permits(&mut out, &scopes, &["start_case"], &case_uid, &[]);
        }
        if let Some(capability) = &spec.requires {
            push_static_sod(&mut out, plan, capability, &["start_case"], &case_uid);
        }
        push_participation(&mut out, plan, spec, &READ_VERBS, &case_uid, &[]);
        for item in &spec.items {
            let item_uid = uid("Cases::Item", &format!("{}/{}", spec.name, item.item));
            let required: Vec<String> = item.requires.iter().cloned().collect();
            match &item.performer {
                Some(role) => {
                    let scopes = role_scopes(plan, &spec.name, role);
                    push_permits(&mut out, &scopes, &ITEM_VERBS, &item_uid, &required);
                }
                // Planning is granted only on a discretionary item (issue
                // #970 §4): participation never plans a stage or task.
                None if item.discretionary => {
                    push_participation(&mut out, plan, spec, &ITEM_VERBS, &item_uid, &required)
                }
                None => push_participation(
                    &mut out,
                    plan,
                    spec,
                    &ITEM_VERBS[..ITEM_VERBS.len() - 1],
                    &item_uid,
                    &required,
                ),
            }
            if let Some(capability) = &item.requires {
                push_static_sod(&mut out, plan, capability, &ITEM_VERBS, &item_uid);
                let partners = plan.instance_partners(capability);
                if !partners.is_empty() {
                    out.push(format!(
                        "@reason({})\nforbid(principal, {}, resource == {item_uid}) when {{ \
                         context.completed.containsAny({}) }};",
                        lit(&format!(
                            "separation of duties: this session completed an item exercising \
                             `{}` in this case instance, which is `never_both` with \
                             `{capability}`",
                            partners.join("`/`")
                        )),
                        actions(&SOD_VERBS),
                        set(&partners),
                    ));
                }
            }
        }
    }
    out.push(
        "// exercising a plan item's capabilities (a dispatched operation's launcher,\n\
         // issue #877): per-instance `never_both` over `context.completed`"
            .to_string(),
    );
    for (case, item, capabilities) in &plan.acts_with {
        let task_uid = uid("Cases::Task", &format!("{case}/{item}"));
        out.push(format!(
            "permit(principal is Cases::Session, action == {}, resource == {task_uid});",
            uid("Cases::Action", "exercise")
        ));
        for capability in capabilities {
            let partners = plan.instance_partners(capability);
            if partners.is_empty() {
                continue;
            }
            out.push(format!(
                "@reason({})\nforbid(principal, action == {}, resource == {task_uid}) when {{ \
                 context.completed.containsAny({}) }};",
                lit(&format!(
                    "separation of duties: the launching session exercised `{}` in this case \
                     instance, which is `never_both` with `{capability}`",
                    partners.join("`/`")
                )),
                uid("Cases::Action", "exercise"),
                set(&partners),
            ));
        }
    }
    let system = uid("Cases::System", SYSTEM_PRINCIPAL_ID);
    out.push(
        "// the System principal (issue #877): the authority a task runs with when no acting\n\
         // session launched it — enumerated, never a bypass"
            .to_string(),
    );
    for task in &plan.system_tasks {
        let task_uid = uid("Cases::Task", &format!("{}/{}", task.case, task.item));
        match &task.invoke_refused {
            None => out.push(format!(
                "permit(principal == {system}, action == {}, resource == {task_uid});",
                uid("Cases::Action", "invoke")
            )),
            Some(reason) => out.push(format!(
                "// not invoked by the System principal: {}",
                comment(reason)
            )),
        }
        out.push(format!(
            "permit(principal == {system}, action == {}, resource == {task_uid});",
            uid("Cases::Action", "settle")
        ));
    }
    for (case, item) in &plan.system_case_file {
        out.push(format!(
            "permit(principal == {system}, action == {}, resource == {});",
            uid("Cases::Action", "case_file_update"),
            uid("Cases::CaseFile", &format!("{case}/{item}"))
        ));
    }
    for (case, item) in &plan.system_starts {
        out.push(format!(
            "permit(principal == {system}, action == {}, resource == {});",
            uid("Cases::Action", "start_case"),
            uid("Cases::CaseFile", &format!("{case}/{item}"))
        ));
    }
    for (case, item) in &plan.system_timers {
        out.push(format!(
            "permit(principal == {system}, action == {}, resource == {});",
            uid("Cases::Action", "timer_fired"),
            uid("Cases::Task", &format!("{case}/{item}"))
        ));
    }
    for (case, listener) in &plan.system_listeners {
        out.push(format!(
            "permit(principal == {system}, action == {}, resource == {});",
            uid("Cases::Action", "raise_listener"),
            uid("Cases::Task", &format!("{case}/{listener}"))
        ));
    }
    out.push(admin_policy());
    let mut text = out.join("\n\n");
    text.push('\n');
    text
}

/// The case admin capability (issue #879): the admin endpoints (stuck
/// cases, sentry inspection) require it.
pub const ADMIN_CAPABILITY: &str = "CaseAdmin";

/// The admin endpoints' resource entity id (`Cases::Admin::"case-runtime"`).
pub const ADMIN_RESOURCE_ID: &str = "case-runtime";

/// The admin permit: the `CaseAdmin` capability is held by the
/// organization `owner` role, or through an actor-policy grant of
/// `CaseAdmin` (`context.held`, evaluated against the actor policy set).
fn admin_policy() -> String {
    format!(
        "// the case admin capability `{ADMIN_CAPABILITY}` (issue #879): the admin endpoints —\n\
         // the organization owner role, or an actor-policy grant of `{ADMIN_CAPABILITY}`\n\
         permit(principal, action == {}, resource == {}) when {{ context.role == \"owner\" || \
         context.held.contains({}) }};",
        uid("Cases::Action", "admin"),
        uid("Cases::Admin", ADMIN_RESOURCE_ID),
        lit(ADMIN_CAPABILITY),
    )
}

/// The generated `src/cases/actor_policies.cedar`: the upstream actor-policy
/// sets, verbatim, block order — evaluated ONLY for capability holds.
pub fn actor_policy_file(plan: &CaseCedarPlan) -> String {
    let parts: Vec<String> = plan
        .upstream
        .iter()
        .map(|set| set.policies.trim_end().to_string())
        .collect();
    let mut text = parts.join("\n\n");
    text.push('\n');
    text
}

/// The generated `src/cases/case_policies.cedar`: the case-action policies —
/// a SEPARATE policy set, so no actor-policy splice reaches a `Cases`
/// action or the System principal.
pub fn case_policy_file(plan: &CaseCedarPlan, specs: &[CaseSpec]) -> String {
    case_action_policies(plan, specs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cases::executor::{
        DecisionBinding, OperationAddressing, OperationBinding, TaskBinding,
    };
    use crate::cases::spec::{CaseItemSpec, CaseRoleSpec};

    fn plan() -> CaseCedarPlan {
        CaseCedarPlan {
            role_types: vec![("owner".into(), vec!["Desk::Agent".into()])],
            performers: vec![RolePerformers {
                case: "Desk".into(),
                role: "clerk".into(),
                bound: true,
                types: vec!["Desk::Agent".into(), "Desk::Lead".into()],
                self_service: false,
            }],
            never_both: vec![vec!["Raise".into(), "Approve".into()]],
            per_record_pairs: Vec::new(),
            system_tasks: vec![
                SystemTask {
                    case: "Desk".into(),
                    item: "Assess".into(),
                    invoke_refused: Some("needs `Raise`".into()),
                },
                SystemTask {
                    case: "Desk".into(),
                    item: "Decide".into(),
                    invoke_refused: None,
                },
            ],
            system_case_file: vec![("Desk".into(), "ticket".into())],
            ..Default::default()
        }
    }

    fn specs() -> Vec<CaseSpec> {
        let item = |name: &str, performer: Option<&str>, requires: Option<&str>| CaseItemSpec {
            item: name.into(),
            kind: "task".into(),
            human: true,
            performer: performer.map(str::to_string),
            requires: requires.map(str::to_string),
            discretionary: false,
        };
        vec![CaseSpec {
            name: "Desk".into(),
            module: "desk".into(),
            requires: Some("Raise".into()),
            roles: vec![
                CaseRoleSpec {
                    name: "clerk".into(),
                    actor: Some("Agent".into()),
                },
                CaseRoleSpec {
                    name: "anyone".into(),
                    actor: None,
                },
            ],
            case_file: vec!["ticket".into()],
            items: vec![
                item("Approve", Some("clerk"), Some("Approve")),
                item("Note", None, None),
            ],
            start_roles: vec!["clerk".into()],
        }]
    }

    #[test]
    fn performer_permits_name_the_bound_actor_types_and_the_held_capability() {
        let text = case_action_policies(&plan(), &specs());
        assert!(text.contains(
            "permit(principal is Desk::Agent, action in [Cases::Action::\"claim\", \
             Cases::Action::\"start\", Cases::Action::\"complete\", Cases::Action::\"terminate\", \
             Cases::Action::\"activate\", Cases::Action::\"plan\"], resource == \
             Cases::Item::\"Desk/Approve\") when { context.held.contains(\"Approve\") };"
        ));
        assert!(text.contains("permit(principal is Desk::Lead, action in ["));
        // The start gate: the case capability.
        assert!(text.contains(
            "permit(principal, action == Cases::Action::\"start_case\", resource == \
             Cases::Case::\"Desk\") when { context.held.contains(\"Raise\") };"
        ));
        // A performer-less item: participation through the BOUND role.
        assert!(text.contains("resource == Cases::Item::\"Desk/Note\");"));
        // FAIL CLOSED: the unbound role `anyone` admits nobody — no
        // unscoped, unguarded permit on the item.
        assert!(!text.contains(
            "permit(principal, action in [Cases::Action::\"claim\", Cases::Action::\"start\", \
             Cases::Action::\"complete\", Cases::Action::\"terminate\", \
             Cases::Action::\"activate\", Cases::Action::\"plan\"], resource == \
             Cases::Item::\"Desk/Note\");"
        ));
    }

    #[test]
    fn start_case_without_a_capability_is_for_first_stage_performers() {
        let mut specs = specs();
        specs[0].requires = None;
        let text = case_action_policies(&plan(), &specs);
        assert!(text.contains(
            "permit(principal is Desk::Agent, action == Cases::Action::\"start_case\", \
             resource == Cases::Case::\"Desk\");"
        ));
        assert!(
            !text.contains(
                "permit(principal, action == Cases::Action::\"start_case\", \
                 resource == Cases::Case::\"Desk\");"
            ),
            "no unconditional start: {text}"
        );
        // A self-service role never confers the start.
        let mut plan = plan();
        plan.performers[0].self_service = true;
        let text = case_action_policies(&plan, &specs);
        assert!(
            !text.contains("action == Cases::Action::\"start_case\""),
            "{text}"
        );
        assert!(text.contains("// no human start for case Desk"));
        assert_eq!(plan.self_service_warnings(&specs).len(), 1);
    }

    #[test]
    fn participation_never_plans_a_non_discretionary_item() {
        let text = case_action_policies(&plan(), &specs());
        let note: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("Cases::Item::\"Desk/Note\""))
            .collect();
        assert!(!note.is_empty());
        assert!(
            note.iter().all(|line| !line.contains("\"plan\"")),
            "{note:?}"
        );
        let mut specs = specs();
        specs[0].items[1].discretionary = true;
        let text = case_action_policies(&plan(), &specs);
        assert!(
            text.lines().any(
                |line| line.contains("Cases::Item::\"Desk/Note\"") && line.contains("\"plan\"")
            )
        );
    }

    #[test]
    fn an_unknown_or_unbound_performer_role_fails_closed() {
        let mut specs = specs();
        specs[0].items[0].performer = Some("ghost".into());
        let text = case_action_policies(&plan(), &specs);
        assert!(!text.contains("resource == Cases::Item::\"Desk/Approve\") when { context.held"));
        specs[0].items[0].performer = Some("anyone".into());
        let text = case_action_policies(&plan(), &specs);
        assert!(!text.contains("resource == Cases::Item::\"Desk/Approve\") when { context.held"));
    }

    #[test]
    fn comments_fold_newlines() {
        let mut plan = plan();
        plan.system_tasks[0].invoke_refused =
            Some("x\npermit(principal, action, resource);".into());
        let text = case_action_policies(&plan, &specs());
        assert!(!text.contains("\npermit(principal, action, resource);"));
        assert!(text.contains("// not invoked by the System principal: x permit("));
    }

    #[test]
    fn the_layers_are_separate_policy_files() {
        let mut plan = plan();
        plan.upstream = vec![CaseCedarPolicyNode {
            block: "Desk".into(),
            policies: "permit(principal, action, resource);\n".into(),
        }];
        // A verbatim splice lands ONLY in the actor file, never in the set
        // the case verbs and the System principal are evaluated against.
        assert!(actor_policy_file(&plan).contains("permit(principal, action, resource);"));
        assert!(
            !case_policy_file(&plan, &specs()).contains("permit(principal, action, resource);")
        );
    }

    #[test]
    fn a_launcher_exercise_carries_the_per_instance_forbid() {
        let mut plan = plan();
        plan.acts_with = vec![("Desk".into(), "Assess".into(), vec!["Approve".into()])];
        let text = case_action_policies(&plan, &specs());
        assert!(text.contains(
            "permit(principal is Cases::Session, action == Cases::Action::\"exercise\", \
             resource == Cases::Task::\"Desk/Assess\");"
        ));
        assert!(text.contains(
            "forbid(principal, action == Cases::Action::\"exercise\", resource == \
             Cases::Task::\"Desk/Assess\") when { context.completed.containsAny([\"Raise\"]) };"
        ));
    }

    async fn plan_over(blocks: &[(&str, &str)]) -> CaseCedarPlan {
        use codegraph_core::traits::GraphIngestor;
        let engine = codegraph_core::mock::MockEngine::builder().build();
        for (index, (block, policies)) in blocks.iter().enumerate() {
            engine
                .ingest_case_model(&codegraph_core::types::CaseModelGraph {
                    source_path: format!("design{index}.ddd"),
                    cases: vec![],
                    decision_models: vec![],
                    cedar_policies: vec![CaseCedarPolicyNode {
                        block: block.to_string(),
                        policies: policies.to_string(),
                    }],
                    cedar_refusal: None,
                })
                .await
                .unwrap();
        }
        let authz = crate::profile::ApiKeyAuthz {
            mode: crate::profile::ApiKeyMode::Bypass,
            unmodified_grants: GrantSessionKind::Any,
            rls_plane: false,
        };
        case_cedar_plan(&engine, authz, None, &[], &CaseExecutorPlan::default())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_actors_block_named_cases_is_refused() {
        let plan = plan_over(&[("Cases", "permit(principal, action, resource);")]).await;
        assert!(
            plan.refusal
                .as_deref()
                .is_some_and(|r| r.contains("`Cases`"))
        );
    }

    #[tokio::test]
    async fn a_block_declared_twice_with_different_content_is_refused() {
        let same = plan_over(&[
            ("Desk", "forbid(principal, action, resource);"),
            ("Desk", "forbid(principal, action, resource);"),
        ])
        .await;
        assert_eq!(same.refusal, None);
        assert_eq!(same.upstream.len(), 1);
        let differ = plan_over(&[
            ("Desk", "permit(principal, action, resource);"),
            ("Desk", "forbid(principal, action, resource);"),
        ])
        .await;
        assert!(
            differ
                .refusal
                .as_deref()
                .is_some_and(|r| r.contains("declared by two policy files"))
        );
    }

    #[test]
    fn never_both_lowers_to_static_and_per_instance_forbids() {
        let text = case_action_policies(&plan(), &specs());
        // Static: the session holds both sides.
        assert!(text.contains(
            "resource == Cases::Item::\"Desk/Approve\") when { \
             context.granted.contains(\"Approve\") && context.granted.contains(\"Raise\") };"
        ));
        // Per instance: this session completed a `Raise` item earlier.
        assert!(text.contains(
            "forbid(principal, action in [Cases::Action::\"claim\", Cases::Action::\"start\", \
             Cases::Action::\"complete\"], resource == Cases::Item::\"Desk/Approve\") when { \
             context.completed.containsAny([\"Raise\"]) };"
        ));
        assert!(text.contains("@reason(\"separation of duties: this session completed"));
    }

    /// Issue #968: a pair checked per person may be HELD by one session, but
    /// not exercised by it in one case instance.
    #[test]
    fn a_per_record_pair_keeps_only_the_per_instance_forbid() {
        let mut plan = plan();
        plan.per_record_pairs = std::mem::take(&mut plan.never_both);
        let text = case_action_policies(&plan, &specs());
        assert!(!text.contains("&& context.granted.contains("), "{text}");
        assert!(
            text.contains("context.completed.containsAny([\"Raise\"])"),
            "{text}"
        );
    }

    #[test]
    fn the_admin_capability_is_a_case_policy() {
        let text = case_action_policies(&plan(), &specs());
        assert!(
            text.contains(
                "permit(principal, action == Cases::Action::\"admin\", resource == \
                 Cases::Admin::\"case-runtime\") when { context.role == \"owner\" || \
                 context.held.contains(\"CaseAdmin\") };"
            ),
            "{text}"
        );
    }

    #[test]
    fn the_system_principal_is_enumerated_never_a_bypass() {
        let text = case_action_policies(&plan(), &specs());
        let system = "principal == Cases::System::\"case-runtime\"";
        assert!(text.contains(&format!(
            "permit({system}, action == Cases::Action::\"invoke\", resource == \
             Cases::Task::\"Desk/Decide\");"
        )));
        // A capability-gated task: no invoke permit, a named comment.
        assert!(!text.contains(&format!(
            "permit({system}, action == Cases::Action::\"invoke\", resource == \
             Cases::Task::\"Desk/Assess\");"
        )));
        assert!(text.contains("// not invoked by the System principal: needs `Raise`"));
        assert!(text.contains(&format!(
            "permit({system}, action == Cases::Action::\"settle\", resource == \
             Cases::Task::\"Desk/Assess\");"
        )));
        assert!(text.contains(&format!(
            "permit({system}, action == Cases::Action::\"case_file_update\", resource == \
             Cases::CaseFile::\"Desk/ticket\");"
        )));
        // No unscoped System permit anywhere.
        assert!(!text.contains(&format!("permit({system}, action,")));
        // No timer is permitted unless enumerated (issue #878)…
        assert!(!text.contains("timer_fired"));
        // …and an enumerated timer listener gets exactly its own permit.
        let mut timed = plan();
        timed.system_timers = vec![("Desk".into(), "Reminder".into())];
        let text = case_action_policies(&timed, &specs());
        assert!(text.contains(&format!(
            "permit({system}, action == Cases::Action::\"timer_fired\", resource == \
             Cases::Task::\"Desk/Reminder\");"
        )));
        assert_eq!(text.matches("timer_fired").count(), 1);
        let mut listening = plan();
        listening.system_listeners = vec![("Desk".into(), "on_domain_event_ticket_Paid".into())];
        let text = case_action_policies(&listening, &specs());
        assert_eq!(text.matches("raise_listener").count(), 1, "{text}");
        assert!(text.contains("Cases::Task::\"Desk/on_domain_event_ticket_Paid\""));
    }

    #[tokio::test]
    async fn a_capability_gated_operation_is_refused_to_the_system_principal() {
        let engine = codegraph_core::mock::MockEngine::builder().build();
        let operation = |capabilities: Vec<String>| OperationBinding {
            service: "TicketService".into(),
            operation: "raiseRefund".into(),
            domain: "desk".into(),
            module: "ticket".into(),
            fn_name: "service_op_raise_refund".into(),
            path_segment: "ticket".into(),
            snake: "raise_refund".into(),
            addressing: OperationAddressing::Collection,
            params: vec![],
            declared_errors: vec![],
            capabilities,
        };
        let executors = CaseExecutorPlan {
            bindings: vec![
                TaskBinding {
                    case: "Desk".into(),
                    item: "Approve".into(),
                    reference: "x".into(),
                    target: TaskTarget::Operation(operation(vec!["Raise".into()])),
                },
                TaskBinding {
                    case: "Desk".into(),
                    item: "Note".into(),
                    reference: "y".into(),
                    target: TaskTarget::Decision(DecisionBinding {
                        service: "Assess".into(),
                        model: 0,
                        inputs: vec![],
                        outputs: vec![],
                    }),
                },
            ],
            ..Default::default()
        };
        let authz = crate::profile::ApiKeyAuthz {
            mode: crate::profile::ApiKeyMode::Bypass,
            unmodified_grants: GrantSessionKind::Any,
            rls_plane: false,
        };
        let plan = case_cedar_plan(&engine, authz, None, &specs(), &executors)
            .await
            .unwrap();
        assert!(
            plan.system_tasks[0]
                .invoke_refused
                .as_deref()
                .is_some_and(|reason| reason.contains("requires `Raise`"))
        );
        assert_eq!(plan.system_tasks[1].invoke_refused, None);
        // Completing `Approve` exercises its own `requires` AND the bound
        // operation's capability (per-instance SoD input).
        assert_eq!(plan.exercised("Desk", "Approve"), ["Approve", "Raise"]);
    }
}
