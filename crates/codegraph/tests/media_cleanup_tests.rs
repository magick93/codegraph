//! Issue #884 — the CRUD DELETE handler's media cleanup reads the STORED
//! keys and defers the byte delete to HARD delete.
//!
//! The pre-#884 cleanup recomputed each object key as
//! `format!(render_key(org, id))` and deleted it unconditionally on every
//! delete. Two gaps:
//!
//! - **Gap 3** — in `presigned` / `client-direct` upload modes the stored
//!   reference is client-writable (issue #707), so the stored key can differ
//!   from the recomputed one and that object is never deleted. The fix
//!   splits the block: the key READ (via
//!   `crate::media::session::read_stored_keys`, bound parameters, the #690
//!   session bundle) runs BEFORE the delete statement — the row and its
//!   media child rows still exist there — and the object DELETE runs after
//!   the delete commits, guarded by the #707 rule (org-first ⇒ org-segment
//!   prefix check; any other template ⇒ strict `render_key` equality).
//! - **Gap 4** — for auditable entities (the default) the CRUD delete is a
//!   SOFT delete, but the cleanup still deleted the bytes: the row can be
//!   restored, the media cannot. The cleanup now fires ONLY on a hard
//!   delete (`!is_auditable`, the same decision the repository's delete arm
//!   uses); auditable entities emit the documenting comment only.
//!
//! Node-free emission pins through the REAL driver (`driver::run`, the
//! `machine_read_shape_tests` shape) over `tests/fixtures/media_cleanup`:
//! four domains — store (auditable media), vault (non-auditable, org-first
//! template), stow (non-auditable, non-org-first template) and plain (no
//! `[media]` at all).
//!
//! ```bash
//! cargo test -p codegraph --test media_cleanup_tests
//! ```

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/media_cleanup")
}

/// The best-effort WARN wording (issue #631 R7) — one spelling across the
/// generated surfaces.
const WARN: &str = "media cleanup failed (gc sweep will retry)";

struct Fixture {
    root: TempDir,
    config: PathBuf,
    profiles: PathBuf,
    mox_files: Vec<PathBuf>,
}

/// Copy the committed fixture into a temp dir so generated output never
/// lands inside the checkout. `config_name` selects `domains.toml` (the
/// media run) or `domains_no_media.toml` (the byte-identity twin).
fn write_fixture(config_name: &str) -> Fixture {
    let src = fixture_dir();
    let root = tempfile::tempdir().expect("temp root");
    fs::create_dir_all(root.path().join("model")).expect("model dir");
    let mut mox_files = Vec::new();
    for pkg in ["store", "vault", "stow", "plain"] {
        let mox = root.path().join(format!("model/{pkg}.mox"));
        fs::copy(src.join(format!("model/{pkg}.mox")), &mox).expect("copy mox");
        mox_files.push(mox);
    }
    let config = root.path().join("domains.toml");
    fs::copy(src.join(config_name), &config).expect("copy domains.toml");
    let profiles = root.path().join("profiles.toml");
    fs::copy(src.join("profiles.toml"), &profiles).expect("copy profiles.toml");
    Fixture {
        root,
        config,
        profiles,
        mox_files,
    }
}

/// Run the real driver over the fixture into `output`.
async fn generate(fixture: &Fixture, output: &Path) {
    let mox_files: Vec<PathBuf> = fixture.mox_files.clone();
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(fixture.profiles.clone()),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation must succeed");
}

/// `relative path -> content` for every file under `root`.
fn tree(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, base, out);
            } else {
                let rel = path
                    .strip_prefix(base)
                    .expect("relative path")
                    .to_string_lossy()
                    .into_owned();
                out.insert(rel, fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    walk(root, root, &mut out);
    out
}

/// The emitted DELETE handler for one entity.
fn delete_handler(out: &Path, domain: &str, module: &str) -> String {
    fs::read_to_string(
        out.join("src")
            .join("api")
            .join(domain)
            .join(format!("{module}_handler.rs")),
    )
    .expect("the emitted handler")
}

/// The migration file that creates one table (the file whose content names
/// the CREATE TABLE), for the auditable-twin DDL pins.
fn migration_creating(out: &Path, qualified_table: &str) -> String {
    let migrations = tree(&out.join("migrations"));
    migrations
        .into_iter()
        .find(|(_, content)| {
            content.contains(&format!("CREATE TABLE IF NOT EXISTS {qualified_table}"))
        })
        .map(|(path, content)| format!("{path}\n{content}"))
        .unwrap_or_else(|| panic!("no migration creates {qualified_table}"))
}

// ── Gap 3 + the org-first guard (vault: non-auditable, default template) ─

#[tokio::test]
async fn hard_delete_reads_the_stored_keys_then_deletes_them_after_the_commit() {
    let fixture = write_fixture("domains.toml");
    let out = fixture.root.path().join("out-vault");
    generate(&fixture, &out).await;
    let handler = delete_handler(&out, "vault", "vault_item");

    // The key READ rides the #690 session bundle on the monolith pool, with
    // BOUND parameters inside `read_stored_keys` (the handler itself emits
    // no raw SQL).
    assert!(
        handler.contains("let mut media_keys: Vec<(String, String)> = Vec::new();"),
        "the (stored, expected) sink:\n{handler}"
    );
    assert!(
        handler.contains("crate::media::session::begin_scoped(\n                &state.db,"),
        "the #690 bundle:\n{handler}"
    );
    assert!(
        handler.contains(
            "crate::media::session::read_stored_keys(\n                        &tx,\n                        \"vault.vault_item_attachment\",\n                        \"url\",\n                        \"vault_item_id\",\n                        Some(\"platform_organization_id\"),"
        ),
        "the bound-param read of the media child table:\n{handler}"
    );
    assert!(
        !handler.contains("Value::from"),
        "the handler must not inline its own SQL binding:\n{handler}"
    );
    assert!(
        handler.contains(
            "media_keys.push((key, format!(\"{org}/vault/vault_item/{id}/attachment\")));"
        ),
        "the recomputed render_key rides as the expected half:\n{handler}"
    );

    // Order: key read BEFORE the delete command, object delete AFTER it.
    let read_idx = handler
        .find("let mut media_keys")
        .expect("the key read block");
    let delete_idx = handler
        .find("vault_vault_item_commands.delete_in(&unit, id")
        .expect("the delete command");
    let storage_idx = handler
        .find("storage.delete(stored)")
        .expect("the byte delete");
    assert!(
        read_idx < delete_idx && delete_idx < storage_idx,
        "read → row delete → byte delete, in that order"
    );
    // Issue #1086: the byte delete is a post-commit effect of the request unit.
    let effect_idx = handler
        .find("unit.after_commit(async move {")
        .expect("the post-commit effect");
    assert!(
        effect_idx < storage_idx,
        "the byte delete runs after the commit"
    );

    // The org-first guard: only keys under THIS session's org segment.
    assert!(
        handler.contains("let org_prefix = \"{org}/\".replace(\"{org}\", &org);"),
        "the org-segment prefix render:\n{handler}"
    );
    assert!(
        handler.contains("if !stored.starts_with(&org_prefix) {"),
        "the #707 prefix guard:\n{handler}"
    );
    assert!(
        handler.contains("if let Some(storage) = state.vault_media_storage.clone() {")
            && handler.contains("unit.after_commit(async move {"),
        "fail-closed on the storage slot:\n{handler}"
    );
    assert!(
        handler.contains(&format!(
            "tracing::warn!(key = %stored, error = %e, \"{WARN}\");"
        )),
        "the #631 WARN wording, verbatim:\n{handler}"
    );

    // The old recompute-and-delete shape is retired.
    assert!(
        !handler.contains("for key in [\n            format!("),
        "the pre-#884 recomputed-key list must be gone:\n{handler}"
    );
}

// ── Gap 3 + the non-org-first guard (stow) ──────────────────────────────

#[tokio::test]
async fn non_org_first_template_guards_on_render_key_equality() {
    let fixture = write_fixture("domains.toml");
    let out = fixture.root.path().join("out-stow");
    generate(&fixture, &out).await;
    let handler = delete_handler(&out, "stow", "stow_box");

    assert!(
        handler.contains(
            "\"stow.stow_box_label\",\n                        \"url\",\n                        \"stow_box_id\",\n                        Some(\"platform_organization_id\"),"
        ),
        "the bound-param read:\n{handler}"
    );
    assert!(
        handler
            .contains("media_keys.push((key, format!(\"media/{org}/stow/stow_box/{id}/label\")));"),
        "the baked `media/` literal segment precedes the org slot:\n{handler}"
    );
    // Equality guard — no prefix check on a non-org-first template.
    assert!(
        handler.contains("if stored != expected {"),
        "the strict render_key equality guard:\n{handler}"
    );
    assert!(
        !handler.contains("org_prefix"),
        "no prefix const on a non-org-first template:\n{handler}"
    );
    assert!(
        handler.contains(&format!(
            "tracing::warn!(key = %stored, error = %e, \"{WARN}\");"
        )),
        "the #631 WARN wording, verbatim:\n{handler}"
    );
}

// ── Gap 4: the soft delete defers the byte delete (store) ───────────────

#[tokio::test]
async fn soft_delete_media_entity_emits_the_documenting_comment_only() {
    let fixture = write_fixture("domains.toml");
    let out = fixture.root.path().join("out-store");
    generate(&fixture, &out).await;
    let handler = delete_handler(&out, "store", "store_asset");

    assert!(
        handler.contains("// Media bytes survive this SOFT delete (issue #884)"),
        "the documenting comment:\n{handler}"
    );
    assert!(
        handler.contains("collected when the row is hard-deleted (retention"),
        "the hard-delete/retention deferral:\n{handler}"
    );
    assert!(
        !handler.contains("media_keys")
            && !handler.contains("read_stored_keys")
            && !handler.contains("storage.delete"),
        "NO key read and NO byte delete on a soft delete:\n{handler}"
    );

    // The auditable twins agree with the DDL: the store table carries the
    // soft-delete marker the comment documents; the non-auditable vault
    // table (whose delete IS a hard delete) carries none.
    let store_ddl = migration_creating(&out, "store.store_asset");
    assert!(
        store_ddl.contains("deleted_at"),
        "the auditable twin's DDL carries deleted_at:\n{store_ddl}"
    );
    let vault_ddl = migration_creating(&out, "vault.vault_item");
    assert!(
        !vault_ddl.contains("deleted_at"),
        "the non-auditable twin's DDL has no soft-delete marker:\n{vault_ddl}"
    );
}

// ── Byte identity: the media-less domain never moves ────────────────────

#[tokio::test]
async fn medialess_domain_is_byte_identical_with_and_without_media() {
    let media_fixture = write_fixture("domains.toml");
    let out_a = media_fixture.root.path().join("out-with-media");
    generate(&media_fixture, &out_a).await;

    let bare_fixture = write_fixture("domains_no_media.toml");
    let out_b = bare_fixture.root.path().join("out-without-media");
    generate(&bare_fixture, &out_b).await;

    // The plain subtree — a domain with no `[media]` config — is
    // byte-identical across the two runs: the media blocks stay exactly
    // empty strings.
    let with_media = tree(&out_a.join("src").join("api").join("plain"));
    let without_media = tree(&out_b.join("src").join("api").join("plain"));
    assert!(
        !with_media.is_empty(),
        "the plain domain must emit its handler tree"
    );
    assert_eq!(
        with_media, without_media,
        "byte identity: no [media] ⇒ the plain subtree never moves"
    );
    let handler = with_media
        .get("plain_note_handler.rs")
        .expect("the plain handler");
    // No cleanup vocabulary reaches a media-less handler (the byte-identity
    // compare above already proves the whole subtree; these name the
    // cleanup surfaces precisely — the fixture's own crate/generator names
    // legitimately contain the word "media").
    assert!(
        !handler.contains("crate::media")
            && !handler.contains("read_stored_keys")
            && !handler.contains("media_keys")
            && !handler.contains("storage.delete")
            && !handler.contains("gc sweep"),
        "no media cleanup vocabulary in the media-less handler:\n{handler}"
    );
}
