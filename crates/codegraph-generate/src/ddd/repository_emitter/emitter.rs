use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use codegraph_type_contracts::RefClassificationKind;

use crate::ProjectConfig;
use crate::api::api_model::resolve_entity_operations;
use crate::api::include_path::{ResolvedIncludePath, resolve_include_paths_gated};
use crate::code_writer::{CodeWriter, wln};
use crate::error::Result;
use crate::filter_fields::resolve_nested_filter_fields;
use crate::type_registry::TypeRegistryHandle;

use super::child::flatten_child_tables;
use super::context::{
    ClassificationContext, build_columns_and_children, resolve_worker_detail_joins,
};
use super::{ChildTableInfo, EntityTree, TreeColumn, TreeIncludeResolved, UxSortColumn};

/// Emits repository implementation Rust code by walking the entity's graph subtree.
pub struct RepositoryImplEmitter;

/// Map the ux sort plan's fields onto the entity's direct columns
/// (issue #306). Flag off ⇒ no plan, empty mapping. Returns whether the
/// plan is non-empty at all alongside the mapped columns: the trait, the
/// query handler and the cornucopia adapter all carry the `sort` param
/// whenever the plan is non-empty, so the SeaORM impl must too — even
/// when no plan field maps onto a direct column (the param is then
/// accepted and ignored, matching the cornucopia adapter's contract).
/// Mapped columns feed the emitted match arms and stay compile-clean.
async fn sort_columns_for_tree(
    tree: &EntityTree,
    project: &ProjectConfig,
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    schema_title: &str,
    domain: &str,
) -> Result<(bool, Vec<UxSortColumn>)> {
    let plan =
        crate::ux::sort::resolve_ux_sort_plan(db, config, project, schema_title, domain).await?;
    let has_sort_plan = !plan.is_empty();
    let sort_columns: Vec<UxSortColumn> = plan
        .fields
        .iter()
        .filter_map(|field| {
            tree.direct_columns.iter().find_map(|col| {
                // A composite range's bound (issue #1051) sorts by that
                // bound of the range column.
                if let Some(bound) = col
                    .range_bounds
                    .as_ref()
                    .and_then(|b| b.bound_for_field(field))
                {
                    return Some(UxSortColumn {
                        key: field.clone(),
                        column: col.pg_column_name.clone(),
                        range_bound: Some(bound),
                    });
                }
                let bare = col.field_name.strip_prefix("r#").unwrap_or(&col.field_name);
                let matches = col
                    .dto_field_name
                    .as_deref()
                    .unwrap_or(bare)
                    .eq_ignore_ascii_case(field)
                    || bare.eq_ignore_ascii_case(field);
                matches.then(|| UxSortColumn {
                    key: field.clone(),
                    column: col.pg_column_name.clone(),
                    range_bound: None,
                })
            })
        })
        .collect();
    Ok((has_sort_plan, sort_columns))
}

/// Per-segment resolved include metadata (extracted from `emit`,
/// issue #751): one entry per segment per include path.
struct IncludeSegments {
    dto_fields: Vec<Vec<Vec<String>>>,
    col_fields: Vec<Vec<Vec<String>>>,
    is_structured: Vec<Vec<Vec<bool>>>,
    is_codelist: Vec<Vec<Vec<bool>>>,
    dto_rust_types: Vec<Vec<Vec<Option<String>>>>,
    is_nullable: Vec<Vec<Vec<bool>>>,
    /// The entity model column's Rust type — or, for a composite range's
    /// bound (issue #1053), the codec reader (`pg_range::start::<T>`) that
    /// splits the range column into the DTO field.
    col_rust_types: Vec<Vec<Vec<String>>>,
    /// Whether an included target carries a composite range with resolved
    /// bounds: the file then imports the codec.
    uses_range_codec: bool,
}

/// Everything the include-path emission needs (extracted from `emit`,
/// issue #751); replaces a >6-argument helper signature.
struct IncludeEmitContext<'a> {
    /// The run's type registry (issue #746) — the include emission
    /// registers include targets and resolves their imports through it.
    type_registry: &'a TypeRegistryHandle,
    db: &'a dyn GraphQuerier,
    config: &'a DomainConfig,
    project: &'a ProjectConfig,
    domain: &'a str,
    tree: &'a EntityTree,
    include_paths: &'a [ResolvedIncludePath],
    segments: &'a IncludeSegments,
}

/// Resolve scalar fields for each include path segment using resolve_field()
/// so that both the DTO side and entity Model side use rust_field_name.
/// EntityReference fields get _id appended; CodelistReference fields get _code
/// stripped. Extracted verbatim from `emit` (issue #751).
async fn resolve_include_segments(
    db: &dyn GraphQuerier,
    include_paths: &[ResolvedIncludePath],
) -> Result<IncludeSegments> {
    let all_props = db.list_all_properties().await?;
    let mut include_segment_dto_fields: Vec<Vec<Vec<String>>> = Vec::new();
    let mut include_segment_col_fields: Vec<Vec<Vec<String>>> = Vec::new();
    let mut include_segment_is_structured: Vec<Vec<Vec<bool>>> = Vec::new();
    let mut include_segment_is_codelist: Vec<Vec<Vec<bool>>> = Vec::new();
    let mut include_segment_dto_rust_types: Vec<Vec<Vec<Option<String>>>> = Vec::new();
    let mut include_segment_is_nullable: Vec<Vec<Vec<bool>>> = Vec::new();
    let mut include_segment_col_rust_types: Vec<Vec<Vec<String>>> = Vec::new();
    let mut uses_range_codec = false;
    for path in include_paths {
        let mut per_seg_dto: Vec<Vec<String>> = Vec::new();
        let mut per_seg_col: Vec<Vec<String>> = Vec::new();
        let mut per_seg_is_structured: Vec<Vec<bool>> = Vec::new();
        let mut per_seg_is_codelist: Vec<Vec<bool>> = Vec::new();
        let mut per_seg_dto_rust_types: Vec<Vec<Option<String>>> = Vec::new();
        let mut per_seg_is_nullable: Vec<Vec<bool>> = Vec::new();
        let mut per_seg_col_rust_types: Vec<Vec<String>> = Vec::new();
        for (seg_idx, seg) in path.segments.iter().enumerate() {
            // Use schema_title directly — include_path.rs already resolves
            // it to the canonical title for each segment. The fallback graph
            // query could return the wrong properties from a shared parent
            // when schema inheritance is involved.
            // Query consumed fields once per segment — fields consumed by
            // composite range columns (e.g. start/end) that don't exist as
            // direct columns on the entity Model.
            let consumed_fields: std::collections::HashSet<String> = db
                .get_consumed_fields(&seg.schema_title)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|(p, _)| p.name)
                .collect();
            // A composite range whose bounds resolve hydrates them from the
            // range column (issue #1053) — not for a VO child-table override,
            // whose properties are not the range's schema.
            let range_bounds = if seg.child_table_override.is_none() {
                crate::composite_range::range_bounds(db, &seg.schema_title).await
            } else {
                None
            };
            uses_range_codec |= range_bounds.is_some();
            let mut dto_fields: Vec<String> = Vec::new();
            let mut col_fields: Vec<String> = Vec::new();
            let mut is_structured: Vec<bool> = Vec::new();
            let mut is_codelist: Vec<bool> = Vec::new();
            let mut dto_rust_types: Vec<Option<String>> = Vec::new();
            let mut is_nullable: Vec<bool> = Vec::new();
            let mut col_rust_types: Vec<String> = Vec::new();
            // When the segment has a child table override (VO→entity), use
            // the VO's properties instead of the entity's properties.
            let props_key = seg
                .child_table_override
                .as_ref()
                .map_or(&seg.schema_title, |over| &over.vo_title);
            if let Some(props) = all_props.get(props_key) {
                let mut seen = std::collections::HashSet::new();
                for prop in props {
                    // Skip entity reference properties that match the next
                    // segment's module_name — the nested field (e.g.,
                    // {position: leaf_dto}) is added separately in the
                    // dot-fetch method.  Matches DTO builder's skip at
                    // build_include_dtos (dto.rs:1127-1131).
                    if seg_idx < path.segments.len() - 1 {
                        let next_module = &path.segments[seg_idx + 1].module_name;
                        // Skip entity reference FK columns that match a leaf
                        // segment — the combined DTO excludes these since the
                        // enriched type has a nested field for the leaf entity
                        // instead. Match both raw rust_field_name and with _id
                        // suffix, since entity generators may differ in naming.
                        if matches!(
                            prop.effective_kind(),
                            Some(RefClassificationKind::EntityReference)
                        ) && (prop.rust_field_name() == *next_module
                            || prop.rust_field_name() == format!("{}_id", next_module))
                        {
                            continue;
                        }
                    }
                    // Skip properties that don't map to database columns —
                    // the entity Model won't have them as Rust fields.
                    if prop.pg_column_name().is_empty() {
                        continue;
                    }
                    // Skip array properties — the entity generator expands
                    // these into separate child tables, not direct Model fields.
                    if prop.is_array {
                        continue;
                    }
                    if consumed_fields.contains(&prop.name) {
                        if let Some(b) = &range_bounds {
                            let fd = codegraph_core::types::resolve_field(prop);
                            let (side, field) = if b.start.dto_field == fd.rust_field_name {
                                ("start", &b.start)
                            } else {
                                ("end", &b.end)
                            };
                            if seen.insert(fd.rust_field_name.clone()) {
                                dto_fields.push(field.dto_field.clone());
                                col_fields.push(b.column.clone());
                                is_structured.push(false);
                                is_codelist.push(false);
                                dto_rust_types.push(None);
                                is_nullable.push(!field.required);
                                col_rust_types
                                    .push(format!("pg_range::{side}::<{}>", b.bound_type));
                            }
                        }
                        continue;
                    }
                    // Skip composite/media wrappers — expanded into sub-columns.
                    if matches!(
                        prop.effective_kind(),
                        Some(
                            RefClassificationKind::CompositeWrapper
                                | RefClassificationKind::MediaWrapper
                        )
                    ) {
                        continue;
                    }
                    if prop.rust_field_name() == "id"
                        || prop.rust_field_name() == "created_at"
                        || prop.rust_field_name() == "updated_at"
                    {
                        continue;
                    }
                    // Only include properties that produce a single direct
                    // column on the entity Model — matching the entity
                    // generator's match arm logic.
                    match prop.effective_kind() {
                        Some(
                            RefClassificationKind::PrimitiveWrapper
                            | RefClassificationKind::StructuredWrapper
                            | RefClassificationKind::CodelistReference
                            | RefClassificationKind::CodelistCheck
                            | RefClassificationKind::EntityReference
                            | RefClassificationKind::RangeWrapper
                            | RefClassificationKind::InlineEnum,
                        ) => {}
                        _ => continue,
                    }
                    // Skip properties whose direct $ref target is a
                    // force_value_object — the entity generator skips
                    // composed/inherited properties from allOf chains,
                    // so the Model doesn't have these columns.
                    if prop.effective_kind().is_some()
                        && let Ok(Some(target)) = db
                            .get_property_ref_target(&prop.name, &seg.schema_title)
                            .await
                        && (!target.is_entity || target.pg_table_name().is_empty())
                    {
                        continue;
                    }
                    let fd = codegraph_core::types::resolve_field(prop);
                    // Deduplicate by rust_field_name — list_all_properties()
                    // can return duplicate entries from interface inheritance.
                    if seen.insert(fd.rust_field_name.clone()) {
                        // DTO side uses resolve_field().rust_field_name (with _id for
                        // entity refs) — consistent with both base entity DTO
                        // (build_dto_context) and include-path compound DTO
                        // (build_include_dtos).
                        dto_fields.push(fd.rust_field_name.clone());
                        // Entity Model side uses column_name so it matches
                        // config-specified FK column names (e.g. person_type_id).
                        col_fields.push(fd.column_name.clone());
                        // Type conversion flags for emit_field_assignments_typed.
                        is_structured.push(matches!(
                            prop.effective_kind(),
                            Some(RefClassificationKind::StructuredWrapper)
                        ));
                        is_codelist.push(matches!(
                            prop.effective_kind(),
                            Some(RefClassificationKind::CodelistReference)
                                | Some(RefClassificationKind::CodelistCheck)
                        ));
                        // Entity model column rust type — the same rule the
                        // entity generator (entity.rs) and the tree context
                        // (context.rs) apply: FK columns are Uuid, codelists
                        // String, structured wrappers JSONB; everything else
                        // keeps the graph-declared type.
                        let col_rust_type = match prop.effective_kind() {
                            Some(RefClassificationKind::EntityReference) => "Uuid".to_string(),
                            Some(
                                RefClassificationKind::CodelistReference
                                | RefClassificationKind::CodelistCheck,
                            ) => "String".to_string(),
                            Some(RefClassificationKind::StructuredWrapper) => {
                                "serde_json::Value".to_string()
                            }
                            _ => prop.rust_field_type().clone(),
                        };
                        // The DTO field type the Response template renders:
                        // entity refs are uuid::Uuid, codelists the enum name,
                        // everything else the graph-declared type (bare —
                        // nullability rides is_nullable). Recorded only when it
                        // differs from the column type so the hydrator adapts
                        // (issue #459) without touching matching-type output.
                        let dto_rust_type = match prop.effective_kind() {
                            Some(
                                RefClassificationKind::CodelistReference
                                | RefClassificationKind::CodelistCheck,
                            ) => crate::ddd::dto::codelist_enum_name_from_ref(&prop.ref_target),
                            Some(RefClassificationKind::EntityReference) => {
                                Some("Uuid".to_string())
                            }
                            _ => {
                                let raw_owned = prop.rust_field_type();
                                let raw = raw_owned.as_str();
                                let bare = raw
                                    .strip_prefix("Option<")
                                    .and_then(|r| r.strip_suffix('>'))
                                    .unwrap_or(raw);
                                (bare != col_rust_type).then(|| bare.to_string())
                            }
                        };
                        dto_rust_types.push(dto_rust_type);
                        is_nullable.push(prop.is_nullable);
                        col_rust_types.push(col_rust_type);
                    }
                }
            }
            per_seg_dto.push(dto_fields);
            per_seg_col.push(col_fields);
            per_seg_is_structured.push(is_structured);
            per_seg_is_codelist.push(is_codelist);
            per_seg_dto_rust_types.push(dto_rust_types);
            per_seg_is_nullable.push(is_nullable);
            per_seg_col_rust_types.push(col_rust_types);
        }
        include_segment_dto_fields.push(per_seg_dto);
        include_segment_col_fields.push(per_seg_col);
        include_segment_is_structured.push(per_seg_is_structured);
        include_segment_is_codelist.push(per_seg_is_codelist);
        include_segment_dto_rust_types.push(per_seg_dto_rust_types);
        include_segment_is_nullable.push(per_seg_is_nullable);
        include_segment_col_rust_types.push(per_seg_col_rust_types);
    }

    Ok(IncludeSegments {
        dto_fields: include_segment_dto_fields,
        col_fields: include_segment_col_fields,
        is_structured: include_segment_is_structured,
        is_codelist: include_segment_is_codelist,
        dto_rust_types: include_segment_dto_rust_types,
        is_nullable: include_segment_is_nullable,
        col_rust_types: include_segment_col_rust_types,
        uses_range_codec,
    })
}

impl RepositoryImplEmitter {
    /// Resolve whether `find_tree` returns JOINed `serde_json::Value` rows
    /// (tree_include configured AND resolvable) versus typed `{Entity}Response`
    /// rows. The repository trait generator calls this so the trait's
    /// `find_tree` return type stays in sync with the emitted implementation,
    /// which derives the same boolean from `!tree.tree_include.is_empty()`.
    pub async fn resolve_tree_include(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        parent_ref: Option<&str>,
    ) -> Result<bool> {
        let tree = self
            .query_entity_tree(db, schema_title, domain, config, parent_ref)
            .await?;
        Ok(!tree.tree_include.is_empty())
    }

    // Issue #167 Phase 1 will restructure this API (resolver + renderer
    // split), at which point the argument list collapses into the model.
    #[allow(clippy::too_many_arguments)]
    pub async fn emit(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        parent_ref: Option<&str>,
        include_paths: &[ResolvedIncludePath],
        project: &ProjectConfig,
    ) -> Result<String> {
        // Compatibility entry point: directly-constructed emitters (consumer
        // test harnesses, template tests) resolve through the ambient
        // registry. The pipeline threads its per-run handle via
        // [`Self::emit_with_registry`] (issue #746).
        let type_registry = TypeRegistryHandle::ambient();
        self.emit_with_registry(
            db,
            schema_title,
            domain,
            config,
            parent_ref,
            include_paths,
            project,
            &type_registry,
        )
        .await
    }

    /// [`Self::emit`] with an explicit per-run type registry (issue #746).
    #[allow(clippy::too_many_arguments)]
    pub async fn emit_with_registry(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        parent_ref: Option<&str>,
        include_paths: &[ResolvedIncludePath],
        project: &ProjectConfig,
        type_registry: &TypeRegistryHandle,
    ) -> Result<String> {
        self.emit_with_functions(
            db,
            schema_title,
            domain,
            config,
            parent_ref,
            include_paths,
            project,
            type_registry,
            None,
        )
        .await
    }

    /// [`Self::emit_with_registry`] plus the one-statement reads over the
    /// entity's statement functions (issue #1091 slice 4): `functions`
    /// names the generated functions the repository generator also writes
    /// the migration for.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn emit_with_functions(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        parent_ref: Option<&str>,
        include_paths: &[ResolvedIncludePath],
        project: &ProjectConfig,
        type_registry: &TypeRegistryHandle,
        functions: Option<&crate::db::statement_fns::FunctionNames>,
    ) -> Result<String> {
        let tree = self
            .query_entity_tree(db, schema_title, domain, config, parent_ref)
            .await?;
        // Issue #268 (namespace_layout): namespaced entities reference
        // their entity module through the namespace path —
        // `crate::entity::cdm::base::datetime::{module}`. Flat (gate off /
        // namespace-less) keeps `{schema}_{table}` byte-identical; every
        // emitted `crate::entity::{}::…` site formats this one field.
        let tree =
            if let Some(ns) = crate::namespace_rust_prefix(tree.namespace.as_deref(), project) {
                let mut tree = tree;
                tree.entity_module = format!("{ns}::{}", tree.entity_module);
                tree
            } else {
                tree
            };
        let mut code = CodeWriter::new();

        // Cross-generator contract: the handler's hydration block calls
        // `repo.fetch_{alias}_for_{module}(...)` for every include path it
        // resolves, so the emitted impl must provide exactly those methods.
        // Pipeline callers pass their pre-resolved paths; when a caller
        // supplies none, resolve them here with the same entity gate the
        // handler applies. Trusting an empty caller-supplied list verbatim
        // silently stripped the hydration methods from the emitted impl and
        // broke the generated app's compilation (E0599 on
        // `fetch_{alias}_for_{module}`) whenever `emit` was invoked outside
        // the pipeline without paths.
        let include_paths: Vec<ResolvedIncludePath> = if include_paths.is_empty() {
            resolve_include_paths_gated(
                db,
                config,
                domain,
                schema_title,
                project.is_workers_topology(),
            )
            .await?
        } else {
            include_paths.to_vec()
        };

        // Deduplicate include paths by alias to prevent duplicate struct field
        // emissions (auto-discover can produce the same child entity through
        // multiple FK relationships).
        let include_paths = {
            let mut seen = std::collections::HashSet::new();
            include_paths
                .iter()
                .filter(|path| seen.insert(path.alias.clone()))
                .cloned()
                .collect::<Vec<_>>()
        };

        // Per-segment include metadata (issue #751 helper), resolved before
        // the header: an included target's composite range needs the codec
        // import (issue #1053).
        let segments = resolve_include_segments(db, &include_paths).await?;
        let uses_range_codec = !tree.range_kinds().is_empty() || segments.uses_range_codec;

        // The body first (`code`); the header's `use` list is read off it.
        // The CRUD block, in declaration order. Which methods exist — and
        // which `find_by_id` the trait's own gate asks for (issue #869,
        // `ddd::loaders`: never an impl method the trait lacks, never a
        // trait method the impl lacks) — is `crud_actions`' decision.
        let actions = tree.crud_actions();
        self.emit_crud_operations(&tree, &mut code, &actions);
        // Issue #306: map the plan's sortable fields onto the entity's
        // direct columns; fields without a direct column (synthetic or
        // expanded slots) are dropped so the emitted match arms stay
        // compile-clean.
        let (has_sort_plan, sort_columns) =
            sort_columns_for_tree(&tree, project, db, config, schema_title, domain).await?;
        if tree.has_list {
            self.emit_list_fn(&tree, has_sort_plan, &sort_columns, &mut code);
        }
        if tree.has_fts {
            self.emit_search_fn(&tree, &mut code);
        }
        if tree.has_embeddings {
            self.emit_semantic_search_fn(&tree, &mut code);
        }
        if tree.hierarchy_field.is_some() {
            self.emit_find_tree_fn(&tree, &mut code);
        }
        // Declared `.ddd` design finders (issue #449) — nothing renders
        // when the entity's design carries none.
        self.emit_design_finders(&tree, &mut code);
        // Append-only lineage (issue #284) — nothing renders unless the
        // entity is append-only and creatable.
        self.emit_lineage_fns(&tree, &mut code);
        // Restore/purge (issue #1049 slice B) — nothing renders unless a
        // scoped capability names the soft-deleting class.
        self.emit_lifecycle_ops_fns(&tree, &mut code);
        // Contained-collection inserts (issue #1109).
        super::child::emit_contained_add_fns(
            &tree,
            &project.identity.domain_types_crate,
            &mut code,
        );
        // One-statement reads (issue #1091 slice 4) — nothing renders unless
        // the repository generator passes the entity's functions.
        if let Some(names) = functions {
            super::aggregate::emit_methods(&tree, names, has_sort_plan, &mut code);
        }
        self.emit_footer(&mut code);

        if !include_paths.is_empty() {
            let ctx = IncludeEmitContext {
                type_registry,
                db,
                config,
                project,
                domain,
                tree: &tree,
                include_paths: &include_paths,
                segments: &segments,
            };
            self.emit_include_block(&ctx, &mut code).await?;
        }

        if let Some(names) = functions {
            super::aggregate::emit_structs(&tree, names, &mut code);
        }

        let body = code.into_string();
        let mut out = CodeWriter::new();
        self.emit_header(&tree, project, uses_range_codec, &body, &mut out);
        out.push_str(&body);
        Ok(out.into_string())
    }

    /// Emit the include-path import surface and the `fetch_*_for_*` methods
    /// (extracted verbatim from `emit`, issue #751). The caller gates on
    /// non-empty include paths.
    async fn emit_include_block(
        &self,
        ctx: &IncludeEmitContext<'_>,
        code: &mut CodeWriter,
    ) -> Result<()> {
        if !ctx.include_paths.is_empty() {
            // Add import statements for cross-entity types referenced by include paths.
            // These types (e.g. PersonResponse) live in other entity modules and need
            // use crate::domain::{domain}::{module}::dto_response::TypeName imports.
            // Issue #268: under namespace_layout the CALLER's own module
            // path runs through the namespace segments (self-import
            // detection must agree with dto.rs's registered paths).
            let caller_ns =
                crate::namespace_rust_prefix(ctx.tree.namespace.as_deref(), ctx.project);
            let caller_base: Vec<String> = match &caller_ns {
                Some(ns) => format!("crate::domain::{ns}::{}", ctx.tree.module_name)
                    .split("::")
                    .map(str::to_string)
                    .collect(),
                None => vec![
                    "crate".into(),
                    "domain".into(),
                    ctx.domain.into(),
                    ctx.tree.module_name.clone(),
                ],
            };
            let caller_base = {
                let mut base = caller_base;
                base.push("repository_impl".into());
                base
            };

            // Build the target entity trees so include-fetch responses hydrate
            // the target's child tables (e.g. person.name) instead of emitting
            // all-None sub-objects. Targets whose tree cannot be built simply
            // skip child hydration. The trees also contribute their (nested)
            // child response struct names to the import resolution below — the
            // include-fetch child reads reference them.
            let mut include_target_trees: Vec<Option<EntityTree>> = Vec::new();
            let mut include_intermediate_trees: Vec<Option<EntityTree>> = Vec::new();
            for path in ctx.include_paths {
                let last = path.segments.last().unwrap();
                let ttree = self
                    .query_entity_tree(ctx.db, &last.schema_title, &last.domain, ctx.config, None)
                    .await
                    .ok();
                // The dot shape filters the INTERMEDIATE hop too (issue
                // #784): segments[0]'s tree carries its auditable decision.
                // `None` for single-segment paths — no second walk.
                let itree = if path.segments.len() > 1 {
                    let first = &path.segments[0];
                    self.query_entity_tree(
                        ctx.db,
                        &first.schema_title,
                        &first.domain,
                        ctx.config,
                        None,
                    )
                    .await
                    .ok()
                } else {
                    None
                };
                include_target_trees.push(ttree);
                include_intermediate_trees.push(itree);
            }

            let mut include_type_names: Vec<String> = Vec::new();
            for path in ctx.include_paths {
                include_type_names.push(path.response_rust_type.clone());
                if path.segments.len() > 1
                    && let Some(last_seg) = path.segments.last()
                {
                    include_type_names.push(format!("{}Response", last_seg.entity_name));
                }
            }
            // Deduplicate while preserving order.
            let mut seen = std::collections::HashSet::new();
            include_type_names.retain(|n| seen.insert(n.clone()));
            // Pre-register each include target's `{Entity}Response` with the
            // exact module path the target's own DTO generator uses. Junction
            // linked entities impose no generation-order constraint, so this
            // emitter can run before the target's DTO generator registered
            // the type — and the import below was nondeterministically
            // dropped depending on emission order. Registration is
            // idempotent for identical paths (register_type ignores
            // conflicts), so a warm registry wins and this only fills gaps.
            for (idx, path) in ctx.include_paths.iter().enumerate() {
                let Some(last_seg) = path.segments.last() else {
                    continue;
                };
                let ns = crate::namespace_rust_prefix(
                    include_target_trees
                        .get(idx)
                        .and_then(|t| t.as_ref())
                        .and_then(|t| t.namespace.as_deref()),
                    ctx.project,
                );
                let mut module: Vec<String> = match ns {
                    Some(ns) => format!("crate::domain::{ns}")
                        .split("::")
                        .map(str::to_string)
                        .collect(),
                    None => vec!["crate".into(), "domain".into(), last_seg.domain.clone()],
                };
                module.push(last_seg.module_name.clone());
                module.push("dto_response".into());
                ctx.type_registry
                    .register_type(&format!("{}Response", last_seg.entity_name), module);
            }
            let imports = ctx
                .type_registry
                .resolve_imports(&include_type_names, &caller_base);
            let mut resolved_names: std::collections::HashSet<String> = imports
                .iter()
                .map(|u| {
                    u.rsplit("::")
                        .next()
                        .unwrap_or(u)
                        .trim_end_matches(';')
                        .rsplit(' ')
                        .next()
                        .unwrap_or(u)
                        .to_string()
                })
                .collect();
            for import in &imports {
                wln!(code, "{}", import);
            }
            // Entity-native include targets (e.g. `CompanyServiceResponse`) may
            // not be registered yet when repositories emit ahead of the DTO
            // generator's type registration; the registry silently resolves
            // nothing and the repository fails with E0425. The include path
            // itself knows the target module — emit the direct import for any
            // single-segment entity response the registry could not resolve.
            // Names already imported via the caller/target child walks
            // (`use super::dto_response::…` and the target-tree block below)
            // are skipped to keep E0252 away.
            let mut already_imported_children: std::collections::HashSet<String> =
                flatten_child_tables(&ctx.tree.child_tables)
                    .into_iter()
                    .map(|c| format!("{}Response", c.struct_name))
                    .collect();
            for ttree in include_target_trees.iter().flatten() {
                for child in flatten_child_tables(&ttree.child_tables) {
                    already_imported_children.insert(format!("{}Response", child.struct_name));
                }
            }
            for path in ctx.include_paths {
                if path.segments.len() != 1 {
                    continue;
                }
                let resp = &path.response_rust_type;
                if already_imported_children.contains(resp) {
                    continue;
                }
                // Same-module targets (a VO child of this very entity) are
                // already imported via `super::dto_response`; compare against
                // the caller's real module path — tree.module_name can be the
                // plural table name while the segment uses the schema module.
                let target_mod = format!(
                    "crate::domain::{}::{}",
                    path.segments[0].domain, path.segments[0].module_name
                );
                let caller_mod = caller_base
                    .strip_suffix(&["repository_impl".to_string()][..])
                    .map(|b| b.join("::"))
                    .unwrap_or_default();
                let is_self_target = path.segments[0].domain == ctx.domain
                    // Compare module names (pg_table_name), not rust type
                    // names: the two can diverge (rust_type_name vs schema
                    // title) while naming the same module, and the header
                    // already imports self-module dto types wholesale via
                    // `use super::dto_response::…`.
                    && path.segments[0].module_name == ctx.tree.module_name;
                if resolved_names.insert(resp.clone())
                    && resp.ends_with("Response")
                    && !is_self_target
                    && target_mod != caller_mod
                {
                    wln!(code, "use {target_mod}::dto_response::{resp};");
                }
            }
            // Also add direct imports for enriched types from dto_included module.
            // These types (e.g. DeploymentCombinedResponse) are generated in the
            // current entity's dto_included.rs but may not yet be registered in the
            // type registry when the repository emitter runs (DTO generator runs later).
            // Skip types that resolve_imports already imported above — emitting both
            // `use crate::domain::..::dto_included::Type;` and
            // `use super::dto_included::Type;` for the same module is an E0252
            // "defined multiple times" compile error.
            let mut seen_enriched = std::collections::HashSet::new();
            for path in ctx.include_paths {
                if path.segments.len() > 1 && seen_enriched.insert(path.response_rust_type.clone())
                {
                    let already_imported = !ctx
                        .type_registry
                        .resolve_imports(
                            std::slice::from_ref(&path.response_rust_type),
                            &caller_base,
                        )
                        .is_empty();
                    if already_imported {
                        continue;
                    }
                    wln!(
                        code,
                        "use super::dto_included::{};",
                        path.response_rust_type
                    );
                }
            }

            // Child-table response structs are all re-exported through the
            // TARGET entity's dto_response module (the domain-types crate
            // emits every nested level there). The include-fetch child
            // hydration references them; without these imports the repository
            // fails to compile wherever a target tree nests deeply.
            {
                let mut seen_child_imports = std::collections::HashSet::new();
                let mut child_import_lines: Vec<String> = Vec::new();
                fn walk_child_imports(
                    child: &ChildTableInfo,
                    base: &str,
                    seen: &mut std::collections::HashSet<String>,
                    out: &mut Vec<String>,
                ) {
                    if seen.insert(child.struct_name.clone()) {
                        // base already ends at the target entity's module —
                        // every nested level is re-exported by its dto_response.
                        // The hydration reads emit {Struct}Response types.
                        out.push(format!(
                            "use {}dto_response::{}Response;",
                            base, child.struct_name
                        ));
                    }
                    for nested in &child.child_tables {
                        walk_child_imports(nested, base, seen, out);
                    }
                }
                for (idx, path) in ctx.include_paths.iter().enumerate() {
                    let Some(Some(ttree)) = include_target_trees.get(idx) else {
                        continue;
                    };
                    if ttree.child_tables.is_empty() {
                        continue;
                    }
                    let last = path.segments.last().unwrap();
                    // A self-targeting include path (the entity's own tree,
                    // e.g. a self-referencing FK) already had every child
                    // imported via `use super::dto_response::…` in the
                    // header — emitting the full-path form again is an E0252
                    // duplicate. Compare entity identity by domain and
                    // module name: formatted paths can diverge under
                    // namespace_layout while naming the same module.
                    if last.domain == ctx.domain && last.module_name == ctx.tree.module_name {
                        continue;
                    }
                    // Issue #268: namespace-derived target module path
                    // under namespace_layout (must match dto.rs's
                    // registered module paths for the target entity).
                    let base = match crate::namespace_rust_prefix(
                        include_target_trees
                            .get(idx)
                            .and_then(|t| t.as_ref())
                            .and_then(|t| t.namespace.as_deref()),
                        ctx.project,
                    ) {
                        Some(ns) => format!("crate::domain::{ns}::{}::", last.module_name),
                        None => {
                            format!("crate::domain::{}::{}::", last.domain, last.module_name)
                        }
                    };
                    // A self-targeting path whose segment entity_name diverged
                    // (rust_type_name vs schema title) still resolves to this
                    // very module — the header's `use super::dto_response::…`
                    // already imports everything; emitting the full-path form
                    // again is an E0252 duplicate.
                    let own_base = match crate::namespace_rust_prefix(
                        ctx.tree.namespace.as_deref(),
                        ctx.project,
                    ) {
                        Some(ns) => format!("crate::domain::{ns}::{}::", ctx.tree.module_name),
                        None => {
                            format!("crate::domain::{}::{}::", ctx.domain, ctx.tree.module_name)
                        }
                    };
                    if base == own_base {
                        continue;
                    }
                    for child in &ttree.child_tables {
                        walk_child_imports(
                            child,
                            &base,
                            &mut seen_child_imports,
                            &mut child_import_lines,
                        );
                    }
                }
                for line in child_import_lines {
                    wln!(code, "{}", line);
                }
            }

            wln!(code);
            wln!(code, "impl {}RepositoryImpl {{", ctx.tree.entity_name);
            self.emit_include_fetch_methods(
                ctx.tree,
                code,
                ctx.include_paths,
                &include_target_trees,
                &include_intermediate_trees,
                &ctx.segments.dto_fields,
                &ctx.segments.col_fields,
                &ctx.segments.is_structured,
                &ctx.segments.is_codelist,
                &ctx.segments.dto_rust_types,
                &ctx.segments.is_nullable,
                &ctx.segments.col_rust_types,
            );
            wln!(code, "}}");
        }

        Ok(())
    }

    pub async fn query_entity_tree(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        parent_ref: Option<&str>,
    ) -> Result<EntityTree> {
        let schema = db
            .get_schema_in_domain(schema_title, domain)
            .await?
            .ok_or_else(|| crate::error::Error::SchemaNotFound(schema_title.into()))?;

        let entity_name = schema.rust_type_name().clone();
        let module_name = schema.pg_table_name().clone();
        let schema_name = domain.to_string();

        // DDD design surface (issue #449): a design covering this schema
        // title overrides the operations source, the FTS surface, the
        // filter fields, and the audit fallback for the emitted impl too —
        // it must agree with the repository trait byte-for-byte. Empty
        // surface → schema-derived values, byte-identical.
        let design_surface = crate::ddd::design::DddDesignSurface::from_graph(db).await?;
        design_surface.warn_stereotype_mismatch(schema_title, schema.is_entity);
        let design = design_surface.design_for(schema_title);
        let design_search = design_surface.search_for(schema_title);

        // Determine enabled operations
        let mut operations = resolve_entity_operations(db, config, domain, &entity_name).await;
        if let Some(design_ops) = design_surface.operations_for(schema_title) {
            operations = design_ops;
        }
        let has_create = operations.contains(&"create".to_string());
        let has_read = operations.contains(&"read".to_string());
        let has_update = operations.contains(&"update".to_string());
        let has_delete = operations.contains(&"delete".to_string());
        let has_list = operations.contains(&"list".to_string());
        let entity_cfg = config
            .domains
            .get(domain)
            .and_then(|d| d.get_entity_config(schema_title));
        let has_workflow = entity_cfg
            .and_then(|ec| ec.workflow.as_ref())
            .map(|wf| wf.generate_action_endpoints)
            .unwrap_or(false);

        // Issue #786: the ONE lifecycle decision (append-only + auditable:
        // the design flag, else the domain's `auditable`, AND not
        // append-only) — the same function the DDL emits the columns by. The
        // design-overridden operation set above is its input.
        let lifecycle = crate::lifecycle::EntityLifecycle::decide_with(
            entity_cfg.as_ref().is_some_and(|ec| ec.is_append_only()),
            &operations,
            design.map(|design| design.flags.auditable),
            config.domains.get(domain).and_then(|d| d.auditable),
            design.and_then(|design| design.lifecycle.as_ref()),
        );
        let append_only = lifecycle.append_only;
        let is_auditable = lifecycle.auditable;
        // Issue #1091: the same versioning rule `EntityLifecycle::resolve`
        // applies, over the design and operation set decided here.
        let optimistic_lock = crate::lifecycle::EntityLifecycle::optimistic_lock_for(
            append_only,
            &operations,
            design,
        );
        // Issue #1049: a `.ddd` lifecycle's modeled marker, and whether its
        // reads see deleted rows by default.
        let soft_delete_override = lifecycle.soft_delete.clone().filter(|m| !m.is_synthetic());
        let deleted_visible_by_default =
            lifecycle.visibility == codegraph_core::types::DddDeletedVisibility::IncludeByDefault;
        // Issue #1049 slice B: restore/purge exist when a scoped capability
        // names the class (the `lifecycle_ops` rule, inlined over the
        // lifecycle already decided here).
        let lifecycle_ops = if lifecycle.soft_delete.is_some() {
            use codegraph_core::types::CapabilityScope;
            crate::lifecycle_ops::LifecycleOps {
                restore: crate::lifecycle_ops::scoped_capability(
                    db,
                    config,
                    schema_title,
                    CapabilityScope::Restore,
                )
                .await?,
                purge: crate::lifecycle_ops::scoped_capability(
                    db,
                    config,
                    schema_title,
                    CapabilityScope::Purge,
                )
                .await?,
            }
        } else {
            crate::lifecycle_ops::LifecycleOps::default()
        };

        // Workflow-managed fields are excluded from create/update DTOs but
        // included in response DTOs. Mark them so the repository can include
        // them in reads but skip them in create/update writes.
        let mut workflow_managed = std::collections::HashSet::new();
        if let Some(wf) = entity_cfg.and_then(|ec| ec.workflow.as_ref()) {
            workflow_managed.insert(codegraph_naming::to_snake_case(&wf.status_field));
            if let Some(ref af) = wf.approval_status_field {
                workflow_managed.insert(codegraph_naming::to_snake_case(af));
            }
        }
        // Issue #1049: the lifecycle marker only the delete/restore write.
        if let Some(column) = crate::ddd::dto::lifecycle_written_marker(
            design.and_then(|design| design.lifecycle.as_ref()),
        ) {
            workflow_managed.insert(column);
        }

        let all_props = db.get_properties(schema_title).await?;
        let mut props = {
            let mut seen = std::collections::HashSet::new();
            all_props
                .into_iter()
                .filter(|p| seen.insert(p.rust_field_name().clone()))
                .collect::<Vec<_>>()
        };
        // For codelist entities with no graph properties (enum-only JSON schema),
        // inject the three columns created by the codelist DDL template.
        codegraph_core::types::inject_codelist_properties(&mut props, schema.is_codelist, domain);

        // Consumed fields from composite range collapsing — skip these in all operations
        let consumed_fields: std::collections::HashSet<String> = db
            .get_consumed_fields(schema_title)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(prop, _role)| prop.name)
            .collect();

        // Composite range: collapsed start/end → single range column
        let composite_range = db.get_composite_range(schema_title).await.ok().flatten();
        let range_bounds = crate::composite_range::range_bounds(db, schema_title).await;

        // Collect all raw field names to detect collisions when stripping _code suffix.
        let all_field_names: std::collections::HashSet<String> =
            props.iter().map(|p| p.rust_field_name().clone()).collect();

        // Query the graph for all entity titles so we can detect when a
        // ValueObject property actually targets an entity (FK column, not child table).
        let entity_titles: std::collections::HashSet<String> =
            db.get_entity_names().await?.into_iter().collect();

        // Media fields the APP writes the reference row for (issue #707):
        // `through-app` mode's upload handler is the child row's only writer,
        // so the repository must not write it back from the (now field-less)
        // request DTO. Empty without `[media]`, for `presigned` (its route
        // only mints a URL — the client persists the reference through the
        // update path, #701) and for client-direct — byte-identical. The
        // driver's pre-generation pass already hard-failed a broken media
        // config. A residual failure is still logged rather than swallowed:
        // silently falling back to an empty set would quietly drop the
        // exclusion this comment is about.
        let media_fields: std::collections::HashSet<String> =
            match crate::media::plan::media_upload_owned_fields(db, config, domain, schema_title)
                .await
            {
                Ok(fields) => fields.into_iter().collect(),
                Err(e) => {
                    tracing::warn!(
                        domain = domain,
                        entity = schema_title,
                        "media plan unavailable ({e}) — the media reference will NOT be excluded from write paths"
                    );
                    std::collections::HashSet::new()
                }
            };

        let cls_ctx = ClassificationContext {
            schema_title,
            module_name: &module_name,
            schema_name: &schema_name,
            entity_name: &entity_name,
            composite_range: &composite_range,
            range_bounds: &range_bounds,
            consumed_fields: &consumed_fields,
            all_field_names: &all_field_names,
            entity_titles: &entity_titles,
            workflow_managed: &workflow_managed,
            media_fields: &media_fields,
            suffix: &config.defaults.type_suffix,
        };
        let (mut direct_columns, mut child_tables, junction_tables) =
            build_columns_and_children(db, &props, &cls_ctx).await?;

        // Add synthetic hierarchy column (self-referential FK) when configured.
        if let Some(ref hf) = entity_cfg.and_then(|ec| ec.hierarchy_field.as_ref())
            && !direct_columns.iter().any(|c| c.field_name == **hf)
        {
            direct_columns.push(TreeColumn {
                field_name: hf.to_string(),
                pg_column_name: hf.to_string(),
                dto_field_name: None,
                rust_type: "Uuid".to_string(),
                is_nullable: true,
                is_entity_ref: false,
                dto_rust_type: None,
                is_workflow_managed: false,
                is_array: false,
                pg_cast: None,
                is_composite_range: false,
                range_bounds: None,
                is_structured_wrapper: false,
                is_media: false,
                collection: Default::default(),
            });
        }

        let entity_module = format!("{}_{}", schema_name, module_name);

        let search = entity_cfg.map(|ec| &ec.search);
        // Issue #449: a design search wins for has_fts and supplies the FTS
        // language from its default analyzer (per-field overrides warn on
        // the surface and fall back to the default analyzer).
        let has_fts =
            crate::filter_fields::entity_has_fts(&design_surface, schema_title, entity_cfg);
        let has_embeddings = search
            .map(|s| !s.embedding_columns.is_empty())
            .unwrap_or(false);
        let fts_language = match design_search.and_then(|s| s.analyzer.clone()) {
            Some(analyzer) => analyzer,
            None => search
                .map(|s| s.fts_language.clone())
                .unwrap_or_else(|| "english".to_string()),
        };

        // Issue #1085: the ONE filter resolution every plane reads.
        let filter_fields = crate::filter_fields::entity_filter_fields_with(
            db,
            &design_surface,
            schema_title,
            entity_cfg,
        )
        .await?;

        let nested_filter_fields =
            resolve_nested_filter_fields(db, schema_title, &module_name, &schema_name, config)
                .await?;

        let hierarchy_field = entity_cfg
            .and_then(|ec| ec.hierarchy_field.as_ref())
            .cloned();

        // Resolve tree_include entries: find FK columns and parent refs
        let tree_include = {
            let mut resolved = Vec::new();
            if let Some(entries) = entity_cfg.and_then(|ec| ec.tree_include.as_ref()) {
                for entry in entries {
                    // Find the via entity's domain entry (search all domains)
                    let via_domain_entry = config
                        .domains
                        .values()
                        .find(|d| d.entity_config.contains_key(&entry.via_entity));
                    let via_entity_cfg =
                        via_domain_entry.and_then(|d| d.entity_config.get(&entry.via_entity));

                    // Get via entity's parent_ref column name
                    let parent_ref_col = via_entity_cfg
                        .and_then(|ec| ec.parent_ref.as_ref())
                        .cloned();

                    // Get via entity's parent entity name from role/parent config
                    let parent_entity_name =
                        via_entity_cfg.and_then(|ec| ec.parent.as_ref()).cloned();

                    // Find the FK column on via_entity that references the current entity.
                    // Use the naming convention: snake_case(prop.name) + "_id" matches the DDL.
                    let via_props = db.get_properties(&entry.via_entity).await?;
                    let mut via_fk = None;
                    for prop in &via_props {
                        if let Ok(Some(target)) = db
                            .get_property_ref_target(&prop.name, &entry.via_entity)
                            .await
                            && target.title == schema_title
                        {
                            let col = codegraph_core::types::resolve_field(prop).column_name;
                            via_fk = Some(col);
                            break;
                        }
                    }

                    // Get via entity's schema for table name
                    let via_schema = db
                        .get_schema_in_domain(&entry.via_entity, domain)
                        .await?
                        .ok_or_else(|| {
                            crate::error::Error::SchemaNotFound(entry.via_entity.clone())
                        })?;

                    // Get parent entity's schema for table name
                    let parent_schema = if let Some(ref name) = parent_entity_name {
                        db.get_schema_in_domain(name, domain).await.ok().flatten()
                    } else {
                        None
                    };

                    // Resolve worker detail JOINs from the parent entity's composition tree.
                    // Walks child tables to find person name columns (given, family) and avatar_url.
                    let worker_detail_joins = if let Some(ref parent_name) = parent_entity_name {
                        resolve_worker_detail_joins(db, parent_name, domain).await
                    } else {
                        Vec::new()
                    };

                    if let (Some(p_ref), Some(fk), Some(parent_schema)) =
                        (parent_ref_col, via_fk, parent_schema)
                    {
                        resolved.push(TreeIncludeResolved {
                            alias: entry.alias.clone(),
                            via_table: format!(
                                "{}.{}",
                                via_schema.domain.as_deref().unwrap_or("public"),
                                via_schema.pg_table_name()
                            ),
                            via_fk_column: fk,
                            parent_table: format!(
                                "{}.{}",
                                parent_schema.domain.as_deref().unwrap_or("public"),
                                parent_schema.pg_table_name()
                            ),
                            parent_ref_column: p_ref,
                            worker_detail_joins,
                        });
                    }
                }
            }
            resolved
        };

        // Declared `.ddd` finders, validated against the entity's direct
        // columns: a finder whose parameter does not name an existing
        // compatible column is dropped with a one-time warning so the trait
        // and BOTH impls stay in sync (trait methods are only emitted for
        // finders that made it onto the tree).
        // The built-in finders (`findByKeys`/`findByExample`) lower against
        // the entity's graph features — fetched once alongside the tree.
        let entity_features =
            crate::ddd::design::EntityFeatures::from_graph(db, schema_title).await?;
        let design_finders = design_surface
            .finders_for(schema_title, &entity_name, &entity_features)?
            .into_iter()
            .filter(|finder| {
                // DD9 queries carry their own resolved plan — the equality
                // column check does not apply (and must not drop them).
                // DD10 SQL read models likewise (pherolang#505).
                if matches!(
                    finder.kind,
                    crate::ddd::design::FinderKind::Query | crate::ddd::design::FinderKind::Sql
                ) {
                    return true;
                }
                match super::finders::finder_columns(finder, &direct_columns, &child_tables) {
                    Ok(_) => true,
                    Err(reason) => {
                        crate::ddd::design::warn_once(
                            &format!("finder:column:{}::{}", entity_name, finder.name),
                            &format!("finder `{}.{}` skipped: {reason}", entity_name, finder.name),
                        );
                        false
                    }
                }
            })
            .collect();

        // Issue #1056: the update DTO's clearable fields, from the DTO plane's
        // own context so the writers and the DTO type cannot disagree.
        let clearable_fields = if has_update {
            crate::ddd::dto::build_dto_context(db, schema_title, domain, config)
                .await
                .map(|ctx| ctx.clearable_update_fields.into_iter().collect())
                .unwrap_or_default()
        } else {
            std::collections::BTreeSet::new()
        };

        // Issue #1059: a contained entity that soft-deletes reads only its
        // live rows into the root (its marker, not the root's) — unless its
        // lifecycle shows deleted rows by default.
        for child in child_tables.iter_mut().filter(|c| c.is_back_ref) {
            child.live_filter = crate::lifecycle_propagation::contained_entity_read_filter(
                db, config, domain, child,
            )
            .await?;
        }

        // Issue #1049 slice C: the lifecycle's propagation over the
        // contained records (a refusal plans nothing — the validation pass
        // names it before any tree is written).
        let propagation = crate::lifecycle_propagation::propagation_plan(
            db,
            config,
            domain,
            schema_title,
            &lifecycle,
            &child_tables,
        )
        .await?
        .unwrap_or_default();

        // Issue #1109: the root's contained-collection `add` operations,
        // each backed by one written child table.
        let contained_adds = crate::ddd::service_ops::contained::contained_adds(
            db,
            schema_title,
            &config.defaults.type_suffix,
        )
        .await
        .into_iter()
        .filter(|add| {
            child_tables
                .iter()
                .any(|c| c.field_name == add.field && !c.is_back_ref && c.is_written())
        })
        .map(|add| super::ContainedAddMethod {
            method: add.method,
            field: add.field,
            child_struct: add.child_struct,
        })
        .collect();

        Ok(EntityTree {
            entity_name,
            module_name: module_name.clone(),
            schema_name,
            table_name: module_name,
            entity_module,
            namespace: schema.namespace.clone(),
            direct_columns,
            child_tables,
            junction_tables,
            has_create,
            has_read,
            has_update,
            has_delete,
            has_list,
            append_only,
            has_workflow,
            has_fts,
            has_embeddings,
            fts_language,
            filter_fields,
            nested_filter_fields,
            parent_ref: parent_ref.map(|s| s.to_string()),
            hierarchy_field,
            tree_include,
            design_finders,
            is_auditable,
            soft_delete_override,
            deleted_visible_by_default,
            lifecycle_ops,
            contained_adds,
            propagation,
            clearable_fields,
            optimistic_lock,
            pipelined_reads: false,
        })
    }

    fn emit_header(
        &self,
        tree: &EntityTree,
        project: &ProjectConfig,
        uses_range_codec: bool,
        body: &str,
        code: &mut CodeWriter,
    ) {
        wln!(
            code,
            "//! Generated repository implementation for {}.",
            tree.entity_name
        );
        wln!(
            code,
            "//! DO NOT EDIT — generated by {}.",
            project.identity.generator_name
        );
        wln!(code);
        wln!(code, "use async_trait::async_trait;");
        // Every import follows the emitted body (`body`): a sea-orm trait is
        // imported only when a method it provides is called, a type only
        // when it is named. Predicting the list from the tree's flags left
        // unused imports (compiler warnings) on op-less and read-only
        // entities.
        use crate::rust_usage::{calls_any, uses_ident};
        let needs_active_model =
            tree.has_create || tree.has_update || (tree.is_auditable && tree.has_delete);
        let candidates: [(&str, bool); 12] = [
            ("ActiveModelTrait", needs_active_model),
            (
                "ColumnTrait",
                body.contains("::Column::") && column_method_called(body),
            ),
            (
                "ConnectionTrait",
                calls_any(
                    body,
                    &[
                        "query_all_raw",
                        "query_one_raw",
                        "execute_raw",
                        "execute_unprepared",
                        "query_all",
                        "query_one",
                        "execute",
                        "get_database_backend",
                    ],
                ),
            ),
            (
                "DatabaseTransaction",
                uses_ident(body, "DatabaseTransaction"),
            ),
            ("EntityTrait", body.contains("::Entity::")),
            (
                "PaginatorTrait",
                calls_any(body, &["paginate", "count", "num_items", "fetch_page"]),
            ),
            ("QueryFilter", calls_any(body, &["filter"])),
            (
                "QueryOrder",
                calls_any(body, &["order_by", "order_by_asc", "order_by_desc"]),
            ),
            ("QuerySelect", calls_any(body, &["limit", "offset"])),
            ("Set", needs_active_model),
            ("DatabaseBackend", uses_ident(body, "DatabaseBackend")),
            ("Statement", uses_ident(body, "Statement")),
        ];
        let sea_orm_items: Vec<&str> = candidates
            .iter()
            .filter(|(_, used)| *used)
            .map(|(name, _)| *name)
            .collect();
        if !sea_orm_items.is_empty() {
            wln!(code, "use sea_orm::{{");
            wln!(code, "    {},", sea_orm_items.join(", "));
            wln!(code, "}};");
        }
        if uses_ident(body, "Uuid") {
            wln!(code, "use uuid::Uuid;");
        }
        if uses_range_codec {
            // The shared composite-range codec (issue #1053).
            wln!(
                code,
                "{}",
                crate::composite_range::codec_import(&project.identity.domain_types_crate)
            );
        }
        wln!(code);
        wln!(
            code,
            "use super::repository::{}Repository;",
            tree.entity_name
        );
        if tree.has_create {
            wln!(
                code,
                "use super::dto_create::Create{}Request;",
                tree.entity_name
            );
        }
        if tree.has_update {
            wln!(
                code,
                "use super::dto_update::Update{}Request;",
                tree.entity_name
            );
        }
        let response = format!("{}Response", tree.entity_name);
        if uses_ident(body, &response) {
            wln!(code, "use super::dto_response::{response};");
        }
        // Projection boundary types (issue #768): re-exported by the
        // response module, spelled beside `{Entity}Response`.
        {
            let mut projection_names: Vec<&str> = tree
                .design_finders
                .iter()
                .filter_map(|finder| finder.projection.as_ref().map(|p| p.name.as_str()))
                .collect();
            projection_names.sort_unstable();
            projection_names.dedup();
            for name in projection_names
                .into_iter()
                .filter(|name| uses_ident(body, name))
            {
                wln!(code, "use super::dto_response::{name};");
            }
        }
        // Import child DTO response types (including nested children)
        let all_children = flatten_child_tables(&tree.child_tables);
        let mut imported = std::collections::HashSet::new();
        for child in &all_children {
            let child_response = format!("{}Response", child.struct_name);
            if uses_ident(body, &child_response) && imported.insert(child.struct_name.clone()) {
                wln!(code, "use super::dto_response::{child_response};");
            }
        }
        wln!(code);
        wln!(code, "pub struct {}RepositoryImpl;", tree.entity_name);
        wln!(code);
        wln!(code, "#[async_trait]");
        wln!(
            code,
            "impl {}Repository<sea_orm::DatabaseTransaction> for {}RepositoryImpl {{",
            tree.entity_name,
            tree.entity_name
        );
    }

    fn emit_footer(&self, code: &mut CodeWriter) {
        wln!(code, "}}");
    }
}

/// Whether the body calls a method on an entity column (`…::Column::X.eq(…)`,
/// `.is_null()`, `.is_in(…)`, …): those are `sea_orm::ColumnTrait` methods.
fn column_method_called(body: &str) -> bool {
    body.match_indices("::Column::").any(|(at, marker)| {
        let rest = &body[at + marker.len()..];
        let variant_len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        rest[variant_len..].starts_with('.')
    })
}
