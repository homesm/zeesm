//! Automatic device setup policy: after interview, apply the profile's bounded setup plan
//! (coordinator bindings and attribute reporting) through the shared operation path.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    /// Attempts per step before the plan is recorded incomplete; a later interview retries it.
    pub attempts: u8,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            attempts: 3,
        }
    }
}
pub const ATTEMPTS: std::ops::RangeInclusive<u8> = 1..=10;
impl Settings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            ATTEMPTS.contains(&self.attempts),
            "device_setup.attempts must be 1-10"
        );
        Ok(())
    }
}

/// Durable outcome of the last setup plan applied to a device.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, crate::held_bytes::Held)]
pub struct Record {
    /// `profile_id@version` whose plan was applied.
    pub profile: String,
    /// Every step succeeded (bindings confirmed by readback, reporting verified).
    pub complete: bool,
}

pub fn profile_key(profile: &crate::profiles::Profile) -> String {
    format!("{}@{}", profile.id, profile.version)
}

/// Retry delay after a failed attempt: 30 s, 60 s, 120 s ... capped at 10 minutes.
pub fn backoff(attempts: u8) -> std::time::Duration {
    std::time::Duration::from_secs((30u64 << attempts.saturating_sub(1).min(5)).min(600))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_and_backoff_are_bounded() {
        assert!(Settings::default().validate().is_ok());
        assert!(
            Settings {
                attempts: 0,
                ..Settings::default()
            }
            .validate()
            .is_err()
        );
        assert_eq!(backoff(1).as_secs(), 30);
        assert_eq!(backoff(2).as_secs(), 60);
        assert_eq!(backoff(10).as_secs(), 600);
    }
}
