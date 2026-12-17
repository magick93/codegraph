//! Case lifecycle + events (issue #876, epic #872 C4) — node-free pins.
//!
//! The real `driver::run` over the case-runtime fixture (with the events
//! copy: `TicketSettled` emits `TicketResolved`) and the emitted planes:
//!
//! - the aggregate trigger — the `Ticket`/`Borrower` command planes (held by
//!   identity by `RefundDesk.ticket` / `CommercialLoan.borrower`) enqueue
//!   every update on `case_runtime_events` INSIDE the update transaction, before
//!   commit; an entity no case holds keeps its command plane untouched;
//! - the consumer + emission tables in `src/cases/events.rs`, the
//!   in-save publish call in the store, the server spawn, the migration's
//!   queues + ledger, and the typed `pgmq.delete` (#825);
//! - `.evt` channel resolution: with `support.evt` ingested, an emission
//!   publishes to its channels' queues instead of the case fallback queue;
//! - the upstream gaps: a domain-event on-part (`GenerateError::
//!   lowered to host-raised listeners, pherolang#452) and a bare `.evt` event on-part are
//!   hard, named errors — never a codegraph-side lowering.
//!
//! The runtime half (aggregate save → milestone → outbox message, replay
//! idempotency) is the ignored `case_events_runtime_tests`.

use std::path::{Path, PathBuf};

mod case_runtime_support;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

fn copy_fixture(root: &Path) {
    copy_fixture_with(root, false);
}

/// The events fixture; `transition` adds the host-raised transition
/// listener (`Claimed` on `ticket.claim`, pherolang#452).
fn copy_fixture_with(root: &Path, transition: bool) {
    for file in [
        "lending.mox",
        "lending.ddd",
        "lending.evt",
        "lending.actor",
        "lending.cmmn",
        "support.mox",
        "support.ddd",
        "support.evt",
        "support.actor",
        "support.dmn",
        "support.cmmn",
        "support.deploy",
        "domains.toml",
        "profiles.toml",
    ] {
        std::fs::copy(fixture_dir().join(file), root.join(file)).unwrap();
    }
    std::fs::create_dir_all(root.join("tables")).unwrap();
    std::fs::copy(
        fixture_dir().join("tables/refund-authority.md"),
        root.join("tables/refund-authority.md"),
    )
    .unwrap();
    case_runtime_support::patch_support_for_generation(root);
    if transition {
        case_runtime_support::patch_support_for_transition_listener(root);
    }
    case_runtime_support::patch_support_for_events(root);
}

async fn run(root: &Path, evt_files: &[PathBuf]) -> Result<PathBuf, String> {
    let output = root.join("out");
    let mox_files = vec![root.join("lending.mox"), root.join("support.mox")];
    let ddd_files = vec![root.join("lending.ddd"), root.join("support.ddd")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &root.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ddd_files: &ddd_files,
            evt_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(root.join("profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .map(|_| output)
    .map_err(|error| format!("{error:?}"))
}

fn find(output: &Path, suffix: &str) -> Option<PathBuf> {
    let mut stack = vec![output.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                return Some(path);
            }
        }
    }
    None
}

fn read(output: &Path, suffix: &str) -> String {
    let path = find(output, suffix)
        .unwrap_or_else(|| panic!("no emitted `{suffix}` under {}", output.display()));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[tokio::test]
async fn aggregate_triggers_and_emissions_are_generated() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let output = run(root.path(), &[])
        .await
        .expect("the events fixture generates");

    // The trigger rides the update transaction: after the write, before
    // commit (the outbox), re-reading the saved record.
    let ticket = read(&output, "domain/support/ticket/command.rs");
    let trigger = ticket
        .find("crate::cases::events::aggregate_change_sql(\"Ticket\", id, organization_id")
        .expect("the Ticket command plane enqueues its saves");
    // Issue #1086: the write and the trigger run on the request's unit of
    // work (`update_in`), which commits once, after the body returns.
    let body = ticket
        .find("pub async fn update_in(")
        .expect("the unit-of-work update");
    let write = ticket.find("self.repo.update(tx, id, cmd)").unwrap();
    assert!(
        body < write && write < trigger,
        "write → trigger, inside the unit-of-work body"
    );
    assert!(
        !ticket[body..trigger].contains("commit()"),
        "nothing commits between the write and the trigger"
    );
    assert!(ticket.contains("sea_orm::ConnectionTrait::execute_raw("));
    assert_eq!(ticket.matches("aggregate_change_sql(").count(), 1);
    // No payload rides the message: the consumer re-reads the record.
    assert!(!ticket[write..trigger].contains("serde_json::to_value"));
    let borrower = read(&output, "domain/lending/borrower/command.rs");
    assert!(borrower.contains("aggregate_change_sql(\"Borrower\""));

    let events = read(&output, "src/cases/events.rs");
    assert!(events.contains("aggregate: \"Ticket\""));
    // The internal queue cannot collide with an `events_*` domain/channel
    // queue.
    assert!(events.contains("pub const EVENTS_QUEUE: &str = \"case_runtime_events\";"));
    assert!(events.contains("pub const DLQ: &str = \"case_runtime_events_dlq\";"));
    // The re-read row projects through `resolve_field`: the scalar
    // `refers User assignee` is its `assignee_id` column read back as the
    // model's `assignee`.
    assert!(events.contains("schema: \"support\",\n        table: \"ticket\","));
    assert!(
        events.contains("(\"assignee_id\", \"assignee\"),"),
        "{events}"
    );
    assert!(events.contains("(\"refund_cents\", \"refundCents\"),"));
    // Issue #1064: the re-read skips a soft-deleted row by the entity's own
    // marker (the default `deleted_at` here), filtered in SQL.
    assert!(
        events.contains(r##"live: Some(r#"t."deleted_at" IS NULL"#),"##),
        "{events}"
    );
    // Only ACTIVE cases are targets; the ledger + version marker ride the
    // case save; the budget dead-letters.
    assert!(events.contains("AND i.case_state = 'Active'"));
    assert!(events.contains("ON CONFLICT (msg_id, consumer) DO NOTHING"));
    assert!(events.contains("WHERE platform.case_file_version.version < EXCLUDED.version"));
    assert!(
        events
            .contains("tx.execute(\"SELECT pgmq.send($1::text, $2::jsonb)\", &[&DLQ, &envelope])")
    );
    assert!(events.contains("case: \"RefundDesk\",\n                item: \"ticket\""));
    assert!(events.contains("aggregate: \"Borrower\""));
    // No `.evt` ingested: every emission falls back to the case queue.
    assert!(events.contains(
        "milestone: Some(\"TicketSettled\"),\n        event: \"TicketResolved\",\n        version: None,\n        queues: &[(None, \"case_emissions\"), ],"
    ));
    assert!(
        events.contains("milestone: Some(\"RefundSettled\"),\n        event: \"RefundApproved\"")
    );
    assert!(events.contains("milestone: None,\n        event: \"TicketResolved\""));
    // The typed delete (#825) and the (msg_id, instance) ledger.
    assert!(events.contains("SELECT pgmq.delete($1::text, $2::bigint)"));
    assert!(!events.contains("pgmq.delete($1, $2)"));
    assert!(events.contains("INSERT INTO platform.event_consumption"));
    assert!(events.contains("format!(\"{EVENTS_QUEUE}:{}\", target.instance)"));
    assert!(events.contains("actor: format!(\"system:event:{}\", change.aggregate)"));
    assert_eq!(
        events.matches("fn apply_as_system(").count(),
        1,
        "one system-session call site"
    );
    // The Cedar gate (#877) admits the update BEFORE anything is loaded or
    // applied, and a denial is permanent: the message dead-letters with the
    // reason instead of retrying or applying.
    let site = events.find("fn apply_as_system(").unwrap();
    let gate = events[site..]
        .find("super::authz::SystemAction::CaseFileUpdate")
        .map(|offset| site + offset)
        .expect("the system call site asks the Cedar gate");
    let update = events[site..]
        .find("apply_update(")
        .map(|offset| site + offset)
        .unwrap();
    assert!(gate < update, "authorize, then apply");
    assert!(events.contains(".map_err(ApplyError::Denied)?;"));
    assert!(events.contains(
        "} else if !denials.is_empty() {\n        // A denial never applies and never succeeds on retry.\n        Outcome::Permanent(denials.join(\"; \"))"
    ));

    let repository = read(&output, "src/cases/repository.rs");
    let consumption = repository
        .find("super::events::record_consumption(&mut tx, id, consumption)?;")
        .expect("the delivery is recorded in the case save");
    assert!(
        consumption
            < repository[consumption..]
                .find("tx.commit()")
                .map_or(0, |o| consumption + o)
    );
    let refresh = repository
        .find("refresh_projections(&mut tx, id, case, self.stamp.as_ref())?;")
        .unwrap();
    let publish = repository
        .find("super::events::publish_emissions(")
        .expect("the store publishes emissions in its save");
    let commit = repository[publish..]
        .find("tx.commit()")
        .map(|o| publish + o);
    assert!(
        refresh < publish && commit.is_some(),
        "publish inside the save tx"
    );
    // The host-raised domain-event listener (pherolang#452, the verbatim
    // `RefundRaised` milestone): the runtime lists it, the emitting
    // operation's handler signals it once it succeeded, and the System
    // principal may raise it — nothing else.
    assert!(
        events.contains("listener: \"on_domain_event_ticket_RefundRequested\",")
            && events.contains("operations: &[\"TicketService.raiseRefund\", ],"),
        "{events}"
    );
    let handler = read(&output, "api/support/ticket_handler.rs");
    let exec = handler
        .find("pub async fn service_op_raise_refund_exec(")
        .expect("the raiseRefund callable");
    let signal = handler[exec..]
        .find("crate::cases::events::signal_domain_event(")
        .map(|offset| exec + offset)
        .expect("raiseRefund signals its domain event");
    let success = exec
        + handler[exec..signal]
            .rfind("response.status().is_success()")
            .expect("only a succeeded call signals");
    assert!(success > exec);
    let flat = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat(&handler[signal..]).starts_with(
            "crate::cases::events::signal_domain_event( &case_signal_state, \"Ticket\", case_signal_id, case_signal_tenant, \"RefundRequested\", \"TicketService.raiseRefund\","
        ),
        "{}",
        &handler[signal..]
    );
    // Issue #1086: the signal waits for the request's commit.
    assert!(
        handler[success..signal].contains("unit.after_commit(async move {"),
        "the signal is queued for after the commit:\n{}",
        &handler[exec..signal]
    );
    assert_eq!(
        handler.matches("signal_domain_event(").count(),
        1,
        "only the emitting operation signals"
    );
    let policies = read(&output, "src/cases/case_policies.cedar");
    assert_eq!(
        policies
            .matches("Cases::Action::\"raise_listener\"")
            .count(),
        1,
        "{policies}"
    );
    assert!(
        policies.contains("Cases::Task::\"RefundDesk/on_domain_event_ticket_RefundRequested\"")
    );
    assert!(read(&output, "src/cases/mod.rs").contains("pub mod events;"));
    assert!(read(&output, "src/server.rs").contains("crate::cases::events::spawn(state.clone())"));
    // The case runtime band stays byte-stable; B4's schema is its own file.
    let runtime_band = read(&output, "migrations/024000_case_runtime.sql");
    assert!(!runtime_band.contains("case_runtime_events"));
    assert!(!runtime_band.contains("event_consumption"));
    let migration = read(&output, "migrations/024100_case_events.sql");
    assert!(migration.contains("RAISE EXCEPTION 'case events (issue #876): pgmq is not installed"));
    assert!(migration.contains("SELECT pgmq.create('case_runtime_events');"));
    assert!(migration.contains("SELECT pgmq.create('case_runtime_events_dlq');"));
    assert!(migration.contains("SELECT pgmq.create('case_emissions');"));
    assert!(migration.contains("CREATE TABLE IF NOT EXISTS platform.event_consumption"));
    assert!(migration.contains("CREATE TABLE IF NOT EXISTS platform.case_file_version"));
    assert!(migration.contains("ix_case_file_item_ref_id"));
    assert!(
        !migration.contains("GRANT ALL"),
        "least-privilege queue grants"
    );
}

/// An entity no case-file item holds keeps its command plane byte-identical
/// (no trigger block, no case reference).
/// Issue #910: `RefundDesk` declares `start on ticket.create`, so the
/// `Ticket` CREATE transaction enqueues the `created` message before its
/// commit, the consumer carries the start table, and the System principal
/// holds exactly the `start_case` permit on the start item. `CommercialLoan`
/// declares no start: `Borrower`'s create carries no start message. The case
/// API gains the case-file write the started case's host uses.
/// A transition the case file cannot observe (`ticket.claim`, once a
/// `reassign` self-loop also enters `InProgress`) lowers upstream to the
/// host-raised listener `on_transition_ticket_claim` (pherolang#452): the
/// ticket's update transaction captures the machine field BEFORE its write
/// and signals a move AFTER it, before the commit; the runtime lists the
/// listener with its source states and the System principal may raise it.
#[tokio::test]
async fn a_transition_listener_signals_from_the_update_transaction() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture_with(root.path(), true);
    let output = run(root.path(), &[])
        .await
        .expect("the transition-listener fixture generates");
    let events = read(&output, "src/cases/events.rs");
    assert!(
        events.contains(
            "listener: \"on_transition_ticket_claim\",\n        item: \"ticket\",\n        \
             aggregate: \"Ticket\",\n        signal: ListenerSignal::Transition {\n            \
             field: \"state\",\n            from: &[\"Open\", ],\n            to: \"InProgress\","
        ),
        "{events}"
    );
    let ticket = read(&output, "domain/support/ticket/command.rs");
    let capture = ticket
        .find("crate::cases::events::machine_state_sql(\"Ticket\", \"state\", id)")
        .expect("the update captures the machine field");
    let write = ticket.find("self.repo.update(tx, id, cmd)").unwrap();
    let signal = ticket
        .find("crate::cases::events::aggregate_transition_sql(")
        .expect("the update signals the move");
    // Issue #1086: the unit commits after `update_in` returns; the next
    // `commit()` in the file is past the signal.
    let commit = ticket[signal..]
        .find("commit()")
        .map(|offset| signal + offset)
        .unwrap_or(ticket.len());
    assert!(
        capture < write && write < signal && signal < commit,
        "capture → write → signal → commit"
    );
    assert!(ticket.contains("case_transition_from_0.as_deref()"));
    let policies = read(&output, "src/cases/case_policies.cedar");
    assert!(policies.contains("Cases::Task::\"RefundDesk/on_transition_ticket_claim\""));
}

/// A transition listener whose edge another trigger shares is refused: the
/// signal names states, not triggers.
#[tokio::test]
async fn a_transition_sharing_its_edge_is_a_named_error() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture_with(root.path(), true);
    let path = root.path().join("support.ddd");
    let source = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        source.replace(
            case_runtime_support::CLAIM_EDGE,
            &format!(
                "{}                Open -> InProgress via escalate;\n",
                case_runtime_support::CLAIM_EDGE
            ),
        ),
    )
    .unwrap();
    let error = run(root.path(), &[])
        .await
        .expect_err("the shared edge is refused");
    assert!(error.contains("Validation"), "{error}");
}

#[tokio::test]
async fn a_case_starts_on_its_aggregates_creation() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let output = run(root.path(), &[])
        .await
        .expect("the events fixture generates");

    let ticket = read(&output, "domain/support/ticket/command.rs");
    let start = ticket
        .find("crate::cases::events::aggregate_created_sql(\"Ticket\", id, organization_id)")
        .expect("the Ticket create enqueues the start message");
    let insert = ticket
        .find("self.repo.create(tx, cmd)")
        .expect("the create");
    // Issue #1086: the start message rides the create's unit of work.
    let commit = ticket[start..]
        .find("commit()")
        .map(|offset| start + offset)
        .unwrap_or(ticket.len());
    assert!(
        insert < start && start < commit,
        "insert → start message → commit"
    );
    assert_eq!(ticket.matches("aggregate_created_sql(").count(), 1);
    let borrower = read(&output, "domain/lending/borrower/command.rs");
    assert!(
        !borrower.contains("aggregate_created_sql("),
        "no start on Borrower"
    );

    let events = read(&output, "src/cases/events.rs");
    assert!(events.contains(
        "CaseStart {\n        case: \"RefundDesk\",\n        item: \"ticket\",\n        aggregate: \"Ticket\",\n    },"
    ));
    assert!(events.contains("pub fn aggregate_created_sql("));
    assert!(events.contains("fn start_as_system("));
    assert!(events.contains("super::authz::SystemAction::StartCase"));
    assert!(events.contains("Err(RepoError::AlreadyExists { .. }) => Ok(false),"));

    let policies = read(&output, "src/cases/case_policies.cedar");
    assert!(policies.contains(
        "permit(principal == Cases::System::\"case-runtime\", action == \
         Cases::Action::\"start_case\", resource == Cases::CaseFile::\"RefundDesk/ticket\");"
    ));
    assert_eq!(
        policies
            .matches("Cases::Action::\"start_case\", resource == Cases::CaseFile")
            .count(),
        1
    );

    let routes = read(&output, "src/cases/routes.rs");
    assert!(routes.contains(".route(\"/{case}/{id}/case-file/{item}\", put(write_case_file))"));
}

#[tokio::test]
async fn an_entity_no_case_holds_carries_no_trigger() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let output = run(root.path(), &[])
        .await
        .expect("the events fixture generates");
    let mut stack = vec![output.clone()];
    let mut checked = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.ends_with("command.rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let held = path.to_string_lossy().contains("/ticket/")
                    || path.to_string_lossy().contains("/borrower/");
                assert_eq!(
                    text.contains("crate::cases::events"),
                    held,
                    "{}: only by-identity aggregates carry the trigger",
                    path.display()
                );
                checked += 1;
            }
        }
    }
    assert!(
        checked > 2,
        "more command planes than the held ones ({checked})"
    );
}

/// With the `.evt` contracts ingested, an emission publishes to its
/// channels' pgmq queues (`tickets` publishes `TicketResolved`, `refunds`
/// publishes `RefundApproved`).
#[tokio::test]
async fn emissions_publish_to_the_declared_channel_queues() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let output = run(root.path(), &[root.path().join("support.evt")])
        .await
        .expect("the events fixture generates with the .evt contracts");
    let events = read(&output, "src/cases/events.rs");
    assert!(events.contains(
        "milestone: Some(\"TicketSettled\"),\n        event: \"TicketResolved\",\n        version: Some(\"1.0.0\"),\n        queues: &[(Some(\"tickets\"), \"events_tickets\"), ],"
    ), "{events}");
    assert!(events.contains("queues: &[(Some(\"refunds\"), \"events_refunds\"), ],"));
    // The emission's channel queues exist in the case events band itself
    // (an emission never targets a missing queue), granted least-privilege.
    let migration = read(&output, "migrations/024100_case_events.sql");
    for queue in ["events_tickets", "events_refunds"] {
        assert!(migration.contains(&format!("SELECT pgmq.create('{queue}');")));
        assert!(migration.contains(&format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE pgmq.q_{queue} TO app_user;"
        )));
    }
    assert!(!migration.contains("case_emissions"), "no fallback needed");
}

/// A target that cannot have pgmq (sqlite) refuses the case events plane
/// by name instead of emitting queue calls that would fail at runtime.
#[tokio::test]
async fn a_sqlite_target_refuses_the_case_events_plane() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let profiles = root.path().join("profiles.toml");
    let source = std::fs::read_to_string(&profiles).unwrap();
    std::fs::write(
        &profiles,
        source.replace(
            "database_target = \"postgres\"",
            "database_target = \"sqlite\"",
        ),
    )
    .unwrap();
    let error = run(root.path(), &[]).await.expect_err("sqlite must refuse");
    // Since issue #878 the deployment projection refuses the sqlite CASE
    // STORE first (pre-generation, `case_deployment`); the events plane's
    // own "no pgmq" refusal stays as the generator's defensive check.
    // (The message is pinned by `case_deployment_tests::a_sqlite_case_store_is_a_named_refusal`;
    // the driver reports a validation failure.)
    assert!(error.contains("Validation"), "{error}");
}

async fn refusal(edit: impl Fn(&str) -> String) -> String {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let path = root.path().join("support.cmmn");
    let source = std::fs::read_to_string(&path).unwrap();
    let edited = edit(&source);
    assert_ne!(edited, source, "the edit applies");
    std::fs::write(&path, edited).unwrap();
    let error = run(root.path(), &[])
        .await
        .expect_err("the run must refuse");
    assert!(error.contains("validation errors found"), "{error}");
    // The refusal text is the validation pass's `case_events` check: read
    // it from the same planner over the same sources.
    let config =
        codegraph_config::config::parse_domain_config(&root.path().join("domains.toml")).unwrap();
    let engine = codegraph_grafeo::GrafeoEngine::in_memory().unwrap();
    codegraph::ingest::mox_ingest::ingest_mox_files(
        &engine,
        &engine,
        &[root.path().join("support.mox")],
        &config,
        &config.defaults.type_suffix,
    )
    .await
    .unwrap();
    codegraph::ingest::ddd_ingest::ingest_ddd_files(
        &engine,
        &engine,
        &[root.path().join("support.ddd")],
        &config,
    )
    .await
    .unwrap();
    codegraph_generate::cases::case_event_refusals(
        &engine,
        &config,
        &codegraph_generate::ddd::service_ops::BodyRenderContext::default(),
    )
    .await
    .unwrap()
    .join("\n")
}

/// A domain-event on-part (`ticket.RefundApproved`, emitted by
/// `approveRefund` on the ticket) lowers upstream to a host-raised listener
/// (pherolang#452). The runtime raises it only when every emitting operation
/// routes on the ticket by record id; this graph carries no entity schemas,
/// so the run fails naming the listener.
#[tokio::test]
async fn a_domain_event_on_part_is_a_named_error() {
    let error = refusal(|source| {
        source.replace(
            "        entry on ticket.resolve;\n",
            "        entry on ticket.RefundApproved;\n",
        )
    })
    .await;
    assert!(
        error.contains("listener `on_domain_event_ticket_RefundApproved`"),
        "the listener is named: {error}"
    );
    assert!(error.contains("RefundDesk"), "{error}");
}

/// A bare `.evt` event on-part (a case subscription) lowers to a
/// host-raised listener too: the run fails naming it.
#[tokio::test]
async fn a_bare_event_on_part_is_a_named_error() {
    let error = refusal(|source| {
        source.replace(
            "        entry on ticket.resolve;\n",
            "        entry on TicketRaised;\n",
        )
    })
    .await;
    assert!(
        error.contains("listener `on_event_TicketRaised`"),
        "{error}"
    );
    assert!(error.contains("the `.evt` event `TicketRaised`"), "{error}");
}
