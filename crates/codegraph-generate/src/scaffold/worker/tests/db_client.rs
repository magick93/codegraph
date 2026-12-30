/// Issue #958: Hyperdrive drops the client connection on a frontend
/// statement `Close`, which tokio-postgres sends whenever a prepared
/// statement drops. The wasm32 client must connect through the filtering
/// `HyperdriveStream`, never the bare socket + `PassthroughTls`. The
/// filter itself runs against a fake server in
/// `crates/codegraph/tests/hyperdrive_wire_tests.rs`.
#[test]
fn hyperdrive_client_filters_statement_close() {
    let db_client = include_str!("../../../../templates/scaffold/db_client.tera");
    let stream = include_str!("../../../../templates/scaffold/db_client/hyperdrive_stream.tera");
    let wire = include_str!("../../../../templates/scaffold/db_client/pg_wire.tera");
    assert!(db_client.contains(r#"{% include "scaffold/db_client/hyperdrive_stream.tera" %}"#));
    assert!(
        db_client
            .contains(".connect_raw(HyperdriveStream::new(socket, trace.clone()), HyperdriveTls)"),
        "the Hyperdrive client must connect through HyperdriveStream"
    );
    assert!(
        !db_client.contains(".connect_raw(socket,"),
        "a bare-socket connect_raw lets statement Close reach Hyperdrive"
    );
    assert!(stream.contains(r#"{% include "scaffold/db_client/pg_wire.tera" %}"#));
    assert!(
        stream.contains(
            "pub type HyperdriveStream = pg_wire::PgWireStream<worker::Socket, WireTrace>;"
        )
    );
    assert!(wire.contains("const MSG_CLOSE: u8 = b'C';"));
    assert!(wire.contains("const CLOSE_STATEMENT: u8 = b'S';"));
    assert!(wire.contains("f.dropping = h[0] == MSG_CLOSE && h[5] == CLOSE_STATEMENT;"));
    // The upgraded stream keeps filtering, and keeps the connection's trace.
    assert!(stream.contains("let (socket, trace) = stream.into_parts();"));
    assert!(stream.contains("HyperdriveStream::new(socket.start_tls(), trace)"));
}

/// Issue #960: tokio-postgres names no message in `unexpected message
/// from server`, so the Hyperdrive connection keeps a ring buffer of the
/// message tags it wrote, read and inserted, and every client call and
/// the connection task dump it on their first non-`DbError` failure.
#[test]
fn hyperdrive_client_dumps_wire_trace_on_client_errors() {
    let db_client = include_str!("../../../../templates/scaffold/db_client.tera");
    let wire = include_str!("../../../../templates/scaffold/db_client/pg_wire.tera");
    let trace = include_str!("../../../../templates/scaffold/db_client/wire_trace.tera");
    let generic = include_str!("../../../../templates/scaffold/db_client/generic_client.tera");
    assert!(db_client.contains(r#"{% include "scaffold/db_client/wire_trace.tera" %}"#));
    assert!(db_client.contains(r#"{% include "scaffold/db_client/generic_client.tera" %}"#));
    assert!(db_client.contains("Direct(tokio_postgres::Client, WireTrace),"));
    assert!(db_client.contains("Direct(tokio_postgres::Transaction<'a>, WireTrace),"));
    assert!(db_client.contains(r#"connection_trace.report("connection", None, &e);"#));
    assert!(db_client.contains(r#"trace.report("connect", None, &e);"#));
    // Both directions are traced, plus the inserted ParseCompletes.
    assert!(wire.contains("self.observer.record(dir, h[0], len, detail);"));
    assert!(wire.contains("self.observer.record(WireDir::Received, h[0], len, detail);"));
    assert!(wire.contains("self.observer.record(WireDir::Synthesized, MSG_PARSE_COMPLETE, 4, 0);"));
    assert!(trace.contains("impl WireObserver for WireTrace {"));
    assert!(trace.contains("WireDir::Synthesized => '+',"));
    // Only non-server errors dump, once per connection, to the console.
    assert!(trace.contains("if err.as_db_error().is_some() {"));
    assert!(trace.contains("std::mem::replace(&mut state.dumped, true)"));
    assert!(trace.contains("worker::console_error!("));
    // Every wasm32 GenericClient arm goes through the trace: one per
    // method of cornucopia 1.1's trait, in the one `generic_client!` body
    // both client enums expand.
    let direct_arms = generic.matches("Self::Direct(").count();
    let checked_arms = generic.matches("trace.check(").count();
    assert_eq!(direct_arms, 10);
    assert_eq!(
        checked_arms, direct_arms,
        "a wasm32 GenericClient arm skips the wire trace"
    );
}

/// Issue #964: Hyperdrive can leave out `ParseComplete`, which breaks
/// the named prepare behind plain `query`/`execute`. cornucopia's string
/// SQL goes through the unnamed typed protocol, with the parameter types
/// the `cornucopia-queries` build script records in `param_types`; the
/// stream inserts the missing message for the named prepares that remain.
#[test]
fn hyperdrive_client_uses_the_typed_protocol() {
    let db_client = include_str!("../../../../templates/scaffold/db_client.tera");
    let generic = include_str!("../../../../templates/scaffold/db_client/generic_client.tera");
    let typed = include_str!("../../../../templates/scaffold/db_client/typed.tera");
    let wire = include_str!("../../../../templates/scaffold/db_client/pg_wire.tera");
    assert!(db_client.contains("mod typed {\n{% include \"scaffold/db_client/typed.tera\" %}\n}"));
    assert!(db_client.contains(
        "const PARAM_TYPES: typed::ParamTypes = cornucopia_queries::param_types::param_types;"
    ));
    // The untyped calls (query / query_one / query_opt / execute /
    // query_raw) plan against the table on both targets.
    assert_eq!(generic.matches("match typed::plan(").count(), 10);
    for (native, wasm) in [
        (
            "GenericClient::execute_typed(client, sql, &params)",
            "client.execute_typed(sql, &params)",
        ),
        (
            "GenericClient::query_typed_one(client, sql, &params)",
            "client.query_typed_one(sql, &params)",
        ),
        (
            "GenericClient::query_typed_opt(client, sql, &params)",
            "client.query_typed_opt(sql, &params)",
        ),
        (
            "client.query_typed(sql, &params)",
            "client.query_typed(sql, &params)",
        ),
        (
            "GenericClient::query_typed_raw(client, sql, &params)",
            "client.query_typed_raw(sql, params)",
        ),
    ] {
        assert!(generic.contains(native), "{native}");
        assert!(generic.contains(wasm), "{wasm}");
    }
    // cornucopia's own typed calls forward to tokio-postgres's typed
    // protocol on wasm32 too.
    for typed_call in [
        "client.execute_typed(statement, typed_params)",
        "client.query_typed_one(statement, typed_params)",
        "client.query_typed_opt(statement, typed_params)",
        "client.query_typed_raw(statement, typed_params.iter().cloned())",
    ] {
        assert!(generic.contains(typed_call), "{typed_call}");
    }
    assert!(generic.contains("generic_client!(DbClient);"));
    assert!(generic.contains("generic_client!(DbTx<'_>, Unit);"));
    // Every fallback is counted in the wire trace.
    assert_eq!(generic.matches("trace.fallback(").count(), 5);
    assert!(typed.contains("pub fn sql_of<T: ?Sized + ToStatement>"));
    // The included templates must stay free of template syntax: the
    // codegraph tests `include!` them verbatim.
    for (name, src) in [("typed.tera", typed), ("pg_wire.tera", wire)] {
        for tag in ["{{", "{%", "{#"] {
            assert!(!src.contains(tag), "{name} contains template syntax {tag}");
        }
    }
    // The read-side repair.
    assert!(wire.contains("self.ready.extend(PARSE_COMPLETE);"));
    assert!(wire.contains("} else if tag == MSG_ERROR {\n                    *owed = 0;"));
}

/// Issue #964: the generated worker's own SQL goes through `TypedClient`
/// with explicit parameter types, never through cornucopia's untyped
/// `GenericClient` methods (whose `param_types` table does not cover
/// hand-written SQL). Scans every template whose Rust is compiled into
/// a Workers crate and talks to Postgres.
#[test]
fn worker_templates_send_hand_written_sql_typed() {
    const METHODS: [&str; 5] = ["query", "query_one", "query_opt", "execute", "query_raw"];
    // Templates that only talk cornucopia: no untyped call at all.
    let cornucopia_only = [
        (
            "scaffold/worker_middleware.tera",
            include_str!("../../../../templates/scaffold/worker_middleware.tera"),
        ),
        (
            "scaffold/worker_workflow_client.tera",
            include_str!("../../../../templates/scaffold/worker_workflow_client.tera"),
        ),
        (
            "webhook/api_endpoints_cornucopia.tera",
            include_str!("../../../../templates/webhook/api_endpoints_cornucopia.tera"),
        ),
        (
            "webhook/api_endpoints_cornucopia/support.tera",
            include_str!("../../../../templates/webhook/api_endpoints_cornucopia/support.tera"),
        ),
        (
            "webhook/dispatch_worker.tera",
            include_str!("../../../../templates/webhook/dispatch_worker.tera"),
        ),
        (
            "integration/catalog_handler_cornucopia.tera",
            include_str!("../../../../templates/integration/catalog_handler_cornucopia.tera"),
        ),
    ];
    // Templates with a SeaORM branch too: no string-SQL untyped call.
    let mixed = [
        (
            "scaffold/worker.tera",
            include_str!("../../../../templates/scaffold/worker.tera"),
        ),
        (
            "scaffold/hook_adapters.tera",
            include_str!("../../../../templates/scaffold/hook_adapters.tera"),
        ),
        (
            "ddd/_session_context.tera",
            include_str!("../../../../templates/ddd/_session_context.tera"),
        ),
        (
            "events/emit.tera",
            include_str!("../../../../templates/events/emit.tera"),
        ),
        (
            "events/consumers.tera",
            include_str!("../../../../templates/events/consumers.tera"),
        ),
        (
            "integration/dispatcher.tera",
            include_str!("../../../../templates/integration/dispatcher.tera"),
        ),
    ];
    let mut violations = Vec::new();
    for (name, src) in cornucopia_only.iter().chain(mixed.iter()) {
        if src.contains("GenericClient::") {
            violations.push(format!("{name}: calls cornucopia's GenericClient directly"));
        }
        for method in METHODS {
            let call = format!(".{method}(");
            for (at, _) in src.match_indices(&call) {
                let args = src[at + call.len()..].trim_start();
                let only_cornucopia = cornucopia_only.iter().any(|(n, _)| n == name);
                if only_cornucopia || args.starts_with('"') {
                    let line = src[..at].lines().count();
                    violations.push(format!("{name}:{line}: untyped `{call}`"));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "hand-written SQL must go through TypedClient (issue #964):\n{}",
        violations.join("\n")
    );
}
