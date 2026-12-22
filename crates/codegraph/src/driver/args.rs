//! The driver's public argument structures. `RunArgs` is consumed by the
//! generated `{name}-graph` wrapper binaries, so its shape is a public API
//! (issue #348 drift detection keys on [`run_args_fields`]).
//!
//! Since issue #885 `RunArgs` is grouped: the two required paths sit at the
//! top, and every optional input lives in the group of the stage that reads
//! it — [`SourceArgs`] (what the run ingests), [`GenerationArgs`] (how it
//! renders) and [`ExecutionArgs`] (which profile, and what runs around
//! generation). Each group has a `Default`, and [`RunArgs::new`] fills all
//! three, so a caller sets only the inputs it has.

use std::path::{Path, PathBuf};

/// One [`RunArgs`] input: the group it belongs to (`None` for a top-level
/// field) and its field name. [`run_args_fields`] lists them all, in
/// declaration order — the wrapper drift contract (issue #348).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunArgsField {
    /// The `RunArgs` field holding the group (`"sources"`, `"generation"`,
    /// `"execution"`), or `None` for a top-level field.
    pub group: Option<&'static str>,
    /// The field name (unique across all groups).
    pub name: &'static str,
}

impl RunArgsField {
    /// The field's path in a `RunArgs` literal: `sources.mox_files`, or
    /// `config_path` for a top-level field.
    pub fn path(&self) -> String {
        match self.group {
            Some(group) => format!("{group}.{}", self.name),
            None => self.name.to_owned(),
        }
    }

    /// The wrapper CLI flag that feeds the field (`--mox-files`).
    pub fn flag(&self) -> String {
        format!("--{}", self.name.replace('_', "-"))
    }
}

/// Declares [`RunArgs`], its group structs, and beside them the
/// [`RunArgsField`] list in declaration order (issues #348 + #885). One
/// declaration feeds all of them, so the list cannot drift from the structs
/// and nothing is parsed at run time.
///
/// Syntax: the top-level fields first, then one `group` section per group:
/// `group <field docs> <field>: <struct attrs> struct <Name> { <fields> }`.
macro_rules! run_args {
    (
        $(#[$rmeta:meta])*
        pub struct RunArgs<'a> {
            $( $(#[$tmeta:meta])* pub $tfield:ident : $tty:ty, )*
            $(
                group
                $(#[$gmeta:meta])*
                $gfield:ident :
                $(#[$smeta:meta])*
                struct $gname:ident {
                    $( $(#[$meta:meta])* pub $field:ident : $ty:ty ),+ $(,)?
                }
            )*
        }
    ) => {
        $(#[$rmeta])*
        pub struct RunArgs<'a> {
            $( $(#[$tmeta])* pub $tfield: $tty, )*
            $( $(#[$gmeta])* pub $gfield: $gname<'a>, )*
        }

        $(
            $(#[$smeta])*
            pub struct $gname<'a> {
                $( $(#[$meta])* pub $field: $ty, )+
            }
        )*

        /// Every [`RunArgs`] input, in declaration order (issue #348).
        const RUN_ARGS_FIELDS: &[RunArgsField] = &[
            $( RunArgsField { group: None, name: stringify!($tfield) }, )*
            $( $( RunArgsField { group: Some(stringify!($gfield)), name: stringify!($field) }, )+ )*
        ];
    };
}

run_args! {
    /// Arguments for the full pipeline (`run`): ingest the model sources
    /// (mox-first, then JSON schemas), classify, then run all generators.
    #[derive(Debug)]
    pub struct RunArgs<'a> {
        /// `domains.toml`.
        pub config_path: &'a Path,
        /// The output directory the generated tree is written to.
        pub output: &'a Path,

        group
        /// The model and design files the run ingests.
        sources:
        /// The model and design inputs a run ingests (issue #885). The
        /// driver threads this group through the graph-cache inputs hash and
        /// the ingest passes as it is.
        #[derive(Debug, Default, Clone, Copy)]
        struct SourceArgs {
            /// JSON schema directory. Optional when `mox_files` is provided
            /// (mox-first, issue #231); schemas-only runs are deprecated as the
            /// primary model source but keep identical behavior.
            pub schemas: Option<&'a Path>,
            /// classifier.toml path. Required when `schemas` is provided;
            /// optional otherwise (an empty config is used). In a mox- or
            /// rosetta-only run its `[[composite_ranges]]` still apply.
            pub classifier: Option<&'a Path>,
            /// pherolang `.mox` domain model files to compile in-process and ingest
            /// into the graph (vocabularies with facets, class operations, derived
            /// features). Absent/empty = no mox ingest, generators unchanged.
            pub mox_files: &'a [PathBuf],
            /// Rosetta (Rune DSL) `.rosetta` model files, bridged into the graph
            /// data plane (issue #256). Ingested after mox and BEFORE the JSON
            /// schema pass; bridged titles join the schema pass's skip-set.
            pub rosetta_files: &'a [PathBuf],
            /// pherolang `.ddd` design files (issue #449), compiled against their
            /// imported `.mox` domains and ingested as the DDD design plane
            /// (designs/repositories/services/searches). Absent/empty = no design
            /// ingest, generators unchanged.
            pub ddd_files: &'a [PathBuf],
            /// pherolang `.evt` event-contract files (issue #454), compiled against
            /// their imported `.mox` domains and ingested as the events plane
            /// (events/channels/subscriptions). Absent/empty = no event ingest,
            /// generators unchanged.
            pub evt_files: &'a [PathBuf],
            /// pherolang `.deploy` deployment files (pherolang #49), compiled against
            /// their imported `.ddd` designs and `.ifml` flows and ingested as the
            /// deployment plane (applications/profiles/deployments). Absent/empty =
            /// no deployment ingest, generators unchanged.
            pub deploy_files: &'a [PathBuf],
            /// pherolang `.actor` / `.json` actor-policy files (issue #236),
            /// ingested as the authorization plane with no `.ifml` involved
            /// (Pass actors). An explicit file that is missing or fails to
            /// compile is a hard error. Absent/empty = no standalone policy.
            pub actor_files: &'a [PathBuf],
            /// IFML flow files.
            pub ifml_files: &'a [PathBuf],
            /// OpenAPI documents.
            pub openapi_files: &'a [PathBuf],
        }

        group
        /// How the generators render.
        generation:
        /// The rendering inputs: templates, IFML targets and mappings, ux
        /// rules and the integration plane (issue #885).
        #[derive(Debug, Default, Clone, Copy)]
        struct GenerationArgs {
            /// Additional template directories; later ones shadow earlier ones
            /// and the built-ins.
            pub template_dir: &'a [PathBuf],
            /// IFML framework targets (e.g. "svelte").
            pub ifml_framework: &'a [String],
            /// Optional `ifml-components.toml` mapping IFML components to
            /// handcrafted framework components. Absent = all built-in templates.
            pub ifml_components: Option<&'a Path>,
            /// Built-in IFML design-system pack name (e.g. "shadcn-svelte").
            /// Overrides the profiles.toml `ifml_design_system` feature. Project
            /// `ifml_components` entries take precedence over pack entries.
            pub ifml_design_system: Option<&'a str>,
            /// Optional `ux-rules.toml` (issue #293). Rules shadow the built-in
            /// `ux-default` pack. Overrides the profiles.toml `ux_rules` feature.
            pub ux_rules: Option<&'a Path>,
            /// Optional `extension-points.toml`.
            pub extension_points_path: Option<&'a Path>,
            /// Integration catalog manifest files (issue #552). When non-empty the
            /// integration tables generator additionally emits
            /// `0010_integration_catalog_seed.sql` (catalog rows + optional demo
            /// installations). Requires `extension_points_path`.
            pub integration_manifests: &'a [PathBuf],
        }

        group
        /// Which profile runs, and what runs around generation.
        execution:
        /// The profile selection and the steps around generation (issue #885).
        /// `Default` selects the `default` profile.
        #[derive(Debug, Clone)]
        struct ExecutionArgs {
            /// The profiles.toml profile to run (`default` by default).
            pub profile_name: &'a str,
            /// An optional profile variant.
            pub variant: Option<&'a str>,
            /// profiles.toml path; `profiles.toml` in the working directory
            /// when absent.
            pub profiles_config_path: Option<PathBuf>,
            /// Git rev to pin in generated Cargo.toml codegraph deps. When None the
            /// driver falls back to `git rev-parse HEAD` of the current directory.
            pub codegraph_rev: Option<String>,
            /// Skip the profile's post-generation scripts.
            pub no_post_gen: bool,
            /// Post-generate compile gate (issue #336): when true, run `cargo
            /// check` over `<output>/Cargo.toml` after generation and fail the run
            /// when it fails. Defaults to false — no cargo invocation.
            pub check: bool,
        }
    }
}

impl SourceArgs<'_> {
    /// At least one model source is required (mox-first, issue #231).
    pub(super) fn require_model_source(&self) -> crate::error::Result<()> {
        if self.schemas.is_none() && self.mox_files.is_empty() && self.rosetta_files.is_empty() {
            return Err(crate::error::Error::Config(
                "no model source: provide --mox-files or --rosetta-files (primary) or --schemas"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

impl<'a> RunArgs<'a> {
    /// The required paths with every group at its default: no model
    /// sources, built-in templates, the `default` profile. Set the inputs a
    /// run has with struct-update syntax
    /// (`RunArgs { sources: SourceArgs { mox_files: &m, ..Default::default() }, ..RunArgs::new(c, o) }`).
    pub fn new(config_path: &'a Path, output: &'a Path) -> Self {
        Self {
            config_path,
            output,
            sources: SourceArgs::default(),
            generation: GenerationArgs::default(),
            execution: ExecutionArgs::default(),
        }
    }
}

impl Default for ExecutionArgs<'_> {
    fn default() -> Self {
        Self {
            profile_name: "default",
            variant: None,
            profiles_config_path: None,
            codegraph_rev: None,
            no_post_gen: false,
            check: false,
        }
    }
}

/// Every [`RunArgs`] input, in declaration order — the single source of
/// truth for wrapper drift detection (issue #348). Generated by the same
/// macro invocation that declares the structs (issue #885), so the list
/// cannot disagree with them. The init contract test (`wrapper_drift_tests`)
/// asserts the rendered wrapper sets every field in its group, and doctor
/// diffs existing wrappers against this list.
pub fn run_args_fields() -> &'static [RunArgsField] {
    RUN_ARGS_FIELDS
}

/// Arguments for the IFML-only UI generation path (`ifml_generate`).
pub struct IfmlGenerateArgs<'a> {
    pub config_path: &'a Path,
    pub output: &'a Path,
    pub ifml_files: &'a [PathBuf],
    /// Standalone actor-policy files (issue #236) — a policy without views is
    /// legitimate (`policy_rls`, the IFML guards read the graph).
    pub actor_files: &'a [PathBuf],
    /// Optional JSON schema directory — enables entity resolution enrichment.
    pub schemas: Option<&'a Path>,
    /// Path to classifier.toml (required only with `schemas`).
    pub classifier: Option<&'a Path>,
    /// IFML framework targets (e.g. "svelte", "react"). Empty defaults to svelte.
    pub frameworks: &'a [String],
    /// Optional path to profiles.toml.
    pub profiles_config_path: Option<PathBuf>,
    pub template_dir: &'a [PathBuf],
    /// Optional `ifml-components.toml` mapping IFML components to
    /// handcrafted framework components. Absent = all built-in templates.
    pub ifml_components: Option<&'a Path>,
    /// Built-in IFML design-system pack name (e.g. "shadcn-svelte").
    /// Overrides the profiles.toml `ifml_design_system` feature. Project
    /// `ifml_components` entries take precedence over pack entries.
    pub ifml_design_system: Option<&'a str>,
    /// Optional `ux-rules.toml` (issue #293). Rules shadow the built-in
    /// `ux-default` pack. Overrides the profiles.toml `ux_rules` feature.
    pub ux_rules: Option<&'a Path>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_args_fields_lists_every_field_in_declaration_order() {
        // Issue #348: the wrapper contract test and the doctor drift check
        // both consume this list. Since #885 the macro derives it from the
        // struct declarations; this pin holds the groups, names and order.
        let paths: Vec<String> = run_args_fields().iter().map(RunArgsField::path).collect();
        assert_eq!(
            paths,
            vec![
                "config_path",
                "output",
                "sources.schemas",
                "sources.classifier",
                "sources.mox_files",
                "sources.rosetta_files",
                "sources.ddd_files",
                "sources.evt_files",
                "sources.deploy_files",
                "sources.actor_files",
                "sources.ifml_files",
                "sources.openapi_files",
                "generation.template_dir",
                "generation.ifml_framework",
                "generation.ifml_components",
                "generation.ifml_design_system",
                "generation.ux_rules",
                "generation.extension_points_path",
                "generation.integration_manifests",
                "execution.profile_name",
                "execution.variant",
                "execution.profiles_config_path",
                "execution.codegraph_rev",
                "execution.no_post_gen",
                "execution.check",
            ]
        );
    }

    #[test]
    fn field_names_are_unique_across_groups() {
        // The wrapper CLI flag is derived from the bare name, so two groups
        // must never share one.
        let mut names: Vec<&str> = run_args_fields().iter().map(|f| f.name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len());
    }

    #[test]
    fn new_fills_every_group_with_its_default() {
        let args = RunArgs::new(Path::new("domains.toml"), Path::new("out"));
        assert_eq!(args.execution.profile_name, "default");
        assert!(args.sources.mox_files.is_empty() && args.sources.schemas.is_none());
        assert!(args.generation.template_dir.is_empty());
        assert!(!args.execution.check && !args.execution.no_post_gen);
    }
}
