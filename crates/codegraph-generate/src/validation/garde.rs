//! The `#[garde(...)]` attribute for one request-DTO field (issue #1044).
//!
//! Every declared constraint is emitted, combined in one attribute, on
//! create and update alike:
//!
//! - the string family (`length`, `pattern`, `email`) on `String` fields.
//!   `length` counts characters (`chars`), as JSON Schema's `minLength`
//!   does — garde's default counts bytes. `pattern` is the
//!   [`super::pattern`] Rust form, so `\d` stays ASCII as in ECMA;
//! - `range` on primitive numbers, and an equivalent `custom` check on
//!   `rust_decimal::Decimal` (garde's `range` does not support it);
//! - nothing on other types: enum and codelist fields carry their value
//!   space in the type, and pherolang checks enum bounds statically.
//!
//! An `Option<T>` field takes the same rules (garde applies them to
//! `Some`). A many-valued field's bounds apply to its elements: `inner(..)`
//! for `Vec<T>`, `inner(inner(..))` for `Option<Vec<T>>`.

use rust_decimal::Decimal;
use serde::Deserialize;

use super::pattern;

/// The `DtoField` keys the attribute is built from.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct GardeField {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub rust_type: String,
    #[serde(default)]
    pub is_array: bool,
    #[serde(default)]
    pub min_length: Option<u64>,
    #[serde(default)]
    pub max_length: Option<u64>,
    #[serde(default)]
    pub minimum: Option<Decimal>,
    #[serde(default)]
    pub maximum: Option<Decimal>,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
}

const INTEGERS: [&str; 10] = [
    "i8", "i16", "i32", "i64", "i128", "u8", "u16", "u32", "u64", "u128",
];

fn is_string(rust_type: &str) -> bool {
    matches!(rust_type, "String" | "std::string::String")
}

fn is_float(rust_type: &str) -> bool {
    matches!(rust_type, "f32" | "f64")
}

fn is_decimal(rust_type: &str) -> bool {
    matches!(rust_type, "Decimal" | "rust_decimal::Decimal")
}

/// A Rust expression for a decimal bound, built without parsing at runtime.
fn decimal_expr(value: Decimal) -> String {
    format!(
        "rust_decimal::Decimal::from_i128_with_scale({}, {})",
        value.mantissa(),
        value.scale()
    )
}

/// A numeric literal typed for the field: `2.0` for a float field, so the
/// bound and the value share a type.
fn number_literal(value: Decimal, rust_type: &str) -> String {
    let text = value.normalize().to_string();
    if is_float(rust_type) && !text.contains('.') {
        format!("{text}.0")
    } else {
        text
    }
}

/// The rules for one element value, without the `inner(..)` wrapping.
/// `Err` when the field's pattern cannot be compiled.
pub fn element_rules(field: &GardeField) -> Result<Vec<String>, String> {
    let rust_type = field.rust_type.trim();
    let mut rules = Vec::new();
    if is_string(rust_type) {
        match (field.min_length, field.max_length) {
            (Some(min), Some(max)) => {
                rules.push(format!("length(chars, min = {min}, max = {max})"))
            }
            (Some(min), None) => rules.push(format!("length(chars, min = {min})")),
            (None, Some(max)) => rules.push(format!("length(chars, max = {max})")),
            (None, None) => {}
        }
        if let Some(source) = &field.pattern {
            let translated =
                pattern::translate(source).map_err(|e| format!("field '{}': {e}", field.name))?;
            rules.push(format!("pattern({})", raw_string(&translated.rust)));
        }
        if field.format.as_deref() == Some("email") {
            rules.push("email".to_string());
        }
    } else if INTEGERS.contains(&rust_type) || is_float(rust_type) {
        let bound = |v: Decimal| number_literal(v, rust_type);
        match (field.minimum, field.maximum) {
            (Some(min), Some(max)) => {
                rules.push(format!("range(min = {}, max = {})", bound(min), bound(max)))
            }
            (Some(min), None) => rules.push(format!("range(min = {})", bound(min))),
            (None, Some(max)) => rules.push(format!("range(max = {})", bound(max))),
            (None, None) => {}
        }
    }
    Ok(rules)
}

/// A `custom(..)` rule bounding a `Decimal` value of type `value_type`
/// (`rust_decimal::Decimal` or `Option<rust_decimal::Decimal>`).
fn decimal_range_rule(field: &GardeField, value_type: &str) -> Option<String> {
    if field.minimum.is_none() && field.maximum.is_none() {
        return None;
    }
    let mut checks = Vec::new();
    if let Some(min) = field.minimum {
        checks.push(format!(
            "if *v < {} {{ return Err(garde::Error::new(\"lower than {min}\")); }}",
            decimal_expr(min)
        ));
    }
    if let Some(max) = field.maximum {
        checks.push(format!(
            "if *v > {} {{ return Err(garde::Error::new(\"greater than {max}\")); }}",
            decimal_expr(max)
        ));
    }
    let body = checks.join(" ");
    Some(if value_type.starts_with("Option<") {
        format!("custom(|v: &{value_type}, _: &()| {{ if let Some(v) = v {{ {body} }} Ok(()) }})")
    } else {
        format!("custom(|v: &{value_type}, _: &()| {{ {body} Ok(()) }})")
    })
}

/// The full attribute for a field, e.g.
/// `#[garde(length(chars, max = 3), pattern(r#"^[A-Z]+$"#))]`, or
/// `#[garde(skip)]` when nothing is declared. `optional` says the field is
/// rendered as `Option<..>`.
pub fn garde_attribute(field: &GardeField, optional: bool) -> Result<String, String> {
    let rust_type = field.rust_type.trim();
    let mut rules = element_rules(field)?;
    if is_decimal(rust_type) {
        let value_type = if optional && !field.is_array {
            "Option<rust_decimal::Decimal>"
        } else {
            "rust_decimal::Decimal"
        };
        rules.extend(decimal_range_rule(field, value_type));
    }
    if rules.is_empty() {
        return Ok("#[garde(skip)]".to_string());
    }
    let joined = rules.join(", ");
    let wrapped = match (field.is_array, optional) {
        (false, _) => joined,
        (true, false) => format!("inner({joined})"),
        (true, true) => format!("inner(inner({joined}))"),
    };
    Ok(format!("#[garde({wrapped})]"))
}

/// A raw string literal holding `text`, with enough `#`s that no `"#…` in
/// the pattern closes it early.
fn raw_string(text: &str) -> String {
    let mut hashes = 1;
    while text.contains(&format!("\"{}", "#".repeat(hashes))) {
        hashes += 1;
    }
    let fence = "#".repeat(hashes);
    format!("r{fence}\"{text}\"{fence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string_field() -> GardeField {
        GardeField {
            name: "code".into(),
            rust_type: "String".into(),
            ..Default::default()
        }
    }

    #[test]
    fn every_string_constraint_is_combined() {
        let field = GardeField {
            min_length: Some(3),
            max_length: Some(12),
            pattern: Some("[A-Z]{3}-[0-9]{4}".into()),
            ..string_field()
        };
        assert_eq!(
            garde_attribute(&field, false).unwrap(),
            r##"#[garde(length(chars, min = 3, max = 12), pattern(r#"[A-Z]{3}-[0-9]{4}"#))]"##
        );
        // Optional fields keep every rule (garde applies them to `Some`).
        assert_eq!(
            garde_attribute(&field, true).unwrap(),
            garde_attribute(&field, false).unwrap()
        );
    }

    #[test]
    fn patterns_are_ecma_ascii_and_safely_quoted() {
        let field = GardeField {
            pattern: Some(r#"^\d"#.into()),
            ..string_field()
        };
        assert_eq!(
            garde_attribute(&field, false).unwrap(),
            r##"#[garde(pattern(r#"^[0-9]"#))]"##
        );
        let quoted = GardeField {
            pattern: Some(r##"^a"#b$"##.into()),
            ..string_field()
        };
        assert_eq!(
            garde_attribute(&quoted, false).unwrap(),
            r###"#[garde(pattern(r##"^a"#b$"##))]"###
        );
    }

    #[test]
    fn array_bounds_apply_to_elements() {
        let field = GardeField {
            is_array: true,
            max_length: Some(2),
            ..string_field()
        };
        assert_eq!(
            garde_attribute(&field, false).unwrap(),
            "#[garde(inner(length(chars, max = 2)))]"
        );
        assert_eq!(
            garde_attribute(&field, true).unwrap(),
            "#[garde(inner(inner(length(chars, max = 2))))]"
        );
    }

    #[test]
    fn numbers_use_typed_ranges_and_decimals_a_custom_check() {
        let int = GardeField {
            rust_type: "i64".into(),
            minimum: Some(Decimal::from(0)),
            maximum: Some(Decimal::from(10)),
            ..Default::default()
        };
        assert_eq!(
            garde_attribute(&int, true).unwrap(),
            "#[garde(range(min = 0, max = 10))]"
        );
        let float = GardeField {
            rust_type: "f64".into(),
            minimum: Some(Decimal::from(1)),
            ..Default::default()
        };
        assert_eq!(
            garde_attribute(&float, false).unwrap(),
            "#[garde(range(min = 1.0))]"
        );
        let decimal = GardeField {
            rust_type: "rust_decimal::Decimal".into(),
            minimum: Some(Decimal::new(15, 1)),
            ..Default::default()
        };
        let attr = garde_attribute(&decimal, true).unwrap();
        assert!(
            attr.contains("custom(|v: &Option<rust_decimal::Decimal>, _: &()|"),
            "{attr}"
        );
        assert!(attr.contains("from_i128_with_scale(15, 1)"), "{attr}");
    }

    #[test]
    fn undeclared_or_non_scalar_fields_skip() {
        assert_eq!(
            garde_attribute(&string_field(), false).unwrap(),
            "#[garde(skip)]"
        );
        let enum_field = GardeField {
            rust_type: "CountryCode".into(),
            min_length: Some(2),
            pattern: Some("^[A-Z]+$".into()),
            ..Default::default()
        };
        assert_eq!(
            garde_attribute(&enum_field, false).unwrap(),
            "#[garde(skip)]"
        );
    }

    #[test]
    fn email_format_needs_a_string() {
        let field = GardeField {
            format: Some("email".into()),
            ..string_field()
        };
        assert_eq!(garde_attribute(&field, true).unwrap(), "#[garde(email)]");
    }
}
