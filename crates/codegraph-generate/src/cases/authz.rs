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
use crate::ddd::service_ops::{PolicySurface, basejump_role_actors};
use crate::error::Error;

/// The authorization module's template.
pub const AUTHZ_TEMPLATE: &str = "cases/authz.tera";

/// The BaseJump account roles the generated middleware resolves.
pub const SESSION_ROLES: [&str; 4] = ["owner", "member", "manager", "employee"];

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
}

/// Resolve the gate surface over the graph's actor policy.
pub async fn case_authz_plan(
    db: &dyn GraphQuerier,
    authz: crate::profile::ApiKeyAuthz,
    cases: &[CaseSpec],
) -> Result<CaseAuthzPlan, GraphError> {
    let surface = PolicySurface::from_graph(db, authz).await?;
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
                // An unbound role is performed by every session.
                for session in SESSION_ROLES.iter().chain([&API_KEY_ROLE]) {
                    performs.insert((session.to_string(), case.name.clone(), role.name.clone()));
                }
                continue;
            };
            for session in SESSION_ROLES {
                if basejump_role_actors(session, &actor_names)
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
        bypass: !agent_mode,
        holds: holds.into_iter().collect(),
        conditional: conditional.into_iter().collect(),
        conflicts: conflicts.into_iter().collect(),
        performs: performs.into_iter().collect(),
    })
}

#[derive(Serialize)]
struct HoldArm<'a> {
    role: &'a str,
    capability: &'a str,
}

#[derive(Serialize)]
struct ConflictArm<'a> {
    role: &'a str,
    capability: &'a str,
    partner: &'a str,
}

#[derive(Serialize)]
struct PerformArm<'a> {
    role: &'a str,
    case: &'a str,
    case_role: &'a str,
}

#[derive(Serialize)]
struct AuthzContext<'a> {
    bypass: bool,
    holds: Vec<HoldArm<'a>>,
    conditional: Vec<HoldArm<'a>>,
    conflicts: Vec<ConflictArm<'a>>,
    performs: Vec<PerformArm<'a>>,
    cases: &'a [CaseSpec],
}

/// Render the generated `src/cases/authz.rs`.
pub fn case_authz_module(
    tera: &tera::Tera,
    plan: &CaseAuthzPlan,
    cases: &[CaseSpec],
) -> Result<String, Error> {
    let context = AuthzContext {
        bypass: plan.bypass,
        holds: plan
            .holds
            .iter()
            .map(|(role, capability)| HoldArm { role, capability })
            .collect(),
        conditional: plan
            .conditional
            .iter()
            .map(|(role, capability)| HoldArm { role, capability })
            .collect(),
        conflicts: plan
            .conflicts
            .iter()
            .map(|(role, capability, partner)| ConflictArm {
                role,
                capability,
                partner,
            })
            .collect(),
        performs: plan
            .performs
            .iter()
            .map(|(role, case, case_role)| PerformArm {
                role,
                case,
                case_role,
            })
            .collect(),
        cases,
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
            block: None,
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
                        block: None,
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
        }]
    }

    fn bypass() -> crate::profile::ApiKeyAuthz {
        crate::profile::ApiKeyAuthz {
            mode: crate::profile::ApiKeyMode::Bypass,
            unmodified_grants: GrantSessionKind::Any,
        }
    }

    #[tokio::test]
    async fn an_unconditional_permit_is_held() {
        let plan = case_authz_plan(&engine().await, bypass(), &specs())
            .await
            .unwrap();
        assert!(plan.role_admits("owner", "Approve"));
    }

    #[tokio::test]
    async fn a_conditional_only_permit_is_not_held() {
        let plan = case_authz_plan(&engine().await, bypass(), &specs())
            .await
            .unwrap();
        assert!(!plan.role_holds("owner", "Raise"));
        assert!(!plan.role_admits("owner", "Raise"));
        assert!(
            plan.conditional
                .contains(&("owner".to_string(), "Raise".to_string()))
        );
        let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
        let module = case_authz_module(&tera, &plan, &specs()).unwrap();
        assert!(module.contains("pub fn role_holds_conditionally("));
        assert!(module.contains("(\"owner\", \"Raise\")"));
        assert!(
            module.contains("conditional grant (when) not evaluated by the case gate until #877")
        );
    }

    #[tokio::test]
    async fn a_never_both_holder_is_denied() {
        let plan = case_authz_plan(&engine().await, bypass(), &specs())
            .await
            .unwrap();
        // `member` holds `Approve` unconditionally, but also `Prepare`.
        assert!(plan.role_holds("member", "Approve"));
        assert!(plan.role_conflicts("member", "Approve"));
        assert!(!plan.role_admits("member", "Approve"));
        let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
        let module = case_authz_module(&tera, &plan, &specs()).unwrap();
        assert!(module.contains("(\"member\", \"Approve\") => Some(\"Prepare\"),"));
        assert!(module.contains("separation of duties: role `{role}` holds `{partner}`"));
        // Bypass stays: API-key sessions pass every gate.
        assert!(module.contains("pub const API_KEY_BYPASS: bool = true;"));
        assert!(plan.api_key_admits(Some("Approve")));
    }
}
