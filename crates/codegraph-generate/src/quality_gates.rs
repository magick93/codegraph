//! Post-generation structural gates (issue #468 W3/W2/W5 acceptance as
//! enforced invariants, not remembered greps).
//!
//! When the `structural_gates` profile feature is on, the run scans the
//! emitted output tree after generation and hard-fails on vocabulary that
//! the pipeline has migrated away from. Default OFF = zero behavior (the
//! repo's byte-identity discipline). The gates live HERE — at generation
//! time, against the output — so a template regression or a hand-edit to
//! generated code fails the run that produced it, with file:line.

use std::path::Path;

use crate::error::{Error, Result};
use crate::project_config::ProjectConfig;

/// SvelteKit route uniqueness (issue #897). Route GROUPS (`(app)`,
/// `(views)`, …) organize the filesystem only and never reach the URL, so
/// `routes/(app)/hr/worker/+page.svelte` and `routes/hr/worker/+page.svelte`
/// are the SAME route — and SvelteKit refuses the whole project ("routes
/// conflict with each other"). Two generators emitting the same route is
/// therefore a generation error, never a silent "0 errors" run. Always on:
/// it only reads the paths this run emitted, so a consumer's own routes are
/// never judged.
pub fn check_route_uniqueness<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Result<()> {
    use std::collections::BTreeMap;

    // (routes root, normalized route) → the DISTINCT page files emitted for
    // it (one file written twice — e.g. two titles sharing a module — is
    // the same page, not a conflict).
    let mut routes: BTreeMap<(String, String), std::collections::BTreeSet<String>> =
        BTreeMap::new();
    for path in paths {
        if path.file_name().and_then(|n| n.to_str()) != Some("+page.svelte") {
            continue;
        }
        let parts: Vec<String> = path
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let Some(at) = parts
            .windows(2)
            .position(|w| w[0] == "src" && w[1] == "routes")
        else {
            continue;
        };
        let root = parts[..at + 2].join("/");
        let route_dirs = &parts[at + 2..parts.len() - 1];
        let normalized: Vec<&str> = route_dirs
            .iter()
            .map(String::as_str)
            .filter(|seg| !(seg.starts_with('(') && seg.ends_with(')')))
            .collect();
        routes
            .entry((root, format!("/{}", normalized.join("/"))))
            .or_default()
            .insert(path.to_string_lossy().into_owned());
    }
    let conflicts: Vec<String> = routes
        .into_iter()
        .filter(|(_, files)| files.len() > 1)
        .map(|((_, route), files)| {
            let files: Vec<String> = files.into_iter().collect();
            format!("  {route}: {}", files.join(" vs "))
        })
        .collect();
    if conflicts.is_empty() {
        return Ok(());
    }
    Err(Error::Config(format!(
        "route conflict: {} SvelteKit route(s) are emitted by more than one page \
         (route groups like `(app)` do not reach the URL, so SvelteKit would refuse \
         the project). Remove one of the emitting generators from the profile \
         (e.g. the retired `ui-shell`):\n{}",
        conflicts.len(),
        conflicts.join("\n")
    )))
}

/// Migration version uniqueness (issue #1080). A migration's version is its
/// numeric filename prefix (`0005` in `0005_platform_schema.sql`): Supabase
/// keys `supabase_migrations.schema_migrations` by it and `supabase db reset`
/// refuses a duplicate, so two emitted migrations sharing a prefix are a
/// project the consumer cannot apply. Versions compare as written (`0010`
/// and `000010` are distinct, as they are to Supabase). Always on; reads only
/// the paths this run emitted.
pub fn check_migration_versions<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Result<()> {
    use std::collections::{BTreeMap, BTreeSet};

    let mut versions: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for path in paths {
        let Some(dir) = path.parent() else { continue };
        if dir.file_name().and_then(|n| n.to_str()) != Some("migrations") {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".sql") {
            continue;
        }
        let Some((version, _)) = name.split_once('_') else {
            continue;
        };
        if version.is_empty() || !version.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        versions
            .entry((dir.to_string_lossy().into_owned(), version.to_string()))
            .or_default()
            .insert(name.to_string());
    }
    let conflicts: Vec<String> = versions
        .into_iter()
        .filter(|(_, names)| names.len() > 1)
        .map(|((dir, version), names)| {
            let names: Vec<String> = names.into_iter().collect();
            format!("  {dir}: version {version}: {}", names.join(" vs "))
        })
        .collect();
    if conflicts.is_empty() {
        return Ok(());
    }
    Err(Error::Config(format!(
        "migration version conflict: {} migration version(s) are used by more than one \
         emitted file (Supabase keys migrations by their numeric prefix and refuses a \
         duplicate):\n{}",
        conflicts.len(),
        conflicts.join("\n")
    )))
}

/// One structural rule: a needle that must not appear in files under a
/// scope, with the phase that owns its absence.
struct Gate {
    /// Human name for the failure line.
    name: &'static str,
    /// Checked against files whose relative path ends with one of these.
    extensions: &'static [&'static str],
    /// Applied to the relative path (lowercased); empty = all files.
    path_contains: &'static [&'static str],
    /// The banned needle.
    needle: &'static str,
    /// Why it is banned (printed with the failure).
    because: &'static str,
}

const GATES: &[Gate] = &[
    Gate {
        name: "no-double-confirm",
        extensions: &[".ts", ".svelte", ".js"],
        path_contains: &[],
        needle: "confirm-confirm",
        because: "the `{dialog}-confirm` rule is the only dialog-button \
                  composition (issue #468 finding 3); `-confirm-confirm` is \
                  the retired double-confirm vocabulary",
    },
    Gate {
        name: "pom-uses-the-testid-module",
        extensions: &[".page.ts"],
        path_contains: &["tests/generated"],
        needle: "${this.module}-",
        because: "with testid_module on, POM locators resolve through \
                  ui/src/lib/testids.js, not `${this.module}-…` compositions \
                  (issue #468 finding 3)",
    },
];

/// Scan the emitted tree under `output_dir`. Returns the number of
/// violations found; any violation is a hard generation error naming the
/// first offenders (file:line, up to 10, then a count).
pub fn run_structural_gates(output_dir: &Path, project: &ProjectConfig) -> Result<()> {
    if !project.codegen.structural_gates {
        return Ok(());
    }
    if project.codegen.testid_module {
        // The module must exist for the POM imports to resolve — under the
        // exact spelling they use (`#lib/testids.js`, issue #561).
        let module = output_dir.join("ui/src/lib/testids.js");
        if !module.is_file() {
            return Err(Error::Config(
                "structural_gates: ui/src/lib/testids.js is missing but \
                 testid_module is on — add the `ui_testids` generator to the \
                 profile's [ui] generators"
                    .to_string(),
            ));
        }
    }

    let mut violations: Vec<String> = Vec::new();
    let mut total = 0usize;
    walk(output_dir, output_dir, &mut violations, &mut total);

    if total == 0 {
        return Ok(());
    }
    let mut msg = format!("structural_gates: {total} violation(s) in the generated tree:");
    for v in violations.iter().take(10) {
        msg.push('\n');
        msg.push_str(v);
    }
    if total > violations.len() {
        msg.push_str(&format!("\n… and {} more", total - violations.len()));
    }
    Err(Error::Config(msg))
}

fn walk(root: &Path, dir: &Path, violations: &mut Vec<String>, total: &mut usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            // Generated node_modules/target trees are not pipeline output.
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(
                name,
                "node_modules" | "target" | ".graph-cache" | ".svelte-kit"
            ) {
                continue;
            }
            walk(root, &path, violations, total);
            continue;
        }
        let Some(rel) = path.strip_prefix(root).ok().map(|p| p.to_path_buf()) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().to_string();
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (line_no, line) in content.lines().enumerate().map(|(i, l)| (i + 1, l)) {
            for gate in GATES {
                if !gate.extensions.iter().any(|ext| file_name.ends_with(ext)) {
                    continue;
                }
                if !gate.path_contains.is_empty()
                    && !gate.path_contains.iter().any(|frag| rel_str.contains(frag))
                {
                    continue;
                }
                if line.contains(gate.needle) {
                    *total += 1;
                    if violations.len() < 10 {
                        violations.push(format!(
                            "  {}:{} [{}] {because}\n    {line}",
                            rel_str,
                            line_no,
                            gate.name,
                            because = gate.because
                        ));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn duplicate_migration_versions_fail_and_distinct_ones_pass() {
        use std::path::PathBuf;
        let paths: Vec<PathBuf> = [
            "out/migrations/0005_platform_schema.sql",
            "out/migrations/0005_platform_webhook_tenancy_rls.sql",
            "out/migrations/000010_common_x_codelist.sql",
            "out/migrations/0010_integration_catalog_seed.sql",
            "out/src/migrations/0005_not_sql.rs",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let err = check_migration_versions(paths.iter().map(PathBuf::as_path))
            .expect_err("two 0005 files must fail");
        let msg = format!("{err}");
        assert!(msg.contains("version 0005"), "{msg}");
        assert!(
            msg.contains("0005_platform_webhook_tenancy_rls.sql"),
            "{msg}"
        );
        // `0010` and `000010` are distinct versions to Supabase.
        assert!(!msg.contains("version 0010"), "{msg}");
        assert!(check_migration_versions(paths[1..].iter().map(PathBuf::as_path)).is_ok());
    }

    use super::*;

    fn project(structural_gates: bool, testid_module: bool) -> ProjectConfig {
        ProjectConfig {
            codegen: crate::project_config::CodegenConfig {
                structural_gates,
                testid_module,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn route_groups_do_not_make_routes_distinct() {
        let paths = [
            Path::new("out/ui/src/routes/(app)/hr/worker/+page.svelte"),
            Path::new("out/ui/src/routes/hr/worker/+page.svelte"),
            Path::new("out/ui/src/routes/(app)/hr/position/+page.svelte"),
        ];
        let err = check_route_uniqueness(paths).unwrap_err().to_string();
        assert!(err.contains("/hr/worker"), "{err}");
        assert!(err.contains("(app)/hr/worker/+page.svelte"), "{err}");
        assert!(!err.contains("/hr/position"), "{err}");
    }

    #[test]
    fn distinct_routes_and_separate_route_roots_pass() {
        let paths = [
            Path::new("out/ui/src/routes/(app)/hr/worker/+page.svelte"),
            Path::new("out/ui/src/routes/(app)/hr/worker/[id]/+page.svelte"),
            Path::new("out/ui/src/routes/(views)/workerdetail/+page.svelte"),
            // A standalone IFML app is its own SvelteKit project.
            Path::new("out/svelte/src/routes/hr/worker/+page.svelte"),
            Path::new("out/ui/src/routes/hr/worker/+page.server.ts"),
            // The same file emitted twice is one page, not a conflict.
            Path::new("out/ui/src/routes/(app)/hr/position/+page.svelte"),
            Path::new("out/ui/src/routes/(app)/hr/position/+page.svelte"),
        ];
        assert!(check_route_uniqueness(paths).is_ok());
    }

    #[test]
    fn feature_off_is_zero_behavior() {
        let dir = tempfile::TempDir::new().unwrap();
        let page = dir.path().join("x.page.ts");
        std::fs::write(&page, "[data-testid=\"${this.module}-table\"]").unwrap();
        assert!(run_structural_gates(dir.path(), &project(false, false)).is_ok());
    }

    #[test]
    fn double_confirm_vocabulary_fails_the_run() {
        let dir = tempfile::TempDir::new().unwrap();
        let page = dir.path().join("ui/src/routes/(app)/hr/task/+page.svelte");
        std::fs::create_dir_all(page.parent().unwrap()).unwrap();
        std::fs::write(
            &page,
            "<div data-testid=\"task-delete-confirm-confirm\"></div>",
        )
        .unwrap();
        let err = run_structural_gates(dir.path(), &project(true, false))
            .expect_err("double-confirm must fail");
        assert!(format!("{err}").contains("no-double-confirm"), "{err}");
        assert!(format!("{err}").contains("+page.svelte:1"), "{err}");
    }

    #[test]
    fn raw_pom_composition_fails_when_the_module_is_on() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("ui/src/lib")).unwrap();
        std::fs::write(dir.path().join("ui/src/lib/testids.js"), "export {}").unwrap();
        let pom = dir.path().join("ui/tests/generated/hr/person.page.ts");
        std::fs::create_dir_all(pom.parent().unwrap()).unwrap();
        std::fs::write(&pom, "const t = `[data-testid=\"${this.module}-table\"]`;").unwrap();
        let err = run_structural_gates(dir.path(), &project(true, true))
            .expect_err("raw composition must fail under testid_module");
        assert!(
            format!("{err}").contains("pom-uses-the-testid-module"),
            "{err}"
        );

        // Resolving through the module passes.
        std::fs::write(
            &pom,
            "const t = `[data-testid=\"${testids.person.table}\"]`;",
        )
        .unwrap();
        assert!(run_structural_gates(dir.path(), &project(true, true)).is_ok());
    }

    #[test]
    fn module_required_when_testid_module_on() {
        let dir = tempfile::TempDir::new().unwrap();
        let err = run_structural_gates(dir.path(), &project(true, true))
            .expect_err("missing module must fail");
        assert!(format!("{err}").contains("testids.js is missing"), "{err}");
    }
}
