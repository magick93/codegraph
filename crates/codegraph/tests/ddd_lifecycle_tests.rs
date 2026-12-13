//! The `.ddd` persistence lifecycle is lowered, not refused (issue #1049).
//!
//! The fixture (`tests/fixtures/ddd_lifecycle/`) carries one entity per
//! marker kind and visibility, plus a hard-deleting one:
//!
//! * `Order` — `marker Timestamp(deletedAt)` (a `date` feature), guarded by a
//!   `scope CollectionVisibility` capability;
//! * `Invoice` — `marker Status(status, Archived)`, `visibility ExplicitOnly`;
//! * `Note` — `marker Boolean(isArchived)`, `visibility IncludeByDefault`;
//! * `Session` — `deletion Hard`.
//!
//! These pins read the generated tree: the DDL carries the modeled marker
//! column instead of the synthetic `deleted_at`, both persistence providers
//! filter and mark by it, the command refuses a Status write of the deleted
//! literal, and the read handlers follow the declared visibility and gate.
//! The repository plane is COMPILED by
//! `repository_compile_tests::ddd_lifecycle_repository_plane_compiles`.
//! Node- and DB-free.

use std::fs;
use std::path::{Path, PathBuf};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ddd_lifecycle")
}

const CORNUCOPIA_PROFILES: &str = r#"
[profiles.lc.meta]
name = "lc"
version = "1.0.0"
description = "ddd lifecycle on cornucopia"

[profiles.lc.features]
persistence_provider = "cornucopia"
deployment_topology = "monolith"

[profiles.lc.api]
generators = [
    "ddl", "cornucopia_queries", "cornucopia_repo", "dto", "repository",
    "command", "query", "handler", "domain_types_dto", "errors", "router",
    "cornucopia_config", "domain_types_scaffold", "codelist",
]
output = "generated/"
"#;

/// Generate the fixture. `cornucopia` switches the persistence provider.
async fn generate(cornucopia: bool) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let dir = fixture();
    let mox = vec![dir.join("shop.mox")];
    let ddd = vec![dir.join("shop.ddd")];
    let actors = vec![dir.join("shop.actor")];
    let output = root.path().join("out");
    let profiles = root.path().join("profiles.toml");
    if cornucopia {
        fs::write(&profiles, CORNUCOPIA_PROFILES).unwrap();
    }
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &dir.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox,
            ddd_files: &ddd,
            actor_files: &actors,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: if cornucopia { "lc" } else { "default" },
            // Without cornucopia a nonexistent path runs the plan-less path.
            profiles_config_path: Some(profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation must succeed");
    (root, output)
}

/// The single file under `dir` whose path ends with `suffix`.
fn file(dir: &Path, suffix: &str) -> String {
    let mut stack = vec![dir.to_path_buf()];
    let mut hits = Vec::new();
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                hits.push(path);
            }
        }
    }
    assert_eq!(hits.len(), 1, "exactly one `{suffix}`: {hits:?}");
    fs::read_to_string(&hits[0]).unwrap()
}

/// The `CREATE TABLE` migration of `table` (`_shop_{table}.sql`).
fn table_ddl(out: &Path, table: &str) -> String {
    file(&out.join("migrations"), &format!("_shop_{table}.sql"))
}

#[tokio::test]
async fn the_ddl_carries_the_modeled_marker_and_no_synthetic_deleted_at() {
    let (_root, out) = generate(false).await;

    // Timestamp marker on a `date` feature: the modeled column, once.
    let order = table_ddl(&out, "order");
    assert!(order.contains("deleted_at DATE,"), "{order}");
    assert_eq!(order.matches("deleted_at ").count(), 1, "{order}");

    // Status / Boolean markers: no synthetic `deleted_at` beside them.
    let invoice = table_ddl(&out, "invoice");
    assert!(invoice.contains("status TEXT NOT NULL,"), "{invoice}");
    assert!(!invoice.contains("deleted_at "), "{invoice}");
    let note = table_ddl(&out, "note");
    assert!(
        note.contains("is_archived BOOLEAN NOT NULL DEFAULT false,"),
        "{note}"
    );
    assert!(!note.contains("deleted_at "), "{note}");

    // Hard deletion: no marker at all — but the audit band stays (the
    // scope-enforcement RLS rides it, not the deletion mode).
    let session = table_ddl(&out, "session");
    assert!(!session.contains("deleted_at "), "{session}");
    assert!(session.contains("deleted_by UUID NULL,"), "{session}");
}

#[tokio::test]
async fn the_seaorm_repository_filters_and_marks_by_the_marker() {
    let (_root, out) = generate(false).await;
    let order = file(&out, "domain/shop/order/repository_impl.rs");
    assert!(order.contains("Column::DeletedAt.is_null()"), "{order}");
    assert!(
        order.contains(
            "active.deleted_at = sea_orm::ActiveValue::Set(Some(chrono::Utc::now().date_naive()));"
        ),
        "a DATE marker is stamped with today's date:\n{order}"
    );

    let invoice = file(&out, "domain/shop/invoice/repository_impl.rs");
    assert!(
        invoice.contains(r#"Column::Status.ne("Archived")"#),
        "{invoice}"
    );
    assert!(
        invoice.contains(r#"active.status = sea_orm::ActiveValue::Set("Archived".to_string());"#),
        "{invoice}"
    );

    let note = file(&out, "domain/shop/note/repository_impl.rs");
    assert!(note.contains("Column::IsArchived.eq(false)"), "{note}");
    assert!(
        note.contains("active.is_archived = sea_orm::ActiveValue::Set(true);"),
        "{note}"
    );

    let session = file(&out, "domain/shop/session/repository_impl.rs");
    assert!(
        session.contains("Entity::delete_by_id(id)"),
        "hard delete:\n{session}"
    );
    assert!(!session.contains("is_null()"), "{session}");
}

#[tokio::test]
async fn the_cornucopia_queries_filter_and_mark_by_the_marker() {
    let (_root, out) = generate(true).await;
    let invoice = file(&out, "queries/shop/invoice.sql");
    assert!(
        invoice.contains(r#""status" IS DISTINCT FROM 'Archived'"#),
        "{invoice}"
    );
    assert!(
        invoice.contains(r#"SET "status" = 'Archived'"#),
        "{invoice}"
    );
    assert!(!invoice.contains("deleted_at"), "{invoice}");

    let note = file(&out, "queries/shop/note.sql");
    assert!(note.contains(r#""is_archived" IS NOT TRUE"#), "{note}");
    assert!(note.contains(r#"SET "is_archived" = TRUE"#), "{note}");

    let order = file(&out, "queries/shop/order.sql");
    assert!(order.contains(r#""deleted_at" IS NULL"#), "{order}");
    assert!(
        order.contains(r#"SET "deleted_at" = CURRENT_DATE"#),
        "{order}"
    );

    let session = file(&out, "queries/shop/session.sql");
    assert!(session.contains("DELETE FROM"), "{session}");
    assert!(!session.contains("deleted_at"), "{session}");
}

#[tokio::test]
async fn a_status_marker_write_of_the_deleted_literal_is_refused() {
    let (_root, out) = generate(false).await;
    let command = file(&out, "domain/shop/invoice/command.rs");
    assert!(
        command.contains(
            "ShopError::Unprocessable(\"`status` = `Archived` soft-deletes the Invoice: use the delete operation\".to_string())"
        ),
        "{command}"
    );
    // The guard rides create AND update.
    assert_eq!(
        command.matches("soft-deletes the Invoice").count(),
        2,
        "{command}"
    );
}

#[tokio::test]
async fn read_handlers_follow_the_declared_visibility_and_gate() {
    let (_root, out) = generate(false).await;

    // CollectionVisibility capability: the gate names it.
    let order = file(&out, "api/shop/order_handler.rs");
    assert!(
        order.contains("?include_deleted=true requires the `SeeDeletedOrders` capability"),
        "{order}"
    );
    assert!(
        order.contains("params.include_deleted.unwrap_or(false)"),
        "{order}"
    );

    // ExplicitOnly: a read without the parameter is a 400.
    let invoice = file(&out, "api/shop/invoice_handler.rs");
    assert!(
        invoice.contains("?include_deleted= is required: pass true or false"),
        "{invoice}"
    );

    // IncludeByDefault: deleted rows are visible unless narrowed, ungated.
    let note = file(&out, "api/shop/note_handler.rs");
    assert!(
        note.contains("params.include_deleted.unwrap_or(true)"),
        "{note}"
    );
    assert!(!note.contains("include_deleted_role_allows"), "{note}");

    // Hard deletion: no toggle at all.
    let session = file(&out, "api/shop/session_handler.rs");
    assert!(
        !session.contains("include_deleted_role_allows"),
        "{session}"
    );
}

/// A media field on an entity whose lifecycle marks deleted rows by a
/// modeled column is refused by name: the media gate tests the default
/// `deleted_at` marker only, and naming a missing column would 500 every
/// media request.
#[tokio::test]
async fn a_media_field_on_a_modeled_marker_entity_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let dir = fixture();
    let mox = fs::read_to_string(dir.join("shop.mox")).unwrap().replace(
        "    contains Line[] lines\n",
        "    contains Line[] lines\n    contains MediaReference[0..1] photo\n",
    ) + "\nclass MediaReference {\n    String url\n    String mimeType\n}\n";
    let config = fs::read_to_string(dir.join("domains.toml")).unwrap()
        + "\nforce_value_objects = [\"MediaReference\"]\n\n\
           [domains.shop.media]\n\
           provider = \"supabase\"\n\
           upload_mode = \"through-app\"\n\
           bucket = \"shop\"\n\
           max_bytes = 1048576\n\
           accept = [\"image/png\"]\n";
    fs::write(root.path().join("shop.mox"), mox).unwrap();
    fs::write(root.path().join("domains.toml"), config).unwrap();
    fs::copy(dir.join("shop.ddd"), root.path().join("shop.ddd")).unwrap();
    let mox = vec![root.path().join("shop.mox")];
    let ddd = vec![root.path().join("shop.ddd")];
    let err = codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &root.path().join("domains.toml"),
        output: &root.path().join("out"),
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox,
            ddd_files: &ddd,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(root.path().join("no-profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect_err("a media gate over a modeled marker must refuse");
    let message = err.to_string();
    assert!(message.contains("media field `photo`"), "{message}");
    assert!(
        message.contains("marks deleted rows by `deleted_at`"),
        "{message}"
    );
}
