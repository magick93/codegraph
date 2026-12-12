use codegraph_naming::quote_pg_column;

use crate::code_writer::{CodeWriter, w, wln};

use super::{ChildColumn, EntityTree, TreeColumn};

/// `Display` conversion of a bound value `v` when the DTO type differs from
/// the stored type: a codelist vector maps each element, a scalar is
/// `to_string()` itself. Shared by the create's `ActiveModel` assignments
/// and the update's (issue #763).
pub(crate) const DISPLAY_ARRAY: &str = "v.into_iter().map(|x| x.to_string()).collect()";
pub(crate) const DISPLAY_SCALAR: &str = "v.to_string()";

/// Quote a SQL identifier (table or column name) if it is a PostgreSQL reserved word.
/// Returns the identifier with escaped double quotes (`\"`) so it can be safely
/// embedded inside Rust string literals written by the code emitter.
pub(crate) fn q(name: &str) -> String {
    let quoted = quote_pg_column(name);
    if quoted.starts_with('"') {
        // Escape the double quotes for embedding in Rust string literals
        format!("\\\"{}\\\"", &quoted[1..quoted.len() - 1])
    } else {
        quoted
    }
}

/// Returns the sea_orm `Value::*` expression for a typed NULL, based on the Rust type.
pub(crate) fn null_value_for_type(rust_type: &str) -> &str {
    match rust_type {
        "bool" => "sea_orm::Value::Bool(None)",
        "NaiveDate" | "chrono::NaiveDate" => "sea_orm::Value::ChronoDate(None)",
        "DateTime<Utc>" | "chrono::DateTime<chrono::Utc>" => {
            "sea_orm::Value::ChronoDateTimeUtc(None)"
        }
        "Decimal" | "rust_decimal::Decimal" => "sea_orm::Value::Decimal(None)",
        "Uuid" | "uuid::Uuid" => "sea_orm::Value::Uuid(None)",
        "i32" => "sea_orm::Value::Int(None)",
        "i64" => "sea_orm::Value::BigInt(None)",
        "f32" => "sea_orm::Value::Float(None)",
        "f64" => "sea_orm::Value::Double(None)",
        "Vec<String>" => "sea_orm::Value::Array(sea_orm::sea_query::ArrayType::String, None)",
        "serde_json::Value" | "Vec<serde_json::Value>" => "sea_orm::Value::Json(None)",
        _ => "sea_orm::Value::String(None)",
    }
}

/// Returns true if the Rust type implements Copy (no `.clone()` needed).
pub(crate) fn is_copy_type(rust_type: &str) -> bool {
    matches!(
        rust_type,
        "bool"
            | "NaiveDate"
            | "chrono::NaiveDate"
            | "DateTime<Utc>"
            | "chrono::DateTime<chrono::Utc>"
            | "Uuid"
            | "uuid::Uuid"
            | "i32"
            | "i64"
            | "f64"
            | "Decimal"
            | "rust_decimal::Decimal"
    )
}

/// Returns true if the Rust type is `Vec<String>`, requiring special array value conversion.
pub(crate) fn is_vec_string(rust_type: &str) -> bool {
    rust_type == "Vec<String>"
}

/// Returns true if the Rust type is a Vec (any element type).
pub(crate) fn is_vec_type(rust_type: &str) -> bool {
    rust_type.starts_with("Vec<")
}

/// Returns the (SeaORM ArrayType, value constructor) for a Vec element type.
pub(crate) fn vec_array_type_and_ctor(rust_type: &str) -> (&'static str, &'static str) {
    let inner = rust_type
        .strip_prefix("Vec<")
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or("String");
    match inner {
        "NaiveDate" | "chrono::NaiveDate" => (
            "sea_orm::sea_query::ArrayType::ChronoDate",
            "sea_orm::Value::ChronoDate(Some(s))",
        ),
        "DateTime<Utc>" | "chrono::DateTime<chrono::Utc>" => (
            "sea_orm::sea_query::ArrayType::ChronoDateTimeUtc",
            "sea_orm::Value::ChronoDateTimeUtc(Some(s))",
        ),
        "i32" => (
            "sea_orm::sea_query::ArrayType::Int",
            "sea_orm::Value::Int(Some(s))",
        ),
        "i64" => (
            "sea_orm::sea_query::ArrayType::BigInt",
            "sea_orm::Value::BigInt(Some(s))",
        ),
        "f64" => (
            "sea_orm::sea_query::ArrayType::Double",
            "sea_orm::Value::Double(Some(s))",
        ),
        "bool" => (
            "sea_orm::sea_query::ArrayType::Bool",
            "sea_orm::Value::Bool(Some(s))",
        ),
        "serde_json::Value" => (
            "sea_orm::sea_query::ArrayType::Json",
            "sea_orm::Value::Json(Some(Box::new(s)))",
        ),
        _ => (
            "sea_orm::sea_query::ArrayType::String",
            "sea_orm::Value::String(Some(s.to_string()))",
        ),
    }
}

/// Converts a Rust type like `Vec<String>` to turbofish form `Vec::<String>` for use in
/// expressions like `Vec::<String>::try_get_by(...)`. Types without generics are returned as-is.
pub(crate) fn turbofish(rust_type: &str) -> String {
    if let Some(idx) = rust_type.find('<') {
        format!("{}::{}", &rust_type[..idx], &rust_type[idx..])
    } else {
        rust_type.to_string()
    }
}

/// Returns an explicit typed `sea_orm::Value` constructor expression for the given Rust type
/// and value expression. This avoids ambiguous `.into()` calls, since `sea_orm::Value` has
/// `From` impls for dozens of types and Rust cannot infer which one to use.
pub(crate) fn typed_value_expr(rust_type: &str, value_expr: &str) -> String {
    match rust_type {
        "bool" => format!("sea_orm::Value::Bool(Some({}))", value_expr),
        "i32" => format!("sea_orm::Value::Int(Some({}))", value_expr),
        "i64" => format!("sea_orm::Value::BigInt(Some({}))", value_expr),
        "f32" => format!("sea_orm::Value::Float(Some({}))", value_expr),
        "f64" => format!("sea_orm::Value::Double(Some({}))", value_expr),
        "String" => format!("sea_orm::Value::String(Some({}))", value_expr),
        "NaiveDate" | "chrono::NaiveDate" => {
            format!("sea_orm::Value::ChronoDate(Some({}))", value_expr)
        }
        "DateTime<Utc>" | "chrono::DateTime<chrono::Utc>" => {
            format!("sea_orm::Value::ChronoDateTimeUtc(Some({}))", value_expr)
        }
        "Decimal" | "rust_decimal::Decimal" => {
            format!("sea_orm::Value::Decimal(Some({}))", value_expr)
        }
        "Uuid" | "uuid::Uuid" => {
            format!("sea_orm::Value::Uuid(Some({}))", value_expr)
        }
        "serde_json::Value" => {
            format!("sea_orm::Value::Json(Some(Box::new({})))", value_expr)
        }
        "Vec<serde_json::Value>" => {
            format!(
                "sea_orm::Value::Json(Some(Box::new(serde_json::Value::Array({}))))",
                value_expr
            )
        }
        _ => format!("sea_orm::Value::String(Some({}.to_string()))", value_expr),
    }
}

/// What a raw-SQL bind needs to know about a column: the facts `TreeColumn`
/// and `ChildColumn` share, plus the structured-wrapper flag only a direct
/// column carries.
pub(crate) struct RawBind<'a> {
    /// The generated expression that reads the value, e.g. `cmd.amount` or
    /// `item.note`.
    accessor: String,
    rust_type: &'a str,
    is_nullable: bool,
    has_dto_type: bool,
    is_structured_wrapper: bool,
}

impl<'a> RawBind<'a> {
    /// A direct entity column, read from the create request through its DTO
    /// field name.
    pub(crate) fn request(col: &'a TreeColumn) -> Self {
        Self {
            accessor: format!("cmd.{}", col.dto_name()),
            rust_type: &col.rust_type,
            is_nullable: col.is_nullable,
            has_dto_type: col.dto_rust_type.is_some(),
            is_structured_wrapper: col.is_structured_wrapper,
        }
    }

    /// A child-table column, read from the loop's `item`. Child columns are
    /// never structured wrappers.
    pub(crate) fn child(col: &'a ChildColumn) -> Self {
        Self {
            accessor: format!("item.{}", col.field_name),
            rust_type: &col.rust_type,
            is_nullable: col.is_nullable,
            has_dto_type: col.dto_rust_type.is_some(),
            is_structured_wrapper: false,
        }
    }
}

/// Emit one child-row column bind (a child INSERT, on create and on the
/// update's replace): a composite range with resolved bounds binds the codec
/// literal built from the row DTO's modeled start/end fields (issue #1053);
/// every other column goes through [`emit_raw_bind`].
pub(crate) fn emit_child_raw_bind(code: &mut CodeWriter, col: &ChildColumn) {
    if let Some(bounds) = &col.range_bounds {
        w!(
            code,
            ", sea_orm::Value::String(Some({}))",
            crate::composite_range::write_expr(bounds, "item")
        );
    } else {
        emit_raw_bind(code, &RawBind::child(col));
    }
}

/// Emit one bind for a raw-SQL parameter list — the `, <expr>` that follows
/// the previous bind. THE one home of the DTO → `sea_orm::Value` mapping for
/// bound parameters (issue #763): the entity INSERT and every child-row
/// INSERT, on create and on update, bind through it.
pub(crate) fn emit_raw_bind(code: &mut CodeWriter, col: &RawBind<'_>) {
    let accessor = col.accessor.as_str();
    if col.is_structured_wrapper {
        // StructuredWrapper (scalar or array): serialize to JSONB Value.
        if col.is_nullable {
            w!(
                code,
                ", {accessor}.as_ref().and_then(|v| serde_json::to_value(v).ok().map(|j| sea_orm::Value::Json(Some(Box::new(j))))).unwrap_or(sea_orm::Value::Json(None))"
            );
        } else {
            w!(
                code,
                ", sea_orm::Value::Json(Some(Box::new(serde_json::to_value(&{accessor}).unwrap_or_default())))"
            );
        }
        return;
    }

    let clone_suffix = if is_copy_type(col.rust_type) {
        ""
    } else {
        ".clone()"
    };
    let has_enum = col.has_dto_type;

    if col.is_nullable {
        if is_vec_string(col.rust_type) || (is_vec_type(col.rust_type) && has_enum) {
            // Vec<String> or Vec<CodelistType> — store as TEXT[] with element-level conversion
            let map_fn = if is_vec_string(col.rust_type) {
                "s"
            } else {
                "s.to_string()"
            };
            w!(
                code,
                ", {accessor}.clone().map(|v| sea_orm::Value::Array(sea_orm::sea_query::ArrayType::String, Some(Box::new(v.into_iter().map(|s| sea_orm::Value::String(Some({map_fn}))).collect())))).unwrap_or({null})",
                null = null_value_for_type("Vec<String>"),
            );
        } else if is_vec_type(col.rust_type) {
            // Vec<NaiveDate> or other non-string Vec — use typed array
            let (array_type, value_ctor) = vec_array_type_and_ctor(col.rust_type);
            w!(
                code,
                ", {accessor}.clone().map(|v| sea_orm::Value::Array({array_type}, Some(Box::new(v.into_iter().map(|s| {value_ctor}).collect())))).unwrap_or(sea_orm::Value::Array({array_type}, None))"
            );
        } else if has_enum {
            w!(
                code,
                ", {accessor}.as_ref().map(|v| sea_orm::Value::String(Some(v.to_string()))).unwrap_or({null})",
                null = null_value_for_type(col.rust_type),
            );
        } else {
            let typed_value = typed_value_expr(col.rust_type, "v");
            w!(
                code,
                ", {accessor}{clone_suffix}.map(|v| {typed_value}).unwrap_or({null})",
                null = null_value_for_type(col.rust_type),
            );
        }
    } else if is_vec_string(col.rust_type) || (is_vec_type(col.rust_type) && has_enum) {
        let map_fn = if is_vec_string(col.rust_type) {
            "s"
        } else {
            "s.to_string()"
        };
        w!(
            code,
            ", sea_orm::Value::Array(sea_orm::sea_query::ArrayType::String, Some(Box::new({accessor}.clone().into_iter().map(|s| sea_orm::Value::String(Some({map_fn}))).collect())))"
        );
    } else if is_vec_type(col.rust_type) {
        let (array_type, value_ctor) = vec_array_type_and_ctor(col.rust_type);
        w!(
            code,
            ", sea_orm::Value::Array({array_type}, Some(Box::new({accessor}.clone().into_iter().map(|s| {value_ctor}).collect())))"
        );
    } else if has_enum {
        w!(
            code,
            ", sea_orm::Value::String(Some({accessor}.to_string()))"
        );
    } else {
        let typed_value = typed_value_expr(col.rust_type, &format!("{accessor}{clone_suffix}"));
        w!(code, ", {typed_value}");
    }
}

/// The `tracing::instrument` attribute every CRUD repository method carries.
/// `skip` names the connection parameter the generated method takes — `tx`
/// for the writes, `db` for the reads — which is never instrumented.
pub(crate) fn emit_instrument(
    code: &mut CodeWriter,
    tree: &EntityTree,
    operation: &str,
    skip: &str,
) {
    wln!(
        code,
        "    #[tracing::instrument(skip(self, {skip}), fields(db.operation = \"{operation}\", db.table = \"{}.{}\"))]",
        tree.schema_name,
        tree.table_name
    );
}
