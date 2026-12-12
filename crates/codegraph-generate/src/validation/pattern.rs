//! Translating a `.mox` `pattern` into the two regex dialects that enforce it.
//!
//! A `.mox` pattern is ECMA-262 flavoured (pherolang `docs/LANGUAGE.md`):
//! `\d` and `\w` are ASCII classes and `\b` is an ASCII word boundary. Two
//! engines enforce it in generated code:
//!
//! - the Rust `regex` crate, behind the request DTOs' `#[garde(pattern)]`.
//!   Its `\d`/`\w`/`\b` are Unicode-aware by default, so they are rewritten
//!   to their ASCII forms to keep ECMA semantics (`٣` is not a digit);
//! - PostgreSQL's ARE dialect, behind the table's `CHECK (col ~ '…')`. Its
//!   `\b` is a backspace (the word boundary is `\y`), and it has no Unicode
//!   property classes, named groups, or class set operations. When a
//!   pattern needs one of those the Postgres form is `None` and the DDL
//!   skips the CHECK — the DTO still enforces the pattern.
//!
//! Both forms are produced by span edits on the source text: only the
//! constructs that differ are rewritten, so everything else (literals,
//! escapes, quantifiers) is byte-for-byte the author's pattern. A pattern the
//! Rust engine cannot compile at all (lookaround, backreferences) is an error
//! here, at generation time, instead of a panic in the generated service.

use regex_syntax::ast::{
    self, AssertionKind, Ast, ClassPerl, ClassPerlKind, ClassSet, ClassSetItem, GroupKind,
};

/// A `.mox` pattern in the dialects that enforce it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatedPattern {
    /// For the Rust `regex` crate (garde), with ECMA's ASCII classes.
    pub rust: String,
    /// For a PostgreSQL `~` CHECK, or `None` when the pattern uses a
    /// construct ARE cannot express; the reason says which.
    pub postgres: Result<String, String>,
}

/// Translate a `.mox` pattern. `Err` names why the Rust engine — and so the
/// generated service — could not compile it.
pub fn translate(pattern: &str) -> Result<TranslatedPattern, String> {
    let parsed = ast::parse::Parser::new()
        .parse(pattern)
        .map_err(|e| format!("pattern `{pattern}` is not supported: {}", e.kind()))?;
    let mut edits = Edits::default();
    walk(&parsed, &mut edits);
    let rust = apply(pattern, &edits.rust);
    // The rewritten form must still be a regex the `regex` crate accepts
    // (it is what garde compiles at runtime).
    regex_syntax::Parser::new()
        .parse(&rust)
        .map_err(|e| format!("pattern `{pattern}` is not supported: {e}"))?;
    let postgres = match edits.postgres_blocker {
        Some(reason) => Err(reason),
        None => Ok(apply(pattern, &edits.postgres)),
    };
    Ok(TranslatedPattern { rust, postgres })
}

/// One `(start, end, replacement)` byte-range edit on the source pattern.
type Edit = (usize, usize, String);

#[derive(Default)]
struct Edits {
    rust: Vec<Edit>,
    postgres: Vec<Edit>,
    /// The first construct that keeps the pattern out of a Postgres CHECK.
    postgres_blocker: Option<String>,
}

impl Edits {
    fn block_postgres(&mut self, reason: impl Into<String>) {
        if self.postgres_blocker.is_none() {
            self.postgres_blocker = Some(reason.into());
        }
    }
}

fn apply(source: &str, edits: &[Edit]) -> String {
    let mut sorted: Vec<&Edit> = edits.iter().collect();
    sorted.sort_by_key(|(start, _, _)| *start);
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0;
    for (start, end, replacement) in sorted {
        out.push_str(&source[cursor..*start]);
        out.push_str(replacement);
        cursor = *end;
    }
    out.push_str(&source[cursor..]);
    out
}

fn span(s: &ast::Span) -> (usize, usize) {
    (s.start.offset, s.end.offset)
}

/// The ASCII bracket-item spelling of a Perl class (`\d` → `[:digit:]`).
fn ascii_class_name(perl: &ClassPerl) -> &'static str {
    match (&perl.kind, perl.negated) {
        (ClassPerlKind::Digit, false) => "[:digit:]",
        (ClassPerlKind::Digit, true) => "[:^digit:]",
        (ClassPerlKind::Word, false) => "[:word:]",
        (ClassPerlKind::Word, true) => "[:^word:]",
        // Not rewritten: ECMA `\s` is Unicode white space, as is Rust's.
        (ClassPerlKind::Space, false) => "[:space:]",
        (ClassPerlKind::Space, true) => "[:^space:]",
    }
}

/// A top-level Perl class outside brackets (`\d` → `[0-9]`).
fn top_level_class(perl: &ClassPerl) -> Option<&'static str> {
    match (&perl.kind, perl.negated) {
        (ClassPerlKind::Digit, false) => Some("[0-9]"),
        (ClassPerlKind::Digit, true) => Some("[^0-9]"),
        (ClassPerlKind::Word, false) => Some("[0-9A-Za-z_]"),
        (ClassPerlKind::Word, true) => Some("[^0-9A-Za-z_]"),
        (ClassPerlKind::Space, _) => None,
    }
}

fn walk(node: &Ast, edits: &mut Edits) {
    match node {
        Ast::Empty(_) | Ast::Literal(_) | Ast::Dot(_) => {}
        Ast::Flags(_) => edits.block_postgres("inline flags such as `(?i)`"),
        Ast::Assertion(assertion) => {
            let (start, end) = span(&assertion.span);
            match assertion.kind {
                AssertionKind::StartLine | AssertionKind::EndLine => {}
                AssertionKind::WordBoundary => {
                    edits.rust.push((start, end, r"(?-u:\b)".into()));
                    edits.postgres.push((start, end, r"\y".into()));
                }
                AssertionKind::NotWordBoundary => {
                    edits.rust.push((start, end, r"(?-u:\B)".into()));
                    edits.postgres.push((start, end, r"\Y".into()));
                }
                AssertionKind::StartText => edits.postgres.push((start, end, r"\A".into())),
                AssertionKind::EndText => edits.postgres.push((start, end, r"\Z".into())),
                _ => edits.block_postgres("a word-boundary-start/end assertion"),
            }
        }
        Ast::ClassUnicode(_) => edits.block_postgres("a Unicode property class (\\p{…})"),
        Ast::ClassPerl(perl) => {
            if let Some(replacement) = top_level_class(perl) {
                let (start, end) = span(&perl.span);
                edits.rust.push((start, end, replacement.into()));
                edits.postgres.push((start, end, replacement.into()));
            }
        }
        Ast::ClassBracketed(bracketed) => walk_class_set(&bracketed.kind, edits),
        Ast::Repetition(repetition) => walk(&repetition.ast, edits),
        Ast::Group(group) => {
            match &group.kind {
                GroupKind::CaptureIndex(_) => {}
                GroupKind::CaptureName { .. } => edits.block_postgres("a named group"),
                GroupKind::NonCapturing(flags) if flags.items.is_empty() => {}
                GroupKind::NonCapturing(_) => edits.block_postgres("a group with inline flags"),
            }
            walk(&group.ast, edits);
        }
        Ast::Alternation(alternation) => alternation.asts.iter().for_each(|a| walk(a, edits)),
        Ast::Concat(concat) => concat.asts.iter().for_each(|a| walk(a, edits)),
    }
}

fn walk_class_set(set: &ClassSet, edits: &mut Edits) {
    match set {
        ClassSet::Item(item) => walk_class_item(item, edits),
        ClassSet::BinaryOp(op) => {
            edits.block_postgres("a class set operation (&&, --, ~~)");
            walk_class_set(&op.lhs, edits);
            walk_class_set(&op.rhs, edits);
        }
    }
}

fn walk_class_item(item: &ClassSetItem, edits: &mut Edits) {
    match item {
        ClassSetItem::Empty(_)
        | ClassSetItem::Literal(_)
        | ClassSetItem::Range(_)
        | ClassSetItem::Ascii(_) => {}
        ClassSetItem::Unicode(_) => edits.block_postgres("a Unicode property class (\\p{…})"),
        ClassSetItem::Perl(perl) => {
            let (start, end) = span(&perl.span);
            let name = ascii_class_name(perl);
            if perl.kind != ClassPerlKind::Space {
                edits.rust.push((start, end, name.into()));
            }
            if perl.negated {
                // ARE has no negated class names inside brackets.
                edits.block_postgres("a negated class shorthand inside brackets");
            } else {
                edits.postgres.push((start, end, name.into()));
            }
        }
        ClassSetItem::Bracketed(nested) => {
            edits.block_postgres("a nested bracket class");
            walk_class_set(&nested.kind, edits);
        }
        ClassSetItem::Union(union) => union.items.iter().for_each(|i| walk_class_item(i, edits)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rust(p: &str) -> String {
        translate(p).unwrap().rust
    }

    fn pg(p: &str) -> Result<String, String> {
        translate(p).unwrap().postgres
    }

    #[test]
    fn portable_patterns_pass_through_unchanged() {
        for p in [
            "^[A-Z]{2}(-[A-Z0-9]{1,3})?$",
            "^[A-Z0-9]{18}[0-9]{2}$",
            "[A-Z]{3}-[0-9]{4}",
            "^(?:ab|cd)+x*?$",
        ] {
            assert_eq!(rust(p), p);
            assert_eq!(pg(p).unwrap(), p);
        }
    }

    #[test]
    fn perl_classes_become_ascii_like_ecma() {
        assert_eq!(rust(r"^\d{3}\w$"), "^[0-9]{3}[0-9A-Za-z_]$");
        assert_eq!(pg(r"^\d{3}\w$").unwrap(), "^[0-9]{3}[0-9A-Za-z_]$");
        assert_eq!(rust(r"\D\W"), "[^0-9][^0-9A-Za-z_]");
        assert_eq!(rust(r"[\d_-]"), "[[:digit:]_-]");
        assert_eq!(pg(r"[\d_-]").unwrap(), "[[:digit:]_-]");
        // `\s` keeps its (Unicode) meaning in both dialects.
        assert_eq!(rust(r"a\sb"), r"a\sb");
        assert_eq!(pg(r"a\sb").unwrap(), r"a\sb");
    }

    #[test]
    fn word_boundaries_are_ascii_in_rust_and_y_in_postgres() {
        assert_eq!(rust(r"\bab\B"), r"(?-u:\b)ab(?-u:\B)");
        assert_eq!(pg(r"\bab\B").unwrap(), r"\yab\Y");
    }

    #[test]
    fn the_rewritten_rust_pattern_is_ascii() {
        let re = regex::Regex::new(&rust(r"^\d+$")).unwrap();
        assert!(re.is_match("123"));
        assert!(!re.is_match("١٢٣"), "Arabic-Indic digits are not ECMA \\d");
    }

    #[test]
    fn unportable_constructs_skip_postgres_only() {
        for p in [
            r"\p{L}+",
            r"(?P<cc>[A-Z]{2})",
            r"(?i)abc",
            r"[a-z--q]",
            r"[\D]",
        ] {
            let translated = translate(p).unwrap();
            assert!(translated.postgres.is_err(), "{p} should not be portable");
            regex::Regex::new(&translated.rust).expect("rust form compiles");
        }
    }

    #[test]
    fn patterns_the_rust_engine_rejects_are_errors() {
        for p in [r"(?=a)b", r"(a)\1", r"(?<!x)y", "[a-"] {
            assert!(translate(p).is_err(), "{p} must be rejected");
        }
    }
}
