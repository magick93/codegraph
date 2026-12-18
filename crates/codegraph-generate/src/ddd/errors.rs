use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::ProjectConfig;
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{DomainGenerator, DomainGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;
use codegraph_naming;

#[derive(Debug, Serialize)]
pub struct ErrorDef {
    pub code: String,
    pub description: String,
    pub http_status: i32,
    pub variant_name: String,
    /// The declared payload fields (DD7, issue #665) — the generated
    /// variant carries them as named fields, and the 4xx body surfaces
    /// them through the error envelope's `details` entries.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<ErrorFieldDef>,
}

/// One payload field of a declared error (DD7, issue #665), resolved to
/// the Rust type the generated variant carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorFieldDef {
    /// The field name as declared (also the `details` entry's `field`).
    pub name: String,
    /// The resolved Rust type (primitive mapping, codelist enum, or the
    /// entity-ref `Uuid` slot).
    pub rust_type: String,
    /// `true` for an optional (`0..1`) field.
    pub optional: bool,
}

/// Resolve one declared error's payload fields to Rust types (DD7,
/// issue #665). Closed subset, the #517 slot posture: primitives map like
/// the action-body plane (the shared `body_lower` mapping, so the two
/// planes cannot drift), enums map onto `crate::codelist::{Enum}` BY NAME
/// and class references take the `{Class}Id` `Uuid` slot — neither is
/// membership-verified here (the function has no graph access; the pinned
/// compiler guarantees every mox enum bridges to a codelist, so the
/// unverified-name class is reachable only from a stale/hand-built graph,
/// where the emitted `errors.rs` fails to compile — the compile pin
/// arbitrates). Every other slot type (collections, wraps datatypes, DTO
/// boundaries, unresolvable payloads) IS a NAMED refusal — never a silent
/// widening.
pub fn error_field_defs(
    error_name: &str,
    params: &[codegraph_core::types::DddParam],
) -> std::result::Result<Vec<ErrorFieldDef>, String> {
    use crate::ddd::signature::signature_type;
    let mut out = Vec::with_capacity(params.len());
    for param in params {
        let slot = signature_type(&param.type_json);
        let refused = |why: String| {
            Err(format!(
                "declared error `{error_name}`: payload field `{}` is {}, \
                 which the generated `{error_name}` variant cannot carry \
                 (primitives, codelist enums, and class references only)",
                param.name, why
            ))
        };
        let type_ref = match &slot {
            crate::ddd::signature::DddSignatureType::Domain(type_ref) => type_ref,
            other => return refused(other.describe()),
        };
        // The body plane's strict mapping first (primitives + the named
        // family); the error-payload plane WIDENS it with the two modeled
        // slots the #517 rules resolve — codelist enums take the generated
        // enum, class references take the `{Class}Id` Uuid slot. The
        // action-body plane keeps refusing both (bodies bind primitives
        // only), so this widening never leaks into it.
        let base = match crate::ddd::body_lower::payload_field_rust_type(type_ref) {
            Some(rust_type) => rust_type,
            None => match type_ref {
                phero_ir::TypeRef::Enum { name, .. } => {
                    let short = name.rsplit("::").next().unwrap_or(name);
                    format!(
                        "crate::codelist::{}",
                        codegraph_naming::to_pascal_case(short)
                    )
                }
                phero_ir::TypeRef::Class { .. } => "uuid::Uuid".to_string(),
                _ => return refused(slot.describe()),
            },
        };
        let multiplicity = param
            .multiplicity
            .as_ref()
            .and_then(|json| serde_json::from_value::<phero_ir::Multiplicity>(json.clone()).ok());
        let (rust_type, optional) = match &multiplicity {
            None => (base.clone(), false),
            Some(multiplicity) => {
                if multiplicity.upper != phero_ir::Upper::Finite(1) {
                    return refused("a collection".to_string());
                }
                if multiplicity.lower == 0 {
                    (format!("Option<{base}>"), true)
                } else {
                    (base.clone(), false)
                }
            }
        };
        out.push(ErrorFieldDef {
            name: param.name.clone(),
            rust_type,
            optional,
        });
    }
    Ok(out)
}

/// The declared (graph-seeded) error variants of one domain, exactly as the
/// generated `{Domain}Error` enum carries them: `domains.toml`-scoped
/// domains' `common` definitions plus the domain's own, PascalCase-mapped,
/// with the template's always-emitted built-ins filtered out and
/// first-wins deduped by variant.
///
/// Shared by the emitter below and the #662 statement-body raise lowering —
/// a raise must name a variant the generated enum actually HAS, so the two
/// planes cannot drift.
pub async fn declared_error_defs(db: &dyn GraphQuerier, domain: &str) -> Result<Vec<ErrorDef>> {
    let all_errors = db.get_error_definitions().await.map_err(|e| {
        crate::error::Error::Config(format!("failed to query error definitions: {e}"))
    })?;

    let mut seen_codes: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Variants the template always emits itself — graph-seeded built-ins
    // (e.g. domain="common" Conflict/NotFound from the metamodel ingest)
    // must not duplicate them (E0428).
    const TEMPLATE_BUILTIN_VARIANTS: [&str; 5] = [
        "Conflict",
        "NotFound",
        "Forbidden",
        "Unprocessable",
        "InternalError",
    ];
    let mut domain_errors: Vec<ErrorDef> = all_errors
        .iter()
        .filter(|e| e.domain.as_deref() == Some(domain) || e.domain.as_deref() == Some("common"))
        .filter_map(|e| {
            let normalized = e.code.replace(['-', ' '], "_");
            let variant_name = codegraph_naming::to_pascal_case(&normalized);
            if TEMPLATE_BUILTIN_VARIANTS.contains(&variant_name.as_str()) {
                return None;
            }
            if seen_codes.insert(variant_name.clone()) {
                Some(ErrorDef {
                    code: e.code.clone(),
                    description: e.description.clone(),
                    http_status: e.http_status,
                    variant_name,
                    fields: Vec::new(),
                })
            } else {
                None
            }
        })
        .collect();

    // DD7 (issue #665): the `.ddd` declared error vocabulary folds in
    // BEHIND the config-seeded definitions. A domains.toml override keyed
    // by the declared name keeps its description/status and adopts the
    // model's payload fields; a declaration no config entry names
    // generates as a default-422 variant with the declared name as the
    // envelope code. Prelude names cannot be shadowed: the built-in
    // filter above holds for both sources.
    let models = db
        .get_ddd_models()
        .await
        .map_err(|e| crate::error::Error::Config(format!("failed to query ddd models: {e}")))?;
    for model in &models {
        // The modules whose errors this domain carries. First the module
        // NAMED like the domain (the historical arm — its order is kept, so
        // existing output does not move), then every other module that
        // designs an entity living in this domain. A `.ddd` module is a
        // grouping inside the application, not a domain (crewbase#101): a
        // `module requests` over the `leave` package raises its module-scope
        // errors in the `leave` domain.
        let mut hosting_modules: Vec<&codegraph_core::types::DddModuleNode> =
            model.modules.iter().filter(|m| m.name == domain).collect();
        // pherolang#473 (DDD.md rule 21, "Attachment"): application-scope
        // errors belong to the design APPLICATION, never to a domain
        // package — so this domain also carries them when it hosts an entity
        // the application designs (a `desk` module over a `support` package:
        // the entity lives in the `support` domain, and its raises must
        // resolve there).
        let mut hosts_designed_entity = false;
        for design in &model.designs {
            let Some(title) = design.resolved_title.as_deref() else {
                continue;
            };
            let in_domain = db
                .get_schema(title)
                .await
                .ok()
                .flatten()
                .is_some_and(|schema| schema.domain.as_deref() == Some(domain));
            if !in_domain {
                continue;
            }
            hosts_designed_entity = true;
            if let Some(module) = model.modules.iter().find(|m| m.name == design.module)
                && !hosting_modules.iter().any(|m| m.name == module.name)
            {
                hosting_modules.push(module);
            }
        }
        let application_errors: &[codegraph_core::types::DddErrorDecl] =
            if !hosting_modules.is_empty() || hosts_designed_entity {
                &model.application.errors
            } else {
                &[]
            };
        let module_errors: Vec<&codegraph_core::types::DddErrorDecl> = hosting_modules
            .iter()
            .flat_map(|m| m.errors.iter())
            .collect();
        for decl in application_errors.iter().chain(module_errors) {
            let variant_name = codegraph_naming::to_pascal_case(&decl.name);
            if TEMPLATE_BUILTIN_VARIANTS.contains(&variant_name.as_str()) {
                continue;
            }
            let fields =
                error_field_defs(&decl.name, &decl.fields).map_err(crate::error::Error::Config)?;
            if let Some(existing) = domain_errors
                .iter_mut()
                .find(|e| e.variant_name == variant_name)
            {
                // A domains.toml override authored this variant: keep its
                // description/status, adopt the model's payload fields.
                // Two DECLARATIONS colliding on one variant name (two
                // applications hosting modules in one domain — names are
                // application-wide unique upstream, not globally) resolve
                // last-wins by readback order; warn so the collision is
                // visible (issue #665 review N2 — the ordering.rs
                // precedent).
                if !existing.fields.is_empty()
                    && existing.fields != fields
                    && existing.code == codegraph_naming::to_snake_case(&decl.name).to_uppercase()
                {
                    tracing::warn!(
                        domain = %domain,
                        variant = %variant_name,
                        "declared error `{}` collides across applications in domain `{domain}` — the last-read declaration's payload wins",
                        decl.name
                    );
                }
                existing.fields = fields;
                continue;
            }
            domain_errors.push(ErrorDef {
                code: codegraph_naming::to_snake_case(&decl.name).to_uppercase(),
                description: decl
                    .description
                    .clone()
                    .unwrap_or_else(|| decl.name.clone()),
                http_status: 422,
                variant_name,
                fields,
            });
        }
    }

    // Deterministic output: the graph query's row order is not guaranteed,
    // so sort after dedup and after the DD7 fold (keeping the first-wins
    // semantics above).
    domain_errors.sort_by(|a, b| a.code.cmp(&b.code));
    Ok(domain_errors)
}

#[derive(Debug, Serialize)]
pub struct ErrorContext {
    pub domain: String,
    pub errors: Vec<RenderedError>,
    /// A versioned entity lives in the domain (issue #1091): the enum
    /// carries `PreconditionFailed` (412) for a stale `If-Match`.
    pub optimistic_lock: bool,
}

/// One [`ErrorDef`] with its template fragments pre-rendered (issue #665):
/// the payload-field variant block and the `{ .. }`-aware match arms are
/// built in Rust so the template stays one line per fragment — no Tera
/// whitespace leakage, and unit variants render BYTE-IDENTICAL to the
/// pre-#665 template.
#[derive(Debug, Serialize)]
pub struct RenderedError {
    #[serde(flatten)]
    pub def: ErrorDef,
    /// The full enum-variant fragment (`PaymentDeclined {` fields `},` or
    /// `PaymentDeclined,`), rendered at the template's 4-space indent.
    pub variant_decl: String,
    /// The `code()` match arm (`Self::X { .. } => "CODE",`).
    pub code_arm: String,
    /// The `http_status()` match arm.
    pub status_arm: String,
}

fn render_error(def: ErrorDef) -> RenderedError {
    let (pattern, variant_decl) = if def.fields.is_empty() {
        (def.variant_name.clone(), format!("{},", def.variant_name))
    } else {
        let fields = def
            .fields
            .iter()
            // The declared name (`ticketNo`) stays the envelope's `field`; the
            // Rust field is its snake_case identifier.
            .map(|field| {
                format!(
                    "        {}: {},",
                    codegraph_naming::escape_rust_keyword(&codegraph_naming::to_snake_case(
                        &field.name
                    )),
                    field.rust_type
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        (
            format!("{} {{ .. }}", def.variant_name),
            format!("{} {{\n{fields}\n    }},", def.variant_name),
        )
    };
    let self_pattern = format!("Self::{pattern}");
    RenderedError {
        variant_decl,
        code_arm: format!("{self_pattern} => \"{}\",", def.code),
        status_arm: format!(
            "{self_pattern} => StatusCode::from_u16({}).unwrap(),",
            def.http_status
        ),
        def,
    }
}

pub struct ErrorGenerator {
    output_dir: PathBuf,
}

impl ErrorGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
        }
    }
}

#[async_trait]
impl DomainGenerator for ErrorGenerator {
    fn kind(&self) -> DomainGeneratorKind {
        DomainGeneratorKind::Errors
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        domain: &str,
        entity_titles: &[String],
        config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        // One derivation, shared with the #662 statement-body raise lowering
        // (a raise must name a variant the emitted enum actually carries).
        let domain_errors = declared_error_defs(db, domain).await?;

        // Always emit errors.rs — command/handler templates import the domain
        // error enum unconditionally. With no definitions the enum only
        // carries InternalError, which still compiles.
        let mut optimistic_lock = false;
        for title in entity_titles {
            if crate::lifecycle::EntityLifecycle::resolve(db, config, domain, title)
                .await?
                .optimistic_lock
            {
                optimistic_lock = true;
                break;
            }
        }
        let ctx = ErrorContext {
            domain: domain.to_string(),
            errors: domain_errors.into_iter().map(render_error).collect(),
            optimistic_lock,
        };

        let content = render_template_with_project(tera, "ddd/errors.tera", &ctx, project)?;
        Ok(vec![GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("domain")
                .join(domain)
                .join("errors.rs"),
            content,
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::mock::MockEngine;
    use codegraph_core::traits::GraphIngestor;
    use codegraph_core::types::{
        DddApplicationNode, DddDesignFlags, DddDesignNode, DddErrorDecl, DddModelGraph,
        DddModuleNode, SchemaNode,
    };

    fn schema(title: &str, domain: &str) -> SchemaNode {
        SchemaNode {
            schema_id: format!("{domain}/{title}"),
            title: title.to_string(),
            description: None,
            schema_type: "object".to_string(),
            classification: "entity".to_string(),
            domain: Some(domain.to_string()),
            namespace: None,
            rel_path: format!("{domain}/{title}.json"),
            name: title.to_string(),
            table_name: None,
            api_path_segment: codegraph_naming::to_snake_case(title),
            parent_schema: None,
            is_entity: true,
            is_codelist: false,
            is_primitive_wrapper: false,
            has_all_of: false,
            has_one_of: false,
            has_any_of: false,
            has_definitions: false,
            custom_annotations: Default::default(),
            access: None,
            annotations: None,
        }
    }

    fn error(name: &str) -> DddErrorDecl {
        DddErrorDecl {
            name: name.to_string(),
            description: None,
            fields: Vec::new(),
        }
    }

    fn module(name: &str, errors: &[&str]) -> DddModuleNode {
        DddModuleNode {
            application: "Leave".to_string(),
            name: name.to_string(),
            ordinal: 0,
            errors: errors.iter().map(|e| error(e)).collect(),
        }
    }

    fn design(module: &str, title: &str) -> DddDesignNode {
        DddDesignNode {
            application: "Leave".to_string(),
            module: module.to_string(),
            class: title.to_string(),
            resolved_title: Some(title.to_string()),
            stereotype: "entity".to_string(),
            is_abstract: false,
            flags: DddDesignFlags::default(),
            machine_json: None,
            machine_ir_json: None,
            machine_provenance_json: None,
            child_operations: Vec::new(),
            aggregate_boundary: None,
            invariants: Vec::new(),
            ordinal: 0,
            lifecycle: None,
        }
    }

    /// `leave.ddd` declares `module requests` and `module balances` over the
    /// `leave` package (crewbase#101): a `.ddd` module is a grouping, not a
    /// domain. Module-scope errors must reach the domain hosting the
    /// module's designed entities, and stay out of unrelated domains.
    fn engine() -> MockEngine {
        let db = MockEngine::builder()
            .with_schema(schema("LeaveRequest", "leave"))
            .with_schema(schema("Worker", "core"))
            .build();
        let graph = DddModelGraph {
            source_path: "leave.ddd".to_string(),
            application: DddApplicationNode {
                name: "Leave".to_string(),
                base: None,
                source_path: "leave.ddd".to_string(),
                errors: vec![error("LeaveClosed")],
                decision_models: Vec::new(),
            },
            modules: vec![
                module("requests", &["InsufficientBalance"]),
                module("people", &["WorkerInactive"]),
            ],
            designs: vec![
                design("requests", "LeaveRequest"),
                design("people", "Worker"),
            ],
            repositories: Vec::new(),
            services: Vec::new(),
            searches: Vec::new(),
            dto_shapes: Vec::new(),
        };
        futures::executor::block_on(async {
            db.ingest_ddd_model(&graph).await.unwrap();
        });
        db
    }

    fn variants(defs: &[ErrorDef]) -> Vec<&str> {
        defs.iter().map(|d| d.variant_name.as_str()).collect()
    }

    #[tokio::test]
    async fn module_errors_fold_into_the_domain_hosting_the_modules_entities() {
        let db = engine();
        let leave = declared_error_defs(&db, "leave").await.unwrap();
        assert_eq!(
            variants(&leave),
            vec!["InsufficientBalance", "LeaveClosed"],
            "the `requests` module designs `LeaveRequest` (domain `leave`)"
        );
        let core = declared_error_defs(&db, "core").await.unwrap();
        assert_eq!(
            variants(&core),
            vec!["LeaveClosed", "WorkerInactive"],
            "the `people` module designs `Worker` (domain `core`)"
        );
        let payroll = declared_error_defs(&db, "payroll").await.unwrap();
        assert!(
            payroll.is_empty(),
            "a domain hosting none of the application's entities carries none of its errors: {:?}",
            variants(&payroll)
        );
    }
}
