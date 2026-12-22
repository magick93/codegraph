use crate::ProjectConfig;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::ParentCandidate;
use serde::Serialize;

use crate::api::api_model::resolve_entity_operations;
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

#[derive(Debug, Serialize)]
pub struct CommandContext {
    pub entity_name: String,
    pub module_name: String,
    pub domain: String,
    pub operations: Vec<String>,
    pub has_create: bool,
    pub has_update: bool,
    pub has_delete: bool,
    pub parent_ref: Option<String>,
    /// A push-direction extension point covers this entity (issue #503):
    /// the command layer carries dispatcher.notify call sites.
    pub has_extension_points: bool,
    /// Whether THIS entity's crate carries the dispatcher module at all
    /// (issue #553): gates the dispatcher field/param TYPE, which
    /// references `crate::integration_dispatch`. Monolith: the project
    /// flag (one crate, module always present when the flag is on).
    /// Workers: the domain's push coverage — an uncovered worker emits no
    /// module, so its handlers must drop the param entirely.
    pub worker_has_dispatch: bool,
    /// The full `domain.table` ref the dispatcher addresses and the
    /// installations SQL matches against `ep.allowed_entities`.
    pub entity_ref: String,
    /// Events-producer publishing facts (issue #820 slice b): the outgoing
    /// enum, the pre-write re-read, and the publish block. `None` when the
    /// flag is off or the entity owns no publishable events — byte-identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub producer: Option<ProducerCommandContext>,
    /// The case aggregate-trigger block (issue #876): pre-rendered, inside
    /// the update transaction before commit. `None` when no case-file item
    /// holds this aggregate by identity — byte-identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case_trigger: Option<String>,
    /// The pre-write capture of the machine field(s) a host-raised
    /// transition listener watches (pherolang#452), before `repo.update`.
    pub case_transition_capture: Option<String>,
    /// The create transaction's case start block (issue #910): `Some` when a
    /// case starts on this aggregate's creation.
    pub case_start: Option<String>,
    /// The machine-field create guard (crewbase#134): `Some` when the entity
    /// carries a machine whose status field is in the Create DTO.
    pub machine_create_guard: Option<String>,
    /// The `.ddd` lifecycle's status-marker guard (issue #1049): `Some` when
    /// the entity soft-deletes by an enum literal its requests could write —
    /// the create and update commands refuse that literal (422); only the
    /// delete sets it.
    #[serde(default)]
    pub lifecycle_status_guard: Option<String>,
    /// Restore/purge (issue #1049 slice B).
    pub lifecycle_ops: crate::lifecycle_ops::LifecycleOps,
    /// The contained-collection inserts (issue #1109).
    pub contained_adds: Vec<crate::ddd::repository::ContainedAddCtx>,
    /// A Status marker: `restore` takes the target state.
    pub restore_state: bool,
    /// The delete can refuse with "Entity has contained records" (a
    /// lifecycle's `propagation Restrict`, issue #1049 slice C).
    pub contained_refusal: bool,
    /// `update_returning` runs the update as ONE generated statement
    /// function call (issue #1091 Phase 2,
    /// [`crate::db::statement_fns::serves_update`]).
    #[serde(default)]
    pub one_statement_update: bool,
    /// The update carries in-transaction work beside the write (hooks, a
    /// producer publish, a case trigger): `update_returning` then runs the
    /// expanded update and reads the row back through the GET function.
    #[serde(default)]
    pub update_extras: bool,
    /// `update_with_events_returning`: the publishing update writes through
    /// the statement function inside the unit's transaction and publishes
    /// from the row it returns (issue #1091). Set with `one_statement_update`
    /// and a producer.
    #[serde(default)]
    pub publish_returning: bool,
    /// The publishing update has in-transaction work besides the publish
    /// (hooks, a case trigger): `update_with_events_returning` then runs the
    /// expanded update and reads the row back through the GET function.
    #[serde(default)]
    pub publish_extras: bool,
    /// `create_returning` runs the single-item create as ONE generated
    /// statement function call ([`crate::db::statement_fns::serves_create`]).
    #[serde(default)]
    pub one_statement_create: bool,
    /// The create carries in-transaction work (hooks, a case start):
    /// `create_returning` runs the expanded create and reads back through the
    /// GET function.
    #[serde(default)]
    pub create_extras: bool,
    /// Emit `create_all_in` (issue #1115): the domain holds a hand-written
    /// operation body and the entity is creatable.
    #[serde(default)]
    pub create_all: bool,
    /// `create_all_in` is one bulk statement-function call.
    #[serde(default)]
    pub create_all_one_statement: bool,
    /// The repository's `find_by_id` takes `include_deleted`.
    #[serde(default)]
    pub create_all_auditable: bool,
    /// `delete_in` runs the delete as ONE generated statement function call
    /// ([`crate::db::statement_fns::serves_delete`]; never with hooks).
    #[serde(default)]
    pub one_statement_delete: bool,
    /// The GET function's `include_deleted` parameter exists (an auditable
    /// entity); read only by `update_returning`.
    #[serde(default)]
    pub is_auditable: bool,
    /// The entity is versioned (issue #1091): the update bumps
    /// `lock_version` first and `update_if_match` refuses a stale version.
    #[serde(default)]
    pub optimistic_lock: bool,
}

/// The status-marker guard of a `.ddd` lifecycle (issue #1049): a request
/// that writes the deleted literal is refused before the transaction. Uses
/// the field's serialized wire value, so it holds for a plain value, an
/// optional and a merge-patch (`Option<Option<T>>`) field alike.
fn lifecycle_status_guard(
    lifecycle: &crate::lifecycle::EntityLifecycle,
    domain_error: &str,
    entity_name: &str,
) -> Option<String> {
    let marker = lifecycle.soft_delete.as_ref()?;
    if marker.is_synthetic() || marker.kind != codegraph_core::types::DddMarkerKind::Status {
        return None;
    }
    let value = marker.value.as_deref()?;
    let field = &marker.column;
    let message =
        format!("`{field}` = `{value}` soft-deletes the {entity_name}: use the delete operation");
    Some(format!(
        concat!(
            "        // The lifecycle marks a deleted {entity} by `{field}` = `{value}` (issue\n",
            "        // #1049): only the delete writes it.\n",
            "        if serde_json::to_value(&cmd.{field}).ok().as_ref().and_then(|v| v.as_str()) == Some({value:?}) {{\n",
            "            return Err({err}::Unprocessable({message:?}.to_string()));\n",
            "        }}\n",
        ),
        entity = entity_name,
        field = field,
        value = value,
        err = domain_error,
        message = message,
    ))
}

/// The pre-rendered publishing snippet set for one entity's command module.
#[derive(Debug, Clone, Serialize)]
pub struct ProducerCommandContext {
    /// The outgoing-event enum stem (`PayRunOutgoingEvent`).
    pub enum_name: String,
    /// The full enum definition, emitted above `impl`.
    pub enum_definition: String,
    /// The pre-write re-read (empty when no binding needs `previousState`).
    pub pre_read: String,
    /// Some binding needs `previousState`: a statement-function write asks
    /// the function for the pre-write aggregate instead of `pre_read`.
    pub needs_previous_state: bool,
    /// The publish block (empty only when no plans exist, which never
    /// reaches here).
    pub publish_block: String,
    /// The publish block over the row a statement-function write returned
    /// (`updated`, issue #1091): no re-read.
    pub publish_block_bound: String,
}

pub struct CommandGenerator {
    output_dir: PathBuf,
    parent_candidates: Vec<ParentCandidate>,
    /// Push-covered entity refs ("domain.table") from the parsed
    /// extension-points config (issue #503).
    extension_covered: std::collections::HashSet<String>,
    /// Events-producer plans (issue #820 slice b), when publishing is on.
    producer_plans: Option<std::sync::Arc<crate::events::producer::ProducerPlanIndex>>,
}

impl CommandGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            parent_candidates: Vec::new(),
            extension_covered: std::collections::HashSet::new(),
            producer_plans: None,
        }
    }

    #[must_use]
    pub fn with_producer_plans(
        mut self,
        plans: Option<std::sync::Arc<crate::events::producer::ProducerPlanIndex>>,
    ) -> Self {
        self.producer_plans = plans;
        self
    }

    pub fn with_parent_candidates(mut self, candidates: Vec<ParentCandidate>) -> Self {
        self.parent_candidates = candidates;
        self
    }

    pub fn with_extension_points(mut self, covered: std::collections::HashSet<String>) -> Self {
        self.extension_covered = covered;
        self
    }
}

#[async_trait]
impl EntityGenerator for CommandGenerator {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::Command
    }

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

        let entity_cfg = config
            .domains
            .get(&domain)
            .and_then(|d| d.get_entity_config(&entity_name));

        // DDD design surface (issue #449): a design covering this title
        // replaces the operations with its repository built-in mapping.
        let design_surface = crate::ddd::design::DddDesignSurface::from_graph(db).await?;
        let mut operations = resolve_entity_operations(db, config, &domain, &entity_name).await;
        if let Some(design_ops) = design_surface.operations_for(schema_title) {
            operations = design_ops;
        }

        // Resolve parent_ref for child entities
        let parent_ref = crate::resolve_parent_fk_column_same_domain(
            schema_title,
            &self.parent_candidates,
            entity_cfg,
            &domain,
            config,
            db,
        )
        .await;

        // Hook-only entities (no create/update/delete) get no command handler —
        // emit nothing rather than a dead skeleton (unused imports, dead struct).
        let has_command_ops = operations
            .iter()
            .any(|op| op == "create" || op == "update" || op == "delete");
        if !has_command_ops {
            return Ok(Vec::new());
        }

        let plans = self
            .producer_plans
            .as_ref()
            .map(|index| {
                index
                    .for_entity(&domain, schema_title)
                    .iter()
                    // A composite (issue #1104) publishes from its handler,
                    // never from the first step entity's command.
                    .filter(|plan| {
                        !matches!(plan.arm, crate::events::producer::ProducerArm::Composite)
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let producer = if plans.is_empty() {
            None
        } else {
            let auditable =
                crate::api::handler::resolve_is_auditable(db, schema_title, config, &domain)
                    .await
                    .unwrap_or(false);
            let domain_error = format!("{}Error", codegraph_naming::to_pascal_case(&domain));
            Some(ProducerCommandContext {
                enum_name: crate::events::producer::render::outgoing_enum_name(&entity_name),
                enum_definition: crate::events::producer::render::render_outgoing_enum(
                    &plans,
                    &entity_name,
                ),
                pre_read: crate::events::producer::render::render_pre_read(
                    &plans,
                    &domain_error,
                    auditable,
                ),
                needs_previous_state: plans.iter().any(|plan| plan.needs_previous_state),
                publish_block: crate::events::producer::render::render_publish_block(
                    &plans,
                    &domain,
                    &module_name,
                    &entity_name,
                    &domain_error,
                    auditable,
                    &module_name,
                ),
                publish_block_bound: crate::events::producer::render::render_publish_block_bound(
                    &plans,
                    &domain,
                    &module_name,
                    &entity_name,
                    &domain_error,
                    auditable,
                    &module_name,
                    "updated",
                ),
            })
        };

        let has_update = operations.contains(&"update".to_string());
        let (case_trigger, case_transition_capture) =
            case_trigger_block(db, config, project, schema_title, &domain, has_update).await?;
        let case_start = case_start_block(db, config, project, schema_title, &domain).await?;
        let machine_create_guard =
            crate::ddd::machine_field::MachineField::resolve(db, config, &domain, schema_title)
                .await
                .and_then(|machine| {
                    machine.create_guard(
                        &format!("{}Error", codegraph_naming::to_pascal_case(&domain)),
                        &entity_name,
                    )
                });

        let lifecycle =
            crate::lifecycle::EntityLifecycle::resolve(db, config, &domain, schema_title).await?;
        let lifecycle_status_guard = lifecycle_status_guard(
            &lifecycle,
            &format!("{}Error", codegraph_naming::to_pascal_case(&domain)),
            &entity_name,
        );
        let restore_state = lifecycle
            .soft_delete
            .as_ref()
            .is_some_and(|marker| marker.restore_takes_state());
        let lifecycle_ops =
            crate::lifecycle_ops::lifecycle_ops(db, config, &domain, schema_title).await?;
        let contained_adds: Vec<crate::ddd::repository::ContainedAddCtx> =
            crate::ddd::service_ops::contained::contained_adds(
                db,
                schema_title,
                &config.defaults.type_suffix,
            )
            .await
            .into_iter()
            .map(|add| crate::ddd::repository::ContainedAddCtx {
                request_type: format!(
                    "{}::{}::{}::Create{}Request",
                    project.identity.domain_types_crate, domain, module_name, add.child_struct
                ),
                method: add.method,
                field: add.field,
            })
            .collect();
        let contained_refusal = lifecycle.declared
            && lifecycle.propagation == codegraph_core::types::DddDeletionPropagation::Restrict;

        let served = crate::db::statement_fns::served_writes_for(
            db,
            schema_title,
            &domain,
            config,
            project,
            parent_ref.as_deref(),
        )
        .await?;
        let has_hooks = !project.identity.hooks_api_crate.is_empty();
        let returning = crate::db::statement_fns::ReturningWrites::decide(
            served,
            &operations,
            lifecycle.optimistic_lock,
        );
        let one_statement_update = returning.update;
        let one_statement_create = returning.create;
        let one_statement_delete =
            served.delete && operations.contains(&"delete".to_string()) && !has_hooks;
        let is_auditable = served.is_auditable;
        let publish_extras =
            has_hooks || case_trigger.is_some() || case_transition_capture.is_some();
        let update_extras = publish_extras || producer.is_some();
        let publish_returning = one_statement_update && producer.is_some();
        let create_extras = has_hooks || case_start.is_some();
        let ctx = CommandContext {
            optimistic_lock: lifecycle.optimistic_lock,
            one_statement_update,
            one_statement_create,
            create_extras,
            create_all: operations.contains(&"create".to_string())
                && crate::ddd::service_ops::domain_has_manual_op(db, config, &domain).await,
            create_all_one_statement: one_statement_create && !create_extras,
            create_all_auditable: lifecycle.auditable,
            one_statement_delete,
            is_auditable,
            update_extras,
            publish_returning,
            publish_extras,
            has_create: operations.contains(&"create".to_string()),
            has_update: operations.contains(&"update".to_string()),
            has_delete: operations.contains(&"delete".to_string()),
            parent_ref,
            entity_name,
            has_extension_points: self
                .extension_covered
                .contains(&format!("{domain}.{}", module_name)),
            worker_has_dispatch: worker_has_dispatch(project, &domain, &self.extension_covered),
            entity_ref: format!("{domain}.{}", module_name),
            module_name: module_name.clone(),
            domain: domain.clone(),
            operations,
            producer: producer.map(|p| ProducerCommandContext {
                pre_read: on_unit_conn(&p.pre_read),
                publish_block: on_unit_conn(&p.publish_block),
                publish_block_bound: on_unit_conn(&p.publish_block_bound),
                ..p
            }),
            case_trigger: case_trigger.as_deref().map(on_unit_conn),
            case_transition_capture: case_transition_capture.as_deref().map(on_unit_conn),
            case_start: case_start.as_deref().map(on_unit_conn),
            machine_create_guard,
            lifecycle_status_guard,
            lifecycle_ops,
            contained_adds,
            restore_state,
            contained_refusal,
        };

        let content = render_template_with_project(tera, "ddd/command.tera", &ctx, project)?;
        Ok(vec![GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("domain")
                .join(&domain)
                .join(&module_name)
                .join("command.rs"),
            content,
        }])
    }
}

/// A pre-rendered block written against a transaction local (`&tx`), placed
/// in a `*_in` command body where `tx` is already the unit's connection
/// reference (issue #1086).
fn on_unit_conn(block: &str) -> String {
    static TX_REF: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"&tx\b").expect("static regex"));
    TX_REF.replace_all(block, "tx").into_owned()
}

/// The case aggregate-trigger block of an entity a case-file item holds by
/// identity (issue #876). In-host, the enqueue rides the SeaORM
/// transaction and a cornucopia monolith gets a named warning instead of a
/// silent gap. Under the workers topology the cases run on Cloudflare
/// Workflows (issue #934): the domain worker's cornucopia transaction
/// enqueues the same message for the cases worker's drain.
async fn case_trigger_block(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    schema_title: &str,
    domain: &str,
    has_update: bool,
) -> Result<(Option<String>, Option<String>)> {
    if !has_update {
        return Ok((None, None));
    }
    let Some(trigger) = crate::cases::trigger_for_entity(db, config, schema_title).await? else {
        return Ok((None, None));
    };
    if project.deployment.deployment_topology == crate::profile::DeploymentTopology::Workers {
        return Ok((
            Some(crate::cases::events::render_worker_trigger_block(
                &trigger.aggregate,
                domain,
                false,
            )),
            None,
        ));
    }
    if project.database.persistence_provider == crate::profile::PersistenceProvider::Cornucopia {
        eprintln!(
            "warning: case events: `{}` is held by identity by case-file item(s) {}, but the \
             aggregate trigger is not generated for the cornucopia provider — its saves do not \
             update the case",
            trigger.aggregate,
            trigger
                .items
                .iter()
                .map(|item| format!("{}.{}", item.case, item.item))
                .collect::<Vec<_>>()
                .join(", ")
        );
        return Ok((None, None));
    }
    // Host-raised transition listeners (pherolang#452): capture the
    // watched machine field(s) before the write, signal a move after it.
    let fields =
        crate::cases::events::transition_fields_for(db, config, &trigger.aggregate).await?;
    let mut block = crate::cases::events::render_trigger_block(&trigger.aggregate);
    if fields.is_empty() {
        return Ok((Some(block), None));
    }
    block.push_str(&crate::cases::events::render_transition_signal(
        &trigger.aggregate,
        &fields,
    ));
    Ok((
        Some(block),
        Some(crate::cases::events::render_transition_capture(
            &trigger.aggregate,
            &fields,
        )),
    ))
}

/// The create transaction's case start block (issue #910) — same gating as
/// the update trigger: a SeaORM monolith, or a workers domain worker
/// enqueueing for the Cloudflare Workflows drain (issue #934).
async fn case_start_block(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    schema_title: &str,
    domain: &str,
) -> Result<Option<String>> {
    if !crate::cases::starts_on_create(db, config, schema_title).await? {
        return Ok(None);
    }
    if project.deployment.deployment_topology == crate::profile::DeploymentTopology::Workers {
        return Ok(Some(crate::cases::events::render_worker_trigger_block(
            schema_title,
            domain,
            true,
        )));
    }
    if project.database.persistence_provider == crate::profile::PersistenceProvider::Cornucopia {
        return Ok(None);
    }
    Ok(Some(crate::cases::events::render_start_block(schema_title)))
}

/// Whether the crate carrying this entity's command module also carries the
/// `integration_dispatch` module (issue #553). The monolith is ONE crate:
/// the dispatcher param rides the project flag and signatures stay uniform
/// across entities. Under the workers topology each domain worker is its
/// own crate and the module exists only for push-covered domains — the
/// dispatcher field/param must be dropped there, or the handlers
/// type-reference a module the worker never received (E0433).
fn worker_has_dispatch(
    project: &ProjectConfig,
    domain: &str,
    extension_covered: &std::collections::HashSet<String>,
) -> bool {
    if project.deployment.deployment_topology == crate::profile::DeploymentTopology::Workers {
        extension_covered
            .iter()
            .any(|entity| entity.split('.').next() == Some(domain))
    } else {
        project.integration.has_extension_points
    }
}
