//! Shared pherolang source-import plumbing: `import "x.mox"` domain
//! collection, `import schema` / `import rune` (alias `import sigil`) line scans, and the
//! rosetta candidate-pool directory walk. Used by both the `.actor`
//! policy imports ([`crate::ifml_actor_import`]) and the `.ddd` design
//! ingest ([`crate::ingest::ddd_ingest`]) so their import resolution
//! cannot drift.

use std::path::{Path, PathBuf};

/// One collected `.mox` domain: the import-path-as-written key the pherolang
/// compiler matches on, the source text, and the directory its own imports
/// (`import "x.mox"`, `import schema "y.json"`, `import sigil "z.rosetta"`)
/// resolve against, plus the resolved location of the file itself (the
/// identity two spellings of one import share).
pub(crate) struct DomainSource {
    pub path: String,
    pub source: String,
    pub dir: PathBuf,
    pub resolved: PathBuf,
}

/// Collect the `.mox` domain sources a pherolang surface file imports,
/// following `import "x.mox"` lines transitively. Paths are keyed exactly
/// as written (that is what the pherolang compile matches on) and resolved
/// relative to the importing file's directory; missing files warn and are
/// skipped (the compile reports the unsatisfied import).
pub(crate) fn collect_domains(dir: &Path, source: &str) -> Vec<DomainSource> {
    let mut domains: Vec<DomainSource> = Vec::new();
    collect_domains_inner(dir, source, &mut domains);
    domains
}

/// The `.mox` domains a `.ddd` design imports, transitively. A design's
/// `import` line may also name a fragment (`.ddd`), a decision model
/// (`.dmn`), an event contract (`.evt`) or (refused upstream, E0418) a case
/// (`.cmmn`); none of those is a domain, so they are skipped here, as the
/// upstream `.ddd` domain gather skips them (issue #1104: the pherolang#525
/// composites fixture imports an `.evt` contract).
pub(crate) fn collect_ddd_domains(dir: &Path, source: &str) -> Vec<DomainSource> {
    let mut domains: Vec<DomainSource> = Vec::new();
    let domain_lines: String = source
        .lines()
        .filter(|line| {
            scan_imports(line)
                .first()
                .is_none_or(|import| !is_non_domain_design_import(import))
        })
        .collect::<Vec<_>>()
        .join("\n");
    collect_domains_inner(dir, &domain_lines, &mut domains);
    domains
}

/// `true` for a `.ddd` import that is not a `.mox` domain.
fn is_non_domain_design_import(import: &str) -> bool {
    [".ddd", ".dmn", ".evt", ".cmmn"]
        .iter()
        .any(|extension| import.ends_with(extension))
}

fn collect_domains_inner(dir: &Path, source: &str, domains: &mut Vec<DomainSource>) {
    for import in scan_imports(source) {
        if domains.iter().any(|d| d.path == import) {
            continue;
        }
        let resolved = dir.join(&import);
        match std::fs::read_to_string(&resolved) {
            Ok(domain_source) => {
                if let Some(domain_dir) = resolved.parent().map(Path::to_path_buf) {
                    domains.push(DomainSource {
                        path: import.clone(),
                        source: domain_source.clone(),
                        dir: domain_dir.clone(),
                        resolved: resolved.clone(),
                    });
                    collect_domains_inner(&domain_dir, &domain_source, domains);
                }
            }
            Err(e) => {
                eprintln!(
                    "Warning: domain file '{import}' imported by a pherolang source was not found ({e}) — skipped"
                );
            }
        }
    }
}

/// Scan source text for pherolang domain import lines (`import "path.mox"`).
/// A simple line-oriented scan is sufficient for codegraph's import
/// resolution; `import schema`/`import sigil` lines do not match (their
/// next token is a keyword, not a quote).
pub(crate) fn scan_imports(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("import ")?.trim();
            let rest = rest.trim_end_matches(';').trim();
            let path = rest.strip_prefix('"')?.strip_suffix('"')?;
            (!path.is_empty()).then(|| path.to_string())
        })
        .collect()
}

/// Scan `.mox` source text for `import rune "<path>"` declarations (and the `import sigil` alias) (same
/// line-scan contract as the `import schema` scanner in
/// [`crate::ingest::mox_ingest`], which does not capture sigil imports).
pub(crate) fn scan_rune_imports(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            // `import rune` is the spelling since pherolang ff6dd74; `import
            // sigil` stays a parse alias until 1.0 (`pherolang fmt` rewrites it).
            let line = line.trim();
            let rest = line
                .strip_prefix("import rune ")
                .or_else(|| line.strip_prefix("import sigil "))?
                .trim();
            let rest = rest.trim_end_matches(';').trim();
            let path = rest.strip_prefix('"')?.strip_suffix('"')?;
            (!path.is_empty()).then(|| path.to_string())
        })
        .collect()
}

/// Satisfy the `import rune "<path>"` (alias `import sigil`) declarations of a set of `.mox`
/// sources (issue #608): for each `(mox path, source)`, the named rosetta file
/// resolved relative to that `.mox` file is keyed `(mox path, import path as
/// written)` — the compile contract — plus the candidate pool of every
/// `*.rosetta` under the named file's directory ([`discover_rosetta_files`],
/// the pherolang CLI's workspace walk), so rosetta-internal namespace imports
/// resolve. The `.ddd`/`.evt` ingests apply the same rule to their imported
/// domains. A named import that cannot be read is a HARD error naming both
/// paths (the `import schema` contract, [`crate::error::Error::MoxRuneImport`]);
/// an unreadable sibling candidate only warns.
pub(crate) fn rune_imports_for_mox(
    sources: &[(String, String)],
) -> crate::error::Result<phero_driver::RuneImports> {
    let mut sigil = phero_driver::RuneImports::new();
    for (mox_path, source) in sources {
        let dir = Path::new(mox_path)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        insert_rune_imports(&mut sigil, mox_path, source, dir)?;
    }
    Ok(sigil)
}

/// [`rune_imports_for_mox`] for ONE domain whose compile key (`mox_key`,
/// e.g. an `import "x.mox"` path as written) is not its filesystem path:
/// the imports resolve against `dir`.
pub(crate) fn insert_rune_imports(
    sigil: &mut phero_driver::RuneImports,
    mox_key: &str,
    source: &str,
    dir: &Path,
) -> crate::error::Result<()> {
    for import_path in scan_rune_imports(source) {
        let resolved = dir.join(&import_path);
        let text =
            std::fs::read_to_string(&resolved).map_err(|e| crate::error::Error::MoxRuneImport {
                mox_path: mox_key.to_string(),
                import_path: import_path.clone(),
                reason: format!("could not be read ({}): {e}", resolved.display()),
            })?;
        sigil.insert(mox_key, &import_path, text);
        for candidate in discover_rosetta_files(&resolved) {
            match std::fs::read_to_string(&candidate) {
                Ok(text) => sigil.insert(mox_key, candidate.display().to_string(), text),
                Err(e) => eprintln!(
                    "Warning: mox file '{mox_key}' discovered rune '{}' \
                     could not be read: {e}",
                    candidate.display()
                ),
            }
        }
    }
    Ok(())
}

/// Recursively collects `*.rosetta` files under `file`'s directory,
/// mirroring sigil's project discovery (the phero-cli
/// `discover_rosetta_files` port): entries whose name starts with `.` or is
/// exactly `target` are skipped with their subtree, and the walk is
/// depth-capped (bounding symlink cycles). The named file itself is not
/// included. Entries are sorted per directory, so the result order is
/// deterministic.
pub(crate) fn discover_rosetta_files(file: &Path) -> Vec<PathBuf> {
    const MAX_DEPTH: usize = 16;
    fn collect(dir: &Path, depth: usize, named: &Path, out: &mut Vec<PathBuf>) {
        if depth > MAX_DEPTH {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<std::fs::DirEntry> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') || name == "target" {
                continue;
            }
            if path.is_dir() {
                collect(&path, depth + 1, named, out);
            } else if name.ends_with(".rosetta") && path != named {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    let base = file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    collect(base, 0, file, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_imports_finds_bare_and_semicolon_lines() {
        let source = "import \"support.mox\"\n\nactors S {\n    actor A\n}";
        assert_eq!(scan_imports(source), vec!["support.mox".to_string()]);
        assert_eq!(
            scan_imports("import \"a.mox\";\nimport \"b.mox\""),
            vec!["a.mox".to_string(), "b.mox".to_string()]
        );
        assert!(scan_imports("actors S { actor A }").is_empty());
    }

    #[test]
    fn scan_imports_ignores_schema_and_sigil_declarations() {
        let source = concat!(
            "import schema \"schemas/todo_item.json\" as TodoItem\n",
            "import sigil \"oracle/trade.rosetta\"\n",
            "import \"lib.mox\"\n",
        );
        assert_eq!(scan_imports(source), vec!["lib.mox".to_string()]);
    }

    #[test]
    fn scan_rune_imports_finds_rune_and_sigil_alias_declarations() {
        let source = concat!(
            "import schema \"schemas/todo_item.json\" as TodoItem\n",
            "import rune \"oracle/trade.rosetta\"\n",
            "import sigil \"other.rosetta\";\n",
            "import \"lib.mox\"\n",
        );
        assert_eq!(
            scan_rune_imports(source),
            vec![
                "oracle/trade.rosetta".to_string(),
                "other.rosetta".to_string()
            ]
        );
    }

    #[test]
    fn discover_rosetta_files_skips_dot_and_target_entries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("named.rosetta"), "namespace a\nversion \"1.0.0\"").unwrap();
        std::fs::write(
            root.join("sibling.rosetta"),
            "namespace b\nversion \"1.0.0\"",
        )
        .unwrap();
        std::fs::create_dir(root.join(".hidden")).unwrap();
        std::fs::write(root.join(".hidden/deep.rosetta"), "namespace c").unwrap();
        std::fs::create_dir(root.join("target")).unwrap();
        std::fs::write(root.join("target/built.rosetta"), "namespace d").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/nested.rosetta"), "namespace e").unwrap();
        std::fs::write(root.join("not-rosetta.txt"), "nope").unwrap();

        let named = root.join("named.rosetta");
        let found = discover_rosetta_files(&named);
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(
            names,
            vec!["sibling.rosetta".to_string(), "nested.rosetta".to_string()]
        );
    }
}
