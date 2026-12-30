//! English for generated help text: an entity's name as words, its plural,
//! and the first sentence of a description.

use crate::to_snake_case;

/// `PayRun` → `pay run`.
pub fn to_words(name: &str) -> String {
    to_snake_case(name).replace('_', " ").trim().to_string()
}

/// The plural of a phrase: its last word's (`tax identifier` → `tax
/// identifiers`, `address` → `addresses`). A word that is a plural already
/// stays (`deductions`).
pub fn plural(phrase: &str) -> String {
    let (head, word) = match phrase.rfind(' ') {
        Some(space) => phrase.split_at(space + 1),
        None => ("", phrase),
    };
    format!("{head}{}", plural_word(word))
}

fn plural_word(word: &str) -> String {
    let irregular = match word {
        "person" => Some("people"),
        "child" => Some("children"),
        "man" => Some("men"),
        "woman" => Some("women"),
        _ => None,
    };
    if let Some(plural) = irregular {
        return plural.to_string();
    }
    let ends = |suffixes: &[&str]| suffixes.iter().any(|s| word.ends_with(s));
    if let Some(stem) = word.strip_suffix("sis") {
        return format!("{stem}ses");
    }
    if ends(&["ss", "us", "is", "x", "z", "ch", "sh"]) {
        return format!("{word}es");
    }
    if word.is_empty() || word.ends_with('s') {
        return word.to_string();
    }
    match word.strip_suffix('y') {
        Some(stem) if !stem.ends_with(['a', 'e', 'i', 'o', 'u']) && !stem.is_empty() => {
            format!("{stem}ies")
        }
        _ => format!("{word}s"),
    }
}

/// The first sentence of `text`'s first paragraph, on one line and without
/// its full stop. `None` for blank text.
pub fn first_sentence(text: &str) -> Option<String> {
    let paragraph = text
        .lines()
        .map(str::trim)
        .skip_while(|line| line.is_empty())
        .take_while(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if paragraph.is_empty() {
        return None;
    }
    let end = paragraph
        .char_indices()
        .find(|(at, c)| matches!(c, '.' | '!' | '?') && ends_sentence(&paragraph, *at))
        .map_or(paragraph.len(), |(at, c)| {
            at + if c == '.' { 0 } else { c.len_utf8() }
        });
    let sentence = paragraph[..end].trim();
    (!sentence.is_empty()).then(|| sentence.to_string())
}

/// Whether the mark at `at` closes a sentence: the text ends there, or a
/// space and no lower-case letter follow. `e.g.`, `i.e.` and `etc.` do not.
fn ends_sentence(text: &str, at: usize) -> bool {
    let rest = &text[at + 1..];
    if rest.is_empty() {
        return true;
    }
    let last_word = text[..at].rsplit(' ').next().unwrap_or("");
    let abbreviation = matches!(
        last_word.trim_start_matches('(').to_lowercase().as_str(),
        "e.g" | "i.e" | "etc" | "vs" | "no"
    );
    rest.starts_with(' ') && !abbreviation && !rest.trim_start().starts_with(char::is_lowercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plurals_are_real_words() {
        for (one, many) in [
            ("ticket", "tickets"),
            ("address", "addresses"),
            ("pay run", "pay runs"),
            ("remuneration or deductions", "remuneration or deductions"),
            ("company", "companies"),
            ("survey", "surveys"),
            ("person", "people"),
            ("work status", "work statuses"),
            ("analysis", "analyses"),
            ("tax", "taxes"),
            ("branch", "branches"),
        ] {
            assert_eq!(plural(one), many);
        }
        assert_eq!(to_words("TaxIdentifier"), "tax identifier");
    }

    #[test]
    fn the_first_sentence_may_span_lines() {
        let cut = |text: &str| first_sentence(text);
        assert_eq!(
            cut("A question or problem a customer sent in. Written by the inbound mail\nimporter."),
            Some("A question or problem a customer sent in".into())
        );
        assert_eq!(
            cut("One period's pay for\nevery worker. Then more."),
            Some("One period's pay for every worker".into())
        );
        assert_eq!(cut("A code, e.g. NZ. More"), Some("A code, e.g. NZ".into()));
        assert_eq!(cut("Version 1.2 of it"), Some("Version 1.2 of it".into()));
        assert_eq!(cut("Title\n\nBody."), Some("Title".into()));
        assert_eq!(cut(" \n "), None);
    }
}
