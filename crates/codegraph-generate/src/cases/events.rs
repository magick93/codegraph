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
//! `CaseNode.listeners`). Until the runtime raises them, each listener is a
//! NAMED refusal ([`plan_listeners`]).

use codegraph_config::DomainConfig;
use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{CaseListenerTriggerNode, CaseNode, CaseOnPartNode};
use serde::Serialize;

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

/// The whole events plan of the graph's cases.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaseEventPlan {
    /// The observed aggregates, in first-reference order.
    pub triggers: Vec<AggregateTrigger>,
    /// The declared emissions, case then declaration order.
    pub emissions: Vec<CaseEmission>,
    /// The cases started by an aggregate's creation (issue #910).
    pub starts: Vec<CaseStartTrigger>,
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
) -> Result<CaseEventPlan, GraphError> {
    let models = db.get_case_models().await?;
    plan_case_events_for(db, config, &models).await
}

/// [`plan_case_events`] over explicit case models — the generator passes
/// every deployed definition's cases under their REAL names (issue #881), so
/// the triggers and emissions are the UNION over the versions: an instance
/// pinned to an older definition keeps receiving the aggregate updates its
/// case file holds (deduplicated per (case, item)).
pub async fn plan_case_events_for(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    models: &[codegraph_core::types::CaseModelGraph],
) -> Result<CaseEventPlan, GraphError> {
    let mut plan = CaseEventPlan::default();
    if models.iter().all(|model| model.cases.is_empty()) {
        return Ok(plan);
    }
    let type_suffix = config.defaults.type_suffix.clone();
    let evt_models = db.get_evt_models().await?;
    for model in models {
        for case in &model.cases {
            plan_listeners(case, &mut plan.refusals);
            plan_triggers(db, case, &type_suffix, &mut plan).await?;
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
) -> Result<Vec<String>, GraphError> {
    Ok(plan_case_events(db, config).await?.refusals)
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
            plan_triggers(db, case, &config.defaults.type_suffix, &mut plan).await?;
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
            plan_triggers(db, case, &config.defaults.type_suffix, &mut plan).await?;
            plan_start(case, &mut plan);
        }
    }
    Ok(plan.starts.iter().any(|start| start.aggregate == title))
}

/// The host-raised listeners the reference lowering generated for the
/// case's external triggers (pherolang#452), read from the mirrored wiring
/// table (`CaseNode.listeners` — upstream's ids, never recomputed). The
/// generated runtime does not raise them yet, so each is a named refusal:
/// the case would otherwise wait forever on a signal nothing sends. A case
/// whose graph carries external on-parts but no table predates the mirror.
fn plan_listeners(case: &CaseNode, refusals: &mut Vec<String>) {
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
            refusals.push(format!(
                "case `{}` watches external signals (a `.evt` subscription or a domain event), \
                 but its graph carries no host-raised listener table — the graph predates \
                 graph format 25; re-ingest it",
                case.name
            ));
        }
        return;
    }
    for listener in &case.listeners {
        refusals.push(format!(
            "case `{}`: listener `{}` stands for {} — a host-raised listener \
             (phero-backend-cmmn `external_listeners`) the generated case runtime does not \
             raise yet, so the case would wait on it forever",
            case.name,
            listener.listener,
            describe_trigger(&listener.trigger)
        ));
    }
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
                plan.triggers.push(AggregateTrigger {
                    aggregate: title,
                    schema: domain.clone(),
                    domain,
                    table: schema.pg_table_name.clone(),
                    features,
                    items: vec![item],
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
        plan_case_events(&engine, &config).await.unwrap()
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
    async fn every_mirrored_listener_is_a_named_refusal() {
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
        assert!(plan.refusals[1].contains("listener `on_domain_event_ticket_RefundRequested`"));
        assert!(plan.refusals[1].contains("TicketService.raiseRefund"));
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
        column: &str,
        rust: &str,
        kind: Option<codegraph_type_contracts::RefClassificationKind>,
        is_array: bool,
    ) -> codegraph_core::types::PropertyNode {
        codegraph_core::types::PropertyNode {
            name: name.into(),
            prop_type: "string".into(),
            description: None,
            format: None,
            is_required: false,
            is_nullable: false,
            is_id: false,
            type_expr: None,
            is_array,
            min_items: None,
            max_items: None,
            pattern: None,
            min_length: None,
            max_length: None,
            minimum: None,
            maximum: None,
            pg_column_name: column.into(),
            pg_column_type: "TEXT".into(),
            rust_field_name: rust.into(),
            rust_field_type: "String".into(),
            sea_orm_type: "String".into(),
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
            prop("ticketNo", "ticket_no", "ticket_no", None, false),
            prop(
                "statusCode",
                "status_code",
                "status",
                Some(Kind::CodelistReference),
                false,
            ),
            prop(
                "vendor",
                "vendor",
                "vendor",
                Some(Kind::EntityReference),
                false,
            ),
            prop(
                "watchers",
                "watchers",
                "watchers",
                Some(Kind::EntityReference),
                true,
            ),
            prop(
                "address",
                "address",
                "address",
                Some(Kind::ValueObject),
                false,
            ),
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
