//! API-key authorization modes (issue #635).
//!
//! The #635 decision brief asks "what is an API key to the actor policy?".
//! Instead of carving one answer into every generated app, each open
//! question is a strict `[features]` key, and every accepted value is a
//! complete generated mode with its own gates:
//!
//! ```toml
//! api_key_mode = "bypass"            # "bypass" | "agent" | "delegated" | "per_key"
//! unmodified_grants = "any"          # "any" | "human" | "agent"
//! session_kind_planes = ["handler"]  # "handler" [, "rls"]
//! ```
//!
//! The defaults reproduce the pre-#635 output byte for byte. Slice 2
//! (issue #857): `delegated` keys act as the user who minted them (the
//! creator's CURRENT org role, a `human` session); `per_key` stamps each key
//! at mint time as an `agent` principal or a `human` (delegated) credential.
//! Slice 3: the `rls` plane adds the session-kind predicate to the
//! policy-derived RLS (`rls_from_policy`), one policy per (capability, kind).

use std::fmt;

use codegraph_core::types::GrantSessionKind;

use crate::error::{Error, Result};

/// What an API-key session is to the actor-policy gates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyMode {
    /// Today's documented v1 semantics: key sessions skip the capability,
    /// separation-of-duty and grant `when` checks (scope + tenancy RLS and
    /// the op-level `when` still apply).
    #[default]
    Bypass,
    /// A key session is an `agent` principal: grants admitting agent
    /// sessions authorize it, human-only grants deny it, and separation of
    /// duty + grant `when`s evaluate.
    Agent,
    /// A key session acts as the user who minted it (issue #857): the
    /// creator's CURRENT org role, a `human` session. A key with no
    /// (member) creator is refused with 401.
    Delegated,
    /// Each key is stamped at mint time (issue #857): `agent` keys are agent
    /// principals (the `agent` mode arm), `human` keys are delegated.
    PerKey,
}

impl ApiKeyMode {
    /// Parse the `api_key_mode` feature value.
    pub fn from_config(s: &str) -> Result<Self> {
        match s {
            "bypass" => Ok(Self::Bypass),
            "agent" => Ok(Self::Agent),
            "delegated" => Ok(Self::Delegated),
            "per_key" => Ok(Self::PerKey),
            other => Err(Error::Config(format!(
                "unknown api_key_mode \"{other}\" in profile features; expected \
                 \"bypass\" (default), \"agent\", \"delegated\" or \"per_key\""
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bypass => "bypass",
            Self::Agent => "agent",
            Self::Delegated => "delegated",
            Self::PerKey => "per_key",
        }
    }

    /// Whether key sessions skip the actor-policy gates (`bypass`).
    pub fn keys_bypass(&self) -> bool {
        matches!(self, Self::Bypass)
    }

    /// Whether some key sessions are AGENT principals carrying the
    /// `"api_key"` role — the handler renders an agent arm for them.
    pub fn has_agent_keys(&self) -> bool {
        matches!(self, Self::Agent | Self::PerKey)
    }

    /// Whether some key sessions act as their creator (a human session with
    /// the creator's org role) — needs the key-kind migration + middleware.
    pub fn has_delegated_keys(&self) -> bool {
        matches!(self, Self::Delegated | Self::PerKey)
    }
}

impl fmt::Display for ApiKeyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The resolved API-key authorization configuration of a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub struct ApiKeyAuthz {
    /// `api_key_mode`.
    pub mode: ApiKeyMode,
    /// `unmodified_grants`: which session kind a grant WITHOUT a
    /// `human`/`agent` modifier admits. `Any` (default) = every kind.
    pub unmodified_grants: GrantSessionKind,
    /// `session_kind_planes` contains `"rls"` (issue #857 slice 3): the
    /// policy-derived RLS carries the session-kind predicate.
    pub rls_plane: bool,
}

impl ApiKeyAuthz {
    /// Parse the three `[features]` keys. Absent keys take their defaults.
    pub fn from_features(features: &toml::Table) -> Result<Self> {
        let mode = match features.get("api_key_mode") {
            Some(v) => ApiKeyMode::from_config(v.as_str().ok_or_else(|| {
                Error::Config("feature \"api_key_mode\" must be a string".to_string())
            })?)?,
            None => ApiKeyMode::default(),
        };
        let unmodified_grants = match features.get("unmodified_grants") {
            Some(v) => parse_unmodified(v.as_str().ok_or_else(|| {
                Error::Config("feature \"unmodified_grants\" must be a string".to_string())
            })?)?,
            None => GrantSessionKind::Any,
        };
        let rls_plane = match features.get("session_kind_planes") {
            Some(v) => parse_planes(v)?,
            None => false,
        };
        if rls_plane
            && !features
                .get("rls_from_policy")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false)
        {
            return Err(Error::Config(
                "session_kind_planes \"rls\" requires rls_from_policy = true (the \
                 session-kind predicate rides the policy-derived RLS migration)"
                    .to_string(),
            ));
        }
        Ok(Self {
            mode,
            unmodified_grants,
            rls_plane,
        })
    }

    /// The session kind a grant admits once `unmodified_grants` is applied
    /// (the ONLY place the default is applied).
    pub fn effective_kind(&self, authored: GrantSessionKind) -> GrantSessionKind {
        if authored.is_any() {
            self.unmodified_grants
        } else {
            authored
        }
    }

    /// Whether a grant authored with `authored` admits a session of
    /// `session` kind (`Human` or `Agent`).
    pub fn admits(&self, authored: GrantSessionKind, session: GrantSessionKind) -> bool {
        let kind = self.effective_kind(authored);
        kind.is_any() || kind == session
    }

    /// Whether the request bundle sets `app.session_kind`: any non-bypass
    /// mode (the handler + role gate read it) or the `rls` plane.
    pub fn sets_session_kind(&self) -> bool {
        !self.mode.keys_bypass() || self.rls_plane
    }

    /// Whether this is the pre-#635 configuration (byte-identical output).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn parse_unmodified(s: &str) -> Result<GrantSessionKind> {
    match s {
        "any" => Ok(GrantSessionKind::Any),
        "human" => Ok(GrantSessionKind::Human),
        "agent" => Ok(GrantSessionKind::Agent),
        other => Err(Error::Config(format!(
            "unknown unmodified_grants \"{other}\" in profile features; expected \
             \"any\" (default), \"human\" or \"agent\""
        ))),
    }
}

/// Parse `session_kind_planes`; returns whether `"rls"` is listed.
fn parse_planes(v: &toml::Value) -> Result<bool> {
    let arr = v.as_array().ok_or_else(|| {
        Error::Config("feature \"session_kind_planes\" must be an array of strings".to_string())
    })?;
    let mut handler = false;
    let mut rls = false;
    for item in arr {
        match item.as_str() {
            Some("handler") => handler = true,
            Some("rls") => rls = true,
            Some(other) => {
                return Err(Error::Config(format!(
                    "unknown session_kind_planes entry \"{other}\"; expected \"handler\" or \"rls\""
                )));
            }
            None => {
                return Err(Error::Config(
                    "feature \"session_kind_planes\" must be an array of strings".to_string(),
                ));
            }
        }
    }
    if !handler {
        return Err(Error::Config(
            "session_kind_planes must include \"handler\" (the HTTP handler is the \
             session-kind enforcement plane)"
                .to_string(),
        ));
    }
    Ok(rls)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Result<ApiKeyAuthz> {
        ApiKeyAuthz::from_features(&src.parse::<toml::Table>().unwrap())
    }

    fn err(src: &str) -> String {
        parse(src).unwrap_err().to_string()
    }

    #[test]
    fn defaults_are_bypass_and_any() {
        let a = parse("").unwrap();
        assert!(a.is_default());
        assert_eq!(a.mode, ApiKeyMode::Bypass);
        assert_eq!(a.unmodified_grants, GrantSessionKind::Any);
    }

    #[test]
    fn accepted_values_parse() {
        let a = parse(
            "api_key_mode = \"agent\"\nunmodified_grants = \"human\"\nsession_kind_planes = [\"handler\"]",
        )
        .unwrap();
        assert_eq!(a.mode, ApiKeyMode::Agent);
        assert_eq!(a.unmodified_grants, GrantSessionKind::Human);
        assert!(!a.is_default());
        assert_eq!(
            parse("unmodified_grants = \"agent\"")
                .unwrap()
                .unmodified_grants,
            GrantSessionKind::Agent
        );
    }

    #[test]
    fn slice_two_and_three_values_parse() {
        // Issue #857: the formerly reserved values are accepted modes.
        assert_eq!(
            parse("api_key_mode = \"delegated\"").unwrap().mode,
            ApiKeyMode::Delegated
        );
        let per_key = parse("api_key_mode = \"per_key\"").unwrap();
        assert_eq!(per_key.mode, ApiKeyMode::PerKey);
        assert!(per_key.mode.has_agent_keys() && per_key.mode.has_delegated_keys());
        assert!(!ApiKeyMode::Delegated.has_agent_keys());
        assert!(per_key.sets_session_kind());

        let rls =
            parse("rls_from_policy = true\nsession_kind_planes = [\"handler\", \"rls\"]").unwrap();
        assert!(rls.rls_plane && rls.mode.keys_bypass() && rls.sets_session_kind());
        // The rls plane rides the policy-derived RLS migration.
        let e = err("session_kind_planes = [\"handler\", \"rls\"]");
        assert!(e.contains("requires rls_from_policy"), "{e}");
    }

    #[test]
    fn unknown_and_mistyped_values_are_hard_errors() {
        assert!(err("api_key_mode = \"admin\"").contains("unknown api_key_mode"));
        assert!(err("api_key_mode = true").contains("must be a string"));
        assert!(err("unmodified_grants = \"robot\"").contains("unknown unmodified_grants"));
        assert!(err("unmodified_grants = 1").contains("must be a string"));
        assert!(err("session_kind_planes = \"handler\"").contains("must be an array"));
        assert!(err("session_kind_planes = [\"db\"]").contains("unknown session_kind_planes"));
        assert!(err("session_kind_planes = []").contains("must include"));
    }

    #[test]
    fn admission_applies_the_unmodified_default_only_to_unmodified_grants() {
        use GrantSessionKind::{Agent, Any, Human};
        let any = ApiKeyAuthz::default();
        assert!(any.admits(Any, Human) && any.admits(Any, Agent));
        assert!(any.admits(Human, Human) && !any.admits(Human, Agent));
        assert!(any.admits(Agent, Agent) && !any.admits(Agent, Human));

        let human = ApiKeyAuthz {
            mode: ApiKeyMode::Agent,
            unmodified_grants: Human,
            rls_plane: false,
        };
        assert!(human.admits(Any, Human) && !human.admits(Any, Agent));
        // An authored modifier always wins over the default.
        assert!(human.admits(Agent, Agent) && !human.admits(Agent, Human));
    }
}
