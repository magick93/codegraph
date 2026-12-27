//! Issue #1113 ask 3: the generated UI does not offer an action its guard
//! would refuse.
//!
//! An op-level `when` over the bound record's own fields is lowered to
//! TypeScript and wraps the action button, so the button renders only while
//! the guard holds. A guard the page cannot decide from the record (an
//! injected repository) leaves the button to the server. The action spec's
//! 403 leg asserts the button is gone and proves the server still refuses
//! with a direct POST.
//!
//! A caller guard (`[service_ops] forbid_self` over a field of the record)
//! hides the action from the record's subject through `$lib/caller`, and a
//! form component's action buttons carry the same guards as a details
//! component's (issue #1113 follow-up).
//!
//! ```text
//! cargo test -p codegraph --test action_guard_ui_tests
//! ```

use std::fs;
use std::path::{Path, PathBuf};

const MOX: &str = r#"package claims

enum FilingStatus {
    Draft = 0
    Requested = 1
}

class FilingType {
    String period
    FilingStatus filingStatus
    String reviewerUserId
}
"#;

const DDD: &str = r#"import "claims.mox";

application Claims {
    module claims {
        entity FilingType scaffold repository FilingRepository {
            findById;
            findAll;
            save;
            delete;
        }
        machine filingStatus: FilingStatus {
            initial Draft;
            Draft -> Requested via Request;
            terminal Requested;
        }
        service ClaimsService {
            inject FilingRepository;
            requestFiling => FilingRepository.save transition Request when (filingStatus == Draft);
            reviewFiling => FilingRepository.findById;
        }
    }
}
"#;

/// The detail view names the class without its `Type` suffix, as a flow may.
const IFML: &str = r#"domain "claims" { schema "claims"; }

view "FilingDetail" {
    params { id: Uuid };
    label "Filing detail";

    component "filing" {
        type: detail;
        data: Filing;
        fields: [period, filingStatus];

        on request -> action("RequestFiling");
        on review -> action("ReviewFiling");
    }
}

view "FilingEdit" {
    params { id: Uuid };
    label "Edit filing";

    component "editor" {
        type: form;
        data: FilingType;
        field period -> input text {
            required: true;
        }

        on request -> action("RequestFiling");
        on review -> action("ReviewFiling");
    }
}

action "RequestFiling" {
    target: FilingType;
}

action "ReviewFiling" {
    target: FilingType;
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]
api_version = "v1"

[domains.claims]
label = "Claims"
schema_dir = "claims"
postgres_schema = "claims"

[service_ops."ClaimsService.reviewFiling"]
forbid_self = "reviewerUserId"
unless_roles = ["owner"]
"#;

async fn generate(root: &Path) -> PathBuf {
    let config = root.join("domains.toml");
    let mox = root.join("claims.mox");
    let ddd = root.join("claims.ddd");
    let ifml = root.join("app.ifml");
    fs::write(&config, DOMAINS_TOML).unwrap();
    fs::write(&mox, MOX).unwrap();
    fs::write(&ddd, DDD).unwrap();
    fs::write(&ifml, IFML).unwrap();
    let output = root.join("out");
    let frameworks = vec!["svelte".to_string()];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&mox),
            ddd_files: std::slice::from_ref(&ddd),
            ifml_files: std::slice::from_ref(&ifml),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs {
            ifml_framework: &frameworks,
            ..Default::default()
        },
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(PathBuf::from("definitely-absent-profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation succeeds");
    output
}

fn read(base: &Path, rel: &str) -> String {
    fs::read_to_string(base.join(rel))
        .unwrap_or_else(|e| panic!("expected {rel} to be emitted: {e}"))
}

#[tokio::test]
async fn a_guarded_action_renders_only_while_its_guard_holds() {
    let root = tempfile::tempdir().unwrap();
    let out = generate(root.path()).await;
    let page = read(&out, "svelte/src/routes/filingdetail/+page.svelte");
    let button = page
        .lines()
        .find(|line| line.contains("data-testid=\"filing-action-request-filing\""))
        .unwrap_or_else(|| panic!("the action control renders:\n{page}"));
    assert!(
        button.starts_with("{#if (data.item?.filing_status === \"Draft\")}")
            && button.ends_with("{/if}"),
        "the button sits inside the record's guard:\n{button}"
    );

    // The handler keeps the server-side gate: the UI is a convenience.
    let handler = read(&out, "src/api/claims/filing_handler.rs");
    assert!(
        handler.contains("`when` condition not met (filingStatus == Draft)"),
        "the server still refuses:\n{handler}"
    );
}

#[tokio::test]
async fn the_action_specs_403_leg_asserts_the_hidden_button_and_the_servers_refusal() {
    let root = tempfile::tempdir().unwrap();
    let out = generate(root.path()).await;
    let spec = read(&out, "svelte/tests/ifml/filing-detail.action.spec.ts");
    assert!(
        spec.contains("action request_filing on filing: 200 then 403"),
        "the guarded transition plans 200 then 403:\n{spec}"
    );
    assert!(
        spec.contains("await expect(ui.filingActionRequestFiling()).toHaveCount(0);")
            && spec.contains("/actions/request_filing`), { data: {} });")
            && spec.contains("toBe(403);"),
        "the refused leg proves the hidden button and the 403:\n{spec}"
    );
}

#[tokio::test]
async fn a_caller_guard_hides_the_action_from_the_records_subject() {
    let root = tempfile::tempdir().unwrap();
    let out = generate(root.path()).await;
    let page = read(&out, "svelte/src/routes/filingdetail/+page.svelte");
    assert!(
        page.contains("import { callerMayAct } from '$lib/caller';"),
        "the page imports the caller helper:\n{page}"
    );
    let button = page
        .lines()
        .find(|line| line.contains("data-testid=\"filing-action-review-filing\""))
        .unwrap_or_else(|| panic!("the action control renders:\n{page}"));
    assert!(
        button.starts_with("{#if callerMayAct(data.item?.reviewer_user_id, [\"owner\"])}"),
        "the button sits inside the caller guard:\n{button}"
    );
    let helper = read(&out, "svelte/src/lib/caller.ts");
    assert!(
        helper.contains("export function callerMayAct(subject: unknown, exemptRoles: readonly string[]): boolean {"),
        "{helper}"
    );
    // The server keeps the rule.
    let handler = read(&out, "src/api/claims/filing_handler.rs");
    assert!(
        handler.contains("cannot act on a record about themselves"),
        "the handler still refuses:\n{handler}"
    );
}

#[tokio::test]
async fn a_form_components_actions_carry_their_guards() {
    let root = tempfile::tempdir().unwrap();
    let out = generate(root.path()).await;
    let page = read(&out, "svelte/src/routes/filingedit/+page.svelte");
    let line = |testid: &str| {
        page.lines()
            .find(|line| line.contains(&format!("data-testid=\"{testid}\"")))
            .unwrap_or_else(|| panic!("{testid} renders:\n{page}"))
            .to_string()
    };
    let request = line("editor-action-request-filing");
    assert!(
        request.starts_with("{#if data.formData && (data.formData?.filing_status === \"Draft\")}"),
        "the form's action is gated on its loaded record and guard:\n{request}"
    );
    let review = line("editor-action-review-filing");
    assert!(
        review.starts_with(
            "{#if data.formData && callerMayAct(data.formData?.reviewer_user_id, [\"owner\"])}"
        ),
        "{review}"
    );
}

#[tokio::test]
async fn a_model_without_caller_guards_emits_no_caller_helper() {
    let root = tempfile::tempdir().unwrap();
    let out = generate(root.path()).await;
    let page = read(&out, "svelte/src/routes/filingdetail/+page.svelte");
    let request = page
        .lines()
        .find(|line| line.contains("data-testid=\"filing-action-request-filing\""))
        .unwrap();
    assert!(!request.contains("callerMayAct"), "{request}");
}
