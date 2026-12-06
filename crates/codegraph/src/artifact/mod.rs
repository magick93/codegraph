//! Deterministic graph artifact + persisted-graph cache (issue #275).
//!
//! - **L1 graph cache**: a plain persistent Grafeo database
//!   (`Config::persistent` → `GrafeoDB::with_config`; reopens read-only)
//!   plus an inputs hash (all model/config input file contents + the graph
//!   format version) that decides whether a run may reuse the persisted
//!   graph instead of re-ingesting everything. This layer stands alone —
//!   it touches no document/artifact machinery.
//! - **L2 artifact** (the `doc` layer, implemented in `codegraph-grafeo`):
//!   `export_ir`/`import_ir` produce a canonical, hashable JSON document
//!   of the full graph state whose round trip is byte-identical. A
//!   separate deliverable for diffing/publishing — never used by the
//!   persistence path.
//! - **L3 conformance kit**: executable cases pinning the document format
//!   (the committed case file lives at
//!   `tests/fixtures/artifact_kit/graph_document_v27.md`).

pub mod kit;

use std::path::Path;

pub use codegraph_grafeo::artifact::{
    ArtifactError, EdgeRecord, ExportedArtifact, GraphDocument, NodeRecord, PropValue,
    canonical_bytes, export_ir, import_ir, normalize, parse_document, sha256_hex,
};
use codegraph_grafeo::schema_ddl::GRAFEO_STORAGE_GENERATION;
pub use codegraph_grafeo::schema_ddl::GRAPH_FORMAT_VERSION as FORMAT_VERSION;

/// Layout of the persisted-graph cache directory.
pub const CACHE_GRAPH_FILE: &str = "graph.grafeo";
pub const CACHE_INPUTS_MARKER: &str = "inputs.sha256";

/// An input file contributing to the graph: its path (as given on the
/// command line or discovered under a schema dir) and its full contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

/// SHA-256 over the graph format version and the grafeo storage generation,
/// followed by every input file's path and contents, in sorted path order.
/// Identical inputs (and an unchanged graph format and storage engine
/// generation) therefore always produce the same hash.
pub fn inputs_hash(files: &[InputFile]) -> String {
    use sha2::Digest;

    let mut sorted: Vec<&InputFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));

    let mut hasher = sha2::Sha256::new();
    hasher.update(FORMAT_VERSION.to_le_bytes());
    hasher.update(GRAFEO_STORAGE_GENERATION.to_le_bytes());
    for file in sorted {
        hasher.update(file.path.as_bytes());
        hasher.update([0u8]);
        hasher.update((file.bytes.len() as u64).to_le_bytes());
        hasher.update(&file.bytes);
    }
    hex_digest(hasher.finalize())
}

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    let mut out = String::new();
    for byte in digest.as_ref() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Read one input file.
pub fn read_input_file(path: &Path) -> Result<InputFile, ArtifactError> {
    Ok(InputFile {
        path: path.to_string_lossy().to_string(),
        bytes: std::fs::read(path)?,
    })
}

/// Recursively collect the JSON schema files under `dir`, keyed by their
/// path relative to `dir` so the hash does not depend on the absolute
/// location of the schemas tree.
pub fn collect_schema_dir(dir: &Path) -> Result<Vec<InputFile>, ArtifactError> {
    let mut files = Vec::new();
    collect_schema_dir_into(dir, dir, &mut files)?;
    Ok(files)
}

fn collect_schema_dir_into(
    root: &Path,
    dir: &Path,
    files: &mut Vec<InputFile>,
) -> Result<(), ArtifactError> {
    let entries = std::fs::read_dir(dir)?;
    let mut entries: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_schema_dir_into(root, &path, files)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("json") {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .to_string();
            files.push(InputFile {
                path: format!("<schemas>/{rel}"),
                bytes: std::fs::read(&path)?,
            });
        }
    }
    Ok(())
}

/// Every model/config input that shapes the graph: domain config,
/// classifier config, `ui-overrides.toml` (ingested onto property nodes),
/// JSON schemas, mox/rosetta/ddd/evt/deploy/IFML/OpenAPI sources.
/// Actor policies (the `--actor-files` and the `.ifml` `.actor` imports) join
/// through [`collect_policy_inputs`].
/// Other transitive files pulled in by model sources (mox `import schema`
/// targets, `.ddd`/`.evt` imported `.mox` domains,
/// `.deploy` imported designs/flows) are NOT tracked yet — editing one of
/// those invalidates the cache only when its importing file changes too.
/// The exception is a `.ddd` design application, whose companions all join
/// (issue #975): its fragments, every checked-SQL `sql "<path>"` query file
/// and `machine … from "<path>"` reference, its OWNED cases (CM1: every
/// `case "<path>";` member's `.cmmn` source, since cases reach the graph
/// only through their owning design, issue #872 B1), and every `.dmn` it
/// imports for `invokes` with its decision tables (issue #671) — for the
/// root and each fragment.
#[allow(clippy::too_many_arguments)]
pub fn collect_run_inputs(
    schemas: Option<&Path>,
    classifier: Option<&Path>,
    config_path: &Path,
    mox_files: &[std::path::PathBuf],
    rosetta_files: &[std::path::PathBuf],
    ddd_files: &[std::path::PathBuf],
    evt_files: &[std::path::PathBuf],
    deploy_files: &[std::path::PathBuf],
    ifml_files: &[std::path::PathBuf],
    openapi_files: &[std::path::PathBuf],
) -> Result<Vec<InputFile>, ArtifactError> {
    let mut files = Vec::new();
    files.push(read_input_file(config_path)?);
    if let Some(classifier) = classifier {
        files.push(read_input_file(classifier)?);
    }
    if let Some(parent) = config_path.parent() {
        let ui_overrides = parent.join("ui-overrides.toml");
        if ui_overrides.exists() {
            files.push(read_input_file(&ui_overrides)?);
        }
    }
    if let Some(schemas_dir) = schemas {
        files.extend(collect_schema_dir(schemas_dir)?);
    }
    for group in [
        mox_files,
        rosetta_files,
        ddd_files,
        evt_files,
        deploy_files,
        ifml_files,
        openapi_files,
    ] {
        for path in group {
            files.push(read_input_file(path)?);
        }
    }
    // A design application's other files join through its root `.ddd`:
    // fragments, checked-SQL query files (#975), machine references, owned
    // cases (CM1) with their direct imports and tables, and the `.dmn`
    // decision models its ops invoke (#671) with their tables — for the root
    // AND every fragment. See `design_application_input_files` (imports are
    // still followed one level).
    for ddd in ddd_files {
        let source = std::fs::read_to_string(ddd)?;
        for extra in crate::ingest::cmmn_ingest::design_application_input_files(ddd, &source) {
            if !ddd_files.contains(&extra) {
                files.push(read_input_file(&extra)?);
            }
        }
    }
    Ok(files)
}

/// The actor-policy inputs of a run (issues #236/#238): every
/// `--actor-files` input plus every `.actor`/`.json` policy an `.ifml` file
/// imports (resolved against the `.ifml` file's directory). Editing a policy
/// must invalidate the persisted graph cache — before this, an `.ifml`
/// policy import was not hashed and a warm cache served the stale policy.
/// A policy import that does not exist is skipped (the ingest warns on it);
/// an explicit `--actor-files` input that does not exist is an error.
pub fn collect_policy_inputs(
    actor_files: &[std::path::PathBuf],
    ifml_files: &[std::path::PathBuf],
) -> Result<Vec<InputFile>, ArtifactError> {
    let mut files = Vec::new();
    for path in actor_files {
        files.push(read_input_file(path)?);
    }
    for ifml in ifml_files {
        let Ok(source) = std::fs::read_to_string(ifml) else {
            continue;
        };
        let dir = ifml.parent().unwrap_or_else(|| Path::new("."));
        for raw in crate::ingest::phero_imports::scan_imports(&source) {
            if !(raw.ends_with(".actor") || raw.ends_with(".json")) {
                continue;
            }
            let path = dir.join(&raw);
            if path.is_file() {
                files.push(read_input_file(&path)?);
            }
        }
    }
    Ok(files)
}

/// Open the persisted graph when the stored inputs hash matches. The
/// database is opened READ-ONLY (checkpoint snapshot, shared file lock,
/// mutations rejected): the reuse path must never mutate the cached graph.
/// The inputs marker lives outside the DB, so guarding the DB file does
/// not affect the hash bookkeeping. Returns `Ok(None)` when the cache is
/// absent, unreadable, or was written for different inputs (or an older
/// graph format). A recorded node count that disagrees with the reopened
/// database is a named hard error (issue #538: an append-on-top re-ingest
/// must never be silently consumed); legacy hash-only markers (written
/// before the count was recorded) are accepted without verification.
pub fn open_reusable_engine(
    cache_dir: &Path,
    inputs_hash: &str,
) -> Result<Option<codegraph_grafeo::GrafeoEngine>, ArtifactError> {
    let marker = cache_dir.join(CACHE_INPUTS_MARKER);
    let graph_file = cache_dir.join(CACHE_GRAPH_FILE);
    if !marker.exists() || !graph_file.exists() {
        return Ok(None);
    }
    let stored = std::fs::read_to_string(&marker)?;
    let mut parts = stored.split_whitespace();
    let stored_hash = parts.next().unwrap_or_default();
    let recorded_nodes: Option<u64> = parts.next().and_then(|t| t.parse().ok());
    if stored_hash != inputs_hash {
        return Ok(None);
    }
    let engine = codegraph_grafeo::GrafeoEngine::open_read_only(&graph_file)?;
    if let Some(stored_nodes) = recorded_nodes {
        let actual = engine.node_count()?;
        if actual != stored_nodes {
            return Err(ArtifactError::CacheNodeCountMismatch {
                stored: stored_nodes,
                actual,
            });
        }
    }
    Ok(Some(engine))
}

/// Record the inputs hash and node count after a fresh ingestion so the
/// next run can reuse the persisted graph (and verify it — issue #538).
pub fn persist_cache_marker(
    cache_dir: &Path,
    inputs_hash: &str,
    node_count: u64,
) -> Result<(), ArtifactError> {
    std::fs::create_dir_all(cache_dir)?;
    std::fs::write(
        cache_dir.join(CACHE_INPUTS_MARKER),
        format!("{inputs_hash} {node_count}\n"),
    )?;
    Ok(())
}

/// Remove the persisted graph file (and any residual WAL sidecars) so a
/// cache-miss run rebuilds from scratch instead of re-ingesting on top of
/// the stale checkpoint (issue #538: `GrafeoEngine::persistent` REOPENS an
/// existing single-file database, so creating the ingest target on the old
/// file appended every node a second time). Missing files are fine; a
/// half-removed state is safe because no inputs marker is written until the
/// successful post-ingest checkpoint — the next run misses and wipes again.
pub fn reset_cache_graph(cache_dir: &Path) {
    let mut targets = vec![cache_dir.join(CACHE_GRAPH_FILE)];
    if let Ok(entries) = std::fs::read_dir(cache_dir) {
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(CACHE_GRAPH_FILE) && name != CACHE_GRAPH_FILE {
                targets.push(entry.path());
            }
        }
    }
    for path in targets {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {} // a surviving stale file just means another miss-and-wipe
        }
    }
}
