//! Usage scans over emitted Rust source.
//!
//! Rust emitters that build a file body first and its `use` list second ask
//! these helpers which imports the body actually needs, so the generated
//! file imports exactly what it uses (an unused import is a compiler
//! warning in the consumer's build). The scans are textual and
//! conservative: a name that appears in a comment or string keeps its
//! import, which costs a warning but never a compile error.

/// Whether `ident` occurs in `code` as a whole identifier that is NOT the
/// tail of a qualified path (`sea_orm::Statement` needs no import).
pub fn uses_ident(code: &str, ident: &str) -> bool {
    let is_ident_char = |c: char| c.is_ascii_alphanumeric() || c == '_';
    code.match_indices(ident).any(|(at, _)| {
        let before = &code[..at];
        let after = code[at + ident.len()..].chars().next();
        let boundary_before = !before.chars().next_back().is_some_and(is_ident_char);
        let boundary_after = !after.is_some_and(is_ident_char);
        boundary_before && boundary_after && !before.ends_with("::")
    })
}

/// Whether `code` calls any of `methods` with method-call syntax
/// (`.name(` or `.name::<`).
pub fn calls_any(code: &str, methods: &[&str]) -> bool {
    methods.iter().any(|method| {
        code.contains(&format!(".{method}(")) || code.contains(&format!(".{method}::<"))
    })
}

/// Drops the top-level `use` items of `source` that the rest of the file
/// never names, for items `prunable` accepts (by their imported name).
///
/// Only callers that know the candidate names are TYPES, modules or
/// functions may accept them: a trait is used through method resolution
/// and never named, so pruning one would break the build. A `use` line
/// left without items is removed whole; anything this pass does not
/// understand (multi-line groups, nested braces, globs, attributes on the
/// item) is kept verbatim.
pub fn prune_unused_imports(source: &str, prunable: impl Fn(&str) -> bool) -> String {
    prune_imports_by(source, |name, rest| {
        !prunable(name) || uses_ident(rest, name)
    })
}

/// [`prune_unused_imports`] with the usage decision supplied: `keep(name,
/// rest)` answers whether the import binding `name` is used by `rest` (the
/// file without its `use` lines). Callers use it for a trait whose method
/// calls they can recognise (`IntoResponse` ⇐ `.into_response()`).
pub fn prune_imports_by(source: &str, keep: impl Fn(&str, &str) -> bool) -> String {
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    // The text the imports are checked against: every non-`use` line.
    let rest: String = lines
        .iter()
        .filter(|line| parse_use_line(line).is_none())
        .copied()
        .collect();
    let mut out = String::with_capacity(source.len());
    for (index, line) in lines.iter().enumerate() {
        let after_attribute = index > 0 && lines[index - 1].trim_start().starts_with("#[");
        let Some(parsed) = parse_use_line(line).filter(|_| !after_attribute) else {
            out.push_str(line);
            continue;
        };
        // A block-scoped `use` (indented, inside a fn) is visible only to the
        // rest of its enclosing block.
        let scope;
        let scope_text: &str = if parsed.indent.is_empty() {
            &rest
        } else {
            scope = enclosing_block_rest(&lines[index + 1..]);
            &scope
        };
        let kept: Vec<&UseItem> = parsed
            .items
            .iter()
            .filter(|item| keep(item.name, scope_text))
            .collect();
        if kept.len() == parsed.items.len() {
            out.push_str(line);
        } else if kept.is_empty() {
            continue;
        } else if kept.len() == 1 && parsed.grouped {
            out.push_str(&format!(
                "{}use {}{};\n",
                parsed.indent, parsed.prefix, kept[0].text
            ));
        } else {
            let items = kept
                .iter()
                .map(|item| item.text)
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "{}use {}{{{items}}};\n",
                parsed.indent, parsed.prefix
            ));
        }
    }
    out
}

/// The lines after a block-scoped `use`, up to the brace that closes its
/// block (string and char literals are skipped when counting braces), with
/// nested `use` lines left out.
fn enclosing_block_rest(lines: &[&str]) -> String {
    enclosing_block_rest_from(lines, 0)
}

/// [`enclosing_block_rest`] when the statement before `lines` left
/// `depth` braces open (a multi-line `let x = f(|y| {`).
fn enclosing_block_rest_from(lines: &[&str], depth: i64) -> String {
    let mut depth = depth;
    let mut out = String::new();
    for line in lines {
        if parse_use_line(line).is_none() {
            out.push_str(line);
        }
        depth += brace_balance(line);
        if depth < 0 {
            break;
        }
    }
    out
}

/// `{` minus `}` on one line, outside string and char literals.
fn brace_balance(line: &str) -> i64 {
    let mut balance = 0;
    let mut chars = line.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '\'' => {
                // A char literal ('{', '\''): skip it; a lifetime has no
                // closing quote within two characters.
                let mut ahead = chars.clone();
                let first = ahead.next();
                let second = ahead.next();
                if first == Some('\\') {
                    chars.next();
                    chars.next();
                    chars.next();
                } else if second == Some('\'') {
                    chars.next();
                    chars.next();
                }
            }
            '/' if chars.peek() == Some(&'/') => break,
            '{' => balance += 1,
            '}' => balance -= 1,
            _ => {}
        }
    }
    balance
}

/// Whether the import binding `name` is used by `scope`, for imports of
/// generated code: a type, module, function or macro is used when it is
/// named; a trait the generators import is used when it is named or one of
/// its methods is called. Any other trait-looking name (`…Trait`, `…Ext`)
/// counts as used — it is never pruned on a guess.
pub fn generated_import_used(name: &str, scope: &str) -> bool {
    let trait_methods: &[&str] = match name {
        "IntoResponse" => &["into_response"],
        "TransactionTrait" => &["begin", "transaction"],
        "ConnectionTrait" => &[
            "execute",
            "execute_raw",
            "execute_unprepared",
            "query_one",
            "query_all",
            "query_one_raw",
            "query_all_raw",
            "get_database_backend",
        ],
        "PaginatorTrait" => &["paginate", "count", "num_items", "fetch_page"],
        "QueryFilter" => &["filter"],
        "QueryOrder" => &["order_by", "order_by_asc", "order_by_desc"],
        "QuerySelect" => &[
            "limit",
            "offset",
            "select_only",
            "column",
            "columns",
            "group_by",
        ],
        "ActiveModelTrait" => &["insert", "update", "save", "delete"],
        _ if name.ends_with("Trait") || name.ends_with("Ext") => return true,
        // A generated `{Entity}Repository` trait: handlers hold the concrete
        // `{Entity}RepositoryImpl` and call the trait's methods on it.
        _ if name.ends_with("Repository") => {
            // The impl is usually path-qualified (`super::…::{name}Impl`).
            return uses_ident(scope, name) || scope.contains(&format!("{name}Impl"));
        }
        _ => return uses_ident(scope, name),
    };
    uses_ident(scope, name) || calls_any(scope, trait_methods)
}

struct UseItem<'a> {
    /// The item as written (`Name`, `Name as Alias`).
    text: &'a str,
    /// The name it binds in scope.
    name: &'a str,
}

struct UseLine<'a> {
    indent: &'a str,
    /// `a::b::` (up to and including the last `::` before the item/group).
    prefix: &'a str,
    items: Vec<UseItem<'a>>,
    grouped: bool,
}

/// Parses a one-line `use path::Item;` / `use path::{A, B as C};` (an
/// optional `pub ` is not accepted — re-exports are API, never pruned).
fn parse_use_line(line: &str) -> Option<UseLine<'_>> {
    let trimmed_end = line.trim_end();
    let indent_len = trimmed_end.len() - trimmed_end.trim_start().len();
    let indent = &trimmed_end[..indent_len];
    let stmt = trimmed_end[indent_len..]
        .strip_prefix("use ")?
        .strip_suffix(';')?;
    if stmt.contains('*') {
        return None;
    }
    if let Some(open) = stmt.find('{') {
        let inner = stmt[open + 1..].strip_suffix('}')?;
        if inner.contains('{') || inner.contains('}') {
            return None;
        }
        let prefix = &stmt[..open];
        let items = inner
            .split(',')
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(use_item)
            .collect::<Option<Vec<_>>>()?;
        return Some(UseLine {
            indent,
            prefix,
            items,
            grouped: true,
        });
    }
    let split = stmt.rfind("::")? + 2;
    let item = use_item(&stmt[split..])?;
    Some(UseLine {
        indent,
        prefix: &stmt[..split],
        items: vec![item],
        grouped: false,
    })
}

fn use_item(text: &str) -> Option<UseItem<'_>> {
    let name = match text.split_once(" as ") {
        Some((_, alias)) => alias.trim(),
        None => text,
    };
    let valid = !name.is_empty()
        && name != "self"
        && name != "_"
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then_some(UseItem { text, name })
}

/// `expr` without ONE pair of parentheses enclosing all of it: lowered
/// expressions come fully parenthesized, and a parenthesized block tail
/// (`{ (a > b) }`) is an `unused_parens` warning. `(a) && (b)` keeps its
/// parentheses — the first does not enclose the whole expression.
pub fn strip_outer_parens(expr: &str) -> &str {
    let trimmed = expr.trim();
    let Some(inner) = trimmed
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return expr;
    };
    let mut depth = 0i64;
    let mut in_string = false;
    let mut escaped = false;
    for c in inner.chars() {
        if in_string {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return expr;
                }
            }
            _ => {}
        }
    }
    if depth == 0 { inner } else { expr }
}

/// Spells every function parameter and `let` local that its scope never
/// mentions with a leading `_` (Rust's "intentionally unused" spelling).
///
/// Renaming is safe exactly when the name is textually absent from the
/// scope, which is what this checks — a mention in a string or comment
/// keeps the name (a warning, never a broken build). Only simple
/// `name: Type` parameters and `let name =` / `let name: T =` / `let mut
/// name =` locals are considered.
pub fn underscore_unused_bindings(source: &str) -> String {
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    let mut out: Vec<String> = lines.iter().map(|line| (*line).to_string()).collect();
    for index in 0..lines.len() {
        if let Some(name) = let_binding_name(lines[index]) {
            let opened = brace_balance(lines[index]).max(0);
            let rest = enclosing_block_rest_from(&lines[index + 1..], opened);
            let initializer_tail = lines[index].split_once('=').map_or("", |(_, tail)| tail);
            if !uses_ident(&rest, name) && !uses_ident(initializer_tail, name) {
                out[index] = rename_first(&out[index], name);
            }
        }
        if let Some((params_end, body_start)) = signature_span(&lines, index) {
            let body = enclosing_block_rest(&lines[body_start + 1..]);
            for line_index in index..=params_end {
                for name in param_names(lines[line_index]) {
                    if !uses_ident(&body, name) {
                        out[line_index] = rename_param(&out[line_index], name);
                    }
                }
            }
        }
    }
    out.concat()
}

/// The simple name a `let` statement binds, if any.
fn let_binding_name(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("let ")?;
    let rest = rest.strip_prefix("mut ").unwrap_or(rest);
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
    let name = &rest[..end];
    let after = rest[end..].trim_start();
    let simple = !name.is_empty()
        && !name.starts_with('_')
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && (after.starts_with('=') && !after.starts_with("==") || after.starts_with(':'));
    simple.then_some(name)
}

/// For a multi-line `fn name(` signature starting at `start` (parameters
/// one per line), the index of its last parameter line and of the line that
/// opens the body.
fn signature_span(lines: &[&str], start: usize) -> Option<(usize, usize)> {
    let head = lines[start].trim();
    let is_signature = head.ends_with('(')
        && (head.starts_with("fn ")
            || head.starts_with("pub fn ")
            || head.starts_with("async fn ")
            || head.starts_with("pub async fn ")
            || head.starts_with("pub(crate) fn ")
            || head.starts_with("pub(crate) async fn "));
    if !is_signature {
        return None;
    }
    for (offset, line) in lines[start + 1..].iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with(')') {
            let close = start + 1 + offset;
            return trimmed.ends_with('{').then_some((close, close));
        }
    }
    None
}

/// The simple parameter names (`name: Type,`) a signature line declares.
fn param_names(line: &str) -> Vec<&str> {
    let trimmed = line.trim();
    let Some((name, _)) = trimmed.split_once(": ") else {
        return Vec::new();
    };
    let name = name.trim().strip_prefix("mut ").unwrap_or(name.trim());
    let simple = !name.is_empty()
        && !name.starts_with('_')
        && name != "self"
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase());
    if simple { vec![name] } else { Vec::new() }
}

fn rename_first(line: &str, name: &str) -> String {
    let pattern = format!("let {name}");
    let mutable = format!("let mut {name}");
    if line.contains(&mutable) {
        line.replacen(&mutable, &format!("let _{name}"), 1)
    } else {
        line.replacen(&pattern, &format!("let _{name}"), 1)
    }
}

fn rename_param(line: &str, name: &str) -> String {
    let indent_len = line.len() - line.trim_start().len();
    let (indent, rest) = line.split_at(indent_len);
    let rest = rest.strip_prefix("mut ").unwrap_or(rest);
    match rest.strip_prefix(name) {
        Some(tail) => format!("{indent}_{name}{tail}"),
        None => line.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qualified_paths_do_not_count_as_uses() {
        assert!(!uses_ident(
            "let s = sea_orm::Statement::new();",
            "Statement"
        ));
        assert!(uses_ident("let s = Statement::new();", "Statement"));
        assert!(!uses_ident("let s = MyStatement;", "Statement"));
        assert!(!uses_ident("let s = Statements;", "Statement"));
        assert!(uses_ident("(Statement)", "Statement"));
    }

    #[test]
    fn unused_type_imports_are_pruned_and_traits_are_left_alone() {
        let source = "use uuid::Uuid;\nuse axum::extract::{Extension, Path, State};\n\
                      use crate::x::Thing as Other;\nuse sea_orm::TransactionTrait;\n\
                      #[cfg(test)]\nuse a::Unused;\n\nfn f(State(s): State<u8>) {}\n";
        let pruned = prune_unused_imports(source, |name| name != "TransactionTrait");
        assert_eq!(
            pruned,
            "use axum::extract::State;\nuse sea_orm::TransactionTrait;\n\
             #[cfg(test)]\nuse a::Unused;\n\nfn f(State(s): State<u8>) {}\n"
        );
    }

    #[test]
    fn kept_groups_keep_their_braces() {
        let source = "use a::{B, C, D};\nfn f(_: B, _: C) {}\n";
        assert_eq!(
            prune_unused_imports(source, |_| true),
            "use a::{B, C};\nfn f(_: B, _: C) {}\n"
        );
    }

    #[test]
    fn block_scoped_imports_are_checked_against_their_block() {
        let source = "fn a() {\n    use x::Thing;\n    let s = \"}\";\n}\n\
                      fn b() {\n    use x::Thing;\n    let _: Thing = make();\n}\n";
        assert_eq!(
            prune_unused_imports(source, |_| true),
            "fn a() {\n    let s = \"}\";\n}\n\
             fn b() {\n    use x::Thing;\n    let _: Thing = make();\n}\n"
        );
    }

    #[test]
    fn only_an_enclosing_paren_pair_is_stripped() {
        assert_eq!(strip_outer_parens("(a > b)"), "a > b");
        assert_eq!(strip_outer_parens("((a + b) <= c)"), "(a + b) <= c");
        assert_eq!(strip_outer_parens("(a) && (b)"), "(a) && (b)");
        assert_eq!(strip_outer_parens("(s == \")\")"), "s == \")\"");
        assert_eq!(strip_outer_parens("a"), "a");
    }

    #[test]
    fn unused_params_and_locals_take_the_underscore() {
        let source = "pub async fn f(\n    state: AppState,\n    id: Uuid,\n) -> R {\n\
                      \x20   let correlation_id = extract(&state);\n\
                      \x20   let msg = format!(\"{id}\");\n    Err(msg)\n}\n";
        assert_eq!(
            underscore_unused_bindings(source),
            "pub async fn f(\n    state: AppState,\n    id: Uuid,\n) -> R {\n\
             \x20   let _correlation_id = extract(&state);\n\
             \x20   let msg = format!(\"{id}\");\n    Err(msg)\n}\n"
        );
        let unused = "fn g(\n    a: u8,\n    mut b: u8,\n) {\n    let mut c = 1;\n}\n";
        assert_eq!(
            underscore_unused_bindings(unused),
            "fn g(\n    _a: u8,\n    _b: u8,\n) {\n    let _c = 1;\n}\n"
        );
    }

    #[test]
    fn a_multi_line_let_keeps_its_scope_open() {
        let source = "fn f() {\n    let fields = parse().map_err(|m| {\n        err(m)\n    })?;\n\
                      \x20   use_it(fields);\n}\n";
        assert_eq!(underscore_unused_bindings(source), source);
        let paths =
            "async fn h(\n    crate::q::Q(params): crate::q::Q<P>,\n) -> R {\n    g(params)\n}\n";
        assert_eq!(underscore_unused_bindings(paths), paths);
    }

    #[test]
    fn method_calls_are_recognised() {
        assert!(calls_any("q.order_by_asc(c)", &["order_by_asc"]));
        assert!(calls_any("x.collect::<Vec<_>>()", &["collect"]));
        assert!(!calls_any("order_by_asc(c)", &["order_by_asc"]));
    }

    #[test]
    fn a_repository_trait_stays_when_its_impl_is_called() {
        let source = "use super::repository::NoteRepository;\nuse super::repository::OtherRepository;\n\nstruct H { repo: Arc<super::impls::NoteRepositoryImpl> }\nfn f(h: &H) { h.repo.find_by_id(); }\n";
        let pruned = prune_imports_by(source, generated_import_used);
        assert!(
            pruned.contains("use super::repository::NoteRepository;"),
            "{pruned}"
        );
        assert!(!pruned.contains("OtherRepository"), "{pruned}");
    }
}
