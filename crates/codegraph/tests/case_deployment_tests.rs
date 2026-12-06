//! Issue #878 (epic #872 C6) — the case plane's deployment projection,
//! node-free.
//!
//! - The hosting component's `.deploy` TARGET decides the projection:
//!   `standalone`/`dockerCompose`/`kubernetes` run the engine in-host;
//!   `dockerCompose` additionally emits `docker-compose.yml` + `Dockerfile`.
//! - A case hosted only on `cloudflareWorkers` is a NAMED refusal naming
//!   the `cloudflare.workflows` mapping (the superseded Durable Objects
//!   mapping points at it); with that mapping the case resolves to a
//!   Cloudflare Workflows hosting (#917), refused by name until its
//!   generator lands (#931); a non-postgres in-host case store is a named
//!   refusal.
//! - The timer worker module is emitted with the case plane and spawned by
//!   `server.rs`; the timer migration and the System `timer_fired` permits
//!   exist only for cases that carry a timer listener (none of the fixtures).
//!
//! The live half — `compose up` + the five MVP steps over HTTP — is the
//! ignored `case_mvp_compose_gate`.

use std::path::{Path, PathBuf};

mod case_runtime_support;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

fn copy_fixture(root: &Path) {
    for file in [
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
    case_runtime_support::patch_support_only_for_generation(root);
}

async fn run(root: &Path, deploy: bool) -> Result<PathBuf, String> {
    let output = root.join("out");
    let mox_files = vec![root.join("support.mox")];
    let ddd_files = vec![root.join("support.ddd")];
    let deploy_files = if deploy {
        vec![root.join("support.deploy")]
    } else {
        Vec::new()
    };
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &root.join("domains.toml"),
        output: &output,
        extension_points_path: None,
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(root.join("profiles.toml")),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox_files,
        actor_files: &[],
        rosetta_files: &[],
        ddd_files: &ddd_files,
        evt_files: &[],
        deploy_files: &deploy_files,
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: None,
        codegraph_rev: None,
        check: false,
    })
    .await
    .map(|_| output)
    .map_err(|error| format!("{error:?}"))
}

/// The `case_deployment` validation messages over the ingested fixture
/// (the driver reports only the count; the messages are what a user reads
/// on stderr).
async fn deployment_refusals(
    root: &Path,
    deploy: bool,
    database_target: codegraph_generate::db::dialect::DatabaseTarget,
) -> Vec<String> {
    deployment_refusals_with(root, deploy, database_target, false, false).await
}

/// [`deployment_refusals`] at an explicit topology and Workflows preview.
async fn deployment_refusals_with(
    root: &Path,
    deploy: bool,
    database_target: codegraph_generate::db::dialect::DatabaseTarget,
    workers_topology: bool,
    case_workflows_preview: bool,
) -> Vec<String> {
    let config = codegraph_config::config::parse_domain_config(&root.join("domains.toml")).unwrap();
    let engine = codegraph_grafeo::GrafeoEngine::in_memory().unwrap();
    codegraph::ingest::mox_ingest::ingest_mox_files(
        &engine,
        &engine,
        &[root.join("support.mox")],
        &config,
        &config.defaults.type_suffix,
    )
    .await
    .unwrap();
    codegraph::ingest::ddd_ingest::ingest_ddd_files(
        &engine,
        &engine,
        &[root.join("support.ddd")],
        &config,
    )
    .await
    .unwrap();
    if deploy {
        codegraph::ingest::deploy_ingest::ingest_deploy_files(
            &engine,
            &[root.join("support.deploy")],
        )
        .await
        .unwrap();
    }
    codegraph::validate::ValidationPass::run_with_options(
        &engine,
        &config,
        codegraph::validate::ValidationOptions {
            database_target,
            workers_topology,
            case_workflows_preview,
            // The verbatim support case is outside the compiler's subset
            // (issue #971); these tests pin the hosting projection, so they
            // run the interpreter. The compiled refusal is pinned in
            // `case_workflows_tests`.
            case_workflows_runtime: codegraph::profile::CaseWorkflowsRuntime::Interpreted,
            ..Default::default()
        },
    )
    .await
    .into_iter()
    .filter(|issue| issue.check == "case_deployment")
    .map(|issue| issue.message)
    .collect()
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

/// The `dockerCompose` deployment of the fixture's `support.deploy` emits
/// the compose file (app + Supabase postgres) and the Dockerfile beside the
/// app crate, carrying the `.deploy` port and env.
#[tokio::test]
async fn a_docker_compose_deployment_emits_the_compose_projection() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let output = run(root.path(), true)
        .await
        .expect("the compose run generates");
    let compose_path = find(&output, "docker-compose.yml").expect("docker-compose.yml emitted");
    let app = compose_path.parent().unwrap();
    assert!(
        app.join("Cargo.toml").is_file() && app.join("src/cases/mod.rs").is_file(),
        "the compose file sits at the case-hosting app root"
    );
    let compose = std::fs::read_to_string(&compose_path).unwrap();
    assert!(compose.contains("deployment `local`"), "{compose}");
    assert!(compose.contains("  db:\n    image: public.ecr.aws/supabase/postgres:17.6.1.132"));
    assert!(compose.contains("  api:\n    build:"));
    assert!(compose.contains("@db:5432/postgres"));
    assert!(compose.contains("BIND_ADDR: 0.0.0.0:18082"));
    assert!(compose.contains("LOG_LEVEL: \"info\""));
    assert!(compose.contains("the case store is `postgres`"));
    let dockerfile = std::fs::read_to_string(app.join("Dockerfile")).expect("Dockerfile emitted");
    assert!(dockerfile.contains("COPY migrations /app/migrations"));
}

/// Without a `dockerCompose` deployment nothing compose-shaped is emitted;
/// the timer worker module still rides the case plane (inert: no fixture
/// case carries a timer listener), spawned by `server.rs`, and no timer
/// migration or System `timer_fired` permit exists.
#[tokio::test]
async fn without_a_compose_deployment_only_the_inert_timer_worker_rides_along() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let output = run(root.path(), false).await.expect("the run generates");
    assert!(find(&output, "docker-compose.yml").is_none());
    assert!(find(&output, "/Dockerfile").is_none());
    let timers = read(&output, "src/cases/timers.rs");
    assert!(
        timers.contains("pub const TIMERS: &[(&str, &str)] = &[\n];"),
        "{timers}"
    );
    assert!(timers.contains("authorize_system(SystemAction::TimerFired"));
    assert!(read(&output, "src/cases/mod.rs").contains("pub mod timers;"));
    assert!(
        read(&output, "src/server.rs")
            .contains("let _case_timers = crate::cases::timers::spawn(state.clone());")
    );
    assert!(
        read(&output, "src/cases/authz.rs").contains("SystemAction::TimerFired => \"timer_fired\"")
    );
    assert!(!read(&output, "src/cases/case_policies.cedar").contains("timer_fired"));
    assert!(find(&output, "024300_case_timers.sql").is_none());
}

/// The upstream `examples/support` deployment shape — production on
/// kubernetes, `edgeLive` on the edge with a Durable Objects mapping — runs
/// the monolith projection onto kubernetes: in-host, no compose, no refusal.
#[tokio::test]
async fn an_in_host_deployment_beside_an_edge_one_projects_in_host() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    std::fs::write(root.path().join("support.deploy"), UPSTREAM_SHAPE).unwrap();
    let output = run(root.path(), true)
        .await
        .expect("the kubernetes projection generates");
    assert!(find(&output, "docker-compose.yml").is_none());
    assert!(find(&output, "src/cases/timers.rs").is_some());
}

/// An application deployed ONLY to `cloudflareWorkers` with the superseded
/// Durable Objects mapping cannot host the case engine: a named refusal
/// naming the deployment, the mapping it declares, and the
/// `cloudflare.workflows` mapping that replaces it — before any tree.
#[tokio::test]
async fn an_edge_only_deployment_is_a_named_rejection() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let edge_only = UPSTREAM_SHAPE.replace(
        "deployment production for SupportDesk {\n    use production_k8s\n}\n",
        "",
    );
    assert_ne!(edge_only, UPSTREAM_SHAPE);
    std::fs::write(root.path().join("support.deploy"), edge_only).unwrap();
    let error = run(root.path(), true).await.expect_err("the edge refuses");
    assert!(error.contains("Validation"), "{error}");
    let error = deployment_refusals(
        root.path(),
        true,
        codegraph_generate::db::dialect::DatabaseTarget::Postgres,
    )
    .await
    .join("\n");
    assert!(error.contains("case `RefundDesk`"), "{error}");
    assert!(
        error.contains("`cloudflareWorkers` deployment `edgeLive`"),
        "{error}"
    );
    assert!(
        error.contains("maps `api -> cloudflare.durableObjects`"),
        "{error}"
    );
    assert!(
        error.contains("add a `api -> cloudflare.workflows` mapping"),
        "{error}"
    );
    assert!(
        find(&root.path().join("out"), "src/cases/mod.rs").is_none(),
        "no tree written"
    );
}

/// Issue #921: `codegraph doctor` reports the SAME refusal text as the run
/// path's `case_deployment` validation, over the same `.ddd` + `.deploy`
/// sources (doctor builds a scratch graph and runs the one predicate).
#[tokio::test]
async fn doctor_reports_the_run_paths_case_deployment_refusals() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let edge_only = UPSTREAM_SHAPE.replace(
        "deployment production for SupportDesk {\n    use production_k8s\n}\n",
        "",
    );
    std::fs::write(root.path().join("support.deploy"), edge_only).unwrap();
    let postgres = codegraph_generate::db::dialect::DatabaseTarget::Postgres;
    let run_path = deployment_refusals(root.path(), true, postgres).await;
    assert!(!run_path.is_empty(), "the edge-only deployment refuses");
    let config =
        codegraph_config::config::parse_domain_config(&root.path().join("domains.toml")).unwrap();
    let doctor = codegraph::doctor_cases::case_deployment_diagnostics(
        &[root.path().join("support.ddd")],
        &[root.path().join("support.deploy")],
        &config,
        false,
        postgres,
        false,
        codegraph::profile::CaseWorkflowsRuntime::Interpreted,
    );
    let expected: Vec<String> = run_path
        .iter()
        .map(|message| format!("FAIL case deployment — {message}"))
        .collect();
    assert_eq!(doctor, expected);

    // An in-host deployment refuses nothing on either path.
    std::fs::write(root.path().join("support.deploy"), UPSTREAM_SHAPE).unwrap();
    assert!(
        deployment_refusals(root.path(), true, postgres)
            .await
            .is_empty()
    );
    let doctor = codegraph::doctor_cases::case_deployment_diagnostics(
        &[root.path().join("support.ddd")],
        &[root.path().join("support.deploy")],
        &config,
        false,
        postgres,
        false,
        codegraph::profile::CaseWorkflowsRuntime::Interpreted,
    );
    assert!(doctor.is_empty(), "{doctor:?}");
}

/// Issue #917 (W1, #929): a `cloudflareWorkers` profile mapping the hosting
/// component to `cloudflare.workflows` resolves the case to a Workflows
/// hosting whose projection store follows the connected database's engine
/// (`d1` here). While the engine is a stub the hosting is a named refusal
/// unless the run opts into `case_workflows_preview`; a monolith run is
/// refused (the plane is a set of workers).
///
/// W0 question 4: the pinned pherolang compiler REJECTS a Workflows-only
/// edge. Its CM5 check demands `api -> cloudflare.durableObjects` for the
/// `durableState`/`timers` capabilities, so the fixture keeps that mapping
/// beside the Workflows one. The second half of this test pins the rejection;
/// it flips when upstream accepts the Workflows mapping
/// (`docs/proposals/007-cmmn-cloudflare-workflows.md`).
#[test]
fn a_workflows_mapping_resolves_a_cloudflare_workflows_hosting() {
    // The workers-topology validation pass recurses deeper than the 2 MiB
    // test-thread default in a debug build; run on a 32 MiB thread (the
    // `with_compiler_stack` size).
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(workflows_mapping_case())
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn workflows_mapping_case() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let workflows = UPSTREAM_SHAPE
        .replace(
            "deployment production for SupportDesk {\n    use production_k8s\n}\n",
            "",
        )
        .replace(
            "api -> cloudflare.durableObjects",
            "api -> cloudflare.workflows\n        api -> cloudflare.durableObjects",
        );
    assert!(workflows.contains("api -> cloudflare.workflows"));
    std::fs::write(root.path().join("support.deploy"), &workflows).unwrap();
    let postgres = codegraph_generate::db::dialect::DatabaseTarget::Postgres;
    // A workers run: the preview refusal is enforced unless opted into.
    let refusals = deployment_refusals_with(root.path(), true, postgres, true, false)
        .await
        .join("\n");
    assert!(
        refusals.contains("case `RefundDesk` is hosted by component `api` on Cloudflare Workflows"),
        "{refusals}"
    );
    assert!(refusals.contains("projection store `d1`"), "{refusals}");
    assert!(
        refusals.contains("case_workflows_preview = true"),
        "{refusals}"
    );
    let preview = deployment_refusals_with(root.path(), true, postgres, true, true).await;
    assert!(preview.is_empty(), "{preview:?}");
    // A monolith run has no worker tree to host the Workflows plane.
    let monolith = deployment_refusals_with(root.path(), true, postgres, false, true)
        .await
        .join("\n");
    assert!(
        monolith.contains("deployment_topology = \"workers\""),
        "{monolith}"
    );

    // A Workflows-only edge (pherolang#478): `cloudflare.workflows` alone
    // supplies durable state + timers, so the compiler accepts it and the
    // case is hosted on Workflows with no Durable Objects mapping at all.
    let only = workflows.replace("\n        api -> cloudflare.durableObjects", "");
    assert!(!only.contains("durableObjects"));
    std::fs::write(root.path().join("support.deploy"), &only).unwrap();
    let preview = deployment_refusals_with(root.path(), true, postgres, true, true).await;
    assert!(
        preview.is_empty(),
        "a Workflows-only edge hosts the case: {preview:?}"
    );

    // Postgres over Hyperdrive at the edge (pherolang#479): an external
    // postgres database mapped to `cloudflare.hyperdrive` is admitted, and
    // the projection store follows it.
    let hyperdrive = only
        .replace("        db.engine: d1\n", "        db.engine: postgres\n")
        .replace(
            "database -> cloudflare.d1",
            "database -> cloudflare.hyperdrive",
        );
    std::fs::write(root.path().join("support.deploy"), &hyperdrive).unwrap();
    let refusals = deployment_refusals_with(root.path(), true, postgres, true, false)
        .await
        .join("\n");
    assert!(
        refusals.contains("projection store `postgres`"),
        "{refusals}"
    );
    let preview = deployment_refusals_with(root.path(), true, postgres, true, true).await;
    assert!(
        preview.is_empty(),
        "postgres over Hyperdrive hosts the case: {preview:?}"
    );
}

/// The case store follows the run's database setting when no `.deploy`
/// decides it: a sqlite target is a named refusal of the case store.
#[tokio::test]
async fn a_sqlite_case_store_is_a_named_refusal() {
    // Both with no `.deploy` and with one that says postgres: a sqlite run
    // is a sqlite app, so the case plane is refused whatever `.deploy` says.
    for deploy in [false, true] {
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
        let error = run(root.path(), deploy).await.expect_err("sqlite refuses");
        assert!(error.contains("Validation"), "{error}");
        let error = deployment_refusals(
            root.path(),
            deploy,
            codegraph_generate::db::dialect::DatabaseTarget::Sqlite,
        )
        .await
        .join("\n");
        assert!(error.contains("case `RefundDesk`"), "{error}");
        assert!(error.contains("`database_target` is `sqlite`"), "{error}");
    }
}

/// A `caseStore` setting other than postgres — here `sqlite`, which
/// upstream admits on `dockerCompose` (a `d1` store there is already an
/// upstream compile error) — is a named refusal of the v1 store.
#[tokio::test]
async fn a_sqlite_case_store_setting_on_compose_is_a_named_refusal() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    let deploy = root.path().join("support.deploy");
    let source = std::fs::read_to_string(&deploy).unwrap();
    std::fs::write(
        &deploy,
        source.replace(
            "        db.engine: postgres\n",
            "        db.engine: postgres\n        api.caseStore: sqlite\n",
        ),
    )
    .unwrap();
    let error = run(root.path(), true).await.expect_err("sqlite refuses");
    assert!(error.contains("Validation"), "{error}");
    let error = deployment_refusals(
        root.path(),
        true,
        codegraph_generate::db::dialect::DatabaseTarget::Postgres,
    )
    .await
    .join("\n");
    assert!(
        error.contains(
            "stores its instances in `sqlite` (from the hosting component's `caseStore`)"
        ),
        "{error}"
    );
    assert!(
        error.contains("deployment `local`, target `dockerCompose`"),
        "{error}"
    );
}

/// Upstream `examples/support/support.deploy`'s application/profile shape
/// (minus the IFML frontend, which this fixture does not carry).
const UPSTREAM_SHAPE: &str = r#"import "support.ddd"

application SupportDesk {
    component api: api {
        design "support.ddd#desk"
        scaling: autoscaled
        port: 18082
    }
    component db: database {
        storage: managed
    }
    connects api -> db
}

profile production_k8s {
    target: kubernetes
    defaults {
        api.runtime: container
        api.replicas: 3
        db.engine: postgres
    }
    mappings {
        api -> kubernetes.deployment
        database -> external.postgres
    }
}

profile edge {
    target: cloudflareWorkers
    defaults {
        api.runtime: worker
        db.engine: d1
        db.storage: external
    }
    mappings {
        api -> cloudflare.workers
        api -> cloudflare.durableObjects
        database -> cloudflare.d1
    }
}

deployment production for SupportDesk {
    use production_k8s
}

deployment edgeLive for SupportDesk {
    use edge
}
"#;
