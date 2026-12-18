//! Project-init lifecycle integration tests: `init`, `doctor`, `add domain`,
//! and the embedded rev accessor. All hermetic (tempfile, no network).
//!
//! Init is mox-first (issue #231): the scaffold emits `model/<domain>.mox`
//! per domain and NO `schemas/` directory or `classifier.toml`.

use std::fs;
use std::path::{Path, PathBuf};

use codegraph::init::commands::{DoctorArgs, InitArgs, cmd_add_domain, cmd_doctor, cmd_init};
use codegraph::init::{ProjectFeatures, ProjectTemplateContext};
use codegraph::profile::{BuildPlan, CapabilityRegistry, load_and_resolve_profile};
use tempfile::TempDir;

/// Absolute repo root (`<repo>/crates/codegraph` → two parents up).
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("codegraph crate lives at <repo>/crates/codegraph")
        .to_path_buf()
}

fn features() -> ProjectFeatures {
    ProjectFeatures {
        grpc: false,
        ifml: false,
        ops: true,
        rosetta: false,
    }
}

fn init_args(dir: &Path, name: &str, codegraph_path: Option<PathBuf>, force: bool) -> InitArgs {
    InitArgs {
        name: Some(name.to_string()),
        output_dir: dir.to_path_buf(),
        domains: vec!["common".to_string()],
        database_target: "postgres".to_string(),
        persistence_provider: "sea_orm".to_string(),
        deployment_topology: "monolith".to_string(),
        grpc: false,
        ifml: false,
        ops: true,
        rosetta: false,
        rev: Some("abc123".to_string()),
        codegraph_path,
        force,
        template_dirs: vec![],
    }
}

fn assert_scaffold_files_exist(project: &Path, domains: &[&str]) {
    let domain_names: Vec<String> = domains.iter().map(|d| d.to_string()).collect();
    let ctx = ProjectTemplateContext::new(
        "demo-app",
        &domain_names,
        "abc123",
        None,
        "postgres",
        "sea_orm",
        "monolith",
        features(),
    );
    let mut expected = ctx.file_tree();
    // 14 project outputs + the vendored UI package workspace (issue #18:
    // pnpm-workspace.yaml + 19 packages/** files) + one model/<domain>.mox
    // per domain.
    assert_eq!(
        expected.len(),
        37 + domains.len(),
        "file tree should be 37 fixed outputs + one model file per domain"
    );
    expected.sort();
    for rel in &expected {
        assert!(project.join(rel).is_file(), "missing {}", rel.display());
    }
    let mut actual: Vec<PathBuf> = walkdir::WalkDir::new(project)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.path().to_path_buf())
        .map(|p| p.strip_prefix(project).unwrap().to_path_buf())
        .collect();
    actual.sort();
    assert_eq!(actual, expected, "unexpected extra files: {actual:?}");
}

fn assert_mox_first_layout(project: &Path) {
    assert!(
        !project.join("schemas").exists(),
        "mox-first scaffold must not create a schemas/ directory"
    );
    assert!(
        !project.join("classifier.toml").exists(),
        "mox-first scaffold must not create classifier.toml"
    );
}

fn assert_starter_model_compiles(project: &Path, domain: &str) {
    let path = project.join("model").join(format!("{domain}.mox"));
    let content = fs::read_to_string(&path).unwrap();
    let compilation = phero_driver::compile_files(
        &[(path.display().to_string(), content.clone())],
        &phero_driver::DomainImports::default(),
    );
    assert!(
        compilation.model.is_some(),
        "starter model {domain}.mox must compile: {:?}",
        compilation.diagnostics
    );
    let model = compilation.model.unwrap();
    assert_eq!(
        model.packages[0].name, domain,
        "package name must match the domain"
    );
    let classes: Vec<&str> = model.packages[0]
        .classes
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    let capitalized = format!(
        "{}{}",
        domain.chars().next().unwrap().to_uppercase(),
        domain.chars().skip(1).collect::<String>()
    );
    let todo_list = format!("{capitalized}TodoListType");
    let todo_item = format!("{capitalized}TodoItemType");
    assert!(
        classes.contains(&todo_list.as_str()) && classes.contains(&todo_item.as_str()),
        "starter model must carry the TODO starter classes, got {classes:?}"
    );
}

#[test]
fn init_scaffolds_expected_file_tree() {
    let dir = TempDir::new().unwrap();
    let root = repo_root().canonicalize().unwrap();
    cmd_init(&init_args(
        dir.path(),
        "demo-app",
        Some(root.clone()),
        false,
    ))
    .unwrap();

    let project = dir.path().join("demo-app");
    assert_scaffold_files_exist(&project, &["common"]);
    assert_mox_first_layout(&project);

    let domains =
        codegraph_config::config::parse_domain_config(&project.join("domains.toml")).unwrap();
    assert!(domains.domains.contains_key("common"));

    let resolved =
        load_and_resolve_profile(&project.join("profiles.toml"), "default", None).unwrap();
    let plan = BuildPlan::from_profile(&resolved, &CapabilityRegistry::new()).unwrap();
    assert!(!plan.entity_generators.is_empty());

    assert_starter_model_compiles(&project, "common");

    let workspace = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    let expected_path = format!("path = \"{}\"", root.join("crates/codegraph").display());
    assert!(
        workspace.contains(&expected_path),
        "workspace Cargo.toml should pin the codegraph crate via path:\n{workspace}"
    );
    assert!(
        !workspace.contains("magick93"),
        "path mode must not reference the git repo:\n{workspace}"
    );

    // A --codegraph-path scaffold is "asked for path": profiles.toml opts the
    // generated app into path deps too (issue #347).
    let profiles_raw = fs::read_to_string(project.join("profiles.toml")).unwrap();
    assert!(
        profiles_raw.contains("dependency_strategy = \"path\""),
        "profiles.toml must carry dependency_strategy = \"path\" when the \
         scaffold was given --codegraph-path:\n{profiles_raw}"
    );

    let main = fs::read_to_string(project.join("demo-app-graph/src/main.rs")).unwrap();
    assert!(
        main.contains("CODEGRAPH_REV: &str = \"abc123\""),
        "wrapper should stamp the rev:\n{main}"
    );
}

#[test]
fn init_scaffolds_one_model_file_per_domain() {
    let dir = TempDir::new().unwrap();
    let mut args = init_args(dir.path(), "demo-app", None, false);
    args.domains = vec!["common".to_string(), "billing".to_string()];
    cmd_init(&args).unwrap();

    let project = dir.path().join("demo-app");
    assert_scaffold_files_exist(&project, &["common", "billing"]);
    assert_mox_first_layout(&project);
    assert_starter_model_compiles(&project, "common");
    assert_starter_model_compiles(&project, "billing");

    let domains =
        codegraph_config::config::parse_domain_config(&project.join("domains.toml")).unwrap();
    assert!(domains.domains.contains_key("common"));
    assert!(domains.domains.contains_key("billing"));
}

/// The generated domains.toml must not pin `entities` — mox is
/// author-declarative and the bridge decides entity vs VO.
#[test]
fn init_domains_toml_has_no_entities_key() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();

    let raw = fs::read_to_string(dir.path().join("demo-app/domains.toml")).unwrap();
    assert!(
        !raw.contains("entities"),
        "domains.toml must not carry an entities key:\n{raw}"
    );
}

/// Issue #895: every graph-binary invocation in an init-rendered file runs a
/// release build (debug cold ingest is ~40-50x slower).
fn assert_graph_invocations_are_release(text: &str, graph_binary: &str, what: &str) {
    let needle = format!("-p {graph_binary}");
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("cargo run") && l.contains(&needle))
        .collect();
    assert!(
        !lines.is_empty(),
        "{what} must invoke {graph_binary}:\n{text}"
    );
    for line in lines {
        assert!(
            line.contains("cargo run --release -p"),
            "{what}: graph-binary invocation must build in release (#895): {line}"
        );
    }
}

/// The generated wrapper + justfile must be mox-first: Run/Classify/Doctor
/// take --mox-files and no longer default --schemas/--classifier.
#[test]
fn init_wrapper_and_justfile_are_mox_first() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");

    let main = fs::read_to_string(project.join("demo-app-graph/src/main.rs")).unwrap();
    assert!(
        !main.contains("default_value = \"schemas\""),
        "wrapper Run must not default --schemas:\n{main}"
    );
    assert!(
        !main.contains("default_value = \"classifier.toml\""),
        "wrapper must not default --classifier:\n{main}"
    );
    assert!(
        main.contains("mox_files"),
        "wrapper must accept --mox-files:\n{main}"
    );

    let justfile = fs::read_to_string(project.join("justfile")).unwrap();
    assert!(
        justfile.contains("--mox-files model/common.mox"),
        "justfile recipes must pass --mox-files per domain:\n{justfile}"
    );
    assert!(
        !justfile.contains("--classifier"),
        "justfile must not reference --classifier:\n{justfile}"
    );
    assert!(
        justfile.contains("Regenerate code from your .mox model"),
        "justfile generate comment must reference the .mox model:\n{justfile}"
    );
    assert_graph_invocations_are_release(&justfile, "demo-app-graph", "justfile");

    // CI workflow is mox-first too (issue #346): --mox-files per domain, no
    // rosetta flags, and the plain postgres service (byte-identical to the
    // pre-rosetta shape).
    let ci = fs::read_to_string(project.join(".github/workflows/ci.yml")).unwrap();
    assert!(
        ci.contains("--mox-files model/common.mox"),
        "ci.yml generate step must pass --mox-files per domain:\n{ci}"
    );
    assert!(
        !ci.contains("--rosetta-files"),
        "mox-first ci.yml must not reference --rosetta-files:\n{ci}"
    );
    assert!(
        !ci.contains("APP_DATABASE_URL"),
        "mox-first ci.yml keeps its historical shape (no APP_DATABASE_URL):\n{ci}"
    );
    assert_graph_invocations_are_release(&ci, "demo-app-graph", "ci.yml");

    let domains_toml = fs::read_to_string(project.join("domains.toml")).unwrap();
    assert!(
        domains_toml.contains("model/common.mox"),
        "domains.toml should point at the model file:\n{domains_toml}"
    );

    let readme = fs::read_to_string(project.join("README.md")).unwrap();
    assert!(
        readme.contains(".mox model"),
        "README should describe the .mox-first scaffold:\n{readme}"
    );
    assert!(
        !readme.contains("classifier.toml"),
        "README layout must not list classifier.toml:\n{readme}"
    );
}

/// The ops manifest emitted by init must be mox-first: `mox_files` set, no
/// `schemas_dir`/`classifier` keys, and it must load through the harness's
/// `OpsConfig` (contract from PR #250).
#[test]
fn init_ops_manifest_is_mox_first() {
    let dir = TempDir::new().unwrap();
    let mut args = init_args(dir.path(), "demo-app", None, false);
    args.domains = vec!["common".to_string(), "billing".to_string()];
    cmd_init(&args).unwrap();

    let project = dir.path().join("demo-app");
    let raw = fs::read_to_string(project.join("codegraph-ops.toml")).unwrap();
    assert!(
        raw.contains(r#"mox_files = ["model/common.mox", "model/billing.mox"]"#),
        "manifest must list one mox file per domain in domain order:\n{raw}"
    );
    assert!(
        !raw.contains("schemas_dir"),
        "manifest must not carry schemas_dir:\n{raw}"
    );
    assert!(
        !raw.contains("classifier"),
        "manifest must not carry classifier:\n{raw}"
    );

    let manifest_path = project.join("codegraph-ops.toml");
    let cfg = codegraph_ops::OpsConfig::load(&manifest_path)
        .expect("emitted manifest must load via OpsConfig::load");
    assert_eq!(
        cfg.manifest.mox_files,
        vec![
            "model/common.mox".to_string(),
            "model/billing.mox".to_string()
        ]
    );
}

/// THE acceptance gate: a fresh scaffold must generate with ONLY --mox-files
/// + --config (no --schemas, no --classifier), producing DDL for both starter
/// classes with the refers-derived FK.
#[tokio::test]
async fn init_scaffold_runs_mox_first() {
    let dir = TempDir::new().unwrap();
    let root = repo_root().canonicalize().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", Some(root), false)).unwrap();
    let project = dir.path().join("demo-app");

    let mox_files = vec![project.join("model/common.mox")];
    let output = project.join("generated");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &project.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(project.join("profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .unwrap();

    let generated: Vec<PathBuf> = walkdir::WalkDir::new(&output)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.path().to_path_buf())
        .collect();
    assert!(
        !generated.is_empty(),
        "mox-first generation must produce files"
    );

    let migrations_dir = output.join("migrations");
    let mut ddl = String::new();
    for entry in fs::read_dir(&migrations_dir).unwrap_or_else(|e| {
        panic!(
            "migrations dir missing under {}: {e}",
            migrations_dir.display()
        )
    }) {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) == Some("sql") {
            ddl.push_str(&fs::read_to_string(&path).unwrap());
            ddl.push('\n');
        }
    }
    assert!(
        ddl.contains("todo_list"),
        "DDL must contain todo_list:\n{ddl}"
    );
    assert!(
        ddl.contains("todo_item"),
        "DDL must contain todo_item:\n{ddl}"
    );
    assert!(
        ddl.contains("todo_list_id"),
        "starter refers must produce a todo_list_id FK on todo_item:\n{ddl}"
    );

    // Path dependency strategy (issue #347): the scaffold was created with
    // --codegraph-path, so profiles.toml carries dependency_strategy = "path"
    // and the generated app + testkit manifests must reference the codegraph
    // crates inside the generating checkout — no git+rev pins anywhere.
    let generated_cargo =
        fs::read_to_string(output.join("Cargo.toml")).expect("generated Cargo.toml");
    let checkout_root = repo_root();
    assert!(
        generated_cargo.contains(&format!(
            "codegraph-workflow = {{ path = \"{}/crates/codegraph-workflow\" }}",
            checkout_root.display()
        )),
        "generated Cargo.toml must reference codegraph-workflow by path:\n{generated_cargo}"
    );
    assert!(
        generated_cargo.contains(&format!(
            "codegraph-type-contracts = {{ path = \"{}/crates/codegraph-type-contracts\" }}",
            checkout_root.display()
        )),
        "generated Cargo.toml must reference codegraph-type-contracts by path:\n{generated_cargo}"
    );
    assert!(
        !generated_cargo.contains("magick93/codegraph.git"),
        "path strategy must not reference the git repo:\n{generated_cargo}"
    );
    let testkit_cargo =
        fs::read_to_string(output.join("testkit/Cargo.toml")).expect("testkit Cargo.toml");
    assert!(
        testkit_cargo.contains(&format!(
            "codegraph-ops = {{ path = \"{}/crates/codegraph-ops\" }}",
            checkout_root.display()
        )),
        "testkit Cargo.toml must reference codegraph-ops by path:\n{testkit_cargo}"
    );
}

#[test]
fn init_git_rev_mode_pins_rev_in_workspace() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();

    let workspace = fs::read_to_string(dir.path().join("demo-app/Cargo.toml")).unwrap();
    let git_pins = workspace
        .matches("git = \"https://github.com/magick93/codegraph.git\"")
        .count();
    let rev_pins = workspace.matches("rev = \"abc123\"").count();
    assert_eq!(
        git_pins, 11,
        "all 11 codegraph workspace deps should pin the git repo:\n{workspace}"
    );
    assert_eq!(
        rev_pins, 11,
        "all 11 codegraph workspace deps should pin rev abc123:\n{workspace}"
    );

    let main = fs::read_to_string(dir.path().join("demo-app/demo-app-graph/src/main.rs")).unwrap();
    assert!(
        main.contains("CODEGRAPH_REV: &str = \"abc123\""),
        "wrapper should stamp the rev:\n{main}"
    );

    // Default scaffolds (no --codegraph-path) stay on the rev strategy: no
    // dependency_strategy line at all (issue #347 byte-identity).
    let profiles_raw = fs::read_to_string(dir.path().join("demo-app/profiles.toml")).unwrap();
    assert!(
        !profiles_raw.contains("dependency_strategy"),
        "default scaffold must not emit a dependency_strategy line:\n{profiles_raw}"
    );
}

#[test]
fn init_refuses_overwrite_without_force() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let err = cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap_err();
    assert!(
        format!("{err}").contains("force"),
        "overwrite refusal should mention --force: {err}"
    );
}

#[test]
fn init_force_overwrites() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, true)).unwrap();
    assert!(dir.path().join("demo-app/Cargo.toml").is_file());
}

#[test]
fn init_normalizes_project_name() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "My Cool App", None, false)).unwrap();
    assert!(dir.path().join("my-cool-app/Cargo.toml").is_file());
    assert!(!dir.path().join("My Cool App").exists());
}

/// Doctor with the wrapper's new default args (mox files set, no
/// --schemas/--classifier) must pass on a fresh scaffold with ZERO model
/// warnings — the intentional new-project shape is warning-free.
#[test]
fn doctor_fresh_scaffold_has_zero_model_warnings() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", Some(repo_root()), false)).unwrap();
    let project = dir.path().join("demo-app");

    let summary = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "fresh scaffold must have no hard failures"
    );
    assert_eq!(
        summary.model_warnings, 0,
        "fresh scaffold doctor must produce zero model warnings"
    );
}

/// Issue #509 (the #502 refusal is RETIRED): `hooks_api_crate` set while
/// `deployment_topology = "workers"` is a SUPPORTED combination — the
/// hooks surface is persistence-agnostic since the context types moved to
/// the generated `types` module. Doctor must pass (the plan resolves).
#[test]
fn doctor_hooks_api_crate_under_workers_topology_is_supported() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", Some(repo_root()), false)).unwrap();
    let project = dir.path().join("demo-app");

    fs::write(
        project.join("profiles.toml"),
        r#"[profiles.default.meta]
name = "demo-app"
version = "0.1.0"
description = ""
hooks_api_crate = "my_hooks"

[profiles.default.features]
deployment_topology = "workers"
persistence_provider = "cornucopia"

[profiles.default.api]
generators = ["ddl"]
"#,
    )
    .unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "hooks_api_crate + workers topology must resolve (issue #509 parity)"
    );
}

/// Issue #635: doctor resolves the API-key authorization modes through the
/// SAME plan parse the run path uses — `agent` resolves; a reserved mode
/// (`per_key`) is a hard failure naming the slice, never a partial mode.
#[test]
fn doctor_resolves_api_key_modes_and_refuses_unknown_ones() {
    let doctor = |mode: &str| {
        let dir = TempDir::new().unwrap();
        cmd_init(&init_args(dir.path(), "demo-app", Some(repo_root()), false)).unwrap();
        let project = dir.path().join("demo-app");
        fs::write(
            project.join("profiles.toml"),
            format!(
                r#"[profiles.default.meta]
name = "demo-app"
version = "0.1.0"
description = ""

[profiles.default.features]
api_key_mode = "{mode}"

[profiles.default.api]
generators = ["ddl"]
"#
            ),
        )
        .unwrap();
        cmd_doctor(&DoctorArgs {
            config: project.join("domains.toml"),
            schemas: None,
            classifier: None,
            profiles_config: Some(project.join("profiles.toml")),
            mox_files: vec![project.join("model/common.mox")],
            rosetta_files: vec![],
            ddd_files: vec![],
            evt_files: vec![],
            deploy_files: vec![],
            actor_files: Vec::new(),
            ifml_files: vec![],
            extension_points: None,
            fail_on_findings: false,
            graph_artifact: None,
            emit_graph: None,
            graph_reachability: vec![],
        })
    };
    assert_eq!(
        doctor("agent").unwrap().hard_failures,
        0,
        "agent mode must resolve"
    );
    assert_eq!(
        doctor("bypass").unwrap().hard_failures,
        0,
        "bypass mode must resolve"
    );
    // Issue #857: the slice-2 modes are accepted now.
    for mode in ["delegated", "per_key"] {
        assert_eq!(
            doctor(mode).unwrap().hard_failures,
            0,
            "{mode} mode must resolve"
        );
    }
    let err = doctor("superuser").expect_err("an unknown mode is a hard failure");
    assert!(err.to_string().contains("1 hard check(s) failed"), "{err}");
}

/// Issue #1097: doctor resolves the identity/tenancy pair, refuses a pair no
/// plane can serve, and checks domains.toml `[identity]` against it.
#[test]
fn doctor_resolves_identity_and_tenancy_providers() {
    let doctor = |features: &str, identity_table: &str| {
        let dir = TempDir::new().unwrap();
        cmd_init(&init_args(dir.path(), "demo-app", Some(repo_root()), false)).unwrap();
        let project = dir.path().join("demo-app");
        fs::write(
            project.join("profiles.toml"),
            format!(
                "[profiles.default.meta]\nname = \"demo-app\"\nversion = \"0.1.0\"\n\
                 description = \"\"\n\n[profiles.default.features]\n{features}\n\n\
                 [profiles.default.api]\ngenerators = [\"ddl\"]\n"
            ),
        )
        .unwrap();
        let domains = fs::read_to_string(project.join("domains.toml")).unwrap();
        fs::write(
            project.join("domains.toml"),
            format!("{domains}\n{identity_table}"),
        )
        .unwrap();
        cmd_doctor(&DoctorArgs {
            config: project.join("domains.toml"),
            schemas: None,
            classifier: None,
            profiles_config: Some(project.join("profiles.toml")),
            mox_files: vec![project.join("model/common.mox")],
            rosetta_files: vec![],
            ddd_files: vec![],
            evt_files: vec![],
            deploy_files: vec![],
            actor_files: Vec::new(),
            ifml_files: vec![],
            extension_points: None,
            fail_on_findings: false,
            graph_artifact: None,
            emit_graph: None,
            graph_reachability: vec![],
        })
    };
    let zitadel = "[identity]\npreset = \"zitadel\"\nissuer = \"https://auth.example.com\"\n\
                   audience = [\"404445741147226115\"]\n";
    let oidc = "identity_provider = \"oidc\"\ntenancy_provider = \"directory\"";
    assert_eq!(doctor("", "").unwrap().hard_failures, 0, "defaults resolve");
    assert_eq!(
        doctor(oidc, zitadel).unwrap().hard_failures,
        0,
        "oidc x directory resolves"
    );
    assert_eq!(
        doctor("tenancy_provider = \"directory\"", "")
            .unwrap()
            .hard_failures,
        0,
        "supabase x directory resolves"
    );
    for (features, table, why) in [
        (oidc, "", "oidc without [identity]"),
        ("", zitadel, "[identity] with supabase"),
        ("identity_provider = \"oidc\"", zitadel, "oidc x basejump"),
        ("identity_provider = \"okta\"", "", "unknown provider"),
    ] {
        let err = doctor(features, table).expect_err(why);
        assert!(
            err.to_string().contains("hard check(s) failed"),
            "{why}: {err}"
        );
    }
}

/// Issue #897: a profile still listing the retired `ui-shell` gets exactly one
/// doctor WARN naming it (the generator no longer runs), and neither the
/// init-scaffolded nor the repo's shipped profiles list a retired generator.
#[test]
fn doctor_warns_on_retired_generators_and_shipped_profiles_list_none() {
    let doctor = |ui_generators: &str| {
        let dir = TempDir::new().unwrap();
        cmd_init(&init_args(dir.path(), "demo-app", Some(repo_root()), false)).unwrap();
        let project = dir.path().join("demo-app");
        fs::write(
            project.join("profiles.toml"),
            format!(
                r#"[profiles.default.meta]
name = "demo-app"
version = "0.1.0"
description = ""

[profiles.default.api]
generators = ["ddl"]

[profiles.default.ui]
generators = [{ui_generators}]
"#
            ),
        )
        .unwrap();
        let resolved =
            load_and_resolve_profile(&project.join("profiles.toml"), "default", None).unwrap();
        let retired = codegraph::init::retired_generators::retired_generators(&resolved);
        let report = cmd_doctor(&DoctorArgs {
            config: project.join("domains.toml"),
            schemas: None,
            classifier: None,
            profiles_config: Some(project.join("profiles.toml")),
            mox_files: vec![project.join("model/common.mox")],
            rosetta_files: vec![],
            ddd_files: vec![],
            evt_files: vec![],
            deploy_files: vec![],
            actor_files: Vec::new(),
            ifml_files: vec![],
            extension_points: None,
            fail_on_findings: false,
            graph_artifact: None,
            emit_graph: None,
            graph_reachability: vec![],
        })
        .unwrap();
        (retired, report.soft_warnings)
    };
    let (retired, with_shell) = doctor(r#""ui_page", "ui-shell""#);
    assert_eq!(retired.len(), 1, "{retired:?}");
    assert_eq!(retired[0].generator, "ui-shell");
    assert_eq!(retired[0].section, "ui");
    assert!(retired[0].reason.contains("(app)"), "{:?}", retired[0]);
    let (none, without_shell) = doctor(r#""ui_page""#);
    assert!(none.is_empty(), "{none:?}");
    assert_eq!(
        with_shell,
        without_shell + 1,
        "the retired generator adds exactly one soft warning"
    );

    // The init scaffold and the repo's shipped profiles list none.
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", Some(repo_root()), false)).unwrap();
    let scaffolded =
        load_and_resolve_profile(&dir.path().join("demo-app/profiles.toml"), "default", None)
            .unwrap();
    assert!(codegraph::init::retired_generators::retired_generators(&scaffolded).is_empty());
    let shipped = repo_root().join("profiles.toml");
    let raw = fs::read_to_string(&shipped).unwrap();
    for (name, _) in codegraph::profile::RETIRED_GENERATORS {
        let quoted = format!("\"{name}\"");
        let quoted_snake = format!("\"{}\"", name.replace('-', "_"));
        assert!(
            !raw.contains(&quoted) && !raw.contains(&quoted_snake),
            "shipped profiles.toml lists the retired generator {name}"
        );
    }
}

/// A schemas directory that exists but is empty is still a misconfiguration
/// in mox mode — the WARN stays.
#[test]
fn doctor_empty_schemas_dir_in_mox_mode_still_warns() {
    let dir = TempDir::new().unwrap();
    let config = copy_doctor_fixture_files(&dir);
    let schemas = dir.path().join("schemas");
    fs::create_dir_all(&schemas).unwrap();
    let mox = dir.path().join("model.mox");
    fs::write(&mox, DOCTOR_MOX).unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config,
        schemas: Some(schemas),
        classifier: None,
        profiles_config: None,
        mox_files: vec![mox],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.model_warnings, 1,
        "empty schemas dir in mox mode must still warn"
    );
}

/// classifier.toml is only required when JSON schemas are present: absent
/// classifier + a schemas dir with JSON is a hard failure.
#[test]
fn doctor_classifier_missing_with_json_schemas_is_hard_failure() {
    let dir = TempDir::new().unwrap();
    let config = copy_fixture_domains(dir.path());
    let schemas = dir.path().join("schemas/common");
    fs::create_dir_all(&schemas).unwrap();
    fs::write(
        schemas.parent().unwrap().join("common/Widget.json"),
        r#"{ "title": "Widget", "type": "object" }"#,
    )
    .unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config,
        schemas: Some(dir.path().join("schemas")),
        classifier: None,
        profiles_config: None,
        mox_files: vec![],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "classifier missing with JSON schemas present should be a hard failure: {err}"
    );
}

/// Doctor's mox compile must accept MULTIPLE --mox-files (one per domain).
#[test]
fn doctor_validates_multiple_mox_files() {
    let dir = TempDir::new().unwrap();
    let mut args = init_args(dir.path(), "demo-app", None, false);
    args.domains = vec!["common".to_string(), "billing".to_string()];
    cmd_init(&args).unwrap();
    let project = dir.path().join("demo-app");

    let summary = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![
            project.join("model/common.mox"),
            project.join("model/billing.mox"),
        ],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(summary.hard_failures, 0);
    assert_eq!(summary.model_warnings, 0);
}

/// Issue #702: a `postgres_schema` naming a schema other than the domain
/// key is a HARD doctor failure — the same predicate the generation-time
/// gate enforces, so doctor and generation cannot drift. Everything else in
/// the fixture is clean (mox-first, compiling model), so the only hard
/// failure is the schema divergence.
#[test]
fn doctor_fails_when_postgres_schema_diverges_from_the_domain_key() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("domains.toml");
    fs::write(
        &config,
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll_legacy"
"#,
    )
    .unwrap();
    let mox = dir.path().join("payroll.mox");
    fs::write(
        &mox,
        "package payroll\n\nclass PayRun {\n    String [1] reference\n}\n",
    )
    .unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config,
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![mox],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .expect_err(
        "postgres_schema diverging from the domain key must be a hard doctor failure (#702)",
    );
    let message = format!("{err}");
    assert!(
        message.contains("hard check"),
        "the divergence must fail doctor as a hard check: {message}"
    );
}

/// The aligned shape — `postgres_schema` equal to the domain key — passes
/// doctor's schema check (the standing fixture shape).
#[test]
fn doctor_aligned_postgres_schema_passes() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("domains.toml");
    fs::write(
        &config,
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
"#,
    )
    .unwrap();
    let mox = dir.path().join("payroll.mox");
    fs::write(
        &mox,
        "package payroll\n\nclass PayRun {\n    String [1] reference\n}\n",
    )
    .unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config,
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![mox],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "aligned postgres_schema must not fail doctor"
    );
}

#[test]
fn doctor_fails_on_missing_schemas() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("domains.toml");
    let classifier = dir.path().join("classifier.toml");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    fs::copy(fixtures.join("domains.toml"), &config).unwrap();
    fs::copy(fixtures.join("classifier.toml"), &classifier).unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config,
        schemas: Some(dir.path().join("schemas")),
        classifier: Some(classifier),
        profiles_config: None,
        mox_files: vec![],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "missing schemas dir should be a hard failure: {err}"
    );
}

fn copy_fixture_domains(dir: &Path) -> PathBuf {
    let config = dir.join("domains.toml");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/domains.toml");
    fs::copy(fixture, &config).unwrap();
    config
}

const DOCTOR_MOX: &str = "package recruiting\n\nclass CandidateType {\n    String name\n}\n";

fn copy_doctor_fixture_files(dir: &TempDir) -> PathBuf {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    fs::copy(
        fixtures.join("classifier.toml"),
        dir.path().join("classifier.toml"),
    )
    .unwrap();
    copy_fixture_domains(dir.path())
}

#[test]
fn doctor_mox_mode_validates_packages_and_allows_missing_schemas() {
    let dir = TempDir::new().unwrap();
    let config = copy_doctor_fixture_files(&dir);
    let mox = dir.path().join("model.mox");
    fs::write(&mox, DOCTOR_MOX).unwrap();

    // The schemas dir does not exist; in mox mode that is the intentional
    // new-project shape (info, no warning); the compiling package matches
    // the fixture's recruiting domain.
    let summary = cmd_doctor(&DoctorArgs {
        config,
        schemas: Some(dir.path().join("schemas")),
        classifier: Some(dir.path().join("classifier.toml")),
        profiles_config: None,
        mox_files: vec![mox],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(summary.hard_failures, 0);
}

#[test]
fn doctor_mox_package_without_domain_entry_is_a_hard_failure() {
    let dir = TempDir::new().unwrap();
    let config = copy_doctor_fixture_files(&dir);
    let mox = dir.path().join("model.mox");
    fs::write(
        &mox,
        "package unknown_package\n\nclass Widget {\n    String name\n}\n",
    )
    .unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config,
        schemas: Some(dir.path().join("schemas")),
        classifier: Some(dir.path().join("classifier.toml")),
        profiles_config: None,
        mox_files: vec![mox],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "unmatched mox package should be a hard failure: {err}"
    );
}

#[test]
fn doctor_broken_mox_file_is_a_hard_failure() {
    let dir = TempDir::new().unwrap();
    let config = copy_doctor_fixture_files(&dir);
    let mox = dir.path().join("broken.mox");
    fs::write(
        &mox,
        "package recruiting\n\nclass Broken {\n    String\n}\n",
    )
    .unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config,
        schemas: Some(dir.path().join("schemas")),
        classifier: Some(dir.path().join("classifier.toml")),
        profiles_config: None,
        mox_files: vec![mox],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "broken mox should be a hard failure: {err}"
    );
}

#[test]
fn add_domain_appends_and_creates_mox_starter() {
    let dir = TempDir::new().unwrap();
    let config = copy_fixture_domains(dir.path());

    cmd_add_domain(&config, "billing", false).unwrap();

    let parsed = codegraph_config::config::parse_domain_config(&config).unwrap();
    assert!(parsed.domains.contains_key("billing"));
    assert_eq!(parsed.domains["billing"].label, "Billing");
    assert_eq!(parsed.domains["billing"].schema_dir, "billing");
    assert_eq!(parsed.domains["billing"].postgres_schema, "billing");

    let model = dir.path().join("model/billing.mox");
    assert!(model.is_file(), "add domain must create model/billing.mox");
    let content = fs::read_to_string(&model).unwrap();
    let compilation = phero_driver::compile_files(
        &[("model/billing.mox".to_string(), content)],
        &phero_driver::DomainImports::default(),
    );
    assert!(
        compilation.model.is_some(),
        "added domain starter must compile: {:?}",
        compilation.diagnostics
    );
    assert_eq!(compilation.model.unwrap().packages[0].name, "billing");

    assert!(
        !dir.path().join("schemas/billing").exists(),
        "add domain must not create a schemas/ directory"
    );

    let err = cmd_add_domain(&config, "billing", false).unwrap_err();
    assert!(
        format!("{err}").contains("already exists"),
        "duplicate domain should be rejected: {err}"
    );
}

#[test]
fn add_domain_rejects_duplicate() {
    let dir = TempDir::new().unwrap();
    let config = copy_fixture_domains(dir.path());

    cmd_add_domain(&config, "billing", false).unwrap();
    let err = cmd_add_domain(&config, "billing", false).unwrap_err();
    assert!(
        format!("{err}").contains("already exists"),
        "duplicate domain should be rejected: {err}"
    );
}

#[test]
fn add_domain_normalizes_name() {
    let dir = TempDir::new().unwrap();
    let config = copy_fixture_domains(dir.path());

    cmd_add_domain(&config, "Billing Accounts", false).unwrap();

    let parsed = codegraph_config::config::parse_domain_config(&config).unwrap();
    assert!(parsed.domains.contains_key("billing_accounts"));
    let model = dir.path().join("model/billing_accounts.mox");
    assert!(model.is_file());
    let content = fs::read_to_string(&model).unwrap();
    let compilation = phero_driver::compile_files(
        &[("model/billing_accounts.mox".to_string(), content)],
        &phero_driver::DomainImports::default(),
    );
    assert!(
        compilation.model.is_some(),
        "normalized domain starter must compile: {:?}",
        compilation.diagnostics
    );
    assert_eq!(
        compilation.model.unwrap().packages[0].name,
        "billing_accounts"
    );
}

#[test]
fn rev_accessor_is_hex_or_empty() {
    let rev = codegraph::rev::codegraph_rev();
    if !rev.is_empty() {
        assert_eq!(rev.len(), 40, "git SHAs are 40 hex chars: {rev}");
        assert!(
            rev.chars().all(|c| c.is_ascii_hexdigit()),
            "rev should be hex: {rev}"
        );
    }
}

// ── doctor: mox `import schema` validation (issue #230) ──

fn write_doctor_import_fixture(dir: &TempDir, mox_body: &str, json: Option<&str>) {
    let config = copy_doctor_fixture_files(dir);
    assert!(config.is_file());
    if let Some(json) = json {
        let schema = dir.path().join("schemas/item.json");
        fs::create_dir_all(schema.parent().unwrap()).unwrap();
        fs::write(schema, json).unwrap();
    }
    let mox = dir.path().join("model.mox");
    fs::write(&mox, mox_body).unwrap();
}

const IMPORT_MOX: &str = "package recruiting\n\nimport schema \"schemas/item.json\" as Item\n\nclass CandidateType {\n    String name\n}\n";

#[test]
fn doctor_valid_import_passes() {
    let dir = TempDir::new().unwrap();
    write_doctor_import_fixture(
        &dir,
        IMPORT_MOX,
        Some(r#"{ "title": "ItemType", "type": "object" }"#),
    );

    cmd_doctor(&DoctorArgs {
        config: dir.path().join("domains.toml"),
        schemas: Some(dir.path().join("schemas")),
        classifier: Some(dir.path().join("classifier.toml")),
        profiles_config: None,
        mox_files: vec![dir.path().join("model.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
}

#[test]
fn doctor_missing_import_target_is_a_hard_failure() {
    let dir = TempDir::new().unwrap();
    write_doctor_import_fixture(&dir, IMPORT_MOX, None);

    let err = cmd_doctor(&DoctorArgs {
        config: dir.path().join("domains.toml"),
        schemas: Some(dir.path().join("schemas")),
        classifier: Some(dir.path().join("classifier.toml")),
        profiles_config: None,
        mox_files: vec![dir.path().join("model.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "missing import target should be a hard failure: {err}"
    );
}

#[test]
fn doctor_invalid_import_json_is_a_hard_failure() {
    let dir = TempDir::new().unwrap();
    write_doctor_import_fixture(&dir, IMPORT_MOX, Some("{ not json"));

    let err = cmd_doctor(&DoctorArgs {
        config: dir.path().join("domains.toml"),
        schemas: Some(dir.path().join("schemas")),
        classifier: Some(dir.path().join("classifier.toml")),
        profiles_config: None,
        mox_files: vec![dir.path().join("model.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "invalid import JSON should be a hard failure: {err}"
    );
}

// ── Rosetta project lifecycle (issue #260) ──

fn init_rosetta_args(dir: &Path, name: &str, domains: &[&str]) -> InitArgs {
    let mut args = init_args(dir, name, None, false);
    args.rosetta = true;
    args.domains = domains.iter().map(|d| d.to_string()).collect();
    args
}

/// `--rosetta` scaffolds a rosetta-first project: `model/<domain>.rosetta`
/// starters (sigil-verified), no `.mox`, no schemas/, no classifier.toml,
/// `rosetta_backend = true` in profiles.toml, and rosetta-first justfile +
/// ops manifest wiring. Default (non---rosetta) output is untouched: every
/// pre-existing test above pins it.
#[test]
fn init_rosetta_scaffolds_expected_tree() {
    let dir = TempDir::new().unwrap();
    let mut args = init_rosetta_args(dir.path(), "demo-app", &["common", "billing"]);
    args.rev = Some("abc123".to_string());
    cmd_init(&args).unwrap();
    let project = dir.path().join("demo-app");

    // One .rosetta starter per domain, no .mox anywhere.
    assert!(project.join("model/common.rosetta").is_file());
    assert!(project.join("model/billing.rosetta").is_file());
    assert!(!project.join("model/common.mox").exists());
    assert_mox_first_layout(&project);

    // Starter verifies through the sigil pipeline and carries the
    // `{app_name}.{domain}` namespace + starter type/enum.
    for domain in ["common", "billing"] {
        let path = project.join("model").join(format!("{domain}.rosetta"));
        let content = fs::read_to_string(&path).unwrap();
        assert!(
            content.contains(&format!("namespace demo_app.{domain}")),
            "namespace must be {{app_name}}.{{domain}}:\n{content}"
        );
        assert!(content.contains("version \"1.0.0\""), "{content}");
        let pascal = "common" == domain;
        assert!(
            content.contains(&format!(
                "type {}Type:",
                if pascal { "Common" } else { "Billing" }
            )),
            "starter type must exist:\n{content}"
        );
        let check = codegraph::init::rosetta_model::verify_rosetta_sources(&[
            codegraph::init::rosetta_model::RosettaFileCheck {
                name: path.display().to_string(),
                text: content,
            },
        ]);
        assert!(
            check.hard_errors.is_empty(),
            "{domain} starter must pass sigil verification: {:?}",
            check.hard_errors
        );
    }

    // domains.toml parses, no entities key, points at the .rosetta models.
    let domains =
        codegraph_config::config::parse_domain_config(&project.join("domains.toml")).unwrap();
    assert!(domains.domains.contains_key("common"));
    assert!(domains.domains.contains_key("billing"));
    let domains_raw = fs::read_to_string(project.join("domains.toml")).unwrap();
    assert!(
        domains_raw.contains("model/common.rosetta"),
        "domains.toml should point at the rosetta model:\n{domains_raw}"
    );
    assert!(!domains_raw.contains(".mox"), "{domains_raw}");

    // profiles.toml carries the rosetta feature and still resolves.
    let profiles_raw = fs::read_to_string(project.join("profiles.toml")).unwrap();
    assert!(
        profiles_raw.contains("rosetta_backend = true"),
        "profiles.toml must enable rosetta_backend:\n{profiles_raw}"
    );
    let resolved =
        load_and_resolve_profile(&project.join("profiles.toml"), "default", None).unwrap();
    BuildPlan::from_profile(&resolved, &CapabilityRegistry::new()).unwrap();

    // justfile recipes pass --rosetta-files per domain, not --mox-files.
    let justfile = fs::read_to_string(project.join("justfile")).unwrap();
    assert!(
        justfile.contains("--rosetta-files model/common.rosetta"),
        "justfile recipes must pass --rosetta-files per domain:\n{justfile}"
    );
    assert!(!justfile.contains("--mox-files"), "{justfile}");
    let graph_binary = format!(
        "{}-graph",
        project
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
    );
    assert_graph_invocations_are_release(&justfile, &graph_binary, "rosetta justfile");

    // Ops manifest seeds rosetta_files and loads via OpsConfig::load.
    let manifest_raw = fs::read_to_string(project.join("codegraph-ops.toml")).unwrap();
    assert!(
        manifest_raw
            .contains(r#"rosetta_files = ["model/common.rosetta", "model/billing.rosetta"]"#),
        "manifest must list one rosetta file per domain in domain order:\n{manifest_raw}"
    );
    assert!(!manifest_raw.contains("mox_files"), "{manifest_raw}");
    let cfg = codegraph_ops::OpsConfig::load(&project.join("codegraph-ops.toml"))
        .expect("emitted manifest must load via OpsConfig::load");
    assert_eq!(
        cfg.manifest.rosetta_files,
        vec![
            "model/common.rosetta".to_string(),
            "model/billing.rosetta".to_string()
        ]
    );
}

/// CI workflow coherence for rosetta-first scaffolds (issue #346): the
/// generate step must pass --rosetta-files per domain (mirroring the
/// justfile's per-domain loop), never --mox-files; the ops-api service must
/// be a pgmq-bundled postgres image (the generated domain-event triggers
/// require the pgmq extension — plain postgres inserts 500); and the
/// app_user serving pool URL must be pinned to the migration's
/// `app_user`/`app_user_pass` convention.
#[test]
fn init_rosetta_ci_is_rosetta_first() {
    let dir = TempDir::new().unwrap();
    let mut args = init_rosetta_args(dir.path(), "demo-app", &["common", "billing"]);
    args.rev = Some("abc123".to_string());
    cmd_init(&args).unwrap();
    let project = dir.path().join("demo-app");

    let ci = fs::read_to_string(project.join(".github/workflows/ci.yml")).unwrap();
    assert!(
        ci.contains("--rosetta-files model/common.rosetta"),
        "ci.yml generate step must pass --rosetta-files per domain:\n{ci}"
    );
    assert!(
        ci.contains("--rosetta-files model/billing.rosetta"),
        "ci.yml generate step must pass --rosetta-files per domain:\n{ci}"
    );
    assert!(
        !ci.contains("--mox-files"),
        "rosetta-first ci.yml must not reference --mox-files:\n{ci}"
    );
    assert!(
        ci.contains("pgmq"),
        "ops-api postgres service must be a pgmq-capable image \
         (domain-event triggers need the pgmq extension):\n{ci}"
    );
    assert!(
        ci.contains("APP_DATABASE_URL"),
        "ci.yml must set the app_user serving pool URL:\n{ci}"
    );
}

/// THE rosetta acceptance gate: a fresh `init --rosetta` scaffold must
/// generate with ONLY --rosetta-files + --config (no --schemas, no
/// --classifier), producing DDL for the starter type and its status
/// codelist.
#[tokio::test]
async fn init_rosetta_scaffold_runs_rosetta_first() {
    let dir = TempDir::new().unwrap();
    let root = repo_root().canonicalize().unwrap();
    let mut args = init_rosetta_args(dir.path(), "demo-app", &["common"]);
    args.codegraph_path = Some(root);
    cmd_init(&args).unwrap();
    let project = dir.path().join("demo-app");

    let rosetta_files = vec![project.join("model/common.rosetta")];
    let output = project.join("generated");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &project.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            rosetta_files: &rosetta_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(project.join("profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .unwrap();

    let generated: Vec<PathBuf> = walkdir::WalkDir::new(&output)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.path().to_path_buf())
        .collect();
    assert!(
        !generated.is_empty(),
        "rosetta-first generation must produce files"
    );

    let migrations_dir = output.join("migrations");
    let mut ddl = String::new();
    for entry in fs::read_dir(&migrations_dir).unwrap_or_else(|e| {
        panic!(
            "migrations dir missing under {}: {e}",
            migrations_dir.display()
        )
    }) {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) == Some("sql") {
            ddl.push_str(&fs::read_to_string(&path).unwrap());
            ddl.push('\n');
        }
    }
    assert!(
        ddl.contains("CREATE TABLE IF NOT EXISTS common.common "),
        "DDL must contain the starter type's table (CommonType strips the \
         Type suffix → table common, the codelist is common.common_status):\n{ddl}"
    );
    assert!(
        ddl.contains("common_status"),
        "DDL must contain the starter enum's codelist table (CommonStatus → common_status):\n{ddl}"
    );
}

/// Doctor with --rosetta-files only (the wrapper's new default on rosetta
/// scaffolds) must pass with zero hard failures and zero model warnings.
#[test]
fn doctor_rosetta_starter_has_zero_model_warnings() {
    let dir = TempDir::new().unwrap();
    let mut args = init_rosetta_args(dir.path(), "demo-app", &["common"]);
    args.codegraph_path = Some(repo_root());
    cmd_init(&args).unwrap();
    let project = dir.path().join("demo-app");

    let summary = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![],
        rosetta_files: vec![project.join("model/common.rosetta")],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(summary.hard_failures, 0);
    assert_eq!(summary.model_warnings, 0);
}

/// A rosetta file failing sigil verification (parse/lower/resolve) is a
/// hard failure, mirroring check_mox_files semantics.
#[test]
fn doctor_broken_rosetta_file_is_a_hard_failure() {
    let dir = TempDir::new().unwrap();
    let config = copy_fixture_domains(dir.path());
    let broken = dir.path().join("model/broken.rosetta");
    fs::create_dir_all(broken.parent().unwrap()).unwrap();
    fs::write(&broken, "namespace recruiting\n\ntype Broken:\n\tname\n").unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config,
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![],
        rosetta_files: vec![broken],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "broken rosetta file should be a hard failure: {err}"
    );
}

/// A namespace whose last segment matches no domains.toml key is a WARNING
/// (not a hard failure): compute_generation_order silently drops such
/// schemas, so the project would generate nothing for it.
#[test]
fn doctor_rosetta_namespace_without_domain_entry_warns() {
    let dir = TempDir::new().unwrap();
    let config = copy_fixture_domains(dir.path());
    let file = dir.path().join("model/orphan.rosetta");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        "namespace nz.example.orphan\nversion \"1.0.0\"\n\ntype OrphanType:\n\tname string (1..1)\n",
    )
    .unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config,
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![],
        rosetta_files: vec![file],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "namespace mismatch warns, not fails"
    );
    assert!(
        summary.soft_warnings >= 1 && summary.model_warnings >= 1,
        "unmatched namespace must warn: {summary:?}"
    );
}

/// `import <ns>.*` line-scan: an imported namespace with no file among
/// --rosetta-files whose last segment also matches no domain key warns.
#[test]
fn doctor_rosetta_import_without_matching_file_warns() {
    let dir = TempDir::new().unwrap();
    let config = copy_fixture_domains(dir.path());
    let file = dir.path().join("model/recruiting.rosetta");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        concat!(
            "namespace nz.example.recruiting\nversion \"1.0.0\"\n\n",
            "import nz.example.ghost.*\n\ntype CandidateType:\n\tname string (1..1)\n"
        ),
    )
    .unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config,
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![],
        rosetta_files: vec![file],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(summary.hard_failures, 0);
    assert!(
        summary.soft_warnings >= 1,
        "import of an unprovided, domain-less namespace must warn: {summary:?}"
    );
}

/// `add domain` on a rosetta-first project (auto-detected via
/// model/*.rosetta, or forced with --rosetta) creates a sigil-verified
/// .rosetta starter and appends the domains.toml entry.
#[test]
fn add_domain_rosetta_mode_creates_rosetta_starter() {
    let dir = TempDir::new().unwrap();
    let args = init_rosetta_args(dir.path(), "demo-app", &["common"]);
    cmd_init(&args).unwrap();
    let project = dir.path().join("demo-app");
    let config = project.join("domains.toml");

    // Auto-detect: model/common.rosetta present.
    cmd_add_domain(&config, "billing", false).unwrap();

    let parsed = codegraph_config::config::parse_domain_config(&config).unwrap();
    assert!(parsed.domains.contains_key("billing"));

    let model = project.join("model/billing.rosetta");
    assert!(
        model.is_file(),
        "add domain must create model/billing.rosetta"
    );
    assert!(
        !project.join("model/billing.mox").exists(),
        "rosetta mode must not create a .mox starter"
    );
    let content = fs::read_to_string(&model).unwrap();
    assert!(
        content.contains("namespace demo_app.billing"),
        "added starter must carry the project-namespaced namespace:\n{content}"
    );
    let check = codegraph::init::rosetta_model::verify_rosetta_sources(&[
        codegraph::init::rosetta_model::RosettaFileCheck {
            name: "model/billing.rosetta".to_string(),
            text: content,
        },
    ]);
    assert!(
        check.hard_errors.is_empty(),
        "added starter must pass sigil verification: {:?}",
        check.hard_errors
    );

    assert!(
        !project.join("schemas/billing").exists(),
        "add domain must not create a schemas/ directory"
    );

    let err = cmd_add_domain(&config, "billing", false).unwrap_err();
    assert!(
        format!("{err}").contains("already exists"),
        "duplicate domain should be rejected: {err}"
    );
}

// ── doctor --deploy-files (pherolang #49) ────────────────────────────────────

/// A self-contained standalone deployment (no imports): compiles clean on
/// a monolith scaffold — the topology cross-check agrees (standalone
/// profile, monolith plan), and the fresh scaffold's domains.toml declares
/// no entities so coverage is silent.
#[test]
fn doctor_deploy_files_compile_clean_with_matching_topology() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");
    let deploy = project.join("svc.deploy");
    fs::write(
        &deploy,
        concat!(
            "application Shop {\n",
            "    component api: api { replicas: 2 }\n",
            "    component db: database { engine: sqlite }\n",
            "    connects api -> db\n",
            "}\n",
            "\n",
            "profile local {\n",
            "    target: standalone\n",
            "}\n",
            "\n",
            "deployment dev for Shop {\n",
            "    use local\n",
            "}\n",
        ),
    )
    .unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![deploy],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "a clean deploy agreeing with the monolith plan must not fail"
    );
}

/// Cross-check (a), profile side: a cloudflareWorkers profile with the
/// monolith topology is a HARD failure — the plan cannot host the
/// declared components.
#[test]
fn doctor_deploy_workers_profile_conflicts_with_monolith_topology() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");
    let deploy = project.join("svc.deploy");
    fs::write(
        &deploy,
        concat!(
            "application Shop {\n",
            "    component api: api { replicas: 2 }\n",
            "    component db: database { engine: d1 }\n",
            "    connects api -> db\n",
            "}\n",
            "\n",
            "profile edge {\n",
            "    target: cloudflareWorkers\n",
            "}\n",
            "\n",
            "deployment prod for Shop {\n",
            "    use edge\n",
            "}\n",
        ),
    )
    .unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![deploy],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "workers profile on a monolith plan must be a hard failure: {err}"
    );
}

/// Cross-check (a), topology side: the Workers topology with no
/// cloudflareWorkers profile in any deploy model is a HARD failure.
#[test]
fn doctor_workers_topology_without_deploy_profile_is_hard_failure() {
    let dir = TempDir::new().unwrap();
    let mut args = init_args(dir.path(), "demo-app", None, false);
    args.deployment_topology = "workers".to_string();
    cmd_init(&args).unwrap();
    let project = dir.path().join("demo-app");
    let deploy = project.join("svc.deploy");
    fs::write(
        &deploy,
        concat!(
            "application Shop {\n",
            "    component api: api { replicas: 2 }\n",
            "    component db: database { engine: sqlite }\n",
            "    connects api -> db\n",
            "}\n",
            "\n",
            "profile local {\n",
            "    target: standalone\n",
            "}\n",
            "\n",
            "deployment dev for Shop {\n",
            "    use local\n",
            "}\n",
        ),
    )
    .unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![deploy],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "workers topology without a workers profile must be a hard failure: {err}"
    );
}

/// Cross-check (b): a domains.toml domain with entities but no matching
/// application component WARNs (soft) — never a hard failure.
#[test]
fn doctor_deploy_component_coverage_gap_warns_but_does_not_fail() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");
    let config = project.join("domains.toml");
    let toml = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("{toml}\nentities = [\"Widget\"]\n")).unwrap();
    // One application whose components do NOT carry the domain's name:
    // the coverage gap warns.
    let deploy = project.join("svc.deploy");
    fs::write(
        &deploy,
        concat!(
            "application Shop {\n",
            "    component api: api { replicas: 2 }\n",
            "    component db: database { engine: sqlite }\n",
            "    connects api -> db\n",
            "}\n",
            "\n",
            "profile local {\n",
            "    target: standalone\n",
            "}\n",
            "\n",
            "deployment dev for Shop {\n",
            "    use local\n",
            "}\n",
        ),
    )
    .unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config,
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![deploy],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "a coverage gap is advisory, never a hard failure"
    );
    assert!(
        summary.soft_warnings >= 1,
        "the coverage gap must warn (soft)"
    );
}

// ── doctor --ifml-files (issue #468 phase 1) ───────────────────────────────

const DOCTOR_IFML: &str = concat!(
    "domain \"portal\" { schema \"portal\"; }\n",
    "\n",
    "import \"portal.actor\";\n",
    "\n",
    "view \"Dashboard\" {\n",
    "    label \"Dashboard\";\n",
    "\n",
    "    component \"summary\" {\n",
    "        type: details;\n",
    "        data: Thing;\n",
    "        fields: [title];\n",
    "\n",
    "        on edit -> navigate(\"Editor\");\n",
    "    }\n",
    "}\n",
    "\n",
    "view \"Editor\" {\n",
    "    label \"Editor\";\n",
    "\n",
    "    component \"form\" {\n",
    "        type: form;\n",
    "        data: Thing;\n",
    "\n",
    "        on cancel -> navigate(\"Dashboard\");\n",
    "    }\n",
    "}\n",
);

const DOCTOR_IFML_ACTOR: &str = concat!(
    "import \"portal.mox\"\n",
    "\n",
    "actors Portal {\n",
    "    actor Admin\n",
    "\n",
    "    capability ManageThing on Thing\n",
    "\n",
    "    grant Admin {\n",
    "        permit ManageThing\n",
    "    }\n",
    "}\n",
);

const DOCTOR_IFML_MOX: &str = concat!(
    "package portal\n",
    "\n",
    "class Thing {\n",
    "    String title\n",
    "}\n",
);

/// A well-formed .ifml with a resolvable policy import parses clean and
/// contributes zero hard failures.
#[test]
fn doctor_ifml_files_parse_clean_and_resolve_policy() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");
    fs::write(project.join("portal.mox"), DOCTOR_IFML_MOX).unwrap();
    fs::write(project.join("portal.actor"), DOCTOR_IFML_ACTOR).unwrap();
    let ifml = project.join("app.ifml");
    fs::write(&ifml, DOCTOR_IFML).unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![ifml],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "a clean ifml model with a compiling policy import must not fail"
    );
}

/// An `import "….actor"` whose file is missing is a HARD failure: the run
/// path warns-and-continues past it, so doctor is the only gate.
#[test]
fn doctor_ifml_missing_policy_import_is_hard_failure() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");
    let ifml = project.join("app.ifml");
    fs::write(&ifml, DOCTOR_IFML).unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![ifml],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "a missing policy import must be a hard failure: {err}"
    );
}

/// A .ifml that does not parse is a hard failure.
#[test]
fn doctor_ifml_parse_error_is_hard_failure() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");
    let ifml = project.join("broken.ifml");
    fs::write(&ifml, "view { this is not ifml").unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![ifml],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "an unparseable ifml file must be a hard failure: {err}"
    );
}

// ── extension-points doctor check (issue #503) ──

const EXT_POINTS_HAPPY: &str = r#"
[payroll-sync]
name = "Payroll Sync"
description = "Synchronise employee and pay data"
cardinality = "exclusive"
entities = ["common.common_todo_list", "common.common_todo_item"]
directions = ["push"]
"#;

const EXT_POINTS_UNKNOWN_ENTITY: &str = r#"
[payroll-sync]
name = "Payroll Sync"
description = "Synchronise employee and pay data"
cardinality = "exclusive"
entities = ["common.nonexistent_entity"]
directions = ["push"]
"#;

const EXT_POINTS_UNKNOWN_VOCABULARY: &str = r#"
[payroll-sync]
name = "Payroll Sync"
description = "Synchronise employee and pay data"
cardinality = "many"
entities = ["common.common_todo_list"]
directions = ["sideways"]
"#;

fn doctor_with_ext_points(ext_toml: &str) -> std::io::Result<String> {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", Some(repo_root()), false)).unwrap();
    let project = dir.path().join("demo-app");
    let ext_path = project.join("extension-points.toml");
    fs::write(&ext_path, ext_toml).unwrap();

    let result = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: Some(ext_path),
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    });
    match result {
        Ok(summary) => Ok(format!("ok: {} hard", summary.hard_failures)),
        Err(e) => Ok(format!("{e}")),
    }
}

#[test]
fn doctor_validates_extension_points() {
    // Happy path: covered refs exist in the scaffold model — zero failures.
    let out = doctor_with_ext_points(EXT_POINTS_HAPPY).unwrap();
    assert!(
        out.starts_with("ok: 0 hard"),
        "a covering extension-points config must pass doctor: {out}"
    );

    // Unknown entity ref (model source present): hard failure.
    let out = doctor_with_ext_points(EXT_POINTS_UNKNOWN_ENTITY).unwrap();
    assert!(
        out.contains("hard check"),
        "an unknown entity ref must be a hard failure: {out}"
    );

    // Unknown cardinality/direction values: parse errors are hard failures.
    let out = doctor_with_ext_points(EXT_POINTS_UNKNOWN_VOCABULARY).unwrap();
    assert!(
        out.contains("hard check"),
        "unknown vocabulary values must be a hard failure: {out}"
    );
}

/// Issue #511: every doctor run carrying the push plane hears the
/// signing advisory once — installations without `signing_secret`
/// deliver unsigned events until provisioned.
#[test]
fn doctor_ext_points_advises_signing_secret_provisioning() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");
    let ext_path = project.join("extension-points.toml");
    fs::write(&ext_path, EXT_POINTS_HAPPY).unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: Some(ext_path),
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "the signing advisory is advisory, never a hard failure"
    );
    assert!(
        summary.soft_warnings >= 1,
        "the signing advisory must warn (soft)"
    );
}

/// Doctor over the push plane with `ext_toml`; returns the summary.
fn doctor_summary_with_ext_points(
    ext_toml: &str,
) -> Result<codegraph::init::commands::DoctorSummary, String> {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");
    let ext_path = project.join("extension-points.toml");
    fs::write(&ext_path, ext_toml).unwrap();
    cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: Some(ext_path),
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .map_err(|e| e.to_string())
}

/// Issue #566: a consumer that HAS provisioned per-installation signing
/// secrets asserts it declaratively (`[push_plane]
/// signing_secret_provisioned = true` in extension-points.toml) and the #511
/// advisory goes quiet — exactly one fewer soft warning than the default.
/// The advisory stays ON by default and when the key is `false`.
#[test]
fn doctor_signing_advisory_is_silenced_only_by_an_explicit_provisioning_signal() {
    let baseline = doctor_summary_with_ext_points(EXT_POINTS_HAPPY).unwrap();
    let provisioned = doctor_summary_with_ext_points(&format!(
        "[push_plane]\nsigning_secret_provisioned = true\n{EXT_POINTS_HAPPY}"
    ))
    .expect("the provisioning signal parses (no hard failure)");
    let declined = doctor_summary_with_ext_points(&format!(
        "[push_plane]\nsigning_secret_provisioned = false\n{EXT_POINTS_HAPPY}"
    ))
    .expect("the provisioning signal parses (no hard failure)");
    assert_eq!(provisioned.hard_failures, 0, "the signal parses");
    assert_eq!(declined.hard_failures, 0, "the signal parses");
    assert_eq!(
        provisioned.soft_warnings + 1,
        baseline.soft_warnings,
        "an explicit provisioning signal removes exactly the #511 advisory"
    );
    assert_eq!(
        declined.soft_warnings, baseline.soft_warnings,
        "`false` keeps the advisory ON"
    );
}

/// Issue #566: the `[push_plane]` table is strict — a misspelled key is a
/// parse error (hard), never a silently ignored signal.
#[test]
fn doctor_push_plane_table_rejects_unknown_keys() {
    let err = doctor_summary_with_ext_points(&format!(
        "[push_plane]\nsigning_secrets_provisioned = true\n{EXT_POINTS_HAPPY}"
    ))
    .expect_err("a typo must fail loudly");
    assert!(err.contains("hard check"), "{err}");
}

const WORKERS_DEPLOY_NO_COMMON_COMPONENT: &str = concat!(
    "application Shop {\n",
    "    component api: api { replicas: 2 }\n",
    "    component db: database { engine: d1 }\n",
    "    connects api -> db\n",
    "}\n",
    "\n",
    "profile cf {\n",
    "    target: cloudflareWorkers\n",
    "}\n",
    "\n",
    "deployment prod for Shop {\n",
    "    use cf\n",
    "}\n",
);

const WORKERS_DEPLOY_WITH_COMMON_COMPONENT: &str = concat!(
    "application Shop {\n",
    "    component common: api { replicas: 2 }\n",
    "    component db: database { engine: d1 }\n",
    "    connects common -> db\n",
    "}\n",
    "\n",
    "profile cf {\n",
    "    target: cloudflareWorkers\n",
    "}\n",
    "\n",
    "deployment prod for Shop {\n",
    "    use cf\n",
    "}\n",
);

/// Issue #510: a push-covered domain with no api/worker deploy component
/// warns (soft) — the deferred #503 cross-check. Advisory: hard failures
/// stay zero, and the mox-first warning matrix is untouched.
#[test]
fn doctor_ext_points_push_covered_domain_without_deploy_component_warns() {
    let dir = TempDir::new().unwrap();
    let mut args = init_args(dir.path(), "demo-app", None, false);
    args.deployment_topology = "workers".to_string();
    args.persistence_provider = "cornucopia".to_string();
    cmd_init(&args).unwrap();
    let project = dir.path().join("demo-app");
    let deploy = project.join("svc.deploy");
    fs::write(&deploy, WORKERS_DEPLOY_NO_COMMON_COMPONENT).unwrap();
    let ext_path = project.join("extension-points.toml");
    fs::write(&ext_path, EXT_POINTS_HAPPY).unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![deploy],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: Some(ext_path),
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "a covered domain without a deploy component is advisory, never hard"
    );
    assert!(
        summary.soft_warnings >= 1,
        "the push-covered domain 'common' must warn (soft)"
    );
}

/// The matching case: an api component named after the covered domain
/// adds NO warning over the identical doctor run without extension
/// points (the baseline is deterministic within one environment).
#[test]
fn doctor_ext_points_push_covered_domain_with_matching_component_no_extra_warn() {
    let dir = TempDir::new().unwrap();
    let mut args = init_args(dir.path(), "demo-app", None, false);
    args.deployment_topology = "workers".to_string();
    args.persistence_provider = "cornucopia".to_string();
    cmd_init(&args).unwrap();
    let project = dir.path().join("demo-app");
    let deploy = project.join("svc.deploy");
    fs::write(&deploy, WORKERS_DEPLOY_WITH_COMMON_COMPONENT).unwrap();
    let ext_path = project.join("extension-points.toml");
    fs::write(&ext_path, EXT_POINTS_HAPPY).unwrap();

    let with_points = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![deploy.clone()],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: Some(ext_path),
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    let baseline = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![deploy],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        with_points.hard_failures, 0,
        "the matching-component deploy must agree with the workers plan"
    );
    assert_eq!(
        with_points.soft_warnings,
        baseline.soft_warnings + 1,
        "a covered domain with a matching api/worker component must add no warning \
         beyond the #511 signing advisory (+1)"
    );
}

// ── function bindings doctor gate (issues #450/#337) ────────────────────

const FUNC_BINDINGS_ROSETTA: &str = "namespace gen.store\n\ntype WidgetType:\n\tlabel string (1..1)\n\nfunc OrderScore:\n\tinputs:\n\t\tamount number (1..1)\n\toutput:\n\t\tresult number (1..1)\n\tset result:\n\t\tamount\n";

fn doctor_with_functions(domains_extra: &str, profiles_extra: Option<&str>) -> Option<String> {
    let dir = TempDir::new().unwrap();
    let project = dir.path().join("demo-app");
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let rosetta = project.join("model/store.rosetta");
    fs::create_dir_all(rosetta.parent().unwrap()).unwrap();
    fs::write(&rosetta, FUNC_BINDINGS_ROSETTA).unwrap();
    let domains = project.join("domains.toml");
    let mut toml = fs::read_to_string(&domains).unwrap();
    // The scaffolded starter model declares a .mox file; drop that entry so
    // the missing model does not muddy the function-binding signal.
    toml = toml
        .lines()
        .filter(|line| !line.trim_start().starts_with("mox_files"))
        .collect::<Vec<_>>()
        .join("\n");
    toml.push('\n');
    toml.push_str(domains_extra);
    fs::write(&domains, toml).unwrap();

    let profiles_config = profiles_extra.map(|extra| {
        let profiles = project.join("profiles.toml");
        fs::write(
            &profiles,
            format!(
                r#"
[profiles.default.meta]
name = "demo-app"
version = "1.0.0"
description = "function bindings doctor gate"

[profiles.default.features]
rosetta_backend = true
database_target = "sqlite"

[profiles.default.api]
generators = ["functions"]
{extra}
"#
            ),
        )
        .unwrap();
        profiles
    });

    let result = cmd_doctor(&DoctorArgs {
        config: domains,
        schemas: None,
        classifier: None,
        profiles_config,
        mox_files: vec![],
        rosetta_files: vec![rosetta],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    });
    match result {
        Ok(summary) => Some(format!("ok: {} hard", summary.hard_failures)),
        Err(e) => Some(format!("{e}")),
    }
}

#[test]
fn doctor_validates_function_bindings() {
    // Known function, valid values: no hard failures.
    let out = doctor_with_functions(
        "\n[functions.\"OrderScore\"]\nimplementation = \"manual\"\n",
        None,
    );
    let out = out.unwrap();
    assert!(
        out.starts_with("ok:"),
        "a known function with valid values must pass: {out}"
    );

    // Unknown function name: hard failure naming the offender.
    let out = doctor_with_functions("\n[functions.\"NoSuchFunc\"]\n", None).unwrap();
    assert!(
        out.contains("hard check") || !out.starts_with("ok:"),
        "{out}"
    );
    // `sql` on the postgres target (no profiles.toml ⇒ default): passes.
    let out = doctor_with_functions(
        "\n[functions.\"OrderScore\"]\nimplementation = \"sql\"\n",
        None,
    )
    .unwrap();
    assert!(out.starts_with("ok:"), "sql on postgres must pass: {out}");

    // `sql` on a sqlite-target profile: hard failure naming the function.
    let out = doctor_with_functions(
        "\n[functions.\"OrderScore\"]\nimplementation = \"sql\"\n",
        Some(""),
    )
    .unwrap();
    assert!(
        out.contains("hard check") || !out.starts_with("ok:"),
        "sql on sqlite must fail: {out}"
    );
}

/// Media storage doctor gate (issue #625 PR-A): the graph-free checks
/// (provider capability matrix + key template) run in doctor exactly as
/// they run in the generation path — the shared validator, so the two
/// cannot drift. Structural `[media]` checks ride the domains.toml parse.
fn doctor_with_media(domains_extra: &str) -> Option<String> {
    let dir = TempDir::new().unwrap();
    let project = dir.path().join("demo-app");
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let domains = project.join("domains.toml");
    let toml = fs::read_to_string(&domains).unwrap();
    // Drop the scaffolded mox manifest entry: the missing starter model
    // must not muddy the media signal.
    let toml = toml
        .lines()
        .filter(|line| !line.trim_start().starts_with("mox_files"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&domains, format!("{toml}\n{domains_extra}")).unwrap();

    let result = cmd_doctor(&DoctorArgs {
        config: domains,
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    });
    match result {
        Ok(summary) => Some(format!(
            "ok: {} hard, {} soft",
            summary.hard_failures, summary.soft_warnings
        )),
        Err(e) => Some(format!("{e}")),
    }
}

fn s3_media(endpoint_line: &str) -> String {
    format!(
        "\n[domains.common.media]\nprovider = \"s3\"\nupload_mode = \"through-app\"\nbucket = \"b\"\nmax_bytes = 1000\naccept = [\"image/png\"]\n\n[domains.common.media.s3]\n{endpoint_line}\n"
    )
}

fn soft_count(out: &str) -> usize {
    out.rsplit(", ")
        .next()
        .and_then(|t| t.strip_suffix(" soft"))
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("doctor summary shape: {out}"))
}

/// Issue #795: `provider = "s3"` requires an endpoint (hard), and a plain
/// `http://` endpoint WARNs off loopback (soft — never on a local store).
#[test]
fn doctor_validates_the_s3_endpoint() {
    let missing = doctor_with_media(&s3_media("region = \"us-east-1\"")).unwrap();
    assert!(
        !missing.starts_with("ok: 0 hard"),
        "s3 without an endpoint must hard-fail doctor: {missing}"
    );
    let https = doctor_with_media(&s3_media("endpoint = \"https://s3.example.com\"")).unwrap();
    assert!(https.starts_with("ok: 0 hard"), "{https}");
    let loopback = doctor_with_media(&s3_media("endpoint = \"http://127.0.0.1:9000\"")).unwrap();
    assert!(loopback.starts_with("ok: 0 hard"), "{loopback}");
    let remote = doctor_with_media(&s3_media("endpoint = \"http://s3.internal:9000\"")).unwrap();
    assert!(remote.starts_with("ok: 0 hard"), "{remote}");
    assert_eq!(
        soft_count(&loopback),
        soft_count(&https),
        "loopback http is quiet"
    );
    assert_eq!(
        soft_count(&remote),
        soft_count(&https) + 1,
        "plain http off loopback is exactly one WARN: {remote} vs {https}"
    );
}

#[test]
fn doctor_validates_media_matrix_and_template() {
    // Valid matrix + template: zero hard failures.
    let out = doctor_with_media(
        "\n[domains.common.media]\nprovider = \"supabase\"\nupload_mode = \"client-direct\"\nbucket = \"person-media\"\nmax_bytes = 5242880\naccept = [\"image/png\"]\n",
    )
    .unwrap();
    assert!(
        out.starts_with("ok: 0 hard"),
        "valid media config must pass: {out}"
    );

    // Matrix refusal (r2 cannot serve client-direct): one hard failure.
    let out = doctor_with_media(
        "\n[domains.common.media]\nprovider = \"r2\"\nupload_mode = \"client-direct\"\nbucket = \"b\"\nmax_bytes = 1000\naccept = [\"image/png\"]\n\n[domains.common.media.r2]\nbinding = \"MEDIA\"\n",
    )
    .unwrap();
    assert!(
        out.contains("1 hard check"),
        "r2 + client-direct must hard-fail doctor: {out}"
    );

    // Broken key template: one hard failure.
    let out = doctor_with_media(
        "\n[domains.common.media]\nprovider = \"supabase\"\nupload_mode = \"client-direct\"\nbucket = \"b\"\nmax_bytes = 1000\naccept = [\"image/png\"]\nkey_template = \"{org}/{bucket}\"\n",
    )
    .unwrap();
    assert!(
        out.contains("1 hard check"),
        "an unknown key placeholder must hard-fail doctor: {out}"
    );

    // One provider per app in v1 (issue #625 PR-B): two domains with
    // different providers — one hard failure, the SAME shared validator
    // the run path runs.
    let out = doctor_with_media(
        "\n[domains.common.media]\nprovider = \"supabase\"\nupload_mode = \"client-direct\"\nbucket = \"person-media\"\nmax_bytes = 5242880\naccept = [\"image/png\"]\n\n[domains.billing]\nlabel = \"Billing\"\nschema_dir = \"billing\"\npostgres_schema = \"billing\"\n\n[domains.billing.media]\nprovider = \"r2\"\nupload_mode = \"through-app\"\nbucket = \"billing-media\"\nmax_bytes = 1000\naccept = [\"image/png\"]\n\n[domains.billing.media.r2]\nbinding = \"MEDIA\"\n",
    )
    .unwrap();
    assert!(
        out.contains("1 hard check"),
        "mixed providers must hard-fail doctor: {out}"
    );
}

/// The union integrity stage (pherolang #114): a granted-but-uncarried
/// capability is a hard doctor failure, and the same union wired cleanly
/// passes. Actors arrive through the `.ifml` policy import — the only
/// actor path doctor has.
#[test]
fn doctor_union_integrity_flags_granted_but_uncarried_capability() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", Some(repo_root()), false)).unwrap();
    let project = dir.path().join("demo-app");
    let model = project.join("model");

    // The union stage's surfaces must belong to a known domain (the mox
    // check cross-references domains.toml).
    cmd_add_domain(&project.join("domains.toml"), "crm", false).unwrap();
    fs::write(
        model.join("crm.mox"),
        "package nz.example.crm\n\nclass Customer {\n    String name\n}\n",
    )
    .unwrap();
    let ddd = r#"import "crm.mox";

application Crm {
    base nz.example.crm
    module crm {
        service CustomerService {
            inject CustomerRepository;
            activate => CustomerRepository.save capability ManageCustomer;
        }
        entity Customer scaffold repository CustomerRepository {
            findById;
            findAll;
            save;
        }
    }
}
"#;
    let actor = r#"import "crm.mox"

actors Crm {
    actor admin

    capability ManageCustomer on Customer
    capability ApproveCustomer on Customer

    grant admin {
        permit ManageCustomer
        permit ApproveCustomer
    }
}
"#;
    let ifml = r#"domain "crm" {
    schema "crm";
}
import "crm.actor";

view "CustomerList" {
    roles: [admin];
    component "customers" {
        type: list;
        data: Customer;
        fields: [name];
    }
}
"#;

    // Dirty: ApproveCustomer is granted but no operation carries it.
    fs::write(model.join("crm.ddd"), ddd).unwrap();
    fs::write(model.join("crm.actor"), actor).unwrap();
    fs::write(model.join("crm.ifml"), ifml).unwrap();
    // pherolang #128 downgraded the granted-but-uncarried capability to a
    // WARNING (carried-capability tracking is not reliable across every
    // op-emitting surface) — doctor surfaces it as a soft warning, not a
    // hard failure.
    let summary = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![model.join("common.mox"), model.join("crm.mox")],
        rosetta_files: vec![],
        ddd_files: vec![model.join("crm.ddd")],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![model.join("crm.ifml")],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .expect("the dangling grant soft-warns (upstream #128)");
    assert_eq!(
        summary.hard_failures, 0,
        "the uncarried capability is a soft warning now"
    );
    assert!(
        summary.soft_warnings >= 1,
        "the dangling grant must warn: {summary:?}"
    );

    // Clean: drop the dangling grant; the same union passes.
    let actor_clean = actor.replace("    permit ApproveCustomer\n", "");
    let actor_clean = actor_clean.replace("    capability ApproveCustomer on Customer\n", "");
    fs::write(model.join("crm.actor"), actor_clean).unwrap();
    let summary = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![model.join("common.mox"), model.join("crm.mox")],
        rosetta_files: vec![],
        ddd_files: vec![model.join("crm.ddd")],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![model.join("crm.ifml")],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "the wired union must pass the integrity stage"
    );
}

/// WS5: `codegraph doctor --ddd-files` warns on ENTITY-UNBOUND service
/// ops — the graph-free mirror of the run path's dead-surface WARN (issue
/// #590, Ask 1). An op binds no entity when it carries no capability
/// class reference, no delegation to a repository of the model, and no
/// class-typed param/return. WARN only, never fatal; fully-bound models
/// stay quiet (no false positives).
#[test]
fn doctor_warns_on_entity_unbound_service_ops() {
    let dir = TempDir::new().unwrap();
    let mox = dir.path().join("payroll.mox");
    fs::write(
        &mox,
        "package payroll\n\nclass PayRun {\n    String [1] reference\n    int sequence\n}\n",
    )
    .unwrap();
    let config = dir.path().join("domains.toml");
    fs::write(
        &config,
        "[defaults]\noperations = [\"create\", \"read\", \"update\", \"delete\", \"list\"]\n\n\
         [domains.payroll]\nlabel = \"Payroll\"\nschema_dir = \"payroll\"\npostgres_schema = \"payroll\"\n",
    )
    .unwrap();

    // The unbound op: primitive-only signature, no capability, no
    // delegation — the run path warns on it; doctor must warn too.
    let unbound_ddd = dir.path().join("unbound.ddd");
    fs::write(
        &unbound_ddd,
        r#"import "payroll.mox";

application Payroll {
    base payroll
    module ops {
        service PayRunService {
            inject PayRunRepository;
            boolean ping(String name);
        }
        entity PayRun repository PayRunRepository {
            findById;
            findAll;
            save;
            delete;
        }
    }
}
"#,
    )
    .unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config: config.clone(),
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![mox.clone()],
        rosetta_files: vec![],
        ddd_files: vec![unbound_ddd],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "the unbound model must still compile: {summary:?}"
    );

    // Baseline: the SAME doctor run with no .ddd file — the ambient
    // warning set (ops manifest, profiles, env) is identical, so the
    // delta below is attributable to the ddd check alone.
    let baseline = cmd_doctor(&DoctorArgs {
        config: config.clone(),
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![mox.clone()],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        baseline.hard_failures, 0,
        "the baseline must pass: {baseline:?}"
    );
    assert_eq!(
        summary.soft_warnings,
        baseline.soft_warnings + 1,
        "the entity-unbound service op must contribute exactly one WARN: {summary:?} vs baseline {baseline:?}"
    );

    // The fully-bound model: capability binding, repository delegation,
    // and a class-typed signature — all three binding shapes covered, so
    // doctor must stay QUIET (zero soft warnings from a clean compile).
    let bound_ddd = dir.path().join("bound.ddd");
    fs::write(
        &bound_ddd,
        r#"import "payroll.mox";

application Payroll {
    base payroll
    module ops {
        service PayRunService {
            inject PayRunRepository;
            boolean approve(String id) capability ApprovePayRun;
            approveRun => PayRunRepository.save;
            PayRun register(String reference);
        }
        entity PayRun repository PayRunRepository {
            findById;
            findAll;
            save;
            delete;
        }
    }
}
"#,
    )
    .unwrap();

    let summary = cmd_doctor(&DoctorArgs {
        config,
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![mox],
        rosetta_files: vec![],
        ddd_files: vec![bound_ddd],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.soft_warnings, baseline.soft_warnings,
        "fully-bound ops must not warn over the ambient baseline: {summary:?} vs baseline {baseline:?}"
    );
}

/// Issue #666 slice 4b (doctor parity): an authored aggregate boundary that
/// disagrees with the domains.toml routing — a member authored under one
/// root while config declares a DIFFERENT parent — warns from the COMPILED
/// model alone (doctor holds no graph). WARN only; the ambient baseline is
/// subtracted so the delta is attributable. The agreement shape (config
/// parent == the authored root, and the derived-only model) stays quiet.
#[test]
fn doctor_warns_on_aggregate_boundary_config_disagreements() {
    let dir = TempDir::new().unwrap();
    let mox = dir.path().join("payroll.mox");
    fs::write(
        &mox,
        "package payroll\n\nclass PayRun {\n    String [1] reference\n}\n\nclass PayLine {\n    String [1] line_id\n}\n\nclass Ledger {\n    String [1] code\n}\n",
    )
    .unwrap();
    let auth_ddd = dir.path().join("authored.ddd");
    fs::write(
        &auth_ddd,
        r#"import "payroll.mox";

application Payroll {
    base payroll
    module ops {
        entity PayRun root repository PayRunRepository {
            findById;
        }
        entity PayLine aggregate PayRun
    }
}
"#,
    )
    .unwrap();
    let make_config = |parent: &str| dir.path().join(format!("domains-{parent}.toml"));
    let write_config = |path: &std::path::Path, parent: &str| {
        fs::write(
            path,
            format!(
                "[defaults]\noperations = [\"create\", \"read\", \"update\", \"delete\", \"list\"]\n\n\
                 [domains.payroll]\nlabel = \"Payroll\"\nschema_dir = \"payroll\"\npostgres_schema = \"payroll\"\n\n\
                 [domains.payroll.entity_config.PayLine]\nrole = \"child\"\nparent = \"{parent}\"\n"
            ),
        )
        .unwrap();
    };

    // (iii) disagreement: config parent `Ledger` ≠ the authored root
    // `PayRun` → exactly one WARN over the ambient baseline.
    let mismatch_config = make_config("Ledger");
    write_config(&mismatch_config, "Ledger");
    let summary = cmd_doctor(&DoctorArgs {
        config: mismatch_config.clone(),
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![mox.clone()],
        rosetta_files: vec![],
        ddd_files: vec![auth_ddd.clone()],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        summary.hard_failures, 0,
        "the authored model must still compile: {summary:?}"
    );

    let baseline = cmd_doctor(&DoctorArgs {
        config: mismatch_config.clone(),
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![mox.clone()],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(baseline.hard_failures, 0, "baseline must pass");
    assert_eq!(
        summary.soft_warnings,
        baseline.soft_warnings + 1,
        "the authored-member/config-parent disagreement must contribute exactly \
         one WARN: {summary:?} vs baseline {baseline:?}"
    );

    // Agreement: config parent == the authored root → no delta.
    let agreeing_config = make_config("PayRun");
    write_config(&agreeing_config, "PayRun");
    let quiet = cmd_doctor(&DoctorArgs {
        config: agreeing_config,
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![mox.clone()],
        rosetta_files: vec![],
        ddd_files: vec![auth_ddd],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap();
    assert_eq!(
        quiet.hard_failures, 0,
        "the agreeing shape must pass: {quiet:?}"
    );
    assert_eq!(
        quiet.soft_warnings, baseline.soft_warnings,
        "config parent == the authored root must not warn: {quiet:?} vs baseline {baseline:?}"
    );
}

// ── Issue #619: doctor parity for the protected-op WARN ────────────────

/// `cmd_doctor` over a mox + design (+ optional flow) fixture, with no
/// profiles.toml / ops manifest — the one invocation shape the #619
/// baseline-delta pins compare.
fn doctor_over(
    config: &Path,
    mox: &Path,
    ddd: &Path,
    ifml: Option<&Path>,
) -> codegraph::init::commands::DoctorSummary {
    cmd_doctor(&DoctorArgs {
        config: config.to_path_buf(),
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![mox.to_path_buf()],
        rosetta_files: vec![],
        ddd_files: vec![ddd.to_path_buf()],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: ifml.map(|p| vec![p.to_path_buf()]).unwrap_or_default(),
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap()
}

/// The #619 doctor fixture: a payroll domain whose service carries a
/// (caller-chosen) `recordStatus` op beside a public, delegation-bound
/// `approveRun`.
fn protected_op_project(dir: &Path, record_status: &str) -> (PathBuf, PathBuf, PathBuf) {
    let mox = dir.join("payroll.mox");
    fs::write(
        &mox,
        "package payroll\n\nclass PayRun {\n    String [1] reference\n    int sequence\n}\n",
    )
    .unwrap();
    let config = dir.join("domains.toml");
    fs::write(
        &config,
        "[defaults]\noperations = [\"create\", \"read\", \"update\", \"delete\", \"list\"]\n\n\
         [domains.payroll]\nlabel = \"Payroll\"\nschema_dir = \"payroll\"\npostgres_schema = \"payroll\"\n",
    )
    .unwrap();
    let ddd = dir.join("payroll.ddd");
    fs::write(
        &ddd,
        format!(
            r#"import "payroll.mox";

application Payroll {{
    base payroll
    module ops {{
        service PayRunService {{
            inject PayRunRepository;
            {record_status}
            approveRun => PayRunRepository.save;
        }}
        entity PayRun repository PayRunRepository {{
            findById;
            findAll;
            save;
            delete;
        }}
    }}
}}
"#
        ),
    )
    .unwrap();
    (config, mox, ddd)
}

/// An `.ifml` flow whose one event fires the named action.
fn flow_firing(dir: &Path, action: &str) -> PathBuf {
    let ifml = dir.join("payroll.ifml");
    fs::write(
        &ifml,
        format!(
            r#"domain "payroll" {{ schema "payroll"; }}

view "PayRunBoard" {{
    label "Pay Run Board";

    component "board" {{
        type: details;
        data: PayRun;
        fields: [reference];

        on fire -> action("{action}");
    }}
}}

action "{action}" {{
    target: PayRun;
}}
"#
        ),
    )
    .unwrap();
    ifml
}

/// (d1) Doctor used to warn on EVERY `protected` op (the unconditional Ask
/// 1 WARN). A protected op no `.ifml` action binds is valid, intentional
/// visibility: the protected design and its twin WITHOUT the op differ by
/// zero warnings.
#[test]
fn doctor_is_silent_on_an_unbound_protected_service_op() {
    let dir = TempDir::new().unwrap();
    let protected = dir.path().join("protected");
    let public = dir.path().join("twin");
    fs::create_dir_all(&protected).unwrap();
    fs::create_dir_all(&public).unwrap();

    let (config, mox, ddd) = protected_op_project(
        &protected,
        "protected recordStatus => PayRunRepository.save;",
    );
    let summary = doctor_over(&config, &mox, &ddd, None);
    assert_eq!(summary.hard_failures, 0, "{summary:?}");

    // The twin: the same design minus the protected op line.
    let (twin_config, twin_mox, twin_ddd) = protected_op_project(&public, "");
    let twin = doctor_over(&twin_config, &twin_mox, &twin_ddd, None);
    assert_eq!(twin.hard_failures, 0, "{twin:?}");
    assert_eq!(
        summary.soft_warnings, twin.soft_warnings,
        "an unbound protected op is by design — zero warnings over its twin: \
         {summary:?} vs {twin:?}"
    );
}

/// (d2) A protected op an `.ifml` action binds contributes exactly ONE
/// doctor warning — and the SAME design with an action that binds the
/// public op instead contributes none. The binding is what warns, never
/// the `protected` modifier on its own.
#[test]
fn doctor_warns_once_on_a_protected_op_an_ifml_action_binds() {
    let dir = TempDir::new().unwrap();
    let bound = dir.path().join("bound");
    let other = dir.path().join("other");
    fs::create_dir_all(&bound).unwrap();
    fs::create_dir_all(&other).unwrap();

    // Identical designs (one protected op, one public op); the flows
    // differ only in which op their single action names.
    let (config, mox, ddd) =
        protected_op_project(&bound, "protected recordStatus => PayRunRepository.save;");
    let bound_summary = doctor_over(
        &config,
        &mox,
        &ddd,
        Some(&flow_firing(&bound, "RecordStatus")),
    );
    assert_eq!(bound_summary.hard_failures, 0, "{bound_summary:?}");

    let (config, mox, ddd) =
        protected_op_project(&other, "protected recordStatus => PayRunRepository.save;");
    let other_summary = doctor_over(
        &config,
        &mox,
        &ddd,
        Some(&flow_firing(&other, "ApproveRun")),
    );
    assert_eq!(other_summary.hard_failures, 0, "{other_summary:?}");
    assert_eq!(
        other_summary.soft_warnings,
        bound_summary.soft_warnings - 1,
        "the bound protected op must be the ONE warning the two runs differ by: \
         {bound_summary:?} vs {other_summary:?}"
    );
    assert!(
        bound_summary.soft_warnings > 0,
        "the bound protected op must warn: {bound_summary:?}"
    );
}

// ── doctor --ifml-files with zero policy imports (issue #605) ──────────────

/// The DOCTOR_IFML model importing ONLY a `.mox` domain — no `.actor`/`.json`.
fn doctor_ifml_mox_only() -> String {
    DOCTOR_IFML.replace("import \"portal.actor\";", "import \"portal.mox\";")
}

/// An `.ifml` whose imports carry no policy (only a `.mox`) is not a
/// failed policy compile: doctor exits 0 and prints the INFO line naming
/// that `requires:`/`roles:` are unchecked (issue #605).
#[test]
fn doctor_ifml_without_policy_imports_is_info_not_failure() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");
    fs::write(project.join("portal.mox"), DOCTOR_IFML_MOX).unwrap();
    let ifml = project.join("app.ifml");
    fs::write(&ifml, doctor_ifml_mox_only()).unwrap();

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .arg("doctor")
        .arg("--config")
        .arg(project.join("domains.toml"))
        .arg("--profiles-config")
        .arg(project.join("profiles.toml"))
        .arg("--mox-files")
        .arg(project.join("model/common.mox"))
        .arg("--ifml-files")
        .arg(&ifml)
        .current_dir(&project)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a policy-free ifml must not fail doctor:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("INFO ifml — ")
            && stdout.contains("no policy imports; requires:/roles: are unchecked"),
        "doctor must say the policy gate is unchecked:\n{stdout}"
    );
    assert!(
        !stdout.contains("none compile"),
        "a policy-free ifml must not read as a failed policy compile:\n{stdout}"
    );
}

/// The twin: an `.actor` import that exists but does not compile stays a
/// HARD failure — the #605 early-out covers only the zero-import case.
#[test]
fn doctor_ifml_broken_policy_import_stays_hard_failure() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", None, false)).unwrap();
    let project = dir.path().join("demo-app");
    fs::write(project.join("portal.mox"), DOCTOR_IFML_MOX).unwrap();
    fs::write(
        project.join("portal.actor"),
        "actors { this is not an actor file",
    )
    .unwrap();
    let ifml = project.join("app.ifml");
    fs::write(&ifml, DOCTOR_IFML).unwrap();

    let err = cmd_doctor(&DoctorArgs {
        config: project.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(project.join("profiles.toml")),
        mox_files: vec![project.join("model/common.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![ifml],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    })
    .unwrap_err();
    assert!(
        format!("{err}").contains("hard check"),
        "a broken policy import must stay a hard failure: {err}"
    );
}

/// Issue #979: a design that declares DTO shapes, under a profile listing
/// `domain_types_scaffold` but not `dto_boundaries`, gets exactly one doctor
/// WARN naming the missing generator; listing it silences the warning.
#[test]
fn doctor_warns_when_dto_shapes_lack_the_dto_boundaries_generator() {
    let dir = TempDir::new().unwrap();
    let fixture = repo_root().join("crates/codegraph/tests/fixtures/ddd/sql");
    fs::copy(fixture.join("crew.mox"), dir.path().join("crew.mox")).unwrap();
    fs::copy(fixture.join("crew.ddd"), dir.path().join("crew.ddd")).unwrap();
    fs::create_dir_all(dir.path().join("queries")).unwrap();
    fs::copy(
        fixture.join("queries/history.sql"),
        dir.path().join("queries/history.sql"),
    )
    .unwrap();
    fs::write(
        dir.path().join("domains.toml"),
        "[defaults]\noperations = [\"create\", \"read\", \"update\", \"delete\", \"list\"]\n\n\
         [domains.crew]\nlabel = \"Crew\"\nschema_dir = \"crew\"\npostgres_schema = \"crew\"\n",
    )
    .unwrap();
    let doctor = |generators: &str| {
        let profiles = dir.path().join("profiles.toml");
        fs::write(
            &profiles,
            format!(
                "[profiles.default.meta]\nname = \"crew\"\nversion = \"0.1.0\"\ndescription = \"\"\n\n\
                 [profiles.default.features]\npersistence_provider = \"cornucopia\"\n\n\
                 [profiles.default.api]\ngenerators = [{generators}]\n"
            ),
        )
        .unwrap();
        cmd_doctor(&DoctorArgs {
            config: dir.path().join("domains.toml"),
            schemas: None,
            classifier: None,
            profiles_config: Some(profiles),
            mox_files: vec![dir.path().join("crew.mox")],
            rosetta_files: vec![],
            ddd_files: vec![dir.path().join("crew.ddd")],
            evt_files: vec![],
            deploy_files: vec![],
            actor_files: Vec::new(),
            ifml_files: vec![],
            extension_points: None,
            fail_on_findings: false,
            graph_artifact: None,
            emit_graph: None,
            graph_reachability: vec![],
        })
        .unwrap()
        .soft_warnings
    };
    let without = doctor(r#""ddl", "domain_types_scaffold""#);
    let with = doctor(r#""ddl", "domain_types_scaffold", "dto_boundaries""#);
    assert_eq!(
        without,
        with + 1,
        "the missing dto_boundaries generator adds exactly one soft warning"
    );
}

/// A `scope`d capability is never carried by a `.ddd` operation by design
/// (codegraph consumes it for the include-deleted gate and the
/// restore/purge routes), so doctor drops upstream's X0002 for it (issue
/// #1068): granting it adds no warning over leaving it out.
#[test]
fn doctor_union_integrity_ignores_scoped_capabilities() {
    let dir = TempDir::new().unwrap();
    cmd_init(&init_args(dir.path(), "demo-app", Some(repo_root()), false)).unwrap();
    let project = dir.path().join("demo-app");
    let model = project.join("model");
    cmd_add_domain(&project.join("domains.toml"), "crm", false).unwrap();
    fs::write(
        model.join("crm.mox"),
        "package nz.example.crm\n\nclass Customer {\n    String name\n    date[0..1] deletedAt\n}\n",
    )
    .unwrap();
    fs::write(
        model.join("crm.ddd"),
        r#"import "crm.mox";

application Crm {
    base nz.example.crm
    module crm {
        service CustomerService {
            inject CustomerRepository;
            activate => CustomerRepository.save capability ManageCustomer;
        }
        entity Customer scaffold repository CustomerRepository {
            findById;
            findAll;
            save;
            delete;
        }
        lifecycle {
            deletion Soft;
            marker Timestamp(deletedAt);
        }
    }
}
"#,
    )
    .unwrap();
    let ifml = "domain \"crm\" {\n    schema \"crm\";\n}\nimport \"crm.actor\";\n\nview \"CustomerList\" {\n    roles: [admin];\n    component \"customers\" {\n        type: list;\n        data: Customer;\n        fields: [name];\n    }\n}\n";
    fs::write(model.join("crm.ifml"), ifml).unwrap();
    let run = |actor: &str| {
        fs::write(model.join("crm.actor"), actor).unwrap();
        cmd_doctor(&DoctorArgs {
            config: project.join("domains.toml"),
            schemas: None,
            classifier: None,
            profiles_config: Some(project.join("profiles.toml")),
            mox_files: vec![model.join("common.mox"), model.join("crm.mox")],
            rosetta_files: vec![],
            ddd_files: vec![model.join("crm.ddd")],
            evt_files: vec![],
            deploy_files: vec![],
            actor_files: Vec::new(),
            ifml_files: vec![model.join("crm.ifml")],
            extension_points: None,
            fail_on_findings: false,
            graph_artifact: None,
            emit_graph: None,
            graph_reachability: vec![],
        })
        .expect("doctor runs")
    };
    let without = run(
        "import \"crm.mox\"\n\nactors Crm {\n    actor admin\n\n    capability ManageCustomer on Customer\n\n    grant admin {\n        permit ManageCustomer\n    }\n}\n",
    );
    let scoped = run(
        "import \"crm.mox\"\n\nactors Crm {\n    actor admin\n\n    capability ManageCustomer on Customer\n    capability RestoreCustomer on Customer { scope Restore }\n\n    grant admin {\n        permit ManageCustomer\n        permit RestoreCustomer\n    }\n}\n",
    );
    assert_eq!(scoped.hard_failures, without.hard_failures, "{scoped:?}");
    assert_eq!(
        scoped.soft_warnings, without.soft_warnings,
        "a scoped capability adds no X0002: {scoped:?} vs {without:?}"
    );
}
