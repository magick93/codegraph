//! A stand-in for the Hyperdrive query cache (issues #1082, #1106): the
//! rule Hyperdrive uses to decide what it caches, a reader for the SQL a
//! rendered Rust file sends, and a client that caches reads the same way.

#![allow(dead_code)]

use std::collections::HashMap;

use tokio_postgres::types::Type;

/// Every SQL string literal in rendered Rust source (the reading rules of
/// `webhook_dispatch_pgmq_tests::pgmq_statements`: comments skipped, `\"`
/// and backslash-newline continuations read as the compiler reads them).
pub fn sql_statements(rendered: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let (mut in_string, mut in_char, mut skip_leading_ws) = (false, false, false);
    for line in rendered.lines() {
        let mut chars = line.chars().peekable();
        if in_string && skip_leading_ws {
            while matches!(chars.peek(), Some(' ' | '\t')) {
                chars.next();
            }
            skip_leading_ws = false;
        }
        while let Some(ch) = chars.next() {
            if in_char {
                if ch == '\\' {
                    chars.next();
                } else if ch == '\'' {
                    in_char = false;
                }
                continue;
            }
            if !in_string && ch == '/' && chars.peek() == Some(&'/') {
                break;
            }
            if in_string && ch == '\\' {
                match chars.next() {
                    Some('"') => current.push('"'),
                    Some('\\') => current.push('\\'),
                    Some(other) => {
                        current.push('\\');
                        current.push(other);
                    }
                    None => skip_leading_ws = true,
                }
                continue;
            }
            if ch == '"' {
                if in_string {
                    in_string = false;
                    let text = std::mem::take(&mut current);
                    let head = text.trim_start().to_ascii_uppercase();
                    if ["SELECT ", "INSERT ", "UPDATE ", "DELETE ", "WITH "]
                        .iter()
                        .any(|k| head.starts_with(k))
                    {
                        statements.push(text);
                    }
                } else {
                    in_string = true;
                }
                continue;
            }
            if !in_string && ch == '\'' {
                // `'x'` and `'\n'` are characters; `'static` is a lifetime.
                let mut ahead = chars.clone();
                let first = ahead.next();
                in_char = first == Some('\\') || ahead.next() == Some('\'');
                continue;
            }
            if in_string {
                current.push(ch);
            }
        }
    }
    statements
}

/// The stand-in's model of Hyperdrive's rule: a statement is cached when it
/// is a read (not a write by its leading keyword) and its text names none of
/// PostgreSQL's STABLE/VOLATILE functions. Text matching, as Hyperdrive does
/// it, so `pgmq.read(..)` — a write hidden in a SELECT — is cached.
pub fn hyperdrive_would_cache(sql: &str) -> bool {
    let upper = sql.to_ascii_uppercase();
    let head = upper.trim_start();
    if !(head.starts_with("SELECT ") || head.starts_with("WITH ")) {
        return false;
    }
    const UNCACHEABLE: &[&str] = &[
        "NOW()",
        "CURRENT_TIMESTAMP",
        "CURRENT_DATE",
        "CURRENT_TIME",
        "LOCALTIMESTAMP",
        "CLOCK_TIMESTAMP(",
        "STATEMENT_TIMESTAMP(",
        "RANDOM(",
        "LASTVAL(",
        "CURRVAL(",
        "NEXTVAL(",
        "GEN_RANDOM_UUID(",
    ];
    !UNCACHEABLE.iter().any(|f| upper.contains(f))
}

/// A client that caches reads by text + parameters, as Hyperdrive does
/// within one `max_age` (the whole replay runs inside one).
pub struct Replay {
    pub client: tokio_postgres::Client,
    pub cache: Option<HashMap<String, Vec<tokio_postgres::Row>>>,
}

impl Replay {
    pub async fn query(
        &mut self,
        sql: &str,
        key: String,
        params: &[(&(dyn tokio_postgres::types::ToSql + Sync), Type)],
    ) -> Vec<tokio_postgres::Row> {
        let cacheable = hyperdrive_would_cache(sql);
        if let (true, Some(cache)) = (cacheable, self.cache.as_ref()) {
            let cache_key = format!("{sql}|{key}");
            if let Some(rows) = cache.get(&cache_key) {
                return rows.clone();
            }
        }
        let rows = self
            .client
            .query_typed(sql, params)
            .await
            .unwrap_or_else(|e| panic!("`{sql}` failed: {e:?}"));
        if let (true, Some(cache)) = (cacheable, self.cache.as_mut()) {
            cache.insert(format!("{sql}|{key}"), rows.clone());
        }
        rows
    }
}
