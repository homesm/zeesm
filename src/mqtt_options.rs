//! Zigbee2MQTT's `bridge/request/options` for one network: the settings a network's own
//! `network.settings.set` changes, translated from the pinned request shape (`{"options":
//! {...}}`, `lib/types/api.ts`; field names only). Everything else is refused by name before
//! admission, so a request applies completely or not at all.
use crate::model::{ApiError, ApiResult};
use serde_json::{Map, Value, json};

/// How long verbose logging requested over MQTT lasts; the web interface offers the same
/// hour by default, and network debug logging always expires.
pub const DEBUG_MINUTES: i64 = 60;

/// Why a Zigbee2MQTT setting is not changed over MQTT, by its top-level section.
fn section_reason(section: &str) -> &'static str {
    match section {
        "homeassistant" => {
            "Home Assistant discovery is a gateway connector setting; change it in the web interface (Configuration, Connectors), the HTTP API or MCP"
        }
        "mqtt" | "serial" | "frontend" => {
            "connection settings name hosts, ports, files or credentials and are not changed over MQTT"
        }
        "availability" => {
            "the gateway's availability rule is gateway configuration; change one device's rule with device/options availability"
        }
        "ota" => {
            "firmware sources are gateway configuration ([ota].index_sources and [ota].local_directories)"
        }
        "devices" | "groups" | "device_options" => {
            "device and group settings change with device/options, device/rename and group/rename"
        }
        "passlist" | "blocklist" => {
            "zeesm keeps no pairing pass or block list; a removed device stays blocked until its record is restored"
        }
        _ => "zeesm has no such setting",
    }
}
/// Why an `advanced` setting other than the log level and transmit power is not changed.
fn advanced_reason(key: &str) -> &'static str {
    match key {
        "channel" => {
            "the channel changes with network.channel.set in the web interface, the HTTP API or MCP"
        }
        "pan_id" | "ext_pan_id" | "network_key" => {
            "a network's identity and keys are not changed over MQTT"
        }
        "log_namespaced_levels" | "log_debug_namespace_ignore" => {
            "zeesm sets one log level per Zigbee network"
        }
        key if key.starts_with("log_") => {
            "zeesm logs to standard error and its recent-log view; log files and outputs are not settings"
        }
        _ => "zeesm has no such setting",
    }
}
fn refused(path: &str, reason: &str) -> ApiError {
    ApiError::new(422, "unsupported_setting", format!("{path}: {reason}"))
}
/// The `network.settings.set` arguments a request asks for, without the debug expiry, which
/// is set when the request is admitted.
pub fn parse(payload: &Value) -> ApiResult<Map<String, Value>> {
    let shape = payload.as_object().is_some_and(|o| {
        o.keys().all(|k| k == "transaction" || k == "options") && o.contains_key("options")
    });
    let options = payload["options"]
        .as_object()
        .filter(|o| shape && !o.is_empty())
        .ok_or_else(|| {
            ApiError::invalid("options must be an object naming at least one setting")
        })?;
    let mut settings = Map::new();
    for (section, value) in options {
        if section != "advanced" {
            return Err(refused(
                &format!("options.{section}"),
                section_reason(section),
            ));
        }
        let advanced = value.as_object().filter(|a| !a.is_empty()).ok_or_else(|| {
            ApiError::invalid("options.advanced must be an object naming a setting")
        })?;
        for (key, value) in advanced {
            match key.as_str() {
                "log_level" => {
                    let level = match value.as_str() {
                        Some("warning") => "warn",
                        Some(level @ ("error" | "info" | "debug")) => level,
                        _ => {
                            return Err(ApiError::invalid(
                                "options.advanced.log_level must be error, warning, info or debug",
                            ));
                        }
                    };
                    settings.insert("logging".into(), json!({"level":level}));
                }
                "transmit_power" => {
                    let power = match value {
                        Value::Null => Value::Null,
                        v => json!(v.as_i64().filter(|p| (-128..=127).contains(p)).ok_or_else(
                            || ApiError::invalid(
                                "options.advanced.transmit_power must be a whole number of dBm"
                            ),
                        )?),
                    };
                    settings.insert("transmit_power_dbm".into(), power);
                }
                key => {
                    return Err(refused(
                        &format!("options.advanced.{key}"),
                        advanced_reason(key),
                    ));
                }
            }
        }
    }
    Ok(settings)
}
/// The arguments at admission: debug logging gets its expiry.
pub fn arguments(settings: &Map<String, Value>) -> Value {
    let mut arguments = settings.clone();
    if let Some(logging) = arguments.get_mut("logging")
        && logging["level"] == "debug"
    {
        logging["expires_at"] = json!(
            (chrono::Utc::now() + chrono::Duration::minutes(DEBUG_MINUTES))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        );
    }
    Value::Object(arguments)
}
/// Zigbee2MQTT's name of a log level; `off` has none.
pub fn level_name(level: tracing::level_filters::LevelFilter) -> Option<&'static str> {
    use tracing::level_filters::LevelFilter;
    Some(match level {
        LevelFilter::OFF => return None,
        LevelFilter::ERROR => "error",
        LevelFilter::WARN => "warning",
        LevelFilter::INFO => "info",
        _ => "debug",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_level_and_transmit_power_map_to_the_networks_own_settings() {
        let settings = parse(
            &json!({"options":{"advanced":{"log_level":"warning","transmit_power":5}},"transaction":"t"}),
        )
        .unwrap();
        assert_eq!(
            Value::Object(settings.clone()),
            json!({"logging":{"level":"warn"},"transmit_power_dbm":5})
        );
        assert_eq!(arguments(&settings)["logging"], json!({"level":"warn"}));
        let debug = parse(&json!({"options":{"advanced":{"log_level":"debug"}}})).unwrap();
        let expires = arguments(&debug)["logging"]["expires_at"]
            .as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .expect("debug logging expires");
        let minutes = (expires.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_minutes();
        assert!(
            (DEBUG_MINUTES - 1..=DEBUG_MINUTES).contains(&minutes),
            "{minutes}"
        );
        let reset = parse(&json!({"options":{"advanced":{"transmit_power":null}}})).unwrap();
        assert_eq!(Value::Object(reset), json!({"transmit_power_dbm":null}));
    }

    #[test]
    fn every_other_setting_is_refused_by_name_before_anything_applies() {
        for (payload, path) in [
            (
                json!({"options":{"homeassistant":{"enabled":false}}}),
                "options.homeassistant",
            ),
            (
                json!({"options":{"mqtt":{"server":"mqtt://elsewhere"}}}),
                "options.mqtt",
            ),
            (
                json!({"options":{"serial":{"port":"/dev/ttyUSB1"}}}),
                "options.serial",
            ),
            (
                json!({"options":{"advanced":{"channel":15}}}),
                "options.advanced.channel",
            ),
            (
                json!({"options":{"advanced":{"network_key":[1,2]}}}),
                "options.advanced.network_key",
            ),
            (
                json!({"options":{"advanced":{"log_directory":"/tmp"}}}),
                "options.advanced.log_directory",
            ),
            (
                json!({"options":{"advanced":{"log_level":"info","log_namespaced_levels":{"z2m:mqtt":"debug"}}}}),
                "options.advanced.log_namespaced_levels",
            ),
            (
                json!({"options":{"devices":{"0x01":{"retain":true}}}}),
                "options.devices",
            ),
            (
                json!({"options":{"permit_join":true}}),
                "options.permit_join",
            ),
        ] {
            let error = parse(&payload).unwrap_err();
            assert_eq!(error.code, "unsupported_setting", "{payload}");
            assert!(
                error.message.starts_with(&format!("{path}: ")),
                "{}",
                error.message
            );
        }
        for invalid in [
            json!({}),
            json!({"options":{}}),
            json!({"options":[]}),
            json!({"options":{"advanced":{}}}),
            json!({"options":{"advanced":{"log_level":"trace"}}}),
            json!({"options":{"advanced":{"transmit_power":200}}}),
            json!({"options":{"advanced":{"transmit_power":2.5}}}),
            json!({"options":{"advanced":{"log_level":"info"}},"extra":1}),
            json!("info"),
        ] {
            assert_eq!(
                parse(&invalid).unwrap_err().code,
                "invalid_arguments",
                "{invalid}"
            );
        }
    }

    #[test]
    fn levels_use_zigbee2mqtt_names_and_off_has_none() {
        use tracing::level_filters::LevelFilter;
        assert_eq!(level_name(LevelFilter::WARN), Some("warning"));
        assert_eq!(level_name(LevelFilter::TRACE), Some("debug"));
        assert_eq!(level_name(LevelFilter::ERROR), Some("error"));
        assert_eq!(level_name(LevelFilter::OFF), None);
    }
}
