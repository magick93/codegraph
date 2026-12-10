//! Schema evolution and drift detection for the phased migration apply
//! (issue #990).
//!
//! `CREATE TABLE IF NOT EXISTS` builds a database but never evolves one: on a
//! database migrated by an older release, every existing table keeps its old
//! shape. This module closes that gap without any SQL type normalisation of
//! its own — Postgres derives the *declared* shape:
//!
//! 1. every generated `CREATE TABLE` block is parsed out of the migration
//!    files ([`parse_create_tables`]);
//! 2. in ONE psql session, each body is replayed as `CREATE TEMP TABLE
//!    pg_temp.<same name> (<body>)` and the catalog rows of the temp table
//!    (declared) and of the live table are printed side by side
//!    ([`inspect`]). Using the same table name makes Postgres derive the same
//!    automatic constraint names;
//! 3. [`diff_table`] turns the two shapes into *additive* changes (new
//!    columns, new/changed CHECK/UNIQUE constraints, relaxed or tightened
//!    nullability, defaults) and *refusals* (stale columns, type changes):
//!    destructive changes are never applied implicitly — the refusal carries
//!    the SQL a consumer should hand-write.
//!
//! The FK phase is made idempotent per statement ([`render_fk_script`]) and
//! [`missing_fks`] verifies every declared FK exists afterwards.

use std::collections::{BTreeMap, BTreeSet};

use crate::db::{SCRIPT_FIELD_SEP, psql_script_capture};
use crate::error::OpsResult;
use crate::pg::PgTarget;

/// Marker line every generated table migration carries (`table.tera`). Only
/// files with it are evolved / drift-checked: hand-maintained platform files
/// (workflow, cases, api keys, basejump) evolve themselves with explicit
/// `ADD COLUMN IF NOT EXISTS` / `ALTER` statements.
pub const GENERATED_TABLE_MARKER: &str = "-- Table: ";

/// Marker the per-FK `DO` blocks raise (as a WARNING) when an FK cannot be
/// added: `codegraph_fk_failed|<constraint>|<error>`.
const FK_FAILED_MARKER: &str = "codegraph_fk_failed|";

/// Marker raised when a declared table body cannot be replayed as a temp
/// table: `codegraph_decl_failed|<index>|<error>`.
const DECL_FAILED_MARKER: &str = "codegraph_decl_failed|";

/// A `CREATE TABLE` block declared by a migration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredTable {
    /// Schema, unquoted (`public` when unqualified).
    pub schema: String,
    /// Table name, unquoted.
    pub table: String,
    /// The column/constraint list between the outer parentheses, with inline
    /// `REFERENCES` clauses and table-level FOREIGN KEY constraints removed
    /// (temp tables cannot reference permanent ones; FKs are checked
    /// separately).
    pub body: String,
    /// The migration file it was declared in (basename), for messages.
    pub source: String,
}

impl DeclaredTable {
    /// `schema.table` for messages.
    pub fn display(&self) -> String {
        format!("{}.{}", self.schema, self.table)
    }

    /// `"schema"."table"` for SQL.
    pub fn qualified(&self) -> String {
        format!("{}.{}", quote_ident(&self.schema), quote_ident(&self.table))
    }
}

/// One FK statement of the FK phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FkDecl {
    /// The table as written in the statement (`hr."order"`), usable as a
    /// `to_regclass` argument. `None` when the line could not be parsed.
    pub table: Option<String>,
    /// Constraint name, unquoted. `None` when the line could not be parsed.
    pub name: Option<String>,
    /// The `ALTER TABLE … ADD CONSTRAINT … FOREIGN KEY …;` statement.
    pub statement: String,
}

impl FkDecl {
    /// Label for messages: `table fk_name`, or the statement when unparsed.
    pub fn label(&self) -> String {
        match (&self.table, &self.name) {
            (Some(t), Some(n)) => format!("{t} {n}"),
            _ => self.statement.trim().to_string(),
        }
    }
}

/// One column of a table shape, as Postgres reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnShape {
    pub name: String,
    /// `format_type(atttypid, atttypmod)`.
    pub ty: String,
    pub not_null: bool,
    /// `pg_get_expr` of the default (or of the generation expression).
    pub default: Option<String>,
    /// A `GENERATED ALWAYS AS (…) STORED` column.
    pub generated: bool,
}

/// One CHECK / UNIQUE / PRIMARY KEY / EXCLUDE constraint of a table shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstraintShape {
    pub name: String,
    /// `pg_constraint.contype` (`c`, `u`, `p`, `x`).
    pub kind: String,
    /// `pg_get_constraintdef`.
    pub def: String,
}

/// Columns (in attnum order) and non-FK constraints of a table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableShape {
    pub columns: Vec<ColumnShape>,
    pub constraints: Vec<ConstraintShape>,
}

/// An additive, non-destructive change the harness applies itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// `schema.table`.
    pub table: String,
    /// What the change does, e.g. `add column awe_amount (numeric)`.
    pub what: String,
    /// The SQL applying it (one statement).
    pub sql: String,
    /// Why it may fail, e.g. a NOT NULL column without a default.
    pub hint: Option<String>,
}

/// A difference the harness refuses to resolve implicitly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// `schema.table`.
    pub table: String,
    /// What differs.
    pub what: String,
    /// The SQL the consumer should review and hand-write.
    pub suggestion: String,
}

/// The diff of one table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableDiff {
    pub changes: Vec<Change>,
    pub refusals: Vec<Refusal>,
}

/// Declared-vs-live comparison of every declared table.
#[derive(Debug, Clone, Default)]
pub struct DriftReport {
    /// Number of declared tables compared.
    pub tables_checked: usize,
    /// Additive changes still to apply.
    pub changes: Vec<Change>,
    /// Destructive differences, never applied.
    pub refusals: Vec<Refusal>,
    /// Declared tables absent from the live database.
    pub missing_tables: Vec<String>,
    /// Declared tables whose body Postgres rejected (`table: error`).
    pub undeclarable: Vec<String>,
    /// Declared FKs absent from the live database.
    pub missing_fks: Vec<String>,
}

impl DriftReport {
    /// True when the live schema matches the declaration.
    pub fn is_clean(&self) -> bool {
        self.changes.is_empty()
            && self.refusals.is_empty()
            && self.missing_tables.is_empty()
            && self.undeclarable.is_empty()
            && self.missing_fks.is_empty()
    }

    /// Number of differences.
    pub fn issue_count(&self) -> usize {
        self.changes.len()
            + self.refusals.len()
            + self.missing_tables.len()
            + self.undeclarable.len()
            + self.missing_fks.len()
    }

    /// One line per difference, for the drift-check failure message.
    pub fn render(&self) -> String {
        let mut out = Vec::new();
        for t in &self.missing_tables {
            out.push(format!("  {t}: table missing"));
        }
        for u in &self.undeclarable {
            out.push(format!(
                "  {u} (the declared table body could not be evaluated)"
            ));
        }
        for c in &self.changes {
            let hint = c
                .hint
                .as_deref()
                .map(|h| format!(" — {h}"))
                .unwrap_or_default();
            out.push(format!("  {}: {} not applied{hint}", c.table, c.what));
        }
        for r in &self.refusals {
            out.push(format!(
                "  {}: {} — destructive changes are never applied implicitly; \
                 review and add a hand-written migration: {}",
                r.table, r.what, r.suggestion
            ));
        }
        for f in &self.missing_fks {
            out.push(format!("  FK missing: {f}"));
        }
        out.join("\n")
    }
}

// ---------------------------------------------------------------------------
// SQL text scanning
// ---------------------------------------------------------------------------

/// If `s[i..]` starts a string literal, quoted identifier, dollar-quoted
/// string or comment, return the index just past it.
fn skip_literal(s: &[u8], i: usize) -> Option<usize> {
    let c = *s.get(i)?;
    match c {
        b'\'' | b'"' => {
            let mut j = i + 1;
            while j < s.len() {
                if s[j] == c {
                    if s.get(j + 1) == Some(&c) {
                        j += 2;
                        continue;
                    }
                    return Some(j + 1);
                }
                j += 1;
            }
            Some(s.len())
        }
        b'-' if s.get(i + 1) == Some(&b'-') => {
            let end = s[i..].iter().position(|&b| b == b'\n').map(|p| i + p);
            Some(end.unwrap_or(s.len()))
        }
        b'/' if s.get(i + 1) == Some(&b'*') => {
            let rest = &s[i + 2..];
            let end = rest.windows(2).position(|w| w == b"*/");
            Some(end.map(|p| i + 2 + p + 2).unwrap_or(s.len()))
        }
        b'$' => {
            // $tag$ … $tag$ where tag is empty or an identifier not starting
            // with a digit (a `$1` placeholder is not a dollar quote).
            let mut j = i + 1;
            while j < s.len() && (s[j].is_ascii_alphanumeric() || s[j] == b'_') {
                j += 1;
            }
            if s.get(j) != Some(&b'$') {
                return None;
            }
            if j > i + 1 && s[i + 1].is_ascii_digit() {
                return None;
            }
            let tag = &s[i..=j];
            let body = &s[j + 1..];
            let end = body.windows(tag.len()).position(|w| w == tag);
            Some(end.map(|p| j + 1 + p + tag.len()).unwrap_or(s.len()))
        }
        _ => None,
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// True when `s[i..]` starts with the keyword `kw` (ASCII case-insensitive)
/// on word boundaries.
fn keyword_at(s: &[u8], i: usize, kw: &str) -> bool {
    let k = kw.as_bytes();
    if i + k.len() > s.len() || !s[i..i + k.len()].eq_ignore_ascii_case(k) {
        return false;
    }
    let before_ok = i == 0 || !is_ident_byte(s[i - 1]);
    let after_ok = s.get(i + k.len()).is_none_or(|&b| !is_ident_byte(b));
    before_ok && after_ok
}

fn skip_ws(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && s[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Skip a sequence of whitespace-separated keywords (`IF NOT EXISTS`);
/// returns the index after them, or `None` if they do not all match.
fn skip_keywords(s: &[u8], i: usize, kws: &[&str]) -> Option<usize> {
    let mut j = i;
    for kw in kws {
        j = skip_ws(s, j);
        if !keyword_at(s, j, kw) {
            return None;
        }
        j += kw.len();
    }
    Some(j)
}

/// Parse one identifier at `i` (quoted or bare; bare ones fold to lower
/// case). Returns the name and the index after it.
fn parse_ident(s: &[u8], i: usize) -> Option<(String, usize)> {
    if s.get(i) == Some(&b'"') {
        let end = skip_literal(s, i)?;
        let raw = std::str::from_utf8(&s[i + 1..end.saturating_sub(1)]).ok()?;
        return Some((raw.replace("\"\"", "\""), end));
    }
    let mut j = i;
    while j < s.len() && is_ident_byte(s[j]) {
        j += 1;
    }
    if j == i {
        return None;
    }
    let raw = std::str::from_utf8(&s[i..j]).ok()?;
    Some((raw.to_ascii_lowercase(), j))
}

/// Parse `[schema.]name` at `i`: `(schema, name, end)` with schema defaulting
/// to `public`.
fn parse_qualified(s: &[u8], i: usize) -> Option<(String, String, usize)> {
    let (first, j) = parse_ident(s, i)?;
    if s.get(j) == Some(&b'.') {
        let (second, k) = parse_ident(s, j + 1)?;
        Some((first, second, k))
    } else {
        Some(("public".to_string(), first, j))
    }
}

/// Index of the `)` matching the `(` at `open`, skipping literals.
fn matching_paren(s: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < s.len() {
        if let Some(next) = skip_literal(s, i) {
            i = next;
            continue;
        }
        match s[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Split at top-level commas (outside parentheses and literals).
fn split_top_level(body: &str) -> Vec<String> {
    let s = body.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < s.len() {
        if let Some(next) = skip_literal(s, i) {
            i = next;
            continue;
        }
        match s[i] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(body[start..i].to_string());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(body[start..].to_string());
    parts
}

/// Strip comment-only content so an element made of comments/whitespace is
/// recognised as empty.
fn strip_comments(element: &str) -> String {
    let s = element.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    let mut last = 0usize;
    while i < s.len() {
        let is_comment = (s[i] == b'-' && s.get(i + 1) == Some(&b'-'))
            || (s[i] == b'/' && s.get(i + 1) == Some(&b'*'));
        if let Some(next) = skip_literal(s, i) {
            if is_comment {
                out.push_str(&element[last..i]);
                out.push(' ');
                last = next;
            }
            i = next;
            continue;
        }
        i += 1;
    }
    out.push_str(&element[last..]);
    out
}

/// Remove an inline `REFERENCES target [(cols)] [ON DELETE …] [ON UPDATE …]
/// [MATCH …] [[NOT] DEFERRABLE] [INITIALLY …]` clause from a column
/// definition.
fn strip_references(element: &str) -> String {
    let s = element.as_bytes();
    let mut i = 0usize;
    while i < s.len() {
        if let Some(next) = skip_literal(s, i) {
            i = next;
            continue;
        }
        if s[i] == b'(' {
            i = matching_paren(s, i).map(|p| p + 1).unwrap_or(s.len());
            continue;
        }
        if keyword_at(s, i, "REFERENCES") {
            let mut j = skip_ws(s, i + "REFERENCES".len());
            if let Some((_, _, end)) = parse_qualified(s, j) {
                j = end;
            }
            let k = skip_ws(s, j);
            if s.get(k) == Some(&b'(') {
                j = matching_paren(s, k).map(|p| p + 1).unwrap_or(s.len());
            }
            const ACTIONS: &[&[&str]] = &[
                &["NO", "ACTION"],
                &["SET", "NULL"],
                &["SET", "DEFAULT"],
                &["CASCADE"],
                &["RESTRICT"],
            ];
            loop {
                let mut advanced = None;
                for on in [&["ON", "DELETE"][..], &["ON", "UPDATE"][..]] {
                    if let Some(after_on) = skip_keywords(s, j, on) {
                        for action in ACTIONS {
                            if let Some(after) = skip_keywords(s, after_on, action) {
                                advanced = Some(after);
                                break;
                            }
                        }
                    }
                }
                for kws in [
                    &["MATCH", "FULL"][..],
                    &["MATCH", "SIMPLE"][..],
                    &["MATCH", "PARTIAL"][..],
                    &["NOT", "DEFERRABLE"][..],
                    &["DEFERRABLE"][..],
                    &["INITIALLY", "DEFERRED"][..],
                    &["INITIALLY", "IMMEDIATE"][..],
                ] {
                    if advanced.is_none() {
                        advanced = skip_keywords(s, j, kws);
                    }
                }
                match advanced {
                    Some(after) => j = after,
                    None => break,
                }
            }
            return format!("{}{}", &element[..i], strip_references(&element[j..]));
        }
        i += 1;
    }
    element.to_string()
}

/// True for a table-level FOREIGN KEY constraint element.
fn is_table_fk_element(element: &str) -> bool {
    let s = element.trim().as_bytes();
    if keyword_at(s, 0, "FOREIGN") {
        return true;
    }
    if keyword_at(s, 0, "CONSTRAINT") {
        let j = skip_ws(s, "CONSTRAINT".len());
        if let Some((_, end)) = parse_ident(s, j) {
            return skip_keywords(s, end, &["FOREIGN", "KEY"]).is_some();
        }
    }
    false
}

/// The body a temp table can be created from: FK constraints and inline
/// `REFERENCES` removed, comments dropped.
fn temp_table_body(body: &str) -> String {
    split_top_level(body)
        .into_iter()
        .map(|e| strip_comments(&e))
        .filter(|e| !e.trim().is_empty() && !is_table_fk_element(e))
        .map(|e| strip_references(&e).trim().to_string())
        .collect::<Vec<_>>()
        .join(",\n    ")
}

/// Every `CREATE TABLE [IF NOT EXISTS] <name> ( … );` block in `content`.
/// Blocks with a trailing clause before the `;` (`PARTITION BY`, `INHERITS`,
/// `WITH`) are not returned. `source` labels the file in messages.
pub fn parse_create_tables(content: &str, source: &str) -> Vec<DeclaredTable> {
    let s = content.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < s.len() {
        if let Some(next) = skip_literal(s, i) {
            i = next;
            continue;
        }
        if !keyword_at(s, i, "CREATE") {
            i += 1;
            continue;
        }
        let Some(mut j) = skip_keywords(s, i, &["CREATE", "TABLE"]) else {
            i += 1;
            continue;
        };
        if let Some(after) = skip_keywords(s, j, &["IF", "NOT", "EXISTS"]) {
            j = after;
        }
        j = skip_ws(s, j);
        let Some((schema, table, end)) = parse_qualified(s, j) else {
            i = j.max(i + 1);
            continue;
        };
        let open = skip_ws(s, end);
        if s.get(open) != Some(&b'(') {
            i = open.max(i + 1);
            continue;
        }
        let Some(close) = matching_paren(s, open) else {
            break;
        };
        let after = skip_ws(s, close + 1);
        if s.get(after) == Some(&b';') || after >= s.len() {
            out.push(DeclaredTable {
                schema,
                table,
                body: temp_table_body(&content[open + 1..close]),
                source: source.to_string(),
            });
        }
        i = close + 1;
    }
    out
}

/// The declaration to evolve and drift-check each table against, from every
/// `CREATE TABLE` block of the phase-1 files in apply order, each flagged
/// with whether its file is a generated table file.
///
/// A table can be created by more than one file (a code list's
/// `*_codelist.sql` and its generated table file both `CREATE TABLE IF NOT
/// EXISTS` it). On a fresh build the FIRST block creates the table and the
/// later ones are no-ops, so the first block IS the declared shape. Only
/// tables with at least one generated block are returned: hand-maintained
/// platform tables evolve themselves with explicit `ALTER` statements.
pub fn effective_declarations(blocks: Vec<(DeclaredTable, bool)>) -> Vec<DeclaredTable> {
    let generated: BTreeSet<(String, String)> = blocks
        .iter()
        .filter(|(_, g)| *g)
        .map(|(t, _)| (t.schema.clone(), t.table.clone()))
        .collect();
    let mut seen = BTreeSet::new();
    blocks
        .into_iter()
        .map(|(t, _)| t)
        .filter(|t| {
            let key = (t.schema.clone(), t.table.clone());
            generated.contains(&key) && seen.insert(key)
        })
        .collect()
}

/// `(schema, table, column)` of every `ALTER TABLE <t> ADD COLUMN [IF NOT
/// EXISTS] <c>` anywhere in `content` (including inside `DO` blocks). These
/// columns are declared by a later statement rather than the `CREATE TABLE`
/// body (FTS, embeddings, RLS user scope), so they are not stale.
pub fn parse_added_columns(content: &str) -> Vec<(String, String, String)> {
    let s = content.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < s.len() {
        let Some(mut j) =
            skip_keywords(s, i, &["ALTER", "TABLE"]).filter(|_| keyword_at(s, i, "ALTER"))
        else {
            i += 1;
            continue;
        };
        for kws in [&["IF", "EXISTS"][..], &["ONLY"][..]] {
            if let Some(after) = skip_keywords(s, j, kws) {
                j = after;
            }
        }
        j = skip_ws(s, j);
        let Some((schema, table, end)) = parse_qualified(s, j) else {
            i += 1;
            continue;
        };
        // A single ALTER TABLE may carry several comma-separated actions.
        let mut k = end;
        while let Some(mut c) = skip_keywords(s, k, &["ADD", "COLUMN"]) {
            if let Some(after) = skip_keywords(s, c, &["IF", "NOT", "EXISTS"]) {
                c = after;
            }
            c = skip_ws(s, c);
            let Some((column, after_col)) = parse_ident(s, c) else {
                break;
            };
            out.push((schema.clone(), table.clone(), column));
            // Advance to the next top-level comma of this statement, if any.
            let mut m = after_col;
            let mut next = None;
            while m < s.len() {
                if let Some(n) = skip_literal(s, m) {
                    m = n;
                    continue;
                }
                match s[m] {
                    b'(' => {
                        m = matching_paren(s, m).map(|p| p + 1).unwrap_or(s.len());
                        continue;
                    }
                    b',' => {
                        next = Some(m + 1);
                        break;
                    }
                    b';' => break,
                    _ => {}
                }
                m += 1;
            }
            match next {
                Some(n) => k = n,
                None => break,
            }
        }
        i = end;
    }
    out
}

/// Parse an FK-phase line `ALTER TABLE <t> ADD CONSTRAINT <n> FOREIGN KEY …`.
pub fn parse_fk_line(line: &str) -> FkDecl {
    let statement = {
        let t = line.trim();
        if t.ends_with(';') {
            t.to_string()
        } else {
            format!("{t};")
        }
    };
    let s = statement.as_bytes();
    let parsed = (|| {
        let mut j = skip_keywords(s, 0, &["ALTER", "TABLE"])?;
        if let Some(after) = skip_keywords(s, j, &["ONLY"]) {
            j = after;
        }
        let start = skip_ws(s, j);
        let (_, _, end) = parse_qualified(s, start)?;
        let table = statement[start..end].to_string();
        let k = skip_keywords(s, end, &["ADD", "CONSTRAINT"])?;
        let (name, _) = parse_ident(s, skip_ws(s, k))?;
        Some((table, name))
    })();
    match parsed {
        Some((table, name)) => FkDecl {
            table: Some(table),
            name: Some(name),
            statement,
        },
        None => FkDecl {
            table: None,
            name: None,
            statement,
        },
    }
}

/// One idempotent `DO` block per FK: skipped when the constraint already
/// exists on the table, and any failure raises a WARNING naming the
/// constraint instead of aborting its neighbours.
pub fn render_fk_script(fks: &[FkDecl]) -> String {
    let mut out = String::new();
    for fk in fks {
        let label = quote_literal(&fk.label());
        let guard_open = match (&fk.table, &fk.name) {
            (Some(t), Some(n)) => format!(
                "  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = {} AND conrelid = to_regclass({})) THEN\n    ",
                quote_literal(n),
                quote_literal(t)
            ),
            _ => "  IF true THEN\n    ".to_string(),
        };
        out.push_str(&format!(
            "DO $cg_fk$ BEGIN\n{guard_open}{}\n  END IF;\nEXCEPTION\n  WHEN duplicate_object THEN NULL;\n  WHEN others THEN RAISE WARNING '{FK_FAILED_MARKER}%|%', {label}, SQLERRM;\nEND $cg_fk$;\n",
            fk.statement
        ));
    }
    out
}

/// `(constraint label, error)` of every FK the [`render_fk_script`] script
/// reported as failed.
pub fn parse_fk_failures(stderr: &str) -> Vec<(String, String)> {
    stderr
        .lines()
        .filter_map(|line| {
            let idx = line.find(FK_FAILED_MARKER)?;
            let rest = &line[idx + FK_FAILED_MARKER.len()..];
            let (label, err) = rest.split_once('|').unwrap_or((rest, ""));
            Some((label.to_string(), err.trim().to_string()))
        })
        .collect()
}

/// Apply the FK statements idempotently, returning the failed ones as
/// `(constraint, error)`.
pub async fn apply_fks(target: &PgTarget, fks: &[FkDecl]) -> OpsResult<Vec<(String, String)>> {
    if fks.is_empty() {
        return Ok(Vec::new());
    }
    let out = psql_script_capture(target, &render_fk_script(fks)).await?;
    Ok(parse_fk_failures(&out.stderr))
}

/// Labels of the parsed FKs that do not exist in the live database.
pub async fn missing_fks(target: &PgTarget, fks: &[FkDecl]) -> OpsResult<Vec<String>> {
    let rows: Vec<String> = fks
        .iter()
        .filter_map(|fk| match (&fk.table, &fk.name) {
            (Some(t), Some(n)) => Some(format!("({}, {})", quote_literal(t), quote_literal(n))),
            _ => None,
        })
        .collect();
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let script = format!(
        "SELECT v.t || ' ' || v.n FROM (VALUES {}) AS v(t, n)\n\
         WHERE NOT EXISTS (SELECT 1 FROM pg_constraint c\n\
           WHERE c.contype = 'f' AND c.conname = v.n AND c.conrelid = to_regclass(v.t))\n\
         ORDER BY 1;\n",
        rows.join(",\n")
    );
    let out = psql_script_capture(target, &script).await?;
    if let Some(err) = first_error(&out.stderr) {
        return Err(crate::error::OpsError::Command(format!(
            "FK existence check failed: {err}"
        )));
    }
    Ok(out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

fn first_error(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .find(|l| l.contains("ERROR:"))
        .map(|l| l.trim().to_string())
}

// ---------------------------------------------------------------------------
// Introspection
// ---------------------------------------------------------------------------

/// The catalog query printing one table's shape: `side, idx, kind, ord,
/// name, a, b, c` rows (kind `E` = exists, `C` = column, `K` = constraint).
fn shape_query(side: &str, idx: usize, regclass: &str) -> String {
    format!(
        "SELECT '{side}', '{idx}', 'E', '0', '', '', '', '' WHERE {regclass} IS NOT NULL\n\
         UNION ALL\n\
         SELECT '{side}', '{idx}', 'C', a.attnum::text, a.attname::text, format_type(a.atttypid, a.atttypmod),\n\
           CASE WHEN a.attnotnull THEN 't' ELSE 'f' END || CASE WHEN a.attgenerated = 's' THEN 'g' ELSE '' END,\n\
           coalesce(replace(pg_get_expr(d.adbin, d.adrelid), E'\\n', ' '), '')\n\
         FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum\n\
         WHERE a.attrelid = {regclass} AND a.attnum > 0 AND NOT a.attisdropped\n\
         UNION ALL\n\
         SELECT '{side}', '{idx}', 'K', '0', c.conname::text, c.contype::text,\n\
           replace(pg_get_constraintdef(c.oid), E'\\n', ' '), ''\n\
         FROM pg_constraint c WHERE c.conrelid = {regclass} AND c.contype IN ('c', 'u', 'p', 'x');\n"
    )
}

/// The single-session introspection script for `tables`.
fn inspect_script(tables: &[DeclaredTable]) -> String {
    let mut out = String::from("SET client_min_messages = warning;\n");
    for (idx, t) in tables.iter().enumerate() {
        let temp = format!("pg_temp.{}", quote_ident(&t.table));
        let temp_reg = format!(
            "to_regclass('pg_temp.' || quote_ident({}))",
            quote_literal(&t.table)
        );
        let live_reg = format!(
            "to_regclass(quote_ident({}) || '.' || quote_ident({}))",
            quote_literal(&t.schema),
            quote_literal(&t.table)
        );
        out.push_str(&format!("DROP TABLE IF EXISTS {temp};\n"));
        out.push_str(&format!(
            "DO $cg_do$ BEGIN\n  EXECUTE $cg_ddl$CREATE TEMP TABLE {temp} (\n    {}\n)$cg_ddl$;\nEXCEPTION WHEN others THEN RAISE WARNING '{DECL_FAILED_MARKER}{idx}|%', SQLERRM;\nEND $cg_do$;\n",
            t.body
        ));
        out.push_str(&shape_query("D", idx, &temp_reg));
        out.push_str(&shape_query("L", idx, &live_reg));
        out.push_str(&format!("DROP TABLE IF EXISTS {temp};\n"));
    }
    out
}

/// Per-table result of the introspection script.
#[derive(Debug, Default)]
struct Shapes {
    declared: BTreeMap<usize, TableShape>,
    live: BTreeMap<usize, TableShape>,
    declared_exists: BTreeSet<usize>,
    live_exists: BTreeSet<usize>,
}

fn parse_shapes(stdout: &str) -> Shapes {
    let mut shapes = Shapes::default();
    let mut ordered: BTreeMap<(String, usize), Vec<(i64, ColumnShape)>> = BTreeMap::new();
    for line in stdout.lines() {
        let f: Vec<&str> = line.split(SCRIPT_FIELD_SEP).collect();
        if f.len() < 8 {
            continue;
        }
        let Ok(idx) = f[1].parse::<usize>() else {
            continue;
        };
        let side = f[0];
        let (map, exists) = match side {
            "D" => (&mut shapes.declared, &mut shapes.declared_exists),
            "L" => (&mut shapes.live, &mut shapes.live_exists),
            _ => continue,
        };
        match f[2] {
            "E" => {
                exists.insert(idx);
                map.entry(idx).or_default();
            }
            "C" => {
                let ord = f[3].parse::<i64>().unwrap_or(0);
                ordered.entry((side.to_string(), idx)).or_default().push((
                    ord,
                    ColumnShape {
                        name: f[4].to_string(),
                        ty: f[5].to_string(),
                        not_null: f[6].starts_with('t'),
                        generated: f[6].ends_with('g'),
                        default: (!f[7].is_empty()).then(|| f[7].to_string()),
                    },
                ));
            }
            "K" => map
                .entry(idx)
                .or_default()
                .constraints
                .push(ConstraintShape {
                    name: f[4].to_string(),
                    kind: f[5].to_string(),
                    def: f[6].to_string(),
                }),
            _ => {}
        }
    }
    for ((side, idx), mut cols) in ordered {
        cols.sort_by_key(|(ord, _)| *ord);
        let map = if side == "D" {
            &mut shapes.declared
        } else {
            &mut shapes.live
        };
        map.entry(idx).or_default().columns = cols.into_iter().map(|(_, c)| c).collect();
    }
    for shape in shapes.declared.values_mut().chain(shapes.live.values_mut()) {
        shape.constraints.sort_by(|a, b| a.name.cmp(&b.name));
    }
    shapes
}

/// Compare every declared table with the live database. `added` lists the
/// `(schema, table, column)` declared by `ADD COLUMN` statements elsewhere
/// in the migration set (see [`parse_added_columns`]).
pub async fn inspect(
    target: &PgTarget,
    tables: &[DeclaredTable],
    added: &BTreeSet<(String, String, String)>,
) -> OpsResult<DriftReport> {
    let mut report = DriftReport {
        tables_checked: tables.len(),
        ..DriftReport::default()
    };
    if tables.is_empty() {
        return Ok(report);
    }
    let out = psql_script_capture(target, &inspect_script(tables)).await?;
    let decl_errors: BTreeMap<usize, String> = out
        .stderr
        .lines()
        .filter_map(|line| {
            let idx = line.find(DECL_FAILED_MARKER)?;
            let rest = &line[idx + DECL_FAILED_MARKER.len()..];
            let (i, err) = rest.split_once('|')?;
            Some((i.parse().ok()?, err.trim().to_string()))
        })
        .collect();
    let shapes = parse_shapes(&out.stdout);
    for (idx, t) in tables.iter().enumerate() {
        if !shapes.live_exists.contains(&idx) {
            report.missing_tables.push(t.display());
            continue;
        }
        if !shapes.declared_exists.contains(&idx) {
            let err = decl_errors
                .get(&idx)
                .cloned()
                .or_else(|| first_error(&out.stderr))
                .unwrap_or_else(|| "no catalog rows".to_string());
            report
                .undeclarable
                .push(format!("{} ({}): {err}", t.display(), t.source));
            continue;
        }
        let extra: BTreeSet<String> = added
            .iter()
            .filter(|(s, tb, _)| *s == t.schema && *tb == t.table)
            .map(|(_, _, c)| c.clone())
            .collect();
        let empty = TableShape::default();
        let diff = diff_table(
            t,
            shapes.declared.get(&idx).unwrap_or(&empty),
            shapes.live.get(&idx).unwrap_or(&empty),
            &extra,
        );
        report.changes.extend(diff.changes);
        report.refusals.extend(diff.refusals);
    }
    Ok(report)
}

// ---------------------------------------------------------------------------
// Diff
// ---------------------------------------------------------------------------

fn add_column_sql(qualified: &str, c: &ColumnShape) -> String {
    let mut sql = format!(
        "ALTER TABLE {qualified} ADD COLUMN IF NOT EXISTS {} {}",
        quote_ident(&c.name),
        c.ty
    );
    match (&c.default, c.generated) {
        (Some(expr), true) => sql.push_str(&format!(" GENERATED ALWAYS AS ({expr}) STORED")),
        (Some(expr), false) => sql.push_str(&format!(" DEFAULT {expr}")),
        (None, _) => {}
    }
    if c.not_null {
        sql.push_str(" NOT NULL");
    }
    sql.push(';');
    sql
}

/// Compare a declared table shape with the live one. `extra_columns` are
/// live columns declared outside the `CREATE TABLE` body (never stale).
pub fn diff_table(
    table: &DeclaredTable,
    declared: &TableShape,
    live: &TableShape,
    extra_columns: &BTreeSet<String>,
) -> TableDiff {
    let name = table.display();
    let q = table.qualified();
    let mut diff = TableDiff::default();
    let change = |what: String, sql: String, hint: Option<String>| Change {
        table: name.clone(),
        what,
        sql,
        hint,
    };

    for d in &declared.columns {
        let col = quote_ident(&d.name);
        let Some(l) = live.columns.iter().find(|l| l.name == d.name) else {
            let hint = (d.not_null && d.default.is_none()).then(|| {
                format!(
                    "new NOT NULL column {} has no default: it cannot be added to a table \
                     with rows — declare a default, or backfill it in a hand-written migration",
                    d.name
                )
            });
            diff.changes.push(change(
                format!("add column {} ({})", d.name, d.ty),
                add_column_sql(&q, d),
                hint,
            ));
            continue;
        };
        if l.ty != d.ty {
            diff.refusals.push(Refusal {
                table: name.clone(),
                what: format!(
                    "column {} is {} but the model declares {}",
                    d.name, l.ty, d.ty
                ),
                suggestion: format!(
                    "ALTER TABLE {q} ALTER COLUMN {col} TYPE {} USING {col}::{};",
                    d.ty, d.ty
                ),
            });
            continue;
        }
        if l.generated != d.generated {
            diff.refusals.push(Refusal {
                table: name.clone(),
                what: format!("column {} generation differs from the model", d.name),
                suggestion: format!(
                    "ALTER TABLE {q} DROP COLUMN {col}; then re-run to add it as declared"
                ),
            });
            continue;
        }
        if l.not_null && !d.not_null {
            diff.changes.push(change(
                format!("drop NOT NULL on {}", d.name),
                format!("ALTER TABLE {q} ALTER COLUMN {col} DROP NOT NULL;"),
                None,
            ));
        } else if !l.not_null && d.not_null {
            diff.changes.push(change(
                format!("set NOT NULL on {}", d.name),
                format!("ALTER TABLE {q} ALTER COLUMN {col} SET NOT NULL;"),
                Some(format!(
                    "fails while {} holds NULLs — backfill them first",
                    d.name
                )),
            ));
        }
        if !d.generated && l.default != d.default {
            match &d.default {
                Some(expr) if expr.contains("nextval(") => {}
                Some(expr) => diff.changes.push(change(
                    format!("set default on {}", d.name),
                    format!("ALTER TABLE {q} ALTER COLUMN {col} SET DEFAULT {expr};"),
                    None,
                )),
                None => {
                    if !l.default.as_deref().is_some_and(|e| e.contains("nextval(")) {
                        diff.changes.push(change(
                            format!("drop default on {}", d.name),
                            format!("ALTER TABLE {q} ALTER COLUMN {col} DROP DEFAULT;"),
                            None,
                        ));
                    }
                }
            }
        }
    }

    for l in &live.columns {
        if declared.columns.iter().any(|d| d.name == l.name) || extra_columns.contains(&l.name) {
            continue;
        }
        let col = quote_ident(&l.name);
        diff.refusals.push(Refusal {
            table: name.clone(),
            what: format!(
                "column {} ({}) is no longer declared by the model",
                l.name, l.ty
            ),
            suggestion: format!(
                "ALTER TABLE {q} DROP COLUMN {col}; (if it was renamed: \
                 ALTER TABLE {q} RENAME COLUMN {col} TO <new_name>;)"
            ),
        });
    }

    for d in &declared.constraints {
        let con = quote_ident(&d.name);
        match live.constraints.iter().find(|l| l.name == d.name) {
            None => diff.changes.push(change(
                format!("add constraint {}", d.name),
                format!("ALTER TABLE {q} ADD CONSTRAINT {con} {};", d.def),
                Some("fails if existing rows violate it".to_string()),
            )),
            Some(l) if l.def != d.def || l.kind != d.kind => diff.changes.push(change(
                format!("replace constraint {} ({} → {})", d.name, l.def, d.def),
                format!(
                    "ALTER TABLE {q} DROP CONSTRAINT {con}, ADD CONSTRAINT {con} {};",
                    d.def
                ),
                Some("fails if existing rows violate it".to_string()),
            )),
            Some(_) => {}
        }
    }
    diff
}

/// Quote an identifier for interpolation into SQL.
pub(crate) fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Quote a string literal for interpolation into SQL.
pub(crate) fn quote_literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
#[path = "schema_drift_tests.rs"]
mod tests;
