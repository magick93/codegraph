//! JWT persona sessions for live gates (issue #922, shared since #1107).
//!
//! A persona is what GoTrue hands a logged-in user: an HS256 token over the
//! deployment's `SUPABASE_JWT_SECRET` (`aud = authenticated`) whose `sub` is
//! an `auth.users` row holding a BaseJump membership in the organization.
//! The generated app verifies the signature itself and resolves the org and
//! role through `public.resolve_jwt_context`, so the only part GoTrue plays —
//! issuing the token — is played by the gate. API-key sessions bypass the
//! actor-policy gates by default (`api_key_mode = "bypass"`), so a gate that
//! must see a capability refusal drives it as a persona.

use std::fs;
use std::path::{Path, PathBuf};

use codegraph_ops::pg::PgTarget;
use serde_json::json;

use super::pgmq::scalar;
use super::postgres::GateDb;

/// The organization the shared gate recipe provisions its API key in
/// ([`GateDb::provision_api_key`]); personas join it so they see the rows the
/// key creates.
pub const GATE_ORG: &str = "00000000-0000-0000-0000-000000000001";

/// One persona: an `auth.users` row and its BaseJump role in [`GATE_ORG`].
pub struct Persona<'a> {
    pub user: &'a str,
    pub email: &'a str,
    /// `owner` or `member` (the stand-in's `basejump.account_role`).
    pub role: &'a str,
}

/// `auth.users` + BaseJump, the minimum the JWT identity resolution reads —
/// only where the band left no BaseJump. That is plain Postgres (no `pg_tle`),
/// and also a scratch database inside the Supabase container: the image
/// builds `auth` only in its `postgres` database, so BaseJump's install has
/// no `auth.users` to reference. Applied AFTER the band (see
/// [`install_personas`]).
const PERSONA_STAND_IN: &str = r"
DO $outer$ BEGIN
  CREATE SCHEMA IF NOT EXISTS auth;
  CREATE TABLE IF NOT EXISTS auth.users (id uuid PRIMARY KEY, email text);
  CREATE SCHEMA IF NOT EXISTS basejump;
  IF to_regtype('basejump.account_role') IS NULL THEN
    CREATE TYPE basejump.account_role AS ENUM ('owner', 'member');
  END IF;
  CREATE TABLE IF NOT EXISTS basejump.accounts (
    id uuid PRIMARY KEY,
    name text,
    slug text,
    personal_account boolean NOT NULL DEFAULT false,
    primary_owner_user_id uuid,
    created_at timestamptz NOT NULL DEFAULT now()
  );
  CREATE TABLE IF NOT EXISTS basejump.account_user (
    account_id uuid NOT NULL REFERENCES basejump.accounts (id),
    user_id uuid NOT NULL REFERENCES auth.users (id),
    account_role basejump.account_role NOT NULL,
    PRIMARY KEY (account_id, user_id)
  );
END $outer$;
-- The band's own role reads these (`0002`'s SECURITY DEFINER readers and its
-- grants to app_user); on the Supabase image that role is not a superuser.
ALTER SCHEMA auth OWNER TO {owner};
ALTER TABLE auth.users OWNER TO {owner};
ALTER SCHEMA basejump OWNER TO {owner};
ALTER TYPE basejump.account_role OWNER TO {owner};
ALTER TABLE basejump.accounts OWNER TO {owner};
ALTER TABLE basejump.account_user OWNER TO {owner};
";

/// The persona users, the team account, and their memberships (idempotent).
/// The first persona is the account's primary owner.
fn persona_sql(account: &str, personas: &[Persona<'_>]) -> String {
    let users: Vec<String> = personas
        .iter()
        .map(|p| format!("('{}', '{}')", p.user, p.email))
        .collect();
    let memberships: Vec<String> = personas
        .iter()
        .map(|p| format!("('{GATE_ORG}', '{}', '{}')", p.user, p.role))
        .collect();
    let primary = personas.first().map_or("", |p| p.user);
    format!(
        "INSERT INTO auth.users (id, email) VALUES {users} \
         ON CONFLICT (id) DO NOTHING; \
         INSERT INTO basejump.accounts (id, name, slug, personal_account, primary_owner_user_id) \
           VALUES ('{GATE_ORG}', '{account}', '{slug}', false, '{primary}') \
         ON CONFLICT (id) DO NOTHING; \
         INSERT INTO basejump.account_user (account_id, user_id, account_role) VALUES {memberships} \
         ON CONFLICT (account_id, user_id) DO NOTHING;",
        users = users.join(", "),
        memberships = memberships.join(", "),
        slug = account.to_lowercase().replace(' ', "-"),
    )
}

/// Install the personas over an already-migrated database: when the band left
/// no BaseJump, the stand-in and a re-apply of the band files that read
/// BaseJump, then the users and memberships.
///
/// The ORDER matters: `0001_basejump_install.sql` drops the `basejump`
/// schema before installing the real one through `pg_tle`, so a stand-in
/// installed first would be dropped; and `0002`/`0004` create their BaseJump
/// readers (`resolve_user_org`, the role functions) only when the tables
/// exist, so they are re-applied over the stand-in.
pub async fn install_personas(
    db: &GateDb,
    scratch: &PgTarget,
    migrations_dir: &Path,
    account: &str,
    personas: &[Persona<'_>],
) -> Result<(), String> {
    let basejump = scalar(
        scratch,
        "SELECT coalesce(to_regclass('basejump.account_user')::text, '');",
    )
    .await?;
    if basejump.is_empty() {
        db.exec_as_admin(&PERSONA_STAND_IN.replace("{owner}", &format!("\"{}\"", scratch.user)))
            .await?;
        let mut readers: Vec<PathBuf> = fs::read_dir(migrations_dir)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                name.ends_with(".sql")
                    && !name.contains("basejump_install")
                    && fs::read_to_string(path).is_ok_and(|sql| sql.contains("basejump."))
            })
            .collect();
        readers.sort();
        for path in readers {
            let sql = fs::read_to_string(&path).map_err(|e| e.to_string())?;
            codegraph_ops::db::psql_exec(scratch, &sql)
                .await
                .map_err(|e| format!("re-applying {}: {e}", path.display()))?;
        }
    }
    db.exec_as_admin(&persona_sql(account, personas)).await
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
        }
    }
    out
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.iter().map(|b| b ^ byte).collect::<Vec<u8>>();
    let mut inner = Sha256::new();
    inner.update(pad(0x36));
    inner.update(message);
    let mut outer = Sha256::new();
    outer.update(pad(0x5c));
    outer.update(inner.finalize());
    outer.finalize().to_vec()
}

/// A GoTrue-shaped access token for `user` (HS256 over `secret`, one hour).
pub fn mint_jwt(secret: &str, user: &str) -> String {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|now| now.as_secs())
        .unwrap_or_default()
        + 3600;
    let header = base64url(br#"{"alg":"HS256","typ":"JWT"}"#);
    let claims = base64url(
        json!({ "sub": user, "aud": "authenticated", "role": "authenticated", "exp": exp })
            .to_string()
            .as_bytes(),
    );
    let signing_input = format!("{header}.{claims}");
    let signature = base64url(&hmac_sha256(secret.as_bytes(), signing_input.as_bytes()));
    format!("{signing_input}.{signature}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_minted_token_is_rfc7519_hs256() {
        // RFC 4231 test case 2 pins the HMAC.
        assert_eq!(
            base64url(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            base64url(&[
                0x5b, 0xdc, 0xc1, 0x46, 0xbf, 0x60, 0x75, 0x4e, 0x6a, 0x04, 0x24, 0x26, 0x08, 0x95,
                0x75, 0xc7, 0x5a, 0x00, 0x3f, 0x08, 0x9d, 0x27, 0x39, 0x83, 0x9d, 0xec, 0x58, 0xb9,
                0x64, 0xec, 0x38, 0x43
            ])
        );
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(mint_jwt("secret", GATE_ORG).split('.').count(), 3);
    }

    #[test]
    fn persona_sql_makes_the_first_persona_the_primary_owner() {
        let sql = persona_sql(
            "Gate Org",
            &[
                Persona {
                    user: "u1",
                    email: "a@x",
                    role: "owner",
                },
                Persona {
                    user: "u2",
                    email: "b@x",
                    role: "member",
                },
            ],
        );
        assert!(sql.contains("('u1', 'a@x'), ('u2', 'b@x')"), "{sql}");
        assert!(sql.contains("'gate-org', false, 'u1'"), "{sql}");
        assert!(
            sql.contains(&format!("('{GATE_ORG}', 'u2', 'member')")),
            "{sql}"
        );
    }
}
