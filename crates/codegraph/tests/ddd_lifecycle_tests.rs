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
//! The actor policy rides the model as an inline `actors` block.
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
            } else if path.to_string_lossy().ends_with(suffix)
                // The lock_version migration (issue #1091) shares the
                // `_{schema}_{table}.sql` tail; it is not the table file.
                && !path.to_string_lossy().contains("_lock_version_")
            {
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
    // No synthetic marker on the invoice's own queries; the reverse-FK
    // `reminder` include filters the REMINDER's `deleted_at` (issue #784), the
    // `latestPayment` include the PAYMENT's,
    // and the contained `payments` read and Restrict probe test the
    // PAYMENT's (issues #1059, #1062).
    for query in invoice.split("--! ").skip(1) {
        assert!(
            query.starts_with("include_reminder")
                || query.starts_with("include_payment")
                || query.starts_with("list_invoice_payment")
                || query.starts_with("propagate_invoice")
                || !query.contains("deleted_at"),
            "{query}"
        );
    }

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

/// A contained entity has no repository, so no operations of its own, but its
/// root's delete soft-deletes it. The serving role must keep UPDATE on it.
#[tokio::test]
async fn a_contained_soft_deleting_entity_keeps_its_update_grant() {
    let (_root, out) = generate(false).await;
    let revoked: Vec<String> = std::fs::read_dir(out.join("migrations"))
        .expect("migrations")
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .flat_map(|sql| {
            sql.lines()
                .filter(|line| line.starts_with("REVOKE UPDATE, DELETE"))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        !revoked.iter().any(|line| line.contains("shop.shipment ")),
        "{revoked:?}"
    );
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
/// modeled column gates on THAT marker (issue #1064): the media of a
/// soft-deleted parent is neither served nor removed. `Invoice` marks by
/// `Status(status, Archived)`.
#[tokio::test]
async fn a_media_gate_reads_the_modeled_marker() {
    let root = tempfile::tempdir().unwrap();
    let dir = fixture();
    let mox = fs::read_to_string(dir.join("shop.mox")).unwrap().replace(
        "    contains InvoiceLine[] lines\n",
        "    contains InvoiceLine[] lines\n    contains MediaReference[0..1] photo\n",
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
    let out = root.path().join("out");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &root.path().join("domains.toml"),
        output: &out,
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
    .expect("a media field on a modeled-marker entity generates");
    let module = walk(&out.join("src"))
        .into_iter()
        .find(|path| {
            fs::read_to_string(path)
                .is_ok_and(|text| text.contains("Media data-plane handlers for Invoice.photo"))
        })
        .expect("the invoice media route module");
    let text = fs::read_to_string(&module).unwrap();
    assert!(
        text.contains(
            r##"const PARENT_SOFT_DELETE: Option<&str> = Some(r#""status" IS DISTINCT FROM 'Archived'"#);"##
        ),
        "{text}"
    );
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// Slice B: a `scope Restore` / `scope Purge` capability on the class
/// exposes `POST …/{id}/restore` and `DELETE …/{id}/purge`, gated in the
/// handler on the capability, routed, and registered in OpenAPI.
#[tokio::test]
async fn scoped_capabilities_expose_capability_gated_restore_and_purge() {
    let (_root, out) = generate(false).await;

    let order = file(&out, "api/shop/order_handler.rs");
    assert!(order.contains("pub async fn restore("), "{order}");
    assert!(order.contains("pub async fn purge("), "{order}");
    assert!(
        order.contains("restoring a Order requires the `RestoreOrder` capability"),
        "{order}"
    );
    assert!(
        order.contains("fn order_purge_allowed(auth_info: &ApiKeyInfo) -> bool"),
        "{order}"
    );
    // Bypass mode (the default): API keys pass; the Clerk role holds it.
    assert!(order.contains("AuthMode::ApiKey"), "{order}");

    // Status marker: the restore reads its target state and refuses the
    // deleted literal; there is no purge capability on Invoice.
    let invoice = file(&out, "api/shop/invoice_handler.rs");
    assert!(
        invoice.contains("Json(body): Json<serde_json::Value>"),
        "{invoice}"
    );
    assert!(
        invoice.contains(r#".filter(|value| *value != "Archived")"#),
        "{invoice}"
    );
    assert!(!invoice.contains("pub async fn purge("), "{invoice}");

    // No scoped capability on Note: no lifecycle operations.
    let note = file(&out, "api/shop/note_handler.rs");
    assert!(!note.contains("pub async fn restore("), "{note}");

    let router = file(&out, "api/shop/router.rs");
    assert!(
        router.contains(r#"/{order_id}/restore", axum::routing::post(order_handler::restore)"#),
        "{router}"
    );
    assert!(
        router.contains(r#"/{order_id}/purge", axum::routing::delete(order_handler::purge)"#),
        "{router}"
    );

    let openapi = file(&out, "src/api/openapi/shop.rs");
    assert!(openapi.contains("order_handler::restore,"), "{openapi}");
    assert!(openapi.contains("order_handler::purge,"), "{openapi}");

    let command = file(&out, "domain/shop/invoice/command.rs");
    assert!(
        command.contains("pub async fn restore(&self, id: Uuid, state: String,"),
        "{command}"
    );
    assert!(
        command.contains(
            "\"Entity is not deleted\" | \"Entity has contained records\" => ShopError::Conflict,"
        ),
        "{command}"
    );
}

/// Slice B on cornucopia: a `lifecycle_state_{e}` probe tells 404 from 409,
/// then the restoring UPDATE / purging DELETE, limited to deleted rows.
#[tokio::test]
async fn the_cornucopia_restore_and_purge_probe_then_write() {
    let (_root, out) = generate(true).await;
    let invoice = file(&out, "queries/shop/invoice.sql");
    assert!(
        invoice.contains("--! lifecycle_state_invoice (id) : (deleted)"),
        "{invoice}"
    );
    assert!(
        invoice.contains("--! restore_invoice (id, state)"),
        "{invoice}"
    );
    assert!(invoice.contains(r#"SET "status" = :state"#), "{invoice}");
    assert!(!invoice.contains("--! purge_invoice"), "{invoice}");
    let order = file(&out, "queries/shop/order.sql");
    assert!(order.contains(r#"SET "deleted_at" = NULL"#), "{order}");
    assert!(order.contains("--! purge_order (id)"), "{order}");

    let adapter = file(&out, "domain/shop/invoice/cornucopia_repository_impl.rs");
    assert!(
        adapter.contains("restore_invoice().bind(tx, &state, &id).await.map_err(db_err)?;"),
        "{adapter}"
    );
    assert!(
        adapter.contains("Some(false) => return Err(\"Entity is not deleted\".into()),"),
        "{adapter}"
    );
}

/// Slice B in the hurl contract: after the DELETE the row is restored, read
/// back and refused when live; a purge refuses a live row, removes a deleted
/// one, then answers 404. A non-default visibility makes every read state
/// `include_deleted=false`.
#[tokio::test]
async fn the_contract_drives_restore_purge_and_explicit_reads() {
    let (_root, out) = generate(false).await;
    let order = file(&out, "hurl/20_shop_order.hurl");
    assert!(
        order.contains("POST {{base_url}}/api/v1/shop/order/{{order_id}}/restore"),
        "{order}"
    );
    assert!(order.trim_end().ends_with("HTTP 404"), "{order}");
    assert!(
        !order.contains("include_deleted=false"),
        "default visibility:\n{order}"
    );

    let invoice = file(&out, "hurl/20_shop_invoice.hurl");
    assert!(invoice.contains("{\"status\": \"Active\"}"), "{invoice}");
    assert!(
        invoice.contains("/api/v1/shop/invoice?page=0&page_size=10&include_deleted=false"),
        "an ExplicitOnly list states the parameter:\n{invoice}"
    );
    assert!(
        !invoice.contains("GET {{base_url}}/api/v1/shop/invoice/{{invoice_id}}\n"),
        "every item read states it:\n{invoice}"
    );

    let note = file(&out, "hurl/20_shop_note.hurl");
    assert!(
        note.contains("GET {{base_url}}/api/v1/shop/note/{{note_id}}?include_deleted=false"),
        "an IncludeByDefault read narrows explicitly:\n{note}"
    );
}

/// Slice C: the lifecycle's propagation runs inside the delete
/// transaction. `Invoice` (`Restrict`) refuses while it contains live
/// payments (its value-object lines go with it, issue #1062);
/// `Order` (`SoftCascade`) soft-deletes its contained `Shipment` entities;
/// the refusal maps to 409 through command and handler.
#[tokio::test]
async fn propagation_runs_inside_the_delete_on_both_providers() {
    let (_root, out) = generate(false).await;
    let invoice = file(&out, "domain/shop/invoice/repository_impl.rs");
    // The (soft) delete refuses over a LIVE contained entity.
    assert!(
        invoice.contains(r#"SELECT EXISTS (SELECT 1 FROM \"shop\".\"payment\" WHERE \"invoice_id\" = $1 AND \"deleted_at\" IS NULL) AS found"#),
        "{invoice}"
    );
    // Value-object rows go with the parent: no refusal over them (issue
    // #1062).
    assert!(
        !invoice.contains(r#"FROM \"shop\".\"invoice_lines\" WHERE"#),
        "{invoice}"
    );
    assert!(
        invoice.contains(r#"::from("Entity has contained records")"#),
        "{invoice}"
    );
    let order = file(&out, "domain/shop/order/repository_impl.rs");
    // Issue #1066: the contained date marker is stamped like its own delete.
    assert!(
        order.contains(r#"UPDATE \"shop\".\"shipment\" SET \"cancelled_on\" = CURRENT_DATE WHERE \"order_id\" = $1 AND \"cancelled_on\" IS NULL"#),
        "{order}"
    );
    // Issue #1065: the authored member `Refund` (`entity Refund aggregate
    // Order`, linked by its `refers` FK, not a `contains`) is soft-cascaded
    // too — by its own marker.
    assert!(
        order.contains(r#"UPDATE \"shop\".\"refund\" SET \"voided\" = TRUE WHERE \"order_id\" = $1 AND \"voided\" IS NOT TRUE"#),
        "{order}"
    );
    let command = file(&out, "domain/shop/invoice/command.rs");
    assert!(
        command.contains("} else if message == \"Entity has contained records\" {"),
        "{command}"
    );
    let handler = file(&out, "api/shop/invoice_handler.rs");
    assert!(
        handler.contains("(status = 409, description = \"Still contains records\")"),
        "{handler}"
    );
    // A `Cascade` lifecycle has no refusal to map.
    let session = file(&out, "domain/shop/session/command.rs");
    assert!(
        !session.contains("Entity has contained records"),
        "{session}"
    );

    let (_croot, cout) = generate(true).await;
    let sql = file(&cout, "queries/shop/invoice.sql");
    assert!(
        sql.contains("--! propagate_invoice_soft_0 (id) : (found)"),
        "{sql}"
    );
    let adapter = file(&cout, "domain/shop/invoice/cornucopia_repository_impl.rs");
    assert!(
        adapter.contains("propagate_invoice_soft_0().bind(tx, &id).one().await.map_err(db_err)? {"),
        "{adapter}"
    );
}

/// A soft-deleted contained entity never hydrates into its root
/// (issue #1059): every read of the back-ref rows ANDs the CHILD's live
/// predicate, on both providers and in the batched read. Value-object rows
/// carry no lifecycle of their own and stay unfiltered.
#[tokio::test]
async fn a_roots_read_skips_soft_deleted_contained_entities() {
    let (_root, out) = generate(false).await;
    let order = file(&out, "domain/shop/order/repository_impl.rs");
    assert!(
        order.contains(
            r#"FROM shop.shipment WHERE order_id = $1 AND \"cancelled_on\" IS NULL ORDER BY id"#
        ),
        "{order}"
    );
    assert!(
        !order.contains("WHERE order_id = $1 ORDER BY id"),
        "an unfiltered back-ref read survived: {order}"
    );
    let invoice = file(&out, "domain/shop/invoice/repository_impl.rs");
    assert!(
        !invoice.contains("IS NULL ORDER BY created_at"),
        "value-object rows have no lifecycle: {invoice}"
    );

    let (_croot, cout) = generate(true).await;
    let sql = file(&cout, "queries/shop/order.sql");
    assert!(
        sql.contains(r#"WHERE "order_id" = :order_id AND "cancelled_on" IS NULL;"#),
        "{sql}"
    );
    assert!(
        sql.contains(r#"WHERE "order_id" = ANY(:parent_ids::uuid[]) AND "cancelled_on" IS NULL;"#),
        "{sql}"
    );
    // The update's replace DELETE is not a read: it stays unfiltered.
    assert!(
        sql.contains("DELETE FROM \"shop\".\"shipment\"\nWHERE \"order_id\" = :order_id;"),
        "{sql}"
    );
}

/// The fixture with `Shipment` deleting hard under `Order`'s `propagation
/// SoftCascade` — the shape the `entity_lifecycle` check refuses.
fn hard_deleting_shipment_fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let dir = fixture();
    let ddd = fs::read_to_string(dir.join("shop.ddd")).unwrap().replace(
        "        entity Shipment aggregate Order\n        lifecycle {\n            deletion Soft;\n            marker Timestamp(cancelledOn);\n        }\n",
        "        entity Shipment aggregate Order\n        lifecycle {\n            deletion Hard;\n        }\n",
    );
    assert!(
        ddd.contains("deletion Hard;\n        }\n        entity Invoice"),
        "the fixture shape moved:\n{ddd}"
    );
    fs::write(root.path().join("shop.ddd"), ddd).unwrap();
    fs::copy(dir.join("shop.mox"), root.path().join("shop.mox")).unwrap();
    root
}

fn doctor_args(dir: &Path) -> codegraph::init::commands::DoctorArgs {
    codegraph::init::commands::DoctorArgs {
        config: fixture().join("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![dir.join("shop.mox")],
        rosetta_files: vec![],
        ddd_files: vec![dir.join("shop.ddd")],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    }
}

/// Doctor prints the run path's `entity_lifecycle` refusal as a hard
/// `FAIL ddd lifecycle` line, with the same text (issue #1067), and stays
/// silent on the valid fixture.
#[test]
fn doctor_reports_the_soft_cascade_refusal() {
    let config = codegraph_config::config::parse_domain_config_str(
        &fs::read_to_string(fixture().join("domains.toml")).unwrap(),
    )
    .unwrap();
    let root = hard_deleting_shipment_fixture();
    let lines =
        codegraph::doctor_lifecycle::lifecycle_diagnostics(&doctor_args(root.path()), &config);
    assert_eq!(
        lines,
        vec![
            "FAIL ddd lifecycle — lifecycle of `Order` (domain `shop`): `propagation \
             SoftCascade` soft-deletes the contained `shipments` records, but `shipment` \
             does not soft-delete — give it a soft `lifecycle`, or use `Cascade` (issue #1049)"
                .to_string()
        ]
    );
    let valid =
        codegraph::doctor_lifecycle::lifecycle_diagnostics(&doctor_args(&fixture()), &config);
    assert!(valid.is_empty(), "{valid:?}");
}

/// `propagation SoftCascade` over a contained entity that deletes hard
/// is refused by name before any tree is written.
#[tokio::test]
async fn soft_cascade_over_a_hard_deleting_child_is_refused() {
    let root = hard_deleting_shipment_fixture();
    let dir = fixture();
    let mox = vec![root.path().join("shop.mox")];
    let ddd = vec![root.path().join("shop.ddd")];
    let err = codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &dir.join("domains.toml"),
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
    .expect_err("SoftCascade over a hard-deleting child must refuse");
    // The validation pass prints the named refusal (`entity_lifecycle`:
    // "`propagation SoftCascade` soft-deletes the contained `shipments`
    // records, but `shipment` does not soft-delete") and fails the run.
    let message = format!("{err:?}");
    assert!(message.contains("Validation"), "{message}");
    assert!(!root.path().join("out/src").exists(), "no tree is written");
}

/// A nested child's restore/purge mount under its parent (issue #1063):
/// the handler binds the CRUD item routes' ancestor tuple and proves the
/// row belongs to the URL parent with the scoped load (deleted rows
/// included) before the command runs; the router mounts the routes in the
/// child's nested route function and both OpenAPI documents register them.
#[tokio::test]
async fn a_nested_childs_restore_and_purge_mount_under_its_parent() {
    let (_root, out) = generate(false).await;
    let dispute = file(&out, "api/shop/dispute_handler.rs");
    for (verb, fn_name) in [("restore", "restore"), ("purge", "purge")] {
        assert!(
            dispute.contains(&format!(
                "path = \"/api/v1/shop/invoice/{{invoice_id}}/dispute/{{dispute_id}}/{verb}\""
            )),
            "{dispute}"
        );
        assert!(
            dispute.contains(&format!("pub async fn {fn_name}(")),
            "{dispute}"
        );
    }
    assert!(
        dispute.contains(
            "Path((parent_id, id)): Path<(Uuid, Uuid)>,\n) -> Result<axum::http::StatusCode"
        ),
        "{dispute}"
    );
    // The ownership proof precedes each command; deleted rows are included.
    let proof = "state.shop_dispute_queries.find_by_id_scoped_in(&unit, id, parent_id, true";
    assert_eq!(dispute.matches(proof).count(), 2, "{dispute}");
    for command in [
        "shop_dispute_commands.restore_in(",
        "shop_dispute_commands.purge_in(",
    ] {
        let at = dispute.find(command).expect(command);
        assert!(dispute[..at].rfind(proof).is_some(), "{dispute}");
    }
    let router = file(&out, "api/shop/router.rs");
    assert!(
        router.contains(r#"/{dispute_id}/restore", axum::routing::post(dispute_handler::restore)"#),
        "{router}"
    );
    assert!(
        router.contains(r#"/{dispute_id}/purge", axum::routing::delete(dispute_handler::purge)"#),
        "{router}"
    );
    let openapi = file(&out, "src/api/openapi/shop.rs");
    assert!(openapi.contains("dispute_handler::restore,"), "{openapi}");
    assert!(openapi.contains("dispute_handler::purge,"), "{openapi}");
}

/// The `?include=` legs follow both lifecycles (issue #1060): every GET of
/// an `ExplicitOnly` source states `include_deleted=false` (the handler
/// answers 400 without it), and an `IncludeByDefault` target — whose
/// include hydrates deleted rows — gets no soft-delete exclusion leg, while
/// an ordinary auditable target keeps it.
#[tokio::test]
async fn include_legs_follow_the_source_and_target_lifecycles() {
    let (_root, out) = generate(false).await;
    let invoice = file(&out, "hurl/20_shop_invoice.hurl");
    for alias in ["comment", "reminder"] {
        assert!(
            invoice.contains(&format!(
                "GET {{{{base_url}}}}/api/v1/shop/invoice/{{{{invoice_id}}}}?include_deleted=false&include={alias}\n"
            )),
            "the item include leg states the parameter:\n{invoice}"
        );
        assert!(
            invoice.contains(&format!(
                "GET {{{{base_url}}}}/api/v1/shop/invoice?page=0&page_size=10&include_deleted=false&include={alias}\n"
            )),
            "{invoice}"
        );
        assert!(
            !invoice.contains(&format!("{{{{invoice_id}}}}?include={alias}")),
            "an include read without the parameter answers 400:\n{invoice}"
        );
    }
    assert!(
        invoice.contains("# ?include=comment — no soft-delete exclusion leg: the related entity's"),
        "{invoice}"
    );
    assert!(
        !invoice.contains("a soft-deleted comment is EXCLUDED"),
        "an IncludeByDefault target's include hydrates deleted rows:\n{invoice}"
    );
    assert!(
        invoice.contains("# ?include=reminder — a soft-deleted reminder is EXCLUDED (issue #784)"),
        "{invoice}"
    );
}

/// Issue #1068: pherolang's union integrity reports a lifecycle-scoped
/// capability (`scope CollectionVisibility | Restore | Purge`) as "granted
/// but no operation or search carries it" (X0002). Such capabilities are
/// never carried by a `.ddd` operation by design, so doctor drops the
/// warning for them. The policy moves to its own `.actor` file here, where
/// the union check sees it.
#[test]
fn doctor_does_not_flag_scoped_capabilities_as_uncarried() {
    let root = tempfile::tempdir().unwrap();
    let dir = fixture();
    let mox = fs::read_to_string(dir.join("shop.mox")).unwrap();
    let start = mox
        .find("\nactors Shop {")
        .expect("the fixture's inline policy");
    let end = start + mox[start..].find("\n}\n").expect("the policy block's end") + 3;
    let policy = format!("import \"shop.mox\"\n{}", &mox[start..end]);
    fs::write(
        root.path().join("shop.mox"),
        format!("{}{}", &mox[..start], &mox[end..]),
    )
    .unwrap();
    fs::write(root.path().join("shop.actor"), policy).unwrap();
    for file in ["shop.ddd", "domains.toml"] {
        fs::copy(dir.join(file), root.path().join(file)).unwrap();
    }
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .current_dir(root.path())
        .args([
            "doctor",
            "--config",
            "domains.toml",
            "--mox-files",
            "shop.mox",
            "--ddd-files",
            "shop.ddd",
            "--actor-files",
            "shop.actor",
        ])
        .output()
        .expect("run codegraph doctor");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("PASS union integrity"),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.contains("X0002") && !stderr.contains("X0002"),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
