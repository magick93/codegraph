//! Generated statement functions (issue #1091, Phase 1): one Postgres
//! function call per operation.
//!
//! On Workers + Hyperdrive every statement is a pool→origin round trip, so a
//! GET that sends `BEGIN`, the session bundle, the root read and one batch
//! read per child level costs that many round trips. With
//! `db_statement_functions = true` the cornucopia plane instead calls ONE
//! generated function: it installs the RLS session from a JSON parameter
//! (`set_config(…, true)` + the `app_user` role flip), reads the root and
//! every child level, and returns them as one `jsonb`.
//!
//! # One derivation
//!
//! The function is built from the entity's own generated cornucopia queries:
//! the root `SELECT` is the body of `get_{e}` (`get_{e}_including_deleted`
//! for a deleted read) and each child level is the body of its
//! `list_{e}_{child}_batch` (`= ANY(…)`) with the parent ids supplied in SQL.
//! The JSON object carries those rows under the query names, so the adapter
//! decodes them into cornucopia's own row structs (they derive
//! `Deserialize`) and hydrates the response with the code the expanded path
//! uses. The function cannot select anything the expanded path does not.
//!
//! # Names and files
//!
//! A function is named `cg_get_{e}_v{hash}` (the hash is FNV-1a over its
//! body), so a changed shape is a new function and a worker still running
//! the old release keeps calling the old one. Its migration file's version
//! is derived from the same hash (`9` + 12 digits), so Supabase applies a
//! new shape as a new version and the boot runner never sees a tracked file
//! change. The pipeline does not renumber these files
//! ([`is_statement_fn_migration`]).

use std::fmt::Write as _;

use crate::ddd::repository_emitter::{ChildTableInfo, EntityTree};
use crate::error::{Error, Result};

/// The file-name marker of a statement-function migration.
const MIGRATION_MARKER: &str = "_statement_fns_";

/// Whether the one-statement GET serves this entity: the flag is on, the
/// plane is cornucopia, and the query handler has a `find_by_id` loader
/// (the same `QueryLoaders` derivation every plane reads, issue #869).
#[must_use]
pub fn serves_get(
    project: &crate::ProjectConfig,
    loaders: crate::ddd::loaders::QueryLoaders,
) -> bool {
    project.codegen.db_statement_functions && project.is_cornucopia() && loaders.find_by_id
}

/// Whether a migration file name is a statement-function migration: these
/// carry a content-derived version and keep it (the pipeline does not
/// renumber them).
#[must_use]
pub fn is_statement_fn_migration(name: &str) -> bool {
    let Some((version, rest)) = name.split_once('_') else {
        return false;
    };
    version.len() == 13
        && version.starts_with('9')
        && version.chars().all(|c| c.is_ascii_digit())
        && format!("_{rest}").starts_with(MIGRATION_MARKER)
}

/// Where one aggregate read's parent ids come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParentIds {
    /// The root row.
    Root,
    /// Every row of an earlier read (by its index).
    Rows(usize),
}

/// One batched read folded into the function: its cornucopia query (also the
/// JSON key and the row struct's source) and its parent ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AggregateRead {
    pub query: String,
    pub parent: ParentIds,
}

/// The child tables a level reads (content-free ones are not) — the rule
/// the hydration emitter applies, so the function returns exactly the rows
/// the adapter consumes.
pub(crate) fn is_read_child(child: &ChildTableInfo) -> bool {
    !(child.columns.is_empty() && child.child_tables.is_empty())
}

/// Every batched read of the entity's hydration, parents before children:
/// each read child table (depth first) then each junction.
pub(crate) fn aggregate_reads(tree: &EntityTree) -> Vec<AggregateRead> {
    fn walk(
        snake: &str,
        children: &[ChildTableInfo],
        parent: ParentIds,
        out: &mut Vec<AggregateRead>,
    ) {
        for child in children.iter().filter(|c| is_read_child(c)) {
            out.push(AggregateRead {
                query: format!("list_{snake}_{}_batch", child.sql_table_name),
                parent: parent.clone(),
            });
            let index = out.len() - 1;
            walk(snake, &child.child_tables, ParentIds::Rows(index), out);
        }
    }
    let snake = &tree.table_name;
    let mut out = Vec::new();
    walk(snake, &tree.child_tables, ParentIds::Root, &mut out);
    for j in &tree.junction_tables {
        out.push(AggregateRead {
            query: format!("list_{snake}_{}_batch", j.sql_table_name),
            parent: ParentIds::Root,
        });
    }
    out
}

/// The generated cornucopia row struct of a query (cornucopia names it after
/// the query, in upper camel case).
#[must_use]
pub fn row_struct(query: &str) -> String {
    query
        .split('_')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut chars = s.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// The cornucopia query that calls the GET function.
#[must_use]
pub fn get_query_name(tree: &EntityTree) -> String {
    format!("cg_get_{}", tree.table_name)
}

/// The GET function's output for one entity.
#[derive(Debug, Clone)]
pub struct GetFunction {
    /// `"schema"."cg_get_{e}_v{hash}"`.
    pub qualified_name: String,
    /// The cornucopia query calling it, appended to the entity's queries file.
    pub query_sql: String,
    /// `migrations/{version}_statement_fns_{domain}_{e}.sql`.
    pub migration_path: String,
    pub migration_sql: String,
}

/// Build the GET function from the entity's generated queries (`queries`,
/// the rendered `queries/{domain}/{e}.sql`).
pub fn get_function(tree: &EntityTree, domain: &str, queries: &str) -> Result<GetFunction> {
    refuse_undecodable_columns(tree)?;
    let snake = &tree.table_name;
    let root_live = query_body(queries, &format!("get_{snake}"))?;
    let root_all = query_body(queries, &format!("get_{snake}_including_deleted"))?;
    let reads = aggregate_reads(tree);

    let mut declare = String::from("    v_root jsonb;\n");
    let mut body = String::new();
    let _ = write!(
        body,
        "    PERFORM set_config(s.key, s.value, true)\n\
         \x20     FROM jsonb_each_text(p_session) AS s\n\
         \x20    WHERE s.key LIKE 'app.%';\n\
         \x20   PERFORM set_config('role', 'app_user', true);\n\
         \x20   IF p_include_deleted THEN\n\
         \x20       SELECT to_jsonb(r) INTO v_root FROM (\n{}\n        ) AS r;\n\
         \x20   ELSE\n\
         \x20       SELECT to_jsonb(r) INTO v_root FROM (\n{}\n        ) AS r;\n\
         \x20   END IF;\n\
         \x20   IF v_root IS NULL THEN\n\
         \x20       RETURN NULL;\n\
         \x20   END IF;\n",
        indent(&bind(&root_all, "id", "p_id"), 12),
        indent(&bind(&root_live, "id", "p_id"), 12),
    );
    let mut object = vec!["'root', v_root".to_string()];
    for (i, read) in reads.iter().enumerate() {
        let sql = query_body(queries, &read.query)?;
        let ids = match read.parent {
            ParentIds::Root => "ARRAY[p_id]".to_string(),
            ParentIds::Rows(p) => {
                format!("ARRAY(SELECT (e->>'id')::uuid FROM jsonb_array_elements(v_{p}) AS e)")
            }
        };
        let _ = writeln!(declare, "    v_{i} jsonb;");
        let _ = write!(
            body,
            "    v_{i} := (SELECT coalesce(jsonb_agg(to_jsonb(r)), '[]'::jsonb) FROM (\n{}\n    ) AS r);\n",
            indent(&bind(&sql, "parent_ids", &format!("({ids})")), 8),
        );
        object.push(format!("'{}', v_{i}", read.query));
    }
    let _ = write!(
        body,
        "    RETURN jsonb_build_object(\n        {}\n    );\n",
        object.join(",\n        ")
    );

    let definition = format!(
        "(p_session jsonb, p_id uuid, p_include_deleted boolean)\n\
         RETURNS jsonb\n\
         LANGUAGE plpgsql\n\
         VOLATILE\n\
         SECURITY INVOKER\n\
         AS $cg$\n\
         DECLARE\n{declare}BEGIN\n{body}END\n$cg$;\n"
    );
    let hash = fnv1a(definition.as_bytes());
    let base: String = format!("cg_get_{snake}").chars().take(52).collect();
    let name = format!("{base}_v{:08x}", hash as u32);
    let qualified_name = format!("\"{}\".\"{name}\"", tree.schema_name);
    let version = format!("9{:012}", hash % 1_000_000_000_000);
    let migration_sql = format!(
        "-- Statement function: one-statement GET for {entity} (issue #1091).\n\
         -- Generated by codegraph — DO NOT EDIT. The name and this file's\n\
         -- version follow the body's hash: a changed shape is a new function.\n\n\
         CREATE OR REPLACE FUNCTION {qualified_name}{definition}\n\
         GRANT EXECUTE ON FUNCTION {qualified_name}(jsonb, uuid, boolean) TO app_user;\n",
        entity = tree.entity_name,
    );
    let query_sql = format!(
        "--! {query} (session, id, include_deleted) : (aggregate?)\n\
         --- One-statement GET (issue #1091): the session, the row and its children.\n\
         SELECT {qualified_name}(:session::text::jsonb, :id, :include_deleted) AS \"aggregate\";\n\n",
        query = get_query_name(tree),
    );
    Ok(GetFunction {
        qualified_name,
        query_sql,
        migration_path: format!("migrations/{version}{MIGRATION_MARKER}{domain}_{snake}.sql"),
        migration_sql,
    })
}

/// A column the JSON transport cannot carry to its cornucopia row type
/// (`bytea` → `Vec<u8>`, `inet` → `IpAddr`) is refused by name.
fn refuse_undecodable_columns(tree: &EntityTree) -> Result<()> {
    fn undecodable(rust_type: &str) -> bool {
        matches!(rust_type, "Vec<u8>" | "std::net::IpAddr" | "IpAddr")
    }
    fn walk(entity: &str, children: &[ChildTableInfo]) -> Result<()> {
        for child in children {
            if let Some(c) = child.columns.iter().find(|c| undecodable(&c.rust_type)) {
                return Err(refusal(entity, &c.field_name, &c.rust_type));
            }
            walk(entity, &child.child_tables)?;
        }
        Ok(())
    }
    if let Some(c) = tree
        .direct_columns
        .iter()
        .find(|c| undecodable(&c.rust_type))
    {
        return Err(refusal(&tree.entity_name, &c.field_name, &c.rust_type));
    }
    walk(&tree.entity_name, &tree.child_tables)
}

fn refusal(entity: &str, field: &str, rust_type: &str) -> Error {
    Error::Config(format!(
        "db_statement_functions: {entity}.{field} is a `{rust_type}` column, which the \
         statement function's JSON transport cannot carry; turn the feature off for this \
         model"
    ))
}

/// The SQL body of the generated query `name` (without its trailing `;`).
fn query_body(queries: &str, name: &str) -> Result<String> {
    let header = format!("--! {name} ");
    let start = queries
        .lines()
        .position(|l| l.starts_with(&header) || l == format!("--! {name}"))
        .ok_or_else(|| {
            Error::Config(format!(
                "db_statement_functions: the generated query `{name}` is missing"
            ))
        })?;
    let mut body = Vec::new();
    for line in queries.lines().skip(start + 1) {
        if line.starts_with("---") {
            continue;
        }
        if line.trim().is_empty() || line.starts_with("--!") {
            break;
        }
        body.push(line);
    }
    let text = body.join("\n");
    Ok(text.trim_end().trim_end_matches(';').to_string())
}

/// Replace the cornucopia placeholder `:{param}` with `value`.
fn bind(sql: &str, param: &str, value: &str) -> String {
    let needle = format!(":{param}");
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < sql.len() {
        if sql[i..].starts_with(&needle) {
            let before = if i == 0 { b' ' } else { bytes[i - 1] };
            let after = bytes.get(i + needle.len()).copied().unwrap_or(b' ');
            let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
            if before != b':' && !ident(after) {
                out.push_str(value);
                i += needle.len();
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn indent(sql: &str, by: usize) -> String {
    let pad = " ".repeat(by);
    sql.lines()
        .map(|l| format!("{pad}{l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
#[path = "statement_fns_tests.rs"]
mod tests;
