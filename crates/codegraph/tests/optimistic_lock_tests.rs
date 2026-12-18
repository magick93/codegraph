//! Optimistic locking (issue #1091, Phase 2 slice 2): every `.ddd` entity
//! design is versioned by default (`optimisticLocking`).
//!
//! The fixture (`tests/fixtures/optimistic_lock/`) carries `Note` (the
//! default, versioned) and `Tag` (`!optimisticLocking`). These pins read the
//! generated tree on both persistence providers: the `lock_version` column
//! rides its own content-versioned migration (the table file never moves),
//! the response carries it, the repository bumps it before every update, the
//! PUT honours `If-Match` (412 when stale) and answers with an `ETag`, the
//! hurl contract and the edit page send it back. `Tag` carries none of it.
//! The behaviour is proven live by `statement_count_runtime_tests`.
//! Node- and DB-free.

use std::fs;
use std::path::{Path, PathBuf};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/optimistic_lock")
}

const CORNUCOPIA_PROFILES: &str = r#"
[profiles.ol.meta]
name = "ol"
version = "1.0.0"
description = "optimistic locking on cornucopia"

[profiles.ol.features]
persistence_provider = "cornucopia"
deployment_topology = "monolith"

[profiles.ol.api]
generators = [
    "ddl", "cornucopia_queries", "cornucopia_repo", "dto", "repository",
    "command", "query", "handler", "domain_types_dto", "errors", "router",
    "cornucopia_config", "domain_types_scaffold", "codelist",
]
output = "generated/"
"#;

async fn generate(cornucopia: bool) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let dir = fixture();
    let mox = vec![dir.join("notes.mox")];
    let ddd = vec![dir.join("notes.ddd")];
    let output = root.path().join("out");
    let profiles = root.path().join("profiles.toml");
    if cornucopia {
        fs::write(&profiles, CORNUCOPIA_PROFILES).unwrap();
    }
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &dir.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox,
            ddd_files: &ddd,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: if cornucopia { "ol" } else { "default" },
            // Without cornucopia a nonexistent path runs the plan-less path.
            profiles_config_path: Some(profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation must succeed");
    (root, output)
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// The one file under `dir` whose path ends with `suffix`.
fn read(dir: &Path, suffix: &str) -> String {
    let matches: Vec<PathBuf> = files(dir)
        .into_iter()
        .filter(|p| p.to_string_lossy().ends_with(suffix))
        .collect();
    assert_eq!(matches.len(), 1, "exactly one `{suffix}`: {matches:?}");
    fs::read_to_string(&matches[0]).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_versioned_entity_carries_the_lock_on_every_plane() {
    let (_root, out) = generate(false).await;

    // The column rides its own migration; the table file is untouched.
    let migrations: Vec<String> = files(&out.join("migrations"))
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let lock: Vec<&String> = migrations
        .iter()
        .filter(|n| n.contains("_lock_version_"))
        .collect();
    assert_eq!(
        lock.len(),
        1,
        "one lock_version migration (Note only): {migrations:?}"
    );
    assert!(
        lock[0].ends_with("_lock_version_notes_note.sql"),
        "{lock:?}"
    );
    let alter = read(&out.join("migrations"), lock[0]);
    assert!(
        alter.contains(
            "ALTER TABLE \"notes\".\"note\" ADD COLUMN IF NOT EXISTS \"lock_version\" BIGINT NOT NULL DEFAULT 1;"
        ),
        "{alter}"
    );
    assert!(!read(&out, "migrations/000500_notes_note.sql").contains("lock_version"));

    // Entity, response, repository, command, errors, handler.
    assert!(read(&out, "entity/notes_note.rs").contains("pub lock_version: i64,"));
    assert!(
        read(&out, "domain-types/src/notes/note/dto_response.rs")
            .contains("pub lock_version: i64,")
    );
    let trait_ = read(&out, "domain/notes/note/repository.rs");
    assert!(trait_.contains("async fn bump_version("), "{trait_}");
    let impl_ = read(&out, "domain/notes/note/repository_impl.rs");
    assert!(
        impl_.contains(
            "UPDATE notes.note SET \\\"lock_version\\\" = \\\"lock_version\\\" + 1 WHERE \\\"id\\\" = $1 AND deleted_at IS NULL RETURNING \\\"lock_version\\\" - 1 AS \\\"previous\\\""
        ),
        "{impl_}"
    );
    assert!(impl_.contains("lock_version: row.lock_version,"), "{impl_}");
    let command = read(&out, "domain/notes/note/command.rs");
    let bump = command
        .find("self.repo.bump_version(tx, id)")
        .expect("the bump");
    let write = command
        .find("self.repo.update(tx, id, cmd)")
        .expect("the write");
    assert!(bump < write, "the bump runs first:\n{command}");
    assert!(
        command.contains("pub async fn update_if_match_in("),
        "{command}"
    );
    assert!(
        read(&out, "domain/notes/errors.rs")
            .contains("Self::PreconditionFailed(_) => StatusCode::PRECONDITION_FAILED,")
    );
    let handler = read(&out, "api/notes/note_handler.rs");
    for needle in [
        "fn if_match_version(headers: &HeaderMap)",
        "update_if_match_in(&unit, id, body, expected_version,",
        "code: \"PRECONDITION_FAILED\"",
        "[(axum::http::header::ETAG, etag)]",
        "(status = 412,",
    ] {
        assert!(handler.contains(needle), "missing `{needle}`:\n{handler}");
    }

    // The contract and the edit page send it back.
    let hurl = read(&out, "hurl/20_notes_note.hurl");
    assert!(hurl.contains("If-Match: \"0\"\n"), "{hurl}");
    assert!(hurl.contains("HTTP 412"), "{hurl}");

    // The opt-out twin carries none of it.
    assert!(!read(&out, "entity/notes_tag.rs").contains("lock_version"));
    assert!(!read(&out, "domain-types/src/notes/tag/dto_response.rs").contains("lock_version"));
    assert!(!read(&out, "domain/notes/tag/repository.rs").contains("bump_version"));
    assert!(!read(&out, "api/notes/tag_handler.rs").contains("If-Match"));
    assert!(!read(&out, "hurl/20_notes_tag.hurl").contains("If-Match"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cornucopia_plane_bumps_through_its_own_query() {
    let (_root, out) = generate(true).await;
    let queries = read(&out, "queries/notes/note.sql");
    assert!(
        queries.contains("--! bump_version_note (id) : (previous)"),
        "{queries}"
    );
    assert!(queries.contains("\"lock_version\""), "{queries}");
    let adapter = read(&out, "note/cornucopia_repository_impl.rs");
    assert!(
        adapter.contains("bump_version_note().bind(tx, &id).opt().await"),
        "{adapter}"
    );
    assert!(
        adapter.contains("lock_version: row.lock_version,"),
        "{adapter}"
    );
    assert!(!read(&out, "queries/notes/tag.sql").contains("lock_version"));
}
