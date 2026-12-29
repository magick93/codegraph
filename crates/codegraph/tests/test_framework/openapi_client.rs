//! Generates a TypeScript client from a served OpenAPI document, the way the
//! generated UI's `generate:types` script does, and type-checks code that
//! uses it.

#![allow(dead_code)]

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const PACKAGE_JSON: &str = r#"{
  "name": "openapi-client-check",
  "private": true,
  "type": "module",
  "dependencies": {
    "openapi-fetch": "0.17.0",
    "openapi-typescript": "7.13.0",
    "typescript": "6.0.3"
  }
}
"#;

const TSCONFIG: &str = r#"{
  "compilerOptions": {
    "strict": true,
    "noEmit": true,
    "target": "ES2022",
    "module": "ESNext",
    "moduleResolution": "Bundler",
    "lib": ["ES2022", "DOM"],
    "types": [],
    "skipLibCheck": true
  },
  "files": ["client.ts"]
}
"#;

/// The path of the operation `id`, with the braces the client expects.
pub fn path_of<'a>(document: &'a Value, id: &str) -> &'a str {
    document["paths"]
        .as_object()
        .into_iter()
        .flatten()
        .find(|(_, item)| {
            item.as_object()
                .is_some_and(|item| item.values().any(|op| op["operationId"] == id))
        })
        .map(|(path, _)| path.as_str())
        .unwrap_or_else(|| panic!("no operation `{id}`"))
}

/// Type-checks `client`, which may import `./types` and `openapi-fetch`. A
/// `// @ts-expect-error` line in it is a use the types must refuse.
pub fn assert_typechecks(dir: &Path, document: &Path, client: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("package.json"), PACKAGE_JSON).unwrap();
    fs::write(dir.join("tsconfig.json"), TSCONFIG).unwrap();
    fs::write(dir.join("client.ts"), client).unwrap();
    fs::copy(document, dir.join("openapi.json")).unwrap();
    run(
        dir,
        "npm",
        // openapi-typescript names TypeScript 5 as its peer; the UI runs it
        // beside 6.
        &["install", "--no-audit", "--no-fund", "--legacy-peer-deps"],
    );
    run(
        dir,
        "npx",
        &[
            "--no-install",
            "openapi-typescript",
            "openapi.json",
            "-o",
            "types.ts",
        ],
    );
    run(dir, "npx", &["--no-install", "tsc", "-p", "."]);
}

fn run(dir: &Path, program: &str, args: &[&str]) {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("{program} does not run ({e}); this test needs node and npm"));
    assert!(
        out.status.success(),
        "{program} {}:\n{}{}",
        args.join(" "),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
