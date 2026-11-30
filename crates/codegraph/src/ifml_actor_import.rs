use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::ingest::compiler_stack::compile_actors_str;
use codegraph_core::traits::{GraphIngestor, GraphQuerier};
use codegraph_core::types::{
    ActorNode, ActorPolicyModel, ActorPolicyNode, CapabilityNode, DelegationRecord, GrantEdge,
    NeverBothGroup,
};
use phero_driver::{CompileInputs, DomainImports, SchemaImports, SigilImports};
use phero_ifml::IfmlModel;
use phero_ir::ActorModel;

use crate::error::{Error, Result};
use crate::ingest::phero_imports::collect_domains;

/// Resolve the IFML model's `import` statements against pherolang actor-policy
/// files and artifacts, ingest the merged policy into the graph, and
/// validate view `roles`/`requires` against it.
///
/// Each import path is resolved relative to the `.ifml` file's directory and
/// deduplicated, so the same file imported twice is ingested once. `.json`
/// imports are standalone pherolang actor artifacts; `.actor` imports are
/// compiled against their own `import "x.mox"` domain files. Import
/// failures (missing files, compile errors, invalid artifacts) are reported
/// as warnings and never fail generation. Returns the number of imports
/// that yielded an ingested policy.
pub async fn ingest_actor_imports(
    ingestor: &dyn GraphIngestor,
    querier: &dyn GraphQuerier,
    model: &IfmlModel,
    ifml_path: &Path,
) -> Result<usize> {
    if model.imports.is_empty() {
        return Ok(0);
    }
    let base_dir = ifml_path.parent().unwrap_or_else(|| Path::new("."));
    let mut policies: Vec<ActorPolicyModel> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for raw in &model.imports {
        let resolved = base_dir.join(raw);
        let dedup_key = resolved.canonicalize().unwrap_or_else(|_| resolved.clone());
        if !seen.insert(dedup_key) {
            continue;
        }
        if let Some(model) = import_actor_model(raw, &resolved) {
            policies.push(actor_policy_from_model(&model));
        }
    }

    let imported = policies.len();
    if imported == 0 {
        return Ok(0);
    }

    let merged = merge_policies(policies);
    ingest_actor_policy_merged(ingestor, querier, merged).await?;

    validate_views(querier, model).await;
    Ok(imported)
}

/// Ingest `model` MERGED with the policy the graph already holds.
///
/// The graph carries ONE policy node (blocks, `never_both`, purposes,
/// delegations): Grafeo MERGE+SETs it and the mock replaces it, so a second
/// policy source (the IFML imports, then an owned case's `.actor` imports —
/// in either order) would silently drop the first source's `never_both`
/// groups, and with them every service-op separation-of-duties gate. The
/// node is therefore written as the union of the stored and the new node
/// (deduplicated, `never_both` groups compared as sets), and a grant the
/// graph already carries (same actor, capability, effect, `when` and
/// session kind) is not inserted again.
pub async fn ingest_actor_policy_merged(
    ingestor: &dyn GraphIngestor,
    querier: &dyn GraphQuerier,
    mut model: ActorPolicyModel,
) -> Result<()> {
    let grant_key = |grant: &GrantEdge| {
        (
            grant.actor.clone(),
            grant.capability.clone(),
            grant.effect.clone(),
            grant.when.clone(),
            grant.session_kind,
        )
    };
    let mut seen: Vec<_> = querier
        .get_grants()
        .await
        .map_err(Error::Graph)?
        .iter()
        .map(grant_key)
        .collect();
    model.grants.retain(|grant| {
        let key = grant_key(grant);
        if seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
    if let Some(stored) = querier.get_actor_policy().await.map_err(Error::Graph)? {
        model.policy = union_policy_nodes(stored, model.policy);
    }
    ingestor
        .ingest_actor_policy(&model)
        .await
        .map_err(Error::Graph)
}

/// The union of two policy nodes, `first`'s order first, deduplicated
/// (`never_both` groups compare as capability sets).
fn union_policy_nodes(mut first: ActorPolicyNode, second: ActorPolicyNode) -> ActorPolicyNode {
    let group_key = |group: &NeverBothGroup| {
        let mut capabilities = group.capabilities.clone();
        capabilities.sort();
        capabilities.dedup();
        capabilities
    };
    for block in second.blocks {
        if !first.blocks.contains(&block) {
            first.blocks.push(block);
        }
    }
    for group in second.never_both {
        let key = group_key(&group);
        if !first.never_both.iter().any(|known| group_key(known) == key) {
            first.never_both.push(group);
        }
    }
    for purpose in second.purposes {
        if !first.purposes.contains(&purpose) {
            first.purposes.push(purpose);
        }
    }
    for delegation in second.delegations {
        if !first.delegations.contains(&delegation) {
            first.delegations.push(delegation);
        }
    }
    first
}

/// Merge compiled actor models into ONE graph policy (the import merge:
/// deduped actors/capabilities/grants, every `never_both` group kept) —
/// shared with the owned-case actor ingest (issue #874).
pub fn merge_actor_models(models: &[ActorModel]) -> ActorPolicyModel {
    merge_policies(models.iter().map(actor_policy_from_model).collect())
}

/// Resolve raw `import` paths against `base_dir` to a merged actor policy
/// without ingesting anything — the read-only path used by the LSP for
/// capability/role diagnostics. Deduplicates like `ingest_actor_imports`;
/// unresolvable imports are skipped (with a warning on stderr). Returns
/// `None` when no import yields a policy.
pub fn resolve_actor_policy(import_paths: &[String], base_dir: &Path) -> Option<ActorPolicyModel> {
    let models = resolve_actor_models(import_paths, base_dir);
    (!models.is_empty()).then(|| {
        merge_policies(
            models
                .iter()
                .map(actor_policy_from_model)
                .collect::<Vec<_>>(),
        )
    })
}

/// The raw pherolang actor models behind the given policy imports — the
/// checker's input (`phero_ifml::check_ifml_with_actors`, issue #591).
/// Deduplicates like `ingest_actor_imports`; per-import failures
/// (missing files, compile errors, invalid artifacts) warn on stderr and
/// skip that import — the run path's warn-and-continue contract, where an
/// empty result simply leaves the authorization dimension unchecked.
pub fn resolve_actor_models(import_paths: &[String], base_dir: &Path) -> Vec<ActorModel> {
    resolve_actor_imports(import_paths, base_dir)
        .into_iter()
        .map(|imported| imported.model)
        .collect()
}

/// One resolved policy import: the path as written, the resolved path,
/// and the compiled actor model. The graph analytics plane (issue #673)
/// consumes the paths for `GraphModel` attribution; the model list is the
/// same `resolve_actor_models` output — one source for both, so the two
/// cannot drift.
#[derive(Debug, Clone)]
pub struct ActorImport {
    /// The import path as written on the `import "…"` statement.
    pub raw: String,
    /// The resolved file path (import path joined onto the importing
    /// file's directory).
    pub resolved: PathBuf,
    /// The file source text (the `.actor`'s own `import` statements are
    /// the graph import edges' input).
    pub source: String,
    /// The compiled actor model.
    pub model: ActorModel,
}

/// [`resolve_actor_models`] with the per-import paths and sources the
/// graph plane needs. Same dedup, same warn-and-continue contract.
pub fn resolve_actor_imports(import_paths: &[String], base_dir: &Path) -> Vec<ActorImport> {
    let mut imports: Vec<ActorImport> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for raw in import_paths {
        let resolved = base_dir.join(raw);
        let dedup_key = resolved.canonicalize().unwrap_or_else(|_| resolved.clone());
        if !seen.insert(dedup_key) {
            continue;
        }
        let source = match std::fs::read_to_string(&resolved) {
            Ok(source) => source,
            Err(e) => {
                eprintln!("Warning: policy import '{raw}' could not be read: {e}");
                continue;
            }
        };
        match compile_actor_source(raw, &resolved, &source) {
            Some(model) => imports.push(ActorImport {
                raw: raw.clone(),
                resolved,
                source,
                model,
            }),
            None => continue,
        }
    }
    imports
}

/// Compile one `.actor` source (or load one `.json` artifact) — the
/// single compile path behind `resolve_actor_models` and
/// `ingest_actor_imports`. `None` = the import warned and was skipped.
fn compile_actor_source(raw: &str, resolved: &Path, source: &str) -> Option<ActorModel> {
    let extension = resolved
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    match extension {
        "json" => match ActorModel::from_json(source) {
            Ok(model) => Some(model),
            Err(e) => {
                eprintln!(
                    "Warning: policy import '{raw}' is not a valid pherolang actor artifact: {e}"
                );
                None
            }
        },
        "actor" => import_actor_source(
            raw,
            resolved.parent().unwrap_or_else(|| Path::new(".")),
            source,
        ),
        other => {
            eprintln!(
                "Warning: policy import '{raw}' has unsupported extension '{other}' (expected .actor or .json)"
            );
            None
        }
    }
}

fn import_actor_model(raw: &str, resolved: &Path) -> Option<ActorModel> {
    let source = match std::fs::read_to_string(resolved) {
        Ok(source) => source,
        Err(e) => {
            eprintln!("Warning: policy import '{raw}' could not be read: {e}");
            return None;
        }
    };
    compile_actor_source(raw, resolved, &source)
}

fn import_actor_source(raw: &str, dir: &Path, source: &str) -> Option<ActorModel> {
    let domains = collect_domains(dir, source); // Domain files may declare `import schema "<path>"` (issue #230); the
    // pherolang compiler errors with `imported schema '…' was not provided`
    // unless their content is provided. Policy imports stay
    // warn-and-continue: an unreadable/invalid import file warns here and
    // the compile reports the unprovided import as a diagnostic.
    let mut schema_imports = SchemaImports::new();
    for domain in &domains {
        for decl in crate::ingest::mox_ingest::scan_schema_imports(&domain.source) {
            let abs_path = domain.dir.join(&decl.path);
            let json = match std::fs::read_to_string(&abs_path) {
                Ok(json) => json,
                Err(e) => {
                    eprintln!(
                        "Warning: policy import '{raw}' domain '{}' import schema '{}' could not be read: {e}",
                        domain.path, decl.path
                    );
                    continue;
                }
            };
            if let Err(e) = serde_json::from_str::<serde_json::Value>(&json) {
                eprintln!(
                    "Warning: policy import '{raw}' domain '{}' import schema '{}' is not valid JSON: {e}",
                    domain.path, decl.path
                );
                continue;
            }
            schema_imports.insert(&domain.path, &decl.path, json);
        }
    }
    let domain_pairs: Vec<(String, String)> = domains
        .iter()
        .map(|d| (d.path.clone(), d.source.clone()))
        .collect();
    // `import sigil` in the policy's domains (issue #608), resolved against
    // each domain's own directory.
    let mut sigil = SigilImports::new();
    for domain in &domains {
        if let Err(e) = crate::ingest::phero_imports::insert_sigil_imports(
            &mut sigil,
            &domain.path,
            &domain.source,
            &domain.dir,
        ) {
            eprintln!("Warning: policy import '{raw}': {e}");
        }
    }
    let imports = DomainImports {
        schemas: schema_imports,
        sigil,
    };
    let inputs = CompileInputs::from_domains(&domain_pairs).with_imports(imports);
    let compilation = compile_actors_str(raw, source, &inputs);
    for (path, diagnostic) in &compilation.diagnostics {
        eprintln!(
            "Warning: policy import '{raw}' diagnostic in {path}: {}",
            diagnostic.message
        );
    }
    match compilation.model {
        Some(model) => Some(model),
        None => {
            eprintln!("Warning: policy import '{raw}' failed to compile — no policy ingested");
            None
        }
    }
}

/// Convert a compiled pherolang actor model into its graph representation.
///
/// Public so tests (and future policy consumers) can exercise the grant
/// mapping — including `expr_json` canonicalization — without a database.
pub fn actor_policy_from_model(model: &ActorModel) -> ActorPolicyModel {
    let mut actors = Vec::new();
    let mut capabilities = Vec::new();
    let mut grants = Vec::new();
    let mut never_both = Vec::new();
    let mut purposes = Vec::new();
    let mut delegations = Vec::new();
    let mut blocks = Vec::new();
    for block in &model.blocks {
        blocks.push(block.name.clone());
        for actor in &block.actors {
            actors.push(ActorNode {
                name: actor.name.clone(),
                kind: actor.kind.map(|kind| match kind {
                    phero_ir::ActorKind::Human => "human".to_string(),
                    phero_ir::ActorKind::Agent => "agent".to_string(),
                }),
                extends: actor.extends.clone(),
                block: Some(block.name.clone()),
            });
        }
        for capability in &block.capabilities {
            capabilities.push(CapabilityNode {
                name: capability.name.clone(),
                class: class_name(&capability.class),
                block: Some(block.name.clone()),
            });
        }
        for grant in &block.grants {
            for entry in &grant.entries {
                grants.push(GrantEdge {
                    actor: grant.actor.clone(),
                    capability: entry.capability.clone(),
                    effect: match entry.effect {
                        phero_ir::GrantEffect::Permit => "permit".to_string(),
                        phero_ir::GrantEffect::Forbid => "forbid".to_string(),
                    },
                    when: entry.when.clone(),
                    expr_json: crate::expr_json::when_expr_json(entry.when.as_deref()),
                    obligations: entry.obligations.clone(),
                    session_kind: session_kind(entry.session_kind),
                });
            }
        }
        for group in &block.never_both {
            never_both.push(NeverBothGroup {
                capabilities: group.capabilities.clone(),
            });
        }
        purposes.extend(block.purposes.iter().cloned());
        for delegation in &block.delegations {
            delegations.push(DelegationRecord {
                name: delegation.name.clone(),
                from_actor: delegation.from.clone(),
                to_actor: delegation.to.clone(),
                purpose: delegation.purpose.clone(),
                entries: delegation
                    .entries
                    .iter()
                    .map(|entry| GrantEdge {
                        actor: delegation.from.clone(),
                        capability: entry.capability.clone(),
                        effect: match entry.effect {
                            phero_ir::GrantEffect::Permit => "permit".to_string(),
                            phero_ir::GrantEffect::Forbid => "forbid".to_string(),
                        },
                        when: entry.when.clone(),
                        expr_json: crate::expr_json::when_expr_json(entry.when.as_deref()),
                        obligations: entry.obligations.clone(),
                        session_kind: session_kind(entry.session_kind),
                    })
                    .collect(),
            });
        }
    }
    ActorPolicyModel {
        actors,
        capabilities,
        grants,
        policy: ActorPolicyNode {
            blocks,
            never_both,
            purposes,
            delegations,
        },
    }
}

fn class_name(type_ref: &phero_ir::TypeRef) -> String {
    match type_ref {
        phero_ir::TypeRef::Primitive(p) => p.to_string(),
        other => other.qualified_name().unwrap_or_default(),
    }
}

fn merge_policies(policies: Vec<ActorPolicyModel>) -> ActorPolicyModel {
    let mut merged = ActorPolicyModel {
        actors: Vec::new(),
        capabilities: Vec::new(),
        grants: Vec::new(),
        policy: ActorPolicyNode {
            blocks: Vec::new(),
            never_both: Vec::new(),
            purposes: Vec::new(),
            delegations: Vec::new(),
        },
    };
    for policy in policies {
        merged.actors.extend(policy.actors);
        merged.capabilities.extend(policy.capabilities);
        merged.grants.extend(policy.grants);
        merged.policy.blocks.extend(policy.policy.blocks);
        merged.policy.never_both.extend(policy.policy.never_both);
        merged.policy.purposes.extend(policy.policy.purposes);
        merged.policy.delegations.extend(policy.policy.delegations);
    }
    merged
}

/// Warn on view `roles` that match no actor and view `requires` that match
/// no capability. Validation only runs when a policy was ingested; without
/// one, roles/requires stay inert.
async fn validate_views(querier: &dyn GraphQuerier, model: &IfmlModel) {
    let actor_names: HashSet<String> = match querier.get_actors().await {
        Ok(actors) => actors.into_iter().map(|a| a.name).collect(),
        Err(e) => {
            eprintln!("Warning: role validation skipped (actors unqueryable): {e}");
            return;
        }
    };
    let capability_names: HashSet<String> = match querier.get_capabilities().await {
        Ok(capabilities) => capabilities.into_iter().map(|c| c.name).collect(),
        Err(e) => {
            eprintln!("Warning: capability validation skipped (capabilities unqueryable): {e}");
            return;
        }
    };
    for view in &model.views {
        for role in &view.roles {
            if !actor_names.contains(role) {
                eprintln!(
                    "Warning: view '{}' declares role '{role}' but no actor policy defines it",
                    view.name
                );
            }
        }
        for required in &view.requires {
            if !capability_names.contains(required) {
                eprintln!(
                    "Warning: view '{}' requires capability '{required}' but no actor policy defines it",
                    view.name
                );
            }
        }
    }
}

/// Mirror phero-ir's grant-entry session kind (issue #635). Exhaustive so a
/// new upstream kind is a compile error here, never a silent `Any`.
fn session_kind(kind: phero_ir::SessionKind) -> codegraph_core::types::GrantSessionKind {
    use codegraph_core::types::GrantSessionKind;
    match kind {
        phero_ir::SessionKind::Human => GrantSessionKind::Human,
        phero_ir::SessionKind::Agent => GrantSessionKind::Agent,
        phero_ir::SessionKind::Any => GrantSessionKind::Any,
    }
}
