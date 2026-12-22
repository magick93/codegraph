//! Doctor checks over the design-plane files: `.ddd` (with its cases), `.evt`,
//! `.deploy`, `.actor`, `.ifml`, the extension points, and the union integrity
//! checks across them.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Validate `--ddd-files` for doctor (issue #449): every design compiles
/// against its imported .mox domains through the SAME read+collect+compile
/// helper the ingest path uses, so doctor and ingest cannot drift.
/// Error-severity diagnostics (or a missing artifact) are hard failures
/// with the per-file rendered output; warnings count as soft. Returns the
/// (hard_failures, soft_warnings) contributed.
/// Case versioning (issue #881): the committed `cases.lock.json` beside
/// `domains.toml` records every deployed case definition. Owned cases with no
/// lock while a previous generation exists (the init layout's `generated/`)
/// is a WARN — that generation's deployed definitions are unknown, so pinned
/// instances would lose their engine; with no previous generation it is an
/// INFO (the first generation writes the lock — commit it). Returns the soft
/// warnings it adds.
pub fn check_cases_lock(lock_dir: &Path) -> usize {
    let lock = codegraph_generate::cases::versions::CASES_LOCK_FILE;
    if lock_dir.join(lock).is_file() {
        println!("PASS cases — {lock} present beside domains.toml");
        return 0;
    }
    if lock_dir.join("generated/src/cases/mod.rs").is_file() {
        println!(
            "WARN cases — no {lock} in {} but generated/ already carries a case plane: the \
             definitions it deployed are unknown, so instances pinned to them would lose their \
             engine",
            lock_dir.display()
        );
        println!("     hint: restore the committed {lock} (it is versioned beside domains.toml)");
        return 1;
    }
    println!(
        "INFO cases — no {lock} yet: the first generation writes it beside domains.toml; commit it"
    );
    0
}

pub(super) fn check_ddd_files(
    ddd_files: &[PathBuf],
    domain_config: Option<&codegraph_config::DomainConfig>,
    lock_dir: &Path,
) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    for path in ddd_files {
        match crate::ingest::ddd_ingest::read_and_compile_ddd(path) {
            Ok(compiled) => {
                let rendered = crate::ingest::ddd_ingest::render_ddd_diagnostics(&compiled);
                if !rendered.is_empty() {
                    println!("{rendered}");
                }
                let has_errors = compiled
                    .compilation
                    .diagnostics
                    .iter()
                    .any(|(_, diagnostic)| diagnostic.is_error());
                if has_errors || compiled.compilation.model.is_none() {
                    hard += 1;
                    println!("FAIL ddd — {} does not compile", path.display());
                    println!("     hint: fix the pherolang design errors reported above");
                    continue;
                }
                soft += compiled.compilation.diagnostics.len();
                if let Some(model) = &compiled.compilation.model {
                    // pherolang#512 `invokes` clauses (issue #987): the run
                    // path refuses them, so doctor does too.
                    let unlowered = crate::ingest::ddd_invokes::unlowered_invokes_clauses(model);
                    if !unlowered.is_empty() {
                        hard += 1;
                        for refusal in &unlowered {
                            println!("FAIL ddd unsupported — {}: {refusal}", path.display());
                        }
                        continue;
                    }
                    let designs: usize = model.modules.iter().map(|m| m.designs.len()).sum();
                    let repositories: usize = model
                        .modules
                        .iter()
                        .map(|m| m.designs.iter().filter(|d| d.repository.is_some()).count())
                        .sum();
                    let services: usize = model.modules.iter().map(|m| m.services.len()).sum();
                    let searches: usize = model.modules.iter().map(|m| m.searches.len()).sum();
                    println!(
                        "PASS ddd — {} compiles ({} design(s), {} repositor(y/ies), \
                         {} service(s), {} search(es))",
                        path.display(),
                        designs,
                        repositories,
                        services,
                        searches
                    );
                    // The cases the design owns (CM1, issue #872 B1): an
                    // unprovided `case` member already failed the compile
                    // above (E0417); here the ONE reference lowering runs,
                    // so a construct the engine cannot express is a hard
                    // failure too (the run path's `Error::CmmnModel`).
                    if crate::ingest::cmmn_ingest::design_owns_cases(model) {
                        match crate::ingest::cmmn_ingest::owned_case_graph(&compiled) {
                            Ok(Some(graph)) => {
                                let plan_items: usize =
                                    graph.cases.iter().map(|case| case.plan_items.len()).sum();
                                println!(
                                    "PASS ddd cases — {} owns {} case(s) ({} plan item(s)), \
                                     lowered to the cmmn-rs engine definition",
                                    path.display(),
                                    graph.cases.len(),
                                    plan_items
                                );
                                soft += check_cases_lock(lock_dir);
                            }
                            Ok(None) => {}
                            Err(e) => {
                                hard += 1;
                                println!("FAIL ddd cases — {e}");
                                println!(
                                    "     hint: the owned case uses a construct the cmmn-rs \
                                     engine cannot express"
                                );
                            }
                        }
                    }
                    // Design decisions (issue #671): every `.dmn` the design
                    // imports compiled and every `invokes` resolved (the
                    // compile above refuses unknown services, E0250).
                    if !compiled.design_decisions.is_empty() {
                        let invoking: Vec<String> = model
                            .modules
                            .iter()
                            .flat_map(|m| m.services.iter())
                            .flat_map(|s| {
                                s.operations
                                    .iter()
                                    .filter(|op| !op.decision_refs.is_empty())
                                    .map(move |op| format!("{}.{}", s.name, op.name))
                            })
                            .collect();
                        println!(
                            "PASS ddd decisions — {} imports {} decision model(s) ({}); \
                             {} op(s) invoke them{}",
                            path.display(),
                            compiled.design_decisions.len(),
                            compiled
                                .design_decisions
                                .iter()
                                .map(|d| d.written.as_str())
                                .collect::<Vec<_>>()
                                .join(", "),
                            invoking.len(),
                            if invoking.is_empty() {
                                String::new()
                            } else {
                                format!(": {}", invoking.join(", "))
                            }
                        );
                    }
                    // Repository names of the model (across modules) —
                    // the delegation leg of the graph-free binding
                    // predicate below (`bind_entity` accepts repository
                    // delegations only; service delegation is not an
                    // entity binding).
                    let repository_names: std::collections::HashSet<&str> = model
                        .modules
                        .iter()
                        .flat_map(|m| m.designs.iter())
                        .filter_map(|d| d.repository.as_ref())
                        .map(|r| r.name.as_str())
                        .collect();
                    // Dead service-op surface (issue #590, Ask 1 — WARN
                    // minimum): an ENTITY-UNBOUND op is a defect the run
                    // cannot route, warned through the graph-free mirror
                    // below. `protected` ops are NOT warned here (issue
                    // #619): Sculptor `protected` is a valid, intentional
                    // visibility, and a protected op an `.ifml` action
                    // binds is reported — once, naming the action — by
                    // `doctor_graph::report_protected_op_dead_triggers`,
                    // once the flows are compiled (both surfaces).
                    for module in &model.modules {
                        for service in &module.services {
                            for op in &service.operations {
                                if op.is_protected {
                                    continue;
                                }
                                if service_op_binds_no_entity(op, &repository_names) {
                                    soft += 1;
                                    println!(
                                        "WARN ddd — service op '{}::{}' binds no entity \
                                         (no capability class, repository delegation, or \
                                         class-typed signature) — it emits no API surface",
                                        service.name, op.name
                                    );
                                }
                            }
                        }
                    }
                    // Authored aggregate boundaries vs domains.toml (issue
                    // #666 slice 4b, the run path's `aggregate_boundary`
                    // WARN parity): doctor holds the COMPILED model and the
                    // config — never the graph — so the compiled-model
                    // predicate warns on the config-side disagreements
                    // (authored member vs config parent; proven root vs
                    // config child). WARN only, never hard.
                    for warning in
                        codegraph_generate::ddd::aggregate::aggregate_boundary_warnings_from_compiled_model(
                            model, domain_config,
                        )
                    {
                        soft += 1;
                        println!("WARN ddd — {warning}");
                    }
                }
            }
            Err(e) => {
                hard += 1;
                println!("FAIL ddd — {e}");
                println!(
                    "     hint: check the .ddd file and its imported .mox domains and .dmn \
                     decision models"
                );
            }
        }
    }
    (hard, soft)
}

/// The graph-free mirror of the run path's entity-binding predicate
/// (`service_ops::bind_entity`, issue #590 Ask 1): doctor holds the
/// COMPILED model only, so an op counts as entity-bound when it carries
/// (1) a capability class reference (the run path resolves the capability
/// to a class through the actor graph — doctor trusts the reference), (2)
/// a delegation to a REPOSITORY of the model (service delegation is not an
/// entity binding), or (3) a class-typed signature (any param, else the
/// return). `protected` ops never reach here (the caller skips them: their
/// visibility is by design, and the bound case is
/// `doctor_graph::report_protected_op_dead_triggers`).
pub(super) fn service_op_binds_no_entity(
    op: &phero_ir::ddd::ServiceOperation,
    repository_names: &std::collections::HashSet<&str>,
) -> bool {
    if !op.capabilities.is_empty() {
        return false;
    }
    if let Some(delegation) = &op.delegation
        && repository_names.contains(delegation.target.as_str())
    {
        return false;
    }
    // DD3: a signature slot is a `DddTypeRef` — a resolved domain type or a
    // DTO boundary. Only a domain class binds the op to an entity.
    let class_typed = |t: Option<&phero_ir::ddd::DddTypeRef>| {
        matches!(
            t,
            Some(phero_ir::ddd::DddTypeRef::Domain(
                phero_ir::TypeRef::Class { .. }
            ))
        )
    };
    !(op.params.iter().any(|p| class_typed(Some(&p.type_))) || class_typed(op.return_type.as_ref()))
}

/// Validate `--evt-files` for doctor (issue #454): every event contract
/// compiles against its imported .mox domains through the SAME
/// read+collect+compile helper the ingest path uses, so doctor and ingest
/// cannot drift. Error-severity diagnostics (or a missing artifact) are
/// hard failures with the per-file rendered output; warnings count as
/// soft. Returns the (hard_failures, soft_warnings) contributed.
pub(super) fn check_evt_files(evt_files: &[PathBuf]) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    for path in evt_files {
        match crate::ingest::evt_ingest::read_and_compile_evt(path) {
            Ok(compiled) => {
                let rendered = crate::ingest::evt_ingest::render_evt_diagnostics(&compiled);
                if !rendered.is_empty() {
                    println!("{rendered}");
                }
                let has_errors = compiled
                    .compilation
                    .diagnostics
                    .iter()
                    .any(|(_, diagnostic)| diagnostic.is_error());
                if has_errors || compiled.compilation.model.is_none() {
                    hard += 1;
                    println!("FAIL evt — {} does not compile", path.display());
                    println!("     hint: fix the pherolang event-contract errors reported above");
                    continue;
                }
                soft += compiled.compilation.diagnostics.len();
                if let Some(model) = &compiled.compilation.model {
                    println!(
                        "PASS evt — {} compiles ({} event(s), {} channel(s), {} subscription(s))",
                        path.display(),
                        model.events.len(),
                        model.channels.len(),
                        model.subscriptions.len()
                    );
                }
            }
            Err(e) => {
                hard += 1;
                println!("FAIL evt — {e}");
                println!("     hint: check the .evt file and its imported .mox domains");
            }
        }
    }
    (hard, soft)
}

/// Compile the `--deploy-files` plane for doctor (pherolang #49): every
/// deployment file resolves its imported .ddd designs and .ifml flows and
/// compiles through the SAME read+resolve+compile helper the ingest path
/// uses, so doctor and ingest cannot drift. Error-severity diagnostics
/// (or a missing artifact) are hard failures with the per-file rendered
/// output; warnings count as soft. ADDITIVE (the `check_evt_files`
/// policy): never feeds model_warnings. Hoisted ahead of the
/// extension-points check (#510) so both checks share one compilation;
/// the topology/component cross-checks stay in `check_deploy_files`.
/// Returns the successfully compiled models (empty when none compiled)
/// plus the (hard_failures, soft_warnings) contributed by the per-file
/// checks.
pub(super) fn compile_deploy_files(
    deploy_files: &[PathBuf],
) -> (Vec<codegraph_core::types::DeployModelGraph>, usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    let mut compiled_models: Vec<codegraph_core::types::DeployModelGraph> = Vec::new();
    for path in deploy_files {
        match crate::ingest::deploy_ingest::read_and_resolve_deploy(path) {
            Ok(compiled) => {
                let rendered = crate::ingest::deploy_ingest::render_deploy_diagnostics(&compiled);
                if !rendered.is_empty() {
                    println!("{rendered}");
                }
                let has_errors = compiled.diagnostics.iter().any(|(_, d)| d.is_error());
                if has_errors || compiled.graph.is_none() {
                    hard += 1;
                    println!("FAIL deploy — {} does not compile", path.display());
                    println!("     hint: fix the pherolang deployment errors reported above");
                    continue;
                }
                soft += compiled.diagnostics.len();
                let graph = compiled.graph.expect("checked above");
                println!(
                    "PASS deploy — {} compiles ({} application(s), {} profile(s), \
                     {} deployment(s))",
                    path.display(),
                    graph.applications.len(),
                    graph.profiles.len(),
                    graph.deployments.len()
                );
                compiled_models.push(graph);
            }
            Err(e) => {
                hard += 1;
                println!("FAIL deploy — {e}");
                println!("     hint: check the .deploy file and its imported .ddd/.ifml files");
            }
        }
    }

    (compiled_models, hard, soft)
}

/// Cross-checks over the compiled `.deploy` models (pherolang #49): the
/// `cloudflareWorkers` profile target vs the resolved BuildPlan topology
/// (hard) and per-domain component coverage (soft). Takes the models
/// compiled by `compile_deploy_files` (#510) — which also feeds the
/// extension-points check — so the plane is parsed exactly once.
pub(super) fn check_deploy_files(
    compiled_models: &[codegraph_core::types::DeployModelGraph],
    build_plan: Option<&crate::profile::BuildPlan>,
    domain_config: Option<&codegraph_config::config::DomainConfig>,
) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;

    // Cross-checks are only meaningful against models that compiled.
    if !compiled_models.is_empty() {
        hard += check_deploy_topology(compiled_models, build_plan);
        soft += check_deploy_component_coverage(compiled_models, domain_config);
        report_deploy_transports(compiled_models);
    }
    (hard, soft)
}

/// One INFO line per `.deploy` channel transport binding (pherolang#462):
/// the run path refuses a binding the generated app cannot honour
/// (`event_transport_binding`); doctor shows where every channel is placed.
pub(super) fn report_deploy_transports(models: &[codegraph_core::types::DeployModelGraph]) {
    for model in models {
        for profile in &model.profiles {
            for binding in &profile.transports {
                println!(
                    "INFO deploy transports — {} profile `{}` places channel `{}` ({}) on `{}`",
                    model.source_path,
                    profile.name,
                    binding.channel,
                    binding.contract,
                    binding.transport
                );
            }
        }
    }
}

/// Validate `--extension-points` for doctor (issue #503): the run path
/// consumes this config for the push-integration plane, so doctor
/// parse-validates it (unknown cardinality/direction values are parse
/// errors) and cross-checks every entity ref: the domain segment must be
/// a domains.toml key (hard error) and — when a model source is available
/// (mox files, or the JSON schemas directory) — the entity segment must
/// match a model-derived entity table (hard error). When `.deploy` models
/// compiled, every push-covered domain must have an api/worker deploy
/// component (soft WARN, issue #510). Returns the
/// (hard_failures, soft_warnings) contributed.
pub(super) fn check_extension_points(
    path: &Path,
    domain_config: Option<&codegraph_config::config::DomainConfig>,
    mox_files: &[PathBuf],
    schemas: Option<&Path>,
    deploy_models: &[codegraph_core::types::DeployModelGraph],
) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            hard += 1;
            println!(
                "FAIL extension-points — cannot read {}: {e}",
                path.display()
            );
            return (hard, 0);
        }
    };
    let config = match codegraph_ext_points::parse_extension_points_str(&text) {
        Ok(c) => c,
        Err(e) => {
            hard += 1;
            println!(
                "FAIL extension-points — {} does not parse: {e}",
                path.display()
            );
            println!(
                "     hint: cardinality is \"exclusive\"|\"multiple\"; directions are \
                 \"push\"|\"pull\"|\"bidirectional\"; config field types are \
                 \"text\"|\"select\"|\"toggle\"|\"secret\""
            );
            return (hard, 0);
        }
    };

    // Model-derived entity tables for the entity-segment cross-check:
    // mox classes (table = snake(suffix-stripped class name) per package
    // domain), else JSON schema file stems.
    let mut expected: std::collections::HashSet<String> = std::collections::HashSet::new();
    if !mox_files.is_empty() {
        if let Some(cfg) = domain_config {
            let sources: Vec<(String, String)> = mox_files
                .iter()
                .filter_map(|p| {
                    fs::read_to_string(p)
                        .ok()
                        .map(|t| (p.display().to_string(), t))
                })
                .collect();
            let compilation = crate::ingest::compiler_stack::compile_files(
                &sources,
                &phero_driver::DomainImports {
                    schemas: phero_driver::SchemaImports::new(),
                    // A missing sigil import is reported by check_mox_files.
                    rune: crate::ingest::phero_imports::rune_imports_for_mox(&sources)
                        .unwrap_or_default(),
                    vocab: phero_driver::workspace_imports::collect_vocab_imports(&sources),
                },
            );
            if let Some(model) = compilation.model {
                let suffix = &cfg.defaults.type_suffix;
                let sigil_domains =
                    crate::ingest::mox_ingest::sigil_package_domains(&model, &sources, cfg);
                for package in &model.packages {
                    let (domain, matched) = match sigil_domains.get(&package.name) {
                        Some(domain) => (domain.clone(), true),
                        None => crate::ingest::mox_ingest::resolve_domain(cfg, &package.name),
                    };
                    if !matched {
                        continue;
                    }
                    for class in &package.classes {
                        expected.insert(format!(
                            "{domain}.{}",
                            codegraph_naming::to_snake_case(&codegraph_naming::strip_suffix(
                                &class.name,
                                suffix
                            ))
                        ));
                    }
                }
            }
        }
    } else if let Some(entries) = schemas.and_then(|dir| fs::read_dir(dir).ok()) {
        for entry in entries.flatten() {
            let domain = entry.file_name().to_string_lossy().to_string();
            let Ok(files) = fs::read_dir(entry.path()) else {
                continue;
            };
            for file in files.flatten() {
                let name = file.file_name().to_string_lossy().to_string();
                let Some(stem) = name.strip_suffix(".json") else {
                    continue;
                };
                if let Some(cfg) = domain_config {
                    expected.insert(format!(
                        "{domain}.{}",
                        codegraph_naming::to_snake_case(&codegraph_naming::strip_suffix(
                            stem,
                            &cfg.defaults.type_suffix
                        ))
                    ));
                }
            }
        }
    }

    let model_source_available = !expected.is_empty();
    let mut entities = 0usize;
    let mut points = 0usize;
    for (id, def) in &config.points {
        points += 1;
        for entity in &def.entities {
            entities += 1;
            let Some((domain, _table)) = entity.split_once('.') else {
                hard += 1;
                println!(
                    "FAIL extension-points — point '{id}' entity ref '{entity}' is not \
                     `domain.entity`"
                );
                println!("     hint: entity refs look like \"payroll.pay_run\"");
                continue;
            };
            match domain_config {
                Some(cfg) if !cfg.domains.contains_key(domain) => {
                    hard += 1;
                    println!(
                        "FAIL extension-points — point '{id}' references '{entity}' but \
                         domains.toml has no [{domain}] entry"
                    );
                    println!("     hint: add a [domains.{domain}] entry or fix the ref");
                }
                _ => {}
            }
            if model_source_available && !expected.contains(entity) {
                hard += 1;
                println!(
                    "FAIL extension-points — point '{id}' references '{entity}' which is \
                     not a known entity of the model"
                );
                println!(
                    "     hint: entity refs are `domain.entity_table` (the entity's \
                     snake_case table name)"
                );
            }
        }
    }
    // Push-covered domains vs the deploy surface (issue #510, deferred
    // from #503): under workers topology each covered domain's worker
    // crate carries the push dispatcher, so a covered domain without an
    // api/worker deploy component has no deployed home for its notify
    // call sites. Same resolution the scaffold uses
    // (`DeployShape::from_models`: first cloudflareWorkers profile →
    // first deployment → its application); advisory WARN — a deployment
    // may legitimately be narrower than the full model during rollout.
    if !deploy_models.is_empty() {
        let mut covered: Vec<String> = config
            .points
            .values()
            .filter(|def| {
                def.directions
                    .contains(&codegraph_ext_points::Direction::Push)
            })
            .flat_map(|def| def.entities.iter().cloned())
            .filter_map(|entity| entity.split('.').next().map(str::to_string))
            .collect();
        covered.sort();
        covered.dedup();
        let worker_components: std::collections::HashSet<String> =
            codegraph_generate::scaffold::worker::DeployShape::from_models(deploy_models)
                .map(|s| {
                    s.components
                        .iter()
                        .filter(|c| c.kind == "api" || c.kind == "worker")
                        .map(|c| c.name.clone())
                        .collect()
                })
                .unwrap_or_default();
        for domain in &covered {
            if !worker_components.contains(domain) {
                soft += 1;
                println!(
                    "WARN extension-points — domain '{domain}' is push-covered but no \
                     .deploy application component named '{domain}' (api/worker)"
                );
                println!(
                    "     hint: under workers topology the covered domain's worker \
                     carries the push dispatcher; add a component or drop the entity ref"
                );
            }
        }
    }

    // Issue #511 back-compat advisory: push events are HMAC-signed only
    // when the installation row carries a signing_secret (the column
    // ships nullable). Doctor cannot see the database, so the advisory is
    // ON unless the consumer explicitly asserts provisioning (issue #566:
    // `[push_plane] signing_secret_provisioned = true`).
    if config.push_plane.signing_secret_provisioned {
        println!(
            "INFO extension-points — signing_secret provisioning asserted \
             ([push_plane] signing_secret_provisioned = true); #511 advisory silenced"
        );
    } else {
        soft += 1;
        println!(
            "WARN extension-points — installations without signing_secret deliver UNSIGNED \
             events (issue #511)"
        );
        println!(
            "     hint: provision platform_integrations.installations.signing_secret per \
             installation (PUT /api/v1/integrations/installations/{{id}}/signing-secret \
             since issue #552 — no raw SQL); receivers verify with \
             integration_dispatch::verify_event_signature. Once provisioned, assert it \
             with `[push_plane] signing_secret_provisioned = true` in \
             extension-points.toml (issue #566)"
        );
    }

    println!(
        "PASS extension-points — {} — {points} point(s), {entities} entity ref(s){}",
        path.display(),
        if model_source_available {
            "; entity refs cross-checked against the model"
        } else {
            " (no model source; entity segments not cross-checked)"
        }
    );
    (hard, soft)
}

/// Compile- and check-verify the .ifml interaction-model plane (additive,
/// like `check_evt_files`: never feeds model_warnings). Each file goes
/// through the front door (`compile_and_check_ifml`, issue #591) — the
/// same gather → compile → check path the run path uses, so doctor and
/// ingest cannot drift. A parse or compile error is a hard failure, and
/// so is every ERROR-severity checker diagnostic (E0104–E0109: an
/// undeclared action / navigate / refresh target, or a
/// `requires:`/`roles:` name no resolvable policy declares — the
/// silently-missing-control class). The lint channel (W0150–W0154) is
/// advisory — printed and counted as soft warnings, never fatal.
/// `import "….actor"` statements resolve read-only through
/// `resolve_actor_policy` — the ingest path warns-and-continues on an
/// unresolvable policy, so doctor is where a silent skip becomes a hard
/// failure instead. Returns the (hard_failures, soft_warnings)
/// contributed.
/// `--actor-files` (issue #236): compile each file through the run path's
/// own front door and check the merge for divergent redeclarations
/// (issue #238) — both hard failures. A human actor no `[rbac]` session
/// role reaches warns with the run path's own sentence (crewbase#103).
pub(super) fn check_actor_files(
    actor_files: &[PathBuf],
    config: Option<&codegraph_config::config::DomainConfig>,
) -> (usize, usize) {
    let rbac = config.and_then(|config| config.rbac.as_ref());
    match crate::policy_sources::compile_actor_files(actor_files)
        .and_then(|sources| crate::policy_sources::merge_policy_sources(&sources))
    {
        Ok(policy) => {
            println!(
                "PASS actor policies — {} file(s): {} actors, {} capabilities, {} grants",
                actor_files.len(),
                policy.actors.len(),
                policy.capabilities.len(),
                policy.grants.len()
            );
            let unreachable = codegraph_generate::authz::unreachable_actors(rbac, &policy.actors);
            for actor in &unreachable {
                println!(
                    "WARN actor policies — {}",
                    codegraph_generate::authz::unreachable_actor_message(actor)
                );
            }
            (0, unreachable.len())
        }
        Err(e) => {
            println!("FAIL actor policies — {e}");
            (1, 0)
        }
    }
}

pub(super) fn check_ifml_files(ifml_files: &[PathBuf]) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    for path in ifml_files {
        match crate::ifml_compile::compile_and_check_ifml(path) {
            Ok(compiled) => {
                let model = &compiled.compilation.model;
                soft += model.actors.len();
                println!(
                    "PASS ifml — {} compiles and checks ({} view(s), {} action(s), {} actor(s); \
                     manifest: {} route(s), {} control(s), {} edge(s), {} command(s))",
                    path.display(),
                    model.views.len(),
                    model.actions.len(),
                    model.actors.len(),
                    compiled.manifest.views.len(),
                    compiled.manifest.controls.len(),
                    compiled.manifest.edges.len(),
                    compiled.manifest.commands.len(),
                );
                // The lint channel (W0150–W0154 — dead actions,
                // unreachable views, shadowed modules, components without
                // data, views without domain binding) is advisory: each
                // finding prints and counts toward the soft-warning total,
                // never a hard failure.
                for lint in &compiled.lints {
                    soft += 1;
                    println!("warning: ifml: {lint}");
                }
                if model.imports.is_empty() {
                    continue;
                }
                let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
                let mut missing = Vec::new();
                for raw in &model.imports {
                    let resolved = base_dir.join(raw);
                    if !resolved.is_file() {
                        missing.push(raw.clone());
                    }
                }
                if !missing.is_empty() {
                    hard += 1;
                    println!(
                        "FAIL ifml — {} imports unresolvable file(s): {}",
                        path.display(),
                        missing.join(", ")
                    );
                    println!(
                        "     hint: the run path warns and continues past a missing import, \
                         so the view guards would silently lose their policy"
                    );
                    continue;
                }
                // Only .actor/.json imports carry policy; .mox imports feed
                // entity resolution elsewhere and are not resolve_actor_policy's
                // business (it would warn "unsupported extension" on them).
                let policy_imports: Vec<String> = model
                    .imports
                    .iter()
                    .filter(|raw| matches!(raw.rsplit('.').next(), Some("actor") | Some("json")))
                    .cloned()
                    .collect();
                // Issue #605: a file importing only non-policy sources (e.g.
                // a `.mox` domain) has nothing to resolve — that is not a
                // failed policy compile. `resolve_actor_policy(&[])` returns
                // `None`, which must not read as "none compile".
                if policy_imports.is_empty() {
                    println!(
                        "INFO ifml — {}: no policy imports; requires:/roles: are unchecked",
                        path.display()
                    );
                    continue;
                }
                let policy =
                    crate::ifml_actor_import::resolve_actor_policy(&policy_imports, base_dir);
                match policy {
                    Some(p) => println!(
                        "PASS ifml — {} policy import(s) resolve ({} actor(s), {} capability(ies))",
                        policy_imports.len(),
                        p.actors.len(),
                        p.capabilities.len()
                    ),
                    None => {
                        hard += 1;
                        println!(
                            "FAIL ifml — {} imports policy file(s) but none compile",
                            path.display()
                        );
                        println!(
                            "     hint: check the .actor sources for compile errors \
                             (the run path warns and continues past them)"
                        );
                    }
                }
            }
            Err(e) => {
                hard += 1;
                println!("FAIL ifml — {e}");
                println!(
                    "     hint: fix the pherolang interaction-model errors above \
                     (E0104–E0108 name the exact token — declare the backing \
                     view, action, or capability)"
                );
            }
        }
    }
    (hard, soft)
}

/// The union integrity pass (pherolang #114) over the gathered artifacts:
/// the cross-layer lifecycle wiring no per-surface compiler can see.
/// `phero_driver::check_integrity` diagnoses — across the whole provided
/// union, one application — capability clauses naming undeclared
/// capabilities, granted capabilities no operation or search carries,
/// `.ifml` action declarations bound to no service operation,
/// subscription consumers naming no deploy component, and flow
/// `requires:`/`roles:` resolving into no actor. Every check is opt-in in
/// the house style: it fires only when both counterpart surfaces are
/// present (no actor artifacts silences the capability checks, no deploy
/// artifacts the consumer check).
///
/// Doctor re-compiles each surface through the SAME ingest helpers the
/// per-surface checks above use (`read_and_compile_ddd`,
/// `read_and_compile_evt`, `compile_and_check_ifml`, and the deploy
/// compile from the sources `read_and_resolve_deploy` gathered) — via the
/// SHARED `gather_cross_surface` the graph-analytics plane consumes
/// (issue #673), so this stage cannot drift from what ingest ships.
/// Error-severity diagnostics are hard failures; the stage renders
/// path-tagged against the owning file's source. Actor models arrive
/// through the `.ifml` policy imports and the standalone `--actor-files`
/// (issue #236); the latter render against their own source.
///
/// Returns the (hard_failures, soft_warnings) contributed.
pub(super) fn check_union_integrity(
    cross: &crate::doctor_graph::UnionGather,
    sources: &std::collections::BTreeMap<String, String>,
) -> (usize, usize) {
    if cross.is_empty() {
        return (0, 0);
    }

    let designs: Vec<(String, phero_ir::ddd::DddModel)> = cross
        .designs
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();
    let events: Vec<(String, phero_ir::events::EventModel)> = cross
        .events
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();
    let deploys: Vec<(String, phero_ir::deploy::DeployModel)> = cross
        .deploys
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();
    let flows: Vec<(String, phero_ir::ifml::IfmlModel)> = cross
        .flows
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();
    let actors: Vec<(String, phero_ir::ActorModel)> = cross
        .actors
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();

    // The case bucket (pherolang#436, CM6) joins the union sweep: the
    // gather carries every design's OWNED cases (CM1), so the case checks
    // (`X0016`/`X0017`) run over real artifacts.
    let cases: Vec<(String, phero_ir::cmmn::CmmnModel)> = cross
        .cases
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();
    let mut diagnostics =
        phero_driver::check_integrity(&designs, &actors, &events, &deploys, &flows, &cases);
    crate::doctor_graph::drop_scoped_capability_x0002(&mut diagnostics, &actors);
    if diagnostics.is_empty() {
        println!(
            "PASS union integrity — {} design(s), {} actor model(s), {} event contract(s), \
             {} deployment(s), {} flow(s) cross-checked (pherolang #114)",
            designs.len(),
            actors.len(),
            events.len(),
            deploys.len(),
            flows.len(),
        );
        return (0, 0);
    }

    let mut hard = 0usize;
    let mut soft = 0usize;
    for (_path, diagnostic) in &diagnostics {
        if diagnostic.is_error() {
            hard += 1;
        } else {
            soft += 1;
        }
    }
    // Warnings alone do not fail the stage (the soft count is what doctor
    // reports), so the header says WARN rather than FAIL (issue #1068).
    let verdict = if hard > 0 { "FAIL" } else { "WARN" };
    println!("{verdict} union integrity — dangling cross-layer wiring:");
    // Group consecutive same-path diagnostics so each file's block renders
    // once against its source (the phero-cli `group_by_path` shape).
    let mut grouped: Vec<(String, Vec<phero_driver::Diagnostic>)> = Vec::new();
    for (path, diagnostic) in &diagnostics {
        match grouped.last_mut() {
            Some((group_path, group)) if *group_path == *path => group.push(diagnostic.clone()),
            _ => grouped.push((path.clone(), vec![diagnostic.clone()])),
        }
    }
    for (path, group) in &grouped {
        let source = sources.get(path).map(String::as_str).unwrap_or_default();
        print!("{}", phero_driver::render(path, source, group));
    }
    println!(
        "     hint: declare the missing capability/op binding, carry the granted \
         capability on an operation or search, or point the subscription at a \
         declared deploy component (pherolang #114's diagnostic text names each)"
    );
    (hard, soft)
}

/// Profile/target vs topology cross-check (pherolang #49): a
/// `cloudflareWorkers` profile needs the Workers deployment topology and
/// vice versa — a deploy file and a profiles.toml that disagree describe
/// scaffolds that cannot host the declared components. Skipped when no
/// profiles.toml resolved (nothing to disagree with). Returns the hard
/// failures contributed.
pub(super) fn check_deploy_topology(
    models: &[codegraph_core::types::DeployModelGraph],
    build_plan: Option<&crate::profile::BuildPlan>,
) -> usize {
    use crate::profile::DeploymentTopology;
    let Some(plan) = build_plan else {
        return 0;
    };
    let topology = plan.deployment_topology();
    let has_workers_profile = models
        .iter()
        .any(|m| m.profiles.iter().any(|p| p.target == "cloudflareWorkers"));
    match (has_workers_profile, topology) {
        (true, other) if other != DeploymentTopology::Workers => {
            println!(
                "FAIL deploy — a cloudflareWorkers profile needs the Workers deployment \
                 topology (profiles.toml says {})",
                other.as_str()
            );
            println!(
                "     hint: set deployment_topology = \"workers\" in profiles.toml \
                 (or retarget the profile)"
            );
            1
        }
        (false, DeploymentTopology::Workers) => {
            println!(
                "FAIL deploy — the Workers deployment topology needs a cloudflareWorkers \
                 profile; no .deploy model declares one"
            );
            println!("     hint: add a profile with target: cloudflareWorkers to the .deploy file");
            1
        }
        _ => 0,
    }
}

/// Component-coverage cross-check (pherolang #49): every domains.toml domain
/// that declares entities should appear as an application component in the
/// deployment models — a domain with no component has nowhere to run in
/// the declared architecture. Advisory (WARN, never FAIL): a deployment
/// may legitimately be narrower than the full model during rollout.
/// Returns the soft warnings contributed.
pub(super) fn check_deploy_component_coverage(
    models: &[codegraph_core::types::DeployModelGraph],
    domain_config: Option<&codegraph_config::config::DomainConfig>,
) -> usize {
    let Some(config) = domain_config else {
        return 0;
    };
    let declared: HashSet<String> = models
        .iter()
        .flat_map(|m| m.applications.iter())
        .flat_map(|a| a.components.iter().map(|c| c.name.clone()))
        .collect();
    let mut warnings = 0;
    let mut names: Vec<&String> = config
        .domains
        .iter()
        .filter(|(_, entry)| !entry.entities.is_empty())
        .map(|(name, _)| name)
        .collect();
    names.sort();
    for name in names {
        if declared.contains(name) {
            continue;
        }
        warnings += 1;
        println!(
            "WARN deploy — domain '{name}' declares entities but no application component \
             named '{name}'"
        );
        println!(
            "     hint: add a component '{name}' to the .deploy application \
             (or accept the gap: the domain may be intentionally outside this deployment)"
        );
    }
    warnings
}
