//! Resolves the signatures of bound functions on the plane that calls them.

use std::collections::{BTreeSet, HashMap, HashSet};

use codegraph_config::{DomainConfig, FunctionExposure, FunctionImplementation};
use codegraph_core::error::Error;
use codegraph_core::traits::GraphQuerier;

use super::{FunctionSurface, binding_of};
use crate::ddd::functions_api::resolve_api_type;
use crate::ddd::functions_sql::{SqlFnPlan, plan_sql_function, resolve_sql_type};
use crate::error::Result;

/// Issue #337 B1: resolves the API-plane types of every HTTP-exposed
/// function so the emitted DTOs, handler calls, and signatures agree and
/// compile. Issue #450 slice C: `implementation = "external"` resolves the
/// same way — its typed req/resp structs ride the same serde surface.
/// Everything else keeps today's verbatim signatures. Unresolvable types are
/// a hard generation error naming the function and the input — never a bare
/// name (the #517 contract).
///
/// Returns the imports each resolved function needs, by function name.
pub(super) async fn resolve_api_signatures(
    db: &dyn GraphQuerier,
    domain: &str,
    config: &DomainConfig,
    surfaces: &mut [FunctionSurface],
) -> Result<HashMap<String, BTreeSet<String>>> {
    let suffix = &config.defaults.type_suffix;
    let mut imports_by_fn = HashMap::new();
    for surface in surfaces {
        let (implementation, exposure) = binding_of(config, surface);
        if exposure != FunctionExposure::Http && implementation != FunctionImplementation::External
        {
            continue;
        }
        let function = &surface.node.name;
        let fail = |reason: String| {
            Error::Config(format!(
                "function '{function}': {reason} — exposed and manual functions need \
                 primitive, codelist, or entity-typed signatures",
            ))
        };
        let mut imports = BTreeSet::new();
        for (slot, input) in surface.args.iter_mut().zip(&surface.node.inputs) {
            let arg = resolve_api_type(db, domain, &input.type_ref, suffix)
                .await
                .map_err(fail)?;
            imports.extend(arg.import);
            slot.1 = arg.rust_type;
        }
        if let (Some(slot), Some(output)) = (&mut surface.output, &surface.node.output) {
            let arg = resolve_api_type(db, domain, &output.type_ref, suffix)
                .await
                .map_err(fail)?;
            imports.extend(arg.import);
            slot.1 = arg.rust_type;
        }
        imports_by_fn.insert(function.clone(), imports);
    }
    Ok(imports_by_fn)
}

/// Issue #450 slice B: `implementation = "sql"` resolves the signature on the
/// sql plane (primitives, dates-as-text, codelists — hard error naming the
/// function otherwise) and plans the Postgres body. The migration itself is
/// the global `functions_sql` generator; the functions plane emits the call
/// side (`SqlFnImpls` trait + `DefaultSqlImpls`).
pub(super) async fn plan_sql_functions(
    db: &dyn GraphQuerier,
    domain: &str,
    config: &DomainConfig,
    surfaces: &mut [FunctionSurface],
) -> Result<Vec<SqlFnPlan>> {
    let mut sql_bound: Vec<&mut FunctionSurface> = surfaces
        .iter_mut()
        .filter(|s| binding_of(config, s).0 == FunctionImplementation::Sql)
        .collect();
    if sql_bound.is_empty() {
        return Ok(Vec::new());
    }
    let codelists: HashSet<String> = db
        .list_codelists()
        .await?
        .into_iter()
        .map(|c| c.name)
        .collect();
    // Existence gate only: the schema passed to `plan_sql_function`
    // below is the domain key itself (issue #702) — the declared
    // `postgres_schema` is validated equal to it by the consistency
    // gate.
    if !config.domains.contains_key(domain) {
        return Err(Error::Config(format!(
            "domain '{domain}' is not configured in domains.toml"
        )));
    }
    let mut plans = Vec::with_capacity(sql_bound.len());
    for surface in &mut sql_bound {
        let function = &surface.node.name;
        for (slot, input) in surface.args.iter_mut().zip(&surface.node.inputs) {
            let slot_name = format!("input '{}'", input.name);
            slot.1 = resolve_sql_type(function, &slot_name, &input.type_ref, &codelists)
                .map_err(Error::Config)?
                .0;
        }
        if let (Some(slot), Some(output)) = (&mut surface.output, &surface.node.output) {
            let slot_name = format!("output '{}'", output.name);
            slot.1 = resolve_sql_type(function, &slot_name, &output.type_ref, &codelists)
                .map_err(Error::Config)?
                .0;
        }
        // Issue #702: the DOMAIN key is the Postgres schema source of truth —
        // the schema the `functions_sql` migration created the function in.
        // The declared `postgres_schema` is validated equal to it (the
        // consistency gate).
        plans.push(plan_sql_function(&surface.node, domain, &codelists).map_err(Error::Config)?);
    }
    Ok(plans)
}
