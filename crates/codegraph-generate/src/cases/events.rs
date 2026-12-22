//! Case lifecycle + events (issue #876, epic #872 C4): a case reacts to the
//! domain instead of polling it, and publishes what it achieves.
//!
//! Three planes, planned here and rendered into `src/cases/events.rs`
//! (`templates/cases/events.tera`):
//!
//! - **Aggregate triggers.** Every aggregate a case-file item holds BY
//!   IDENTITY (`CaseFileDesignNode::by_identity`, CM2) gets a hook in its
//!   command plane's `update` (the shared update body — the CRUD `PUT` and
//!   every machine-transition service op route through it): inside the
//!   business transaction, after the write and before commit, the
//!   aggregate's identity, tenant and version (`updated_at`) — never a
//!   payload — are enqueued on the internal `case_runtime_events` pgmq queue
//!   (the transactional outbox — a rolled-back write leaves no message). The
//!   consumer re-reads the record under the message tenant's session, finds
//!   the ACTIVE instances whose case-file item holds that id (the
//!   `case_file_item` projection), and applies `CaseFileUpdate` with the
//!   record's stored features under their model names (`resolve_field`). A
//!   state-observed machine transition is ALREADY lowered by the reference
//!   lowering to a case-file `update` on-part plus the FEEL state test
//!   (pherolang#452), so the update IS the transition.
//! - **Emissions.** Case and milestone `emits` (CM4, the EV3 outbox
//!   contract) publish inside `PgCaseRepository::save`'s transaction: the
//!   history the save appends is scanned for `PlanItemOccurred` (a
//!   milestone) and `CaseCompleted` (the case), and each declared event is
//!   `pgmq.send`-ed to every pgmq queue of the `.evt` channels that publish
//!   it — or to the case plane's own [`CASE_EMISSIONS_QUEUE`] when no
//!   ingested channel declares the event.
//! - **Idempotency + ordering.** The delivery's ledger row
//!   `(msg_id, case_runtime_events:<instance>)` (`platform.event_consumption`)
//!   and the item's version marker (`platform.case_file_version`) are
//!   written INSIDE the save that applies the update, so a delivery is
//!   consumed exactly when its update commits and an older version never
//!   overwrites a newer one; an unchanged value is skipped. A message that
//!   spends its attempt budget, or can never succeed, moves to
//!   [`CASE_EVENTS_DLQ`].
//! - **Schema**: its own migration, [`CASE_EVENTS_MIGRATION_FILE`] — it
//!   RAISEs, by name, when pgmq is missing.
//!
//! External triggers (pherolang#452): a bare `.evt` event on-part, a
//! machine transition the case file cannot observe and a domain event an
//! operation emits lower upstream to host-raised `User` listeners
//! (`phero_backend_cmmn::external_listeners`, mirrored as
//! `CaseNode.listeners`). The in-host runtime raises the DOMAIN-EVENT and
//! MACHINE-TRANSITION listeners ([`PlannedListener`]): the emitting
//! operation's handler (a domain event, once the operation succeeded) or the
//! aggregate's update transaction (a transition, when its machine field
//! moved) sends a signal on [`CASE_EVENTS_QUEUE`], and the consumer raises
//! the listener (`CaseAction::UserEvent`) on every ACTIVE instance holding
//! the aggregate. A bare `.evt` event listener — and every listener under
//! the workers topology — is a NAMED refusal ([`plan_listeners`]).

use codegraph_config::DomainConfig;
use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{CaseListenerTriggerNode, CaseNode, CaseOnPartNode};
use serde::Serialize;

use crate::ddd::service_ops::{BodyRenderContext, routes_for_entity};

/// The internal queue the aggregate triggers enqueue on.
pub const CASE_EVENTS_QUEUE: &str = "case_runtime_events";

/// The dead-letter queue of [`CASE_EVENTS_QUEUE`]: a message whose attempt
/// budget is spent (or that can never succeed) moves here with its failure
/// metadata (the #611 pattern).
pub const CASE_EVENTS_DLQ: &str = "case_runtime_events_dlq";

/// The case events migration (issue #876), after the case runtime band.
/// `024000_case_runtime.sql` stays byte-stable: an app that already applied
/// it must not hit the boot runner's checksum-drift error.
pub const CASE_EVENTS_MIGRATION_FILE: &str = "024100_case_events.sql";

/// The case events migration template.
pub const CASE_EVENTS_MIGRATION_TEMPLATE: &str = "cases/events_migration.tera";

/// The case plane's own emission queue: the destination of a case or
/// milestone `emits` whose event no ingested `.evt` channel publishes.
pub const CASE_EMISSIONS_QUEUE: &str = "case_emissions";

/// The events template.
pub const EVENTS_TEMPLATE: &str = "cases/events.tera";

/// One `(case, case-file item)` pair holding an aggregate by identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TriggerItem {
    /// The case name.
    pub case: String,
    /// The case-file item name (its definition id).
    pub item: String,
}

/// An aggregate whose saves the case plane observes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AggregateTrigger {
    /// The aggregate's schema title (the message's `aggregate` key).
    pub aggregate: String,
    /// The aggregate's domain.
    pub domain: String,
    /// The Postgres schema of its table (the domain key, #702).
    pub schema: String,
    /// Its table.
    pub table: String,
    /// `(column, model feature)` for every stored scalar feature: the row
    /// the consumer re-reads is projected back onto the case-file model's
    /// feature names through the DTO plane's own `resolve_field`.
    pub features: Vec<(String, String)>,
    /// Every case-file item holding it by identity, case then declaration
    /// order.
    pub items: Vec<TriggerItem>,
    /// The live predicate over the re-read row (`t."col" …`, the entity's
    /// soft-delete marker — synthetic `deleted_at` or a `.ddd` lifecycle
    /// marker, issue #1064); `None` when the aggregate deletes hard.
    pub live: Option<String>,
}

/// A case started by its aggregate's creation (issue #910, pherolang#463
/// `start on <item>.create;`): the aggregate's create transaction enqueues
/// a start message and the consumer starts one instance as the System
/// principal, seeding `item` with the re-read row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaseStartTrigger {
    /// The case name.
    pub case: String,
    /// The case-file item the started instance holds the aggregate under.
    pub item: String,
    /// The aggregate's schema title.
    pub aggregate: String,
}

/// The case's `start on <item>.create` item (issue #910): `Ok(None)` for a
/// case with no start trigger, `Err` naming a start the host does not
/// lower (a machine transition or a domain event — v1 starts on the
/// aggregate's creation only).
pub fn create_start_item(case: &CaseNode) -> Result<Option<String>, String> {
    if case.case_def_json.is_empty() {
        return Ok(None);
    }
    let Ok(def) = serde_json::from_str::<serde_json::Value>(&case.case_def_json) else {
        return Ok(None);
    };
    let Some(start) = def.get("start").filter(|start| !start.is_null()) else {
        return Ok(None);
    };
    let start: phero_ir::cmmn::CaseStart = serde_json::from_value(start.clone())
        .map_err(|error| format!("case `{}`: unreadable start trigger: {error}", case.name))?;
    match &start.on {
        phero_ir::cmmn::OnPart::CaseFile {
            item,
            transition: phero_ir::cmmn::CaseFileTransition::Create,
        } => Ok(Some(item.clone())),
        other => Err(format!(
            "case `{}` starts on `{}` {other:?}: the host starts a case on its aggregate's \
             creation only (`start on {}.create`) — no start is generated",
            case.name, start.item, start.item
        )),
    }
}

/// One declared case or milestone emission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaseEmission {
    /// The case name.
    pub case: String,
    /// The emitting milestone; `None` = the case's own outcome (published
    /// when the case completes).
    pub milestone: Option<String>,
    /// The event name.
    pub event: String,
    /// The event's pinned version, when an ingested `.evt` declares it.
    pub version: Option<String>,
    /// `(channel, queue)`: every pgmq queue the event publishes to. The
    /// channel is `None` for the [`CASE_EMISSIONS_QUEUE`] fallback.
    pub queues: Vec<(Option<String>, String)>,
}

/// A host-raised listener the in-host runtime raises (pherolang#452).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedListener {
    /// The case name.
    pub case: String,
    /// The listener's plan-item id (upstream's, never recomputed).
    pub listener: String,
    /// The case-file item holding the aggregate the signal names.
    pub item: String,
    /// The aggregate's schema title (an observed [`AggregateTrigger`]).
    pub aggregate: String,
    /// What raises it.
    pub signal: ListenerSignal,
}

/// The signal a [`PlannedListener`] waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ListenerSignal {
    /// A domain event one of `operations` (`<Service>.<operation>`) emits
    /// on the aggregate — sent by the operation's handler once it
    /// succeeded.
    DomainEvent {
        /// The domain event.
        event: String,
        /// The emitting operations.
        operations: Vec<String>,
    },
    /// A machine transition of the aggregate the case file cannot observe
    /// — sent by the aggregate's update transaction when its machine field
    /// moved from one of `from` to `to`.
    Transition {
        /// The machine's state feature (the model name).
        field: String,
        /// The transition's source states (the on-part's `from`; empty =
        /// any).
        from: Vec<String>,
        /// The transition's target state.
        to: String,
    },
}

/// The whole events plan of the graph's cases.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaseEventPlan {
    /// The observed aggregates, in first-reference order.
    pub triggers: Vec<AggregateTrigger>,
    /// The declared emissions, case then declaration order.
    pub emissions: Vec<CaseEmission>,
    /// The cases started by an aggregate's creation (issue #910).
    pub starts: Vec<CaseStartTrigger>,
    /// The host-raised listeners the in-host runtime raises (pherolang#452).
    pub listeners: Vec<PlannedListener>,
    /// Named refusals (a non-empty list fails the run before any tree).
    pub refusals: Vec<String>,
    /// Advisory findings (printed, never fatal).
    pub warnings: Vec<String>,
}

impl CaseEventPlan {
    /// The trigger of one aggregate, when a case holds it by identity.
    pub fn trigger_for(&self, title: &str) -> Option<&AggregateTrigger> {
        self.triggers
            .iter()
            .find(|trigger| trigger.aggregate == title)
    }
}

/// Plan every aggregate trigger and emission of the graph's cases.
pub async fn plan_case_events(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    body: &BodyRenderContext,
) -> Result<CaseEventPlan, GraphError> {
    let models = db.get_case_models().await?;
    plan_case_events_for(db, config, body, &models).await
}

/// [`plan_case_events`] over explicit case models — the generator passes
/// every deployed definition's cases under their REAL names (issue #881), so
/// the triggers and emissions are the UNION over the versions: an instance
/// pinned to an older definition keeps receiving the aggregate updates its
/// case file holds (deduplicated per (case, item)).
pub async fn plan_case_events_for(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    body: &BodyRenderContext,
    models: &[codegraph_core::types::CaseModelGraph],
) -> Result<CaseEventPlan, GraphError> {
    let mut plan = CaseEventPlan::default();
    if models.iter().all(|model| model.cases.is_empty()) {
        return Ok(plan);
    }
    let type_suffix = config.defaults.type_suffix.clone();
    let evt_models = db.get_evt_models().await?;
    let ddd_models = db.get_ddd_models().await?;
    for model in models {
        for case in &model.cases {
            plan_triggers(db, config, case, &type_suffix, &mut plan).await?;
            plan_listeners(db, config, body, &ddd_models, case, &mut plan).await?;
            plan_start(case, &mut plan);
            plan_emissions(case, &evt_models, &mut plan);
        }
    }
    Ok(plan)
}

/// The case's create start (issue #910): its item must be an observed
/// by-identity case-file item (the upstream rule), so the aggregate is the
/// one `plan_triggers` resolved for it.
fn plan_start(case: &CaseNode, plan: &mut CaseEventPlan) {
    let item = match create_start_item(case) {
        Ok(Some(item)) => item,
        Ok(None) => return,
        Err(warning) => {
            plan.warnings.push(warning);
            return;
        }
    };
    let Some(aggregate) = plan
        .triggers
        .iter()
        .find(|trigger| {
            trigger
                .items
                .iter()
                .any(|held| held.case == case.name && held.item == item)
        })
        .map(|trigger| trigger.aggregate.clone())
    else {
        plan.warnings.push(format!(
            "case `{}` starts on `{item}.create`, but `{item}` holds no generated entity by \
             identity — no start is generated",
            case.name
        ));
        return;
    };
    let start = CaseStartTrigger {
        case: case.name.clone(),
        item,
        aggregate,
    };
    if !plan.starts.contains(&start) {
        plan.starts.push(start);
    }
}

/// The named refusals of [`plan_case_events`] (the
/// `ValidationPass::check_case_events` source).
pub async fn case_event_refusals(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    body: &BodyRenderContext,
) -> Result<Vec<String>, GraphError> {
    Ok(plan_case_events(db, config, body).await?.refusals)
}

/// The aggregate trigger of `title`, when a case holds it by identity
/// (the command generator's per-entity read).
pub async fn trigger_for_entity(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    title: &str,
) -> Result<Option<AggregateTrigger>, GraphError> {
    let models = db.get_case_models().await?;
    if models.iter().all(|model| model.cases.is_empty()) {
        return Ok(None);
    }
    let mut plan = CaseEventPlan::default();
    for model in &models {
        for case in &model.cases {
            plan_triggers(db, config, case, &config.defaults.type_suffix, &mut plan).await?;
        }
    }
    Ok(plan.trigger_for(title).cloned())
}

/// Whether `title`'s creation starts a case (issue #910) — the command
/// generator's per-entity read for the create transaction's start message.
pub async fn starts_on_create(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    title: &str,
) -> Result<bool, GraphError> {
    let models = db.get_case_models().await?;
    if models.iter().all(|model| model.cases.is_empty()) {
        return Ok(false);
    }
    let mut plan = CaseEventPlan::default();
    for model in &models {
        for case in &model.cases {
            plan_triggers(db, config, case, &config.defaults.type_suffix, &mut plan).await?;
            plan_start(case, &mut plan);
        }
    }
    Ok(plan.starts.iter().any(|start| start.aggregate == title))
}

/// The host-raised listeners the reference lowering generated for the
/// case's external triggers (pherolang#452), read from the mirrored wiring
/// table (`CaseNode.listeners` — upstream's ids, never recomputed). The
/// in-host runtime raises a DOMAIN-EVENT listener (every emitting operation
/// must route on the aggregate the listener's case-file item holds,
/// addressed by its record id — the signal names it) and a
/// MACHINE-TRANSITION listener (its machine field must be a stored column of
/// that aggregate). A bare `.evt` event listener — and every listener under
/// the workers topology (the Workflows edge does not raise them yet) — is a
/// named refusal: the case would otherwise wait forever on a signal nothing
/// sends. A case whose graph carries external on-parts but no table predates
/// the mirror.
async fn plan_listeners(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    body: &BodyRenderContext,
    ddd_models: &[codegraph_core::types::DddModelGraph],
    case: &CaseNode,
    plan: &mut CaseEventPlan,
) -> Result<(), GraphError> {
    for refusal in listener_refusals(case, body.workers_topology) {
        plan.refusals.push(refusal);
    }
    if body.workers_topology {
        return Ok(());
    }
    for listener in &case.listeners {
        let refuse = |why: &str| listener_refusal(case, listener, why);
        let item = match &listener.trigger {
            CaseListenerTriggerNode::DomainEvent { item, .. }
            | CaseListenerTriggerNode::Transition { item, .. } => item,
            // Refused by `listener_refusals`.
            CaseListenerTriggerNode::Event { .. } => continue,
        };
        let Some(trigger) = plan.triggers.iter().find(|trigger| {
            trigger
                .items
                .iter()
                .any(|held| held.case == case.name && &held.item == item)
        }) else {
            plan.refusals.push(refuse(&format!(
                "whose case-file item `{item}` holds no generated entity by identity — the \
                 runtime cannot find the instances to raise it on"
            )));
            continue;
        };
        let aggregate = trigger.aggregate.clone();
        let signal = match &listener.trigger {
            CaseListenerTriggerNode::DomainEvent {
                event, operations, ..
            } => {
                let mut reasons = Vec::new();
                for operation in operations {
                    if let Err(reason) =
                        signalling_route(db, config, body, ddd_models, operation, &aggregate)
                            .await?
                    {
                        reasons.push(reason);
                    }
                }
                if !reasons.is_empty() {
                    plan.refusals
                        .push(refuse(&format!("cannot be raised: {}", reasons.join("; "))));
                    continue;
                }
                ListenerSignal::DomainEvent {
                    event: event.clone(),
                    operations: operations.clone(),
                }
            }
            CaseListenerTriggerNode::Transition {
                trigger: name,
                machine,
                to,
                ..
            } => {
                if !trigger
                    .features
                    .iter()
                    .any(|(_, feature)| feature == machine)
                {
                    plan.refusals.push(refuse(&format!(
                        "watches the machine field `{machine}`, which is not a stored column of \
                         `{aggregate}`"
                    )));
                    continue;
                }
                let from = transition_sources(case, item, name);
                if let Some(other) = shared_edge(ddd_models, &aggregate, machine, name, &from, to) {
                    plan.refusals.push(refuse(&format!(
                        "cannot be raised: the machine's `{other}` trigger moves `{machine}` \
                         along the same edge, and a state change alone cannot tell the two \
                         apart"
                    )));
                    continue;
                }
                ListenerSignal::Transition {
                    field: machine.clone(),
                    from,
                    to: to.clone(),
                }
            }
            CaseListenerTriggerNode::Event { .. } => continue,
        };
        let planned = PlannedListener {
            case: case.name.clone(),
            listener: listener.listener.clone(),
            item: item.clone(),
            aggregate,
            signal,
        };
        if !plan.listeners.contains(&planned) {
            plan.listeners.push(planned);
        }
    }
    Ok(())
}

/// The source states of the case's `<item>.<trigger>` transition on-parts
/// (union, declaration order) — the listener raises only on a move out of
/// one of them.
fn transition_sources(case: &CaseNode, item: &str, trigger: &str) -> Vec<String> {
    let mut sources: Vec<String> = Vec::new();
    for part in case
        .plan_items
        .iter()
        .flat_map(|plan_item| plan_item.entry.iter().chain(&plan_item.exit))
        .flat_map(|criterion| &criterion.on_parts)
    {
        if let CaseOnPartNode::Transition {
            item: watched,
            trigger: name,
            from,
            ..
        } = part
            && watched == item
            && name == trigger
        {
            for state in from {
                if !sources.contains(state) {
                    sources.push(state.clone());
                }
            }
        }
    }
    sources
}

/// Another trigger of the aggregate's `field` machine whose edge the
/// listener's transition shares (a source in `from` — any when empty — and
/// the same target): the transition signal names states, not triggers.
fn shared_edge(
    ddd_models: &[codegraph_core::types::DddModelGraph],
    aggregate: &str,
    field: &str,
    trigger: &str,
    from: &[String],
    to: &str,
) -> Option<String> {
    ddd_models
        .iter()
        .flat_map(|model| &model.designs)
        .filter(|design| design.resolved_title.as_deref() == Some(aggregate))
        .filter_map(|design| design.machine_json.as_ref())
        .filter(|machine| machine.get("field").and_then(serde_json::Value::as_str) == Some(field))
        .flat_map(|machine| {
            machine
                .get("transitions")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .find_map(|transition| {
            let other = transition
                .get("trigger")
                .and_then(serde_json::Value::as_str)?;
            let source = transition.get("from").and_then(serde_json::Value::as_str)?;
            let target = transition.get("to").and_then(serde_json::Value::as_str)?;
            (other != trigger
                && target == to
                && (from.is_empty() || from.iter().any(|state| state == source)))
            .then(|| other.to_string())
        })
}

/// The graph-free listener refusals — the run path's and doctor's (which
/// holds no entity schemas, so the route checks are run-path-only): a stale
/// graph with external on-parts and no listener table, every listener under
/// the workers topology, and every listener kind the in-host runtime does
/// not raise (a bare `.evt` event).
pub fn listener_refusals(case: &CaseNode, workers_topology: bool) -> Vec<String> {
    let external = !case.subscriptions.is_empty()
        || case
            .plan_items
            .iter()
            .flat_map(|item| item.entry.iter().chain(&item.exit))
            .flat_map(|criterion| &criterion.on_parts)
            .any(|part| {
                matches!(
                    part,
                    CaseOnPartNode::DomainEvent { .. }
                        | CaseOnPartNode::Transition {
                            sole_entry: false,
                            ..
                        }
                )
            });
    if case.listeners.is_empty() {
        if external {
            return vec![format!(
                "case `{}` watches external signals (a `.evt` subscription or a domain event), \
                 but its graph carries no host-raised listener table — the graph predates \
                 graph format 25; re-ingest it",
                case.name
            )];
        }
        return Vec::new();
    }
    case.listeners
        .iter()
        .filter_map(|listener| {
            if workers_topology {
                return Some(listener_refusal(
                    case,
                    listener,
                    "the Cloudflare Workflows case backend does not raise yet",
                ));
            }
            matches!(listener.trigger, CaseListenerTriggerNode::Event { .. }).then(|| {
                listener_refusal(
                    case,
                    listener,
                    "the generated case runtime does not raise yet: the in-host events plane \
                     delivers `.evt` events only to the consumers its subscriptions declare \
                     (it raises domain-event and machine-transition listeners only)",
                )
            })
        })
        .collect()
}

fn listener_refusal(
    case: &CaseNode,
    listener: &codegraph_core::types::CaseListenerNode,
    why: &str,
) -> String {
    format!(
        "case `{}`: listener `{}` stands for {} — a host-raised listener \
         (phero-backend-cmmn `external_listeners`) {why}, so the case would wait on it forever",
        case.name,
        listener.listener,
        describe_trigger(&listener.trigger)
    )
}

/// Whether `operation` (`<Service>.<operation>`) routes on `aggregate`,
/// addressed by its record id — the handler that sends the domain-event
/// signal names the record it acted on.
async fn signalling_route(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    body: &BodyRenderContext,
    ddd_models: &[codegraph_core::types::DddModelGraph],
    operation: &str,
    aggregate: &str,
) -> Result<Result<(), String>, GraphError> {
    use super::executor::{RouteAddressing, find_operation, route_addressing};
    let Some((service, op_name)) = operation.rsplit_once('.') else {
        return Ok(Err(format!("`{operation}` names no service operation")));
    };
    let Some((model, service, op)) = find_operation(ddd_models, service, "", op_name) else {
        return Ok(Err(format!(
            "`{operation}` is not a service operation of the design (a child-scoped \
             operation of the root is a recorded follow-up)"
        )));
    };
    if op.is_protected {
        return Ok(Err(format!(
            "`{operation}` is `protected` — it emits no route"
        )));
    }
    let type_suffix = &config.defaults.type_suffix;
    let Some(title) = crate::ddd::service_ops::bind_entity(model, op, db, type_suffix).await else {
        return Ok(Err(format!("`{operation}` binds no entity")));
    };
    if title != aggregate {
        return Ok(Err(format!(
            "`{operation}` acts on `{title}`, not on `{aggregate}`"
        )));
    }
    let Some(domain) = db
        .get_schema(&title)
        .await?
        .and_then(|schema| schema.domain)
    else {
        return Ok(Err(format!(
            "`{operation}` binds `{title}`, which belongs to no domain"
        )));
    };
    let routes = match routes_for_entity(db, config, &domain, &title, body).await {
        Ok(routes) => routes,
        Err(reason) => return Ok(Err(reason)),
    };
    let Some(route) = routes
        .iter()
        .find(|route| route.service == service.name && route.op_name == op.name)
    else {
        return Ok(Err(format!(
            "`{operation}` emits no action route on `{title}`"
        )));
    };
    Ok(match route_addressing(route) {
        RouteAddressing::Item if route.record_load => Ok(()),
        RouteAddressing::Refused(reason) => Err(format!("`{operation}` {reason}")),
        _ => Err(format!(
            "`{operation}` is not addressed by a `{title}` record id, so its signal could not \
             name the aggregate"
        )),
    })
}

/// `(machine feature, column)` of every machine field of `title` a
/// host-raised transition listener watches (pherolang#452) — the command
/// generator's read: the update transaction captures each before the write
/// and signals a move after it.
pub async fn transition_fields_for(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    title: &str,
) -> Result<Vec<(String, String)>, GraphError> {
    let models = db.get_case_models().await?;
    let mut fields: Vec<(String, String)> = Vec::new();
    for model in &models {
        for case in &model.cases {
            let mut plan = CaseEventPlan::default();
            plan_triggers(db, config, case, &config.defaults.type_suffix, &mut plan).await?;
            for listener in &case.listeners {
                let CaseListenerTriggerNode::Transition { item, machine, .. } = &listener.trigger
                else {
                    continue;
                };
                let Some(trigger) = plan.triggers.iter().find(|trigger| {
                    trigger.aggregate == title
                        && trigger
                            .items
                            .iter()
                            .any(|held| held.case == case.name && &held.item == item)
                }) else {
                    continue;
                };
                if let Some((column, feature)) = trigger
                    .features
                    .iter()
                    .find(|(_, feature)| feature == machine)
                {
                    let pair = (feature.clone(), column.clone());
                    if !fields.contains(&pair) {
                        fields.push(pair);
                    }
                }
            }
        }
    }
    Ok(fields)
}

/// The domain-event signals the handler of `Service.operation` sends
/// after it succeeded: `(event)` per in-host listener whose emitting
/// operations name it (the handler generator's read; the validation pass
/// already refused every listener it cannot raise).
pub async fn signalled_events(
    db: &dyn GraphQuerier,
    service: &str,
    operation: &str,
) -> Result<Vec<String>, GraphError> {
    let key = format!("{service}.{operation}");
    let mut events: Vec<String> = Vec::new();
    for model in db.get_case_models().await? {
        for case in &model.cases {
            for listener in &case.listeners {
                if let CaseListenerTriggerNode::DomainEvent {
                    event, operations, ..
                } = &listener.trigger
                    && operations.contains(&key)
                    && !events.contains(event)
                {
                    events.push(event.clone());
                }
            }
        }
    }
    Ok(events)
}

/// One line naming what a listener watches.
pub fn describe_trigger(trigger: &CaseListenerTriggerNode) -> String {
    match trigger {
        CaseListenerTriggerNode::Event { name } => format!("the `.evt` event `{name}`"),
        CaseListenerTriggerNode::Transition {
            item, trigger, to, ..
        } => format!("the `{item}.{trigger}` machine transition (to `{to}`)"),
        CaseListenerTriggerNode::DomainEvent {
            item,
            event,
            operations,
        } => format!(
            "the domain event `{item}.{event}` (emitted by {})",
            if operations.is_empty() {
                "no operation".to_string()
            } else {
                operations.join(", ")
            }
        ),
    }
}

async fn plan_triggers(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    case: &CaseNode,
    type_suffix: &str,
    plan: &mut CaseEventPlan,
) -> Result<(), GraphError> {
    for file in &case.case_file {
        if !file
            .design
            .as_ref()
            .is_some_and(|design| design.by_identity)
        {
            continue;
        }
        let Some(title) =
            crate::ddd::service_ops::schema_title_for_class(db, &file.type_name, type_suffix).await
        else {
            plan.warnings.push(format!(
                "case `{}` case-file item `{}` holds `{}` by identity, but the class generates no \
                 entity — its saves cannot update the case",
                case.name, file.name, file.type_name
            ));
            continue;
        };
        let Some(schema) = db.get_schema(&title).await? else {
            continue;
        };
        let item = TriggerItem {
            case: case.name.clone(),
            item: file.name.clone(),
        };
        let domain = schema.domain.clone().unwrap_or_default();
        match plan
            .triggers
            .iter_mut()
            .find(|trigger| trigger.aggregate == title)
        {
            Some(trigger) => {
                if !trigger.items.contains(&item) {
                    trigger.items.push(item);
                }
            }
            None => {
                let features = stored_feature_columns(&db.get_properties(&title).await?);
                // Issue #1064: the re-read skips a soft-deleted row by the
                // entity's own marker, through the ONE live predicate.
                let live = crate::lifecycle::EntityLifecycle::resolve(db, config, &domain, &title)
                    .await
                    .map_err(|e| GraphError::Query(e.to_string()))?
                    .soft_delete
                    .map(|marker| marker.sql_live(&format!("t.\"{}\"", marker.column)));
                plan.triggers.push(AggregateTrigger {
                    aggregate: title,
                    schema: domain.clone(),
                    domain,
                    table: schema.pg_table_name().clone(),
                    features,
                    items: vec![item],
                    live,
                })
            }
        }
    }
    Ok(())
}

fn plan_emissions(
    case: &CaseNode,
    evt_models: &[codegraph_core::types::EvtModelGraph],
    plan: &mut CaseEventPlan,
) {
    let declared =
        case.emits
            .iter()
            .map(|event| (None, event))
            .chain(case.plan_items.iter().flat_map(|item| {
                item.emits
                    .iter()
                    .map(move |event| (Some(item.name.clone()), event))
            }));
    for (milestone, event) in declared {
        let mut queues: Vec<(Option<String>, String)> = Vec::new();
        let mut version = None;
        for model in evt_models {
            if let Some(found) = model.events.iter().find(|known| known.name == event.name) {
                version = version.or_else(|| found.version.clone());
            }
            for channel in &model.channels {
                if channel.publishes.iter().any(|name| name == &event.name) {
                    let queue =
                        format!("events_{}", codegraph_naming::to_snake_case(&channel.name));
                    if !queues.iter().any(|(_, known)| known == &queue) {
                        queues.push((Some(channel.name.clone()), queue));
                    }
                }
            }
        }
        if queues.is_empty() {
            plan.warnings.push(format!(
                "case `{}` {} emits `{}`, which no ingested `.evt` channel publishes — it \
                 publishes to the case plane's own `{CASE_EMISSIONS_QUEUE}` queue",
                case.name,
                milestone.as_ref().map_or_else(
                    || "outcome".to_string(),
                    |name| format!("milestone `{name}`")
                ),
                event.name
            ));
            queues.push((None, CASE_EMISSIONS_QUEUE.to_string()));
        }
        let emission = CaseEmission {
            case: case.name.clone(),
            milestone,
            event: event.name.clone(),
            version,
            queues,
        };
        if !plan.emissions.contains(&emission) {
            plan.emissions.push(emission);
        }
    }
}

/// Render the generated `src/cases/events.rs`.
pub fn case_events_module(
    tera: &tera::Tera,
    plan: &CaseEventPlan,
    cloudevents: bool,
) -> Result<String, crate::error::Error> {
    crate::output::render_template(
        tera,
        EVENTS_TEMPLATE,
        &serde_json::json!({
            "triggers": plan
                .triggers
                .iter()
                .map(|trigger| {
                    serde_json::json!({
                        "aggregate": trigger.aggregate,
                        "schema": trigger.schema,
                        "table": trigger.table,
                        "features": trigger
                            .features
                            .iter()
                            .map(|(column, feature)| {
                                serde_json::json!({ "column": column, "feature": feature })
                            })
                            .collect::<Vec<_>>(),
                        "items": trigger.items,
                        "live": trigger.live,
                    })
                })
                .collect::<Vec<_>>(),
            "emissions": plan
                .emissions
                .iter()
                .map(|emission| {
                    serde_json::json!({
                        "case": emission.case,
                        "milestone": emission.milestone,
                        "event": emission.event,
                        "version": emission.version,
                        "queues": emission
                            .queues
                            .iter()
                            .map(|(channel, queue)| {
                                serde_json::json!({ "channel": channel, "queue": queue })
                            })
                            .collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>(),
            "starts": plan.starts,
            "listeners": plan.listeners,
            "cloudevents": cloudevents,
            "events_queue": CASE_EVENTS_QUEUE,
            "dlq": CASE_EVENTS_DLQ,
        }),
    )
}

/// `(column, model feature)` for every stored scalar feature of a class:
/// the column through the DTO plane's `resolve_field` (a scalar `refers`
/// is its `_id` FK column; a `…Code` codelist keeps its column spelling),
/// the feature as the model names it. Collections (junction tables),
/// contained value objects, composite and media wrappers (child tables or
/// collapsed column sets) are not one column and are not copied.
pub fn stored_feature_columns(
    properties: &[codegraph_core::types::PropertyNode],
) -> Vec<(String, String)> {
    use codegraph_type_contracts::RefClassificationKind as Kind;
    properties
        .iter()
        .filter(|prop| !prop.is_array)
        .filter(|prop| {
            !matches!(
                prop.effective_kind(),
                Some(Kind::ValueObject | Kind::CompositeWrapper | Kind::MediaWrapper)
            )
        })
        .map(|prop| {
            (
                codegraph_core::types::resolve_field(prop).column_name,
                prop.name.clone(),
            )
        })
        .collect()
}

/// The case events migration (`024100_case_events.sql`), when the plan
/// observes an aggregate or publishes an emission; `None` otherwise (a case
/// plane without either needs no queue and no pgmq).
pub fn case_events_migration(
    tera: &tera::Tera,
    plan: &CaseEventPlan,
) -> Result<Option<String>, crate::error::Error> {
    if plan.triggers.is_empty() && plan.emissions.is_empty() {
        return Ok(None);
    }
    let mut queues: Vec<&str> = Vec::new();
    for emission in &plan.emissions {
        for (_, queue) in &emission.queues {
            if !queues.contains(&queue.as_str()) {
                queues.push(queue);
            }
        }
    }
    crate::output::render_template(
        tera,
        CASE_EVENTS_MIGRATION_TEMPLATE,
        &serde_json::json!({
            "events_queue": CASE_EVENTS_QUEUE,
            "dlq": CASE_EVENTS_DLQ,
            "has_triggers": !plan.triggers.is_empty(),
            "emission_queues": queues,
        }),
    )
    .map(Some)
}

/// What a wrapped execution block answers ([`wrap_with_signals`]).
pub enum SignalledAnswer<'a> {
    /// The route's HTTP response: only a 2xx signals.
    Response,
    /// An operation's `_in` form (issue #1115), answering the record type
    /// named here.
    Record(&'a str),
}

/// Wrap a service op's pre-rendered execution block so a SUCCEEDED call
/// sends the domain-event signal of every listened event (pherolang#452):
/// the block runs inside an `async` block (its early `return`s and `?`s end
/// the block, not the handler), and the signal is sent only when the
/// answer is a success.
pub fn wrap_with_signals(
    block: &str,
    aggregate: &str,
    id_param: &str,
    operation: &str,
    events: &[String],
    answer: SignalledAnswer<'_>,
) -> String {
    let (answer_type, succeeded) = match answer {
        SignalledAnswer::Response => (
            "axum::response::Response".to_string(),
            "outcome.as_ref().is_ok_and(|response| response.status().is_success())",
        ),
        SignalledAnswer::Record(entity) => (entity.to_string(), "outcome.is_ok()"),
    };
    let literal = |value: &str| value.replace('\\', "\\\\").replace('"', "\\\"");
    let mut out = String::from(
        "    // Host-raised case listeners (pherolang#452): a case listens for this\n\
         \x20   // operation's domain event, so a SUCCEEDED call signals it.\n\
         \x20   let case_signal_state = state.clone();\n\
         \x20   let case_signal_tenant = api_key_info.organization_id;\n",
    );
    out.push_str(&format!("    let case_signal_id = {id_param};\n"));
    out.push_str(&format!(
        "    let outcome: Result<{answer_type}, AppError> = async {{\n"
    ));
    out.push_str(block.trim_end());
    out.push_str("\n    }\n    .await;\n");
    out.push_str(&format!("    if {succeeded} {{\n"));
    // The request's unit of work (issue #1086) commits after this block, so
    // the signal waits for the commit: a consumer re-reading the row must
    // see the write.
    out.push_str("        unit.after_commit(async move {\n");
    for event in events {
        out.push_str(&format!(
            "            crate::cases::events::signal_domain_event(\n\
             \x20               &case_signal_state,\n\
             \x20               \"{}\",\n\
             \x20               case_signal_id,\n\
             \x20               case_signal_tenant,\n\
             \x20               \"{}\",\n\
             \x20               \"{}\",\n\
             \x20           )\n\
             \x20           .await;\n",
            literal(aggregate),
            literal(event),
            literal(operation)
        ));
    }
    out.push_str("        });\n    }\n    outcome");
    out
}

/// The pre-rendered pre-write capture of a watched machine field (SeaORM,
/// pherolang#452): inside the update transaction, BEFORE the write, the
/// field's current value — the transition signal's `from`.
pub fn render_transition_capture(aggregate: &str, fields: &[(String, String)]) -> String {
    let literal = |value: &str| value.replace('\\', "\\\\").replace('"', "\\\"");
    let mut out = String::from(
        "        // Host-raised transition listeners (pherolang#452): the watched\n\
         \x20       // machine field(s) BEFORE the write — a transition signal names its\n\
         \x20       // source state.\n",
    );
    for (index, (feature, _)) in fields.iter().enumerate() {
        out.push_str(&format!(
            "        let case_transition_from_{index}: Option<String> = sea_orm::ConnectionTrait::query_one_raw(\n\
             \x20           &tx,\n\
             \x20           sea_orm::Statement::from_string(\n\
             \x20               sea_orm::DatabaseBackend::Postgres,\n\
             \x20               crate::cases::events::machine_state_sql(\"{}\", \"{}\", id),\n\
             \x20           ),\n\
             \x20       )\n\
             \x20       .await?\n\
             \x20       .and_then(|row| row.try_get::<Option<String>>(\"\", \"value\").ok().flatten());\n",
            literal(aggregate),
            literal(feature)
        ));
    }
    out
}

/// The pre-rendered post-write transition signal (SeaORM, pherolang#452):
/// inside the update transaction, AFTER the write, a signal for each watched
/// machine field whose value moved — sent by the statement itself, so an
/// unchanged field sends nothing.
pub fn render_transition_signal(aggregate: &str, fields: &[(String, String)]) -> String {
    let literal = |value: &str| value.replace('\\', "\\\\").replace('"', "\\\"");
    let mut out = String::new();
    for (index, (feature, _)) in fields.iter().enumerate() {
        out.push_str(&format!(
            "        // Host-raised transition listener (pherolang#452): signal a move of\n\
             \x20       // `{feature}` — in THIS transaction (the outbox).\n\
             \x20       sea_orm::ConnectionTrait::execute_raw(\n\
             \x20           &tx,\n\
             \x20           sea_orm::Statement::from_string(\n\
             \x20               sea_orm::DatabaseBackend::Postgres,\n\
             \x20               crate::cases::events::aggregate_transition_sql(\n\
             \x20                   \"{}\",\n\
             \x20                   \"{}\",\n\
             \x20                   id,\n\
             \x20                   organization_id,\n\
             \x20                   case_transition_from_{index}.as_deref(),\n\
             \x20               ),\n\
             \x20           ),\n\
             \x20       )\n\
             \x20       .await?;\n",
            literal(aggregate),
            literal(feature)
        ));
    }
    out
}

/// The pre-rendered command-plane trigger block (SeaORM): inside the update
/// transaction, after the write and every `after_update_tx` hook, before
/// the producer publish and the commit. The message carries only the
/// aggregate's identity, tenant and version — the consumer re-reads the
/// record under the tenant's session, never trusting a payload.
pub fn render_trigger_block(aggregate: &str) -> String {
    let literal = aggregate.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "        // Case aggregate trigger (issue #876): a case-file item holds this\n\
         \x20       // aggregate by identity, so the save is enqueued — in THIS\n\
         \x20       // transaction (the outbox) — for the case plane's consumer, which\n\
         \x20       // re-reads the record and applies it as a case-file update.\n\
         \x20       sea_orm::ConnectionTrait::execute_raw(\n\
         \x20           &tx,\n\
         \x20           sea_orm::Statement::from_string(\n\
         \x20               sea_orm::DatabaseBackend::Postgres,\n\
         \x20               crate::cases::events::aggregate_change_sql(\"{literal}\", id, organization_id),\n\
         \x20           ),\n\
         \x20       )\n\
         \x20       .await?;\n"
    )
}

/// The pre-rendered domain-worker enqueue (issue #934): the workers
/// topology hosts cases on Cloudflare Workflows, whose cases worker drains
/// the same `case_runtime_events` outbox. The worker's cornucopia
/// transaction sends the aggregate's identity and tenant — bound
/// parameters, never interpolated — and, for a create, the `created` flag
/// (the start trigger). The worker crate carries no `crate::cases` module,
/// so the statement is spelled here.
pub fn render_worker_trigger_block(aggregate: &str, domain: &str, created: bool) -> String {
    let literal = aggregate.replace('\\', "\\\\").replace('"', "\\\"");
    let error = format!("{}Error", codegraph_naming::to_pascal_case(domain));
    let (what, flag) = if created {
        (
            "start trigger (a case starts on this aggregate's creation)",
            ", 'created', true",
        )
    } else {
        (
            "aggregate trigger (a case-file item holds this aggregate by identity)",
            "",
        )
    };
    format!(
        "        // Case {what}, issue #934:\n\
         \x20       // enqueued in THIS transaction (the outbox) for the cases worker's\n\
         \x20       // drain, which re-reads the record inside the case's Workflow.\n\
         \x20       cornucopia_queries::client::GenericClient::execute(\n\
         \x20           &tx,\n\
         \x20           \"SELECT pgmq.send('{CASE_EVENTS_QUEUE}', jsonb_build_object('aggregate', $1::text, \\\n\
         \x20            'id', $2::uuid, 'tenant_id', $3::uuid{flag}))\",\n\
         \x20           &[&\"{literal}\", &id, &organization_id],\n\
         \x20       )\n\
         \x20       .await\n\
         \x20       .map_err(|e| {error}::from_repo_err(e))?;\n"
    )
}

/// The pre-rendered CREATE-transaction start block (issue #910): before the
/// create's commit, the new aggregate's identity is enqueued with the
/// `created` flag — the consumer starts every case that starts on it.
pub fn render_start_block(aggregate: &str) -> String {
    let literal = aggregate.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "        // Case start trigger (issue #910): a case starts on this aggregate's\n\
         \x20       // creation (`start on <item>.create`), so the create is enqueued — in\n\
         \x20       // THIS transaction (the outbox) — for the case plane's consumer, which\n\
         \x20       // starts the case as the System principal.\n\
         \x20       sea_orm::ConnectionTrait::execute_raw(\n\
         \x20           &tx,\n\
         \x20           sea_orm::Statement::from_string(\n\
         \x20               sea_orm::DatabaseBackend::Postgres,\n\
         \x20               crate::cases::events::aggregate_created_sql(\"{literal}\", id, organization_id),\n\
         \x20           ),\n\
         \x20       )\n\
         \x20       .await?;\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::traits::GraphIngestor;
    use codegraph_core::types::{
        CaseCriterionNode, CaseEventRefNode, CaseFileItemNode, CaseListenerNode, CaseModelGraph,
        CasePlanItemNode, CaseSubscriptionNode,
    };

    fn event(name: &str) -> CaseEventRefNode {
        CaseEventRefNode {
            name: name.to_string(),
            contract: None,
            ref_json: format!("{{\"name\":\"{name}\"}}"),
        }
    }

    fn milestone(name: &str, entry: Vec<CaseCriterionNode>) -> CasePlanItemNode {
        CasePlanItemNode {
            name: name.to_string(),
            kind: "milestone".to_string(),
            performer: None,
            execute: None,
            execute_ref: None,
            invokes: None,
            invokes_ref: None,
            decision_inputs: Vec::new(),
            decision_outputs: Vec::new(),
            decision_model: None,
            requires: None,
            requires_ref: None,
            emits: vec![event("Settled")],
            entry,
            exit: Vec::new(),
            children: Vec::new(),
            required: false,
        }
    }

    fn case(
        plan_items: Vec<CasePlanItemNode>,
        subscriptions: Vec<CaseSubscriptionNode>,
    ) -> CaseNode {
        CaseNode {
            name: "Desk".to_string(),
            module: "desk".to_string(),
            source: "desk.cmmn".to_string(),
            design_imports: Vec::new(),
            description: None,
            version: None,
            requires: None,
            requires_ref: None,
            emits: vec![event("Closed")],
            emission_json: None,
            subscriptions,
            definition_json: "{}".to_string(),
            definition_hash: "0".to_string(),
            case_def_json: String::new(),
            roles: Vec::new(),
            case_file: vec![CaseFileItemNode {
                name: "ticket".to_string(),
                type_name: "Ticket".to_string(),
                lower: 1,
                upper: Some(1),
                design: None,
            }],
            plan_items,
            listeners: vec![],
            ordinal: 0,
        }
    }

    async fn plan(case: CaseNode) -> CaseEventPlan {
        let engine = codegraph_core::mock::MockEngine::builder().build();
        engine
            .ingest_case_model(&CaseModelGraph {
                source_path: "desk.ddd".to_string(),
                cases: vec![case],
                decision_models: Vec::new(),
                cedar_policies: Vec::new(),
                cedar_refusal: None,
            })
            .await
            .unwrap();
        let config: DomainConfig = toml::from_str(
            "[domains.desk]\nlabel = \"Desk\"\nschema_dir = \"desk\"\npostgres_schema = \"desk\"\n",
        )
        .unwrap();
        plan_case_events(&engine, &config, &BodyRenderContext::default())
            .await
            .unwrap()
    }

    fn transition(sole_entry: bool) -> CaseOnPartNode {
        CaseOnPartNode::Transition {
            item: "ticket".to_string(),
            trigger: "resolve".to_string(),
            machine: "state".to_string(),
            from: vec!["Open".to_string()],
            to: "Resolved".to_string(),
            sole_entry,
        }
    }

    #[tokio::test]
    async fn a_state_observed_transition_plans_and_emissions_fall_back_to_the_case_queue() {
        let plan = plan(case(
            vec![milestone(
                "Settled",
                vec![CaseCriterionNode {
                    on_parts: vec![transition(true)],
                    when: None,
                }],
            )],
            Vec::new(),
        ))
        .await;
        assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
        let queues: Vec<_> = plan
            .emissions
            .iter()
            .map(|emission| {
                (
                    emission.milestone.clone(),
                    emission.event.clone(),
                    emission.queues.clone(),
                )
            })
            .collect();
        let fallback = vec![(None, CASE_EMISSIONS_QUEUE.to_string())];
        assert_eq!(
            queues,
            vec![
                (None, "Closed".to_string(), fallback.clone()),
                (Some("Settled".to_string()), "Settled".to_string(), fallback),
            ]
        );
    }

    #[tokio::test]
    async fn an_external_on_part_without_a_listener_table_is_a_stale_graph() {
        for part in [
            transition(false),
            CaseOnPartNode::DomainEvent {
                item: "ticket".to_string(),
                event: event("RefundApproved"),
                operations: vec!["TicketService.approveRefund".to_string()],
            },
        ] {
            let plan = plan(case(
                vec![milestone(
                    "Settled",
                    vec![CaseCriterionNode {
                        on_parts: vec![part],
                        when: None,
                    }],
                )],
                Vec::new(),
            ))
            .await;
            assert_eq!(plan.refusals.len(), 1, "{:?}", plan.refusals);
            assert!(
                plan.refusals[0].contains("predates"),
                "{}",
                plan.refusals[0]
            );
        }
    }

    #[tokio::test]
    async fn every_unraisable_listener_is_a_named_refusal() {
        let mut desk = case(
            Vec::new(),
            vec![CaseSubscriptionNode {
                event: event("TicketRaised"),
                items: vec!["Review".to_string()],
            }],
        );
        desk.listeners = vec![
            CaseListenerNode {
                listener: "on_event_TicketRaised".to_string(),
                trigger: CaseListenerTriggerNode::Event {
                    name: "TicketRaised".to_string(),
                },
            },
            CaseListenerNode {
                listener: "on_domain_event_ticket_RefundRequested".to_string(),
                trigger: CaseListenerTriggerNode::DomainEvent {
                    item: "ticket".to_string(),
                    event: "RefundRequested".to_string(),
                    operations: vec!["TicketService.raiseRefund".to_string()],
                },
            },
        ];
        let plan = plan(desk).await;
        assert_eq!(plan.refusals.len(), 2, "{:?}", plan.refusals);
        assert!(plan.refusals[0].contains("listener `on_event_TicketRaised`"));
        assert!(plan.refusals[0].contains("the `.evt` event `TicketRaised`"));
        assert!(plan.refusals[0].contains("machine-transition listeners only"));
        // A domain-event listener whose item holds no generated entity by
        // identity (this case file has no design): no instance to raise on.
        assert!(plan.refusals[1].contains("listener `on_domain_event_ticket_RefundRequested`"));
        assert!(plan.refusals[1].contains("TicketService.raiseRefund"));
        assert!(plan.refusals[1].contains("holds no generated entity by identity"));
        assert!(plan.listeners.is_empty());
    }

    /// The graph-free half (doctor's): in-host the runtime raises
    /// domain-event and transition listeners and refuses a bare `.evt`
    /// event; the Workflows edge refuses every listener.
    #[test]
    fn listener_refusals_follow_the_kind_and_the_topology() {
        let mut desk = case(Vec::new(), Vec::new());
        desk.listeners = vec![
            CaseListenerNode {
                listener: "on_transition_ticket_resolve".to_string(),
                trigger: CaseListenerTriggerNode::Transition {
                    item: "ticket".to_string(),
                    trigger: "resolve".to_string(),
                    machine: "state".to_string(),
                    to: "Resolved".to_string(),
                },
            },
            CaseListenerNode {
                listener: "on_domain_event_ticket_RefundRequested".to_string(),
                trigger: CaseListenerTriggerNode::DomainEvent {
                    item: "ticket".to_string(),
                    event: "RefundRequested".to_string(),
                    operations: vec!["TicketService.raiseRefund".to_string()],
                },
            },
        ];
        desk.listeners.push(CaseListenerNode {
            listener: "on_event_TicketRaised".to_string(),
            trigger: CaseListenerTriggerNode::Event {
                name: "TicketRaised".to_string(),
            },
        });
        let in_host = listener_refusals(&desk, false);
        assert_eq!(in_host.len(), 1, "{in_host:?}");
        assert!(in_host[0].contains("listener `on_event_TicketRaised`"));
        let edge = listener_refusals(&desk, true);
        assert_eq!(edge.len(), 3, "{edge:?}");
        assert!(
            edge.iter()
                .all(|refusal| refusal.contains("Cloudflare Workflows"))
        );
    }

    #[test]
    fn a_signal_wraps_the_block_and_fires_only_on_success() {
        let wrapped = wrap_with_signals(
            "    let x = 1;\n    Ok(x.into_response())\n",
            "Ticket",
            "id",
            "TicketService.raiseRefund",
            &["RefundRequested".to_string()],
            SignalledAnswer::Response,
        );
        let block = wrapped
            .find("async {\n    let x = 1;")
            .expect("the block runs in async");
        let success = wrapped
            .find("is_ok_and(|response| response.status().is_success())")
            .unwrap();
        let signal = wrapped.find("signal_domain_event(").unwrap();
        assert!(block < success && success < signal, "{wrapped}");
        assert!(wrapped.contains("let case_signal_id = id;"));
        assert!(wrapped.ends_with("    }\n    outcome"));
    }

    #[test]
    fn trigger_block_enqueues_inside_the_transaction() {
        let block = render_trigger_block("Ticket");
        assert!(block.contains("aggregate_change_sql(\"Ticket\", id, organization_id)"));
        assert!(block.contains("execute_raw(\n            &tx,"));
        assert!(
            !block.contains("find_by_id"),
            "no payload: the consumer re-reads"
        );
    }

    fn prop(
        name: &str,
        kind: Option<codegraph_type_contracts::RefClassificationKind>,
        is_array: bool,
    ) -> codegraph_core::types::PropertyNode {
        use codegraph_type_contracts::{RefClassificationKind, TypeExpr};
        let logical_type = match kind {
            Some(RefClassificationKind::CodelistReference) => Some(TypeExpr::Codelist {
                code_list: format!("{name}List"),
            }),
            _ => TypeExpr::from_legacy_spelling("TEXT", "String"),
        };
        codegraph_core::types::PropertyNode {
            name: name.into(),
            prop_type: "string".into(),
            description: None,
            format: None,
            is_required: false,
            is_nullable: false,
            is_id: false,
            type_expr: None,
            logical_type,
            stores_key: false,
            open_end: false,
            is_array,
            min_items: None,
            max_items: None,
            pattern: None,
            min_length: None,
            max_length: None,
            minimum: None,
            maximum: None,
            examples: vec![],
            render_strategy: "scalar".into(),
            ref_target: None,
            classification: None,
            projection: None,
            classification_kind: kind,
            ui_override_detail: None,
            ui_override_list_cell: None,
            ui_override_form: None,
            ui_override_inline: None,
            collection: Default::default(),
        }
    }

    /// The case-file projection is the DTO plane's `resolve_field`, never a
    /// casing heuristic: a `…Code` codelist reads its `status_code` column
    /// back as `statusCode` (the DTO field strips `_code`, the model does
    /// not), a scalar `refers vendor` reads `vendor_id` back as `vendor`,
    /// and collections / contained value objects are not copied.
    #[test]
    fn stored_features_project_through_resolve_field() {
        use codegraph_type_contracts::RefClassificationKind as Kind;
        let columns = stored_feature_columns(&[
            prop("ticketNo", None, false),
            prop("statusCode", Some(Kind::CodelistReference), false),
            prop("vendor", Some(Kind::EntityReference), false),
            prop("watchers", Some(Kind::EntityReference), true),
            prop("address", Some(Kind::ValueObject), false),
        ]);
        let pairs: Vec<(&str, &str)> = columns
            .iter()
            .map(|(column, feature)| (column.as_str(), feature.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("ticket_no", "ticketNo"),
                ("status_code", "statusCode"),
                ("vendor_id", "vendor"),
            ]
        );
    }
}

#[cfg(test)]
mod worker_trigger_tests {
    #[test]
    fn the_worker_enqueue_binds_the_identity_and_flags_a_create() {
        let update = super::render_worker_trigger_block("TicketType", "support", false);
        assert!(
            update
                .contains("cornucopia_queries::client::GenericClient::execute(\n            &tx,")
        );
        assert!(update.contains(
            "\"SELECT pgmq.send('case_runtime_events', jsonb_build_object('aggregate', $1::text, \\\n             'id', $2::uuid, 'tenant_id', $3::uuid))\""
        ));
        assert!(update.contains("&[&\"TicketType\", &id, &organization_id],"));
        assert!(update.contains(".map_err(|e| SupportError::from_repo_err(e))?;"));
        assert!(!update.contains("'created'"));
        let create = super::render_worker_trigger_block("TicketType", "support", true);
        assert!(
            create.contains("'tenant_id', $3::uuid, 'created', true))\""),
            "{create}"
        );
    }
}
