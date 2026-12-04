//! A fake Postgres backend that can leave out `ParseComplete` the way
//! Hyperdrive does (issue #964), for `hyperdrive_wire_tests`.
//!
//! It speaks just enough of the v3 protocol for tokio-postgres: startup
//! without authentication, the extended protocol (Parse, Bind, Describe,
//! Execute, Close, Sync), simple `Query`, and the catalog queries
//! tokio-postgres runs to look up an unknown result type. Results come from
//! a fixed table of queries (`plan`), in binary format.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

/// OID of the `mood` enum the fake catalog knows.
pub const MOOD_OID: u32 = 90_001;
pub const INT4: u32 = 23;
pub const TEXT: u32 = 25;
pub const OID: u32 = 26;
const NAME: u32 = 19;
const CHAR: u32 = 18;

/// Which `Parse` messages the server answers without `ParseComplete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Omit {
    /// Behave like Postgres.
    None,
    /// Leave out the first one on the connection (the #961 trace).
    First,
    /// Leave out every one.
    All,
}

/// Server behaviour.
#[derive(Debug, Clone, Copy)]
pub struct Behaviour {
    pub omit: Omit,
    /// Send a NoticeResponse before answering each `Parse`.
    pub notices: bool,
}

impl Behaviour {
    pub fn omit(omit: Omit) -> Self {
        Self {
            omit,
            notices: false,
        }
    }
}

/// What the server saw, for assertions.
#[derive(Debug, Default)]
pub struct Seen {
    /// Every frontend message: type byte, plus the target for `Close`.
    pub messages: Vec<(u8, u8)>,
    /// `ParseComplete` messages left out.
    pub omitted: u32,
}

pub type SeenLog = Arc<Mutex<Seen>>;

/// One canned query.
struct Plan {
    params: Vec<u32>,
    columns: Vec<(&'static str, u32)>,
    rows: Vec<Vec<Option<Vec<u8>>>>,
    tag: String,
}

fn select(columns: Vec<(&'static str, u32)>, rows: Vec<Vec<Option<Vec<u8>>>>) -> Plan {
    let tag = format!("SELECT {}", rows.len());
    Plan {
        params: vec![],
        columns,
        rows,
        tag,
    }
}

/// The canned answer to `query` with binary `params`, or `None` for an
/// unknown query (answered with an ErrorResponse).
fn plan(query: &str, params: &[Option<Vec<u8>>]) -> Option<Plan> {
    let param = |i: usize| params.get(i).cloned().flatten();
    let oid_param = || param(0).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let p = if query.contains("pg_catalog.pg_type") {
        let rows = if oid_param() == Some(MOOD_OID) {
            vec![vec![
                Some(b"mood".to_vec()),
                Some(vec![b'e']),
                Some(0u32.to_be_bytes().to_vec()),
                None,
                Some(0u32.to_be_bytes().to_vec()),
                Some(b"public".to_vec()),
                Some(0u32.to_be_bytes().to_vec()),
            ]]
        } else {
            vec![]
        };
        let mut p = select(
            vec![
                ("typname", NAME),
                ("typtype", CHAR),
                ("typelem", OID),
                ("rngsubtype", OID),
                ("typbasetype", OID),
                ("nspname", NAME),
                ("typrelid", OID),
            ],
            rows,
        );
        p.params = vec![OID];
        p
    } else if query.contains("pg_catalog.pg_enum") {
        let rows = if oid_param() == Some(MOOD_OID) {
            vec![vec![Some(b"happy".to_vec())], vec![Some(b"sad".to_vec())]]
        } else {
            vec![]
        };
        let mut p = select(vec![("enumlabel", NAME)], rows);
        p.params = vec![OID];
        p
    } else if query == "SELECT $1::text AS echo" {
        let mut p = select(vec![("echo", TEXT)], vec![vec![param(0)]]);
        p.params = vec![TEXT];
        p
    } else if query == "SELECT $1::text AS echo WHERE false" {
        let mut p = select(vec![("echo", TEXT)], vec![]);
        p.params = vec![TEXT];
        p
    } else if query == "SELECT 42 AS answer" {
        select(
            vec![("answer", INT4)],
            vec![vec![Some(42i32.to_be_bytes().to_vec())]],
        )
    } else if query == "SELECT mood FROM people" {
        select(
            vec![("mood", MOOD_OID)],
            vec![vec![Some(b"happy".to_vec())], vec![Some(b"sad".to_vec())]],
        )
    } else if query == "UPDATE people SET n = $1" {
        Plan {
            params: vec![INT4],
            columns: vec![],
            rows: vec![],
            tag: "UPDATE 3".into(),
        }
    } else {
        return None;
    };
    Some(p)
}

fn message(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn ready() -> Vec<u8> {
    message(b'Z', b"I")
}

fn error(code: &str, text: &str) -> Vec<u8> {
    let mut body = Vec::new();
    for (field, value) in [(b'S', "ERROR"), (b'V', "ERROR"), (b'C', code), (b'M', text)] {
        body.push(field);
        body.extend_from_slice(value.as_bytes());
        body.push(0);
    }
    body.push(0);
    message(b'E', &body)
}

fn notice() -> Vec<u8> {
    let mut body = Vec::new();
    for (field, value) in [
        (b'S', "NOTICE"),
        (b'V', "NOTICE"),
        (b'C', "00000"),
        (b'M', "fake"),
    ] {
        body.push(field);
        body.extend_from_slice(value.as_bytes());
        body.push(0);
    }
    body.push(0);
    message(b'N', &body)
}

fn row_description(columns: &[(&str, u32)]) -> Vec<u8> {
    if columns.is_empty() {
        return message(b'n', &[]);
    }
    let mut body = (columns.len() as i16).to_be_bytes().to_vec();
    for (name, oid) in columns {
        body.extend_from_slice(name.as_bytes());
        body.push(0);
        body.extend_from_slice(&0u32.to_be_bytes()); // table oid
        body.extend_from_slice(&0i16.to_be_bytes()); // column number
        body.extend_from_slice(&oid.to_be_bytes());
        body.extend_from_slice(&(-1i16).to_be_bytes()); // type size
        body.extend_from_slice(&(-1i32).to_be_bytes()); // type modifier
        body.extend_from_slice(&1i16.to_be_bytes()); // binary
    }
    message(b'T', &body)
}

fn data_row(values: &[Option<Vec<u8>>]) -> Vec<u8> {
    let mut body = (values.len() as i16).to_be_bytes().to_vec();
    for value in values {
        match value {
            Some(bytes) => {
                body.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
                body.extend_from_slice(bytes);
            }
            None => body.extend_from_slice(&(-1i32).to_be_bytes()),
        }
    }
    message(b'D', &body)
}

/// Cursor over a message body.
struct Body<'a>(&'a [u8]);

impl Body<'_> {
    fn cstr(&mut self) -> String {
        let end = self.0.iter().position(|b| *b == 0).expect("cstring");
        let s = String::from_utf8(self.0[..end].to_vec()).expect("utf8");
        self.0 = &self.0[end + 1..];
        s
    }
    fn u8(&mut self) -> u8 {
        let b = self.0[0];
        self.0 = &self.0[1..];
        b
    }
    fn i16(&mut self) -> i16 {
        let v = i16::from_be_bytes([self.0[0], self.0[1]]);
        self.0 = &self.0[2..];
        v
    }
    fn i32(&mut self) -> i32 {
        let v = i32::from_be_bytes([self.0[0], self.0[1], self.0[2], self.0[3]]);
        self.0 = &self.0[4..];
        v
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        let v = self.0[..n].to_vec();
        self.0 = &self.0[n..];
        v
    }
}

struct Statement {
    query: String,
    params: Vec<u32>,
}

struct Portal {
    query: String,
    params: Vec<Option<Vec<u8>>>,
}

/// Serve one connection until the client terminates or hangs up.
pub async fn serve(mut io: DuplexStream, behaviour: Behaviour, seen: SeenLog) {
    // StartupMessage: no type byte.
    let Ok(len) = io.read_u32().await else { return };
    let mut startup = vec![0; len as usize - 4];
    if io.read_exact(&mut startup).await.is_err() {
        return;
    }
    let mut out = message(b'R', &0i32.to_be_bytes());
    out.extend(message(b'S', b"server_version\x0017.0\x00"));
    out.extend(ready());
    if io.write_all(&out).await.is_err() {
        return;
    }

    let mut statements: HashMap<String, Statement> = HashMap::new();
    let mut portals: HashMap<String, Portal> = HashMap::new();
    let mut parses = 0u32;
    let mut failed = false;
    loop {
        let Ok(tag) = io.read_u8().await else { return };
        let Ok(len) = io.read_u32().await else { return };
        let mut raw = vec![0; len as usize - 4];
        if io.read_exact(&mut raw).await.is_err() {
            return;
        }
        let mut body = Body(&raw);
        let detail = if tag == b'C' || tag == b'D' {
            raw[0]
        } else {
            0
        };
        seen.lock().unwrap().messages.push((tag, detail));
        let mut out = Vec::new();
        if failed && tag != b'S' {
            continue; // Postgres skips the rest of a failed segment
        }
        match tag {
            b'P' => {
                let name = body.cstr();
                let query = body.cstr();
                let n = body.i16();
                let params: Vec<u32> = (0..n).map(|_| body.i32() as u32).collect();
                if behaviour.notices {
                    out.extend(notice());
                }
                match plan(&query, &[]) {
                    None => {
                        out.extend(error(
                            "42601",
                            &format!("fake server: unknown query {query:?}"),
                        ));
                        failed = true;
                    }
                    Some(p) => {
                        let params = if params.iter().all(|o| *o == 0) {
                            p.params
                        } else {
                            params
                        };
                        statements.insert(name, Statement { query, params });
                        parses += 1;
                        let omit = match behaviour.omit {
                            Omit::None => false,
                            Omit::First => parses == 1,
                            Omit::All => true,
                        };
                        if omit {
                            seen.lock().unwrap().omitted += 1;
                        } else {
                            out.extend(message(b'1', &[]));
                        }
                    }
                }
            }
            b'B' => {
                let portal = body.cstr();
                let stmt = body.cstr();
                let formats = body.i16();
                for _ in 0..formats {
                    body.i16();
                }
                let n = body.i16();
                let params = (0..n)
                    .map(|_| {
                        let len = body.i32();
                        (len >= 0).then(|| body.bytes(len as usize))
                    })
                    .collect();
                let query = statements
                    .get(&stmt)
                    .expect("bound statement")
                    .query
                    .clone();
                portals.insert(portal, Portal { query, params });
                out.extend(message(b'2', &[]));
            }
            b'D' => {
                let kind = body.u8();
                let name = body.cstr();
                if kind == b'S' {
                    let stmt = statements.get(&name).expect("described statement");
                    let mut desc = (stmt.params.len() as i16).to_be_bytes().to_vec();
                    for oid in &stmt.params {
                        desc.extend_from_slice(&oid.to_be_bytes());
                    }
                    out.extend(message(b't', &desc));
                    out.extend(row_description(
                        &plan(&stmt.query, &[]).expect("plan").columns,
                    ));
                } else {
                    let portal = portals.get(&name).expect("described portal");
                    out.extend(row_description(
                        &plan(&portal.query, &portal.params).expect("plan").columns,
                    ));
                }
            }
            b'E' => {
                let name = body.cstr();
                let portal = portals.get(&name).expect("executed portal");
                let p = plan(&portal.query, &portal.params).expect("plan");
                for row in &p.rows {
                    out.extend(data_row(row));
                }
                let mut tag = p.tag.into_bytes();
                tag.push(0);
                out.extend(message(b'C', &tag));
            }
            b'C' => {
                let kind = body.u8();
                let name = body.cstr();
                if kind == b'S' {
                    statements.remove(&name);
                } else {
                    portals.remove(&name);
                }
                out.extend(message(b'3', &[]));
            }
            b'S' => {
                failed = false;
                out.extend(ready());
            }
            b'Q' => {
                let query = body.cstr();
                let mut tag = query
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_uppercase()
                    .into_bytes();
                tag.push(0);
                out.extend(message(b'C', &tag));
                out.extend(ready());
            }
            b'X' => return,
            other => panic!(
                "fake server: unexpected frontend message {:?}",
                other as char
            ),
        }
        if !out.is_empty() && io.write_all(&out).await.is_err() {
            return;
        }
    }
}
