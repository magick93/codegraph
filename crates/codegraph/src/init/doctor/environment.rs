//! Doctor checks over the project around the models: profiles, media storage,
//! the graph cache and the codegraph rev pin.

use std::fs;
use std::path::{Path, PathBuf};

use super::DoctorArgs;

/// Extract every `rev = "<sha>"` value from lines that reference the
/// magick93/codegraph.git dependency (rev may sit on the following line).
pub(super) fn extract_codegraph_revs(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut revs = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if !line.contains("magick93/codegraph.git") {
            continue;
        }
        let mut window = String::from(*line);
        if let Some(next) = lines.get(i + 1) {
            window.push(' ');
            window.push_str(next);
        }
        let mut rest = window.as_str();
        while let Some(pos) = rest.find("rev") {
            let after = &rest[pos + 3..];
            let Some(eq) = after.find('=') else { break };
            let after_eq = after[eq + 1..].trim_start();
            let Some(stripped) = after_eq.strip_prefix('"') else {
                break;
            };
            let Some(end) = stripped.find('"') else { break };
            if !stripped[..end].is_empty() {
                revs.push(stripped[..end].to_string());
            }
            rest = &stripped[end + 1..];
        }
    }
    revs
}

/// Explain the persisted-graph cache state (issue #275 follow-up). A missing
/// marker or a changed inputs hash means the next `run` cold-ingests; a
/// matching hash means generation alone runs. This is diagnostic only — the
/// cache is an optimization, never a correctness gate.
pub(super) fn check_graph_cache(args: &DoctorArgs) -> usize {
    let cache_dir = args
        .config
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".graph-cache");
    let marker = cache_dir.join(crate::artifact::CACHE_INPUTS_MARKER);
    if !cache_dir.exists() || !marker.exists() {
        println!(
            "INFO graph-cache — absent at {} (the next run cold-ingests; create it by running through the cached wrapper)",
            cache_dir.display()
        );
        return 0;
    }
    let stored = match fs::read_to_string(&marker) {
        Ok(text) => text,
        Err(e) => {
            println!(
                "INFO graph-cache — unreadable marker {}: {e} (the next run cold-ingests)",
                marker.display()
            );
            return 0;
        }
    };
    let mut parts = stored.split_whitespace();
    let stored_hash = parts.next().unwrap_or_default();
    let node_count = parts.next().unwrap_or("?");
    let sources = crate::driver::SourceArgs {
        schemas: args.schemas.as_deref(),
        classifier: args.classifier.as_deref(),
        mox_files: &args.mox_files,
        rosetta_files: &args.rosetta_files,
        ddd_files: &args.ddd_files,
        evt_files: &args.evt_files,
        deploy_files: &args.deploy_files,
        actor_files: &args.actor_files,
        ifml_files: &args.ifml_files,
        // Doctor takes no OpenAPI files; the "cold" line below says so.
        openapi_files: &[],
    };
    let inputs = codegraph_config::config::parse_domain_config(&args.config)
        .map_err(|e| crate::error::Error::Config(e.to_string()))
        .and_then(|config| {
            crate::driver::collect_cache_inputs(
                &sources,
                &args.config,
                &config,
                args.config.parent(),
            )
        });
    let Ok(files) = inputs else {
        println!(
            "INFO graph-cache — cannot hash the current inputs (the next run recomputes; cache state unknown)"
        );
        return 0;
    };
    let current = crate::artifact::inputs_hash(&files);
    if current == stored_hash {
        let short = &current[..12.min(current.len())];
        println!(
            "PASS graph-cache — warm (inputs hash {short}…, {node_count} nodes; graph format v{} / storage gen {})",
            crate::artifact::FORMAT_VERSION,
            codegraph_grafeo::schema_ddl::GRAFEO_STORAGE_GENERATION
        );
    } else {
        println!(
            "INFO graph-cache — cold: inputs changed since the cache was written (next run re-ingests — expected after model/config edits, and always reported when the run ingests OpenAPI files, which doctor does not take)"
        );
    }
    0
}

/// Compare the Cargo.toml codegraph rev pins against this binary's embedded
/// rev. Returns the number of warnings raised.
pub(super) fn check_codegraph_rev() -> usize {
    let cargo_toml = match std::env::current_dir() {
        Ok(cwd) => cwd.join("Cargo.toml"),
        Err(_) => PathBuf::from("Cargo.toml"),
    };
    if !cargo_toml.is_file() {
        println!("WARN no Cargo.toml in current directory — rev check skipped");
        return 1;
    }
    let text = match fs::read_to_string(&cargo_toml) {
        Ok(t) => t,
        Err(e) => {
            println!("WARN cannot read {} — {e}", cargo_toml.display());
            return 1;
        }
    };
    let revs = extract_codegraph_revs(&text);
    if revs.is_empty() {
        if text.contains("magick93/codegraph.git") {
            println!("WARN Cargo.toml pins codegraph crates without a git rev (branch/tag deps)");
            println!("     hint: pin codegraph deps with rev = \"<sha>\"");
            return 1;
        }
        if text.contains("codegraph") && text.contains("path =") {
            println!("PASS Cargo.toml uses local codegraph path deps (development mode)");
            return 0;
        }
        println!("WARN Cargo.toml pins codegraph crates without a git rev (branch/tag deps)");
        println!("     hint: pin codegraph deps with rev = \"<sha>\"");
        return 1;
    }
    let embedded = crate::rev::codegraph_rev();
    if embedded.is_empty() {
        println!("WARN this binary has no embedded rev — cannot compare Cargo.toml pins");
        return 1;
    }
    if revs.iter().any(|r| r != embedded) {
        println!("WARN Cargo.toml pins codegraph rev {revs:?} but this binary is {embedded}");
        println!("     hint: update the rev pins to match the codegraph binary you generate with");
        1
    } else {
        println!("PASS Cargo.toml pins codegraph rev {embedded}");
        0
    }
}

/// The resolved-profile PASS line plus the API-key authorization INFO line.
pub(super) fn report_profiles_pass(plan: &crate::profile::BuildPlan) {
    println!(
        "PASS profiles.toml — {} entity, {} domain, {} global generator(s)",
        plan.entity_generators.len(),
        plan.domain_generators.len(),
        plan.global_generators.len()
    );
    report_api_key_authz(plan);
}

/// The resolved API-key authorization mode (issue #635), as an INFO line.
/// Doctor holds no graph, so the policy-aware consequence (the ops whose
/// gates keys skip / the capabilities no key reaches) is the run path's
/// `api_key_authz` Warning; doctor names the mode and what it means.
pub(super) fn report_api_key_authz(plan: &crate::profile::BuildPlan) {
    let authz = plan.api_key_authz;
    let meaning = match authz.mode {
        crate::profile::ApiKeyMode::Bypass => {
            "API-key sessions skip the actor-policy capability / never_both / grant-when \
             gates (scope + tenancy RLS and op-level `when` still apply)"
        }
        crate::profile::ApiKeyMode::Agent => {
            "API-key sessions are agent principals: agent-admitting grants authorize \
             them, human-only grants deny them (403)"
        }
        crate::profile::ApiKeyMode::Delegated => {
            "API-key sessions act as the user who minted them (the creator's current \
             org role, a human session); a key with no member creator answers 401"
        }
        crate::profile::ApiKeyMode::PerKey => {
            "each API key is stamped at mint time: `agent` keys are agent principals, \
             `human` keys act as the user who minted them"
        }
    };
    println!(
        "INFO api-key authorization — api_key_mode = \"{}\", unmodified_grants = \"{}\": {meaning}{}",
        authz.mode.as_str(),
        authz.unmodified_grants.as_str(),
        if authz.rls_plane {
            "; the policy-derived RLS carries the session-kind predicate (session_kind_planes \"rls\")"
        } else {
            ""
        }
    );
}

/// What the profiles.toml leg of doctor contributes.
pub(super) struct ProfilesCheck {
    pub(super) hard_failures: usize,
    pub(super) soft_warnings: usize,
    pub(super) plan: Option<crate::profile::BuildPlan>,
    /// Issue #18: the resolved npm scope of the generated UI's component
    /// packages (explicit `meta.ui_package_scope`, else kebab(app_name));
    /// `None` when the plan builds no UI scaffold.
    pub(super) ui_package_scope: Option<String>,
}

/// Load + resolve profiles.toml into a BuildPlan (PASS/FAIL/WARN printed).
pub(super) fn check_profiles(args: &DoctorArgs) -> ProfilesCheck {
    let mut out = ProfilesCheck {
        hard_failures: 0,
        soft_warnings: 0,
        plan: None,
        ui_package_scope: None,
    };
    let profiles_path = args
        .profiles_config
        .clone()
        .unwrap_or_else(|| PathBuf::from("profiles.toml"));
    if !profiles_path.exists() {
        out.soft_warnings += 1;
        println!("WARN no profiles.toml — running all generators");
        println!("     hint: run `codegraph init` to scaffold one");
        return out;
    }
    match crate::profile::load_and_resolve_profile(&profiles_path, "default", None).and_then(
        |resolved| {
            let registry = crate::profile::CapabilityRegistry::new();
            let plan = crate::profile::BuildPlan::from_profile(&resolved, &registry)?;
            let retired = crate::init::retired_generators::report_retired_generators(&resolved);
            Ok((plan, resolved.meta, retired))
        },
    ) {
        Ok((plan, meta, retired)) => {
            out.soft_warnings += retired;
            report_profiles_pass(&plan);
            // Issue #970 §2: the lifecycle-trait templates render only with a
            // hooks-api crate; without one the generator is a no-op.
            if plan.has_entity_gen("lifecycle_trait")
                && meta
                    .hooks_api_crate
                    .as_deref()
                    .unwrap_or_default()
                    .is_empty()
            {
                out.soft_warnings += 1;
                println!(
                    "WARN hooks — the plan runs `lifecycle_trait`, but no `meta.hooks_api_crate` \
                     is set, so it emits nothing"
                );
                println!(
                    "     hint: set meta.hooks_api_crate in profiles.toml, or drop \
                     `lifecycle_trait` from the profile"
                );
            }
            match crate::init::ui_packages::resolve_doctor_scope(&plan, &meta) {
                Ok(scope) => out.ui_package_scope = scope,
                Err(e) => {
                    out.hard_failures += 1;
                    println!("FAIL profiles.toml — {e}");
                }
            }
            out.plan = Some(plan);
        }
        Err(e) => {
            out.hard_failures += 1;
            println!("FAIL profiles.toml — {e}");
            println!(
                "     hint: fix profile config in {}",
                profiles_path.display()
            );
        }
    }
    out
}

/// The doctor's `[media]` checks; returns `(hard_failures, soft_warnings)`.
///
/// Media storage (issue #625 PR-A): the provider capability matrix and
/// the key template need no graph — doctor runs the same check the run
/// path runs (generate::media::validate_media_matrix_and_template), so
/// doctor and generation cannot drift. Structural `[media]` checks ride
/// the domains.toml parse in `cmd_doctor`. Hard failure on mismatch; an INFO line
/// per configured domain keeps the plane visible.
pub(super) fn check_media(config: &codegraph_config::DomainConfig) -> (usize, usize) {
    let mut counts = (0, 0);
    for (name, entry) in &config.domains {
        let Some(media) = &entry.media else {
            continue;
        };
        // Issue #795: a plain-http s3 endpoint ships credentials-signed
        // requests (and the bytes) in clear text. Fine for a loopback
        // dev store; anything else is a WARN, never silent.
        if let Some(endpoint) = codegraph_generate::media::plan::insecure_s3_endpoint(media) {
            counts.1 += 1;
            println!(
                "WARN media — {name}: media.s3.endpoint {endpoint:?} is plain http:// on a \
                 non-loopback host — object bytes and signed requests travel unencrypted"
            );
            println!("     hint: use an https:// endpoint outside local development");
        }
        match codegraph_generate::media::plan::validate_media_matrix_and_template(name, media) {
            Ok(()) => println!(
                "INFO media — {name}: {} / {} (bucket \"{}\")",
                media.provider.as_str(),
                media.upload_mode.as_str(),
                media.bucket
            ),
            Err(e) => {
                counts.0 += 1;
                println!("FAIL media — {e}");
            }
        }
    }
    // One provider per app in v1 (issue #625 PR-B): the SAME check the
    // run path runs, so doctor and generation cannot drift.
    if let Err(e) = codegraph_generate::media::validate_media_provider_consistency(config) {
        counts.0 += 1;
        println!("FAIL media — {e}");
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_codegraph_revs_finds_pins_on_same_and_next_line() {
        let text = r#"
[dependencies]
codegraph = { git = "https://github.com/magick93/codegraph.git", rev = "aaaa" }
codegraph-config = { git = "https://github.com/magick93/codegraph.git",
                     rev = "bbbb" }
other = "0.1"
"#;
        let revs = extract_codegraph_revs(text);
        assert_eq!(revs, vec!["aaaa".to_string(), "bbbb".to_string()]);
    }
}
