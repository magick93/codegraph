//! A FUNCTIONAL pgmq stand-in for plain Postgres (CI's postgres:15 has no
//! pgmq extension): real queue tables with pgmq's msg_id/read_ct/vt
//! contract, so generated drain SQL behaves as it does against real pgmq.
//!
//! The OVERLOAD SET matters as much as the behaviour (issue #825). pgmq
//! resolves `delete` by parameter type — it ships BOTH `delete(text,
//! bigint)` and `delete(text, bigint[])` (pgmq 1.5.1) — so a stand-in with
//! a single `delete` accepts an untyped `pgmq.delete($1, $2)` that the real
//! extension refuses (`function pgmq.delete(unknown, unknown) is not
//! unique`). This stand-in mirrors the pair: a generated statement that
//! relies on the server inferring a parameter type fails here exactly as
//! it does in production.
//!
//! Consumers: the events runtime gate (`events_runtime_tests`, the
//! monolith drain end to end) and the dispatch pgmq pin
//! (`webhook_dispatch_pgmq_tests`, the workers statements under
//! tokio-postgres' untyped binding). One stand-in, so the two gates cannot
//! disagree about the overload set.
//!
//! Only the `pgmq` schema and its functions: no roles, no grants. A gate
//! that needs the harness roles provisions them itself.

pub const PGMQ_FUNCTIONAL_SHIM: &str = r#"
-- Functional pgmq stand-in (no extension available).
CREATE SCHEMA IF NOT EXISTS pgmq;

-- `msg_id` is an identity column, as in pgmq 1.5.1: inserting needs only
-- the table grant the migration band gives, not a sequence grant.
CREATE OR REPLACE FUNCTION pgmq.create(p_name text) RETURNS void
AS $shim$ BEGIN
  EXECUTE format('CREATE TABLE IF NOT EXISTS pgmq.q_%I (msg_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, read_ct INT DEFAULT 0, enqueued_at TIMESTAMPTZ DEFAULT now(), vt TIMESTAMPTZ NOT NULL DEFAULT now(), message JSONB)', p_name);
END $shim$ LANGUAGE plpgsql;

-- One two-argument overload, as in pgmq 1.5.1: `pgmq.send($1, $2)` is
-- unambiguous by arity.
CREATE OR REPLACE FUNCTION pgmq.send(p_queue text, p_msg jsonb) RETURNS bigint
AS $shim$ DECLARE v_id bigint; BEGIN
  EXECUTE format('INSERT INTO pgmq.q_%I (message) VALUES ($1) RETURNING msg_id', p_queue) INTO v_id USING p_msg;
  RETURN v_id;
END $shim$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION pgmq.read(p_queue text, p_vt int, p_qty int)
RETURNS TABLE (msg_id bigint, read_ct int, message jsonb)
AS $shim$ BEGIN
  RETURN QUERY EXECUTE format(
    'UPDATE pgmq.q_%I SET vt = now() + make_interval(secs => $1), read_ct = read_ct + 1 WHERE msg_id IN (SELECT msg_id FROM pgmq.q_%I WHERE vt <= now() ORDER BY msg_id LIMIT $2) RETURNING msg_id, read_ct, message', p_queue, p_queue)
    USING p_vt, p_qty;
END $shim$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION pgmq.delete(p_queue text, p_msg bigint) RETURNS void
AS $shim$ BEGIN
  EXECUTE format('DELETE FROM pgmq.q_%I WHERE msg_id = $1', p_queue) USING p_msg;
END $shim$ LANGUAGE plpgsql;

-- pgmq ships BOTH delete overloads (`delete(text, bigint)` and
-- `delete(text, bigint[])`; pgmq 1.5.1). The stand-in mirrors the pair so
-- an untyped `pgmq.delete($1, $2)` is ambiguous here exactly as it is
-- against the real extension (issue #825).
CREATE OR REPLACE FUNCTION pgmq.delete(p_queue text, p_msgs bigint[]) RETURNS void
AS $shim$ BEGIN
  EXECUTE format('DELETE FROM pgmq.q_%I WHERE msg_id = ANY($1)', p_queue) USING p_msgs;
END $shim$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION pgmq.list_queues() RETURNS TABLE (queue_name text)
AS $shim$ SELECT substring(tablename FROM 3) FROM pg_tables WHERE schemaname = 'pgmq' AND tablename LIKE 'q\_%'; $shim$ LANGUAGE sql;
"#;

// ── Shared gate setup (the #820b producers' live gates) ────────────────────
//
// The events-producer live gates — `events_producer_live_gate` (the #820b
// monolith leg) and `events_producer_workers_runtime_tests` (the #842
// workers/cornucopia leg) — stage the SAME pgmq story, so it lives here once
// and the two gates cannot drift.

use std::fs;
use std::path::{Path, PathBuf};

use super::postgres::GateDb;

/// Install pgmq the way a project's own `0003_pgmq_setup.sql` does.
///
/// The Supabase image pre-creates the `pgmq` schema as its superuser (the
/// #727 M6 prelude constraint), and `CREATE EXTENSION` requires ownership of
/// the schema its control file declares — so the migration role (plain
/// `postgres`, NOSUPERUSER) cannot install the extension there. The generated
/// `0003_pgmq_setup.sql` and its late-binding grants then fail as tolerated
/// phase-1 warnings, leaving `app_user` with no `USAGE` on `pgmq`: every
/// producer publish answers `permission denied for schema pgmq` (42501) and
/// rolls the action back. Drop the placeholder as the admin role and let the
/// migration role create the extension itself — the ownership a real project
/// ends up with when its own migration band runs first.
///
/// Plain Postgres has no pgmq at all; there the shared functional stand-in
/// supplies the functions and this is a no-op.
pub async fn prepare_pgmq(db: &GateDb, target: &codegraph_ops::pg::PgTarget) -> Result<(), String> {
    let installed = scalar(
        target,
        "SELECT count(*) FROM pg_extension WHERE extname = 'pgmq';",
    )
    .await?;
    if installed == "1" {
        return Ok(());
    }
    let available = scalar(
        target,
        "SELECT count(*) FROM pg_available_extensions WHERE name = 'pgmq';",
    )
    .await?;
    if available != "1" {
        return Ok(());
    }
    db.exec_as_admin("DROP SCHEMA IF EXISTS pgmq CASCADE;")
        .await?;
    codegraph_ops::db::psql_exec(target, "CREATE EXTENSION IF NOT EXISTS pgmq;")
        .await
        .map_err(|e| e.to_string())
}

/// Stage the migration set the scratch database can apply.
///
/// With the real extension installed the generated migrations run unchanged.
/// Without it (plain Postgres) the shared functional stand-in supplies the
/// pgmq functions — applied before the band — and the generated
/// `0003_pgmq_setup.sql` loses only its `CREATE EXTENSION` line: the queue
/// creation, the grants and the trigger function still run for real. The
/// returned guard keeps the staged directory alive while the band applies.
pub async fn stage_migrations(
    target: &codegraph_ops::pg::PgTarget,
    app_dir: &Path,
) -> Result<(PathBuf, Option<tempfile::TempDir>, bool), String> {
    let migrations = app_dir.join("migrations");
    let installed = codegraph_ops::db::psql_query(
        target,
        "SELECT count(*) FROM pg_extension WHERE extname = 'pgmq';",
    )
    .await
    .map_err(|e| e.to_string())?
        == "1";
    if installed {
        return Ok((migrations, None, false));
    }
    let staged = tempfile::tempdir().map_err(|e| e.to_string())?;
    let dst = staged.path().join("migrations");
    fs::create_dir_all(&dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(&migrations).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let dst_path = dst.join(&name);
        if name.to_string_lossy().contains("pgmq_setup") {
            let generated = fs::read_to_string(entry.path()).map_err(|e| e.to_string())?;
            let shimmed = generated.replace(
                "CREATE EXTENSION IF NOT EXISTS pgmq;",
                "-- pgmq is supplied by the functional stand-in",
            );
            fs::write(&dst_path, shimmed).map_err(|e| e.to_string())?;
        } else {
            fs::copy(entry.path(), &dst_path).map_err(|e| e.to_string())?;
        }
    }
    Ok((dst, Some(staged), true))
}

/// The one-shot every producer gate runs: install pgmq (the real extension,
/// or the functional stand-in on plain Postgres), then apply the generated
/// migration band over the scratch database.
pub async fn apply_pgmq_band(
    db: &GateDb,
    target: &codegraph_ops::pg::PgTarget,
    app_dir: &Path,
) -> Result<(), String> {
    prepare_pgmq(db, target).await?;
    let (migrations_dir, _staged, needs_shim) = stage_migrations(target, app_dir).await?;
    if needs_shim {
        codegraph_ops::db::psql_exec(target, PGMQ_FUNCTIONAL_SHIM)
            .await
            .map_err(|e| e.to_string())?;
    }
    db.apply_migrations(&migrations_dir).await
}

/// One trimmed scalar over psql (the gates' probe shape).
pub async fn scalar(target: &codegraph_ops::pg::PgTarget, sql: &str) -> Result<String, String> {
    codegraph_ops::db::psql_query(target, sql)
        .await
        .map(|value| value.trim().to_string())
        .map_err(|e| e.to_string())
}
