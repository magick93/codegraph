//! The graph-native mirror of the cases a compiled pherolang `.ddd` design
//! application OWNS (`phero_ir::ddd::DddModel.modules[].cases`, CM1 /
//! ADR 0014 — each a `phero_ir::cmmn::CaseDef`) plus their lowered cmmn-rs
//! engine definitions.
//!
//! codegraph-core takes no phero-* deps, so this module carries the case
//! plane in plain Rust: plan-item kinds cross as their authored keywords,
//! case-file item types as rendered type names, and the engine-ready
//! `CaseDefinition` JSON as the [ONE lowering](phero_backend_cmmn) the
//! compiler's own goldens also use (issue #873 — never a second copy).
//!
//! The artifact is file-scoped (the [`crate::types::DeployModelGraph`]
//! precedent): one [`CaseModelGraph`] per OWNING `.ddd` source path,
//! everything as authored, resolution a consumer computation. Resolved
//! companions the compiler carries (`requiresRef`, `executeRef`,
//! `invokesRef`, `actorRef`, the case-file `design`) mirror as small typed
//! nodes; the event references (`EventRef` — arm + payload bindings) also
//! keep their verbatim phero-ir JSON (`ref_json`) so a consumer that may
//! depend on phero-ir rehydrates them without a lossy re-model.

use serde::{Deserialize, Serialize};

/// The cases one compiled `.ddd` design application owns, in module then
/// declaration order (the reference lowering's order).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseModelGraph {
    /// The OWNING `.ddd` source file the cases were compiled with. Groups
    /// the models on read: one `CaseModelGraph` per design root. A `.deploy`
    /// `design "<path>#<Module>"` binding resolving to this file (and the
    /// case's [`CaseNode::module`]) is what hosts the case.
    pub source_path: String,
    /// Owned cases, in module then declaration order.
    #[serde(default)]
    pub cases: Vec<CaseNode>,
    /// The compiled `.dmn` decision models the owned cases import (issue
    /// #875, epic #872 C3), with their `logic table` markdown: the artifacts
    /// a generated decision-task executor embeds and evaluates through
    /// `phero_backend_dmn::DecisionEngine`. Keyed by the gather's resolved
    /// path; a decision plan item names its model through
    /// [`CasePlanItemNode::decision_model`]. Empty when no case decides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decision_models: Vec<CaseDecisionModelNode>,
    /// The Cedar policy sets of the actor policy the owned cases import
    /// (issue #877, epic #872 C5): one per `actors` block, emitted at ingest
    /// by the ONE upstream lowering (`phero_backend_cedar::generate`) over
    /// the compiled `.actor` model and the design's domain model. The
    /// generated case runtime evaluates them with the real Cedar engine
    /// beside the case-action policies codegraph emits. Empty when no case
    /// imports an actor policy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cedar_policies: Vec<CaseCedarPolicyNode>,
    /// Why the upstream Cedar lowering refused the cases' actor policy
    /// (e.g. a session-kind grant, a `when` outside Cedar's decidable
    /// subset) — a named generation refusal, never a silently missing
    /// policy set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cedar_refusal: Option<String>,
}

/// One `actors` block's Cedar policy set (issue #877): the
/// `<Block>.cedar` text `phero_backend_cedar::generate` emits, verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseCedarPolicyNode {
    /// The `actors` block name (= the Cedar namespace).
    pub block: String,
    /// The policy-set text.
    pub policies: String,
}

/// One compiled `.dmn` decision model a case's decision task invokes
/// (issue #875): the verbatim phero-ir `DmnModel` JSON plus every
/// `logic table "<path>"` the model reads, keyed by the path AS WRITTEN in
/// the model (the key `DecisionEngine::new` looks tables up by).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseDecisionModelNode {
    /// The gather's resolved key of the `.dmn` file.
    pub key: String,
    /// The compiled `phero_ir::dmn::DmnModel`, serialized by phero-ir.
    pub model_json: String,
    /// The model's decision tables as `(path as written, markdown)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<CaseDecisionTableNode>,
}

/// One decision table the model reads (`logic table "<path>"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseDecisionTableNode {
    /// The table path exactly as the `.dmn` model writes it.
    pub path: String,
    /// The table's markdown source.
    pub content: String,
}

/// One `import "<path>" as <alias>` line binding a compiled `.ddd` design.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseDesignImportNode {
    /// The import path exactly as written.
    pub source: String,
    /// The `as <alias>` name, when the import carried one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

/// A declared case: roles, the typed case file, the flat plan-item graph,
/// and the engine-ready definition the runtime embeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseNode {
    /// Case name, unique within its artifact.
    pub name: String,
    /// The `.ddd` module that owns the case (`case "<path>";` member) — the
    /// case's host module (CM1).
    #[serde(default)]
    pub module: String,
    /// The owned case file path **as written** in the `case "<path>";`
    /// member (`OwnedCase.source`, a host-independent identity).
    #[serde(default)]
    pub source: String,
    /// The owned `.cmmn` file's own `import "<path>" as <alias>` design
    /// bindings, in declaration order — the alias map its
    /// `execute <alias>.Service.op` names resolve through.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub design_imports: Vec<CaseDesignImportNode>,
    /// Human-readable description from the declaration's doc comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The `version "X.Y.Z"` metadata (CM7), as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The capability starting the case requires (CM3), as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<String>,
    /// The resolved companion of [`Self::requires`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_ref: Option<CaseCapabilityRefNode>,
    /// The events the case's outcome publishes (CM4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emits: Vec<CaseEventRefNode>,
    /// The producer contract of the case's emissions, verbatim phero-ir
    /// `EmissionContract` JSON (always the transactional outbox upstream);
    /// present exactly when the case or one of its milestones emits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emission_json: Option<String>,
    /// The case's subscriptions (CM4): consumed `.evt` events with the plan
    /// items whose criteria watch them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<CaseSubscriptionNode>,
    /// The engine-ready `CaseDefinition` JSON, pretty-printed by the ONE
    /// reference lowering (`phero_backend_cmmn::generate`). Generation
    /// embeds these bytes verbatim; the definition version an instance
    /// records is [`Self::definition_hash`].
    pub definition_json: String,
    /// Content identity of [`Self::definition_json`] (FNV-1a 64-bit, hex) —
    /// the definition version stored on every case instance.
    pub definition_hash: String,
    /// The case's compiled phero-ir `CaseDef`, serialized verbatim (issue
    /// #881, epic #872 C9): the input of the upstream compatibility
    /// classification (`phero_backend_cmmn::compat::classify`) the
    /// generator runs against the committed `cases.lock.json`. Empty on a
    /// hand-built graph (the classification then refuses by name).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub case_def_json: String,
    /// Case roles, in declaration order.
    #[serde(default)]
    pub roles: Vec<CaseRoleNode>,
    /// Typed case-file items, in declaration order.
    #[serde(default)]
    pub case_file: Vec<CaseFileItemNode>,
    /// Plan items, in declaration order, as a flat graph.
    #[serde(default)]
    pub plan_items: Vec<CasePlanItemNode>,
    /// The host-raised `User` listeners the reference lowering generated for
    /// the case's external triggers (pherolang#452): a bare `.evt` on-part,
    /// a machine transition the case file cannot observe, a domain event an
    /// operation emits. Mirrors `phero_backend_cmmn::external_listeners_owned`
    /// verbatim — the one naming source — in case then first-use order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listeners: Vec<CaseListenerNode>,
    /// Declaration order within the artifact.
    pub ordinal: usize,
}

/// One host-raised listener: its plan-item id in the engine definition and
/// the trigger the host watches before raising `CaseAction::UserEvent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseListenerNode {
    /// The listener's plan-item id (`on_event_<E>`, `on_transition_<item>_<t>`,
    /// `on_domain_event_<item>_<E>`, `_<n>`-suffixed on a clash).
    pub listener: String,
    /// What the host watches.
    pub trigger: CaseListenerTriggerNode,
}

/// The external trigger a [`CaseListenerNode`] stands for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CaseListenerTriggerNode {
    /// A bare `.evt` on-part: raised when the event is delivered to the case.
    Event {
        /// The `.evt` event name.
        name: String,
    },
    /// A machine transition of the aggregate a case-file item references.
    Transition {
        /// The case-file item holding the aggregate.
        item: String,
        /// The transition trigger.
        trigger: String,
        /// The machine's state field on the item's class.
        machine: String,
        /// The transition's target state.
        to: String,
    },
    /// A domain event an operation emits on the aggregate a case-file item
    /// references.
    DomainEvent {
        /// The case-file item holding the aggregate.
        item: String,
        /// The emitted event's name.
        event: String,
        /// The emitting operations, as the artifact lists them.
        operations: Vec<String>,
    },
}

/// A case role with its optional `.actor` binding (authorization metadata).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseRoleNode {
    /// Role name, unique within its case.
    pub name: String,
    /// The bound `.actor` surface actor, when the case binds one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// The resolved companion of [`Self::actor`] (CM3): the actor and its
    /// declaring `.actor` artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_ref: Option<CaseActorRefNode>,
}

/// A resolved actor reference (`phero_ir::cmmn::ActorRef`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseActorRefNode {
    /// The actor name.
    pub name: String,
    /// The declaring `.actor` artifact.
    pub declared_in: String,
}

/// A resolved capability reference (`phero_ir::ddd::CapabilityRef`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseCapabilityRefNode {
    /// The capability name.
    pub name: String,
    /// The declaring actor block, when an `.actor` artifact was supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_in: Option<String>,
}

/// A resolved event reference (`phero_ir::ddd::EventRef`): the identity
/// plus the verbatim phero-ir JSON (arm + payload bindings included).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseEventRefNode {
    /// The event name.
    pub name: String,
    /// The declaring `.evt` contract, when supplied at compile time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<String>,
    /// The whole `EventRef`, serialized by phero-ir.
    pub ref_json: String,
}

/// One case subscription (`phero_ir::cmmn::CaseSubscription`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseSubscriptionNode {
    /// The consumed event.
    pub event: CaseEventRefNode,
    /// The plan items whose criteria watch it, in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
}

/// A resolved service-operation reference (`phero_ir::cmmn::OperationRef`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseOperationRefNode {
    /// `<Application>.<module>.<Service>`.
    pub service: String,
    /// The module declaring the service.
    pub module: String,
    /// The operation name.
    pub operation: String,
}

/// A resolved decision reference (`phero_ir::ddd::DecisionRef`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseDecisionRefNode {
    /// The decision service name.
    pub service: String,
    /// The declaring `.dmn` artifact (the case file's import as written).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<String>,
    /// The resolved version of the invoked service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// The design a case-file item's class resolves to
/// (`phero_ir::cmmn::CaseDesignRef`, CM2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseFileDesignNode {
    /// The module declaring the design.
    pub module: String,
    /// The design stereotype keyword (`entity` / `value` / `dto`).
    pub stereotype: String,
    /// The aggregate-root verdict, when decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate_root: Option<bool>,
    /// `true` when the item holds the aggregate BY IDENTITY.
    #[serde(default)]
    pub by_identity: bool,
}

/// An entry or exit criterion (`phero_ir::cmmn::Criterion`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseCriterionNode {
    /// The on-parts, in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_parts: Vec<CaseOnPartNode>,
    /// The `when` if-part, verbatim source text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

/// One on-part (`phero_ir::cmmn::OnPart`); transition keywords cross as
/// their wire spellings (`complete`, `update`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub enum CaseOnPartNode {
    /// A standard event of a plan item.
    Item {
        /// The watched plan item.
        item: String,
        /// The standard event keyword.
        event: String,
    },
    /// A transition of a case-file item.
    CaseFile {
        /// The watched case-file item.
        item: String,
        /// The transition keyword.
        transition: String,
    },
    /// A domain event from an imported `.evt` contract, by name.
    Event(String),
    /// A machine transition of the aggregate a case-file item references
    /// (CM2).
    Transition {
        /// The watched case-file item.
        item: String,
        /// The trigger.
        trigger: String,
        /// The machine's state field.
        machine: String,
        /// Source states, sorted.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        from: Vec<String>,
        /// Target state.
        to: String,
        /// Observing the state become `to` IS observing the trigger.
        #[serde(default)]
        sole_entry: bool,
    },
    /// A domain event an operation emits on the referenced aggregate (CM2).
    DomainEvent {
        /// The watched case-file item.
        item: String,
        /// The resolved emitted event.
        event: CaseEventRefNode,
        /// Every emitting operation, `<Service>.<operation>`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        operations: Vec<String>,
    },
}

/// A typed case-file item: a named slot in the case file holding domain
/// data. The engine stores aggregates **by id** in the case file, so the
/// item type is the domain class the id addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseFileItemNode {
    /// Item name, unique within its case.
    pub name: String,
    /// The item's resolved type name: the primitive spelling (`int`,
    /// `string`, `date`, …) or the class name (last segment of the
    /// qualified reference).
    pub type_name: String,
    /// Inclusive lower cardinality bound (`0` or `1`).
    pub lower: u32,
    /// Inclusive upper cardinality bound; `None` is unbounded (`*`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upper: Option<u32>,
    /// The design the item's class resolves to (CM2), when it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<CaseFileDesignNode>,
}

/// The authored plan-item kind keyword (the closed wire vocabulary).
pub const CASE_PLAN_ITEM_TASK: &str = "task";
/// A service plan item invoking a `.ddd` service operation.
pub const CASE_PLAN_ITEM_SERVICE: &str = "service";
/// A milestone goal.
pub const CASE_PLAN_ITEM_MILESTONE: &str = "milestone";
/// A stage grouping child plan items.
pub const CASE_PLAN_ITEM_STAGE: &str = "stage";
/// A timer event listener (pherolang#464): occurs once its duration elapses.
/// Its duration lives in the lowered engine definition (`definition_json`),
/// which the timer worker reads.
pub const CASE_PLAN_ITEM_TIMER: &str = "timer";

/// One plan item: the kind keyword plus the bindings each kind carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CasePlanItemNode {
    /// Plan item name, unique within its case.
    pub name: String,
    /// The authored kind keyword: `"task" | "service" | "milestone" |
    /// "stage"` ([`CASE_PLAN_ITEM_TASK`] and friends).
    pub kind: String,
    /// The performing role for a human task, when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub performer: Option<String>,
    /// The invoked operation for a service task, as the resolved
    /// `alias.Service.operation` qualified name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute: Option<String>,
    /// The resolved companion of [`Self::execute`] (CM1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute_ref: Option<CaseOperationRefNode>,
    /// The invoked decision service for a decision task, as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invokes: Option<String>,
    /// The resolved companion of [`Self::invokes`] (CM1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invokes_ref: Option<CaseDecisionRefNode>,
    /// The case-file items feeding a decision task's service, in
    /// declaration order (`DecisionTaskBinding.inputs`, issue #875).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decision_inputs: Vec<String>,
    /// The case-file items receiving a decision task's outputs, in
    /// declaration order (`DecisionTaskBinding.outputs`, issue #875).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decision_outputs: Vec<String>,
    /// The [`CaseDecisionModelNode::key`] of the `.dmn` model a decision
    /// task's `invokesRef.contract` resolves to (issue #875), when the
    /// model was gathered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_model: Option<String>,
    /// The capability completing the item requires (CM3), as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<String>,
    /// The resolved companion of [`Self::requires`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_ref: Option<CaseCapabilityRefNode>,
    /// Events a milestone publishes when it occurs (CM4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emits: Vec<CaseEventRefNode>,
    /// Entry criteria, in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entry: Vec<CaseCriterionNode>,
    /// Exit criteria, in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exit: Vec<CaseCriterionNode>,
    /// Child plan-item names for a stage, in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
    /// `required;` on the plan item.
    pub required: bool,
}

impl CaseModelGraph {
    /// The case with the given name, if declared.
    pub fn case(&self, name: &str) -> Option<&CaseNode> {
        self.cases.iter().find(|case| case.name == name)
    }
}

/// FNV-1a 64-bit over the given bytes, lowercase hex — the stable content
/// identity of a lowered case definition (the workspace's in-crate checksum
/// convention; no hashing dependency enters codegraph-core).
pub fn fnv1a64_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}
