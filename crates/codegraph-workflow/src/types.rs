//! Core types for the workflow engine.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// How a transition was triggered — affects guard evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerSource {
    /// User-initiated transition — all guards evaluated.
    User,
    /// Timer-initiated transition — data guards are skipped (no entity data available).
    Timer,
}

/// Context for requesting a state transition.
#[derive(Debug, Clone)]
pub struct TransitionContext {
    pub tenant_id: Uuid,
    pub entity_id: Uuid,
    pub domain: String,
    pub entity_table: String,
    pub target_state: String,
    /// Who asks: the user, or the API key when the session has no user. An
    /// approval remembers it, so the requester cannot approve it themselves.
    pub actor_id: Option<Uuid>,
    pub correlation_id: Uuid,
    pub idempotency_key: Option<Uuid>,
    pub comment: Option<String>,
    pub entity_data: serde_json::Value,
    /// Source of the transition. Defaults to `User`.
    pub trigger_source: TriggerSource,
    /// Session context for RLS policy evaluation.
    pub session_user_id: Option<Uuid>,
    /// API key ID for RLS policy evaluation (nil for JWT).
    pub session_api_key_id: Option<Uuid>,
}

/// Current workflow state for an entity.
#[derive(Debug, Clone, Serialize)]
pub struct WorkflowState {
    pub entity_id: Uuid,
    pub current_state: String,
    pub approval_state: Option<String>,
    pub is_terminal: bool,
    pub available_transitions: Vec<String>,
    pub pending_approvals: Vec<PendingApproval>,
    /// The request repeats one that was already carried out (the same
    /// idempotency key): nothing changed, and this is the state now.
    pub replayed: bool,
}

/// A pending approval step waiting for action.
#[derive(Debug, Clone, Serialize)]
pub struct PendingApproval {
    pub step_id: Uuid,
    pub step_order: i32,
    pub role: String,
    pub is_required: bool,
    pub timeout_hours: Option<i32>,
    /// When the step times out; `None` without `timeout_hours`.
    pub deadline: Option<DateTime<Utc>>,
}

/// Decision on an approval step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approved,
    Rejected,
}

impl ApprovalDecision {
    /// As `platform.approval_decision` stores it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }
}

/// Who decides an approval step: a user, an API key, or the system.
#[derive(Debug, Clone)]
pub struct Approver {
    /// The user, or the API key when the session has no user. Compared with
    /// whoever asked for the approval and with the step's delegates.
    pub id: Uuid,
    pub authority: ApprovalAuthority,
    pub policy: ApprovalPolicy,
}

impl Approver {
    /// The engine itself, deciding a step that timed out.
    pub fn system() -> Self {
        Self {
            id: Uuid::nil(),
            authority: ApprovalAuthority::Any,
            policy: ApprovalPolicy::default(),
        }
    }
}

/// What an [`Approver`] may decide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalAuthority {
    /// Every step: the system, and API keys that bypass the actor policy.
    Any,
    /// What the approval rules give an organization role.
    Role(String),
}

/// The configured part of the approval rules. It is compiled into the app,
/// not seeded: a seeded value could not change after its migration ran.
#[derive(Debug, Clone, Copy, Default)]
pub struct ApprovalPolicy {
    /// `[rbac] roles_hierarchy`, highest role first.
    pub roles_hierarchy: &'static [&'static str],
    /// The `(from, to)` transitions whose requester may also approve them
    /// (`allow_own_approval`).
    pub own_approval: &'static [(&'static str, &'static str)],
}

impl ApprovalPolicy {
    /// Whether `role` is `required` or a higher role. A role outside the
    /// hierarchy holds nothing.
    pub fn role_reaches(&self, role: &str, required: &str) -> bool {
        let rank = |name: &str| self.roles_hierarchy.iter().position(|r| *r == name);
        matches!((rank(role), rank(required)), (Some(held), Some(needed)) if held <= needed)
    }

    pub fn allows_own_approval(&self, from: &str, to: &str) -> bool {
        self.own_approval.contains(&(from, to))
    }
}

/// Context for an approval action.
#[derive(Debug, Clone)]
pub struct ApprovalContext {
    pub tenant_id: Uuid,
    pub entity_id: Uuid,
    pub domain: String,
    pub entity_table: String,
    pub approver: Approver,
    pub decision: ApprovalDecision,
    pub correlation_id: Uuid,
    pub idempotency_key: Option<Uuid>,
    pub comment: Option<String>,
    pub session_user_id: Option<Uuid>,
    pub session_api_key_id: Option<Uuid>,
}

/// A single entry in the process history (workflow transition log).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessHistoryEntry {
    pub id: Uuid,
    pub action_date: DateTime<Utc>,
    pub status: String,
    pub previous_status: Option<String>,
    pub correlation_id: Option<Uuid>,
    pub actor_id: Option<Uuid>,
    pub comment: Option<String>,
}

/// Context for delegating an approval step.
#[derive(Debug, Clone)]
pub struct DelegationContext {
    pub tenant_id: Uuid,
    pub entity_id: Uuid,
    pub domain: String,
    pub entity_table: String,
    /// Who passes the step on; it must be theirs to decide.
    pub approver: Approver,
    /// The organization member who may then decide it.
    pub to_actor_id: Uuid,
    pub correlation_id: Uuid,
    pub reason: Option<String>,
    pub session_user_id: Option<Uuid>,
    pub session_api_key_id: Option<Uuid>,
}
