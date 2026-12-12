//! The generated `pg_range` codec (issue #1053) is EXECUTED, not just
//! string-pinned (the #551 compile-pin policy, #518 known-answer style).
//!
//! The codec converts between a composite range's modeled start/end fields
//! and its stored PostgreSQL range literal, in both directions. This test
//! writes the module exactly as the domain-types scaffold emits it
//! (`src/pg_range.rs`, every bound kind) into a scratch crate and runs
//! known-answer tests over it: Postgres' own text forms (canonical `[)`,
//! unbounded sides, `empty`, quoted timestamptz bounds, inclusive bounds of
//! discrete types) parse to the modeled bounds, and formatting then parsing
//! is the identity.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph_generate::composite_range::codec_file;

const KATS: &str = r#"
#[cfg(test)]
mod kats {
    use super::pg_range::{self, PgRange, RangeBound};
    use chrono::{NaiveDate, TimeZone, Utc};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn daterange_canonical_round_trip() {
        let r = PgRange::from_bounds(Some(d(2026, 1, 1)), Some(d(2026, 7, 1))).unwrap();
        assert_eq!(r.to_pg_literal(), "[2026-01-01,2026-07-01)");
        let back = PgRange::<NaiveDate>::from_pg_literal("[2026-01-01,2026-07-01)").unwrap();
        assert_eq!(back, r);
        assert_eq!(back.into_bounds(), (Some(d(2026, 1, 1)), Some(d(2026, 7, 1))));
    }

    #[test]
    fn unbounded_end_and_start() {
        let r = PgRange::from_bounds(Some(d(2026, 1, 1)), None).unwrap();
        assert_eq!(r.to_pg_literal(), "[2026-01-01,)");
        let back = PgRange::<NaiveDate>::from_pg_literal("[2026-01-01,)").unwrap();
        assert_eq!(back.into_bounds(), (Some(d(2026, 1, 1)), None));
        let open = PgRange::<NaiveDate>::from_pg_literal("(,2026-01-01)").unwrap();
        assert_eq!(open.into_bounds(), (None, Some(d(2026, 1, 1))));
    }

    #[test]
    fn empty_has_no_bounds() {
        let r = PgRange::<NaiveDate>::from_pg_literal("empty").unwrap();
        assert_eq!(r.into_bounds(), (None, None));
    }

    #[test]
    fn discrete_inclusive_bounds_normalize_to_half_open() {
        let r = PgRange::<NaiveDate>::from_pg_literal("[2026-01-01,2026-06-30]").unwrap();
        assert_eq!(r.into_bounds(), (Some(d(2026, 1, 1)), Some(d(2026, 7, 1))));
        let r = PgRange::<i32>::from_pg_literal("(0,9]").unwrap();
        assert_eq!(r.into_bounds(), (Some(1), Some(10)));
    }

    #[test]
    fn continuous_inclusive_upper_bound_is_refused() {
        assert!(PgRange::<chrono::DateTime<Utc>>::from_pg_literal(
            "[\"2026-01-01 00:00:00+00\",\"2026-02-01 00:00:00+00\"]"
        )
        .is_err());
    }

    #[test]
    fn tstzrange_reads_postgres_quoted_bounds() {
        let r = PgRange::<chrono::DateTime<Utc>>::from_pg_literal(
            "[\"2026-01-01 09:30:00+00\",\"2026-01-02 00:00:00+00\")",
        )
        .unwrap();
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 9, 30, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
        assert_eq!(r.clone().into_bounds(), (Some(start), Some(end)));
        // Round trip through our own literal.
        let again = PgRange::from_pg_literal(&r.to_pg_literal()).unwrap();
        assert_eq!(again, r);
    }

    #[test]
    fn numrange_and_int8range_round_trip() {
        let r = PgRange::from_bounds(
            Some("1.5".parse::<rust_decimal::Decimal>().unwrap()),
            Some("2.25".parse::<rust_decimal::Decimal>().unwrap()),
        )
        .unwrap();
        assert_eq!(r.to_pg_literal(), "[1.5,2.25)");
        assert_eq!(PgRange::from_pg_literal(&r.to_pg_literal()).unwrap(), r);
        let r = PgRange::<i64>::from_pg_literal("[10,20)").unwrap();
        assert_eq!(r.into_bounds(), (Some(10), Some(20)));
    }

    #[test]
    fn text_bounds_quote_and_unquote() {
        let r = PgRange::from_bounds(Some("a b".to_string()), Some("c,d".to_string())).unwrap();
        assert_eq!(r.to_pg_literal(), "[\"a b\",\"c,d\")");
        assert_eq!(PgRange::from_pg_literal(&r.to_pg_literal()).unwrap(), r);
    }

    #[test]
    fn end_not_after_start_is_refused() {
        assert!(PgRange::from_bounds(Some(d(2026, 7, 1)), Some(d(2026, 1, 1))).is_err());
        assert!(PgRange::from_bounds(Some(d(2026, 1, 1)), Some(d(2026, 1, 1))).is_err());
        assert!(pg_range::write(Some(d(2026, 7, 1)), Some(d(2026, 1, 1))).is_err());
    }

    #[test]
    fn helpers_read_null_and_split_literals() {
        assert_eq!(pg_range::start::<NaiveDate>(None).unwrap(), None);
        assert_eq!(
            pg_range::start::<NaiveDate>(Some("[2026-01-01,)")).unwrap(),
            Some(d(2026, 1, 1))
        );
        assert_eq!(pg_range::end::<NaiveDate>(Some("[2026-01-01,)")).unwrap(), None);
        assert_eq!(
            pg_range::write(Some(d(2026, 1, 1)), None).unwrap(),
            "[2026-01-01,)"
        );
    }

    #[test]
    fn errors_carry_the_marker_the_error_plane_maps_to_422() {
        let err = PgRange::from_bounds(Some(d(2026, 7, 1)), Some(d(2026, 1, 1))).unwrap_err();
        assert!(err.to_string().starts_with("INVALID_RANGE: invalid range: the end"), "{err}");
    }

    #[test]
    fn malformed_literals_are_errors() {
        for bad in ["", "2026-01-01", "[2026-01-01)", "[a,b)", "[\"2026-01-01,)"] {
            assert!(PgRange::<NaiveDate>::from_pg_literal(bad).is_err(), "{bad}");
        }
        assert_eq!(NaiveDate::parse_bound("2026-02-03").unwrap(), d(2026, 2, 3));
    }
}
"#;

fn scratch_root() -> PathBuf {
    std::env::temp_dir().join(format!("pg-range-codec-kat-{}", std::process::id()))
}

fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/pg-range-codec-kat")
}

#[test]
fn generated_codec_round_trips_postgres_range_literals() {
    let root = scratch_root();
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    // The file exactly as the domain-types scaffold emits it.
    fs::write(root.join("src/pg_range.rs"), codec_file()).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        format!("pub mod pg_range;\n{KATS}"),
    )
    .unwrap();
    fs::write(
        root.join("Cargo.toml"),
        r#"[package]
name = "pg-range-codec-kat"
version = "0.1.0"
edition = "2021"
publish = false

[workspace]

[dependencies]
chrono = "0.4"
rust_decimal = "1"
"#,
    )
    .unwrap();

    let out = Command::new("cargo")
        .arg("test")
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_TARGET_DIR", target_dir())
        .output()
        .expect("cargo test must run");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "the generated codec's KATs must pass:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("test result: ok. 12 passed"),
        "every KAT must run:\n{stdout}"
    );
    let _ = fs::remove_dir_all(&root);
}
