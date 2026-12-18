//! Verifier KATs (issue #1097), compiled into a scratch crate by
//! `jwt_verify_tests.rs` next to the two rendered verifiers.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use jwt_verify_kat::{oidc, supabase};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const ISSUER: &str = "https://auth.example.test";
const PROJECT: &str = "404445741147226115";
const ZITADEL_SUB: &str = "404445741314998275";

fn fixture(name: &str) -> String {
    let dir = PathBuf::from(std::env::var("JWT_VERIFY_FIXTURES").expect("JWT_VERIFY_FIXTURES"));
    std::fs::read_to_string(dir.join(name)).expect("fixture")
}

fn jwk(name: &str) -> Value {
    let all: Value = serde_json::from_str(&fixture("jwks.json")).unwrap();
    all[name].clone()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

/// A JWKS server whose document can change, counting fetches.
struct Jwks {
    url: String,
    document: Arc<Mutex<Value>>,
    hits: Arc<AtomicUsize>,
}

async fn serve(keys: &[&str]) -> Jwks {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/oauth/v2/keys", listener.local_addr().unwrap());
    let document = Arc::new(Mutex::new(json!({ "keys": keys.iter().map(|k| jwk(k)).collect::<Vec<_>>() })));
    let hits = Arc::new(AtomicUsize::new(0));
    let (doc, count) = (document.clone(), hits.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let body = doc.lock().unwrap().to_string();
            count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    Jwks { url, document, hits }
}

fn sign(alg: Algorithm, kid: Option<&str>, key: &EncodingKey, claims: &Value) -> String {
    let mut header = Header::new(alg);
    header.kid = kid.map(str::to_string);
    encode(&header, claims, key).expect("sign")
}

fn rsa(name: &str) -> EncodingKey {
    EncodingKey::from_rsa_pem(fixture(&format!("{name}.pem")).as_bytes()).unwrap()
}

/// The claims a Zitadel user access token carries (S0 findings 1–5).
fn zitadel_claims() -> Value {
    json!({
        "iss": ISSUER,
        "aud": ["404445742858567683", PROJECT],
        "sub": ZITADEL_SUB,
        "client_id": "404445742858567683",
        "iat": now(),
        "exp": now() + 600,
        "urn:zitadel:iam:org:project:roles": { "owner": { "404445731651387395": "acme.localhost" } }
    })
}

fn oidc_settings(jwks: &Jwks) -> oidc::IdentitySettings {
    let url = jwks.url.clone();
    oidc::IdentitySettings::from_lookup(move |key| (key == "OIDC_JWKS_URL").then(|| url.clone()))
}

fn message(err: (axum::http::StatusCode, axum::Json<Value>)) -> String {
    assert_eq!(err.0, axum::http::StatusCode::UNAUTHORIZED);
    err.1 .0["error"]["message"].as_str().unwrap_or_default().to_string()
}

#[tokio::test]
async fn zitadel_token_verifies_by_kid_and_keeps_its_claims() {
    let jwks = serve(&["rsa_a", "rsa_b"]).await;
    let settings = oidc_settings(&jwks);
    let token = sign(Algorithm::RS256, Some("rsa_b"), &rsa("rsa_b"), &zitadel_claims());
    let verified = oidc::verify_token(&settings, &token, "unused").await.expect("verifies");
    assert_eq!(verified.issuer, ISSUER);
    assert_eq!(verified.subject, ZITADEL_SUB);
    assert_eq!(
        verified.claims["urn:zitadel:iam:org:project:roles"]["owner"]["404445731651387395"],
        "acme.localhost"
    );
}

#[tokio::test]
async fn the_jwks_is_fetched_once_while_cached() {
    let jwks = serve(&["rsa_a"]).await;
    let settings = oidc_settings(&jwks);
    for _ in 0..3 {
        let token = sign(Algorithm::RS256, Some("rsa_a"), &rsa("rsa_a"), &zitadel_claims());
        oidc::verify_token(&settings, &token, "").await.expect("verifies");
    }
    assert_eq!(jwks.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_unknown_kid_refetches_once_after_a_rotation() {
    let jwks = serve(&["rsa_a"]).await;
    let settings = oidc_settings(&jwks);
    let first = sign(Algorithm::RS256, Some("rsa_a"), &rsa("rsa_a"), &zitadel_claims());
    oidc::verify_token(&settings, &first, "").await.expect("verifies");
    // The provider rotates: the cached document lacks the new key.
    *jwks.document.lock().unwrap() = json!({ "keys": [jwk("rsa_a"), jwk("rsa_b")] });
    let rotated = sign(Algorithm::RS256, Some("rsa_b"), &rsa("rsa_b"), &zitadel_claims());
    oidc::verify_token(&settings, &rotated, "").await.expect("verifies after refetch");
    assert_eq!(jwks.hits.load(Ordering::SeqCst), 2);
    // A kid nobody publishes is refused after the one refetch.
    let unknown = sign(Algorithm::RS256, Some("nobody"), &rsa("rsa_a"), &zitadel_claims());
    let err = message(oidc::verify_token(&settings, &unknown, "").await.unwrap_err());
    assert!(err.contains("No matching JWKS key"), "{err}");
}

#[tokio::test]
async fn audience_issuer_expiry_and_signature_are_checked() {
    let jwks = serve(&["rsa_a", "rsa_b"]).await;
    let settings = oidc_settings(&jwks);
    let mut claims = zitadel_claims();
    claims["aud"] = json!(["someone-else"]);
    let token = sign(Algorithm::RS256, Some("rsa_a"), &rsa("rsa_a"), &claims);
    assert!(message(oidc::verify_token(&settings, &token, "").await.unwrap_err()).contains("Invalid JWT"));

    let mut claims = zitadel_claims();
    claims["iss"] = json!("https://evil.example.test");
    let token = sign(Algorithm::RS256, Some("rsa_a"), &rsa("rsa_a"), &claims);
    assert!(message(oidc::verify_token(&settings, &token, "").await.unwrap_err()).contains("Invalid JWT"));

    let mut claims = zitadel_claims();
    claims.as_object_mut().unwrap().remove("iss");
    let token = sign(Algorithm::RS256, Some("rsa_a"), &rsa("rsa_a"), &claims);
    assert!(message(oidc::verify_token(&settings, &token, "").await.unwrap_err()).contains("Invalid JWT"));

    let mut claims = zitadel_claims();
    claims["exp"] = json!(now() - 3600);
    let token = sign(Algorithm::RS256, Some("rsa_a"), &rsa("rsa_a"), &claims);
    assert!(message(oidc::verify_token(&settings, &token, "").await.unwrap_err()).contains("Invalid JWT"));

    // Signed by key B but naming key A: the signature does not verify.
    let token = sign(Algorithm::RS256, Some("rsa_a"), &rsa("rsa_b"), &zitadel_claims());
    assert!(message(oidc::verify_token(&settings, &token, "").await.unwrap_err()).contains("Invalid JWT"));
}

#[tokio::test]
async fn opaque_tokens_and_disallowed_algorithms_are_refused_by_name() {
    let jwks = serve(&["rsa_a"]).await;
    let settings = oidc_settings(&jwks);
    let jwe = "eyJhbGciOiJBMjU2R0NNS1ciLCJlbmMiOiJBMjU2R0NNIn0.a.b.c.d";
    assert!(message(oidc::verify_token(&settings, jwe, "").await.unwrap_err())
        .contains("Opaque access tokens are not supported"));
    // An OIDC provider never signs with the app's shared secret.
    let hs = sign(Algorithm::HS256, None, &EncodingKey::from_secret(b"secret").unwrap(), &zitadel_claims());
    assert!(message(oidc::verify_token(&settings, &hs, "secret").await.unwrap_err())
        .contains("Unsupported JWT algorithm"));
    assert_eq!(jwks.hits.load(Ordering::SeqCst), 0, "refused before any key fetch");
}

#[tokio::test]
async fn supabase_hs256_needs_the_authenticated_audience() {
    let settings = supabase::IdentitySettings::from_lookup(|_| None);
    let user = "6f1c4a52-1d2e-4b7a-9a3c-2f8e1b0c9d11";
    let claims = json!({ "sub": user, "aud": "authenticated", "role": "authenticated", "exp": now() + 600 });
    let token = sign(Algorithm::HS256, None, &EncodingKey::from_secret(b"super-secret").unwrap(), &claims);
    let verified = supabase::verify_token(&settings, &token, "super-secret").await.expect("verifies");
    assert_eq!(verified.issuer, "supabase");
    assert_eq!(verified.subject, user);

    let wrong = sign(Algorithm::HS256, None, &EncodingKey::from_secret(b"other").unwrap(), &claims);
    assert!(message(supabase::verify_token(&settings, &wrong, "super-secret").await.unwrap_err())
        .contains("Invalid JWT"));
    let no_aud = json!({ "sub": user, "exp": now() + 600 });
    let token = sign(Algorithm::HS256, None, &EncodingKey::from_secret(b"super-secret").unwrap(), &no_aud);
    assert!(supabase::verify_token(&settings, &token, "super-secret").await.is_err());
}

#[tokio::test]
async fn supabase_asymmetric_keys_come_from_the_gotrue_jwks() {
    let jwks = serve(&["ec", "rsa_a"]).await;
    // GoTrue publishes at {SUPABASE_URL}/auth/v1/.well-known/jwks.json; the
    // stub answers every path, so point SUPABASE_URL at it.
    let base = jwks.url.trim_end_matches("/oauth/v2/keys").to_string();
    let settings =
        supabase::IdentitySettings::from_lookup(move |key| (key == "SUPABASE_URL").then(|| base.clone()));
    assert!(settings.jwks_url.as_deref().unwrap().ends_with("/auth/v1/.well-known/jwks.json"));
    let claims = json!({ "sub": "6f1c4a52-1d2e-4b7a-9a3c-2f8e1b0c9d11", "aud": "authenticated", "exp": now() + 600 });
    let ec = EncodingKey::from_ec_pem(fixture("ec.pem").as_bytes()).unwrap();
    let token = sign(Algorithm::ES256, Some("ec"), &ec, &claims);
    supabase::verify_token(&settings, &token, "").await.expect("ES256 verifies");
    let token = sign(Algorithm::RS256, Some("rsa_a"), &rsa("rsa_a"), &claims);
    supabase::verify_token(&settings, &token, "").await.expect("RS256 verifies");
}
