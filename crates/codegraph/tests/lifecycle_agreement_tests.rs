//! Persistence lifecycle agreement (issue #786): every plane reads the ONE
//! `EntityLifecycle` decision, so a table carries `deleted_at` exactly when
//! the SeaORM entity, the repository filters, the query plane and the
//! handlers all treat it as soft-deletable.

use std::path::{Path, PathBuf};

const MOX: &str = r#"
package audited

class Ticket {
    String title
}

class Snapshot {
    String label
}
"#;

const PLAIN_MOX: &str = r#"
package plain

class Note {
    String body
}
"#;

const DOMAINS: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]
api_version = "v1"

[domains.audited]
label = "Audited"
schema_dir = "audited"
postgres_schema = "audited"

[domains.audited.entity_config.Snapshot]
operations = ["create", "read", "list"]

[domains.plain]
label = "Plain"
schema_dir = "plain"
postgres_schema = "plain"
auditable = false
"#;

fn write(dir: &Path, rel: &str, contents: &str) -> PathBuf {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    std::fs::write(&path, contents).expect("write");
    path
}

fn find(root: &Path, suffix: &str) -> String {
    fn walk(dir: &Path, suffix: &str, hits: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, suffix, hits);
            } else if path.to_string_lossy().ends_with(suffix) {
                hits.push(path);
            }
        }
    }
    let mut hits = Vec::new();
    walk(root, suffix, &mut hits);
    let path = hits
        .first()
        .unwrap_or_else(|| panic!("no generated file ends with {suffix}"));
    std::fs::read_to_string(path).expect("read")
}

#[tokio::test]
async fn every_plane_agrees_on_the_soft_delete_lifecycle() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let audited = write(tmp.path(), "audited.mox", MOX);
    let plain = write(tmp.path(), "plain.mox", PLAIN_MOX);
    let config = write(tmp.path(), "domains.toml", DOMAINS);
    let output = tmp.path().join("out");
    let mox_files = vec![audited, plain];
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &config,
        output: &output,
        extension_points_path: None,
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(tmp.path().join("profiles.toml")),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox_files,
        actor_files: &[],
        rosetta_files: &[],
        ddd_files: &[],
        evt_files: &[],
        actor_files: &[],
        deploy_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        codegraph_rev: None,
        check: false,
        ux_rules: None,
    })
    .await
    .expect("generation");

    // (entity table, its DDL migration suffix, its SeaORM entity file, its
    // query handler file, expected soft-deletable)
    let cases = [
        (
            "ticket",
            "audited_ticket.sql",
            "entity/audited_ticket.rs",
            "audited/ticket/query.rs",
            true,
        ),
        (
            "snapshot",
            "audited_snapshot.sql",
            "entity/audited_snapshot.rs",
            "audited/snapshot/query.rs",
            false,
        ),
        (
            "note",
            "plain_note.sql",
            "entity/plain_note.rs",
            "plain/note/query.rs",
            false,
        ),
    ];
    for (table, ddl, entity, query, soft_deletable) in cases {
        let ddl = find(&output, ddl);
        let entity = find(&output, entity);
        let query = find(&output, query);
        assert_eq!(
            ddl.contains("deleted_at"),
            soft_deletable,
            "{table}: DDL deleted_at"
        );
        assert_eq!(
            entity.contains("deleted_at"),
            soft_deletable,
            "{table}: entity model deleted_at"
        );
        assert_eq!(
            query.contains("include_deleted"),
            soft_deletable,
            "{table}: query plane include_deleted"
        );
    }
}
