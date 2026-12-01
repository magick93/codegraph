//! Type-check gate for template-owned TypeScript (issue #900).
//!
//! Two template-owned type errors made every consumer's generated UI fail
//! `svelte-check`: the IFML money formatter options widened `style` to
//! `string` (`Intl.NumberFormat` rejects it), and the entity POM's
//! `field(name: string)` passed a `string` into the typed `testids` helper
//! whose parameter is the entity's field-name union. String pins cannot see
//! either class — only the compiler can — so this gate compiles the REAL
//! emitted POM tree (`testid_module` on, the shape that carries the typed
//! helper) plus the IFML page template's money declaration with `tsc
//! --noEmit --strict`, asserting zero errors.
//!
//! Ignored by default: it needs node + npm (installs `typescript` and
//! `@playwright/test` into a scratch dir).
//!
//! ```text
//! cargo test -p codegraph --test ui_typecheck_gate -- --ignored --nocapture
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MOX: &str = r#"package hr

enum PersonStatus {
    Active as "Active" = 0
    Inactive as "Inactive" = 1
}

class PersonType {
    String fullName
    String email
    int age
    PersonStatus status
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]
api_version = "v1"

[domains.hr]
label = "HR"
schema_dir = "hr"
postgres_schema = "hr"
"#;

const PROFILES_TOML: &str = r#"
[profiles.default.meta]
name = "typecheck-gate"
version = "0.1.0"
description = ""

[profiles.default.features]
testid_module = true

[profiles.default.api]
generators = ["ddl"]

[profiles.default.ui]
generators = ["ui_e2e_test", "ui_testids"]
"#;

const TSCONFIG: &str = r##"{
  "compilerOptions": {
    "target": "ES2022",
    "module": "ESNext",
    "moduleResolution": "bundler",
    "lib": ["ES2022", "DOM"],
    "strict": true,
    "noEmit": true,
    "skipLibCheck": true,
    "types": [],
    "baseUrl": ".",
    "paths": { "#lib/*": ["./ui/src/lib/*"] }
  },
  "include": ["ui/tests/generated/**/*.ts", "money.ts"]
}
"##;

fn gate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ui-typecheck-gate")
}

fn run(cmd: &mut Command, what: &str) -> String {
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("{what}: failed to spawn: {e}"));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{what} failed:\n{text}");
    text
}

/// The IFML page template's money declaration, rendered with the value the
/// route generator produces for a currency (`ux::page_ux_context`).
fn money_ts() -> String {
    let template = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../codegraph-generate/templates/ifml/svelte/page.tera"),
    )
    .unwrap();
    let declaration = template
        .lines()
        .find(|l| l.contains("const UX_MONEY_OPTS"))
        .expect("page.tera declares UX_MONEY_OPTS")
        .trim()
        .replace(
            "{{ ux.money_options }}",
            "{ style: 'currency', currency: 'NZD' }",
        );
    format!(
        "{declaration}\nexport function formatMoney(value: unknown): string {{\n    \
         return new Intl.NumberFormat('en-NZ', UX_MONEY_OPTS).format(Number(value));\n}}\n"
    )
}

async fn generate(root: &Path) -> PathBuf {
    fs::create_dir_all(root.join("model")).unwrap();
    fs::write(root.join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::write(root.join("profiles.toml"), PROFILES_TOML).unwrap();
    let mox = root.join("model/hr.mox");
    fs::write(&mox, MOX).unwrap();
    let output = root.join("generated");
    let config = root.join("domains.toml");
    codegraph::driver::run(codegraph::driver::RunArgs {
        schemas: None,
        classifier: None,
        config_path: &config,
        output: &output,
        extension_points_path: None,
        integration_manifests: &[],
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(root.join("profiles.toml")),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: std::slice::from_ref(&mox),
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
    .expect("pipeline run must succeed");
    output
}

#[tokio::test]
#[ignore = "needs node + npm; run with --ignored"]
async fn template_owned_typescript_typechecks() {
    let gate = gate_dir();
    let model = gate.join("model-root");
    if model.exists() {
        fs::remove_dir_all(&model).unwrap();
    }
    let output = generate(&model).await;

    // Assemble the tsc workspace: the emitted POM tree + testids module,
    // and the IFML money declaration.
    let ws = gate.join("ws");
    if ws.join("ui").exists() {
        fs::remove_dir_all(ws.join("ui")).unwrap();
    }
    fs::create_dir_all(ws.join("ui/src/lib")).unwrap();
    for name in ["testids.js", "testids.d.ts"] {
        fs::copy(
            output.join("ui/src/lib").join(name),
            ws.join("ui/src/lib").join(name),
        )
        .unwrap_or_else(|e| panic!("{name} must be emitted: {e}"));
    }
    copy_tree(
        &output.join("ui/tests/generated"),
        &ws.join("ui/tests/generated"),
    );
    // Only the page objects (and their kernel) are in scope: the specs
    // import app fixtures the gate does not assemble.
    prune_non_pom(&ws.join("ui/tests/generated"));
    fs::write(ws.join("money.ts"), money_ts()).unwrap();
    fs::write(ws.join("tsconfig.json"), TSCONFIG).unwrap();
    if !ws.join("node_modules/typescript").is_dir() {
        fs::write(ws.join("package.json"), "{\"private\":true}\n").unwrap();
        run(
            Command::new("npm")
                .args([
                    "install",
                    "--no-audit",
                    "--no-fund",
                    "typescript@5.6.3",
                    "@playwright/test@1.48.2",
                ])
                .current_dir(&ws),
            "npm install",
        );
    }

    let out = Command::new("npx")
        .args(["tsc", "-p", "tsconfig.json"])
        .current_dir(&ws)
        .output()
        .expect("spawn tsc");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "template-owned TypeScript must type-check (issue #900):\n{text}"
    );
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn prune_non_pom(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            prune_non_pom(&path);
        } else {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let keep = name.ends_with(".page.ts") || path.ends_with("_support/pom.ts");
            if !keep {
                fs::remove_file(path).unwrap();
            }
        }
    }
}
