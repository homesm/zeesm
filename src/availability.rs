//! Device availability policy: active (mains) and passive (battery) timeouts with bounded
//! pings, and each device's own override. Pure decisions here; the application actor owns
//! timing state and radio work.
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    /// Mains-powered devices: unavailable after this silence, pinged before it elapses.
    pub active_timeout_seconds: u64,
    /// Battery devices sleep; they are never pinged and only time out after this silence.
    pub passive_timeout_seconds: u64,
    pub ping: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            active_timeout_seconds: 600,
            passive_timeout_seconds: 90_000,
            ping: true,
        }
    }
}
pub const ACTIVE_TIMEOUT_SECONDS: std::ops::RangeInclusive<u64> = 60..=86_400;
pub const PASSIVE_TIMEOUT_SECONDS: std::ops::RangeInclusive<u64> = 600..=604_800;
impl Settings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            ACTIVE_TIMEOUT_SECONDS.contains(&self.active_timeout_seconds)
                && PASSIVE_TIMEOUT_SECONDS.contains(&self.passive_timeout_seconds),
            "availability timeouts must be 60-86400 s (active) and 600-604800 s (passive)"
        );
        Ok(())
    }
    /// The rule one device follows: `passive` (battery-powered) devices use the passive
    /// timeout and are not pinged, unless the device's own settings say otherwise.
    pub fn policy(&self, passive: bool, own: Option<&Override>) -> Policy {
        let own = own.copied().unwrap_or_default();
        Policy {
            tracked: own.tracked.unwrap_or(self.enabled),
            timeout: Duration::from_secs(own.timeout_seconds.unwrap_or(if passive {
                self.passive_timeout_seconds
            } else {
                self.active_timeout_seconds
            })),
            ping: own.ping.unwrap_or(!passive && self.ping),
        }
    }
}

/// One device's own availability settings (`availability_settings` on the device); a setting
/// it leaves out follows the gateway's `[availability]` section.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, crate::held_bytes::Held,
)]
#[serde(deny_unknown_fields)]
pub struct Override {
    /// False: silence never makes the device offline; true: it does, also while the gateway
    /// setting is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracked: Option<bool>,
    /// The silence after which the device is offline, in place of the gateway's active or
    /// passive timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// True: the device is read before it times out, also when it reports a battery (it
    /// listens all the time); false: it is never read for availability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ping: Option<bool>,
}
/// A device's own timeout: one minute to one week.
pub const DEVICE_TIMEOUT_SECONDS: std::ops::RangeInclusive<u64> = 60..=604_800;
impl Override {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        if self
            .timeout_seconds
            .is_some_and(|t| !DEVICE_TIMEOUT_SECONDS.contains(&t))
        {
            return Err("a device's availability timeout must be 60-604800 seconds");
        }
        Ok(())
    }
}
/// The availability rule one device follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub tracked: bool,
    pub timeout: Duration,
    pub ping: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Keep,
    Ping,
    Unavailable,
}
/// Decide one online device's next step from its silence and last ping.
pub fn decide(policy: &Policy, silent: Duration, since_ping: Option<Duration>) -> Decision {
    if !policy.tracked {
        return Decision::Keep;
    }
    let timeout = policy.timeout;
    if silent >= timeout {
        return Decision::Unavailable;
    }
    // Ping in the last quarter of the window, at most once per quarter window. The
    // lead is at least two 30-second evaluation ticks so short timeouts still get a ping.
    let lead = (timeout / 4).max(Duration::from_secs(60));
    if policy.ping && silent + lead >= timeout && since_ping.is_none_or(|p| p >= timeout / 4) {
        return Decision::Ping;
    }
    Decision::Keep
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mains_devices_are_pinged_before_timing_out_and_battery_devices_never() {
        let s = Settings::default();
        let m = Duration::from_secs;
        let mains = s.policy(false, None);
        let battery = s.policy(true, None);
        assert_eq!(decide(&mains, m(100), None), Decision::Keep);
        assert_eq!(decide(&mains, m(460), None), Decision::Ping);
        assert_eq!(decide(&mains, m(460), Some(m(30))), Decision::Keep);
        assert_eq!(decide(&mains, m(600), None), Decision::Unavailable);
        assert_eq!(decide(&battery, m(3600), None), Decision::Keep);
        assert_eq!(decide(&battery, m(89_999), None), Decision::Keep);
        assert_eq!(decide(&battery, m(90_000), None), Decision::Unavailable);
        let off = Settings {
            enabled: false,
            ..Settings::default()
        };
        assert_eq!(
            decide(&off.policy(false, None), m(10_000), None),
            Decision::Keep
        );
        // The shortest timeout pings on every evaluation tick before it can lapse.
        let short = Settings {
            active_timeout_seconds: 60,
            ..Settings::default()
        }
        .policy(false, None);
        assert_eq!(decide(&short, m(0), None), Decision::Ping);
        assert_eq!(decide(&short, m(30), Some(m(30))), Decision::Ping);
        assert!(
            Settings {
                active_timeout_seconds: 10,
                ..Settings::default()
            }
            .validate()
            .is_err()
        );
    }
    #[test]
    fn a_device_override_replaces_only_the_settings_it_names() {
        let s = Settings::default();
        let m = Duration::from_secs;
        // Its own timeout, with the gateway's ping rule for a mains device.
        let own = Override {
            timeout_seconds: Some(120),
            ..Override::default()
        };
        let policy = s.policy(false, Some(&own));
        assert_eq!(
            policy,
            Policy {
                tracked: true,
                timeout: m(120),
                ping: true
            }
        );
        assert_eq!(decide(&policy, m(59), None), Decision::Keep);
        assert_eq!(decide(&policy, m(60), None), Decision::Ping);
        assert_eq!(decide(&policy, m(120), None), Decision::Unavailable);
        // A battery device asked to be pinged is read before its own timeout.
        let listening = Override {
            timeout_seconds: Some(3600),
            ping: Some(true),
            ..Override::default()
        };
        let policy = s.policy(true, Some(&listening));
        assert_eq!(decide(&policy, m(2699), None), Decision::Keep);
        assert_eq!(decide(&policy, m(2700), None), Decision::Ping);
        assert_eq!(decide(&policy, m(3600), None), Decision::Unavailable);
        // A mains device that must not be asked times out without a ping.
        let quiet = Override {
            ping: Some(false),
            ..Override::default()
        };
        let policy = s.policy(false, Some(&quiet));
        assert_eq!(decide(&policy, m(599), None), Decision::Keep);
        assert_eq!(decide(&policy, m(600), None), Decision::Unavailable);
        // Untracked: never offline, whatever the silence.
        let untracked = Override {
            tracked: Some(false),
            ..Override::default()
        };
        assert_eq!(
            decide(&s.policy(false, Some(&untracked)), m(604_800), None),
            Decision::Keep
        );
        // Tracked while the gateway setting is off.
        let off = Settings {
            enabled: false,
            ..Settings::default()
        };
        let tracked = Override {
            tracked: Some(true),
            ..Override::default()
        };
        assert_eq!(
            decide(&off.policy(true, Some(&tracked)), m(90_000), None),
            Decision::Unavailable
        );
        assert!(Override::default().is_empty());
        assert!(!tracked.is_empty());
        for (seconds, valid) in [(59, false), (60, true), (604_800, true), (604_801, false)] {
            let own = Override {
                timeout_seconds: Some(seconds),
                ..Override::default()
            };
            assert_eq!(own.validate().is_ok(), valid, "{seconds}");
        }
    }
}
