//! Matching an authored class name to a schema title.
//!
//! A `.mox`/`.ddd`/`.actor`/`.ifml` file or `domains.toml` names a class
//! (`Customer`, `sales::Customer`). The graph keys schemas by title, which
//! is the class name as written, or that name plus the project's
//! `defaults.type_suffix` (`CustomerType`). Every such lookup goes through
//! this module so the rule has one definition: the exact title first, then
//! the suffixed one.

use crate::error::GraphError;
use crate::traits::GraphQuerier;
use crate::types::SchemaNode;

/// The class part of a possibly package-qualified name: the last segment
/// after `::` or `.` (`sales::Customer`, `sales.Customer` → `Customer`).
#[must_use]
pub fn leaf_class_name(name: &str) -> &str {
    name.rsplit(['.', ':'])
        .next()
        .filter(|leaf| !leaf.is_empty())
        .unwrap_or(name)
}

/// The titles `name` may have, in lookup order.
pub fn title_candidates(name: &str, type_suffix: &str) -> impl Iterator<Item = String> + use<> {
    let suffixed = (!type_suffix.is_empty()).then(|| format!("{name}{type_suffix}"));
    std::iter::once(name.to_string()).chain(suffixed)
}

/// Whether `title` is one of the titles `name` may have.
#[must_use]
pub fn names_title(name: &str, type_suffix: &str, title: &str) -> bool {
    title
        .strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest == type_suffix)
}

/// The first candidate title of `name` that `known` accepts, for callers
/// holding a set of titles instead of a graph.
pub fn resolve_title(
    name: &str,
    type_suffix: &str,
    known: impl Fn(&str) -> bool,
) -> Option<String> {
    title_candidates(name, type_suffix).find(|title| known(title))
}

/// The schema `name` denotes. `name` is used as written; for a possibly
/// qualified class use [`schema_for_class`].
pub async fn schema_by_name(
    db: &dyn GraphQuerier,
    name: &str,
    type_suffix: &str,
) -> Result<Option<SchemaNode>, GraphError> {
    for title in title_candidates(name, type_suffix) {
        if let Some(schema) = db.get_schema(&title).await? {
            return Ok(Some(schema));
        }
    }
    Ok(None)
}

/// The schema a possibly package-qualified class name denotes.
pub async fn schema_for_class(
    db: &dyn GraphQuerier,
    class: &str,
    type_suffix: &str,
) -> Result<Option<SchemaNode>, GraphError> {
    schema_by_name(db, leaf_class_name(class), type_suffix).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_takes_the_last_segment_of_both_qualifier_styles() {
        assert_eq!(leaf_class_name("Book"), "Book");
        assert_eq!(leaf_class_name("nz.example.library::Book"), "Book");
        assert_eq!(leaf_class_name("nz.example.library.Book"), "Book");
        assert_eq!(
            leaf_class_name("recruiting::CandidateType"),
            "CandidateType"
        );
        // A dangling qualifier names no class: keep the text as written.
        assert_eq!(leaf_class_name("library::"), "library::");
        assert_eq!(leaf_class_name(""), "");
    }

    #[test]
    fn resolution_prefers_the_exact_title_then_the_suffixed_one() {
        let known = |t: &str| ["Book", "BookType", "MoneyType"].contains(&t);
        assert_eq!(
            resolve_title("Book", "Type", known).as_deref(),
            Some("Book")
        );
        assert_eq!(
            resolve_title("Money", "Type", known).as_deref(),
            Some("MoneyType")
        );
        assert_eq!(resolve_title("Ghost", "Type", known), None);
    }

    #[test]
    fn an_empty_suffix_has_one_candidate() {
        let titles: Vec<String> = title_candidates("Book", "").collect();
        assert_eq!(titles, ["Book"]);
    }

    #[test]
    fn names_title_agrees_with_the_candidates() {
        for (name, title, expected) in [
            ("Book", "Book", true),
            ("Book", "BookType", true),
            ("BookType", "Book", false),
            ("Book", "BookShelf", false),
        ] {
            assert_eq!(names_title(name, "Type", title), expected, "{name}/{title}");
            assert_eq!(title_candidates(name, "Type").any(|t| t == title), expected);
        }
    }
}
