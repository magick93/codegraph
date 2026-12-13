//! The case API authorization seam (issue #874, epic #872 C2): the generated
//! `src/cases/authz.rs` — one function, `cases::authz::authorize`, every case
//! route calls before it touches the store. Rendered from
//! `templates/cases/authz.tera`.
//!
//! v1 is **capability membership**, resolved at generation time from the
//! SAME policy plane the service-op gates read
//! ([`crate::ddd::service_ops::PolicySurface::from_graph`] over the actor
//! policy the cases' `.actor` imports ingest):
//!
//! - a session role HOLDS a capability when the role's mapped actor (the
//!   BaseJump convention, [`crate::ddd::service_ops::basejump_role_actors`])
//!   carries an UNCONDITIONAL effective permit for it
//!   (`resolve_effective_permits`, forbid wins). FAIL CLOSED: a capability
//!   held only through permits carrying a grant `when` is NOT held — a case
//!   gate has no record to evaluate it over, so it denies naming the
//!   capability ("conditional grant (when) not evaluated by the case gate
//!   until #877").
//! - `never_both` (static, the service-op key-arm precedent): a role whose
//!   effective permit set holds BOTH sides of a group that touches the
//!   requested capability is denied. Per-instance history SoD is B5.
//! - a session role PERFORMS a case role when its mapped actor IS the
//!   role's bound actor (`Role.actorRef`) or extends it transitively; a role
//!   with no binding is performed by every session.
//! - `api_key_mode = "bypass"` (the default): API-key sessions pass every
//!   gate (RLS still scopes them) — the #590 service-op contract.
//!   `"agent"`: keys are agent principals holding the agent-admitted
//!   permits and performing every case role.
//!
//! B5 swaps the generated body for Cedar; the signature is the seam.

use std::collections::{BTreeMap, BTreeSet};

use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use super::spec::CaseSpec;
use crate::ddd::service_ops::PolicySurface;
use crate::error::Error;

/// The authorization module's template.
pub const AUTHZ_TEMPLATE: &str = "cases/authz.tera";

/// The session role an API-key session carries.
pub const API_KEY_ROLE: &str = "api_key";

/// The resolved gate surface: which session role holds which capability and
/// performs which case role.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CaseAuthzPlan {
    /// `api_key_mode = "bypass"` — key sessions pass every gate.
    pub bypass: bool,
    /// `(session role, capability)` pairs held through an UNCONDITIONAL
    /// permit, sorted.
    pub holds: Vec<(String, String)>,
    /// `(session role, capability)` pairs held ONLY through `when`-guarded
    /// permits (fail-closed: denied, named), sorted.
    pub conditional: Vec<(String, String)>,
    /// `(session role, capability, never_both partner)`: the role's
    /// effective permits hold both sides of a `never_both` group, sorted.
    pub conflicts: Vec<(String, String, String)>,
    /// `(session role, case, case role)` triples, sorted.
    pub performs: Vec<(String, String, String)>,
}

impl CaseAuthzPlan {
    /// Whether `role` holds `capability`.
    pub fn role_holds(&self, role: &str, capability: &str) -> bool {
        self.holds.iter().any(|(r, c)| r == role && c == capability)
    }

    /// Whether `role` holds `capability` together with a `never_both`
    /// partner.
    pub fn role_conflicts(&self, role: &str, capability: &str) -> bool {
        self.conflicts
            .iter()
            .any(|(r, c, _)| r == role && c == capability)
    }

    /// Whether `role` passes a gate requiring `capability` — the rendered
    /// gate's own rule (unconditional hold, no `never_both` conflict).
    pub fn role_admits(&self, role: &str, capability: &str) -> bool {
        self.role_holds(role, capability) && !self.role_conflicts(role, capability)
    }

    /// Whether an API-key session passes a gate requiring `capability`
    /// (the hurl planner's admission check — the rendered gate's own rule).
    pub fn api_key_admits(&self, capability: Option<&str>) -> bool {
        self.bypass
            || capability.is_none_or(|capability| self.role_admits(API_KEY_ROLE, capability))
    }

    /// Whether an API-key session performs `role` of `case` (bypass: every
    /// gate passes) — the hurl planner's role admission.
    pub fn api_key_performs(&self, case: &str, role: &str) -> bool {
        self.bypass
            || self
                .performs
                .iter()
                .any(|(session, c, r)| session == API_KEY_ROLE && c == case && r == role)
    }

    /// Whether the Cedar gate DETERMINISTICALLY denies an API-key session a
    /// target requiring `capability` (issue #877, the hurl 403 legs): under
    /// `api_key_mode = "agent"`, the key holds no grant of it at all — not
    /// even a conditional one, whose `when` might hold — or holds it beside
    /// a `never_both` partner.
    pub fn api_key_denied(&self, capability: &str) -> bool {
        let conditional = self
            .conditional
            .iter()
            .any(|(role, cap)| role == API_KEY_ROLE && cap == capability);
        !self.bypass
            && ((!self.role_holds(API_KEY_ROLE, capability) && !conditional)
                || self.role_conflicts(API_KEY_ROLE, capability))
    }
}

/// Resolve the gate surface over the graph's actor policy.
pub async fn case_authz_plan(
    db: &dyn GraphQuerier,
    authz: crate::profile::ApiKeyAuthz,
    rbac: Option<&codegraph_config::config::RbacConfig>,
    cases: &[CaseSpec],
) -> Result<CaseAuthzPlan, GraphError> {
    let surface = PolicySurface::from_graph(db, authz, rbac).await?;
    let agent_mode = surface.as_ref().is_some_and(|surface| surface.agent_mode);
    let mut holds: BTreeSet<(String, String)> = BTreeSet::new();
    let mut conditional: BTreeSet<(String, String)> = BTreeSet::new();
    let mut conflicts: BTreeSet<(String, String, String)> = BTreeSet::new();
    if let Some(surface) = &surface {
        for (role, permits) in &surface.roles {
            for (capability, whens) in permits {
                // `None` = an unconditional permit; only `when`-guarded
                // permits ⇒ not held (fail closed, #877 evaluates them).
                if whens.iter().any(Option::is_none) {
                    holds.insert((role.clone(), capability.clone()));
                } else {
                    conditional.insert((role.clone(), capability.clone()));
                }
            }
            // Static `never_both`: the role's effective permit set (any
            // permit, conditional or not) holding both sides of a group.
            for group in &surface.never_both {
                for capability in group.iter().filter(|c| permits.contains_key(*c)) {
                    for partner in group
                        .iter()
                        .filter(|p| *p != capability && permits.contains_key(*p))
                    {
                        conflicts.insert((role.clone(), capability.clone(), partner.clone()));
                    }
                }
            }
        }
    }
    let actors = db.get_actors().await?;
    let actor_names: Vec<String> = actors.iter().map(|actor| actor.name.clone()).collect();
    let parents: BTreeMap<String, Option<String>> = actors
        .iter()
        .map(|actor| (actor.name.clone(), actor.extends.clone()))
        .collect();
    // An actor's `extends` chain, itself first (cycle-safe).
    let chain = |actor: &str| -> Vec<String> {
        let mut seen = Vec::new();
        let mut cursor = Some(actor.to_string());
        while let Some(name) = cursor {
            if seen.contains(&name) {
                break;
            }
            cursor = parents.get(&name).cloned().flatten();
            seen.push(name);
        }
        seen
    };
    let mut performs: BTreeSet<(String, String, String)> = BTreeSet::new();
    for case in cases {
        for role in &case.roles {
            let Some(bound) = &role.actor else {
                // FAIL CLOSED (issue #877): a role binding no actor is
                // performed by nobody — the Cedar gate's own rule.
                continue;
            };
            for session in crate::authz::session_roles(rbac) {
                let session = session.as_str();
                if crate::authz::role_actors(rbac, session, &actor_names)
                    .iter()
                    .any(|mapped| chain(mapped).contains(bound))
                {
                    performs.insert((session.to_string(), case.name.clone(), role.name.clone()));
                }
            }
            if agent_mode {
                performs.insert((
                    API_KEY_ROLE.to_string(),
                    case.name.clone(),
                    role.name.clone(),
                ));
            }
        }
    }
    Ok(CaseAuthzPlan {
        // Issue #857: only `bypass` keys pass the case gate; `delegated` keys
        // arrive with their creator's role and are gated by its arm.
        bypass: authz.mode.keys_bypass(),
        holds: holds.into_iter().collect(),
        conditional: conditional.into_iter().collect(),
        conflicts: conflicts.into_iter().collect(),
        performs: performs.into_iter().collect(),
    })
}

#[derive(Serialize)]
struct ItemRow<'a> {
    case: &'a str,
    item: &'a str,
    kind: &'a str,
    human: bool,
    performer: Option<&'a str>,
    requires: Option<&'a str>,
    discretionary: bool,
    acts_with: &'a [String],
}

#[derive(Serialize)]
struct RefusalRow<'a> {
    case: &'a str,
    item: &'a str,
    /// A Rust string literal.
    reason: String,
}

#[derive(Serialize)]
struct AuthzContext<'a> {
    bypass: bool,
    cases: &'a [CaseSpec],
    items: Vec<ItemRow<'a>>,
    role_types: &'a [(String, Vec<String>)],
    granted: &'a [(String, Vec<String>)],
    capabilities: &'a [super::cedar::CapabilityTarget],
    records: &'a [super::cedar::RecordBinding],
    performers: &'a [super::cedar::RolePerformers],
    system_refusals: Vec<RefusalRow<'a>>,
    system_principal: &'static str,
    /// Rendered for the edge `cases-core` crate (issue #930): the
    /// dispatcher-only `launcher_exercise` is left out (no tokio, no store).
    edge: bool,
}

/// Whether `name` is safe inside a generated Rust string literal: the
/// identifier/path alphabet the DSL produces — never a quote, backslash or
/// newline.
fn literal_safe(name: &str) -> bool {
    name.chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '.' | '/' | '-' | ' '))
}

/// Every name `authz.tera` renders into a Rust string literal passes
/// [`literal_safe`]; anything else is a named generation error, never an
/// escaped-at-best literal.
fn check_literal_names(
    cedar: &super::cedar::CaseCedarPlan,
    cases: &[CaseSpec],
) -> Result<(), Error> {
    let mut names: Vec<&str> = Vec::new();
    for case in cases {
        names.push(&case.name);
        names.extend(case.requires.as_deref());
        names.extend(case.roles.iter().map(|role| role.name.as_str()));
        names.extend(case.case_file.iter().map(String::as_str));
        for item in &case.items {
            names.extend([item.item.as_str(), item.kind.as_str()]);
            names.extend(item.performer.as_deref());
            names.extend(item.requires.as_deref());
        }
    }
    for (role, types) in cedar.role_types.iter().chain(&cedar.granted) {
        names.push(role);
        names.extend(types.iter().map(String::as_str));
    }
    for capability in &cedar.capabilities {
        names.extend([
            capability.name.as_str(),
            capability.action_type.as_str(),
            capability.resource_type.as_str(),
        ]);
    }
    for record in &cedar.records {
        names.extend(record.item.as_deref());
    }
    for performer in &cedar.performers {
        names.extend(performer.types.iter().map(String::as_str));
    }
    match names.into_iter().find(|name| !literal_safe(name)) {
        None => Ok(()),
        Some(name) => Err(Error::Config(format!(
            "case authorization: the name {name:?} cannot be rendered into the generated gate \
             (only letters, digits, `_`, `:`, `.`, `/`, `-` and spaces)"
        ))),
    }
}

/// Render the generated `src/cases/authz.rs` (the Cedar gate, issue #877).
pub fn case_authz_module(
    tera: &tera::Tera,
    plan: &CaseAuthzPlan,
    cedar: &super::cedar::CaseCedarPlan,
    cases: &[CaseSpec],
) -> Result<String, Error> {
    case_authz_module_for(tera, plan, cedar, cases, false)
}

/// [`case_authz_module`] for a host: `edge` renders it for the Cloudflare
/// Workflows `cases-core` crate (issue #930), which carries no dispatcher.
pub fn case_authz_module_for(
    tera: &tera::Tera,
    plan: &CaseAuthzPlan,
    cedar: &super::cedar::CaseCedarPlan,
    cases: &[CaseSpec],
    edge: bool,
) -> Result<String, Error> {
    check_literal_names(cedar, cases)?;
    let items = cases
        .iter()
        .flat_map(|case| {
            case.items.iter().map(move |item| ItemRow {
                case: &case.name,
                item: &item.item,
                kind: &item.kind,
                human: item.human,
                performer: item.performer.as_deref(),
                requires: item.requires.as_deref(),
                discretionary: item.discretionary,
                acts_with: cedar.exercised(&case.name, &item.item),
            })
        })
        .collect();
    let context = AuthzContext {
        bypass: plan.bypass,
        cases,
        items,
        role_types: &cedar.role_types,
        granted: &cedar.granted,
        capabilities: &cedar.capabilities,
        records: &cedar.records,
        performers: &cedar.performers,
        system_refusals: cedar
            .system_tasks
            .iter()
            .filter_map(|task| {
                task.invoke_refused.as_ref().map(|reason| RefusalRow {
                    case: &task.case,
                    item: &task.item,
                    reason: format!("{reason:?}"),
                })
            })
            .collect(),
        system_principal: super::cedar::SYSTEM_PRINCIPAL_ID,
        edge,
    };
    crate::output::render_template(tera, AUTHZ_TEMPLATE, &context)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cases::spec::{CaseItemSpec, CaseRoleSpec};
    use codegraph_core::traits::GraphIngestor;
    use codegraph_core::types::{
        ActorNode, ActorPolicyModel, ActorPolicyNode, CapabilityNode, GrantEdge, GrantSessionKind,
        NeverBothGroup,
    };

    /// `Owner` holds `Approve` unconditionally and `Raise` only under a
    /// `when`; `Member` holds both `Prepare` and `Approve`, which are
    /// `never_both`.
    async fn engine() -> codegraph_core::mock::MockEngine {
        let actor = |name: &str| ActorNode {
            name: name.into(),
            kind: Some("human".into()),
            extends: None,
            block: Some("Desk".into()),
            source: None,
        };
        let grant = |actor: &str, capability: &str, when: Option<&str>| GrantEdge {
            actor: actor.into(),
            capability: capability.into(),
            effect: "permit".into(),
            when: when.map(str::to_string),
            obligations: vec![],
            expr_json: None,
            session_kind: GrantSessionKind::Any,
        };
        let engine = codegraph_core::mock::MockEngine::builder().build();
        engine
            .ingest_actor_policy(&ActorPolicyModel {
                actors: vec![actor("Owner"), actor("Member")],
                capabilities: ["Approve", "Raise", "Prepare"]
                    .into_iter()
                    .map(|name| CapabilityNode {
                        name: name.into(),
                        class: "Ticket".into(),
                        block: Some("Desk".into()),
                        source: None,
                        scope: None,
                    })
                    .collect(),
                grants: vec![
                    grant("Owner", "Approve", None),
                    grant("Owner", "Raise", Some("amount > 0")),
                    grant("Member", "Approve", None),
                    grant("Member", "Prepare", None),
                ],
                policy: ActorPolicyNode {
                    blocks: vec![],
                    never_both: vec![NeverBothGroup {
                        capabilities: vec!["Prepare".into(), "Approve".into()],
                    }],
                    purposes: vec![],
                    delegations: vec![],
                },
            })
            .await
            .unwrap();
        engine
    }

    fn specs() -> Vec<CaseSpec> {
        vec![CaseSpec {
            name: "Desk".into(),
            module: "desk".into(),
            requires: Some("Approve".into()),
            roles: vec![CaseRoleSpec {
                name: "clerk".into(),
                actor: None,
            }],
            case_file: vec![],
            items: vec![CaseItemSpec {
                item: "Refund".into(),
                kind: "task".into(),
                human: true,
                performer: Some("clerk".into()),
                requires: Some("Raise".into()),
                discretionary: false,
            }],
            start_roles: Vec::new(),
        }]
    }

    fn bypass() -> crate::profile::ApiKeyAuthz {
        crate::profile::ApiKeyAuthz {
            mode: crate::profile::ApiKeyMode::Bypass,
            unmodified_grants: GrantSessionKind::Any,
            rls_plane: false,
        }
    }

    #[tokio::test]
    async fn an_unconditional_permit_is_held() {
        let plan = case_authz_plan(&engine().await, bypass(), None, &specs())
            .await
            .unwrap();
        assert!(plan.role_admits("owner", "Approve"));
    }

    #[tokio::test]
    async fn a_conditional_only_permit_is_not_held() {
        let plan = case_authz_plan(&engine().await, bypass(), None, &specs())
            .await
            .unwrap();
        assert!(!plan.role_holds("owner", "Raise"));
        assert!(!plan.role_admits("owner", "Raise"));
        assert!(
            plan.conditional
                .contains(&("owner".to_string(), "Raise".to_string()))
        );
        // The Cedar gate evaluates it (issue #877): the item permit is
        // guarded by `context.held`, the capability's `when` is upstream's.
        let engine = engine().await;
        let cedar = crate::cases::cedar::case_cedar_plan(
            &engine,
            bypass(),
            None,
            &specs(),
            &Default::default(),
        )
        .await
        .unwrap();
        let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
        let module = case_authz_module(&tera, &plan, &cedar, &specs()).unwrap();
        assert!(module.contains("name: \"Raise\",\n        action_type: \"Desk::Action\","));
        assert!(module.contains("conditional: true,"));
        assert!(module.contains("include_str!(\"case_policies.cedar\")"));
    }

    #[tokio::test]
    async fn a_never_both_holder_is_denied() {
        let plan = case_authz_plan(&engine().await, bypass(), None, &specs())
            .await
            .unwrap();
        // `member` holds `Approve` unconditionally, but also `Prepare`.
        assert!(plan.role_holds("member", "Approve"));
        assert!(plan.role_conflicts("member", "Approve"));
        assert!(!plan.role_admits("member", "Approve"));
        let engine = engine().await;
        let cedar = crate::cases::cedar::case_cedar_plan(
            &engine,
            bypass(),
            None,
            &specs(),
            &Default::default(),
        )
        .await
        .unwrap();
        let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
        let module = case_authz_module(&tera, &plan, &cedar, &specs()).unwrap();
        // The static SoD input: every capability the role holds any grant of.
        assert!(module.contains("\"member\" => &[\"Approve\", \"Prepare\"],"));
        // Bypass stays: API-key sessions pass every gate.
        assert!(module.contains("pub const API_KEY_BYPASS: bool = true;"));
        assert!(plan.api_key_admits(Some("Approve")));
    }

    #[test]
    fn a_name_unsafe_in_a_rust_literal_is_a_named_error() {
        let mut specs = specs();
        specs[0].items[0].item = "Refund\"); evil(\"".into();
        let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
        let error = case_authz_module(
            &tera,
            &CaseAuthzPlan::default(),
            &crate::cases::cedar::CaseCedarPlan::default(),
            &specs,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot be rendered into the generated gate")
        );
    }
}
