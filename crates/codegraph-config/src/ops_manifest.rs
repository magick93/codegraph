//! `OpsManifest` — project configuration for the codegraph-ops test & deploy
//! harness.
//!
//! This is the "project struct" shared between codegraph (which seeds it from
//! `ProjectConfig`/`BuildPlan` at generation time) and `codegraph-ops` (which
//! loads it at test time). Consumers edit the generated `codegraph-ops.toml`
//! to add project-specific hooks (rsync syncing, integration migrations, ...)
//! and external test extensions (Xero, Stripe, IRD, ...).
//!
//! Codegraph itself is agnostic to consumer-specific integrations: they are
//! expressed as `[[hooks]]` exec steps and `[[extensions]]` entries.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Top-level ops manifest, serialized as `codegraph-ops.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpsManifest {
    /// Generated application name (e.g. `hr-app`).
    pub app_name: String,
    /// Name of the codegen binary crate in the consumer workspace (e.g.
    /// `hr-graph`). Used by the `generate` step. Optional — if unset the
    /// harness skips generation.
    #[serde(default)]
    pub graph_binary: Option<String>,
    /// Directory of JSON schemas passed to the codegen binary.
    #[serde(default)]
    pub schemas_dir: Option<PathBuf>,
    /// `.mox` model files passed to the codegen binary (one `--mox-files`
    /// flag per entry, manifest order). When non-empty these are the model
    /// source for harness-driven regeneration and `schemas_dir`/`classifier`
    /// are ignored for generation — the mox pipeline needs no classifier.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mox_files: Vec<String>,
    /// Rosetta (Rune DSL) `.rosetta` model files passed to the codegen
    /// binary (one `--rosetta-files` flag per entry, manifest order).
    /// Rosetta-first manifests carry one `model/<domain>.rosetta` entry per
    /// domain and, like mox-first ones, need no `schemas_dir`/`classifier`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rosetta_files: Vec<String>,
    /// Classifier config file passed to the codegen binary.
    #[serde(default)]
    pub classifier: Option<PathBuf>,
    /// Domain config file (`domains.toml`) passed to the codegen binary.
    #[serde(default)]
    pub domain_config: Option<PathBuf>,
    /// Profile name passed to the codegen binary.
    #[serde(default)]
    pub profile: Option<String>,
    /// Output directory for generated code (default: `generated-app`).
    #[serde(default = "default_output_dir")]
    pub output_dir: PathBuf,
    /// UI directory used by e2e (default: `{output_dir}/ui`). Consumers that
    /// sync generated UI into a monorepo can point this at their web app dir.
    #[serde(default)]
    pub ui_dir: Option<PathBuf>,
    /// Smoke-test entity used by the api suite's curl CRUD checks.
    #[serde(default)]
    pub smoke: Option<OpsSmoke>,
    /// API version prefix used by the generated routes (`v1` → `/api/v1/...`).
    #[serde(default = "default_api_version")]
    pub api_version: String,
    /// Server ports / bind configuration.
    #[serde(default)]
    pub servers: OpsServers,
    /// Database targets for the API and (optional) E2E runs.
    pub database: OpsDatabase,
    /// Supabase local stack configuration (required for `e2e`).
    #[serde(default)]
    pub supabase: Option<OpsSupabase>,
    /// Which generated capabilities exist (drives which suites run).
    #[serde(default)]
    pub capabilities: OpsCapabilities,
    /// hurl contract-test configuration (used by the `api` suite).
    #[serde(default)]
    pub hurl: Option<OpsHurl>,
    /// Project-specific hook steps executed at named points of the pipeline.
    #[serde(default)]
    pub hooks: Vec<OpsHook>,
    /// External test extensions (consumer-specific integrations).
    #[serde(default)]
    pub extensions: Vec<OpsExtension>,
    /// Doctor thresholds (`[doctor]`, #358). Additive: manifests without the
    /// section parse unchanged and take the defaults.
    #[serde(default)]
    pub doctor: OpsDoctor,
    /// Failure artifact bundle settings (`[bundle]`, #358). Additive.
    #[serde(default)]
    pub bundle: OpsBundle,
    /// Workers-topology test plan (`[workers]`). Absent keeps the harness's
    /// historical hr-specs defaults (profile `workers-cornucopia`, output
    /// `generated-workers`, the known domain list); generated manifests seed
    /// it from the run's topology + domains so consumers need no edits.
    #[serde(default)]
    pub workers: Option<OpsWorkers>,
    /// Media storage entries (`[[media]]`, issue #884 gap 2): one entry per
    /// media-declaring domain, seeded by the ops generator from the run's
    /// `domains.toml` `[media]` config so `testkit storage` knows where each
    /// domain's objects live. Absent/empty keeps every storage verb on the
    /// self-discovering Supabase path (byte-identical back-compat).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<OpsMediaDomain>,
}

/// One `[[media]]` entry — a single media-declaring domain's storage
/// identity (issue #884 gap 2). The store endpoint is one per app; the
/// bucket is per domain, so r2/s3 sweeps dedupe `(endpoint, bucket)` pairs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpsMediaDomain {
    /// The `domains.toml` domain key.
    pub domain: String,
    /// Storage provider: `supabase` | `r2` | `s3` (the closed config
    /// vocabulary; unknown values dispatch nothing — the sweep errors
    /// naming the entry rather than guessing a store).
    pub provider: String,
    /// The bucket this domain's media objects live in.
    pub bucket: String,
    /// Absolute `http(s)://` store endpoint (`s3` only — r2 resolves its
    /// endpoint from `R2_S3_ENDPOINT`/`--s3-endpoint` the same way the
    /// generated adapter does).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// SigV4 credential-scope region (`s3` only; r2 defaults to `auto`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
}

/// `[workers]` — the workers-topology suite plan (issue #75 follow-up).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct OpsWorkers {
    /// Regeneration profile (default `workers-cornucopia`).
    pub profile: Option<String>,
    /// Generated workers output directory (default `generated-workers`).
    pub output_dir: Option<PathBuf>,
    /// Domain worker names (port order). Empty = the harness's historical
    /// hr-specs list.
    pub domains: Vec<String>,
    /// Generated binary prefix (default: the manifest `app_name`).
    pub binary_prefix: Option<String>,
    /// Gateway listen port (default 8787).
    pub gateway_port: Option<u16>,
    /// First per-domain worker port (default 3001).
    pub worker_base_port: Option<u16>,
}

/// `[doctor]` — disk-space thresholds for the expanded doctor (#358).
///
/// The harness writes generated output, cargo `target/`, agent scratch and
/// Playwright artifacts to the manifest root / app target / temp filesystems.
/// A real consumer run exhausted the /tmp quota and lost hours with no early
/// signal; these thresholds turn that into a warning and, at the floor, a
/// blocking problem.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct OpsDoctor {
    /// Block (non-zero doctor exit / failed fast-doctor subset) when free
    /// space drops below this many GB. Default: 2.
    pub min_free_gb: Option<u64>,
    /// Warn when free space drops below this many GB. Default: 10.
    pub warn_free_gb: Option<u64>,
}

impl OpsDoctor {
    /// Blocking free-space floor in GB (default 2).
    pub fn min_free_gb_or(&self) -> u64 {
        self.min_free_gb.unwrap_or(2)
    }

    /// Free-space warning level in GB (default 10).
    pub fn warn_free_gb_or(&self) -> u64 {
        self.warn_free_gb.unwrap_or(10)
    }
}

/// `[bundle]` — failure artifact bundle settings (#358).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct OpsBundle {
    /// Total bundle size cap in MB. Sources that no longer fit are
    /// tail-copied or skipped, with every skip recorded in the bundle's
    /// `bundle.json`. Default: 200.
    pub max_mb: u64,
    /// How many `artifacts-*` dirs to keep under `test-results/`; older ones
    /// are pruned after each bundle. Default: 3.
    pub keep: u32,
}

impl Default for OpsBundle {
    fn default() -> Self {
        Self {
            max_mb: 200,
            keep: 3,
        }
    }
}

fn default_output_dir() -> PathBuf {
    PathBuf::from("generated-app")
}

fn default_api_version() -> String {
    "v1".to_string()
}

/// Ports and bind address for the API and UI servers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OpsServers {
    pub api_port: u16,
    pub ui_port: u16,
    pub bind_addr: String,
}

impl Default for OpsServers {
    fn default() -> Self {
        Self {
            api_port: 3000,
            ui_port: 5173,
            bind_addr: "0.0.0.0".to_string(),
        }
    }
}

/// A postgres target: host/port/user/password/database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpsDbTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    /// SQL file that resets the DB to a clean state before API tests.
    #[serde(default)]
    pub reset_sql: Option<PathBuf>,
    /// SQL file that seeds workflow definitions / API keys after migrate.
    #[serde(default)]
    pub seed_sql: Option<PathBuf>,
    /// Postgres role the generated API connects as (default `app_user`). The
    /// harness grants it DML on domain tables after migration and verifies the
    /// grants exist.
    #[serde(default)]
    pub grant_role: Option<String>,
    /// Fail the `api` suite when the grant role is missing DML on any domain
    /// table after migration (default `false` → warn instead).
    #[serde(default)]
    pub grant_strict: Option<bool>,
    /// Let the migrate continue when the live schema still differs from the
    /// migration set after every phase ran (issue #990) — a stale column, a
    /// type change, an additive change that failed. Default `false`: the
    /// drift check fails the run with a per-table diff.
    #[serde(default)]
    pub allow_schema_drift: Option<bool>,
}

/// Database targets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpsDatabase {
    /// Supabase-postgres target used by the `api` suite — the same
    /// Supabase-provisioned database `e2e` runs against
    /// (`suites/api/mod.rs::run_api`). The suite starts the stack through
    /// `[supabase]` before any DB-touching stage and fails fast when that
    /// section is missing, and the generated migrations depend on the image's
    /// `auth` schema, so a plain `postgres:<n>` service is NOT a supported
    /// target (issue #640).
    pub api: OpsDbTarget,
    /// Supabase postgres target (port 54322) used by the `e2e` suite.
    #[serde(default)]
    pub e2e: Option<OpsDbTarget>,
    /// App-role target (RLS-aware) used by the running API in `e2e`.
    #[serde(default)]
    pub e2e_app: Option<OpsDbTarget>,
}

/// Supabase local stack paths and standard local keys.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpsSupabase {
    /// Directory containing the supabase project (with `supabase/` inside).
    pub dir: PathBuf,
    /// Health URL to probe for an already-running stack (default:
    /// `http://localhost:54321/auth/v1/health`).
    #[serde(default)]
    pub health_url: Option<String>,
    /// Standard local anon key. Seeded from the known Supabase demo key.
    #[serde(default)]
    pub anon_key: Option<String>,
    /// Standard local service-role key.
    #[serde(default)]
    pub service_key: Option<String>,
    /// JWT secret used for local auth tokens.
    #[serde(default)]
    pub jwt_secret: Option<String>,
}

/// Capabilities of the generated app (mirrors profile capabilities).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OpsCapabilities {
    pub has_cli: bool,
    pub has_ui: bool,
    pub has_admin_cli: bool,
    pub has_grpc: bool,
    pub database_target: String,
    pub persistence_provider: String,
}

impl Default for OpsCapabilities {
    fn default() -> Self {
        Self {
            has_cli: false,
            has_ui: false,
            has_admin_cli: false,
            has_grpc: false,
            database_target: "postgres".to_string(),
            persistence_provider: "sea_orm".to_string(),
        }
    }
}

/// hurl contract-test configuration for the `api` suite.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OpsHurl {
    /// Directory containing `*.hurl` contract tests.
    pub dir: PathBuf,
    /// Basenames of hurl files to skip in the main loop (run separately).
    pub skip: Vec<String>,
    /// Org A id used to provision API keys (default: `...0001`).
    pub org_id_a: Option<String>,
    /// Org B id used to provision the second tenant's API key (RLS tests).
    pub org_id_b: Option<String>,
    /// Provision a third, read-only API key for org A and expose it to hurl
    /// as the `api_key_limited` variable, so contract files can assert the
    /// scope-denial path (out-of-scope writes → 403 INSUFFICIENT_SCOPE, the
    /// HTTP mapping of the `scope_enforced_*` RLS policies).
    #[serde(default)]
    pub limited_key: bool,
}

impl Default for OpsHurl {
    fn default() -> Self {
        Self {
            dir: PathBuf::from("hurl"),
            skip: Vec::new(),
            org_id_a: Some("00000000-0000-0000-0000-000000000001".to_string()),
            org_id_b: Some("00000000-0000-0000-0000-000000000002".to_string()),
            limited_key: false,
        }
    }
}

/// The key a `[hurl].skip` entry and a hurl file name are compared on
/// (issue #899): the basename without `.hurl` and without a leading ordering
/// prefix (`28_`, `12b_`). Generated contract names used to carry a
/// positional number that shifted whenever an entity was added, silently
/// re-targeting skip entries; comparing on the unnumbered key keeps an entry
/// pointed at the contract it was written for (`28_leave_request.hurl`,
/// `leave_request.hurl` and `leave_request` all name the same contract).
pub fn hurl_skip_key(name: &str) -> &str {
    let name = name.trim();
    let name = name.strip_suffix(".hurl").unwrap_or(name);
    let digits = name.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return name;
    }
    let rest = &name[digits..];
    let rest = match rest.as_bytes().first() {
        Some(b) if b.is_ascii_lowercase() && rest.as_bytes().get(1) == Some(&b'_') => &rest[1..],
        _ => rest,
    };
    match rest.strip_prefix('_') {
        Some(key) if !key.is_empty() => key,
        _ => name,
    }
}

/// Whether a `[hurl].skip` entry names `file_name`: an exact basename match,
/// or the same unnumbered [`hurl_skip_key`].
pub fn hurl_skip_matches(entry: &str, file_name: &str) -> bool {
    entry == file_name || hurl_skip_key(entry) == hurl_skip_key(file_name)
}

impl OpsHurl {
    /// Whether any `skip` entry names `file_name` ([`hurl_skip_matches`]).
    pub fn skips(&self, file_name: &str) -> bool {
        self.skip
            .iter()
            .any(|entry| hurl_skip_matches(entry, file_name))
    }

    /// The `skip` entries that name none of `file_names` — always a stale
    /// config (the contract was renamed or removed), so the runners warn.
    pub fn unmatched_skips<'a, S: AsRef<str>>(&'a self, file_names: &[S]) -> Vec<&'a str> {
        self.skip
            .iter()
            .filter(|entry| {
                !file_names
                    .iter()
                    .any(|name| hurl_skip_matches(entry, name.as_ref()))
            })
            .map(String::as_str)
            .collect()
    }
}

/// Entity-level smoke config for the `api` suite's curl CRUD checks.
/// The generic harness cannot know a consumer's entities, so consumers
/// configure one here (e.g. `recruiting/candidate`) and the suite exercises
/// POST/GET/list against it, asserting the `data`/`meta` envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpsSmoke {
    /// Entity route path, e.g. `recruiting/candidate`.
    pub entity: String,
    /// Resolved plural route path, e.g. `recruiting/candidates` — the exact
    /// path segment the generated routers nest under
    /// (`/api/{api_version}/{route}`). When absent the harness pluralizes
    /// `entity` with the codegen templates' simple pluralization rules.
    #[serde(default)]
    pub route: Option<String>,
    /// JSON body for the POST create check (can be `{}` for minimal fields).
    /// `{{uuid}}` becomes a new UUID in every request, for a record with a
    /// unique business id.
    #[serde(default = "default_smoke_body")]
    pub create_body: String,
}

fn default_smoke_body() -> String {
    "{}".to_string()
}

/// A named hook executed with `sh -c` at a pipeline point.
/// `on` values: `pre_generate`, `post_generate`, `post_migrate`,
/// `pre_e2e`, `post_e2e`, `pre_api`, `post_api`, `pre_playwright`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpsHook {
    pub name: String,
    /// Shell command (run via `sh -c`, args appended).
    pub exec: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub on: Option<String>,
    /// Whether a failure aborts the suite. MISSING means fatal (`true`) —
    /// hooks are pipeline gates (#357 made this explicit; previously the api
    /// suite's `post_migrate` was warn-only and `post_api` was ignored).
    /// Consumers with warn-only expectations (e.g. hr-specs' api
    /// `post_migrate` view refresh) set `fatal = false` explicitly.
    /// `post_e2e` is always warn-only regardless of this flag (cleanup hooks
    /// must never mask the real failure).
    #[serde(default)]
    pub fatal: Option<bool>,
}

impl OpsHook {
    /// Resolved fatality: the explicit `fatal` flag, or `default` when unset.
    /// The harness passes `true` (missing flag = fatal) everywhere except
    /// `post_e2e`, which is warn-only regardless of the flag.
    pub fn fatal_or(&self, default: bool) -> bool {
        self.fatal.unwrap_or(default)
    }
}

/// An external test extension. Either a trait-backed extension registered by
/// the consumer's own crate (in-process) or an `exec` command run as a
/// subprocess.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpsExtension {
    pub name: String,
    /// Optional shell command run for this extension (out-of-process).
    #[serde(default)]
    pub exec: Option<String>,
    /// Whether the extension needs the API running first.
    #[serde(default)]
    pub requires_api: bool,
    #[serde(default)]
    pub args: Vec<String>,
}

impl OpsManifest {
    /// Load and parse a manifest file.
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        toml::from_str(&raw).map_err(|e| format!("invalid manifest {}: {e}", path.display()))
    }
}

#[cfg(test)]
mod hurl_skip_tests {
    use super::*;

    #[test]
    fn skip_key_strips_the_ordering_prefix_and_extension() {
        assert_eq!(
            hurl_skip_key("28_leave_leave_request_actions.hurl"),
            "leave_leave_request_actions"
        );
        assert_eq!(hurl_skip_key("12b_ird_sync_review.hurl"), "ird_sync_review");
        assert_eq!(
            hurl_skip_key("leave_leave_request_actions.hurl"),
            "leave_leave_request_actions"
        );
        assert_eq!(
            hurl_skip_key("leave_leave_request_actions"),
            "leave_leave_request_actions"
        );
        assert_eq!(hurl_skip_key("08_rls_isolation.hurl"), "rls_isolation");
        // A bare number is its own key (nothing to strip into).
        assert_eq!(hurl_skip_key("42.hurl"), "42");
    }

    #[test]
    fn a_renumbered_contract_still_matches_its_old_entry() {
        // The issue's table: the pre-change name still names the contract.
        assert!(hurl_skip_matches(
            "14_time_leave_request_actions.hurl",
            "20_time_leave_request_actions.hurl"
        ));
        assert!(hurl_skip_matches(
            "time_timecard_actions",
            "20_time_timecard_actions.hurl"
        ));
        // A different contract never matches, whatever its number.
        assert!(!hurl_skip_matches(
            "14_time_leave_request_actions.hurl",
            "14_time_timecard_actions.hurl"
        ));
        assert!(!hurl_skip_matches(
            "time_timecard",
            "20_time_timecard_actions.hurl"
        ));
    }

    #[test]
    fn unmatched_entries_are_reported_by_name() {
        let hurl = OpsHurl {
            skip: vec![
                "08_rls_isolation.hurl".to_string(),
                "30_core_person_actions.hurl".to_string(),
                "gone_contract".to_string(),
            ],
            ..OpsHurl::default()
        };
        let files = ["08_rls_isolation.hurl", "20_core_person_actions.hurl"];
        assert!(hurl.skips("20_core_person_actions.hurl"));
        assert!(!hurl.skips("20_core_person.hurl"));
        assert_eq!(hurl.unmatched_skips(&files), vec!["gone_contract"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_roundtrip() {
        let m = OpsManifest {
            app_name: "hr-app".into(),
            graph_binary: Some("hr-graph".into()),
            schemas_dir: Some("4_5RC1".into()),
            mox_files: Vec::new(),
            rosetta_files: Vec::new(),
            classifier: Some("classifier.toml".into()),
            domain_config: Some("domains.toml".into()),
            profile: Some("default".into()),
            output_dir: PathBuf::from("generated-candidate"),
            ui_dir: None,
            smoke: None,
            api_version: "v1".to_string(),
            servers: OpsServers::default(),
            database: OpsDatabase {
                api: OpsDbTarget {
                    host: "localhost".into(),
                    port: 5432,
                    user: "nuvix_admin".into(),
                    password: "postgres".into(),
                    database: "postgres".into(),
                    reset_sql: None,
                    seed_sql: None,
                    grant_role: None,
                    grant_strict: None,
                    allow_schema_drift: None,
                },
                e2e: None,
                e2e_app: None,
            },
            supabase: None,
            capabilities: OpsCapabilities::default(),
            hurl: Some(OpsHurl::default()),
            hooks: vec![OpsHook {
                name: "sync-ui".into(),
                exec: "rsync -a src/ dst/".into(),
                args: vec![],
                on: Some("post_generate".into()),
                fatal: None,
            }],
            extensions: vec![OpsExtension {
                name: "xero".into(),
                exec: Some("hr-xero-test".into()),
                requires_api: true,
                args: vec![],
            }],
            doctor: OpsDoctor::default(),
            workers: None,
            bundle: OpsBundle::default(),
            media: Vec::new(),
        };
        let toml_str = toml::to_string(&m).unwrap();
        let back: OpsManifest = toml::from_str(&toml_str).unwrap();
        assert_eq!(back.app_name, "hr-app");
        assert_eq!(back.hooks.len(), 1);
        assert_eq!(back.extensions[0].name, "xero");
    }

    #[test]
    fn defaults_apply_on_partial() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(m.servers.api_port, 3000);
        assert_eq!(m.output_dir, PathBuf::from("generated-app"));
        assert_eq!(m.capabilities.database_target, "postgres");
        assert!(m.hurl.is_none());
    }

    #[test]
    fn smoke_without_route_parses_backward_compat() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }

[smoke]
entity = "recruiting/candidate"
create_body = "{}"
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        let smoke = m.smoke.expect("smoke section should parse");
        assert_eq!(smoke.entity, "recruiting/candidate");
        assert!(
            smoke.route.is_none(),
            "legacy manifests without `route` must still parse"
        );
        assert_eq!(smoke.create_body, "{}");
    }

    #[test]
    fn smoke_route_roundtrips() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }

[smoke]
entity = "recruiting/candidate"
route = "recruiting/candidates"
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(
            m.smoke.unwrap().route.as_deref(),
            Some("recruiting/candidates")
        );
    }

    #[test]
    fn hurl_limited_key_defaults_to_false() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }

[hurl]
dir = "hurl"
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        let hurl = m.hurl.expect("hurl section should parse");
        assert!(
            !hurl.limited_key,
            "limited_key must default to false so legacy manifests keep their behavior"
        );
    }

    #[test]
    fn mox_files_default_empty() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert!(
            m.mox_files.is_empty(),
            "mox_files must default to empty so legacy manifests parse unchanged"
        );
    }

    #[test]
    fn mox_files_parse_from_toml_in_manifest_order() {
        let raw = r#"
app_name = "demo-app"
mox_files = ["model/common.mox", "model/billing.mox"]
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(
            m.mox_files,
            vec![
                "model/common.mox".to_string(),
                "model/billing.mox".to_string()
            ]
        );
    }

    #[test]
    fn mox_files_roundtrip_preserved() {
        let raw = r#"
app_name = "demo-app"
mox_files = ["model/common.mox", "model/billing.mox"]
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        let serialized = toml::to_string(&m).unwrap();
        let back: OpsManifest = toml::from_str(&serialized).unwrap();
        assert_eq!(back.mox_files, m.mox_files);
    }

    #[test]
    fn mox_files_omitted_when_empty_on_serialize() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        let serialized = toml::to_string(&m).unwrap();
        assert!(
            !serialized.contains("mox_files"),
            "empty mox_files must not appear in serialized manifests: {serialized}"
        );
    }

    #[test]
    fn mox_files_empty_array_accepted() {
        let raw = r#"
app_name = "demo-app"
mox_files = []
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert!(m.mox_files.is_empty());
    }

    #[test]
    fn rosetta_files_default_empty() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert!(
            m.rosetta_files.is_empty(),
            "rosetta_files must default to empty so legacy manifests parse unchanged"
        );
    }

    #[test]
    fn rosetta_files_parse_from_toml_in_manifest_order() {
        let raw = r#"
app_name = "demo-app"
rosetta_files = ["model/common.rosetta", "model/billing.rosetta"]
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(
            m.rosetta_files,
            vec![
                "model/common.rosetta".to_string(),
                "model/billing.rosetta".to_string()
            ]
        );
    }

    #[test]
    fn rosetta_files_roundtrip_preserved() {
        let raw = r#"
app_name = "demo-app"
rosetta_files = ["model/common.rosetta", "model/billing.rosetta"]
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        let serialized = toml::to_string(&m).unwrap();
        let back: OpsManifest = toml::from_str(&serialized).unwrap();
        assert_eq!(back.rosetta_files, m.rosetta_files);
    }

    #[test]
    fn rosetta_files_omitted_when_empty_on_serialize() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        let serialized = toml::to_string(&m).unwrap();
        assert!(
            !serialized.contains("rosetta_files"),
            "empty rosetta_files must not appear in serialized manifests: {serialized}"
        );
    }

    #[test]
    fn hurl_limited_key_parses_when_requested() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }

[hurl]
dir = "hurl"
skip = []
org_id_a = "00000000-0000-0000-0000-000000000001"
org_id_b = "00000000-0000-0000-0000-000000000002"
limited_key = true
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        let hurl = m.hurl.expect("hurl section should parse");
        assert!(hurl.limited_key);
        assert_eq!(hurl.dir, PathBuf::from("hurl"));
        assert!(hurl.skip.is_empty());
        assert_eq!(
            hurl.org_id_a.as_deref(),
            Some("00000000-0000-0000-0000-000000000001")
        );
        assert_eq!(
            hurl.org_id_b.as_deref(),
            Some("00000000-0000-0000-0000-000000000002")
        );
    }

    #[test]
    fn hook_fatal_defaults_missing_and_opts_out_explicitly() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }

[[hooks]]
name = "repin"
exec = "./scripts/repin.sh"
on = "post_generate"

[[hooks]]
name = "refresh-views"
exec = "./scripts/views.sh"
on = "post_migrate"
fatal = false

[[hooks]]
name = "strict-gate"
exec = "./scripts/gate.sh"
on = "pre_api"
fatal = true
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(m.hooks.len(), 3);
        // MISSING flag: parses fine and resolves to fatal (pipeline gate).
        assert!(m.hooks[0].fatal.is_none());
        assert!(m.hooks[0].fatal_or(true));
        assert!(!m.hooks[0].fatal_or(false));
        // Explicit opt-out: warn-only.
        assert_eq!(m.hooks[1].fatal, Some(false));
        assert!(!m.hooks[1].fatal_or(true));
        // Explicit escalation.
        assert!(m.hooks[2].fatal_or(true));
    }

    #[test]
    fn doctor_section_defaults_and_overrides() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(m.doctor.min_free_gb_or(), 2, "default block floor is 2 GB");
        assert_eq!(
            m.doctor.warn_free_gb_or(),
            10,
            "default warn level is 10 GB"
        );

        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }

[doctor]
min_free_gb = 5
warn_free_gb = 20
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(m.doctor.min_free_gb_or(), 5);
        assert_eq!(m.doctor.warn_free_gb_or(), 20);
    }

    #[test]
    fn bundle_section_defaults_and_overrides() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(m.bundle.max_mb, 200);
        assert_eq!(m.bundle.keep, 3);

        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }

[bundle]
max_mb = 512
keep = 10
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(m.bundle.max_mb, 512);
        assert_eq!(m.bundle.keep, 10);
        // And it round-trips.
        let serialized = toml::to_string(&m).unwrap();
        let back: OpsManifest = toml::from_str(&serialized).unwrap();
        assert_eq!(back.bundle, m.bundle);
    }

    #[test]
    fn doctor_and_bundle_sections_roundtrip() {
        let m = OpsManifest {
            app_name: "hr-app".into(),
            graph_binary: None,
            schemas_dir: None,
            mox_files: Vec::new(),
            rosetta_files: Vec::new(),
            classifier: None,
            domain_config: None,
            profile: None,
            output_dir: PathBuf::from("generated-app"),
            ui_dir: None,
            smoke: None,
            api_version: "v1".to_string(),
            servers: OpsServers::default(),
            database: OpsDatabase {
                api: OpsDbTarget {
                    host: "localhost".into(),
                    port: 5432,
                    user: "u".into(),
                    password: "p".into(),
                    database: "postgres".into(),
                    reset_sql: None,
                    seed_sql: None,
                    grant_role: None,
                    grant_strict: None,
                    allow_schema_drift: None,
                },
                e2e: None,
                e2e_app: None,
            },
            supabase: None,
            capabilities: OpsCapabilities::default(),
            hurl: None,
            hooks: vec![],
            extensions: vec![],
            doctor: OpsDoctor {
                min_free_gb: Some(1),
                warn_free_gb: Some(7),
            },
            bundle: OpsBundle {
                max_mb: 64,
                keep: 5,
            },
            workers: None,
            media: Vec::new(),
        };
        let serialized = toml::to_string(&m).unwrap();
        let back: OpsManifest = toml::from_str(&serialized).unwrap();
        assert_eq!(back.doctor.min_free_gb_or(), 1);
        assert_eq!(back.doctor.warn_free_gb_or(), 7);
        assert_eq!(back.bundle.max_mb, 64);
        assert_eq!(back.bundle.keep, 5);
        assert!(back.media.is_empty());
    }

    // ── `[[media]]` (issue #884 gap 2) ──────────────────────────────────

    fn media_entry(domain: &str, provider: &str, bucket: &str) -> OpsMediaDomain {
        OpsMediaDomain {
            domain: domain.to_string(),
            provider: provider.to_string(),
            bucket: bucket.to_string(),
            endpoint: None,
            region: None,
        }
    }

    #[test]
    fn media_section_absent_by_default_and_omitted_when_empty() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert!(
            m.media.is_empty(),
            "legacy manifests without [[media]] must parse unchanged"
        );
        let serialized = toml::to_string(&m).unwrap();
        assert!(
            !serialized.contains("media"),
            "empty media must not appear in serialized manifests: {serialized}"
        );
    }

    #[test]
    fn media_entries_parse_and_roundtrip() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }

[[media]]
domain = "assets"
provider = "s3"
bucket = "media"
endpoint = "http://127.0.0.1:9000"
region = "us-east-1"

[[media]]
domain = "billing"
provider = "r2"
bucket = "billing-media"
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(m.media.len(), 2);
        assert_eq!(m.media[0].domain, "assets");
        assert_eq!(m.media[0].provider, "s3");
        assert_eq!(m.media[0].bucket, "media");
        assert_eq!(
            m.media[0].endpoint.as_deref(),
            Some("http://127.0.0.1:9000")
        );
        assert_eq!(m.media[0].region.as_deref(), Some("us-east-1"));
        // r2 carries no endpoint/region — the sweep resolves them from the
        // environment/CLI the same way the generated adapter does.
        assert_eq!(m.media[1].provider, "r2");
        assert!(m.media[1].endpoint.is_none() && m.media[1].region.is_none());

        let serialized = toml::to_string(&m).unwrap();
        let back: OpsManifest = toml::from_str(&serialized).unwrap();
        assert_eq!(back.media, m.media);
        assert!(
            serialized.contains("[[media]]"),
            "media entries serialize as an array of tables: {serialized}"
        );
    }

    #[test]
    fn media_supabase_entry_parses_without_store_fields() {
        let raw = r#"
app_name = "demo-app"
database.api = { host = "localhost", port = 5432, user = "u", password = "p", database = "postgres" }

[[media]]
domain = "common"
provider = "supabase"
bucket = "media"
"#;
        let m: OpsManifest = toml::from_str(raw).unwrap();
        assert_eq!(m.media, vec![media_entry("common", "supabase", "media")]);
    }
}
