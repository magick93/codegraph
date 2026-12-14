//! Actor capabilities gate an entity's CRUD writes in the database (issue
//! #1080). The fixture (`tests/fixtures/capability_write_gate/`) binds
//! `ExecuteCheck` to `ComplianceCheck` (HrAdmin and Owner unconditionally,
//! Auditor `when (severity < 3)`), a read-only `ReadCheck` beside it, and a
//! read-only `ReadPolicy` on `Policy`; `Note` carries no capability. The
//! pins read the generated migration: only `ComplianceCheck` is write-gated,
//! by exactly the roles the policy admits, through the RESTRICTIVE policies
//! and the P0403 check function. Node- and DB-free; the SQL is executed by
//! `codegraph-ops`'s `authz_contract` live leg.

use std::fs;
use std::path::{Path, PathBuf};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/capability_write_gate")
}

async fn generate() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let dir = fixture();
    let mox = vec![dir.join("compliance.mox")];
    let output = root.path().join("out");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &dir.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(root.path().join("absent-profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation must succeed");
    (root, output)
}

fn migration(output: &Path) -> String {
    let path = output.join("migrations/020100_capability_write_rls.sql");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[tokio::test]
async fn capability_holders_alone_write_the_gated_entity() {
    let (_root, output) = generate().await;
    let sql = migration(&output);

    // The check function raises the 403 SQLSTATE.
    assert!(
        sql.contains("CREATE OR REPLACE FUNCTION public.capability_write_check("),
        "{sql}"
    );
    assert!(sql.contains("ERRCODE = 'P0403'"), "{sql}");
    assert!(sql.contains("'code', 'CAPABILITY_FORBIDDEN'"), "{sql}");

    // Only ComplianceCheck is gated: Note has no capability and Policy only
    // a read capability.
    assert!(sql.contains("compliance.compliance_check"), "{sql}");
    assert!(!sql.contains("compliance.note"), "{sql}");
    assert!(!sql.contains("compliance.policy"), "{sql}");
    for op in ["insert", "update", "delete"] {
        assert!(
            sql.contains(&format!("CREATE POLICY \"capability_write_{op}\"")),
            "{op}: {sql}"
        );
    }
    assert!(
        sql.contains("AS RESTRICTIVE FOR INSERT TO app_user, api_key"),
        "{sql}"
    );

    // The roles holding ExecuteCheck unconditionally, the role-less system
    // session and the bypass-mode API key pass; Auditor passes on the
    // lowered `when`; member/employee (ReadCheck only) do not.
    let insert = sql
        .lines()
        .skip_while(|l| !l.starts_with("CREATE POLICY \"capability_write_insert\""))
        .find(|l| l.trim_start().starts_with("WITH CHECK"))
        .expect("the insert WITH CHECK line");
    assert!(
        insert.contains("IN ('', 'api_key', 'hr_admin', 'owner')"),
        "{insert}"
    );
    assert!(insert.contains("= 'auditor' AND"), "{insert}");
    assert!(insert.contains("(severity < 3)"), "{insert}");
    assert!(
        !insert.contains("'member'") && !insert.contains("'employee'"),
        "{insert}"
    );
    assert!(
        insert.contains("'compliance.compliance_check', 'ExecuteCheck'"),
        "{insert}"
    );
}

#[tokio::test]
async fn a_model_without_write_capabilities_emits_no_gate() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::write(
        dir.join("m.mox"),
        "package demo.compliance\n\nclass Note {\n    String body\n}\n\nactors A {\n    \
         actor Employee\n    capability ReadNote on Note\n    grant Employee {\n        \
         permit ReadNote\n    }\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("domains.toml"),
        "[domains.compliance]\nlabel = \"Compliance\"\nschema_dir = \"compliance\"\n\
         postgres_schema = \"compliance\"\n",
    )
    .unwrap();
    let output = dir.join("out");
    let mox = vec![dir.join("m.mox")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &dir.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(dir.join("absent-profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation must succeed");
    assert!(
        !output
            .join("migrations/020100_capability_write_rls.sql")
            .exists()
    );
}
