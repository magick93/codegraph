//! The `.mox` `example` values (`PropertyNode.examples`, pherolang#519) on
//! the OpenAPI and UI planes (issue #1048).
//!
//! The hurl contract already seeds its fixtures from them (#1043). The same
//! known-valid values become:
//!
//! - the field's OpenAPI `examples` — a utoipa `#[schema(examples(json!(…)))]`
//!   argument on the request/response DTO field ([`schema_examples_arg`]);
//! - the form placeholder of a text-like input ([`placeholder_text`]).
//!
//! Both render from the graph's `serde_json::Value`s. JSON text is never
//! pasted into Rust source: JSON escapes (`\u0001`) are not Rust escapes, so
//! [`rust_json_tokens`] rebuilds the value with Rust string literals.

use serde_json::Value;

/// `value` as `json!(…)` macro input: JSON shape, Rust string literals.
pub fn rust_json_tokens(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("{s:?}"),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(rust_json_tokens)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{k:?}: {}", rust_json_tokens(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The utoipa field argument `examples(json!(a), json!(b))`, or an empty
/// string when the property declares no example (templates gate on it, so a
/// model without examples renders byte-identically).
pub fn schema_examples_arg(examples: &[Value]) -> String {
    if examples.is_empty() {
        return String::new();
    }
    format!(
        "examples({})",
        examples
            .iter()
            .map(|v| format!("json!({})", rust_json_tokens(v)))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// The placeholder text of a form input: the first scalar example (a string
/// as written, a number or boolean as displayed). `None` when the property
/// declares no scalar example.
pub fn placeholder_text(examples: &[Value]) -> Option<String> {
    examples.iter().find_map(|v| match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strings_become_rust_literals_not_json_text() {
        assert_eq!(rust_json_tokens(&json!("NZ-AUK")), "\"NZ-AUK\"");
        assert_eq!(
            rust_json_tokens(&json!(r#"say "hi"\"#)),
            r#""say \"hi\"\\""#
        );
        // A control character serde_json would spell `\u0001` (not a Rust
        // escape) renders as Rust's `\u{1}`.
        assert_eq!(rust_json_tokens(&json!("a\u{1}b")), "\"a\\u{1}b\"");
        // Non-ASCII stays literal.
        assert_eq!(rust_json_tokens(&json!("café")), "\"café\"");
    }

    #[test]
    fn scalars_and_containers_keep_json_shape() {
        assert_eq!(rust_json_tokens(&json!(null)), "null");
        assert_eq!(rust_json_tokens(&json!(true)), "true");
        assert_eq!(rust_json_tokens(&json!(-42)), "-42");
        assert_eq!(rust_json_tokens(&json!(1.5)), "1.5");
        assert_eq!(
            rust_json_tokens(&json!({"code": "nz", "n": [1, 2]})),
            "{\"code\": \"nz\", \"n\": [1, 2]}"
        );
    }

    #[test]
    fn the_schema_argument_lists_every_example_and_is_empty_without_one() {
        assert_eq!(schema_examples_arg(&[]), "");
        assert_eq!(
            schema_examples_arg(&[json!("NZ-AUK"), json!("AU-NSW")]),
            "examples(json!(\"NZ-AUK\"), json!(\"AU-NSW\"))"
        );
    }

    #[test]
    fn the_placeholder_is_the_first_scalar_example() {
        assert_eq!(placeholder_text(&[]), None);
        assert_eq!(placeholder_text(&[json!(null), json!([1])]), None);
        assert_eq!(
            placeholder_text(&[json!({"a": 1}), json!(42), json!("x")]),
            Some("42".to_string())
        );
        assert_eq!(placeholder_text(&[json!("NZ-AUK")]), Some("NZ-AUK".into()));
    }
}
