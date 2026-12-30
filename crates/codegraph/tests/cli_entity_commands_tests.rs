//! The generated CLI's entity commands (issues #1147–#1150, #1153–#1155),
//! over a real ingested model: flags from the request fields, columns from
//! the `.ifml`, menus without empty groups, nested routes, lists that read
//! every page.
//!
//! ```text
//! cargo test -p codegraph --test cli_entity_commands_tests
//! cargo test -p codegraph --test cli_entity_commands_tests -- --ignored --nocapture
//! ```
//!
//! The ignored leg builds the CLI, runs its own unit tests, and drives it
//! against a stub API that checks every request.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use codegraph::driver::{ExecutionArgs, GenerationArgs, RunArgs, SourceArgs, run};
use serde_json::{Value, json};

const SUPPORT_MOX: &str = r#"
package support

enum TicketState {
    Open = 0
    InProgress = 1
    Resolved = 2
}

/// A question or problem a customer sent in to the
/// desk. Written by the inbound mail importer, never by hand.
class Ticket {
    /// What the customer wrote in the subject line
    String title
    /// Hide the ticket from the customer
    boolean internal
    /// Refund agreed so far, in cents
    int refundCents
    /// The customer's phone number, digits only
    String[0..1] phone
    String[0..1] url
    TicketState state
    contains Attachment[] attachments
}

/// A file the customer sent with a ticket.
class Attachment {
    readonly String fileName
    readonly int sizeBytes
}

/// What an agent wrote on a ticket.
class TicketNote {
    refers Ticket[1..1] ticket
    String text
}

class Address {
    String street
}
"#;

const BILLING_MOX: &str = r#"
package billing

class Invoice {
    String number
}
"#;

const SUPPORT_DDD: &str = r#"
import "support.mox";

application Support {
    module support {
        entity Ticket repository TicketRepository { findById; findAll; save; delete; }
        value Attachment
        entity TicketNote repository TicketNoteRepository { findById; findAll; save; delete; }
        entity Address repository AddressRepository { findAll; }
        search TicketSearch {
            entity Ticket
            text { title }
            filters { state }
            sort { title }
            pagination { limit 20 max 40 }
        }
    }
}
"#;

const SUPPORT_IFML: &str = r#"
view "Tickets" {
    label "Tickets";

    component "tickets" {
        type: list;
        data: Ticket;
        fields: [title, state, refundCents];
    }
}
"#;

const DOMAINS: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.support]
label = "Support"
schema_dir = "support"
postgres_schema = "support"

[domains.support.entity_config.TicketNote]
role = "child"
parent = "Ticket"
parent_ref = "ticket_id"

[domains.billing]
label = "Billing"
schema_dir = "billing"
postgres_schema = "billing"
"#;

/// The workspace's default profile with `extra` lines in its `[cli]` section.
fn profiles(extra: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../profiles.toml");
    let text = fs::read_to_string(path).unwrap();
    let section = "[profiles.default.cli]\n";
    assert!(text.contains(section));
    text.replace(section, &format!("{section}{extra}\n"))
}

async fn generate_in(root: &Path, extra: &str) -> codegraph::error::Result<PathBuf> {
    let write = |name: &str, content: &str| -> PathBuf {
        let path = root.join(name);
        fs::write(&path, content).unwrap();
        path
    };
    let config = write("domains.toml", DOMAINS);
    let mox = [
        write("support.mox", SUPPORT_MOX),
        write("billing.mox", BILLING_MOX),
    ];
    let ddd = [write("support.ddd", SUPPORT_DDD)];
    let ifml = [write("support.ifml", SUPPORT_IFML)];
    let output = root.join("generated");
    run(RunArgs {
        config_path: &config,
        output: &output,
        sources: SourceArgs {
            mox_files: &mox,
            ddd_files: &ddd,
            ifml_files: &ifml,
            ..Default::default()
        },
        generation: GenerationArgs::default(),
        execution: ExecutionArgs {
            profiles_config_path: Some(write("profiles.toml", &profiles(extra))),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await?;
    Ok(output)
}

fn read(output: &Path, rel: &str) -> String {
    fs::read_to_string(output.join("cli/src").join(rel))
        .unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

fn assert_has(text: &str, needles: &[&str]) {
    for needle in needles {
        assert!(text.contains(needle), "missing {needle}:\n{text}");
    }
}

#[tokio::test]
async fn commands_follow_the_model() {
    let root = tempfile::tempdir().unwrap();
    let output = generate_in(root.path(), "").await.expect("generation");
    let ticket = read(&output, "commands/support/ticket.rs");

    // #1147: a typed flag per field, required ones said and enforced.
    assert_has(
        &ticket,
        &[
            "/// What the customer wrote in the subject line (required)\n    #[arg(long = \"title\", value_name = \"TEXT\", required_unless_present_any = [\"from_file\", \"json\"])]",
            "/// Refund agreed so far, in cents (required)\n    #[arg(long = \"refund-cents\", value_name = \"NUMBER\"",
            "/// The customer's phone number, digits only\n    #[arg(long = \"phone\", value_name = \"TEXT\")]",
            "#[arg(long = \"internal\", value_name = \"true|false\"",
            "#[arg(long = \"state\", value_name = \"STATE\", required_unless_present_any",
            // `--url` is the API address.
            "#[arg(long = \"field-url\"",
            "Needed for: attachments",
        ],
    );
    // #1150: the type decides how a value is sent.
    assert_has(
        &ticket,
        &[
            r#"Field { key: "refund_cents", kind: "integer""#,
            r#"Field { key: "internal", kind: "boolean""#,
            r#"Field { key: "phone", kind: "text""#,
            r#"Field { key: "attachments", kind: "json""#,
        ],
    );
    // #1148, #1153: the `.ifml` columns, the `.ddd` sorts and page limit.
    assert_has(
        &ticket,
        &[
            r#"columns: &["title", "state", "refund_cents"]"#,
            "max_page_size: 40",
            r#"value_name = "FIELD", value_parser = ["title"]"#,
            r#"#[arg(long = "state", value_name = "STATE", value_parser = ["#,
        ],
    );

    // A nested record is addressed through its parent, whose id also fills
    // the reference in the body.
    let note = read(&output, "commands/support/ticket_note.rs");
    assert_has(
        &note,
        &[
            r#"#[arg(long = "ticket-id", value_name = "UUID")]"#,
            r#""/api/v1/support/ticket/{}/ticket-note""#,
            r#"Field { key: "ticket_id", kind: "uuid""#,
        ],
    );
    assert!(!note.contains("field_ticket_id"), "{note}");

    // #1154: no group without a command, help in the model's words.
    let menu = read(&output, "commands/support/mod.rs");
    assert_has(
        &menu,
        &[
            "/// A question or problem a customer sent in to the desk\n    Ticket {",
            "/// What an agent wrote on a ticket\n    TicketNote {",
            "/// Manage addresses\n    Address {",
        ],
    );
    assert!(!menu.contains("Attachment"), "{menu}");
    assert!(
        !output
            .join("cli/src/commands/support/attachment.rs")
            .exists()
    );
    for (name, text) in [("ticket_note", &note), ("menu", &menu)] {
        for line in text.lines().filter(|l| l.trim().starts_with("/// ")) {
            assert!(
                !line.contains("ticket_note") && !line.contains("addresss"),
                "{name}: a table name in the help: {line}"
            );
        }
    }
    assert_has(&read(&output, "session.rs"), &["\"http://localhost:3000\""]);
}

#[tokio::test]
async fn the_profile_names_the_domains_and_the_address() {
    let root = tempfile::tempdir().unwrap();
    let output = generate_in(root.path(), "").await.expect("generation");
    assert!(output.join("cli/src/commands/billing/invoice.rs").exists());

    let settings = "domains = [\"support\"]\ndefault_url = \"https://api.example.com\"";
    generate_in(root.path(), settings)
        .await
        .expect("generation");
    let main = read(&output, "main.rs");
    assert!(main.contains("commands::support::"), "{main}");
    assert!(!main.contains("billing"), "{main}");
    assert!(
        !output.join("cli/src/commands/billing").exists(),
        "the commands of a domain left out are swept"
    );
    assert_has(&main, &["else https://api.example.com."]);
    assert_has(
        &read(&output, "session.rs"),
        &["DEFAULT_URL: &str = \"https://api.example.com\""],
    );

    for (settings, message) in [
        ("domains = [\"suport\"]", "suport"),
        ("default_url = \"api.example.com\"", "not an http(s) URL"),
    ] {
        let error = generate_in(root.path(), settings).await.unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
}

// ── The built CLI against a stub API ──

const TICKETS: usize = 91;
const TICKET_ID: &str = "7d7c0c70-8c4c-4a8e-9a4e-000000000001";

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// Records `(request line, body)` and answers as the API does.
fn answer(mut stream: TcpStream, seen: &Seen) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length: ") {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let request = line.trim().trim_end_matches(" HTTP/1.1").to_string();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    seen.lock().unwrap().push((request.clone(), body.clone()));

    let query = |name: &str| -> Option<usize> {
        let (_, query) = request.split_once('?')?;
        query
            .split('&')
            .find_map(|p| p.strip_prefix(&format!("{name}=")))?
            .parse()
            .ok()
    };
    let ticket = |n: usize| {
        json!({
            "id": format!("7d7c0c70-8c4c-4a8e-9a4e-{n:012}"),
            "title": if n == 2 { "Kāore i tae mai te pūhera, kua ngaro pea i te huarahi".to_string() } else { format!("Ticket {n}") },
            "state": "Open",
            "refund_cents": n,
            "attachments": [],
        })
    };
    let reply = if request == "GET /version" {
        json!({ "name": "app-gateway", "version": "0.1.0", "git_commit": null, "upstreams": [] })
    } else if let (Some(page), Some(size)) = (query("page"), query("page_size")) {
        let rows: Vec<Value> = (1..=TICKETS)
            .skip(page * size)
            .take(size)
            .map(ticket)
            .collect();
        json!({ "data": rows, "total": TICKETS, "page": page, "page_size": size, "meta": {} })
    } else {
        json!({ "data": ticket(1), "meta": {} })
    };
    let reply = reply.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

struct Cli {
    binary: PathBuf,
    home: tempfile::TempDir,
    url: String,
    seen: Seen,
}

impl Cli {
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(&self.binary)
            .args(args)
            .env("XDG_CONFIG_HOME", self.home.path())
            .env("HOME", self.home.path())
            .env("APP_NO_KEYRING", "1")
            .env("APP_API_URL", &self.url)
            .env("APP_API_KEY", "sk_test_key")
            .output()
            .expect("run the CLI");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// Run a command that must succeed: its output and its requests.
    fn ok(&self, args: &[&str]) -> (String, Vec<(String, Value)>) {
        self.seen.lock().unwrap().clear();
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "{args:?}: {err}");
        (out, self.seen.lock().unwrap().clone())
    }

    /// Run a command the CLI must refuse before any request.
    fn refused(&self, args: &[&str], naming: &str) {
        self.seen.lock().unwrap().clear();
        let (code, _, err) = self.run(args);
        assert_eq!(code, 2, "{args:?}: {err}");
        assert!(err.contains(naming), "{args:?}: {err}");
        assert!(self.seen.lock().unwrap().is_empty(), "nothing is sent");
    }
}

async fn build() -> Cli {
    let root = tempfile::tempdir().unwrap();
    let output = generate_in(root.path(), "").await.expect("generation");
    let target = std::env::temp_dir().join("codegraph-cli-entity-target");
    for action in ["build", "test"] {
        let out = Command::new("cargo")
            .arg(action)
            .current_dir(output.join("cli"))
            .env("CARGO_TARGET_DIR", &target)
            .env_remove("RUSTFLAGS")
            .output()
            .expect("cargo");
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "cargo {action}:\n{log}");
        assert!(!log.contains("generated "), "cargo {action} warns:\n{log}");
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let for_stub = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            answer(stream, &for_stub);
        }
    });
    Cli {
        binary: target.join("debug/app"),
        home: tempfile::tempdir().unwrap(),
        url,
        seen,
    }
}

#[tokio::test]
#[ignore = "builds the generated CLI (cargo build, network for crates)"]
async fn the_built_cli_reads_and_writes_records() {
    let cli = build().await;
    let ticket = ["support", "ticket"];
    let with = |rest: &[&'static str]| -> Vec<&'static str> { [&ticket[..], rest].concat() };

    creates_with_flags(&cli, &with);
    updates_by_type(&cli, &with);
    lists_every_page(&cli, &with);

    // A record: one line per field, none of the envelope.
    let (out, _) = cli.ok(&with(&["get", TICKET_ID]));
    assert!(out.contains("title") && out.contains("Ticket 1"), "{out}");
    assert!(!out.contains("data") && !out.contains("meta"), "{out}");
    let (out, _) = cli.ok(&[&["--output", "json"][..], &with(&["get", TICKET_ID])].concat());
    let envelope: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(envelope["data"]["title"], "Ticket 1");

    // A nested record.
    let note = ["support", "ticket-note", "create", "--text", "Called back"];
    cli.refused(&note, "--ticket-id");
    let (_, seen) = cli.ok(&[&note[..], &["--ticket-id", TICKET_ID]].concat());
    assert_eq!(
        seen,
        [(
            format!("POST /api/v1/support/ticket/{TICKET_ID}/ticket-note"),
            json!({ "ticket_id": TICKET_ID, "text": "Called back" }),
        )]
    );

    // #1155: only what the gateway knows.
    let (out, _) = cli.ok(&["version"]);
    assert!(out.contains("Server Version: 0.1.0\n"), "{out}");
    assert!(!out.contains('?'), "{out}");
}

type With<'a> = &'a dyn Fn(&[&'static str]) -> Vec<&'static str>;

fn creates_with_flags(cli: &Cli, with: With<'_>) {
    let flags = [
        "create",
        "--title",
        "Late",
        "--internal",
        "false",
        "--refund-cents",
        "-5",
        "--state",
        "Open",
        "--phone",
        "0211234567",
    ];
    let (_, seen) = cli.ok(&with(&flags));
    assert_eq!(
        seen,
        [(
            "POST /api/v1/support/ticket".to_string(),
            json!({
                "title": "Late", "internal": false, "refund_cents": -5, "state": "Open",
                "phone": "0211234567",
            }),
        )]
    );
    cli.refused(&with(&flags[..7]), "--state");
    cli.refused(&with(&["create", "--title", "Late"]), "--refund-cents");
    cli.refused(&with(&["create", "--json", "{"]), "invalid JSON");
    // A flag overwrites the JSON.
    let (_, seen) = cli.ok(&with(&[
        "create",
        "--json",
        r#"{"title":"a","x":1}"#,
        "--title",
        "b",
    ]));
    assert_eq!(seen[0].1, json!({ "title": "b", "x": 1 }));

    let (help, _) = cli.ok(&with(&["create", "--help"]));
    for needle in [
        "What the customer wrote in the subject line (required)",
        "possible values: Open, InProgress, Resolved",
    ] {
        assert!(help.contains(needle), "{help}");
    }
}

fn updates_by_type(cli: &Cli, with: With<'_>) {
    let args = [
        "update",
        TICKET_ID,
        "--set",
        "refundCents=2500",
        "--set",
        "internal=true",
        "--set",
        "phone=0211234567",
        "--set-json",
        "url=null",
    ];
    let (_, seen) = cli.ok(&with(&args));
    assert_eq!(
        seen,
        [(
            format!("PUT /api/v1/support/ticket/{TICKET_ID}"),
            json!({
                "refund_cents": 2500, "internal": true, "phone": "0211234567", "url": null,
            }),
        )]
    );
    for (set, naming) in [
        ("refund_cents=lots", "`refund_cents` takes a whole number"),
        ("state=Lost", "`state` takes one of Open"),
        ("colour=red", "no field `colour`"),
        ("attachments=x", "--set-json"),
    ] {
        cli.refused(&with(&["update", TICKET_ID, "--set", set]), naming);
    }
}

fn lists_every_page(cli: &Cli, with: With<'_>) {
    let (out, _) = cli.ok(&with(&["list"]));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[0].split_whitespace().collect::<Vec<_>>(),
        ["TITLE", "STATE", "REFUND", "CENTS"]
    );
    assert!(lines[1].starts_with("Ticket 1 "), "{out}");
    assert!(
        lines[2].starts_with("Kāore i tae mai te pūhera, kua ngaro pe…"),
        "{out}"
    );
    assert_eq!(lines[21], "1–20 of 91, use --all for the rest");

    // Every record, in pages of the search's maximum.
    let (out, seen) = cli.ok(&[&["--output", "jsonl"][..], &with(&["list", "--all"])].concat());
    assert_eq!(out.lines().count(), TICKETS);
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[2].0, "GET /api/v1/support/ticket?page=2&page_size=40");
    let (out, _) = cli.ok(&[&["--output", "json"][..], &with(&["list", "--all"])].concat());
    let envelope: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(envelope["data"].as_array().unwrap().len(), TICKETS);

    let (out, seen) = cli.ok(&with(&["list", "--limit", "50", "--columns", "id,title"]));
    assert!(out.starts_with("ID "), "{out}");
    assert!(
        out.ends_with("1–50 of 91, use --all for the rest\n"),
        "{out}"
    );
    assert_eq!(seen.len(), 2);

    let sorted = [
        "list", "--sort", "title", "--order", "desc", "--state", "Open",
    ];
    let (_, seen) = cli.ok(&with(&sorted));
    assert_eq!(
        seen[0].0,
        "GET /api/v1/support/ticket?page=0&page_size=20&sort=title&order=desc&filter[state]=Open"
    );
    cli.refused(&with(&["list", "--sort", "phone"]), "title");
    cli.refused(
        &with(&["list", "--columns", "colour"]),
        "no column `colour`",
    );
    cli.refused(&with(&["list", "--all", "--limit", "5"]), "--limit");
}
