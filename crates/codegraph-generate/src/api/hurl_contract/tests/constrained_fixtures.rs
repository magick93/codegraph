//! Issue #1043: the contract fixtures honour declared value bounds, so the
//! generated create and update requests pass the DTO's garde rules.

use super::*;

fn constrained(name: &str) -> PropertyNode {
    text_prop(name, true)
}

fn int_prop(name: &str) -> PropertyNode {
    let mut prop = text_prop(name, true);
    prop.prop_type = "integer".to_string();
    prop.logical_type = codegraph_type_contracts::TypeExpr::from_legacy_spelling("INTEGER", "i32");
    prop
}

async fn bodies(props: Vec<PropertyNode>) -> Result<(String, String)> {
    let db = MockEngine::builder()
        .with_schema(task_schema())
        .with_properties("TaskType", props)
        .build();
    let schema = db.get_schema("TaskType").await.unwrap().unwrap();
    let (create, _, update, _) =
        payload_fields(&db, &plain_config(), "work", &schema, &[], None).await?;
    Ok((create.join("\n"), update.join("\n")))
}

#[tokio::test]
async fn pattern_and_length_bounds_shape_the_fixture_values() {
    let mut jurisdiction = constrained("jurisdiction");
    jurisdiction.pattern = Some("^[A-Z]{2}(-[A-Z0-9]{1,3})?$".to_string());
    let mut lei = constrained("lei");
    lei.pattern = Some(r"^[A-Z0-9]{18}\d{2}$".to_string());
    let mut short = constrained("code");
    short.max_length = Some(4);
    let (create, update) = bodies(vec![jurisdiction, lei, short]).await.unwrap();

    assert!(create.contains(r#""jurisdiction": "AA""#), "{create}");
    assert!(update.contains(r#""jurisdiction": "BB""#), "{update}");
    assert!(
        create.contains(r#""lei": "AAAAAAAAAAAAAAAAAA00""#),
        "18 alphanumerics then 2 digits:\n{create}"
    );
    // `contract-task` would break maxLength 4.
    let code = create
        .lines()
        .find(|l| l.contains(r#""code""#))
        .expect("code is in the body");
    let value = code.split('"').nth(3).unwrap_or_default();
    assert!(value.chars().count() <= 4, "{code}");
}

#[tokio::test]
async fn declared_examples_win_and_ranges_clamp_numbers() {
    let mut jurisdiction = constrained("jurisdiction");
    jurisdiction.pattern = Some("^[A-Z]{2}(-[A-Z0-9]{1,3})?$".to_string());
    jurisdiction.examples = vec![serde_json::json!("NZ-AUK"), serde_json::json!("AU-NSW")];
    let mut headcount = int_prop("headcount");
    headcount.minimum = Some(rust_decimal::Decimal::from(100));
    headcount.maximum = Some(rust_decimal::Decimal::from(500));
    let (create, update) = bodies(vec![jurisdiction, headcount]).await.unwrap();

    assert!(create.contains(r#""jurisdiction": "NZ-AUK""#), "{create}");
    assert!(update.contains(r#""jurisdiction": "AU-NSW""#), "{update}");
    assert!(
        create.contains(r#""headcount": 100"#),
        "42 clamps up to minimum:\n{create}"
    );
    assert!(
        update.contains(r#""headcount": 101"#),
        "update stays distinct:\n{update}"
    );
}

#[tokio::test]
async fn an_example_breaking_the_pattern_fails_generation_naming_the_field() {
    let mut code = constrained("code");
    code.pattern = Some("^[A-Z]{2}$".to_string());
    code.examples = vec![serde_json::json!("nz")];
    let Err(err) = bodies(vec![code]).await else {
        panic!("an invalid example must fail generation");
    };
    let msg = err.to_string();
    assert!(msg.contains("TaskType.code"), "{msg}");
    assert!(msg.contains("\"nz\""), "{msg}");
}

#[tokio::test]
async fn fixture_strings_are_json_escaped() {
    let mut quoted = constrained("quoted");
    quoted.examples = vec![serde_json::json!(r#"say "hi""#)];
    let (create, _) = bodies(vec![quoted]).await.unwrap();
    assert!(create.contains(r#""quoted": "say \"hi\"""#), "{create}");
}
