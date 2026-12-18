//! Identity and tenancy providers (issue #1097, ADR 0002).
//!
//! Two strict `[features]` keys pick who authenticates a request and where
//! its organization and role come from:
//!
//! ```toml
//! identity_provider = "supabase"   # "supabase" (default) | "oidc"
//! tenancy_provider  = "basejump"   # "basejump" (default) | "directory" | "claims"
//! ```
//!
//! Every combination produces the same session bundle (`AuthInfo` + the
//! `app.*` variables), so RLS and every authorization gate are unchanged.
//! The defaults reproduce the pre-#1097 behaviour.

use std::fmt;

use codegraph_config::IdentityConfig;

use super::api_key_authz::ApiKeyMode;
use crate::error::{Error, Result};

/// Who signs the bearer tokens the generated API accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityProvider {
    /// Supabase Auth (GoTrue): HS256 with `SUPABASE_JWT_SECRET`, or
    /// ES256/RS256 keys from the GoTrue JWKS; audience `authenticated`.
    #[default]
    Supabase,
    /// A generic OpenID Connect provider (Zitadel is a preset): keys from a
    /// JWKS URL, the configured issuer and audience.
    Oidc,
}

impl IdentityProvider {
    pub fn from_config(s: &str) -> Result<Self> {
        match s {
            "supabase" => Ok(Self::Supabase),
            "oidc" => Ok(Self::Oidc),
            other => Err(Error::Config(format!(
                "unknown identity_provider \"{other}\" in profile features; expected \
                 \"supabase\" (default) or \"oidc\""
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Supabase => "supabase",
            Self::Oidc => "oidc",
        }
    }

    /// The issuer recorded in `platform.user_identity` for this provider.
    pub fn is_oidc(&self) -> bool {
        matches!(self, Self::Oidc)
    }
}

impl fmt::Display for IdentityProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a session's organization memberships and roles live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TenancyProvider {
    /// BaseJump accounts and memberships (`basejump.account_user`).
    #[default]
    Basejump,
    /// Codegraph-owned `platform.tenant` / `platform.tenant_membership`.
    Directory,
    /// Organization and role read from token claims (slice S6; refused).
    Claims,
}

impl TenancyProvider {
    pub fn from_config(s: &str) -> Result<Self> {
        match s {
            "basejump" => Ok(Self::Basejump),
            "directory" => Ok(Self::Directory),
            "claims" => Ok(Self::Claims),
            other => Err(Error::Config(format!(
                "unknown tenancy_provider \"{other}\" in profile features; expected \
                 \"basejump\" (default), \"directory\" or \"claims\""
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Basejump => "basejump",
            Self::Directory => "directory",
            Self::Claims => "claims",
        }
    }

    pub fn is_directory(&self) -> bool {
        matches!(self, Self::Directory)
    }
}

impl fmt::Display for TenancyProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The resolved identity and tenancy configuration of a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub struct IdentityTenancy {
    pub identity: IdentityProvider,
    pub tenancy: TenancyProvider,
}

impl IdentityTenancy {
    /// Parse the two `[features]` keys (absent keys take their defaults) and
    /// refuse the combinations no generated plane can serve.
    pub fn from_features(features: &toml::Table) -> Result<Self> {
        let identity = match features.get("identity_provider") {
            Some(v) => IdentityProvider::from_config(v.as_str().ok_or_else(|| {
                Error::Config("feature \"identity_provider\" must be a string".to_string())
            })?)?,
            None => IdentityProvider::default(),
        };
        let tenancy = match features.get("tenancy_provider") {
            Some(v) => TenancyProvider::from_config(v.as_str().ok_or_else(|| {
                Error::Config("feature \"tenancy_provider\" must be a string".to_string())
            })?)?,
            None => TenancyProvider::default(),
        };
        let resolved = Self { identity, tenancy };
        resolved.check_matrix()?;
        Ok(resolved)
    }

    /// The provider matrix (ADR 0002 D2): `supabase × {basejump, directory}`
    /// and `oidc × {directory, claims}`; `claims` is not built yet.
    pub fn check_matrix(&self) -> Result<()> {
        match (self.identity, self.tenancy) {
            (_, TenancyProvider::Claims) => Err(Error::Config(
                "tenancy_provider = \"claims\" is not available yet (issue #1097 slice S6); \
                 use \"directory\""
                    .to_string(),
            )),
            (IdentityProvider::Oidc, TenancyProvider::Basejump) => Err(Error::Config(
                "identity_provider = \"oidc\" cannot use tenancy_provider = \"basejump\": \
                 BaseJump memberships are keyed on Supabase's auth.users; set \
                 tenancy_provider = \"directory\""
                    .to_string(),
            )),
            _ => Ok(()),
        }
    }

    /// Refusals that need other `[features]` values (run after every key is
    /// parsed).
    pub fn check_features(
        &self,
        api_key_mode: ApiKeyMode,
        case_workflows_preview: bool,
    ) -> Result<()> {
        if self.identity.is_oidc() && case_workflows_preview {
            return Err(Error::Config(
                "identity_provider = \"oidc\" cannot be combined with case_workflows_preview: \
                 the cases Workflows worker verifies HS256 Supabase tokens only (issue #1097 \
                 follow-up)"
                    .to_string(),
            ));
        }
        if !matches!(self.tenancy, TenancyProvider::Basejump) && api_key_mode.has_delegated_keys() {
            return Err(Error::Config(format!(
                "api_key_mode = \"{api_key_mode}\" requires tenancy_provider = \"basejump\": a \
                 delegated key resolves its creator's role through BaseJump (issue #1097 slice S5)"
            )));
        }
        Ok(())
    }

    /// Check the `domains.toml [identity]` table against the providers.
    pub fn check_identity_config(&self, config: Option<&IdentityConfig>) -> Result<()> {
        match (self.identity, config) {
            (IdentityProvider::Supabase, Some(_)) => Err(Error::Config(
                "domains.toml has an [identity] table but identity_provider is \"supabase\"; \
                 remove the table or set identity_provider = \"oidc\""
                    .to_string(),
            )),
            (IdentityProvider::Oidc, None) => Err(Error::Config(
                "identity_provider = \"oidc\" needs an [identity] table in domains.toml with \
                 `issuer` and `audience`"
                    .to_string(),
            )),
            (IdentityProvider::Oidc, Some(c)) => {
                if c.issuer.trim().is_empty() {
                    return Err(Error::Config(
                        "[identity] issuer must not be empty".to_string(),
                    ));
                }
                if c.audience.is_empty() {
                    return Err(Error::Config(
                        "[identity] audience must name at least one audience (for Zitadel, \
                         the project id)"
                            .to_string(),
                    ));
                }
                Ok(())
            }
            (IdentityProvider::Supabase, None) => Ok(()),
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn features(s: &str) -> toml::Table {
        toml::from_str(s).expect("toml")
    }

    #[test]
    fn defaults_are_supabase_and_basejump() {
        let r = IdentityTenancy::from_features(&features("")).unwrap();
        assert!(r.is_default());
        assert_eq!(r.identity.as_str(), "supabase");
        assert_eq!(r.tenancy.as_str(), "basejump");
    }

    #[test]
    fn oidc_with_directory_parses() {
        let r = IdentityTenancy::from_features(&features(
            "identity_provider = \"oidc\"\ntenancy_provider = \"directory\"",
        ))
        .unwrap();
        assert_eq!(r.identity, IdentityProvider::Oidc);
        assert_eq!(r.tenancy, TenancyProvider::Directory);
    }

    #[test]
    fn unknown_and_non_string_values_are_refused() {
        for (src, needle) in [
            (
                "identity_provider = \"zitadel\"",
                "unknown identity_provider \"zitadel\"",
            ),
            (
                "tenancy_provider = \"orgs\"",
                "unknown tenancy_provider \"orgs\"",
            ),
            ("identity_provider = true", "must be a string"),
        ] {
            let err = IdentityTenancy::from_features(&features(src))
                .unwrap_err()
                .to_string();
            assert!(err.contains(needle), "{src}: {err}");
        }
    }

    #[test]
    fn matrix_refusals_name_the_fix() {
        let err = IdentityTenancy::from_features(&features("identity_provider = \"oidc\""))
            .unwrap_err()
            .to_string();
        assert!(err.contains("tenancy_provider = \"directory\""), "{err}");
        let err = IdentityTenancy::from_features(&features(
            "identity_provider = \"oidc\"\ntenancy_provider = \"claims\"",
        ))
        .unwrap_err()
        .to_string();
        assert!(err.contains("S6"), "{err}");
    }

    #[test]
    fn cross_feature_refusals() {
        let oidc = IdentityTenancy {
            identity: IdentityProvider::Oidc,
            tenancy: TenancyProvider::Directory,
        };
        assert!(oidc.check_features(ApiKeyMode::Bypass, true).is_err());
        assert!(oidc.check_features(ApiKeyMode::Delegated, false).is_err());
        assert!(oidc.check_features(ApiKeyMode::Agent, false).is_ok());
        let supabase_directory = IdentityTenancy {
            identity: IdentityProvider::Supabase,
            tenancy: TenancyProvider::Directory,
        };
        assert!(
            supabase_directory
                .check_features(ApiKeyMode::PerKey, false)
                .is_err()
        );
        assert!(
            IdentityTenancy::default()
                .check_features(ApiKeyMode::PerKey, true)
                .is_ok()
        );
    }

    #[test]
    fn identity_table_must_match_the_provider() {
        let oidc = IdentityTenancy {
            identity: IdentityProvider::Oidc,
            tenancy: TenancyProvider::Directory,
        };
        assert!(oidc.check_identity_config(None).is_err());
        let cfg = IdentityConfig {
            issuer: "https://auth.example.com".into(),
            audience: vec!["404445741147226115".into()],
            ..IdentityConfig::default()
        };
        assert!(oidc.check_identity_config(Some(&cfg)).is_ok());
        let no_aud = IdentityConfig {
            issuer: "https://auth.example.com".into(),
            ..IdentityConfig::default()
        };
        assert!(oidc.check_identity_config(Some(&no_aud)).is_err());
        assert!(
            IdentityTenancy::default()
                .check_identity_config(Some(&cfg))
                .is_err()
        );
        assert!(
            IdentityTenancy::default()
                .check_identity_config(None)
                .is_ok()
        );
    }
}
