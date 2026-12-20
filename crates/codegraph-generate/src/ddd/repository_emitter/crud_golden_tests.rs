//! Characterization goldens for the SeaORM CRUD emitter (`crud.rs`).
//!
//! Issue #763 restructures `crud.rs` for shape, not behaviour: the
//! generated output must stay byte-identical. The repo's byte-identity
//! canaries cannot prove that for most of this file. The committed
//! review fixture reaches no raw-SQL insert, no `find_by_id_scoped`, no
//! `create_successor`, no junction replace, no range `UPDATE`, no array
//! structured wrapper, no enum array and no geometry cast. Five of those
//! — the raw-SQL insert, the junction replace, the range `UPDATE`, the
//! enum array and the geometry cast — were pinned by nothing but their
//! own source text; the other three had one narrow pin each (a
//! single-entity snapshot or a `contains` check).
//!
//! These goldens close the gap. Every case below is a synthetic
//! [`EntityTree`] chosen to reach a specific emitter branch; each one runs
//! the whole CRUD battery, and the EXACT rendered bytes are pinned, per
//! emitter function, in the sibling `goldens/` directory.
//!
//! The goldens were blessed from the pre-refactor emitter (the commit that
//! added this module touches no emitter), so they are by construction the
//! record of the behaviour #763 must preserve. Re-bless ONLY for a
//! deliberate, reviewed output change, with an enumerated diff:
//!
//! ```text
//! CRUD_GOLDEN_BLESS=1 cargo test -p codegraph-generate --lib -- crud_golden
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::code_writer::CodeWriter;

use super::{
    ChildColumn, ChildTableInfo, EntityTree, JunctionTableInfo, RepositoryImplEmitter, TreeColumn,
};

/// The emitter functions the battery runs, in the order a repository
/// impl declares them. `find_by_id_scoped` renders only for a child
/// entity — one carrying a `parent_ref`.
const FNS: [&str; 6] = [
    "create",
    "create_successor",
    "find_by_id",
    "find_by_id_scoped",
    "update",
    "delete",
];

const BLESS_ENV: &str = "CRUD_GOLDEN_BLESS";

/// Opens every case's section inside a golden file.
const CASE_MARKER: &str = "// ===== case: ";

// === The pins ===

#[test]
fn create_output_is_pinned() {
    check("create");
}

#[test]
fn create_successor_output_is_pinned() {
    check("create_successor");
}

#[test]
fn find_by_id_output_is_pinned() {
    check("find_by_id");
}

#[test]
fn find_by_id_scoped_output_is_pinned() {
    check("find_by_id_scoped");
}

#[test]
fn update_output_is_pinned() {
    check("update");
}

#[test]
fn delete_output_is_pinned() {
    check("delete");
}

/// The matrix only protects a branch it reaches. These are the branches
/// the committed fixtures do NOT reach — each one names a fragment only
/// its own emitter site writes, so a deleted or hollowed-out case fails
/// here instead of silently shrinking what the goldens see.
#[test]
fn the_matrix_reaches_the_branches_it_exists_for() {
    const MUST_REACH: &[(&str, &str)] = &[
        ("create", "_cmd: CreateFlatRequest,"),
        ("create", "cmd: CreateScalarTypesRequest,"),
        ("create", "model.insert(tx).await?;"),
        ("create", "via raw SQL (range columns need explicit casts)"),
        ("create", "ST_GeomFromGeoJSON($"),
        ("create", "::tstzrange"),
        ("create", "Set(cmd.gender.to_string()),"),
        ("create", "Set(cmd.currency.map(|v| v.to_string())),"),
        (
            "create",
            "Set(cmd.tag_codes.into_iter().map(|v| v.to_string()).collect()),",
        ),
        (
            "create",
            "Set(cmd.maybe_tag_codes.map(|v| v.into_iter().map(|x| x.to_string()).collect())),",
        ),
        (
            "create",
            "Set(cmd.maybe_address.as_ref().and_then(|v| serde_json::to_value(v).ok())),",
        ),
        (
            "create",
            "Set(cmd.maybe_contacts.map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null))),",
        ),
        (
            "create",
            "Set(serde_json::to_value(cmd.contacts).unwrap_or(serde_json::Value::Null)),",
        ),
        (
            "create",
            "sea_orm::Value::Json(Some(Box::new(serde_json::to_value(&cmd.address).unwrap_or_default())))",
        ),
        (
            "create",
            "sea_orm::Value::Array(sea_orm::sea_query::ArrayType::ChronoDate, Some(",
        ),
        (
            "create",
            "sea_orm::Value::Array(sea_orm::sea_query::ArrayType::BigInt, Some(",
        ),
        (
            "create",
            "cmd.kinds.clone().into_iter().map(|s| sea_orm::Value::String(Some(s.to_string())))",
        ),
        ("create", "// Insert child rows: common.doc_lines"),
        ("create", "// Insert optional child row: common.doc_profile"),
        ("create", "// Insert junction rows: common.doc_party_ids"),
        ("create", "for item in &cmd.settlor_ids {"),
        ("create", "if let Some(ref ids) = cmd.beneficiary_ids {"),
        ("create_successor", "async fn create_successor("),
        (
            "create_successor",
            "predecessor_id: Set(Some(predecessor_id)),",
        ),
        ("create_successor", ", predecessor_id.into()"),
        ("create", ", parent_id.into()"),
        ("create", "worker_type: Set(Some(parent_id)),"),
        ("find_by_id", "include_deleted: bool,"),
        ("find_by_id", "query = query.filter("),
        ("find_by_id_scoped", "async fn find_by_id_scoped("),
        ("find_by_id_scoped", "case: parent_ref_snapshot"),
        (
            "find_by_id_scoped",
            ".filter(crate::entity::common_parent_ref::Column::Id.eq(id))",
        ),
        (
            "update",
            "let model = crate::entity::common_flat::ActiveModel {",
        ),
        (
            "update",
            "let mut model = crate::entity::common_scalar_types::ActiveModel {",
        ),
        ("update", "_cmd: UpdateFlatRequest,"),
        ("update", "// Replace junction rows: common.doc_party_ids"),
        (
            "update",
            "Range columns need explicit casts — build a single UPDATE",
        ),
        (
            "update",
            "set_clauses.push(format!(\"zone = ST_GeomFromGeoJSON(${})\", values.len() + 1));",
        ),
        (
            "update",
            "Serialize single-valued child replaces on the parent row (issue #852).",
        ),
        ("update", "// Replace child rows: common.doc_lines"),
        (
            "update",
            "// Replace optional child row: common.doc_profile",
        ),
        (
            "update",
            "if let Some(v) = cmd.maybe_address { model.maybe_address = Set(serde_json::to_value(v).ok()); }",
        ),
        (
            "update",
            "if let Some(v) = cmd.tag_codes { model.tag_codes = Set(v.into_iter().map(|x| x.to_string()).collect()); }",
        ),
        (
            "update",
            "if let Some(v) = cmd.maybe_name { model.maybe_name = Set(Some(v)); }",
        ),
        (
            "delete",
            "active.deleted_at = sea_orm::ActiveValue::Set(Some(chrono::Utc::now().into()));",
        ),
        ("delete", "// CASCADE handles child cleanup for common.flat"),
    ];

    let rendered = render();
    for (f, fragment) in MUST_REACH {
        assert!(
            rendered[f].contains(fragment),
            "no case reaches `{fragment}` in the `{f}` output — the goldens \
             would not see a change there"
        );
    }
}

/// The parameter is named `cmd` exactly when the body reads it, over the
/// whole matrix. The pre-#763 emitter decided this by scanning the text;
/// the rule is now derived from the emitters' own filters, and this is the
/// observable contract either implementation has to meet.
#[test]
fn the_request_parameter_is_underscored_exactly_when_nothing_reads_it() {
    for (name, tree) in cases() {
        let create = render_one(&tree, |e, t, c| e.emit_create_fn(t, c));
        let update = render_one(&tree, |e, t, c| e.emit_update_fn(t, c));
        for (method, out) in [("create", &create), ("update", &update)] {
            let underscored = out.contains("_cmd: ");
            let reads = out.contains("cmd.");
            assert_ne!(
                underscored,
                reads,
                "case `{name}`, `{method}`: the parameter is {} but the body {} the request:\n{out}",
                if underscored { "`_cmd`" } else { "`cmd`" },
                if reads { "reads" } else { "does not read" },
            );
        }
    }
}

// === Harness ===

/// Runs the battery over every case. Returns, per emitter function, the
/// concatenated sections (one per case).
fn render() -> BTreeMap<&'static str, String> {
    let mut out: BTreeMap<&'static str, String> = FNS.iter().map(|f| (*f, String::new())).collect();
    for (name, tree) in cases() {
        let mut section = |f: &str, body: String| {
            let buffer = out.get_mut(f).expect("a known emitter function");
            buffer.push_str(CASE_MARKER);
            buffer.push_str(name);
            buffer.push_str(" =====\n");
            buffer.push_str(&body);
        };
        section(
            "create",
            render_one(&tree, |e, t, c| e.emit_create_fn(t, c)),
        );
        section(
            "create_successor",
            render_one(&tree, |e, t, c| e.emit_create_successor_fn(t, c)),
        );
        section(
            "find_by_id",
            render_one(&tree, |e, t, c| e.emit_find_by_id_fn(t, false, c)),
        );
        if tree.parent_ref.is_some() {
            section(
                "find_by_id_scoped",
                render_one(&tree, |e, t, c| e.emit_find_by_id_fn(t, true, c)),
            );
        }
        section(
            "update",
            render_one(&tree, |e, t, c| e.emit_update_fn(t, c)),
        );
        section(
            "delete",
            render_one(&tree, |e, t, c| e.emit_delete_fn(t, c)),
        );
    }
    out
}

fn render_one(
    tree: &EntityTree,
    emit: impl FnOnce(&RepositoryImplEmitter, &EntityTree, &mut CodeWriter),
) -> String {
    let mut code = CodeWriter::new();
    emit(&RepositoryImplEmitter, tree, &mut code);
    code.into_string()
}

fn golden_dir() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/ddd/repository_emitter/goldens"
    ))
}

fn check(f: &str) {
    let rendered = render();
    let actual = &rendered[f];
    let path = golden_dir().join(format!("{f}.txt"));

    if std::env::var_os(BLESS_ENV).is_some() {
        std::fs::create_dir_all(golden_dir()).expect("create the goldens directory");
        std::fs::write(&path, actual).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        eprintln!(
            "blessed {} ({} bytes, {} cases)",
            path.display(),
            actual.len(),
            actual.matches(CASE_MARKER).count()
        );
    }

    // A missing golden is a failure, never a silent pass.
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "cannot read the `{f}` golden ({}): {e} — bless it from a known-good \
             emitter with `{BLESS_ENV}=1`",
            path.display()
        )
    });

    assert!(
        expected == *actual,
        "the `{f}` output moved:\n{}",
        first_difference(&expected, actual)
    );
}

/// Locates the first differing line and names the case it belongs to, so
/// a failure reads as "this case, this line" rather than a wall of text.
fn first_difference(expected: &str, actual: &str) -> String {
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    let shared = expected_lines.len().min(actual_lines.len());
    let index = (0..shared).find(|&i| expected_lines[i] != actual_lines[i]);

    let case_of = |upto: usize| -> String {
        expected_lines[..upto]
            .iter()
            .rev()
            .find_map(|line| line.strip_prefix(CASE_MARKER))
            .unwrap_or("<before the first case>")
            .trim_end_matches(" =====")
            .to_string()
    };

    match index {
        Some(i) => format!(
            "case `{}`, golden line {}:\n  expected: {}\n  actual:   {}",
            case_of(i),
            i + 1,
            expected_lines[i],
            actual_lines[i]
        ),
        None if expected_lines.len() != actual_lines.len() => format!(
            "the outputs share their first {shared} lines; the {} is longer (expected {} lines, actual {})",
            if expected_lines.len() > actual_lines.len() {
                "golden"
            } else {
                "rendered output"
            },
            expected_lines.len(),
            actual_lines.len()
        ),
        None => String::from("the outputs differ only in line endings"),
    }
}

// === Tree builders ===

fn tree(entity: &str, table: &str) -> EntityTree {
    EntityTree {
        entity_name: entity.to_string(),
        module_name: table.to_string(),
        schema_name: "common".to_string(),
        table_name: table.to_string(),
        entity_module: format!("common_{table}"),
        namespace: None,
        direct_columns: Vec::new(),
        child_tables: Vec::new(),
        junction_tables: Vec::new(),
        has_create: true,
        has_read: true,
        has_update: true,
        has_delete: true,
        has_list: false,
        has_workflow: false,
        has_fts: false,
        has_embeddings: false,
        fts_language: "english".to_string(),
        is_auditable: false,
        soft_delete_override: None,
        deleted_visible_by_default: false,
        lifecycle_ops: Default::default(),
        contained_adds: Vec::new(),
        propagation: Default::default(),
        clearable_fields: Default::default(),
        optimistic_lock: false,
        pipelined_reads: false,
        append_only: false,
        filter_fields: Vec::new(),
        nested_filter_fields: Vec::new(),
        parent_ref: None,
        hierarchy_field: None,
        tree_include: Vec::new(),
        design_finders: Vec::new(),
    }
}

fn col(field: &str, rust_type: &str) -> TreeColumn {
    TreeColumn {
        field_name: field.to_string(),
        pg_column_name: field.to_string(),
        dto_field_name: None,
        rust_type: rust_type.to_string(),
        is_nullable: false,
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
    }
}

fn nullable(mut c: TreeColumn) -> TreeColumn {
    c.is_nullable = true;
    c
}

fn array(mut c: TreeColumn) -> TreeColumn {
    c.is_array = true;
    c
}

fn dto_type(mut c: TreeColumn, t: &str) -> TreeColumn {
    c.dto_rust_type = Some(t.to_string());
    c
}

fn dto_name(mut c: TreeColumn, name: &str) -> TreeColumn {
    c.dto_field_name = Some(name.to_string());
    c
}

fn structured(mut c: TreeColumn) -> TreeColumn {
    c.is_structured_wrapper = true;
    c
}

fn cast(mut c: TreeColumn, t: &str) -> TreeColumn {
    c.pg_cast = Some(t.to_string());
    c
}

fn workflow(mut c: TreeColumn) -> TreeColumn {
    c.is_workflow_managed = true;
    c
}

fn media(mut c: TreeColumn) -> TreeColumn {
    c.is_media = true;
    c
}

fn composite(mut c: TreeColumn) -> TreeColumn {
    c.is_composite_range = true;
    c
}

fn child_col(field: &str, rust_type: &str) -> ChildColumn {
    ChildColumn {
        field_name: field.to_string(),
        pg_column_name: field.to_string(),
        rust_type: rust_type.to_string(),
        is_nullable: false,
        dto_rust_type: None,
        pg_cast: None,
        range_bounds: None,
    }
}

fn nullable_child(mut c: ChildColumn) -> ChildColumn {
    c.is_nullable = true;
    c
}

fn dto_child(mut c: ChildColumn, t: &str) -> ChildColumn {
    c.dto_rust_type = Some(t.to_string());
    c
}

fn cast_child(mut c: ChildColumn, t: &str) -> ChildColumn {
    c.pg_cast = Some(t.to_string());
    c
}

fn child(field: &str, is_array: bool, columns: Vec<ChildColumn>) -> ChildTableInfo {
    ChildTableInfo {
        field_name: field.to_string(),
        struct_name: format!("Doc_{field}"),
        sql_table_name: format!("doc_{field}"),
        sql_schema_name: "common".to_string(),
        parent_fk_column: "doc_id".to_string(),
        is_array,
        columns,
        child_tables: Vec::new(),
        is_back_ref: false,
        live_filter: None,
        is_media: false,
        collection: Default::default(),
    }
}

fn with_children(mut c: ChildTableInfo, children: Vec<ChildTableInfo>) -> ChildTableInfo {
    c.child_tables = children;
    c
}

fn media_child(mut c: ChildTableInfo) -> ChildTableInfo {
    c.is_media = true;
    c
}

fn back_ref(mut c: ChildTableInfo) -> ChildTableInfo {
    c.is_back_ref = true;
    c
}

fn junction(field: &str, required: bool) -> JunctionTableInfo {
    JunctionTableInfo {
        field_name: field.to_string(),
        sql_table_name: format!("doc_{field}"),
        sql_schema_name: "common".to_string(),
        parent_fk_column: "doc_id".to_string(),
        child_fk_column: "party_id".to_string(),
        is_required: required,
        collection: Default::default(),
    }
}

/// Every scalar spelling the value helpers know, required and nullable.
fn scalar_columns() -> Vec<TreeColumn> {
    vec![
        col("flag", "bool"),
        nullable(col("maybe_flag", "bool")),
        col("small", "i32"),
        col("big", "i64"),
        col("ratio", "f32"),
        nullable(col("maybe_ratio", "f32")),
        col("amount", "f64"),
        col("name", "String"),
        nullable(col("maybe_name", "String")),
        col("day_a", "NaiveDate"),
        col("day_b", "chrono::NaiveDate"),
        col("at_a", "DateTime<Utc>"),
        col("at_b", "chrono::DateTime<chrono::Utc>"),
        col("money_a", "Decimal"),
        col("money_b", "rust_decimal::Decimal"),
        col("uid_a", "Uuid"),
        col("uid_b", "uuid::Uuid"),
        col("json", "serde_json::Value"),
        nullable(col("maybe_json", "serde_json::Value")),
        col("json_list", "Vec<serde_json::Value>"),
    ]
}

/// Every `Vec<…>` element type the array helpers know.
fn vec_columns() -> Vec<TreeColumn> {
    vec![
        array(col("tags", "Vec<String>")),
        array(nullable(col("maybe_tags", "Vec<String>"))),
        array(col("days", "Vec<NaiveDate>")),
        array(nullable(col("maybe_days", "Vec<chrono::NaiveDate>"))),
        array(col("ats", "Vec<DateTime<Utc>>")),
        array(nullable(col(
            "maybe_ats",
            "Vec<chrono::DateTime<chrono::Utc>>",
        ))),
        array(col("smalls", "Vec<i32>")),
        array(col("bigs", "Vec<i64>")),
        array(col("ratios", "Vec<f64>")),
        array(col("flags", "Vec<bool>")),
        array(nullable(col("maybe_flags", "Vec<bool>"))),
        array(col("jsons", "Vec<serde_json::Value>")),
        array(nullable(col("uids", "Vec<Uuid>"))),
        array(nullable(col("ratios32", "Vec<f32>"))),
    ]
}

/// Codelist columns — the DTO type differs from the stored `String`.
fn display_columns() -> Vec<TreeColumn> {
    vec![
        dto_name(
            dto_type(col("gender_code", "String"), "GenderCodeList"),
            "gender",
        ),
        dto_name(
            dto_type(nullable(col("currency_code", "String")), "CurrencyCodeList"),
            "currency",
        ),
        dto_type(array(col("tag_codes", "Vec<String>")), "TagCodeList"),
        dto_type(
            array(nullable(col("maybe_tag_codes", "Vec<String>"))),
            "MaybeTagCodeList",
        ),
    ]
}

/// JSONB-backed structured wrappers, scalar and array, required and nullable.
fn structured_columns() -> Vec<TreeColumn> {
    vec![
        structured(col("address", "serde_json::Value")),
        structured(nullable(col("maybe_address", "serde_json::Value"))),
        structured(array(col("contacts", "Vec<serde_json::Value>"))),
        structured(array(nullable(col(
            "maybe_contacts",
            "Vec<serde_json::Value>",
        )))),
    ]
}

/// Columns no write path takes — including cast columns that are skipped,
/// which the create dispatch counts and the INSERT then drops.
fn skipped_columns() -> Vec<TreeColumn> {
    vec![
        workflow(col("status", "String")),
        media(col("photo_url", "String")),
        composite(col("span", "String")),
        cast(composite(col("collapsed", "String")), "tstzrange"),
        cast(workflow(col("status_range", "String")), "tstzrange"),
        cast(media(col("photo_range", "String")), "tstzrange"),
    ]
}

/// Cast columns across the types the range `UPDATE` block's value helper
/// knows, plus the geometry cast that takes the `ST_GeomFromGeoJSON` form.
fn range_columns() -> Vec<TreeColumn> {
    vec![
        cast(col("validity", "String"), "tstzrange"),
        cast(nullable(col("maybe_validity", "String")), "tstzrange"),
        cast(col("zone", "String"), "geometry"),
        cast(col("span_json", "serde_json::Value"), "daterange"),
        cast(col("count_range", "i32"), "int4range"),
        cast(col("big_range", "i64"), "int8range"),
        cast(col("ratio_range", "f64"), "numrange"),
        cast(col("day_range", "NaiveDate"), "daterange"),
        cast(col("at_range", "DateTime<Utc>"), "tstzrange"),
        cast(nullable(col("flag_range", "bool")), "daterange"),
        cast(col("uid_range", "Uuid"), "daterange"),
        cast(col("money_range", "Decimal"), "numrange"),
        cast(
            nullable(col("money_range_b", "rust_decimal::Decimal")),
            "numrange",
        ),
        cast(
            nullable(col("day_range_b", "chrono::NaiveDate")),
            "daterange",
        ),
        cast(
            col("at_range_b", "chrono::DateTime<chrono::Utc>"),
            "tstzrange",
        ),
        cast(col("small_range", "f32"), "numrange"),
    ]
}

fn value_columns() -> Vec<TreeColumn> {
    // `TreeColumn` is not `Clone`, so the groups are moved in one by one.
    let mut columns = scalar_columns();
    columns.extend(vec_columns());
    columns.extend(display_columns());
    columns.extend(structured_columns());
    columns
}

/// Every column shape a child table can carry.
fn child_columns() -> Vec<ChildColumn> {
    vec![
        child_col("note", "String"),
        nullable_child(child_col("maybe_note", "String")),
        child_col("flag", "bool"),
        child_col("small", "i32"),
        child_col("big", "i64"),
        child_col("ratio", "f32"),
        child_col("amount", "f64"),
        child_col("day", "NaiveDate"),
        child_col("at", "DateTime<Utc>"),
        child_col("money", "Decimal"),
        child_col("uid", "Uuid"),
        child_col("json", "serde_json::Value"),
        dto_child(child_col("code", "String"), "NoteCodeList"),
        dto_child(
            nullable_child(child_col("maybe_code", "String")),
            "NoteCodeList",
        ),
        cast_child(child_col("span", "String"), "tstzrange"),
        cast_child(child_col("zone", "String"), "geometry"),
        child_col("tags", "Vec<String>"),
        nullable_child(child_col("maybe_tags", "Vec<String>")),
        child_col("days", "Vec<NaiveDate>"),
        child_col("big_list", "Vec<i64>"),
        child_col("jsons", "Vec<serde_json::Value>"),
        dto_child(child_col("codes", "Vec<String>"), "TagCodeList"),
        dto_child(
            nullable_child(child_col("maybe_codes", "Vec<String>")),
            "TagCodeList",
        ),
    ]
}

/// The matrix. One entry per shape; the name is the golden's case marker.
fn cases() -> Vec<(&'static str, EntityTree)> {
    // No columns at all: the request parameter is never read (`_cmd`), the
    // update model needs no `mut`, and delete cascades.
    let flat = tree("Flat", "flat");

    let mut flat_audit = tree("FlatAudit", "flat_audit");
    flat_audit.is_auditable = true;

    // Auditable AND append-only: `include_deleted` is still a parameter,
    // but the soft-delete filter block does not render.
    let mut flat_snapshot = tree("FlatSnapshot", "flat_snapshot");
    flat_snapshot.is_auditable = true;
    flat_snapshot.append_only = true;

    let mut scalar_types = tree("ScalarTypes", "scalar_types");
    scalar_types.direct_columns = scalar_columns();

    let mut vec_types = tree("VecTypes", "vec_types");
    vec_types.direct_columns = vec_columns();

    let mut codelist = tree("Codelist", "codelist");
    codelist.direct_columns = display_columns();

    let mut structured = tree("Structured", "structured");
    structured.direct_columns = structured_columns();

    // Only skipped columns, so nothing reads the request on any path.
    let mut skipped = tree("Skipped", "skipped");
    skipped.has_workflow = true;
    skipped.direct_columns = skipped_columns();

    // A child entity: `parent_id` is a parameter and the parent FK column
    // is never taken from the request.
    let mut parent_ref = tree("ParentRef", "parent_ref");
    parent_ref.is_auditable = true;
    parent_ref.parent_ref = Some("WorkerType".to_string());
    parent_ref.direct_columns = vec![col("worker_type_id", "Uuid"), col("name", "String")];

    let mut parent_ref_flat = tree("ParentRefFlat", "parent_ref_flat");
    parent_ref_flat.parent_ref = Some("JobPostingType".to_string());

    // The other two parent-FK recognition rules: the column's field name
    // and its PostgreSQL name each match the parent reference directly.
    let mut parent_ref_named = TreeColumn {
        field_name: "Worker".to_string(),
        ..col("worker", "Uuid")
    };
    parent_ref_named.pg_column_name = "owner".to_string();
    let mut parent_ref_names = tree("ParentRefNames", "parent_ref_names");
    parent_ref_names.parent_ref = Some("worker".to_string());
    parent_ref_names.direct_columns = vec![
        parent_ref_named,
        TreeColumn {
            pg_column_name: "Worker".to_string(),
            ..col("parent", "Uuid")
        },
        col("title", "String"),
    ];

    // A child entity that is auditable AND append-only: the scoped read
    // takes `include_deleted` but never renders the filter block.
    let mut parent_ref_snapshot = tree("ParentRefSnapshot", "parent_ref_snapshot");
    parent_ref_snapshot.is_auditable = true;
    parent_ref_snapshot.append_only = true;
    parent_ref_snapshot.parent_ref = Some("PayRunType".to_string());
    parent_ref_snapshot.direct_columns =
        vec![col("pay_run_type_id", "Uuid"), col("label", "String")];

    // A codelist array whose ENTITY type is the enum vector (not
    // `Vec<String>`): the only shape that takes the array bind's
    // element-level `to_string` arm. The cast column forces the raw-SQL
    // insert, where that arm lives.
    let mut codelist_vec_typed = tree("CodelistVecTyped", "codelist_vec_typed");
    codelist_vec_typed.direct_columns = vec![
        cast(col("validity", "String"), "tstzrange"),
        dto_type(array(col("kinds", "Vec<KindCodeList>")), "KindCodeList"),
        dto_type(
            array(nullable(col("maybe_kinds", "Vec<KindCodeList>"))),
            "KindCodeList",
        ),
    ];

    // Range and geometry columns force the raw-SQL insert; every other
    // column shape rides along so the bind expressions are all reached.
    let mut raw_sql = tree("RawSql", "raw_sql");
    let mut raw_sql_columns = range_columns();
    raw_sql_columns.extend(value_columns());
    raw_sql_columns.extend(skipped_columns());
    raw_sql.direct_columns = raw_sql_columns;

    let mut child_array = tree("ChildArray", "child_array");
    child_array.direct_columns = vec![col("title", "String")];
    child_array.child_tables = vec![child("lines", true, child_columns())];

    let mut child_optional = tree("ChildOptional", "child_optional");
    child_optional.child_tables = vec![child("profile", false, child_columns())];

    // Three levels: array → array → optional, and optional → array.
    let mut child_nested = tree("ChildNested", "child_nested");
    child_nested.child_tables = vec![
        with_children(
            child("lines", true, vec![child_col("note", "String")]),
            vec![
                with_children(
                    child("stamps", true, vec![child_col("stamp", "String")]),
                    vec![child("seal", false, vec![child_col("wax", "String")])],
                ),
                child("flags", true, vec![child_col("flag", "bool")]),
            ],
        ),
        with_children(
            child("profile", false, vec![child_col("bio", "String")]),
            vec![child("tags", true, vec![child_col("tag", "String")])],
        ),
    ];

    // A media reference is upload-handler-owned and a content-free child is
    // never written; a shell with nested children IS written (bare id/FK).
    let mut child_skipped = tree("ChildSkipped", "child_skipped");
    child_skipped.child_tables = vec![
        media_child(child("photo", false, vec![child_col("url", "String")])),
        child("empty", true, Vec::new()),
        with_children(
            child("shell", true, Vec::new()),
            vec![child("inner", false, vec![child_col("note", "String")])],
        ),
    ];

    let mut child_back_ref = tree("ChildBackRef", "child_back_ref");
    child_back_ref.child_tables = vec![back_ref(child("legal", true, child_columns()))];

    let mut junctions = tree("Junctions", "junctions");
    junctions.direct_columns = vec![col("title", "String")];
    junctions.junction_tables = vec![
        junction("settlor_ids", true),
        junction("beneficiary_ids", false),
    ];

    // Everything at once, in the order a real entity might carry it: the
    // block order of the update body (junction → range → lock → children)
    // is only observable when all four are present.
    let mut everything = tree("Everything", "everything");
    everything.is_auditable = true;
    everything.has_workflow = true;
    everything.parent_ref = Some("Owner".to_string());
    let mut all_columns = vec![col("owner_id", "Uuid"), col("name", "String")];
    all_columns.extend(skipped_columns());
    all_columns.extend(range_columns());
    all_columns.extend(value_columns());
    everything.direct_columns = all_columns;
    everything.child_tables = vec![
        with_children(
            child("lines", true, child_columns()),
            vec![child("stamps", true, vec![child_col("stamp", "String")])],
        ),
        child("profile", false, vec![child_col("bio", "String")]),
        media_child(child("photo", false, vec![child_col("url", "String")])),
    ];
    everything.junction_tables = vec![junction("party_ids", true)];

    // Rust-keyword columns: the entity field carries `r#`, the DTO name
    // and the SQL column do not.
    let mut keyword = tree("KeywordField", "keyword_field");
    keyword.direct_columns = vec![
        TreeColumn {
            field_name: "r#type".to_string(),
            dto_field_name: Some("type".to_string()),
            ..col("type", "String")
        },
        TreeColumn {
            field_name: "r#type".to_string(),
            dto_field_name: Some("kind".to_string()),
            ..dto_type(col("kind", "String"), "KindCodeList")
        },
    ];
    keyword.child_tables = vec![child("lines", true, vec![child_col("type", "String")])];

    vec![
        ("flat", flat),
        ("flat_audit", flat_audit),
        ("flat_snapshot", flat_snapshot),
        ("scalar_types", scalar_types),
        ("vec_types", vec_types),
        ("codelist", codelist),
        ("structured", structured),
        ("skipped", skipped),
        ("parent_ref", parent_ref),
        ("parent_ref_flat", parent_ref_flat),
        ("parent_ref_names", parent_ref_names),
        ("parent_ref_snapshot", parent_ref_snapshot),
        ("codelist_vec_typed", codelist_vec_typed),
        ("raw_sql", raw_sql),
        ("child_array", child_array),
        ("child_optional", child_optional),
        ("child_nested", child_nested),
        ("child_skipped", child_skipped),
        ("child_back_ref", child_back_ref),
        ("junctions", junctions),
        ("everything", everything),
        ("keyword_field", keyword),
    ]
}
