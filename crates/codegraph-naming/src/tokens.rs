//! Target-neutral names (issue #1010, ADR 0001 D5).
//!
//! A [`NameTokens`] is a name as a list of lower-case words, plus an optional
//! physical identifier the model pinned explicitly. Casing, pluralisation,
//! identifier length limits, reserved words and quoting are target policy:
//! a realisation renders tokens for its target, and must use `physical`
//! verbatim when it is set.

use serde::{Deserialize, Serialize};

/// A neutral name: lower-case word tokens, plus an optional pinned
/// physical identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct NameTokens {
    /// Lower-case words, e.g. `["order", "line"]`.
    pub tokens: Vec<String>,
    /// An identifier the model pinned explicitly (e.g. an explicit table
    /// name). Targets use it verbatim instead of rendering `tokens`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical: Option<String>,
}

impl NameTokens {
    /// Split an identifier in any common casing (`OrderLine`, `order_line`,
    /// `order-line`, `orderLine`) into words.
    ///
    /// Splitting uses the same word boundaries as [`crate::to_snake_case`],
    /// so `NameTokens::from_identifier(x).snake() == to_snake_case(x)` for
    /// every `x`.
    ///
    /// ```
    /// use codegraph_naming::NameTokens;
    /// let name = NameTokens::from_identifier("OrderLineItem");
    /// assert_eq!(name.tokens, ["order", "line", "item"]);
    /// assert_eq!(name.pascal(), "OrderLineItem");
    /// assert_eq!(name.camel(), "orderLineItem");
    /// assert_eq!(name.kebab(), "order-line-item");
    /// ```
    pub fn from_identifier(identifier: &str) -> Self {
        let snake = crate::to_snake_case(identifier);
        Self {
            tokens: snake
                .split('_')
                .filter(|word| !word.is_empty())
                .map(str::to_string)
                .collect(),
            physical: None,
        }
    }

    /// Pin an explicit physical identifier.
    pub fn with_physical(mut self, physical: impl Into<String>) -> Self {
        self.physical = Some(physical.into());
        self
    }

    /// `true` when there are no words and no physical name.
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty() && self.physical.is_none()
    }

    /// `order_line`
    pub fn snake(&self) -> String {
        self.tokens.join("_")
    }

    /// `OrderLine`
    pub fn pascal(&self) -> String {
        crate::to_pascal_case(&self.snake())
    }

    /// `orderLine`
    pub fn camel(&self) -> String {
        heck::AsLowerCamelCase(self.snake()).to_string()
    }

    /// `order-line`
    pub fn kebab(&self) -> String {
        self.tokens.join("-")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snake_round_trips_through_to_snake_case() {
        for identifier in [
            "OrderLine",
            "order_line",
            "order-line",
            "orderLine",
            "HTTPRequest",
            "PersonType",
            "address2",
            "V2Endpoint",
            "time_card",
            "a",
        ] {
            assert_eq!(
                NameTokens::from_identifier(identifier).snake(),
                crate::to_snake_case(identifier),
                "{identifier}"
            );
        }
    }

    #[test]
    fn pascal_matches_to_pascal_case_of_snake_inputs() {
        for identifier in ["time_card", "recruiting", "order_line_item", "common"] {
            assert_eq!(
                NameTokens::from_identifier(identifier).pascal(),
                crate::to_pascal_case(identifier),
                "{identifier}"
            );
        }
    }

    #[test]
    fn empty_identifier_has_no_tokens() {
        let name = NameTokens::from_identifier("");
        assert!(name.tokens.is_empty());
        assert!(name.is_empty());
        assert_eq!(name.snake(), "");
    }

    #[test]
    fn physical_name_is_kept_and_serialised_only_when_set() {
        let plain = NameTokens::from_identifier("order");
        assert_eq!(
            serde_json::to_string(&plain).unwrap(),
            r#"{"tokens":["order"]}"#
        );
        let pinned = plain.with_physical("tbl_orders");
        assert_eq!(pinned.physical.as_deref(), Some("tbl_orders"));
        let json = serde_json::to_string(&pinned).unwrap();
        assert_eq!(serde_json::from_str::<NameTokens>(&json).unwrap(), pinned);
    }
}
