//! Hand-written endpoints and their CLI commands without editing generated
//! code (issue #1030). The worked example in `docs/custom-endpoints.md`.
//!
//! - `modeled_endpoint_reaches_router_openapi_and_cli`: a Rosetta `func`
//!   bound `implementation = "manual"`, `exposure = "http"`, with the repo's
//!   default profile (no `functions` generator, `rosetta_backend` off),
//!   gets its route, its write-once `manual.rs`, and — from an IFML
//!   `command` whose action names no `target:` — a generated subcommand.
//! - `custom_routes_seam_mounts_in_the_monolith`: `custom_routes = true` on
//!   a domain with entities and on an entity-less domain; both routers build
//!   on a write-once `handwritten_routes.rs` the server nests, the stub
//!   survives regeneration, and the profile's `extra_dependencies` reach the
//!   generated Cargo.toml.
//!
//! ```text
//! cargo test -p codegraph --test custom_endpoints_tests
//! ```

#[path = "service_ops_fixture.rs"]
mod service_ops_fixture;

use std::fs;
use std::path::{Path, PathBuf};

use service_ops_fixture::{PAYROLL_DDD, write_mox_first_fixture_in};

const COMPARE_ROSETTA: &str = r#"
namespace payroll

func Compare: <"compare two pay runs (hand-written)">
	inputs:
		baseline string (1..1)
		candidate string (1..1)
	output:
		result string (1..1)

	set result:
		baseline
"#;

const COMPARE_BINDING: &str = r#"
[functions."Compare"]
implementation = "manual"
exposure = "http"
"#;

const COMPARE_IFML: &str = r#"
import "pay_run.mox";

command "payrun" {
    description: "Work pay runs";

    command "compare" {
        description: "Compare two pay runs";
        option baseline: String;
        option candidate: String;
        output: json;
        on run -> action("Compare");
    }
}

action "Compare" {
}
"#;

const EXT_DOMAIN: &str = r#"
[domains.ext]
label = "Extensions"
schema_dir = "ext"
postgres_schema = "ext"
entities = []
auto_discover = false
custom_routes = true
"#;

const EXTRA_DEP: &str = r#"my-app-ext = { path = "../crates/my-app-ext" }"#;

struct Run {
    output: PathBuf,
    result: codegraph::error::Result<()>,
}

async fn generate(
    fixture: &service_ops_fixture::Fixture,
    rosetta: &[PathBuf],
    ifml: &[PathBuf],
    profiles: PathBuf,
) -> Run {
    let output = fixture.config.parent().unwrap().join("generated");
    let result = codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            rosetta_files: rosetta,
            ifml_files: ifml,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await;
    Run { output, result }
}

fn read(output: &Path, rel: &str) -> String {
    fs::read_to_string(output.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

/// The repo's `profiles.toml` (default profile: no `functions` generator,
/// `rosetta_backend` off) with `domain_types_base` set as every real project
/// sets it — unset, the domain-types crate's manifest lands on the app's —
/// plus `extra_meta` lines.
fn repo_profile(root: &Path, extra_meta: &str) -> PathBuf {
    let profiles = root.join("profiles.toml");
    let repo_profiles = fs::read_to_string("../../profiles.toml").unwrap();
    fs::write(
        &profiles,
        repo_profiles.replacen(
            "[profiles.default.meta]\n",
            &format!(
                "[profiles.default.meta]\ndomain_types_base = \"crates/domain-types\"\n{extra_meta}"
            ),
            1,
        ),
    )
    .unwrap();
    profiles
}

fn append(path: &Path, extra: &str) {
    let mut text = fs::read_to_string(path).unwrap();
    text.push_str(extra);
    fs::write(path, text).unwrap();
}

#[tokio::test]
async fn modeled_endpoint_reaches_router_openapi_and_cli() {
    let fixture = write_mox_first_fixture_in("custom_endpoints", PAYROLL_DDD);
    let root = fixture.config.parent().unwrap().to_path_buf();
    append(&fixture.config, COMPARE_BINDING);
    let rosetta = root.join("payroll.rosetta");
    fs::write(&rosetta, COMPARE_ROSETTA).unwrap();
    let ifml = root.join("cli.ifml");
    fs::write(&ifml, COMPARE_IFML).unwrap();

    // The repo's default profile: no `functions` generator, no
    // `rosetta_backend` — the binding alone implies the functions plane.
    let profiles = repo_profile(&root, "");
    let run = generate(&fixture, &[rosetta], &[ifml], profiles).await;
    run.result.expect("generation succeeds");
    let out = &run.output;

    let router = read(out, "src/api/payroll/router.rs");
    assert!(
        router.contains("functions_api::functions_routes()"),
        "{router}"
    );
    let api = read(out, "src/api/payroll/functions_api.rs");
    assert!(api.contains("CompareRequest"), "{api}");
    let manual = read(out, "src/domain/payroll/functions/manual.rs");
    assert!(
        manual.contains("async fn compare(&self, ctx: &FunctionContext, baseline: String, candidate: String) -> Result<String, String>"),
        "{manual}"
    );
    assert!(
        out.join("src/domain/payroll/functions/provide.rs")
            .is_file()
    );

    let cli = read(out, "cli/src/modeled/payrun.rs");
    assert!(cli.contains("\"/api/v1/payroll/compare\""), "{cli}");
    assert!(
        cli.contains(r#"json!({ "baseline": args.baseline, "candidate": args.candidate })"#),
        "{cli}"
    );
}

#[tokio::test]
async fn custom_routes_seam_mounts_in_the_monolith() {
    let fixture = write_mox_first_fixture_in("custom_routes", PAYROLL_DDD);
    let root = fixture.config.parent().unwrap().to_path_buf();
    // `custom_routes` on the entity domain, plus an entity-less domain.
    let config = fs::read_to_string(&fixture.config).unwrap().replace(
        "postgres_schema = \"payroll\"\n",
        "postgres_schema = \"payroll\"\ncustom_routes = true\n",
    );
    fs::write(&fixture.config, config + EXT_DOMAIN).unwrap();
    fs::create_dir_all(root.join("ext")).unwrap();
    let profiles = repo_profile(&root, &format!("extra_dependencies = '{EXTRA_DEP}'\n"));

    let run = generate(&fixture, &[], &[], profiles.clone()).await;
    run.result.expect("generation succeeds");
    let out = &run.output;

    for domain in ["payroll", "ext"] {
        let router = read(out, &format!("src/api/{domain}/router.rs"));
        assert!(
            router.contains("super::handwritten_routes::router()"),
            "{domain}: {router}"
        );
        let stub = read(out, &format!("src/api/{domain}/handwritten_routes.rs"));
        assert!(
            stub.contains("pub fn router() -> Router<AppState>"),
            "{stub}"
        );
        let api_mod = read(out, &format!("src/api/{domain}/mod.rs"));
        assert!(api_mod.contains("pub mod handwritten_routes;"), "{api_mod}");
    }
    let router = read(out, "src/api/payroll/router.rs");
    assert!(
        router.contains(".nest(\"/pay-run\""),
        "entity routes still nest: {router}"
    );

    let server = read(out, "src/server.rs");
    for domain in ["payroll", "ext"] {
        assert!(
            server.contains(&format!(
                ".nest(\"/{domain}\", crate::api::{domain}::router::router())"
            )),
            "{domain} is nested: {server}"
        );
    }
    let cargo = read(out, "Cargo.toml");
    assert!(cargo.contains(EXTRA_DEP), "{cargo}");

    // Hand edits survive regeneration.
    let stub_path = out.join("src/api/ext/handwritten_routes.rs");
    fs::write(&stub_path, "// hand-edited\n").unwrap();
    let again = generate(&fixture, &[], &[], profiles).await;
    again.result.expect("regeneration succeeds");
    assert_eq!(fs::read_to_string(&stub_path).unwrap(), "// hand-edited\n");
}
