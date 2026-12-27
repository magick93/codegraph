//! Issue #1107 (pherolang#528): aggregate child operations take a capability
//! and a guard on the aggregate ROOT's state.
//!
//! `addLine(…) => lines.add capability RecordPayRunLines when
//! (root.payRunStatus == Draft)`: the child action locks the parent row on
//! the request's unit of work, loads it, and refuses with 403 unless the
//! guard holds — on `add`, `save` and `remove` alike. A role without the
//! capability is refused by the authorize fn. The hurl contract pins the
//! allowed leg (a fresh parent sits in the machine's initial state) and the
//! refused leg (a guard naming another state).

#[path = "service_ops_fixture.rs"]
mod fixture;

use std::fs;

use fixture::{ingest_child_ops, read, run_generation, tempdir, write_root_guard_fixture};

/// The text of the handler fn `name` (up to the next top-level fn).
fn handler_fn<'a>(handler: &'a str, name: &str) -> &'a str {
    let start = handler
        .find(&format!("pub async fn {name}_exec("))
        .unwrap_or_else(|| panic!("`{name}_exec` must emit:\n{handler}"));
    let rest = &handler[start..];
    let end = rest[1..]
        .find("\npub async fn ")
        .or_else(|| rest[1..].find("\nfn "))
        .map_or(rest.len(), |i| i + 1);
    &rest[..end]
}

fn position(hay: &str, needle: &str) -> usize {
    hay.find(needle)
        .unwrap_or_else(|| panic!("`{needle}` must appear in:\n{hay}"))
}

#[tokio::test]
async fn child_operations_guard_on_the_locked_parent_and_gate_the_capability() {
    let fixture = write_root_guard_fixture();
    let engine = ingest_child_ops(&fixture).await;

    // The compiler lowers `root.payRunStatus` as a root-scoped path.
    let models = codegraph_core::traits::GraphQuerier::get_ddd_models(&engine)
        .await
        .unwrap();
    let design = models[0]
        .designs
        .iter()
        .find(|d| d.class == "PayRunType")
        .expect("the PayRunType design");
    let add = &design.child_operations[0];
    assert_eq!(add.capabilities, ["RecordPayRunLines"]);
    assert!(
        matches!(
            add.condition_paths.as_slice(),
            [codegraph_core::types::DddConditionPath {
                scope: codegraph_core::types::DddConditionScope::Root { .. },
                ..
            }]
        ),
        "the root guard must mirror as a root-scoped condition path: {:?}",
        add.condition_paths
    );

    let out = tempdir();
    let domain_types = tempdir();
    let hooks = tempdir();
    let report = run_generation(
        &engine,
        &fixture,
        out.path(),
        domain_types.path(),
        hooks.path(),
    )
    .await;
    assert!(!report.has_errors(), "generation errors: {report:?}");
    let handler = read(&out.path().join("src/api/payroll/pay_run_line_handler.rs"));

    let lock = r#""SELECT 1 FROM \"payroll\".\"pay_run\" WHERE \"id\" = $1 FOR SHARE""#;
    let load = "state.payroll_pay_run_queries\n            .find_by_id_in(&unit, parent_id, false";
    let guard = r#"if !((root_record.pay_run_status.to_string() == "Draft")) {"#;
    let refusal = "AppError::forbidden(\"operation `addLine`: `when` condition not met (root.payRunStatus == Draft)\")";

    // ── add: lock → load → guard → create, all on the unit ──
    let add_arm = handler_fn(&handler, "service_op_add_line");
    let (lock_at, load_at, guard_at, refusal_at, create_at) = (
        position(add_arm, lock),
        position(add_arm, load),
        position(add_arm, guard),
        position(add_arm, refusal),
        position(add_arm, "_commands.create_in("),
    );
    assert!(
        lock_at < load_at && load_at < guard_at && guard_at < refusal_at && refusal_at < create_at,
        "the add arm must lock, load and check the parent before the create:\n{add_arm}"
    );
    assert!(
        add_arm.contains("unit.conn()"),
        "the lock rides the request's unit of work:\n{add_arm}"
    );
    assert_eq!(
        add_arm.matches("pay_run_queries").count(),
        1,
        "the guard's locked load replaces the #692 parent load (one parent read):\n{add_arm}"
    );
    // The capability gate stays the authorize fn: `Viewer` (member) lacks it.
    let authorize = &handler[position(&handler, "fn service_op_add_line_authorize(")..];
    let authorize = &authorize[..position(authorize, "\n}\n")];
    assert!(
        authorize.contains("\"owner\" => {")
            && authorize.contains("_ => Err(\"capability `RecordPayRunLines` required"),
        "a role without the capability is refused:\n{authorize}"
    );
    assert!(
        !authorize.contains("root_record"),
        "the authorize fn gates the capability only; the root guard owns the `when`:\n{authorize}"
    );

    // ── save: the scoped child load, then the parent guard, then the write ──
    let save_arm = handler_fn(&handler, "service_op_save_line");
    let scoped_at = position(
        save_arm,
        "find_by_id_scoped_in(&unit, pay_run_line_id, parent_id",
    );
    let save_lock_at = position(save_arm, lock);
    let save_guard_at = position(
        save_arm,
        r#"(root_record.pay_run_status.to_string() == "Draft")"#,
    );
    let update_at = position(save_arm, "_commands.update_in(");
    assert!(
        scoped_at < save_lock_at && save_lock_at < save_guard_at && save_guard_at < update_at,
        "the save arm must check the locked parent before the write:\n{save_arm}"
    );

    // A guard that also reads the child row (bare names) and spells the
    // state qualified (`PayRunStatus.Draft`).
    let relabel = handler_fn(&handler, "service_op_relabel_line");
    assert!(
        relabel.contains(r#"root_record.pay_run_status.to_string() == "Draft""#)
            && relabel.contains("response.quantity > 0"),
        "a mixed guard reads the parent and the loaded child:\n{relabel}"
    );

    // ── remove: guarded on another state, before the delete ──
    let remove = handler_fn(&handler, "service_op_remove_line");
    let remove_guard_at = position(
        remove,
        r#"root_record.pay_run_status.to_string() == "Calculated""#,
    );
    let delete_at = position(remove, "_commands.delete_in(");
    assert!(
        remove_guard_at < delete_at,
        "the remove arm must check the parent before the delete:\n{remove}"
    );

    // ── hurl: the allowed leg (a fresh parent is Draft) and the refused leg ──
    let hurl_dir = out.path().join("hurl");
    let contract = fs::read_dir(&hurl_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("pay_run_line_actions.hurl"))
        })
        .expect("the child actions contract emits");
    let contract = read(&contract);
    let status_after = |needle: &str| -> u16 {
        let at = position(&contract, needle);
        let rest = &contract[at..];
        let http = position(rest, "HTTP ");
        rest[http + 5..http + 8].parse().unwrap()
    };
    assert_eq!(
        status_after("/actions/add_line"),
        200,
        "the guarded add is allowed on a fresh (Draft) parent:\n{contract}"
    );
    assert!(
        contract.contains("parent-state guard (root.payRunStatus == Calculated)"),
        "the remove guard is provably refused on a fresh parent:\n{contract}"
    );
    let refused = &contract[position(
        &contract,
        "parent-state guard (root.payRunStatus == Calculated)",
    )..];
    let http = position(refused, "HTTP ");
    assert_eq!(&refused[http + 5..http + 8], "403", "{contract}");
    assert!(
        !contract.contains("{{pay_run_line_id}}/actions/relabel_line"),
        "a guard that reads the child row is not provable on a fresh fixture — \
         its 2xx leg is omitted:\n{contract}"
    );
}

/// Gap 2: a form whose action targets the child `add` posts the NESTED
/// collection route — the parent id from the view's parameters, the
/// child's fields as the body — and refreshes the page on success. Before,
/// the only binding available was a root op (the child fields 400'd as
/// unknown fields of the root's update body) or the child's top-level CRUD
/// path, which the API plane never mounts for a nested child.
#[tokio::test]
async fn a_form_bound_to_a_child_add_posts_the_nested_route_and_refreshes() {
    let fixture = write_root_guard_fixture();
    let root = fixture.config.parent().unwrap().to_path_buf();
    let ifml = root.join("app.ifml");
    fs::write(
        &ifml,
        r#"domain "payroll" { schema "payroll"; }

view "PayRunLines" {
    params { payRunId: Uuid };
    label "Pay run lines";

    component "lineform" {
        type: form;
        data: PayRunLineType;
        fields: [lineId, quantity];

        on save -> action("AddLine");
    }
}

action "AddLine" {
    target: PayRunLineType;
}
"#,
    )
    .unwrap();
    let out = tempdir();
    let frameworks = vec!["svelte".to_string()];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: out.path(),
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            actor_files: std::slice::from_ref(&fixture.actor),
            ifml_files: std::slice::from_ref(&ifml),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs {
            ifml_framework: &frameworks,
            ..Default::default()
        },
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(root.join("definitely-absent-profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the child-add IFML fixture must succeed");

    let page = read(
        &out.path()
            .join("svelte/src/routes/payrunlines/+page.svelte"),
    );
    let url = "`${API_BASE}` + `/api/v1/payroll/pay-run/${viewParams.payRunId}/pay-run-line/actions/add_line`";
    let post_at = position(&page, url);
    let submit = &page[position(&page, "async function submit_lineform(")..];
    assert!(
        submit.contains(url) && submit.contains("method: 'POST'"),
        "the child-add submit posts the nested collection route:\n{page}"
    );
    assert!(
        !submit.contains("const isEdit"),
        "a child add never branches into a PUT of the child's top-level path:\n{submit}"
    );
    let refresh_at = position(&page, "await invalidateAll();");
    assert!(
        post_at < refresh_at && page.contains("import { invalidateAll } from '$app/navigation';"),
        "a successful add refreshes the page's data:\n{page}"
    );
    assert!(
        !page.contains("lineform-action-add-line"),
        "the child-add action rides the submit, never an item-addressed button:\n{page}"
    );

    // The route the page posts is the route the router mounts.
    let router = read(&out.path().join("src/api/payroll/router.rs"));
    assert!(
        router.contains(".nest(\"/{pay_run_id}/pay-run-line\", pay_run_line_routes())")
            && router.contains("\"/actions/add_line\""),
        "the page's route must be the mounted one:\n{router}"
    );
}

/// The TanStack form layer refreshes the page after a child add too, whether
/// the form is typed (a TanStack form) or not.
#[tokio::test]
async fn tanstack_pages_refresh_after_a_child_add() {
    let fixture = write_root_guard_fixture();
    let root = fixture.config.parent().unwrap().to_path_buf();
    let ifml = root.join("app.ifml");
    fs::write(
        &ifml,
        r#"domain "payroll" { schema "payroll"; }

view "Typed" {
    params { payRunId: Uuid };
    component "typed" {
        type: form;
        data: PayRunLineType;
        field quantity -> input number { required: true; }
        on save -> action("AddLine");
    }
}

view "Untyped" {
    params { payRunId: Uuid };
    component "untyped" {
        type: form;
        data: PayRunLineType;
        fields: [quantity];
        on save -> action("AddLine");
    }
}

action "AddLine" { target: PayRunLineType; }
"#,
    )
    .unwrap();
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../profiles.toml");
    let profiles = root.join("profiles.toml");
    let client_plane = fs::read_to_string(workspace).unwrap().replace(
        "ifml_remote_functions = true",
        "ifml_remote_functions = false",
    );
    fs::write(&profiles, client_plane).unwrap();
    let out = tempdir();
    let frameworks = vec!["svelte".to_string()];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: out.path(),
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            actor_files: std::slice::from_ref(&fixture.actor),
            ifml_files: std::slice::from_ref(&ifml),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs {
            ifml_framework: &frameworks,
            ..Default::default()
        },
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation must succeed");

    for (view, typed) in [("typed", true), ("untyped", false)] {
        let page = read(
            &out.path()
                .join(format!("ui/src/routes/(views)/{view}/+page.svelte")),
        );
        assert_eq!(page.contains("createAppForm(() =>"), typed, "{page}");
        let post = position(&page, "/actions/add_line`");
        assert!(
            page[post..].contains("await invalidateAll();"),
            "`{view}` must refresh after the add:\n{page}"
        );
        assert!(
            page.contains("body?.error?.message ?? body?.message"),
            "the API's error is an object; the page shows its message:\n{page}"
        );
    }
}
