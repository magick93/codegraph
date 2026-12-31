//! Decision chains and multi-input read models (issue #987), through
//! `driver::run` over a small payroll design on the cornucopia provider.
//!
//! 1. Rule 13 (pherolang#511, #987 item 9): a `logic table` reads an
//!    information-required decision's result (`awe.amount`, `owp`), so a
//!    whole chain compiles and is ONE decision service — one `apply` in the
//!    handler.
//! 2. Chained `invokes` (#987 item 1): a later entry of the same op reads an
//!    earlier entry's output through the decision context.
//! 3. One read model, several inputs (#987 item 3): a single-row checked
//!    SQL read model whose DTO members are named after DMN inputs feeds all
//!    of them — across `invokes` entries — with one statement.

use std::fs;
use std::path::{Path, PathBuf};

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.pay]
label = "Pay"
schema_dir = "pay"
postgres_schema = "pay"
"#;

const PROFILES_TOML: &str = r#"
[profiles.pay.meta]
name = "pay"
version = "1.0.0"
description = "decision chains on cornucopia"

[profiles.pay.features]
persistence_provider = "cornucopia"
deployment_topology = "monolith"

[profiles.pay.api]
generators = [
    "ddl", "cornucopia_queries", "cornucopia_repo", "dto", "repository",
    "command", "query", "handler", "domain_types_dto", "errors", "router",
    "cornucopia_config", "domain_types_scaffold", "codelist", "dto_boundaries",
]
output = "generated/"
"#;

const PAY_MOX: &str = r#"package demo.pay

type TimesheetNo wraps String

class Timesheet {
    id readonly TimesheetNo timesheetNo
    double hours
    double rate
    double bonus
    double[0..1] greaterOf
    String[0..1] band
    double[0..1] extra
    String[0..1] flagged
}
"#;

/// Rule 13: `greater_of` reads `awe.amount` and `owp` — one service.
const HOLIDAY_DMN: &str = r#"
decision_model Holiday {
    inputs { hours: double; rate: double; bonus: double; }
    decisions {
        decision awe {
            outputs { amount: double; method: string; }
            logic table "./tables/awe.md"
        }
        decision owp {
            output double;
            logic table "./tables/owp.md"
        }
        decision greater_of {
            output double;
            logic table "./tables/greater.md"
        }
    }
    requirements {
        information {
            awe requires hours;
            awe requires rate;
            owp requires bonus;
            greater_of requires awe;
            greater_of requires owp;
        }
    }
    services {
        service greater_of_service {
            inputs { hours rate bonus }
            outputs { greater_of }
            encapsulates { awe owp greater_of }
        }
        service awe_service {
            inputs { hours rate }
            outputs { awe }
            encapsulates { awe }
        }
    }
}
"#;

const AWE_TABLE: &str = "\
| U | hours | rate | amount | method |
|:-:|:-----:|:----:|:------:|:------:|
|   |  `i`  | `i`  |  `o`   |  `o`   |
| 1 |   -   |  -   | hours * rate | \"weekly\" |
";

const OWP_TABLE: &str = "\
| U | bonus | owp |
|:-:|:-----:|:---:|
|   |  `i`  | `o` |
| 1 |   -   | bonus * 10 |
";

const GREATER_TABLE: &str = "\
| U | awe.amount | owp | greater |
|:-:|:----------:|:---:|:-------:|
|   |    `i`     | `i` |   `o`   |
| 1 |  >= owp    |  -  | awe.amount |
| 2 |  < owp     |  -  | owp |
";

/// Reads `amount`, which is `awe_service`'s output and no field.
const BAND_DMN: &str = r#"
decision_model Band {
    inputs { amount: double; }
    decisions {
        decision band {
            output string;
            logic table "./tables/band.md"
        }
    }
    requirements {
        information {
            band requires amount;
        }
    }
    services {
        service band_service {
            inputs { amount }
            outputs { band }
            encapsulates { band }
        }
    }
}
"#;

const BAND_TABLE: &str = "\
| U | amount | band |
|:-:|:------:|:----:|
|   |  `i`   | `o`  |
| 1 | >= 1000 | \"high\" |
| 2 | < 1000  | \"low\" |
";

/// Two services over `overtime` / `allowance`, which one read model feeds.
const EXTRAS_DMN: &str = r#"
decision_model Extras {
    inputs { overtime: double; allowance: double; }
    decisions {
        decision extra {
            output double;
            logic table "./tables/extra.md"
        }
        decision flagged {
            output string;
            logic table "./tables/flagged.md"
        }
    }
    requirements {
        information {
            extra requires overtime;
            extra requires allowance;
            flagged requires overtime;
        }
    }
    services {
        service extra_service {
            inputs { overtime allowance }
            outputs { extra }
            encapsulates { extra }
        }
        service flag_service {
            inputs { overtime }
            outputs { flagged }
            encapsulates { flagged }
        }
    }
}
"#;

const EXTRA_TABLE: &str = "\
| U | overtime | allowance | extra |
|:-:|:--------:|:---------:|:-----:|
|   |   `i`    |    `i`    |  `o`  |
| 1 |    -     |     -     | overtime + allowance |
";

const FLAGGED_TABLE: &str = "\
| U | overtime | flagged |
|:-:|:--------:|:-------:|
|   |   `i`    |   `o`   |
| 1 | > 10     | \"yes\" |
| 2 | <= 10    | \"no\" |
";

const FACTS_SQL: &str = "SELECT t.hours AS overtime, t.bonus AS allowance\nFROM pay.timesheet t\nWHERE t.timesheet_no = :timesheetNo;\n";

const PAY_DDD: &str = r#"import "pay.mox";
import "rules/holiday.dmn";
import "rules/band.dmn";
import "rules/extras.dmn";

application Pay {
    base demo.pay
    module timesheets {
        entity Timesheet repository TimesheetRepository {
            findById;
            save;
            TimesheetFacts facts(TimesheetNo timesheetNo) sql "queries/facts.sql";
        }

        dto TimesheetFacts {
            double overtime;
            double allowance;
        }

        service TimesheetService {
            inject TimesheetRepository;
            inject decision greater_of_service;
            inject decision awe_service;
            inject decision band_service;
            inject decision extra_service;
            inject decision flag_service;
            holiday => TimesheetRepository.save invokes greater_of_service;
            grade => TimesheetRepository.save invokes awe_service, band_service;
            extras => TimesheetRepository.save invokes extra_service, flag_service;
        }
    }
}
"#;

/// Write the design into `root` (with `ddd` in place of [`PAY_DDD`]) and
/// run the pipeline.
async fn generate(root: &Path, ddd: &str) -> codegraph::error::Result<PathBuf> {
    generate_with(root, ddd, PROFILES_TOML).await
}

/// [`generate`] with `profiles` in place of [`PROFILES_TOML`].
async fn generate_with(
    root: &Path,
    ddd: &str,
    profiles: &str,
) -> codegraph::error::Result<PathBuf> {
    generate_full(root, ddd, profiles, DOMAINS_TOML).await
}

/// [`generate_with`] with `domains` in place of [`DOMAINS_TOML`].
async fn generate_full(
    root: &Path,
    ddd: &str,
    profiles: &str,
    domains: &str,
) -> codegraph::error::Result<PathBuf> {
    fs::write(root.join("domains.toml"), domains).unwrap();
    fs::write(root.join("profiles.toml"), profiles).unwrap();
    fs::write(root.join("pay.mox"), PAY_MOX).unwrap();
    fs::write(root.join("pay.ddd"), ddd).unwrap();
    let rules = root.join("rules");
    fs::create_dir_all(rules.join("tables")).unwrap();
    for (name, text) in [
        ("holiday.dmn", HOLIDAY_DMN),
        ("band.dmn", BAND_DMN),
        ("extras.dmn", EXTRAS_DMN),
        ("tables/awe.md", AWE_TABLE),
        ("tables/owp.md", OWP_TABLE),
        ("tables/greater.md", GREATER_TABLE),
        ("tables/band.md", BAND_TABLE),
        ("tables/extra.md", EXTRA_TABLE),
        ("tables/flagged.md", FLAGGED_TABLE),
    ] {
        fs::write(rules.join(name), text).unwrap();
    }
    fs::create_dir_all(root.join("queries")).unwrap();
    fs::write(root.join("queries/facts.sql"), FACTS_SQL).unwrap();
    let output = root.join("generated");
    let mox = vec![root.join("pay.mox")];
    let ddd = vec![root.join("pay.ddd")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &root.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox,
            ddd_files: &ddd,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: "pay",
            profiles_config_path: Some(root.join("profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await?;
    Ok(output)
}

fn read(root: &Path, rel: &str) -> String {
    let path = root.join(rel);
    fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{rel} must be generated ({e}): {}", path.display()))
}

/// The body of the generated exec fn for `op`.
fn exec_fn<'a>(handler: &'a str, op: &str) -> &'a str {
    let tail = handler
        .split(&format!("pub async fn service_op_{op}_exec"))
        .nth(1)
        .unwrap_or_else(|| panic!("no exec fn for `{op}`:\n{handler}"));
    tail.split("\npub async fn ").next().unwrap()
}

#[tokio::test]
async fn decision_chains_and_multi_input_read_models_generate() {
    let root = tempfile::tempdir().unwrap();
    let output = generate(root.path(), PAY_DDD)
        .await
        .expect("the decision-chain design generates");
    let handler = read(&output, "src/api/pay/timesheet_handler.rs");

    // Rule 13 (#987 item 9): the whole chain is one service, one call.
    let holiday = exec_fn(&handler, "holiday");
    assert_eq!(holiday.matches("decisions::apply(").count(), 1, "{holiday}");
    assert!(
        holiday.contains("&[(\"greater_of\", \"greater_of\", \"greater_of\")]"),
        "the chain's top decision binds `greaterOf`: {holiday}"
    );
    assert!(!holiday.contains("decisions::export("), "{holiday}");

    // Chained invokes (#987 item 1): `band_service` reads `awe_service`'s
    // `amount`, which no field holds.
    let grade = exec_fn(&handler, "grade");
    for needle in [
        "let evaluated = crate::domain::pay::decisions::apply(",
        "crate::domain::pay::decisions::export(&mut decision_context, &evaluated, \
         &[(\"awe\", \"amount\", \"amount\")], true);",
        "\"band_service\",\n                &[(\"amount\", \"amount\")],",
    ] {
        assert!(grade.contains(needle), "`grade` lacks `{needle}`:\n{grade}");
    }
    let export = grade.find("decisions::export(").unwrap();
    let band = grade.find("\"band_service\"").unwrap();
    assert!(
        export < band,
        "the export precedes the later call:\n{grade}"
    );

    // One read model, several inputs (#987 item 3): `facts` is named after
    // no input; its members feed `overtime` and `allowance` of the first
    // call and `overtime` of the second — one statement.
    let extras = exec_fn(&handler, "extras");
    assert_eq!(
        extras
            .matches("state.pay_timesheet_queries.facts_in(")
            .count(),
        1,
        "the read model runs once per evaluation:\n{extras}"
    );
    for needle in [
        "context.insert(\"overtime\".to_string(), serde_json::to_value(row.as_ref().map(|row| row.overtime.clone())).unwrap_or_default());",
        "context.insert(\"allowance\".to_string(), serde_json::to_value(row.as_ref().map(|row| row.allowance.clone())).unwrap_or_default());",
        "\"flag_service\",\n                &[(\"overtime\", \"overtime\")],",
    ] {
        assert!(
            extras.contains(needle),
            "`extras` lacks `{needle}`:\n{extras}"
        );
    }
    let read = extras.find(".facts_in(").unwrap();
    let first = extras.find("\"extra_service\"").unwrap();
    assert!(read < first, "the read precedes the first call:\n{extras}");
}

/// Two read models supplying the same input fail the run before any tree
/// is written, with a refusal naming both (#987 item 3).
#[tokio::test]
async fn two_read_models_for_one_input_are_refused_by_name() {
    let root = tempfile::tempdir().unwrap();
    let ddd = PAY_DDD.replacen(
        "            TimesheetFacts facts(TimesheetNo timesheetNo) sql \"queries/facts.sql\";\n",
        "            TimesheetFacts facts(TimesheetNo timesheetNo) sql \"queries/facts.sql\";\n            TimesheetFacts moreFacts(TimesheetNo timesheetNo) sql \"queries/facts.sql\";\n",
        1,
    );
    assert_ne!(ddd, PAY_DDD, "the fixture anchor moved");
    generate(root.path(), &ddd)
        .await
        .expect_err("an input with two suppliers must fail the run");
    assert!(
        !root.path().join("generated/src").exists(),
        "no tree is written"
    );

    // The wording, through the seam the validation pass uses.
    let config = codegraph_config::config::parse_domain_config(&root.path().join("domains.toml"))
        .expect("domains.toml parses");
    let engine = codegraph_grafeo::GrafeoEngine::in_memory().unwrap();
    codegraph::ingest::mox_ingest::ingest_mox_files(
        &engine,
        &engine,
        &[root.path().join("pay.mox")],
        &config,
        &config.defaults.type_suffix,
    )
    .await
    .expect("the mox model ingests");
    codegraph::ingest::ddd_ingest::ingest_ddd_files(
        &engine,
        &engine,
        &[root.path().join("pay.ddd")],
        &config,
    )
    .await
    .expect("the design ingests");
    let refusals = codegraph_generate::ddd::service_ops::body_refusals(&engine, &config)
        .await
        .expect("the refusal seam runs");
    let refusal = refusals
        .iter()
        .find(|r| r.contains("several checked SQL read models"))
        .unwrap_or_else(|| panic!("no two-supplier refusal: {refusals:?}"));
    for needle in [
        "`TimesheetRepository.facts`",
        "`TimesheetRepository.moreFacts`",
    ] {
        assert!(
            refusal.contains(needle),
            "the refusal lacks `{needle}`: {refusal}"
        );
    }
}

/// Issue #1091 Phase 3: with `db_statement_functions` on, a decision op with
/// a checked-SQL read model loads its record and the read model in ONE
/// gather function call; ops without read models keep the plain load.
#[tokio::test]
async fn decision_ops_gather_their_read_models_with_statement_functions() {
    let root = tempfile::tempdir().unwrap();
    let profiles = PROFILES_TOML.replace(
        "deployment_topology = \"monolith\"\n",
        "deployment_topology = \"monolith\"\ndb_statement_functions = true\n",
    );
    assert_ne!(profiles, PROFILES_TOML, "the profile anchor moved");
    let output = generate_with(root.path(), PAY_DDD, &profiles)
        .await
        .expect("the design generates with statement functions");

    let queries = read(&output, "queries/pay/timesheet.sql");
    assert!(
        queries.contains("--! cg_gather_timesheet_extras (session, id) : (aggregate?)"),
        "{queries}"
    );
    assert!(
        !queries.contains("cg_gather_timesheet_holiday"),
        "{queries}"
    );
    let migration = fs::read_dir(output.join("migrations"))
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .contains("_statement_fns_pay_timesheet")
        })
        .map(|e| fs::read_to_string(e.path()).unwrap())
        .expect("the statement-function migration");
    for needle in [
        "\"cg_gather_timesheet_extras_v",
        "'rm_facts', (SELECT to_jsonb(r) FROM (",
        "(SELECT cg_rec.\"timesheet_no\" FROM \"pay\".\"timesheet\" AS cg_rec WHERE cg_rec.\"id\" = p_id)",
    ] {
        assert!(
            migration.contains(needle),
            "migration lacks `{needle}`:\n{migration}"
        );
    }

    let repository = read(&output, "src/domain/pay/timesheet/repository.rs");
    assert!(
        repository.contains("async fn gather_extras("),
        "{repository}"
    );
    assert!(
        repository.contains(
            "pub struct TimesheetExtrasGathered {\n    pub facts: Option<TimesheetFacts>,\n}"
        ),
        "{repository}"
    );
    let adapter = read(
        &output,
        "src/domain/pay/timesheet/cornucopia_repository_impl.rs",
    );
    assert!(adapter.contains("async fn gather_extras("), "{adapter}");
    let query = read(&output, "src/domain/pay/timesheet/query.rs");
    assert!(query.contains("pub async fn gather_extras_in("), "{query}");
    assert!(query.contains("tx.fn_write_conn(&mut fresh)"), "{query}");

    let handler = read(&output, "src/api/pay/timesheet_handler.rs");
    let extras = exec_fn(&handler, "extras");
    for needle in [
        "let (response, mut gathered) = state.pay_timesheet_queries",
        ".gather_extras_in(&unit, timesheet_id)",
        "let stored = decision_context.clone();",
        "gathered.facts.take()",
    ] {
        assert!(
            extras.contains(needle),
            "`extras` lacks `{needle}`:\n{extras}"
        );
    }
    let holiday = exec_fn(&handler, "holiday");
    assert!(!holiday.contains("gather"), "{holiday}");
    // Nothing here runs an op on many records.
    assert!(!handler.contains("service_ops_"), "{handler}");
    assert!(!queries.contains("cg_bulk_update"), "{queries}");
}

/// With statement functions on, a domain that holds a hand-written body
/// gains the many-record form of its decision ops: the single form's
/// decisions on records loaded in one statement and written in one.
#[tokio::test]
async fn a_domain_with_a_hand_written_body_runs_decision_ops_on_many_records() {
    let ddd = PAY_DDD.replace(
        "            extras => TimesheetRepository.save invokes extra_service, flag_service;\n",
        "            extras => TimesheetRepository.save invokes extra_service, flag_service;\n\
         \x20           calculate => TimesheetRepository.save;\n",
    );
    let profiles = PROFILES_TOML.replace(
        "deployment_topology = \"monolith\"\n",
        "deployment_topology = \"monolith\"\ndb_statement_functions = true\n",
    );
    let domains = format!(
        "{DOMAINS_TOML}\n[service_ops.\"TimesheetService.calculate\"]\nimplemented = \"manual\"\n"
    );
    let root = tempfile::tempdir().unwrap();
    let output = generate_full(root.path(), &ddd, &profiles, &domains)
        .await
        .expect("generates");

    let queries = read(&output, "queries/pay/timesheet.sql");
    for query in [
        "--! cg_gathers_timesheet_extras (session, ids) : (aggregate?)",
        "--! cg_gets_timesheet (session, ids) : (aggregate?)",
        "--! cg_bulk_update_timesheet (session, items) : (results)",
    ] {
        assert!(queries.contains(query), "no `{query}`:\n{queries}");
    }

    let handler = read(&output, "src/api/pay/timesheet_handler.rs");
    let part = |start: &str| {
        let from = &handler[handler
            .find(start)
            .unwrap_or_else(|| panic!("no `{start}`:\n{handler}"))..];
        &from[..from.find("\n}\n").expect("fn end")]
    };
    let decide = part("async fn service_ops_extras_decide(");
    for needle in ["decisions::apply(", "gathered.facts.take()"] {
        assert!(decide.contains(needle), "no `{needle}`:\n{decide}");
    }
    // It neither loads the record nor writes it.
    for absent in [
        "gather_extras_in(",
        "find_by_id_in(",
        "update_returning_in(",
    ] {
        assert!(!decide.contains(absent), "`{absent}`:\n{decide}");
    }
    let many = part("pub async fn service_ops_extras_in(");
    for once in [
        ".gathers_extras_in(unit, &ids)",
        ".update_all_returning_in(",
    ] {
        assert_eq!(many.matches(once).count(), 1, "`{once}`:\n{many}");
    }
    // An op without read models loads with the GET function; the
    // hand-written op itself has no many-record form.
    assert!(
        part("pub async fn service_ops_holiday_in(").contains(".find_all_by_id_in(unit, &ids)")
    );
    assert!(!handler.contains("service_ops_calculate_in"), "{handler}");

    // A thread keeps the engine it built.
    let decisions = read(&output, "src/domain/pay/decisions.rs");
    assert!(
        decisions.contains("shared_engine(index)?\n        .evaluate("),
        "{decisions}"
    );
}

/// Issue #1115 item 3: a hand-written operation that `invokes` decision
/// services gets no lowering; its domain module gains one typed function
/// per service for the body to call in process, and the body file's stub
/// names them. Item 2: the same body can read a many-row checked-SQL read
/// model on the request's unit.
#[tokio::test]
async fn a_manual_operation_calls_its_decision_services_in_process() {
    let ddd = PAY_DDD
        .replace(
            "            TimesheetFacts facts(TimesheetNo timesheetNo) sql \"queries/facts.sql\";\n",
            "            TimesheetFacts facts(TimesheetNo timesheetNo) sql \"queries/facts.sql\";\n\
             \x20           TimesheetFacts[] allFacts() sql \"queries/all_facts.sql\";\n",
        )
        .replace(
            "            extras => TimesheetRepository.save invokes extra_service, flag_service;\n",
            "            extras => TimesheetRepository.save invokes extra_service, flag_service;\n\
             \x20           calculate => TimesheetRepository.save invokes awe_service, band_service;\n",
        );
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("queries")).unwrap();
    fs::write(
        root.path().join("queries/all_facts.sql"),
        "SELECT t.hours AS overtime, t.bonus AS allowance\nFROM pay.timesheet t\nORDER BY t.timesheet_no;\n",
    )
    .unwrap();
    let mut domains = DOMAINS_TOML.to_string();
    domains.push_str("\n[service_ops.\"TimesheetService.calculate\"]\nimplemented = \"manual\"\n");
    let output = generate_full(root.path(), &ddd, PROFILES_TOML, &domains)
        .await
        .expect("the manual design generates");

    let handler = read(&output, "src/api/pay/timesheet_handler.rs");
    let calculate = exec_fn(&handler, "calculate");
    assert!(
        calculate.contains("crate::domain::pay::timesheet::manual_ops::calculate(&context"),
        "{calculate}"
    );
    assert!(
        !calculate.contains("decisions::apply("),
        "a hand-written body evaluates its services itself:\n{calculate}"
    );

    let decisions = read(&output, "src/domain/pay/decisions.rs");
    for needle in [
        "pub mod services {",
        "pub struct AweServiceInput {",
        "pub hours: f64,",
        "pub struct AweServiceAwe {",
        "pub fn awe_service(input: &AweServiceInput) -> Result<AweServiceOutput, DecisionError> {",
        "pub struct BandServiceInput {",
        "pub amount: f64,",
        "pub fn band_service(input: &BandServiceInput) -> Result<BandServiceOutput, DecisionError> {",
    ] {
        assert!(
            decisions.contains(needle),
            "decisions.rs lacks `{needle}`:\n{decisions}"
        );
    }
    // Services only generated ops invoke get no typed function.
    assert!(!decisions.contains("pub fn extra_service("), "{decisions}");

    let stub = read(&output, "src/domain/pay/timesheet/manual_ops.rs");
    for name in ["awe_service", "band_service"] {
        assert!(
            stub.contains(&format!(
                "/// - `crate::domain::pay::decisions::services::{name}`"
            )),
            "{stub}"
        );
    }

    // The many-row read model has its unit-of-work twin.
    let query = read(&output, "src/domain/pay/timesheet/query.rs");
    assert!(
        query.contains("pub async fn all_facts_in(&self, tx: &crate::uow::Tx<'_>) -> Result<Vec<"),
        "{query}"
    );
}

/// Without a hand-written body nothing gains the typed seam.
#[tokio::test]
async fn generated_ops_without_manual_bodies_get_no_typed_services() {
    let root = tempfile::tempdir().unwrap();
    let output = generate(root.path(), PAY_DDD).await.expect("generates");
    let decisions = read(&output, "src/domain/pay/decisions.rs");
    assert!(!decisions.contains("pub mod services"), "{decisions}");
}
