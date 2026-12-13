//! Read the annotated statements of a generated cornucopia query file
//! (`queries/{domain}/{table}.sql`) so a runtime gate can execute the
//! EMITTED SQL directly (issues #781, #1061).

use std::collections::BTreeMap;

/// One `--! name (params) : (types)` block from a cornucopia query file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmittedQuery {
    /// The annotation's parameter list (`source_id` or `source_ids`).
    pub params: String,
    /// The statement body: comment lines and the terminating `;` stripped,
    /// `:param` placeholders NOT yet substituted.
    pub body: String,
}

/// Parse every annotated query in a generated `queries/{domain}/{table}.sql`
/// file.
///
/// The cornucopia contract is one `--!` header per statement, an optional
/// `---` doc line per parameter-ish description, then the SQL terminated by
/// `;`. The body is a single statement (asserted here), so "collect until the
/// first line whose trimmed form ends with `;`" is exact.
pub fn parse_emitted_queries(sql: &str) -> BTreeMap<String, EmittedQuery> {
    let mut out = BTreeMap::new();
    let mut lines = sql.lines();
    while let Some(line) = lines.next() {
        let Some(rest) = line.strip_prefix("--! ") else {
            continue;
        };
        let (name, signature) = rest
            .split_once(' ')
            .unwrap_or_else(|| panic!("annotation has no signature: {line}"));
        let signature = signature.trim_start();
        // A parameterless query annotates only the row shape (`--! name :
        // (count)`); everything else lists `(params)` first.
        let params = if let Some(rest) = signature.strip_prefix('(') {
            rest.split_once(')')
                .map(|(params, _)| params.trim().to_string())
                .unwrap_or_else(|| panic!("annotation has no parameter list: {line}"))
        } else {
            String::new()
        };
        let mut body: Vec<String> = Vec::new();
        let mut terminated = false;
        for raw in lines.by_ref() {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with("---") {
                continue;
            }
            body.push(trimmed.to_string());
            if trimmed.ends_with(';') {
                terminated = true;
                break;
            }
        }
        assert!(terminated, "query {name} is not terminated by `;`");
        let body = body.join("\n");
        let body = body
            .strip_suffix(';')
            .unwrap_or_else(|| panic!("query {name} lost its `;`"))
            .to_string();
        let previous = out.insert(name.to_string(), EmittedQuery { params, body });
        assert!(
            previous.is_none(),
            "query {name} is declared twice in one file"
        );
    }
    out
}

/// Panic if `sql` still carries a named placeholder (`:name` not followed by
/// a second colon of a cast).
pub fn assert_no_placeholders(sql: &str) {
    let mut chars = sql.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch != ':' {
            continue;
        }
        match chars.peek().map(|(_, next)| *next) {
            // `::` opens a cast — consume the second colon so it is not
            // re-examined as a placeholder opener.
            Some(':') => {
                chars.next();
            }
            _ => {
                panic!("unsubstituted placeholder in the emitted statement at byte {index}: {sql}")
            }
        }
    }
}
