//! Pins for the parameter-type writer the generated `cornucopia-queries`
//! build script carries (`cornucopia_build/param_types.rs`, issue #964),
//! included verbatim. `cornucopia_param_types_runtime_tests` runs it against
//! real cornucopia and Postgres; these cover its pieces without either.

#[allow(dead_code)]
mod build_script {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../codegraph-generate/src/db/cornucopia_build/param_types.rs"
    ));
}

use std::collections::BTreeSet;

use build_script::{has_query_files, render_param_types, scan_statement_sql, type_expr};
use tokio_postgres::types::{Field, Kind, Type};

/// The shape cornucopia 1.0 emits for a query module.
const GENERATED: &str = r##"
pub mod queries {
    pub mod people {
        pub struct InsertPersonStmt(&'static str, Option<tokio_postgres::Statement>);
        pub fn insert_person() -> InsertPersonStmt {
            InsertPersonStmt("INSERT INTO people (id, name) VALUES ($1, $2)", None)
        }
        pub fn by_name() -> ByNameStmt {
            ByNameStmt(r#"SELECT "name" FROM people WHERE name = $1"#, None)
        }
        pub fn not_a_stmt() -> Other {
            Other("SELECT ignored", None)
        }
        // A string that is not the first argument is not SQL.
        fn odd() -> OddStmt { OddStmt(1, "SELECT ignored too") }
        fn nested() { let _ = vec![CountStmt("SELECT count(*) FROM people", None)]; }
    }
}
"##;

#[test]
fn scan_collects_the_first_literal_of_each_stmt_constructor() {
    let mut out = BTreeSet::new();
    scan_statement_sql(GENERATED, &mut out);
    let expected: BTreeSet<String> = [
        "INSERT INTO people (id, name) VALUES ($1, $2)",
        "SELECT \"name\" FROM people WHERE name = $1",
        "SELECT count(*) FROM people",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(out, expected);
}

#[test]
fn collect_walks_the_tree_and_skips_its_own_output() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src/queries")).unwrap();
    std::fs::write(dir.path().join("src/queries/people.rs"), GENERATED).unwrap();
    std::fs::write(
        dir.path().join("src/param_types.rs"),
        "fn f() { XStmt(\"stale\", None); }",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/notes.txt"),
        "YStmt(\"not rust\", None)",
    )
    .unwrap();
    let mut out = BTreeSet::new();
    build_script::collect_statement_sql(&dir.path().join("src"), &mut out);
    assert_eq!(out.len(), 3);
    assert!(!out.contains("stale"));

    assert!(!has_query_files(dir.path()));
    std::fs::create_dir_all(dir.path().join("queries/sub")).unwrap();
    std::fs::write(dir.path().join("queries/sub/a.sql"), "--! a\nSELECT 1;").unwrap();
    assert!(has_query_files(&dir.path().join("queries")));
    assert!(!has_query_files(&dir.path().join("missing")));
}

fn mood(oid: u32) -> Type {
    Type::new(
        "mood".into(),
        oid,
        Kind::Enum(vec!["happy".into(), "sad".into()]),
        "public".into(),
    )
}

#[test]
fn built_in_types_keep_their_oid() {
    assert_eq!(
        type_expr(&Type::UUID, false).unwrap(),
        "Type::from_oid(2950).expect(\"built-in type\")"
    );
    // Even inside an array value: built-in OIDs are the same everywhere.
    assert_eq!(
        type_expr(&Type::TEXT, true).unwrap(),
        "Type::from_oid(25).expect(\"built-in type\")"
    );
    assert!(
        type_expr(&Type::UUID_ARRAY, false)
            .unwrap()
            .contains("from_oid(2951)")
    );
}

#[test]
fn user_types_go_out_with_oid_zero() {
    let expr = type_expr(&mood(90001), false).unwrap();
    assert_eq!(
        expr,
        "Type::new(\"mood\".to_string(), 0, Kind::Enum(vec![\"happy\".to_string(), \"sad\".to_string()]), \"public\".to_string())"
    );
    let domain = Type::new(
        "email".into(),
        90002,
        Kind::Domain(Type::TEXT),
        "public".into(),
    );
    assert!(
        type_expr(&domain, false)
            .unwrap()
            .contains("Kind::Domain(Type::from_oid(25)")
    );
    let vector = Type::new("vector".into(), 90003, Kind::Simple, "extensions".into());
    assert!(
        type_expr(&vector, false)
            .unwrap()
            .ends_with("0, Kind::Simple, \"extensions\".to_string())")
    );
}

#[test]
fn user_type_oids_inside_values_are_refused() {
    // mood[]: the binary array header carries the element OID.
    let moods = Type::new(
        "_mood".into(),
        90004,
        Kind::Array(mood(90001)),
        "public".into(),
    );
    assert!(type_expr(&moods, false).is_none());
    // A composite's fields carry their OIDs too.
    let pair = Type::new(
        "pair".into(),
        90005,
        Kind::Composite(vec![
            Field::new("a".into(), Type::INT4),
            Field::new("m".into(), mood(90001)),
        ]),
        "public".into(),
    );
    assert!(type_expr(&pair, false).is_none());
    // A composite of built-ins is fine.
    let point = Type::new(
        "pt".into(),
        90006,
        Kind::Composite(vec![Field::new("x".into(), Type::INT4)]),
        "public".into(),
    );
    assert!(
        type_expr(&point, false)
            .unwrap()
            .contains("Field::new(\"x\".to_string(), Type::from_oid(23)")
    );
    // The user array itself sits inside nothing: still refused, because its
    // element is user-typed.
    assert!(type_expr(&moods, true).is_none());
}

#[test]
fn rendered_table_parses_and_lists_what_it_skips() {
    let moods = Type::new(
        "_mood".into(),
        90004,
        Kind::Array(mood(90001)),
        "public".into(),
    );
    let source = render_param_types(&[
        ("SELECT $1::uuid".into(), vec![Type::UUID]),
        ("SELECT \"q\" WHERE m = $1".into(), vec![mood(90001)]),
        ("SELECT 1".into(), vec![]),
        ("SELECT $1::mood[]".into(), vec![moods]),
    ]);
    syn::parse_file(&source)
        .unwrap_or_else(|e| panic!("rendered param_types.rs must parse: {e}\n{source}"));
    assert!(source.contains("// 1 statement(s) with parameters left out"));
    assert!(source.contains("(\"SELECT $1::uuid\", vec![Type::from_oid(2950)"));
    assert!(source.contains("(\"SELECT \\\"q\\\" WHERE m = $1\", vec![Type::new(\"mood\""));
    assert!(!source.contains("SELECT 1\""), "no parameters, no entry");
    assert!(!source.contains("mood[]"), "skipped statement is left out");
    assert!(source.contains("pub fn param_types(sql: &str) -> Option<&'static [Type]>"));
}

/// The rendered table, compiled into this test, answers lookups.
mod rendered {
    // What `render_param_types` emits for one uuid and one enum statement;
    // `rendered_sample_matches_the_writer` keeps the two in step.
    #[allow(unused_imports)]
    use tokio_postgres::types::{Field, Kind, Type};

    static PARAM_TYPES: std::sync::OnceLock<std::collections::HashMap<&'static str, Vec<Type>>> =
        std::sync::OnceLock::new();

    pub fn param_types(sql: &str) -> Option<&'static [Type]> {
        PARAM_TYPES
            .get_or_init(|| {
                std::collections::HashMap::from([
                    (
                        "SELECT $1::uuid",
                        vec![Type::from_oid(2950).expect("built-in type")],
                    ),
                    (
                        "SELECT m WHERE m = $1",
                        vec![Type::new(
                            "mood".to_string(),
                            0,
                            Kind::Enum(vec!["happy".to_string(), "sad".to_string()]),
                            "public".to_string(),
                        )],
                    ),
                ])
            })
            .get(sql)
            .map(Vec::as_slice)
    }
}

#[test]
fn rendered_sample_matches_the_writer() {
    let source = render_param_types(&[
        ("SELECT $1::uuid".into(), vec![Type::UUID]),
        ("SELECT m WHERE m = $1".into(), vec![mood(90001)]),
    ]);
    // Compare the map literal, ignoring layout (rustfmt formats the sample).
    let table = |s: &str| {
        let squashed = s
            .split_whitespace()
            .collect::<String>()
            .replace(",)", ")")
            .replace(",]", "]");
        let start = squashed.find("HashMap::from([").unwrap();
        let end = start + squashed[start..].find("])})").unwrap();
        squashed[start..end].to_string()
    };
    let sample = include_str!("param_types_gen.rs");
    let sample = &sample[sample.find("mod rendered {").unwrap()..];
    assert_eq!(table(&source), table(sample));

    assert_eq!(
        rendered::param_types("SELECT $1::uuid"),
        Some(&[Type::UUID][..])
    );
    let m = &rendered::param_types("SELECT m WHERE m = $1").unwrap()[0];
    assert_eq!((m.name(), m.oid(), m.schema()), ("mood", 0, "public"));
    assert!(rendered::param_types("SELECT other").is_none());
}
