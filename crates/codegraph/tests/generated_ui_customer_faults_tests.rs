//! Node-free pins for the three generated-UI faults of issue #1102.
//!
//! 1. A Supabase session longer than 3180 characters is stored by
//!    `@supabase/ssr` as numbered cookie chunks. The server hook must join
//!    them, and the e2e global setup must write them the same way, so a
//!    generated test exercises the split shape.
//! 2. A create form must render and send only the fields its request DTO
//!    accepts. An inverse list (`refers T[] x opposite y`) is no DTO field,
//!    so the form must leave it out — with the hand-rolled form and with the
//!    TanStack one.
//! 3. Tailwind must be wired: the vite plugin loads, a root layout imports
//!    `app.css`, and `app.css` names the linked UI packages as sources.
//!
//! ```text
//! cargo test -p codegraph --test generated_ui_customer_faults_tests
//! ```

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use codegraph::init::commands::{InitArgs, cmd_init};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("codegraph crate lives at <repo>/crates/codegraph")
        .to_path_buf()
}

fn init_args(dir: &Path) -> InitArgs {
    InitArgs {
        name: Some("demo-app".to_string()),
        output_dir: dir.to_path_buf(),
        domains: vec!["common".to_string()],
        database_target: "postgres".to_string(),
        persistence_provider: "sea_orm".to_string(),
        deployment_topology: "monolith".to_string(),
        grpc: false,
        ifml: false,
        ops: true,
        rosetta: false,
        rev: Some("abc123".to_string()),
        codegraph_path: Some(repo_root()),
        force: false,
        template_dirs: vec![],
    }
}

/// Scaffold the init project, give the list an inverse list over its items
/// (`refers CommonTodoItemType[] items opposite commonTodoList`, the
/// `Person.workers` shape), set the `entity_form` flag, and generate.
async fn generate(dir: &tempfile::TempDir, entity_form: bool) -> PathBuf {
    let dir = dir.path();
    cmd_init(&init_args(dir)).unwrap();
    let project = dir.join("demo-app");

    let profiles_path = project.join("profiles.toml");
    let profiles = fs::read_to_string(&profiles_path).unwrap();
    assert!(profiles.contains("entity_form = true"), "{profiles}");
    if !entity_form {
        fs::write(
            &profiles_path,
            profiles.replace("entity_form = true", "entity_form = false"),
        )
        .unwrap();
    }

    let model_path = project.join("model/common.mox");
    let model = fs::read_to_string(&model_path).unwrap();
    let edited = model
        .replace(
            "    refers CommonTodoListType todoList\n}",
            "    refers CommonTodoListType[0..1] commonTodoList opposite items\n}",
        )
        .replace(
            "    /// Optional longer description.\n    String [0..1] description\n}",
            "    /// Optional longer description.\n    String [0..1] description\n\n    /// The items on this list (the inverse of `commonTodoList`).\n    refers CommonTodoItemType[] items opposite commonTodoList\n}",
        );
    assert_ne!(model, edited, "starter model shape drifted:\n{model}");
    fs::write(&model_path, edited).unwrap();

    let output = project.join("generated");
    let mox_files = vec![model_path];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &project.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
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
    .expect("pipeline run must succeed");
    output
}

fn find_file(root: &Path, name: &str, contains: &str) -> PathBuf {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "node_modules") {
                    continue;
                }
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n == name)
                && fs::read_to_string(&path).is_ok_and(|s| s.contains(contains))
            {
                return path;
            }
        }
    }
    panic!("no {name} containing `{contains}` under {}", root.display());
}

/// The `pub <field>:` names of one Rust struct.
fn struct_fields(src: &str, name: &str) -> BTreeSet<String> {
    let start = src
        .find(&format!("pub struct {name} {{"))
        .unwrap_or_else(|| panic!("struct {name} not found:\n{src}"));
    let body = &src[start..];
    let body = &body[..body.find("\n}").expect("struct end")];
    body.lines()
        .filter_map(|l| l.trim().strip_prefix("pub "))
        .filter_map(|l| l.split(':').next())
        .map(|n| n.trim_start_matches("r#").to_string())
        .filter(|n| !n.starts_with("struct"))
        .collect()
}

/// Every key the form's submit can put on the wire.
fn hand_rolled_form_keys(form: &str) -> BTreeSet<String> {
    form.match_indices("data['")
        .map(|(i, _)| {
            let rest = &form[i + 6..];
            rest[..rest.find('\'').expect("closing quote")].to_string()
        })
        .collect()
}

async fn assert_form_matches_requests(entity_form: bool) {
    let dir = tempfile::tempdir().unwrap();
    let out = generate(&dir, entity_form).await;

    let create_rs = fs::read_to_string(find_file(
        &out,
        "dto_create.rs",
        "pub struct CreateCommonTodoListRequest",
    ))
    .unwrap();
    let create = struct_fields(&create_rs, "CreateCommonTodoListRequest");
    assert!(
        !create.contains("items"),
        "the inverse list is no create field: {create:?}"
    );

    let form =
        fs::read_to_string(find_file(&out.join("ui"), "CommonTodoListForm.svelte", "")).unwrap();
    assert!(
        !form.contains("'items'")
            && !form.contains("\"items\"")
            && !form.contains("name=\"items\""),
        "the form must neither render nor send the inverse list:\n{form}"
    );
    if !entity_form {
        let keys = hand_rolled_form_keys(&form);
        assert!(!keys.is_empty(), "no submitted keys found:\n{form}");
        let extra: Vec<_> = keys.difference(&create).collect();
        assert!(
            extra.is_empty(),
            "the form sends keys the create request refuses: {extra:?} (request: {create:?})"
        );
    }

    // The TypeScript entity types follow the same rule.
    let types =
        fs::read_to_string(find_file(&out.join("ui"), "types.ts", "CommonTodoList")).unwrap();
    let mut seen = 0;
    for (start, _) in types.match_indices("export interface ") {
        let block = &types[start..];
        let block = &block[..block.find("\n}").unwrap_or(block.len())];
        let name = block["export interface ".len()..]
            .split(|c: char| !c.is_alphanumeric())
            .next()
            .unwrap_or_default();
        if !name.contains("CommonTodoList") {
            continue;
        }
        seen += 1;
        assert!(
            !block.lines().any(|l| l.trim_start().starts_with("items")),
            "the TS type {name} still carries the inverse list:\n{block}"
        );
    }
    assert!(
        seen > 0,
        "no CommonTodoList interface in types.ts:\n{types}"
    );
}

#[tokio::test]
async fn hand_rolled_form_sends_only_request_fields() {
    assert_form_matches_requests(false).await;
}

#[tokio::test]
async fn tanstack_form_sends_only_request_fields() {
    assert_form_matches_requests(true).await;
}

#[tokio::test]
async fn split_session_and_tailwind_are_wired() {
    let dir = tempfile::tempdir().unwrap();
    let ui = generate(&dir, true).await.join("ui");
    let read = |rel: &str| {
        fs::read_to_string(ui.join(rel)).unwrap_or_else(|e| panic!("{rel} must be emitted: {e}"))
    };

    // 1. The hook joins numbered chunks; the setup writes them.
    let hook = read("src/hooks.server.ts");
    assert!(hook.contains("readSessionCookie"), "{hook}");
    assert!(hook.contains("`${SB_AUTH_COOKIE}.${i}`"), "{hook}");
    assert!(
        hook.contains("readSessionCookie((name) => event.cookies.get(name))"),
        "{hook}"
    );
    let setup = read("tests/e2e/auth/global-setup.ts");
    assert!(
        setup.contains("const SESSION_CHUNK_SIZE = 3180;"),
        "{setup}"
    );
    assert!(
        setup.contains("sessionCookieChunks(cookieName, encoded)"),
        "{setup}"
    );
    assert!(setup.contains("LARGE_SESSION_METADATA,"), "{setup}");
    let spec = read("tests/e2e/session/split-session.test.ts");
    assert!(spec.contains("const PROBE_ROUTE = '/common/"), "{spec}");
    assert!(spec.contains("ownerPage.goto(PROBE_ROUTE)"), "{spec}");
    // The spec is matched by a playwright project (the `e2e` one).
    let config = read("playwright.config.ts");
    assert!(
        config.contains(
            r"testMatch: /e2e\/(?!auth|fixtures|security|journey|webhooks)[\w-]+\/.+\.test\.ts/"
        ),
        "{config}"
    );

    // 3. Tailwind: plugin, root layout, linked-package sources.
    let vite = read("vite.config.ts");
    assert!(
        vite.contains("import tailwindcss from '@tailwindcss/vite';"),
        "{vite}"
    );
    assert!(vite.contains("tailwindcss(),"), "{vite}");
    let layout = read("src/routes/+layout.svelte");
    assert!(layout.contains("import '../app.css';"), "{layout}");
    let css = read("src/app.css");
    assert!(css.contains("@import \"tailwindcss\";"), "{css}");
    assert!(
        css.contains("@source \"../node_modules/@demo-app/ui\";"),
        "{css}"
    );
}
