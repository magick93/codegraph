//! Storage garbage collection (issue #631 R7): `testkit storage --gc`.
//!
//! The generated media plane already cleans up on DELETE (the handler-site
//! block recomputing the overwrite-in-place keys); `--gc` is the ops-side
//! backstop for the orphan classes a code path can still produce (the app
//! killed between the byte write and the reference persist; historical
//! rows predating the hook). Self-discovering over SQL — no manifest
//! coupling: a media child table is any table carrying BOTH a `url` and a
//! `mime_type` column (the MediaReference shape); the referenced-key set is
//! the union of their `url` columns; orphans are `storage.objects` rows
//! outside that set.
//!
//! v1 semantics (recorded): the sweep deletes `storage.objects` catalog
//! rows over psql (the dlq/replay verb precedent). On hosted Supabase the
//! backing bytes are removed by the storage service's own reconciliation;
//! self-hosted deployments converge on their next storage restart. A
//! REST-based byte sweep (service-key DELETE per orphan) is the recorded
//! follow-up.
//!
//! **r2/s3 stores (issue #884 gap 2):** the Supabase sweep above can never
//! see them, so objects orphaned by a crash between the byte `put` and the
//! reference write (media upload tx 2) or by a failed delete are never
//! collected. When the manifest carries `[[media]]` entries with provider
//! `r2` or `s3`, the verb additionally sweeps each deduped
//! `(endpoint, bucket)` store over a ListObjectsV2 listing (path-style,
//! SigV4-signed through `curl --aws-sigv4` — a validated harness
//! prerequisite, no new dependencies) diffed against the SAME SQL
//! discovery of referenced keys. The listing is a deliberate tag scan, not
//! an XML parser: generated keys are `[A-Za-z0-9/_-.]`, so a key carrying
//! `&`/`<`/`>` (i.e. XML entities) cannot be trusted — it is SKIPPED with a
//! warning, never mis-parsed into a delete. The Supabase path (and a
//! manifest with no `[[media]]` at all) keeps today's behavior
//! byte-for-byte.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use codegraph_config::ops_manifest::OpsMediaDomain;

use crate::config::OpsConfig;
use crate::error::{OpsError, OpsResult};
use crate::output;
use crate::pg::PgTarget;

/// How many sample keys a dry-run reports per bucket.
const ORPHAN_SAMPLE_LIMIT: usize = 5;

/// Defensive cap on ListObjectsV2 pages: a misbehaving store that keeps
/// returning the same continuation token must not loop forever.
const MAX_LIST_PAGES: usize = 1000;

/// `curl -w` write-out marker: the status code is parsed from the captured
/// combined output (curl writes it to stdout), so it needs a prefix that no
/// server body or stderr line can imitate accidentally.
const HTTP_CODE_WRITE_OUT: &str = "HTTPCODE:%{http_code}";

/// A bucket id is safe to interpolate into SQL only when it matches the
/// generated bucket naming alphabet (letters, digits, `-`, `_`, `.`).
fn safe_bucket(bucket: &str) -> bool {
    !bucket.is_empty()
        && bucket
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The media child-table discovery: tables carrying BOTH `url` and
/// `mime_type` columns (the MediaReference child-table shape — the model's
/// `url_field`/`mime_field` defaults or their configured spellings).
pub fn discover_media_tables_sql() -> String {
    r#"SELECT c.table_schema, c.table_name
FROM information_schema.columns c
WHERE c.column_name = 'url'
GROUP BY c.table_schema, c.table_name
HAVING bool_or(EXISTS (
    SELECT 1 FROM information_schema.columns c2
    WHERE c2.table_schema = c.table_schema
      AND c2.table_name = c.table_name
      AND c2.column_name = 'mime_type'
))"#
    .to_string()
}

/// The one-shot gc script. `collect = true` deletes the orphans; otherwise
/// it only reports the count. `bucket` restricts the sweep (all buckets
/// when absent).
pub fn gc_sql(bucket: Option<&str>, collect: bool) -> Result<String, String> {
    if let Some(b) = bucket
        && !safe_bucket(b)
    {
        return Err(format!(
            "bucket name {b:?} is not safe to interpolate (letters, digits, '-', '_', '.' only)"
        ));
    }
    let bucket_filter = bucket
        .map(|b| format!(" AND o.bucket_id = '{b}'"))
        .unwrap_or_default();
    let disposition = if collect {
        format!(
            "    DELETE FROM storage.objects o\n    WHERE TRUE{bucket_filter}\n      AND NOT EXISTS (SELECT 1 FROM _media_gc_refs refs WHERE refs.key = o.name);"
        )
    } else {
        "    RAISE NOTICE 'storage gc: % orphaned object(s) (report only — pass --gc to delete)', orphan_count;\n    RETURN;".to_string()
    };
    Ok(format!(
        r#"DO $media_gc$
DECLARE
    r RECORD;
    orphan_count INT := 0;
    deleted_count INT := 0;
BEGIN
    IF NOT EXISTS (SELECT 1 FROM information_schema.schemata WHERE schema_name = 'storage') THEN
        RAISE WARNING 'storage gc: no storage schema (plain Postgres?) — nothing to collect';
        RETURN;
    END IF;
    CREATE TEMP TABLE IF NOT EXISTS _media_gc_refs (key TEXT);
    TRUNCATE _media_gc_refs;
    FOR r IN
        SELECT c.table_schema, c.table_name
        FROM information_schema.columns c
        WHERE c.column_name = 'url'
        GROUP BY c.table_schema, c.table_name
        HAVING bool_or(EXISTS (
            SELECT 1 FROM information_schema.columns c2
            WHERE c2.table_schema = c.table_schema
              AND c2.table_name = c.table_name
              AND c2.column_name = 'mime_type'
        ))
    LOOP
        EXECUTE format('INSERT INTO _media_gc_refs SELECT url FROM %I.%I WHERE url IS NOT NULL',
                       r.table_schema, r.table_name);
    END LOOP;
    SELECT count(*) INTO orphan_count FROM storage.objects o
    WHERE TRUE{bucket_filter}
      AND NOT EXISTS (SELECT 1 FROM _media_gc_refs refs WHERE refs.key = o.name);
    IF orphan_count = 0 THEN
        RAISE NOTICE 'storage gc: no orphaned objects';
        RETURN;
    END IF;
{disposition}
    GET DIAGNOSTICS deleted_count = ROW_COUNT;
    RAISE NOTICE 'storage gc: deleted % orphaned object(s)', deleted_count;
    DROP TABLE IF EXISTS _media_gc_refs;
END
$media_gc$;"#,
        bucket_filter = bucket_filter,
        disposition = disposition,
    ))
}

/// The dispatch decision for one `testkit storage` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageDispatch {
    /// r2/s3 sweep targets — deduped `(endpoint, bucket)` pairs, sorted for
    /// deterministic output. Empty = nothing to sweep over HTTP.
    pub s3_targets: Vec<S3Target>,
    /// Run the Supabase `storage.objects` sweep over psql (today's path).
    /// True whenever the manifest has no `[[media]]` at all (back-compat) or
    /// carries a supabase entry matching the bucket filter.
    pub supabase: bool,
}

/// One sweep target: a path-style S3 endpoint + bucket + SigV4 region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Target {
    /// Absolute `http(s)://` authority, normalized (no trailing slash) —
    /// never interpolated unvalidated: the request URL is
    /// `{endpoint}/{bucket}[/{key}]`.
    pub endpoint: String,
    /// SigV4 credential-scope region (`aws:amz:{region}:s3`).
    pub region: String,
    pub bucket: String,
}

/// SigV4 credentials. `curl --aws-sigv4` consumes them via `--user
/// 'key:secret'`; the sweep never falls back to unsigned requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
}

/// The env vars the sweep reads credentials from (the same names the
/// generated s3 adapter binds — one contract, both planes).
pub const S3_ACCESS_KEY_ENV: &str = "S3_ACCESS_KEY_ID";
pub const S3_SECRET_KEY_ENV: &str = "S3_SECRET_ACCESS_KEY";

/// Credentials from the environment. Missing credentials are a clear error
/// naming the env vars — the media plane's 503 convention (`from_env` in
/// every adapter), never a silent unsigned request.
pub fn credentials_from_env() -> OpsResult<S3Credentials> {
    credentials_from(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
}

/// The lookup-injectable form of [`credentials_from_env`] (tests and the
/// runtime gate pass their own source instead of mutating the environment).
pub fn credentials_from(lookup: impl Fn(&str) -> Option<String>) -> OpsResult<S3Credentials> {
    let access = lookup(S3_ACCESS_KEY_ENV);
    let secret = lookup(S3_SECRET_KEY_ENV);
    match (access, secret) {
        (Some(access_key_id), Some(secret_access_key)) => Ok(S3Credentials {
            access_key_id,
            secret_access_key,
        }),
        (access, secret) => {
            let missing = [
                (access.is_none(), S3_ACCESS_KEY_ENV),
                (secret.is_none(), S3_SECRET_KEY_ENV),
            ]
            .into_iter()
            .filter_map(|(missing, name)| missing.then_some(name))
            .collect::<Vec<_>>()
            .join(" and ");
            Err(OpsError::Config(format!(
                "storage gc (r2/s3) needs credentials in {missing} — the sweep never signs \
                 anonymously; set them in the environment (the same vars the generated media \
                 adapter reads)"
            )))
        }
    }
}

/// Validate + normalize an S3 store endpoint exactly like the media config
/// does (`codegraph-config::config::media`): absolute `http(s)://`, the URL
/// authority alphabet only, no path/query. The endpoint is prefixed with
/// `/{bucket}/{key}` (path-style addressing), so it must never carry its
/// own path — and it is never interpolated unvalidated.
fn normalize_endpoint(endpoint: &str) -> Result<String, String> {
    let trimmed = endpoint.trim();
    let host = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .map(|h| h.trim_end_matches('/'))
        .unwrap_or_default();
    let authority_char = |c: char| c.is_ascii_alphanumeric() || "-._:[]@%".contains(c);
    if host.is_empty() || host.contains('/') || !host.chars().all(authority_char) {
        return Err(format!(
            "endpoint {endpoint:?} must be an absolute http(s):// URL with no path \
             (path-style addressing appends /{{bucket}}/{{key}})"
        ));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

/// A SigV4 region token: letters, digits, `-`, `_` (the media config's
/// rule). The region rides the `curl --aws-sigv4` scope string as a single
/// argv entry (no shell, no interpolation), so this is a sanity gate, not
/// an injection defense.
fn validate_region(region: &str) -> Result<(), String> {
    if region.is_empty()
        || !region
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "region {region:?} must be a region token (letters, digits, '-', '_')"
        ));
    }
    Ok(())
}

/// The generated media keys are `[A-Za-z0-9/_-.]` (the
/// `{org}/{domain}/{entity}/{id}/{field}` template rendered). A key outside
/// the alphabet would need XML-entity decoding the listing scanner does not
/// do — it is skipped with a warning, never mis-parsed and never
/// path-interpolated into a DELETE.
fn safe_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '.'))
}

/// Resolve what one `testkit storage` invocation should do (issue #884 gap
/// 2). The store (endpoint) is one per app; the bucket is per domain, so
/// r2/s3 entries dedupe on `(endpoint, bucket)`.
///
/// Endpoint resolution per entry: the CLI `--s3-endpoint` override wins for
/// every target, then the manifest entry's baked endpoint (`s3` — seeded
/// from `[media.s3].endpoint`), then `R2_S3_ENDPOINT` from the environment
/// for `r2` (the generated adapter's own override contract). Region: the
/// CLI `--s3-region` override, then the baked `[media.s3].region`, then
/// `R2_S3_REGION` for r2 (default `auto`, R2's value), then `us-east-1`
/// for s3 (the adapter default).
pub fn storage_dispatch(
    media: &[OpsMediaDomain],
    bucket_filter: Option<&str>,
    endpoint_override: Option<&str>,
    region_override: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<StorageDispatch, String> {
    // No media info at all: today's behavior, byte-for-byte (the Supabase
    // sweep is self-discovering and needs no manifest).
    if media.is_empty() {
        return Ok(StorageDispatch {
            s3_targets: Vec::new(),
            supabase: true,
        });
    }
    let mut supabase = false;
    let mut targets: Vec<S3Target> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for entry in media {
        if let Some(b) = bucket_filter
            && entry.bucket != b
        {
            continue;
        }
        match entry.provider.as_str() {
            "supabase" => supabase = true,
            "r2" | "s3" => {
                if !safe_bucket(&entry.bucket) {
                    return Err(format!(
                        "media entry `{}`: bucket name {:?} is not safe to path-interpolate \
                         (letters, digits, '-', '_', '.' only)",
                        entry.domain, entry.bucket
                    ));
                }
                let (endpoint, region) =
                    resolve_store(entry, endpoint_override, region_override, &env)?;
                if seen.insert((endpoint.clone(), entry.bucket.clone())) {
                    targets.push(S3Target {
                        endpoint,
                        region,
                        bucket: entry.bucket.clone(),
                    });
                }
            }
            other => {
                return Err(format!(
                    "media entry `{}` declares unknown provider {other:?} (expected supabase | \
                     r2 | s3) — regenerate the manifest or fix codegraph-ops.toml",
                    entry.domain
                ));
            }
        }
    }
    targets.sort_by(|a, b| (&a.endpoint, &a.bucket).cmp(&(&b.endpoint, &b.bucket)));
    Ok(StorageDispatch {
        s3_targets: targets,
        supabase,
    })
}

/// Per-entry endpoint/region resolution (see [`storage_dispatch`]).
fn resolve_store(
    entry: &OpsMediaDomain,
    endpoint_override: Option<&str>,
    region_override: Option<&str>,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<(String, String), String> {
    let endpoint = if let Some(e) = endpoint_override {
        normalize_endpoint(e)?
    } else if let Some(e) = entry.endpoint.as_deref() {
        normalize_endpoint(e)?
    } else if entry.provider == "r2" {
        let from_env = env("R2_S3_ENDPOINT").ok_or_else(|| {
            format!(
                "media entry `{}` (provider r2) has no store endpoint — pass --s3-endpoint or \
                 set R2_S3_ENDPOINT (the generated adapter's own override)",
                entry.domain
            )
        })?;
        normalize_endpoint(&from_env)?
    } else {
        return Err(format!(
            "media entry `{}` (provider s3) carries no endpoint — the ops generator seeds it \
             from [media.s3].endpoint; regenerate or pass --s3-endpoint",
            entry.domain
        ));
    };
    let region = if let Some(r) = region_override {
        r.to_string()
    } else if let Some(r) = entry.region.as_deref() {
        r.to_string()
    } else if entry.provider == "r2" {
        env("R2_S3_REGION").unwrap_or_else(|| "auto".to_string())
    } else {
        "us-east-1".to_string()
    };
    validate_region(&region)?;
    Ok((endpoint, region))
}

// ── The r2/s3 sweep: ListObjectsV2 via curl --aws-sigv4 ─────────────────

/// One parsed ListObjectsV2 page.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListPage {
    /// Trustworthy keys (`[A-Za-z0-9/_-.]`) in server order.
    pub keys: Vec<String>,
    /// Keys SKIPPED because they carry characters the scanner does not
    /// parse (XML entities) — reported with a warning, never deleted.
    pub skipped: Vec<String>,
    /// `<NextContinuationToken>` when the page is truncated.
    pub continuation_token: Option<String>,
}

/// Extract `<Key>` values and the continuation token from one ListObjectsV2
/// response body. A deliberate tag scan, not an XML parser (no new
/// dependencies, #426): a key containing `&`/`<`/`>` cannot be decoded
/// here, fails [`safe_key`], and lands in `skipped`.
pub fn parse_list_page(body: &str) -> ListPage {
    const OPEN: &str = "<Key>";
    const CLOSE: &str = "</Key>";
    let mut keys = Vec::new();
    let mut skipped = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find(CLOSE) else {
            break;
        };
        let raw = &after[..end];
        if safe_key(raw) {
            keys.push(raw.to_string());
        } else {
            skipped.push(raw.to_string());
        }
        rest = &after[end + CLOSE.len()..];
    }
    let continuation_token = body
        .split("<NextContinuationToken>")
        .nth(1)
        .and_then(|after| after.split("</NextContinuationToken>").next())
        .map(str::to_string)
        .filter(|t| !t.is_empty());
    ListPage {
        keys,
        skipped,
        continuation_token,
    }
}

/// Walk ListObjectsV2 pages until the continuation token is absent (or the
/// page cap trips). Injected `fetch_page` keeps the pagination logic unit
/// testable; the production closure performs the signed request.
fn walk_pages<F>(mut fetch_page: F) -> Result<ListPage, String>
where
    F: FnMut(Option<&str>) -> Result<ListPage, String>,
{
    let mut keys = Vec::new();
    let mut skipped = Vec::new();
    let mut token: Option<String> = None;
    for page_number in 1..=MAX_LIST_PAGES {
        let page = fetch_page(token.as_deref())?;
        keys.extend(page.keys.iter().cloned());
        skipped.extend(page.skipped.iter().cloned());
        match page.continuation_token {
            Some(next) => token = Some(next),
            None => {
                keys.sort();
                keys.dedup();
                return Ok(ListPage {
                    keys,
                    skipped,
                    continuation_token: None,
                });
            }
        }
        let _ = page_number;
    }
    Err(format!(
        "listing did not terminate within {MAX_LIST_PAGES} pages — the store keeps returning a \
         continuation token; aborting rather than looping"
    ))
}

/// A unique temp file for one curl body (no new dependencies — the harness
/// has no tempdir crate in production deps).
fn temp_body_path(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "codegraph-ops-storage-{tag}-{}-{n}.body",
        std::process::id()
    ))
}

/// Parse the `HTTPCODE:%{http_code}` write-out marker out of the captured
/// combined output (last occurrence wins, so stderr noise cannot shadow it).
fn parse_http_code(captured: &str) -> Option<u16> {
    const MARKER: &str = "HTTPCODE:";
    let idx = captured.rfind(MARKER)?;
    let rest = &captured[idx + MARKER.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// One SigV4-signed S3 request via `curl --aws-sigv4` (the media runtime
/// gate's own signing approach — a validated harness prerequisite, no new
/// Rust dependencies). `query` rides `-G --data-urlencode` (so a
/// continuation token is encoded by curl, never hand-interpolated); `path`
/// must be pre-validated (keys are checked through [`safe_key`], the
/// endpoint through [`normalize_endpoint`]). Spawned through
/// `run_streaming_quiet` — never a bare `Command::output()`.
fn s3_request(
    method: &str,
    path: &str,
    query: &[(&str, &str)],
    target: &S3Target,
    creds: &S3Credentials,
    label: &str,
) -> OpsResult<(u16, String)> {
    let body_path = temp_body_path(label);
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "--max-time", "60"]);
    if !query.is_empty() {
        cmd.arg("-G");
        for (name, value) in query {
            cmd.args(["--data-urlencode", &format!("{name}={value}")]);
        }
    }
    cmd.arg("-X").arg(method);
    cmd.arg("-o").arg(&body_path);
    cmd.arg("-w").arg(HTTP_CODE_WRITE_OUT);
    cmd.arg("--aws-sigv4")
        .arg(format!("aws:amz:{}:s3", target.region));
    cmd.arg("--user").arg(format!(
        "{}:{}",
        creds.access_key_id, creds.secret_access_key
    ));
    cmd.arg(format!("{}{}", target.endpoint, path));
    let out = crate::proc::run_streaming_quiet(&mut cmd, label)?;
    let body = fs::read_to_string(&body_path).unwrap_or_default();
    let _ = fs::remove_file(&body_path);
    if !out.success() {
        return Err(OpsError::Http(format!(
            "{label}: curl {method} {path} failed: {}",
            out.tail
        )));
    }
    let Some(status) = parse_http_code(&out.captured) else {
        return Err(OpsError::Http(format!(
            "{label}: curl printed no status code (captured {:?})",
            out.captured
        )));
    };
    Ok((status, body))
}

/// List every trustworthy key in one bucket (paginated), in deterministic
/// order, alongside the skipped (entity-suspect) keys.
pub fn list_all_keys(
    target: &S3Target,
    creds: &S3Credentials,
) -> OpsResult<(Vec<String>, Vec<String>)> {
    let creds = creds.clone();
    let target = target.clone();
    let label = "storage-gc";
    let page = walk_pages(|token| {
        let mut query: Vec<(&str, &str)> = vec![("list-type", "2")];
        if let Some(t) = token {
            query.push(("continuation-token", t));
        }
        let (status, body) = s3_request(
            "GET",
            &format!("/{}", target.bucket),
            &query,
            &target,
            &creds,
            label,
        )
        .map_err(|e| e.to_string())?;
        if status != 200 {
            return Err(format!(
                "ListObjectsV2 on bucket `{}` @ {} answered {status}: {}",
                target.bucket,
                target.endpoint,
                body_excerpt(&body)
            ));
        }
        Ok(parse_list_page(&body))
    })
    .map_err(OpsError::Http)?;
    Ok((page.keys, page.skipped))
}

/// First lines of an error body — enough to name the failure without
/// dumping a whole XML document into the report.
fn body_excerpt(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "<empty body>".to_string();
    }
    trimmed.lines().take(3).collect::<Vec<_>>().join(" ")
}

/// Delete one orphan via path-style `DELETE {endpoint}/{bucket}/{key}` with
/// the same SigV4 signing. Any 2xx is success (S3 answers 204).
pub fn delete_object(target: &S3Target, creds: &S3Credentials, key: &str) -> OpsResult<()> {
    if !safe_key(key) {
        return Err(OpsError::Config(format!(
            "key {key:?} is outside the generated key alphabet ([A-Za-z0-9/_-.]) — refusing to \
             path-interpolate it into a DELETE URL"
        )));
    }
    let (status, body) = s3_request(
        "DELETE",
        &format!("/{}/{}", target.bucket, key),
        &[],
        target,
        creds,
        "storage-gc",
    )?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(OpsError::Http(format!(
            "DELETE answered {status}: {}",
            body_excerpt(&body)
        )))
    }
}

// ── The referenced-key set (the existing SQL discovery, reused) ─────────

/// The referenced-key union as one psql script: the SAME media child-table
/// discovery the Supabase sweep uses (any table carrying BOTH `url` and
/// `mime_type`), emitting every `url` as a row. The DO block and the SELECT
/// share one psql invocation (one `-c`, one connection, one temp table).
pub fn referenced_keys_sql() -> String {
    r#"DO $media_refs$
DECLARE
    r RECORD;
BEGIN
    DROP TABLE IF EXISTS _media_refs;
    CREATE TEMP TABLE _media_refs (key TEXT);
    FOR r IN
        SELECT c.table_schema, c.table_name
        FROM information_schema.columns c
        WHERE c.column_name = 'url'
        GROUP BY c.table_schema, c.table_name
        HAVING bool_or(EXISTS (
            SELECT 1 FROM information_schema.columns c2
            WHERE c2.table_schema = c.table_schema
              AND c2.table_name = c.table_name
              AND c2.column_name = 'mime_type'
        ))
    LOOP
        EXECUTE format('INSERT INTO _media_refs SELECT DISTINCT url FROM %I.%I WHERE url IS NOT NULL',
                       r.table_schema, r.table_name);
    END LOOP;
END
$media_refs$;
SELECT DISTINCT key FROM _media_refs WHERE key IS NOT NULL ORDER BY key;"#
        .to_string()
}

/// The referenced-key set over psql — the union of every media child table's
/// `url` column, provider-blind. The r2/s3 diff consumes it as-is: it is a
/// SUPERSET of any single store's referenced keys, which is the conservative
/// direction (the sweep may miss an orphan, never delete a referenced
/// object).
pub async fn referenced_keys(target: &PgTarget) -> OpsResult<BTreeSet<String>> {
    let out = crate::db::psql_query(target, &referenced_keys_sql()).await?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// Orphans = the listed keys outside the referenced set (sorted, deduped —
/// deterministic reporting order).
pub fn orphaned_keys(listed: &[String], referenced: &BTreeSet<String>) -> Vec<String> {
    let mut orphans: Vec<String> = listed
        .iter()
        .filter(|k| !referenced.contains(*k))
        .cloned()
        .collect();
    orphans.sort();
    orphans.dedup();
    orphans
}

/// `testkit storage [--gc] [--bucket B] [--s3-endpoint U] [--s3-region R]`:
/// report orphaned media objects (default) or collect them (`--gc`).
///
/// Dispatch (issue #884 gap 2): Supabase media — and any manifest without
/// `[[media]]` at all — sweeps the `storage.objects` catalog over psql
/// exactly as before; r2/s3 media sweeps the store itself (ListObjectsV2
/// diffed against the same SQL discovery), deleting per orphan under `--gc`.
pub async fn run(
    config: &OpsConfig,
    collect: bool,
    bucket: Option<&str>,
    s3_endpoint: Option<&str>,
    s3_region: Option<&str>,
) -> OpsResult<()> {
    run_with_credentials(config, collect, bucket, s3_endpoint, s3_region, None).await
}

/// [`run`] with injectable credentials (the runtime gate passes the store's
/// creds directly instead of mutating the process environment). `None`
/// resolves them from the environment via [`credentials_from_env`].
pub async fn run_with_credentials(
    config: &OpsConfig,
    collect: bool,
    bucket: Option<&str>,
    s3_endpoint: Option<&str>,
    s3_region: Option<&str>,
    credentials: Option<&S3Credentials>,
) -> OpsResult<()> {
    let env_lookup = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let dispatch = storage_dispatch(
        &config.manifest.media,
        bucket,
        s3_endpoint,
        s3_region,
        env_lookup,
    )
    .map_err(OpsError::Config)?;

    if dispatch.supabase {
        let target = &config.api_db;
        let sql = gc_sql(bucket, collect).map_err(OpsError::Config)?;
        let out = crate::db::psql_query(target, &sql).await?;
        for line in out.lines().filter(|l| !l.trim().is_empty()) {
            output::info(line.trim());
        }
    } else if dispatch.s3_targets.is_empty() {
        // The manifest declares media, but nothing matches the --bucket
        // filter — say so instead of silently sweeping nothing.
        output::warn(format!(
            "no [[media]] entry matches bucket {bucket:?} — nothing swept"
        ));
    }

    let mut failed_total = 0usize;
    if !dispatch.s3_targets.is_empty() {
        let creds = match credentials {
            Some(c) => c.clone(),
            None => credentials_from_env()?,
        };
        // One referenced set for every bucket (see `referenced_keys`).
        let referenced = referenced_keys(&config.api_db).await?;

        for target in &dispatch.s3_targets {
            let (listed, skipped) = list_all_keys(target, &creds)?;
            for key in &skipped {
                output::warn(format!(
                    "storage gc (s3): bucket `{}` — key {key:?} carries characters the listing \
                     scanner does not parse (XML entities); SKIPPED — remove it from the store \
                     by hand",
                    target.bucket
                ));
            }
            let orphans = orphaned_keys(&listed, &referenced);
            if orphans.is_empty() {
                output::info(format!(
                    "storage gc (s3): bucket `{}` @ {} — no orphaned objects ({} listed)",
                    target.bucket,
                    target.endpoint,
                    listed.len()
                ));
                continue;
            }
            output::info(format!(
                "storage gc (s3): bucket `{}` @ {} — {} orphaned object(s) of {} listed",
                target.bucket,
                target.endpoint,
                orphans.len(),
                listed.len()
            ));
            for key in orphans.iter().take(ORPHAN_SAMPLE_LIMIT) {
                output::info(format!("  sample: {key}"));
            }
            if !collect {
                continue;
            }
            let mut deleted = 0usize;
            for key in &orphans {
                match delete_object(target, &creds, key) {
                    Ok(()) => {
                        deleted += 1;
                        output::info(format!("  deleted: {key}"));
                    }
                    Err(e) => {
                        failed_total += 1;
                        output::fail(format!("  FAILED: {key} ({e})"));
                    }
                }
            }
            output::info(format!(
                "  summary: {deleted} deleted, {} failed",
                orphans.len() - deleted
            ));
        }
    }
    if !collect {
        output::info("report only — pass --gc to delete the orphans");
    }
    if failed_total > 0 {
        return Err(OpsError::TestFailure(format!(
            "storage gc: {failed_total} orphan(s) failed to delete — fix the store error above \
             and rerun `testkit storage --gc`"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gc_sql_discovers_media_child_tables_and_counts_orphans() {
        let sql = gc_sql(None, false).unwrap();
        assert!(
            sql.contains("c.column_name = 'url'") && sql.contains("c2.column_name = 'mime_type'"),
            "the MediaReference shape discovery: {sql}"
        );
        assert!(
            sql.contains("SELECT url FROM %I.%I WHERE url IS NOT NULL"),
            "the referenced-key union: {sql}"
        );
        assert!(
            sql.contains("WHERE TRUE\n      AND NOT EXISTS"),
            "no bucket filter when absent: {sql}"
        );
        assert!(
            sql.contains("report only — pass --gc to delete"),
            "default is a report: {sql}"
        );
        assert!(!sql.contains("DELETE FROM storage.objects"), "{sql}");
    }

    #[test]
    fn collect_deletes_and_the_bucket_filter_interpolates() {
        let sql = gc_sql(Some("person-media"), true).unwrap();
        assert!(sql.contains("DELETE FROM storage.objects o"), "{sql}");
        assert!(sql.contains("AND o.bucket_id = 'person-media'"), "{sql}");
        assert!(
            sql.contains("GET DIAGNOSTICS deleted_count = ROW_COUNT"),
            "{sql}"
        );
    }

    #[test]
    fn unsafe_bucket_names_are_rejected() {
        assert!(gc_sql(Some("person-media'; DROP TABLE x"), false).is_err());
        assert!(gc_sql(Some(""), false).is_err());
        assert!(gc_sql(Some("person_media.v2"), false).is_ok());
    }

    #[test]
    fn plain_postgres_fails_soft() {
        let sql = gc_sql(None, false).unwrap();
        assert!(
            sql.contains("RAISE WARNING 'storage gc: no storage schema"),
            "{sql}"
        );
    }

    // ── Issue #884 gap 2: the r2/s3 sweep ────────────────────────────────

    fn media_entry(domain: &str, provider: &str, bucket: &str) -> OpsMediaDomain {
        OpsMediaDomain {
            domain: domain.to_string(),
            provider: provider.to_string(),
            bucket: bucket.to_string(),
            endpoint: None,
            region: None,
        }
    }

    fn env_of(map: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name: &str| {
            map.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn parse_list_page_extracts_keys_and_token() {
        let body = r#"<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>media</Name>
  <IsTruncated>true</IsTruncated>
  <Contents><Key>org-a/assets/asset/1/photo</Key><Size>10</Size></Contents>
  <Contents><Key>org-b/assets/asset/2/photo</Key><Size>20</Size></Contents>
  <NextContinuationToken>abc+def/ghi==token</NextContinuationToken>
</ListBucketResult>"#;
        let page = parse_list_page(body);
        assert_eq!(
            page.keys,
            vec![
                "org-a/assets/asset/1/photo".to_string(),
                "org-b/assets/asset/2/photo".to_string()
            ]
        );
        assert_eq!(
            page.continuation_token.as_deref(),
            Some("abc+def/ghi==token"),
            "the token rides verbatim — curl --data-urlencode encodes it on the next page"
        );
        assert!(page.skipped.is_empty());
    }

    #[test]
    fn parse_list_page_skips_entity_suspect_keys_with_a_warning() {
        // Documented limitation: generated keys are [A-Za-z0-9/_-.]; a key
        // carrying &/</> cannot be XML-decoded here, so it is SKIPPED —
        // never mis-parsed into a delete.
        let body = "<Key>org-a/fine_key.png</Key>\
                    <Key>org-a/bad&amp;key</Key>\
                    <Key>org-a/worse<key></Key>\
                    <Key></Key>";
        let page = parse_list_page(body);
        assert_eq!(page.keys, vec!["org-a/fine_key.png".to_string()]);
        assert_eq!(
            page.skipped,
            vec![
                "org-a/bad&amp;key".to_string(),
                "org-a/worse<key>".to_string(),
                "".to_string(),
            ],
            "entity-encoded, angle-bracketed and empty keys are all skipped"
        );
    }

    #[test]
    fn parse_list_page_without_token_terminates() {
        let page = parse_list_page("<Key>a/b.png</Key><IsTruncated>false</IsTruncated>");
        assert_eq!(page.continuation_token, None);
        assert_eq!(page.keys, vec!["a/b.png".to_string()]);
        assert!(parse_list_page("").keys.is_empty());
    }

    #[test]
    fn walk_pages_follows_the_token_chain_and_dedupes() {
        let pages: [ListPage; 3] = [
            ListPage {
                keys: vec!["a/1".into(), "a/2".into()],
                skipped: vec![],
                continuation_token: Some("tok-1".into()),
            },
            ListPage {
                keys: vec!["a/2".into(), "a/3".into()],
                skipped: vec!["bad&amp;one".into()],
                continuation_token: Some("tok-2".into()),
            },
            ListPage {
                keys: vec!["a/4".into()],
                skipped: vec![],
                continuation_token: None,
            },
        ];
        let mut seen_tokens: Vec<Option<String>> = Vec::new();
        let page_index = std::cell::Cell::new(0usize);
        let result = walk_pages(|token| {
            let i = page_index.get();
            seen_tokens.push(token.map(str::to_string));
            page_index.set(i + 1);
            pages
                .get(i)
                .cloned()
                .ok_or_else(|| "ran past the canned pages".to_string())
        })
        .unwrap();
        assert_eq!(
            result.keys,
            vec![
                "a/1".to_string(),
                "a/2".to_string(),
                "a/3".to_string(),
                "a/4".to_string()
            ],
            "pagination collects every page; duplicates collapse"
        );
        assert_eq!(result.skipped, vec!["bad&amp;one".to_string()]);
        assert_eq!(
            seen_tokens,
            vec![None, Some("tok-1".to_string()), Some("tok-2".to_string())],
            "each page's token feeds the next request"
        );
    }

    #[test]
    fn orphaned_keys_is_the_listed_minus_referenced_diff() {
        let referenced: BTreeSet<String> =
            ["a/one", "a/two"].iter().map(|s| s.to_string()).collect();
        let listed = vec![
            "a/two".to_string(),
            "a/three".to_string(),
            "a/one".to_string(),
            "a/three".to_string(),
        ];
        assert_eq!(
            orphaned_keys(&listed, &referenced),
            vec!["a/three".to_string()],
            "referenced keys are kept, duplicates collapse, order is deterministic"
        );
        assert!(orphaned_keys(&[], &referenced).is_empty());
    }

    #[test]
    fn endpoints_validate_like_the_media_config() {
        for good in [
            "https://s3.us-east-1.amazonaws.com",
            "http://127.0.0.1:9000",
            "http://127.0.0.1:9000/",
            "  https://s3.example.com  ",
        ] {
            assert!(normalize_endpoint(good).is_ok(), "{good:?} must normalize");
        }
        assert_eq!(
            normalize_endpoint("http://127.0.0.1:9000/").unwrap(),
            "http://127.0.0.1:9000",
            "trailing slash is normalized — the request appends /{{bucket}}/{{key}}"
        );
        for bad in [
            "s3.example.com",
            "https://",
            "ftp://s3.example.com",
            "https://s3.example.com/bucket",
            "https://s3.example.com?x=1",
        ] {
            let err = normalize_endpoint(bad).unwrap_err();
            assert!(err.contains("http(s)://"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn region_tokens_are_sanity_gated() {
        assert!(validate_region("us-east-1").is_ok());
        assert!(validate_region("auto").is_ok());
        assert!(validate_region("").is_err());
        assert!(validate_region("us east").is_err());
    }

    #[test]
    fn keys_outside_the_generated_alphabet_are_unsafe() {
        for good in ["org-a/assets/asset/id/photo", "a-b_c.d", "plain"] {
            assert!(safe_key(good), "{good:?} is safe");
        }
        for bad in ["", "a&b", "a<b>c", "a b", "a\\b", "a?b", "a#b", "ключ"] {
            assert!(!safe_key(bad), "{bad:?} must be refused");
        }
    }

    #[test]
    fn dispatch_no_media_keeps_todays_supabase_path() {
        let d = storage_dispatch(&[], None, None, None, env_of(&[])).unwrap();
        assert!(d.supabase, "back-compat: no [[media]] ⇒ today's psql path");
        assert!(d.s3_targets.is_empty());
    }

    #[test]
    fn dispatch_supabase_entries_keep_the_psql_path_without_targets() {
        let media = vec![media_entry("common", "supabase", "media")];
        let d = storage_dispatch(&media, None, None, None, env_of(&[])).unwrap();
        assert!(d.supabase && d.s3_targets.is_empty());
    }

    #[test]
    fn dispatch_s3_entries_resolve_from_the_manifest() {
        let mut entry = media_entry("assets", "s3", "media");
        entry.endpoint = Some("http://127.0.0.1:9000".into());
        entry.region = Some("us-east-1".into());
        let d = storage_dispatch(&[entry], None, None, None, env_of(&[])).unwrap();
        assert!(
            !d.supabase,
            "an s3-only manifest must not run the psql sweep"
        );
        assert_eq!(
            d.s3_targets,
            vec![S3Target {
                endpoint: "http://127.0.0.1:9000".into(),
                region: "us-east-1".into(),
                bucket: "media".into(),
            }]
        );
    }

    #[test]
    fn dispatch_dedupes_endpoint_bucket_pairs_across_domains() {
        let mut a = media_entry("assets", "s3", "media");
        let mut b = media_entry("billing", "s3", "media");
        for e in [&mut a, &mut b] {
            e.endpoint = Some("http://127.0.0.1:9000".into());
            e.region = Some("us-east-1".into());
        }
        // A second domain with a DIFFERENT bucket on the same store stays.
        let mut c = media_entry("common", "s3", "common-media");
        c.endpoint = Some("http://127.0.0.1:9000".into());
        let d = storage_dispatch(&[a, b, c], None, None, None, env_of(&[])).unwrap();
        assert_eq!(
            d.s3_targets.len(),
            2,
            "(endpoint, bucket) is the dedupe key"
        );
        assert_eq!(
            d.s3_targets[0].bucket, "common-media",
            "sorted for determinism"
        );
        assert_eq!(d.s3_targets[1].bucket, "media");
    }

    #[test]
    fn dispatch_r2_resolves_endpoint_and_region_from_env_defaults() {
        let media = vec![media_entry("assets", "r2", "media")];
        // Endpoint from the adapter's env override; region defaulting to
        // `auto` (R2's SigV4 value — the generated adapter's default too).
        let d = storage_dispatch(
            &media,
            None,
            None,
            None,
            env_of(&[("R2_S3_ENDPOINT", "http://127.0.0.1:9000")]),
        )
        .unwrap();
        assert_eq!(d.s3_targets[0].endpoint, "http://127.0.0.1:9000");
        assert_eq!(
            d.s3_targets[0].region, "auto",
            "R2's SigV4 region default mirrors the generated adapter"
        );
        // The CLI endpoint override wins over the env; R2_S3_REGION feeds the region.
        let d = storage_dispatch(
            &media,
            None,
            Some("http://127.0.0.1:9000"),
            None,
            env_of(&[
                ("R2_S3_ENDPOINT", "ignored-when-override"),
                ("R2_S3_REGION", "us-east-1"),
            ]),
        )
        .unwrap();
        assert_eq!(d.s3_targets[0].endpoint, "http://127.0.0.1:9000");
        assert_eq!(d.s3_targets[0].region, "us-east-1");
    }

    #[test]
    fn dispatch_r2_without_an_endpoint_is_a_named_error() {
        let media = vec![media_entry("assets", "r2", "media")];
        let err = storage_dispatch(&media, None, None, None, env_of(&[])).unwrap_err();
        assert!(
            err.contains("--s3-endpoint") && err.contains("R2_S3_ENDPOINT"),
            "the error names both fixes: {err}"
        );
    }

    #[test]
    fn dispatch_cli_overrides_win_over_the_manifest() {
        let mut entry = media_entry("assets", "s3", "media");
        entry.endpoint = Some("http://baked:9000".into());
        entry.region = Some("baked-region".into());
        let d = storage_dispatch(
            &[entry],
            None,
            Some("http://override:9000/"),
            Some("override-region"),
            env_of(&[]),
        )
        .unwrap();
        assert_eq!(d.s3_targets[0].endpoint, "http://override:9000");
        assert_eq!(d.s3_targets[0].region, "override-region");
    }

    #[test]
    fn dispatch_bucket_filter_restricts_both_paths() {
        let mut s3_entry = media_entry("assets", "s3", "media");
        s3_entry.endpoint = Some("http://127.0.0.1:9000".into());
        let media = vec![media_entry("common", "supabase", "common-media"), s3_entry];
        let d = storage_dispatch(&media, Some("media"), None, None, env_of(&[])).unwrap();
        assert!(!d.supabase, "the supabase entry does not match the filter");
        assert_eq!(d.s3_targets.len(), 1);
        let d = storage_dispatch(&media, Some("common-media"), None, None, env_of(&[])).unwrap();
        assert!(d.supabase, "the supabase entry matched");
        assert!(d.s3_targets.is_empty());
    }

    #[test]
    fn dispatch_rejects_unsafe_buckets_unknown_providers_and_bad_endpoints() {
        let mut entry = media_entry("assets", "s3", "bad bucket");
        entry.endpoint = Some("http://127.0.0.1:9000".into());
        let err = storage_dispatch(&[entry], None, None, None, env_of(&[])).unwrap_err();
        assert!(err.contains("not safe"), "{err}");

        let err = storage_dispatch(
            &[media_entry("assets", "minio", "media")],
            None,
            None,
            None,
            env_of(&[]),
        )
        .unwrap_err();
        assert!(err.contains("unknown provider"), "{err}");

        let mut entry = media_entry("assets", "s3", "media");
        entry.endpoint = Some("https://s3.example.com/bucket".into());
        let err = storage_dispatch(&[entry], None, None, None, env_of(&[])).unwrap_err();
        assert!(err.contains("http(s)://"), "{err}");
    }

    #[test]
    fn credentials_missing_env_vars_are_named_in_the_error() {
        let err = credentials_from(|_| None).unwrap_err().to_string();
        assert!(
            err.contains("S3_ACCESS_KEY_ID") && err.contains("S3_SECRET_ACCESS_KEY"),
            "the error names both env vars (the media plane's 503 convention): {err}"
        );
        // Only one missing: the error names exactly that one.
        let err = credentials_from(|name| (name == S3_ACCESS_KEY_ENV).then(|| "a".to_string()))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("S3_SECRET_ACCESS_KEY") && !err.contains("S3_ACCESS_KEY_ID"),
            "{err}"
        );
        let creds = credentials_from(|name| {
            (name == S3_ACCESS_KEY_ENV)
                .then(|| "ak".to_string())
                .or_else(|| (name == S3_SECRET_KEY_ENV).then(|| "sk".to_string()))
        })
        .unwrap();
        assert_eq!(
            creds,
            S3Credentials {
                access_key_id: "ak".into(),
                secret_access_key: "sk".into()
            }
        );
    }

    #[test]
    fn referenced_keys_sql_reuses_the_media_child_table_discovery() {
        let sql = referenced_keys_sql();
        assert!(
            sql.contains("c.column_name = 'url'") && sql.contains("c2.column_name = 'mime_type'"),
            "the SAME discovery the Supabase sweep uses: {sql}"
        );
        assert!(
            sql.contains("SELECT DISTINCT key FROM _media_refs"),
            "the sweep consumes the union as rows: {sql}"
        );
        assert!(
            sql.contains("format('INSERT INTO _media_refs SELECT DISTINCT url FROM %I.%I"),
            "table names are %-escaped identifiers, never interpolated strings: {sql}"
        );
    }

    #[test]
    fn sample_limit_is_bounded_and_documented() {
        assert!(
            (1..=20).contains(&ORPHAN_SAMPLE_LIMIT),
            "a dry run reports up to {ORPHAN_SAMPLE_LIMIT} samples per bucket"
        );
    }
}
