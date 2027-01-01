//! Web UI settings of one signed-in principal: language, appearance, layouts, live
//! notifications and the Logs view's choices. The gateway stores each principal's document in
//! SQLite and serves it on request; nothing is kept in memory between requests. Every field is
//! required, so a client always writes the whole document it read, under the revision it read it
//! at. A document stored before a field existed reads with that field's default (`upgrade`).
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Bytes of one stored document.
pub const DOCUMENT_BYTES: usize = 8 * 1024;
/// Principals with stored settings.
pub const PRINCIPALS: i64 = 128;
/// Devices a notification list (always shown, never shown) names.
pub const DEVICES: usize = 64;
/// Networks the notifications can be limited to.
pub const NETWORKS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// The UI language, or null to follow the browser's preferred languages.
    pub language: Option<String>,
    pub appearance: Appearance,
    pub layouts: Layouts,
    pub notifications: Notifications,
    pub logs: Logs,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Appearance {
    pub mode: Mode,
    /// `classic`, or the name of a style file the UI ships.
    pub style: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    System,
    Light,
    Dark,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layouts {
    pub supported_devices: Layout,
    /// How the device lists (all devices, those that left, failed interviews and removed
    /// records) show each device.
    pub devices: DeviceView,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    List,
    Tiles,
}
/// A card per device with its readings, controls and facts; a table row per device; or a smaller
/// card with the same readings and controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceView {
    Default,
    List,
    Compact,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notifications {
    pub presentation: Presentation,
    pub categories: Categories,
    /// Devices whose changes are always important.
    pub always: Vec<Uuid>,
    /// Devices whose changes never notify.
    pub never: Vec<Uuid>,
    /// Networks to notify about; empty means every readable network.
    pub networks: Vec<Uuid>,
}
/// How the UI shows notifications: important ones as cards and the rest as highlights with a
/// count (`mixed`), every one as a card, every one in the live panel, every one as a highlight
/// with a count, or none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Presentation {
    Mixed,
    Cards,
    Panel,
    Highlights,
    Off,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Categories {
    /// On/off changes of switches, plugs and lights.
    pub switches: Level,
    /// Button presses and other device events.
    pub buttons: Level,
    /// Contact, occupancy and alarm changes.
    pub doors_motion: Level,
    /// Measured values such as temperature, humidity and power.
    pub sensors: Level,
    /// Commands that failed or whose outcome is unknown.
    pub command_failures: Level,
    /// Network state changes.
    pub network: Level,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Important,
    Normal,
    Off,
}
/// The Logs view's choices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Logs {
    /// The lowest level shown.
    pub level: LogLevel,
    /// The network whose lines are shown, or null for every line.
    pub network: Option<Uuid>,
    /// New lines are followed live.
    pub follow: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

/// Gives a stored document the fields added after it was written, with their defaults: the Logs
/// view's choices (2026-10-22) and the device lists' view (2026-10-25). A request must still
/// carry every field.
pub fn upgrade(document: &mut serde_json::Value) {
    if let Some(object) = document.as_object_mut() {
        object.entry("logs").or_insert_with(
            || serde_json::json!({"level": "info", "network": null, "follow": true}),
        );
        if let Some(layouts) = object
            .get_mut("layouts")
            .and_then(serde_json::Value::as_object_mut)
        {
            layouts.entry("devices").or_insert_with(|| "default".into());
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: None,
            appearance: Appearance {
                mode: Mode::System,
                style: "classic".into(),
            },
            layouts: Layouts {
                supported_devices: Layout::List,
                devices: DeviceView::Default,
            },
            notifications: Notifications {
                presentation: Presentation::Mixed,
                categories: Categories {
                    switches: Level::Important,
                    buttons: Level::Important,
                    doors_motion: Level::Important,
                    sensors: Level::Normal,
                    command_failures: Level::Important,
                    network: Level::Important,
                },
                always: vec![],
                never: vec![],
                networks: vec![],
            },
            logs: Logs {
                level: LogLevel::Info,
                network: None,
                follow: true,
            },
        }
    }
}

impl Settings {
    /// Refuses values the UI cannot apply; the message names the field.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(language) = &self.language
            && language != "en"
            && !crate::ui_languages::valid_locale(language)
        {
            return Err("language must be en or a language tag such as de or zh-Hans".into());
        }
        let style = &self.appearance.style;
        if style.is_empty()
            || style.len() > 32
            || !style
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(
                "appearance.style must be 1 to 32 lowercase letters, digits or hyphens".into(),
            );
        }
        let n = &self.notifications;
        for (name, list, limit) in [
            ("always", &n.always, DEVICES),
            ("never", &n.never, DEVICES),
            ("networks", &n.networks, NETWORKS),
        ] {
            if list.len() > limit {
                return Err(format!(
                    "notifications.{name} names more than {limit} entries"
                ));
            }
            let mut sorted = list.clone();
            sorted.sort_unstable();
            sorted.dedup();
            if sorted.len() != list.len() {
                return Err(format!("notifications.{name} repeats an entry"));
            }
        }
        if n.always.iter().any(|id| n.never.contains(id)) {
            return Err(
                "a device cannot be in both notifications.always and notifications.never".into(),
            );
        }
        Ok(())
    }
}

/// A principal's settings and the revision they were stored at; revision 0 means none are
/// stored and the document holds the defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Stored {
    pub revision: i64,
    pub settings: Settings,
}

/// A replacement of the caller's settings, accepted only at the revision the caller read.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub expected_revision: i64,
    pub settings: Settings,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_defaults_are_valid_and_survive_a_round_trip() {
        let defaults = Settings::default();
        assert_eq!(defaults.validate(), Ok(()));
        let text = serde_json::to_string(&defaults).unwrap();
        assert_eq!(serde_json::from_str::<Settings>(&text).unwrap(), defaults);
        assert_eq!(
            serde_json::to_value(&defaults).unwrap()["notifications"]["categories"]["sensors"],
            "normal"
        );
    }

    #[test]
    fn unknown_or_missing_fields_and_bad_values_are_refused() {
        let mut document = serde_json::to_value(Settings::default()).unwrap();
        document["extra"] = json!(1);
        assert!(serde_json::from_value::<Settings>(document).is_err());
        let mut document = serde_json::to_value(Settings::default()).unwrap();
        document["notifications"]
            .as_object_mut()
            .unwrap()
            .remove("never");
        assert!(serde_json::from_value::<Settings>(document).is_err());
        let mut document = serde_json::to_value(Settings::default()).unwrap();
        document["notifications"]["presentation"] = json!("popups");
        assert!(serde_json::from_value::<Settings>(document).is_err());

        let device = Uuid::from_u128(7);
        type Change = fn(&mut Settings);
        let cases: [(Change, &str); 6] = [
            (|s| s.language = Some("EN".into()), "language"),
            (|s| s.language = Some("de-latn".into()), "language"),
            (|s| s.appearance.style = "../x".into(), "appearance.style"),
            (|s| s.appearance.style = String::new(), "appearance.style"),
            (
                |s| s.notifications.networks = (0..17u128).map(Uuid::from_u128).collect(),
                "notifications.networks",
            ),
            (
                |s| s.notifications.never = vec![Uuid::from_u128(3), Uuid::from_u128(3)],
                "repeats",
            ),
        ];
        for (change, field) in cases {
            let mut settings = Settings::default();
            change(&mut settings);
            assert!(settings.validate().unwrap_err().contains(field), "{field}");
        }
        let mut settings = Settings::default();
        settings.notifications.always = vec![device];
        settings.notifications.never = vec![device];
        assert!(settings.validate().unwrap_err().contains("both"));

        let mut settings = Settings {
            language: Some("zh-Hans".into()),
            ..Settings::default()
        };
        settings.appearance.style = "high-contrast".into();
        settings.notifications.always = (0..64u128).map(Uuid::from_u128).collect();
        assert_eq!(settings.validate(), Ok(()));
    }
}
