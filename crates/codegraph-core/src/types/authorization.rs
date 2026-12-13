use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// An actor declared in a pherolang `.actor` block: a human or agent principal
/// that capabilities are granted to. `extends` names the parent actor and
/// forms a single-parent inheritance chain resolved by
/// [`resolve_effective_permits`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActorNode {
    pub name: String,
    pub kind: Option<String>,
    pub extends: Option<String>,
    pub block: Option<String>,
    /// The policy file (or `.mox` model) that declared the actor (issue
    /// #238). Diagnostic provenance only: the cross-source divergence check
    /// names both declaring files with it. No generator reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// The scope of a lifecycle capability (the phero-ir `CapabilityScope`
/// mirror).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityScope {
    /// Widens collection reads (list, get, include) to soft-deleted records.
    CollectionVisibility,
    /// Restores a soft-deleted record.
    Restore,
    /// Removes a soft-deleted record for good.
    Purge,
}

impl CapabilityScope {
    /// The snake_case wire spelling (the Grafeo `scope` prop).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CollectionVisibility => "collection_visibility",
            Self::Restore => "restore",
            Self::Purge => "purge",
        }
    }

    /// Parse the wire spelling.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "collection_visibility" => Some(Self::CollectionVisibility),
            "restore" => Some(Self::Restore),
            "purge" => Some(Self::Purge),
            _ => None,
        }
    }
}

/// A capability bound to a domain class. `class` is the domain class name the
/// capability guards (e.g. an entity title); it is persisted as a plain string
/// so the policy can be ingested before/without the schema graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityNode {
    pub name: String,
    pub class: String,
    pub block: Option<String>,
    /// The policy file (or `.mox` model) that declared the capability
    /// (issue #238) — diagnostic provenance, see [`ActorNode::source`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// What a scoped capability authorizes (issue #1049 / pherolang#371):
    /// widening reads to soft-deleted records, restoring one, or purging
    /// one. `None` for an ordinary per-record action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<CapabilityScope>,
}

/// Which session kinds a grant entry applies to (pherolang
/// `GrantEntry.sessionKind`, issue #635): `permit human X` / `permit agent X`
/// / unmodified (`Any`). The model owns the kind; how a session maps onto a
/// kind is the generated app's `api_key_mode` (codegraph-generate
/// `profile::ApiKeyAuthz`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantSessionKind {
    /// `human` — human sessions only.
    Human,
    /// `agent` — automation sessions only.
    Agent,
    /// No modifier — every session kind (the default, omitted on the wire).
    #[default]
    Any,
}

impl GrantSessionKind {
    /// Whether this is the default `Any` (skipped when serializing, so a
    /// kind-less grant serializes exactly as before issue #635).
    pub fn is_any(&self) -> bool {
        matches!(self, Self::Any)
    }

    /// The modifier spelling (`human` / `agent` / `any`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::Any => "any",
        }
    }
}

/// A grant edge: `actor` permits or forbids `capability`, optionally gated by
/// a `when` expression, with obligations that must be discharged when the
/// grant fires.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GrantEdge {
    pub actor: String,
    pub capability: String,
    pub effect: String,
    pub when: Option<String>,
    pub obligations: Vec<String>,
    /// The session-kind modifier as authored (issue #635). `Any` = no
    /// modifier; read-compat default for pre-#635 payloads.
    #[serde(default, skip_serializing_if = "GrantSessionKind::is_any")]
    pub session_kind: GrantSessionKind,
    /// Canonical AST JSON of `when` (issue #278), produced at ingest by
    /// parsing the source with phero-expr; `None` for unconditional grants
    /// and when the source does not parse. Purely additive: legacy
    /// payloads without this field deserialize to `None`.
    #[serde(default)]
    pub expr_json: Option<String>,
}

/// A pair of (or group of) capabilities that must never be held together.
/// Validation-time metadata only: no generator consumes it yet, so it is
/// persisted as JSON props on the model-level `ActorPolicy` carrier node
/// rather than as per-capability edges.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NeverBothGroup {
    pub capabilities: Vec<String>,
}

/// A `delegation` of an actors block: grant entries carried from one actor
/// (the delegating principal, `from_actor`) to another (`to_actor`, typically
/// an agent). Entries reuse the [`GrantEdge`] shape with `actor` echoing
/// `from_actor`. Delegations are runtime-gateway concerns: codegraph persists
/// them as evidence/documentation data only and never wires them into
/// [`resolve_effective_permits`] or generated guards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DelegationRecord {
    pub name: String,
    pub from_actor: String,
    pub to_actor: String,
    pub purpose: Option<String>,
    pub entries: Vec<GrantEdge>,
}

/// Model-level policy metadata carrier (a singleton `ActorPolicy` node):
/// the `.actor` blocks the model was assembled from, all never_both groups,
/// declared purposes, and delegations. JSON props on the singleton; no
/// per-item nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActorPolicyNode {
    pub blocks: Vec<String>,
    pub never_both: Vec<NeverBothGroup>,
    pub purposes: Vec<String>,
    pub delegations: Vec<DelegationRecord>,
}

/// The full actor policy model handed to `GraphIngestor::ingest_actor_policy`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActorPolicyModel {
    pub actors: Vec<ActorNode>,
    pub capabilities: Vec<CapabilityNode>,
    pub grants: Vec<GrantEdge>,
    pub policy: ActorPolicyNode,
}

/// One resolved grant decision for an actor after inheritance resolution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Permit {
    pub capability: String,
    pub effect: String,
    pub when: Option<String>,
    pub obligations: Vec<String>,
    /// The authored session-kind modifier of the grant this permit came
    /// from (issue #635). Forbids are kind-blind: a kind-scoped `forbid`
    /// still removes every permit of its capability (fail-closed).
    #[serde(default, skip_serializing_if = "GrantSessionKind::is_any")]
    pub session_kind: GrantSessionKind,
}

/// Resolve the effective grants for `actor` across its `extends` chain.
///
/// Semantics:
/// - The chain walks from the actor through single-parent `extends` links to
///   the root; unknown parent names and cycles terminate the walk.
/// - Grants declared by any actor in the chain are unioned (no override:
///   child and parent grants both survive, exact duplicates collapse).
/// - Forbid wins: if any grant in the chain forbids a capability, all permit
///   grants for that capability are dropped and only the forbid entries are
///   returned. A forbid's session-kind modifier is ignored here: a
///   kind-scoped forbid forbids every kind (fail-closed, issue #635 —
///   kinds on `forbid` are a recorded sign-off item).
/// - The result is sorted by (capability, effect) for determinism.
pub fn resolve_effective_permits(
    actors: &[ActorNode],
    grants: &[GrantEdge],
    actor: &str,
) -> Vec<Permit> {
    let mut chain: Vec<String> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut current = Some(actor.to_string());
    while let Some(name) = current {
        if !visited.insert(name.clone()) {
            break;
        }
        current = actors
            .iter()
            .find(|a| a.name == name)
            .and_then(|a| a.extends.clone());
        chain.push(name);
    }

    let mut collected: Vec<GrantEdge> = grants
        .iter()
        .filter(|g| chain.contains(&g.actor))
        .cloned()
        .collect();

    let forbidden: HashSet<String> = collected
        .iter()
        .filter(|g| g.effect == "forbid")
        .map(|g| g.capability.clone())
        .collect();
    collected.retain(|g| g.effect != "permit" || !forbidden.contains(&g.capability));

    type SeenKey = (
        String,
        String,
        Option<String>,
        Vec<String>,
        GrantSessionKind,
    );
    let mut seen: HashSet<SeenKey> = HashSet::new();
    let mut permits: Vec<Permit> = Vec::new();
    for g in collected {
        if seen.insert((
            g.capability.clone(),
            g.effect.clone(),
            g.when.clone(),
            g.obligations.clone(),
            g.session_kind,
        )) {
            permits.push(Permit {
                capability: g.capability,
                effect: g.effect,
                when: g.when,
                obligations: g.obligations,
                session_kind: g.session_kind,
            });
        }
    }
    permits.sort_by(|a, b| {
        a.capability
            .cmp(&b.capability)
            .then_with(|| a.effect.cmp(&b.effect))
    });
    permits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actor(name: &str, extends: Option<&str>) -> ActorNode {
        ActorNode {
            name: name.to_string(),
            kind: Some("human".to_string()),
            extends: extends.map(|e| e.to_string()),
            block: Some("core".to_string()),
            source: None,
        }
    }

    fn grant(actor: &str, capability: &str, effect: &str) -> GrantEdge {
        GrantEdge {
            actor: actor.to_string(),
            capability: capability.to_string(),
            effect: effect.to_string(),
            when: None,
            expr_json: None,
            obligations: vec![],
            session_kind: GrantSessionKind::Any,
        }
    }

    #[test]
    fn inherited_permit_is_unioned() {
        let actors = vec![actor("Admin", None), actor("Manager", Some("Admin"))];
        let grants = vec![grant("Admin", "approve_expense", "permit")];
        let permits = resolve_effective_permits(&actors, &grants, "Manager");
        assert_eq!(permits.len(), 1);
        assert_eq!(permits[0].capability, "approve_expense");
        assert_eq!(permits[0].effect, "permit");
    }

    #[test]
    fn forbid_wins_over_inherited_permit() {
        let actors = vec![actor("Admin", None), actor("Manager", Some("Admin"))];
        let grants = vec![
            grant("Admin", "approve_expense", "permit"),
            grant("Manager", "approve_expense", "forbid"),
            grant("Admin", "view_report", "permit"),
        ];
        let permits = resolve_effective_permits(&actors, &grants, "Manager");
        let approve: Vec<_> = permits
            .iter()
            .filter(|p| p.capability == "approve_expense")
            .collect();
        assert_eq!(approve.len(), 1);
        assert_eq!(approve[0].effect, "forbid");
        assert!(permits.iter().any(|p| p.capability == "view_report"));
    }

    #[test]
    fn cycle_terminates_and_grants_resolve() {
        let actors = vec![actor("A", Some("B")), actor("B", Some("A"))];
        let grants = vec![grant("B", "view_report", "permit")];
        let permits = resolve_effective_permits(&actors, &grants, "A");
        assert_eq!(permits.len(), 1);
        assert_eq!(permits[0].capability, "view_report");
    }

    #[test]
    fn unknown_parent_chain_stops() {
        let actors = vec![actor("Manager", Some("Ghost"))];
        let grants = vec![grant("Manager", "approve_expense", "permit")];
        let permits = resolve_effective_permits(&actors, &grants, "Manager");
        assert_eq!(permits.len(), 1);
    }

    #[test]
    fn duplicate_grants_collapse_and_when_round_trips() {
        let actors = vec![actor("Admin", None)];
        let mut g = grant("Admin", "view_report", "permit");
        g.when = Some("admin.verified == true".to_string());
        g.obligations = vec!["log_access".to_string()];
        let grants = vec![g.clone(), g];
        let permits = resolve_effective_permits(&actors, &grants, "Admin");
        assert_eq!(permits.len(), 1);
        assert_eq!(permits[0].when.as_deref(), Some("admin.verified == true"));
        assert_eq!(permits[0].obligations, vec!["log_access".to_string()]);
    }

    #[test]
    fn session_kind_rides_the_permit_and_kind_scoped_forbid_is_kind_blind() {
        let actors = vec![actor("Admin", None)];
        let mut human = grant("Admin", "approve_expense", "permit");
        human.session_kind = GrantSessionKind::Human;
        let mut agent = grant("Admin", "view_report", "permit");
        agent.session_kind = GrantSessionKind::Agent;
        let permits = resolve_effective_permits(&actors, &[human.clone(), agent], "Admin");
        assert_eq!(permits[0].session_kind, GrantSessionKind::Human);
        assert_eq!(permits[1].session_kind, GrantSessionKind::Agent);

        // `forbid agent approve_expense` removes the human permit too.
        let mut forbid = grant("Admin", "approve_expense", "forbid");
        forbid.session_kind = GrantSessionKind::Agent;
        let permits = resolve_effective_permits(&actors, &[human, forbid], "Admin");
        assert_eq!(permits.len(), 1);
        assert_eq!(permits[0].effect, "forbid");
    }

    #[test]
    fn any_session_kind_is_not_serialized() {
        let json = serde_json::to_string(&grant("A", "c", "permit")).unwrap();
        assert!(!json.contains("session_kind"), "{json}");
        let mut g = grant("A", "c", "permit");
        g.session_kind = GrantSessionKind::Agent;
        let json = serde_json::to_string(&g).unwrap();
        assert!(json.contains(r#""session_kind":"agent""#), "{json}");
        let back: GrantEdge = serde_json::from_str(&json).unwrap();
        assert_eq!(back, g);
    }

    #[test]
    fn unknown_actor_has_no_grants() {
        let actors = vec![actor("Admin", None)];
        let grants = vec![grant("Admin", "approve_expense", "permit")];
        let permits = resolve_effective_permits(&actors, &grants, "Nobody");
        assert!(permits.is_empty());
    }
}
