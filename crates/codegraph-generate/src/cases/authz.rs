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
//!   carries an effective permit for it (`resolve_effective_permits`, forbid
//!   wins). Per-grant `when` conditions are NOT evaluated — a case gate has
//!   no record in scope; the Cedar plane (epic #872 C5/B5) replaces this.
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
    /// `(session role, capability)` pairs, sorted.
    pub holds: Vec<(String, String)>,
    /// `(session role, case, case role)` triples, sorted.
    pub performs: Vec<(String, String, String)>,
}

impl CaseAuthzPlan {
    /// Whether `role` holds `capability`.
    pub fn role_holds(&self, role: &str, capability: &str) -> bool {
        self.holds.iter().any(|(r, c)| r == role && c == capability)
    }

    /// Whether an API-key session passes a gate requiring `capability`
    /// (the hurl planner's admission check — the rendered gate's own rule).
    pub fn api_key_admits(&self, capability: Option<&str>) -> bool {
        self.bypass || capability.is_none_or(|capability| self.role_holds(API_KEY_ROLE, capability))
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
    if let Some(surface) = &surface {
        for (role, permits) in &surface.roles {
            for capability in permits.keys() {
                holds.insert((role.clone(), capability.clone()));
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
        performs: performs.into_iter().collect(),
    })
}

#[derive(Serialize)]
struct HoldArm<'a> {
    role: &'a str,
    capability: &'a str,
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
