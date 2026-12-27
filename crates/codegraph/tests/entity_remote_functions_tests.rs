//! Node-free pin for the entity remote-functions data plane (issue #574
//! S2, `entity_remote_functions`).
//!
//! The entity plane carried the #557 disease one plane over: browser-side
//! `#lib/stores/*` doing `apiGet/Post/Put/Delete` (including workflow
//! transitions) backed by `PUBLIC_API_KEY`, which `env.ts` even
//! institutionalized in `defineEnvVars`. S2 replaces it with SvelteKit
//! remote functions — the proven #573 IFML pattern: colocated
//! `data.remote.ts` modules whose `query('unchecked', …)` /
//! `command('unchecked', …)` exports execute on the SvelteKit server and
//! post through the shared `$lib/server/api` helper (issue #574 S1). The
//! `+page.server.ts` loads keep their `items`/`item` contracts (POM/e2e
//! hold) but await the remote queries; page handlers call the commands'
//! `{ ok, … }` contract; the stores and the `PUBLIC_API_KEY` client plane
//! retire.
//!
//! Pins (flag ON):
//!
//! - per-entity `data.remote.ts` — `getList`/`getItem` queries,
//!   `createItem`/`updateItem`/`deleteItem`/`transitionItem` commands,
//!   child-section queries, all through `$lib/server/api`;
//! - loads await the remote queries — no `apiFetch`/`PUBLIC_API_URL` in
//!   the loads, no per-page 401 throw (the `(app)` layout guard owns the
//!   session redirect);
//! - pages call the commands — ZERO `#lib/stores/*` CRUD imports and ZERO
//!   `#lib/api/client.ts` imports in the emitted (app) pages;
//! - the entity store is NOT emitted; `api/client.ts` + `env.ts` lose
//!   `PUBLIC_API_KEY`;
//! - the ui scaffold carries the remote-functions experimental options.
//!
//! Flag off — none of the above; the store/client plane stays
//! byte-identical.
//!
//! ```text
//! cargo test -p codegraph --test entity_remote_functions_tests
//! ```

use std::fs;
use std::path::{Path, PathBuf};

const PORTAL_MOX: &str = r#"package portal

/// Request lifecycle.
enum RequestStatus {
    Draft as "Draft" = 0
    Submitted as "Submitted" = 1
    Approved as "Approved" = 2
}

/// A reviewable request.
class Request {
    /// Request title.
    String title
    /// Lifecycle status.
    RequestStatus status
}

/// A request type that cannot be deleted (issue #634: the list page's
/// remote import gate must follow the delete capability, not the ux flag).
class ReadOnlyRequest {
    /// Request title.
    String title
}
"#;

const DOMAINS_TOML: &str = r#"[defaults]
api_version = "v1"

[domains.portal]
label = "Portal"
schema_dir = "portal"
postgres_schema = "portal"
entities = ["Request", "ReadOnlyRequest"]

[domains.portal.entity_config.Request]
role = "root"

[domains.portal.entity_config.Request.workflow]
status_field = "status"
states = ["Draft", "Submitted", "Approved"]
initial_state = "Draft"
terminal_states = ["Approved"]
generate_action_endpoints = true

[domains.portal.entity_config.Request.workflow.transitions]
Draft = ["Submitted"]
Submitted = ["Approved"]

[domains.portal.entity_config.ReadOnlyRequest]
role = "root"
operations = ["create", "read", "update", "list"]
"#;

struct Fixture {
    root: tempfile::TempDir,
    config: PathBuf,
    mox: PathBuf,
}

fn write_fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::write(root.path().join("portal.mox"), PORTAL_MOX).unwrap();
    Fixture {
        config: root.path().join("domains.toml"),
        mox: root.path().join("portal.mox"),
        root,
    }
}

/// The workspace profiles.toml, with the `entity_remote_functions` flag
/// kept (ON) or stripped (OFF).
fn profiles_path(fixture: &Fixture, with_flag: bool) -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../profiles.toml");
    let content = fs::read_to_string(&workspace).expect("workspace profiles.toml");
    let path = fixture.root.path().join("profiles.toml");
    if with_flag {
        fs::write(&path, content).unwrap();
    } else {
        let stripped = content
            .lines()
            .filter(|line| !line.trim_start().starts_with("entity_remote_functions"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&path, stripped).unwrap();
    }
    path
}

fn run_args<'a>(
    fixture: &'a Fixture,
    profiles: &'a Path,
    output: &'a Path,
) -> codegraph::driver::RunArgs<'a> {
    codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles.to_path_buf()),
            no_post_gen: true,
            ..Default::default()
        },
    }
}

async fn generate(with_flag: bool) -> (Fixture, PathBuf) {
    let fixture = write_fixture();
    let profiles = profiles_path(&fixture, with_flag);
    let output = fixture.root.path().join("generated");
    codegraph::driver::run(run_args(&fixture, &profiles, &output))
        .await
        .expect("pipeline run must succeed");
    (fixture, output.join("ui"))
}

fn read(base: &Path, rel: &str) -> String {
    fs::read_to_string(base.join(rel))
        .unwrap_or_else(|e| panic!("expected {rel} to be emitted: {e}"))
}

fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            walk(&path, found);
        } else {
            found.push(path);
        }
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "a linear scenario: each step needs the state the last one left"
)]
async fn entity_remote_functions_flag_emits_the_server_side_plane() {
    let (_fixture, ui) = generate(true).await;

    // The colocated remote module: queries + commands through the shared
    // server helper — one module per route, carrying only that route's
    // surface.
    let remote = read(&ui, "src/routes/(app)/portal/request/data.remote.ts");
    assert!(
        remote.contains("import { apiFetch } from '$lib/server/api';"),
        "{remote}"
    );
    assert!(remote.contains("query('unchecked'"), "{remote}");
    assert!(remote.contains("command('unchecked'"), "{remote}");
    assert!(remote.contains("export const getList"), "{remote}");
    assert!(
        remote.contains("export const deleteItem"),
        "the ux row-action delete rides a list-route command:\n{remote}"
    );
    assert!(!remote.contains("getItem"), "{remote}");
    assert!(!remote.contains("transitionItem"), "{remote}");

    // The create route's module carries the create command only.
    let create_remote = read(&ui, "src/routes/(app)/portal/request/new/data.remote.ts");
    assert!(
        create_remote.contains("export const createItem"),
        "{create_remote}"
    );
    assert!(
        create_remote.contains("id: (json.data ?? json).id as string"),
        "the create command returns the created id:\n{create_remote}"
    );

    // The edit route's module: getItem + updateItem.
    let edit_remote = read(
        &ui,
        "src/routes/(app)/portal/request/[request_id]/edit/data.remote.ts",
    );
    assert!(
        edit_remote.contains("export const getItem"),
        "{edit_remote}"
    );
    assert!(
        edit_remote.contains("export const updateItem"),
        "{edit_remote}"
    );

    // The workflow transition posts through the DETAIL route's command.
    let detail_remote = read(
        &ui,
        "src/routes/(app)/portal/request/[request_id]/data.remote.ts",
    );
    assert!(
        detail_remote.contains("export const transitionItem"),
        "the workflow transition posts through a command:\n{detail_remote}"
    );
    assert!(
        detail_remote.contains("target_state: args.to"),
        "{detail_remote}"
    );
    assert!(
        detail_remote.contains("/actions/transition"),
        "{detail_remote}"
    );
    assert!(
        detail_remote.contains("item.workflow_state = wfJson.data ?? wfJson;"),
        "the workflow merge rides the detail query:\n{detail_remote}"
    );

    // Issue #574 S4a: the mutating commands single-flight refresh the
    // paired by-id query — the fresh row rides the command response, so
    // the client's invalidate re-run hits the fresh instance cache with
    // no second data fetch.
    assert!(
        detail_remote.contains("void getItem(args.id).refresh();"),
        "the transition single-flight refreshes the item query:\n{detail_remote}"
    );
    let edit_remote_full = read(
        &ui,
        "src/routes/(app)/portal/request/[request_id]/edit/data.remote.ts",
    );
    assert!(
        edit_remote_full.contains("void getItem(args.id).refresh();"),
        "the update single-flight refreshes the item query:\n{edit_remote_full}"
    );

    // Issue #574 S4c (`ui_live_queries`, ON in the shipped default
    // profile): the workflow state rides a query.live stream — a 5s poll
    // of the /workflow read with the load payload as the SSR fallback.
    assert!(
        detail_remote.contains(
            "export const getWorkflowLive = query.live('unchecked', async function* (id: string) {"
        ),
        "the live workflow stream rides the detail module:\n{detail_remote}"
    );
    assert!(
        detail_remote.contains("setTimeout(resolve, 5000)"),
        "{detail_remote}"
    );
    let detail_page = read(
        &ui,
        "src/routes/(app)/portal/request/[request_id]/+page.svelte",
    );
    assert!(
        detail_page.contains("const wfLive = browser ? getWorkflowLive(item.id) : null;"),
        "the page consumes the live instance browser-side with the load fallback:\n{detail_page}"
    );
    assert!(
        detail_page.contains("state={workflowState}"),
        "{detail_page}"
    );

    // The list load awaits the remote query — no apiFetch, no per-page
    // auth throw (the (app) layout guard owns the session redirect).
    let list_load = read(&ui, "src/routes/(app)/portal/request/+page.server.ts");
    assert!(
        list_load.contains("await getList("),
        "the load awaits the remote query:\n{list_load}"
    );
    assert!(!list_load.contains("apiFetch"), "{list_load}");
    assert!(!list_load.contains("PUBLIC_API_URL"), "{list_load}");
    assert!(!list_load.contains("Not authenticated"), "{list_load}");
    assert!(
        !list_load.contains("Bearer ${apiKey}"),
        "no explicit session header: the helper's session leg covers it:\n{list_load}"
    );

    // The detail load awaits getItem; the edit load reuses it too.
    let detail_load = read(
        &ui,
        "src/routes/(app)/portal/request/[request_id]/+page.server.ts",
    );
    assert!(detail_load.contains("await getItem("), "{detail_load}");
    assert!(!detail_load.contains("apiFetch"), "{detail_load}");
    let edit_load = read(
        &ui,
        "src/routes/(app)/portal/request/[request_id]/edit/+page.server.ts",
    );
    assert!(edit_load.contains("await getItem("), "{edit_load}");

    // Pages call the commands; no store imports, no api-client imports.
    let form_page = read(&ui, "src/routes/(app)/portal/request/new/+page.svelte");
    assert!(form_page.contains("await createItem("), "{form_page}");
    assert!(
        form_page.contains("result.ok"),
        "the command's {{ok}} contract drives the error UX:\n{form_page}"
    );
    assert!(
        !form_page.contains("#lib/stores/"),
        "the store plane is retired:\n{form_page}"
    );
    assert!(!form_page.contains("#lib/api/client.ts"), "{form_page}");

    let edit_page = read(
        &ui,
        "src/routes/(app)/portal/request/[request_id]/edit/+page.svelte",
    );
    assert!(edit_page.contains("await updateItem("), "{edit_page}");
    assert!(!edit_page.contains("#lib/stores/"), "{edit_page}");

    let detail_page = read(
        &ui,
        "src/routes/(app)/portal/request/[request_id]/+page.svelte",
    );
    assert!(
        detail_page.contains("await transitionItem("),
        "{detail_page}"
    );
    assert!(detail_page.contains("await deleteItem("), "{detail_page}");
    assert!(
        !detail_page.contains("#lib/stores/portal_request"),
        "{detail_page}"
    );
    assert!(!detail_page.contains("#lib/api/client.ts"), "{detail_page}");

    // Every (app) page is free of the retired browser planes.
    let mut files = Vec::new();
    walk(&ui.join("src").join("routes").join("(app)"), &mut files);
    let stray: Vec<String> = files
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "svelte"))
        .filter_map(|p| {
            let content = fs::read_to_string(p).unwrap_or_default();
            let path = p.to_string_lossy().into_owned();
            if content.contains("#lib/api/client.ts")
                || content.contains("'#lib/stores/portal_request'")
            {
                Some(path)
            } else {
                None
            }
        })
        .collect();
    assert!(
        stray.is_empty(),
        "(app) pages must not touch the retired client planes: {stray:?}"
    );

    // The entity store is NOT emitted.
    assert!(
        !ui.join("src/lib/stores/portal_request.ts").exists(),
        "the entity store retires under the flag"
    );

    // The webhook settings pages migrate to the load/command plane —
    // including the rotate-secret command.
    let wh_list = read(&ui, "src/routes/(app)/settings/webhooks/+page.server.ts");
    assert!(wh_list.contains("await getEndpoints("), "{wh_list}");
    let wh_list_remote = read(&ui, "src/routes/(app)/settings/webhooks/data.remote.ts");
    assert!(
        wh_list_remote.contains("export const deleteEndpoint"),
        "{wh_list_remote}"
    );
    let wh_detail_load = read(
        &ui,
        "src/routes/(app)/settings/webhooks/[id]/+page.server.ts",
    );
    assert!(
        wh_detail_load.contains("await getEndpointData("),
        "{wh_detail_load}"
    );
    let wh_detail_remote = read(
        &ui,
        "src/routes/(app)/settings/webhooks/[id]/data.remote.ts",
    );
    assert!(
        wh_detail_remote.contains("export const rotateSecret"),
        "{wh_detail_remote}"
    );
    assert!(
        wh_detail_remote.contains("rotate-secret"),
        "{wh_detail_remote}"
    );
    assert!(
        wh_detail_remote.contains("export const deleteSubscription"),
        "{wh_detail_remote}"
    );
    // Issue #574 S4a: the webhook settings commands single-flight refresh
    // the endpoint-data query; #574 S4c: the delivery log rides a
    // query.live stream with the load payload as the SSR fallback.
    assert!(
        wh_detail_remote.contains("void getEndpointData(id).refresh();"),
        "{wh_detail_remote}"
    );
    assert!(
        wh_detail_remote.contains("void getEndpointData(endpointId).refresh();"),
        "the subscription delete keys the endpoint instance by its own id:\n{wh_detail_remote}"
    );
    assert!(
        wh_detail_remote
            .contains("export const getDeliveriesLive = query.live('unchecked', async function* (id: string) {"),
        "{wh_detail_remote}"
    );
    let wh_form = read(&ui, "src/routes/(app)/settings/webhooks/new/+page.svelte");
    assert!(wh_form.contains("await createEndpoint("), "{wh_form}");
    assert!(!wh_form.contains("#lib/api/client.ts"), "{wh_form}");
    let wh_detail_page = read(&ui, "src/routes/(app)/settings/webhooks/[id]/+page.svelte");
    assert!(
        wh_detail_page.contains("await rotateSecret("),
        "{wh_detail_page}"
    );
    assert!(
        !wh_detail_page.contains("#lib/api/client.ts"),
        "{wh_detail_page}"
    );
    assert!(
        wh_detail_page
            .contains("const deliveriesLive = browser ? getDeliveriesLive(endpoint.id) : null;"),
        "the delivery log consumes the live instance browser-side:\n{wh_detail_page}"
    );
    assert!(
        wh_detail_page.contains("deliveriesLive?.current ?? data.deliveries"),
        "{wh_detail_page}"
    );

    // The client key retires from api_client.ts + env.ts.
    let api_client = read(&ui, "src/lib/api/client.ts");
    assert!(
        !api_client.contains("PUBLIC_API_KEY"),
        "the browser key must be gone from the client:\n{api_client}"
    );
    let env_ts = read(&ui, "src/env.ts");
    assert!(
        !env_ts.contains("PUBLIC_API_KEY"),
        "the browser key must be gone from defineEnvVars:\n{env_ts}"
    );

    // The scaffold opts into the remote-functions toolchain.
    let vite = read(&ui, "vite.config.ts");
    assert!(vite.contains("remoteFunctions: true"), "{vite}");
    assert!(vite.contains("async: true"), "{vite}");

    // The entity e2e lane (issue #575): the emitted config's project table
    // must match the auth suite (the file sits at the e2e/ ROOT, which the
    // `e2e` project's negative lookahead excludes), and the auth suite's
    // probe must be a REAL route — axum layers run only for matched
    // requests, so the old synthetic __auth_probe__ path 404'd under the
    // fallback without the middleware ever seeing it. The lane's
    // `entity_specs_run_green` gate holds the full coverage invariant.
    let pw_config = read(&ui, "playwright.config.ts");
    assert!(
        pw_config.contains("name: 'auth',"),
        "the config must carry the auth project:\n{pw_config}"
    );
    assert!(
        pw_config.contains("testMatch: /e2e\\/auth\\.test\\.ts/"),
        "the auth project must match the e2e-rooted auth suite:\n{pw_config}"
    );
    let auth_test = read(&ui, "tests/e2e/auth.test.ts");
    assert!(
        !auth_test.contains("__auth_probe__"),
        "the probe must be a real route (axum layers skip unmatched paths):\n{auth_test}"
    );
    assert!(
        auth_test.contains("${API_BASE}/api/v1/"),
        "the probe targets the first entity collection under /api/v1:\n{auth_test}"
    );
}

#[tokio::test]
async fn entity_remote_functions_off_keeps_the_client_plane() {
    let (_fixture, ui) = generate(false).await;

    // No remote surface under (app).
    let mut files = Vec::new();
    walk(&ui.join("src").join("routes").join("(app)"), &mut files);
    let stray: Vec<&PathBuf> = files
        .iter()
        .filter(|p| {
            p.file_name().is_some_and(|n| n == "data.remote.ts")
                || p.file_name().is_some_and(|n| n == "+page.server.ts") && {
                    let c = fs::read_to_string(p).unwrap_or_default();
                    c.contains("data.remote") || c.contains("await getList(")
                }
        })
        .collect();
    assert!(
        stray.is_empty(),
        "flag off must emit no remote surface: {stray:?}"
    );

    // The store stays with its CRUD surface.
    let store = read(&ui, "src/lib/stores/portal_request.ts");
    assert!(
        store.contains("export async function createRequest"),
        "{store}"
    );
    assert!(
        store.contains("export async function transitionRequest"),
        "{store}"
    );
    assert!(store.contains("#lib/api/client.ts"), "{store}");

    // The loads keep the S1 server-fetch shape.
    let list_load = read(&ui, "src/routes/(app)/portal/request/+page.server.ts");
    assert!(list_load.contains("apiFetch"), "{list_load}");
    assert!(
        list_load.contains("throw error(401, 'Not authenticated')"),
        "{list_load}"
    );

    // The pages keep the store imports.
    let form_page = read(&ui, "src/routes/(app)/portal/request/new/+page.svelte");
    assert!(
        form_page.contains("#lib/stores/portal_request"),
        "{form_page}"
    );

    // The client key stays (flag-off byte-identity).
    let api_client = read(&ui, "src/lib/api/client.ts");
    assert!(api_client.contains("PUBLIC_API_KEY"), "{api_client}");
    let env_ts = read(&ui, "src/env.ts");
    assert!(env_ts.contains("PUBLIC_API_KEY"), "{env_ts}");

    // The webhook settings plane keeps the browser apiGet surface and
    // gains no remote modules.
    let wh_page = read(&ui, "src/routes/(app)/settings/webhooks/+page.svelte");
    assert!(wh_page.contains("#lib/api/client.ts"), "{wh_page}");
    assert!(
        !ui.join("src/routes/(app)/settings/webhooks/data.remote.ts")
            .exists(),
        "flag off emits no webhook remote module"
    );
    assert!(
        !ui.join("src/routes/(app)/settings/webhooks/+page.server.ts")
            .exists(),
        "flag off emits no webhook settings load"
    );

    // No experimental options in the scaffold.
    let vite = read(&ui, "vite.config.ts");
    assert!(!vite.contains("remoteFunctions"), "{vite}");
}

// ── Structural parity pins (issue #634) ─────────────────────────────────────
//
// The #634 class: a page imports a `./data.remote` export the colocated
// module never emits (Rollup hard-fails), and a command body refreshes a
// query the module does not export. String pins on individual templates
// missed both — these diff the EMITTED tree instead, so a new gate or a
// changed capability rule is caught structurally.

/// Named imports of `specifier` in `source` (brace group, multi-line safe).
fn named_imports(source: &str, specifier: &str) -> Vec<String> {
    let mut names = Vec::new();
    for (idx, _) in source.match_indices(specifier) {
        let head = &source[..idx];
        let Some(import_at) = head.rfind("import ") else {
            continue;
        };
        let segment = &source[import_at..idx];
        let (Some(open), Some(close)) = (segment.find('{'), segment.rfind('}')) else {
            continue;
        };
        if close < open {
            continue;
        }
        for raw in segment[open + 1..close].split(',') {
            let name = raw.trim().trim_start_matches("type ").trim();
            if !name.is_empty() {
                names.push(name.to_string());
            }
        }
    }
    names
}

/// Named exports of a remote module (`export const X` / `export function X`
/// / `export { A, B }`).
fn module_exports(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in source.lines() {
        let line = line.trim_start();
        if let Some(rest) = line
            .strip_prefix("export const ")
            .or_else(|| line.strip_prefix("export async function "))
            .or_else(|| line.strip_prefix("export function "))
        {
            let ident: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !ident.is_empty() {
                names.push(ident);
            }
        } else if let Some(rest) = line.strip_prefix("export {") {
            let body = rest.split('}').next().unwrap_or("");
            for raw in body.split(',') {
                let name = raw.trim();
                if !name.is_empty() {
                    names.push(name.to_string());
                }
            }
        }
    }
    names
}

/// The callees a module refreshes: `getX(args).refresh()` → `getX`.
fn refresh_targets(source: &str) -> Vec<String> {
    const NEEDLE: &str = ".refresh()";
    let mut targets = Vec::new();
    for (idx, _) in source.match_indices(NEEDLE) {
        let head = &source[..idx];
        let Some(open) = head.rfind('(') else {
            continue;
        };
        let callee: String = head[..open]
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if !callee.is_empty() {
            targets.push(callee);
        }
    }
    targets
}

fn collect_files(dir: &Path, suffix: &str, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            collect_files(&path, suffix, found);
        } else if path.to_string_lossy().ends_with(suffix) {
            found.push(path);
        }
    }
}

#[tokio::test]
async fn every_remote_import_and_refresh_target_resolves_against_its_module() {
    let (_fixture, ui) = generate(true).await;
    let routes = ui.join("src/routes");

    let mut pages = Vec::new();
    collect_files(&routes, ".svelte", &mut pages);
    collect_files(&routes, "+page.server.ts", &mut pages);
    assert!(
        !pages.is_empty(),
        "no emitted pages under {}",
        routes.display()
    );

    let mut failures: Vec<String> = Vec::new();
    let mut checked = 0usize;
    for page in &pages {
        let source = fs::read_to_string(page).unwrap_or_default();
        let imports = named_imports(&source, "'./data.remote'");
        if imports.is_empty() {
            continue;
        }
        let module = page.parent().expect("page parent").join("data.remote.ts");
        assert!(
            module.exists(),
            "{} imports './data.remote' but the module was never emitted",
            page.display()
        );
        let exports = module_exports(&fs::read_to_string(&module).unwrap_or_default());
        for name in imports {
            checked += 1;
            if !exports.iter().any(|e| e == &name) {
                failures.push(format!(
                    "{} imports `{name}` — not exported by {} (exports: {exports:?})",
                    page.strip_prefix(&ui).unwrap_or(page).display(),
                    module.strip_prefix(&ui).unwrap_or(&module).display()
                ));
            }
        }
    }
    assert!(
        checked > 0,
        "no './data.remote' imports found — pin is inert"
    );
    assert!(
        failures.is_empty(),
        "page imports a remote export the module never emits (Rollup failure):\n{}",
        failures.join("\n")
    );

    // Command bodies may only refresh queries the module itself exports.
    let mut modules = Vec::new();
    collect_files(&routes, "data.remote.ts", &mut modules);
    assert!(!modules.is_empty(), "no data.remote.ts modules emitted");
    let mut refresh_failures = Vec::new();
    let mut refreshes = 0usize;
    for module in &modules {
        let source = fs::read_to_string(module).unwrap_or_default();
        let exports = module_exports(&source);
        for target in refresh_targets(&source) {
            refreshes += 1;
            if !exports.iter().any(|e| e == &target) {
                refresh_failures.push(format!(
                    "{} refreshes `{target}` — not exported by the module (exports: {exports:?})",
                    module.strip_prefix(&ui).unwrap_or(module).display()
                ));
            }
        }
    }
    assert!(
        refreshes > 0,
        "no single-flight refreshes found — pin is inert"
    );
    assert!(
        refresh_failures.is_empty(),
        "a command refreshes a query its module never emits (runtime \
         ReferenceError / TS2339):\n{}",
        refresh_failures.join("\n")
    );
}

#[tokio::test]
async fn remote_fail_legs_read_the_error_message_not_the_object() {
    let (_fixture, ui) = generate(true).await;
    let mut modules = Vec::new();
    collect_files(&ui.join("src/routes"), "data.remote.ts", &mut modules);
    assert!(!modules.is_empty(), "no data.remote.ts modules emitted");
    let mut offenders = Vec::new();
    for module in &modules {
        let source = fs::read_to_string(module).unwrap_or_default();
        for (n, line) in source.lines().enumerate() {
            // `body?.error ?? …` renders `[object Object]` in a toast: the
            // API body is `{ error: { code, message, details? } }`.
            if (line.contains("body?.error ??")
                || line.contains("res?.error ??")
                || line.contains("json?.error ??"))
                && !line.contains("error?.message")
            {
                offenders.push(format!(
                    "{}:{}: {}",
                    module.strip_prefix(&ui).unwrap_or(module).display(),
                    n + 1,
                    line.trim()
                ));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "fail legs read the error OBJECT (renders `[object Object]`):\n{}",
        offenders.join("\n")
    );
}

#[tokio::test]
async fn generated_pages_declare_the_props_they_read() {
    let (_fixture, ui) = generate(true).await;
    // The webhook form is emitted to BOTH `new/` and `[id]/edit/`; the edit
    // route has a load, the new route does not — the prop must be declared
    // in both (issue #634: it was read with no `$props()` at all, a runtime
    // ReferenceError).
    for rel in [
        "src/routes/(app)/settings/webhooks/new/+page.svelte",
        "src/routes/(app)/settings/webhooks/[id]/edit/+page.svelte",
    ] {
        let page = read(&ui, rel);
        assert!(
            page.contains("$props()"),
            "{rel} reads `data` without declaring it via $props():\n{page}"
        );
        assert!(page.contains("data"), "{rel} lost its load prop:\n{page}");
    }
}

#[tokio::test]
async fn generated_forms_do_not_depend_on_the_consumer_owned_form_registration() {
    let (_fixture, ui) = generate(true).await;
    // Issue #634 class 6: `lib/forms/form.ts` is emitted IF-ABSENT (a
    // consumer extension point), so a tree scaffolding before #601 keeps a
    // creator without `ResetButton` — `<form.ResetButton>` would be an
    // undefined component. The generated form owns the reset affordance
    // inline instead; the registration stays available for consumers.
    let form = read(&ui, "src/lib/components/forms/RequestForm.svelte");
    assert!(
        !form.contains("form.ResetButton"),
        "the generated form must not depend on the consumer-owned creator's \
         registration:\n{form}"
    );
    assert!(
        form.contains("-reset-btn\""),
        "the reset affordance keeps its testid:\n{form}"
    );
    assert!(
        form.contains("form.reset()"),
        "the reset affordance resets the generated form instance:\n{form}"
    );
}

/// Both data planes render one webhook template: each keeps its own data
/// calls, and a failed delete is shown on the page.
#[tokio::test(flavor = "multi_thread")]
async fn webhook_pages_report_failures_in_both_planes() {
    for with_flag in [true, false] {
        let (_fixture, out) = generate(with_flag).await;
        let dir = out.join("src/routes/(app)/settings/webhooks");
        let list = read(&dir, "+page.svelte");
        assert!(
            list.contains("'Failed to delete endpoint'") && list.contains("{#if error}"),
            "{list}"
        );
        let form = read(&dir, "new/+page.svelte");
        assert!(form.contains("interface WebhookEndpoint {"), "{form}");
        let detail = read(&dir, "[id]/+page.svelte");
        for page in [&list, &form, &detail] {
            assert_eq!(page.contains("'./data.remote'"), with_flag, "{page}");
            assert_eq!(page.contains("#lib/api/client.ts"), !with_flag, "{page}");
        }
    }
}
