//! Checked SQL repository queries (pherolang#505, DD10).
//!
//! A `.ddd` repository operation may name a PostgreSQL file instead of a DD9
//! `query` block:
//!
//! ```text
//! dto EmploymentHistory[] historyFor(WorkerId workerId, Date periodStart, Date periodEnd)
//!     sql "queries/history.sql"
//!     capability ReadEmployment;
//! ```
//!
//! Checking is split by what each side knows:
//!
//! * **pherolang** checks what needs no physical schema: one read-only
//!   statement, `:name` placeholders against the declared parameters, an
//!   explicit projection, and output columns against the returned DTO's
//!   members. The artifact carries the verbatim text
//!   (`phero_ir::ddd::SqlQuerySpec`).
//! * **codegraph** owns the physical schema, so it checks table and column
//!   names, expression types, and nullability here ([`check_against_schema`],
//!   over [`physical_schema`]), before any tree is written
//!   ([`sql_refusals`]).
//! * **cornucopia's `gen_live`** prepares the emitted statement against a
//!   live database when the generated application is built.
//!
//! Emission wraps the authored statement as a subquery so the generated row
//! type follows the DTO, not whatever the author's expressions happen to
//! produce:
//!
//! ```text
//! SELECT q."effective_from"::date AS "effective_from", …
//! FROM (
//!     <authored SQL, placeholders renamed to snake_case>
//! ) AS q("effective_from", "effective_to", "hourly_rate");
//! ```
//!
//! The column alias list is positional, so an author's casing never matters.
//! The explicit casts are safe because [`check_against_schema`] refuses a
//! column whose type does not fit its member before a cast could convert it.
//!
//! Every polyglot-sql call lives in this module: the crate is pre-1.0 and
//! pinned exactly, and this is the one place to change if it is swapped.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use codegraph_core::types::{DddDtoShapeNode, DddRepositoryOperation};
use polyglot_sql::validation::{SchemaColumn, SchemaTable, ValidationSchema};
use polyglot_sql::{
    AnalyzeQueryOptions, DialectType, ProjectionNullability, SchemaValidationOptions,
    ValidationSeverity,
};
use serde::Serialize;

use crate::ddd::design::{DesignFinder, FinderKind, FinderParam, FinderProjection};
use crate::error::{Error, Result};

/// One lowered checked-SQL operation: everything the cornucopia emitters
/// need, resolved once.
#[derive(Debug, Clone, Serialize)]
pub struct SqlPlan {
    /// The `.sql` path as written in the `.ddd` file, for messages.
    pub path: String,
    /// The authored statement, verbatim.
    pub source: String,
    /// The read capabilities guarding the operation, in declaration order.
    pub capabilities: Vec<String>,
    /// The bind list in first-occurrence order of the placeholders: the
    /// order cornucopia's generated `bind(…)` takes them.
    pub binds: Vec<SqlBind>,
    /// The output columns in projection order, each bound to its member.
    pub columns: Vec<SqlColumnPlan>,
    /// The returned DTO boundary's name.
    pub dto: String,
}

/// One bind of a checked-SQL statement.
#[derive(Debug, Clone, Serialize)]
pub struct SqlBind {
    /// The snake_cased parameter name: the emitted placeholder and the
    /// generated method's argument.
    pub param: String,
    /// The explicit cast the placeholder gets, so Postgres infers the type
    /// the Rust argument binds (`int8` for an `i64`), when one is needed.
    pub cast: Option<String>,
    /// `true` when the argument binds as text (`numeric` reads and writes as
    /// `String` in the generated cornucopia crate).
    pub stringify: bool,
    /// The Postgres type the Rust argument binds as (`text` for a `String`,
    /// `date` for a `NaiveDate`, …). An authored cast around the placeholder
    /// (`CAST(:p AS interval)`, `:p::interval`) would otherwise make Postgres
    /// infer the CAST TARGET as the parameter type — one cornucopia cannot
    /// bind (issue #978) — so the emitted query casts to this type first.
    pub declared: Option<String>,
}

/// One output column of a checked-SQL statement.
#[derive(Debug, Clone, Serialize)]
pub struct SqlColumnPlan {
    /// The column name as the authored projection spells it.
    pub column: String,
    /// The DTO member it binds, as authored (`hourlyRate`).
    pub member: String,
    /// The generated DTO field and row field (`hourly_rate`).
    pub field: String,
    /// The DTO field's Rust type, without the `Option<>` wrapper.
    pub rust_type: String,
    /// `true` when the member is optional (`T[0..1]`).
    pub optional: bool,
    /// The PostgreSQL type the emitted statement casts the column to.
    pub cast: String,
    /// `true` when the row carries text the adapter parses into the member
    /// (`Decimal`, codelist enums).
    pub parse: bool,
}

/// How a DTO member's Rust type travels through the emitted statement.
struct MemberColumn {
    rust_type: String,
    cast: &'static str,
    parse: bool,
}

/// Lower one `sql`-carrying repository operation into a [`DesignFinder`].
///
/// Refusals are hard, named errors (`sql query `{Repository}.{operation}`
/// (path): …`), the DD9 `query_refusals` posture: a skipped read model is
/// indistinguishable from a missing one at the call site.
///
/// A `.mox` wraps-datatype parameter (`WorkerId`) binds the Rust type the
/// ingest recorded for it under `bindTypes` in the operation's `sql_json`
/// (the datatype lowering lives with the `.mox` model, not here).
pub(crate) fn lower_sql_op(
    op: &DddRepositoryOperation,
    repository: &str,
    entity_name: &str,
    dto_shapes: &HashMap<String, DddDtoShapeNode>,
) -> Result<DesignFinder> {
    let Some(sql_json) = op.sql_json.as_ref() else {
        return Err(Error::Config(format!(
            "sql query `{repository}.{}`: the operation carries no sql clause",
            op.name
        )));
    };
    let spec: phero_ir::ddd::SqlQuerySpec =
        serde_json::from_value(sql_json.clone()).map_err(|e| {
            Error::Config(format!(
                "sql query `{repository}.{}`: the sql clause is not a valid SqlQuerySpec ({e})",
                op.name
            ))
        })?;
    let datatypes: HashMap<String, String> = sql_json
        .get("bindTypes")
        .and_then(|types| serde_json::from_value(types.clone()).ok())
        .unwrap_or_default();
    let label = format!("sql query `{repository}.{}` ({})", op.name, spec.path);
    let fail = |reason: String| Error::Config(format!("{label}: {reason}"));
    if !spec.read_only {
        return Err(fail("the statement is not marked read-only".to_string()));
    }

    // The return slot: a modeled DTO boundary (a projection is not an
    // aggregate). Cardinality follows the declared multiplicity.
    let return_slot = op
        .return_type
        .as_ref()
        .map(crate::ddd::signature::signature_type)
        .ok_or_else(|| fail("no return type declared".to_string()))?;
    let Some(dto) = return_slot.dto_name() else {
        return Err(fail(format!(
            "the return type is a {} — a SQL read model returns a DTO",
            return_slot.describe()
        )));
    };
    let shape = dto_shapes.get(dto).ok_or_else(|| {
        fail(format!(
            "the return DTO `{dto}` is not declared by the model"
        ))
    })?;
    let returns_many = op
        .return_multiplicity
        .as_ref()
        .map(|m| serde_json::from_value::<phero_ir::Multiplicity>(m.clone()).map(|m| m.is_many()))
        .transpose()
        .map_err(|e| fail(format!("unresolvable return multiplicity ({e})")))?
        .unwrap_or(false);

    // Parameters: scalar domain types only, mapped to the Rust type the
    // generated method takes.
    let mut params = Vec::with_capacity(op.params.len());
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    for param in &op.params {
        if param.multiplicity.is_some() {
            return Err(fail(format!(
                "parameter `{}` is an array — SQL read-model parameters are scalar",
                param.name
            )));
        }
        let rust_type = param_rust_type(&param.name, &param.type_json, &datatypes)
            .map_err(|reason| fail(format!("parameter `{}` {reason}", param.name)))?;
        by_name.insert(param.name.as_str(), params.len());
        params.push(FinderParam {
            name: codegraph_naming::to_snake_case(&param.name),
            rust_type,
            optional: false,
        });
    }

    // Binds: one per distinct placeholder, in first-occurrence order.
    let mut binds: Vec<SqlBind> = Vec::new();
    let mut seen = BTreeSet::new();
    for placeholder in scan(&spec.source).placeholders {
        let Some(&index) = by_name.get(placeholder.name.as_str()) else {
            return Err(fail(format!(
                "placeholder `:{}` names no declared parameter",
                placeholder.name
            )));
        };
        if !seen.insert(index) {
            continue;
        }
        let param = &params[index];
        let (cast, stringify) = bind_cast(&param.rust_type);
        binds.push(SqlBind {
            param: param.name.clone(),
            cast: cast.map(str::to_string),
            stringify,
            declared: declared_pg_type(&param.rust_type).map(str::to_string),
        });
    }

    // Columns: every projected column binds exactly one member.
    let mut columns = Vec::with_capacity(spec.columns.len());
    let mut bound = BTreeSet::new();
    for column in &spec.columns {
        let Some(member) = shape
            .members
            .iter()
            .find(|member| phero_ir::ddd::SqlQuerySpec::column_binds_member(column, &member.name))
        else {
            return Err(fail(format!(
                "output column `{column}` binds no member of `{dto}`"
            )));
        };
        if !bound.insert(member.name.clone()) {
            return Err(fail(format!(
                "member `{}` of `{dto}` is bound by more than one output column",
                member.name
            )));
        }
        let (column_type, optional) = member_column(member)
            .map_err(|reason| fail(format!("member `{}` of `{dto}` {reason}", member.name)))?;
        columns.push(SqlColumnPlan {
            column: column.clone(),
            member: member.name.clone(),
            field: codegraph_naming::to_snake_case(&member.name),
            rust_type: column_type.rust_type,
            optional,
            cast: column_type.cast.to_string(),
            parse: column_type.parse,
        });
    }
    if let Some(missing) = shape.members.iter().find(|m| !bound.contains(&m.name)) {
        return Err(fail(format!(
            "member `{}` of `{dto}` is produced by no output column",
            missing.name
        )));
    }

    Ok(DesignFinder {
        method_name: codegraph_naming::to_snake_case(&op.name),
        name: op.name.clone(),
        entity_name: entity_name.to_string(),
        params,
        returns_many,
        return_rust_type: dto.to_string(),
        kind: FinderKind::Sql,
        query: None,
        projection: Some(FinderProjection {
            module: codegraph_naming::to_snake_case(&shape.module),
            name: dto.to_string(),
        }),
        sql: Some(SqlPlan {
            path: spec.path,
            source: spec.source,
            capabilities: op.capabilities.clone(),
            binds,
            columns,
            dto: dto.to_string(),
        }),
    })
}

/// The Rust type a checked-SQL parameter binds as.
fn param_rust_type(
    param: &str,
    type_json: &serde_json::Value,
    datatypes: &HashMap<String, String>,
) -> std::result::Result<String, String> {
    let slot = crate::ddd::signature::signature_type(type_json);
    let Some(type_ref) = slot.as_domain() else {
        return Err(format!(
            "is a {} — a SQL parameter is a scalar domain type",
            slot.describe()
        ));
    };
    if let Some(rust) = crate::ddd::design::phero_type_to_rust(type_ref) {
        return Ok(rust);
    }
    match type_ref {
        // A codelist binds its stored code, as every finder does.
        phero_ir::TypeRef::Enum { .. } | phero_ir::TypeRef::Vocabulary { .. } => {
            Ok("String".to_string())
        }
        // An entity reference binds the referenced row's id.
        phero_ir::TypeRef::Class { .. } => Ok("Uuid".to_string()),
        phero_ir::TypeRef::Datatype { name, .. } => datatypes
            .get(param)
            .cloned()
            .ok_or_else(|| format!("types the datatype `{name}`, which resolves to no Rust type")),
        other => Err(format!(
            "types `{}`, which a SQL parameter cannot bind",
            other.qualified_name().unwrap_or_default()
        )),
    }
}

/// The placeholder cast (and text binding) a parameter's Rust type needs so
/// that Postgres infers the type cornucopia then expects the argument in.
/// Text-like and self-describing types (uuid, date) need none: Postgres
/// infers them from the compared column.
fn bind_cast(rust_type: &str) -> (Option<&'static str>, bool) {
    match rust_type {
        "i64" => (Some("int8"), false),
        "i32" => (Some("int4"), false),
        "f64" => (Some("float8"), false),
        "f32" => (Some("float4"), false),
        "bool" => (Some("bool"), false),
        "rust_decimal::Decimal" | "Decimal" => (Some("numeric"), true),
        _ => (None, false),
    }
}

/// The Postgres type a parameter's Rust type binds as through cornucopia.
fn declared_pg_type(rust_type: &str) -> Option<&'static str> {
    Some(match rust_type {
        "String" => "text",
        "uuid::Uuid" | "Uuid" => "uuid",
        "chrono::NaiveDate" | "NaiveDate" => "date",
        "chrono::DateTime<chrono::Utc>" => "timestamptz",
        "i64" => "int8",
        "i32" => "int4",
        "f64" => "float8",
        "f32" => "float4",
        "bool" => "bool",
        "rust_decimal::Decimal" | "Decimal" => "numeric",
        _ => return None,
    })
}

/// The type an authored cast directly around the placeholder at
/// `[start, end)` names: `CAST(:p AS <type>)` or `:p::<type>`, lowercased
/// (`None` when the placeholder is not the whole operand of a cast).
fn authored_cast_target(body: &str, start: usize, end: usize) -> Option<String> {
    let normalize = |raw: &str| -> Option<String> {
        let raw = raw.trim();
        (!raw.is_empty()
            && raw
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c.is_whitespace()))
        .then(|| {
            raw.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase()
        })
    };
    let after = &body[end..];
    if let Some(rest) = after.strip_prefix("::") {
        let word: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        return normalize(&word);
    }
    let before = body[..start].trim_end();
    let head = before.len().checked_sub(5)?;
    if !before.is_char_boundary(head)
        || !before[head..].eq_ignore_ascii_case("cast(")
        || before[..head]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let rest = after.trim_start();
    let keyword = rest.get(..2)?;
    if !keyword.eq_ignore_ascii_case("as") || !rest[2..].starts_with(char::is_whitespace) {
        return None;
    }
    let inner = rest[2..].trim_start();
    normalize(&inner[..inner.find(')')?])
}

/// Whether an authored cast target names the type a bind already has.
fn same_pg_type(declared: &str, target: &str) -> bool {
    fn canonical(t: &str) -> &str {
        match t {
            "text" | "varchar" | "character varying" | "char" | "character" | "bpchar" => "text",
            "int8" | "bigint" => "int8",
            "int4" | "int" | "integer" => "int4",
            "int2" | "smallint" => "int2",
            "float8" | "double precision" => "float8",
            "float4" | "real" => "float4",
            "bool" | "boolean" => "bool",
            "numeric" | "decimal" => "numeric",
            "timestamptz" | "timestamp with time zone" => "timestamptz",
            other => other,
        }
    }
    canonical(declared) == canonical(target)
}

/// How one DTO member travels through the statement, plus whether it is
/// optional. Mirrors the boundary generator's member typing
/// (`dto_boundaries::resolve_member_type`) for the scalar cases a row can
/// fill.
fn member_column(
    member: &codegraph_core::types::DddDtoMember,
) -> std::result::Result<(MemberColumn, bool), String> {
    use crate::ddd::signature::{DddSignatureType, signature_type};
    let optional = match member.multiplicity_json.as_ref() {
        None => false,
        Some(json) => {
            let multiplicity: phero_ir::Multiplicity = serde_json::from_value(json.clone())
                .map_err(|e| format!("has an unresolvable multiplicity ({e})"))?;
            if multiplicity.is_many() {
                return Err("is a collection — one SQL row fills scalar members only".to_string());
            }
            multiplicity.lower == 0
        }
    };
    let type_ref = match signature_type(&member.type_json) {
        DddSignatureType::Domain(type_ref) => type_ref,
        DddSignatureType::Dto(name) => {
            return Err(format!(
                "is the nested boundary `{name}` — one SQL row fills scalar members only"
            ));
        }
        DddSignatureType::Unresolvable(reason) => {
            return Err(format!("has an unresolvable type ({reason})"));
        }
    };
    let rust_type = match &type_ref {
        phero_ir::TypeRef::Primitive(_) => {
            crate::ddd::body_params::payload_field_rust_type(&type_ref)
                .ok_or_else(|| "types a primitive with no Rust mapping".to_string())?
        }
        phero_ir::TypeRef::Enum { name, .. } | phero_ir::TypeRef::Vocabulary { name, .. } => {
            return Ok((
                MemberColumn {
                    rust_type: name.clone(),
                    cast: "text",
                    parse: true,
                },
                optional,
            ));
        }
        phero_ir::TypeRef::Class { .. } => "uuid::Uuid".to_string(),
        phero_ir::TypeRef::Interface { .. } => {
            return Err("types an interface, which a SQL column cannot fill".to_string());
        }
        phero_ir::TypeRef::Datatype { name, .. } => {
            crate::ddd::body_params::payload_field_rust_type(&type_ref).ok_or_else(|| {
                format!("types the datatype `{name}`, which the boundary generator cannot express")
            })?
        }
    };
    let (cast, parse) = match rust_type.as_str() {
        "String" => ("text", false),
        "i32" => ("int4", false),
        "i64" => ("int8", false),
        "f32" => ("float4", false),
        "f64" => ("float8", false),
        "bool" => ("bool", false),
        "uuid::Uuid" => ("uuid", false),
        "chrono::NaiveDate" => ("date", false),
        "chrono::DateTime<chrono::Utc>" => ("timestamptz", false),
        // The generated cornucopia crate reads `numeric` as `String`.
        "rust_decimal::Decimal" => ("numeric", true),
        other => return Err(format!("types `{other}`, which a SQL column cannot fill")),
    };
    Ok((
        MemberColumn {
            rust_type,
            cast,
            parse,
        },
        optional,
    ))
}

// ── Lexing ─────────────────────────────────────────────────────────────────

/// One `:name` placeholder occurrence, as a byte range of the source.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Placeholder {
    start: usize,
    end: usize,
    name: String,
}

/// What [`scan`] finds in a statement.
#[derive(Debug, Default)]
struct Scan {
    placeholders: Vec<Placeholder>,
    /// The byte offset of the first top-level `;`, if any.
    terminator: Option<usize>,
}

/// Scan a PostgreSQL statement for `:name` placeholders and its terminating
/// `;`, skipping string literals, quoted identifiers, dollar-quoted bodies,
/// comments, and `::` casts. pherolang has already parsed the statement;
/// this pass only needs positions, in source order.
fn scan(sql: &str) -> Scan {
    let bytes = sql.as_bytes();
    let mut out = Scan::default();
    let mut i = 0;
    let ident_start = |b: u8| b.is_ascii_alphabetic() || b == b'_';
    let ident_part = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\'' {
                        if bytes.get(i + 1) == Some(&b'\'') {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                i += 1;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let mut depth = 1;
                i += 2;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'$' => {
                // `$tag$ … $tag$` (an empty tag included); `$1` is not a tag.
                let mut j = i + 1;
                while j < bytes.len() && ident_part(bytes[j]) && !bytes[i + 1].is_ascii_digit() {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'$') {
                    let tag = &sql[i..=j];
                    match sql[j + 1..].find(tag) {
                        Some(offset) => i = j + 1 + offset + tag.len(),
                        None => i = bytes.len(),
                    }
                } else {
                    i += 1;
                }
            }
            b':' if bytes.get(i + 1) == Some(&b':') => i += 2,
            b':' if bytes.get(i + 1).is_some_and(|&b| ident_start(b)) => {
                let start = i;
                i += 1;
                while i < bytes.len() && ident_part(bytes[i]) {
                    i += 1;
                }
                out.placeholders.push(Placeholder {
                    start,
                    end: i,
                    name: sql[start + 1..i].to_string(),
                });
            }
            b';' => {
                if out.terminator.is_none() {
                    out.terminator = Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// The authored statement without its terminator (and anything after it).
fn statement_body(sql: &str) -> &str {
    let scan = scan(sql);
    let body = match scan.terminator {
        Some(at) => &sql[..at],
        None => sql,
    };
    body.trim_end()
}

// ── Emission ───────────────────────────────────────────────────────────────

/// The authored statement as the emitted query embeds it: terminator
/// dropped, each placeholder renamed to its snake_case parameter and cast
/// where the bind needs it.
fn rewritten_body(plan: &SqlPlan) -> String {
    let body = statement_body(&plan.source);
    let mut out = String::with_capacity(body.len() + 16);
    let mut last = 0;
    for placeholder in scan(body).placeholders {
        out.push_str(&body[last..placeholder.start]);
        let snake = codegraph_naming::to_snake_case(&placeholder.name);
        let bind = plan.binds.iter().find(|bind| bind.param == snake);
        // An authored cast to another type would make Postgres infer the
        // cast target as the parameter type (issue #978): bind the declared
        // type first, then let the authored cast convert it.
        let declared_first = bind.and_then(|bind| {
            let declared = bind.declared.as_deref()?;
            let target = authored_cast_target(body, placeholder.start, placeholder.end)?;
            (!same_pg_type(declared, &target)).then_some(declared)
        });
        let cast = bind
            .and_then(|bind| bind.cast.as_deref())
            .or(declared_first);
        match cast {
            Some(cast) => out.push_str(&format!("CAST(:{snake} AS {cast})")),
            None => out.push_str(&format!(":{snake}")),
        }
        last = placeholder.end;
    }
    out.push_str(&body[last..]);
    out
}

/// Render the annotated cornucopia query for one checked-SQL operation.
///
/// The header lists the binds in first-occurrence order and hints every
/// optional member's column nullable (`field?`); the statement wraps the
/// authored SQL (see the module docs).
pub fn render_cornucopia_query(plan: &SqlPlan, fn_name: &str, operation: &str) -> String {
    let params: Vec<&str> = plan.binds.iter().map(|b| b.param.as_str()).collect();
    let hints: Vec<String> = plan
        .columns
        .iter()
        .map(|c| {
            if c.optional {
                format!("{}?", c.field)
            } else {
                c.field.clone()
            }
        })
        .collect();
    format!(
        "--! {fn_name} ({params}) : ({hints})\n\
         --- Checked SQL read model `{operation}` ({path}), declared in the .ddd design.\n\
         {select};\n\n",
        params = params.join(", "),
        hints = hints.join(", "),
        path = plan.path,
        select = cornucopia_select(plan),
    )
}

/// The statement of one checked-SQL operation without its header or the
/// closing `;`: the authored SQL (placeholders renamed snake_case and cast
/// where the bind needs it) wrapped so every column is cast to its member's
/// type. The cornucopia query and the gather statement function (issue
/// #1091) both read it, so they run the same statement.
pub fn cornucopia_select(plan: &SqlPlan) -> String {
    let select: Vec<String> = plan
        .columns
        .iter()
        .map(|c| {
            format!(
                "q.\"{f}\"::{cast} AS \"{f}\"",
                f = c.field,
                cast = select_cast(c)
            )
        })
        .collect();
    let aliases: Vec<String> = plan
        .columns
        .iter()
        .map(|c| format!("\"{}\"", c.field))
        .collect();
    let body = rewritten_body(plan)
        .lines()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                format!("    {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "SELECT {select}\n\
         FROM (\n\
         {body}\n\
         ) AS q({aliases})",
        select = select.join(", "),
        aliases = aliases.join(", "),
    )
}

/// The cast the wrapper SELECT applies to one member's column.
///
/// The generated cornucopia crate carries every type the wasm32 build
/// cannot decode natively as text (writes bind `:x::text::<type>`, reads
/// cast `::text`). `numeric` is one of them: rust_decimal compiles its
/// Postgres impls out on wasm32, so cornucopia maps `numeric` to `String`,
/// and tokio-postgres's `String: FromSql` refuses a `NUMERIC` value. A
/// decimal member is therefore selected as `::text` (exact — Postgres's own
/// spelling) and the adapter parses it, as the CRUD SQL does
/// (`needs_text_cast`; issue #1074). The plan keeps `numeric` as the
/// member's cast, which the type check reads.
fn select_cast(column: &SqlColumnPlan) -> String {
    if column.cast == "numeric" {
        "text".to_string()
    } else {
        column.cast.clone()
    }
}

/// The Rust expression the adapter fills one DTO field with from row
/// `row`.
pub fn field_expr(column: &SqlColumnPlan, row: &str) -> String {
    value_expr(column, &format!("{row}.{}", column.field))
}

/// The DTO member expression over an already-resolved column value
/// `access`. A one-column statement makes cornucopia return the bare
/// scalar instead of a row struct (issue #984), so the adapter passes the
/// row itself; every wider statement passes `row.<field>`.
pub fn value_expr(column: &SqlColumnPlan, access: &str) -> String {
    match (column.parse, column.optional) {
        (false, _) => access.to_string(),
        (true, true) => format!("{access}.and_then(|v| v.parse().ok())"),
        (true, false) => format!(
            "{access}.parse().map_err(|_| format!(\"column `{}` holds a value `{}` cannot parse\"))?",
            column.field, column.rust_type
        ),
    }
}

/// The adapter's argument expression for one bind.
pub fn bind_expr(bind: &SqlBind) -> String {
    if bind.stringify {
        format!("&{}.to_string()", bind.param)
    } else {
        format!("&{}", bind.param)
    }
}

// ── Schema checking ────────────────────────────────────────────────────────

/// The physical schema codegraph generates, as a polyglot
/// [`ValidationSchema`]: every entity table of the generation order with its
/// timestamp and tenant columns, every child (value-object and junction)
/// table, and every codelist table an entity references. Built from the
/// same [`crate::db::ddl::DdlGenerator`] contexts the migrations render, so
/// the check and the DDL cannot disagree.
pub async fn physical_schema(
    db: &dyn codegraph_core::traits::GraphQuerier,
    config: &codegraph_config::DomainConfig,
) -> Result<ValidationSchema> {
    let order = crate::ordering::compute_generation_order(db, config).await?;
    let candidates = db.get_parent_candidates().await?;
    let ddl = crate::db::ddl::DdlGenerator::new(std::path::Path::new(""))
        .with_parent_candidates(candidates);
    let mut contexts = Vec::with_capacity(order.len());
    for entry in &order {
        let ctx = ddl
            .query_ddl_context(db, &entry.schema_title, &entry.domain, config)
            .await?;
        if !ctx.table_name.is_empty() {
            contexts.push(ctx);
        }
    }
    Ok(schema_from_contexts(&contexts))
}

/// [`physical_schema`] over already-built DDL contexts (unit-testable).
pub fn schema_from_contexts(contexts: &[crate::db::ddl::DdlContext]) -> ValidationSchema {
    fn column(def: &crate::db::ddl::ColumnDef) -> SchemaColumn {
        let data_type = if def.is_array && !def.pg_type.ends_with("[]") {
            format!("{}[]", def.pg_type)
        } else {
            def.pg_type.clone()
        };
        SchemaColumn {
            name: unquote(&def.name),
            data_type,
            nullable: Some(def.nullable && !def.is_primary_key),
            primary_key: def.is_primary_key,
            unique: false,
            references: None,
        }
    }
    fn table(schema: &str, name: &str, columns: &[crate::db::ddl::ColumnDef]) -> SchemaTable {
        SchemaTable {
            name: unquote(name),
            schema: Some(schema.to_string()),
            columns: columns.iter().map(column).collect(),
            aliases: Vec::new(),
            primary_key: columns
                .iter()
                .filter(|c| c.is_primary_key)
                .map(|c| unquote(&c.name))
                .collect(),
            unique_keys: Vec::new(),
            foreign_keys: Vec::new(),
        }
    }
    /// A child (value-object or junction) table exactly as
    /// `templates/db/table.tera` renders it: a surrogate `id`, the parent
    /// FK, the child's own columns, and the timestamp band (no `updated_at`
    /// under an append-only parent).
    fn children(
        out: &mut BTreeMap<(String, String), SchemaTable>,
        defs: &[crate::db::ddl::ChildTableDef],
        append_only: bool,
    ) {
        let implicit = |name: &str, ty: &str| SchemaColumn {
            name: name.to_string(),
            data_type: ty.to_string(),
            nullable: Some(false),
            primary_key: name == "id",
            unique: false,
            references: None,
        };
        for child in defs {
            out.entry((child.schema_name.clone(), unquote(&child.table_name)))
                .or_insert_with(|| {
                    let mut t = table(&child.schema_name, &child.table_name, &child.columns);
                    t.columns.retain(|c| c.name != "id");
                    let fk = unquote(&child.parent_fk_column);
                    t.columns.retain(|c| c.name != fk);
                    t.columns.insert(0, implicit(&fk, "UUID"));
                    t.columns.insert(0, implicit("id", "UUID"));
                    t.columns.push(implicit("created_at", "TIMESTAMPTZ"));
                    if !append_only {
                        t.columns.push(implicit("updated_at", "TIMESTAMPTZ"));
                    }
                    t.primary_key = vec!["id".to_string()];
                    t
                });
            children(out, &child.child_tables, append_only);
        }
    }
    let mut tables: BTreeMap<(String, String), SchemaTable> = BTreeMap::new();
    let mut codelists: BTreeSet<(String, String)> = BTreeSet::new();
    for ctx in contexts {
        tables
            .entry((ctx.schema_name.clone(), unquote(&ctx.table_name)))
            .or_insert_with(|| {
                let mut t = table(&ctx.schema_name, &ctx.table_name, &ctx.columns);
                let extra = |name: &str, ty: &str, nullable: bool| SchemaColumn {
                    name: name.to_string(),
                    data_type: ty.to_string(),
                    nullable: Some(nullable),
                    primary_key: false,
                    unique: false,
                    references: None,
                };
                // The audit band `templates/db/table.tera` appends.
                if ctx.is_auditable {
                    if ctx.soft_delete_synthetic {
                        t.columns.push(extra("deleted_at", "TIMESTAMPTZ", true));
                    }
                    t.columns.push(extra("deleted_by", "UUID", true));
                    t.columns.push(extra("updated_by", "UUID", true));
                    t.columns.push(extra("is_demo_data", "BOOLEAN", false));
                }
                // Columns later migrations add (FTS, embeddings, user scope).
                if let Some(fts) = &ctx.fts {
                    t.columns
                        .push(extra(&fts.tsvector_column, "TSVECTOR", true));
                }
                for embedding in &ctx.embeddings {
                    t.columns
                        .push(extra(&embedding.vector_column, "VECTOR", true));
                }
                if let Some(column) = &ctx.user_scope_column {
                    t.columns.push(extra(&unquote(column), "UUID", true));
                }
                t
            });
        children(&mut tables, &ctx.child_tables, ctx.append_only);
        let child_fks = flatten_child_fks(&ctx.child_tables);
        for fk in ctx.foreign_keys.iter().chain(child_fks) {
            if fk.is_codelist {
                codelists.insert((fk.references_schema.clone(), unquote(&fk.references_table)));
            }
        }
    }
    // Codelist tables render from `templates/db/codelist.tera`, one fixed
    // shape for every codelist.
    for (schema, name) in codelists {
        tables
            .entry((schema.clone(), name.clone()))
            .or_insert_with(|| {
                let col = |name: &str, ty: &str, nullable: bool| SchemaColumn {
                    name: name.to_string(),
                    data_type: ty.to_string(),
                    nullable: Some(nullable),
                    primary_key: name == "id",
                    unique: name == "code",
                    references: None,
                };
                SchemaTable {
                    name,
                    schema: Some(schema),
                    columns: vec![
                        col("id", "UUID", false),
                        col("code", "TEXT", false),
                        col("display_name", "TEXT", false),
                        col("sort_order", "INTEGER", false),
                        col("platform_organization_id", "UUID", false),
                        col("created_at", "TIMESTAMPTZ", false),
                        col("updated_at", "TIMESTAMPTZ", false),
                        col("deleted_at", "TIMESTAMPTZ", true),
                        col("deleted_by", "UUID", true),
                        col("updated_by", "UUID", true),
                        col("is_demo_data", "BOOLEAN", false),
                    ],
                    aliases: Vec::new(),
                    primary_key: vec!["id".to_string()],
                    unique_keys: vec![vec!["code".to_string()]],
                    foreign_keys: Vec::new(),
                }
            });
    }
    ValidationSchema {
        tables: tables.into_values().collect(),
        strict: Some(true),
    }
}

fn flatten_child_fks(
    defs: &[crate::db::ddl::ChildTableDef],
) -> Vec<&crate::db::ddl::ForeignKeyDef> {
    let mut out = Vec::new();
    for child in defs {
        out.extend(child.foreign_keys.iter());
        out.extend(flatten_child_fks(&child.child_tables));
    }
    out
}

/// A DDL identifier without its quoting (`"order"` → `order`).
fn unquote(name: &str) -> String {
    name.trim_matches('"').to_string()
}

/// Check one lowered statement against the physical schema. Every finding
/// is a refusal message naming the operation and the `.sql` file:
///
/// * an unknown table or column, or an ill-typed expression (polyglot's
///   schema validation, `E2xx`);
/// * an output column whose type cannot fill its member (`hourly_rate` is
///   `TEXT`, the member is `double`);
/// * a column that can be NULL bound to a required member.
///
/// A column whose type or nullability the analysis cannot infer is left to
/// cornucopia's live-database check.
pub fn check_against_schema(plan: &SqlPlan, label: &str, schema: &ValidationSchema) -> Vec<String> {
    // polyglot's parser and analyser recurse per nesting level; on a 2 MiB
    // tokio worker a CTE-and-join statement overflows a debug build. Run
    // the check on its own large-stack thread, as every pherolang compile
    // does (`codegraph::ingest::compiler_stack`).
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("sql-check".to_string())
            .stack_size(SQL_CHECK_STACK_BYTES)
            .spawn_scoped(scope, || check_against_schema_inner(plan, label, schema))
            .expect("spawn the SQL check thread")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// The SQL check thread's stack size (the compiler thread's 32 MiB).
const SQL_CHECK_STACK_BYTES: usize = 32 * 1024 * 1024;

fn check_against_schema_inner(
    plan: &SqlPlan,
    label: &str,
    schema: &ValidationSchema,
) -> Vec<String> {
    // polyglot mistypes `date - date` (issue #978): validate the copy that
    // spells Postgres' integer result, never the emitted text.
    let checked =
        super::repository_sql_check_text::check_text(statement_body(&plan.source), schema);
    let body = checked.as_str();
    let prefix = format!("{label} ({})", plan.path);
    let mut refusals: Vec<String> =
        super::repository_sql_check_text::table_refusals(statement_body(&plan.source), schema)
            .into_iter()
            .map(|refusal| format!("{prefix}: {refusal}"))
            .collect();
    if !refusals.is_empty() {
        return refusals;
    }
    let options = SchemaValidationOptions {
        check_types: true,
        check_references: true,
        ..Default::default()
    };
    let result =
        polyglot_sql::validate_with_schema(body, DialectType::PostgreSQL, schema, &options);
    for error in &result.errors {
        if error.severity != ValidationSeverity::Error {
            continue;
        }
        let at = match (error.line, error.column) {
            (Some(line), Some(column)) => format!(" (line {line}, column {column})"),
            (Some(line), None) => format!(" (line {line})"),
            _ => String::new(),
        };
        refusals.push(format!("{prefix}: {}{at} [{}]", error.message, error.code));
    }
    if !refusals.is_empty() {
        return refusals;
    }
    let analysis = match polyglot_sql::analyze_query(
        body,
        AnalyzeQueryOptions {
            dialect: DialectType::PostgreSQL,
            schema: Some(schema.clone()),
            complexity_guard: None,
        },
    ) {
        Ok(analysis) => analysis,
        Err(e) => {
            refusals.push(format!("{prefix}: the statement cannot be analysed ({e})"));
            return refusals;
        }
    };
    for (projection, column) in analysis.projections.iter().zip(&plan.columns) {
        if let Some(hint) = projection.type_hint.as_deref()
            && let Some(verdict) = type_fits(hint, column)
        {
            refusals.push(format!(
                "{prefix}: output column `{}` is `{hint}`, which cannot fill member `{}` \
                 (`{}`){verdict}",
                column.column, column.member, column.rust_type
            ));
        }
        if projection.nullability == ProjectionNullability::Nullable && !column.optional {
            refusals.push(format!(
                "{prefix}: output column `{}` can be NULL, but member `{}` is required — \
                 declare it optional (`[0..1]`) or make the column NOT NULL in the query \
                 (`coalesce(…)`)",
                column.column, column.member
            ));
        }
    }
    refusals
}

/// The PostgreSQL type family of an analysis type hint, or `None` when the
/// hint is not one this check can judge.
fn family(hint: &str) -> Option<&'static str> {
    let upper = hint.trim().to_ascii_uppercase();
    if upper.ends_with("[]") || upper.starts_with("ARRAY") {
        return Some("array");
    }
    let base = upper.split('(').next().unwrap_or(&upper).trim();
    Some(match base {
        "TEXT" | "VARCHAR" | "CHAR" | "CHARACTER" | "CHARACTER VARYING" | "CITEXT" | "STRING"
        | "NAME" | "BPCHAR" => "text",
        "SMALLINT" | "INT2" | "TINYINT" => "int2",
        "INT" | "INTEGER" | "INT4" => "int4",
        "BIGINT" | "INT8" => "int8",
        "REAL" | "FLOAT4" | "FLOAT" | "DOUBLE" | "DOUBLE PRECISION" | "FLOAT8" => "float",
        "DECIMAL" | "NUMERIC" => "numeric",
        "BOOLEAN" | "BOOL" => "bool",
        "UUID" => "uuid",
        "DATE" => "date",
        "TIMESTAMPTZ" | "TIMESTAMP WITH TIME ZONE" => "timestamptz",
        "TIMESTAMP" | "TIMESTAMP WITHOUT TIME ZONE" | "DATETIME" => "timestamp",
        "JSON" | "JSONB" => "json",
        _ => return None,
    })
}

/// `Some(reason suffix)` when a column of type `hint` cannot fill `column`'s
/// member; `None` when it fits or the hint is not judgeable.
fn type_fits(hint: &str, column: &SqlColumnPlan) -> Option<String> {
    let family = family(hint)?;
    if family == "array" {
        return Some(" — one SQL row fills scalar members only".to_string());
    }
    let accepted: &[&str] = if column.parse && column.cast == "text" {
        // A codelist member reads the stored code.
        &["text"]
    } else {
        match column.rust_type.as_str() {
            "String" => &["text"],
            "i32" => &["int2", "int4"],
            "i64" => &["int2", "int4", "int8"],
            "f32" | "f64" => &["int2", "int4", "int8", "float", "numeric"],
            "rust_decimal::Decimal" => &["int2", "int4", "int8", "numeric"],
            "bool" => &["bool"],
            "uuid::Uuid" => &["uuid"],
            "chrono::NaiveDate" => &["date"],
            "chrono::DateTime<chrono::Utc>" => &["timestamptz"],
            _ => return None,
        }
    };
    if accepted.contains(&family) {
        None
    } else if family == "int8" && column.rust_type == "i32" {
        Some(" — a BIGINT does not fit an `int` member; declare it `long`".to_string())
    } else {
        Some(String::new())
    }
}

/// Every checked-SQL refusal in the graph: lowering refusals (an
/// unexpressible member or parameter) and physical-schema refusals. Run by
/// the pre-generation validation pass, so a bad read model fails before any
/// tree is written. `cornucopia` is whether the build uses the cornucopia
/// persistence provider: the SeaORM provider has no checked-SQL emitter and
/// refuses by name.
pub async fn sql_refusals(
    db: &dyn codegraph_core::traits::GraphQuerier,
    config: &codegraph_config::DomainConfig,
    cornucopia: bool,
) -> Result<Vec<String>> {
    let models = db.get_ddd_models().await?;
    let carrying: Vec<_> = models
        .iter()
        .flat_map(|model| model.repositories.iter())
        .flat_map(|repo| {
            repo.operations
                .iter()
                .filter(|op| op.sql_json.is_some())
                .map(move |op| (repo, op))
        })
        .collect();
    if carrying.is_empty() {
        return Ok(Vec::new());
    }
    let mut refusals = Vec::new();
    if !cornucopia {
        for (repo, op) in &carrying {
            refusals.push(format!(
                "sql query `{}.{}`: checked SQL read models require the cornucopia \
                 persistence provider (set `persistence_provider = \"cornucopia\"` in the \
                 build profile)",
                repo.name, op.name
            ));
        }
        return Ok(refusals);
    }
    let surface = crate::ddd::design::DddDesignSurface::from_graph(db).await?;
    let schema = physical_schema(db, config).await?;
    for (repo, op) in carrying {
        match surface.lower_sql(repo, op) {
            Ok(finder) => {
                if let Some(plan) = &finder.sql {
                    let label = format!("sql query `{}.{}`", repo.name, op.name);
                    refusals.extend(check_against_schema(plan, &label, &schema));
                }
            }
            Err(Error::Config(message)) => refusals.push(message),
            Err(other) => refusals.push(other.to_string()),
        }
    }
    Ok(refusals)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_finds_placeholders_in_order_and_skips_literals() {
        let sql = "WITH h AS (SELECT a::text, ':nope' AS s, \"x:y\" FROM t -- :comment\n\
                   WHERE b = :workerId /* :block */ AND c <= :periodEnd) \
                   SELECT $$ :dollar $$, d FROM h WHERE e >= :workerId;";
        let found: Vec<_> = scan(sql).placeholders.into_iter().map(|p| p.name).collect();
        assert_eq!(found, vec!["workerId", "periodEnd", "workerId"]);
        assert!(statement_body(sql).ends_with(":workerId"));
    }

    #[test]
    fn terminator_inside_a_literal_is_not_the_end() {
        let sql = "SELECT ';' AS semi FROM t; -- trailing\n";
        assert_eq!(statement_body(sql), "SELECT ';' AS semi FROM t");
    }

    fn plan() -> SqlPlan {
        SqlPlan {
            path: "queries/history.sql".to_string(),
            source: "SELECT e.effective_from, e.effective_to, e.hourly_rate\n\
                     FROM crew.employment e\n\
                     WHERE e.worker_id = :workerId AND e.grade >= :minGrade;\n"
                .to_string(),
            capabilities: vec!["ReadEmployment".to_string()],
            binds: vec![
                SqlBind {
                    param: "worker_id".to_string(),
                    cast: None,
                    stringify: false,
                    declared: Some("text".to_string()),
                },
                SqlBind {
                    param: "min_grade".to_string(),
                    cast: Some("int8".to_string()),
                    stringify: false,
                    declared: Some("int8".to_string()),
                },
            ],
            columns: vec![
                column(
                    "effective_from",
                    "effectiveFrom",
                    "chrono::NaiveDate",
                    false,
                    "date",
                ),
                column(
                    "effective_to",
                    "effectiveTo",
                    "chrono::NaiveDate",
                    true,
                    "date",
                ),
                column("hourly_rate", "hourlyRate", "f64", false, "float8"),
            ],
            dto: "EmploymentHistory".to_string(),
        }
    }

    fn column(c: &str, m: &str, ty: &str, optional: bool, cast: &str) -> SqlColumnPlan {
        SqlColumnPlan {
            column: c.to_string(),
            member: m.to_string(),
            field: codegraph_naming::to_snake_case(m),
            rust_type: ty.to_string(),
            optional,
            cast: cast.to_string(),
            parse: false,
        }
    }

    #[test]
    fn renders_a_wrapped_typed_cornucopia_query() {
        let sql = render_cornucopia_query(&plan(), "history_for_employment", "historyFor");
        assert_eq!(
            sql,
            "--! history_for_employment (worker_id, min_grade) : (effective_from, effective_to?, hourly_rate)\n\
             --- Checked SQL read model `historyFor` (queries/history.sql), declared in the .ddd design.\n\
             SELECT q.\"effective_from\"::date AS \"effective_from\", q.\"effective_to\"::date AS \"effective_to\", q.\"hourly_rate\"::float8 AS \"hourly_rate\"\n\
             FROM (\n\
             \x20   SELECT e.effective_from, e.effective_to, e.hourly_rate\n\
             \x20   FROM crew.employment e\n\
             \x20   WHERE e.worker_id = :worker_id AND e.grade >= CAST(:min_grade AS int8)\n\
             ) AS q(\"effective_from\", \"effective_to\", \"hourly_rate\");\n\n"
        );
    }

    fn col(name: &str, ty: &str, nullable: bool) -> crate::db::ddl::ColumnDef {
        crate::db::ddl::ColumnDef {
            name: name.to_string(),
            pg_type: ty.to_string(),
            nullable,
            default: None,
            is_primary_key: name == "id",
            is_array: false,
        }
    }

    fn schema() -> ValidationSchema {
        ValidationSchema {
            tables: vec![SchemaTable {
                name: "employment".to_string(),
                schema: Some("crew".to_string()),
                columns: [
                    col("id", "UUID", false),
                    col("worker_id", "UUID", false),
                    col("effective_from", "DATE", false),
                    col("effective_to", "DATE", true),
                    col("hourly_rate", "NUMERIC(12,2)", false),
                    col("grade", "INTEGER", false),
                    col("title", "TEXT", true),
                    col("tags", "TEXT[]", true),
                ]
                .iter()
                .map(|c| SchemaColumn {
                    name: c.name.clone(),
                    data_type: c.pg_type.clone(),
                    nullable: Some(c.nullable),
                    primary_key: c.is_primary_key,
                    unique: false,
                    references: None,
                })
                .collect(),
                aliases: Vec::new(),
                primary_key: vec!["id".to_string()],
                unique_keys: Vec::new(),
                foreign_keys: Vec::new(),
            }],
            strict: Some(true),
        }
    }

    fn two_column_plan(source: &str) -> SqlPlan {
        let mut plan = plan();
        plan.source = source.to_string();
        plan.binds.clear();
        plan.columns = vec![
            column(
                "effective_from",
                "effectiveFrom",
                "chrono::NaiveDate",
                false,
                "date",
            ),
            column("title", "title", "String", true, "text"),
        ];
        plan
    }

    /// Issue #1080: a UNION inside a CTE, read through `*` by another CTE's
    /// UNION. crewbase reported E216 ("left 1, right 9") for this shape; on
    /// the pinned polyglot it passes, and this pins that it keeps passing.
    #[test]
    fn a_union_inside_a_cte_is_accepted() {
        let plan = two_column_plan(
            "WITH decided AS (\n\
             SELECT e.effective_from, e.title FROM crew.employment e WHERE e.grade > 1\n\
             UNION ALL\n\
             SELECT e.effective_from, e.title FROM crew.employment e WHERE e.grade <= 1\n\
             ), merged AS (\n\
             SELECT * FROM decided\n\
             UNION ALL\n\
             SELECT e.effective_from, e.title FROM crew.employment e\n\
             )\n\
             SELECT m.effective_from, m.title FROM merged m;\n",
        );
        assert_eq!(
            check_against_schema(&plan, "sql query `R.op`", &schema()),
            Vec::<String>::new()
        );
    }

    /// Issue #1080: `array_to_string` returns text; polyglot typed it (and a
    /// `nullif` over it) as the array argument, so a UNION against a text
    /// column was refused (E215).
    #[test]
    fn array_to_string_is_text() {
        let plan = two_column_plan(
            "SELECT e.effective_from, nullif(array_to_string(e.tags, '; '), '') AS title\n\
             FROM crew.employment e\n\
             UNION ALL\n\
             SELECT e.effective_from, e.title FROM crew.employment e;\n",
        );
        assert_eq!(
            check_against_schema(&plan, "sql query `R.op`", &schema()),
            Vec::<String>::new()
        );
    }

    /// Issue #1115: a read model naming another domain's table spells its
    /// schema (the serving role's search_path holds no domain schema), and
    /// the checker resolves the qualified name against that schema.
    #[test]
    fn a_schema_qualified_table_is_resolved() {
        let plan = two_column_plan(
            "SELECT e.effective_from, e.title FROM crew.employment e WHERE e.grade > 1;\n",
        );
        assert_eq!(
            check_against_schema(&plan, "sql query `R.op`", &schema()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_table_qualified_with_another_schema_is_refused() {
        let plan = two_column_plan("SELECT e.effective_from, e.title FROM payroll.employment e;\n");
        assert_eq!(
            check_against_schema(&plan, "sql query `R.op`", &schema()),
            vec![
                "sql query `R.op` (queries/history.sql): table `payroll.employment` does not \
                 exist; `employment` lives in `crew`"
                    .to_string()
            ]
        );
    }

    #[test]
    fn an_unqualified_table_is_refused_naming_its_schema() {
        let plan = two_column_plan(
            "WITH recent AS (SELECT e.effective_from, e.title FROM employment e)\n\
             SELECT r.effective_from, r.title FROM recent r;\n",
        );
        assert_eq!(
            check_against_schema(&plan, "sql query `R.op`", &schema()),
            vec![
                "sql query `R.op` (queries/history.sql): table `employment` is not \
                 schema-qualified; the serving role's search_path holds no domain schema, so \
                 write `crew.employment`"
                    .to_string()
            ]
        );
    }

    #[test]
    fn a_query_that_fits_the_schema_passes() {
        assert_eq!(
            check_against_schema(&plan(), "sql query `R.op`", &schema()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_unknown_column_is_refused_by_name() {
        let mut plan = plan();
        plan.source = plan
            .source
            .replace("e.hourly_rate\n", "e.hourly_rat AS hourly_rate\n");
        let refusals = check_against_schema(&plan, "sql query `R.op`", &schema());
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        assert!(refusals[0].contains("hourly_rat"), "{refusals:?}");
        assert!(
            refusals[0].starts_with("sql query `R.op` (queries/history.sql): "),
            "{refusals:?}"
        );
    }

    #[test]
    fn a_type_that_cannot_fill_its_member_is_refused() {
        let mut plan = plan();
        plan.source = plan
            .source
            .replace("e.hourly_rate\n", "e.title AS hourly_rate\n");
        let refusals = check_against_schema(&plan, "sql query `R.op`", &schema());
        assert!(
            refusals
                .iter()
                .any(|r| r.contains("`hourly_rate` is `TEXT`")),
            "{refusals:?}"
        );
    }

    #[test]
    fn a_nullable_column_into_a_required_member_is_refused() {
        let mut plan = plan();
        plan.columns[1].optional = false;
        let refusals = check_against_schema(&plan, "sql query `R.op`", &schema());
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        assert!(
            refusals[0].contains("`effective_to` can be NULL"),
            "{refusals:?}"
        );
    }

    /// Issue #978 (1): polyglot types `date - date` as `date`; the check
    /// validates Postgres' integer day count instead.
    #[test]
    fn date_minus_date_is_an_integer_day_count() {
        let mut plan = plan();
        plan.source = plan.source.replace(
            "e.hourly_rate\n",
            "floor((e.effective_from - e.effective_from + 1) / 7.0) AS hourly_rate\n",
        );
        // Teeth: polyglot alone refuses the authored text. polyglot recurses
        // per nesting level (0.14.6 overflows the 2 MiB test thread), so the
        // direct call runs on the checker's own stack size.
        let body = statement_body(&plan.source).to_string();
        let raw = std::thread::Builder::new()
            .stack_size(SQL_CHECK_STACK_BYTES)
            .spawn(move || {
                polyglot_sql::validate_with_schema(
                    &body,
                    DialectType::PostgreSQL,
                    &schema(),
                    &SchemaValidationOptions {
                        check_types: true,
                        check_references: true,
                        ..Default::default()
                    },
                )
            })
            .expect("spawn the polyglot check thread")
            .join()
            .expect("polyglot validation");
        assert!(
            raw.errors
                .iter()
                .any(|e| e.severity == ValidationSeverity::Error),
            "polyglot refuses the authored text on its own: {:?}",
            raw.errors
        );
        assert_eq!(
            check_against_schema(&plan, "sql query `R.op`", &schema()),
            Vec::<String>::new()
        );
        // The emitted query keeps the authored text.
        assert!(
            render_cornucopia_query(&plan, "q", "op")
                .contains("floor((e.effective_from - e.effective_from + 1) / 7.0)")
        );
    }

    /// Issue #978 (1): only `date - date` is rewritten — other temporal
    /// arithmetic is still judged by the check.
    #[test]
    fn date_plus_text_is_still_refused() {
        let mut plan = plan();
        plan.source = plan.source.replace(
            "e.hourly_rate\n",
            "(e.effective_from + e.title) AS hourly_rate\n",
        );
        assert!(!check_against_schema(&plan, "sql query `R.op`", &schema()).is_empty());
    }

    /// Issue #978 (2): an authored cast to a type other than the declared
    /// bind type binds the declared type first, so cornucopia never sees an
    /// `interval` parameter.
    #[test]
    fn an_authored_cast_binds_the_declared_type_first() {
        let mut plan = plan();
        plan.source = plan.source.replace(
            "AND e.grade >= :minGrade;",
            "AND e.effective_from > CURRENT_DATE - CAST(:workerId AS interval) \
             AND e.grade >= :minGrade::int8 AND e.title = CAST(:workerId AS text) \
             AND e.effective_to > CURRENT_DATE - :workerId::interval;",
        );
        let body = rewritten_body(&plan);
        assert!(
            body.contains("CURRENT_DATE - CAST(CAST(:worker_id AS text) AS interval)"),
            "{body}"
        );
        assert!(
            body.contains("CAST(:worker_id AS text)::interval"),
            "{body}"
        );
        assert!(
            body.contains("e.title = CAST(:worker_id AS text)")
                && !body.contains("CAST(CAST(:worker_id AS text) AS text)"),
            "a cast to the declared type is left alone: {body}"
        );
        assert!(body.contains("CAST(:min_grade AS int8)::int8"), "{body}");
    }

    #[test]
    fn authored_cast_targets_are_read_exactly() {
        let at = |sql: &str| {
            let p = scan(sql).placeholders.remove(0);
            authored_cast_target(sql, p.start, p.end)
        };
        assert_eq!(
            at("x = CAST( :p AS Interval )"),
            Some("interval".to_string())
        );
        assert_eq!(
            at("x = cast(:p as double precision)"),
            Some("double precision".to_string())
        );
        assert_eq!(at("x = :p::date"), Some("date".to_string()));
        assert_eq!(at("x = :p"), None);
        assert_eq!(at("x = mycast(:p AS t)"), None);
        assert_eq!(at("x = CAST(:p + 1 AS int)"), None);
        assert_eq!(at("x = CAST(:p AS numeric(10,2))"), None);
    }

    fn amount(optional: bool, parse: bool) -> SqlColumnPlan {
        SqlColumnPlan {
            parse,
            ..column("amount", "amount", "f64", optional, "float8")
        }
    }

    /// Issue #984: a single-column statement returns the bare scalar, so
    /// the member is read from the row value itself.
    #[test]
    fn value_expr_reads_the_row_value_and_field_expr_its_field() {
        assert_eq!(value_expr(&amount(false, false), "row"), "row");
        assert_eq!(field_expr(&amount(false, false), "row"), "row.amount");
        assert_eq!(
            value_expr(&amount(true, true), "row"),
            "row.and_then(|v| v.parse().ok())"
        );
        assert!(value_expr(&amount(false, true), "row").starts_with("row.parse()"));
    }

    /// Issue #1074: a decimal member reads its `NUMERIC` column as text —
    /// `String: FromSql` refuses `NUMERIC` — and the adapter parses it.
    #[test]
    fn decimal_members_select_numeric_as_text() {
        let mut plan = plan();
        plan.columns = vec![SqlColumnPlan {
            parse: true,
            ..column(
                "amount",
                "amount",
                "rust_decimal::Decimal",
                false,
                "numeric",
            )
        }];
        let sql = render_cornucopia_query(&plan, "q", "op");
        assert!(
            sql.contains("SELECT q.\"amount\"::text AS \"amount\"\n"),
            "{sql}"
        );
        assert!(value_expr(&plan.columns[0], "row.amount").starts_with("row.amount.parse()"));
        // The type check still reads the member's own cast.
        assert_eq!(type_fits("NUMERIC(12,2)", &plan.columns[0]), None);
    }
}
