//! Issue #1109: aggregate child operations on a CONTAINED collection.
//!
//! `contains TimecardItemType[] items` keeps the items in the root's own
//! child table (`time.timecard_items`), which has no entity plane of its
//! own. `addTimecardItem(…) => items.add` lowers to ONE insert into that
//! table, behind the #1107 capability, parent lock and `root.` guard.

#[path = "service_ops_fixture.rs"]
mod fixture;

use std::fs;

use fixture::{
    CONTAINED_DDD, ingest_child_ops, read, run_generation, tempdir, write_contained_fixture,
};

fn position(hay: &str, needle: &str) -> usize {
    hay.find(needle)
        .unwrap_or_else(|| panic!("`{needle}` must appear in:\n{hay}"))
}

/// The text of the exec fn `name` (up to the next top-level fn).
fn exec_fn<'a>(handler: &'a str, name: &str) -> &'a str {
    let start = position(handler, &format!("pub async fn {name}_exec("));
    let rest = &handler[start..];
    let end = rest[1..]
        .find("\npub async fn ")
        .or_else(|| rest[1..].find("\nfn "))
        .map_or(rest.len(), |i| i + 1);
    &rest[..end]
}

#[tokio::test]
async fn contained_add_inserts_one_row_into_the_roots_child_table() {
    let fixture = write_contained_fixture();
    let engine = ingest_child_ops(&fixture).await;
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
    let src = out.path().join("src");

    // The route mounts on the ROOT, item-addressed by the timecard id.
    let router = read(&src.join("api/time/router.rs"));
    assert!(
        router.contains(
            r#".route("/{timecard_id}/actions/add_timecard_item", axum::routing::post(timecard_handler::service_op_add_timecard_item))"#
        ),
        "the contained add must mount on the timecard router:\n{router}"
    );

    // lock → load → guard → insert, all on the request's unit of work. The
    // timecard is versioned (the `.ddd` default), and the add bumps its
    // lock_version, so the guard takes the update lock from the start: a
    // share lock followed by the bump would deadlock two concurrent adds
    // (issue #1112).
    let handler = read(&src.join("api/time/timecard_handler.rs"));
    let arm = exec_fn(&handler, "service_op_add_timecard_item");
    let lock = r#""SELECT 1 FROM \"time\".\"timecard\" WHERE \"id\" = $1 FOR UPDATE""#;
    let load = "state.time_timecard_queries\n            .find_by_id_in(&unit, parent_id";
    let guard = r#"if !((root_record.timecard_status.to_string() == "Open")) {"#;
    let insert = "state.time_timecard_commands.add_items_item_in(&unit, parent_id, item";
    let (lock_at, load_at, guard_at, insert_at) = (
        position(arm, lock),
        position(arm, load),
        position(arm, guard),
        position(arm, insert),
    );
    assert!(
        lock_at < load_at && load_at < guard_at && guard_at < insert_at,
        "the contained add must lock, load and check the timecard before the insert:\n{arm}"
    );
    assert!(
        arm.contains("domain_types::time::timecard::CreateTimecardTimecardItemRequest")
            && arm.contains("garde::Validate::validate(&item)"),
        "the body is ONE validated row of the contained collection:\n{arm}"
    );
    assert!(
        arm.contains("StatusCode::CREATED") && arm.contains("\"data\": latest"),
        "the add answers 201 with the reloaded aggregate:\n{arm}"
    );
    // Issue #1112: the 201 carries the bumped version as its ETag.
    assert!(
        arm.contains("let etag = lock_version_etag(latest.lock_version);")
            && arm.contains("[(axum::http::header::ETAG, etag)],"),
        "the add answers the root's new lock_version as ETag:\n{arm}"
    );
    // The capability gate: the authorize fn, without the record.
    let authorize = &handler[position(&handler, "fn service_op_add_timecard_item_authorize(")..];
    let authorize = &authorize[..position(authorize, "\n}\n")];
    assert!(
        authorize.contains("_ => Err(\"capability `RecordTimecardItems` required"),
        "a role without the capability is refused:\n{authorize}"
    );

    // The insert targets the root's own child table, never the standalone
    // `time.timecard_item`.
    let repo = read(&src.join("domain/time/timecard/repository_impl.rs"));
    let add = &repo[position(&repo, "async fn add_items_item(")..];
    let add = &add[..position(add, "\n    }\n")];
    assert!(
        add.contains("INSERT INTO time.timecard_items (id, timecard_id, description, hours)"),
        "the row must land in the timecard's child table:\n{add}"
    );
    assert!(
        !add.contains("time.timecard_item "),
        "the standalone table is never the target:\n{add}"
    );
    let trait_src = read(&src.join("domain/time/timecard/repository.rs"));
    assert!(
        trait_src.contains("async fn add_items_item(")
            && trait_src.contains(
                "item: &domain_types::time::timecard::CreateTimecardTimecardItemRequest,"
            ),
        "the trait declares the insert both impls implement:\n{trait_src}"
    );
    let command = read(&src.join("domain/time/timecard/command.rs"));
    assert!(
        command.contains("pub async fn add_items_item_in(")
            && command.contains("self.repo.add_items_item(tx, parent_id, &item)"),
        "the command plane drives the repository insert:\n{command}"
    );
    // Issue #1112: the insert changes the root, so its lock_version moves
    // first, in the same transaction — a PUT holding the pre-add ETag is
    // then refused 412 instead of replacing the list.
    let add_in = &command[position(&command, "pub async fn add_items_item_in(")..];
    let add_in = &add_in[..position(add_in, "\n    }\n")];
    assert!(
        position(add_in, "self.repo.bump_version(tx, parent_id)")
            < position(add_in, "self.repo.add_items_item(tx, parent_id, &item)"),
        "the root's lock_version is bumped before the insert:\n{add_in}"
    );

    // A routed contained add reports no route gap.
    let config = codegraph_config::config::parse_domain_config(&fixture.config).unwrap();
    let issues = codegraph::validate::ValidationPass::run(&engine, &config).await;
    assert!(
        !issues.iter().any(|i| i.check == "child_op_route"),
        "a routed child operation is not a gap: {issues:?}"
    );
}

/// Issue #1109 ask 2: a child operation that gets no route is named.
#[tokio::test]
async fn child_operations_without_a_route_are_named() {
    let fixture = write_contained_fixture();
    fs::write(
        &fixture.ddd,
        CONTAINED_DDD.replace(
            "        }\n    }\n}\n",
            "            TimecardItemType dropTimecardItem() => items.remove;\n        }\n    }\n}\n",
        ),
    )
    .unwrap();
    let engine = ingest_child_ops(&fixture).await;
    let config = codegraph_config::config::parse_domain_config(&fixture.config).unwrap();
    let issues = codegraph::validate::ValidationPass::run(&engine, &config).await;
    let gaps: Vec<&String> = issues
        .iter()
        .filter(|i| i.check == "child_op_route")
        .map(|i| &i.message)
        .collect();
    assert_eq!(
        gaps,
        [
            &"child operation `dropTimecardItem` of `TimecardType`: `remove` on the contained \
           collection `items` is not lowered yet (only `add` is); no route is emitted — send \
           the whole collection through the update of `TimecardType`"
                .to_string()
        ],
        "{issues:?}"
    );
}

/// Issue #1109 ask 3: a form bound to the contained `add` posts the ROOT's
/// route with the root id from the view's parameters — never the child's
/// top-level `/time/timecard-item` path, which mounts no such action.
#[tokio::test]
async fn a_form_bound_to_a_contained_add_posts_the_root_route() {
    let fixture = write_contained_fixture();
    let root = fixture.config.parent().unwrap().to_path_buf();
    let ifml = root.join("app.ifml");
    fs::write(
        &ifml,
        r#"domain "time" { schema "time"; }

view "TimecardItems" {
    params { timecardId: Uuid };
    label "Timecard items";

    component "itemform" {
        type: form;
        data: TimecardItemType;
        fields: [description, hours];

        on save -> action("AddTimecardItem");
    }
}

action "AddTimecardItem" {
    target: TimecardItemType;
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
    .expect("generation over the contained-add IFML fixture must succeed");

    let page = read(
        &out.path()
            .join("svelte/src/routes/timecarditems/+page.svelte"),
    );
    let url = "`${API_BASE}` + `/api/v1/time/timecard/${viewParams.timecardId}/actions/add_timecard_item`";
    let submit = &page[position(&page, "async function submit_itemform(")..];
    assert!(
        submit.contains(url) && submit.contains("method: 'POST'"),
        "the contained-add submit posts the root's action route:\n{page}"
    );
    assert!(
        !submit.contains("/time/timecard-item"),
        "the child's top-level path is never the target:\n{submit}"
    );
    let router = read(&out.path().join("src/api/time/router.rs"));
    assert!(
        router.contains("\"/{timecard_id}/actions/add_timecard_item\""),
        "the page's route must be the mounted one:\n{router}"
    );
}

/// Doctor prints the run path's `child_op_route` gaps as `WARN child
/// operation` lines, with the same text, and stays silent when every child
/// operation routes.
#[test]
fn doctor_names_child_operations_without_a_route() {
    let fixture = write_contained_fixture();
    let config = codegraph_config::config::parse_domain_config(&fixture.config).unwrap();
    let args = |fixture: &fixture::Fixture| codegraph::init::commands::DoctorArgs {
        config: fixture.config.clone(),
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![fixture.mox.clone()],
        rosetta_files: vec![],
        ddd_files: vec![fixture.ddd.clone()],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: vec![fixture.actor.clone()],
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    };
    assert_eq!(
        codegraph::doctor_child_ops::child_op_diagnostics(&args(&fixture), &config),
        Vec::<String>::new(),
        "a routed contained add is not a gap"
    );
    fs::write(
        &fixture.ddd,
        CONTAINED_DDD.replace(
            "        }\n    }\n}\n",
            "            TimecardItemType dropTimecardItem() => items.remove;\n        }\n    }\n}\n",
        ),
    )
    .unwrap();
    assert_eq!(
        codegraph::doctor_child_ops::child_op_diagnostics(&args(&fixture), &config),
        vec![
            "WARN child operation — child operation `dropTimecardItem` of `TimecardType`: \
             `remove` on the contained collection `items` is not lowered yet (only `add` is); \
             no route is emitted — send the whole collection through the update of \
             `TimecardType`"
                .to_string()
        ]
    );
}
