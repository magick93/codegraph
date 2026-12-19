//! A counting proxy between a generated app and Postgres (issue #1091,
//! Phase 0).
//!
//! On Workers + Hyperdrive every statement costs a pool→origin round trip,
//! so request latency follows the number of statements and the number of
//! times the client waits for Postgres. This proxy forwards the wire
//! protocol byte for byte and, on the side, parses both directions to count:
//!
//! * **statements**: one per simple `Query` (`Q`) message and one per
//!   extended-protocol `Execute` (`E`);
//! * **flights** (round trips): a flight starts when the client sends a
//!   message while no flight is open; it stays open until every sync point
//!   sent in it (`Q` or `Sync`) has been answered with `ReadyForQuery`
//!   (`Z`). Messages the client sends before then are pipelined into it. A named
//!   prepare (`Parse`/`Describe`/`Sync`, then `Bind`/`Execute`/`Sync`) is two
//!   flights for one statement, which is what it costs on the wire.
//!
//! Each counted statement is recorded with its SQL text, connection and
//! flight, so a report can say what ran. TLS is not parsed: point the app at
//! the proxy with `sslmode=disable` (the default for a `postgres://` URL to
//! a local cluster).
//!
//! The parser (`ConnParser`) is pure and is pinned by the node-free KATs in
//! `statement_count_runtime_tests.rs`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// What kind of message produced a counted statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    /// A simple-protocol `Query` (possibly several `;`-separated statements).
    Simple,
    /// An extended-protocol `Execute`.
    Extended,
}

/// One counted statement.
#[derive(Debug, Clone)]
pub struct WireStatement {
    pub connection: u64,
    /// Global flight id (unique across connections).
    pub flight: u64,
    pub kind: StatementKind,
    pub sql: String,
}

/// Events the parser reports to the shared log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedEvent {
    /// The client started a new flight (it had nothing outstanding).
    FlightStart,
    Statement {
        kind: StatementKind,
        sql: String,
    },
}

const SSL_REQUEST: u32 = 80_877_103;
const GSSENC_REQUEST: u32 = 80_877_104;
const CANCEL_REQUEST: u32 = 80_877_102;

/// Per-connection wire state, fed client and server bytes separately.
#[derive(Debug, Default)]
pub struct ConnParser {
    client_buf: Vec<u8>,
    server_buf: Vec<u8>,
    /// The client has sent its `StartupMessage`; later client messages are typed.
    started: bool,
    /// The server's next byte is the one-byte answer to an SSL/GSS request.
    server_expects_ssl_byte: bool,
    /// The server accepted TLS: the rest of the connection is opaque.
    pub encrypted: bool,
    /// Sync points (`Q`, `Sync`) sent and not yet answered with `Z`.
    outstanding: usize,
    /// The startup's own `ReadyForQuery` has arrived.
    ready: bool,
    /// A flight is open: the client has sent traffic that has not been
    /// fully answered yet.
    flight_open: bool,
    /// Prepared statement name → SQL.
    statements: HashMap<String, String>,
    /// Portal name → statement name.
    portals: HashMap<String, String>,
}

impl ConnParser {
    /// Feed bytes the client sent; returns the events they produced.
    pub fn feed_client(&mut self, bytes: &[u8]) -> Vec<ParsedEvent> {
        if self.encrypted {
            return Vec::new();
        }
        self.client_buf.extend_from_slice(bytes);
        let mut events = Vec::new();
        loop {
            if !self.started {
                // Untyped startup-phase message: length (incl. itself) + body.
                let Some(len) = read_len(&self.client_buf, 0) else {
                    break;
                };
                if self.client_buf.len() < len {
                    break;
                }
                let code = read_u32(&self.client_buf, 4).unwrap_or(0);
                match code {
                    SSL_REQUEST | GSSENC_REQUEST => self.server_expects_ssl_byte = true,
                    CANCEL_REQUEST => {}
                    _ => self.started = true,
                }
                self.client_buf.drain(..len);
                continue;
            }
            let Some(len) = read_len(&self.client_buf, 1) else {
                break;
            };
            let total = 1 + len;
            if self.client_buf.len() < total {
                break;
            }
            let tag = self.client_buf[0];
            let body: Vec<u8> = self.client_buf[5..total].to_vec();
            self.client_buf.drain(..total);
            self.on_client_message(tag, &body, &mut events);
        }
        events
    }

    fn on_client_message(&mut self, tag: u8, body: &[u8], events: &mut Vec<ParsedEvent>) {
        // Authentication responses (`p`) and Terminate (`X`) are not traffic.
        if !self.ready || matches!(tag, b'p' | b'X') {
            return;
        }
        if !self.flight_open && starts_flight(tag) {
            self.flight_open = true;
            events.push(ParsedEvent::FlightStart);
        }
        match tag {
            b'Q' => {
                let sql = cstr(body, 0).0;
                events.push(ParsedEvent::Statement {
                    kind: StatementKind::Simple,
                    sql,
                });
                self.outstanding += 1;
            }
            b'P' => {
                let (name, next) = cstr(body, 0);
                let (sql, _) = cstr(body, next);
                self.statements.insert(name, sql);
            }
            b'B' => {
                let (portal, next) = cstr(body, 0);
                let (statement, _) = cstr(body, next);
                self.portals.insert(portal, statement);
            }
            b'E' => {
                let (portal, _) = cstr(body, 0);
                let sql = self
                    .portals
                    .get(&portal)
                    .and_then(|s| self.statements.get(s))
                    .cloned()
                    .unwrap_or_default();
                events.push(ParsedEvent::Statement {
                    kind: StatementKind::Extended,
                    sql,
                });
            }
            b'S' => self.outstanding += 1,
            b'C' => {
                // Close: `S` statement / `P` portal + name.
                if let Some(&which) = body.first() {
                    let (name, _) = cstr(body, 1);
                    if which == b'S' {
                        self.statements.remove(&name);
                    } else {
                        self.portals.remove(&name);
                    }
                }
            }
            _ => {}
        }
    }

    /// Feed bytes the server sent.
    pub fn feed_server(&mut self, bytes: &[u8]) {
        if self.encrypted {
            return;
        }
        self.server_buf.extend_from_slice(bytes);
        loop {
            if self.server_expects_ssl_byte {
                let Some(&answer) = self.server_buf.first() else {
                    break;
                };
                self.server_buf.drain(..1);
                self.server_expects_ssl_byte = false;
                if answer == b'S' || answer == b'G' {
                    self.encrypted = true;
                    self.server_buf.clear();
                    return;
                }
                continue;
            }
            let Some(len) = read_len(&self.server_buf, 1) else {
                break;
            };
            let total = 1 + len;
            if self.server_buf.len() < total {
                break;
            }
            let tag = self.server_buf[0];
            self.server_buf.drain(..total);
            if tag == b'Z' {
                if self.ready {
                    self.outstanding = self.outstanding.saturating_sub(1);
                    if self.outstanding == 0 {
                        self.flight_open = false;
                    }
                } else {
                    self.ready = true;
                }
            }
        }
    }
}

/// Whether a client message is real traffic that can open a flight.
fn starts_flight(tag: u8) -> bool {
    matches!(
        tag,
        b'Q' | b'P' | b'B' | b'E' | b'D' | b'S' | b'C' | b'H' | b'F'
    )
}

fn read_u32(buf: &[u8], at: usize) -> Option<u32> {
    let bytes = buf.get(at..at + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// The frame length at `at` (it counts itself), as a usize.
fn read_len(buf: &[u8], at: usize) -> Option<usize> {
    read_u32(buf, at).map(|n| n as usize)
}

/// A NUL-terminated string from `at`; returns it and the index after the NUL.
fn cstr(body: &[u8], at: usize) -> (String, usize) {
    let rest = body.get(at..).unwrap_or_default();
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    (
        String::from_utf8_lossy(&rest[..end]).into_owned(),
        at + end + 1,
    )
}

/// Counts recorded between two marks.
#[derive(Debug, Clone, Default)]
pub struct WireReport {
    pub statements: Vec<WireStatement>,
    pub flights: u64,
    /// `(connection, flight)` per flight in the window, in order. Empty for
    /// a hand-built report: [`Self::without`] then keeps the plain count.
    pub flight_log: Vec<(u64, u64)>,
}

impl WireReport {
    pub fn statement_count(&self) -> usize {
        self.statements.len()
    }

    /// The report without statements `ignore` matches (and the flights that
    /// carried only those).
    pub fn without(&self, ignore: impl Fn(&str) -> bool) -> WireReport {
        let mut kept_flights = std::collections::BTreeSet::new();
        let mut dropped_flights = std::collections::BTreeSet::new();
        let statements: Vec<WireStatement> = self
            .statements
            .iter()
            .filter(|s| {
                let keep = !ignore(&s.sql);
                if keep {
                    kept_flights.insert(s.flight);
                } else {
                    dropped_flights.insert(s.flight);
                }
                keep
            })
            .cloned()
            .collect();
        let only_dropped: std::collections::BTreeSet<u64> =
            dropped_flights.difference(&kept_flights).copied().collect();
        // A flight counts when its connection carried a kept statement: a
        // background connection (the webhook dispatcher's pool opening and
        // polling) talks in the window without running anything the
        // request caused.
        if self.flight_log.is_empty() {
            return WireReport {
                statements,
                flights: self.flights.saturating_sub(only_dropped.len() as u64),
                flight_log: Vec::new(),
            };
        }
        // A statement-less flight (a named prepare's Parse/Describe/Sync)
        // belongs to the next statement on its connection: it goes with a
        // dropped statement, and with nothing (a background prepare whose
        // execute falls outside the window) it does not count.
        let with_statement: std::collections::BTreeSet<u64> =
            self.statements.iter().map(|s| s.flight).collect();
        let mut dropped = only_dropped;
        let mut conns: Vec<u64> = self.flight_log.iter().map(|(conn, _)| *conn).collect();
        conns.sort_unstable();
        conns.dedup();
        for conn in conns {
            let mut pending: Vec<u64> = Vec::new();
            for (_, flight) in self.flight_log.iter().filter(|(c, _)| *c == conn) {
                if with_statement.contains(flight) {
                    if dropped.contains(flight) {
                        dropped.extend(pending.drain(..));
                    } else {
                        pending.clear();
                    }
                } else {
                    pending.push(*flight);
                }
            }
            dropped.extend(pending);
        }
        // A flight also counts only when its connection ran a kept
        // statement (a background pool opening and polling).
        let request_conns: std::collections::BTreeSet<u64> =
            statements.iter().map(|s| s.connection).collect();
        let flight_log: Vec<(u64, u64)> = self
            .flight_log
            .iter()
            .filter(|(conn, flight)| request_conns.contains(conn) && !dropped.contains(flight))
            .copied()
            .collect();
        WireReport {
            statements,
            flights: flight_log.len() as u64,
            flight_log,
        }
    }

    /// One line per statement: `flight N  [Q|E]  sql`.
    pub fn render(&self) -> String {
        self.statements
            .iter()
            .map(|s| {
                let kind = match s.kind {
                    StatementKind::Simple => "Q",
                    StatementKind::Extended => "E",
                };
                let sql: String = s.sql.split_whitespace().collect::<Vec<_>>().join(" ");
                let sql: String = sql.chars().take(140).collect();
                format!(
                    "  conn {} flight {:>3}  [{kind}]  {sql}",
                    s.connection, s.flight
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Default)]
struct Log {
    statements: Vec<WireStatement>,
    flights: u64,
    flight_log: Vec<(u64, u64)>,
    encrypted_connections: u64,
}

/// A position in the log; take one before a request and report after it.
#[derive(Debug, Clone, Copy)]
pub struct Mark {
    statements: usize,
    flights: u64,
    flight_log: usize,
}

/// The running proxy. Dropping it stops accepting new connections.
pub struct StatementCounter {
    pub addr: SocketAddr,
    log: Arc<Mutex<Log>>,
    accept: tokio::task::JoinHandle<()>,
}

impl Drop for StatementCounter {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

static FLIGHT_IDS: AtomicU64 = AtomicU64::new(0);

impl StatementCounter {
    /// Listen on an ephemeral local port and forward to `upstream`.
    pub async fn start(upstream: SocketAddr) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let log = Arc::new(Mutex::new(Log::default()));
        let accept_log = Arc::clone(&log);
        let accept = tokio::spawn(async move {
            let connections = AtomicU64::new(0);
            while let Ok((client, _)) = listener.accept().await {
                let id = connections.fetch_add(1, Ordering::Relaxed);
                let log = Arc::clone(&accept_log);
                tokio::spawn(async move {
                    if let Ok(server) = TcpStream::connect(upstream).await {
                        relay(id, client, server, log).await;
                    }
                });
            }
        });
        Ok(Self { addr, log, accept })
    }

    /// `url` rewritten to reach Postgres through this proxy, with TLS off
    /// (an encrypted connection cannot be counted).
    pub fn proxied_url(&self, url: &str) -> String {
        let url = rewrite_host_port(url, &self.addr);
        if url.contains("sslmode=") {
            url
        } else if url.contains('?') {
            format!("{url}&sslmode=disable")
        } else {
            format!("{url}?sslmode=disable")
        }
    }

    /// Connections whose traffic could not be counted because the server
    /// accepted TLS. A measurement with any is not a measurement.
    pub fn encrypted_connections(&self) -> u64 {
        self.log.lock().expect("counter log").encrypted_connections
    }

    pub fn mark(&self) -> Mark {
        let log = self.log.lock().expect("counter log");
        Mark {
            statements: log.statements.len(),
            flights: log.flights,
            flight_log: log.flight_log.len(),
        }
    }

    /// Everything recorded since `mark`.
    pub fn since(&self, mark: Mark) -> WireReport {
        let log = self.log.lock().expect("counter log");
        WireReport {
            statements: log.statements[mark.statements..].to_vec(),
            flights: log.flights - mark.flights,
            flight_log: log.flight_log[mark.flight_log..].to_vec(),
        }
    }
}

/// Replace the `host:port` of a `postgres://user:pass@host:port/db?...` URL.
pub fn rewrite_host_port(url: &str, addr: &SocketAddr) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let after = &url[scheme_end + 3..];
    let authority_end = after.find(['/', '?']).unwrap_or(after.len());
    let authority = &after[..authority_end];
    let host_start = authority.rfind('@').map_or(0, |i| i + 1);
    format!(
        "{}{}{}{}",
        &url[..scheme_end + 3],
        &authority[..host_start],
        addr,
        &after[authority_end..]
    )
}

async fn relay(id: u64, client: TcpStream, server: TcpStream, log: Arc<Mutex<Log>>) {
    let parser = Arc::new(Mutex::new(ConnParser::default()));
    let flight = Arc::new(AtomicU64::new(0));
    let (mut client_read, mut client_write) = client.into_split();
    let (mut server_read, mut server_write) = server.into_split();

    let up_parser = Arc::clone(&parser);
    let up_log = Arc::clone(&log);
    let up_flight = Arc::clone(&flight);
    let upstream = async move {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let n = match client_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            // Parse BEFORE forwarding, so the server's reply can never be
            // seen first (the SSL-byte and outstanding bookkeeping rely on it).
            let events = up_parser.lock().expect("parser").feed_client(&buf[..n]);
            if !events.is_empty() {
                let mut log = up_log.lock().expect("counter log");
                for event in events {
                    match event {
                        ParsedEvent::FlightStart => {
                            log.flights += 1;
                            let flight_id = FLIGHT_IDS.fetch_add(1, Ordering::Relaxed) + 1;
                            up_flight.store(flight_id, Ordering::Relaxed);
                            log.flight_log.push((id, flight_id));
                        }
                        ParsedEvent::Statement { kind, sql } => {
                            log.statements.push(WireStatement {
                                connection: id,
                                flight: up_flight.load(Ordering::Relaxed),
                                kind,
                                sql,
                            })
                        }
                    }
                }
            }
            if server_write.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = server_write.shutdown().await;
    };
    let down_parser = Arc::clone(&parser);
    let down_log = Arc::clone(&log);
    let downstream = async move {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let n = match server_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            {
                let mut parser = down_parser.lock().expect("parser");
                let was = parser.encrypted;
                parser.feed_server(&buf[..n]);
                if parser.encrypted && !was {
                    down_log.lock().expect("counter log").encrypted_connections += 1;
                }
            }
            if client_write.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = client_write.shutdown().await;
    };
    tokio::join!(upstream, downstream);
}
