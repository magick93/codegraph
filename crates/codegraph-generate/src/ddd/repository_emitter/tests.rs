use crate::api::include_path::{IncludeSegment, ResolvedIncludePath};
use crate::code_writer::CodeWriter;

use super::crud::{
    CrudAction, CrudOp, create_reads_cmd, range_update_columns, request_ident, update_reads_cmd,
};
use super::helpers::{RawBind, emit_raw_bind};
use super::query_search::emit_sort_ordering;
use super::*;

fn make_column(
    field: &str,
    rust_type: &str,
    nullable: bool,
    dto_rust_type: Option<&str>,
    is_array: bool,
    is_structured_wrapper: bool,
) -> TreeColumn {
    TreeColumn {
        field_name: field.to_string(),
        pg_column_name: field.to_string(),
        dto_field_name: None,
        rust_type: rust_type.to_string(),
        is_nullable: nullable,
        is_entity_ref: false,
        dto_rust_type: dto_rust_type.map(|s| s.to_string()),
        is_workflow_managed: false,
        is_array,
        pg_cast: None,
        is_composite_range: false,
        range_bounds: None,
        is_structured_wrapper,
        is_media: false,
        collection: Default::default(),
    }
}

// --- emit_entity_to_dto_field tests ---

#[test]
fn entity_to_dto_plain_required() {
    let col = make_column("given_name", "String", false, None, false, false);
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert_eq!(code.as_str(), "    given_name: row.given_name,\n");
}

#[test]
fn entity_to_dto_codelist_required() {
    let col = make_column(
        "gender_code",
        "String",
        false,
        Some("GenderCodeList"),
        false,
        false,
    );
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert!(code.as_str().contains(".parse().unwrap_or_default()"));
}

#[test]
fn entity_to_dto_codelist_nullable() {
    let col = make_column(
        "currency_code",
        "String",
        true,
        Some("CurrencyCodeList"),
        false,
        false,
    );
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert!(code.as_str().contains(".and_then(|v| v.parse().ok())"));
}

#[test]
fn entity_to_dto_codelist_array_required() {
    let col = make_column(
        "codes",
        "Vec<String>",
        false,
        Some("StatusEnum"),
        true,
        false,
    );
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert!(code.as_str().contains("filter_map"));
    assert!(!code.as_str().contains(".map(|v|"));
}

#[test]
fn entity_to_dto_codelist_array_nullable() {
    let col = make_column(
        "codes",
        "Vec<String>",
        true,
        Some("StatusEnum"),
        true,
        false,
    );
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert!(code.as_str().contains(".map(|v| v.into_iter()"));
}

#[test]
fn entity_to_dto_jsonb_required() {
    let col = make_column("address", "serde_json::Value", false, None, false, true);
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert!(
        code.as_str()
            .contains("serde_json::from_value(row.address).unwrap_or_default()")
    );
}

#[test]
fn entity_to_dto_jsonb_nullable() {
    let col = make_column("metadata", "serde_json::Value", true, None, false, true);
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert!(
        code.as_str()
            .contains(".and_then(|v| serde_json::from_value(v).ok())")
    );
}

#[test]
fn entity_to_dto_jsonb_array_required() {
    let col = make_column("tags", "serde_json::Value", false, None, true, true);
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert!(
        code.as_str()
            .contains("serde_json::from_value(row.tags).unwrap_or_default()")
    );
}

#[test]
fn entity_to_dto_jsonb_array_nullable() {
    let col = make_column("prefs", "serde_json::Value", true, None, true, true);
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert!(
        code.as_str()
            .contains(".and_then(|v| serde_json::from_value(v).ok())")
    );
}

// --- issue #459: the MAIN hydrator adapts uuid↔String, mirroring the
// include-fetch emitter's `emit_field_assignments_typed` arms (tree.rs) ---

/// A Uuid entity column hydrating a String DTO field (the mox unformatted
/// datatype drift shape) must adapt with `.to_string()` — the old fallback
/// emitted `.parse()` (no such method on Uuid) or a bare E0308 copy.
#[test]
fn entity_to_dto_converts_uuid_column_to_string_dto() {
    let col = make_column("org_id", "Uuid", false, Some("String"), false, false);
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert_eq!(
        code.as_str(),
        "    org_id: row.org_id.to_string(),\n",
        "uuid column → String DTO must emit .to_string(). Got:\n{}",
        code.as_str()
    );
}

#[test]
fn entity_to_dto_converts_nullable_uuid_column_to_string_dto() {
    let col = make_column("org_id", "Uuid", true, Some("String"), false, false);
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert_eq!(
        code.as_str(),
        "    org_id: row.org_id.map(|v| v.to_string()),\n",
        "nullable uuid column → String DTO must emit .map(|v| v.to_string()). Got:\n{}",
        code.as_str()
    );
}

/// A String entity column hydrating a non-String DTO field keeps the
/// `.parse()` conversion the include-fetch emitter spells.
#[test]
fn entity_to_dto_parses_string_column_to_uuid_dto() {
    let col = make_column("duty_id", "String", false, Some("Uuid"), false, false);
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert_eq!(
        code.as_str(),
        "    duty_id: row.duty_id.parse().unwrap_or_default(),\n",
        "String column → non-String DTO must emit .parse().unwrap_or_default(). Got:\n{}",
        code.as_str()
    );
}

#[test]
fn entity_to_dto_parses_nullable_string_column_to_uuid_dto() {
    let col = make_column("duty_id", "String", true, Some("Uuid"), false, false);
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert_eq!(
        code.as_str(),
        "    duty_id: row.duty_id.and_then(|v| v.parse().ok()),\n",
        "nullable String column → non-String DTO must emit .and_then(parse). Got:\n{}",
        code.as_str()
    );
}

/// Matching types (the entity-ref shape: Uuid column, no DTO override)
/// keep the byte-identical plain assignment.
#[test]
fn entity_to_dto_keeps_plain_assignment_for_matching_types() {
    let col = make_column("duty_id", "Uuid", false, None, false, false);
    let mut code = CodeWriter::new();
    emit_entity_to_dto_field(&mut code, &col, "row", "    ");
    assert_eq!(code.as_str(), "    duty_id: row.duty_id,\n");
    assert!(!code.as_str().contains(".to_string()"), "{}", code.as_str());
}

// --- emit_child_field_population tests ---

#[test]
fn child_population_array() {
    let children = vec![ChildTableInfo {
        field_name: "addresses".to_string(),
        struct_name: "CandidateAddress".to_string(),
        sql_table_name: "candidate_address".to_string(),
        sql_schema_name: "recruiting".to_string(),
        parent_fk_column: "candidate_id".to_string(),
        is_array: true,
        columns: vec![],
        child_tables: vec![],
        is_back_ref: false,
        live_filter: None,
        is_media: false,
        collection: Default::default(),
    }];
    let mut code = CodeWriter::new();
    emit_child_field_population(&mut code, &children, "    ");
    assert_eq!(code.as_str(), "    addresses: addresses_rows,\n");
}

#[test]
fn child_population_single() {
    let children = vec![ChildTableInfo {
        field_name: "profile".to_string(),
        struct_name: "CandidateProfile".to_string(),
        sql_table_name: "candidate_profile".to_string(),
        sql_schema_name: "recruiting".to_string(),
        parent_fk_column: "candidate_id".to_string(),
        is_array: false,
        columns: vec![],
        child_tables: vec![],
        is_back_ref: false,
        live_filter: None,
        is_media: false,
        collection: Default::default(),
    }];
    let mut code = CodeWriter::new();
    emit_child_field_population(&mut code, &children, "    ");
    assert_eq!(
        code.as_str(),
        "    profile: profile_rows.into_iter().next(),\n"
    );
}

#[test]
fn child_population_empty() {
    let mut code = CodeWriter::new();
    emit_child_field_population(&mut code, &[], "    ");
    assert_eq!(code.as_str(), "");
}

// --- emit_sort_ordering tests (issue #306) ---

fn sort_test_tree(is_auditable: bool) -> EntityTree {
    EntityTree {
        entity_name: "Task".into(),
        module_name: "task".into(),
        schema_name: "common".into(),
        table_name: "task".into(),
        entity_module: "common_task".into(),
        namespace: None,
        direct_columns: vec![],
        child_tables: vec![],
        junction_tables: vec![],
        has_create: false,
        has_read: true,
        has_update: false,
        has_delete: false,
        has_list: true,
        has_workflow: false,
        has_fts: false,
        has_embeddings: false,
        fts_language: "english".into(),
        is_auditable,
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

/// The sort-aware ordering names the validated column (fully quoted
/// through sea_query aliases) with the requested direction and the `id`
/// tiebreaker; the else arm keeps `created_at DESC`.
#[test]
fn sort_ordering_quotes_columns_and_appends_id_tiebreaker() {
    let tree = sort_test_tree(false);
    let sort_columns = vec![
        UxSortColumn {
            key: "name".into(),
            column: "name".into(),
            range_bound: None,
        },
        UxSortColumn {
            key: "total_amount".into(),
            column: "total_amount".into(),
            range_bound: None,
        },
    ];
    let mut code = CodeWriter::new();
    emit_sort_ordering(&tree, &sort_columns, &mut code);
    let out = code.as_str();

    assert!(
        out.contains("let query = if let Some((sort_field, sort_desc)) = sort {"),
        "{out}"
    );
    assert!(
        out.contains("let dir = if sort_desc {\n                sea_orm::sea_query::Order::Desc\n            } else {\n                sea_orm::sea_query::Order::Asc\n            };"),
        "{out}"
    );
    // Schema/table/column fully qualified and quoted by sea_query Alias.
    assert!(
        out.contains("Alias::new(\"common\"), sea_orm::sea_query::Alias::new(\"task\"), sea_orm::sea_query::Alias::new(\"name\")"),
        "{out}"
    );
    assert!(out.contains("Alias::new(\"total_amount\")"), "{out}");
    // Deterministic `, id ASC` tiebreaker for stable pagination.
    assert!(
        out.contains("ordered.order_by_asc(sea_orm::sea_query::Expr::col((sea_orm::sea_query::Alias::new(\"common\"), sea_orm::sea_query::Alias::new(\"task\"), sea_orm::sea_query::Alias::new(\"id\"))))"),
        "{out}"
    );
    // Default arm keeps today's ordering.
    assert!(
        out.contains("query.order_by_desc(crate::entity::common_task::Column::CreatedAt)"),
        "{out}"
    );
}

/// The `id` tiebreaker applies in both directions (the match arm runs
/// before the shared tiebreaker line).
#[test]
fn sort_ordering_tiebreaker_is_direction_independent() {
    let tree = sort_test_tree(true);
    let sort_columns = vec![UxSortColumn {
        key: "due_date".into(),
        column: "due_date".into(),
        range_bound: None,
    }];
    let mut code = CodeWriter::new();
    emit_sort_ordering(&tree, &sort_columns, &mut code);
    let out = code.as_str();
    assert_eq!(out.matches("order_by_asc").count(), 1, "{out}");
    assert!(out.contains("\"due_date\""), "{out}");
}

/// A composite range's bound (issue #1051) sorts by that bound of the range
/// column — the field has no column of its own.
#[test]
fn sort_ordering_reads_a_range_bound() {
    let tree = sort_test_tree(false);
    let sort_columns = vec![
        UxSortColumn {
            key: "valid_from".into(),
            column: "effective_period".into(),
            range_bound: Some("lower"),
        },
        UxSortColumn {
            key: "valid_to".into(),
            column: "effective_period".into(),
            range_bound: Some("upper"),
        },
    ];
    let mut code = CodeWriter::new();
    emit_sort_ordering(&tree, &sort_columns, &mut code);
    let out = code.as_str();
    assert!(
        out.contains(
            "\"valid_from\" => {\n                    ordered = ordered.order_by(sea_orm::sea_query::Expr::cust(\"lower(\\\"common\\\".\\\"task\\\".\\\"effective_period\\\")\"), dir);"
        ),
        "{out}"
    );
    assert!(out.contains("Expr::cust(\"upper(\\\"common\\\""), "{out}");
    assert_eq!(out.matches("order_by_asc").count(), 1, "{out}");
}

// --- include-fetch hydrator type adaptation (issue #459) ---

fn single_include_path() -> ResolvedIncludePath {
    ResolvedIncludePath {
        alias: "job".into(),
        segments: vec![IncludeSegment {
            entity_name: "Job".into(),
            schema_title: "JobType".into(),
            module_name: "job".into(),
            domain: "hr".into(),
            table: "\"hr\".\"job\"".into(),
            fk_column: "job_id".into(),
            reverse_fk_column: "job_id".into(),
            fk_is_required: false,
            reverse_fk_is_required: false,
            is_array: false,
            child_table_override: None,
        }],
        response_rust_type: "JobResponse".into(),
        fetch_method: "fetch_job_for_task".into(),
        batch_fetch_method: "fetch_job_batch_for_task".into(),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_single_include(dto_type: Option<&str>, col_type: &str, nullable: bool) -> String {
    let tree = sort_test_tree(false);
    let path = single_include_path();
    let mut code = CodeWriter::new();
    RepositoryImplEmitter.emit_include_fetch_methods(
        &tree,
        &mut code,
        std::slice::from_ref(&path),
        &[None],
        &[None],
        &[vec![vec!["organization_id".to_string()]]],
        &[vec![vec!["organization_id".to_string()]]],
        &[vec![vec![false]]],
        &[vec![vec![false]]],
        &[vec![vec![dto_type.map(str::to_string)]]],
        &[vec![vec![nullable]]],
        &[vec![vec![col_type.to_string()]]],
    );
    code.into_string()
}

/// A Uuid entity column hydrating a String DTO field (the mox unformatted
/// datatype shape: the refers-FK column is Uuid while the TEXT-mapped DTO
/// field is String) must adapt with `.to_string()` — a plain assignment
/// fails E0308 in the generated app (issue #459).
#[test]
fn include_fetch_converts_uuid_column_to_string_dto() {
    let out = emit_single_include(Some("String"), "Uuid", false);
    assert!(
        out.contains("organization_id: target.organization_id.to_string(),"),
        "uuid column → String DTO must emit .to_string(). Got:\n{out}"
    );
}

#[test]
fn include_fetch_converts_nullable_uuid_column_to_string_dto() {
    let out = emit_single_include(Some("String"), "Uuid", true);
    assert!(
        out.contains("organization_id: target.organization_id.map(|v| v.to_string()),"),
        "nullable uuid column → String DTO must emit .map(|v| v.to_string()). Got:\n{out}"
    );
}

/// A String entity column hydrating a non-String DTO field mirrors the main
/// hydrator's `.parse()` conversion.
#[test]
fn include_fetch_parses_string_column_to_non_string_dto() {
    let out = emit_single_include(Some("CurrencyCodeList"), "String", false);
    assert!(
        out.contains("organization_id: target.organization_id.parse().unwrap_or_default(),"),
        "String column → non-String DTO must emit .parse().unwrap_or_default(). Got:\n{out}"
    );
}

#[test]
fn include_fetch_parses_nullable_string_column_to_non_string_dto() {
    let out = emit_single_include(Some("CurrencyCodeList"), "String", true);
    assert!(
        out.contains("organization_id: target.organization_id.and_then(|v| v.parse().ok()),"),
        "nullable String column → non-String DTO must emit .and_then(parse). Got:\n{out}"
    );
}

/// Matching types keep the byte-identical plain assignment.
#[test]
fn include_fetch_keeps_plain_assignment_for_matching_types() {
    let out = emit_single_include(Some("Uuid"), "Uuid", false);
    assert!(
        out.contains("organization_id: target.organization_id,"),
        "matching types must keep the plain assignment. Got:\n{out}"
    );
    assert!(!out.contains(".to_string()"), "{out}");
}

// --- include-fetch soft-delete filtering (issue #784) ---

/// One path, emitted with an explicit target tree — the soft-delete marker's
/// derivation input.
fn emit_include_with_target(path: &ResolvedIncludePath, target_tree: Option<EntityTree>) -> String {
    let tree = sort_test_tree(false);
    let per_seg_dto: Vec<Vec<String>> = path
        .segments
        .iter()
        .map(|_| vec!["organization_id".to_string()])
        .collect();
    let per_seg_col: Vec<Vec<String>> = per_seg_dto.clone();
    let per_seg_structured: Vec<Vec<bool>> = path.segments.iter().map(|_| vec![false]).collect();
    let per_seg_codelist: Vec<Vec<bool>> = per_seg_structured.clone();
    let per_seg_dto_types: Vec<Vec<Option<String>>> =
        path.segments.iter().map(|_| vec![None]).collect();
    let per_seg_nullable: Vec<Vec<bool>> = per_seg_structured.clone();
    let per_seg_col_types: Vec<Vec<String>> = per_seg_dto.clone();
    let mut code = CodeWriter::new();
    RepositoryImplEmitter.emit_include_fetch_methods(
        &tree,
        &mut code,
        std::slice::from_ref(path),
        &[target_tree],
        // The dot intermediate tree — resolved by the emitter loop for
        // multi-segment paths; the KATs for that hop pin it via
        // `dot_include_fetch_filters_the_intermediate_when_auditable`
        // (built with its own tree below).
        &[None],
        &[per_seg_dto],
        &[per_seg_col],
        &[per_seg_structured],
        &[per_seg_codelist],
        &[per_seg_dto_types],
        &[per_seg_nullable],
        &[per_seg_col_types],
    );
    code.into_string()
}

/// The reverse-FK (collection) include path.
fn array_include_path() -> ResolvedIncludePath {
    ResolvedIncludePath {
        alias: "work_order".into(),
        segments: vec![IncludeSegment {
            entity_name: "WorkOrder".into(),
            schema_title: "WorkOrderType".into(),
            module_name: "work_order".into(),
            domain: "hr".into(),
            table: "\"hr\".\"work_order\"".into(),
            fk_column: "unused_for_the_array_shape".into(),
            reverse_fk_column: "customer_id".into(),
            fk_is_required: false,
            reverse_fk_is_required: false,
            is_array: true,
            child_table_override: None,
        }],
        response_rust_type: "WorkOrderResponse".into(),
        fetch_method: "fetch_work_order_for_task".into(),
        batch_fetch_method: "fetch_work_order_batch_for_task".into(),
    }
}

/// The one-hop dot path (`job.position` — the target's own FK hop).
fn dot_include_path() -> ResolvedIncludePath {
    let seg = |entity: &str, module: &str, fk: &str| IncludeSegment {
        entity_name: entity.to_string(),
        schema_title: format!("{entity}Type"),
        module_name: module.to_string(),
        domain: "hr".into(),
        table: format!("\"hr\".\"{module}\""),
        fk_column: fk.to_string(),
        reverse_fk_column: fk.to_string(),
        fk_is_required: false,
        reverse_fk_is_required: false,
        is_array: false,
        child_table_override: None,
    };
    ResolvedIncludePath {
        alias: "job.position".into(),
        segments: vec![
            seg("Job", "job", "job_id"),
            seg("Position", "position", "position_id"),
        ],
        response_rust_type: "JobResponse".into(),
        fetch_method: "fetch_job_position_for_task".into(),
        batch_fetch_method: "fetch_job_position_batch_for_task".into(),
    }
}

/// An auditable target's include fetch EXCLUDES soft-deleted rows (issue
/// #784): the scalar arm's target load ANDs the `DeletedAt.is_null()` filter
/// the CRUD read plane applies, in BOTH the single and the batch variant.
#[test]
fn scalar_include_fetch_filters_soft_deleted_target_when_auditable() {
    let out = emit_include_with_target(&single_include_path(), Some(sort_test_tree(true)));
    assert_eq!(
        out.matches("crate::entity::hr_job::Column::DeletedAt.is_null()")
            .count(),
        2,
        "single + batch scalar arms must both filter the auditable target:\n{out}"
    );
}

/// A non-auditable target invents no filter — the DDL gives the table no
/// `deleted_at` column to filter on.
#[test]
fn scalar_include_fetch_invents_no_filter_when_target_not_auditable() {
    let out = emit_include_with_target(&single_include_path(), Some(sort_test_tree(false)));
    assert!(
        !out.contains("DeletedAt"),
        "a non-auditable target must carry no soft-delete filter:\n{out}"
    );
}

/// A target tree the emitter could not resolve hydrates unfiltered (today's
/// shape, preserved: no tree, no invented marker).
#[test]
fn include_fetch_without_a_target_tree_invents_no_filter() {
    let out = emit_include_with_target(&single_include_path(), None);
    assert!(!out.contains("DeletedAt"), "{out}");
}

/// The reverse-FK (collection) include excludes soft-deleted children in
/// both the single and the batch variant (issue #784). Excluding every row
/// yields the empty collection — the handler's `Some(vec![])` shape.
#[test]
fn reverse_fk_include_fetch_filters_soft_deleted_target_when_auditable() {
    let out = emit_include_with_target(&array_include_path(), Some(sort_test_tree(true)));
    assert_eq!(
        out.matches("crate::entity::hr_work_order::Column::DeletedAt.is_null()")
            .count(),
        2,
        "single + batch reverse-FK arms must both filter the auditable target:\n{out}"
    );
}

/// The dot path's LEAF load excludes soft-deleted leaf rows when the leaf is
/// auditable (issue #784): the leaf field stays `None` on the combined
/// response rather than surfacing a deleted row.
#[test]
fn dot_include_fetch_filters_the_leaf_when_auditable() {
    let out = emit_include_with_target(&dot_include_path(), Some(sort_test_tree(true)));
    assert!(
        out.contains(".filter(crate::entity::hr_position::Column::DeletedAt.is_null())"),
        "the dot leaf load must filter the auditable leaf:\n{out}"
    );
}

/// The dot path invents no leaf filter when the leaf is not auditable.
#[test]
fn dot_include_fetch_invents_no_leaf_filter_when_leaf_not_auditable() {
    let out = emit_include_with_target(&dot_include_path(), Some(sort_test_tree(false)));
    assert!(
        !out.contains("DeletedAt"),
        "a non-auditable leaf must carry no soft-delete filter:\n{out}"
    );
}

/// The dot path's INTERMEDIATE load excludes soft-deleted intermediate rows
/// when the intermediate is auditable (issue #784): a deleted intermediate
/// hides its leaf — `Ok(None)` for the whole combined response, mirroring the
/// cornucopia dot SQL's `"i"."deleted_at" IS NULL` hop.
#[test]
fn dot_include_fetch_filters_the_intermediate_when_auditable() {
    let tree = sort_test_tree(false);
    let path = dot_include_path();
    let per_seg_dto: Vec<Vec<String>> = path
        .segments
        .iter()
        .map(|_| vec!["organization_id".to_string()])
        .collect();
    let mut code = CodeWriter::new();
    RepositoryImplEmitter.emit_include_fetch_methods(
        &tree,
        &mut code,
        std::slice::from_ref(&path),
        // Leaf tree (last segment): auditable — filtered.
        &[Some(sort_test_tree(true))],
        // Intermediate tree (segments[0]): auditable — filtered.
        &[Some(sort_test_tree(true))],
        std::slice::from_ref(&per_seg_dto),
        std::slice::from_ref(&per_seg_dto),
        &[vec![vec![false], vec![false]]],
        &[vec![vec![false], vec![false]]],
        &[vec![vec![None], vec![None]]],
        &[vec![vec![false], vec![false]]],
        std::slice::from_ref(&per_seg_dto),
    );
    let out = code.into_string();
    assert!(
        out.contains(".filter(crate::entity::hr_job::Column::DeletedAt.is_null())"),
        "the dot intermediate load must filter the auditable intermediate:\n{out}"
    );
    assert!(
        out.contains(".filter(crate::entity::hr_position::Column::DeletedAt.is_null())"),
        "the dot leaf load must filter the auditable leaf:\n{out}"
    );
}

// --- dot-intermediate addressing (issue #789, the #784 TDD §8 finding) ---
//
// The old `emit_dot_fetch_method` loaded the INTERMEDIATE with
// `Column::Id.eq(source_id)` — the SOURCE row's primary key — so
// `intermediate.id == source_pk` never matched across entities and every
// SeaORM dot include answered `Ok(None)`. The cornucopia twin is correct
// (`WHERE "i"."id" = (SELECT "fk" FROM source WHERE "id" = :source_id)`);
// the SeaORM arm must mirror it through the scalar include arm's own
// idiom: load the source by PK, read its FK, load the intermediate by
// that value.

/// The dot fetch addresses the INTERMEDIATE through the SOURCE's FK: the
/// source row loads by its own PK first, its FK is read, and the
/// intermediate loads by that value — never by the source's PK.
#[test]
fn dot_fetch_addresses_the_intermediate_through_the_source_fk() {
    let out = emit_include_with_target(&dot_include_path(), None);
    assert!(
        out.contains(".filter(crate::entity::common_task::Column::Id.eq(source_id))"),
        "the source row must load by its own PK first:\n{out}"
    );
    assert!(
        out.contains("source.job_id"),
        "the source's FK to the intermediate must be read:\n{out}"
    );
    assert!(
        out.contains("crate::entity::hr_job::Column::Id.eq(fk_value)"),
        "the intermediate must load by the source's FK value:\n{out}"
    );
    assert!(
        !out.contains("hr_job::Column::Id.eq(source_id)"),
        "the intermediate must not be addressed by the source's PK:\n{out}"
    );
}

/// A source row that does not exist answers `Ok(None)` — the fetch must
/// match the source load (and early-return on `None`) BEFORE touching the
/// intermediate.
#[test]
fn dot_fetch_returns_none_when_the_source_row_is_missing() {
    let out = emit_include_with_target(&dot_include_path(), None);
    let source_match = out
        .find("let source = match source {")
        .unwrap_or_else(|| panic!("the source load must be matched:\n{out}"));
    let intermediate_load = out
        .find("let intermediate = crate::entity::hr_job::Entity::find()")
        .unwrap_or_else(|| panic!("the intermediate load must exist:\n{out}"));
    assert!(
        source_match < intermediate_load,
        "the source match must precede the intermediate load:\n{out}"
    );
    let arms = &out[source_match..out.find("};").unwrap_or(out.len())];
    assert!(
        arms.contains("None => return Ok(None),"),
        "a missing source row must early-return Ok(None):\n{out}"
    );
}

/// An OPTIONAL first-hop FK reads through the Option idiom —
/// `Some(v) => v, None => return Ok(None)` (the scalar arm's shape).
#[test]
fn dot_fetch_optional_fk_uses_the_option_idiom() {
    let out = emit_include_with_target(&dot_include_path(), None);
    assert!(
        out.contains("let fk_value = match source.job_id {"),
        "an optional first-hop FK must unwrap through a match:\n{out}"
    );
    let fk_read = out
        .find("let fk_value = match source.job_id {")
        .unwrap_or_else(|| panic!("the optional FK match must exist:\n{out}"));
    let arms = &out[fk_read
        ..out[fk_read..]
            .find("};")
            .map(|i| fk_read + i)
            .unwrap_or(out.len())];
    assert!(
        arms.contains("Some(v) => v,") && arms.contains("None => return Ok(None),"),
        "an optional FK with no value must early-return Ok(None):\n{out}"
    );
}

/// A REQUIRED first-hop FK reads the plain `Uuid` directly — no Option
/// machinery on a non-optional column.
#[test]
fn dot_fetch_required_fk_reads_the_plain_uuid() {
    let mut path = dot_include_path();
    path.segments[0].fk_is_required = true;
    let out = emit_include_with_target(&path, None);
    assert!(
        out.contains("let fk_value = source.job_id;"),
        "a required first-hop FK must read the plain Uuid:\n{out}"
    );
    assert!(
        !out.contains("match source.job_id"),
        "a required FK must carry no Option unwrapping:\n{out}"
    );
}

// --- single-valued child replace lock (issue #852) ---

fn replace_child(field: &str, is_array: bool, is_media: bool) -> ChildTableInfo {
    ChildTableInfo {
        field_name: field.to_string(),
        struct_name: format!("Task{field}"),
        sql_table_name: format!("task_{field}"),
        sql_schema_name: "common".to_string(),
        parent_fk_column: "task_id".to_string(),
        is_array,
        columns: vec![ChildColumn {
            field_name: "note".to_string(),
            pg_column_name: "note".to_string(),
            rust_type: "String".to_string(),
            is_nullable: true,
            dto_rust_type: None,
            pg_cast: None,
            range_bounds: None,
        }],
        child_tables: vec![],
        is_back_ref: false,
        live_filter: None,
        is_media,
        collection: Default::default(),
    }
}

fn update_body(children: Vec<ChildTableInfo>) -> String {
    let mut tree = sort_test_tree(false);
    tree.has_update = true;
    tree.child_tables = children;
    let mut code = CodeWriter::new();
    RepositoryImplEmitter.emit_update_fn(&tree, &mut code);
    code.as_str().to_string()
}

/// A single-valued child's DELETE + INSERT replace runs under a parent-row
/// lock, taken only when the request carries a single-valued child field and
/// BEFORE the first child DELETE.
#[test]
fn single_child_replace_locks_the_parent_row_first() {
    let body = update_body(vec![
        replace_child("items", true, false),
        replace_child("profile", false, false),
    ]);
    let gate = body.find("if cmd.profile.is_some() {").expect("lock gate");
    let lock = body
        .find("\"SELECT id FROM common.task WHERE id = $1 FOR UPDATE\"")
        .expect("lock statement");
    let first_delete = body.find("DELETE FROM").expect("child delete");
    assert!(gate < lock && lock < first_delete, "{body}");
    assert!(!body.contains("cmd.items.is_some()"), "{body}");
}

/// Collections and media references never take the lock: a collection has
/// no one-row invariant, and a media reference is never replaced here.
#[test]
fn collection_and_media_children_take_no_lock() {
    let body = update_body(vec![
        replace_child("items", true, false),
        replace_child("photo", false, true),
    ]);
    assert!(!body.contains("FOR UPDATE"), "{body}");
}

// --- shared write-path predicates (issue #763) ---

/// A child entity carrying one column of every kind the write filters
/// distinguish, including all three parent-FK spellings.
fn filter_matrix_tree() -> EntityTree {
    let mut tree = sort_test_tree(false);
    tree.parent_ref = Some("WorkerType".to_string());

    let with = |field: &str, set: fn(&mut TreeColumn)| -> TreeColumn {
        let mut c = make_column(field, "String", false, None, false, false);
        set(&mut c);
        c
    };
    let mut by_field = make_column("WorkerType", "Uuid", false, None, false, false);
    by_field.pg_column_name = "owner".to_string();
    let mut by_pg_name = make_column("parent", "Uuid", false, None, false, false);
    by_pg_name.pg_column_name = "WorkerType".to_string();
    let mut by_convention = make_column("worker_type_id", "Uuid", false, None, false, false);
    by_convention.field_name = "parent_fk".to_string();

    tree.direct_columns = vec![
        make_column("name", "String", false, None, false, false),
        with("status", |c| c.is_workflow_managed = true),
        with("photo", |c| c.is_media = true),
        with("collapsed", |c| c.is_composite_range = true),
        with("validity", |c| c.pg_cast = Some("tstzrange".to_string())),
        with("status_range", |c| {
            c.is_workflow_managed = true;
            c.pg_cast = Some("tstzrange".to_string());
        }),
        with("photo_range", |c| {
            c.is_media = true;
            c.pg_cast = Some("tstzrange".to_string());
        }),
        by_field,
        by_pg_name,
        by_convention,
    ];
    tree
}

fn names<'a>(columns: &[&'a TreeColumn]) -> Vec<&'a str> {
    columns.iter().map(|c| c.field_name.as_str()).collect()
}

/// Both create paths write exactly the request columns: never a
/// workflow-managed, media, composite-range or parent-FK column — under any
/// of the three FK spellings — and cast columns included.
#[test]
fn create_columns_skip_the_parent_fk_and_unwritable_kinds() {
    let tree = filter_matrix_tree();
    let expected = vec!["name", "validity"];
    assert_eq!(names(&CrudOp::CreateActiveModel.columns(&tree)), expected);
    assert_eq!(names(&CrudOp::CreateRawSql.columns(&tree)), expected);
}

/// The update writes every request column but the cast ones — those belong
/// to its range block. Unlike the create, it does NOT exclude the parent-FK
/// columns (pre-existing behaviour, recorded here): only `parent_id` is a
/// parameter of the create.
#[test]
fn update_columns_hand_cast_columns_to_the_range_block() {
    let tree = filter_matrix_tree();
    assert_eq!(
        names(&CrudOp::Update.columns(&tree)),
        vec!["name", "WorkerType", "parent", "parent_fk"]
    );
}

/// The range block's filter is deliberately NOT `has_range_columns`: the
/// create dispatch counts a cast column even when it is workflow-managed or
/// media (and so dropped from the INSERT), the range block does not. A
/// composite-range collapse counts for neither.
#[test]
fn range_update_columns_are_stricter_than_has_range_columns() {
    let tree = filter_matrix_tree();
    assert!(tree.has_range_columns());
    assert_eq!(names(&range_update_columns(&tree)), vec!["validity"]);

    let mut collapsed = sort_test_tree(false);
    let mut span = make_column("span", "String", false, None, false, false);
    span.is_composite_range = true;
    span.pg_cast = Some("tstzrange".to_string());
    collapsed.direct_columns = vec![span];
    assert!(!collapsed.has_range_columns());
    assert!(range_update_columns(&collapsed).is_empty());
}

/// A tree with no parent reference has no parent-FK column to exclude, even
/// one that happens to end in `_id`.
#[test]
fn without_a_parent_reference_no_column_is_the_parent_fk() {
    let mut tree = sort_test_tree(false);
    tree.direct_columns = vec![make_column("owner_id", "Uuid", false, None, false, false)];
    assert_eq!(
        names(&CrudOp::CreateActiveModel.columns(&tree)),
        vec!["owner_id"]
    );
}

/// `is_written` is the one skip rule: media references and content-free
/// children are never written, a shell whose only content is nested
/// children is — and the #852 lock selection is its single-valued subset.
#[test]
fn is_written_skips_media_and_content_free_children() {
    assert!(replace_child("profile", false, false).is_written());
    assert!(!replace_child("photo", false, true).is_written());

    let mut shell = replace_child("shell", false, false);
    shell.columns = vec![];
    assert!(!shell.is_written());
    shell.child_tables = vec![replace_child("inner", false, false)];
    assert!(shell.is_written());

    let children = vec![
        replace_child("items", true, false),
        replace_child("profile", false, false),
        replace_child("photo", false, true),
        shell,
    ];
    let locked: Vec<&str> = super::child::single_row_replaced_children(&children)
        .iter()
        .map(|c| c.field_name.as_str())
        .collect();
    assert_eq!(locked, vec!["profile", "shell"]);
}

// --- enum-driven CRUD dispatch (issue #763) ---

/// The method list follows the ops and the loaders: the reads are the
/// trait's own gate (issue #869), in the order the impl declares them.
#[test]
fn crud_actions_follow_the_ops_and_the_loaders() {
    let mut tree = sort_test_tree(false);
    tree.has_read = false;
    assert!(tree.crud_actions().is_empty(), "no ops, no methods");

    tree.has_read = true;
    assert_eq!(
        tree.crud_actions(),
        vec![CrudAction::Read { scoped: false }]
    );

    tree.has_update = true;
    tree.has_delete = true;
    assert_eq!(
        tree.crud_actions(),
        vec![
            CrudAction::Read { scoped: false },
            CrudAction::Update,
            CrudAction::Delete,
        ]
    );

    // A child entity adds the scoped load beside the unscoped one.
    tree.parent_ref = Some("Worker".to_string());
    assert_eq!(
        tree.crud_actions(),
        vec![
            CrudAction::Read { scoped: false },
            CrudAction::Read { scoped: true },
            CrudAction::Update,
            CrudAction::Delete,
        ]
    );
}

/// The dispatcher emits exactly the requested methods, in the requested
/// order, and adds no spacing of its own — each method owns its leading
/// blank line.
#[test]
fn crud_operations_emit_exactly_the_requested_methods_in_order() {
    let mut tree = sort_test_tree(false);
    tree.has_update = true;
    tree.parent_ref = Some("Worker".to_string());

    let mut code = CodeWriter::new();
    RepositoryImplEmitter.emit_crud_operations(&tree, &mut code, &tree.crud_actions());
    let out = code.as_str();
    let position = |needle: &str| {
        out.find(needle)
            .unwrap_or_else(|| panic!("missing `{needle}` in:\n{out}"))
    };
    assert!(position("async fn find_by_id(") < position("async fn find_by_id_scoped("));
    assert!(position("async fn find_by_id_scoped(") < position("async fn update("));
    assert!(!out.contains("async fn create("));
    assert!(!out.contains("async fn delete("));

    let mut code = CodeWriter::new();
    RepositoryImplEmitter.emit_crud_operations(
        &tree,
        &mut code,
        &[
            CrudAction::Delete,
            CrudAction::CreateSuccessor,
            CrudAction::Read { scoped: false },
        ],
    );
    let out = code.as_str();
    let position = |needle: &str| {
        out.find(needle)
            .unwrap_or_else(|| panic!("missing `{needle}` in:\n{out}"))
    };
    assert!(
        out.starts_with('\n'),
        "delete owns its leading blank line:\n{out}"
    );
    assert!(position("async fn delete(") < position("async fn create_successor("));
    assert!(position("async fn create_successor(") < position("async fn find_by_id("));
    assert!(!out.contains("find_by_id_scoped"));
    assert!(!out.contains("async fn update("));
}

// --- the request parameter's identifier (issue #763) ---

/// `cmd` exactly when something in the body reads the request — derived
/// from the emitters' own filters, not from scanning the rendered text.
#[test]
fn the_request_identifier_follows_what_the_emitters_write() {
    assert_eq!(request_ident(true), "cmd");
    assert_eq!(request_ident(false), "_cmd");

    let mut tree = sort_test_tree(false);
    assert!(!create_reads_cmd(CrudOp::CreateActiveModel, &tree));
    assert!(!update_reads_cmd(&tree));

    // An insert column is read by both paths.
    tree.direct_columns = vec![make_column("name", "String", false, None, false, false)];
    assert!(create_reads_cmd(CrudOp::CreateActiveModel, &tree));
    assert!(update_reads_cmd(&tree));

    // Only a media child: neither path reads the request.
    tree.direct_columns = vec![];
    tree.child_tables = vec![replace_child("photo", false, true)];
    assert!(!create_reads_cmd(CrudOp::CreateActiveModel, &tree));
    assert!(!update_reads_cmd(&tree));

    // Only skipped columns, one of them a cast: the create predicate is
    // false although the tree takes the raw-SQL path for that cast.
    let mut status_range = make_column("status_range", "String", false, None, false, false);
    status_range.is_workflow_managed = true;
    status_range.pg_cast = Some("tstzrange".to_string());
    tree.child_tables = vec![];
    tree.direct_columns = vec![status_range];
    assert!(!create_reads_cmd(CrudOp::CreateRawSql, &tree));
    assert!(!update_reads_cmd(&tree));

    // A cast column the request carries: read by the raw-SQL insert and by
    // the update's range block — not by a column assignment.
    let mut validity = make_column("validity", "String", false, None, false, false);
    validity.pg_cast = Some("tstzrange".to_string());
    tree.direct_columns = vec![validity];
    assert!(create_reads_cmd(CrudOp::CreateRawSql, &tree));
    assert!(update_reads_cmd(&tree));

    // A junction alone is enough for both.
    tree.direct_columns = vec![];
    tree.junction_tables = vec![JunctionTableInfo {
        field_name: "party_ids".to_string(),
        sql_table_name: "doc_party_ids".to_string(),
        sql_schema_name: "common".to_string(),
        parent_fk_column: "doc_id".to_string(),
        child_fk_column: "party_id".to_string(),
        is_required: false,
        collection: Default::default(),
    }];
    assert!(create_reads_cmd(CrudOp::CreateActiveModel, &tree));
    assert!(update_reads_cmd(&tree));
}

// --- the value classification and the raw-SQL bind (issue #763) ---

/// One classification decides which branch wins: a structured wrapper is
/// never treated as a `Display` column, even when it carries a DTO type.
#[test]
fn dto_value_kind_is_decided_in_one_place() {
    let kind = |set: fn(&mut TreeColumn)| -> DtoValueKind {
        let mut c = make_column("x", "serde_json::Value", false, None, false, false);
        set(&mut c);
        c.dto_value_kind()
    };
    let plain = DtoValueKind::Plain;
    assert_eq!(kind(|_| {}), plain);
    assert_eq!(
        kind(|c| c.is_nullable = true),
        plain,
        "nullability is carried only by the kinds that render it"
    );
    assert_eq!(
        kind(|c| c.dto_rust_type = Some("GenderCodeList".to_string())),
        DtoValueKind::Display {
            nullable: false,
            array: false
        }
    );
    assert_eq!(
        kind(|c| {
            c.dto_rust_type = Some("TagCodeList".to_string());
            c.is_array = true;
            c.is_nullable = true;
        }),
        DtoValueKind::Display {
            nullable: true,
            array: true
        }
    );
    assert_eq!(
        kind(|c| c.is_structured_wrapper = true),
        DtoValueKind::StructuredWrapper {
            nullable: false,
            array: false
        }
    );
    assert_eq!(
        kind(|c| {
            c.is_structured_wrapper = true;
            c.dto_rust_type = Some("X".to_string());
            c.is_array = true;
        }),
        DtoValueKind::StructuredWrapper {
            nullable: false,
            array: true
        },
        "the structured wrapper wins over a differing DTO type"
    );
}

/// One bind function serves the entity INSERT and the child-row INSERTs:
/// the same column facts bind identically, apart from the accessor.
#[test]
fn raw_bind_is_the_same_mapping_for_request_and_child_columns() {
    let shapes: [(&str, bool, Option<&str>); 12] = [
        ("String", false, None),
        ("String", true, None),
        ("bool", false, None),
        ("i64", false, None),
        ("NaiveDate", true, None),
        ("Vec<String>", false, None),
        ("Vec<String>", true, None),
        ("Vec<NaiveDate>", true, None),
        ("String", false, Some("GenderCodeList")),
        ("String", true, Some("GenderCodeList")),
        ("Vec<String>", false, Some("TagCodeList")),
        ("Vec<KindCodeList>", true, Some("KindCodeList")),
    ];
    for (rust_type, nullable, dto) in shapes {
        let child = ChildColumn {
            field_name: "amount".to_string(),
            pg_column_name: "amount".to_string(),
            rust_type: rust_type.to_string(),
            is_nullable: nullable,
            dto_rust_type: dto.map(str::to_string),
            pg_cast: None,
            range_bounds: None,
        };
        let column = TreeColumn {
            dto_field_name: Some("amount".to_string()),
            is_array: rust_type.starts_with("Vec<"),
            ..make_column("amount_code", rust_type, nullable, dto, false, false)
        };

        let mut from_child = CodeWriter::new();
        emit_raw_bind(&mut from_child, &RawBind::child(&child));
        let mut from_request = CodeWriter::new();
        emit_raw_bind(&mut from_request, &RawBind::request(&column));

        let label = format!("{rust_type} nullable={nullable} dto={dto:?}");
        assert!(
            from_request.as_str().contains("cmd.amount"),
            "{label}: {}",
            from_request.as_str()
        );
        assert_eq!(
            from_child.as_str(),
            from_request
                .as_str()
                .replacen("cmd.amount", "item.amount", 1),
            "{label}"
        );
    }

    // Only a direct column can be a structured wrapper, and it has its own
    // two binds.
    let mut wrapper = make_column("address", "serde_json::Value", true, None, false, true);
    let mut code = CodeWriter::new();
    emit_raw_bind(&mut code, &RawBind::request(&wrapper));
    assert_eq!(
        code.as_str(),
        ", cmd.address.as_ref().and_then(|v| serde_json::to_value(v).ok().map(|j| sea_orm::Value::Json(Some(Box::new(j))))).unwrap_or(sea_orm::Value::Json(None))"
    );
    wrapper.is_nullable = false;
    let mut code = CodeWriter::new();
    emit_raw_bind(&mut code, &RawBind::request(&wrapper));
    assert_eq!(
        code.as_str(),
        ", sea_orm::Value::Json(Some(Box::new(serde_json::to_value(&cmd.address).unwrap_or_default())))"
    );
}

fn ranged_list_tree() -> EntityTree {
    let mut tree = sort_test_tree(false);
    tree.filter_fields = vec![
        crate::filter_fields::FilterFieldInfo {
            field_name: "due_on".into(),
            pg_column_name: "due_on".into(),
            rust_type: "Option<NaiveDate>".into(),
            is_nullable: true,
        },
        crate::filter_fields::FilterFieldInfo {
            field_name: "owner_id".into(),
            pg_column_name: "owner_id".into(),
            rust_type: "Uuid".into(),
            is_nullable: false,
        },
    ];
    tree.child_tables = vec![ChildTableInfo {
        field_name: "notes".into(),
        struct_name: "TaskNote".into(),
        sql_table_name: "task_notes".into(),
        sql_schema_name: "common".into(),
        parent_fk_column: "task_id".into(),
        is_array: true,
        columns: vec![ChildColumn {
            field_name: "body".into(),
            pg_column_name: "body".into(),
            rust_type: "String".into(),
            is_nullable: true,
            dto_rust_type: None,
            pg_cast: None,
            range_bounds: None,
        }],
        child_tables: vec![],
        is_back_ref: false,
        live_filter: None,
        is_media: false,
        collection: Default::default(),
    }];
    tree
}

fn seaorm_list(tree: &EntityTree) -> String {
    let mut code = CodeWriter::new();
    RepositoryImplEmitter.emit_list_fn(tree, false, &[], &mut code);
    code.as_str().to_string()
}

/// Issue #1001: an orderable filter binds a TYPED value for equality and
/// each range operator (`x[gte]` → `.gte(parsed)`); a uuid filter stays
/// equality-only.
#[test]
fn seaorm_list_emits_typed_range_filters() {
    let out = seaorm_list(&ranged_list_tree());
    assert!(
        out.contains("crate::entity::common_task::Column::DueOn.eq(parsed)"),
        "equality on a date binds a parsed NaiveDate:\n{out}"
    );
    for op in ["gte", "lte", "gt", "lt"] {
        assert!(
            out.contains(&format!(
                "if let Some(val) = filters.get(\"due_on[{op}]\") {{"
            )),
            "{out}"
        );
        assert!(
            out.contains(&format!("Column::DueOn.{op}(parsed)")),
            "{out}"
        );
    }
    assert!(!out.contains("owner_id["), "{out}");
}

/// Issue #1002: each top-level child read of the list is gated by the
/// sparse fieldset; a skipped collection is empty.
#[test]
fn seaorm_list_gates_child_reads_by_the_sparse_fieldset() {
    let out = seaorm_list(&ranged_list_tree());
    assert!(
        out.contains("children: Option<&std::collections::HashSet<String>>,"),
        "{out}"
    );
    assert!(
        out.contains("let notes_rows = if children.is_none_or(|c| c.contains(\"notes\")) {"),
        "{out}"
    );
    assert!(
        out.contains("} else {\n                Default::default()\n            };"),
        "{out}"
    );
    let childless = seaorm_list(&sort_test_tree(false));
    assert!(childless.contains("let _ = children;"), "{childless}");
}
