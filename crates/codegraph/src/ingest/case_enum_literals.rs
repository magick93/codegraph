//! Qualified enum literals in lowered case conditions (issue #970 §1).
//!
//! The reference lowering (`phero_backend_cmmn::generate_owned`) renders a
//! `when (worker.status == WorkRelationshipStatus.Active)` criterion as the
//! FEEL `worker.status = WorkRelationshipStatus.Active`. In FEEL the enum
//! name is an unbound path, so the right-hand side evaluates to `null` and
//! the sentry can never be satisfied. The case file holds the stored
//! representation of the literal — its *name* (`"Active"`), the same
//! representation the mox bridge ingests (`EnumValue.value = literal.name`).
//!
//! [`resolve_enum_literals`] rewrites every qualified enum literal inside a
//! `{"language": "Feel", "source": ...}` expression of a lowered definition
//! to that quoted name, against the enums of the case's domains model. A
//! qualified uppercase name that is neither a case-file item nor a known enum
//! literal — or an enum literal under an ordering comparison — is refused, so
//! generate and doctor fail by name instead of emitting FEEL that silently
//! evaluates to `null`.
//!
//! The rewrite is textual and touches only the affected `source` strings, so
//! a definition without enum literals keeps its exact bytes (and therefore
//! its definition hash / deployed version).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

/// A refused condition: the offending FEEL source and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumLiteralRefusal {
    /// The FEEL source as the reference lowering emitted it.
    pub source: String,
    /// Why the source cannot be lowered faithfully.
    pub reason: String,
}

/// Enum name → its literal names, gathered from every package of a model.
/// An enum name declared in several packages with different literal sets
/// maps to `None` (ambiguous: a bare `Name.Member` cannot pick one).
#[derive(Debug, Default, Clone)]
pub struct EnumIndex {
    enums: BTreeMap<String, Option<BTreeSet<String>>>,
}

impl EnumIndex {
    /// Index the enums of `model`.
    pub fn of(model: &phero_ir::Model) -> Self {
        let mut index = Self::default();
        for package in &model.packages {
            for def in &package.enums {
                index.insert(
                    &def.name,
                    def.literals.iter().map(|literal| literal.name.clone()),
                );
            }
        }
        index
    }

    /// Record one enum (used by [`EnumIndex::of`] and by tests).
    pub fn insert(&mut self, name: &str, literals: impl IntoIterator<Item = String>) {
        let literals: BTreeSet<String> = literals.into_iter().collect();
        self.enums
            .entry(name.to_string())
            .and_modify(|existing| {
                if existing.as_ref() != Some(&literals) {
                    *existing = None;
                }
            })
            .or_insert(Some(literals));
    }
}

/// Rewrite the qualified enum literals of one lowered definition's FEEL
/// expressions. `Ok(json)` is byte-identical to the input when no
/// expression carries an enum literal.
pub fn resolve_enum_literals(
    definition_json: &str,
    enums: &EnumIndex,
) -> Result<String, EnumLiteralRefusal> {
    let value: Value = serde_json::from_str(definition_json).map_err(|e| EnumLiteralRefusal {
        source: String::new(),
        reason: format!("the lowered definition is not JSON: {e}"),
    })?;
    let items = case_file_items(&value);
    let mut sources = BTreeSet::new();
    collect_feel_sources(&value, &mut sources);
    let mut out = definition_json.to_string();
    for source in sources {
        let rewritten = rewrite_feel(&source, &items, enums)?;
        if rewritten == source {
            continue;
        }
        let old = serde_json::to_string(&source).expect("a string serializes");
        let new = serde_json::to_string(&rewritten).expect("a string serializes");
        // The definitions are pretty-printed (`"source": "..."`); match the
        // compact spelling too so the rewrite does not depend on layout.
        for sep in ["\"source\": ", "\"source\":"] {
            out = out.replace(&format!("{sep}{old}"), &format!("{sep}{new}"));
        }
    }
    Ok(out)
}

/// The case-file item names (`case_file_model.items.*.name`), the roots a
/// condition may navigate from.
fn case_file_items(value: &Value) -> BTreeSet<String> {
    value
        .pointer("/case_file_model/items")
        .and_then(Value::as_object)
        .map(|items| {
            items
                .iter()
                .map(|(key, item)| {
                    item.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(key)
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Every `source` of a `{"language": "Feel", ...}` object, anywhere in the
/// definition.
fn collect_feel_sources(value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if map.get("language").and_then(Value::as_str) == Some("Feel")
                && let Some(source) = map.get("source").and_then(Value::as_str)
            {
                out.insert(source.to_string());
            }
            for child in map.values() {
                collect_feel_sources(child, out);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_feel_sources(child, out);
            }
        }
        _ => {}
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Rewrite one FEEL source: each qualified enum literal becomes its quoted
/// literal name.
pub fn rewrite_feel(
    source: &str,
    items: &BTreeSet<String>,
    enums: &EnumIndex,
) -> Result<String, EnumLiteralRefusal> {
    let refuse = |reason: String| EnumLiteralRefusal {
        source: source.to_string(),
        reason,
    };
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            // Copy a string literal verbatim (FEEL escapes with `\`).
            out.push(c);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                i += 1;
                if chars[i - 1] == '"' {
                    break;
                }
            }
            continue;
        }
        let preceded_by_path = i > 0 && (chars[i - 1] == '.' || is_ident_char(chars[i - 1]));
        if !is_ident_start(c) || preceded_by_path {
            out.push(c);
            i += 1;
            continue;
        }
        // An identifier chain `a.b.c` starting at `i`.
        let start = i;
        let mut segments = Vec::new();
        loop {
            let seg_start = i;
            while i < chars.len() && is_ident_char(chars[i]) {
                i += 1;
            }
            segments.push(chars[seg_start..i].iter().collect::<String>());
            if i + 1 < chars.len() && chars[i] == '.' && is_ident_start(chars[i + 1]) {
                i += 1;
                continue;
            }
            break;
        }
        let root = &segments[0];
        let qualified_upper = segments.len() > 1
            && root.starts_with(|c: char| c.is_ascii_uppercase())
            && !items.contains(root);
        if !qualified_upper {
            out.extend(&chars[start..i]);
            continue;
        }
        let Some(entry) = enums.enums.get(root) else {
            return Err(refuse(format!(
                "`{}` is not a case-file item or a known enum, so FEEL reads it as null",
                segments.join(".")
            )));
        };
        let Some(literals) = entry else {
            return Err(refuse(format!(
                "enum `{root}` is declared more than once with different literals; \
                 `{}` is ambiguous",
                segments.join(".")
            )));
        };
        if segments.len() != 2 {
            return Err(refuse(format!(
                "`{}` navigates below an enum literal",
                segments.join(".")
            )));
        }
        let literal = &segments[1];
        if !literals.contains(literal) {
            return Err(refuse(format!(
                "enum `{root}` has no literal `{literal}` (known: {})",
                literals.iter().cloned().collect::<Vec<_>>().join(", ")
            )));
        }
        if ordering_neighbour(&chars, start, i) {
            return Err(refuse(format!(
                "`{root}.{literal}` is compared by order; enum literals support only \
                 `==` / `!=`"
            )));
        }
        out.push('"');
        out.push_str(literal);
        out.push('"');
    }
    Ok(out)
}

/// `true` when the token spanning `start..end` sits directly beside an
/// ordering operator (`<`, `>`, `<=`, `>=`).
fn ordering_neighbour(chars: &[char], start: usize, end: usize) -> bool {
    let before = chars[..start].iter().rev().find(|c| !c.is_whitespace());
    let after = chars[end..].iter().find(|c| !c.is_whitespace());
    let ordering = |c: Option<&char>| matches!(c, Some('<' | '>'));
    // `>=`/`<=` before the token end in `=`; look one further back.
    let before_eq = {
        let mut rest = chars[..start].iter().rev().filter(|c| !c.is_whitespace());
        matches!((rest.next(), rest.next()), (Some('='), Some('<' | '>')))
    };
    ordering(before) || ordering(after) || before_eq
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> EnumIndex {
        let mut index = EnumIndex::default();
        index.insert(
            "WorkRelationshipStatus",
            ["Pending", "Active", "Ended"].map(String::from),
        );
        index
    }

    fn items() -> BTreeSet<String> {
        ["worker".to_string()].into_iter().collect()
    }

    #[test]
    fn rewrites_a_qualified_literal_to_its_name() {
        let out = rewrite_feel(
            "worker.status = WorkRelationshipStatus.Active",
            &items(),
            &index(),
        )
        .unwrap();
        assert_eq!(out, "worker.status = \"Active\"");
    }

    #[test]
    fn leaves_navigation_strings_and_keywords_alone() {
        let source = "(worker.status != \"WorkRelationshipStatus.Active\") and count(worker) > 0";
        assert_eq!(rewrite_feel(source, &items(), &index()).unwrap(), source);
    }

    #[test]
    fn refuses_an_unknown_literal() {
        let err = rewrite_feel(
            "worker.status = WorkRelationshipStatus.Retired",
            &items(),
            &index(),
        )
        .unwrap_err();
        assert!(err.reason.contains("no literal `Retired`"), "{err:?}");
    }

    #[test]
    fn refuses_an_unbound_qualified_name() {
        let err = rewrite_feel("worker.status = Nope.Active", &items(), &index()).unwrap_err();
        assert!(err.reason.contains("not a case-file item"), "{err:?}");
    }

    #[test]
    fn refuses_an_ordering_comparison() {
        for source in [
            "worker.status > WorkRelationshipStatus.Active",
            "worker.status >= WorkRelationshipStatus.Active",
            "WorkRelationshipStatus.Active < worker.status",
        ] {
            let err = rewrite_feel(source, &items(), &index()).unwrap_err();
            assert!(
                err.reason.contains("compared by order"),
                "{source}: {err:?}"
            );
        }
    }

    #[test]
    fn definition_without_literals_keeps_its_bytes() {
        let json = "{\n  \"case_file_model\": {\"items\": {\"worker\": {\"name\": \"worker\"}}},\n  \"if_part\": {\n    \"language\": \"Feel\",\n    \"source\": \"worker = {}\"\n  }\n}";
        assert_eq!(resolve_enum_literals(json, &index()).unwrap(), json);
    }

    #[test]
    fn definition_with_a_literal_is_rewritten_in_place() {
        let json = "{\n  \"case_file_model\": {\"items\": {\"worker\": {\"name\": \"worker\"}}},\n  \"if_part\": {\n    \"language\": \"Feel\",\n    \"source\": \"worker.status = WorkRelationshipStatus.Active\"\n  }\n}";
        let out = resolve_enum_literals(json, &index()).unwrap();
        assert!(
            out.contains(r#""source": "worker.status = \"Active\"""#),
            "{out}"
        );
    }
}
