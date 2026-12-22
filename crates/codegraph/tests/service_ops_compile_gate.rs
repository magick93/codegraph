//! Compile pin for the service-ops plane (issue #590, the #551 policy):
//! the generated app over a fixture with service ops must `cargo check`
//! clean — routes, authorize fns, transition guards, delegation legs, and
//! the 501 seams compile together with the rest of the app.
//!
//! The fixture carries the depth-2 GRANDCHILD surface too (issue #629 — the
//! WS4 v1 deferral): nested action routes under both ancestors, three-uuid
//! handler bindings, and the scoped loads compile with everything else.
//! Before this extension the depth-2 branch rendered routes that compiled
//! NOWHERE — exactly the #551 silent-emission class the pin policy exists
//! for.
//!
//! Issue #662 extends the same fixture with a checked `.ddd` statement body
//! (`applyPayRun`): the lowered `let`/`guard`/`assign`/`self.save(..)` body
//! really compiles against the generated command/query planes — the pin's
//! teeth are that the body's Update-DTO name, parameter types, and
//! address-scoped reload are spelled exactly as the rest of the app spells
//! them.
//!
//! Path deps (`dependency_strategy = "path"`, issue #347) keep the gate
//! network-free. Skips gracefully when `cargo` is absent.
//!
//! The injected-scope `when` leg (issue #663) also lives here: every leg in
//! this binary now runs against a PER-RUN type registry (issue #746), so
//! fixtures that declare the same class titles (`PayRunType`) in different
//! domains no longer resolve each other's module paths.
//!
//! History: that leg originally shipped as its own test binary
//! (`service_ops_injected_guard_gate.rs`) — the workaround for the
//! process-global `TYPE_REGISTRY` shared by every `driver::run` in one
//! process. #746 retired the workaround (the registry lives on
//! `GeneratorContext` per run) and merged the leg back here, where it is
//! the isolation proof for the payroll/release fixtures.
//!
//! ```text
//! cargo test -p codegraph --test service_ops_compile_gate -- --ignored --nocapture
//! ```

#[path = "service_ops_fixture.rs"]
mod fixture;

#[path = "case_runtime_support/mod.rs"]
mod case_runtime_support;

use std::fs;
use std::path::{Path, PathBuf};

use fixture::{
    DOMAINS_TOML, PAY_RUN_MOX, PAY_RUN_SCHEMA, PAYROLL_DDD, gate_tempdir, ingest, ingest_guard,
    write_fixture_in, write_guard_fixture,
};

/// The fixture profiles: the workspace default with path deps (the gate
/// must compile without network) and the gRPC generators stripped (no
/// protoc requirement). Also pins `type_contracts_base` at the local
/// checkout: without it the generated domain-types crate pins
/// `codegraph-type-contracts` at this checkout's (unpushed) git rev and
/// the gate's cargo check fetch fails (the WS1 finding).
fn write_profiles(dir: &Path) -> std::path::PathBuf {
    write_profiles_inner(dir, false)
}

/// The invariant variant (issue #666 slices 4d+4e): the plan ALSO carries
/// the `rules` generator (with the `rosetta_backend` feature it requires)
/// — the enforcement plane is an opt-in like the #338 guards, and the
/// review-fixture regen is the established injection precedent.
fn write_invariant_profiles(dir: &Path) -> std::path::PathBuf {
    write_profiles_inner(dir, true)
}

fn write_profiles_inner(dir: &Path, with_rules: bool) -> std::path::PathBuf {
    write_profiles_with(dir, with_rules, "")
}

/// [`write_profiles_inner`] plus extra `[features]` lines (issue #635: the
/// agent-mode leg injects `api_key_mode = "agent"`).
fn write_profiles_with(dir: &Path, with_rules: bool, extra_features: &str) -> std::path::PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let type_contracts = workspace_root.join("crates/codegraph-type-contracts");
    let workspace_profiles = workspace_root.join("profiles.toml");
    let mut text = fs::read_to_string(&workspace_profiles).unwrap();
    // The init-scaffold meta shape: the domain-types crate lands at
    // crates/domain-types inside the output (the root stays the app
    // manifest), and path deps keep the gate network-free (#347).
    text = text.replace(
        "[profiles.default.meta]\n",
        &format!(
            "[profiles.default.meta]\n\
             domain_types_base = \"crates/domain-types\"\n\
             type_contracts_base = \"{}\"\n",
            type_contracts.display()
        ),
    );
    text = text.replace(
        "[profiles.default.features]\n",
        &format!("[profiles.default.features]\ndependency_strategy = \"path\"\n{extra_features}"),
    );
    if with_rules {
        // The workspace profile declares `rosetta_backend = false` — flip
        // it (a duplicate key is a parse error).
        text = text.replace("rosetta_backend = false", "rosetta_backend = true");
    }
    // Strip grpc generator lines (protoc is not a gate prerequisite here).
    let filtered: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("\"grpc_"))
        .collect();
    let mut body = filtered.join("\n");
    if with_rules {
        // The `rules` domain generator rides the [api] list (the
        // eligibility-guard injection shape from `review_api_suite_regen`).
        body = body.replace(
            "    \"errors\", \"router\", \"links\",",
            "    \"errors\", \"router\", \"links\", \"rules\",",
        );
    }
    let path = dir.join("profiles.toml");
    fs::write(&path, body).unwrap();
    path
}

#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_service_ops_compiles() {
    let fixture = write_fixture_in("service_ops_gate", PAYROLL_DDD);
    let _engine = ingest(&fixture).await;

    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();

    // The fixture's domains.toml + a path-dep profiles.toml beside it.
    let fixture_root = fixture.config.parent().unwrap().to_path_buf();
    let _ = DOMAINS_TOML;
    let _ = (PAY_RUN_SCHEMA, PAY_RUN_MOX);
    let profiles_path = write_profiles(&fixture_root);

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the service-ops fixture must succeed");

    // The plane must be present in the generated app before any build spend.
    let handler = fs::read_to_string(output.join("src/api/payroll/pay_run_handler.rs")).unwrap();
    assert!(
        handler.contains("service_op_approve"),
        "the op handlers must emit"
    );
    assert!(
        handler.contains("service_op_approve_authorize"),
        "the authorize fns must emit"
    );

    // The depth-2 grandchild surface (issue #629 — the #551 gap) must be
    // present too: routes fn, nested handlers, authorize fns. The pins
    // before any build spend keep a missing depth-2 emission from burning a
    // cargo check to discover.
    let grandchild_handler =
        fs::read_to_string(output.join("src/api/payroll/pay_run_line_adjustment_handler.rs"))
            .expect("the grandchild handler must emit (issue #629)");
    assert!(
        grandchild_handler.contains("service_op_recalculate"),
        "the grandchild op handlers must emit"
    );
    assert!(
        grandchild_handler.contains("service_op_recalculate_authorize"),
        "the grandchild authorize fns must emit"
    );
    let router = fs::read_to_string(output.join("src/api/payroll/router.rs")).unwrap();
    assert!(
        router.contains(
            ".nest(\"/{pay_run_line_id}/pay-run-line-adjustment\", pay_run_line_adjustment_routes())"
        ),
        "the child router must nest the grandchild routes fn"
    );

    // The lowered statement body (issue #662) must be ON DISK before the
    // build spend, and it must reach the same command/query planes the rest
    // of the app does (a misspelt Update DTO or read arity is a compile
    // error, not a silent seam).
    assert!(
        handler.contains("statement body for `applyPayRun`")
            && handler.contains("_commands.update_in(")
            && handler.contains("dto_update::UpdatePayRunRequest"),
        "the statement body must lower into the handler before the build:\n{handler}"
    );

    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the generated app with service ops must pass the compile gate");
}

/// Issue #1115: hand-written service-operation bodies compile. Two
/// `implemented = "manual"` operations — a root op whose committed body
/// patches the pay run through the command plane and reads it back on the
/// request's unit, and a nested child op over the parent-scoped load — plus
/// a third whose write-once stub the generator writes itself.
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_manual_operation_bodies_compiles() {
    // `approve` declares its transition, so the route applies it first.
    let ddd = PAYROLL_DDD.replace(
        "approve => PayRunRepository.save capability ApprovePayRun;",
        "approve => PayRunRepository.save capability ApprovePayRun transition Approve;",
    );
    assert_ne!(ddd, PAYROLL_DDD, "the fixture's `approve` delegation moved");
    let fixture = write_fixture_in("manual_ops_gate", &ddd);
    let committed = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/manual_ops");
    let mut config = fs::read_to_string(&fixture.config).unwrap();
    config.push_str(&format!(
        r#"
[service_ops."PayRunService.approve"]
implemented = "manual"

[service_ops."PayRunLineService.adjust"]
implemented = "manual"

[manual_ops]
dir = "{}"
"#,
        committed.display()
    ));
    fs::write(&fixture.config, config).unwrap();

    for features in ["", "db_statement_functions = true\n"] {
        let out_dir = gate_tempdir();
        let output = out_dir.path().join("app");
        fs::create_dir_all(&output).unwrap();
        let profiles_path = write_profiles_with(fixture.config.parent().unwrap(), false, features);
        codegraph::driver::run(codegraph::driver::RunArgs {
            config_path: &fixture.config,
            output: &output,
            sources: codegraph::driver::SourceArgs {
                mox_files: std::slice::from_ref(&fixture.mox),
                ddd_files: std::slice::from_ref(&fixture.ddd),
                ..Default::default()
            },
            generation: codegraph::driver::GenerationArgs::default(),
            execution: codegraph::driver::ExecutionArgs {
                profiles_config_path: Some(profiles_path),
                no_post_gen: true,
                ..Default::default()
            },
        })
        .await
        .expect("generation over the manual-ops fixture must succeed");

        let body =
            fs::read_to_string(output.join("src/domain/payroll/pay_run/manual_ops.rs")).unwrap();
        assert!(
            body.contains("update_in(context.unit"),
            "the committed body is copied"
        );
        let handler =
            fs::read_to_string(output.join("src/api/payroll/pay_run_handler.rs")).unwrap();
        assert!(
            handler.contains("manual_ops::approve(&context, response"),
            "{handler}"
        );

        // Under the flag a write on an unbegun unit would survive a later `Err`:
        // the exec fn begins it before its first statement.
        assert_eq!(
            handler.contains("unit.begin_now().await"),
            !features.is_empty(),
            "{handler}"
        );

        codegraph::driver::check_generated_output_warning_free(&output)
            .expect("the generated app with hand-written bodies must pass the compile gate");
    }
}

/// Issue #660: the AUTHORED-BINDING plane compiles. The same app recipe over
/// the binding fixture (two machine-bearing designs in one module, every
/// machine-bound op declaring `transition <EnumType>.<Trigger>`) — the
/// emitted transition arms must compile against the generated Update DTOs
/// exactly like the heuristic ones, and the qualifier resolution must not
/// leave a dangling arm.
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_authored_transition_bindings_compiles() {
    let fixture = fixture::write_binding_fixture();
    let _engine = fixture::ingest_binding(&fixture).await;

    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let fixture_root = fixture.config.parent().unwrap().to_path_buf();
    let profiles_path = write_profiles(&fixture_root);

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the binding fixture must succeed");

    for (entity, target) in [("release", "SignedOff"), ("review", "Cleared")] {
        let handler =
            fs::read_to_string(output.join(format!("src/api/release/{entity}_handler.rs")))
                .unwrap();
        // The kernel probes (issue #818): the authored binding bakes the
        // op's declared target — the match arms are retired.
        assert!(
            handler.contains(&format!(r#"let legal: Vec<&str> = ["{target}"]"#)),
            "the authored binding must bake its declared kernel-probe target before the build: \
             {target}\n{handler}"
        );
        assert!(
            handler.contains("codegraph_workflow::MachineRuntime::from_json(&machine_ir)"),
            "the authored binding must route through the MachineRuntime: {entity}\n{handler}"
        );
    }

    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the generated app with authored transition bindings must compile");
}

/// Issue #661: the AGGREGATE CHILD OPERATION plane compiles. The fixture
/// models `children PayRunType { … => lines.add|save|remove }` over a
/// repository-bearing child entity declared as a nested child, so the
/// emitted handlers drive the CHILD's create/update/delete command planes
/// through the parent's aggregate path — the collection-level `add` (create
/// + reload), the item-level `save` (update + reload), and `remove`
/// (delete). The pin's teeth: the child action handlers must name the
/// child's real DTO modules and command methods (a misspelt
/// `Create{Child}Request` or a create signature without `parent_id` is a
/// compile error, never a silent seam).
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_aggregate_child_operations_compiles() {
    let fixture = fixture::write_child_ops_fixture();
    let engine = fixture::ingest_child_ops(&fixture).await;
    let _ = &engine;

    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let fixture_root = fixture.config.parent().unwrap().to_path_buf();
    let profiles_path = write_profiles(&fixture_root);

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the aggregate-child fixture must succeed");

    // The child action surface must be ON DISK before the build spend, and
    // it must reach the child's OWN planes (the #551 lesson: a misspelt
    // module is a compile error only if we bother to compile it).
    let handler =
        fs::read_to_string(output.join("src/api/payroll/pay_run_line_handler.rs")).unwrap();
    for needle in [
        "service_op_add_line",
        "service_op_save_line",
        "service_op_remove_line",
        "CreatePayRunLineBody",
        "dto_update::UpdatePayRunLineRequest",
    ] {
        assert!(
            handler.contains(needle),
            "the child action surface must carry `{needle}` before the build:\n{handler}"
        );
    }
    let router = fs::read_to_string(output.join("src/api/payroll/router.rs")).unwrap();
    assert!(
        router.contains("\"/actions/add_line\""),
        "the collection-level add route must emit:\n{router}"
    );

    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the generated app with aggregate child operations must compile");
}

/// Issue #1109: the contained-collection `add` (one row inserted into the
/// root's own child table through the root's command and repository planes,
/// behind the #1107 lock, load and guard) compiles warning-free in the
/// whole SeaORM app, eager and lazily begun units alike.
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_contained_child_adds_compiles() {
    let fixture = fixture::write_contained_fixture();
    let fixture_root = fixture.config.parent().unwrap().to_path_buf();
    for features in ["", "db_statement_functions = true\n"] {
        let out_dir = gate_tempdir();
        let output = out_dir.path().join("app");
        fs::create_dir_all(&output).unwrap();
        let profiles_path = write_profiles_with(&fixture_root, false, features);
        codegraph::driver::run(codegraph::driver::RunArgs {
            config_path: &fixture.config,
            output: &output,
            sources: codegraph::driver::SourceArgs {
                mox_files: std::slice::from_ref(&fixture.mox),
                ddd_files: std::slice::from_ref(&fixture.ddd),
                actor_files: std::slice::from_ref(&fixture.actor),
                ..Default::default()
            },
            generation: codegraph::driver::GenerationArgs::default(),
            execution: codegraph::driver::ExecutionArgs {
                profiles_config_path: Some(profiles_path),
                no_post_gen: true,
                ..Default::default()
            },
        })
        .await
        .expect("generation over the contained-add fixture must succeed");
        let handler = fs::read_to_string(output.join("src/api/time/timecard_handler.rs")).unwrap();
        assert!(
            handler.contains("add_items_item_in(&unit, parent_id, item"),
            "the contained add must emit before the build ({features:?}):\n{handler}"
        );
        codegraph::driver::check_generated_output_warning_free(&output).unwrap_or_else(|e| {
            panic!("the generated app with contained child adds must compile ({features:?}): {e}")
        });
    }
}

/// Issue #1107 (the #551 policy): child operations guarded on the aggregate
/// ROOT compile — the parent row lock on the unit's SeaORM connection, the
/// locked load and the guard over `root_record` (and the loaded child row
/// for a mixed guard), on `add`, `save` and `remove`.
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_root_guarded_child_operations_compiles() {
    let fixture = fixture::write_root_guard_fixture();
    let _engine = fixture::ingest_child_ops(&fixture).await;
    let fixture_root = fixture.config.parent().unwrap().to_path_buf();
    // The eager SeaORM unit (`unit.conn()` is the open transaction) and the
    // lazily begun one under `db_statement_functions` (`unit.conn()` is
    // async and begins the transaction).
    for (features, lock_spelling) in [
        ("", "        unit.conn(),\n"),
        (
            "db_statement_functions = true\n",
            "unit.conn().await.map_err(",
        ),
    ] {
        let out_dir = gate_tempdir();
        let output = out_dir.path().join("app");
        fs::create_dir_all(&output).unwrap();
        let profiles_path = write_profiles_with(&fixture_root, false, features);

        codegraph::driver::run(codegraph::driver::RunArgs {
            config_path: &fixture.config,
            output: &output,
            sources: codegraph::driver::SourceArgs {
                mox_files: std::slice::from_ref(&fixture.mox),
                ddd_files: std::slice::from_ref(&fixture.ddd),
                ..Default::default()
            },
            generation: codegraph::driver::GenerationArgs::default(),
            execution: codegraph::driver::ExecutionArgs {
                profiles_config_path: Some(profiles_path),
                no_post_gen: true,
                ..Default::default()
            },
        })
        .await
        .expect("generation over the root-guard fixture must succeed");

        let handler =
            fs::read_to_string(output.join("src/api/payroll/pay_run_line_handler.rs")).unwrap();
        for needle in [
            "FOR SHARE",
            "sea_orm::ConnectionTrait::query_one_raw(",
            lock_spelling,
            "root_record.pay_run_status",
            "response.quantity > 0",
        ] {
            assert!(
                handler.contains(needle),
                "the root guard must carry `{needle}` before the build ({features:?}):\n{handler}"
            );
        }

        codegraph::driver::check_generated_output_warning_free(&output).unwrap_or_else(|e| {
            panic!(
                "the generated app with root-guarded child operations must compile \
                 ({features:?}): {e}"
            )
        });
    }
}

/// Issue #666 slices 4d+4e (the #551 policy): the design-invariant plane
/// compiles — the slice-2 predicate fns in `rules.rs`, the create
/// compensation + candidate pre-write blocks, the member validation's
/// scoped member fetches, and the transition-arm invariant block compile
/// together with the rest of the app. Before this pin the invariant call
/// sites compiled NOWHERE (the silent-emission class the policy exists
/// for).
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_design_invariants_compiles() {
    let fixture = fixture::write_invariant_fixture();
    let _engine = fixture::ingest_invariant(&fixture).await;

    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let fixture_root = fixture.config.parent().unwrap().to_path_buf();
    let profiles_path = write_invariant_profiles(&fixture_root);

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the invariant fixture must succeed");

    // The invariant surface must be ON DISK before any build spend: the
    // rules predicates, the candidate pre-write blocks, the member
    // validation, and the transition arm's invariant block.
    let rules = fs::read_to_string(output.join("src/domain/payroll/rules.rs")).unwrap();
    for needle in [
        "pub fn pay_run_type_invariant_0(input: &PayRunResponse) -> bool {",
        "pub fn pay_run_line_type_invariant_0(input: &PayRunLineResponse) -> bool {",
    ] {
        assert!(
            rules.contains(needle),
            "the predicate fns must emit before the build: {needle}\n{rules}"
        );
    }
    let handler = fs::read_to_string(output.join("src/api/payroll/pay_run_handler.rs")).unwrap();
    for needle in [
        "code: \"INVARIANT_VIOLATION\"",
        "let candidate: PayRunResponse = serde_json::from_value(candidate_json)",
        "pay_run_type_invariant_0(&candidate)",
        "pay_run_type_invariant_0(&response)",
        "payroll_pay_run_line_queries.list_filtered_in(&unit, 0, 1000, &member_filters_pay_run_line",
        "pay_run_line_type_invariant_0(&member_row)",
        "design invariant violated on create — compensating",
    ] {
        assert!(
            handler.contains(needle),
            "the root handler must carry `{needle}` before the build:\n{handler}"
        );
    }
    let child_handler =
        fs::read_to_string(output.join("src/api/payroll/pay_run_line_handler.rs")).unwrap();
    for needle in [
        "let existing = state.payroll_pay_run_line_queries.find_by_id_scoped_in(&unit, id, parent_id",
        "pay_run_line_type_invariant_0(&candidate)",
    ] {
        assert!(
            child_handler.contains(needle),
            "the child handler must carry `{needle}` before the build:\n{child_handler}"
        );
    }

    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the generated app with design invariants must pass the compile gate");
}

/// Issue #663 (the #551 policy): the injected-scope `when` plane compiles —
/// the async authorize fn (`&AppState` + `&ApiKeyInfo` params, the
/// own-record FK extraction, the sibling query slot's `find_by_id` load,
/// and the scoped comparison) compiles against the generated app exactly
/// like the synchronous own-record gate does.
///
/// Issue #746: this leg lives in the SAME binary as the payroll/release legs
/// on purpose — the guard fixture declares `PayRunType` in `guardpay` while
/// the payroll fixture declares it in `payroll`, so it is the proof that
/// per-run type registries keep sibling generations isolated.
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_injected_guard_compiles() {
    let fixture = write_guard_fixture();
    // Issue #1113: a caller guard through the `timecard` reference — its
    // SeaORM read on the request's unit compiles with the rest.
    let mut config = fs::read_to_string(&fixture.config).unwrap();
    config.push_str(
        "\n[service_ops.\"PayRunGuardService.submit\"]\nforbid_self = \"timecard.timecardId\"\nunless_roles = [\"owner\"]\n",
    );
    fs::write(&fixture.config, config).unwrap();
    let _engine = ingest_guard(&fixture).await;

    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let fixture_root = fixture.config.parent().unwrap().to_path_buf();
    let profiles_path = write_profiles(&fixture_root);

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the guard fixture must succeed");

    // The async gate must be ON DISK before the build spend: the sibling
    // query slot spelling and the FK field are compile-coupled (a misspelt
    // slot or DTO field is an E0560, not a silent seam).
    let handler = fs::read_to_string(output.join("src/api/guardpay/pay_run_handler.rs"))
        .expect("the guarded handler must emit");
    assert!(
        handler.contains("async fn service_op_submit_authorize"),
        "the injected guard must render the async authorize fn:\n{handler}"
    );
    assert!(
        handler.contains("state.guardpay_timecard_queries"),
        "the load must ride the injected entity's query slot:\n{handler}"
    );
    assert!(
        handler.contains("response.timecard_id"),
        "the id must come from the own-record FK:\n{handler}"
    );
    assert!(
        handler.contains("the caller cannot act on a record about themselves")
            && handler.contains("sea_orm::ConnectionTrait::query_one_raw("),
        "the caller guard must render on the unit:\n{handler}"
    );

    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the generated app with an injected-scope guard must compile");
}

/// Issue #767: the COLLECTION-LEVEL create body compiles. The dto-boundary
/// fixture's `registerBook(NewBookDraft)` is create-shaped — it lowers to
/// `POST …/{entity}/actions/{op}` whose body IS the modeled boundary — and the
/// handler CONSTRUCTS `CreateBookRequest` from it field by field. A misspelt
/// DTO field, a wrong `payload` type, or a stale create-command arity is a
/// compile error here, not a silent runtime 422 (the #551 policy: this plane
/// emits Rust, so it ships a test that compiles it).
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_a_collection_level_create_body_compiles() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dto_boundaries");
    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    // The fixture carries no domains.toml of its own (the pipeline test writes
    // its config inline); the gate does the same.
    let config = out_dir.path().join("domains.toml");
    fs::write(
        &config,
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.library]
label = "Library"
schema_dir = "schemas/library"
postgres_schema = "library"
"#,
    )
    .unwrap();
    let profiles_path = write_profiles(out_dir.path());
    let mox_files = vec![fixture.join("dto_boundaries.mox")];
    let ddd_files = vec![fixture.join("dto_boundaries.ddd")];

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ddd_files: &ddd_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the dto-boundary fixture must succeed");

    // Pin the emission before the build spend.
    let handler = fs::read_to_string(output.join("src/api/library/book_handler.rs"))
        .expect("the Book handler must emit");
    assert!(
        handler.contains("/library/book/actions/register_book"),
        "the create-shaped route must be collection-level:\n{handler}"
    );
    assert!(
        handler.contains("let item = CreateBookRequest {")
            && handler.contains("title: payload.title,")
            && handler.contains("play_length: payload.play_length,"),
        "the boundary must construct the create DTO field by field:\n{handler}"
    );

    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the generated app with a collection-level create body must compile");
}

/// Issue #1104: the composite STEPS lower on their own — each
/// `let x = self.create(draft); return x;` body is a collection-level create
/// whose boundary maps reference ids onto the `_id` FK fields. The fixture is
/// the pherolang composites conformance design with the composites removed
/// (they are refused by name until they lower).
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_create_step_bodies_compiles() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/composites");
    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let source = fs::read_to_string(fixture.join("composites.ddd")).unwrap();
    let mut design = String::new();
    let mut skipping = false;
    for line in source.lines() {
        if line.trim() == "import \"composites.evt\";" {
            continue;
        }
        if line.trim_start().starts_with("service OnboardingService") {
            skipping = true;
            continue;
        }
        if skipping {
            skipping = line != "        }";
            continue;
        }
        design.push_str(line);
        design.push('\n');
    }
    let ddd = out_dir.path().join("composites.ddd");
    fs::write(&ddd, design).unwrap();
    fs::copy(
        fixture.join("composites.mox"),
        out_dir.path().join("composites.mox"),
    )
    .unwrap();
    let profiles_path = write_profiles(out_dir.path());
    let mox_files = vec![out_dir.path().join("composites.mox")];
    let ddd_files = vec![ddd];

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ddd_files: &ddd_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the composite steps must succeed");

    let handler = fs::read_to_string(output.join("src/api/hiring/employment_handler.rs"))
        .expect("the Employment handler must emit");
    assert!(
        handler.contains("let item = CreateEmploymentRequest {")
            && handler.contains("worker_id: payload.worker,")
            && handler.contains("manager_id: payload.manager,"),
        "the step boundary must construct the create DTO:\n{handler}"
    );

    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the generated app with create step bodies must compile");
}

/// Issue #1104 Phase C: the composite operations (`hire`, `onboard`) route on
/// the Person entity and run each step's `_exec_in` callable on one unit of
/// work. The app compiles warning-free with statement functions off and on
/// (on, the composite begins its unit before the steps' function writes).
#[tokio::test]
#[ignore = "slow: cargo check over two generated apps; needs the full dep stack"]
async fn generated_app_with_composites_compiles() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/composites");
    // (features, publishes): the third variant turns the events producer on
    // over the fixture's `.evt` with a channel, so `hire` publishes its
    // `emits` from the composite handler.
    let variants = [
        ("", false),
        ("db_statement_functions = true\n", false),
        (
            "db_statement_functions = true\nevents_producer = true\nevent_idempotency = true\n",
            true,
        ),
    ];
    for (features, publishes) in variants {
        let out_dir = gate_tempdir();
        let output = out_dir.path().join("app");
        fs::create_dir_all(&output).unwrap();
        let mut profiles_text =
            fs::read_to_string(write_profiles_with(out_dir.path(), false, features)).unwrap();
        if publishes {
            profiles_text = profiles_text.replace("events_producer = false", "");
        }
        let profiles_path = out_dir.path().join("profiles.toml");
        fs::write(&profiles_path, profiles_text).unwrap();
        let mox_files = vec![fixture.join("composites.mox")];
        let ddd_files = vec![fixture.join("composites.ddd")];
        let mut evt_files = Vec::new();
        if publishes {
            let evt = fs::read_to_string(fixture.join("composites.evt")).unwrap();
            fs::copy(
                fixture.join("composites.mox"),
                out_dir.path().join("composites.mox"),
            )
            .unwrap();
            let path = out_dir.path().join("composites.evt");
            fs::write(
                &path,
                // A subscription too: an events plane with no consumer
                // leaves its consumer module's imports unused (a recorded,
                // pre-existing warning the composite does not own).
                format!(
                    "{evt}\nchannel onboarding {{\n    publishes WorkerOnboarded;\n}}\n\n\
                     subscription onboarding_audit {{\n    events [ WorkerOnboarded ]\n    \
                     consumer onboarding_audit\n}}\n"
                ),
            )
            .unwrap();
            evt_files.push(path);
        }
        codegraph::driver::run(codegraph::driver::RunArgs {
            config_path: &fixture.join("domains.toml"),
            output: &output,
            sources: codegraph::driver::SourceArgs {
                mox_files: &mox_files,
                ddd_files: &ddd_files,
                evt_files: &evt_files,
                ..Default::default()
            },
            generation: codegraph::driver::GenerationArgs::default(),
            execution: codegraph::driver::ExecutionArgs {
                profiles_config_path: Some(profiles_path),
                no_post_gen: true,
                ..Default::default()
            },
        })
        .await
        .expect("generation over the composites must succeed");
        let handler = fs::read_to_string(output.join("src/api/hiring/person_handler.rs"))
            .expect("the Person handler must emit");
        assert!(
            handler.contains("pub async fn service_op_hire_exec(")
                && handler.contains("service_op_enrol_exec_in(&unit,"),
            "the composite must run its steps on the unit:\n{handler}"
        );
        if !features.is_empty() {
            assert!(handler.contains("unit.begin_now().await"), "{handler}");
        }
        if publishes {
            assert!(
                handler.contains("publish_onboarding_in_tx(publish_conn,"),
                "{handler}"
            );
        }
        codegraph::driver::check_generated_output_warning_free(&output)
            .unwrap_or_else(|e| panic!("the composite app ({features:?}) must compile: {e}"));
    }
}

/// Issue #1091: with `db_statement_functions` on, service-op writes call the
/// command plane's one-statement `update_returning` / `create_returning`
/// (the `save` arm, the statement-body save, the child `add`/`save`, and the
/// collection create). Three fixtures, each generated with the flag and
/// compiled warning-free; the returning calls are pinned before the build.
#[tokio::test]
#[ignore = "slow: cargo check over three generated apps; needs the full dep stack"]
async fn generated_service_op_writes_with_statement_functions_compile() {
    const FLAG: &str = "db_statement_functions = true\n";

    // 1. The payroll fixture: `save` delegations + the statement body.
    let fixture = write_fixture_in("service_ops_fns_gate", PAYROLL_DDD);
    let _engine = ingest(&fixture).await;
    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let fixture_root = fixture.config.parent().unwrap().to_path_buf();
    let profiles_path = write_profiles_with(&fixture_root, false, FLAG);
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the service-ops fixture must succeed");
    let handler = fs::read_to_string(output.join("src/api/payroll/pay_run_handler.rs")).unwrap();
    assert!(
        handler.contains("statement body for `applyPayRun`")
            && handler.contains("_commands.update_returning_in("),
        "the statement body and the save arms must call update_returning:\n{handler}"
    );
    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the payroll app with statement functions must compile");

    // 2. The aggregate child operations: `add` / `save` on the child.
    let fixture = fixture::write_child_ops_fixture();
    let _engine = fixture::ingest_child_ops(&fixture).await;
    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let fixture_root = fixture.config.parent().unwrap().to_path_buf();
    let profiles_path = write_profiles_with(&fixture_root, false, FLAG);
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the aggregate-child fixture must succeed");
    let handler =
        fs::read_to_string(output.join("src/api/payroll/pay_run_line_handler.rs")).unwrap();
    assert!(
        handler.contains("_commands.create_returning_in(")
            && handler.contains("_commands.update_returning_in("),
        "the child add/save must call the returning commands:\n{handler}"
    );
    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the aggregate-child app with statement functions must compile");

    // 3. The collection-level create body (#767).
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dto_boundaries");
    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let config = out_dir.path().join("domains.toml");
    fs::write(
        &config,
        "[defaults]\noperations = [\"create\", \"read\", \"update\", \"delete\", \"list\"]\n\n\
         [domains.library]\nlabel = \"Library\"\nschema_dir = \"schemas/library\"\npostgres_schema = \"library\"\n",
    )
    .unwrap();
    let profiles_path = write_profiles_with(out_dir.path(), false, FLAG);
    let mox_files = vec![fixture.join("dto_boundaries.mox")];
    let ddd_files = vec![fixture.join("dto_boundaries.ddd")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ddd_files: &ddd_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the dto-boundary fixture must succeed");
    let handler = fs::read_to_string(output.join("src/api/library/book_handler.rs")).unwrap();
    assert!(
        handler.contains("_commands.create_returning_in("),
        "the collection create must call create_returning:\n{handler}"
    );
    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the dto-boundary app with statement functions must compile");
}

/// Issue #768: the PROJECTION READ plane compiles — the item-addressed and
/// collection-addressed endpoints (handlers constructing the read model
/// through the boundary's `from_row`), the collection router mount, the
/// finder plane, and the OpenAPI `body = domain_types::dto::…` spell all
/// compile together with the rest of the app. The dto_boundaries fixture
/// carries both shapes (`summarise(Book book)` + `BookSummary[0..*]
/// allSummaries();`) over the same `BookSummary from Book` boundary the
/// node-free pins drive.
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_projection_reads_compiles() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture = manifest_dir.join("tests/fixtures/dto_boundaries");
    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let fixture_root = out_dir.path().to_path_buf();
    let config = fixture_root.join("domains.toml");
    fs::write(
        &config,
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.library]
label = "Library"
schema_dir = "schemas/library"
postgres_schema = "library"
"#,
    )
    .unwrap();
    let profiles_path = write_profiles(&fixture_root);

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &[fixture.join("dto_boundaries.mox")],
            ddd_files: &[fixture.join("dto_boundaries.ddd")],
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the dto_boundaries fixture must succeed");

    // The endpoints must be ON DISK before any build spend: both handlers
    // construct through the boundary constructor, the collection route
    // mounts at the collection level, and the actions contract asserts the
    // derived member against the seeded row.
    let handler = fs::read_to_string(output.join("src/api/library/book_handler.rs"))
        .expect("the book handler must emit");
    assert!(
        handler.contains("service_op_summarise"),
        "the item projection read must emit:\n{handler}"
    );
    assert!(
        handler.contains("BookSummary::from_row(&response)"),
        "the item read must construct through from_row:\n{handler}"
    );
    assert!(
        handler.contains("service_op_all_summaries"),
        "the collection projection read must emit:\n{handler}"
    );
    assert!(
        handler.contains("rows.iter().map(domain_types::dto::catalog::BookSummary::from_row)"),
        "the collection read must map the collection through from_row:\n{handler}"
    );
    let router = fs::read_to_string(output.join("src/api/library/router.rs"))
        .expect("the library router must emit");
    assert!(
        router.contains("/{book_id}/actions/summarise"),
        "the item read route must mount item-addressed:\n{router}"
    );
    assert!(
        router.contains("/actions/all_summaries"),
        "the collection read route must mount at the collection level:\n{router}"
    );
    let hurl_dir = output.join("hurl");
    let actions = fs::read_dir(&hurl_dir)
        .expect("the generated hurl dir must exist")
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with("_library_book_actions.hurl"))
        .expect("the book actions contract must emit");
    let actions = fs::read_to_string(actions).unwrap();
    assert!(
        actions.contains("\"$.data.minutes\" == 0"),
        "the derived member must be asserted against the seeded row (play_length seeds 42; \
         integer division 42/60 = 0):\n{actions}"
    );

    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the generated app with projection reads must compile");
}

/// Copy the committed machine read-model shapes fixture
/// (`tests/fixtures/machine_read_shapes`: the model keeps its `model/` and
/// `design/` layout because the design imports `../model/recruiting.mox`).
/// Returns `(domains.toml, mox, ddd)`.
fn write_read_shapes_fixture(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/machine_read_shapes");
    let mox = root.join("model/recruiting.mox");
    let ddd = root.join("design/recruiting.ddd");
    let config = root.join("domains.toml");
    fs::create_dir_all(mox.parent().unwrap()).unwrap();
    fs::create_dir_all(ddd.parent().unwrap()).unwrap();
    fs::copy(src.join("model/recruiting.mox"), &mox).unwrap();
    fs::copy(src.join("design/recruiting.ddd"), &ddd).unwrap();
    fs::copy(src.join("domains.toml"), &config).unwrap();
    (config, mox, ddd)
}

/// Issues #817 + #824: the machine read model compiles for BOTH ordinary
/// shapes. The fixture carries a machine on a design WITHOUT a repository
/// and a machine bound to a `…Code`-typed status field on a root with one —
/// the two shapes whose route module failed a consumer's `cargo check`
/// (`E0599`: no method named `find_by_id`; `E0609`: no field
/// `approval_status_code`) while every gate stayed green, because no
/// compile pin reached them: every fixture put its machines on root
/// scaffold entities with plain `*_status` fields, and the route is
/// monolith-only, so on workers it is unrouted code that merely has to
/// compile.
///
/// The node-free pins (`machine_read_shape_tests`) hold the emitted
/// shape; this leg is the whole-app `cargo check` over the workspace
/// default profile (path deps) that proves the emitted read model compiles
/// against the DTO and the query plane it addresses.
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_machine_read_shapes_compiles() {
    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let fixture_root = out_dir.path().join("fixture");
    fs::create_dir_all(&fixture_root).unwrap();
    let (config, mox, ddd) = write_read_shapes_fixture(&fixture_root);
    let profiles_path = write_profiles(&fixture_root);

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&mox),
            ddd_files: std::slice::from_ref(&ddd),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the machine read-model shapes fixture must succeed");

    // The emitted shape, pinned before any build spend (a regression here
    // must not burn a cargo check to be discovered).
    assert!(
        !output
            .join("src/api/recruiting/application_machine.rs")
            .exists(),
        "a machine without a loader must emit no read-model module (issue #824)"
    );
    let module = fs::read_to_string(output.join("src/api/recruiting/position_opening_machine.rs"))
        .expect("the `…Code` machine keeps its read-model module (issue #824)");
    assert!(
        module.contains("entity.approval_status.to_string()")
            && !module.contains("entity.approval_status_code"),
        "the read model must address the DTO's own field name:\n{module}"
    );

    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the generated app with both machine read-model shapes must compile");
}

/// Issue #635: the generated app compiles in EVERY accepted API-key mode,
/// table-driven. Unlike the legs above, the actor policy reaches the graph
/// (policies ride `.ifml` imports only — the `.ifml` shim carries both
/// policy files and declares no UI framework, so no IFML UI emits), so the
/// human role arms, the `never_both` denial arms and — in agent mode — the
/// `"api_key"` arm are all rendered from real grants and compiled, with the
/// `app.session_kind` bind in both session bundles and the kind-keyed role
/// gate. A new accepted mode value adds a row here.
#[tokio::test]
#[ignore = "slow: cargo check over the generated app per mode; needs the full dep stack"]
async fn generated_app_compiles_in_every_api_key_mode() {
    struct Row {
        label: &'static str,
        features: &'static str,
        /// Use the kind-bearing policy (`permit human` / `permit agent`).
        kind_policy: bool,
        /// Markers the generated handler must carry before the build spend.
        handler_markers: &'static [&'static str],
    }
    let rows = [
        Row {
            label: "bypass",
            features: "",
            kind_policy: false,
            handler_markers: &[r#"if role == "api_key""#, r#""owner" => {"#],
        },
        Row {
            label: "agent × unmodified any",
            features: "api_key_mode = \"agent\"\n",
            kind_policy: false,
            handler_markers: &[
                r#""api_key" => {"#,
                "separation of duties: role `api_key` holds",
            ],
        },
        Row {
            label: "agent × unmodified human, kind-bearing policy",
            features: "api_key_mode = \"agent\"\nunmodified_grants = \"human\"\n",
            kind_policy: true,
            handler_markers: &[
                r#""api_key" => {"#,
                "is not granted to agent sessions",
                r#""owner" => {"#,
            ],
        },
        // Issue #857: a delegated key carries its creator's role, so no
        // bypass and no agent arm; the middleware's creator branch compiles.
        Row {
            label: "delegated",
            features: "api_key_mode = \"delegated\"\n",
            kind_policy: false,
            handler_markers: &[r#""owner" => {"#],
        },
        Row {
            label: "per_key × kind-bearing policy",
            features: "api_key_mode = \"per_key\"\n",
            kind_policy: true,
            handler_markers: &[r#""api_key" => {"#, r#""owner" => {"#],
        },
    ];
    for row in &rows {
        let fixture = write_fixture_in("service_ops_mode_gate", PAYROLL_DDD);
        if row.kind_policy {
            fs::write(&fixture.actor, fixture::KIND_POLICY_ACTOR).unwrap();
        }
        let fixture_root = fixture.config.parent().unwrap().to_path_buf();
        let shim = fixture_root.join("policy_shim.ifml");
        fs::write(
            &shim,
            "import \"policy.actor\";\nimport \"policy_b.actor\";\n\ndomain \"payroll\" { schema \"payroll\"; }\n",
        )
        .unwrap();
        let profiles_path = write_profiles_with(&fixture_root, false, row.features);
        let out_dir = gate_tempdir();
        let output = out_dir.path().join("app");
        fs::create_dir_all(&output).unwrap();

        codegraph::driver::run(codegraph::driver::RunArgs {
            config_path: &fixture.config,
            output: &output,
            sources: codegraph::driver::SourceArgs {
                mox_files: std::slice::from_ref(&fixture.mox),
                ddd_files: std::slice::from_ref(&fixture.ddd),
                ifml_files: std::slice::from_ref(&shim),
                ..Default::default()
            },
            generation: codegraph::driver::GenerationArgs::default(),
            execution: codegraph::driver::ExecutionArgs {
                profiles_config_path: Some(profiles_path),
                no_post_gen: true,
                ..Default::default()
            },
        })
        .await
        .unwrap_or_else(|e| panic!("{}: generation must succeed: {e}", row.label));

        let handler =
            fs::read_to_string(output.join("src/api/payroll/pay_run_handler.rs")).unwrap();
        for marker in row.handler_markers {
            assert!(
                handler.contains(marker),
                "{}: the handler must carry `{marker}` before the build spend",
                row.label
            );
        }
        // Issue #857: the key-kind modes verify through the creator-aware
        // function the `0012_api_key_kinds.sql` migration defines.
        let delegated_modes =
            row.features.contains("delegated") || row.features.contains("per_key");
        let middleware = fs::read_to_string(output.join("src/middleware/mod.rs"))
            .or_else(|_| fs::read_to_string(output.join("src/middleware.rs")))
            .unwrap_or_default();
        assert_eq!(
            middleware.contains("verify_api_key_context"),
            delegated_modes,
            "{}: the middleware verifies through verify_api_key_context exactly in the key-kind modes",
            row.label
        );
        codegraph::driver::check_generated_output_warning_free(&output)
            .unwrap_or_else(|e| panic!("{}: the generated app must compile: {e}", row.label));
    }
}

/// Issue #875 (epic #872 C3): the WHOLE app over the case-runtime fixture
/// compiles with the case executor plane — `src/cases/operations.rs` calls
/// the extracted `service_op_{snake}_exec` callables of the real handlers
/// (`support` + `lending`), the dispatcher reaches `AppState`, the decision
/// model embeds against the real `phero-backend-dmn`, and the server spawns
/// the dispatcher. The scratch-crate pin (`case_runtime_compile_tests`)
/// stubs the operation seam; this leg is the only place it compiles against
/// the generated handlers.
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_case_executors_compiles() {
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime");
    let root = gate_tempdir();
    let root = root.path();
    for file in [
        "lending.mox",
        "lending.ddd",
        "lending.evt",
        "lending.actor",
        "lending.cmmn",
        "support.mox",
        "support.ddd",
        "support.evt",
        "support.actor",
        "support.dmn",
        "support.cmmn",
        "support.deploy",
        "domains.toml",
    ] {
        fs::copy(fixture_dir.join(file), root.join(file)).unwrap();
    }
    fs::create_dir_all(root.join("tables")).unwrap();
    fs::copy(
        fixture_dir.join("tables/refund-authority.md"),
        root.join("tables/refund-authority.md"),
    )
    .unwrap();
    case_runtime_support::patch_support_for_generation(root);
    // A host-raised transition listener (pherolang#452): the ticket's update
    // transaction captures the machine field and signals its move.
    case_runtime_support::patch_support_for_transition_listener(root);
    // The gate's path-dep workspace profile (the other legs' shape: the
    // app root at the output, domain-types under `crates/`), over the case
    // fixture's own domains.
    let profiles_path = write_profiles(root);
    let output = root.join("app");
    let mox_files = vec![root.join("lending.mox"), root.join("support.mox")];
    let ddd_files = vec![root.join("lending.ddd"), root.join("support.ddd")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &root.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ddd_files: &ddd_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the case-runtime fixture must succeed");

    let mut stack = vec![output.clone()];
    let mut app = None;
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.ends_with("src/cases/operations.rs") {
                app = path
                    .parent()
                    .and_then(Path::parent)
                    .and_then(Path::parent)
                    .map(Path::to_path_buf);
            }
        }
    }
    let app = app.expect("the case executor plane is emitted");
    let operations = fs::read_to_string(app.join("src/cases/operations.rs")).unwrap();
    assert!(
        operations.contains("service_op_raise_refund_exec("),
        "the operation seam calls the extracted handler body before the build spend"
    );
    // The host-raised listener (pherolang#452): `raiseRefund`'s handler
    // signals `RefundRequested` once it succeeded — compiled below.
    let ticket = fs::read_to_string(app.join("src/api/support/ticket_handler.rs")).unwrap();
    assert!(
        ticket.contains("crate::cases::events::signal_domain_event("),
        "raiseRefund signals its domain event"
    );
    let command = fs::read_to_string(app.join("src/domain/support/ticket/command.rs")).unwrap();
    assert!(
        command.contains("crate::cases::events::aggregate_transition_sql("),
        "the ticket update signals its machine transition"
    );
    // The fixture profile emits a standalone app manifest; the gate's scratch
    // tree sits under this repo's `target/`, so the app declares its own
    // workspace root (else cargo walks up into the repo's workspace).
    let manifest = app.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    if !text.contains("[workspace]") {
        fs::write(&manifest, format!("{text}\n[workspace]\n")).unwrap();
    }
    codegraph::driver::check_generated_output_warning_free(&app)
        .expect("the generated app with the case executor plane must compile");
}

/// Issue #671: a `save` op that `invokes` a `.dmn` decision service. The
/// design imports `payroll.dmn`; the generated update arm evaluates the
/// service over the loaded record (with the body laid over it) and merges
/// its output into the patch. The leg pins the splice and the per-domain
/// decisions module on disk, then builds the app and runs an example
/// against it — compiling the app AND evaluating the embedded model
/// through the real DecisionEngine.
#[tokio::test]
#[ignore = "slow: builds the generated app; needs the full dep stack"]
async fn generated_app_with_design_decisions_compiles_and_evaluates() {
    const PAYROLL_DMN: &str = r#"
decision_model PayrollRules {
    inputs {
        total: int;
    }
    decisions {
        decision note {
            output string;
            logic expression "if total > 1000 then \"large run\" else \"small run\""
        }
    }
    requirements {
        information {
            note requires total;
        }
    }
    services {
        service NoteForTotal {
            inputs { total }
            outputs { note }
            encapsulates { note }
        }
    }
}
"#;
    // Issue #987: a second model whose service reads `note` — the field the
    // first service decides — so `shout` chains the two in one op. Its
    // anonymous output binds the field named like the decision (`total`).
    const SHOUT_DMN: &str = r#"
decision_model Measure {
    inputs {
        note: string;
    }
    decisions {
        decision total {
            output int;
            logic expression "string length(note)"
        }
    }
    requirements {
        information {
            total requires note;
        }
    }
    services {
        service MeasureNote {
            inputs { note }
            outputs { total }
            encapsulates { total }
        }
    }
}
"#;
    let ddd = PAYROLL_DDD
        .replacen(
            "import \"pay_run.mox\";\n",
            "import \"pay_run.mox\";\nimport \"payroll.dmn\";\nimport \"shout.dmn\";\n",
            1,
        )
        .replacen(
            "            archive => PayRunRepository.save;\n",
            "            archive => PayRunRepository.save;\n            annotate => PayRunRepository.save invokes NoteForTotal;\n            shout => PayRunRepository.save invokes NoteForTotal, MeasureNote;\n            calculate => PayRunRepository.save invokes NoteForTotal, MeasureNote;\n",
            1,
        );
    assert!(
        ddd.contains("invokes NoteForTotal"),
        "the fixture op anchor moved"
    );
    let fixture = write_fixture_in("service_ops_decisions_gate", &ddd);
    fs::write(
        fixture.ddd.parent().unwrap().join("payroll.dmn"),
        PAYROLL_DMN,
    )
    .unwrap();
    fs::write(fixture.ddd.parent().unwrap().join("shout.dmn"), SHOUT_DMN).unwrap();
    // Issue #1115 item 3: `calculate` is hand-written; its committed body
    // chains the two services through the typed `decisions::services`.
    let manual_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/manual_decisions");
    let mut config = fs::read_to_string(&fixture.config).unwrap();
    config.push_str(&format!(
        "\n[service_ops.\"PayRunService.calculate\"]\nimplemented = \"manual\"\n\n[manual_ops]\ndir = {:?}\n",
        manual_dir.display().to_string()
    ));
    fs::write(&fixture.config, config).unwrap();
    let _engine = ingest(&fixture).await;

    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let fixture_root = fixture.config.parent().unwrap().to_path_buf();
    let profiles_path = write_profiles(&fixture_root);

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the decisions fixture must succeed");

    let handler = fs::read_to_string(output.join("src/api/payroll/pay_run_handler.rs")).unwrap();
    let expected_call = concat!(
        "        crate::domain::payroll::decisions::apply(\n",
        "            &mut value,\n",
        "            &decision_context,\n",
        "            \"payroll.dmn\",\n",
        "            \"NoteForTotal\",\n",
        "            &[(\"total\", \"total\")],\n",
        "            &[(\"note\", \"note\", \"note\")],\n",
        "            true,\n",
        "        )\n",
    );
    // Whitespace-insensitive: the call sits inside the request unit's body
    // (issue #1086), one indentation level deeper.
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        squash(&handler).contains(&squash(expected_call)),
        "the annotate arm splices the decision call:\n{handler}"
    );
    // Issue #987: `shout` lays `NoteForTotal`'s decided `note` into the
    // context before `MeasureNote` reads it.
    assert!(
        squash(&handler).contains(&squash(
            "crate::domain::payroll::decisions::export(&mut decision_context, &evaluated, &[(\"note\", \"note\", \"note\")], true);"
        )),
        "the shout arm exports between its calls:\n{handler}"
    );
    let decisions_rs = output.join("src/domain/payroll/decisions.rs");
    let module = fs::read_to_string(&decisions_rs).expect("the domain decisions module emits");
    assert!(module.contains("pub const MODEL_KEYS: &[&str] = &[\"payroll.dmn\", \"shout.dmn\"];"));
    assert!(
        output
            .join("src/domain/payroll/decisions/model_0.dmn.json")
            .is_file()
    );
    let cargo_toml = fs::read_to_string(output.join("Cargo.toml")).unwrap();
    assert!(
        cargo_toml.contains("phero-backend-dmn = "),
        "the app carries the decision engine"
    );

    // Evaluate through the embedded model: the same arguments the handler
    // passes, over records on both sides of the rule's threshold. An example
    // target (not a unit test) so only the app's own non-test build is in
    // play.
    let manifest = output.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    let lib_name = text
        .split("[lib]")
        .nth(1)
        .and_then(|lib| lib.lines().find(|line| line.starts_with("name = ")))
        .and_then(|line| line.split('"').nth(1))
        .expect("the app manifest names its lib")
        .to_string();
    fs::create_dir_all(output.join("examples")).unwrap();
    fs::write(
        output.join("examples/gate_eval.rs"),
        format!(
            r#"use {lib_name}::domain::payroll::decisions;

fn note(total: i64) -> serde_json::Value {{
    let mut patch = serde_json::json!({{}});
    decisions::apply(
        &mut patch,
        &serde_json::json!({{"total": total}}),
        "payroll.dmn",
        "NoteForTotal",
        &[("total", "total")],
        &[("note", "note", "note")],
        true,
    )
    .expect("the decision evaluates");
    patch
}}

/// The `shout` op's chain (issue #987): `MeasureNote` reads the `note`
/// `NoteForTotal` decided, through the decision context — never the
/// record's stale one.
fn shouted(total: i64) -> serde_json::Value {{
    let mut patch = serde_json::json!({{}});
    let mut context = serde_json::json!({{"total": total, "note": "stale"}});
    let evaluated = decisions::apply(
        &mut patch,
        &context,
        "payroll.dmn",
        "NoteForTotal",
        &[("total", "total")],
        &[("note", "note", "note")],
        true,
    )
    .expect("the first decision evaluates");
    decisions::export(&mut context, &evaluated, &[("note", "note", "note")], true);
    decisions::apply(
        &mut patch,
        &context,
        "shout.dmn",
        "MeasureNote",
        &[("note", "note")],
        &[("total", "total", "total")],
        true,
    )
    .expect("the chained decision evaluates");
    patch
}}

/// Issue #1115 item 3: the typed services a hand-written body calls, the
/// second reading the first's output, over the same embedded models.
fn typed(total: i64) -> (String, i64) {{
    use decisions::services::{{MeasureNoteInput, NoteForTotalInput, measure_note, note_for_total}};
    let decided = note_for_total(&NoteForTotalInput {{ total }}).expect("NoteForTotal evaluates");
    let measured = measure_note(&MeasureNoteInput {{ note: decided.note.clone() }})
        .expect("MeasureNote evaluates");
    (decided.note, measured.total)
}}

fn main() {{
    decisions::validate().expect("every embedded model builds");
    assert_eq!(typed(5000), ("large run".to_string(), 9));
    assert_eq!(typed(10), ("small run".to_string(), 9));
    assert_eq!(note(5000), serde_json::json!({{"note": "large run"}}));
    assert_eq!(note(10), serde_json::json!({{"note": "small run"}}));
    // The chain persists what `annotate` then a second op would.
    // "large run" is 9 characters, "small run" 9 too — so the record's
    // stale "stale" (5) would show through if the chain read it.
    assert_eq!(shouted(5000), serde_json::json!({{"note": "large run", "total": 9}}));
    assert_eq!(shouted(10), serde_json::json!({{"note": "small run", "total": 9}}));
    println!("gate_eval: NoteForTotal evaluated through the embedded model");
}}
"#
        ),
    )
    .unwrap();
    if !text.contains("[workspace]") {
        fs::write(&manifest, format!("{text}\n[workspace]\n")).unwrap();
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let status = std::process::Command::new(cargo)
        .args(["run", "--example", "gate_eval", "--manifest-path"])
        .arg(&manifest)
        .status()
        .expect("run the evaluation example over the generated app");
    assert!(
        status.success(),
        "the generated app compiles and the embedded model evaluates"
    );
}

/// Issue #1049: the `.ddd` persistence lifecycle compiles end to end — the
/// modeled markers (Timestamp on a date feature, Boolean, Status), the
/// Status write guard, the visibility handlers and the restore/purge plane
/// (repository trait + impl, command methods, capability-gated handlers,
/// routes). The fixture's inline `actors` block carries the scoped
/// capabilities. Node-free pins: `ddd_lifecycle_tests`.
#[tokio::test]
#[ignore = "slow: cargo check over the generated app; needs the full dep stack"]
async fn generated_app_with_ddd_lifecycle_compiles() {
    let out_dir = gate_tempdir();
    let output = out_dir.path().join("app");
    fs::create_dir_all(&output).unwrap();
    let fixture_root = out_dir.path().join("fixture");
    fs::create_dir_all(&fixture_root).unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ddd_lifecycle");
    for file in ["shop.mox", "shop.ddd", "domains.toml"] {
        fs::copy(src.join(file), fixture_root.join(file)).unwrap();
    }
    let profiles_path = write_profiles(&fixture_root);
    let mox = fixture_root.join("shop.mox");
    let ddd = fixture_root.join("shop.ddd");

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture_root.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&mox),
            ddd_files: std::slice::from_ref(&ddd),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the lifecycle fixture must succeed");

    let handler = fs::read_to_string(output.join("src/api/shop/order_handler.rs")).unwrap();
    assert!(handler.contains("pub async fn restore("), "{handler}");
    assert!(handler.contains("pub async fn purge("), "{handler}");

    codegraph::driver::check_generated_output_warning_free(&output)
        .expect("the generated app with a .ddd lifecycle must compile");
}
