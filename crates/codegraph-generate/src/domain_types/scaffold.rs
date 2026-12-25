use crate::ProjectConfig;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use codegraph_type_contracts::RefClassificationKind;
use serde::Serialize;

use crate::GenerationEntry;
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};
use codegraph_config::DomainConfig;

/// `src/patch.rs` of the domain-types crate (issue #1056): the deserializer
/// behind a clearable update field's `Option<Option<T>>`. With
/// `#[serde(default)]` an absent key stays `None` (keep), and this maps a
/// present key — `null` included — to `Some(..)`, so `null` reads as
/// `Some(None)` (clear) and a value as `Some(Some(v))` (set).
pub const PATCH_FILE: &str = "\
//! Merge-patch helpers for update DTOs (issue #1056).
//! Generated crate — do not edit.

use serde::{Deserialize, Deserializer};

/// Deserialize a PRESENT key: `null` becomes `Some(None)` (clear), a value
/// `Some(Some(v))` (set). An absent key never reaches this function; the
/// field's `#[serde(default)]` leaves it `None` (keep).
pub fn some<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}
";

#[derive(Debug, Serialize)]
struct DomainModContext {
    domain: String,
    entities: Vec<DomainModEntity>,
    /// `pub mod mox_types;` — the domain carries mox operations or derived
    /// features (issue #508: the mirrors + `Resource` arena live there).
    has_mox_types: bool,
}

#[derive(Debug, Serialize)]
struct DomainModEntity {
    module_name: String,
}

#[derive(Debug, Serialize)]
struct EntityModContext {
    entity_name: String,
    has_create: bool,
    has_update: bool,
}

/// Generates scaffold files (`lib.rs`, per-domain `mod.rs`, per-entity `mod.rs`)
/// for the domain-types crate.
pub struct DomainTypesScaffoldGenerator {
    /// Base directory for domain-types/src output.
    ///
    /// In production this is `{workspace_root}/crates/domain-types/src`.
    /// In tests this should be a temp directory to avoid corrupting the real
    /// workspace source files.
    src_dir: PathBuf,
}

impl DomainTypesScaffoldGenerator {
    /// Creates a generator that writes output under `base_dir` (crate root), appending `src/` internally.
    /// Pass a `tempfile::tempdir()` path to avoid corrupting the real source when using a mock graph.
    pub fn new_with_base(base_dir: PathBuf) -> Self {
        Self {
            src_dir: base_dir.join("src"),
        }
    }
}

#[async_trait]
impl GlobalGenerator for DomainTypesScaffoldGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::DomainTypesScaffold
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        generation_order: &[GenerationEntry],
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let domains = entities_by_domain(db, config, generation_order).await;
        // DDD design surface (issue #449), loaded once: designs override the
        // per-entity operation set below in lockstep with the dto generator.
        let design_surface = crate::ddd::design::DddDesignSurface::from_graph(db).await?;
        let src_dir = &self.src_dir;
        remove_stale_entity_dirs(src_dir, &domains);

        let mut files = Vec::new();
        let mut uses_patch = false;

        // Mox surface per domain (issue #508): classes carrying operations
        // or derived features own a `mox_types` module (mirrors + the real
        // `Resource` arena).
        let mox_ops = db.get_mox_operations().await.unwrap_or_default();
        let mox_derived = db.get_mox_derived_features().await.unwrap_or_default();

        for (domain_name, entities) in &domains {
            let has_mox_types = entities.iter().any(|entity| {
                let title = &entity.schema_title;
                let matches = |class: &str| {
                    class == title.as_str()
                        || codegraph_naming::strip_suffix(title, &config.defaults.type_suffix)
                            == class
                };
                mox_ops.iter().any(|o| matches(&o.class))
                    || mox_derived.iter().any(|d| matches(&d.class))
            });
            let domain_mod_ctx = DomainModContext {
                domain: domain_name.clone(),
                entities: entities
                    .iter()
                    .map(|entity| DomainModEntity {
                        module_name: entity.module_name.clone(),
                    })
                    .collect(),
                has_mox_types,
            };
            let content = render_template_with_project(
                tera,
                "domain_types/domain_mod.tera",
                &domain_mod_ctx,
                project,
            )?;
            files.push(GeneratedFile {
                path: src_dir.join(domain_name).join("mod.rs"),
                content,
            });

            for entity in entities {
                // DDD design surface (issue #449): a design covering this
                // title overrides the operation set exactly as
                // `build_dto_context` does — a design without a repository
                // maps to an empty set, so no dto_create/dto_update modules
                // are declared for it. Without this, mod.rs declares modules
                // the dto generator intentionally skipped (E0583).
                let operations = crate::ddd::query::effective_operations(
                    db,
                    &design_surface,
                    config,
                    domain_name,
                    &entity.schema_title,
                )
                .await;

                // Issue #1056: an update DTO with a clearable field
                // deserializes it through `crate::patch::some`.
                if !uses_patch
                    && operations.iter().any(|op| op == "update")
                    && let Ok(ctx) = crate::ddd::dto::build_dto_context(
                        db,
                        &entity.schema_title,
                        domain_name,
                        config,
                    )
                    .await
                {
                    uses_patch = !ctx.clearable_update_fields.is_empty();
                }
                let entity_mod_ctx = EntityModContext {
                    entity_name: entity.rust_name.clone(),
                    has_create: operations.contains(&"create".to_string()),
                    has_update: operations.contains(&"update".to_string()),
                };

                let content = render_template_with_project(
                    tera,
                    "domain_types/entity_mod.tera",
                    &entity_mod_ctx,
                    project,
                )?;
                files.push(GeneratedFile {
                    path: src_dir
                        .join(domain_name)
                        .join(&entity.module_name)
                        .join("mod.rs"),
                    content,
                });
            }
        }

        self.emit_support_modules(src_dir);

        let modules = SharedModules::resolve(db, generation_order, uses_patch).await;
        if modules.ranges {
            files.push(GeneratedFile {
                path: src_dir.join("pg_range.rs"),
                content: crate::composite_range::codec_file(),
            });
        }
        if modules.patch {
            files.push(GeneratedFile {
                path: src_dir.join("patch.rs"),
                content: PATCH_FILE.to_string(),
            });
        }
        files.push(GeneratedFile {
            path: src_dir.join("lib.rs"),
            content: lib_file(
                &modules,
                &structured_re_exports(
                    &structured_types(db, generation_order).await,
                    &project.codegen.types_import_prefix,
                ),
                domains.iter().map(|(name, _)| name.as_str()).collect(),
            ),
        });

        // The Cargo.toml sits at the crate root (parent of src/).
        let cargo_toml = render_template_with_project(
            tera,
            "domain_types/cargo_toml.tera",
            &serde_json::json!({
                "has_machines": modules.machines,
                "has_machine_guards": modules.machine_guards,
            }),
            project,
        )?;
        files.push(GeneratedFile {
            path: src_dir.parent().unwrap().join("Cargo.toml"),
            content: cargo_toml,
        });

        Ok(files)
    }
}

/// One generated entity of a domain.
struct ScaffoldEntity {
    /// The graph's canonical PascalCase identifier (`rust_type_name`,
    /// acronym-safe). Never re-pascal-case it: that corrupts initialisms
    /// (LERRS -> Lerrs, US -> Us, W3C -> W3c), and the mod.rs re-export would
    /// disagree with the query_service struct names (E0432).
    rust_name: String,
    module_name: String,
    /// The operation override of a DDD design is looked up by title, exactly
    /// as the dto generator does it.
    schema_title: String,
}

/// The generated entities per domain, both in generation order, one per
/// module name.
async fn entities_by_domain(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    generation_order: &[GenerationEntry],
) -> Vec<(String, Vec<ScaffoldEntity>)> {
    let mut domains: Vec<(String, Vec<ScaffoldEntity>)> = Vec::new();
    for entry in generation_order {
        let stripped = config.defaults.strip_suffix(&entry.schema_title);
        let module_name = codegraph_naming::to_snake_case(&stripped);
        let index = match domains.iter().position(|(name, _)| *name == entry.domain) {
            Some(index) => index,
            None => {
                domains.push((entry.domain.clone(), Vec::new()));
                domains.len() - 1
            }
        };
        let entities = &mut domains[index].1;
        if entities.iter().any(|e| e.module_name == module_name) {
            continue;
        }

        // Sanitize to a PascalCase Rust identifier matching rust_type_name.
        // Naively pascal-casing the title is NOT enough for titles with
        // acronyms/hyphens (e.g. "...LER-RSType" -> "...Lerrs..." vs the
        // graph's canonical "...LERRS..."), which made this mod.rs re-export
        // disagree with the trait emitted by the query_service generator.
        // Prefer the graph's canonical name and fall back to the sanitized
        // title when the schema is absent (tests).
        let rust_name = db
            .get_schema_in_domain(&entry.schema_title, &entry.domain)
            .await
            .ok()
            .flatten()
            .map(|s| s.rust_type_name())
            .unwrap_or_else(|| codegraph_naming::to_pascal_case(&stripped));
        entities.push(ScaffoldEntity {
            rust_name,
            module_name,
            schema_title: entry.schema_title.clone(),
        });
    }
    domains
}

/// Removes entity directories that no longer appear in the generation order.
/// Previous pipeline runs may have written directories for entities that are
/// now classified differently (e.g. demoted to value objects). If left on
/// disk they cause the domain mod.rs to be out of sync with the actual entity
/// set.
fn remove_stale_entity_dirs(src_dir: &Path, domains: &[(String, Vec<ScaffoldEntity>)]) {
    for (domain_name, entities) in domains {
        let Ok(entries) = std::fs::read_dir(src_dir.join(domain_name)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if !path.is_dir() || entities.iter().any(|e| e.module_name == name) {
                continue;
            }
            tracing::debug!(
                domain = %domain_name,
                module = %name,
                path = %path.display(),
                "removing stale entity directory"
            );
            if let Err(e) = std::fs::remove_dir_all(&path) {
                tracing::warn!(
                    path = %path.display(),
                    "failed to remove stale entity directory: {e}"
                );
            }
        }
    }
}

/// The structured wrapper types used by generated entities. lib.rs re-exports
/// them locally (e.g. `pub use codegraph_type_contracts::IdentifierType;`), so
/// generated DTOs can write `use crate::IdentifierType;` when
/// `types_import_prefix = "crate"` in domains.toml, avoiding a direct
/// dependency on the codegraph crate name.
async fn structured_types(
    db: &dyn GraphQuerier,
    generation_order: &[GenerationEntry],
) -> BTreeSet<String> {
    let mut types = BTreeSet::new();
    for entry in generation_order {
        let Ok(props) = db.get_properties(&entry.schema_title).await else {
            continue;
        };
        for prop in &props {
            if matches!(
                prop.effective_kind(),
                Some(
                    RefClassificationKind::StructuredWrapper
                        | RefClassificationKind::PrimitiveWrapper
                )
            ) {
                types.extend(contract_type_name(&prop.rust_field_type()));
            }
        }
    }
    types
}

/// The type-contracts type a field's Rust type names, without its `Vec` or
/// `Option`; `None` for builtins, generics and qualified paths.
fn contract_type_name(rust_type: &str) -> Option<String> {
    const BUILTINS: [&str; 12] = [
        "serde_json::Value",
        "String",
        "bool",
        "f64",
        "i64",
        "i32",
        "i16",
        "u64",
        "u32",
        "Decimal",
        "NaiveDate",
        "DateTime",
    ];
    let unwrap = |ty: &str, wrapper: &str| -> String {
        ty.strip_prefix(wrapper)
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or(ty)
            .to_string()
    };
    let ty = unwrap(&unwrap(rust_type, "Vec<"), "Option<");
    let is_contract = !ty.is_empty()
        && !BUILTINS.contains(&ty.as_str())
        && !ty.contains('<')
        && !ty.contains("::");
    is_contract.then_some(ty)
}

fn structured_re_exports(types: &BTreeSet<String>, prefix: &str) -> String {
    if types.is_empty() {
        return String::new();
    }
    let exports: String = types
        .iter()
        .map(|ty| format!("pub use {prefix}::{ty};\n"))
        .collect();
    format!("\n// --- STRUCTURED WRAPPER RE-EXPORTS ---\n{exports}")
}

/// Which optional modules of the crate this run needs.
struct SharedModules {
    /// Modeled DTO boundaries (DD3, issue #667) live in `src/dto/`; the
    /// boundary generator writes the module files, lib.rs declares the index.
    dto: bool,
    /// Machine kernel (issue #815) lives in `src/machines/`; the kernel
    /// generator writes the module + data files, lib.rs declares the
    /// module and Cargo.toml gates the restingstate-core dep. Effective
    /// presence (issue #818): the artifact IR of a referenced machine
    /// or the mirror of an inline one — the lowering is total.
    machines: bool,
    /// The guard seam (issue #816): any machine IR naming a guard needs
    /// the workflow crate in the domain-types Cargo.toml (the generated
    /// dispatch implements its `MachineGuards` trait).
    machine_guards: bool,
    /// The composite-range codec (issue #1053) lives in `src/pg_range.rs`:
    /// one copy the app and every worker crate import through this
    /// crate. Declared and emitted only when some entity stores a range.
    ranges: bool,
    /// The merge-patch helper (issue #1056) lives in `src/patch.rs`,
    /// declared only when some update DTO carries a clearable field.
    patch: bool,
}

impl SharedModules {
    async fn resolve(
        db: &dyn GraphQuerier,
        generation_order: &[GenerationEntry],
        patch: bool,
    ) -> Self {
        let models = db.get_ddd_models().await.unwrap_or_default();
        let mut designs = models.iter().flat_map(|m| &m.designs);
        let titles: Vec<String> = generation_order
            .iter()
            .map(|e| e.schema_title.clone())
            .collect();
        Self {
            dto: models.iter().any(|m| !m.dto_shapes.is_empty()),
            machines: designs.clone().any(crate::machines::design_has_machine),
            machine_guards: designs.any(|d| {
                d.machine_ir_json
                    .as_ref()
                    .is_some_and(|ir| !crate::machines::machine_guard_names(ir).is_empty())
            }),
            ranges: crate::composite_range::any_range_bounds(db, &titles).await,
            patch,
        }
    }
}

/// `lib.rs`: the hand-written modules, the optional ones this run needs and
/// the domain modules, sorted. `clippy::module_inception`: HR Open entity
/// names sometimes match their domain (e.g. screening::screening).
fn lib_file(
    modules: &SharedModules,
    structured_re_exports: &str,
    mut domains: Vec<&str>,
) -> String {
    let optional_mods: String = [
        (modules.dto, "dto"),
        (modules.machines, "machines"),
        (modules.ranges, "pg_range"),
        (modules.patch, "patch"),
    ]
    .iter()
    .filter(|(needed, _)| *needed)
    .map(|(_, name)| format!("pub mod {name};\n"))
    .collect();
    domains.sort();
    let domain_mods: String = domains.iter().map(|d| format!("pub mod {d};\n")).collect();
    format!(
        "// Generated crate — do not edit.\n\
         #![allow(clippy::module_inception)]\n\
         \n\
         pub mod codelist;\n\
         pub mod context;\n\
         pub mod query;\n\
         {optional_mods}\
        \n\
        pub use context::{{SourceContext, SourceOrigin}};\n\
        pub use query::{{ListParams, PagedResult, QueryError, SortOrder}};\n\
        pub use serde_json;\
        {structured_re_exports}\n\
        \n\
        // --- GENERATED DOMAIN MODULES ---\n\
        {domain_mods}"
    )
}

impl DomainTypesScaffoldGenerator {
    /// Emit the support modules (`context.rs`, `query.rs`, `codelist/mod.rs`)
    /// declared by the generated lib.rs, but only when the target crate does
    /// not already provide hand-written versions — consumers may hand-write
    /// richer versions (e.g. extra `SourceOrigin` variants).
    fn emit_support_modules(&self, src_dir: &std::path::Path) {
        if !src_dir.join("context.rs").exists() {
            let _ = std::fs::create_dir_all(src_dir);
            let _ = std::fs::write(src_dir.join("context.rs"), GENERIC_CONTEXT_RS);
        }
        if !src_dir.join("query.rs").exists() {
            let _ = std::fs::create_dir_all(src_dir);
            let _ = std::fs::write(src_dir.join("query.rs"), GENERIC_QUERY_RS);
        }
        let codelist_mod = src_dir.join("codelist/mod.rs");
        if !codelist_mod.exists() {
            let _ = std::fs::create_dir_all(src_dir.join("codelist"));
            let _ = std::fs::write(
                codelist_mod,
                "//! Codelist enum re-exports.\n\
                 //! Generated by codegraph. DO NOT EDIT.\n\
                 \n",
            );
        }
    }
}

/// Generic `SourceContext`/`SourceOrigin` support module. Consumers may
/// replace it with hand-written variants (extra origins, etc.).
const GENERIC_CONTEXT_RS: &str = "// Generated by codegraph. DO NOT EDIT.\n\
use serde::{Deserialize, Serialize};\n\
\n\
/// Well-known mutation origins.\n\
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]\n\
pub enum SourceOrigin {\n\
    /// Normal API request.\n\
    Api,\n\
    /// Internal system process (e.g. scheduled job, migration).\n\
    System,\n\
    /// An origin not covered by the well-known variants.\n\
    Custom(String),\n\
}\n\
\n\
impl SourceOrigin {\n\
    pub fn as_str(&self) -> &str {\n\
        match self {\n\
            Self::Api => \"api\",\n\
            Self::System => \"system\",\n\
            Self::Custom(s) => s.as_str(),\n\
        }\n\
    }\n\
}\n\
\n\
impl std::fmt::Display for SourceOrigin {\n\
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n\
        f.write_str(self.as_str())\n\
    }\n\
}\n\
\n\
/// Identifies where a mutation originated — API, external system, or internal process.\n\
#[derive(Debug, Clone, Serialize, Deserialize)]\n\
pub struct SourceContext {\n\
    pub origin: SourceOrigin,\n\
    pub external_id: Option<String>,\n\
    pub external_ref: Option<String>,\n\
    pub idempotency_key: Option<String>,\n\
    pub external_timestamp: Option<chrono::DateTime<chrono::Utc>>,\n\
}\n\
\n\
impl SourceContext {\n\
    pub fn api() -> Self {\n\
        Self {\n\
            origin: SourceOrigin::Api,\n\
            external_id: None,\n\
            external_ref: None,\n\
            idempotency_key: None,\n\
            external_timestamp: None,\n\
        }\n\
    }\n\
\n\
    pub fn external(origin: SourceOrigin) -> Self {\n\
        Self {\n\
            origin,\n\
            external_id: None,\n\
            external_ref: None,\n\
            idempotency_key: None,\n\
            external_timestamp: None,\n\
        }\n\
    }\n\
\n\
    pub fn with_external_id(mut self, id: impl Into<String>) -> Self {\n\
        self.external_id = Some(id.into());\n\
        self\n\
    }\n\
\n\
    pub fn with_external_ref(mut self, r: impl Into<String>) -> Self {\n\
        self.external_ref = Some(r.into());\n\
        self\n\
    }\n\
\n\
    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Self {\n\
        self.idempotency_key = Some(key.into());\n\
        self\n\
    }\n\
\n\
    pub fn with_external_timestamp(mut self, ts: chrono::DateTime<chrono::Utc>) -> Self {\n\
        self.external_timestamp = Some(ts);\n\
        self\n\
    }\n\
}\n";

/// Generic query support module (ListParams/PagedResult/QueryError/SortOrder).
const GENERIC_QUERY_RS: &str = "// Generated by codegraph. DO NOT EDIT.\n\
use serde::{Deserialize, Serialize};\n\
\n\
#[derive(Debug, Clone, Serialize, Deserialize)]\n\
pub struct ListParams {\n\
    pub page: u64,\n\
    pub per_page: u64,\n\
    pub sort_by: Option<String>,\n\
    pub sort_order: Option<SortOrder>,\n\
    pub filter: Option<serde_json::Value>,\n\
}\n\
\n\
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]\n\
pub enum SortOrder {\n\
    Asc,\n\
    Desc,\n\
}\n\
\n\
#[derive(Debug, Clone, Serialize, Deserialize)]\n\
pub struct PagedResult<T> {\n\
    pub items: Vec<T>,\n\
    pub total: u64,\n\
    pub page: u64,\n\
    pub per_page: u64,\n\
}\n\
\n\
#[derive(Debug, thiserror::Error)]\n\
pub enum QueryError {\n\
    #[error(\"not found: {0}\")]\n\
    NotFound(String),\n\
    #[error(\"database: {0}\")]\n\
    Database(String),\n\
    #[error(\"internal: {0}\")]\n\
    Internal(#[from] Box<dyn std::error::Error + Send + Sync>),\n\
}\n\
\n\
impl Default for ListParams {\n\
    fn default() -> Self {\n\
        Self {\n\
            page: 1,\n\
            per_page: 20,\n\
            sort_by: None,\n\
            sort_order: None,\n\
            filter: None,\n\
        }\n\
    }\n\
}\n";
