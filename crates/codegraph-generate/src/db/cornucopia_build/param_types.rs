// ── Parameter types for the typed protocol (issue #964) ─────────────────────
//
// Appended to the generated `cornucopia-queries/build.rs` (see
// `cornucopia_config.rs`); codegraph's tests also `include!` this file.
//
// Hyperdrive sometimes answers a `Parse` without `ParseComplete`, which breaks
// tokio-postgres's named prepare. The generated `db_client.rs` therefore sends
// cornucopia's SQL through the unnamed typed protocol (`query_typed*`,
// `execute_typed`), which needs each parameter's Postgres type. cornucopia
// knows them at codegen time but does not write them out, so after
// `gen_live` the build script:
//
// 1. collects every SQL string cornucopia generated (the literal in each
//    `FooStmt("…", None)` constructor), and
// 2. prepares each one against the same live database and writes the
//    parameter types into `src/param_types.rs`, a lookup by exact SQL string.
//
// OIDs: built-in types have the same OID in every database, so their types
// are written as they are. A user type (enum, domain, extension type like
// pgvector's `vector`) has a different OID in the codegen database than in
// production, so it is written with OID 0 ("unspecified"): the server infers
// the type from the SQL, as it did when cornucopia prepared it, and the Rust
// side still checks values against the type's name and kind. Binary arrays
// and composites carry their element and field OIDs inside the value, so a
// statement with a parameter that would put a user type's OID on the wire is
// left out of the table and keeps the named-prepare path (which the
// Hyperdrive stream repairs).

/// Every SQL string in the generated sources under `dir`: the first argument
/// of each `…Stmt(<string literal>, …)` call.
pub fn collect_statement_sql(dir: &std::path::Path, out: &mut std::collections::BTreeSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_statement_sql(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("param_types.rs") {
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            scan_statement_sql(&source, out);
        }
    }
}

/// `collect_statement_sql` for one source file.
pub fn scan_statement_sql(source: &str, out: &mut std::collections::BTreeSet<String>) {
    let tokens: proc_macro2::TokenStream = source
        .parse()
        .unwrap_or_else(|e| panic!("generated query source does not tokenize: {e}"));
    scan_tokens(tokens, out);
}

fn scan_tokens(tokens: proc_macro2::TokenStream, out: &mut std::collections::BTreeSet<String>) {
    use proc_macro2::{Delimiter, TokenTree};
    let mut after_stmt_ident = false;
    for tree in tokens {
        match tree {
            TokenTree::Group(group) => {
                if after_stmt_ident && group.delimiter() == Delimiter::Parenthesis {
                    let sql = group.stream().into_iter().next().and_then(|first| match first {
                        TokenTree::Literal(lit) => syn::parse_str::<syn::LitStr>(&lit.to_string()).ok(),
                        _ => None,
                    });
                    if let Some(sql) = sql {
                        out.insert(sql.value());
                    }
                }
                scan_tokens(group.stream(), out);
                after_stmt_ident = false;
            }
            TokenTree::Ident(ident) => after_stmt_ident = ident.to_string().ends_with("Stmt"),
            _ => after_stmt_ident = false,
        }
    }
}

/// Whether `dir` holds any `.sql` query file.
pub fn has_query_files(dir: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.filter_map(|e| e.ok()).any(|e| {
        let path = e.path();
        if path.is_dir() {
            has_query_files(&path)
        } else {
            path.extension().is_some_and(|x| x == "sql")
        }
    })
}

/// Rust expression that builds `ty`, or `None` when the parameter cannot
/// travel typed (see the OID note at the top). `oid_on_wire` says whether
/// this type's OID is written into the encoded value (array elements,
/// composite fields) rather than only into the `Parse` message.
pub fn type_expr(ty: &tokio_postgres::types::Type, oid_on_wire: bool) -> Option<String> {
    use tokio_postgres::types::{Kind, Type};
    if Type::from_oid(ty.oid()).is_some() {
        return Some(format!("Type::from_oid({}).expect(\"built-in type\")", ty.oid()));
    }
    if oid_on_wire {
        return None;
    }
    let kind = match ty.kind() {
        Kind::Simple => "Kind::Simple".to_string(),
        Kind::Pseudo => "Kind::Pseudo".to_string(),
        Kind::Enum(variants) => {
            let variants: Vec<String> = variants.iter().map(|v| format!("{v:?}.to_string()")).collect();
            format!("Kind::Enum(vec![{}])", variants.join(", "))
        }
        Kind::Array(elem) => format!("Kind::Array({})", type_expr(elem, true)?),
        Kind::Range(elem) => format!("Kind::Range({})", type_expr(elem, false)?),
        Kind::Multirange(elem) => format!("Kind::Multirange({})", type_expr(elem, false)?),
        Kind::Domain(base) => format!("Kind::Domain({})", type_expr(base, false)?),
        Kind::Composite(fields) => {
            let fields: Option<Vec<String>> = fields
                .iter()
                .map(|f| Some(format!("Field::new({:?}.to_string(), {})", f.name(), type_expr(f.type_(), true)?)))
                .collect();
            format!("Kind::Composite(vec![{}])", fields?.join(", "))
        }
        _ => return None,
    };
    Some(format!(
        "Type::new({:?}.to_string(), 0, {kind}, {:?}.to_string())",
        ty.name(),
        ty.schema()
    ))
}

/// Source of `src/param_types.rs` for `(sql, parameter types)` pairs.
/// Statements without parameters, or with a parameter `type_expr` refuses,
/// are left out (the client falls back for those with parameters).
pub fn render_param_types(statements: &[(String, Vec<tokio_postgres::types::Type>)]) -> String {
    let mut entries = String::new();
    let mut skipped = 0usize;
    for (sql, params) in statements {
        if params.is_empty() {
            continue;
        }
        let Some(types) = params.iter().map(|t| type_expr(t, false)).collect::<Option<Vec<_>>>() else {
            skipped += 1;
            continue;
        };
        entries.push_str(&format!("            ({sql:?}, vec![{}]),\n", types.join(", ")));
    }
    let mut out = String::new();
    out.push_str("// Parameter types of the generated queries, by exact SQL string.\n");
    out.push_str("// Written by build.rs after cornucopia codegen (codegraph issue #964). DO NOT EDIT.\n");
    out.push_str(&format!(
        "// {} statement(s) with parameters left out: they put a user type's OID on the wire.\n\n",
        skipped
    ));
    // `Field` and `Kind` appear only in composite/enum/array parameter types.
    let mut imported = Vec::new();
    for name in ["Field", "Kind"] {
        if entries.contains(&format!("{name}::")) {
            imported.push(name);
        }
    }
    imported.push("Type");
    if imported.len() == 1 {
        out.push_str("use tokio_postgres::types::Type;\n\n");
    } else {
        out.push_str(&format!("use tokio_postgres::types::{{{}}};\n\n", imported.join(", ")));
    }
    out.push_str("static PARAM_TYPES: std::sync::OnceLock<std::collections::HashMap<&'static str, Vec<Type>>> =\n");
    out.push_str("    std::sync::OnceLock::new();\n\n");
    out.push_str("/// Parameter types of the generated query with exactly this SQL.\n");
    out.push_str("pub fn param_types(sql: &str) -> Option<&'static [Type]> {\n");
    out.push_str("    PARAM_TYPES\n");
    out.push_str("        .get_or_init(|| {\n");
    out.push_str("            std::collections::HashMap::from([\n");
    out.push_str(&entries);
    out.push_str("            ])\n");
    out.push_str("        })\n");
    out.push_str("        .get(sql)\n");
    out.push_str("        .map(Vec::as_slice)\n");
    out.push_str("}\n");
    out
}

/// Write `src/param_types.rs` for the generated crate at `manifest_dir`,
/// preparing each statement on `client`, and declare the module in `lib.rs`.
pub async fn write_param_types(client: &tokio_postgres::Client, manifest_dir: &std::path::Path) {
    let src = manifest_dir.join("src");
    let mut sqls = std::collections::BTreeSet::new();
    collect_statement_sql(&src, &mut sqls);
    if sqls.is_empty() && has_query_files(&manifest_dir.join("..").join("queries")) {
        panic!(
            "cornucopia generated no `…Stmt(\"<sql>\", None)` constructors this build script \
             recognises, so it cannot write the parameter types the Hyperdrive client needs \
             (codegraph issue #964). Has cornucopia's output format changed?"
        );
    }
    let mut statements = Vec::with_capacity(sqls.len());
    for sql in sqls {
        let stmt = client
            .prepare(&sql)
            .await
            .unwrap_or_else(|e| panic!("failed to prepare a generated query for its parameter types: {e}\n{sql}"));
        statements.push((sql, stmt.params().to_vec()));
    }
    std::fs::write(src.join("param_types.rs"), render_param_types(&statements))
        .expect("failed to write src/param_types.rs");
    let lib = src.join("lib.rs");
    let mut lib_source = std::fs::read_to_string(&lib).expect("failed to read src/lib.rs");
    if !lib_source.contains("pub mod param_types;") {
        lib_source.push_str("\npub mod param_types;\n");
        std::fs::write(&lib, lib_source).expect("failed to write src/lib.rs");
    }
}
