//! Cornucopia `?include=` adapter emission (issue #781 P1).
//!
//! Split out of `cornucopia_repo.rs` (issue #751 file budget). This module owns
//! the three include-plane decisions the adapter file needs:
//!
//! * resolving the implementable include paths ([`resolve_cornucopia_include_targets`]),
//! * the import surface the target response + child hydration need
//!   ([`emit_include_imports`]),
//! * the inherent fetch methods themselves ([`emit_include_adapter`]).
//!
//! The response mapping is NOT re-implemented: [`emit_include_adapter`] calls
//! `cornucopia_repo::emit_response_expr`, the same chain the CRUD reads use, so
//! columns, codelists/numerics and child tables hydrate identically.

use codegraph_core::traits::GraphQuerier;

use crate::ProjectConfig;
use crate::code_writer::{CodeWriter, wln};
use crate::ddd::repository_emitter::{EntityTree, RepositoryImplEmitter};
use codegraph_config::DomainConfig;

use super::cornucopia_repo::{emit_response_expr_prefetched, emit_rows_prefetch, qmod};

/// One implemented `?include=` path plus the trees its emission needs (issue
/// #781 P1).
pub(crate) struct CornucopiaIncludeTargets {
    /// The resolved path (`fetch_method`, `response_rust_type`, segments).
    pub(crate) path: crate::api::include_path::ResolvedIncludePath,
    /// The first segment's entity tree (the fetch target; for a dot path, the
    /// intermediate the leaf is addressed through).
    pub(crate) target: EntityTree,
    /// The LEAF entity's tree for a one-hop dot path — `None` otherwise.
    pub(crate) leaf: Option<EntityTree>,
}

/// Resolve the implemented include paths and each target's tree, in
/// declaration order (issue #781 P1).
///
/// The path set comes from the SAME gate the handler uses, and the support
/// verdict from the SAME predicate — so the adapter surface cannot advertise
/// a path the handler refuses (or omit one it calls).
pub(crate) async fn resolve_cornucopia_include_targets(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    domain: &str,
    schema_title: &str,
) -> Vec<CornucopiaIncludeTargets> {
    let entity_cfg = config
        .domains
        .get(domain)
        .and_then(|d| d.get_entity_config(schema_title));
    let paths = crate::api::include_path::resolve_include_paths_for_entity(
        db,
        config,
        domain,
        schema_title,
        entity_cfg,
        project.is_workers_topology(),
    )
    .await
    .unwrap_or_default();
    let support = crate::api::include_plan::include_support_for(project);

    let mut out = Vec::new();
    for path in support.supported_paths(&paths) {
        let Some(seg) = path.segments.first() else {
            continue;
        };
        // A self-referencing include resolves the source's own module; the
        // target tree is recomputed from the same title (the response
        // mapping only reads columns/children, so the parent-scope parameter
        // is irrelevant here).
        let Ok(target) = RepositoryImplEmitter
            .query_entity_tree(db, &seg.schema_title, &seg.domain, config, None)
            .await
        else {
            continue;
        };
        // The dot shape maps the LEAF row (the intermediate only proves the
        // hop exists), so its tree is resolved too. A miss is a graph
        // inconsistency: skip the path (the handler's per-path verdict stays
        // authoritative, and no adapter method may reference a missing tree).
        let leaf = if path.segments.len() == 2 {
            let leaf_seg = &path.segments[1];
            match RepositoryImplEmitter
                .query_entity_tree(db, &leaf_seg.schema_title, &leaf_seg.domain, config, None)
                .await
            {
                Ok(tree) => Some(tree),
                Err(_) => continue,
            }
        } else {
            None
        };
        out.push(CornucopiaIncludeTargets {
            path: path.clone(),
            target,
            leaf,
        });
    }
    out
}

/// The leaf hop of a one-hop dot include (`customer.org` → the `organization`
/// tree), for the combined-response mapping.
pub(crate) struct IncludeLeafPlan<'a> {
    pub(crate) tree: &'a EntityTree,
    pub(crate) domain: &'a str,
    pub(crate) module_name: &'a str,
}

/// One implemented `?include=` path's adapter facts (issue #781 P1).
///
/// Borrowed from the resolved path + the target's own `EntityTree` so the
/// response mapping reuses the SAME emitter the CRUD reads use
/// ([`emit_response_expr`] — columns, codelist/numeric parsing, child-table
/// hydration) instead of a second mapping that could drift.
pub(crate) struct IncludeAdapterPlan<'a> {
    // Fields are read by `cornucopia_repo`'s generator (same crate).
    /// The annotated query function (`include_person_for_worker`).
    pub(crate) query_fn: String,
    /// The batch query function (`include_person_batch_for_worker`).
    pub(crate) batch_query_fn: String,
    /// The adapter method name — `ResolvedIncludePath::fetch_method`.
    pub(crate) fetch_method: &'a str,
    /// The adapter batch method name — `ResolvedIncludePath::batch_fetch_method`.
    pub(crate) batch_fetch_method: &'a str,
    /// The target's response type (`PersonResponse`).
    pub(crate) response_type: &'a str,
    /// Target segment domain / module (import construction).
    pub(crate) target_domain: &'a str,
    pub(crate) target_module: &'a str,
    /// The target entity's tree.
    pub(crate) target: &'a EntityTree,
    /// The shape the SQL/adapter/query planes implement for this path (the
    /// SAME classifier the handler reads).
    pub(crate) shape: crate::api::include_plan::CornucopiaIncludeShape,
    /// Whether the target's reverse FK is a REQUIRED genuine `EntityReference`
    /// (`IncludeSegment::reverse_fk_is_required`). Required ⇒ the batch key is
    /// a plain `Uuid`; optional ⇒ the key is `Option<Uuid>` and a NULL row is
    /// skipped. Only the array shape reads it.
    pub(crate) reverse_fk_is_required: bool,
    /// The leaf hop of a one-hop dot include (`customer.org`). `None` for
    /// every single-segment shape.
    pub(crate) leaf: Option<IncludeLeafPlan<'a>>,
    /// The combined response type the dot shape builds
    /// (`{FirstEntity}CombinedResponse`, defined in the source's
    /// `dto_included`).
    pub(crate) combined_type: Option<String>,
    /// The FIRST hop's annotated scalar query (`include_customer_for_invoice`)
    /// — the GET existence probe and the LIST "present sources" seed. Emitted
    /// by the SQL plane even when the first hop is not modelled on its own.
    pub(crate) intermediate_query_fn: Option<String>,
    /// The FIRST hop's annotated batch query (`include_customer_batch_for_invoice`).
    pub(crate) intermediate_batch_query_fn: Option<String>,
}

/// Imports the include hydration needs: the target's response DTO (and its
/// child DTOs) from the target module's `dto_response`, plus the target's
/// cornucopia query module for the child-table reads. Self-targets (a
/// self-referencing FK) already carry both through the header.
pub(crate) fn emit_include_imports(
    tree: &EntityTree,
    domain: &str,
    includes: &[IncludeAdapterPlan<'_>],
    code: &mut CodeWriter,
) {
    if includes.is_empty() {
        return;
    }
    let mut seen: std::collections::HashSet<String> =
        crate::ddd::repository_emitter::flatten_child_tables(&tree.child_tables)
            .into_iter()
            .map(|c| format!("{}Response", c.struct_name))
            .collect();
    seen.insert(format!("{}Response", tree.entity_name));
    let mut seen_modules: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut seen_combined: std::collections::HashSet<String> = std::collections::HashSet::new();
    for inc in includes {
        // The dot shape maps the LEAF row into the source module's combined
        // response; the intermediate's response type is never constructed, so
        // only the leaf's surface (plus the combined type itself) is imported.
        if let (Some(leaf), Some(combined)) = (inc.leaf.as_ref(), inc.combined_type.as_ref()) {
            if seen_combined.insert(combined.clone()) {
                wln!(code, "use super::dto_included::{};", combined);
            }
            let same_module = leaf.domain == domain && leaf.module_name == tree.module_name;
            if same_module {
                continue;
            }
            let leaf_resp = format!("{}Response", leaf.tree.entity_name);
            if seen.insert(leaf_resp.clone()) {
                wln!(
                    code,
                    "use crate::domain::{}::{}::dto_response::{};",
                    leaf.domain,
                    leaf.module_name,
                    leaf_resp
                );
            }
            for child in
                crate::ddd::repository_emitter::flatten_child_tables(&leaf.tree.child_tables)
            {
                let name = format!("{}Response", child.struct_name);
                if seen.insert(name.clone()) {
                    wln!(
                        code,
                        "use crate::domain::{}::{}::dto_response::{};",
                        leaf.domain,
                        leaf.module_name,
                        name
                    );
                }
            }
            if seen_modules.insert(format!("{}::{}", leaf.domain, leaf.module_name)) {
                wln!(
                    code,
                    "use cornucopia_queries::queries::{}::{};",
                    leaf.domain,
                    leaf.module_name
                );
            }
            continue;
        }
        let same_module = inc.target_domain == domain && inc.target_module == tree.module_name;
        if same_module {
            continue;
        }
        if seen.insert(inc.response_type.to_string()) {
            wln!(
                code,
                "use crate::domain::{}::{}::dto_response::{};",
                inc.target_domain,
                inc.target_module,
                inc.response_type
            );
        }
        for child in crate::ddd::repository_emitter::flatten_child_tables(&inc.target.child_tables)
        {
            let name = format!("{}Response", child.struct_name);
            if seen.insert(name.clone()) {
                wln!(
                    code,
                    "use crate::domain::{}::{}::dto_response::{};",
                    inc.target_domain,
                    inc.target_module,
                    name
                );
            }
        }
        if seen_modules.insert(format!("{}::{}", inc.target_domain, inc.target_module)) {
            wln!(
                code,
                "use cornucopia_queries::queries::{}::{};",
                inc.target_domain,
                inc.target_module
            );
        }
    }
}

/// Emit the inherent include-fetch impl block.
///
/// Scalar shape — GET: one target row addressed through the source's own FK
/// column. LIST: one row per source id, folded into
/// `HashMap<Uuid, Option<{Target}Response>>`.
///
/// Array shape (one-to-many) — GET: `Vec<{Target}Response>` (the DTO field is
/// `Option<Vec<…>>`; the handler wraps it in `Some`). LIST:
/// `HashMap<Uuid, Vec<{Target}Response>>` — seeded with an empty vec per
/// requested source id, then the rows pushed under the reverse FK the batch
/// SQL aliases to `source_id`. Both are the SeaORM batch contract, so the
/// `included` envelope serializes identically for both providers.
///
/// Dot shape (one hop, `customer.org`) — GET: the intermediate is probed
/// through its own scalar fetch (a target miss is `Ok(None)`), then the leaf
/// row is mapped into `{First}CombinedResponse`'s leaf field. LIST: the
/// intermediate batch seeds one default combined per source that HAS a target
/// (the SeaORM dot batch's "present combos only" contract), then the leaf rows
/// keyed by SOURCE id fill the leaf field — so the handler's accumulation sees
/// the same `HashMap<Uuid, Combined>` shape on both providers.
pub(crate) fn emit_include_adapter(
    tree: &EntityTree,
    includes: &[IncludeAdapterPlan<'_>],
    code: &mut CodeWriter,
) {
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "/// `?include=` hydration helpers (issue #781 P1).\n\
         ///\n\
         /// The response mapping is the SAME `emit_response_expr` chain the CRUD\n\
         /// reads use, so columns, codelists/numerics, and child tables hydrate\n\
         /// identically. Child-table reads run per row (one query per row/child),\n\
         /// matching the SeaORM include fetches' N+1 shape.\n\
         impl {entity_name}RepositoryImpl {{",
        entity_name = tree.entity_name
    );
    for inc in includes {
        match inc.shape {
            crate::api::include_plan::CornucopiaIncludeShape::SingleArray => {
                emit_include_adapter_array(inc, &qmod, code)
            }
            crate::api::include_plan::CornucopiaIncludeShape::SingleScalar => {
                emit_include_adapter_scalar(inc, &qmod, code)
            }
            crate::api::include_plan::CornucopiaIncludeShape::Dot => {
                emit_include_adapter_dot(inc, &qmod, code)
            }
        }
    }
    wln!(code, "}}");
}

/// The scalar (many-to-one) adapter pair.
fn emit_include_adapter_scalar(inc: &IncludeAdapterPlan<'_>, qmod: &str, code: &mut CodeWriter) {
    let resp = inc.response_type;
    // ── single (GET) ────────────────────────────────────────────────────
    wln!(code);
    wln!(
        code,
        "    pub async fn {}<C: GenericClient + Sync>(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       source_id: Uuid,\n\
         \x20   ) -> Result<Option<{resp}>, Box<dyn std::error::Error + Send + Sync>> {{",
        inc.fetch_method
    );
    wln!(
        code,
        "        let rows = {qmod}::{query_fn}().bind(db, &source_id).all().await.map_err(|e| e.to_string())?;",
        query_fn = inc.query_fn
    );
    wln!(code, "        let mut out: Option<{resp}> = None;");
    emit_rows_prefetch(inc.target, code, "rows", "        ");
    wln!(code, "        for row in rows {{");
    emit_response_expr_prefetched(
        inc.target,
        code,
        "row",
        "            ",
        "            let resp = ",
    );
    wln!(code, "            ;");
    wln!(code, "            out = Some(resp);");
    wln!(code, "        }}");
    wln!(code, "        Ok(out)");
    wln!(code, "    }}");

    // ── batch (LIST) ────────────────────────────────────────────────────
    wln!(code);
    wln!(
        code,
        "    pub async fn {}<C: GenericClient + Sync>(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       source_ids: &[Uuid],\n\
         \x20   ) -> Result<std::collections::HashMap<Uuid, Option<{resp}>>, Box<dyn std::error::Error + Send + Sync>> {{",
        inc.batch_fetch_method
    );
    wln!(
        code,
        "        let rows = {qmod}::{batch_query_fn}().bind(db, &source_ids).all().await.map_err(|e| e.to_string())?;",
        batch_query_fn = inc.batch_query_fn
    );
    wln!(
        code,
        "        let mut result: std::collections::HashMap<Uuid, Option<{resp}>> = std::collections::HashMap::new();"
    );
    wln!(code, "        for id in source_ids {{");
    wln!(code, "            result.insert(*id, None);");
    wln!(code, "        }}");
    emit_rows_prefetch(inc.target, code, "rows", "        ");
    wln!(code, "        for row in rows {{");
    emit_response_expr_prefetched(
        inc.target,
        code,
        "row",
        "            ",
        "            let resp = ",
    );
    wln!(code, "            ;");
    wln!(
        code,
        "            result.insert(row.source_id, Some(resp));"
    );
    wln!(code, "        }}");
    wln!(code, "        Ok(result)");
    wln!(code, "    }}");
}

/// The array (one-to-many, reverse FK) adapter pair.
fn emit_include_adapter_array(inc: &IncludeAdapterPlan<'_>, qmod: &str, code: &mut CodeWriter) {
    let resp = inc.response_type;
    // ── single (GET) — the whole collection ─────────────────────────────
    wln!(code);
    wln!(
        code,
        "    pub async fn {}<C: GenericClient + Sync>(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       source_id: Uuid,\n\
         \x20   ) -> Result<Vec<{resp}>, Box<dyn std::error::Error + Send + Sync>> {{",
        inc.fetch_method
    );
    wln!(
        code,
        "        let rows = {qmod}::{query_fn}().bind(db, &source_id).all().await.map_err(|e| e.to_string())?;",
        query_fn = inc.query_fn
    );
    wln!(
        code,
        "        let mut out: Vec<{resp}> = Vec::with_capacity(rows.len());"
    );
    emit_rows_prefetch(inc.target, code, "rows", "        ");
    wln!(code, "        for row in rows {{");
    emit_response_expr_prefetched(
        inc.target,
        code,
        "row",
        "            ",
        "            let resp = ",
    );
    wln!(code, "            ;");
    wln!(code, "            out.push(resp);");
    wln!(code, "        }}");
    wln!(code, "        Ok(out)");
    wln!(code, "    }}");

    // ── batch (LIST) — grouped by source id ─────────────────────────────
    wln!(code);
    wln!(
        code,
        "    pub async fn {}<C: GenericClient + Sync>(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       source_ids: &[Uuid],\n\
         \x20   ) -> Result<std::collections::HashMap<Uuid, Vec<{resp}>>, Box<dyn std::error::Error + Send + Sync>> {{",
        inc.batch_fetch_method
    );
    wln!(
        code,
        "        let rows = {qmod}::{batch_query_fn}().bind(db, &source_ids).all().await.map_err(|e| e.to_string())?;",
        batch_query_fn = inc.batch_query_fn
    );
    wln!(
        code,
        "        let mut result: std::collections::HashMap<Uuid, Vec<{resp}>> = std::collections::HashMap::new();"
    );
    wln!(code, "        for id in source_ids {{");
    wln!(
        code,
        "            result.entry(*id).or_insert_with(Vec::new);"
    );
    wln!(code, "        }}");
    emit_rows_prefetch(inc.target, code, "rows", "        ");
    wln!(code, "        for row in rows {{");
    if inc.reverse_fk_is_required {
        // Required genuine EntityReference: the reverse FK is a plain Uuid.
        wln!(code, "            let key = row.source_id;");
    } else {
        // Nullable FK: the batch predicate never MATCHES a NULL, but the row
        // field types as Option, so the NULL arm is unreachable-by-construction
        // and must still be spelled.
        wln!(code, "            let key = match row.source_id {{");
        wln!(code, "                Some(v) => v,");
        wln!(code, "                None => continue,");
        wln!(code, "            }};");
    }
    emit_response_expr_prefetched(
        inc.target,
        code,
        "row",
        "            ",
        "            let resp = ",
    );
    wln!(code, "            ;");
    wln!(
        code,
        "            result.entry(key).or_default().push(resp);"
    );
    wln!(code, "        }}");
    wln!(code, "        Ok(result)");
    wln!(code, "    }}");
}

/// The dot (one-hop) adapter pair — `customer.org`.
///
/// GET: probe the intermediate through its own scalar fetch (a source whose
/// target hop is missing or invisible answers `Ok(None)`), then map the leaf
/// row into the combined response's leaf field. LIST: seed one default
/// combined per source that HAS an intermediate (the intermediate batch), then
/// fill each leaf under the SOURCE id the leaf batch aliases to `source_id`.
fn emit_include_adapter_dot(inc: &IncludeAdapterPlan<'_>, qmod: &str, code: &mut CodeWriter) {
    let (Some(leaf), Some(combined)) = (inc.leaf.as_ref(), inc.combined_type.as_deref()) else {
        return;
    };
    let intermediate = inc
        .intermediate_query_fn
        .as_deref()
        .unwrap_or("include_missing_intermediate");
    let intermediate_batch = inc
        .intermediate_batch_query_fn
        .as_deref()
        .unwrap_or("include_missing_intermediate_batch");
    let leaf_field = leaf.module_name;

    // ── single (GET) ────────────────────────────────────────────────────
    wln!(code);
    wln!(
        code,
        "    pub async fn {}<C: GenericClient + Sync>(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       source_id: Uuid,\n\
         \x20   ) -> Result<Option<{combined}>, Box<dyn std::error::Error + Send + Sync>> {{",
        inc.fetch_method
    );
    wln!(
        code,
        "        let targets = {qmod}::{intermediate}().bind(db, &source_id).all().await.map_err(|e| e.to_string())?;"
    );
    wln!(code, "        if targets.is_empty() {{");
    wln!(code, "            return Ok(None);");
    wln!(code, "        }}");
    wln!(
        code,
        "        let rows = {qmod}::{query_fn}().bind(db, &source_id).all().await.map_err(|e| e.to_string())?;",
        query_fn = inc.query_fn
    );
    wln!(code, "        let mut combined = {combined}::default();");
    emit_rows_prefetch(leaf.tree, code, "rows", "        ");
    wln!(code, "        for row in rows {{");
    emit_response_expr_prefetched(
        leaf.tree,
        code,
        "row",
        "            ",
        "            let resp = ",
    );
    wln!(code, "            ;");
    wln!(code, "            combined.{leaf_field} = Some(resp);");
    wln!(code, "        }}");
    wln!(code, "        Ok(Some(combined))");
    wln!(code, "    }}");

    // ── batch (LIST) ────────────────────────────────────────────────────
    wln!(code);
    wln!(
        code,
        "    pub async fn {}<C: GenericClient + Sync>(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       source_ids: &[Uuid],\n\
         \x20   ) -> Result<std::collections::HashMap<Uuid, {combined}>, Box<dyn std::error::Error + Send + Sync>> {{",
        inc.batch_fetch_method
    );
    wln!(
        code,
        "        let targets = {qmod}::{intermediate_batch}().bind(db, &source_ids).all().await.map_err(|e| e.to_string())?;"
    );
    wln!(
        code,
        "        let mut result: std::collections::HashMap<Uuid, {combined}> = std::collections::HashMap::new();"
    );
    wln!(code, "        for target in targets {{");
    wln!(
        code,
        "            result.entry(target.source_id).or_default();"
    );
    wln!(code, "        }}");
    wln!(
        code,
        "        let rows = {qmod}::{batch_query_fn}().bind(db, &source_ids).all().await.map_err(|e| e.to_string())?;",
        batch_query_fn = inc.batch_query_fn
    );
    emit_rows_prefetch(leaf.tree, code, "rows", "        ");
    wln!(code, "        for row in rows {{");
    emit_response_expr_prefetched(
        leaf.tree,
        code,
        "row",
        "            ",
        "            let resp = ",
    );
    wln!(code, "            ;");
    wln!(
        code,
        "            result.entry(row.source_id).or_default().{leaf_field} = Some(resp);"
    );
    wln!(code, "        }}");
    wln!(code, "        Ok(result)");
    wln!(code, "    }}");
}

#[cfg(test)]
mod include_adapter_tests {
    use super::*;

    fn tree(entity: &str, table: &str) -> EntityTree {
        EntityTree {
            entity_name: entity.to_string(),
            module_name: table.to_string(),
            schema_name: "common".to_string(),
            table_name: table.to_string(),
            entity_module: format!("common_{table}"),
            namespace: None,
            direct_columns: vec![],
            child_tables: vec![],
            junction_tables: vec![],
            has_create: true,
            has_read: true,
            has_update: false,
            has_delete: false,
            has_list: true,
            has_workflow: false,
            has_fts: false,
            has_embeddings: false,
            fts_language: "english".to_string(),
            is_auditable: true,
            soft_delete_override: None,
            deleted_visible_by_default: false,
            lifecycle_ops: Default::default(),
            contained_adds: Vec::new(),
            propagation: Default::default(),
            clearable_fields: Default::default(),
            optimistic_lock: false,
            pipelined_reads: false,
            append_only: false,
            filter_fields: vec![],
            nested_filter_fields: vec![],
            parent_ref: None,
            hierarchy_field: None,
            tree_include: vec![],
            design_finders: vec![],
        }
    }

    fn plan<'a>(target: &'a EntityTree, response: &'a str) -> IncludeAdapterPlan<'a> {
        IncludeAdapterPlan {
            query_fn: "include_person_for_worker".to_string(),
            batch_query_fn: "include_person_batch_for_worker".to_string(),
            fetch_method: "fetch_person_for_worker",
            batch_fetch_method: "fetch_person_batch_for_worker",
            response_type: response,
            target_domain: "common",
            target_module: "person",
            target,
            shape: crate::api::include_plan::CornucopiaIncludeShape::SingleScalar,
            reverse_fk_is_required: false,
            leaf: None,
            combined_type: None,
            intermediate_query_fn: None,
            intermediate_batch_query_fn: None,
        }
    }

    fn array_plan<'a>(
        target: &'a EntityTree,
        response: &'a str,
        reverse_fk_is_required: bool,
    ) -> IncludeAdapterPlan<'a> {
        IncludeAdapterPlan {
            query_fn: "include_deployment_for_customer".to_string(),
            batch_query_fn: "include_deployment_batch_for_customer".to_string(),
            fetch_method: "fetch_deployment_for_customer",
            batch_fetch_method: "fetch_deployment_batch_for_customer",
            response_type: response,
            target_domain: "common",
            target_module: "deployment",
            target,
            shape: crate::api::include_plan::CornucopiaIncludeShape::SingleArray,
            reverse_fk_is_required,
            leaf: None,
            combined_type: None,
            intermediate_query_fn: None,
            intermediate_batch_query_fn: None,
        }
    }

    fn dot_plan<'a>(
        target: &'a EntityTree,
        leaf: &'a EntityTree,
        combined: &'a str,
        leaf_module: &'a str,
    ) -> IncludeAdapterPlan<'a> {
        IncludeAdapterPlan {
            query_fn: "include_customer_org_for_invoice".to_string(),
            batch_query_fn: "include_customer_org_batch_for_invoice".to_string(),
            fetch_method: "fetch_customer_org_for_invoice",
            batch_fetch_method: "fetch_customer_org_batch_for_invoice",
            response_type: combined,
            target_domain: "common",
            target_module: "customer",
            target,
            shape: crate::api::include_plan::CornucopiaIncludeShape::Dot,
            reverse_fk_is_required: false,
            leaf: Some(IncludeLeafPlan {
                tree: leaf,
                domain: "common",
                module_name: leaf_module,
            }),
            combined_type: Some(combined.to_string()),
            intermediate_query_fn: Some("include_customer_for_invoice".to_string()),
            intermediate_batch_query_fn: Some("include_customer_batch_for_invoice".to_string()),
        }
    }

    /// The adapter methods call the generated annotated queries and key the
    /// batch map by `source_id` (the LIST envelope's contract).
    #[test]
    fn include_adapter_calls_the_generated_queries() {
        let target = tree("Person", "person");
        let includes = vec![plan(&target, "PersonResponse")];
        let mut code = CodeWriter::new();
        emit_include_adapter(&tree("Worker", "worker"), &includes, &mut code);
        let out = code.as_str();

        assert!(
            out.contains("impl WorkerRepositoryImpl {"),
            "inherent impl (the trait stays CRUD-only):\n{out}"
        );
        assert!(
            out.contains("pub async fn fetch_person_for_worker<C: GenericClient + Sync>("),
            "{out}"
        );
        assert!(
            out.contains(
                "let rows = worker::include_person_for_worker().bind(db, &source_id).all().await.map_err(|e| e.to_string())?;"
            ),
            "{out}"
        );
        assert!(
            out.contains("let mut out: Option<PersonResponse> = None;"),
            "{out}"
        );
        assert!(
            out.contains(
                "let rows = worker::include_person_batch_for_worker().bind(db, &source_ids).all().await.map_err(|e| e.to_string())?;"
            ),
            "{out}"
        );
        assert!(
            out.contains(
                "for id in source_ids {\n            result.insert(*id, None);\n        }"
            ),
            "batch seeds every requested id with None:\n{out}"
        );
        assert!(
            out.contains("result.insert(row.source_id, Some(resp));"),
            "{out}"
        );
        assert!(
            out.contains(
                "Result<std::collections::HashMap<Uuid, Option<PersonResponse>>, Box<dyn std::error::Error + Send + Sync>>"
            ),
            "{out}"
        );
    }

    /// The import surface pulls the target's response DTO and query module —
    /// the two things the reused `emit_response_expr` chain needs.
    #[test]
    fn include_adapter_imports_the_target_surface() {
        let target = tree("Person", "person");
        let includes = vec![plan(&target, "PersonResponse")];
        let mut code = CodeWriter::new();
        emit_include_imports(&tree("Worker", "worker"), "common", &includes, &mut code);
        let out = code.as_str();

        assert!(
            out.contains("use crate::domain::common::person::dto_response::PersonResponse;"),
            "{out}"
        );
        assert!(
            out.contains("use cornucopia_queries::queries::common::person;"),
            "{out}"
        );
        // Idempotent across plans targeting the same module.
        let mut code2 = CodeWriter::new();
        emit_include_imports(
            &tree("Worker", "worker"),
            "common",
            &[
                plan(&target, "PersonResponse"),
                plan(&target, "PersonResponse"),
            ],
            &mut code2,
        );
        assert_eq!(
            code2
                .as_str()
                .matches("use crate::domain::common::person")
                .count(),
            1,
            "{}",
            code2.as_str()
        );
    }

    /// A self-referencing include already has both imports through the
    /// header — re-importing them is E0252.
    #[test]
    fn include_adapter_skips_self_target_imports() {
        let target = tree("Worker", "worker");
        let includes = vec![IncludeAdapterPlan {
            target_module: "worker",
            target_domain: "common",
            ..plan(&target, "WorkerResponse")
        }];
        let mut code = CodeWriter::new();
        emit_include_imports(&tree("Worker", "worker"), "common", &includes, &mut code);
        assert_eq!(code.as_str(), "");
    }

    /// Array GET returns the whole collection (`Vec<{Target}Response>` — the
    /// handler wraps it in `Some`), and LIST groups by the reverse FK the
    /// batch SQL aliases to `source_id`, seeding every requested id with an
    /// empty vec.
    #[test]
    fn array_include_adapter_returns_a_grouped_collection() {
        let target = tree("Deployment", "deployment");
        let includes = vec![array_plan(&target, "DeploymentResponse", false)];
        let mut code = CodeWriter::new();
        emit_include_adapter(&tree("Customer", "customer"), &includes, &mut code);
        let out = code.as_str();

        assert!(
            out.contains("pub async fn fetch_deployment_for_customer<C: GenericClient + Sync>("),
            "{out}"
        );
        assert!(
            out.contains(
                ") -> Result<Vec<DeploymentResponse>, Box<dyn std::error::Error + Send + Sync>> {"
            ),
            "{out}"
        );
        assert!(
            out.contains("let mut out: Vec<DeploymentResponse> = Vec::with_capacity(rows.len());"),
            "{out}"
        );
        assert!(out.contains("out.push(resp);"), "{out}");
        assert!(
            out.contains(
                ") -> Result<std::collections::HashMap<Uuid, Vec<DeploymentResponse>>, Box<dyn std::error::Error + Send + Sync>> {"
            ),
            "{out}"
        );
        assert!(
            out.contains("result.entry(*id).or_insert_with(Vec::new);"),
            "{out}"
        );
        assert!(
            !out.contains("Option<DeploymentResponse>"),
            "the array shape must not return the scalar Option contract:\n{out}"
        );
        // Optional reverse FK: an Option match with a skip arm.
        assert!(out.contains("let key = match row.source_id {"), "{out}");
        assert!(out.contains("None => continue,"), "{out}");
        assert!(
            out.contains("result.entry(key).or_default().push(resp);"),
            "{out}"
        );
        assert!(
            !out.contains("let key = row.source_id;"),
            "the optional arm must not read a bare Uuid:\n{out}"
        );
    }

    /// Required reverse FK (a genuine required `EntityReference`): the group
    /// key is a plain `Uuid`, no Option match.
    #[test]
    fn required_reverse_fk_groups_on_a_plain_uuid() {
        let target = tree("Invoice", "invoice");
        let includes = vec![array_plan(&target, "InvoiceResponse", true)];
        let mut code = CodeWriter::new();
        emit_include_adapter(&tree("Customer", "customer"), &includes, &mut code);
        let out = code.as_str();

        assert!(out.contains("let key = row.source_id;"), "{out}");
        assert!(!out.contains("match row.source_id"), "{out}");
        assert!(!out.contains("None => continue,"), "{out}");
    }
    /// The dot adapter probes the intermediate through its own scalar fetch
    /// (a target miss is `Ok(None)`), then maps the LEAF row into the combined
    /// response's leaf field. LIST seeds one default combined per source that
    /// HAS a target, then fills leaves keyed by SOURCE id — the SeaORM dot
    /// batch contract the handler accumulates.
    #[test]
    fn dot_include_adapter_merges_the_leaf() {
        let intermediate = tree("Customer", "customer");
        let leaf = tree("Organization", "organization");
        let includes = vec![dot_plan(
            &intermediate,
            &leaf,
            "CustomerCombinedResponse",
            "organization",
        )];
        let mut code = CodeWriter::new();
        emit_include_adapter(&tree("Invoice", "invoice"), &includes, &mut code);
        let out = code.as_str();

        assert!(
            out.contains(
                ") -> Result<Option<CustomerCombinedResponse>, Box<dyn std::error::Error + Send + Sync>> {"
            ),
            "{out}"
        );
        // The intermediate probe reuses the first hop's scalar query.
        assert!(
            out.contains(
                "let targets = invoice::include_customer_for_invoice().bind(db, &source_id).all().await.map_err(|e| e.to_string())?;"
            ),
            "{out}"
        );
        assert!(
            out.contains("if targets.is_empty() {\n            return Ok(None);\n        }"),
            "{out}"
        );
        // The leaf query maps into the combined response's leaf field.
        assert!(
            out.contains(
                "let rows = invoice::include_customer_org_for_invoice().bind(db, &source_id).all().await.map_err(|e| e.to_string())?;"
            ),
            "{out}"
        );
        assert!(
            out.contains("let mut combined = CustomerCombinedResponse::default();"),
            "{out}"
        );
        assert!(out.contains("combined.organization = Some(resp);"), "{out}");
        assert!(out.contains("Ok(Some(combined))"), "{out}");
        // LIST: no `Option` in the map value (the SeaORM dot batch contract),
        // seeded from the intermediate batch and filled by SOURCE id.
        assert!(
            out.contains(
                ") -> Result<std::collections::HashMap<Uuid, CustomerCombinedResponse>, Box<dyn std::error::Error + Send + Sync>> {"
            ),
            "{out}"
        );
        assert!(
            out.contains(
                "let targets = invoice::include_customer_batch_for_invoice().bind(db, &source_ids).all().await.map_err(|e| e.to_string())?;"
            ),
            "{out}"
        );
        assert!(
            out.contains("result.entry(target.source_id).or_default();"),
            "{out}"
        );
        assert!(
            out.contains("result.entry(row.source_id).or_default().organization = Some(resp);"),
            "{out}"
        );
        assert!(
            !out.contains("HashMap<Uuid, Option<CustomerCombinedResponse>>"),
            "the dot batch keys straight to the combined type:\n{out}"
        );
    }

    /// The dot import surface is the LEAF's response (+ children + query
    /// module) and the combined type from this entity's `dto_included` — never
    /// the intermediate's response, which the adapter does not construct.
    #[test]
    fn dot_include_imports_combined_and_leaf() {
        let intermediate = tree("Customer", "customer");
        let leaf = tree("Organization", "organization");
        let includes = vec![dot_plan(
            &intermediate,
            &leaf,
            "CustomerCombinedResponse",
            "organization",
        )];
        let mut code = CodeWriter::new();
        emit_include_imports(&tree("Invoice", "invoice"), "common", &includes, &mut code);
        let out = code.as_str();

        assert!(
            out.contains("use super::dto_included::CustomerCombinedResponse;"),
            "{out}"
        );
        assert!(
            out.contains(
                "use crate::domain::common::organization::dto_response::OrganizationResponse;"
            ),
            "{out}"
        );
        assert!(
            out.contains("use cornucopia_queries::queries::common::organization;"),
            "{out}"
        );
        assert!(
            !out.contains("CustomerResponse"),
            "the intermediate's response is never constructed:\n{out}"
        );
    }
}
