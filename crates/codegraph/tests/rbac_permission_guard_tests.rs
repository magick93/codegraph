//! The HTTP permission guard follows the `[rbac]` config (issue #239).
//!
//! Before #239 `src/middleware/permission.rs` hard-coded the
//! owner/manager/member/employee matrix while the DB `role_enforced_*` RLS
//! policies already read `[rbac] roles_hierarchy` + `permissions.min_roles`:
//! a custom role (`hr_admin`) was admitted by the DB and denied over HTTP,
//! and a relaxed `min_roles` was silently overridden by the middleware.
//!
//! The pin generates the guard from a custom config, compiles it in a
//! scratch crate (the #551 compile-pin policy) and RUNS its own tests plus
//! the custom-config assertions appended below.

use std::path::{Path, PathBuf};
use std::process::Command;

const MOX: &str = r#"
package support

class Ticket {
    String title
}

actors Desk {
    actor Admin
    actor Finance
    actor Clerk

    capability CloseTicket on Ticket

    grant Finance {
        permit CloseTicket
    }
}
"#;

const DOMAINS: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]
api_version = "v1"

[rbac]
roles_hierarchy = ["owner", "manager", "hr_admin", "member", "employee"]

[rbac.role_actors]
hr_admin = ["Finance"]

[domains.support]
label = "Support"
schema_dir = "support"
postgres_schema = "support"

[domains.support.entity_config.Ticket.permissions]
scope = "support:ticket"
min_roles = { delete = "hr_admin", create = "employee" }
"#;

fn write(dir: &Path, rel: &str, contents: &str) -> PathBuf {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    std::fs::write(&path, contents).expect("write");
    path
}

async fn generate(root: &Path) -> PathBuf {
    let mox = write(root, "support.mox", MOX);
    let config = write(root, "domains.toml", DOMAINS);
    let output = root.join("out");
    let mox_files = vec![mox];
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &config,
        output: &output,
        extension_points_path: None,
        profile_name: "default",
        variant: None,
        // Nonexistent path → the plan-less (all generators) path runs.
        profiles_config_path: Some(root.join("profiles.toml")),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox_files,
        rosetta_files: &[],
        ddd_files: &[],
        evt_files: &[],
        deploy_files: &[],
        actor_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        codegraph_rev: None,
        check: false,
        ux_rules: None,
    })
    .await
    .expect("generation");
    output
}

#[tokio::test]
async fn the_guard_reads_the_configured_hierarchy_and_minima() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = generate(tmp.path()).await;
    let permission = std::fs::read_to_string(output.join("src/middleware/permission.rs"))
        .expect("permission.rs");

    assert!(
        permission.contains(
            r#"const ROLES_HIERARCHY: &[&str] = &["owner", "manager", "hr_admin", "member", "employee"];"#
        ),
        "{permission}"
    );
    assert!(
        permission.contains(r#"("support:ticket", "delete", "hr_admin"),"#),
        "configured delete minimum: {permission}"
    );
    assert!(
        permission.contains(r#"("support:ticket", "create", "employee"),"#),
        "relaxed create minimum: {permission}"
    );
    // A custom hierarchy drops the BaseJump-matrix tests (they would pin
    // the defaults this project does not use).
    assert!(
        !permission.contains("fn member_cannot_delete"),
        "{permission}"
    );

    // The SAME minima feed the DB role policies (one derivation).
    let rls = std::fs::read_dir(output.join("migrations"))
        .expect("migrations")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with("support_ticket_rls.sql"))
        .expect("ticket RLS migration");
    let rls = std::fs::read_to_string(rls).expect("rls");
    assert!(rls.contains("public.role_at_least('hr_admin')"), "{rls}");
    assert!(rls.contains("public.role_at_least('employee')"), "{rls}");
}

/// Compile the generated guard and EXECUTE it: its own in-template tests
/// plus the custom-config cases.
#[tokio::test]
async fn the_generated_guard_compiles_and_ranks_custom_roles() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = generate(tmp.path()).await;
    let permission = std::fs::read_to_string(output.join("src/middleware/permission.rs"))
        .expect("permission.rs");

    let scratch = tempfile::tempdir().expect("scratch");
    let root = scratch.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"rbac_guard_pin\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\naxum = \"0.8\"\nuuid = \"1\"\n\n[workspace]\n",
    );
    write(
        root,
        "src/lib.rs",
        r#"
pub mod error {
    pub struct AppError;
    impl AppError {
        pub fn forbidden(_message: String) -> Self {
            AppError
        }
    }
    impl axum::response::IntoResponse for AppError {
        fn into_response(self) -> axum::response::Response {
            axum::http::StatusCode::FORBIDDEN.into_response()
        }
    }
}

pub mod middleware {
    #[derive(Clone)]
    pub struct AuthInfo {
        pub role: String,
        pub auth_mode: AuthMode,
    }
    #[derive(Clone)]
    pub enum AuthMode {
        Jwt { user_id: uuid::Uuid },
        ApiKey { api_key_id: uuid::Uuid, raw_key: String },
    }
    pub mod permission;
    #[cfg(test)]
    mod custom;
}
"#,
    );
    write(root, "src/middleware/permission.rs", &permission);
    write(
        root,
        "src/middleware/custom.rs",
        r#"
use super::permission::role_allows_for_tests as allows;

#[test]
fn a_custom_hierarchy_role_is_ranked_not_denied() {
    // hr_admin ranks between manager and member.
    assert!(allows("hr_admin", "support:ticket", "delete"));
    assert!(allows("hr_admin", "support:ticket", "update"));
    assert!(!allows("member", "support:ticket", "delete"));
    assert!(allows("manager", "support:ticket", "delete"));
}

#[test]
fn a_relaxed_minimum_is_honoured() {
    // create minimum relaxed to employee on this resource only.
    assert!(allows("employee", "support:ticket", "create"));
    assert!(!allows("employee", "support:other", "create"));
}
"#,
    );
    // The generated fn is private; expose it to the appended test module.
    let mut source = std::fs::read_to_string(root.join("src/middleware/permission.rs")).unwrap();
    source.push_str(
        "\n#[cfg(test)]\npub(crate) fn role_allows_for_tests(role: &str, resource: &str, action: &str) -> bool {\n    role_allows(role, resource, action)\n}\n",
    );
    std::fs::write(root.join("src/middleware/permission.rs"), source).unwrap();

    let out = Command::new("cargo")
        .current_dir(root)
        .args(["test", "--quiet"])
        .env(
            "CARGO_TARGET_DIR",
            std::env::temp_dir().join("codegraph-rbac-guard-pin-target"),
        )
        .output()
        .expect("cargo must run");
    assert!(
        out.status.success(),
        "generated guard must compile and pass:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The default config renders the BaseJump matrix tests and no overrides —
/// the guard's behaviour is unchanged for every existing project.
#[tokio::test]
async fn the_default_config_keeps_the_basejump_matrix() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mox = write(tmp.path(), "support.mox", MOX);
    let config = write(
        tmp.path(),
        "domains.toml",
        "[defaults]\noperations = [\"create\", \"read\", \"update\", \"delete\", \"list\"]\n\n\
         [domains.support]\nlabel = \"Support\"\nschema_dir = \"support\"\npostgres_schema = \"support\"\n",
    );
    let output = tmp.path().join("out");
    let mox_files = vec![mox];
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &config,
        output: &output,
        extension_points_path: None,
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(tmp.path().join("profiles.toml")),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox_files,
        rosetta_files: &[],
        ddd_files: &[],
        evt_files: &[],
        deploy_files: &[],
        actor_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        codegraph_rev: None,
        check: false,
        ux_rules: None,
    })
    .await
    .expect("generation");
    let permission = std::fs::read_to_string(output.join("src/middleware/permission.rs"))
        .expect("permission.rs");
    assert!(
        permission.contains(
            r#"const ROLES_HIERARCHY: &[&str] = &["owner", "manager", "member", "employee"];"#
        ),
        "{permission}"
    );
    assert!(permission.contains("const RESOURCE_MINIMA: &[(&str, &str, &str)] = &[\n];"));
    assert!(permission.contains("fn member_cannot_delete"));
    assert!(permission.contains("fn employee_is_read_only"));
}

/// `[rbac.role_actors]` naming an undeclared actor is a validation ERROR —
/// the role would otherwise silently hold nothing.
#[tokio::test]
async fn a_role_mapped_to_an_undeclared_actor_is_a_validation_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let config = write(
        tmp.path(),
        "domains.toml",
        &DOMAINS.replace(r#"hr_admin = ["Finance"]"#, r#"hr_admin = ["Treasurer"]"#),
    );
    let domain_config = codegraph_config::config::parse_domain_config(&config).expect("config");
    let engine = codegraph_grafeo::GrafeoEngine::in_memory().expect("engine");
    let issues = codegraph::validate::ValidationPass::run(&engine, &domain_config).await;
    let issue = issues
        .iter()
        .find(|issue| issue.check == "rbac_role_actors")
        .expect("the unknown actor must be reported");
    assert!(issue.message.contains("`Treasurer`"), "{}", issue.message);
}
