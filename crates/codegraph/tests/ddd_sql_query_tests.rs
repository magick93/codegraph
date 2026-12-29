//! DD10 checked SQL repository queries (pherolang#505) — the pipeline gate.
//!
//! pherolang checks a `sql "<path>"` operation without a schema (one
//! read-only statement, placeholders against parameters, projection against
//! the returned DTO). Codegraph owns the physical schema, so these tests pin
//! the half only it can do, through `driver::run`:
//!
//! 1. A read model that fits the schema lowers onto the cornucopia provider
//!    as an annotated query wrapping the authored statement, with an adapter
//!    that builds the DTO from each row, and a trait method returning it.
//! 2. A misspelled column, a column type that cannot fill its member, and a
//!    nullable column bound to a required member each FAIL the run with a
//!    named refusal before any tree is written.
//! 3. The SeaORM provider refuses a checked SQL read model by name.

use std::fs;
use std::path::{Path, PathBuf};

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ddd/sql")
        .join(rel)
}

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.crew]
label = "Crew"
schema_dir = "crew"
postgres_schema = "crew"
"#;

const PROFILES_TOML: &str = r#"
[profiles.crew.meta]
name = "crew"
version = "1.0.0"
description = "checked SQL read models on cornucopia"

[profiles.crew.features]
persistence_provider = "cornucopia"
deployment_topology = "monolith"

[profiles.crew.api]
generators = [
    "ddl", "cornucopia_queries", "cornucopia_repo", "dto", "repository",
    "command", "query", "handler", "domain_types_dto", "errors", "router",
    "cornucopia_config", "domain_types_scaffold", "codelist", "dto_boundaries",
    "hurl_contract",
]
output = "generated/"

[profiles.predto.meta]
name = "predto"
version = "1.0.0"
description = "a profile written before the dto_boundaries generator (issue #979)"

[profiles.predto.features]
persistence_provider = "cornucopia"
deployment_topology = "monolith"

[profiles.predto.api]
generators = [
    "ddl", "cornucopia_queries", "cornucopia_repo", "dto", "repository",
    "command", "query", "handler", "domain_types_dto", "errors", "router",
    "cornucopia_config", "domain_types_scaffold", "codelist",
]
output = "generated/"

[profiles.seaorm.meta]
name = "seaorm"
version = "1.0.0"
description = "checked SQL read models on SeaORM (refused)"

[profiles.seaorm.features]
persistence_provider = "sea_orm"
deployment_topology = "monolith"

[profiles.seaorm.api]
generators = ["ddl", "sea_orm_entity", "dto", "repository"]
output = "generated/"
"#;

/// Copy the fixture into `root`, with `history.sql` replaced by `sql` when
/// given, and run the pipeline under `profile`.
async fn generate(
    root: &Path,
    profile: &str,
    sql: Option<&str>,
) -> codegraph::error::Result<PathBuf> {
    let design = fs::read_to_string(fixture("crew.ddd")).unwrap();
    generate_design(root, profile, sql, &design).await
}

/// [`generate`] over a design text other than the fixture's.
async fn generate_design(
    root: &Path,
    profile: &str,
    sql: Option<&str>,
    design: &str,
) -> codegraph::error::Result<PathBuf> {
    fs::write(root.join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::write(root.join("profiles.toml"), PROFILES_TOML).unwrap();
    fs::copy(fixture("crew.mox"), root.join("crew.mox")).unwrap();
    fs::write(root.join("crew.ddd"), design).unwrap();
    fs::create_dir_all(root.join("queries")).unwrap();
    let history = match sql {
        Some(sql) => sql.to_string(),
        None => fs::read_to_string(fixture("queries/history.sql")).unwrap(),
    };
    fs::write(root.join("queries/history.sql"), history).unwrap();
    let output = root.join("generated");
    let mox = vec![root.join("crew.mox")];
    let ddd = vec![root.join("crew.ddd")];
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
            profile_name: profile,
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

/// The checked-SQL refusals for the fixture with `history.sql` replaced by
/// `sql`, through the seam the validation pass uses, so wording is pinned.
async fn refusals(sql: &str, cornucopia: bool) -> Vec<String> {
    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("domains.toml");
    fs::write(&config_path, DOMAINS_TOML).unwrap();
    fs::copy(fixture("crew.mox"), root.path().join("crew.mox")).unwrap();
    fs::copy(fixture("crew.ddd"), root.path().join("crew.ddd")).unwrap();
    fs::create_dir_all(root.path().join("queries")).unwrap();
    fs::write(root.path().join("queries/history.sql"), sql).unwrap();
    let config = codegraph_config::config::parse_domain_config(&config_path)
        .expect("fixture domains.toml parses");
    let engine = codegraph_grafeo::GrafeoEngine::in_memory().unwrap();
    codegraph::ingest::mox_ingest::ingest_mox_files(
        &engine,
        &engine,
        &[root.path().join("crew.mox")],
        &config,
        &config.defaults.type_suffix,
    )
    .await
    .expect("the mox fixture ingests");
    codegraph::ingest::ddd_ingest::ingest_ddd_files(
        &engine,
        &engine,
        &[root.path().join("crew.ddd")],
        &config,
    )
    .await
    .expect("the design is a valid pherolang model: pherolang's checks need no schema");
    codegraph_generate::ddd::repository_sql::sql_refusals(&engine, &config, cornucopia)
        .await
        .expect("the refusal seam runs")
}

fn history_sql() -> String {
    fs::read_to_string(fixture("queries/history.sql")).unwrap()
}

#[tokio::test]
async fn a_read_model_that_fits_the_schema_lowers_onto_cornucopia() {
    let root = tempfile::tempdir().unwrap();
    let output = generate(root.path(), "crew", None)
        .await
        .expect("the crew design generates");

    // The annotated query wraps the authored statement: placeholders are
    // renamed to their snake_case parameters in first-occurrence order, and
    // each column is cast to its member's type and hinted by optionality.
    let queries = read(&output, "queries/crew/employment.sql");
    assert!(
        queries.contains(
            "--! history_for_employment (worker_id, period_end, period_start) : \
             (effective_from, effective_to?, hourly_rate)\n"
        ),
        "the header binds in placeholder order and hints the optional member: {queries}"
    );
    assert!(
        queries.contains(
            "SELECT q.\"effective_from\"::date AS \"effective_from\", \
             q.\"effective_to\"::date AS \"effective_to\", \
             q.\"hourly_rate\"::float8 AS \"hourly_rate\"\nFROM (\n"
        ),
        "the outer select types every column from the DTO: {queries}"
    );
    assert!(
        queries.contains("        WHERE w.worker_no = :worker_id\n")
            && queries.contains("    WHERE effective_from < :period_end\n"),
        "the authored statement is embedded with snake_case placeholders: {queries}"
    );
    assert!(
        queries.contains(") AS q(\"effective_from\", \"effective_to\", \"hourly_rate\");\n"),
        "the column aliases are positional: {queries}"
    );
    assert!(
        !queries.contains(":workerId") && !queries.contains("ORDER BY effective_from;"),
        "no camelCase placeholder or inner terminator survives: {queries}"
    );

    // The trait declares the read model, returning the DTO.
    let trait_src = read(&output, "src/domain/crew/employment/repository.rs");
    assert!(
        trait_src.contains("use super::dto_response::EmploymentHistory;"),
        "{trait_src}"
    );
    assert!(
        trait_src.contains("/// Checked SQL read model `historyFor` (queries/history.sql),")
            && trait_src.contains("/// Read capability: ReadEmployment."),
        "{trait_src}"
    );
    assert!(
        trait_src.contains(
            "    async fn history_for(\n        &self,\n        db: &C,\n        \
             worker_id: uuid::Uuid,\n        period_start: chrono::NaiveDate,\n        \
             period_end: chrono::NaiveDate,\n    ) -> Result<Vec<EmploymentHistory>, \
             Box<dyn std::error::Error + Send + Sync>>;"
        ),
        "a sole-identity datatype parameter binds its column's Uuid: {trait_src}"
    );

    // The adapter binds and builds the DTO field by field.
    let impl_src = read(
        &output,
        "src/domain/crew/employment/cornucopia_repository_impl.rs",
    );
    assert!(
        impl_src.contains(
            "employment::history_for_employment().bind(db, &worker_id, &period_end, \
             &period_start).all().await.map_err(db_err)?;"
        ),
        "{impl_src}"
    );
    assert!(
        impl_src.contains(
            "                EmploymentHistory {\n                    \
             effective_from: row.effective_from,\n                    \
             effective_to: row.effective_to,\n                    \
             hourly_rate: row.hourly_rate,\n                }"
        ),
        "{impl_src}"
    );

    // The response module re-exports the DTO beside `EmploymentResponse`.
    let response = read(&output, "src/domain/crew/employment/dto_response.rs");
    assert!(
        response.contains("pub use domain_types::dto::employment::EmploymentHistory;"),
        "{response}"
    );
}

#[tokio::test]
async fn the_fixture_has_no_refusals() {
    assert_eq!(refusals(&history_sql(), true).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_misspelled_column_is_refused_by_name() {
    let sql = history_sql().replace("pr.hourly_rate\n", "pr.hourly_rat AS hourly_rate\n");
    assert_eq!(
        refusals(&sql, true).await,
        vec![
            "sql query `EmploymentRepository.historyFor` (queries/history.sql): Unknown column \
             'hourly_rat' in table 'crew.pay_rate' (line 8, column 22) [E201]"
                .to_string()
        ]
    );
}

#[tokio::test]
async fn a_misspelled_table_is_refused_by_name() {
    let sql = history_sql().replace("JOIN crew.pay_rate pr", "JOIN crew.pay_rates pr");
    let refusals = refusals(&sql, true).await;
    assert!(
        refusals
            .iter()
            .any(|r| r.contains("Unknown table 'crew.pay_rates'") && r.ends_with("[E200]")),
        "{refusals:?}"
    );
}

#[tokio::test]
async fn a_column_type_that_cannot_fill_its_member_is_refused() {
    let sql = history_sql().replace("pr.hourly_rate\n", "w.name AS hourly_rate\n");
    assert_eq!(
        refusals(&sql, true).await,
        vec![
            "sql query `EmploymentRepository.historyFor` (queries/history.sql): output column \
             `hourly_rate` is `TEXT`, which cannot fill member `hourlyRate` (`f64`)"
                .to_string()
        ]
    );
}

#[tokio::test]
async fn a_nullable_column_into_a_required_member_is_refused() {
    let sql = history_sql().replace(
        "et.effective_from,\n",
        "et.effective_to AS effective_from,\n",
    );
    let refusals = refusals(&sql, true).await;
    assert_eq!(
        refusals,
        vec![
            "sql query `EmploymentRepository.historyFor` (queries/history.sql): output column \
             `effective_from` can be NULL, but member `effectiveFrom` is required — declare it \
             optional (`[0..1]`) or make the column NOT NULL in the query (`coalesce(…)`)"
                .to_string()
        ]
    );
}

#[tokio::test]
async fn a_refused_read_model_fails_the_run_before_any_tree_is_written() {
    let root = tempfile::tempdir().unwrap();
    let sql = history_sql().replace("pr.hourly_rate\n", "pr.hourly_rat AS hourly_rate\n");
    let error = generate(root.path(), "crew", Some(&sql))
        .await
        .expect_err("the run must fail");
    assert!(
        error.to_string().contains("validation errors found"),
        "{error}"
    );
    assert!(
        !root.path().join("generated/src").exists(),
        "a refused read model must not half-generate the app"
    );
}

#[tokio::test]
async fn the_sea_orm_provider_refuses_a_checked_sql_read_model() {
    assert_eq!(
        refusals(&history_sql(), false).await,
        vec![
            "sql query `EmploymentRepository.historyFor`: checked SQL read models require the \
             cornucopia persistence provider (set `persistence_provider = \"cornucopia\"` in the \
             build profile)"
                .to_string()
        ]
    );
    let root = tempfile::tempdir().unwrap();
    let error = generate(root.path(), "seaorm", None)
        .await
        .expect_err("the SeaORM run must fail");
    assert!(
        error.to_string().contains("validation errors found"),
        "{error}"
    );
}

/// The inputs `collect_run_inputs` hashes for one root design.
fn design_inputs(root: &Path, ddd: &Path) -> Vec<codegraph::artifact::InputFile> {
    codegraph::artifact::collect_run_inputs(
        None,
        None,
        &root.join("domains.toml"),
        &[root.join("crew.mox")],
        &[],
        std::slice::from_ref(&ddd.to_path_buf()),
        &[],
        &[],
        &[],
        &[],
    )
    .unwrap()
}

/// Issue #975: a checked-SQL query file is a graph-cache input, so editing
/// only the `.sql` busts a warm cache instead of reusing the old query.
#[test]
fn checked_sql_query_file_is_a_graph_cache_input() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::copy(fixture("crew.mox"), root.join("crew.mox")).unwrap();
    fs::copy(fixture("crew.ddd"), root.join("crew.ddd")).unwrap();
    fs::create_dir_all(root.join("queries")).unwrap();
    let history = fs::read_to_string(fixture("queries/history.sql")).unwrap();
    fs::write(root.join("queries/history.sql"), &history).unwrap();

    let ddd = root.join("crew.ddd");
    let inputs = design_inputs(root, &ddd);
    assert!(
        inputs
            .iter()
            .any(|f| f.path.ends_with("queries/history.sql")),
        "the query file rides the inputs: {:?}",
        inputs.iter().map(|f| &f.path).collect::<Vec<_>>()
    );
    let before = codegraph::artifact::inputs_hash(&inputs);
    fs::write(
        root.join("queries/history.sql"),
        format!("{history}\n-- edited\n"),
    )
    .unwrap();
    assert_ne!(
        before,
        codegraph::artifact::inputs_hash(&design_inputs(root, &ddd)),
        "editing only the .sql must change the inputs hash"
    );
}

/// Issue #975: a `.ddd` FRAGMENT and the query files it names (resolved
/// against the fragment's own directory) are inputs too.
#[test]
fn fragment_and_its_query_files_are_graph_cache_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::copy(fixture("crew.mox"), root.join("crew.mox")).unwrap();
    fs::create_dir_all(root.join("more")).unwrap();
    fs::write(
        root.join("app.ddd"),
        "import \"crew.mox\";\nimport \"more/more.ddd\";\n\napplication Crew {\n    base demo.crew\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("more/more.ddd"),
        "module employment {\n    entity Employment repository EmploymentRepository {\n        findById;\n        EmploymentHistory[] historyFor(WorkerId workerId) sql \"q/history.sql\";\n    }\n}\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("more/q")).unwrap();
    fs::write(root.join("more/q/history.sql"), "SELECT 1 AS x").unwrap();

    let ddd = root.join("app.ddd");
    let inputs = design_inputs(root, &ddd);
    for tail in ["more/more.ddd", "more/q/history.sql"] {
        assert!(
            inputs.iter().any(|f| f.path.ends_with(tail)),
            "{tail} rides the inputs: {:?}",
            inputs.iter().map(|f| &f.path).collect::<Vec<_>>()
        );
    }
    let before = codegraph::artifact::inputs_hash(&inputs);
    fs::write(root.join("more/q/history.sql"), "SELECT 2 AS x").unwrap();
    assert_ne!(
        before,
        codegraph::artifact::inputs_hash(&design_inputs(root, &ddd))
    );
}

/// Issue #979: a profile that lists `domain_types_scaffold` but predates the
/// `dto_boundaries` generator still gets the boundary module files the
/// scaffold's `pub mod dto;` declares — the generator is implied — so the
/// domain-types crate cannot fail with E0583.
#[tokio::test]
async fn dto_boundaries_is_implied_by_the_scaffold_for_an_older_profile() {
    let root = tempfile::tempdir().unwrap();
    let output = generate(root.path(), "predto", None)
        .await
        .expect("the crew design generates under the older profile");
    let declaring: Vec<PathBuf> = walk(&output)
        .into_iter()
        .filter(|p| p.ends_with("src/lib.rs"))
        .filter(|p| fs::read_to_string(p).unwrap().contains("pub mod dto;"))
        .collect();
    assert!(
        !declaring.is_empty(),
        "the domain-types crate index declares the boundary module"
    );
    for lib in declaring {
        let dto_mod = lib.parent().unwrap().join("dto/mod.rs");
        assert!(
            dto_mod.is_file(),
            "`pub mod dto;` in {} needs its files: {}",
            lib.display(),
            dto_mod.display()
        );
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out
}

/// The fixture design plus a service whose op delegates to the checked-SQL
/// `historyFor` (issue #977).
fn design_with_service(member: &str) -> String {
    let design = fs::read_to_string(fixture("crew.ddd")).unwrap();
    let anchor = "        dto EmploymentHistory {";
    assert!(design.contains(anchor), "the fixture anchor moved");
    design.replacen(
        anchor,
        &format!(
            "        service EmploymentService {{\n            {member}\n        }}\n\n{anchor}"
        ),
        1,
    )
}

/// Issue #977: a service op over a checked-SQL read model lowers to a real
/// collection-level route on the HTTP QUERY method — not a 501 seam — that
/// binds the finder's parameters by name and runs it through the query
/// plane inside the request's RLS session.
#[tokio::test]
async fn a_service_op_over_a_checked_sql_read_is_a_query_route() {
    let root = tempfile::tempdir().unwrap();
    let design = design_with_service("history => EmploymentRepository.historyFor;");
    let output = generate_design(root.path(), "crew", None, &design)
        .await
        .expect("the design with a checked-SQL service op generates");

    let handler = read(&output, "src/api/crew/employment_handler.rs");
    assert!(
        !handler.contains("has no executable lowering yet"),
        "no 501 seam: {handler}"
    );
    for needle in [
        "path = \"/api/v1/crew/employment/actions/history\"",
        "extensions((\"x-http-method\" = json!(\"QUERY\")))",
        "method: axum::http::Method,",
        // Issue #1130: OpenAPI documents the read as `post`, so a plain POST
        // is served too.
        "if method.as_str() != \"QUERY\" && method != axum::http::Method::POST {",
        "let worker_id: uuid::Uuid = serde_json::from_value(args.get(\"workerId\").cloned().unwrap_or_default())",
        "let period_start: chrono::NaiveDate =",
        ".history_for_in(&unit, worker_id, period_start, period_end)",
        "body = EmploymentHistoryEnvelope",
        "pub data: Vec<domain_types::dto::employment::EmploymentHistory>",
    ] {
        assert!(
            handler.contains(needle),
            "the handler lacks `{needle}`:\n{handler}"
        );
    }
    let router = read(&output, "src/api/crew/router.rs");
    assert!(
        router.contains(
            ".route(\"/actions/history\", axum::routing::any(employment_handler::service_op_history))"
        ),
        "{router}"
    );
    let query = read(&output, "src/domain/crew/employment/query.rs");
    assert!(
        query.contains(
            "pub async fn history_for(&self, worker_id: uuid::Uuid, period_start: chrono::NaiveDate, period_end: chrono::NaiveDate, api_key_id: Uuid"
        ),
        "{query}"
    );
    assert!(
        query.contains(
            "let result = self.history_for_in(&tx, worker_id, period_start, period_end).await?;"
        ) && query.contains(
            "self.repo.history_for(tx.conn(), worker_id, period_start, period_end).await"
        ),
        "the finder runs inside the request unit (the session bundle rides its begin): {query}"
    );
    let hurl = std::fs::read_dir(output.join("hurl"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with("_actions.hurl"))
        .map(|p| fs::read_to_string(p).unwrap())
        .expect("an actions contract");
    assert!(
        hurl.contains("QUERY {{base_url}}/api/v1/crew/employment/actions/history"),
        "{hurl}"
    );
    assert!(
        hurl.contains("POST {{base_url}}/api/v1/crew/employment/actions/history"),
        "the contract calls the documented method too: {hurl}"
    );
    assert!(hurl.contains("jsonpath \"$.data\" isCollection"), "{hurl}");
    assert!(
        hurl.contains("jsonpath \"$.error.details[0].field\" == \"workerId\""),
        "{hurl}"
    );
}

const HOURS_DMN: &str = r#"
decision_model Hours {
    inputs {
        hoursWorked: double;
    }
    decisions {
        decision Band {
            outputs {
                band: string;
            }
            logic table "./tables/band.md"
        }
    }
    requirements {
        information {
            Band requires hoursWorked;
        }
    }
    services {
        service RateWorker {
            inputs { hoursWorked }
            outputs { Band }
            encapsulates { Band }
        }
    }
}
"#;

const BAND_TABLE: &str = r#"> # Hours band
| U | hoursWorked | band |
|:-:|:-----------:|:----:|
|   |     `i`     | `o`  |
| 1 | <40         | "part" |
| 2 | >=40        | "full" |
"#;

const HOURS_SQL: &str = "SELECT 40.0::double precision AS hours_worked\nFROM crew.worker w\nWHERE w.worker_no = :workerNo;\n";

/// The fixture design with a single-row checked-SQL read model on the
/// worker repository and a service that evaluates a decision fed by it
/// (issue #980).
fn design_with_decision() -> String {
    let design = fs::read_to_string(fixture("crew.ddd")).unwrap();
    let design = design.replacen(
        "import \"crew.mox\";",
        "import \"crew.mox\";\nimport \"rules/hours.dmn\";",
        1,
    );
    let design = design.replacen(
        "        entity Worker repository WorkerRepository {\n            findById;\n            save;\n",
        "        entity Worker repository WorkerRepository {\n            findById;\n            save;\n            WorkerHours hoursWorked(WorkerId workerNo) sql \"queries/hours.sql\";\n",
        1,
    );
    let anchor = "        dto EmploymentHistory {";
    assert!(design.contains(anchor), "the fixture anchor moved");
    design.replacen(
        anchor,
        concat!(
            "        dto WorkerHours {\n            double hoursWorked;\n        }\n\n",
            "        dto WorkerRating {\n            String name;\n            String band;\n        }\n\n",
            "        service RatingService {\n",
            "            inject decision RateWorker;\n",
            "            WorkerRating rate(Worker worker) invokes RateWorker;\n",
            "        }\n\n",
            "        dto EmploymentHistory {",
        ),
        1,
    )
}

/// Issue #980: a DMN input whose name matches a single-row, single-member
/// checked-SQL read model of the entity's repository is fed from it (asked
/// once, inside the request's RLS session), and an abstract op that invokes
/// a decision and returns an output DTO is an evaluation on the HTTP QUERY
/// method — no write, no `save` delegation.
#[tokio::test]
async fn a_decision_input_reads_a_checked_sql_model_and_an_evaluation_is_a_query_route() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("rules/tables")).unwrap();
    fs::write(root.path().join("rules/hours.dmn"), HOURS_DMN).unwrap();
    fs::write(root.path().join("rules/tables/band.md"), BAND_TABLE).unwrap();
    fs::create_dir_all(root.path().join("queries")).unwrap();
    fs::write(root.path().join("queries/hours.sql"), HOURS_SQL).unwrap();
    let output = generate_design(root.path(), "crew", None, &design_with_decision())
        .await
        .expect("the design with a decision fed by checked SQL generates");

    let handler = read(&output, "src/api/crew/worker_handler.rs");
    assert!(
        !handler.contains("has no executable lowering yet"),
        "no 501 seam: {handler}"
    );
    for needle in [
        "path = \"/api/v1/crew/worker/{worker_id}/actions/rate\"",
        "body = WorkerRateEnvelope",
        "extensions((\"x-http-method\" = json!(\"QUERY\")))",
        "state.crew_worker_queries.hours_worked_in(&unit, ",
        "domain_types::dto::employment::WorkerRating",
        "DECISION_RESULT_FAILED",
    ] {
        assert!(
            handler.contains(needle),
            "the handler lacks `{needle}`:\n{handler}"
        );
    }
    let rate = handler
        .split("pub async fn service_op_rate_exec")
        .nth(1)
        .expect("the evaluate exec fn");
    let rate = rate.split("\npub async fn ").next().unwrap();
    assert!(
        !rate.contains("_commands."),
        "an evaluation writes nothing: {rate}"
    );
    // Issue #984: a one-column statement returns the bare scalar, so the
    // single-member DTO is built from the row value itself.
    let queries = read(&output, "queries/crew/worker.sql");
    assert!(
        queries.contains(" : (hours_worked)\n"),
        "the single-member read model hints one column: {queries}"
    );
    let impl_src = read(
        &output,
        "src/domain/crew/worker/cornucopia_repository_impl.rs",
    );
    assert!(
        impl_src.contains("WorkerHours {\n                hours_worked: row,\n"),
        "the member reads the scalar row: {impl_src}"
    );
    assert!(!impl_src.contains("row.hours_worked"), "{impl_src}");
    let router = read(&output, "src/api/crew/router.rs");
    assert!(
        router.contains(
            "\"/{worker_id}/actions/rate\", axum::routing::any(worker_handler::service_op_rate)"
        ),
        "{router}"
    );
}
