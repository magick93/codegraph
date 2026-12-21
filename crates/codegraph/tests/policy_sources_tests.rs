//! Actor policy sources (epic #227, issues #235–#238): a policy reaches the
//! graph without any `.ifml` file — through `--actor-files` or an inline
//! `actors` block in a `.mox` model — and every source converges on ONE
//! divergence-checked writer.

use std::path::{Path, PathBuf};

use codegraph_core::traits::GraphQuerier;
use codegraph_grafeo::GrafeoEngine;

const SUPPORT_MOX: &str = r#"
package support

class Ticket {
    String title
    int refundCents
}
"#;

const SUPPORT_ACTOR: &str = r#"
import "support.mox"

actors Support {
    actor Customer
    actor Agent extends Customer

    capability ReadTicket on Ticket
    capability ResolveTicket on Ticket

    grant Customer {
        permit ReadTicket
    }

    grant Agent {
        permit ResolveTicket when (refundCents > 0)
    }
}
"#;

/// The same `Customer` actor redeclared identically in a second file.
const SAME_CUSTOMER_ACTOR: &str = r#"
import "support.mox"

actors Desk {
    actor Customer

    capability ReadTicket on Ticket

    grant Customer {
        permit ReadTicket
    }
}
"#;

/// `Agent` redeclared with a DIFFERENT parent.
const DIVERGENT_AGENT_ACTOR: &str = r#"
import "support.mox"

actors Desk {
    actor Agent
}
"#;

/// A `.mox` model carrying its own inline `actors` block (issue #237).
const INLINE_MOX: &str = r#"
package support

class Ticket {
    String title
    int refundCents
}

actors Inline {
    actor Clerk

    capability ReadTicket on Ticket

    grant Clerk {
        permit ReadTicket
    }
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]
api_version = "v1"

[domains.support]
label = "Support"
schema_dir = "support"
postgres_schema = "support"
"#;

const POLICY_PROFILE: &str = r#"
[profiles.policy.meta]
name = "policy"
version = "1.0.0"
description = "policy_rls without IFML"

[profiles.policy.features]
rls_from_policy = true

[profiles.policy.api]
generators = ["ddl", "policy_rls"]
output = "out/"
"#;

fn write(dir: &Path, rel: &str, contents: &str) -> PathBuf {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    std::fs::write(&path, contents).expect("write");
    path
}

fn run_args<'a>(
    config: &'a Path,
    profiles: &'a Path,
    output: &'a Path,
    mox_files: &'a [PathBuf],
    actor_files: &'a [PathBuf],
) -> codegraph::driver::RunArgs<'a> {
    codegraph::driver::RunArgs {
        config_path: config,
        output,
        sources: codegraph::driver::SourceArgs {
            mox_files,
            actor_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: "policy",
            profiles_config_path: Some(profiles.to_path_buf()),
            no_post_gen: true,
            ..Default::default()
        },
    }
}

fn policy_migration(output: &Path) -> String {
    let path = output.join("migrations/020000_policy_rls.sql");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} must be emitted: {e}", path.display()))
}

/// #236 (the epic's headline gap): `.actor` + `.mox` + `rls_from_policy`
/// emits the policy RLS migration with NO `.ifml` file in the pipeline.
#[tokio::test]
async fn actor_files_reach_policy_rls_without_ifml() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mox = write(tmp.path(), "support.mox", SUPPORT_MOX);
    let actor = write(tmp.path(), "support.actor", SUPPORT_ACTOR);
    let config = write(tmp.path(), "domains.toml", DOMAINS_TOML);
    let profiles = write(tmp.path(), "profiles.toml", POLICY_PROFILE);
    let output = tmp.path().join("out");

    codegraph::driver::run(run_args(&config, &profiles, &output, &[mox], &[actor]))
        .await
        .expect("a standalone actor policy must generate");

    let sql = policy_migration(&output);
    assert!(sql.contains("\"customer\""), "human actor role: {sql}");
    assert!(
        sql.contains("USING ((refund_cents > 0))"),
        "lowered when: {sql}"
    );
}

/// #237: an inline `actors` block in the `.mox` model reaches the same plane.
#[tokio::test]
async fn inline_mox_actors_reach_policy_rls() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mox = write(tmp.path(), "support.mox", INLINE_MOX);
    let config = write(tmp.path(), "domains.toml", DOMAINS_TOML);
    let profiles = write(tmp.path(), "profiles.toml", POLICY_PROFILE);
    let output = tmp.path().join("out");

    codegraph::driver::run(run_args(&config, &profiles, &output, &[mox], &[]))
        .await
        .expect("an inline actors block must generate");

    let sql = policy_migration(&output);
    assert!(sql.contains("\"clerk\""), "inline actor's role: {sql}");
}

/// #236: an explicit `--actor-files` input that is missing is a HARD error
/// naming the file (the explicit-input contract), never a silent skip.
#[tokio::test]
async fn a_missing_actor_file_is_a_hard_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let missing = tmp.path().join("nope.actor");
    let err = codegraph::policy_sources::compile_actor_files(std::slice::from_ref(&missing))
        .expect_err("a missing explicit policy file must fail");
    let message = err.to_string();
    assert!(message.contains("nope.actor"), "{message}");
}

/// #238: an IDENTICAL redeclaration in a second file collapses to one node;
/// a DIVERGENT one is a hard error naming both declaring files.
#[tokio::test]
async fn divergent_redeclaration_errors_and_identical_one_collapses() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write(tmp.path(), "support.mox", SUPPORT_MOX);
    let support = write(tmp.path(), "support.actor", SUPPORT_ACTOR);
    let same = write(tmp.path(), "desk.actor", SAME_CUSTOMER_ACTOR);
    let divergent = write(tmp.path(), "divergent.actor", DIVERGENT_AGENT_ACTOR);

    let engine = GrafeoEngine::in_memory().expect("engine");
    codegraph::policy_sources::ingest_actor_files(&engine, &engine, &[support.clone(), same])
        .await
        .expect("an identical redeclaration is not a conflict");
    let actors = engine.get_actors().await.expect("actors");
    let customers = actors.iter().filter(|a| a.name == "Customer").count();
    assert_eq!(customers, 1, "one node per declaration: {actors:?}");

    // Across passes (already in the graph) …
    let err = codegraph::policy_sources::ingest_actor_files(
        &engine,
        &engine,
        std::slice::from_ref(&divergent),
    )
    .await
    .expect_err("a divergent redeclaration must fail");
    let message = err.to_string();
    assert!(message.contains("actor `Agent`"), "{message}");
    assert!(
        message.contains("support.actor"),
        "names the first file: {message}"
    );
    assert!(
        message.contains("divergent.actor"),
        "names the second: {message}"
    );

    // … and inside one batch.
    let err = codegraph::policy_sources::compile_actor_files(&[support, divergent])
        .and_then(|sources| codegraph::policy_sources::merge_policy_sources(&sources))
        .expect_err("a divergent redeclaration in one batch must fail");
    assert!(err.to_string().contains("extends Customer"), "{err}");
}

/// #238 + the duplicate-node bug: the SAME file reached through an `.ifml`
/// import AND `--actor-files` lands one Actor/Capability node set on the
/// Grafeo engine (the mock keys by name and could not show the bug).
#[tokio::test]
async fn the_same_file_through_two_sources_lands_once_on_grafeo() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write(tmp.path(), "support.mox", SUPPORT_MOX);
    let actor = write(tmp.path(), "support.actor", SUPPORT_ACTOR);
    let ifml = write(
        tmp.path(),
        "app.ifml",
        "domain \"support\" { schema \"support\"; }\n\nimport \"support.actor\"\n\nview \"Tickets\" {\n    landmark: true;\n}\n",
    );

    let engine = GrafeoEngine::in_memory().expect("engine");
    codegraph::policy_sources::ingest_actor_files(&engine, &engine, std::slice::from_ref(&actor))
        .await
        .expect("flag ingest");
    let model = phero_ifml::parse_ifml_file(&ifml).expect("parse .ifml");
    codegraph::ifml_actor_import::ingest_actor_imports(&engine, &engine, &model, &ifml)
        .await
        .expect("ifml import ingest");

    let actors = engine.get_actors().await.expect("actors");
    let names: Vec<&str> = actors.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["Agent", "Customer"], "no duplicate actor nodes");
    let capabilities = engine.get_capabilities().await.expect("capabilities");
    assert_eq!(capabilities.len(), 2, "no duplicate capability nodes");
    let grants = engine.get_grants().await.expect("grants");
    assert_eq!(grants.len(), 2, "no duplicate grants: {grants:?}");
    assert!(
        actors.iter().all(|a| a
            .source
            .as_deref()
            .is_some_and(|s| s.ends_with("support.actor"))),
        "each node records its declaring file: {actors:?}"
    );
}

/// The graph cache hashes policy files: an `.ifml` policy import and an
/// `--actor-files` input are both inputs (editing one must invalidate it).
#[test]
fn policy_files_are_graph_cache_inputs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let actor = write(tmp.path(), "flag.actor", SUPPORT_ACTOR);
    write(tmp.path(), "imported.actor", SUPPORT_ACTOR);
    let ifml = write(tmp.path(), "app.ifml", "import \"imported.actor\"\n");
    let files = codegraph::artifact::collect_policy_inputs(&[actor], &[ifml]).expect("inputs");
    assert_eq!(files.len(), 2, "both policies are inputs");
}

fn doctor_args(root: &Path, actor_files: Vec<PathBuf>) -> codegraph::init::commands::DoctorArgs {
    codegraph::init::commands::DoctorArgs {
        config: root.join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![root.join("support.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files,
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    }
}

/// Doctor parity (#236/#238): `--actor-files` compile through the run
/// path's front door; a divergent pair is a hard failure there too.
#[test]
fn doctor_checks_actor_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write(tmp.path(), "support.mox", SUPPORT_MOX);
    write(tmp.path(), "domains.toml", DOMAINS_TOML);
    let support = write(tmp.path(), "support.actor", SUPPORT_ACTOR);
    let divergent = write(tmp.path(), "divergent.actor", DIVERGENT_AGENT_ACTOR);

    let clean =
        codegraph::init::commands::cmd_doctor(&doctor_args(tmp.path(), vec![support.clone()]))
            .expect("doctor runs");
    assert_eq!(clean.hard_failures, 0, "a valid policy file passes");

    let err =
        codegraph::init::commands::cmd_doctor(&doctor_args(tmp.path(), vec![support, divergent]))
            .expect_err("a divergent pair fails doctor");
    assert!(err.to_string().contains("hard check"), "{err}");
}

/// crewbase#103: an actor outside every session role's reach. Each BaseJump
/// role snake-matches its own actor, so neither the `owner`→first nor the
/// `member`→last fallback lands on `Reviewer`.
const REVIEWER_ACTOR: &str = r#"
import "support.mox"

actors Desk {
    actor Employee
    actor Member extends Employee
    actor Manager extends Member
    actor Owner extends Manager
    actor Reviewer

    capability ReadTicket on Ticket

    grant Reviewer {
        permit ReadTicket
    }
}
"#;

/// A human actor no `[rbac]` role reaches warns on the run path AND in
/// doctor with the same sentence; mapping a role to it silences both.
#[tokio::test]
async fn an_actor_no_session_role_reaches_warns_on_both_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write(tmp.path(), "support.mox", SUPPORT_MOX);
    let config_path = write(tmp.path(), "domains.toml", DOMAINS_TOML);
    let actor = write(tmp.path(), "desk.actor", REVIEWER_ACTOR);

    let engine = GrafeoEngine::in_memory().expect("engine");
    codegraph::policy_sources::ingest_actor_files(&engine, &engine, std::slice::from_ref(&actor))
        .await
        .expect("ingest");
    let config = codegraph_config::config::parse_domain_config(&config_path).expect("config");
    let issues = codegraph::validate::ValidationPass::run(&engine, &config).await;
    let unreachable: Vec<&str> = issues
        .iter()
        .filter(|issue| issue.check == "rbac_unreachable_actor")
        .map(|issue| issue.message.as_str())
        .collect();
    let expected = codegraph_generate::authz::unreachable_actor_message("Reviewer");
    assert_eq!(
        unreachable,
        [expected.as_str()],
        "only Reviewer is unreachable"
    );
    assert!(
        expected.contains("add `reviewer` to `[rbac] roles_hierarchy`"),
        "{expected}"
    );

    let doctor =
        codegraph::init::commands::cmd_doctor(&doctor_args(tmp.path(), vec![actor.clone()]))
            .expect("doctor runs");
    assert_eq!(doctor.hard_failures, 0, "advisory, never fatal");

    // A `reviewer` role reaches Reviewer by the snake_case convention.
    let mapped = format!(
        "{DOMAINS_TOML}\n[rbac]\nroles_hierarchy = [\"owner\", \"manager\", \"member\", \"reviewer\", \"employee\"]\n"
    );
    write(tmp.path(), "domains.toml", &mapped);
    let config = codegraph_config::config::parse_domain_config(&config_path).expect("config");
    let issues = codegraph::validate::ValidationPass::run(&engine, &config).await;
    assert!(
        issues
            .iter()
            .all(|issue| issue.check != "rbac_unreachable_actor"),
        "a mapped role silences the warning: {issues:?}"
    );
    let mapped_doctor =
        codegraph::init::commands::cmd_doctor(&doctor_args(tmp.path(), vec![actor]))
            .expect("doctor runs");
    assert_eq!(
        doctor.soft_warnings,
        mapped_doctor.soft_warnings + 1,
        "doctor counts the unreachable actor as one soft warning"
    );
}

/// pherolang#523 data-backed delegations (issue #1104): codegraph does not
/// evaluate grant records, so the delegation grants nothing. The warning
/// names it; the delegation record still lands (fail closed, never
/// silent). The fixture is pherolang's own conformance model, verbatim.
#[test]
fn a_data_backed_delegation_is_named_and_grants_nothing() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/policy_sources/data_backed_delegation.mox");
    let source = std::fs::read_to_string(&path).unwrap();
    let sources = vec![(path.display().to_string(), source)];
    let compiled = codegraph::ingest::compiler_stack::compile_files(
        &sources,
        &phero_driver::DomainImports::default(),
    );
    let model = compiled
        .model
        .as_ref()
        .expect("the delegation model compiles");
    let policies = codegraph::policy_sources::inline_mox_policies(model, &sources);
    assert_eq!(policies.len(), 1);
    assert_eq!(
        codegraph::ifml_actor_import::data_backed_delegation_warnings(&policies[0].model),
        [
            "actor policy: delegation `AdvisorRead` is data-backed (via `AdvisorAccess`); \
          codegraph does not enforce data-backed delegations yet, so it grants nothing \
          (issue #1104)"
        ]
    );
    // The advisor holds nothing: no grant names it.
    let policy = codegraph::ifml_actor_import::actor_policy_from_model(&policies[0].model);
    assert!(
        policy.grants.iter().all(|grant| grant.actor != "Advisor"),
        "{:?}",
        policy.grants
    );
}
