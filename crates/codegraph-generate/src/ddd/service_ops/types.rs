use std::collections::HashMap;

use codegraph_core::types::PropertyNode;
use codegraph_naming::to_snake_case;

// ── Route model ────────────────────────────────────────────────────────

/// A machine state name (declaration spelling, e.g. `AwaitingApproval`).
///
/// A newtype keeps state names from being confused with trigger names,
/// wire keys, or arbitrary prose at call sites.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct StateName(String);

impl StateName {
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for StateName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A normalized machine trigger name (snake_case, e.g. `submit`).
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct TriggerName(String);

impl TriggerName {
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TriggerName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An Update-DTO wire key carrying the machine state field.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct WireKey(String);

impl WireKey {
    #[must_use]
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for WireKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// One machine transition reduced to the wire-relevant `(from, to)` pair.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ServiceOpTransition {
    pub from: StateName,
    pub to: StateName,
}

/// The machine-field binding an executable save/update delegation carries
/// (P0.5/P0): the state field on the response, its DTO wire key, the
/// machine's initial state, and the transitions this operation may apply.
///
/// Since issue #818 the RENDERED handler no longer enumerates `(from, to)`
/// pairs: the machine decides, through
/// `codegraph_workflow::MachineRuntime::transition_for` probes over the
/// registry machine this id names. The pair lists remain PLANNER-side
/// facts — the hurl contract's state simulation, the IFML action planner
/// and the e2e plans walk them — and the renderer bakes the probe
/// CANDIDATES (the target sets) from them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ServiceOpState {
    /// Rust expression producing the record's current state as a `String`
    /// (codelist/string aware, optional-aware).
    pub current_expr: String,
    /// The Update-DTO key carrying the state field (DTO casing applied).
    pub wire_key: WireKey,
    /// The machine's declared initial state — the hurl contract's starting
    /// point when simulating the action sequence.
    pub initial: StateName,
    /// The machine's registry id — the domain-types `machines` key the
    /// rendered kernel probe loads (`machines::machine_json(id)`).
    #[serde(default)]
    pub machine_id: String,
    /// Every machine transition — the machine-wide universe the PLANNERS
    /// walk (hurl state simulation, e2e plans). Since issue #831 the renderer
    /// no longer bakes a candidate list from it: a body-driven op resolves
    /// its target through `MachineRuntime::resolve_target` against the
    /// current state's own out-edges.
    pub all: Vec<ServiceOpTransition>,
    /// The transitions this op applies, selected at runtime by the current
    /// state. Empty = the op performs no state transition of its own.
    /// Planner-side: the renderer bakes the probe candidate set from the
    /// targets.
    pub op: Vec<ServiceOpTransition>,
}

/// The parent load-or-404 plan a collection-level child `add` renders
/// BEFORE its create command (issue #692).
///
/// The `add` writes the child row with the parent's FK taken from the
/// path, so the handler must prove the parent row exists — and is visible
/// to the session — before the write: a bogus or foreign-org parent
/// answers 404 through the RLS-scoped query plane, never Postgres `23503`
/// as a 500 (the domain error classifier maps only scope/role/RLS
/// markers). The plan resolves the parent's query slot AT GENERATION TIME
/// so the handler can never reference a method that does not exist; the
/// fail-closed refusals (no plain by-id load on the parent, a cross-domain
/// parent) are named generation errors raised in [`super::routes`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ChildParentLoad {
    /// The parent aggregate's Rust type (`PayRun`) — the 404 prose.
    pub entity: String,
    /// The parent's query-slot module stem (`pay_run`) — the AppState slot
    /// is `state.{domain}_{module}_queries`.
    pub module: String,
    /// The parent's owning domain — the AppState slot prefix. Same-domain
    /// by construction (a cross-domain parent is a named generation error).
    pub domain: String,
    /// The parent's auditable arity — the `, false` include-deleted
    /// argument the query plane's `find_by_id` expects.
    pub auditable: bool,
}

/// How the handler spells the parent row lock of a [`RootGuard`] (issue
/// #1107): the statement runs on the request's unit of work, and each
/// persistence plane reaches that connection differently.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowLock {
    /// SeaORM, eager unit: `unit.conn()` is the open `DatabaseTransaction`.
    #[default]
    SeaOrm,
    /// SeaORM with `db_statement_functions` (a lazily begun unit):
    /// `unit.conn()` is async and begins the transaction.
    SeaOrmLazy,
    /// cornucopia: `unit.conn()` is the unit's `DbTx`, queried through the
    /// typed client (the #964 Hyperdrive rule: parameter types spelled out).
    Cornucopia,
}

impl RowLock {
    /// The spelling for one project configuration.
    #[must_use]
    pub fn for_project(project: &crate::ProjectConfig) -> Self {
        if project.is_cornucopia() {
            Self::Cornucopia
        } else if crate::db::statement_fns::lazy_seaorm_unit(project) {
            Self::SeaOrmLazy
        } else {
            Self::SeaOrm
        }
    }
}

/// The parent-state guard of an aggregate child operation (issue #1107,
/// pherolang#528): `when (root.<field> …)` evaluated over the parent row,
/// which the handler locks (`FOR SHARE`) for the rest of the request's
/// transaction before it loads and checks it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RootGuard {
    /// The authored condition source.
    pub condition: String,
    /// The guard lowered to a Rust boolean over `root_record` (the loaded
    /// parent) and, for `save`/`remove`, `response` (the loaded child).
    pub lowered: String,
    /// The parent's query slot and arity (the #692 load facts).
    pub load: ChildParentLoad,
    /// The parent table, schema-qualified and quoted (`"payroll"."pay_run"`).
    pub lock_table: String,
    /// How the lock statement reaches the unit's connection.
    pub row_lock: RowLock,
    /// The fresh-fixture verdict the hurl contract pins the action leg by
    /// (the #663 three-verdict model).
    pub fresh_fixture: FreshFixtureGuard,
}

/// The pre-rendered construction of an entity request DTO from a modeled
/// input boundary (issue #767).
///
/// A create-shaped op's body IS the modeled boundary, but the entity's
/// command plane takes `Create{Entity}Request` — so the handler deserializes
/// the boundary and CONSTRUCTS the request from it, field by field. The plan
/// is pre-rendered at generation time (the #338/#662 pattern), so the
/// template only splices text and the mapping refusals fire before any tree
/// is written.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BoundaryPayloadPlan {
    /// `Create` / `Update` — the request DTO prefix the handler constructs.
    pub dto_prefix: String,
    /// The handler-side extraction of the lone boundary parameter.
    pub extraction: String,
    /// The pre-rendered struct-literal field assignments.
    pub construct: String,
    /// Request fields the boundary does not carry, defaulted to `None` —
    /// documented in the emitted operation, never silent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defaulted: Vec<String>,
    /// REQUIRED request fields the boundary omits that are set server-side
    /// (issue #913: the machine's initial state, a generated sole identity).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_defaults: Vec<String>,
    /// The modeled boundary's Rust path — the utoipa `request_body` type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body: Option<String>,
    /// The minimal valid body the hurl contract sends (the boundary sample).
    pub sample: serde_json::Value,
    /// Required ENTITY-reference members. A generated contract cannot seed an
    /// arbitrary target row, so the hurl planner omits the leg for such a
    /// payload rather than posting the nil uuid (a guaranteed FK 500).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_class_refs: Vec<String>,
}

/// The executable lowering for one service op.
///
/// Replaces the former `is_delete`/`is_read`/`is_update` boolean pack (which
/// could represent invalid combinations) with an exhaustive tagged enum.
/// `#[non_exhaustive]` lets new lowerings land without breaking external
/// matches — internal matches must stay exhaustive.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ExecutionKind {
    /// Delegates to the bound repository's `delete` builtin.
    Delete,
    /// Delegates to `findById` and returns the loaded record.
    Read,
    /// Delegates to `save`/`update` and patches the loaded row. `state` is
    /// present when the entity carries a machine (transition binding or
    /// body-driven target whitelist).
    Update {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<ServiceOpState>,
    },
    /// A create-shaped operation (issue #767): no statement body, no
    /// record-scoped load, a return slot resolving to the bound entity, and
    /// exactly one modeled INPUT boundary parameter. The route is
    /// COLLECTION-level (`POST …/{entity}/actions/{op}`) and its body IS the
    /// boundary; `plan` carries the request-DTO construction.
    Create { plan: BoundaryPayloadPlan },
    /// A checked `.ddd` statement body (issue #662): `plan.block` is the
    /// pre-rendered executable region (the author's `let`/`guard`/`assign`/
    /// `if`/`return` statements lowered over the loaded aggregate), and
    /// `plan.state` carries the inferred machine transition when the body
    /// leaves the state field alone.
    Body {
        plan: Box<crate::ddd::body_lower::BodyPlan>,
    },
    /// A modeled aggregate CHILD operation (issue #661): a
    /// `children <Root> { <op> => <feature>.<action> }` operation lowers to
    /// a real route against the CHILD's command plane, nested under the
    /// parent's aggregate path (`POST …/{parent}/{parent_id}/{child}/
    /// actions/{op}` for `add`, `…/{child_id}/actions/{op}` for
    /// `remove`/`save`).
    ChildOp {
        /// The validated child action (`add`/`remove`/`save`).
        action: ChildAction,
        /// The root's child feature, as authored (`lines`).
        feature: String,
        /// The child class, package-qualified as authored.
        child_class: String,
        /// Whether the child exposes `read` — the `add` leg's read-back
        /// contract rides it (the created row is fetched by id).
        read_back: bool,
        /// The parent load-or-404 the collection-level `add` renders
        /// BEFORE its create command (issue #692): the FK write only runs
        /// for a parent the session can see, so a bogus or foreign-org
        /// parent answers 404, never a 500. `Some` for every lowered
        /// `add`; `None` for `remove`/`save` (their scoped record load IS
        /// the parent-ownership proof) and for seamed adds (the 501 arm
        /// never reaches the create).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_load: Option<ChildParentLoad>,
        /// Issue #767: the operation declares a modeled INPUT boundary whose
        /// source class IS this child, so the handler constructs the child's
        /// request DTO from the boundary (the same field-by-field mapping the
        /// collection-level create uses). `None` keeps the operation on the
        /// child's own generated request DTO — byte-identical.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<BoundaryPayloadPlan>,
        /// Issue #1107 (pherolang#528): the operation's `when` reads the
        /// aggregate ROOT (`root.<field>`). The handler locks the parent
        /// row, loads it inside the request's unit of work and evaluates
        /// the guard before the write; a guard that does not hold is 403.
        /// `None` for every operation whose guard reads no root field —
        /// byte-identical.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root_guard: Option<Box<RootGuard>>,
    },
    /// Issue #1109: an aggregate child `add` over a CONTAINED collection
    /// (`contains Item[] items`). The rows live in the ROOT's own child
    /// table, so the route is item-addressed on the root and the insert runs
    /// through the root's repository. The parent load (or the #1107 locked
    /// load + guard) runs first; one row is inserted; the reloaded aggregate
    /// is returned.
    ContainedAdd {
        /// The contained feature as authored (`items`).
        feature: String,
        /// The root command/repository method inserting one row
        /// (`add_items_item`).
        method: String,
        /// The child row's request DTO, fully qualified.
        request_type: String,
        /// The root's own load-or-404 (the #692 facts, over the root).
        parent_load: ChildParentLoad,
        /// The #1107 parent-state guard (lock + load + `root.` check).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root_guard: Option<Box<RootGuard>>,
        /// The root is versioned (issue #1112): the command bumps its
        /// `lock_version` in the insert's transaction, the guard locks the
        /// parent `FOR UPDATE` (a `FOR SHARE` then `UPDATE` deadlocks two
        /// concurrent adds), and the 201 carries the new version as `ETag`.
        #[serde(default)]
        versioned: bool,
    },
    /// A projection READ (issue #768): a public abstract op whose return
    /// slot is a projection boundary of the bound entity. The handler loads
    /// the record (item-addressed) or the RLS-scoped collection
    /// (collection-addressed, `Vec` returns) and constructs the read model
    /// through the boundary's `from_row` — the same constructor the
    /// repository finder uses, so both read paths cannot drift.
    ProjectionRead { plan: ProjectionReadPlan },
    /// A delegation to a DD10 checked-SQL repository operation (issue #977):
    /// the route is COLLECTION-level and served on the HTTP `QUERY` method —
    /// a safe, body-carrying read — with the finder's parameters bound by
    /// name from the JSON body, run through the entity's query plane inside
    /// the request's RLS session, and the returned DTO(s) in `data`.
    SqlRead { plan: SqlReadPlan },
    /// A decision EVALUATION (issue #980): an abstract op that `invokes`
    /// `.dmn` decision services and returns a modeled output DTO. The
    /// item-addressed route loads the record, lays the request body over
    /// it, evaluates the decisions, and answers the DTO built from the
    /// outputs (and the record) — nothing is written. Served on the HTTP
    /// `QUERY` method: a safe, body-carrying read.
    Evaluate { plan: EvaluatePlan },
    /// A composite service operation (issue #1104, pherolang#525): the steps
    /// — create bodies of injected services — run in order on ONE unit of
    /// work through each step's own `_exec_in` callable, a later step's
    /// bound members filled from an earlier step's record id. The route is
    /// COLLECTION-level on the first step's entity and answers 201 with one
    /// record per step.
    Composite { plan: CompositePlan },
    /// A hand-written body (issue #1115, `[service_ops."S.op"] implemented =
    /// "manual"`): after the route's gates, the handler calls
    /// `crate::domain::{domain}::{module}::manual_ops::{function}` on the
    /// request's unit of work with the loaded record and the request body,
    /// and answers the aggregate it returns.
    Manual {
        /// The consumer function (the operation's snake name).
        function: String,
        /// The module holding it, crate-relative
        /// (`crate::domain::payroll::pay_run::manual_ops`).
        module: String,
        /// The decision services the op `invokes`, as typed function names
        /// under the domain's `decisions::services` module (issue #1115).
        decisions: Vec<String>,
        /// The op's declared `transition`, applied before the body runs
        /// (issue #1115): the body receives the moved record. `None` when
        /// the op declares none — a name match is never inferred here.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<ServiceOpState>,
        /// The unit begins before the first statement (issue #1115): under
        /// `db_statement_functions` a write on an unbegun unit would run
        /// alone and survive a later `Err`.
        #[serde(default)]
        begin_unit: bool,
        /// The body runs as a job under this request's session (issue
        /// #1115); `None` runs it in the request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background: Option<super::background::BackgroundPlan>,
    },
    /// No executable lowering; the route answers 501 naming the gap.
    Seam { reason: String },
}

/// The lowering facts of one composite service operation (issue #1104).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CompositePlan {
    /// The steps, in run order.
    pub steps: Vec<CompositeStep>,
    /// The doc-only request schema the handler module declares for the
    /// OpenAPI document (`HireCompositeRequest`).
    pub request_struct: String,
    /// Some step writes through a one-statement function (issue #1091), so
    /// the unit begins before the first step: a function write on a unit
    /// that has not begun would run outside its transaction.
    #[serde(default)]
    pub begin_unit: bool,
    /// The unit's transaction connection expression the publish block uses.
    #[serde(default)]
    pub publish_conn: String,
    /// The pre-rendered publish block of the composite's `emits` (issue
    /// #1104), attached by the handler generator's post-pass. Empty when
    /// nothing publishes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub publish: String,
}

/// One step of a composite operation (issue #1104).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CompositeStep {
    /// The step's body key and response key: the step operation, as authored.
    pub key: String,
    /// The handler-local binding of the step's record (`step_enrol`).
    pub local: String,
    /// The authored `Service.operation` the step runs.
    pub label: String,
    /// The step's non-committing callable, crate-qualified.
    pub exec_in: String,
    /// The step's returned record type, crate-qualified.
    pub response_type: String,
    /// The step's input boundary type (the OpenAPI schema of its body key).
    pub request_body: String,
    /// The step entity's title.
    pub entity_title: String,
    /// The step entity's domain.
    pub domain: String,
    /// The step's members filled from an earlier step's record id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<CompositeBinding>,
    /// The step input the hurl contract sends: the boundary sample minus the
    /// bound members.
    pub sample: serde_json::Value,
    /// Required entity-reference members no binding fills (a generated
    /// contract cannot seed them, so the hurl legs are omitted).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_class_refs: Vec<String>,
}

/// One bound member of a composite step (issue #1104).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CompositeBinding {
    /// The member's wire key in the step's input boundary.
    pub member: String,
    /// The earlier step's key (`enrol`).
    pub from: String,
    /// The earlier step's handler-local record (`step_enrol`).
    pub from_local: String,
}

/// The lowering facts of one projection read (issue #768).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProjectionReadPlan {
    /// The projection boundary's generated module stem (`catalog`).
    pub module: String,
    /// The projection boundary name (`BookSummary`).
    pub projection: String,
    /// `true` for the collection-addressed shape (a `Vec` return over the
    /// RLS-scoped collection); `false` for the item-addressed read.
    pub collection: bool,
    /// The boundary's DERIVED members (`wire_key`, expression source): the
    /// hurl planner folds each over the contract's own create body and
    /// asserts the computed value — the derived member provably COMPUTES in
    /// the read path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub derived: Vec<ProjectionDerived>,
}

/// The lowering facts of one decision evaluation (issue #980).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EvaluatePlan {
    /// The returned DTO boundary's generated module stem.
    pub module: String,
    /// The returned DTO boundary name.
    pub dto: String,
    /// The DTO's member names: decision outputs may bind them as well as
    /// the entity's fields.
    pub members: Vec<String>,
    /// Each member's wire key (the project DTO casing), in member order:
    /// the returned DTO is built from exactly these keys.
    pub wire_keys: Vec<String>,
}

/// The lowering facts of one checked-SQL read (issue #977).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SqlReadPlan {
    /// The repository the op delegates to (`EmploymentRepository`).
    pub repository: String,
    /// The repository operation as authored (`historyFor`).
    pub operation: String,
    /// The generated finder / query-plane method (`history_for`).
    pub finder: String,
    /// The finder's parameters, in declaration order.
    pub params: Vec<SqlReadParam>,
    /// `true` for a `Dto[]` return (a `Vec`), `false` for a single row
    /// (`Option` — an absent row answers 404).
    pub returns_many: bool,
    /// The returned DTO boundary's generated module stem.
    pub module: String,
    /// The returned DTO boundary name.
    pub dto: String,
}

/// One parameter of a checked-SQL read (issue #977).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SqlReadParam {
    /// The JSON body key: the parameter's authored name.
    pub wire: String,
    /// The snake_cased Rust local / finder argument.
    pub local: String,
    /// The Rust type the finder binds.
    pub rust_type: String,
}

/// One derived member's wire key + expression source (issue #768).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProjectionDerived {
    /// The member's wire key (project dto casing) the JSON assert reads.
    pub wire_key: String,
    /// The authored expression source (`playLength / 60`).
    pub expression: String,
}

/// The closed child-action vocabulary of `children <Root>` operations
/// (phero-ir `ChildRef.action`, validated upstream).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildAction {
    /// Append one element to the root's child collection.
    Add,
    /// Remove one element from it.
    Remove,
    /// Persist one element (insert or replace).
    Save,
}

impl ChildAction {
    /// Map the authored action string; `None` for anything outside the
    /// closed set (the upstream compiler already rejects those).
    #[must_use]
    pub fn from_scope(action: &str) -> Option<Self> {
        match action {
            "add" => Some(Self::Add),
            "remove" => Some(Self::Remove),
            "save" => Some(Self::Save),
            _ => None,
        }
    }

    /// The action's wire spelling (`add`/`remove`/`save`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
            Self::Save => "save",
        }
    }
}

impl ExecutionKind {
    /// Whether the route answers 501 for an unlowered op.
    #[must_use]
    pub fn is_seam(&self) -> bool {
        matches!(self, Self::Seam { .. })
    }

    /// The machine transition this lowering applies, if any — the hurl and
    /// e2e planners simulate the machine off it (a bodied op that leaves the
    /// state field alone carries the same shape as the `save`/`update` leg).
    #[must_use]
    pub fn transition_state(&self) -> Option<&ServiceOpState> {
        match self {
            Self::Update { state } => state.as_ref(),
            Self::Body { plan } => plan.state.as_ref(),
            Self::Delete
            | Self::Read
            | Self::Create { .. }
            | Self::Composite { .. }
            | Self::ProjectionRead { .. }
            | Self::SqlRead { .. }
            | Self::Evaluate { .. }
            | Self::ChildOp { .. }
            | Self::ContainedAdd { .. }
            | Self::Manual { .. }
            | Self::Seam { .. } => None,
        }
    }

    /// The modeled-boundary payload an aggregate child operation binds
    /// (issue #767), when it declares one.
    #[must_use]
    pub fn child_payload(&self) -> Option<&BoundaryPayloadPlan> {
        match self {
            Self::ChildOp { payload, .. } => payload.as_ref(),
            _ => None,
        }
    }

    /// The parent-state guard of an aggregate child operation (issue
    /// #1107), when its `when` reads the root.
    #[must_use]
    pub fn child_root_guard(&self) -> Option<&RootGuard> {
        match self {
            Self::ChildOp { root_guard, .. } | Self::ContainedAdd { root_guard, .. } => {
                root_guard.as_deref()
            }
            _ => None,
        }
    }

    /// The child action this lowering drives, when it is an aggregate child
    /// operation (issue #661).
    #[must_use]
    pub fn child_action(&self) -> Option<ChildAction> {
        match self {
            Self::ChildOp { action, .. } => Some(*action),
            _ => None,
        }
    }
}

/// The handler-template names a pre-rendered execution block splices
/// (issue #778).
///
/// The `delete` arm addresses the entity's command slot and spells its
/// error prose with the very names the handler template's own context
/// carries (`domain`, `module_name`, `param_name`, `entity_name`, the
/// domain-types crate), and the `update` arm additionally branches on the
/// handler's `role == "child"` (the parent-scoped reload) and
/// `is_auditable` (the query plane's `include_deleted` argument). Those
/// judgements are made where the routes are built, so
/// [`ServiceOpRoute::execution_block`] bakes them in. They are
/// generation-time render facts, not model facts: the whole struct is
/// `#[serde(skip)]` on the route, so it never reaches the template context
/// (the template holds its own bindings of the same names).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ExecutionRenderFacts {
    /// The route's domain key (`payroll`) — the AppState slot prefix and the
    /// `{Domain}Error` type.
    pub domain: String,
    /// The bound entity's Rust type name (`PayRunType`) — the prose.
    pub entity_name: String,
    /// The bound entity's module stem (its `pg_table_name`).
    pub entity_table: String,
    /// The handler's path-parameter binding (`pay_run_id`).
    pub id_param: String,
    /// The generated domain-types crate (`domain_types`).
    pub domain_types_crate: String,
    /// `true` when the handler route is nested under a parent — the
    /// template's `role == "child"`, whose reload is the parent-scoped
    /// `find_by_id_scoped(id, parent_id)`.
    pub nested_child: bool,
    /// `true` when the entity's query/command planes take the
    /// `include_deleted` argument — the template's `is_auditable`.
    pub auditable: bool,
    /// `true` when the entity's `list_filtered` query carries the issue
    /// #306 `sort: Option<(String, bool)>` argument — the template's
    /// `ux_sort_fields` (non-empty sortable-column list). Resolved with the
    /// SAME `resolve_ux_sort_plan` the query and handler planes use, so the
    /// collection projection read's `list_filtered` call keeps the arity the
    /// query plane emitted.
    pub ux_sort_fields: bool,
    /// `true` when independent reads may go out together (issue #1086): the
    /// cornucopia plane with `db_pipelining` on. A decision op's read models
    /// then load in one round trip.
    pub pipelined_reads: bool,
    /// The command plane emits `update_returning` (issue #1091): the write
    /// and the read-back are one statement-function call.
    pub update_returning: bool,
    /// The command plane emits `create_returning` (issue #1091).
    pub create_returning: bool,
    /// The entity is versioned: `update_returning` takes the
    /// `expected_version` slot (actions pass `None`).
    pub optimistic_lock: bool,
}

/// How an API-key session fares at a route's actor-policy gate (issue
/// #635). The hurl contract (whose requests carry `{{api_key}}`) pins its
/// action legs by it — the three-verdict rule, never a guessed status.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyGate {
    /// `api_key_mode = "bypass"`, or the op declares no capability: the
    /// key passes the capability gate (the op-level `when` still applies).
    #[default]
    Unaffected,
    /// Agent mode: the key arm holds one of the op's capabilities
    /// unconditionally.
    Admitted,
    /// Agent mode: the key arm provably denies — no agent-admitting grant
    /// holds a capability, or a `never_both` conflict binds the arm.
    Denied { reason: String },
    /// Agent mode: the key arm holds the capability only through grant
    /// `when` conditions — the fresh-fixture verdict is undecidable.
    Conditional,
}

impl ApiKeyGate {
    pub fn is_unaffected(&self) -> bool {
        matches!(self, Self::Unaffected)
    }
}

/// One service operation lowered to a route on one entity.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ServiceOpRoute {
    /// The owning service name.
    pub service: String,
    /// Operation name as authored.
    pub op_name: String,
    /// Route path segment and handler-fn suffix (`to_snake_case(op_name)`).
    pub snake: String,
    /// Handler fn name (`service_op_{snake}`).
    pub fn_name: String,
    /// Actor capability names guarding the op, as authored. Empty = ungated.
    pub capabilities: Vec<String>,
    /// Pre-rendered authorization fn (the whole item, doc comment
    /// included). `None` = ungated: no capabilities, or no actor policy in
    /// the graph.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorize_fn: Option<String>,
    /// The executable lowering (delete / read / update / 501 seam).
    pub execution: ExecutionKind,
    /// `true` when the bound entity's query plane carries `find_by_id`
    /// (the #449 invariant: the design surface exposes `read`). When
    /// `false` — a capability bound to a non-root entity — the route
    /// renders without the record load, and the authorize fn (if any)
    /// takes no response parameter: capability membership only. The
    /// route body still 501s (no record ⇒ no `read`/`delete` lowering),
    /// so nothing flows past the seam.
    pub record_load: bool,
    /// `true` when neither the authorize gate nor the execution block reads
    /// the loaded record: the exec fn still loads it (the 404 existence
    /// check) but binds it as `_response`. Set by the handler generator
    /// after the execution block is final.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub record_unread: bool,
    /// The gate is `async` and takes `(&AppState, &ApiKeyInfo, &response)`
    /// (issue #663): the op's `when` guard references an injected
    /// repository, and the rendered fn loads the related records before
    /// evaluating. `false` keeps today's synchronous
    /// `(role, &response)` shape — byte-identical flag-off output.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub authorize_async: bool,
    /// The async gate also takes the request's unit of work (issue #1113):
    /// under the workers topology its injected scopes read their related
    /// rows on the request's own transaction.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub authorize_unit: bool,
    /// The pre-rendered caller guard (issue #1113, `[service_ops."S.op"]
    /// forbid_self`): runs after the authorize gate, over the loaded
    /// record. Empty when the op declares none (byte-identical handler).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub self_guard_block: String,
    /// The separation-of-duties gate (issue #968): refuses the caller who
    /// performed the other side of a configured pair on this record, else
    /// records the duty. `None` for a read and for an op no rule names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub separation: Option<super::separation::SeparationGate>,
    /// The op-level `when` guard as TypeScript over the bound record
    /// ([`super::client_guard::RECORD`] placeholder), when the record alone
    /// decides it (issue #1113): the UI hides the action it would refuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_guard: Option<String>,
    /// The caller guard's client copy (issue #1113): a `callerMayAct(…)`
    /// call over the [`super::client_guard::RECORD`] placeholder, when the
    /// subject is a field of the bound record itself. `None` when the op
    /// configures no caller guard, or its subject sits behind a reference
    /// (the page does not hold it; the server decides).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_caller_guard: Option<String>,
    /// How an API-key session fares at this route's authorization gate
    /// (issue #635), decided from the SAME policy surface the authorize fn
    /// renders from. `Unaffected` under `api_key_mode = "bypass"` (and for
    /// capability-free ops) — byte-identical contracts.
    #[serde(default, skip_serializing_if = "ApiKeyGate::is_unaffected")]
    pub api_key: ApiKeyGate,
    /// The op's injected-scope `when` guard, resolved at generation time
    /// (issue #663). `None` for own-record-only guards — the hurl
    /// contract's state planner pins the conservative denial leg when a
    /// guard is present but not provably satisfied by a fresh fixture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injected_guard: Option<InjectedGuard>,
    /// Pre-rendered design-invariant block (DD5, issue #666 slice 4d):
    /// the candidate (loaded record + action patch, machine state move
    /// included) evaluated BEFORE the write. `None` = the entity carries
    /// no enforceable invariants (or the plane is gated off) —
    /// byte-identical arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invariant_block: Option<String>,
    /// The #338 create-eligibility guard block the create-shaped arm splices
    /// after the reload (an ineligible create is compensated and denied with
    /// 403). Whitespace-exact, leading newline included — the same text the
    /// handler's `create_guard_block` context key carries; the handler
    /// generator attaches it AFTER the routes are built (the
    /// `invariant_block` post-pass), so the routes plane leaves it empty and
    /// the wiring re-renders. Empty = no create-eligible rule.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub create_guard_block: String,
    /// The #666 slice-4d CREATE design-invariant block (server-generated
    /// fields exist only post-insert, so the CREATED record is evaluated and
    /// a violation compensates before the 409) — the handler's
    /// `create_invariant_block` key. Attached by the same post-pass as
    /// [`Self::create_guard_block`]; empty = no enforceable invariants.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub create_invariant_block: String,
    /// The op's declared `throws` set (DD7, issue #665), authored error
    /// names. Empty ⇒ the op declares no vocabulary — every consumer
    /// (utoipa documentation, hurl planning) renders nothing, byte-
    /// identical to the pre-#665 shape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub throws: Vec<String>,
    /// The declared statuses the action path documents (issue #665): the
    /// op's `throws` resolved through the shared error derivation, MINUS
    /// the statuses the surface's own base set already documents (404 for
    /// a record load, 409 for a machine-bound update, 422 for a child
    /// payload, 501 for a seam). A `Body` execution documents its raises
    /// through the #662 plan instead, so this stays empty there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raise_responses: Vec<crate::ddd::body_lower::BodyRaiseResponse>,
    /// The handler-template names this route's execution block renders with
    /// (issue #778). Generation-time only: [`Self::execution_block`] bakes
    /// them in, so they stay out of the serialized template context.
    #[serde(skip)]
    pub render_facts: ExecutionRenderFacts,
    /// Pre-rendered execution body for the handler template (issue #778).
    /// Empty until the per-kind lowering fills it; the template renders it
    /// verbatim once wired.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub execution_block: String,
    /// The handler's outgoing-event argument (`&[Enum::Variant, …]`) for a
    /// publishing op (issue #820 slice b). Generation-time only — the
    /// pre-rendered `execution_block` consumes it; never serialized.
    #[serde(skip)]
    pub publish_arg: Option<String>,
    /// The op's `invokes` decision services (issue #671), resolved against
    /// the stored `.dmn` models and the bound entity's fields. Generation-
    /// time only: the update arm's [`Self::execution_block`] splices them.
    /// Empty = the op invokes nothing (byte-identical arm).
    #[serde(skip)]
    pub decision_calls: Vec<crate::ddd::decisions::DecisionCall>,
    /// The record and the op's checked-SQL read models in one gather
    /// function call (issue #1091 Phase 3). `None` = the expanded loads.
    #[serde(default)]
    pub gather: Option<crate::db::statement_fns_gather::GatherPlan>,
    /// The op is a step of some composite operation (issue #1104): the
    /// handler also emits its non-committing `_exec_in` callable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub composite_step: bool,
    /// The pre-rendered body of the step's `_exec_in` callable (issue #1104):
    /// the create arm ending in the record, not the 201 envelope. Empty for
    /// an op that is no composite step.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub exec_in_block: String,
    /// The pre-rendered body of the operation's `{fn}_in` callable (issue
    /// #1115): the same lowering on a CALLER's unit of work, answering the
    /// record. Set only in a domain holding a hand-written body, for an op
    /// that answers its entity's record.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub in_block: String,
    /// The pre-rendered callables a background operation's job runner uses
    /// (issue #1115): `{fn}_job` and `{fn}_failed`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub job_fns: String,
    /// The operation also runs on many records of a CALLER's unit of work in
    /// a number of statements that does not grow with them (`service_ops_{op}_in`):
    /// an update of an entity with decision ops, in a domain holding a
    /// hand-written body.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_in: bool,
    /// The pre-rendered per-record part of `service_ops_{op}_in`: everything of the
    /// update arm between the load and the write.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub decide_block: String,
    /// What the OpenAPI document says about the operation. Filled with
    /// [`Self::execution_block`].
    #[serde(default)]
    pub doc: super::doc::OperationDoc,
}

/// The compact injected-scope guard facts the hurl contract's planner
/// needs (issue #663) — a THREE-VERDICT model, never a guess, because a
/// mis-pinned contract leg fails the suite as hard in EITHER direction
/// (a guessed 403 that comes back 200 is a false positive, not a safe
/// fallback):
///
/// - [`FreshFixtureGuard::Satisfied`] — every scope's FK is REQUIRED and
///   every injected comparison targets its machine field with a value the
///   machine's initial state decides, and every decided comparison PASSES
///   on a fresh row → the guard provably holds; the contract keeps the
///   normal legs.
/// - [`FreshFixtureGuard::Denied`] — provable denial: some scope's FK is
///   OPTIONAL (the create body omits nullable props, so the fresh row's FK
///   is NULL and the rendered gate denies BEFORE evaluating), or some
///   machine-decided comparison FAILS on the fresh row → pin 403.
/// - [`FreshFixtureGuard::Unverifiable`] — any comparison the collector
///   does not fully understand (negation, `||` composition, non-machine
///   fields, non-name/date literals, field-to-field) or an unparseable
///   condition → the contract OMITS the leg with the documented header
///   (the `Body { may_refuse }` precedent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreshFixtureGuard {
    Satisfied,
    Denied,
    Unverifiable,
}

/// The compact guard facts a route carries for the hurl contract's
/// planner (issue #663).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InjectedGuard {
    /// The guard's condition source, verbatim — the comment the emitted
    /// contract pins.
    pub condition: String,
    /// The fresh-fixture verdict (see [`FreshFixtureGuard`]).
    pub fresh_fixture: FreshFixtureGuard,
}

// ── Field knowledge ────────────────────────────────────────────────────

/// How a record field compares in the Rust lowering (the `when` guards and,
/// since issue #662, the statement-body expressions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    String,
    Bool,
    Integer,
    Float,
    Date,
    Codelist,
    Unsupported,
}

/// One entity property as the Rust lowering sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldInfo {
    pub(crate) rust_name: String,
    pub(crate) kind: FieldKind,
    pub(crate) optional: bool,
    /// The Rust type of the value the record's JSON holds, for a scalar the
    /// OpenAPI document can state.
    pub(crate) scalar_type: Option<String>,
}

/// See [`FieldInfo::scalar_type`].
fn scalar_type(prop: &PropertyNode) -> Option<String> {
    if prop.is_array {
        return None;
    }
    if prop.effective_kind()
        == Some(codegraph_type_contracts::RefClassificationKind::EntityReference)
    {
        return Some("uuid::Uuid".to_string());
    }
    let ty = prop.rust_field_type();
    matches!(
        ty.as_str(),
        "String"
            | "bool"
            | "i16"
            | "i32"
            | "i64"
            | "f32"
            | "f64"
            | "uuid::Uuid"
            | "chrono::NaiveDate"
            | "chrono::DateTime<chrono::Utc>"
            | "rust_decimal::Decimal"
    )
    .then(|| ty.clone())
}

fn field_kind_for(prop: &PropertyNode) -> FieldKind {
    if prop.is_array {
        return FieldKind::Unsupported;
    }
    if matches!(
        prop.effective_kind(),
        Some(codegraph_type_contracts::RefClassificationKind::CodelistReference)
            | Some(codegraph_type_contracts::RefClassificationKind::CodelistCheck)
    ) {
        return FieldKind::Codelist;
    }
    match prop.rust_field_type().as_str() {
        "String" => FieldKind::String,
        "bool" => FieldKind::Bool,
        "chrono::NaiveDate" => FieldKind::Date,
        other => {
            let (numeric, integer) = numeric_class(other);
            if integer {
                FieldKind::Integer
            } else if numeric {
                FieldKind::Float
            } else {
                FieldKind::Unsupported
            }
        }
    }
}

/// `(numeric, integer)` — the `rules.rs` classification, minus the
/// collection unwrap (arrays are refused above).
fn numeric_class(rust_field_type: &str) -> (bool, bool) {
    let integer = matches!(
        rust_field_type,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "isize"
    );
    let numeric = integer || matches!(rust_field_type, "f32" | "f64");
    (numeric, integer)
}

pub(crate) fn fields_for(props: &[PropertyNode]) -> HashMap<String, FieldInfo> {
    let mut fields = HashMap::new();
    for p in props {
        let info = FieldInfo {
            rust_name: p.rust_field_name().clone(),
            kind: field_kind_for(p),
            optional: p.is_nullable,
            scalar_type: scalar_type(p),
        };
        fields.insert(p.name.clone(), info);
        // The authored name may be camelCase; the DTO field is snake_case.
        let snake = to_snake_case(&p.name);
        fields.entry(snake).or_insert_with(|| FieldInfo {
            rust_name: p.rust_field_name().clone(),
            kind: field_kind_for(p),
            optional: p.is_nullable,
            scalar_type: scalar_type(p),
        });
    }
    fields
}
