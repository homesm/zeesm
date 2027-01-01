//! IKEA remote behavior that standard ZCL does not describe: the TRADFRI and STYRBAR arrow
//! buttons send manufacturer-specific Scenes commands, and the five-button TRADFRI remote's
//! level commands carry IKEA's own button names.
//!
//! Command identifiers, payload values and action names are protocol facts of these devices
//! as documented by zigbee-herdsman-converters (MIT, commit fff5ded, src/lib/ikea.ts
//! `ikeaArrowClick`, `tradfriCommandsLevelCtrl`); the implementation here is original.
use serde_json::{Value, json};

pub const MANUFACTURER: u16 = 0x117c;
pub const SCENES: u16 = 0x0005;
pub const ARROWS_PRIMITIVE: &str = "ikea.arrows";
pub const TRADFRI_LEVEL_PRIMITIVE: &str = "ikea.tradfri_level";
pub const ARROW_ACTIONS: [&str; 6] = [
    "arrow_left_click",
    "arrow_left_hold",
    "arrow_left_release",
    "arrow_right_click",
    "arrow_right_hold",
    "arrow_right_release",
];
/// TRADFRI remote level commands by command ID: the remote marks the up button with the
/// with-on/off variant, so names follow the command, not the step direction.
pub const TRADFRI_LEVEL_ACTIONS: [&str; 7] = [
    "brightness_down_hold",
    "brightness_down_click",
    "brightness_down_release",
    "toggle_hold",
    "brightness_up_hold",
    "brightness_up_click",
    "brightness_up_release",
];

const REMOTE: &str = "TRADFRI remote control";
const STYRBAR: &str = "Remote Control N2";

fn ikea(manufacturer: &str) -> bool {
    manufacturer.trim_end_matches('\0').starts_with("IKEA")
}
/// The manufacturer name IKEA devices report in Basic.
pub const MANUFACTURER_NAME: &str = "IKEA of Sweden";
/// IKEA's KAJPLATS bulbs (zigbee-herdsman-converters `KAJPLATS_CWS`, `KAJPLATS_WS` and
/// `KAJPLATS_WS_clear`, matched by their Zigbee model IDs alone) report a placeholder in Basic
/// ManufacturerName: the E27 WS globe 470lm reads "LED Light0x07C2" with Telink's manufacturer
/// code 0x1141 in its node descriptor (hardware capture, 2026-10-12), and
/// upstream fingerprints these bulbs with an empty manufacturer name.
const KAJPLATS: &str = "KAJPLATS ";
/// The manufacturer a device is shown with: IKEA's name for an IKEA product whose firmware
/// reports another, otherwise the reported name. The descriptor keeps what the device sent.
pub fn manufacturer_name<'a>(manufacturer: &'a str, model: &str) -> &'a str {
    if kajplats(model) && !ikea(manufacturer) {
        MANUFACTURER_NAME
    } else {
        manufacturer
    }
}
/// One of IKEA's KAJPLATS bulbs, by its Zigbee model ID.
pub fn kajplats(model: &str) -> bool {
    model.trim_end_matches('\0').starts_with(KAJPLATS)
}
/// Remotes with arrow buttons on endpoint 1.
pub fn has_arrows(manufacturer: &str, model: &str) -> bool {
    ikea(manufacturer) && matches!(model.trim_end_matches('\0'), REMOTE | STYRBAR)
}
/// STYRBAR sends On about half a second after an arrow release; an On this soon after a
/// release is that echo, not a press.
pub const TRAILING_ON: std::time::Duration = std::time::Duration::from_millis(700);
pub fn sends_on_after_arrow(manufacturer: &str, model: &str) -> bool {
    ikea(manufacturer) && model.trim_end_matches('\0') == STYRBAR
}
/// STYRBAR firmware 2.4.0 and later needs its Scenes client bound to the coordinator.
pub fn binds_arrows(model: &str, firmware: Option<&str>) -> bool {
    model.trim_end_matches('\0') == STYRBAR
        && firmware.is_some_and(|f| {
            let mut parts = f.trim_end_matches('\0').split('.').map(|p| {
                p.trim()
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u32>()
                    .unwrap_or(0)
            });
            let version = (
                parts.next().unwrap_or(0),
                parts.next().unwrap_or(0),
                parts.next().unwrap_or(0),
            );
            version >= (2, 4, 0)
        })
}
/// The five-button remote, whose level commands use IKEA's names.
pub fn tradfri_level(manufacturer: &str, model: &str) -> bool {
    ikea(manufacturer) && model.trim_end_matches('\0') == REMOTE
}

/// Poll Control check-in interval IKEA blinds use from firmware 24 (quarter-seconds, 12 h).
pub const BLIND_CHECKIN_INTERVAL: i64 = 172_800;
/// Whether an IKEA device's firmware takes the long check-in interval (`ikeaConfigureGenPollCtrl`).
pub fn blind_poll_setup(manufacturer: &str, firmware: Option<&str>) -> bool {
    ikea(manufacturer)
        && firmware
            .and_then(|f| {
                f.trim_end_matches('\0')
                    .split('.')
                    .next()?
                    .trim()
                    .parse::<u32>()
                    .ok()
            })
            .is_some_and(|major| major >= 24)
}
/// Arrow press decoding. A release carries no direction; `arrow_release` is resolved by the
/// caller from the preceding hold. `None` for frames that are not arrow presses (value 2 is
/// sent while the center button is held).
pub fn arrow(command: u8, payload: &[u8]) -> Option<Value> {
    let value = u16::from_le_bytes([*payload.first()?, *payload.get(1)?]);
    Some(match command {
        0x07 if value == 2 => return None,
        0x07 => {
            json!({"action": if value == 257 { "arrow_left_click" } else { "arrow_right_click" }})
        }
        0x08 => {
            json!({"action": if value == 3329 { "arrow_left_hold" } else { "arrow_right_hold" }})
        }
        0x09 => json!({"action": "arrow_release", "duration_ms": value}),
        _ => return None,
    })
}
/// The release that ends a hold in this direction.
pub fn release_of(hold: &str) -> Option<&'static str> {
    match hold {
        "arrow_left_hold" => Some("arrow_left_release"),
        "arrow_right_hold" => Some("arrow_right_release"),
        _ => None,
    }
}
/// TRADFRI remote level command names; payload fields stay as decoded by the standard path.
pub fn tradfri_level_action(command: u8) -> Option<&'static str> {
    match command {
        1 => Some("brightness_down_hold"),
        2 => Some("brightness_down_click"),
        3 => Some("brightness_down_release"),
        4 => Some("toggle_hold"),
        5 => Some("brightness_up_hold"),
        6 => Some("brightness_up_click"),
        7 => Some("brightness_up_release"),
        _ => None,
    }
}

/// Zigbee model IDs whose battery percentage follows IKEA's firmware-dependent scale
/// (zigbee-herdsman-converters `ikeaBattery`: E1757, E1926, E2102, E2103, E1524/E1810,
/// E2001/E2002/E2313, E1743, E1841, E1812, E1744, E1766, E1525/E1745).
const BATTERY_MODELS: [&str; 12] = [
    "FYRTUR block-out roller blind",
    "KADRILJ roller blind",
    "PRAKTLYSING cellular blind",
    TREDANSEN,
    REMOTE,
    STYRBAR,
    "TRADFRI on/off switch",
    "KNYCKLAN Open/Close remote",
    "TRADFRI SHORTCUT Button",
    "SYMFONISK Sound Controller",
    "TRADFRI open/close remote",
    "TRADFRI motion sensor",
];
/// E2103, whose firmware before 24.4.13 reports the battery in whole percent.
const TREDANSEN: &str = "TREDANSEN block-out cellul blind";
/// Whether the device's Battery Percentage Remaining is already in whole percent (0-100)
/// rather than the ZCL half percent: IKEA firmware before 2.4.0 (E2103 before 24.4.13). A
/// software build that is not a version leaves the ZCL scale (`ikeaBattery`, loose semver).
pub fn battery_undivided(manufacturer: &str, model: &str, firmware: Option<&str>) -> bool {
    let model = model.trim_end_matches('\0');
    if !ikea(manufacturer) || !BATTERY_MODELS.contains(&model) {
        return false;
    }
    let cutoff = if model == TREDANSEN {
        (24, 4, 13)
    } else {
        (2, 4, 0)
    };
    firmware
        .and_then(loose_version)
        .is_some_and(|(version, prerelease)| version < cutoff || (version == cutoff && prerelease))
}
/// A loose semantic version (node-semver `valid(v, true)`): optional leading `v` or `=`,
/// three numbers, then an optional prerelease (its `-` optional) and build. Whether it has a
/// prerelease, which orders it before the release.
fn loose_version(text: &str) -> Option<((u64, u64, u64), bool)> {
    let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    let text = text.trim_start_matches(|c: char| c == 'v' || c == '=' || c.is_whitespace());
    let (text, build) = match text.split_once('+') {
        Some((text, build)) => (text, Some(build)),
        None => (text, None),
    };
    let identifiers = |s: &str| {
        !s.is_empty()
            && s.split('.').all(|part| {
                !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            })
    };
    if build.is_some_and(|b| !identifiers(b)) {
        return None;
    }
    let mut numbers = [0u64; 3];
    let mut rest = text;
    for (i, number) in numbers.iter_mut().enumerate() {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        *number = rest.get(..digits)?.parse().ok()?;
        rest = &rest[digits..];
        if i < 2 {
            rest = rest.strip_prefix('.')?;
        }
    }
    let prerelease = rest.strip_prefix('-').unwrap_or(rest);
    if !prerelease.is_empty() && !identifiers(prerelease) {
        return None;
    }
    Some(((numbers[0], numbers[1], numbers[2]), !prerelease.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arrows_and_level_names_follow_the_remote_protocol() {
        assert_eq!(
            arrow(0x07, &[1, 1, 13, 0]).unwrap()["action"],
            "arrow_left_click"
        );
        assert_eq!(
            arrow(0x07, &[0, 1, 13, 0]).unwrap()["action"],
            "arrow_right_click"
        );
        assert_eq!(arrow(0x07, &[2, 0, 0, 0]), None);
        assert_eq!(arrow(0x08, &[1, 13]).unwrap()["action"], "arrow_left_hold");
        assert_eq!(
            arrow(0x09, &[0xe8, 3]).unwrap(),
            json!({"action":"arrow_release","duration_ms":1000})
        );
        assert_eq!(arrow(0x09, &[1]), None);
        assert_eq!(release_of("arrow_left_hold"), Some("arrow_left_release"));
        assert_eq!(tradfri_level_action(6), Some("brightness_up_click"));
        assert_eq!(tradfri_level_action(0), None);
        assert!(has_arrows("IKEA of Sweden", "Remote Control N2\0"));
        assert!(!has_arrows("IKEA of Sweden", "TRADFRI bulb E27"));
        assert!(blind_poll_setup("IKEA of Sweden", Some("24.4.5")));
        assert!(!blind_poll_setup("IKEA of Sweden", Some("2.3.088")));
        assert!(!blind_poll_setup("IKEA of Sweden", None));
        assert!(!blind_poll_setup("LUMI", Some("30.0.0")));
        assert!(binds_arrows("Remote Control N2", Some("2.4.11")));
        assert!(binds_arrows("Remote Control N2", Some("3.0.0")));
        assert!(!binds_arrows("Remote Control N2", Some("2.3.9")));
        assert!(!binds_arrows("TRADFRI remote control", Some("2.4.11")));
        assert!(battery_undivided("IKEA of Sweden", REMOTE, Some("2.3.075")));
        assert!(!battery_undivided("IKEA of Sweden", REMOTE, Some("2.4.5")));
        assert!(battery_undivided(
            "IKEA of Sweden",
            STYRBAR,
            Some("2.4.0-beta")
        ));
        assert!(!battery_undivided(
            "IKEA of Sweden",
            REMOTE,
            Some("1.1.1.0-5.7.2.0")
        ));
        assert!(!battery_undivided("IKEA of Sweden", REMOTE, None));
        assert!(battery_undivided(
            "IKEA of Sweden",
            TREDANSEN,
            Some("24.4.5")
        ));
        assert!(!battery_undivided(
            "IKEA of Sweden",
            TREDANSEN,
            Some("24.4.13")
        ));
        assert!(!battery_undivided(
            "IKEA of Sweden",
            "RODRET Dimmer",
            Some("1.0.0")
        ));
        assert!(!battery_undivided("LUMI", REMOTE, Some("2.3.075")));
        // The KAJPLATS bulb's placeholder manufacturer name, as one reported it on hardware.
        assert_eq!(
            manufacturer_name("LED Light0x07C2\0", "KAJPLATS E27 WS globe 470lm"),
            "IKEA of Sweden"
        );
        assert_eq!(
            manufacturer_name("", "KAJPLATS GU10 CWS 575lm\0"),
            "IKEA of Sweden"
        );
        assert_eq!(
            manufacturer_name("IKEA of Sweden", "KAJPLATS E14 WS globe 806lm"),
            "IKEA of Sweden"
        );
        // Other products keep whatever they report, even a similar placeholder.
        assert_eq!(
            manufacturer_name("LED Light0x07C2", "TRADFRI bulb E27 WW 806lm"),
            "LED Light0x07C2"
        );
        assert_eq!(manufacturer_name("LUMI", "KAJPLATSX"), "LUMI");
        for a in TRADFRI_LEVEL_ACTIONS {
            assert!((1..=7).any(|c| tradfri_level_action(c) == Some(a)));
        }
    }
}
