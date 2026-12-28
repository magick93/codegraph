//! Global generator emitting the SvelteKit project skeleton that the
//! IFML-generated pages compile and run against: package.json (SvelteKit
//! toolchain + scripts), vite.config.ts (`/api` proxy + the SvelteKit 3
//! config: adapter, preprocess, the `$lib` compat alias), tsconfig.json, and the app shell (`src/app.html`, `src/app.d.ts`).
//!
//! Every file is written only when absent — user customizations and
//! hand-edits survive regeneration. The skeleton supersedes the IFML e2e
//! generator's minimal e2e-only package.json stub: this generator runs (and
//! writes) before the parallel global phase, so the stub's if-absent check
//! resolves in favor of the full toolchain.

use crate::ProjectConfig;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;

use crate::GenerationEntry;
use crate::error::Result;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};

/// Global generator emitting the SvelteKit skeleton (svelte only).
pub struct IfmlSkeletonGenerator {
    output_dir: PathBuf,
    framework: String,
    /// Integrated mode (issue #468 W1b): the IFML views live in a route GROUP
    /// inside the entity app, so the hydration layout is group-scoped — a root
    /// layout would wrap the entity `(app)` tree (and the app already owns
    /// that surface). `None` = standalone (`src/routes/+layout.svelte`).
    route_root: Option<String>,
}

impl IfmlSkeletonGenerator {
    pub fn new(output_dir: &Path, framework: &str) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            framework: framework.to_string(),
            route_root: None,
        }
    }

    /// Scope the generated layout under `group` (the `(views)` route group) —
    /// the SAME location `IfmlRouteGenerator::with_route_root` emits the shell
    /// layout to, so the two agree and the shell (with its markup) wins.
    pub fn with_route_root(mut self, group: &str) -> Self {
        self.route_root = Some(group.to_string());
        self
    }
}

#[async_trait]
impl GlobalGenerator for IfmlSkeletonGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::IfmlSkeleton
    }

    fn sequential_first(&self) -> bool {
        true
    }

    async fn generate(
        &self,
        _db: &dyn GraphQuerier,
        _config: &DomainConfig,
        _generation_order: &[GenerationEntry],
        _tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        if self.framework != "svelte" {
            return Ok(vec![]);
        }

        // Issue #557: the remote-functions plane needs the experimental
        // compiler options; flag off emits the plain vite config. Files are
        // if-absent, so flipping the flag (or moving an existing kit-2 tree
        // to the SvelteKit 3 skeleton — remove its svelte.config.js too) needs
        // the skeleton files removed to pick the new toolchain up.
        let (base_package_json, vite_config) = if project.codegen.ifml_remote_functions {
            (PACKAGE_JSON_REMOTE, VITE_CONFIG_REMOTE)
        } else {
            (PACKAGE_JSON, VITE_CONFIG)
        };
        // Issue #580: the TanStack form layer carries the
        // @tanstack/svelte-form + zod dependencies. Composed with (not
        // exclusive to) the remote variant; flag off emits the exact base
        // package.json byte-identically.
        let package_json = if project.codegen.ifml_tanstack_forms {
            package_json_with_tanstack(base_package_json)
        } else {
            base_package_json.to_string()
        };
        // Issue #809: the hydration marker the POM's `waitForHydration` reads.
        // The entity plane's layout sets `body.hydrated`; a standalone IFML
        // app had no layout at all, so an action click could land in the
        // pre-hydration DOM and be replaced under the cursor (Playwright:
        // "element was detached from the DOM"). In integrated mode the layout
        // is GROUP-scoped so it never wraps the entity `(app)` tree.
        let layout_rel = match &self.route_root {
            Some(group) => format!("src/routes/{group}/+layout.svelte"),
            None => "src/routes/+layout.svelte".to_string(),
        };
        // SvelteKit 3 rejects a svelte.config.js (its config lives in the
        // vite plugin options), so the skeleton emits none.
        let files: [(&str, &str); 6] = [
            ("package.json", &package_json),
            ("vite.config.ts", vite_config),
            ("tsconfig.json", TSCONFIG),
            ("src/app.html", APP_HTML),
            ("src/app.d.ts", APP_D_TS),
            (&layout_rel, ROOT_LAYOUT),
        ];
        Ok(files
            .into_iter()
            .filter(|(rel, _)| !self.output_dir.join(rel).exists())
            .map(|(rel, content)| GeneratedFile {
                path: self.output_dir.join(rel),
                content: content.to_string(),
            })
            .collect())
    }
}

/// Insert the TanStack form layer's pinned dependencies into a base
/// package.json: deterministic lines after the `@types/node` entry. The
/// versions come from the shared `forms` consts so the emitted pins and
/// the generated schema source cannot drift.
fn package_json_with_tanstack(base: &str) -> String {
    let deps = format!(
        "    \"@types/node\": \"^22.0.0\",\n    \"@tanstack/svelte-form\": \"{}\",\n    \"zod\": \"{}\",\n",
        crate::forms::TANSTACK_SVELTE_FORM_VERSION,
        crate::forms::ZOD_VERSION
    );
    match base.replace("    \"@types/node\": \"^22.0.0\",\n", &deps) {
        replaced if replaced != base => replaced,
        _ => base.to_string(),
    }
}

const PACKAGE_JSON: &str = r#"{
  "name": "ifml-app",
  "private": true,
  "version": "0.0.0",
  "type": "module",
  "scripts": {
    "dev": "vite dev",
    "build": "vite build",
    "preview": "vite preview",
    "check": "svelte-kit sync && svelte-check --tsconfig ./tsconfig.json",
    "test:e2e": "playwright test"
  },
  "devDependencies": {
    "@playwright/test": "1.66.0",
    "@sveltejs/adapter-auto": "^10.0.0",
    "@sveltejs/kit": "^3.5.3",
    "@sveltejs/vite-plugin-svelte": "^7.3.3",
    "@types/node": "^22.0.0",
    "svelte": "^5.61.0",
    "svelte-check": "^4.8.0",
    "typescript": "^6.0.3",
    "vite": "^8.4.3"
  }
}
"#;

/// Remote-functions variant (issue #557). Both variants pin the SvelteKit 3
/// GA line now; the remote variant differs only in its vite config (the
/// experimental remote-functions/async options). Emitted only under
/// `ifml_remote_functions = true`.
const PACKAGE_JSON_REMOTE: &str = r#"{
  "name": "ifml-app",
  "private": true,
  "version": "0.0.0",
  "type": "module",
  "scripts": {
    "dev": "vite dev",
    "build": "vite build",
    "preview": "vite preview",
    "check": "svelte-kit sync && svelte-check --tsconfig ./tsconfig.json",
    "test:e2e": "playwright test"
  },
  "devDependencies": {
    "@playwright/test": "1.66.0",
    "@sveltejs/adapter-auto": "^10.0.0",
    "@sveltejs/kit": "^3.5.3",
    "@sveltejs/vite-plugin-svelte": "^7.3.3",
    "@types/node": "^22.0.0",
    "svelte": "^5.61.0",
    "svelte-check": "^4.8.0",
    "typescript": "^6.0.3",
    "vite": "^8.4.3"
  }
}
"#;

const VITE_CONFIG: &str = r#"// Generated by codegraph. DO NOT EDIT.
import adapter from '@sveltejs/adapter-auto';
import { sveltekit } from '@sveltejs/kit/vite';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';
import { defineConfig } from 'vite';

const apiOrigin = process.env.API_ORIGIN ?? 'http://127.0.0.1:3000';

const apiProxy = {
	'/api': {
		target: apiOrigin,
		changeOrigin: true
	}
};

export default defineConfig({
	plugins: [
		sveltekit({
			// SvelteKit 3 reads its config from the plugin options (a
			// svelte.config.js is rejected). `$lib` became `#lib`; the
			// generated views still import via `$lib`, so the compat alias
			// stays until that migration lands.
			adapter: adapter(),
			preprocess: vitePreprocess(),
			alias: {
				'$lib': 'src/lib',
				'$lib/*': 'src/lib/*'
			}
		})
	],
	server: { proxy: apiProxy },
	preview: { proxy: apiProxy }
});
"#;

const VITE_CONFIG_REMOTE: &str = r#"// Generated by codegraph. DO NOT EDIT.
import adapter from '@sveltejs/adapter-auto';
import { sveltekit } from '@sveltejs/kit/vite';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';
import { defineConfig } from 'vite';

const apiOrigin = process.env.API_ORIGIN ?? 'http://127.0.0.1:3000';

const apiProxy = {
	'/api': {
		target: apiOrigin,
		changeOrigin: true
	}
};

export default defineConfig({
	plugins: [
		sveltekit({
			// SvelteKit 3 reads its config from the plugin options (a
			// svelte.config.js is rejected). `$lib` became `#lib`; the
			// generated views still import via `$lib`, so the compat alias
			// stays until that migration lands.
			adapter: adapter(),
			preprocess: vitePreprocess(),
			alias: {
				'$lib': 'src/lib',
				'$lib/*': 'src/lib/*'
			},
			// Issue #557: the (views) data plane rides SvelteKit remote
			// functions — view loads/posts execute server-side so the API
			// origin and its credentials never reach the browser.
			experimental: {
				remoteFunctions: true
			},
			compilerOptions: {
				experimental: {
					async: true
				}
			}
		})
	],
	server: { proxy: apiProxy },
	preview: { proxy: apiProxy }
});
"#;

const TSCONFIG: &str = r#"// Generated by codegraph. DO NOT EDIT.
// SvelteKit 3 root-tsconfig contract: extend `$app/tsconfig` (kit's sync
// generates node_modules/$app/tsconfig.json).
{
	"extends": "$app/tsconfig",
	"compilerOptions": {
		"allowJs": true,
		"checkJs": true,
		"esModuleInterop": true,
		"forceConsistentCasingInFileNames": true,
		"resolveJsonModule": true,
		"skipLibCheck": true,
		"sourceMap": true,
		"strict": true,
		"moduleResolution": "bundler",
		"types": ["node", "$app/types"]
	},
	"exclude": ["node_modules"]
}
"#;

const APP_HTML: &str = r#"<!-- Generated by codegraph. DO NOT EDIT. -->
<!doctype html>
<html lang="en">
	<head>
		<meta charset="utf-8" />
		<meta name="viewport" content="width=device-width, initial-scale=1" />
		%sveltekit.head%
	</head>
	<body data-sveltekit-preload-data="hover">
		<div style="display: contents">%sveltekit.body%</div>
	</body>
</html>
"#;

/// The root layout: nothing but the hydration marker, so the generated page
/// classes can wait out hydration before interacting (issue #809). Written
/// only when absent — a consumer layout wins.
const ROOT_LAYOUT: &str = r#"<!-- Generated by codegraph. DO NOT EDIT. -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { afterNavigate } from '$app/navigation';

	let { children }: { children: import('svelte').Snippet } = $props();

	// Signal hydration completion for Playwright tests (the POM kernel's
	// `waitForHydration`): onMount fires after Svelte has hydrated the child
	// components, afterNavigate after every client-side navigation.
	onMount(() => document.body.classList.add('hydrated'));
	afterNavigate(() => document.body.classList.add('hydrated'));
</script>

{@render children()}
"#;

const APP_D_TS: &str = r#"// Generated by codegraph. DO NOT EDIT.
declare global {
	namespace App {}
}

export {};
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::mock::MockEngine;

    fn test_config() -> DomainConfig {
        toml::from_str(
            r#"
[defaults]
api_version = "v1"

[domains.sales]
label = "Sales"
schema_dir = "sales"
postgres_schema = "sales"
entities = ["CustomerType"]
"#,
        )
        .unwrap()
    }

    #[test]
    fn skeleton_files_are_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let generator = IfmlSkeletonGenerator::new(dir.path(), "svelte");
        let existing = dir.path().join("src/app.html");
        std::fs::create_dir_all(existing.parent().unwrap()).unwrap();
        std::fs::write(&existing, "<!-- custom shell -->").unwrap();

        let files = futures::executor::block_on(generator.generate(
            &MockEngine::new(),
            &test_config(),
            &[],
            &tera::Tera::default(),
            &ProjectConfig::default(),
        ))
        .unwrap();

        let paths: Vec<String> = files
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert!(paths.contains(&"package.json".to_string()));
        assert!(paths.contains(&"vite.config.ts".to_string()));
        assert!(
            !paths.iter().any(|p| p == "app.html"),
            "existing src/app.html must not be regenerated: {paths:?}"
        );
    }

    /// Issue #809: the standalone IFML app signals hydration the way the
    /// entity app's root layout does, so the POM's `waitForHydration` can
    /// actually resolve (it had no marker to wait for before) and an action
    /// click never lands in the pre-hydration DOM.
    #[test]
    fn the_root_layout_signals_hydration() {
        let dir = tempfile::tempdir().unwrap();
        let generator = IfmlSkeletonGenerator::new(dir.path(), "svelte");
        let files = futures::executor::block_on(generator.generate(
            &MockEngine::new(),
            &test_config(),
            &[],
            &tera::Tera::default(),
            &ProjectConfig::default(),
        ))
        .unwrap();
        let layout = files
            .iter()
            .find(|f| f.path.ends_with("src/routes/+layout.svelte"))
            .map(|f| f.content.clone())
            .expect("the skeleton emits a root layout");
        assert!(
            layout.contains("document.body.classList.add('hydrated')"),
            "the layout must set the POM hydration marker:\n{layout}"
        );
        assert!(layout.contains("{@render children()}"), "{layout}");
    }

    #[test]
    fn package_json_carries_toolchain_and_scripts() {
        assert!(PACKAGE_JSON.contains("@sveltejs/kit"));
        assert!(
            PACKAGE_JSON.contains(
                "\"check\": \"svelte-kit sync && svelte-check --tsconfig ./tsconfig.json\""
            )
        );
        assert!(PACKAGE_JSON.contains("svelte\": \"^5.61.0"));
    }

    #[test]
    fn vite_config_proxies_api_without_auth_injection() {
        assert!(VITE_CONFIG.contains("process.env.API_ORIGIN ?? 'http://127.0.0.1:3000'"));
        assert!(VITE_CONFIG.contains("'/api'"));
        assert!(!VITE_CONFIG.contains("authorization"), "{VITE_CONFIG}");
    }

    #[test]
    fn vite_config_enables_remote_functions() {
        assert!(
            VITE_CONFIG_REMOTE.contains("remoteFunctions: true"),
            "the remote-functions data plane (#557) needs the kit opt-in: {VITE_CONFIG_REMOTE}"
        );
        assert!(
            VITE_CONFIG_REMOTE.contains("async: true"),
            "{VITE_CONFIG_REMOTE}"
        );
        assert!(
            !VITE_CONFIG.contains("remoteFunctions"),
            "flag off keeps the plain vite config (byte-identity): {VITE_CONFIG}"
        );
    }

    #[test]
    fn both_variants_pin_the_sveltekit_3_line() {
        for base in [PACKAGE_JSON, PACKAGE_JSON_REMOTE] {
            assert!(base.contains("\"@sveltejs/kit\": \"^3.5.3\""), "{base}");
            assert!(base.contains("\"vite\": \"^8.4.3\""), "{base}");
            assert!(
                base.contains("\"@sveltejs/vite-plugin-svelte\": \"^7.3.3\""),
                "{base}"
            );
        }
    }

    /// SvelteKit 3 rejects a svelte.config.js: both vite configs carry the
    /// adapter, preprocess and the `$lib` compat alias, and the tsconfig
    /// extends the kit-3 `$app/tsconfig`.
    #[test]
    fn the_kit_3_config_lives_in_the_vite_plugin() {
        for config in [VITE_CONFIG, VITE_CONFIG_REMOTE] {
            assert!(config.contains("adapter: adapter()"), "{config}");
            assert!(config.contains("preprocess: vitePreprocess()"), "{config}");
            assert!(config.contains("'$lib': 'src/lib'"), "{config}");
        }
        assert!(
            TSCONFIG.contains("\"extends\": \"$app/tsconfig\""),
            "{TSCONFIG}"
        );
    }

    #[test]
    fn package_json_tanstack_variant_carries_the_form_deps() {
        // Both bases compose with the flag (remote wins the kit floor).
        for base in [PACKAGE_JSON, PACKAGE_JSON_REMOTE] {
            let with = package_json_with_tanstack(base);
            assert!(
                with.contains(&format!(
                    "\"@tanstack/svelte-form\": \"{}\"",
                    crate::forms::TANSTACK_SVELTE_FORM_VERSION
                )),
                "{with}"
            );
            assert!(
                with.contains(&format!("\"zod\": \"{}\"", crate::forms::ZOD_VERSION)),
                "{with}"
            );
        }
        // Flag off keeps both bases byte-identical.
        assert!(package_json_with_tanstack(PACKAGE_JSON).starts_with('{'));
        assert_ne!(package_json_with_tanstack(PACKAGE_JSON), PACKAGE_JSON);
        assert!(!PACKAGE_JSON.contains("tanstack"));
        assert!(!PACKAGE_JSON.contains("\"zod\""));
    }
}
