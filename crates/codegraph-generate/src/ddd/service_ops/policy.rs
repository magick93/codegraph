use std::collections::{BTreeMap, HashMap};

use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;

use super::types::FieldInfo;
use super::when_lower::{DirectLoad, InjectedScope, lower_when_scoped};
use crate::rust_literal;

// ── Policy surface ─────────────────────────────────────────────────────

/// One role's held capabilities → the grant `when` sources that admit it
/// (None = unconditional).
type RolePermits = BTreeMap<String, Vec<Option<String>>>;

/// The actor policy flattened for server-side enforcement: BaseJump role →
/// capability → grant `when` sources (None = unconditional), plus the
/// `never_both` groups. Role mapping mirrors the IFML hydration convention
/// (`route_generator/hydration.rs`): an actor whose snake_case name equals
/// the account role claims it; otherwise `owner` falls to the first actor
/// and `member` to the last.
///
/// Session kinds (issue #635): the human role arms carry only the grants
/// that admit HUMAN sessions. Under `api_key_mode = "agent"` the surface
/// also carries an [`API_KEY_ROLE`] entry — the union of every actor's
/// effective permits whose grant admits AGENT sessions — and
/// `agent_mode` drops the API-key bypass, so key sessions are gated by
/// exactly the same arm renderer as roles (capability, `never_both`,
/// grant `when`).
#[derive(Debug, Clone, Default)]
pub(crate) struct PolicySurface {
    pub roles: BTreeMap<String, RolePermits>,
    pub never_both: Vec<Vec<String>>,
    /// The `[rbac.separation_of_duties]` pairs (issue #968): decided per
    /// person and record at run time, so they are not in `never_both`.
    pub per_record_pairs: Vec<Vec<String>>,
    /// `api_key_mode = "agent" | "per_key"`: key sessions carrying the
    /// `"api_key"` role are AGENT principals with their own arm.
    pub agent_mode: bool,
    /// `api_key_mode = "bypass"` (the default): the rendered gate returns
    /// early for key sessions. `false` for every other mode — under
    /// `delegated` keys arrive with their creator's org role and are gated
    /// by the human arms (issue #857).
    pub key_bypass: bool,
}

/// The session role an API-key session carries (`scaffold/middleware.tera`
/// sets `role = "api_key"`); under agent mode it is the agent arm's key.
pub(crate) const API_KEY_ROLE: &str = "api_key";

impl PolicySurface {
    /// Build from the graph readback. `None` when the graph carries no
    /// actors (no policy ingested — capability/SoD gates are skipped with
    /// a warning, the IFML warn-and-continue posture).
    ///
    /// Under `api_key_mode = "agent"` a policy-less graph still yields a
    /// surface (an empty agent arm): with nothing granted, key sessions
    /// hold no capability — the agent mode never silently re-opens the
    /// bypass.
    pub async fn from_graph(
        db: &dyn GraphQuerier,
        authz: crate::profile::ApiKeyAuthz,
        rbac: Option<&codegraph_config::config::RbacConfig>,
    ) -> Result<Option<Self>, GraphError> {
        use codegraph_core::types::GrantSessionKind;
        let agent_mode = authz.mode.has_agent_keys();
        let key_bypass = authz.mode.keys_bypass();
        let actors = db.get_actors().await?;
        if actors.is_empty() {
            if !agent_mode {
                return Ok(None);
            }
            let mut roles = BTreeMap::new();
            roles.insert(API_KEY_ROLE.to_string(), BTreeMap::new());
            return Ok(Some(Self {
                roles,
                never_both: Vec::new(),
                per_record_pairs: Vec::new(),
                agent_mode,
                key_bypass,
            }));
        }
        let grants = db.get_grants().await?;
        let actor_names: Vec<String> = actors.iter().map(|a| a.name.clone()).collect();
        let mut roles: BTreeMap<String, BTreeMap<String, Vec<Option<String>>>> = BTreeMap::new();
        // Issue #239: every role of the hierarchy, mapped through the ONE
        // role→actor resolver (`[rbac.role_actors]`, else the convention).
        for role in crate::authz::session_roles(rbac) {
            let role = role.as_str();
            let picked = crate::authz::role_actors(rbac, role, &actor_names);
            if picked.is_empty() {
                continue;
            }
            let mut permits: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
            for actor in &picked {
                for permit in
                    codegraph_core::types::resolve_effective_permits(&actors, &grants, actor)
                {
                    // A `forbid` entry is never a held capability (the
                    // agent arm below filters the same way).
                    if permit.effect != "permit"
                        || !authz.admits(permit.session_kind, GrantSessionKind::Human)
                    {
                        continue;
                    }
                    let entry = permits.entry(permit.capability.clone()).or_default();
                    let when = permit.when.clone();
                    if !entry.contains(&when) {
                        entry.push(when);
                    }
                }
            }
            roles.insert(role.to_string(), permits);
        }
        if agent_mode {
            // A key session is an agent principal, not any one actor: it
            // holds every permit some actor's grant admits for agent
            // sessions (forbid already won inside each actor's chain).
            let mut permits: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
            for actor in &actor_names {
                for permit in
                    codegraph_core::types::resolve_effective_permits(&actors, &grants, actor)
                {
                    if permit.effect != "permit"
                        || !authz.admits(permit.session_kind, GrantSessionKind::Agent)
                    {
                        continue;
                    }
                    let entry = permits.entry(permit.capability.clone()).or_default();
                    if !entry.contains(&permit.when) {
                        entry.push(permit.when.clone());
                    }
                }
            }
            roles.insert(API_KEY_ROLE.to_string(), permits);
        }
        let never_both = db
            .get_actor_policy()
            .await?
            .map(|policy| {
                policy
                    .never_both
                    .iter()
                    .map(|group| group.capabilities.clone())
                    .collect()
            })
            .unwrap_or_default();
        Ok(Some(Self {
            roles,
            never_both: crate::separation_of_duties::role_level_groups(rbac, never_both),
            per_record_pairs: crate::separation_of_duties::rules(rbac)
                .into_iter()
                .map(|rule| rule.pair.to_vec())
                .collect(),
            agent_mode,
            key_bypass,
        }))
    }

    /// The capabilities that conflict with `capabilities` under
    /// `never_both` (deterministic order, deduped).
    pub fn sod_conflicts(&self, capabilities: &[String]) -> Vec<String> {
        let mut conflicts = Vec::new();
        for group in &self.never_both {
            if group.iter().any(|c| capabilities.contains(c)) {
                for member in group {
                    if !capabilities.contains(member) && !conflicts.contains(member) {
                        conflicts.push(member.clone());
                    }
                }
            }
        }
        conflicts
    }
}

/// How an API-key session fares at an op's capability gate (issue #635) —
/// the decision [`render_authorize_fn_with_injected`] renders for the
/// [`API_KEY_ROLE`] arm, restated as data for the hurl contract planner.
/// Mirrors the renderer exactly: a `never_both` conflict the arm holds
/// denies; an unconditional permit admits; only-`when`-guarded permits are
/// conditional; holding nothing denies.
pub(crate) fn api_key_gate(
    surface: Option<&PolicySurface>,
    capabilities: &[String],
) -> super::types::ApiKeyGate {
    use super::types::ApiKeyGate;
    let Some(policy) = surface.filter(|p| p.agent_mode) else {
        return ApiKeyGate::Unaffected;
    };
    if capabilities.is_empty() {
        return ApiKeyGate::Unaffected;
    }
    let empty = BTreeMap::new();
    let arm = policy.roles.get(API_KEY_ROLE).unwrap_or(&empty);
    let held: Vec<&String> = capabilities
        .iter()
        .filter(|c| arm.contains_key(*c))
        .collect();
    if held.is_empty() {
        return ApiKeyGate::Denied {
            reason: format!(
                "capability `{}` is not granted to agent sessions",
                capabilities.join("`, `")
            ),
        };
    }
    let conflicts: Vec<String> = policy
        .sod_conflicts(capabilities)
        .into_iter()
        .filter(|c| arm.contains_key(c))
        .collect();
    if !conflicts.is_empty() {
        return ApiKeyGate::Denied {
            reason: format!(
                "separation of duties: agent sessions hold `{}`, which is `never_both` with `{}`",
                conflicts.join("`, `"),
                capabilities.join("`, `")
            ),
        };
    }
    let unconditional = held.iter().any(|c| {
        arm.get(*c)
            .is_some_and(|whens| whens.iter().any(Option::is_none))
    });
    if unconditional {
        ApiKeyGate::Admitted
    } else {
        ApiKeyGate::Conditional
    }
}

// ── Authorization fn rendering ──────────────────────────────────────────

/// Render the per-op `authorize` fn encoding the policy for the route:
/// capability membership, `never_both` separation of duties, and per-grant
/// `when` guards evaluated over the loaded record.
///
/// `None` when no role holds any of the op's capabilities AND none even
/// conflicts — the route is emitted ungated-capability-free only when the
/// op declares no capabilities; a capability no grant mentions emits a
/// deny-all gate (the policy says nobody holds it), so this returns the
/// fn whenever the policy surface exists.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_authorize_fn(
    snake: &str,
    op_name: &str,
    service: &str,
    capabilities: &[String],
    condition: Option<&str>,
    response_type_path: &str,
    surface: Option<&PolicySurface>,
    fields: &HashMap<String, FieldInfo>,
    entity: &str,
    record_available: bool,
) -> Result<Option<String>, String> {
    render_authorize_fn_with_states(
        snake,
        op_name,
        service,
        capabilities,
        condition,
        response_type_path,
        surface,
        fields,
        entity,
        record_available,
        &[],
    )
}

/// [`render_authorize_fn`] with the entity's designed machine states bound
/// in `when` lowering (P0.5): `when (runStatus == AwaitingApproval)` treats
/// the bare state name as the enum value, not a record field.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_authorize_fn_with_states(
    snake: &str,
    op_name: &str,
    service: &str,
    capabilities: &[String],
    condition: Option<&str>,
    response_type_path: &str,
    surface: Option<&PolicySurface>,
    fields: &HashMap<String, FieldInfo>,
    entity: &str,
    record_available: bool,
    machine_states: &[String],
) -> Result<Option<String>, String> {
    render_authorize_fn_with_injected(
        snake,
        op_name,
        service,
        capabilities,
        condition,
        response_type_path,
        surface,
        fields,
        entity,
        record_available,
        machine_states,
        &[],
    )
}

/// One injected scope's Workers load (issue #1113): select the columns the
/// guard reads from the related row, on the request's unit of work (same
/// transaction, same RLS session), into a local carrying exactly those
/// fields — so the lowered condition reads it as it reads a loaded record.
/// No row (unknown, another tenant's, or deleted) denies.
fn render_direct_load(scope: &InjectedScope, load: &DirectLoad, message: &str) -> String {
    let struct_name = format!("{}Guard", codegraph_naming::to_pascal_case(&scope.local));
    let select = if load.columns.is_empty() {
        "1".to_string()
    } else {
        load.columns
            .iter()
            .map(|c| c.select.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut sql = format!("SELECT {select} FROM {} WHERE \"id\" = $1", load.table);
    if let Some(live) = &load.live {
        sql.push_str(&format!(" AND {live}"));
    }
    let mut out = format!(
        "    // The guard reads `{root}.*` (issue #1113): one statement on this\n    \
             // request's unit — same transaction and RLS session as the write.\n    \
             let {local}_row = crate::db_client::TypedClient::query_typed_opt(\n        \
                 unit.conn(),\n        \
                 {sql},\n        \
                 &[(&{local}_id, tokio_postgres::types::Type::UUID)],\n    \
             )\n    \
             .await\n    \
             .map_err(|e| e.to_string())?;\n    \
             let Some({local}_row) = {local}_row else {{\n        \
                 return Err({message}.to_string());\n    \
             }};\n",
        root = scope.root,
        local = scope.local,
        sql = rust_literal::string(&sql),
        message = message,
    );
    if load.columns.is_empty() {
        out.push_str(&format!("    let _ = {}_row;\n", scope.local));
        return out;
    }
    out.push_str(&format!("    struct {struct_name} {{\n"));
    for column in &load.columns {
        out.push_str(&format!(
            "        {}: {},\n",
            column.rust_name, column.rust_type
        ));
    }
    out.push_str("    }\n");
    out.push_str(&format!("    let {} = {struct_name} {{\n", scope.local));
    for (index, column) in load.columns.iter().enumerate() {
        out.push_str(&format!(
            "        {name}: {local}_row.try_get::<_, {ty}>({index}).map_err(|e| e.to_string())?,\n",
            name = column.rust_name,
            local = scope.local,
            ty = column.rust_type,
        ));
    }
    out.push_str("    };\n");
    out
}

/// [`render_authorize_fn_with_states`] with the op's injected-scope
/// `when` paths resolved (issue #663): the gate becomes `async`, takes the
/// `AppState` (the sibling query slot) and the session, loads every
/// injected scope through the repository plane's own query, then evaluates
/// the guard over the loaded records. `record_available` must hold — the
/// injected ids ride the loaded response — and is refused otherwise.
/// Empty `injected` renders byte-identically to
/// [`render_authorize_fn_with_states`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_authorize_fn_with_injected(
    snake: &str,
    op_name: &str,
    service: &str,
    capabilities: &[String],
    condition: Option<&str>,
    response_type_path: &str,
    surface: Option<&PolicySurface>,
    fields: &HashMap<String, FieldInfo>,
    entity: &str,
    record_available: bool,
    machine_states: &[String],
    injected: &[InjectedScope],
) -> Result<Option<String>, String> {
    let all_states = states_in_scope(machine_states, injected);
    let lowered_condition = condition
        .map(|source| {
            let lowered =
                lower_when_scoped(source, op_name, entity, fields, &all_states, injected)?;
            Ok::<_, String>((lowered, source.to_string()))
        })
        .transpose()?;
    let condition_message = condition.map(|source| {
        rust_literal::string(&format!(
            "operation `{op_name}`: `when` condition not met ({source})"
        ))
    });
    if capabilities.is_empty() && lowered_condition.is_none() {
        return Ok(None);
    }
    let empty_roles = BTreeMap::new();
    let roles = match surface {
        Some(policy) => &policy.roles,
        None => &empty_roles,
    };
    let needs_record = lowered_condition.is_some() || grants_read_the_record(roles, capabilities);
    if needs_record && !record_available {
        return Err(format!(
            "service op `{op_name}` carries `when` conditions, but its bound \
             entity `{entity}` has no record load (its design surface exposes \
             no `read`, so the query plane has no `find_by_id`) — generation \
             refuses to emit an unguarded route"
        ));
    }
    // An injected guard loads the related records off the response —
    // without a record load there is no honest id source (fail closed,
    // the same posture as the `when`-without-read refusal above).
    if !injected.is_empty() && !record_available {
        return Err(format!(
            "service op `{op_name}` carries an injected-scope `when` guard, \
             but its bound entity `{entity}` has no record load (its design \
             surface exposes no `read`) — the guard's id source is the \
             loaded record, so generation refuses"
        ));
    }
    let agent_mode = surface.is_some_and(|policy| policy.agent_mode);
    let key_bypass = surface.is_none_or(|policy| policy.key_bypass);
    let key_note = api_key_note(agent_mode, key_bypass);
    let mut out = if injected.is_empty() {
        let response_type = record_available.then_some(response_type_path);
        sync_gate_head(snake, op_name, service, key_note, response_type)
    } else {
        let direct = injected.iter().any(|scope| scope.direct_load.is_some());
        async_gate_head(
            snake,
            op_name,
            service,
            key_note,
            response_type_path,
            direct,
        )
    };
    for scope in injected {
        let message = condition_message.as_deref().unwrap_or("\"guard denied\"");
        out.push_str(&render_injected_load(scope, message));
    }
    if let (Some((lowered, _)), Some(message)) = (&lowered_condition, &condition_message) {
        out.push_str(&format!(
            "    // op-level `when` transition guard — business semantics apply \
             to every session\n\
             if !({lowered}) {{\n                \
                 return Err({message}.to_string());\n            }}\n"
        ));
    }
    if key_bypass {
        out.push_str(
            "    if role == \"api_key\" {\n                \
                 return Ok(());\n            \
             }\n\
             match role {\n",
        );
    } else {
        out.push_str("    match role {\n");
    }
    let conflicts = surface
        .map(|policy| policy.sod_conflicts(capabilities))
        .unwrap_or_default();
    for (role, permits) in roles {
        let held: Vec<&String> = capabilities
            .iter()
            .filter(|c| permits.contains_key(*c))
            .collect();
        if held.is_empty() {
            if agent_mode && role == API_KEY_ROLE {
                out.push_str(&format!(
                    "        \"api_key\" => Err({}.to_string()),\n",
                    rust_literal::string(&format!(
                        "capability `{}` is not granted to agent sessions \
                         (api_key_mode = \"agent\")",
                        capabilities.join("`, `")
                    ))
                ));
            }
            continue;
        }
        let role_conflicts: Vec<&str> = conflicts
            .iter()
            .filter(|c| permits.contains_key(*c))
            .map(|c| c.as_str())
            .collect();
        out.push_str(&if role_conflicts.is_empty() {
            let lower = |when: &str, capability: &str| {
                lower_when_scoped(when, capability, entity, fields, machine_states, injected)
            };
            render_permit_arm(role, permits, &held, lower)?
        } else {
            render_conflict_arm(role, &role_conflicts, capabilities)
        });
    }
    out.push_str(&format!(
        "        _ => Err({}.to_string()),\n    }}\n}}\n",
        rust_literal::string(&format!(
            "capability `{}` required (no policy role holds it)",
            capabilities.join("`, `")
        ))
    ));
    Ok(Some(spell_unread_response(out)))
}

/// The machine states bound as bare names in a guard. The enum-literal
/// namespace is module-global upstream: the injected machines' declared
/// states bind exactly like the op entity's own
/// (`TimecardRepository.timecardStatus == Approved` lowers `Approved` as the
/// Timecard machine's literal).
fn states_in_scope(machine_states: &[String], injected: &[InjectedScope]) -> Vec<String> {
    let mut all_states: Vec<String> = machine_states.to_vec();
    for scope in injected {
        if let Some(machine) = &scope.machine {
            for state in &machine.states {
                if !all_states.contains(state) {
                    all_states.push(state.clone());
                }
            }
        }
    }
    all_states
}

/// Whether some role's arm reads the loaded record: a per-grant `when` does
/// whenever a held permit carries one without an unconditional (None)
/// override. (Over-approximates only when a when-guarded permit also lands on
/// a `never_both` conflict — the conflict arm never reads the record —
/// failing closed there.)
fn grants_read_the_record(roles: &BTreeMap<String, RolePermits>, capabilities: &[String]) -> bool {
    roles.values().any(|permits| {
        permits.iter().any(|(capability, whens)| {
            capabilities.contains(capability)
                && !whens.is_empty()
                && !whens.iter().any(Option::is_none)
                && whens.iter().any(Option::is_some)
        })
    })
}

/// The gate's doc lines on what an API-key session is.
fn api_key_note(agent_mode: bool, key_bypass: bool) -> &'static str {
    if agent_mode {
        "/// API-key sessions are agent principals (`api_key_mode = \"agent\"`,\n\
         /// issue #635): they hold the permits granted to agent sessions and\n\
         /// are gated like a role (RLS scopes still apply).\n"
    } else if !key_bypass {
        "/// API-key sessions act as the user who minted them\n\
         /// (`api_key_mode = \"delegated\"`, issue #857): they arrive with the\n\
         /// creator's org role and are gated by its arm.\n"
    } else {
        "/// API-key sessions bypass the policy gates (RLS scopes still\n\
         /// apply) so contract suites and service callers keep working.\n"
    }
}

/// The head of a gate that reads at most the loaded record. Without a
/// `response_type` the gate is capability membership only: there are no
/// `when`s to evaluate (the caller refused those).
fn sync_gate_head(
    snake: &str,
    op_name: &str,
    service: &str,
    key_note: &str,
    response_type: Option<&str>,
) -> String {
    let response_param = response_type
        .map(|path| format!("    response: &{path},\n"))
        .unwrap_or_default();
    format!(
        "/// Authorization gate for `{op_name}` (service `{service}`, issue #590).\n\
         ///\n\
         /// Encodes the actor policy at generation time: capability\n\
         /// membership{membership_note}\n\
         {key_note}\
         #[allow(clippy::result_large_err)]\n\
         fn service_op_{snake}_authorize(\n    \
             role: &str,\n{response_param}\
         ) -> Result<(), String> {{\n",
        membership_note = if response_type.is_some() {
            ", `never_both` separation-of-duties conflicts, and\n\
             /// per-grant `when` conditions evaluated over the loaded record."
        } else {
            " and\n\
             /// `never_both` separation-of-duties conflicts (no record load — \
             the bound\n\
             /// entity exposes no `read`, so `when` conditions cannot be \
             evaluated; the\n\
             /// op body is a 501 seam regardless)."
        },
        response_param = response_param,
        key_note = key_note,
    )
}

/// The head of a gate with an injected-scope guard (issue #663). `direct`
/// scopes (issue #1113, a Workers guard) read their related rows on the
/// request's unit; the query slots are not used.
fn async_gate_head(
    snake: &str,
    op_name: &str,
    service: &str,
    key_note: &str,
    response_type_path: &str,
    direct: bool,
) -> String {
    format!(
        "/// Authorization gate for `{op_name}` (service `{service}`, issue #590).\n\
         ///\n\
         /// Encodes the actor policy at generation time: capability\n\
         /// membership, `never_both` separation-of-duties conflicts, and\n\
         /// per-grant `when` conditions evaluated over the loaded record —\n\
         /// plus the injected-scope `when` guard (issue #663): every\n\
         /// injected scope loads through the repository plane's own query\n\
         /// (RLS-scoped by the session context) before the guard evaluates.\n\
         {key_note}\
         #[allow(clippy::result_large_err)]\n\
         async fn service_op_{snake}_authorize(\n    \
             {state_param}: &AppState,\n    \
             api_key_info: &ApiKeyInfo,\n    \
             response: &{response_type_path},\n\
         {unit_param}) -> Result<(), String> {{\n    \
             let role = api_key_info.role.as_str();\n",
        state_param = if direct { "_state" } else { "state" },
        unit_param = if direct {
            "    unit: &crate::uow::Tx<'_>,\n"
        } else {
            ""
        },
    )
}

/// Loads one injected scope's related record, or denies with `message`.
fn render_injected_load(scope: &InjectedScope, message: &str) -> String {
    // The own-record FK carries the injected id; an optional `refers`
    // with no related row cannot satisfy the guard — the denial IS
    // the guard's answer.
    let mut out = if scope.fk_optional {
        format!(
            "    let Some({local}_id) = response.{fk} else {{\n        \
                 return Err({message}.to_string());\n    \
             }};\n",
            local = scope.local,
            fk = scope.fk_field,
            message = message,
        )
    } else {
        format!(
            "    let {local}_id = response.{fk};\n",
            local = scope.local,
            fk = scope.fk_field,
        )
    };
    if let Some(load) = &scope.direct_load {
        out.push_str(&render_direct_load(scope, load, message));
        return out;
    }
    let auditable_clause = if scope.auditable { " false," } else { "" };
    out.push_str(&format!(
        "    // The guard reads `{root}.*` — load the related record through\n    \
             // the repository plane's own query (issue #663).\n    \
             let {local} = state.{slot}_queries\n        \
             .find_by_id({local}_id,{aud} api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone())\n        \
             .await\n        \
             .map_err(|e| e.to_string())?;\n    \
             let Some({local}) = {local} else {{\n        \
                 return Err({message}.to_string());\n    \
             }};\n",
        root = scope.root,
        local = scope.local,
        slot = scope.slot,
        aud = auditable_clause,
        message = message,
    ));
    out
}

/// The arm of a role holding both sides of a `never_both`: always a denial.
fn render_conflict_arm(role: &str, conflicts: &[&str], capabilities: &[String]) -> String {
    let held = conflicts.join("`, `");
    format!(
        "        {role_quoted} => {{\n            // separation of duties: `never_both` conflicts\n\
             // with `{held}`\n\
             Err({denial}.to_string())\n        }}\n",
        role_quoted = rust_literal::string(role),
        denial = rust_literal::string(&format!(
            "separation of duties: role `{role}` holds `{held}`, which is \
             `never_both` with `{}`",
            capabilities.join("`, `")
        )),
    )
}

/// The arm of a role holding `held`: `Ok`, behind the grants' `when`
/// conditions unless one permit is unconditional.
fn render_permit_arm(
    role: &str,
    permits: &RolePermits,
    held: &[&String],
    lower: impl Fn(&str, &str) -> Result<String, String>,
) -> Result<String, String> {
    let mut out = format!("        {} => {{\n", rust_literal::string(role));
    let mut conditions: Vec<String> = Vec::new();
    let mut unconditional = false;
    for capability in held {
        if let Some(whens) = permits.get(*capability) {
            if whens.iter().any(Option::is_none) {
                unconditional = true;
                break;
            }
            for when in whens.iter().flatten() {
                conditions.push(lower(when, capability)?);
            }
        }
    }
    if unconditional || conditions.is_empty() {
        out.push_str("            Ok(())\n        }\n");
        return Ok(out);
    }
    // Conditions are fully parenthesized by the lowering.
    let joined = conditions.join(" || ");
    let sources = held
        .iter()
        .filter_map(|c| permits.get(*c))
        .flat_map(|whens| whens.iter().flatten())
        .cloned()
        .collect::<Vec<_>>()
        .join("` / `");
    out.push_str(&format!(
        "            // `when` guard{plural} on {}\n\
         if !({joined}) {{\n                \
             return Err({}.to_string());\n            }}\n\
         Ok(())\n        }}\n",
        sources,
        rust_literal::string(&format!(
            "capability `{}`: `when` condition not met ({sources})",
            held.iter()
                .map(|c| c.as_str())
                .collect::<Vec<_>>()
                .join("`, `")
        )),
        plural = if conditions.len() == 1 { "" } else { "s" },
    ));
    Ok(out)
}

/// The record parameter of a sync gate is read only by `when` lowerings; a
/// gate whose arms read none of them spells it `_response` (the call site
/// still passes the record — the signature stays uniform).
fn spell_unread_response(rendered: String) -> String {
    const PARAM: &str = "    response: &";
    const SIGNATURE_END: &str = ") -> Result<(), String> {\n";
    let (Some(param_at), Some(end_at)) = (rendered.find(PARAM), rendered.find(SIGNATURE_END))
    else {
        return rendered;
    };
    if param_at > end_at || rendered.starts_with("async") || rendered.contains("async fn ") {
        return rendered;
    }
    let body = &rendered[end_at + SIGNATURE_END.len()..];
    if reads_identifier(body, "response") {
        return rendered;
    }
    let mut out = rendered;
    out.replace_range(param_at..param_at + PARAM.len(), "    _response: &");
    out
}

/// Whether `ident` occurs in `code` as a whole identifier.
fn reads_identifier(code: &str, ident: &str) -> bool {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    code.match_indices(ident).any(|(at, _)| {
        let before = code[..at].chars().next_back();
        let after = code[at + ident.len()..].chars().next();
        !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
    })
}
