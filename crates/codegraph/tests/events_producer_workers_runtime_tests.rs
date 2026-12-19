//! Live gate for the events-producer publishing plane under the WORKERS
//! topology (issue #842).
//!
//! The #820 slice-(b) publishing seam is emitted on BOTH persistence legs
//! (`templates/events/emit.tera` renders `publish_{channel}_in_tx` over
//! `&impl ConnectionTrait` for SeaORM and `&impl GenericClient` for
//! cornucopia), but slice (b)'s live evidence (`events_producer_live_gate`)
//! boots the MONOLITH (SeaORM) app. Service-op action handlers are
//! monolith-only (the #338/#590 posture), so the workers plane cannot be
//! driven through HTTP — this gate takes the issue's sanctioned scope: a
//! harness-level invocation of the generated command path (the
//! `hooks_cornucopia_runtime_tests` pattern — assemble the emitted command
//! path VERBATIM over real Postgres).
//!
//! What it proves, on the files the WORKER crate compiles:
//!
//! 1. one typed envelope lands in `pgmq.q_events_{channel}` — the payload
//!    fields, the producer identity (`entity_table`/`entity_id`), and the
//!    inbound `traceparent`;
//! 2. a FAILING second channel publish rolls the cornucopia transaction
//!    back — the business write AND the first message both vanish;
//! 3. the replay leaves exactly one row per event.
//!
//! Two tests, the TDD discipline's two layers:
//!
//! - `generated_workers_producer_tree_is_assembly_ready` — the node-free
//!   PR-CI pin: the workers/cornucopia generation emits every artifact the
//!   scratch assembly consumes ([`VERBATIM_FILES`], the one list both read),
//!   and the cornucopia publish leg carries the shape under test;
//! - `producer_events_publish_inside_the_cornucopia_transaction` — the live
//!   lane (`--ignored`): scratch DB → generated migration band → scratch
//!   cargo workspace → `cargo test` driving the emitted `update_with_events`
//!   against real Postgres.
//!
//! The scratch app crate assembles the worker crate's own files verbatim
//! (`command.rs`, the repository trait, the DTOs, `events/{contracts,emit}.rs`,
//! `db_client.rs`, the error planes, the codelist) over the runtime-capable
//! `cornucopia-queries` stub; the repository implementation is the ONE
//! hand-written stand-in (same type/method shape as the generated
//! `cornucopia_repository_impl.rs`, real SQL through the erased
//! `GenericClient`) — the repository plane has its own pins; this gate
//! targets the publish seam.
//!
//! ```text
//! cargo test -p codegraph --test events_producer_workers_runtime_tests
//! cargo test -p codegraph --test events_producer_workers_runtime_tests -- --ignored --nocapture
//! ```

#[path = "gate_reset.rs"]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use test_framework::cornucopia_queries_stub;
use test_framework::pgmq::{apply_pgmq_band, scalar};
use test_framework::postgres::{GateDb, database_reachable, resolve_base_target};
use test_framework::process::have_tool;

const PAYROLL_MOX: &str = r#"
package nz.example.payroll

type Instant wraps String {
    format "date-time"
}

enum PayRunStatus {
    Draft as "Draft" = 0
    Posted as "Posted" = 1
}

class PayRunType {
    int total
    PayRunStatus payRunStatus
}
"#;

const PAYROLL_DDD: &str = r#"import "payroll.mox";

application Payroll {
    base nz.example.payroll

    module payroll {
        entity PayRunType scaffold repository PayRunRepository {
            findById;
            findAll;
            save;
            delete;
        }

        machine payRunStatus: PayRunStatus {
            initial Draft;
            Draft -> Posted via Approve;
            terminal Posted;
        }

        service PayRunService {
            inject PayRunRepository;
            approve => PayRunRepository.save emits PayRunPosted, PayRunAudited transition Approve;
        }
    }
}
"#;

/// `PayRunAudited` carries a resolved-schema field on purpose: under the
/// workers topology every pgmq queue needs exactly one draining worker, and
/// an all-primitive event votes for no domain (`events/placement.rs` Tier 2)
/// — the `audit` channel would then hard-error "no drain under the workers
/// topology". `payRunStatus` resolves to the payroll codelist, so both
/// channels resolve to the payroll worker.
const PAYROLL_EVT: &str = r#"import "payroll.mox"

event PayRunPosted version "1.0.0" {
    payRunId: String;
    total: int;
    payRunStatus: PayRunStatus;
    previousState: PayRunStatus;
    nextState: PayRunStatus;
    occurredOn: Instant;
    correlationId: String;
    organizationId: String;
}

event PayRunAudited version "1.0.0" {
    total: int;
    payRunStatus: PayRunStatus;
}

channel payroll {
    publishes PayRunPosted;
}

channel audit {
    publishes PayRunAudited;
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
"#;

const DOMAIN: &str = "payroll";
const TABLE: &str = "pay_run";

/// Every worker-crate file the scratch assembly copies VERBATIM, relative to
/// `workers/payroll/src/`. The node-free pin asserts each one exists, so the
/// pin checks exactly what the assembly consumes and the two cannot drift.
const VERBATIM_FILES: &[&str] = &[
    "api/links.rs",
    "codelist/mod.rs",
    "db_client.rs",
    "error.rs",
    "events/contracts.rs",
    "events/emit.rs",
    "domain/payroll/errors.rs",
    "domain/payroll/pay_run/command.rs",
    "domain/payroll/pay_run/dto_create.rs",
    "domain/payroll/pay_run/dto_response.rs",
    "domain/payroll/pay_run/dto_update.rs",
    "domain/payroll/pay_run/repository.rs",
    "uow.rs",
];

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn workspace_root() -> PathBuf {
    manifest_dir()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn gate_root() -> PathBuf {
    manifest_dir().join("../../target/events-producer-workers-gate")
}

fn gate_app_dir() -> PathBuf {
    gate_root().join("app")
}

/// The assembled scratch SOURCE tree — swept on every run. The scratch
/// cargo `CARGO_TARGET_DIR` ([`scratch_target_dir`]) lives BESIDE it, so the
/// dependency cache survives the sweep (the #694 split `gate_reset`
/// documents).
fn gate_ws_dir() -> PathBuf {
    gate_root().join("ws")
}

fn scratch_target_dir() -> PathBuf {
    gate_root().join("scratch-target")
}

fn worker_src() -> PathBuf {
    gate_app_dir().join("workers").join(DOMAIN).join("src")
}

/// The `workers-cornucopia` profile with path deps and the producer flag
/// ON (the `events_producer_live_gate` recipe, applied to the workers
/// profile: workers ⇒ cornucopia is the topology×provider rule). The
/// profile already pins a `domain_types_base`; it is REPLACED, not added
/// beside (a duplicate key is a TOML parse error).
fn write_profiles(dir: &Path) -> PathBuf {
    let type_contracts = workspace_root().join("crates/codegraph-type-contracts");
    let mut text = fs::read_to_string(workspace_root().join("profiles.toml"))
        .expect("workspace profiles.toml");
    text = text.replace(
        "domain_types_base = \"crates/hr-domain-types\"",
        &format!(
            "domain_types_base = \"crates/domain-types\"\n\
             type_contracts_base = \"{}\"",
            type_contracts.display()
        ),
    );
    text = text.replace(
        "[profiles.workers-cornucopia.features]\n",
        "[profiles.workers-cornucopia.features]\n\
         dependency_strategy = \"path\"\n\
         events_producer = true\n",
    );
    let path = dir.join("profiles.toml");
    fs::write(&path, text).expect("write the gate profiles.toml");
    path
}

/// Generate the workers/cornucopia publishing app over the payroll fixture.
async fn generate_tree() -> PathBuf {
    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let root = fixture.path();
    fs::write(root.join("payroll.mox"), PAYROLL_MOX).unwrap();
    fs::write(root.join("payroll.ddd"), PAYROLL_DDD).unwrap();
    fs::write(root.join("payroll.evt"), PAYROLL_EVT).unwrap();
    fs::write(root.join("domains.toml"), DOMAINS_TOML).unwrap();
    let profiles = write_profiles(root);
    let output = gate_app_dir();
    gate_reset::reset_generated_source(&output).expect("reset the gate app dir");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &root.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &[root.join("payroll.mox")],
            ddd_files: &[root.join("payroll.ddd")],
            evt_files: &[root.join("payroll.evt")],
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: "workers-cornucopia",
            profiles_config_path: Some(profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the publishing fixture must succeed");
    output
}

fn write_file(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn copy_file(from: &Path, to: &Path) {
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::copy(from, to).unwrap_or_else(|e| panic!("copy {} verbatim: {e}", from.display()));
}

fn copy_dir_recursive(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn skip(msg: &str) {
    println!("skipping: {msg}");
}

fn read(relative: &str) -> String {
    let path = worker_src().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The source of one method: from its signature to the next method at the
/// same indentation (or the impl block's closing brace), so an ordering
/// assertion cannot be satisfied by a sibling method's text.
fn method_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("`{signature}` must exist:\n{source}"));
    let rest = &source[start + signature.len()..];
    let end = [
        "\n    pub async fn ",
        "\n    async fn ",
        "\n    pub fn ",
        "\n    fn ",
        "\n}\n",
    ]
    .iter()
    .filter_map(|boundary| rest.find(boundary))
    .min()
    .unwrap_or(rest.len());
    &source[start..start + signature.len() + end]
}

/// Node-free PR-CI pin: the workers/cornucopia generation emits every
/// artifact the scratch assembly consumes, where the assembly looks for it,
/// and the cornucopia publish leg carries the shape under test.
#[tokio::test]
async fn generated_workers_producer_tree_is_assembly_ready() {
    generate_tree().await;

    // 1. Every verbatim file the assembly copies exists in the worker crate
    //    (the ONE list both read), plus the domain-types crate it links.
    for required in VERBATIM_FILES {
        let path = worker_src().join(required);
        assert!(
            path.exists(),
            "the worker crate must carry {required} (the scratch assembly copies it verbatim)"
        );
    }
    assert!(
        gate_app_dir()
            .join("crates/domain-types/Cargo.toml")
            .exists(),
        "the generation must emit the domain-types crate the worker DTOs re-export"
    );

    // 2. The cornucopia publish leg: `publish_*_in_tx` over the
    //    `TypedClient` (`DbClient`/`DbTx`), binding the envelope as a typed
    //    JSONB parameter through the unnamed protocol (issue #964) — never
    //    the SeaORM `ConnectionTrait` leg.
    let emit = read("events/emit.rs");
    for channel in ["payroll", "audit"] {
        assert!(
            emit.contains(&format!(
                "pub async fn publish_{channel}_in_tx(\n    client: &impl crate::db_client::TypedClient,"
            )),
            "the cornucopia `publish_{channel}_in_tx` must take the `TypedClient`:\n{emit}"
        );
    }
    assert_eq!(
        emit.matches(
            "TypedClient::execute_typed(\n        client,\n        \"SELECT pgmq.send($1, $2)\",\n        &[\n            \
             (&queue, tokio_postgres::types::Type::TEXT),\n            \
             (&envelope, tokio_postgres::types::Type::JSONB),"
        )
        .count(),
        2,
        "both channels bind the envelope as a typed JSONB parameter:\n{emit}"
    );
    assert!(
        !emit.contains("ConnectionTrait"),
        "the workers tree must carry no SeaORM publish leg:\n{emit}"
    );

    // 3. The command seam: the publish rides the OPEN cornucopia transaction,
    //    after the repository write and before `COMMIT` — so a failing
    //    publish rolls the write (and the earlier publishes) back. Since issue
    //    #1086 the write and the publishes live in `update_with_events_in`
    //    (the request's unit of work, which never commits), and the
    //    standalone `update_with_events` commits once, after it returns.
    let command = read("domain/payroll/pay_run/command.rs");
    // A versioned entity (issue #1091) keeps the write in the core that
    // `update_with_events_in` delegates to.
    let update = if command.contains("async fn update_events_if_match_in(") {
        method_body(&command, "async fn update_events_if_match_in(")
    } else {
        method_body(&command, "async fn update_with_events_in(")
    };
    let write = update
        .find("self.repo.update(tx, id, cmd)")
        .expect("the update path writes through the open transaction");
    let first_publish = update
        .find("crate::events::emit::publish_payroll_in_tx(")
        .expect("the update path publishes the payroll event");
    let second_publish = update
        .find("crate::events::emit::publish_audit_in_tx(")
        .expect("the update path publishes the audit event");
    assert!(
        write < first_publish && first_publish < second_publish,
        "the publish must follow the write"
    );
    assert!(
        !update.contains("commit()"),
        "the unit-of-work body never commits:\n{update}"
    );
    let wrapper = method_body(&command, "pub async fn update_with_events(");
    let delegated = wrapper
        .find("self.update_with_events_in(&tx, ")
        .expect("the standalone update runs the unit-of-work body");
    let commit = wrapper
        .find("tx.commit().await")
        .expect("the standalone update commits");
    assert!(delegated < commit, "the commit follows the publishes");
    assert_eq!(
        wrapper.matches("tx.commit()").count(),
        1,
        "commits exactly once"
    );
    for publish in ["publish_payroll_in_tx(", "publish_audit_in_tx("] {
        let after = update
            .split_once(publish)
            .unwrap_or_else(|| panic!("`{publish}` must be called"))
            .1;
        assert!(
            after.trim_start().starts_with("tx,"),
            "`{publish}` must ride the OPEN transaction, binding `tx` first"
        );
    }
    assert!(
        command.contains("pub async fn update_with_events("),
        "the publishing variant of the update command must exist"
    );
    assert!(
        update.contains("entity_table: Some(\"pay_run\")")
            && update.contains("entity_id: Some(id)"),
        "the publish context carries the producer identity"
    );

    // 4. The catalogue marks name the REAL queue each event publishes on,
    //    and both queues resolve to this worker under the workers topology.
    let catalogue = fs::read_to_string(gate_app_dir().join("docs/events.md"))
        .expect("the gate app emits docs/events.md");
    for mark in [
        "Runtime publication: published at runtime by PayRunService.approve \
         (arm: transition; queue: events_payroll)",
        "Runtime publication: published at runtime by PayRunService.approve \
         (arm: transition; queue: events_audit)",
    ] {
        assert!(
            catalogue.contains(mark),
            "catalogue missing the produced mark `{mark}`:\n{catalogue}"
        );
    }
    assert!(
        worker_src().join("events/consumers.rs").exists(),
        "the payroll worker owns both queue drains (events placement)"
    );
}

// ── Scratch workspace assembly ──

/// The hand-written repository stand-in: same type/method shape as the
/// generated `cornucopia_repository_impl.rs` (the command handler constructs
/// `Arc<PayRunRepositoryImpl>` and drives the trait), with REAL SQL through
/// the erased `GenericClient` on the OPEN transaction. The publish block's
/// post-write re-read rides `find_by_id`, so the row must come back with the
/// DTO's own field names. Error boxes spell the trait's `Send + Sync` box
/// (issue #813) — a change to the plane's error type must move this in
/// lockstep or it stops implementing the generated trait.
const STANDIN_REPO_RS: &str = r#"//! Runtime-harness stand-in for the generated `cornucopia_repository_impl.rs`.
//! The real INSERT/SELECT/UPDATE execute through the erased `GenericClient`
//! on the OPEN transaction. Child tables, junctions, FTS and the design
//! finders are deliberately out of scope — the repository plane has its own
//! pins; this harness targets the events-producer publish seam (issue #842).

use std::collections::HashMap;

use async_trait::async_trait;
use cornucopia_queries::client::GenericClient;
use tokio_postgres::Row;
use uuid::Uuid;

use super::dto_create::CreatePayRunRequest;
use super::dto_response::PayRunResponse;
use super::dto_update::UpdatePayRunRequest;
use super::repository::PayRunRepository;
use crate::codelist::PayRunStatus;

type RepoResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// The command maps this exact string to its `NotFound` variant.
const NOT_FOUND: &str = "not found";

const COLUMNS: &str = "id, pay_run_status, total, lock_version, created_at, updated_at";

#[derive(Clone, Default)]
pub struct PayRunRepositoryImpl;

fn row_to_response(row: &Row) -> RepoResult<PayRunResponse> {
    let status: String = row.try_get("pay_run_status")?;
    Ok(PayRunResponse {
        id: row.try_get("id")?,
        pay_run_status: status.parse::<PayRunStatus>()?,
        total: row.try_get("total")?,
        lock_version: row.try_get("lock_version")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

#[async_trait]
impl<C> PayRunRepository<C> for PayRunRepositoryImpl
where
    C: GenericClient + Sync,
{
    async fn create(&self, tx: &C, cmd: CreatePayRunRequest) -> RepoResult<Uuid> {
        let id = Uuid::new_v4();
        tx.execute(
            "INSERT INTO payroll.pay_run (id, pay_run_status, total) VALUES ($1, $2, $3)",
            &[&id, &cmd.pay_run_status.to_string(), &cmd.total],
        )
        .await?;
        Ok(id)
    }

    async fn find_by_id(
        &self,
        db: &C,
        id: Uuid,
        include_deleted: bool,
    ) -> RepoResult<Option<PayRunResponse>> {
        // The soft-delete marker follows the read plane's auditable decision.
        let _ = include_deleted;
        let row = db
            .query_opt(
                &format!(
                    "SELECT {COLUMNS} FROM payroll.pay_run WHERE id = $1 AND deleted_at IS NULL"
                ),
                &[&id],
            )
            .await?;
        row.as_ref().map(row_to_response).transpose()
    }

    async fn update(&self, tx: &C, id: Uuid, cmd: UpdatePayRunRequest) -> RepoResult<()> {
        let status = cmd.pay_run_status.map(|status| status.to_string());
        let rows = tx
            .execute(
                "UPDATE payroll.pay_run \
                 SET pay_run_status = COALESCE($2, pay_run_status), \
                     total = COALESCE($3, total), updated_at = now() \
                 WHERE id = $1 AND deleted_at IS NULL",
                &[&id, &status, &cmd.total],
            )
            .await?;
        if rows == 0 {
            return Err(NOT_FOUND.into());
        }
        Ok(())
    }

    async fn bump_version(&self, tx: &C, id: Uuid) -> RepoResult<Option<i64>> {
        // The PayRun design is versioned (issue #1091): the command bumps
        // the lock version before every update, as the generated impl does.
        let row = tx
            .query_opt(
                "UPDATE payroll.pay_run SET lock_version = lock_version + 1 \
                 WHERE id = $1 AND deleted_at IS NULL RETURNING lock_version - 1",
                &[&id],
            )
            .await?;
        Ok(row.map(|row| row.get(0)))
    }

    async fn delete(&self, tx: &C, id: Uuid) -> RepoResult<()> {
        let rows = tx
            .execute(
                "UPDATE payroll.pay_run SET deleted_at = now() WHERE id = $1 AND deleted_at IS NULL",
                &[&id],
            )
            .await?;
        if rows == 0 {
            return Err(NOT_FOUND.into());
        }
        Ok(())
    }

    async fn list(
        &self,
        db: &C,
        page: u64,
        page_size: u64,
        _filters: &HashMap<String, String>,
        _include_deleted: bool,
        _children: Option<&std::collections::HashSet<String>>,
    ) -> RepoResult<(Vec<PayRunResponse>, u64)> {
        let count: i64 = db
            .query_one(
                "SELECT count(*) FROM payroll.pay_run WHERE deleted_at IS NULL",
                &[],
            )
            .await?
            .get(0);
        let rows = db
            .query(
                &format!(
                    "SELECT {COLUMNS} FROM payroll.pay_run WHERE deleted_at IS NULL \
                     ORDER BY id LIMIT $1 OFFSET $2"
                ),
                // tokio-postgres has no `ToSql` for `u64` — bind the paging
                // arithmetic as `bigint`.
                &[&(i64::try_from(page_size)?), &(i64::try_from(page * page_size)?)],
            )
            .await?;
        let items = rows.iter().map(row_to_response).collect::<RepoResult<Vec<_>>>()?;
        Ok((items, count as u64))
    }
}
"#;

/// The scratch crate root: exactly the planes the command path reaches.
/// `allow(warnings)` because the lib modules are the generated worker files
/// VERBATIM — their lint surface belongs to the compile pins
/// (`worker_wasm_compile_tests`), not to this runtime harness.
const APP_LIB_RS: &str = r#"#![allow(warnings)]

pub mod api;
pub mod codelist;
pub mod db_client;
pub mod domain;
pub mod error;
pub mod events;
pub mod uow;
"#;

/// The events module index WITHOUT `consumers` (it pulls the drain registry
/// and webhook machinery nothing on the command path needs).
const EVENTS_MOD_RS: &str = r#"pub mod contracts;
pub mod emit;

pub use contracts::{PayRunAuditedPayload, PayRunPostedPayload};
pub use emit::EventContext;
"#;

const PAYROLL_MOD_RS: &str = r#"pub mod errors;
pub mod pay_run;
"#;

/// The entity module index WITHOUT `event`/`query` (excluded planes).
const PAY_RUN_MOD_RS: &str = r#"pub mod command;
pub mod cornucopia_repository_impl;
pub mod dto_create;
pub mod dto_response;
pub mod dto_update;
pub mod repository;
"#;

/// The scratch app crate's dependency set (the `hooks_cornucopia_runtime_tests`
/// precedent). `[workspace]` makes the crate its own workspace root, so cargo
/// never walks up into the repo's workspace and rejects it as a non-member.
const APP_CARGO_TOML: &str = r#"[package]
name = "producer-runtime-app"
version = "0.1.0"
edition = "2021"
publish = false

[lib]
name = "producer_runtime_app"
path = "src/lib.rs"

[workspace]

[dependencies]
async-trait = "0.1"
axum = { version = "0.8", features = ["multipart"] }
chrono = { version = "0.4", features = ["serde"] }
cornucopia-queries = { path = "../cornucopia-queries", features = ["deadpool"] }
deadpool-postgres = "0.14"
domain-types = { path = "../domain-types" }
futures = "0.3"
garde = { version = "0.23", features = ["derive", "regex"] }
sea-orm = { version = "2", features = ["sqlx-postgres", "runtime-tokio-rustls"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "2"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
tokio-postgres = { version = "0.7.18", default-features = false, features = ["with-chrono-0_4", "with-uuid-1", "with-serde_json-1"] }
tracing = "0.1"
utoipa = { version = "6", features = ["chrono", "uuid", "decimal"] }
uuid = { version = "1", features = ["v4", "serde"] }
"#;

/// The scratch test binary: drives the GENERATED `update_with_events` (the
/// seam the monolith action handler calls) against real Postgres through the
/// generated cornucopia client plumbing, and proves the three #842 legs on
/// ONE scratch database, in order.
const SCRATCH_RUNTIME_RS: &str = r#"//! Runtime pins for the events-producer publish seam on the cornucopia leg
//! (issue #842): the worker crate's own `command.rs` + `events/{contracts,
//! emit}.rs`, driven through `update_with_events` over real Postgres.

use std::sync::Arc;

use domain_types::codelist::PayRunStatus;
use producer_runtime_app::db_client::ClientSource;
use producer_runtime_app::db_client::DeadpoolClientSource;
use producer_runtime_app::domain::payroll::errors::PayrollError;
use producer_runtime_app::domain::payroll::pay_run::command::PayRunCommandHandler;
use producer_runtime_app::domain::payroll::pay_run::command::PayRunOutgoingEvent;
use producer_runtime_app::domain::payroll::pay_run::cornucopia_repository_impl::PayRunRepositoryImpl;
use producer_runtime_app::domain::payroll::pay_run::dto_update::UpdatePayRunRequest;
use tokio_postgres::Client;
use tokio_postgres::Row;
use uuid::Uuid;

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const CORRELATION_ID: Uuid = Uuid::from_u128(0x1111_1111_1111_1111_1111_1111_1111_1111);

/// The DB owner's connection (BYPASSRLS on the Supabase image, superuser on
/// plain Postgres): seeds rows and reads the FORCE-RLS tables for assertions.
/// The command under test flips to `app_user` through its session-context
/// bundle (`set_config('role', 'app_user', true)` — the #215 one-round-trip
/// form), so every RLS claim rests on the generated bundle.
async fn admin_client(db_url: &str) -> Client {
    let (client, conn) = tokio_postgres::connect(db_url, tokio_postgres::NoTls)
        .await
        .expect("connect to the scratch database");
    tokio::spawn(async move { conn.await.expect("admin connection") });
    client
}

async fn handler(db_url: &str) -> PayRunCommandHandler {
    let pg_config: tokio_postgres::Config = db_url.parse().expect("parse db url");
    let mgr = deadpool_postgres::Manager::from_config(
        pg_config,
        tokio_postgres::NoTls,
        deadpool_postgres::ManagerConfig::default(),
    );
    let pool = deadpool_postgres::Pool::builder(mgr)
        .build()
        .expect("build pool");
    let source: Arc<dyn ClientSource> = Arc::new(DeadpoolClientSource::new(pool));
    let db = sea_orm::Database::connect(db_url)
        .await
        .expect("connect sea_orm (the handler's dead native field)");
    PayRunCommandHandler::new(Arc::new(PayRunRepositoryImpl), source, db)
}

/// Seed a Draft row with the tenant stamped explicitly (the generated
/// trigger only fills a NULL/zero tenant, so an explicit org is left alone).
async fn seed_draft(admin: &Client, org: Uuid, total: i32) -> Uuid {
    let id = Uuid::new_v4();
    admin
        .execute(
            "INSERT INTO payroll.pay_run (id, total, pay_run_status, platform_organization_id) \
             VALUES ($1, $2, 'Draft', $3)",
            &[&id, &total, &org],
        )
        .await
        .expect("seed a Draft pay run");
    id
}

/// The call the monolith action handler makes for `approve`: the machine
/// patch plus the two events the op owns, with the inbound trace context.
async fn approve(
    handler: &PayRunCommandHandler,
    row: Uuid,
    org: Uuid,
    api_key_id: Uuid,
) -> Result<(), PayrollError> {
    handler
        .update_with_events(
            row,
            UpdatePayRunRequest {
                pay_run_status: Some(PayRunStatus::Posted),
                total: None,
            },
            domain_types::SourceContext::api(),
            CORRELATION_ID,
            api_key_id,
            org,
            Uuid::nil(),
            "api_key".to_string(),
            &[
                PayRunOutgoingEvent::PayRunPosted,
                PayRunOutgoingEvent::PayRunAudited,
            ],
            Some(TRACEPARENT.to_string()),
        )
        .await
}

/// The typed (producer) envelopes on a queue. A channel named like its
/// domain shares the domain queue with the per-table trigger plane, whose
/// envelopes carry no `event` key; they are not this gate's subject.
async fn queue_messages(admin: &Client, queue: &str) -> Vec<serde_json::Value> {
    admin
        .query(
            &format!("SELECT message FROM pgmq.{queue} WHERE message ? 'event' ORDER BY msg_id"),
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("read pgmq.{queue}: {e}"))
        .iter()
        .map(|row| row.get::<_, serde_json::Value>("message"))
        .collect()
}

async fn pay_run_state(admin: &Client, row: Uuid) -> (String, i32) {
    let row: Row = admin
        .query_one(
            "SELECT pay_run_status, total FROM payroll.pay_run WHERE id = $1",
            &[&row],
        )
        .await
        .expect("read the pay run");
    (row.get(0), row.get(1))
}

/// pgmq 1.5.1 registers every queue table in the extension, so `DROP TABLE`
/// is refused; renaming the queue's table makes `pgmq.send` fail with
/// `relation ... does not exist` — the same 42P01 a missing queue produces.
async fn rename_queue(admin: &Client, from: &str, to: &str) {
    admin
        .execute(
            &format!("ALTER TABLE pgmq.{from} RENAME TO {to}"),
            &[],
        )
        .await
        .expect("rename the queue table");
}

#[tokio::test]
async fn producer_publishes_rolls_back_and_replays_inside_the_cornucopia_transaction() {
    let db_url = std::env::var("PRODUCER_GATE_DATABASE_URL").expect("PRODUCER_GATE_DATABASE_URL");
    let api_key_id: Uuid = std::env::var("PRODUCER_GATE_API_KEY_ID")
        .expect("PRODUCER_GATE_API_KEY_ID")
        .parse()
        .expect("the provisioned key's id");
    let admin = admin_client(&db_url).await;
    let org = Uuid::new_v4();
    let handler = handler(&db_url).await;

    // ── Leg 1: a committed save publishes ONE typed envelope per channel,
    //    built from the post-write record.
    let row = seed_draft(&admin, org, 42).await;
    approve(&handler, row, org, api_key_id)
        .await
        .expect("the approve must publish both events and commit");

    let payroll = queue_messages(&admin, "q_events_payroll").await;
    assert_eq!(payroll.len(), 1, "exactly one PayRunPosted message");
    let message = &payroll[0];
    assert_eq!(message["event"], "PayRunPosted");
    assert_eq!(message["event_type"], "PayRunPosted");
    assert_eq!(message["version"], "1.0.0");
    assert_eq!(message["channel"], "payroll");
    assert_eq!(message["domain"], "payroll");
    let payload = &message["payload"];
    assert_eq!(payload["pay_run_id"], row.to_string());
    assert_eq!(payload["total"], 42);
    assert_eq!(payload["pay_run_status"], "Posted");
    assert_eq!(payload["previous_state"], "Draft");
    assert_eq!(payload["next_state"], "Posted");
    assert_eq!(payload["correlation_id"], CORRELATION_ID.to_string());
    assert_eq!(payload["organization_id"], org.to_string());
    assert!(
        payload["occurred_on"]
            .as_str()
            .is_some_and(|clock| clock.starts_with("20")),
        "the op clock is an ISO timestamp: {}",
        payload["occurred_on"]
    );
    assert_eq!(message["entity_table"], "pay_run");
    assert_eq!(message["entity_id"], row.to_string());
    assert_eq!(message["traceparent"], TRACEPARENT);
    assert_eq!(message["tenant_id"], org.to_string());
    assert_eq!(message["correlation_id"], CORRELATION_ID.to_string());
    println!("leg 1: typed PayRunPosted envelope in pgmq.q_events_payroll");

    let audit = queue_messages(&admin, "q_events_audit").await;
    assert_eq!(audit.len(), 1, "exactly one PayRunAudited message");
    assert_eq!(audit[0]["event"], "PayRunAudited");
    assert_eq!(audit[0]["channel"], "audit");
    assert_eq!(audit[0]["payload"]["total"], 42);
    assert_eq!(audit[0]["payload"]["pay_run_status"], "Posted");
    assert_eq!(audit[0]["traceparent"], TRACEPARENT);
    assert_eq!(
        pay_run_state(&admin, row).await,
        ("Posted".to_string(), 42),
        "the business write committed"
    );
    println!("leg 1: typed PayRunAudited envelope in pgmq.q_events_audit; row Posted");

    // ── Leg 2: a FAILING second publish rolls the cornucopia transaction
    //    back — the write AND the first message both vanish.
    let stuck = seed_draft(&admin, org, 43).await;
    rename_queue(&admin, "q_events_audit", "q_events_audit_unavailable").await;
    let outcome = approve(&handler, stuck, org, api_key_id).await;
    assert!(
        outcome.is_err(),
        "a failing second publish must fail the save, got {outcome:?}"
    );
    assert_eq!(
        queue_messages(&admin, "q_events_payroll").await.len(),
        1,
        "the first publish must roll back with the write"
    );
    assert_eq!(
        pay_run_state(&admin, stuck).await,
        ("Draft".to_string(), 43),
        "the business write must roll back"
    );
    println!("leg 2: no new queue row, row still Draft");

    // ── Leg 3: the replay leaves exactly one row per event.
    rename_queue(&admin, "q_events_audit_unavailable", "q_events_audit").await;
    assert_eq!(
        queue_messages(&admin, "q_events_audit").await.len(),
        1,
        "the rolled-back approve left the audit queue untouched"
    );
    approve(&handler, stuck, org, api_key_id).await.expect("the replay publishes both events");
    assert_eq!(queue_messages(&admin, "q_events_payroll").await.len(), 2);
    assert_eq!(
        queue_messages(&admin, "q_events_audit").await.len(),
        2,
        "one audit row per committed approve"
    );
    assert_eq!(pay_run_state(&admin, stuck).await, ("Posted".to_string(), 43));
    println!("leg 3: replay published both events; one row per event per approve");
}
"#;

/// Assemble the scratch cargo workspace from the generated worker crate.
/// Everything the command path reaches is copied VERBATIM except the module
/// indexes (rewritten to drop the excluded planes) and the repository
/// implementation (the documented stand-in).
fn assemble_workspace(output: &Path) -> PathBuf {
    let ws = gate_ws_dir();
    let _ = fs::remove_dir_all(&ws);

    // cornucopia-queries: the shared runtime-capable stub.
    write_file(
        &ws.join("cornucopia-queries/Cargo.toml"),
        cornucopia_queries_stub::CARGO_TOML,
    );
    write_file(
        &ws.join("cornucopia-queries/build.rs"),
        cornucopia_queries_stub::BUILD_RS,
    );
    write_file(
        &ws.join("cornucopia-queries/src/lib.rs"),
        cornucopia_queries_stub::LIB_RS,
    );

    // domain-types: the emitted crate, whole (Cargo.toml + src).
    copy_dir_recursive(
        &output.join("crates/domain-types"),
        &ws.join("domain-types"),
    );

    // app crate.
    let app = ws.join("app");
    write_file(&app.join("Cargo.toml"), APP_CARGO_TOML);
    write_file(&app.join("src/lib.rs"), APP_LIB_RS);
    write_file(&app.join("src/api/mod.rs"), "pub mod links;\n");
    write_file(
        &app.join("src/domain/mod.rs"),
        &format!("pub mod {DOMAIN};\n"),
    );
    write_file(&app.join("src/events/mod.rs"), EVENTS_MOD_RS);
    write_file(
        &app.join(format!("src/domain/{DOMAIN}/mod.rs")),
        PAYROLL_MOD_RS,
    );
    write_file(
        &app.join(format!("src/domain/{DOMAIN}/{TABLE}/mod.rs")),
        PAY_RUN_MOD_RS,
    );
    for verbatim in VERBATIM_FILES {
        // The list is relative to the worker crate's `src/`; the module
        // indexes the command path spells (`crate::domain::…`) assume the
        // same layout inside the scratch crate.
        copy_file(
            &worker_src().join(verbatim),
            &app.join("src").join(verbatim),
        );
    }
    write_file(
        &app.join(format!(
            "src/domain/{DOMAIN}/{TABLE}/cornucopia_repository_impl.rs"
        )),
        STANDIN_REPO_RS,
    );
    write_file(&app.join("tests/runtime.rs"), SCRATCH_RUNTIME_RS);

    app.join("Cargo.toml")
}

/// A wildcard-scoped API key, returning its id: the generated RESTRICTIVE
/// scope policies resolve `app.current_api_key_id` against a real key, so the
/// command under test must carry one (a random uuid answers P0403).
async fn provision_api_key_id(target: &codegraph_ops::pg::PgTarget) -> Result<String, String> {
    let out = codegraph_ops::db::psql_query(
        target,
        "SELECT public.create_api_key('00000000-0000-0000-0000-000000000001'::uuid, \
         'producer-workers-gate', \
         '[{\"entity_type\":\"*\",\"entity_id\":\"*\",\"action\":\"*\"}]'::jsonb)::text;",
    )
    .await
    .map_err(|e| e.to_string())?;
    let value: serde_json::Value = serde_json::from_str(out.trim())
        .map_err(|e| format!("create_api_key returned non-JSON ({e}): {out}"))?;
    value
        .get("id")
        .and_then(|id| id.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("create_api_key returned no id: {out}"))
}

fn gate_prerequisites() -> Result<(), String> {
    if !have_tool("psql") {
        return Err(
            "psql is not installed — the gate provisions its scratch database through it".into(),
        );
    }
    if !have_tool("cargo") {
        return Err("cargo is not installed — the gate compiles the scratch workspace".into());
    }
    Ok(())
}

/// Runtime pin (the ops-integration lane): assemble the scratch workspace and
/// drive the worker crate's generated cornucopia command path against real
/// Postgres. Needs `DATABASE_URL` (default `postgres://postgres:postgres@
/// localhost:5432/postgres`, docker fallback per `resolve_base_target`) and
/// compiles the scratch app (downloads crates.io deps on the first run).
#[tokio::test]
#[ignore = "live gate: needs Postgres and a cargo build of the scratch workspace"]
async fn producer_events_publish_inside_the_cornucopia_transaction() {
    if let Err(reason) = gate_prerequisites() {
        skip(&reason);
        return;
    }
    let Ok(base) = resolve_base_target().await else {
        skip("no usable postgres (DATABASE_URL + docker fallback failed)");
        return;
    };
    if !database_reachable(&base).await {
        skip("postgres not reachable");
        return;
    }

    // 1. Generate the publishing fixture app (workers/cornucopia).
    let output = generate_tree().await;

    // 2. Scratch DB: prelude → pgmq → the generated band → a scoped key.
    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let db_url = db.url();
    let scratch = codegraph_ops::pg::PgTarget::from_url(&db_url).expect("scratch target");

    let result = async {
        apply_pgmq_band(&db, &scratch, &output).await?;
        // The functional pgmq stand-in (plain Postgres) creates its queue
        // tables without the sequence privilege real pgmq's queues hand the
        // publishing role (the `ddd_lifecycle_runtime_tests` precedent); a
        // no-op on the Supabase image.
        db.exec_as_admin(
            "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA pgmq TO app_user;",
        )
        .await?;
        assert_eq!(
            scalar(
                &scratch,
                "SELECT has_schema_privilege('app_user','pgmq','USAGE')::text;",
            )
            .await?,
            "true",
            "the migration band must grant app_user USAGE on pgmq"
        );
        let api_key_id = provision_api_key_id(&scratch).await?;

        // 3. Assemble + compile + run the scratch workspace.
        let app_manifest = assemble_workspace(&output);
        let out = Command::new("cargo")
            .arg("test")
            .arg("--manifest-path")
            .arg(&app_manifest)
            .arg("--test")
            .arg("runtime")
            .arg("--")
            .arg("--nocapture")
            .env("PRODUCER_GATE_DATABASE_URL", &db_url)
            .env("PRODUCER_GATE_API_KEY_ID", api_key_id)
            .env("CARGO_TARGET_DIR", scratch_target_dir())
            .env("CARGO_TERM_COLOR", "never")
            .output()
            .map_err(|e| format!("failed to spawn cargo: {e}"))?;
        // The scratch build cache is dead weight once the run is over; on
        // CI it is reclaimed so the job's later gates keep their disk (#842:
        // the ops lane's invariant gate died of ENOSPC behind two more
        // app-building gates). Locally it survives — a warm re-run stays
        // warm. The run's output is already captured above.
        gate_reset::reclaim_build_cache_on_ci(&scratch_target_dir());
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        println!("{}", stdout.lines().filter(|line| line.starts_with("leg ")).collect::<Vec<_>>().join("\n"));
        assert!(
            out.status.success(),
            "the worker crate's cornucopia command path must publish, roll back and replay:\n{stdout}\n{stderr}"
        );
        Ok::<(), String>(())
    }
    .await;

    db.cleanup().await;
    if let Err(error) = result {
        panic!("events-producer workers live gate failed: {error}");
    }
}
