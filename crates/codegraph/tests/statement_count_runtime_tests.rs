//! Statements and round trips per request, measured on the wire (issue
//! #1091, Phase 0).
//!
//! On Workers + Hyperdrive every statement is a ~63 ms pool→origin round
//! trip and pipelining does not overlap them (#1090), so a request costs
//! what it sends. This gate boots generated apps with their database URL
//! pointed at a counting proxy (`test_framework::statement_counter`) and
//! records, for each CRUD operation, the statements sent and the flights
//! (times the client waited for Postgres).
//!
//! # What runs
//!
//! * Node-free (PR CI): KATs over the proxy's pure wire parser — a
//!   pipelined `BEGIN` + bundle is one flight, a serial pair is two, a named
//!   prepare costs a flight of its own, startup and SSL negotiation are not
//!   counted — plus the URL rewrite and the baseline file format.
//! * `statement_counts_stay_within_the_baseline` (`#[ignore]`, Postgres +
//!   two cold app builds; the ops `runtime` shard): one model (a root with
//!   child and grandchild collections and a junction) is generated twice —
//!   the SeaORM monolith (`default` profile) and a native cornucopia domain
//!   worker (`workers-cornucopia`, built against the REAL cornucopia over the
//!   migrated band) — and each is driven through create, get, list and
//!   update. Every operation's counts must stay within
//!   `tests/fixtures/statement_counts/baseline.txt`; a count below its
//!   ceiling prints a note so the ceiling can be tightened. Later #1091
//!   phases lower the ceilings (target: get 1, list 1, update 1).
//!
//! Re-record the baseline (review the diff; it is the record of the cost):
//!
//! ```bash
//! STATEMENT_COUNT_BLESS=1 cargo test -p codegraph --test statement_count_runtime_tests -- --ignored --nocapture
//! ```
//!
//! Background statements that are not caused by the request — webhook and
//! event drain polls, the timer and case workers — are filtered out by
//! `is_background`. The API-key usage log is NOT filtered: it is a statement
//! the request causes.

#[path = "gate_reset.rs"]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

/// The hand-written operation legs (issue #1115).
#[path = "fixtures/manual_op_gate/drive.rs"]
mod manual_ops;

/// The workflow legs (issue #1137).
#[path = "fixtures/workflow_gate/drive.rs"]
mod workflow;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use codegraph_ops::pg::PgTarget;
use test_framework::axum_server;
use test_framework::openapi_rules::{Conformance, Exchange};
use test_framework::personas;
use test_framework::pgmq::apply_pgmq_band;
use test_framework::postgres::{GateDb, resolve_base_target};
use test_framework::process::have_tool;
use test_framework::statement_counter::{
    ConnParser, ParsedEvent, StatementCounter, StatementKind, WireReport, rewrite_host_port,
};

// ── The fixture ───────────────────────────────────────────────────────────

const MODEL_MOX: &str = r#"
package time

class ProjectType {
    String name
}

class TimecardType {
    String label
    String[0..1] timecardId
    String[0..1] memo
    refers ProjectType[0..*] projects
    contains TimecardItemType[0..*] items
    contains TimecardRateType[0..*] rates
}

class TimecardItemType {
    String note
    contains TimecardAllowanceType[0..*] allowances
}

class TimecardAllowanceType {
    String code
}

class TimecardRateType {
    String name
}

class TimecardNoteType {
    refers TimecardType timecard
    String body
    contains NoteTagType[0..*] tags
}

class NoteTagType {
    String tag
}

class DocumentType {
    String title
    String[0..1] note
}

type Identifier wraps String

class RoomType {
    id readonly Identifier roomNumber
    String name
}

class TaskType {
    String title
    int points
    String[0..1] grade
    String[0..1] memo
}

enum RunStatus {
    Draft = 0
    Calculating = 1
    Calculated = 2
    Failed = 3
}

class RunType {
    String title
    RunStatus runStatus
    int total
    String[0..1] failureReason
    contains SlipType[0..*] slips
}

class SlipType {
    String employee
    int net
    contains SlipLineType[0..*] lines
}

class SlipLineType {
    String code
    int amount
}

class TaxType {
    refers RunType[1] run
    String label
    int amount
}

enum LeaveStatus {
    Draft = 0
    Submitted = 1
    Approved = 2
    Rejected = 3
    Archived = 4
}

class LeaveType {
    String title
    int days
    LeaveStatus status
    String[0..1] approvalState
}
"#;

/// The worker legs' decision op (issue #1091 Phase 3): `grade` invokes a
/// `.dmn` service whose `peers` input a checked-SQL read model supplies.
/// Workers only — the SeaORM provider refuses checked SQL by name.
const WORKER_DESIGN_IMPORTS: &str = "import \"rules/grade.dmn\";\n";

const WORKER_DESIGN_MEMBERS: &str = r#"        entity TaskType repository TaskRepository {
            findById;
            save;
            TaskFacts facts(String title) sql "queries/facts.sql";
        }

        dto TaskFacts {
            double peers;
        }

        dto TaskGrade {
            String title;
            String grade;
        }

        service TaskService {
            inject TaskRepository;
            inject decision grade_service;
            grade => TaskRepository.save invokes grade_service;
            rename => TaskRepository.save;
            TaskGrade previewGrade(TaskType task) invokes grade_service;
            facts => TaskRepository.facts;
        }
"#;

/// The decision both providers preview without saving: how large a run is.
const BAND_DMN: &str = r#"
decision_model Band {
    inputs { total: double; }
    decisions {
        decision band {
            output string;
            logic table "./tables/band.md"
        }
    }
    requirements {
        information { band requires total; }
    }
    services {
        service band_service {
            inputs { total }
            outputs { band }
            encapsulates { band }
        }
    }
}
"#;

const BAND_TABLE: &str = "\
| U | total  | band |
|:-:|:------:|:----:|
|   |  `i`   | `o`  |
| 1 | >= 100 | \"large\" |
| 2 | < 100  | \"small\" |
";

const GRADE_DMN: &str = r#"
decision_model Grade {
    inputs { points: double; peers: double; }
    decisions {
        decision grade {
            output string;
            logic table "./tables/grade.md"
        }
    }
    requirements {
        information {
            grade requires points;
            grade requires peers;
        }
    }
    services {
        service grade_service {
            inputs { points peers }
            outputs { grade }
            encapsulates { grade }
        }
    }
}
"#;

const GRADE_TABLE: &str = "\
| U | points | peers | grade |
|:-:|:------:|:-----:|:-----:|
|   |  `i`   |  `i`  |  `o`  |
| 1 |   -    | >= 2  | \"busy\" |
| 2 |   -    | < 2   | \"quiet\" |
";

/// The read model: how many tasks share the title.
const FACTS_SQL: &str =
    "SELECT count(*)::float8 AS peers\nFROM time.task t\nWHERE t.title = :title;\n";

/// A versioned entity (issue #1091): `optimisticLocking` is the `.ddd`
/// entity-design default, so `DocumentType` carries `lock_version`.
const DESIGN_DDD: &str = r#"import "time.mox";
import "rules/band.dmn";

application Time {
    base time

    module time {
        service DocumentService {
            inject DocumentRepository;
            rename => DocumentRepository.save;
            discard => DocumentRepository.delete;
        }
        entity DocumentType repository DocumentRepository {
            findById;
            findAll;
            save;
            delete;
        }
        service RunService {
            inject RunRepository;
            prepare => RunRepository.save transition Calculate;
            calculate => RunRepository.save transition Calculate;
            finish => RunRepository.save transition Finish;
        }
        dto RunBand {
            String title;
            String band;
        }
        service RunBandService {
            inject decision band_service;
            RunBand previewBand(RunType run) invokes band_service;
        }
        entity RunType repository RunRepository {
            findById;
            findAll;
            save;
        }
        machine runStatus: RunStatus {
            initial Draft;
            Draft -> Calculating via Calculate;
            Calculating -> Calculated via Finish;
            Calculating -> Failed via Fail;
            terminal Calculated;
            terminal Failed;
        }
        service TaxService {
            inject TaxRepository;
            settle => TaxRepository.save;
        }
        entity TaxType repository TaxRepository {
            findById;
            findAll;
            save;
        }
    }
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.time]
label = "Time"
schema_dir = "time"
postgres_schema = "time"

[domains.time.entity_config.TimecardType]
role = "root"
filter_fields = ["label"]

[domains.time.entity_config.TimecardType.search]
fts_columns = ["label"]

[domains.time.entity_config.TimecardNoteType]
role = "child"
parent = "TimecardType"
parent_ref = "timecard_id"
path_segment = "notes"

[domains.time.entity_config.ProjectType]
role = "root"

[domains.time.entity_config.DocumentType]
role = "root"

[domains.time.entity_config.TaskType]
role = "root"

[domains.time.entity_config.RoomType]
role = "root"
filter_fields = ["name"]

[domains.time.entity_config.RunType]
role = "root"

[domains.time.entity_config.TaxType]
role = "root"

[domains.time.entity_config.LeaveType]
role = "root"

[domains.time.entity_config.LeaveType.workflow]
status_field = "status"
approval_status_field = "approvalState"
states = ["Draft", "Submitted", "Approved", "Rejected", "Archived"]
initial_state = "Draft"
terminal_states = ["Rejected"]
generate_action_endpoints = true

[domains.time.entity_config.LeaveType.workflow.transitions]
Draft = ["Submitted"]
Submitted = ["Approved", "Rejected"]
Approved = ["Submitted", "Archived"]

[[domains.time.entity_config.LeaveType.workflow.data_guards]]
transition_to = "Submitted"
rule = "days > 0"
message = "a leave needs at least one day"

[domains.time.entity_config.LeaveType.workflow.approval_chains.manager]
from = "Submitted"
to = "Approved"
steps = [{ role = "team_lead" }, { role = "manager", timeout_hours = 24 }]

[domains.time.entity_config.LeaveType.workflow.approval_chains.archive]
from = "Approved"
to = "Archived"
allow_own_approval = true
steps = [{ role = "manager" }]

[rbac]
roles_hierarchy = ["owner", "manager", "team_lead", "member", "employee"]

[service_ops."RunService.prepare"]
implemented = "manual"

[service_ops."RunService.calculate"]
implemented = "manual"
run = "background"
on_failure = { transition = "Fail", reason = "failureReason" }

[manual_ops]
dir = "{manual_ops_dir}"
"#;

/// The one-statement worker's hand-written op over many tasks: it runs the
/// decision op `grade` on each of them (`service_ops_grade_in`), which only
/// that leg generates.
const GRADE_EACH_OP: &str = "            gradeEach => TaskRepository.save;\n";
const GRADE_EACH_CONFIG: &str = r#"
[service_ops."TaskService.gradeEach"]
implemented = "manual"
"#;

const DOMAIN: &str = "time";

/// The logged-in member whose session starts a background operation.
const MEMBER: &str = "00000000-0000-4000-8000-0000000000a1";
/// One logged-in user per organization role: `(role, user)`. [`MEMBER`] is not
/// among them: the hand-written operations change that user's role.
const PEOPLE: [(&str, &str); 5] = [
    ("member", "00000000-0000-4000-8000-0000000000a6"),
    ("owner", "00000000-0000-4000-8000-0000000000a2"),
    ("manager", "00000000-0000-4000-8000-0000000000a3"),
    ("team_lead", "00000000-0000-4000-8000-0000000000a4"),
    ("employee", "00000000-0000-4000-8000-0000000000a5"),
];

/// The user of an organization role and their session token.
fn person(role: &str) -> (&'static str, String) {
    let (_, user) = PEOPLE
        .into_iter()
        .find(|(known, _)| *known == role)
        .unwrap_or_else(|| panic!("no person is a {role}"));
    (user, personas::mint_jwt(JWT_SECRET, user))
}

const JWT_SECRET: &str = "statement-count-gate-jwt-secret-0123456789abcdef";

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn workspace_root() -> PathBuf {
    manifest_dir().join("../..")
}

fn gate_root() -> PathBuf {
    workspace_root().join("target/statement-count-gate")
}

fn baseline_path() -> PathBuf {
    manifest_dir().join("tests/fixtures/statement_counts/baseline.txt")
}

/// The two legs: which profile generates them and how they are built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leg {
    /// The SeaORM monolith (`default` profile).
    Monolith,
    /// The same monolith with `db_statement_functions = true` (issue #1091
    /// slice 4): reads call the same generated functions as the worker.
    MonolithFns,
    /// A native cornucopia domain worker (`workers-cornucopia`).
    Worker,
    /// The same worker with `db_statement_functions = true` (issue #1091):
    /// reads are one generated function call each.
    WorkerFns,
}

impl Leg {
    fn name(self) -> &'static str {
        match self {
            Leg::Monolith => "monolith",
            Leg::MonolithFns => "monolith-fns",
            Leg::Worker => "worker",
            Leg::WorkerFns => "worker-fns",
        }
    }

    fn profile(self) -> &'static str {
        match self {
            Leg::Monolith | Leg::MonolithFns => "default",
            Leg::Worker | Leg::WorkerFns => "workers-cornucopia",
        }
    }

    fn app_dir(self) -> PathBuf {
        gate_root().join(self.name()).join("app")
    }

    /// The cargo cache beside the swept app tree (the #694 split).
    fn target_dir(self) -> PathBuf {
        gate_root().join(self.name()).join("target")
    }

    fn logs_dir(self) -> PathBuf {
        gate_root().join(self.name()).join("logs")
    }

    /// A cornucopia worker leg (the decision op runs only there).
    fn is_worker(self) -> bool {
        matches!(self, Leg::Worker | Leg::WorkerFns)
    }

    /// The operations measured on this leg.
    fn operations(self) -> Vec<&'static str> {
        let mut ops = OPERATIONS.to_vec();
        if self.is_worker() {
            ops.push("action-decide");
        }
        if self == Leg::WorkerFns {
            ops.extend(["decide-2", "decide-10"]);
        }
        ops
    }
}

/// The workspace profiles with path deps and no gRPC (no protoc), the
/// recipes `service_ops_hurl_gate` (monolith) and
/// `cornucopia_lifecycle_compile_tests` (workers) use.
fn write_profiles(dir: &Path, leg: Leg) -> PathBuf {
    // This checkout's crates, not the ones of the last pushed revision.
    let type_contracts = workspace_root().join("crates/codegraph-type-contracts");
    let workflow = workspace_root().join("crates/codegraph-workflow");
    let mut text = fs::read_to_string(workspace_root().join("profiles.toml"))
        .expect("workspace profiles.toml");
    text = text.replace(
        "[profiles.default.meta]\n",
        &format!(
            "[profiles.default.meta]\n\
             domain_types_base = \"crates/domain-types\"\n\
             type_contracts_base = \"{}\"\n\
             codegraph_workflow_base = \"{}\"\n",
            type_contracts.display(),
            workflow.display()
        ),
    );
    text = text.replace(
        "[profiles.default.features]\n",
        &format!(
            "[profiles.default.features]\ndependency_strategy = \"path\"\n\
             db_statement_functions = {}\n",
            leg == Leg::MonolithFns
        ),
    );
    text = text.replace(
        "domain_types_base = \"crates/hr-domain-types\"",
        &format!(
            "domain_types_base = \"crates/domain-types\"\n\
             type_contracts_base = \"{}\"\n\
             codegraph_workflow_base = \"{}\"",
            type_contracts.display(),
            workflow.display()
        ),
    );
    text = text.replace(
        "[profiles.workers-cornucopia.features]\n",
        &format!(
            "[profiles.workers-cornucopia.features]\ndependency_strategy = \"path\"\n\
             db_statement_functions = {}\n",
            leg == Leg::WorkerFns
        ),
    );
    text = text.replace(
        "    \"ddl\", \"cornucopia_queries\", \"cornucopia_repo\",",
        "    \"ddl\", \"sea_orm_entity\", \"cornucopia_queries\", \"cornucopia_repo\",",
    );
    let filtered: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("\"grpc_"))
        .collect();
    let path = dir.join("profiles.toml");
    fs::write(&path, filtered.join("\n")).expect("write the gate profiles.toml");
    path
}

async fn generate(leg: Leg) -> PathBuf {
    let scratch = tempfile::tempdir().expect("fixture tempdir");
    let config = scratch.path().join("domains.toml");
    let mox = scratch.path().join("model/time.mox");
    let bodies = manifest_dir().join("tests/fixtures/manual_op_gate/bodies");
    fs::write(
        &config,
        DOMAINS_TOML
            .replace("{manual_ops_dir}", &bodies.display().to_string())
            .replace(
                "\n[manual_ops]\n",
                &format!(
                    "{}\n[manual_ops]\n",
                    if leg == Leg::WorkerFns {
                        GRADE_EACH_CONFIG
                    } else {
                        ""
                    }
                ),
            ),
    )
    .unwrap();
    fs::create_dir_all(scratch.path().join("model")).unwrap();
    fs::write(&mox, MODEL_MOX).unwrap();
    let ddd = scratch.path().join("model/time.ddd");
    let rules = scratch.path().join("model/rules");
    fs::create_dir_all(rules.join("tables")).unwrap();
    fs::write(rules.join("band.dmn"), BAND_DMN).unwrap();
    fs::write(rules.join("tables/band.md"), BAND_TABLE).unwrap();
    if leg.is_worker() {
        let design = DESIGN_DDD
            .replacen(
                "import \"time.mox\";\n",
                &format!("import \"time.mox\";\n{WORKER_DESIGN_IMPORTS}"),
                1,
            )
            .replacen(
                "    module time {\n",
                &format!("    module time {{\n{WORKER_DESIGN_MEMBERS}"),
                1,
            );
        assert_ne!(design, DESIGN_DDD, "the design anchors moved");
        let design = if leg == Leg::WorkerFns {
            let anchor = "            rename => TaskRepository.save;\n";
            assert!(design.contains(anchor), "the design anchors moved");
            design.replacen(anchor, &format!("{anchor}{GRADE_EACH_OP}"), 1)
        } else {
            design
        };
        fs::write(&ddd, design).unwrap();
        fs::write(rules.join("grade.dmn"), GRADE_DMN).unwrap();
        fs::write(rules.join("tables/grade.md"), GRADE_TABLE).unwrap();
        fs::create_dir_all(scratch.path().join("model/queries")).unwrap();
        fs::write(scratch.path().join("model/queries/facts.sql"), FACTS_SQL).unwrap();
    } else {
        fs::write(&ddd, DESIGN_DDD).unwrap();
    }
    let profiles = write_profiles(scratch.path(), leg);
    let output = leg.app_dir();
    gate_reset::reset_generated_source(&output).expect("reset the gate app dir");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &[mox],
            ddd_files: &[ddd],
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: leg.profile(),
            profiles_config_path: Some(profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .unwrap_or_else(|e| panic!("generation of the {} leg must succeed: {e}", leg.name()));
    output
}

// ── The baseline ──────────────────────────────────────────────────────────

/// `(leg, operation) → (statements, flights)` ceilings.
type Baseline = BTreeMap<(String, String), (usize, u64)>;

/// One `leg operation statements flights` line per entry; `#` comments.
fn parse_baseline(text: &str) -> Result<Baseline, String> {
    let mut out = Baseline::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [leg, op, statements, flights] = parts[..] else {
            return Err(format!("line {}: expected 4 fields: `{line}`", n + 1));
        };
        let statements = statements
            .parse()
            .map_err(|e| format!("line {}: statements: {e}", n + 1))?;
        let flights = flights
            .parse()
            .map_err(|e| format!("line {}: flights: {e}", n + 1))?;
        out.insert((leg.to_string(), op.to_string()), (statements, flights));
    }
    Ok(out)
}

fn render_baseline(counts: &Baseline) -> String {
    let mut text = String::from(
        "# Statements and flights (round trips) per request — issue #1091.\n\
         # Written by statement_count_runtime_tests (STATEMENT_COUNT_BLESS=1).\n\
         # leg operation statements flights\n",
    );
    for ((leg, op), (statements, flights)) in counts {
        text.push_str(&format!("{leg} {op} {statements} {flights}\n"));
    }
    text
}

/// Flights a leg may exceed its baseline by. The SeaORM legs prepare
/// through sqlx's per-connection statement cache, so whether a statement
/// costs a Parse round trip depends on which pooled connection the request
/// gets: their flight counts move by a few between runs while the
/// statements do not. The pool's own Sync-only round trips on the request's
/// connections vary too (one run counted 9 flights for an action delete,
/// the next 14, over identical statements). Statement ceilings are always
/// exact. The cornucopia legs' flights move by at most one: the API-key
/// usage log runs detached after the response (issue #1106), so it shares
/// the request's last round trip or takes its own depending on timing.
fn flight_slack(leg: &str) -> u64 {
    if leg.starts_with("monolith") { 6 } else { 1 }
}

/// Statements a request does not cause: drain polls and background workers.
fn is_background(sql: &str) -> bool {
    let sql = sql.to_ascii_lowercase();
    [
        "pgmq.read",
        "pgmq.delete",
        // The monolith dispatcher's queue discovery poll.
        "pgmq.list_queues",
        "pgmq.archive",
        "webhook_delivery",
        // The webhook dispatcher handling an earlier write's event.
        "find_webhook_subscriptions",
        "claim_case_",
        // The background-operation runner's poll (issue #1115).
        "due_operation_jobs",
        "clean_up_operation_jobs",
        "case_timer",
        "event_consumption",
        "pg_advisory",
    ]
    .iter()
    .any(|needle| sql.contains(needle))
}

// ── Node-free KATs ────────────────────────────────────────────────────────

#[test]
fn background_statements_are_filtered() {
    assert!(is_background("SELECT * FROM pgmq.read($1, $2, $3)"));
    assert!(is_background(
        "SELECT queue_name FROM pgmq.list_queues() WHERE queue_name LIKE 'events_%'"
    ));
    assert!(is_background(
        "SELECT s.url FROM platform.find_webhook_subscriptions($1, $2, $3, $4) s"
    ));
    assert!(!is_background("SELECT public.verify_api_key($1) as result"));
    assert!(!is_background(
        "SELECT \"time\".\"cg_get_timecard_v1\"($1::text::jsonb, $2::uuid, $3::boolean)"
    ));
}

fn frame(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn cstring(s: &str) -> Vec<u8> {
    let mut out = s.as_bytes().to_vec();
    out.push(0);
    out
}

fn query(sql: &str) -> Vec<u8> {
    frame(b'Q', &cstring(sql))
}

/// `Parse(name, sql) Bind(portal "", name) Execute("") Sync`.
fn extended(name: &str, sql: &str) -> Vec<u8> {
    let mut parse = cstring(name);
    parse.extend(cstring(sql));
    parse.extend_from_slice(&0u16.to_be_bytes());
    let mut bind = cstring("");
    bind.extend(cstring(name));
    bind.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let mut execute = cstring("");
    execute.extend_from_slice(&0u32.to_be_bytes());
    [
        frame(b'P', &parse),
        frame(b'B', &bind),
        frame(b'E', &execute),
        frame(b'S', &[]),
    ]
    .concat()
}

fn ready() -> Vec<u8> {
    frame(b'Z', b"I")
}

/// A started, authenticated connection (startup message + first `Z`).
fn started_parser() -> ConnParser {
    let mut parser = ConnParser::default();
    let mut startup = 196_608u32.to_be_bytes().to_vec();
    startup.extend(cstring("user"));
    startup.extend(cstring("app"));
    startup.push(0);
    let mut msg = (startup.len() as u32 + 4).to_be_bytes().to_vec();
    msg.extend(startup);
    assert!(parser.feed_client(&msg).is_empty());
    parser.feed_server(&frame(b'R', &0u32.to_be_bytes()));
    parser.feed_server(&ready());
    parser
}

fn flights(events: &[ParsedEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, ParsedEvent::FlightStart))
        .count()
}

fn statements(events: &[ParsedEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            ParsedEvent::Statement { sql, .. } => Some(sql.clone()),
            ParsedEvent::FlightStart => None,
        })
        .collect()
}

#[test]
fn an_accepted_tls_negotiation_marks_the_connection_opaque() {
    let mut parser = ConnParser::default();
    let mut ssl = 8u32.to_be_bytes().to_vec();
    ssl.extend_from_slice(&80_877_103u32.to_be_bytes());
    assert!(parser.feed_client(&ssl).is_empty());
    parser.feed_server(b"S");
    assert!(parser.encrypted);
    // TLS records are never parsed as messages.
    assert!(parser.feed_client(&query("SELECT 1")).is_empty());
}

#[test]
fn startup_and_ssl_negotiation_are_not_traffic() {
    let mut parser = ConnParser::default();
    let mut ssl = 8u32.to_be_bytes().to_vec();
    ssl.extend_from_slice(&80_877_103u32.to_be_bytes());
    assert!(parser.feed_client(&ssl).is_empty());
    // The one-byte refusal, then a startup, auth OK and the first Z.
    parser.feed_server(b"N");
    let mut startup = 196_608u32.to_be_bytes().to_vec();
    startup.extend(cstring("user"));
    startup.extend(cstring("app"));
    startup.push(0);
    let mut msg = (startup.len() as u32 + 4).to_be_bytes().to_vec();
    msg.extend(startup);
    assert!(parser.feed_client(&msg).is_empty());
    parser.feed_server(&[frame(b'R', &0u32.to_be_bytes()), ready()].concat());
    let events = parser.feed_client(&query("SELECT 1"));
    assert_eq!(flights(&events), 1);
    assert_eq!(statements(&events), ["SELECT 1"]);
}

#[test]
fn a_pipelined_begin_and_bundle_is_one_flight() {
    let mut parser = started_parser();
    // BEGIN and the session bundle written before any reply arrives.
    let bytes = [
        query("BEGIN"),
        extended("", "SELECT set_config($1, $2, true)"),
    ]
    .concat();
    let events = parser.feed_client(&bytes);
    assert_eq!(flights(&events), 1, "{events:?}");
    assert_eq!(
        statements(&events),
        ["BEGIN", "SELECT set_config($1, $2, true)"]
    );
    // Both answered; the next statement opens a new flight.
    parser.feed_server(&[ready(), ready()].concat());
    let events = parser.feed_client(&extended("", "SELECT 1"));
    assert_eq!(flights(&events), 1);
}

#[test]
fn a_serial_pair_is_two_flights() {
    let mut parser = started_parser();
    let first = parser.feed_client(&query("BEGIN"));
    parser.feed_server(&ready());
    let second = parser.feed_client(&extended("", "SELECT 1"));
    assert_eq!(flights(&first) + flights(&second), 2);
}

#[test]
fn a_reply_that_has_not_arrived_keeps_the_flight_open() {
    let mut parser = started_parser();
    let first = parser.feed_client(&query("BEGIN"));
    // No Z yet: the second statement is pipelined into the same flight.
    let second = parser.feed_client(&query("SELECT 1"));
    parser.feed_server(&ready());
    // One of two sync points is still outstanding.
    let third = parser.feed_client(&query("SELECT 2"));
    assert_eq!(flights(&first), 1);
    assert_eq!(flights(&second), 0);
    assert_eq!(flights(&third), 0);
}

#[test]
fn a_named_prepare_costs_its_own_flight() {
    let mut parser = started_parser();
    // Parse + Describe + Sync, wait, then Bind + Execute + Sync.
    let mut parse = cstring("s1");
    parse.extend(cstring("SELECT $1::int"));
    parse.extend_from_slice(&0u16.to_be_bytes());
    let mut describe = vec![b'S'];
    describe.extend(cstring("s1"));
    let prepare = [
        frame(b'P', &parse),
        frame(b'D', &describe),
        frame(b'S', &[]),
    ]
    .concat();
    let first = parser.feed_client(&prepare);
    parser.feed_server(&ready());
    let mut bind = cstring("");
    bind.extend(cstring("s1"));
    bind.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let mut execute = cstring("");
    execute.extend_from_slice(&0u32.to_be_bytes());
    let run = [frame(b'B', &bind), frame(b'E', &execute), frame(b'S', &[])].concat();
    let second = parser.feed_client(&run);
    assert_eq!(flights(&first) + flights(&second), 2);
    // The statement is counted once, at Execute, with the prepared text.
    assert!(statements(&first).is_empty());
    assert_eq!(statements(&second), ["SELECT $1::int"]);
}

#[test]
fn split_frames_parse_like_whole_ones() {
    let mut parser = started_parser();
    let bytes = extended("", "SELECT now()");
    let mut events = Vec::new();
    for chunk in bytes.chunks(3) {
        events.extend(parser.feed_client(chunk));
    }
    assert_eq!(flights(&events), 1);
    assert_eq!(statements(&events), ["SELECT now()"]);
}

#[test]
fn report_filters_background_statements_and_their_flights() {
    use test_framework::statement_counter::WireStatement;
    let statement = |flight, sql: &str| WireStatement {
        connection: 0,
        flight,
        kind: StatementKind::Extended,
        sql: sql.to_string(),
    };
    let report = WireReport {
        statements: vec![
            statement(1, "BEGIN"),
            statement(1, "SELECT set_config($1,$2,true)"),
            statement(2, "SELECT * FROM pgmq.read($1, 30, 100)"),
            statement(3, "SELECT id FROM time.timecard"),
        ],
        flights: 3,
        flight_log: Vec::new(),
    };
    let kept = report.without(is_background);
    assert_eq!(kept.statement_count(), 3);
    assert_eq!(kept.flights, 2);
}

/// Flights on a connection that ran none of the request's statements (a
/// background pool opening and polling) do not count; a statement-less
/// flight (a named prepare) goes with the next statement on its connection:
/// counted before a request statement, dropped before a background one.
#[test]
fn flights_count_only_on_the_requests_connections() {
    use test_framework::statement_counter::WireStatement;
    let statement = |connection, flight, sql: &str| WireStatement {
        connection,
        flight,
        kind: StatementKind::Extended,
        sql: sql.to_string(),
    };
    let report = WireReport {
        statements: vec![
            statement(0, 2, "SELECT id FROM time.timecard"),
            statement(1, 4, "SELECT * FROM pgmq.read($1, 30, 100)"),
        ],
        flights: 5,
        // conn 0: a prepare flight (1) and its execute (2); conn 1: the
        // background poll (4) and two statement-less flights (3, 5).
        flight_log: vec![(0, 1), (0, 2), (1, 3), (1, 4), (1, 5)],
    };
    assert_eq!(report.without(is_background).flights, 2);

    // One shared connection: a request prepare + execute (1, 2), then a
    // background prepare + poll (3, 4), then a trailing prepare (5).
    let shared = WireReport {
        statements: vec![
            statement(0, 2, "SELECT id FROM time.timecard"),
            statement(0, 4, "SELECT * FROM pgmq.read($1, 30, 100)"),
        ],
        flights: 5,
        flight_log: vec![(0, 1), (0, 2), (0, 3), (0, 4), (0, 5)],
    };
    assert_eq!(shared.without(is_background).flights, 2);
}

#[test]
fn generated_values_are_masked_inside_strings() {
    let id = "aafc2785-1a18-4c5e-b072-ccde553da2b0";
    assert_eq!(
        mask_uuids(&format!("/api/v1/time/timecard/{id}/project")),
        "/api/v1/time/timecard/<generated>/project"
    );
    let body = normalize_body(&format!(
        r#"{{"data":{{"id":"{id}","created_at":"2026-12-18T10:00:00.1+00:00","label":"x"}},"meta":{{"c":1}}}}"#
    ));
    assert_eq!(
        body,
        serde_json::json!({"data": {"id": "<generated>", "created_at": "<generated>", "label": "x"}})
    );
}

#[test]
fn database_urls_are_rewritten_to_the_proxy() {
    let addr: std::net::SocketAddr = "127.0.0.1:6000".parse().unwrap();
    assert_eq!(
        rewrite_host_port("postgres://u:p@localhost:5432/db?sslmode=disable", &addr),
        "postgres://u:p@127.0.0.1:6000/db?sslmode=disable"
    );
    assert_eq!(
        rewrite_host_port("postgresql://localhost/db", &addr),
        "postgresql://127.0.0.1:6000/db"
    );
    assert_eq!(
        rewrite_host_port("postgres://u@[::1]:5432/db", &addr),
        "postgres://u@127.0.0.1:6000/db"
    );
}

#[test]
fn the_committed_baseline_parses_and_covers_both_legs() {
    let text = fs::read_to_string(baseline_path()).expect("the committed baseline");
    let baseline = parse_baseline(&text).expect("the baseline parses");
    for leg in LEGS {
        for op in leg.operations() {
            assert!(
                baseline.contains_key(&(leg.name().to_string(), op.to_string())),
                "the baseline has no `{} {op}` line",
                leg.name()
            );
        }
    }
    assert_eq!(
        render_baseline(&baseline),
        text,
        "the baseline is in canonical form"
    );
}

// ── The live gate ─────────────────────────────────────────────────────────

const OPERATIONS: [&str; 13] = [
    "create",
    "bulk-create",
    "delete",
    "get",
    "list",
    "update",
    "scoped-get",
    "search",
    "locked-update",
    "action-save",
    "action-delete",
    // A hand-written body writing 2 and 10 records (issue #1115).
    "manual-2",
    "manual-10",
];

const LEGS: [Leg; 4] = [Leg::Monolith, Leg::MonolithFns, Leg::Worker, Leg::WorkerFns];

/// `text` with every embedded UUID (a link `href`, an id) masked.
fn mask_uuids(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if let Some(candidate) = text.get(i..i + 36)
            && uuid::Uuid::parse_str(candidate).is_ok()
        {
            out.push_str("<generated>");
            i += 36;
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// A response body with every generated value (uuids, timestamps) replaced
/// by a placeholder, so two runs over different databases compare.
fn normalize_body(body: &str) -> serde_json::Value {
    fn walk(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::String(s) => {
                let timestamp =
                    s.len() >= 19 && s.as_bytes()[4] == b'-' && s.as_bytes()[10] == b'T';
                *s = if timestamp {
                    "<generated>".to_string()
                } else {
                    mask_uuids(s)
                };
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(walk),
            serde_json::Value::Object(map) => {
                map.remove("meta");
                map.values_mut().for_each(walk);
            }
            _ => {}
        }
    }
    let mut value: serde_json::Value =
        serde_json::from_str(body).unwrap_or_else(|e| panic!("non-JSON body ({e}): {body}"));
    walk(&mut value);
    value
}

/// curl with the API key; returns (status, body).
async fn http(method: &str, url: &str, api_key: &str, body: Option<&str>) -> (u16, String) {
    let request = body.map(str::to_string);
    let mut cmd = tokio::process::Command::new("curl");
    cmd.args([
        "-s",
        // `fields[timecard]` is not a curl glob.
        "--globoff",
        "--max-time",
        "20",
        "-X",
        method,
        "-w",
        "\n%{http_code}",
    ])
    .arg("-H")
    .arg(format!("Authorization: Bearer {api_key}"))
    .arg("-H")
    .arg("Content-Type: application/json");
    if let Some(body) = body {
        cmd.args(["--data-binary", body]);
    }
    cmd.arg(url);
    let out = cmd.output().await.expect("spawn curl");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (body, status) = text.rsplit_once('\n').unwrap_or(("", "0"));
    let status = status.trim().parse().unwrap_or(0);
    record(method, url, request.as_deref(), status, body);
    (status, body.to_string())
}

/// The requests of the running leg, checked against its document at the end.
static EXCHANGES: std::sync::Mutex<Vec<Exchange>> = std::sync::Mutex::new(Vec::new());

fn record(method: &str, url: &str, request: Option<&str>, status: u16, response: &str) {
    // A sparse fieldset leaves out members the schema requires, which an
    // OpenAPI document cannot say; the parameter's description does.
    if url.contains("fields[") {
        return;
    }
    let path = url
        .splitn(4, '/')
        .nth(3)
        .and_then(|rest| rest.split('?').next())
        .unwrap_or("");
    EXCHANGES.lock().unwrap().push(Exchange {
        method: method.to_string(),
        path: format!("/{path}"),
        request: request.map(str::to_string),
        status,
        response: response.to_string(),
    });
}

/// curl with the API key and extra headers; returns (status, ETag, body).
async fn http_versioned(
    method: &str,
    url: &str,
    api_key: &str,
    if_match: Option<&str>,
    body: Option<&str>,
) -> (u16, Option<String>, String) {
    let request = body.map(str::to_string);
    let mut cmd = tokio::process::Command::new("curl");
    cmd.args([
        "-s",
        "--max-time",
        "20",
        "-D",
        "-",
        "-X",
        method,
        "-w",
        "\n%{http_code}",
    ])
    .arg("-H")
    .arg(format!("Authorization: Bearer {api_key}"))
    .arg("-H")
    .arg("Content-Type: application/json");
    if let Some(version) = if_match {
        cmd.arg("-H").arg(format!("If-Match: {version}"));
    }
    if let Some(body) = body {
        cmd.args(["--data-binary", body]);
    }
    cmd.arg(url);
    let out = cmd.output().await.expect("spawn curl");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (rest, status) = text.rsplit_once('\n').unwrap_or(("", "0"));
    let (head, body) = rest.split_once("\r\n\r\n").unwrap_or(("", rest));
    let etag = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("etag")
            .then(|| value.trim().to_string())
    });
    let status = status.trim().parse().unwrap_or(0);
    record(method, url, request.as_deref(), status, body);
    (status, etag, body.to_string())
}

/// `{"status": …, "body": …}`: an error answer recorded with its status.
fn with_status(status: u16, body: &str) -> String {
    let body = serde_json::from_str(body).unwrap_or(serde_json::Value::String(body.to_string()));
    serde_json::json!({"status": status, "body": body}).to_string()
}

fn data_id(body: &str) -> String {
    let value: serde_json::Value =
        serde_json::from_str(body).unwrap_or_else(|e| panic!("non-JSON body ({e}): {body}"));
    value
        .pointer("/data/id")
        .or_else(|| value.pointer("/id"))
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("no id in: {body}"))
        .to_string()
}

/// Let asynchronous statements a request caused (the API-key usage log)
/// reach the wire before the report is taken.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(400)).await;
}

/// The optimistic-locking requests of [`drive`] (issue #1091): the
/// versioned DocumentType. Its create, GET and PUT answer with an ETag (the
/// lock_version); a stale If-Match is refused 412 and writes nothing; the
/// current one is measured. `unknown` is an id no document has. Returns the
/// document's URL, which the service-op requests reuse.
async fn drive_versioned(
    counter: &StatementCounter,
    base: &str,
    api_key: &str,
    unknown: &str,
    reports: &mut BTreeMap<String, WireReport>,
    bodies: &mut BTreeMap<String, String>,
) -> Result<String, String> {
    let documents = format!("{base}/document");
    let (status, etag, body) = http_versioned(
        "POST",
        &documents,
        api_key,
        None,
        Some(r#"{"title":"v1","note":"n"}"#),
    )
    .await;
    if status != 201 || etag.as_deref() != Some("\"1\"") {
        return Err(format!(
            "create document answered {status} with ETag {etag:?}: {body}"
        ));
    }
    let document = data_id(&body);
    let doc = format!("{documents}/{document}");
    let (status, etag, body) = http_versioned(
        "PUT",
        &doc,
        api_key,
        Some("\"7\""),
        Some(r#"{"title":"stale"}"#),
    )
    .await;
    if status != 412 || etag.is_some() {
        return Err(format!(
            "a stale If-Match answered {status} (ETag {etag:?}): {body}"
        ));
    }
    bodies.insert(
        "locked update stale".to_string(),
        with_status(status, &body),
    );
    settle().await;
    let mark = counter.mark();
    let (status, etag, body) = http_versioned(
        "PUT",
        &doc,
        api_key,
        Some("\"1\""),
        Some(r#"{"title":"v2"}"#),
    )
    .await;
    settle().await;
    if status != 200 || etag.as_deref() != Some("\"2\"") {
        return Err(format!(
            "the current If-Match answered {status} with ETag {etag:?}: {body}"
        ));
    }
    reports.insert("locked-update".to_string(), counter.since(mark));
    bodies.insert("locked update".to_string(), body);
    let (status, etag, body) =
        http_versioned("PUT", &doc, api_key, None, Some(r#"{"note":null}"#)).await;
    if status != 200 || etag.as_deref() != Some("\"3\"") {
        return Err(format!(
            "an update without If-Match answered {status} with ETag {etag:?}: {body}"
        ));
    }
    bodies.insert("locked update without If-Match".to_string(), body);
    let (status, etag, body) = http_versioned("GET", &doc, api_key, None, None).await;
    if status != 200 || etag.as_deref() != Some("\"3\"") {
        return Err(format!(
            "get document answered {status} with ETag {etag:?}: {body}"
        ));
    }
    bodies.insert("locked get".to_string(), body);
    for (name, url, version) in [
        ("locked update malformed", doc.clone(), "abc"),
        (
            "locked update unknown",
            format!("{documents}/{unknown}"),
            "\"1\"",
        ),
    ] {
        let (status, _, body) = http_versioned(
            "PUT",
            &url,
            api_key,
            Some(version),
            Some(r#"{"title":"x"}"#),
        )
        .await;
        bodies.insert(name.to_string(), with_status(status, &body));
    }
    Ok(doc)
}

/// Drive create, get, list and update through `base` and return each
/// operation's report.
#[expect(
    clippy::too_many_lines,
    reason = "a linear scenario: each step needs the state the last one left"
)]
async fn drive(
    leg: Leg,
    counter: &StatementCounter,
    base: &str,
    api_key: &str,
    other_org_key: &str,
) -> Result<(BTreeMap<String, WireReport>, BTreeMap<String, String>), String> {
    let mut reports = BTreeMap::new();
    let mut bodies = BTreeMap::new();
    // A junction target first (not measured).
    let (status, body) = http(
        "POST",
        &format!("{base}/project"),
        api_key,
        Some(r#"{"name":"statement-count"}"#),
    )
    .await;
    if status != 201 {
        return Err(format!("create project answered {status}: {body}"));
    }
    let project = data_id(&body);
    settle().await;

    let create_body = format!(
        r#"{{"label":"statement-count","projects":["{project}"],
            "items":[{{"note":"a","allowances":[{{"code":"x"}},{{"code":"y"}}]}},
                     {{"note":"b","allowances":[{{"code":"z"}}]}}],
            "rates":[{{"name":"base"}}]}}"#
    );
    let mark = counter.mark();
    let (status, body) = http(
        "POST",
        &format!("{base}/timecard"),
        api_key,
        Some(&create_body),
    )
    .await;
    settle().await;
    if status != 201 {
        return Err(format!("create timecard answered {status}: {body}"));
    }
    reports.insert("create".to_string(), counter.since(mark));
    bodies.insert("create".to_string(), body.clone());
    let id = data_id(&body);

    let mark = counter.mark();
    let (status, body) = http("GET", &format!("{base}/timecard/{id}"), api_key, None).await;
    settle().await;
    if status != 200 {
        return Err(format!("get timecard answered {status}: {body}"));
    }
    reports.insert("get".to_string(), counter.since(mark));
    bodies.insert("get".to_string(), body);

    let mark = counter.mark();
    let (status, body) = http(
        "GET",
        &format!("{base}/timecard?page_size=20"),
        api_key,
        None,
    )
    .await;
    settle().await;
    if status != 200 {
        return Err(format!("list timecard answered {status}: {body}"));
    }
    reports.insert("list".to_string(), counter.since(mark));
    bodies.insert("list".to_string(), body);
    // Not measured: a sparse fieldset (#1002) hydrates no child.
    let (status, body) = http(
        "GET",
        &format!("{base}/timecard?page_size=20&fields[timecard]=label"),
        api_key,
        None,
    )
    .await;
    if status != 200 {
        return Err(format!("sparse list answered {status}: {body}"));
    }
    bodies.insert("list sparse".to_string(), body);
    // Not measured: a page past the end still carries the filtered total.
    let (status, body) = http(
        "GET",
        &format!("{base}/timecard?page=5&page_size=20"),
        api_key,
        None,
    )
    .await;
    if status != 200 {
        return Err(format!("empty page answered {status}: {body}"));
    }
    bodies.insert("list past the end".to_string(), body);
    // Not measured: a filter (#999) that matches, and one that does not.
    for (name, value) in [
        ("list filtered", "statement-count"),
        ("list filtered out", "nope"),
    ] {
        let (status, body) = http(
            "GET",
            &format!("{base}/timecard?page_size=20&filter[label]={value}"),
            api_key,
            None,
        )
        .await;
        if status != 200 {
            return Err(format!("`{name}` answered {status}: {body}"));
        }
        bodies.insert(name.to_string(), body);
    }

    let mark = counter.mark();
    let (status, body) = http(
        "PUT",
        &format!("{base}/timecard/{id}"),
        api_key,
        Some(r#"{"label":"statement-count-updated"}"#),
    )
    .await;
    settle().await;
    if status != 200 {
        return Err(format!("update timecard answered {status}: {body}"));
    }
    reports.insert("update".to_string(), counter.since(mark));
    bodies.insert("update".to_string(), body);
    // A nested child under the timecard, with its own child level.
    let notes = format!("{base}/timecard/{id}/notes");
    let (status, body) = http(
        "POST",
        &notes,
        api_key,
        Some(r#"{"body":"statement-count","tags":[{"tag":"a"},{"tag":"b"}]}"#),
    )
    .await;
    if status != 201 {
        return Err(format!("create note answered {status}: {body}"));
    }
    let note = data_id(&body);
    settle().await;
    let mark = counter.mark();
    let (status, body) = http("GET", &format!("{notes}/{note}"), api_key, None).await;
    settle().await;
    if status != 200 {
        return Err(format!("scoped get answered {status}: {body}"));
    }
    reports.insert("scoped-get".to_string(), counter.since(mark));
    bodies.insert("scoped get".to_string(), body);
    // Not measured: the note is not under another timecard (the scoped
    // function binds the parent), nor visible to another organization.
    let (status, body) = http(
        "GET",
        &format!("{base}/timecard/{project}/notes/{note}"),
        api_key,
        None,
    )
    .await;
    if status != 404 {
        return Err(format!(
            "a note under the wrong parent answered {status}: {body}"
        ));
    }
    let (status, body) = http("GET", &format!("{notes}/{note}"), other_org_key, None).await;
    if status != 404 {
        return Err(format!(
            "another organization's scoped get answered {status}: {body}"
        ));
    }

    // Search hits with distinct ranks, so the order is deterministic.
    for label in ["needle", "needle needle", "needle needle needle"] {
        let (status, body) = http(
            "POST",
            &format!("{base}/timecard"),
            api_key,
            Some(&format!(
                r#"{{"label":"{label}","projects":["{project}"],"items":[{{"note":"n","allowances":[{{"code":"c"}}]}}],"rates":[]}}"#
            )),
        )
        .await;
        if status != 201 {
            return Err(format!("create search hit answered {status}: {body}"));
        }
    }
    settle().await;
    let mark = counter.mark();
    let (status, body) = http(
        "GET",
        &format!("{base}/timecard?q=needle&page_size=20"),
        api_key,
        None,
    )
    .await;
    settle().await;
    if status != 200 {
        return Err(format!("search answered {status}: {body}"));
    }
    reports.insert("search".to_string(), counter.since(mark));
    bodies.insert("search".to_string(), body);
    for (name, query) in [
        ("search miss", "q=haystack&page_size=20"),
        ("search page 2", "q=needle&page=2&page_size=2"),
        // A sorted list: the function takes no ORDER BY, so the SeaORM
        // monolith keeps the expanded query for it (issue #1091 slice 4).
        ("list sorted", "page_size=20&sort=label&order=desc"),
    ] {
        let (status, body) = http("GET", &format!("{base}/timecard?{query}"), api_key, None).await;
        if status != 200 {
            return Err(format!("`{name}` answered {status}: {body}"));
        }
        bodies.insert(name.to_string(), body);
    }

    // Not measured: the update function must write exactly what the
    // expanded path writes (issue #1091 Phase 2) — a body replacing every
    // child level and the junction, an optional cleared with `null`, an
    // unknown id and another organization's row.
    let item = format!("{base}/timecard/{id}");
    let (status, body) = http(
        "PUT",
        &item,
        api_key,
        Some(&format!(
            r#"{{"memo":"kept","projects":["{project}"],
                "items":[{{"note":"c","allowances":[{{"code":"p"}}]}},{{"note":"d","allowances":[]}}],
                "rates":[{{"name":"overtime"}},{{"name":"night"}}]}}"#
        )),
    )
    .await;
    if status != 200 {
        return Err(format!("update with children answered {status}: {body}"));
    }
    bodies.insert("update children".to_string(), body);
    let (status, body) = http("PUT", &item, api_key, Some(r#"{"label":"relabelled"}"#)).await;
    if status != 200 {
        return Err(format!("label-only update answered {status}: {body}"));
    }
    bodies.insert("update keeps children".to_string(), body);
    let (status, body) = http("PUT", &item, api_key, Some(r#"{"memo":null}"#)).await;
    if status != 200 {
        return Err(format!("clearing update answered {status}: {body}"));
    }
    bodies.insert("update clears".to_string(), body);
    let (status, body) = http("GET", &item, api_key, None).await;
    if status != 200 {
        return Err(format!("get after the updates answered {status}: {body}"));
    }
    bodies.insert("get after updates".to_string(), body);
    let (status, body) = http(
        "PUT",
        &format!("{base}/timecard/{project}"),
        api_key,
        Some(r#"{"label":"nobody"}"#),
    )
    .await;
    bodies.insert("update unknown".to_string(), with_status(status, &body));
    let (status, body) = http("PUT", &item, other_org_key, Some(r#"{"label":"theirs"}"#)).await;
    bodies.insert("update other org".to_string(), with_status(status, &body));
    if status == 200 {
        return Err(format!("another organization updated the timecard: {body}"));
    }

    let doc = drive_versioned(counter, base, api_key, &project, &mut reports, &mut bodies).await?;

    // Service-op actions (issue #1091): `rename` is a `save` delegation (the
    // record load, then the write and its read-back), `discard` a `delete`
    // delegation. Another organization's action 404s at the record load.
    let (status, body) = http(
        "POST",
        &format!("{doc}/actions/rename"),
        other_org_key,
        Some(r#"{"title":"theirs"}"#),
    )
    .await;
    if status != 404 {
        return Err(format!(
            "another organization's action answered {status}: {body}"
        ));
    }
    bodies.insert("action other org".to_string(), with_status(status, &body));
    settle().await;
    let mark = counter.mark();
    let (status, body) = http(
        "POST",
        &format!("{doc}/actions/rename"),
        api_key,
        Some(r#"{"title":"v3"}"#),
    )
    .await;
    settle().await;
    if status != 200 {
        return Err(format!("the rename action answered {status}: {body}"));
    }
    reports.insert("action-save".to_string(), counter.since(mark));
    bodies.insert("action save".to_string(), body);
    settle().await;
    let mark = counter.mark();
    let (status, body) = http(
        "POST",
        &format!("{doc}/actions/discard"),
        api_key,
        Some("{}"),
    )
    .await;
    settle().await;
    if status != 200 {
        return Err(format!("the discard action answered {status}: {body}"));
    }
    reports.insert("action-delete".to_string(), counter.since(mark));
    bodies.insert("action delete".to_string(), body);
    let (status, body) = http("GET", &doc, api_key, None).await;
    bodies.insert("get after discard".to_string(), with_status(status, &body));
    if leg.is_worker() {
        drive_decision(
            counter,
            base,
            api_key,
            other_org_key,
            &mut reports,
            &mut bodies,
        )
        .await?;
    }

    // Not measured: the reads the statement function must answer as the
    // expanded path does — another organization's key sees nothing (the
    // function installs the RLS session itself), a deleted row is gone from
    // a default read and back with `?include_deleted=true`.
    let (status, body) = http("GET", &item, other_org_key, None).await;
    if status != 404 {
        return Err(format!(
            "another organization's GET answered {status}: {body}"
        ));
    }
    let (status, body) = http("DELETE", &item, other_org_key, None).await;
    bodies.insert(
        "delete by another organization".to_string(),
        with_status(status, &body),
    );
    if status != 404 {
        return Err(format!(
            "another organization's DELETE answered {status}: {body}"
        ));
    }
    settle().await;
    let mark = counter.mark();
    let (status, body) = http("DELETE", &item, api_key, None).await;
    settle().await;
    if status != 204 {
        return Err(format!("delete timecard answered {status}: {body}"));
    }
    reports.insert("delete".to_string(), counter.since(mark));
    let (status, body) = http("DELETE", &item, api_key, None).await;
    bodies.insert("delete again".to_string(), with_status(status, &body));
    if status != 404 {
        return Err(format!(
            "a second DELETE of one timecard answered {status}: {body}"
        ));
    }
    let (status, body) = http("GET", &item, api_key, None).await;
    if status != 404 {
        return Err(format!(
            "get of a deleted timecard answered {status}: {body}"
        ));
    }
    let (status, body) = http(
        "GET",
        &format!("{item}?include_deleted=true"),
        api_key,
        None,
    )
    .await;
    if status != 200 {
        return Err(format!(
            "get with include_deleted answered {status}: {body}"
        ));
    }

    // A bulk create (issue #1091), last so its rows (one function call,
    // one transaction: equal `created_at`) do not reorder the lists above:
    // two valid items and one linking a project that does not exist, whose
    // foreign-key violation fails only that item (partial success, 207).
    let bulk_body = format!(
        r#"[{{"label":"bulk-a","projects":["{project}"],
              "items":[{{"note":"a","allowances":[{{"code":"x"}}]}}],"rates":[{{"name":"base"}}]}},
            {{"label":"bulk-missing","projects":["00000000-0000-4000-8000-000000000001"]}},
            {{"label":"bulk-b","items":[{{"note":"b","allowances":[]}}]}}]"#
    );
    let mark = counter.mark();
    let (status, body) = http(
        "POST",
        &format!("{base}/timecard"),
        api_key,
        Some(&bulk_body),
    )
    .await;
    settle().await;
    if status != 207 {
        return Err(format!("bulk create answered {status}: {body}"));
    }
    reports.insert("bulk-create".to_string(), counter.since(mark));
    let parsed: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| format!("bulk create body: {e}: {body}"))?;
    let created = parsed["success"].as_array().map_or(0, Vec::len);
    let failed = parsed["failed"].as_array().cloned().unwrap_or_default();
    if created != 2 || failed.len() != 1 || failed[0]["index"] != 1 {
        return Err(format!(
            "bulk create: expected two created and item 1 failed, got {body}"
        ));
    }
    let error = failed[0]["error"].as_str().unwrap_or_default();
    if !error.contains("foreign key constraint") {
        return Err(format!(
            "bulk create: the failed item must name its foreign key, got {error:?}"
        ));
    }
    bodies.insert("bulk create".to_string(), body);
    for item in parsed["success"].as_array().into_iter().flatten() {
        let label = item["label"].as_str().unwrap_or_default();
        let created_id = item["id"].as_str().unwrap_or_default();
        let (status, body) = http(
            "GET",
            &format!("{base}/timecard/{created_id}"),
            api_key,
            None,
        )
        .await;
        if status != 200 {
            return Err(format!(
                "get of bulk-created {label} answered {status}: {body}"
            ));
        }
        bodies.insert(format!("get bulk {label}"), body);
    }
    Ok((reports, bodies))
}

/// The worker crate's package name and binary (`name = "…"` in its manifest).
fn worker_package(output: &Path) -> String {
    let manifest = fs::read_to_string(output.join("workers").join(DOMAIN).join("Cargo.toml"))
        .expect("the time worker manifest");
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("name = \"")
                .and_then(|rest| rest.strip_suffix('"'))
        })
        .expect("the worker package name")
        .to_string()
}

/// The compiler warnings of a build (the message line of each), without the
/// per-crate summaries.
fn compiler_warnings(stderr: &str) -> std::collections::BTreeSet<String> {
    stderr
        .lines()
        .filter(|l| l.starts_with("warning: ") && !l.starts_with("warning: `"))
        .filter(|l| !l.contains("unused workspace dependency"))
        .map(str::to_string)
        .collect()
}

fn build_worker(
    leg: Leg,
    output: &Path,
    cornucopia_url: &str,
) -> Result<(PathBuf, std::collections::BTreeSet<String>), String> {
    let package = worker_package(output);
    fs::create_dir_all(leg.logs_dir()).map_err(|e| e.to_string())?;
    let out = Command::new("cargo")
        .args(["build", "-p", &package, "--manifest-path"])
        .arg(output.join("workers").join("Cargo.toml"))
        .env("CORNUCOPIA_DATABASE_URL", cornucopia_url)
        .env("CARGO_TARGET_DIR", leg.target_dir())
        .env("CARGO_TERM_COLOR", "never")
        // Fresh compiler output for the warning comparison.
        .env("CARGO_INCREMENTAL", "0")
        .output()
        .map_err(|e| format!("spawn cargo build: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(60).collect();
        return Err(format!(
            "cargo build of the worker failed:\n{}",
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        ));
    }
    // The slice Cloudflare runs (what `worker-build` compiles), against the
    // same real `cornucopia-queries` build: the hand-written bodies, their
    // `_in` calls and the operations queue consumer (issue #1115).
    let wasm = Command::new("cargo")
        .args(["check", "--lib", "-p", &package, "--manifest-path"])
        .arg(output.join("workers").join("Cargo.toml"))
        .args([
            "--no-default-features",
            "--features",
            "cloudflare-worker",
            "--target",
            "wasm32-unknown-unknown",
        ])
        .env("CORNUCOPIA_DATABASE_URL", cornucopia_url)
        .env("CARGO_TARGET_DIR", leg.target_dir())
        .env("CARGO_TERM_COLOR", "never")
        .output()
        .map_err(|e| format!("spawn cargo check: {e}"))?;
    if !wasm.status.success() {
        let stderr = String::from_utf8_lossy(&wasm.stderr);
        let errors: Vec<&str> = stderr
            .lines()
            .skip_while(|line| !line.starts_with("error"))
            .take(60)
            .collect();
        return Err(format!(
            "the worker does not compile for wasm32:\n{}",
            errors.join("\n")
        ));
    }
    let bin = leg.target_dir().join("debug").join(&package);
    if bin.is_file() {
        Ok((
            bin,
            compiler_warnings(&String::from_utf8_lossy(&out.stderr)),
        ))
    } else {
        Err(format!("expected the worker binary at {}", bin.display()))
    }
}

/// The API base a booted leg serves the `time` domain under.
fn api_base(leg: Leg, port: u16) -> String {
    match leg {
        Leg::Monolith | Leg::MonolithFns => format!("http://127.0.0.1:{port}/api/v1/{DOMAIN}"),
        Leg::Worker | Leg::WorkerFns => format!("http://127.0.0.1:{port}"),
    }
}

/// Generate, migrate, build and boot one leg behind the counter; drive it.
/// One measured leg.
struct Measured {
    reports: BTreeMap<String, WireReport>,
    /// Response bodies by operation, for the equivalence check.
    bodies: BTreeMap<String, String>,
    /// The worker build's compiler warnings (empty for the monolith).
    warnings: std::collections::BTreeSet<String>,
}

/// The decision op (issue #1091 Phase 3): `grade` evaluates `grade_service`
/// over the task and the `facts` read model (how many tasks share its title).
/// Measured with no body (the gathered read model applies); then, not
/// measured, a body that changes the read model's argument (the read model
/// runs again with it) and another organization's task (404).
async fn drive_decision(
    counter: &StatementCounter,
    base: &str,
    api_key: &str,
    other_org_key: &str,
    reports: &mut BTreeMap<String, WireReport>,
    bodies: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let tasks = format!("{base}/task");
    let mut ids = Vec::new();
    for title in ["alpha", "alpha", "solo"] {
        let (status, body) = http(
            "POST",
            &tasks,
            api_key,
            Some(&format!(r#"{{"title":"{title}","points":3}}"#)),
        )
        .await;
        if status != 201 {
            return Err(format!("create task answered {status}: {body}"));
        }
        ids.push(data_id(&body));
    }
    let task = format!("{tasks}/{}", ids[0]);
    let (status, body) = http(
        "POST",
        &format!("{task}/actions/grade"),
        other_org_key,
        Some("{}"),
    )
    .await;
    if status != 404 {
        return Err(format!(
            "another organization's decision answered {status}: {body}"
        ));
    }
    bodies.insert("decide other org".to_string(), with_status(status, &body));
    settle().await;
    let mark = counter.mark();
    let (status, body) = http(
        "POST",
        &format!("{task}/actions/grade"),
        api_key,
        Some("{}"),
    )
    .await;
    settle().await;
    if status != 200 {
        return Err(format!("the grade action answered {status}: {body}"));
    }
    reports.insert("action-decide".to_string(), counter.since(mark));
    expect_grade(&body, "busy", "alpha has a peer")?;
    bodies.insert("decide".to_string(), body);
    // `solo` has no peer: the stored title's read model says so.
    let (status, body) = http(
        "POST",
        &format!("{tasks}/{}/actions/grade", ids[2]),
        api_key,
        Some("{}"),
    )
    .await;
    expect_grade(&body, "quiet", "solo has no peer")?;
    bodies.insert("decide solo".to_string(), with_status(status, &body));
    // A body that renames `solo` to `alpha`: the read model must see the
    // new title (two peers), not the stored one.
    let (status, body) = http(
        "POST",
        &format!("{tasks}/{}/actions/grade", ids[2]),
        api_key,
        Some(r#"{"title":"alpha"}"#),
    )
    .await;
    expect_grade(&body, "busy", "renamed to alpha, it has peers")?;
    bodies.insert("decide overridden".to_string(), with_status(status, &body));
    Ok(())
}

/// The decision op on many records of one unit of work: the answers of the
/// single op, in the order asked, in a number of statements that does not
/// grow with the records; a refused record leaves the others alone.
async fn drive_decisions(
    counter: &StatementCounter,
    base: &str,
    db: &PgTarget,
    api_key: &str,
    reports: &mut BTreeMap<String, WireReport>,
) -> Result<(), String> {
    let tasks = format!("{base}/task");
    let post = async |url: &str, body: serde_json::Value| {
        http("POST", url, api_key, Some(&body.to_string())).await
    };
    let new_task = async |title: &str| {
        let (status, body) = post(&tasks, serde_json::json!({"title": title, "points": 3})).await;
        if status == 201 {
            Ok(data_id(&body))
        } else {
            Err(format!("create task answered {status}: {body}"))
        }
    };
    let grade_each = async |list: Vec<serde_json::Value>| {
        let holder = new_task("the list").await?;
        settle().await;
        let mark = counter.mark();
        let url = format!("{tasks}/{holder}/actions/grade_each");
        let (status, body) = post(&url, serde_json::json!({ "tasks": list })).await;
        settle().await;
        if status != 200 {
            return Err(format!("grade_each answered {status}: {body}"));
        }
        let answer: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let memo = answer["data"]["memo"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        Ok::<_, String>((memo, counter.since(mark)))
    };
    let stored = async |id: &str| {
        let (_, body) = http("GET", &format!("{tasks}/{id}"), api_key, None).await;
        serde_json::from_str::<serde_json::Value>(&body)
            .map(|v| v["data"]["grade"].as_str().unwrap_or("none").to_string())
            .map_err(|e| e.to_string())
    };
    for count in [2, 10] {
        // Every other task shares its title, so its grade differs.
        let shared = format!("shared-{count}");
        let mut ids = Vec::new();
        let mut wanted = Vec::new();
        for n in 0..count {
            let alone = n % 2 == 1;
            let title = if alone {
                format!("alone-{count}-{n}")
            } else {
                shared.clone()
            };
            ids.push(new_task(&title).await?);
            wanted.push(if alone || count == 2 { "quiet" } else { "busy" });
        }
        let list = ids.iter().map(|id| serde_json::json!({"id": id})).collect();
        let (memo, report) = grade_each(list).await?;
        reports.insert(format!("decide-{count}"), report);
        if memo != wanted.join(",") {
            return Err(format!("{count} tasks: wanted {wanted:?}, got {memo}"));
        }
        for (id, grade) in ids.iter().zip(&wanted) {
            // The single op answers the same.
            if stored(id).await? != *grade {
                return Err(format!("task {id} was not saved as {grade}"));
            }
            let url = format!("{tasks}/{id}/actions/grade");
            let (_, body) = post(&url, serde_json::json!({})).await;
            expect_grade(&body, grade, "the single op agrees")?;
        }
    }

    // Refusals: a record nobody can see, a body that does not decode, and a
    // write the database refuses. The others are decided and saved; a body's
    // new title reaches the read model.
    let sql = async |statement: &str| {
        codegraph_ops::db::psql_query(db, statement)
            .await
            .map_err(|e| format!("{statement}: {e}"))
    };
    sql(
        "CREATE FUNCTION time.refuse_task() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF NEW.title = 'refused' AND NEW.grade IS NOT NULL THEN \
         RAISE EXCEPTION 'no grade for this one' USING ERRCODE = '23514'; END IF; \
         RETURN NEW; END $$; \
         CREATE TRIGGER refuse_task BEFORE UPDATE ON time.task \
         FOR EACH ROW EXECUTE FUNCTION time.refuse_task();",
    )
    .await?;
    let first = new_task("first").await?;
    let undecodable = new_task("undecodable").await?;
    let refused = new_task("refused").await?;
    let renamed = new_task("renamed").await?;
    let list = vec![
        serde_json::json!({"id": first}),
        serde_json::json!({"id": uuid::Uuid::from_u128(7)}),
        serde_json::json!({"id": undecodable, "body": {"memo": {"not": "text"}}}),
        serde_json::json!({"id": refused}),
        serde_json::json!({"id": renamed, "body": {"title": "shared-10"}}),
    ];
    let (memo, _) = grade_each(list).await?;
    sql("DROP TRIGGER refuse_task ON time.task; DROP FUNCTION time.refuse_task();").await?;
    let codes: Vec<&str> = memo.split(',').collect();
    if codes.len() != 5
        || codes[0] != "quiet"
        || codes[4] != "busy"
        || codes[1..4]
            .iter()
            .any(|c| ["quiet", "busy", ""].contains(c))
    {
        return Err(format!("one answer per task, refusals by code: {memo}"));
    }
    for (id, grade) in [
        (&first, "quiet"),
        (&undecodable, "none"),
        (&refused, "none"),
        (&renamed, "busy"),
    ] {
        let found = stored(id).await?;
        if found != grade {
            return Err(format!("task {id}: wanted {grade}, stored {found}"));
        }
    }

    // Read before any is written, so one record cannot be asked twice.
    let twice = serde_json::json!({"tasks": [{"id": first}, {"id": first}]});
    let (status, _) = post(&format!("{tasks}/{first}/actions/grade_each"), twice).await;
    if status != 500 {
        return Err(format!("the same task twice answered {status}"));
    }
    Ok(())
}

/// A checked-SQL read, for the document check: the answer, then a 422.
async fn drive_checked_sql(base: &str, api_key: &str) -> Result<(), String> {
    let facts = format!("{base}/task/actions/facts");
    for (body, wanted) in [(r#"{"title":"alpha"}"#, 200), ("{}", 422)] {
        let (status, answer) = http("POST", &facts, api_key, Some(body)).await;
        if status != wanted {
            return Err(format!("facts {body} answered {status}: {answer}"));
        }
    }
    Ok(())
}

/// A record found by its own business id (issue #1161), which the entity's
/// `filter_fields` does not name: that record alone, and none for another
/// organization.
async fn drive_business_id(base: &str, api_key: &str, other_org_key: &str) -> Result<(), String> {
    let rooms = format!("{base}/room");
    let mut ids = Vec::new();
    let numbers = ["c1", "c2"].map(|n| format!("00000000-0000-4000-8000-0000000000{n}"));
    for number in &numbers {
        let room = format!(r#"{{"room_number":"{number}","name":"a room"}}"#);
        let (status, body) = http("POST", &rooms, api_key, Some(&room)).await;
        if status != 201 {
            return Err(format!("create room answered {status}: {body}"));
        }
        ids.push(data_id(&body));
    }
    let found = format!(
        "{rooms}?page=0&page_size=1&filter[room_number]={}",
        numbers[1]
    );
    for (key, wanted) in [(api_key, vec![ids[1].as_str()]), (other_org_key, vec![])] {
        let (status, body) = http("GET", &found, key, None).await;
        let answer: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let rows = answer["data"].as_array().map_or(&[][..], Vec::as_slice);
        let rows: Vec<&str> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
        if status != 200 || rows != wanted {
            return Err(format!(
                "the room list answered {status}, not {wanted:?}: {body}"
            ));
        }
    }
    Ok(())
}

/// Decision previews, for the document check: each documented refusal and the
/// answer to a good override. The first sends one value of the wrong type.
async fn drive_previews(leg: Leg, base: &str, api_key: &str) -> Result<(), String> {
    let mut previews = vec![(
        "run",
        r#"{"title":"march","run_status":"Draft","total":5}"#,
        "preview_band",
        vec![
            (r#"{"total":"many"}"#, 422),
            ("[]", 422),
            ("{", 400),
            (r#"{"total":250}"#, 200),
            ("{}", 200),
        ],
    )];
    if leg.is_worker() {
        previews.push((
            "task",
            r#"{"title":"alpha","points":3}"#,
            "preview_grade",
            vec![
                // The read model's parameter is text and never null.
                (r#"{"title":5}"#, 422),
                (r#"{"title":null}"#, 422),
                (r#"{"title":"solo"}"#, 200),
            ],
        ));
    }
    // An enum serves no routes (issue #1138), so the document has none to
    // compare this answer with.
    let (status, body) = http("POST", &format!("{base}/run-status"), api_key, Some("{}")).await;
    EXCHANGES.lock().unwrap().pop();
    if status != 404 {
        return Err(format!("POST /run-status answered {status}: {body}"));
    }
    for (segment, record, op, requests) in previews {
        let (status, body) =
            http("POST", &format!("{base}/{segment}"), api_key, Some(record)).await;
        if status != 201 {
            return Err(format!("create {segment} answered {status}: {body}"));
        }
        let item = format!("{base}/{segment}/{}", data_id(&body));
        // A single read ignores a list's parameters (issue #1138).
        let url = format!("{item}?page=1&page_size=5&sort=title&filter[title]=x");
        let (status, body) = http("GET", &url, api_key, None).await;
        if status != 200 {
            return Err(format!("GET {url} answered {status}: {body}"));
        }
        for (request, wanted) in requests {
            for method in ["POST", "QUERY"] {
                let url = format!("{item}/actions/{op}");
                let (status, answer) = http(method, &url, api_key, Some(request)).await;
                if status != wanted {
                    return Err(format!(
                        "{method} {op} {request} answered {status}: {answer}"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The document the leg's app serves: the monolith's own, or the one the
/// workers' gateway embeds, which the generated dump crate writes.
async fn served_document(
    leg: Leg,
    output: &Path,
    base: &str,
    api_key: &str,
    cornucopia_url: &str,
) -> Result<serde_json::Value, String> {
    if !leg.is_worker() {
        let origin = base.trim_end_matches(&format!("/api/v1/{DOMAIN}"));
        let (status, body) = http(
            "GET",
            &format!("{origin}/api-docs/openapi.json"),
            api_key,
            None,
        )
        .await;
        // The document does not describe itself.
        EXCHANGES.lock().unwrap().pop();
        return serde_json::from_str(&body).map_err(|e| format!("openapi.json {status}: {e}"));
    }
    let workers = output.join("workers");
    let package = worker_package(output).replace(&format!("-{DOMAIN}"), "-openapi");
    let out = tokio::process::Command::new("cargo")
        .args(["run", "--quiet", "-p", &package])
        .current_dir(&workers)
        .env("CORNUCOPIA_DATABASE_URL", cornucopia_url)
        .env("CARGO_TARGET_DIR", leg.target_dir())
        .env("CARGO_INCREMENTAL", "0")
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "the OpenAPI dump failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let text =
        fs::read_to_string(workers.join("gateway/openapi.json")).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// Every answer the leg gave, checked against the document it serves.
fn check_answers(leg: Leg, document: serde_json::Value) -> Result<(), String> {
    let mut conformance = Conformance::new(document);
    let mut wrong = std::collections::BTreeSet::new();
    let exchanges = std::mem::take(&mut *EXCHANGES.lock().unwrap());
    for mut exchange in exchanges {
        if leg.is_worker() {
            // The gateway serves the worker's `/task` as `/api/v1/time/task`.
            exchange.path = format!("/api/v1/{DOMAIN}{}", exchange.path);
        }
        if let Err(e) = conformance.check(&exchange) {
            wrong.insert(e);
        }
    }
    let mut wanted = vec![
        ("time_timecard_create", 201),
        ("time_timecard_get_by_id", 200),
        ("time_timecard_list", 200),
        ("time_timecard_update", 200),
        ("time_document_action_rename", 200),
        ("time_run_action_calculate", 202),
        ("time_run_action_preview_band", 200),
        ("time_run_action_preview_band", 422),
        ("time_run_action_preview_band", 400),
        ("time_leave_workflow_transition", 200),
        ("time_leave_workflow_transition", 202),
        ("time_leave_workflow_transition", 409),
    ];
    for decision in [
        "time_leave_workflow_approve",
        "time_leave_workflow_reject",
        "time_leave_workflow_delegate",
    ] {
        wanted.extend([200, 404, 409].map(|status| (decision, status)));
    }
    wanted.extend([200, 202, 403, 404, 409].map(|status| ("time_operation_cancel", status)));
    if leg.is_worker() {
        wanted.push(("time_task_action_facts", 200));
        wanted.push(("time_task_action_grade", 200));
        wanted.push(("time_task_action_preview_grade", 200));
        wanted.push(("time_task_action_preview_grade", 422));
    }
    for (id, status) in wanted {
        if !conformance.checked.contains(&(id.to_string(), status)) {
            wrong.insert(format!("no {status} of `{id}` was checked"));
        }
    }
    if wrong.is_empty() {
        println!(
            "{}: {} kinds of answer match the document",
            leg.name(),
            conformance.checked.len()
        );
        Ok(())
    } else {
        Err(format!(
            "the served document is wrong about:\n{}",
            wrong.into_iter().collect::<Vec<_>>().join("\n")
        ))
    }
}

/// The decided `grade` of a decision action's response.
fn expect_grade(body: &str, grade: &str, why: &str) -> Result<(), String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("non-JSON decision body ({e}): {body}"))?;
    match value["data"]["grade"].as_str() {
        Some(found) if found == grade => Ok(()),
        found => Err(format!(
            "{why}: expected grade `{grade}`, got {found:?}: {body}"
        )),
    }
}

async fn measure(leg: Leg) -> Result<Measured, String> {
    let base = resolve_base_target()
        .await
        .map_err(|e| format!("postgres: {e}"))?;
    let output = generate(leg).await;
    let db = GateDb::create(base).await?;
    let result = async {
        db.apply_prelude().await?;
        let db_url = db.url();
        let scratch = codegraph_ops::pg::PgTarget::from_url(&db_url)
            .map_err(|e| format!("scratch target: {e}"))?;
        apply_pgmq_band(&db, &scratch, &output).await?;
        // The functional pgmq stand-in's queue tables and sequences are the
        // admin's; the domain event triggers send as app_user (the
        // `ddd_lifecycle_runtime_tests` grant).
        db.exec_as_admin(
            "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA pgmq TO app_user; \
             GRANT SELECT, INSERT ON ALL TABLES IN SCHEMA pgmq TO app_user;",
        )
        .await?;
        let emails = PEOPLE.map(|(role, _)| format!("{role}@example.test"));
        let mut personas = vec![personas::Persona {
            user: MEMBER,
            email: "background@example.test",
            role: "member",
        }];
        personas.extend(
            PEOPLE
                .iter()
                .zip(&emails)
                .map(|((role, user), email)| personas::Persona { user, email, role }),
        );
        personas::install_personas(
            &db,
            &scratch,
            &output.join("migrations"),
            "Statement Count",
            &personas,
        )
        .await?;
        let api_key = db.provision_api_key().await?;
        let other_org_key = other_org_api_key(&scratch).await?;

        let (bin, warnings) = match leg {
            Leg::Monolith | Leg::MonolithFns => (
                axum_server::build_app(
                    &output.join("Cargo.toml"),
                    &output,
                    &leg.target_dir(),
                    &leg.logs_dir(),
                    "app",
                )?,
                Default::default(),
            ),
            Leg::Worker | Leg::WorkerFns => build_worker(leg, &output, &db_url)?,
        };

        // `localhost` can resolve to ::1 first while Postgres listens on
        // 127.0.0.1 only: take the first address that accepts.
        let mut upstream = None;
        for addr in tokio::net::lookup_host(format!("{}:{}", scratch.host, scratch.port))
            .await
            .map_err(|e| format!("resolve postgres: {e}"))?
        {
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                upstream = Some(addr);
                break;
            }
        }
        let upstream = upstream.ok_or("no resolved postgres address accepts connections")?;
        let counter = StatementCounter::start(upstream)
            .await
            .map_err(|e| format!("start the counter: {e}"))?;
        let proxied = counter.proxied_url(&db_url);
        let server = axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", proxied.as_str()),
                ("SUPABASE_JWT_SECRET", JWT_SECRET),
                ("APP_NAME", "statement-count-gate"),
                ("OPERATION_JOB_POLL_SECS", "1"),
            ],
            &format!("statement-count-{}", leg.name()),
            &leg.logs_dir(),
        )
        .await?;
        let base = api_base(leg, server.port);
        EXCHANGES.lock().unwrap().clear();
        let reports = async {
            let (mut reports, mut bodies) =
                drive(leg, &counter, &base, &api_key, &other_org_key).await?;
            manual_ops::ManualCtx {
                counter: &counter,
                base: &base,
                db: &scratch,
                api_key: &api_key,
                other_org_key: &other_org_key,
                member_jwt: &personas::mint_jwt(JWT_SECRET, MEMBER),
                member: MEMBER,
            }
            .drive(&mut reports, &mut bodies)
            .await
            .map_err(|e| format!("hand-written operations: {e}"))?;
            if leg == Leg::WorkerFns {
                drive_decisions(&counter, &base, &scratch, &api_key, &mut reports)
                    .await
                    .map_err(|e| format!("a decision on many records: {e}"))?;
            }
            workflow::drive(&base, &api_key)
                .await
                .map_err(|e| format!("workflow: {e}"))?;
            drive_workflow_as_app_user(leg, &bin, &scratch, &api_key)
                .await
                .map_err(|e| format!("workflow as app_user: {e}"))?;
            if leg.is_worker() {
                drive_checked_sql(&base, &api_key).await?;
            }
            drive_previews(leg, &base, &api_key).await?;
            drive_business_id(&base, &api_key, &other_org_key).await?;
            let document = served_document(leg, &output, &base, &api_key, &db_url).await?;
            check_answers(leg, document)?;
            Ok::<_, String>((reports, bodies))
        }
        .await;
        drop(server);
        let (reports, bodies) = reports?;
        if counter.encrypted_connections() > 0 {
            return Err(format!(
                "{} connection(s) negotiated TLS through the counter and could not be counted",
                counter.encrypted_connections()
            ));
        }
        // A request that reached no statement is a broken measurement (the
        // app bypassed the proxy), never a zero.
        if let Some((op, _)) = reports.iter().find(|(_, r)| r.statement_count() == 0) {
            return Err(format!(
                "`{op}` recorded no statement: the app bypassed the counter"
            ));
        }
        Ok(Measured {
            reports,
            bodies,
            warnings,
        })
    }
    .await;
    db.cleanup().await;
    result
}

/// The workflow drive again, on a second process of the same build that
/// serves as `app_user`. A worker then reads the approval steps under
/// row-level security (the policy 0018 adds); the monolith's workflow
/// service keeps the owner connection.
async fn drive_workflow_as_app_user(
    leg: Leg,
    bin: &Path,
    db: &codegraph_ops::pg::PgTarget,
    api_key: &str,
) -> Result<(), String> {
    // The password the generated 0002 gives the role.
    let app_url = format!(
        "postgres://app_user:app_user_pass@{}:{}/{}",
        db.host, db.port, db.db
    );
    let owner_url = db.url();
    // The monolith migrates as the owner and serves as `app_user`; a worker
    // has one connection.
    let mut envs = vec![
        ("SUPABASE_JWT_SECRET", JWT_SECRET),
        ("APP_NAME", "statement-count-gate"),
    ];
    if leg.is_worker() {
        envs.push(("DATABASE_URL", app_url.as_str()));
    } else {
        envs.push(("DATABASE_URL", owner_url.as_str()));
        envs.push(("APP_DATABASE_URL", app_url.as_str()));
    }
    let server = axum_server::boot_server(
        bin,
        &envs,
        &format!("statement-count-{}-app-user", leg.name()),
        &leg.logs_dir(),
    )
    .await?;
    workflow::drive(&api_base(leg, server.port), api_key).await
}

/// A wildcard key of a second organization (the cross-tenant read).
async fn other_org_api_key(target: &codegraph_ops::pg::PgTarget) -> Result<String, String> {
    let out = codegraph_ops::db::psql_query(
        target,
        "SELECT public.create_api_key('00000000-0000-0000-0000-000000000002'::uuid, \
         'statement-count-other-org', \
         '[{\"entity_type\":\"*\",\"entity_id\":\"*\",\"action\":\"*\"}]'::jsonb)::text;",
    )
    .await
    .map_err(|e| e.to_string())?;
    let value: serde_json::Value = serde_json::from_str(out.trim())
        .map_err(|e| format!("create_api_key returned non-JSON ({e}): {out}"))?;
    value
        .get("key")
        .and_then(|k| k.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("create_api_key returned no key: {out}"))
}

fn gate_prerequisites() -> Result<(), String> {
    for tool in ["psql", "cargo", "curl"] {
        if !have_tool(tool) {
            return Err(format!("`{tool}` is not installed"));
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live gate: needs Postgres and cold builds of the generated monolith and worker"]
async fn statement_counts_stay_within_the_baseline() {
    if let Err(reason) = gate_prerequisites() {
        println!("SKIPPING statement_count_runtime_tests: {reason}");
        return;
    }
    if resolve_base_target().await.is_err() {
        println!("SKIPPING statement_count_runtime_tests: no reachable postgres");
        return;
    }

    let mut measured = Baseline::new();
    let mut failures = Vec::new();
    let mut get_bodies = BTreeMap::new();
    let mut warnings = BTreeMap::new();
    for leg in LEGS {
        let Measured {
            reports,
            bodies,
            warnings: leg_warnings,
        } = measure(leg)
            .await
            .unwrap_or_else(|e| panic!("the {} leg failed: {e}", leg.name()));
        let bodies: BTreeMap<String, serde_json::Value> = bodies
            .iter()
            .map(|(op, body)| (op.clone(), normalize_body(body)))
            .collect();
        get_bodies.insert(leg.name(), bodies);
        warnings.insert(leg.name(), leg_warnings);
        for (op, report) in reports {
            let report = report.without(is_background);
            println!(
                "{} {op}: {} statements, {} flights\n{}",
                leg.name(),
                report.statement_count(),
                report.flights,
                report.render()
            );
            measured.insert(
                (leg.name().to_string(), op),
                (report.statement_count(), report.flights),
            );
        }
    }
    // A body's bulk writes cost the same for 2 records as for 10 (#1115).
    for leg in [Leg::MonolithFns, Leg::WorkerFns] {
        let count = |op: &str| measured[&(leg.name().to_string(), op.to_string())].0;
        assert_eq!(
            count("manual-2"),
            count("manual-10"),
            "{}: a hand-written operation's statements grow with its records",
            leg.name()
        );
    }
    // So does a decision op on many records.
    let decide = |op: &str| measured[&(Leg::WorkerFns.name().to_string(), op.to_string())].0;
    assert_eq!(
        decide("decide-2"),
        decide("decide-10"),
        "a decision op's statements grow with its records"
    );
    for leg in LEGS {
        gate_reset::reclaim_build_cache_on_ci(&leg.target_dir());
    }
    // The statement functions add no compiler warning to the generated
    // worker (the expanded worker's own warnings predate #1091).
    let added: Vec<&String> = warnings[Leg::WorkerFns.name()]
        .difference(&warnings[Leg::Worker.name()])
        .collect();
    assert!(
        added.is_empty(),
        "the statement-function worker adds compiler warnings: {added:#?}"
    );
    // The statement functions answer exactly what the expanded path does,
    // on both providers.
    for (expanded, fns) in [
        (Leg::Worker, Leg::WorkerFns),
        (Leg::Monolith, Leg::MonolithFns),
    ] {
        for (op, body) in &get_bodies[expanded.name()] {
            assert_eq!(
                &get_bodies[fns.name()][op],
                body,
                "the {} `{op}` differs from the {} `{op}`",
                fns.name(),
                expanded.name()
            );
        }
    }

    if std::env::var_os("STATEMENT_COUNT_BLESS").is_some() {
        fs::create_dir_all(baseline_path().parent().unwrap()).unwrap();
        fs::write(baseline_path(), render_baseline(&measured)).unwrap();
        println!("blessed {}", baseline_path().display());
        return;
    }
    let baseline = parse_baseline(&fs::read_to_string(baseline_path()).expect("the baseline"))
        .expect("the baseline parses");
    for (key, (statements, flights)) in &measured {
        let Some(&(max_statements, max_flights)) = baseline.get(key) else {
            failures.push(format!("{} {}: no baseline line", key.0, key.1));
            continue;
        };
        let slack = flight_slack(&key.0);
        if *statements > max_statements || *flights > max_flights + slack {
            failures.push(format!(
                "{} {}: {statements} statements / {flights} flights exceeds the baseline \
                 {max_statements} / {max_flights}",
                key.0, key.1
            ));
        } else if *statements < max_statements || *flights + slack < max_flights {
            println!(
                "note: {} {} now costs {statements} / {flights}, below the baseline \
                 {max_statements} / {max_flights} — tighten it (STATEMENT_COUNT_BLESS=1)",
                key.0, key.1
            );
        }
    }
    assert!(
        failures.is_empty(),
        "statement counts regressed:\n{}",
        failures.join("\n")
    );
}
