//! How long a domain keeps the history of its finished background work
//! (issue #1145): `[domains.<domain>.retention]`.

use serde::Deserialize;
use serde::de::{self, Deserializer};

/// After how many days something is cleaned up. `None` keeps it for good
/// (`"never"` in the file).
pub type RetentionDays = Option<i32>;

/// The clean-up ages of one domain, each counted from when the work finished.
/// They cover its background operations and its webhook deliveries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionConfig {
    /// Clear the data the work was given: an operation's request body, and a
    /// delivered webhook's payload and response. The rest of the row stays.
    #[serde(deserialize_with = "days")]
    pub clear_input_after_days: RetentionDays,
    /// Delete the row of work that succeeded or was cancelled.
    #[serde(deserialize_with = "days")]
    pub delete_after_days: RetentionDays,
    /// Delete the row of work that failed.
    #[serde(deserialize_with = "days")]
    pub delete_failed_after_days: RetentionDays,
}

impl RetentionConfig {
    /// How long the status of finished work can be read, for the API document.
    pub fn describe(&self) -> String {
        let kept = |days: RetentionDays| match days {
            Some(1) => "1 day".to_string(),
            Some(days) => format!("{days} days"),
            None => "for good".to_string(),
        };
        let (done, failed) = (
            kept(self.delete_after_days),
            kept(self.delete_failed_after_days),
        );
        if done == failed {
            format!("A finished one is kept {done}.")
        } else {
            format!("A finished one is kept {done}, a failed one {failed}.")
        }
    }
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            clear_input_after_days: Some(7),
            delete_after_days: Some(30),
            delete_failed_after_days: Some(90),
        }
    }
}

/// A century: more is a mistake, and overflows a date.
const MAX_DAYS: i64 = 36_500;

fn days<'de, D: Deserializer<'de>>(deserializer: D) -> Result<RetentionDays, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        Days(i64),
        Word(String),
    }
    match Written::deserialize(deserializer) {
        Ok(Written::Days(days)) if (1..=MAX_DAYS).contains(&days) => Ok(Some(days as i32)),
        Ok(Written::Word(word)) if word == "never" => Ok(None),
        _ => Err(de::Error::custom(format!(
            "expected a number of days from 1 to {MAX_DAYS}, or \"never\""
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<RetentionConfig, toml::de::Error> {
        toml::from_str(text)
    }

    #[test]
    fn unset_ages_keep_their_defaults() {
        assert_eq!(parse("").unwrap(), RetentionConfig::default());
        let config = parse("delete_after_days = 10\nclear_input_after_days = \"never\"").unwrap();
        assert_eq!(config.clear_input_after_days, None);
        assert_eq!(config.delete_after_days, Some(10));
        assert_eq!(config.delete_failed_after_days, Some(90));
        assert_eq!(
            config.describe(),
            "A finished one is kept 10 days, a failed one 90 days."
        );
    }

    #[test]
    fn a_mistake_is_refused() {
        for text in [
            "delete_after_days = 0",
            "delete_after_days = -1",
            "delete_after_days = 40000",
            "delete_after_days = \"forever\"",
            "delete_after = 3",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
        let error = parse("delete_after_days = 0").unwrap_err().to_string();
        assert!(error.contains("\"never\""), "{error}");
    }
}
