Test-only signing keys for `jwt_verify_tests.rs` (issue #1097). They sign
tokens inside the test and never leave it; `jwks.json` holds the public halves.
Regenerate with `openssl genpkey` (RSA 2048 ×2, EC P-256) and recompute the JWKs.
