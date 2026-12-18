//! `[identity]` — the OpenID Connect provider settings (issue #1097).
//!
//! Read only when the profile selects `identity_provider = "oidc"`. Secrets
//! never go here; the runtime may override the issuer, audience and JWKS URL
//! with `OIDC_ISSUER`, `OIDC_AUDIENCE` (comma-separated) and `OIDC_JWKS_URL`.

use serde::Deserialize;

/// Signing algorithms the generated verifier can check.
pub const SUPPORTED_ALGORITHMS: &[&str] = &["RS256", "RS384", "RS512", "ES256", "ES384"];

/// Default JWKS cache lifetime.
pub const DEFAULT_JWKS_TTL_SECS: u64 = 300;

/// `[identity]` in domains.toml.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IdentityConfig {
    /// A named preset filling provider defaults. Today: `"zitadel"`.
    pub preset: Option<String>,
    /// The token issuer (`iss`), compared exactly.
    pub issuer: String,
    /// Accepted audiences (`aud`); a token must name at least one. For
    /// Zitadel, the project id.
    pub audience: Vec<String>,
    /// The JWKS document URL. Defaults from the preset.
    pub jwks_url: Option<String>,
    /// Accepted signing algorithms. Defaults from the preset, else RS256.
    pub algorithms: Vec<String>,
    /// JWKS cache lifetime in seconds (default 300).
    pub jwks_ttl_secs: Option<u64>,
}

impl IdentityConfig {
    /// The preset this table names, validated.
    fn preset(&self) -> Result<Option<IdentityPreset>, String> {
        match self.preset.as_deref() {
            None => Ok(None),
            Some("zitadel") => Ok(Some(IdentityPreset::Zitadel)),
            Some(other) => Err(format!(
                "[identity] preset \"{other}\" is unknown; expected \"zitadel\""
            )),
        }
    }

    /// The JWKS URL after the preset is applied.
    pub fn resolved_jwks_url(&self) -> Result<String, String> {
        if let Some(url) = &self.jwks_url {
            return Ok(url.clone());
        }
        match self.preset()? {
            Some(IdentityPreset::Zitadel) => Ok(format!(
                "{}/oauth/v2/keys",
                self.issuer.trim_end_matches('/')
            )),
            None => Err("[identity] needs `jwks_url` (or a `preset`)".to_string()),
        }
    }

    /// The accepted algorithms after the preset is applied.
    pub fn resolved_algorithms(&self) -> Result<Vec<String>, String> {
        self.preset()?;
        let algs = if self.algorithms.is_empty() {
            vec!["RS256".to_string()]
        } else {
            self.algorithms.clone()
        };
        if let Some(bad) = algs
            .iter()
            .find(|a| !SUPPORTED_ALGORITHMS.contains(&a.as_str()))
        {
            return Err(format!(
                "[identity] algorithm \"{bad}\" is not supported; expected one of {}",
                SUPPORTED_ALGORITHMS.join(", ")
            ));
        }
        Ok(algs)
    }

    /// The JWKS cache lifetime in seconds.
    pub fn resolved_jwks_ttl_secs(&self) -> u64 {
        self.jwks_ttl_secs.unwrap_or(DEFAULT_JWKS_TTL_SECS)
    }

    /// Every check the table can make on its own.
    pub fn validate(&self) -> Result<(), String> {
        self.resolved_jwks_url()?;
        self.resolved_algorithms()?;
        if self.jwks_ttl_secs == Some(0) {
            return Err("[identity] jwks_ttl_secs must be greater than 0".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdentityPreset {
    Zitadel,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> IdentityConfig {
        toml::from_str(s).expect("identity table")
    }

    #[test]
    fn zitadel_preset_fills_the_jwks_url_and_rs256() {
        let c = parse(
            "preset = \"zitadel\"\nissuer = \"https://auth.example.com/\"\naudience = [\"1\"]",
        );
        assert_eq!(
            c.resolved_jwks_url().unwrap(),
            "https://auth.example.com/oauth/v2/keys"
        );
        assert_eq!(c.resolved_algorithms().unwrap(), vec!["RS256"]);
        assert_eq!(c.resolved_jwks_ttl_secs(), 300);
        assert!(c.validate().is_ok());
    }

    #[test]
    fn explicit_values_win_and_are_checked() {
        let c = parse(
            "issuer = \"https://i\"\naudience = [\"a\"]\njwks_url = \"https://k\"\n\
             algorithms = [\"ES256\"]\njwks_ttl_secs = 60",
        );
        assert_eq!(c.resolved_jwks_url().unwrap(), "https://k");
        assert_eq!(c.resolved_algorithms().unwrap(), vec!["ES256"]);
        assert_eq!(c.resolved_jwks_ttl_secs(), 60);
    }

    #[test]
    fn refusals_name_the_problem() {
        assert!(
            parse("issuer = \"https://i\"")
                .validate()
                .unwrap_err()
                .contains("jwks_url")
        );
        assert!(
            parse("preset = \"keycloak\"")
                .validate()
                .unwrap_err()
                .contains("keycloak")
        );
        assert!(
            parse("jwks_url = \"x\"\nalgorithms = [\"HS256\"]")
                .validate()
                .unwrap_err()
                .contains("HS256")
        );
        assert!(
            parse("jwks_url = \"x\"\njwks_ttl_secs = 0")
                .validate()
                .is_err()
        );
        assert!(toml::from_str::<IdentityConfig>("issuer = \"x\"\nclient_secret = \"s\"").is_err());
    }
}
