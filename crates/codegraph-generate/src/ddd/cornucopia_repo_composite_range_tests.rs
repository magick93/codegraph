//! The cornucopia adapter for a composite range (issue #1053): create binds
//! the codec literal, update validates two given bounds and binds them after
//! the column binds, reads split the range, and the file imports the shared
//! codec from the domain-types crate.

use super::*;

fn adapter() -> String {
    let tree = crate::composite_range::fixtures::employment();
    emit_adapter(
        &tree,
        "common",
        &ProjectConfig::default(),
        ListSort::default(),
        &[],
        &Default::default(),
    )
}

#[test]
fn create_binds_the_codec_literal() {
    let code = adapter();
    assert!(
        code.contains(
            "let effective_period_literal = pg_range::write::<chrono::NaiveDate>(Some(cmd.valid_from), cmd.valid_to)?;"
        ),
        "{code}"
    );
    assert!(
        code.contains("create_employment().bind(tx, &Some(effective_period_literal), "),
        "{code}"
    );
}

#[test]
fn update_validates_and_binds_the_bounds_last() {
    let code = adapter();
    assert!(
        code.contains("if let (Some(s), Some(e)) = (&cmd.valid_from, &cmd.valid_to) {"),
        "{code}"
    );
    let bind = code
        .lines()
        .find(|l| l.contains("update_employment().bind(tx,"))
        .unwrap_or_else(|| panic!("{code}"));
    let title = bind.find("cmd.title").unwrap();
    let from = bind.find("cmd.valid_from").unwrap();
    let to = bind.find("cmd.valid_to").unwrap();
    let id = bind.find("&id").unwrap();
    assert!(title < from && from < to && to < id, "{bind}");
    assert!(
        bind.contains("pg_range::RangeBound::fmt_bound(v)"),
        "{bind}"
    );
}

#[test]
fn reads_split_the_range_and_the_file_imports_the_codec() {
    let code = adapter();
    assert!(
        code.contains(
            "valid_from: pg_range::start::<chrono::NaiveDate>(row.effective_period.as_deref())?.unwrap_or_default(),"
        ),
        "{code}"
    );
    let import =
        crate::composite_range::codec_import(&ProjectConfig::default().identity.domain_types_crate);
    assert!(code.contains(&import), "{code}");
    assert!(
        !code.contains("mod pg_range"),
        "one shared copy, never inline:\n{code}"
    );
}

/// Issue #1056: the adapter binds a clearable field's inner value, then its
/// `_clear` flag — the SQL's first-occurrence order.
#[test]
fn update_binds_value_then_clear_flag() {
    let tree = crate::composite_range::fixtures::employment_clearable();
    let code = emit_adapter(
        &tree,
        "common",
        &ProjectConfig::default(),
        ListSort::default(),
        &[],
        &Default::default(),
    );
    assert!(
        code.contains("if let (Some(s), Some(Some(e))) = (&cmd.valid_from, &cmd.valid_to) {"),
        "{code}"
    );
    let bind = code
        .lines()
        .find(|l| l.contains("update_employment().bind(tx,"))
        .unwrap_or_else(|| panic!("{code}"));
    let order = [
        "&cmd.title.as_ref().map(|v| v.to_string())",
        "&cmd.note.as_ref().and_then(|v| v.as_ref()).map(|v| v.to_string())",
        "&matches!(cmd.note, Some(None))",
        "&cmd.valid_from.as_ref().map(|v| pg_range::RangeBound::fmt_bound(v))",
        "&cmd.valid_to.as_ref().and_then(|v| v.as_ref()).map(|v| pg_range::RangeBound::fmt_bound(v))",
        "&matches!(cmd.valid_to, Some(None))",
        "&id",
    ];
    let positions: Vec<usize> = order
        .iter()
        .map(|needle| {
            bind.find(needle)
                .unwrap_or_else(|| panic!("missing `{needle}`:\n{bind}"))
        })
        .collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]), "{bind}");
}
