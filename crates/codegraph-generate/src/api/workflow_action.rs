use crate::ProjectConfig;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

use super::api_model::resolve_path_segment;

#[derive(Debug, Serialize)]
pub struct WorkflowActionContext {
    pub entity_name: String,
    pub module_name: String,
    pub domain: String,
    pub path_segment: String,
    pub tag: String,
    pub has_approval_status: bool,
    pub status_field: String,
    pub approval_status_field: Option<String>,
    pub initial_state: String,
    pub terminal_states: Vec<String>,
    pub states: Vec<String>,
    /// State transition entries for guard validation.
    pub transitions: Vec<TransitionEntry>,
    /// The machine read-model context (issue #817): present when the
    /// entity's design binds an artifact machine. Some on BOTH branches —
    /// dual entities merge the read model into `/workflow`, machine-only
    /// entities get the `machine_read.tera` route module.
    pub machine: Option<MachineReadModelContext>,
    /// `machine.scoped_load`, flattened so the `/workflow` extractor can
    /// bind the parent id without a null check (issue #827).
    pub machine_scoped_load: bool,
    /// Whether transition guards are defined (non-empty transitions map).
    pub has_transition_guards: bool,
    /// Dual-status guard entries (status requires approval state).
    pub dual_status_guards: Vec<DualStatusGuard>,
    /// Whether dual-status guards are defined.
    pub has_dual_status_guards: bool,
    /// Entity role: "child" when nested under a parent.
    pub role: String,
    /// Number of ancestor path params (1 for depth-1 child, 2 for depth-2).
    pub ancestor_path_params: usize,
    /// Named path parameter for this entity's ID (e.g. `"worker_id"`).
    pub param_name: String,
    /// Named path parameter for the parent's ID (child entities only).
    pub parent_param_name: Option<String>,
    /// Path segment for the parent entity (child entities only, e.g. `"orders"`).
    pub parent_path_segment: Option<String>,
    /// Domain of the parent entity (child entities only).
    pub parent_domain: Option<String>,
    /// When true, the entity has a soft-delete audit policy and the query layer
    /// expects an `include_deleted: bool` argument on read methods.
    pub is_auditable: bool,
    /// A push-direction extension point covers this entity (issue #503):
    /// the transition handler notifies after a successful state change.
    pub has_extension_points: bool,
    /// The full `domain.table` ref the dispatcher addresses.
    pub entity_ref: String,
}

/// A single transition rule for template rendering.
#[derive(Debug, Clone, Serialize)]
pub struct TransitionEntry {
    pub from_state: String,
    pub to_states: Vec<String>,
}

/// The machine read-model facts the templates need (issue #817): the
/// registry id, the status column's Rust accessor, and whether the column
/// is optional (the read arm differs).
#[derive(Debug, Clone, Serialize)]
pub struct MachineReadModelContext {
    pub machine_id: String,
    pub status_field_rust: String,
    pub status_field_optional: bool,
    /// The read model loads through `find_by_id_scoped(id, parent_id)`
    /// (issue #827): a parent-scoped member mounted under its parent. The
    /// scoped load is also the ownership check.
    pub scoped_load: bool,
}

/// A dual-status guard entry.
#[derive(Debug, Clone, Serialize)]
pub struct DualStatusGuard {
    pub status_value: String,
    pub required_approval_state: String,
}

pub struct WorkflowActionGenerator {
    output_dir: PathBuf,
    parent_candidates: Vec<codegraph_core::types::ParentCandidate>,
    /// Push-covered entity refs ("domain.table") from the parsed
    /// extension-points config (issue #503).
    extension_covered: std::collections::HashSet<String>,
}

impl WorkflowActionGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            parent_candidates: Vec::new(),
            extension_covered: std::collections::HashSet::new(),
        }
    }

    pub fn with_parent_candidates(
        mut self,
        candidates: Vec<codegraph_core::types::ParentCandidate>,
    ) -> Self {
        self.parent_candidates = candidates;
        self
    }

    pub fn with_extension_points(mut self, covered: std::collections::HashSet<String>) -> Self {
        self.extension_covered = covered;
        self
    }
}

#[async_trait]
impl EntityGenerator for WorkflowActionGenerator {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::WorkflowAction
    }

    #[expect(
        clippy::too_many_lines,
        reason = "straight-line assembly of one render context"
    )]
    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let schema = db
            .get_schema_in_domain(schema_title, domain)
            .await?
            .ok_or_else(|| crate::error::Error::SchemaNotFound(schema_title.into()))?;

        let entity_name = schema.rust_type_name().clone();
        let module_name = schema.pg_table_name().clone();
        let domain = domain.to_string();

        if module_name.is_empty() {
            return Ok(Vec::new());
        }

        // Check for workflow config — skip if not configured
        let entity_cfg = config
            .domains
            .get(&domain)
            .and_then(|d| d.get_entity_config(schema_title));

        let workflow = entity_cfg.and_then(|ec| ec.workflow.as_ref());

        // The machine surface (issue #817): graph-driven, independent of
        // the workflow config. Presence gate — a machine-less entity emits
        // nothing here (byte-identical).
        let machine_surface = crate::machines::machine_surface_for_entity(
            db,
            schema_title,
            workflow.map(|wf| wf.status_field.as_str()),
        )
        .await;

        if workflow.is_none() && machine_surface.is_none() {
            return Ok(Vec::new());
        }
        // The READ-MODEL surface (issue #824): the machine narrowed to what
        // the read model can read. The route module loads the row through
        // the query handler's unscoped `find_by_id`, which a design without
        // a repository (an empty op set) or a parent-scoped member does not
        // have — there the module is not emitted, and `/workflow` merges no
        // read model (no sibling module derives one). The kernel (seed,
        // guards) is untouched.
        let read_model = match &machine_surface {
            Some(_) => {
                crate::machines::machine_read_model_surface_for_entity(
                    db,
                    config,
                    &domain,
                    schema_title,
                    workflow.map(|wf| wf.status_field.as_str()),
                )
                .await
            }
            None => None,
        };
        let machine_ctx = match &read_model {
            Some(m) => Some(MachineReadModelContext {
                machine_id: m.machine_id.clone(),
                status_field_rust: status_field_rust(db, schema_title, &m.status_field).await,
                status_field_optional: status_field_is_optional(db, schema_title, &m.status_field)
                    .await,
                scoped_load: crate::machines::machine_read_model_loader(
                    db,
                    config,
                    &domain,
                    schema_title,
                )
                .await
                    == Some(crate::machines::MachineReadLoader::Scoped),
            }),
            None => None,
        };

        let tag = entity_cfg
            .and_then(|ec| ec.tag.clone())
            .unwrap_or_else(|| entity_name.clone());

        // Build sorted transition entries from the transitions map
        let mut transitions: Vec<TransitionEntry> = workflow
            .map(|wf| wf.transitions.clone())
            .unwrap_or_default()
            .iter()
            .map(|(from, to)| TransitionEntry {
                from_state: from.clone(),
                to_states: to.clone(),
            })
            .collect();
        transitions.sort_by(|a, b| a.from_state.cmp(&b.from_state));

        let has_transition_guards = !transitions.is_empty();

        // Build dual-status guard entries
        let mut dual_status_guards: Vec<DualStatusGuard> = workflow
            .map(|wf| wf.dual_status_guards.clone())
            .unwrap_or_default()
            .iter()
            .map(|(status, approval)| DualStatusGuard {
                status_value: status.clone(),
                required_approval_state: approval.clone(),
            })
            .collect();
        dual_status_guards.sort_by(|a, b| a.status_value.cmp(&b.status_value));

        let has_dual_status_guards = !dual_status_guards.is_empty();

        // Determine role and ancestor_path_params (same logic as handler generator)
        let stripped_title =
            super::router::strip_suffix(schema_title, &config.defaults.type_suffix);
        let resolved_role = resolve_route_role(
            db,
            config,
            &domain,
            schema_title,
            entity_cfg,
            &self.parent_candidates,
        )
        .await;

        let ancestor_path_params = if resolved_role == "child" {
            // Check if the parent is itself a child (depth-2)
            let parent_title = entity_cfg.and_then(|ec| ec.parent.clone()).or_else(|| {
                self.parent_candidates.iter().find_map(|pc| {
                    let child_name =
                        super::router::strip_suffix(&pc.child_title, &config.defaults.type_suffix);
                    if child_name == stripped_title {
                        Some(pc.parent_title.clone())
                    } else {
                        None
                    }
                })
            });
            if let Some(ref pt) = parent_title {
                let parent_is_child = config
                    .domains
                    .get(&domain)
                    .and_then(|d| d.get_entity_config(pt))
                    .map(|ec| ec.role.as_deref() == Some("child"))
                    .unwrap_or(false)
                    || self.parent_candidates.iter().any(|pc| {
                        let child_name = super::router::strip_suffix(
                            &pc.child_title,
                            &config.defaults.type_suffix,
                        );
                        let parent_name =
                            super::router::strip_suffix(pt, &config.defaults.type_suffix);
                        child_name == parent_name
                            && config
                                .domains
                                .get(&domain)
                                .map(|d| d.entities.contains(&pc.parent_title))
                                .unwrap_or(false)
                    });
                if parent_is_child { 2 } else { 1 }
            } else {
                1
            }
        } else {
            0
        };

        let param_name =
            super::router::param_name_from_path_segment(&resolve_path_segment(entity_cfg, &schema));
        // Resolve parent param name, path segment, and domain for child entities.
        let (parent_param_name, parent_path_segment, parent_domain) = if resolved_role == "child" {
            let pt = entity_cfg.and_then(|ec| ec.parent.clone()).or_else(|| {
                self.parent_candidates.iter().find_map(|pc| {
                    let child_name =
                        super::router::strip_suffix(&pc.child_title, &config.defaults.type_suffix);
                    if child_name == stripped_title {
                        Some(pc.parent_title.clone())
                    } else {
                        None
                    }
                })
            });
            if let Some(ref pt) = pt {
                if let Ok(Some(parent_schema)) = db.get_schema_in_domain(pt, &domain).await {
                    let seg = resolve_path_segment(None, &parent_schema);
                    let param = super::router::param_name_from_path_segment(&seg);
                    let pdomain = parent_schema.domain.unwrap_or_else(|| domain.clone());
                    (Some(param), Some(seg), Some(pdomain))
                } else {
                    let pn = super::router::strip_suffix(pt, &config.defaults.type_suffix);
                    let seg = codegraph_naming::to_kebab_case(pn);
                    let param = super::router::param_name_from_path_segment(&seg);
                    (Some(param), Some(seg), Some(domain.clone()))
                }
            } else {
                (None, None, None)
            }
        } else {
            (None, None, None)
        };

        // Issue #786: the ONE lifecycle decision the query plane's
        // `include_deleted` parameter follows (design flag + append-only
        // included — this plane used to ignore both).
        let is_auditable =
            crate::lifecycle::EntityLifecycle::resolve(db, config, &domain, schema_title)
                .await?
                .auditable;

        let generate_endpoints = workflow
            .map(|wf| wf.generate_action_endpoints)
            .unwrap_or(false);
        let workflow_ctx = workflow.filter(|_| generate_endpoints);
        let mut files = Vec::new();

        // The workflow action plane (Plane B): the transition/approve/
        // reject/delegate endpoints + the `/workflow` read. When the
        // entity is machine-bearing, the read merges the machine read
        // model (`machine` object — issue #817, one shape, two planes).
        if let Some(wf) = workflow_ctx {
            let ctx = WorkflowActionContext {
                entity_name: entity_name.clone(),
                module_name: module_name.clone(),
                domain: domain.clone(),
                path_segment: resolve_path_segment(entity_cfg, &schema),
                tag: tag.clone(),
                has_approval_status: wf.approval_status_field.is_some(),
                status_field: wf.status_field.clone(),
                approval_status_field: wf.approval_status_field.clone(),
                initial_state: wf.initial_state.clone(),
                terminal_states: wf.terminal_states.clone(),
                states: wf.states.clone(),
                machine: machine_ctx.clone(),
                machine_scoped_load: machine_ctx.as_ref().is_some_and(|m| m.scoped_load),
                transitions: transitions.clone(),
                has_transition_guards,
                dual_status_guards: dual_status_guards.clone(),
                has_dual_status_guards,
                role: resolved_role.clone(),
                ancestor_path_params,
                param_name: param_name.clone(),
                parent_param_name: parent_param_name.clone(),
                parent_path_segment: parent_path_segment.clone(),
                parent_domain: parent_domain.clone(),
                is_auditable,
                has_extension_points: self
                    .extension_covered
                    .contains(&format!("{domain}.{module_name}")),
                entity_ref: format!("{domain}.{module_name}"),
            };
            let content = crate::api::unit_of_work::thread_unit(&render_template_with_project(
                tera,
                "api/workflow_action.tera",
                &ctx,
                project,
            )?);
            files.push(GeneratedFile {
                path: self
                    .output_dir
                    .join("src")
                    .join("api")
                    .join(&domain)
                    .join(format!("{}_workflow.rs", module_name)),
                content,
            });
        }

        // The machine read-model route (issue #817): ONE `GET …/machine`
        // handler per machine-bearing entity — the derivation both the
        // route and the merged `/workflow` payload call (a sibling module
        // import, so the two planes cannot drift).
        if let Some(machine) = &machine_ctx {
            let ctx = MachineReadContext {
                entity_name: entity_name.clone(),
                module_name: module_name.clone(),
                domain: domain.clone(),
                path_segment: resolve_path_segment(entity_cfg, &schema),
                tag: tag.clone(),
                machine_id: machine.machine_id.clone(),
                status_field_rust: machine.status_field_rust.clone(),
                status_field_optional: machine.status_field_optional,
                scoped_load: machine.scoped_load,
                role: resolved_role.clone(),
                ancestor_path_params,
                param_name,
                parent_param_name,
                parent_path_segment,
                parent_domain,
                is_auditable,
            };
            let content = crate::api::unit_of_work::thread_unit(&render_template_with_project(
                tera,
                "api/machine_read.tera",
                &ctx,
                project,
            )?);
            files.push(GeneratedFile {
                path: self
                    .output_dir
                    .join("src")
                    .join("api")
                    .join(&domain)
                    .join(format!("{}_machine.rs", module_name)),
                content,
            });
        }

        Ok(files)
    }
}

/// The machine read-model route module's template context (issue #817):
/// the shared path/role facts plus the machine facts. Separate from
/// [`WorkflowActionContext`] so a machine-only entity needs no workflow
/// config to carry its read model.
#[derive(Debug, Serialize)]
pub struct MachineReadContext {
    pub entity_name: String,
    pub module_name: String,
    pub domain: String,
    pub path_segment: String,
    pub tag: String,
    pub machine_id: String,
    pub status_field_rust: String,
    pub status_field_optional: bool,
    /// See [`MachineReadModelContext::scoped_load`].
    pub scoped_load: bool,
    pub role: String,
    pub ancestor_path_params: usize,
    pub param_name: String,
    pub parent_param_name: Option<String>,
    pub parent_path_segment: Option<String>,
    pub parent_domain: Option<String>,
    pub is_auditable: bool,
}

/// The Rust accessor of the machine's status field on the entity's
/// Response DTO — the name the DTO emitter gives its field
/// (`PropertyNode.rust_field_name`), never re-derived. Ingest already
/// applied the `_code`-suffix strip: the COLUMN keeps the suffix, the Rust
/// field does not (`approvalStatusCode` → `approval_status`, issue #824),
/// so a bare `to_snake_case` of the model name addresses a field the DTO
/// does not have (`E0609`). A property the graph does not carry falls back
/// to the DTO plane's own rule.
async fn status_field_rust(
    db: &dyn GraphQuerier,
    schema_title: &str,
    status_field: &str,
) -> String {
    db.get_properties(schema_title)
        .await
        .ok()
        .and_then(|props| {
            props
                .iter()
                .find(|p| p.name == status_field)
                .map(|p| p.rust_field_name().trim().to_string())
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_else(|| {
            crate::ddd::dto::strip_code_suffix_safe(&codegraph_naming::to_snake_case(status_field))
        })
}

/// Whether the machine's status feature projects as an optional Response
/// field: a nullable or non-required property wraps in `Option` (the dto
/// plane's rule). The read arm differs, so the template needs the fact.
async fn status_field_is_optional(
    db: &dyn GraphQuerier,
    schema_title: &str,
    status_field: &str,
) -> bool {
    db.get_properties(schema_title)
        .await
        .map(|props| {
            props
                .iter()
                .filter(|p| p.name == status_field)
                .any(|p| !p.is_required || p.is_nullable)
        })
        .unwrap_or(false)
}

/// The route role the workflow and machine read-model planes mount an
/// entity under: `"child"` when the route is nested under a parent (so the
/// handler extracts the parent id), else the configured role (default
/// `"root"`). One function, so the machine read model's scoped-loader
/// decision (issue #827) and the emitted route shape cannot disagree.
pub(crate) async fn resolve_route_role(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    schema_title: &str,
    entity_cfg: Option<&codegraph_config::EntityConfig>,
    parent_candidates: &[codegraph_core::types::ParentCandidate],
) -> String {
    let stripped_title = super::router::strip_suffix(schema_title, &config.defaults.type_suffix);
    let mut resolved_role = entity_cfg
        .and_then(|ec| ec.role.clone())
        .unwrap_or_else(|| "root".into());

    // Check manual config for child role
    if entity_cfg
        .map(|ec| ec.role.as_deref() == Some("child"))
        .unwrap_or(false)
    {
        resolved_role = "child".to_string();
    }

    // Fall back to graph parent_candidates (only if entity is NOT root,
    // i.e. explicitly configured as child — matching handler.rs behavior)
    if resolved_role != "root" {
        for pc in parent_candidates {
            let child_name =
                super::router::strip_suffix(&pc.child_title, &config.defaults.type_suffix);
            if child_name == stripped_title {
                let parent_in_domain = config
                    .domains
                    .get(domain)
                    .map(|d| d.entities.contains(&pc.parent_title))
                    .unwrap_or(false)
                    || db
                        .get_schema_in_domain(&pc.parent_title, domain)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|s| s.domain.as_ref().map(|d| d == domain))
                        .unwrap_or(false);
                if parent_in_domain {
                    resolved_role = "child".to_string();
                }
                break;
            }
        }
    }
    resolved_role
}
