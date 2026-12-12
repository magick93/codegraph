//! The cornucopia SQL for a composite range (issue #1053): the range column
//! is read as text, written from the codec's literal, and rebuilt on update
//! from the request bounds (a bound left out keeps its stored value).

use super::*;

fn sql() -> String {
    let tree = crate::composite_range::fixtures::employment();
    let config: DomainConfig = toml::from_str(
        "[defaults]\noperations = []\n\n[domains.common]\nlabel = \"Common\"\n\
         schema_dir = \"common\"\npostgres_schema = \"common\"\n",
    )
    .unwrap();
    render_entity_sql(
        "EmploymentType",
        "common",
        &config,
        &tree,
        &std::collections::HashMap::new(),
    )
}

fn query<'a>(sql: &'a str, name: &str) -> &'a str {
    let start = sql
        .find(&format!("--! {name} "))
        .unwrap_or_else(|| panic!("no `{name}` query:\n{sql}"));
    let end = sql[start..].find(";\n").unwrap();
    &sql[start..start + end]
}

#[test]
fn reads_select_the_range_as_text() {
    let sql = sql();
    let get = query(&sql, "get_employment");
    assert!(get.contains("\"effective_period\"::text"), "{get}");
    assert!(
        get.contains("effective_period?"),
        "nullable row hint:\n{get}"
    );
}

#[test]
fn create_binds_the_literal_as_a_range() {
    let sql = sql();
    let create = query(&sql, "create_employment");
    assert!(
        create.contains(":effective_period::text::daterange"),
        "{create}"
    );
    assert!(create.contains("(effective_period?, title)"), "{create}");
}

#[test]
fn update_rebuilds_the_range_from_the_bounds() {
    let sql = sql();
    let update = query(&sql, "update_employment");
    assert!(
        update.contains(
            "\"effective_period\" = CASE WHEN :valid_from::text IS NULL AND :valid_to::text IS NULL \
             THEN \"effective_period\" ELSE daterange(COALESCE(:valid_from::text::date, \
             lower(\"effective_period\")), COALESCE(:valid_to::text::date, \
             upper(\"effective_period\")), '[)') END"
        ),
        "{update}"
    );
    assert!(
        update.contains("(id, title?, valid_from?, valid_to?)"),
        "{update}"
    );
    // Bound params come after the column params: the adapter binds in the
    // order params first occur in the statement.
    assert!(update.find(":title").unwrap() < update.find(":valid_from").unwrap());
}
