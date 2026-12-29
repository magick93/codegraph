//! `ops` global generator — emits a `codegraph-ops.toml` manifest plus a thin
//! `testkit/` crate into the generated output.
//!
//! The manifest seeds the [`codegraph_ops`](codegraph-ops) test & deploy harness
//! with project defaults (ports, database targets, capabilities). Consumers
//! extend it via `[[hooks]]` and `[[extensions]]` entries. The testkit crate is
//! a thin binary that calls into `codegraph_ops::cli` and exists so the harness
//! can be driven with `cargo run --manifest-path testkit/Cargo.toml`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::GenerationEntry;
use crate::ProjectConfig;
use crate::error::{Error, Result};
use crate::render_template_with_project;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};
use codegraph_config::DomainConfig;
use codegraph_config::ops_manifest::{
    OpsCapabilities, OpsDatabase, OpsDbTarget, OpsHurl, OpsManifest, OpsMediaDomain, OpsServers,
    OpsSmoke, OpsWorkers,
};

/// Derive the API path segment for an entity schema title
/// (`CandidateType` → `candidate`).
fn entity_segment(schema_title: &str) -> String {
    let stripped = schema_title.strip_suffix("Type").unwrap_or(schema_title);
    heck::ToSnakeCase::to_snake_case(stripped)
}

/// Resolve the route segment the generated routers actually nest the entity
/// under, mirroring `api::api_model::resolve_path_segment`:
/// `entity_config.<title>.path_segment` override wins (this is where plural
/// segments like `candidates` come from), then the graph's `api_path_segment`,
/// then the snake_case convention.
async fn resolve_ops_route_segment(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    entry: &GenerationEntry,
) -> String {
    if let Some(seg) = config
        .domains
        .get(&entry.domain)
        .and_then(|d| d.get_entity_config(&entry.schema_title))
        .and_then(|ec| ec.path_segment.clone())
    {
        return seg;
    }
    if let Ok(Some(node)) = db
        .get_schema_in_domain(&entry.schema_title, &entry.domain)
        .await
        && !node.api_path_segment.is_empty()
    {
        return node.api_path_segment;
    }
    entity_segment(&entry.schema_title)
}

/// Context for the testkit Cargo.toml template.
#[derive(Debug, Serialize)]
pub struct TestkitContext {
    /// Relative path from `<output>/testkit` to the codegraph-ops crate.
    pub codegraph_ops_path: String,
}

/// Default plain-Postgres target used by the harness `api` suite.
fn default_api_db_target(port: u16) -> OpsDbTarget {
    OpsDbTarget {
        host: "localhost".into(),
        port,
        user: "postgres".into(),
        password: "postgres".into(),
        database: "postgres".into(),
        reset_sql: None,
        seed_sql: None,
        grant_role: None,
        grant_strict: None,
        allow_schema_drift: None,
    }
}

/// One `[[media]]` manifest entry per media-declaring domain (issue #884
/// gap 2), in sorted domain order (the `domains` map is a HashMap — sort for
/// deterministic output). Presence-gated: no `[media]` anywhere ⇒ an empty
/// vec ⇒ the key is skipped on serialize ⇒ byte-identical manifest.
pub fn media_entries_from_config(config: &DomainConfig) -> Vec<OpsMediaDomain> {
    let mut entries: Vec<OpsMediaDomain> = config
        .domains
        .iter()
        .filter_map(|(name, entry)| {
            let media = entry.media.as_ref()?;
            Some(OpsMediaDomain {
                domain: name.clone(),
                provider: media.provider.as_str().to_string(),
                bucket: media.bucket.clone(),
                endpoint: media.s3.as_ref().and_then(|s| s.endpoint.clone()),
                region: media.s3.as_ref().and_then(|s| s.region.clone()),
            })
        })
        .collect();
    entries.sort_by(|a, b| a.domain.cmp(&b.domain));
    entries
}

pub struct OpsManifestGenerator {
    output_dir: PathBuf,
    has_cli: bool,
    has_ui: bool,
    has_admin_cli: bool,
    has_grpc: bool,
    /// The `hurl_contract` generator is in the plan: emit the `[hurl]`
    /// manifest section (dir/skip/org ids/limited_key) so the api suite
    /// provisions exactly the keys the generated contract files reference
    /// (issue #463). Off = `hurl: None` (consumers may hand-write it).
    has_hurl_contracts: bool,
    /// Workers topology: seed the `[workers]` plan from the run's domains so
    /// the harness's workers suite is portable (issue #75 follow-up).
    has_workers: bool,
    /// The profile the workers suite regenerates (the run's profile).
    workers_profile: String,
    /// The output directory relative to the manifest root. The manifest is
    /// emitted inside the generated tree, so "." is correct for every
    /// codegraph-generated project (the harness resolves app_dir from the
    /// manifest's own directory).
    workers_output_dir: PathBuf,
}

impl OpsManifestGenerator {
    pub fn new(
        output_dir: &Path,
        has_cli: bool,
        has_ui: bool,
        has_admin_cli: bool,
        has_grpc: bool,
    ) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            has_cli,
            has_ui,
            has_admin_cli,
            has_grpc,
            has_hurl_contracts: false,
            has_workers: false,
            workers_profile: "default".to_string(),
            workers_output_dir: PathBuf::from("."),
        }
    }

    /// Seed the workers profile + output directory the harness regenerates.
    pub fn with_workers_plan(mut self, profile: impl Into<String>) -> Self {
        self.workers_profile = profile.into();
        self
    }

    /// Emit the `[hurl]` manifest section (call when the plan carries the
    /// `hurl_contract` domain generator).
    pub fn with_hurl_contracts(mut self, has_hurl_contracts: bool) -> Self {
        self.has_hurl_contracts = has_hurl_contracts;
        self
    }

    /// Seed the `[workers]` plan when the run targets the workers topology.
    pub fn with_workers(mut self, has_workers: bool) -> Self {
        self.has_workers = has_workers;
        self
    }

    /// Resolve the codegraph-ops crate location as a path relative to the
    /// testkit crate directory (where the generated Cargo.toml lives).
    ///
    /// Mirrors `scaffold/generator.rs::resolve_path` (pathdiff against the output
    /// dir). The codegraph-ops crate is a sibling of this crate
    /// (`crates/codegraph-ops`) inside the codegraph workspace, so the
    /// compiled-in `CARGO_MANIFEST_DIR` locates it regardless of the output
    /// directory; consumers can override by relocating the testkit crate or
    /// switching the dependency to a git/registry reference.
    fn resolve_ops_path(&self, abs_output: &Path) -> String {
        let testkit_dir = abs_output.join("testkit");
        let ops_abs = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .map(|p| p.join("codegraph-ops"))
            .unwrap_or_else(|| PathBuf::from("codegraph-ops"));
        pathdiff::diff_paths(&ops_abs, &testkit_dir)
            .unwrap_or_else(|| PathBuf::from("codegraph-ops"))
            .to_string_lossy()
            .into_owned()
    }
}

#[async_trait]
impl GlobalGenerator for OpsManifestGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::Ops
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        generation_order: &[GenerationEntry],
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let generation_order = &crate::plain_enum::with_api(db, generation_order).await?;
        let smoke = if let Some(entry) = generation_order.first() {
            let domain = entry.domain.clone();
            let entity = format!("{}/{}", domain, entity_segment(&entry.schema_title));
            // Carry the resolved plural route path (e.g. `recruiting/candidates`)
            // so the harness hits the exact route the generated routers nest
            // under (`/api/{api_version}/{route}`).
            let route = format!(
                "{}/{}",
                domain,
                resolve_ops_route_segment(db, config, entry).await
            );
            Some(OpsSmoke {
                entity,
                route: Some(route),
                create_body: "{}".to_string(),
            })
        } else {
            None
        };
        let manifest = OpsManifest {
            app_name: project.identity.app_name.clone(),
            graph_binary: None,
            schemas_dir: None,
            mox_files: Vec::new(),
            rosetta_files: Vec::new(),
            classifier: None,
            domain_config: None,
            profile: None,
            // The manifest sits at the generated app root, so "." makes the
            // harness resolve app_dir == the directory containing the manifest.
            output_dir: PathBuf::from("."),
            ui_dir: None,
            smoke,
            api_version: config.defaults.api_version.clone(),
            servers: OpsServers::default(),
            database: OpsDatabase {
                api: default_api_db_target(5432),
                e2e: Some(default_api_db_target(54322)),
                e2e_app: None,
            },
            supabase: None,
            capabilities: OpsCapabilities {
                has_cli: self.has_cli,
                has_ui: self.has_ui,
                has_admin_cli: self.has_admin_cli,
                has_grpc: self.has_grpc,
                database_target: project.database.database_target.to_string(),
                // persistence_provider defaults to "sea_orm" in OpsCapabilities
                // (not yet on ProjectConfig in all codegraph versions).
                persistence_provider: "sea_orm".to_string(),
            },
            // Generated hurl contracts (issue #463): when the plan carries
            // the `hurl_contract` generator the manifest provisions the
            // keys its files reference — org ids MUST stay aligned with
            // ` hurl_contract::ORG_ID_A/ORG_ID_B`, and the skip list names
            // the stage-8 isolation file so the main hurl loop never runs
            // it (the api suite's RLS stage does, with api_key_a/b only).
            hurl: self.has_hurl_contracts.then(|| OpsHurl {
                dir: PathBuf::from("hurl"),
                skip: vec![crate::api::hurl_contract::ISOLATION_FILE.to_string()],
                org_id_a: Some(crate::api::hurl_contract::ORG_ID_A.to_string()),
                org_id_b: Some(crate::api::hurl_contract::ORG_ID_B.to_string()),
                limited_key: true,
            }),
            hooks: Vec::new(),
            extensions: Vec::new(),
            doctor: Default::default(),
            bundle: Default::default(),
            workers: self.has_workers.then(|| {
                let mut domains: Vec<String> = config.domains.keys().cloned().collect();
                domains.sort();
                OpsWorkers {
                    profile: Some(self.workers_profile.clone()),
                    output_dir: Some(self.workers_output_dir.clone()),
                    domains,
                    ..Default::default()
                }
            }),
            // Media storage plan (issue #884 gap 2): one `[[media]]` entry
            // per media-declaring domain so `testkit storage` can sweep the
            // r2/s3 stores. Empty (no `[media]` config) ⇒ omitted from the
            // manifest ⇒ the harness keeps its Supabase-only behavior.
            media: media_entries_from_config(config),
        };

        let manifest_toml = toml::to_string_pretty(&manifest)
            .map_err(|e| Error::Template(format!("serialize ops manifest: {e}")))?;
        let manifest_content = format!(
            "# Generated by {}. DO NOT EDIT — extend via hooks/extensions.\n\n{}",
            project.identity.generator_name, manifest_toml
        );

        // Compute the absolute output dir (mirrors scaffold/generator.rs).
        let abs_output = if self.output_dir.is_absolute() {
            self.output_dir.clone()
        } else {
            std::env::current_dir()
                .unwrap_or_default()
                .join(&self.output_dir)
        };
        let codegraph_ops_path = self.resolve_ops_path(&abs_output);
        let ctx = TestkitContext { codegraph_ops_path };

        let cargo_content =
            render_template_with_project(tera, "ops/testkit_cargo.tera", &ctx, project)?;
        let main_content =
            render_template_with_project(tera, "ops/testkit_main.tera", &ctx, project)?;

        tracing::info!(
            output_dir = %self.output_dir.display(),
            "ops: wrote codegraph-ops.toml manifest + testkit crate"
        );

        Ok(vec![
            GeneratedFile {
                path: self.output_dir.join("codegraph-ops.toml"),
                content: manifest_content,
            },
            GeneratedFile {
                path: self.output_dir.join("testkit").join("Cargo.toml"),
                content: cargo_content,
            },
            GeneratedFile {
                path: self.output_dir.join("testkit").join("src").join("main.rs"),
                content: main_content,
            },
        ])
    }
}
