# ci-local (issue #628) — one command mirroring the CI matrix
# (.github/workflows/ci.yml): lint, workspace tests, audit, ops lane.
#
# Pairing: the root rust-toolchain.toml pin (#627) supplies the compiler
# parity — this justfile supplies the command parity. The drift contract is
# enforced by crates/codegraph/tests/ci_local_contract.rs: every non-exempt
# `run:` step in ci.yml must appear here (runner-only steps — sudo/curl
# installs and version probes — are exempt; their work is replaced by the
# WARN + skip guards below).
#
# Per-gate degradation: a gate whose tooling is absent (psql/Postgres,
# hurl, cargo-audit, wasm32 target) prints a WARN line and SKIPS (exit 0)
# so the full matrix completes on any machine; a gate whose tooling is
# present and that FAILS fails the run — exactly like CI, modulo the
# runner-only steps.
#
# Usage:
#   just ci-local    (or just)       # full matrix
#   just lint | test | audit | ops   # one leg
#   just ops-db-integration          # one ops gate
#   just ops-service-ops-hurl

# Full CI matrix — `just ci-local` is the one-command local gate; merge
# requires this green.
ci-local: lint test audit ops

default: ci-local

# CI lint job: check + fmt --check + clippy -D warnings (including the
# function size lint — the limit and its rule live in clippy.toml).
lint:
    cargo check --workspace
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings -D clippy::too_many_lines

# CI test job: workspace tests under CI's RUSTFLAGS. AGENTS.md mandates
# local full-suite runs mirror the flag — without it every test binary
# links with full debuginfo (~3.6 GB each across ~200 test targets).
test:
    RUSTFLAGS="-C debuginfo=0" cargo test --workspace

# CI audit job; skip-WARN when cargo-audit is not installed.
audit:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! command -v cargo-audit >/dev/null 2>&1; then
        echo "WARN audit — cargo-audit not installed; skipping (install: cargo install cargo-audit)"
        exit 0
    fi
    cargo audit

# CI test-ops-integration job: the ignored gates (service_ops_compile_gate
# is wired into CI by issue #629's pin work — mirrored here ahead of it).
ops: ops-db-integration ops-generator-tests ops-wrapper-compile ops-hooks-runtime ops-producer-workers ops-media-runtime ops-cornucopia-include ops-cornucopia-batch ops-cornucopia-filters ops-statement-counts ops-workflow ops-cornucopia-lifecycle ops-ddd-lifecycle-runtime ops-manual-read-model ops-clearable-update ops-cornucopia-param-types ops-error-mapping ops-ddd-sql-numeric ops-case-outbox ops-case-events ops-case-timers ops-case-versioning ops-case-mvp ops-wasm-compile ops-service-ops-compile ops-service-ops-hurl ops-producer-monolith ops-invariants-live ops-separation-of-duties ops-case-workflows-live ops-boot-migration ops-webhook-pgmq ops-webhook-tenancy ops-webhook-delivery ops-auth-cache ops-authz-contract ops-cli-lifecycle ops-functions-compile ops-openapi-document

ops-db-integration:
    #!/usr/bin/env bash
    set -euo pipefail
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping db_integration"
        exit 0
    fi
    # Issue #708: mirror CI's fail-closed gate. When the target serves the
    # Supabase band, export CODEGRAPH_REQUIRE_SUPABASE=1 so a missing
    # capability FAILS naming the image (exactly like CI); on a plain
    # Postgres target, leave it unset (today's skip behaviour) but say so
    # loudly.
    SUPA=$(psql "$DB_URL" -Atc "SELECT coalesce(string_agg(name, ','), '') FROM (SELECT 'auth schema' AS name WHERE NOT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname='auth') UNION ALL SELECT 'pgmq' WHERE NOT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name='pgmq') UNION ALL SELECT 'pg_tle' WHERE NOT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name='pg_tle') UNION ALL SELECT 'http' WHERE NOT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name='http')) missing;" 2>/dev/null || echo "unreachable")
    if [ -z "$SUPA" ]; then
        export CODEGRAPH_REQUIRE_SUPABASE=1
    else
        echo "WARN ops — $DB_URL is plain Postgres (missing: ${SUPA}): the 2 full-band tests will SKIP."
        echo "        point DATABASE_URL at public.ecr.aws/supabase/postgres:17.6.1.132, or set CODEGRAPH_REQUIRE_SUPABASE=1 to fail instead of skip"
    fi
    cargo test -p codegraph-ops --test db_integration -- --ignored --nocapture

ops-authz-contract:
    #!/usr/bin/env bash
    set -euo pipefail
    # DB-level authorization (#169) + the API-key admin functions (#993).
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping authz_contract"
        exit 0
    fi
    cargo test -p codegraph-ops --test authz_contract -- --ignored --nocapture

ops-cli-lifecycle:
    #!/usr/bin/env bash
    set -euo pipefail
    # The generated CLI's connect lifecycle (#994) and modeled commands
    # (#995), each built and driven against a stub API.
    cargo test -p codegraph --test cli_connect_lifecycle_tests -- --ignored --nocapture
    cargo test -p codegraph --test cli_entity_commands_tests -- --ignored --nocapture
    cargo test -p codegraph --test cli_modeled_commands_tests -- --ignored --nocapture

# Every function binding compiles in a generated app (issue #1134).
ops-functions-compile:
    cargo test -p codegraph --test rosetta_function_tests -- --ignored --nocapture

# The generated monolith serves a complete OpenAPI document (issue #1135).
ops-openapi-document:
    cargo test -p codegraph --test openapi_mounted_routes_tests -- --ignored --nocapture

ops-generator-tests:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo test -p codegraph --test ops_generator_tests -- --ignored --nocapture

ops-wrapper-compile:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo test -p codegraph --test wrapper_compile_tests -- --ignored --nocapture

ops-hooks-runtime:
    #!/usr/bin/env bash
    set -euo pipefail
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping hooks_cornucopia_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test hooks_cornucopia_runtime_tests -- --ignored --nocapture

ops-producer-workers:
    #!/usr/bin/env bash
    set -euo pipefail
    # The events-producer publishing plane's workers/cornucopia leg (issue
    # #842): the worker crate's own command path (`update_with_events` +
    # the cornucopia `publish_*_in_tx`), assembled verbatim into a scratch
    # workspace and driven over real Postgres — typed envelope + identity +
    # traceparent, rollback on a failing second publish, one row per event
    # on replay. No hurl needed (the workers plane has no HTTP action
    # surface — the gate invokes the command path directly).
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping events_producer_workers_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test events_producer_workers_runtime_tests -- --ignored --nocapture

ops-media-runtime:
    #!/usr/bin/env bash
    set -euo pipefail
    # The media plane's behavioural gate (#695 / #795): boots RustFS in
    # docker, generates + builds + boots the app for the r2 AND s3 provider
    # rows. Needs docker, curl >= 8, psql and the Supabase postgres image.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v docker >/dev/null 2>&1 || ! docker info >/dev/null 2>&1; then
        echo "WARN ops — no docker daemon; skipping media_runtime_tests"
        exit 0
    fi
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping media_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test media_runtime_tests -- --ignored --nocapture

ops-cornucopia-include:
    #!/usr/bin/env bash
    set -euo pipefail
    # The cornucopia include plane's runtime pin (issue #781 P1): the
    # generated include SQL as app_user under the RLS session bundle.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping cornucopia_include_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test cornucopia_include_runtime_tests -- --ignored --nocapture

ops-cornucopia-lifecycle:
    #!/usr/bin/env bash
    set -euo pipefail
    # The cornucopia `.ddd` lifecycle plane (issue #1049): restore, purge
    # and propagation compiled against the real cornucopia-queries crate.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping cornucopia_lifecycle_compile_tests"
        exit 0
    fi
    cargo test -p codegraph --test cornucopia_lifecycle_compile_tests -- --ignored --nocapture

ops-ddd-lifecycle-runtime:
    #!/usr/bin/env bash
    set -euo pipefail
    # The `.ddd` lifecycle's emitted cornucopia SQL executed as app_user
    # under the RLS session bundle (issue #1061): soft delete per marker
    # kind, restore, purge, Restrict, SoftCascade, cross-tenant.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping ddd_lifecycle_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test ddd_lifecycle_runtime_tests -- --ignored --nocapture

ops-manual-read-model:
    #!/usr/bin/env bash
    set -euo pipefail
    # A hand-written body's cross-domain read model (issue #1115): the
    # emitted statement reads another domain's table, many rows, as
    # app_user under the RLS session bundle; another org sees none of them.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping manual_read_model_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test manual_read_model_runtime_tests -- --ignored --nocapture

ops-cornucopia-batch:
    #!/usr/bin/env bash
    set -euo pipefail
    # Batched child hydration (issue #997): the emitted `_batch` child reads
    # return exactly the per-parent rows (200 roots x 5 children x 3).
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping cornucopia_batch_hydration_tests"
        exit 0
    fi
    cargo test -p codegraph --test cornucopia_batch_hydration_tests -- --ignored --nocapture

ops-cornucopia-filters:
    #!/usr/bin/env bash
    set -euo pipefail
    # List filters run in SQL (issue #999): for every filter combination the
    # emitted count is the filtered count and 0-based pages partition it.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping cornucopia_list_filter_tests"
        exit 0
    fi
    cargo test -p codegraph --test cornucopia_list_filter_tests -- --ignored --nocapture

ops-statement-counts:
    #!/usr/bin/env bash
    set -euo pipefail
    # Statements and round trips per request, on the wire (issue #1091
    # Phase 0): the generated monolith and cornucopia worker stay within
    # tests/fixtures/statement_counts/baseline.txt.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping statement_count_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test statement_count_runtime_tests -- --ignored --nocapture

ops-workflow:
    #!/usr/bin/env bash
    set -euo pipefail
    # The workflow engine on real Postgres: timers and repeated requests, as
    # the owner and as app_user, and the status written with the record.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping the workflow engine tests"
        exit 0
    fi
    cargo test -p codegraph-workflow --test timer_tests -- --ignored --nocapture
    cargo test -p codegraph-workflow --test write_both_tests -- --ignored --nocapture

ops-clearable-update:
    #!/usr/bin/env bash
    set -euo pipefail
    # Update fields are merge patches (issue #1056): the emitted cornucopia
    # update and SeaORM range clause clear on `null` and keep on absence.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping clearable_update_tests"
        exit 0
    fi
    cargo test -p codegraph --test clearable_update_tests -- --ignored --nocapture

ops-cornucopia-param-types:
    #!/usr/bin/env bash
    set -euo pipefail
    # The cornucopia build script's parameter-type table (issue #964): real
    # cornucopia codegen + the typed protocol over real Postgres.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping cornucopia_param_types_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test cornucopia_param_types_runtime_tests -- --ignored --nocapture

ops-error-mapping:
    #!/usr/bin/env bash
    set -euo pipefail
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping error_mapping_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test error_mapping_runtime_tests -- --ignored --nocapture

ops-ddd-sql-numeric:
    #!/usr/bin/env bash
    set -euo pipefail
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping ddd_sql_numeric_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test ddd_sql_numeric_runtime_tests -- --ignored --nocapture

ops-case-outbox:
    #!/usr/bin/env bash
    set -euo pipefail
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping case_outbox_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test case_outbox_runtime_tests -- --ignored --nocapture

ops-case-events:
    #!/usr/bin/env bash
    set -euo pipefail
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping case_events_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test case_events_runtime_tests -- --ignored --nocapture

ops-case-timers:
    #!/usr/bin/env bash
    set -euo pipefail
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping case_timers_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test case_timers_runtime_tests -- --ignored --nocapture

ops-case-versioning:
    #!/usr/bin/env bash
    set -euo pipefail
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping case_versioning_runtime_tests"
        exit 0
    fi
    cargo test -p codegraph --test case_versioning_runtime_tests -- --ignored --nocapture

# The epic #872 MVP (issue #878): docker compose when a daemon is reachable,
# else the same HTTP drive against a host-booted app over Postgres.
ops-case-mvp:
    #!/usr/bin/env bash
    set -euo pipefail
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! docker info >/dev/null 2>&1; then
        if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
            echo "WARN ops — no Docker daemon and Postgres unreachable ($DB_URL); skipping case_mvp_compose_gate"
            exit 0
        fi
    fi
    cargo test -p codegraph --test case_mvp_compose_gate -- --ignored --nocapture

ops-wasm-compile:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! command -v rustup >/dev/null 2>&1; then
        echo "WARN ops — rustup not installed; cannot ensure wasm32-unknown-unknown; skipping worker_wasm_compile_tests, case_core_wasm_compile_tests and the cases-core compile pin"
        exit 0
    fi
    if ! rustup target list --installed 2>/dev/null | grep -q wasm32-unknown-unknown; then
        echo "INFO ops — installing wasm32-unknown-unknown (rust-toolchain.toml declares it)"
        rustup target add wasm32-unknown-unknown
    fi
    cargo test -p codegraph --test worker_wasm_compile_tests -- --ignored --nocapture
    cargo test -p codegraph --test case_core_wasm_compile_tests -- --ignored --nocapture
    cargo test -p codegraph --test case_workflows_tests -- --ignored --nocapture generated_cases_core_compiles_and_runs
    cargo test -p codegraph --test case_workflows_tests -- --ignored --nocapture generated_compiled_cases_core_compiles

ops-case-workflows-live:
    #!/usr/bin/env bash
    set -euo pipefail
    # The Workflows live gate (#933): node + wasm-bindgen-cli + Postgres; it
    # skips loudly locally when one is missing (and fails closed under CI).
    cargo test -p codegraph --test case_workflows_tests -- --ignored --nocapture case_workflows_live_gate
    # The compiled runtime's oracle (#971): every C8 witness on cmmn-rs AND
    # on the compiled Workflow (node + wasm-bindgen-cli).
    cargo test -p codegraph --test case_workflows_tests -- --ignored --nocapture compiled_scenario_specs_conform_to_the_cmmn_oracle

ops-service-ops-compile:
    #!/usr/bin/env bash
    set -euo pipefail
    # The three service_ops_compile_gate tests are DISK-BACKED by
    # construction (issue #734): each scratch tree carries a full cargo
    # target, and it lands under CARGO_TARGET_TMPDIR (<workspace>/target/tmp),
    # falling back to <workspace>/target/gate-tmp — never std::env::temp_dir().
    # `TMPDIR=/var/tmp` is therefore obsolete for THIS gate; the other compile
    # pins that still build generated apps out of the temp dir
    # (mox_plane/media/workers_gateway/wrapper/planless/grpc compile tests,
    # ignored ops_generator_tests) still need it.
    cargo test -p codegraph --test service_ops_compile_gate -- --ignored --nocapture

ops-service-ops-hurl:
    #!/usr/bin/env bash
    set -euo pipefail
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping service_ops_hurl_gate"
        exit 0
    fi
    if ! command -v hurl >/dev/null 2>&1; then
        echo "WARN ops — hurl not installed; skipping service_ops_hurl_gate (CI installs the 8.1.0 .deb)"
        exit 0
    fi
    cargo test -p codegraph --test service_ops_hurl_gate -- --ignored --nocapture

ops-separation-of-duties:
    #!/usr/bin/env bash
    set -euo pipefail
    # Separation of duties per record (issue #968): the emitted contracts with
    # API keys, and two signed-in users, with and without statement functions.
    # Same prerequisites as ops-service-ops-hurl.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping separation_of_duties_tests"
        exit 0
    fi
    if ! command -v hurl >/dev/null 2>&1; then
        echo "WARN ops — hurl not installed; skipping separation_of_duties_tests (CI installs the 8.1.0 .deb)"
        exit 0
    fi
    cargo test -p codegraph --test separation_of_duties_tests -- --ignored --nocapture

ops-producer-monolith:
    #!/usr/bin/env bash
    set -euo pipefail
    # The events-producer publishing plane's monolith (SeaORM) leg (issue
    # #820 slice b): the approve action over real HTTP against the booted
    # app — the same three proofs as the workers leg, driven through hurl.
    # Same prerequisites as ops-service-ops-hurl (it skips without hurl).
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping events_producer_live_gate"
        exit 0
    fi
    if ! command -v hurl >/dev/null 2>&1; then
        echo "WARN ops — hurl not installed; skipping events_producer_live_gate (CI installs the 8.1.0 .deb)"
        exit 0
    fi
    cargo test -p codegraph --test events_producer_live_gate -- --ignored --nocapture

ops-invariants-live:
    #!/usr/bin/env bash
    set -euo pipefail
    # Design-invariant enforcement over real HTTP (issue #666 slices
    # 4d+4e): violating create 409 + compensation, violating update/transition
    # 409 pre-write, member-invariant denial of the root save — with psql
    # proofs. Same prerequisites as ops-service-ops-hurl.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping ddd_invariants_live_gate"
        exit 0
    fi
    if ! command -v hurl >/dev/null 2>&1; then
        echo "WARN ops — hurl not installed; skipping ddd_invariants_live_gate (CI installs the 8.1.0 .deb)"
        exit 0
    fi
    cargo test -p codegraph --test ddd_invariants_live_gate -- --ignored --nocapture

ops-boot-migration:
    #!/usr/bin/env bash
    set -euo pipefail
    # One migration tracking table (issue #756): the ops band records
    # platform._migrations and a generated CLI-less app boots over it without
    # re-applying (plus the fresh/seaql/raw-adoption/drift legs). Same
    # prerequisites as the other DB gates.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping boot_migration_tests"
        exit 0
    fi
    cargo test -p codegraph --test boot_migration_tests -- --ignored --nocapture

ops-webhook-pgmq:
    #!/usr/bin/env bash
    set -euo pipefail
    # The workers dispatcher's pgmq statements under tokio-postgres' untyped
    # binding, against the shared stand-in that mirrors pgmq's delete
    # overloads (issue #825). Postgres only: the gate provisions its own
    # per-run database.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping webhook_dispatch_pgmq_tests"
        exit 0
    fi
    cargo test -p codegraph --test webhook_dispatch_pgmq_tests -- --ignored --nocapture

ops-webhook-tenancy:
    #!/usr/bin/env bash
    set -euo pipefail
    # Webhook tenancy (issue #1076): the generated migration set on the
    # Supabase image; the subscription lookup and the management API's
    # delete path stay inside the caller's organization.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping webhook_tenancy_tests"
        exit 0
    fi
    cargo test -p codegraph --test webhook_tenancy_tests -- --ignored --nocapture

ops-webhook-delivery:
    #!/usr/bin/env bash
    set -euo pipefail
    # The dispatchers' own statements on Postgres: one POST per event under a
    # Hyperdrive query cache (issue #1082), the tries of an endpoint that stays
    # down, and the clean-up of old deliveries (issue #1145).
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping webhook_hyperdrive_cache_tests"
        exit 0
    fi
    cargo test -p codegraph --test webhook_hyperdrive_cache_tests -- --ignored --nocapture

ops-auth-cache:
    #!/usr/bin/env bash
    set -euo pipefail
    # Auth checks under a Hyperdrive query cache (issue #1106): the emitted
    # auth statements through a caching stand-in, then uncached.
    DB_URL="${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/postgres}"
    if ! command -v psql >/dev/null 2>&1 || ! psql "$DB_URL" -c 'select 1' >/dev/null 2>&1; then
        echo "WARN ops — Postgres unreachable ($DB_URL); skipping auth_hyperdrive_cache_tests"
        exit 0
    fi
    cargo test -p codegraph --test auth_hyperdrive_cache_tests -- --ignored --nocapture
