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
//!   business transaction, after the write and before commit, the re-read
//!   record is enqueued on the internal `events_cases` pgmq queue (the
//!   transactional outbox — a rolled-back write leaves no message). The
//!   case plane's consumer drains the queue, finds the instances whose
//!   case-file item holds that aggregate id (the `case_file_item`
//!   projection), and applies `CaseFileUpdate` with the record's current
//!   value. A state-observed machine transition is ALREADY lowered by the
//!   reference lowering to a case-file `update` on-part plus the FEEL state
//!   test (pherolang#452), so the update IS the transition.
//! - **Emissions.** Case and milestone `emits` (CM4, the EV3 outbox
//!   contract) publish inside `PgCaseRepository::save`'s transaction: the
//!   history the save appends is scanned for `PlanItemOccurred` (a
//!   milestone) and `CaseCompleted` (the case), and each declared event is
//!   `pgmq.send`-ed to every pgmq queue of the `.evt` channels that publish
//!   it — or to the case plane's own [`CASE_EMISSIONS_QUEUE`] when no
//!   ingested channel declares the event.
//! - **Idempotency.** The consumer keys each delivery on
//!   `(pgmq msg_id, events_cases:<instance>)` in `platform.event_consumption`
//!   (insert-first, released on failure) and skips an update whose value
//!   equals the stored one — a replay (a fresh msg_id, the `testkit replay`
//!   shape) changes no state and appends no history.
//!
//! Upstream gaps are NAMED refusals, never a codegraph-side lowering:
//! a bare `.evt` event on-part (`CaseDef.subscriptions`; the reference
//! lowering rejects it as `GenerateError::EventOnPart` and the engine has no
//! event on-part), and a machine-transition / domain-event on-part that is
//! not state-observed (`GenerateError::LifecycleOnPart`). Both already fail
//! the ingest's lowering; the refusals here cover a stale or hand-built
//! graph.

use codegraph_config::DomainConfig;
use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{CaseCriterionNode, CaseNode, CaseOnPartNode};
use serde::Serialize;

/// The internal queue the aggregate triggers enqueue on.
pub const CASE_EVENTS_QUEUE: &str = "events_cases";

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
    /// Every case-file item holding it by identity, case then declaration
    /// order.
    pub items: Vec<TriggerItem>,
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
    let mut plan = CaseEventPlan::default();
    if models.iter().all(|model| model.cases.is_empty()) {
        return Ok(plan);
    }
    let type_suffix = config.defaults.type_suffix.clone();
    let evt_models = db.get_evt_models().await?;
    for model in &models {
        for case in &model.cases {
            refuse_unlowerable(case, &mut plan.refusals);
            plan_triggers(db, case, &type_suffix, &mut plan).await?;
            plan_emissions(case, &evt_models, &mut plan);
        }
    }
    Ok(plan)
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

/// The upstream gaps, named: a bare `.evt` event on-part (a subscription)
/// and a lifecycle on-part the case file cannot observe.
fn refuse_unlowerable(case: &CaseNode, refusals: &mut Vec<String>) {
    for subscription in &case.subscriptions {
        refusals.push(format!(
            "case `{}` subscribes to `.evt` event `{}` (watched by {}): a bare event on-part has \
             no engine lowering (phero-backend-cmmn `GenerateError::EventOnPart`; the engine's \
             on-parts are plan-item and case-file transitions only) — the subscription consumer \
             is not generated until upstream lowers event on-parts",
            case.name,
            subscription.event.name,
            if subscription.items.is_empty() {
                "no plan item".to_string()
            } else {
                subscription.items.join(", ")
            }
        ));
    }
    let observable = |criterion: &CaseCriterionNode| {
        // The reference lowering's `state_observed_transition`: exactly one
        // on-part, a `soleEntry` transition over a single-valued item.
        matches!(
            criterion.on_parts.as_slice(),
            [CaseOnPartNode::Transition { item, sole_entry: true, .. }]
                if case.case_file.iter().any(|file| &file.name == item && file.upper == Some(1))
        )
    };
    for item in &case.plan_items {
        for criterion in item.entry.iter().chain(&item.exit) {
            if observable(criterion) {
                continue;
            }
            for part in &criterion.on_parts {
                let on_part = match part {
                    CaseOnPartNode::Transition { item, trigger, .. } => {
                        format!("{item}.{trigger}")
                    }
                    CaseOnPartNode::DomainEvent { item, event, .. } => {
                        format!("{item}.{}", event.name)
                    }
                    _ => continue,
                };
                refusals.push(format!(
                    "case `{}` plan item `{}`: on-part `{on_part}` watches the aggregate's \
                     lifecycle beyond a state-observed machine transition (phero-backend-cmmn \
                     `GenerateError::LifecycleOnPart`) — no lowering exists upstream, so no \
                     trigger is generated",
                    case.name, item.name
                ));
            }
        }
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
            None => plan.triggers.push(AggregateTrigger {
                aggregate: title,
                domain: schema.domain.clone().unwrap_or_default(),
                items: vec![item],
            }),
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
        plan.emissions.push(CaseEmission {
            case: case.name.clone(),
            milestone,
            event: event.name.clone(),
            version,
            queues,
        });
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
            "triggers": plan.triggers,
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
            "cloudevents": cloudevents,
            "events_queue": CASE_EVENTS_QUEUE,
        }),
    )
}

/// The pre-rendered command-plane trigger block (SeaORM): inside the update
/// transaction, after the write and every `after_update_tx` hook, before
/// the producer publish and the commit.
pub fn render_trigger_block(aggregate: &str, domain_error: &str, auditable: bool) -> String {
    let include_deleted = if auditable { ", false" } else { "" };
    let literal = aggregate.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "        // Case aggregate trigger (issue #876): a case-file item holds this\n\
         \x20       // aggregate by identity, so the save is enqueued — in THIS\n\
         \x20       // transaction (the outbox) — for the case plane's consumer, which\n\
         \x20       // applies it as a case-file update to every case holding the id.\n\
         \x20       {{\n\
         \x20           let changed = self\n\
         \x20               .repo\n\
         \x20               .find_by_id(&tx, id{include_deleted})\n\
         \x20               .await\n\
         \x20               .map_err({domain_error}::from_repo_err)?\n\
         \x20               .ok_or({domain_error}::NotFound)?;\n\
         \x20           let value = serde_json::to_value(&changed).map_err({domain_error}::from_repo_err)?;\n\
         \x20           let sql = crate::cases::events::aggregate_change_sql(\"{literal}\", id, organization_id, correlation_id, &value);\n\
         \x20           sea_orm::ConnectionTrait::execute_raw(\n\
         \x20               &tx,\n\
         \x20               sea_orm::Statement::from_string(sea_orm::DatabaseBackend::Postgres, sql),\n\
         \x20           )\n\
         \x20           .await?;\n\
         \x20       }}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::traits::GraphIngestor;
    use codegraph_core::types::{
        CaseEventRefNode, CaseFileItemNode, CaseModelGraph, CasePlanItemNode, CaseSubscriptionNode,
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
            roles: Vec::new(),
            case_file: vec![CaseFileItemNode {
                name: "ticket".to_string(),
                type_name: "Ticket".to_string(),
                lower: 1,
                upper: Some(1),
                design: None,
            }],
            plan_items,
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
    async fn a_lifecycle_on_part_is_a_named_refusal() {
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
            assert!(plan.refusals[0].contains("GenerateError::LifecycleOnPart"));
            assert!(plan.refusals[0].contains("plan item `Settled`"));
        }
    }

    #[tokio::test]
    async fn a_case_subscription_is_a_named_refusal() {
        let plan = plan(case(
            Vec::new(),
            vec![CaseSubscriptionNode {
                event: event("TicketRaised"),
                items: vec!["Review".to_string()],
            }],
        ))
        .await;
        assert_eq!(plan.refusals.len(), 1, "{:?}", plan.refusals);
        assert!(plan.refusals[0].contains("subscribes to `.evt` event `TicketRaised`"));
        assert!(plan.refusals[0].contains("GenerateError::EventOnPart"));
    }

    #[test]
    fn trigger_block_enqueues_inside_the_transaction() {
        let block = render_trigger_block("Ticket", "SupportError", true);
        assert!(block.contains(".find_by_id(&tx, id, false)"));
        assert!(block.contains("aggregate_change_sql(\"Ticket\", id, organization_id"));
        assert!(block.contains("execute_raw(\n                &tx,"));
        let plain = render_trigger_block("Ticket", "SupportError", false);
        assert!(plain.contains(".find_by_id(&tx, id)"));
    }
}
