//! Issue #700 — the live DB-tier gate for child-table tenancy.
//!
//! Child rows (contained value objects and junctions) had NO writer that
//! bound `platform_organization_id`: the SeaORM `child_insert_sql`, the
//! cornucopia `insert_{entity}_{child}` / `link_{junction}` queries and the
//! media handler all omitted it, so the DDL's zero default was persisted and
//! every child policy tolerated zeros — which made those rows readable AND
//! writable by EVERY organization at the database tier.
//!
//! A template pin cannot prove that hole is closed, so this gate generates a
//! migration set with the CURRENT generators (never a committed fixture tree,
//! which may be stale — that is how the defect survived review) and drives it
//! against real Postgres:
//!
//! 1. **The writer fix**: an INSERT that omits the tenant column is stamped
//!    with the session organization by the child's BEFORE INSERT trigger.
//! 2. **The upgrade path**: re-applying the child's RLS migration — every
//!    migration file is re-applied on each `migrate` run, which is why that
//!    file IS the upgrade migration — backfills a legacy zero-tenant row from
//!    its parent.
//! 3. **The fix itself**: afterwards the child policies are exact-org. Org A
//!    reads its rows; org B reads NONE of them (before #700 both read them).
//!
//! The fixture child under test (`common.event_base_personbasetype`) is a
//! contained-VO child. A junction child (`refers T[]`) renders through the
//! same `child_table_rls_context` and therefore the same file — the in-crate
//! `db::ddl::tests` pins cover that shape structurally.
//!
//! **Scope of the evidence.** This gate connects as the migration owner, which
//! on the Supabase image has `BYPASSRLS` — so it cannot prove that the
//! `NO FORCE` window is load-bearing for a non-bypassing owner. The in-crate
//! `db::ddl::tests::child_rls_backfills_…` pin owns that claim (it pins the
//! enable → NO FORCE → backfill → FORCE ordering); this gate owns the
//! behavioural result.
//!
//! Needs the **Supabase postgres image** reachable at `DATABASE_URL` (or the
//! gate container fallback) and `psql` on PATH:
//!
//! ```text
//! DATABASE_URL=postgres://postgres:postgres@127.0.0.1:54350/postgres \
//!   cargo test -p codegraph --test child_tenant_contract_tests -- --ignored --nocapture
//! ```

#[path = "test_framework/mod.rs"]
mod test_framework;

use std::path::{Path, PathBuf};

use codegraph_ops::db::{psql_exec, psql_query};
use codegraph_ops::pg::PgTarget;
use test_framework::postgres::{GateDb, resolve_base_target};

const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
const ORG_B: &str = "22222222-2222-4222-8222-222222222222";
const PARENT_A: &str = "dddddddd-0000-4000-8000-000000000001";
const PARENT_B: &str = "dddddddd-0000-4000-8000-000000000002";
/// A second org-A parent: the single-valued child allows one row per parent
/// (issue #852), so the fresh-write leg needs a parent with no child yet.
const PARENT_A2: &str = "dddddddd-0000-4000-8000-000000000003";
const ZERO_TENANT: &str = "00000000-0000-0000-0000-000000000000";

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Generate the review fixture's models with the CURRENT generators into
/// `out` — the same inputs every other full-pipeline gate uses, so the
/// migration set under test is the one a consumer would receive.
async fn generate_migrations(out: &Path) {
    let fixtures = fixtures_dir();
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixtures.join("domains.toml"),
        output: out,
        sources: codegraph::driver::SourceArgs {
            schemas: Some(&fixtures),
            classifier: Some(&fixtures.join("classifier.toml")),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            // Absent profiles ⇒ the no-plan (all generators) path the sibling
            // pipeline gates use.
            profiles_config_path: Some(PathBuf::from("definitely-absent-profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("fixture generation must succeed");
}

/// Run `sql` as `app_user` under a session for `org`, returning
/// `OK|<value>` or `<SQLSTATE>|<message>` (the `authz_contract` probe shape).
async fn probe(target: &PgTarget, org: &str, sql: &str) -> String {
    let payload = format!(
        "BEGIN;\nSET LOCAL ROLE app_user;\n\
         DO $probe_wrapper$\nDECLARE v text;\nBEGIN\n\
           PERFORM set_config('app.organization_id', '{org}', true);\n\
           CREATE TEMP TABLE IF NOT EXISTS probe_result(state text, detail text);\n\
           DELETE FROM probe_result;\n\
           BEGIN\n\
             EXECUTE $probe${sql}$probe$ INTO v;\n\
             INSERT INTO probe_result VALUES ('OK', coalesce(v, ''));\n\
           EXCEPTION WHEN OTHERS THEN\n\
             INSERT INTO probe_result VALUES (SQLSTATE, left(SQLERRM, 200));\n\
           END;\n\
         END\n$probe_wrapper$;\n\
         SELECT state || '|' || detail FROM probe_result;\n\
         ROLLBACK;"
    );
    let out = psql_query(target, &payload).await.expect("probe psql run");
    out.lines()
        .filter(|l| !matches!(l.trim(), "BEGIN" | "SET" | "DO" | "ROLLBACK" | ""))
        .filter(|l| !l.trim().starts_with("SET LOCAL ROLE"))
        .rev()
        .find(|l| l.contains('|'))
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Run the repository's single-valued child replace (DELETE + INSERT) for
/// `PARENT_A` in two concurrent `app_user` transactions; the first holds its
/// transaction open for a while so the second overlaps it. With `lock`, each
/// transaction first takes the parent row lock the generated writers take
/// (issue #852). Returns each transaction's outcome (Err = psql's failure
/// text).
async fn concurrent_replaces(
    target: &PgTarget,
    child: &str,
    fk: &str,
    lock: bool,
) -> Vec<Result<(), String>> {
    let replace = |writer: &str, hold: &str| {
        let lock_sql = if lock {
            format!("SELECT id FROM common.event_base WHERE id = '{PARENT_A}' FOR UPDATE;\n")
        } else {
            String::new()
        };
        format!(
            "BEGIN;\nSET LOCAL ROLE app_user;\n\
             SELECT set_config('app.organization_id', '{ORG_A}', true);\n\
             {lock_sql}\
             DELETE FROM {CHILD_SCHEMA}.{child} WHERE {fk} = '{PARENT_A}';\n\
             INSERT INTO {CHILD_SCHEMA}.{child} ({fk}, family_name, given_name) \
             VALUES ('{PARENT_A}', '{writer}', 'Replace');\n\
             SELECT pg_sleep({hold});\n\
             COMMIT;"
        )
    };
    let first = replace("First", "2");
    let second = replace("Second", "0");
    let (a, b) = tokio::join!(psql_exec(target, &first), async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        psql_exec(target, &second).await
    });
    [a, b]
        .into_iter()
        .map(|r| r.map_err(|e| e.to_string()))
        .collect()
}

fn assert_ok(result: &str, value: &str, context: &str) {
    assert_eq!(
        result,
        format!("OK|{value}"),
        "{context}: expected OK|{value}, got {result:?}"
    );
}

/// Locate a migration by suffix: the numeric prefix is a global counter that
/// moves whenever a generator adds a file, so the gate must not hardcode it.
fn migration_by_suffix(dir: &Path, suffix: &str) -> PathBuf {
    let mut hits: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read migrations dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().ends_with(suffix))
                .unwrap_or(false)
        })
        .collect();
    hits.sort();
    assert_eq!(
        hits.len(),
        1,
        "expected exactly one migration ending in {suffix}, found {hits:?}"
    );
    hits.remove(0)
}

/// The contained-VO child of `common.event_base` (a `contains` of a person
/// name — the columns it carries are that VO's, not a referenced entity's).
/// A junction child (`refers T[]`) renders through the SAME
/// `child_table_rls_context`, i.e. the same file shape; the in-crate
/// `db::ddl::tests` pins cover it structurally, so this gate spends its time
/// on the database behaviour.
const CHILD_SCHEMA: &str = "common";
const CHILD: &str = "event_base_personbasetype";
const CHILD_FK: &str = "event_base_id";

/// Issue #1166: every generated table with an org-isolation policy has an
/// index that starts with the tenant column — from its own tenant-index
/// migration, or from the per-tenant unique index of its business id.
#[tokio::test]
async fn every_org_isolated_table_has_a_tenant_leading_index() {
    let out = tempfile::tempdir().expect("temp output dir");
    generate_migrations(out.path()).await;

    let mut isolated = std::collections::BTreeSet::new();
    let mut indexed = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(out.path().join("migrations")).expect("migrations dir") {
        let sql = std::fs::read_to_string(entry.expect("entry").path()).expect("read sql");
        for line in sql.lines().map(|l| l.replace('"', "")) {
            if let Some(table) = line.strip_prefix("CREATE POLICY org_isolation_select ON ") {
                isolated.insert(table.trim().to_string());
            }
            if line.starts_with("CREATE ") && line.contains("INDEX IF NOT EXISTS") {
                let Some((table, columns)) = line
                    .split_once(" ON ")
                    .and_then(|(_, on)| on.split_once('('))
                else {
                    continue;
                };
                if columns.starts_with("platform_organization_id") {
                    indexed.insert(table.trim().to_string());
                }
            }
        }
    }
    // `platform_integrations` is a hand-written schema with its own policies.
    isolated.retain(|t| !t.starts_with("platform_integrations."));
    assert!(
        isolated.contains(&format!("{CHILD_SCHEMA}.{CHILD}")),
        "the fixture must carry a child table: {isolated:?}"
    );
    let missing: Vec<_> = isolated.difference(&indexed).collect();
    assert!(missing.is_empty(), "no tenant-leading index: {missing:?}");
}

#[tokio::test]
#[ignore = "generates + migrates a fixture; needs the Supabase postgres image (set DATABASE_URL)"]
#[expect(
    clippy::too_many_lines,
    reason = "a linear scenario: each step needs the state the last one left"
)]
async fn child_rows_carry_the_session_org_and_evict_the_zero_tenant() {
    let out = tempfile::tempdir().expect("temp output dir");
    generate_migrations(out.path()).await;
    let migrations = out.path().join("migrations");
    assert!(
        migrations.is_dir(),
        "the pipeline must emit a migrations dir at {migrations:?}"
    );

    let base = resolve_base_target()
        .await
        .expect("a Postgres base target (DATABASE_URL or the gate container)");
    // The supported target is the Supabase image (#640); `auth` is its marker.
    let supabase_image = psql_query(
        &base,
        "SELECT count(*) FROM pg_namespace WHERE nspname = 'auth';",
    )
    .await
    .map(|v| v.trim() != "0")
    .unwrap_or(false);
    // Fail LOUD when the target cannot serve the generated set. The product
    // decision is Supabase-only (#640): the generated `0003_pgmq_setup.sql`
    // installs an `emit_domain_event` that calls `pgmq.send`, so on a plain
    // `postgres:<n>` service every tenant-table INSERT raises and this gate
    // would report a #700 regression that is really a fixture environment.
    // Not a skip — a named requirement.
    assert!(
        supabase_image,
        "this gate needs the Supabase postgres image (the `auth` schema and the \
         pgmq functions the generated migrations install): the target at \
         {}:{} has no `auth` schema. Plain `postgres:<n>` is not a supported \
         target (#640); the supported image is \
         public.ecr.aws/supabase/postgres:17.6.1.132.",
        base.host, base.port
    );
    let db = GateDb::create(base)
        .await
        .expect("create the per-run database");
    db.apply_migrations(&migrations)
        .await
        // `run_api_migrations` WARNS on per-file phase errors and still
        // returns Ok, so this only proves the run completed — the assertions
        // below (the table, the trigger, the policies) are what prove the set
        // is sound.
        .expect("the generated migration set must run");

    // A target for owner-side statements: GateDb's app target is the
    // migration owner (on the Supabase image `postgres` is also BYPASSRLS, so
    // it can disable the trigger). This is NOT RLS evidence — every probe
    // below runs as `app_user` through `SET LOCAL ROLE`.
    let target = PgTarget::from_url(&db.url()).expect("parse the gate db url");

    // Issue #1166, on the catalog: no table of this generated set has an
    // org-isolation policy without a full index that starts with the tenant.
    let unindexed = psql_query(
        &target,
        "SELECT coalesce(string_agg(p.schemaname || '.' || p.tablename, ', '), '') \
           FROM pg_policies p \
          WHERE p.policyname = 'org_isolation_select' \
            AND p.schemaname <> 'platform_integrations' \
            AND NOT EXISTS (SELECT 1 FROM pg_index i \
                  JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = i.indkey[0] \
                 WHERE i.indrelid = format('%I.%I', p.schemaname, p.tablename)::regclass \
                   AND i.indpred IS NULL AND a.attname = 'platform_organization_id');",
    )
    .await
    .expect("read pg_index");
    assert_eq!(unindexed.trim(), "", "tables without a tenant index");

    // Parents: org A and org B each own one row.
    psql_exec(
        &target,
        &format!(
            "INSERT INTO common.event_base (id, platform_organization_id, family_name, given_name, title) VALUES \
             ('{PARENT_A}', '{ORG_A}', 'A', 'Parent', 'A'), \
             ('{PARENT_A2}', '{ORG_A}', 'A2', 'Parent', 'A2'), \
             ('{PARENT_B}', '{ORG_B}', 'B', 'Parent', 'B');"
        ),
    )
    .await
    .expect("insert parent rows");

    {
        let child = CHILD;
        let fk = CHILD_FK;
        let trigger = format!("trg_{child}_set_org_id");

        // (1) THE WRITER FIX is live: the generated migration created the
        // child's OWN org trigger (the #700 defect was that only parents had
        // one). Asserted on the catalog, not the template.
        let count = psql_query(
            &target,
            &format!(
                "SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
                 WHERE NOT t.tgisinternal AND c.relname = '{child}' AND t.tgname = '{trigger}';"
            ),
        )
        .await
        .expect("read pg_trigger");
        assert_eq!(count.trim(), "1", "child {child} carries its org trigger");

        // A LEGACY child row: written before that trigger existed. The
        // trigger is disabled for exactly this statement to reproduce the
        // pre-#700 writer shape.
        psql_exec(
            &target,
            &format!(
                "ALTER TABLE {CHILD_SCHEMA}.{child} DISABLE TRIGGER {trigger}; \
                 INSERT INTO {CHILD_SCHEMA}.{child} (platform_organization_id, {fk}, family_name, given_name) \
                 VALUES ('{ZERO_TENANT}', '{PARENT_A}'{extra_vals}); \
                 ALTER TABLE {CHILD_SCHEMA}.{child} ENABLE TRIGGER {trigger};",
                extra_vals = ", 'Legacy', 'Child'",
            ),
        )
        .await
        .expect("insert the legacy zero-tenant child row");

        let zero = psql_query(
            &target,
            &format!(
                "SELECT platform_organization_id::text FROM {CHILD_SCHEMA}.{child} \
                 WHERE {fk} = '{PARENT_A}' AND platform_organization_id = '{ZERO_TENANT}';"
            ),
        )
        .await
        .expect("read the legacy tenant");
        assert_eq!(
            zero.trim(),
            ZERO_TENANT,
            "{child}: the legacy row starts at zero"
        );

        // (2) THE UPGRADE PATH: re-apply the child's own RLS migration — the
        // exact file `testkit migrate` re-applies to every existing
        // deployment.
        let rls = migration_by_suffix(&migrations, &format!("_{child}_rls.sql"));
        let sql = std::fs::read_to_string(&rls).expect("read the child rls migration");
        psql_exec(&target, &sql)
            .await
            .expect("re-applying the child rls migration must succeed");

        let repaired = psql_query(
            &target,
            &format!(
                "SELECT platform_organization_id::text FROM {CHILD_SCHEMA}.{child} \
                 WHERE {fk} = '{PARENT_A}';"
            ),
        )
        .await
        .expect("read the repaired tenant");
        assert_eq!(
            repaired.trim(),
            ORG_A,
            "{child}: the backfill must repair the legacy row from its parent"
        );

        // (3) THE POLICIES THEMSELVES, read back from the catalog. A
        // row-level probe cannot prove the tolerance is gone (the backfill
        // already moved every row), so assert on the policy expressions Postgres
        // recorded: none may name the zero tenant, and the four org-isolation
        // policies must be present.
        let policies = psql_query(
            &target,
            &format!(
                "SELECT p.polname || '::: ' || coalesce(pg_get_expr(polqual, polrelid), '') \
                   || ' ' || coalesce(pg_get_expr(polwithcheck, polrelid), '') \
                   FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid \
                  WHERE c.relname = '{child}' ORDER BY p.polname;"
            ),
        )
        .await
        .expect("read pg_policy");
        let org_policies: Vec<&str> = policies
            .lines()
            .filter(|l| l.starts_with("org_isolation_"))
            .collect();
        assert_eq!(
            org_policies.len(),
            4,
            "{child}: select/insert/update/delete policies:\n{policies}"
        );
        assert!(
            !policies.contains(ZERO_TENANT),
            "{child}: no child policy may tolerate the zero tenant — the \
             database itself must record the exact-org predicate:\n{policies}"
        );

        // A reads its child row; B reads none of them.
        let a_count = probe(
            &target,
            ORG_A,
            &format!("SELECT count(*) FROM {CHILD_SCHEMA}.{child}"),
        )
        .await;
        assert_ok(
            &a_count,
            "1",
            &format!("{child}: org A reads its backfilled row"),
        );

        let b_count = probe(
            &target,
            ORG_B,
            &format!("SELECT count(*) FROM {CHILD_SCHEMA}.{child}"),
        )
        .await;
        assert_ok(
            &b_count,
            "0",
            &format!("{child}: org B must not read org A's child rows (#700)"),
        );

        // (1b) THE WRITER FIX, end to end: an INSERT that omits the tenant
        // column — the shape every generated writer emits — is stamped with
        // the session organization.
        let stamped = probe(
            &target,
            ORG_A,
            &format!(
                "WITH ins AS (INSERT INTO {CHILD_SCHEMA}.{child} ({fk}{extra_cols}) \
                 VALUES ('{PARENT_A2}'{extra_vals}) \
                 RETURNING platform_organization_id::text AS tenant) SELECT tenant FROM ins",
                extra_cols = ", family_name, given_name",
                extra_vals = ", 'Fresh', 'Row'",
            ),
        )
        .await;
        assert_ok(
            &stamped,
            ORG_A,
            &format!("{child}: the INSERT trigger stamps the session organization"),
        );

        // And org B still cannot see the row A just created.
        let b_after = probe(
            &target,
            ORG_B,
            &format!("SELECT count(*) FROM {CHILD_SCHEMA}.{child}"),
        )
        .await;
        assert_ok(
            &b_after,
            "0",
            &format!("{child}: org B sees nothing after A's write"),
        );

        // (4) ONE ROW PER PARENT (issue #852): the single-valued child's RLS
        // migration made the parent FK UNIQUE, so a second row for a parent
        // that already has one is refused by the database itself — the
        // repository's DELETE + INSERT replace can no longer leave two.
        let index = format!("uq_{child}_{fk}");
        let indexed = psql_query(
            &target,
            &format!(
                "SELECT count(*) FROM pg_indexes WHERE schemaname = '{CHILD_SCHEMA}' \
                 AND tablename = '{child}' AND indexname = '{index}';"
            ),
        )
        .await
        .expect("read pg_indexes");
        assert_eq!(indexed.trim(), "1", "{child}: the {index} index exists");

        let duplicate = probe(
            &target,
            ORG_A,
            &format!(
                "INSERT INTO {CHILD_SCHEMA}.{child} ({fk}, family_name, given_name) \
                 VALUES ('{PARENT_A}', 'Second', 'Row') RETURNING 'inserted'"
            ),
        )
        .await;
        assert!(
            duplicate.contains("23505") || duplicate.contains("duplicate key"),
            "{child}: a second row for one parent must be refused (#852), got: {duplicate}"
        );

        // (5) THE UPGRADE PATH for #852: a pre-#852 deployment can already
        // hold duplicates. Reproduce one (index dropped, the owner writes an
        // OLDER and a NEWER row beside the existing one), re-apply the child
        // RLS migration, and prove exactly the newest survives and the index
        // is back.
        psql_exec(
            &target,
            &format!(
                "DROP INDEX {CHILD_SCHEMA}.{index}; \
                 ALTER TABLE {CHILD_SCHEMA}.{child} DISABLE TRIGGER {trigger}; \
                 INSERT INTO {CHILD_SCHEMA}.{child} (platform_organization_id, {fk}, family_name, given_name, created_at) VALUES \
                 ('{ORG_A}', '{PARENT_A}', 'Older', 'Dup', now() - interval '1 day'), \
                 ('{ORG_A}', '{PARENT_A}', 'Newest', 'Dup', now() + interval '1 day'); \
                 ALTER TABLE {CHILD_SCHEMA}.{child} ENABLE TRIGGER {trigger};"
            ),
        )
        .await
        .expect("seed pre-#852 duplicate child rows");
        psql_exec(&target, &sql)
            .await
            .expect("re-applying the child rls migration over duplicates must succeed");
        let survivors = psql_query(
            &target,
            &format!(
                "SELECT string_agg(family_name, ',') FROM {CHILD_SCHEMA}.{child} \
                 WHERE {fk} = '{PARENT_A}';"
            ),
        )
        .await
        .expect("read the surviving child rows");
        assert_eq!(
            survivors.trim(),
            "Newest",
            "{child}: the dedup keeps exactly the newest row per parent (#852)"
        );
        let reindexed = psql_query(
            &target,
            &format!(
                "SELECT count(*) FROM pg_indexes WHERE schemaname = '{CHILD_SCHEMA}' \
                 AND tablename = '{child}' AND indexname = '{index}';"
            ),
        )
        .await
        .expect("read pg_indexes after re-apply");
        assert_eq!(
            reindexed.trim(),
            "1",
            "{child}: the {index} index is rebuilt"
        );

        // (6) THE WRITERS SERIALIZE (issue #852): the index alone turns a
        // concurrent replace into a 23505 (a 409 to the client). The parent
        // row lock the repository takes first — SeaORM's explicit
        // `FOR UPDATE`, cornucopia's unconditional parent UPDATE — makes the
        // second replace WAIT and then succeed. Two app_user sessions run the
        // repository's replace sequence concurrently (the first holds its
        // transaction open), with and without that lock.
        let locked = concurrent_replaces(&target, child, fk, true).await;
        assert!(
            locked.iter().all(|r| r.is_ok()),
            "{child}: locked concurrent replaces must both succeed, got {locked:?}"
        );
        let rows = psql_query(
            &target,
            &format!("SELECT count(*) FROM {CHILD_SCHEMA}.{child} WHERE {fk} = '{PARENT_A}';"),
        )
        .await
        .expect("count rows after the locked replaces");
        assert_eq!(
            rows.trim(),
            "1",
            "{child}: one row per parent after both commit"
        );

        // Teeth: the same sequence WITHOUT the parent lock — one writer is
        // refused by the UNIQUE index, which is the 409 the lock prevents.
        let unlocked = concurrent_replaces(&target, child, fk, false).await;
        let refused: Vec<&String> = unlocked.iter().filter_map(|r| r.as_ref().err()).collect();
        assert_eq!(
            refused.len(),
            1,
            "{child}: without the lock exactly one replace must be refused, got {unlocked:?}"
        );
        assert!(
            refused[0].contains("duplicate key") || refused[0].contains("23505"),
            "{child}: the unlocked loser is a unique violation, got {}",
            refused[0]
        );
    }

    db.cleanup().await;
}
