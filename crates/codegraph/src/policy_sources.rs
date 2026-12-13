//! Actor policy sources (epic #227: issues #235–#238).
//!
//! An actor policy (`ActorNode` / `CapabilityNode` / `GrantEdge` + the
//! `ActorPolicy` singleton) reaches the graph from four sources:
//!
//! - `--actor-files` — standalone `.actor` / `.json` policy files (#236);
//! - inline `actors { … }` blocks in `.mox` models (#237, upstream
//!   `phero_ir::Package::actors`, the same block type as `.actor`);
//! - `.ifml` `import "x.actor"` statements (the legacy path);
//! - the `.actor` imports of the cases a `.ddd` design owns (#874).
//!
//! Every source converges on [`crate::ifml_actor_import::ingest_actor_policy_merged`],
//! which runs [`trim_against_graph`] first. The overlap rule (#238, decided
//! in the #227 triage): the SAME declaration reached twice — the same file
//! through two sources, or an identical redeclaration in a second file —
//! collapses to one graph node; a DIVERGENT redeclaration (an actor with a
//! different `kind`/`extends`, a capability bound to a different class, a
//! grant whose permit/forbid set differs) is a hard
//! [`Error::PolicyConflict`] naming both declaring sources. Each node
//! carries its declaring source (`ActorNode::source`) so the error can name
//! the first one even across passes.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use codegraph_core::traits::{GraphIngestor, GraphQuerier};
use codegraph_core::types::{
    ActorNode, ActorPolicyModel, ActorPolicyNode, CapabilityNode, GrantEdge, GrantSessionKind,
};
use phero_ir::ActorModel;

use crate::error::{Error, Result};
use codegraph_core::error::PolicyConflict;

/// One compiled policy and the source that declared it (a policy file path,
/// or the `.mox` file whose package carries inline `actors` blocks).
#[derive(Debug, Clone)]
pub struct PolicySource {
    /// Human-readable source label — the path as given / resolved.
    pub label: String,
    /// The compiled actor model.
    pub model: ActorModel,
}

/// The rendered declaration of an actor, used both as the identity
/// comparison and in the conflict message. An unspecified kind is the
/// default human audience (`policy_rls`'s reading), so `kind: None` and
/// `kind: human` are the same declaration.
fn actor_decl(actor: &ActorNode) -> String {
    let kind = actor.kind.as_deref().unwrap_or("human");
    match &actor.extends {
        Some(base) => format!("`{kind} {} extends {base}`", actor.name),
        None => format!("`{kind} {}`", actor.name),
    }
}

fn capability_decl(capability: &CapabilityNode) -> String {
    match capability.scope {
        Some(scope) => format!(
            "`{} on {} {{ scope {} }}`",
            capability.name,
            capability.class,
            scope.as_str()
        ),
        None => format!("`{} on {}`", capability.name, capability.class),
    }
}

/// A grant's identity WITHOUT its effect: the permit/forbid set over this key
/// is what two sources must agree on.
type GrantKey = (String, String, Option<String>, &'static str);

fn grant_key(grant: &GrantEdge) -> GrantKey {
    (
        grant.actor.clone(),
        grant.capability.clone(),
        grant.when.clone(),
        grant.session_kind.as_str(),
    )
}

fn grant_name(key: &GrantKey) -> String {
    let mut name = format!("{} -> {}", key.0, key.1);
    if key.3 != GrantSessionKind::Any.as_str() {
        name = format!("{name} ({} sessions)", key.3);
    }
    if let Some(when) = &key.2 {
        name = format!("{name} when ({when})");
    }
    name
}

fn effects_decl(effects: &BTreeSet<String>) -> String {
    let joined: Vec<&str> = effects.iter().map(String::as_str).collect();
    format!("`{}`", joined.join(" + "))
}

fn label(source: Option<&String>) -> String {
    source
        .cloned()
        .unwrap_or_else(|| "an earlier policy source".to_string())
}

/// Merge compiled policies from several sources into ONE graph policy:
/// actors/capabilities deduplicated by name (an identical redeclaration
/// collapses, a divergent one is a [`Error::PolicyConflict`]), grants
/// deduplicated by their full key, every `never_both` group kept.
pub fn merge_policy_sources(sources: &[PolicySource]) -> Result<ActorPolicyModel> {
    let policies: Vec<ActorPolicyModel> = sources
        .iter()
        .map(|source| {
            crate::ifml_actor_import::actor_policy_from_source(&source.model, Some(&source.label))
        })
        .collect();
    merge_policies_checked(policies)
}

/// [`merge_policy_sources`] over already-converted policies (each node's
/// `source` names its declaring file).
pub fn merge_policies_checked(policies: Vec<ActorPolicyModel>) -> Result<ActorPolicyModel> {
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
    // Per-key effect sets, per source, so one source may legitimately carry
    // both a permit and a forbid on a key while two sources must agree.
    let mut grant_effects: BTreeMap<GrantKey, (BTreeSet<String>, Option<String>)> = BTreeMap::new();
    for policy in policies {
        let source = declaring_source(&policy);
        for actor in policy.actors {
            match merged.actors.iter().find(|known| known.name == actor.name) {
                Some(known) if actor_decl(known) == actor_decl(&actor) => {}
                Some(known) => {
                    return Err(Error::PolicyConflict(Box::new(PolicyConflict {
                        what: "actor",
                        name: actor.name.clone(),
                        first: label(known.source.as_ref()),
                        first_decl: actor_decl(known),
                        second: label(actor.source.as_ref()),
                        second_decl: actor_decl(&actor),
                    })));
                }
                None => merged.actors.push(actor),
            }
        }
        for capability in policy.capabilities {
            match merged
                .capabilities
                .iter()
                .find(|known| known.name == capability.name)
            {
                Some(known)
                    if known.class == capability.class && known.scope == capability.scope => {}
                Some(known) => {
                    return Err(Error::PolicyConflict(Box::new(PolicyConflict {
                        what: "capability",
                        name: capability.name.clone(),
                        first: label(known.source.as_ref()),
                        first_decl: capability_decl(known),
                        second: label(capability.source.as_ref()),
                        second_decl: capability_decl(&capability),
                    })));
                }
                None => merged.capabilities.push(capability),
            }
        }
        let mut local: BTreeMap<GrantKey, BTreeSet<String>> = BTreeMap::new();
        for grant in &policy.grants {
            local
                .entry(grant_key(grant))
                .or_default()
                .insert(grant.effect.clone());
        }
        for (key, effects) in local {
            match grant_effects.get(&key) {
                Some((known, _)) if *known == effects => {}
                Some((known, known_source)) => {
                    return Err(Error::PolicyConflict(Box::new(PolicyConflict {
                        what: "grant",
                        name: grant_name(&key),
                        first: label(known_source.as_ref()),
                        first_decl: effects_decl(known),
                        second: label(source.as_ref()),
                        second_decl: effects_decl(&effects),
                    })));
                }
                None => {
                    grant_effects.insert(key, (effects, source.clone()));
                }
            }
        }
        for grant in policy.grants {
            if !merged.grants.contains(&grant) {
                merged.grants.push(grant);
            }
        }
        for block in policy.policy.blocks {
            if !merged.policy.blocks.contains(&block) {
                merged.policy.blocks.push(block);
            }
        }
        merged.policy.never_both.extend(policy.policy.never_both);
        for purpose in policy.policy.purposes {
            if !merged.policy.purposes.contains(&purpose) {
                merged.policy.purposes.push(purpose);
            }
        }
        for delegation in policy.policy.delegations {
            if !merged.policy.delegations.contains(&delegation) {
                merged.policy.delegations.push(delegation);
            }
        }
    }
    Ok(merged)
}

/// The source that declared a converted policy: its first actor's, else its
/// first capability's (a grants-only block).
fn declaring_source(policy: &ActorPolicyModel) -> Option<String> {
    policy
        .actors
        .iter()
        .find_map(|actor| actor.source.clone())
        .or_else(|| {
            policy
                .capabilities
                .iter()
                .find_map(|capability| capability.source.clone())
        })
}

/// Check `model` against the policy the graph already holds and drop what it
/// already carries: an actor/capability the graph holds identically is not
/// ingested again (one node per declaration, issue #238); a divergent one is
/// a hard [`Error::PolicyConflict`] naming both sources. Grants are compared
/// by their permit/forbid SET per key — a key both sides declare must carry
/// the same effects.
pub async fn trim_against_graph(
    querier: &dyn GraphQuerier,
    model: &mut ActorPolicyModel,
) -> Result<()> {
    let stored_actors = querier.get_actors().await.map_err(Error::Graph)?;
    let stored_capabilities = querier.get_capabilities().await.map_err(Error::Graph)?;
    let stored_grants = querier.get_grants().await.map_err(Error::Graph)?;

    for actor in &model.actors {
        if let Some(known) = stored_actors.iter().find(|known| known.name == actor.name)
            && actor_decl(known) != actor_decl(actor)
        {
            return Err(Error::PolicyConflict(Box::new(PolicyConflict {
                what: "actor",
                name: actor.name.clone(),
                first: label(known.source.as_ref()),
                first_decl: actor_decl(known),
                second: label(actor.source.as_ref()),
                second_decl: actor_decl(actor),
            })));
        }
    }
    for capability in &model.capabilities {
        if let Some(known) = stored_capabilities
            .iter()
            .find(|known| known.name == capability.name)
            && (known.class != capability.class || known.scope != capability.scope)
        {
            return Err(Error::PolicyConflict(Box::new(PolicyConflict {
                what: "capability",
                name: capability.name.clone(),
                first: label(known.source.as_ref()),
                first_decl: capability_decl(known),
                second: label(capability.source.as_ref()),
                second_decl: capability_decl(capability),
            })));
        }
    }

    let mut stored_effects: BTreeMap<GrantKey, BTreeSet<String>> = BTreeMap::new();
    for grant in &stored_grants {
        stored_effects
            .entry(grant_key(grant))
            .or_default()
            .insert(grant.effect.clone());
    }
    let mut new_effects: BTreeMap<GrantKey, BTreeSet<String>> = BTreeMap::new();
    for grant in &model.grants {
        new_effects
            .entry(grant_key(grant))
            .or_default()
            .insert(grant.effect.clone());
    }
    for (key, effects) in &new_effects {
        if let Some(known) = stored_effects.get(key)
            && known != effects
        {
            let first = stored_actors
                .iter()
                .find(|actor| actor.name == key.0)
                .and_then(|actor| actor.source.clone());
            let second = model
                .actors
                .iter()
                .find(|actor| actor.name == key.0)
                .and_then(|actor| actor.source.clone())
                .or_else(|| declaring_source(model));
            return Err(Error::PolicyConflict(Box::new(PolicyConflict {
                what: "grant",
                name: grant_name(key),
                first: label(first.as_ref()),
                first_decl: effects_decl(known),
                second: label(second.as_ref()),
                second_decl: effects_decl(effects),
            })));
        }
    }

    let stored_actor_names: HashSet<&str> = stored_actors
        .iter()
        .map(|actor| actor.name.as_str())
        .collect();
    let stored_capability_names: HashSet<&str> = stored_capabilities
        .iter()
        .map(|capability| capability.name.as_str())
        .collect();
    model
        .actors
        .retain(|actor| !stored_actor_names.contains(actor.name.as_str()));
    model
        .capabilities
        .retain(|capability| !stored_capability_names.contains(capability.name.as_str()));
    Ok(())
}

/// Compile each explicit `--actor-files` input (issue #236). Unlike a policy
/// IMPORT (warn-and-continue), an explicitly named file that is missing, has
/// an unsupported extension, or fails to compile is a hard
/// [`Error::ActorModel`] — the `--mox-files` / `--ddd-files` explicit-input
/// contract. The same canonical file named twice compiles once.
pub fn compile_actor_files(paths: &[PathBuf]) -> Result<Vec<PolicySource>> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut sources = Vec::new();
    for path in paths {
        let key = path.canonicalize().unwrap_or_else(|_| path.clone());
        if !seen.insert(key) {
            continue;
        }
        let model = crate::ifml_actor_import::compile_actor_file(path).map_err(|reason| {
            Error::ActorModel {
                file: path.display().to_string(),
                reason,
            }
        })?;
        sources.push(PolicySource {
            label: path.display().to_string(),
            model,
        });
    }
    Ok(sources)
}

/// Ingest compiled policy sources: merge them (divergence-checked), then land
/// the merge through the shared graph-aware writer. Returns the number of
/// sources ingested.
pub async fn ingest_policy_sources(
    ingestor: &dyn GraphIngestor,
    querier: &dyn GraphQuerier,
    sources: &[PolicySource],
) -> Result<usize> {
    if sources.is_empty() {
        return Ok(0);
    }
    let merged = merge_policy_sources(sources)?;
    crate::ifml_actor_import::ingest_actor_policy_merged(ingestor, querier, merged).await?;
    Ok(sources.len())
}

/// Compile and ingest the `--actor-files` inputs (driver pass 1a′,
/// issue #236). Returns the number of policy files ingested.
pub async fn ingest_actor_files(
    ingestor: &dyn GraphIngestor,
    querier: &dyn GraphQuerier,
    paths: &[PathBuf],
) -> Result<usize> {
    let sources = compile_actor_files(paths)?;
    ingest_policy_sources(ingestor, querier, &sources).await
}

/// The inline `actors { … }` blocks of a compiled `.mox` model (issue #237),
/// one [`PolicySource`] per package that carries any, labelled with the
/// `.mox` file declaring that package (falling back to the package name).
/// `sources` are the `(path, text)` pairs the model was compiled from.
pub fn inline_mox_policies(
    model: &phero_ir::Model,
    sources: &[(String, String)],
) -> Vec<PolicySource> {
    let file_of = |package: &str| -> String {
        sources
            .iter()
            .find(|(_, text)| {
                crate::ingest::mox_ingest::scan_package_name(text).as_deref() == Some(package)
            })
            .map(|(path, _)| path.clone())
            .unwrap_or_else(|| format!("package {package}"))
    };
    model
        .packages
        .iter()
        .filter(|package| !package.actors.is_empty())
        .map(|package| PolicySource {
            label: file_of(&package.name),
            model: ActorModel {
                format_version: phero_ir::ACTOR_MODEL_FORMAT_VERSION,
                blocks: package.actors.clone(),
            },
        })
        .collect()
}
