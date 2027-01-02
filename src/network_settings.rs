//! One network's settings as a read-only view with each option's availability, limits,
//! default and how it applies, and `network.settings.set`, which changes the options that
//! select no host path, file or endpoint for that network alone.
use crate::{
    config::{NetworkConfig, RecoveryPolicy},
    model::{ApiError, ApiResult, Network},
};
use serde_json::{Value, json};

/// The options `network.settings.set` changes; connection, coordinator and backup-radio
/// choices stay with the gateway configuration operations.
pub const SETTABLE: [&str; 8] = [
    "name",
    "autostart",
    "recovery",
    "reconnect",
    "reconnect_limit_seconds",
    "transmit_power_dbm",
    "logging",
    "traffic_statistics",
];

pub fn schema() -> Value {
    use crate::actions::object;
    let nullable = |schema: Value| json!({"oneOf":[schema,{"const":null}]});
    object(
        json!({
            "name":{"type":"string","minLength":1,"maxLength":512},
            "autostart":{"type":"boolean"},
            "recovery":{"enum":["restore_blank","manual"]},
            "reconnect":{"type":"boolean"},
            "reconnect_limit_seconds":{"type":"integer","minimum":0,"maximum":86400},
            "transmit_power_dbm":nullable(json!({"type":"integer","minimum":-128,"maximum":127})),
            "logging":nullable(object(json!({"level":{"enum":["off","error","warn","info","debug","trace"]},
                "expires_at":nullable(json!({"type":"string","format":"date-time","maxLength":64}))}),&["level"])),
            "traffic_statistics":{"type":"boolean"}
        }),
        &[],
    )
}

/// The network's configuration entry with the given options changed. Every option named must
/// be one of [`SETTABLE`]; at least one is required; the transmit power needs a driver that
/// manages it.
pub fn patch(entry: &NetworkConfig, backend: &str, arguments: &Value) -> ApiResult<NetworkConfig> {
    let object = arguments
        .as_object()
        .filter(|o| !o.is_empty())
        .ok_or_else(|| ApiError::invalid("name at least one network setting"))?;
    if let Some(key) = object.keys().find(|k| !SETTABLE.contains(&k.as_str())) {
        return Err(ApiError::invalid(format!(
            "{key} is not a network setting this operation changes"
        )));
    }
    let invalid = |name: &str| ApiError::invalid(format!("invalid {name}"));
    let mut next = entry.clone();
    if let Some(value) = object.get("name") {
        let name = value
            .as_str()
            .map(str::trim)
            .ok_or_else(|| invalid("name"))?;
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(ApiError::invalid(
                "name must contain visible text without control characters",
            ));
        }
        next.name = name.into();
    }
    if let Some(value) = object.get("autostart") {
        next.autostart = value.as_bool().ok_or_else(|| invalid("autostart"))?;
    }
    if let Some(value) = object.get("recovery") {
        next.recovery = serde_json::from_value::<RecoveryPolicy>(value.clone())
            .map_err(|_| invalid("recovery"))?;
    }
    if let Some(value) = object.get("reconnect") {
        next.reconnect = value.as_bool().ok_or_else(|| invalid("reconnect"))?;
    }
    if let Some(value) = object.get("reconnect_limit_seconds") {
        next.reconnect_limit_seconds = value
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| invalid("reconnect_limit_seconds"))?;
    }
    if let Some(value) = object.get("transmit_power_dbm") {
        next.transmit_power_dbm = match value {
            Value::Null => None,
            v => Some(
                v.as_i64()
                    .and_then(|v| i8::try_from(v).ok())
                    .ok_or_else(|| invalid("transmit_power_dbm"))?,
            ),
        };
        if next.transmit_power_dbm.is_some()
            && !crate::network_configuration::power_supported(backend)
        {
            return Err(ApiError::new(
                422,
                "unsupported_setting",
                "This network's driver does not manage transmit power.",
            ));
        }
    }
    if let Some(value) = object.get("logging") {
        next.logging = match value {
            Value::Null => None,
            v => {
                let settings: crate::logging::Settings =
                    serde_json::from_value(v.clone()).map_err(|_| invalid("logging"))?;
                settings
                    .validate()
                    .map_err(|e| ApiError::invalid(e.to_string()))?;
                Some(settings)
            }
        };
    }
    if let Some(value) = object.get("traffic_statistics") {
        next.traffic_statistics = value
            .as_bool()
            .ok_or_else(|| invalid("traffic_statistics"))?;
    }
    Ok(next)
}

/// The settings view of one network: each option with its value, default, limits, how a
/// change applies and which operation changes it. Connection settings (transport, serial,
/// TLS, XBee framing, coordinator and backup radio) appear only with `configuration` access,
/// because they name host paths and endpoints.
pub fn view(
    entry: &NetworkConfig,
    network: &Network,
    configuration_revision: &str,
    configuration: bool,
) -> Value {
    let backend = network.backend.as_str();
    let live = |value: Value, default: Value| json!({"value":value,"default":default,"applies":"live","changed_with":"network.settings.set"});
    // The driver decides first; an attached session's firmware then says what it supports.
    let session = network.capabilities.as_ref();
    let reason = |driver: bool, firmware: bool| {
        if !driver {
            Some("driver_unsupported")
        } else if !firmware {
            Some("firmware_unsupported")
        } else {
            None
        }
    };
    let power_driver = crate::network_configuration::power_supported(backend);
    let power_reason = reason(
        power_driver,
        session.is_none_or(|c| c.transmit_power_management),
    );
    let channel_driver = crate::network_configuration::channel_supported(backend);
    let channel_reason = reason(channel_driver, session.is_none_or(|c| c.channel_management));
    let backup = matches!(backend, "ezsp" | "ember");
    let connection = configuration.then(|| {
        json!({"coordinator_id":entry.coordinator_id,"transport":entry.transport,"serial":entry.serial,
            "tls":entry.tls,"xbee":entry.xbee})
    });
    json!({
        "network_id": network.id,
        "revision": network.revision,
        "configuration_revision": configuration_revision,
        "backend": backend,
        "state": network.state,
        "options": {
            "name": {"value":entry.name,"applies":"live","changed_with":"network.settings.set"},
            "autostart": live(json!(entry.autostart), json!(true)),
            "recovery": {"value":entry.recovery,"default":"restore_blank","values":["restore_blank","manual"],
                "applies":"live","changed_with":"network.settings.set"},
            "reconnect": live(json!(entry.reconnect), json!(true)),
            "reconnect_limit_seconds": {"value":entry.reconnect_limit_seconds,"default":crate::config::RECONNECT_LIMIT_DEFAULT,
                "minimum":0,"maximum":86400,"unit":"s","applies":"live","changed_with":"network.settings.set"},
            "transmit_power_dbm": {"value":entry.transmit_power_dbm,"default":null,
                "observed":network.capabilities.as_ref().and_then(|c| c.transmit_power_dbm),
                "minimum":-128,"maximum":127,"unit":"dBm","applies":"network_stopped",
                "available":power_reason.is_none(),"unavailable_reason":power_reason,
                "changed_with":"network.settings.set"},
            "logging": {"value":entry.logging,"default":null,"values":["off","error","warn","info","debug","trace"],
                "expires_at_required":["debug","trace"],"applies":"live","changed_with":"network.settings.set"},
            // Memory is held only while on: one entry per device that sends or is sent to.
            "traffic_statistics": {"value":entry.traffic_statistics,"default":false,
                "bytes_per_device":crate::traffic::ENTRY_BYTES,"applies":"live",
                "changed_with":"network.settings.set"},
            "channel": {"value":network.channel,"minimum":11,"maximum":26,"applies":"operation",
                "available":channel_reason.is_none(),"unavailable_reason":channel_reason,
                "changed_with":"network.channel.set"},
            "backup_radio": {"value":configuration.then(|| json!({"backup_coordinator_id":entry.backup_coordinator_id,
                    "backup_takes_address":entry.backup_takes_address})),
                "applies":"live","available":backup,"unavailable_reason":(!backup).then_some("driver_unsupported"),
                "changed_with":"configuration.network.set"},
            "connection": {"value":connection,"applies":"network_stopped","changed_with":"configuration.network.set"},
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> NetworkConfig {
        serde_json::from_value(
            json!({"id":"fdc49662-98a4-47ed-a3ed-8dbd045c3e2d","name":"Home","mode":"attach",
            "backend":"zhs","transport":"tcp:192.0.2.1:6638"}),
        )
        .unwrap()
    }

    #[test]
    fn a_patch_changes_only_the_named_settings_and_refuses_the_others() {
        let before = entry();
        let after = patch(
            &before,
            "zhs",
            &json!({"autostart":false,"reconnect_limit_seconds":0,"transmit_power_dbm":5,
                "logging":{"level":"debug","expires_at":"2026-10-14T00:00:00Z"}}),
        )
        .unwrap();
        assert!(!after.autostart);
        assert_eq!(after.reconnect_limit_seconds, 0);
        assert_eq!(after.transmit_power_dbm, Some(5));
        assert_eq!(after.logging.as_ref().unwrap().level, "debug");
        assert_eq!((after.name.as_str(), after.reconnect), ("Home", true));
        assert_eq!(after.transport, before.transport);
        // Null clears a nullable setting.
        let cleared = patch(
            &after,
            "zhs",
            &json!({"transmit_power_dbm":null,"logging":null}),
        )
        .unwrap();
        assert_eq!((cleared.transmit_power_dbm, cleared.logging), (None, None));
        // Connection settings, unknown names, an empty patch and bad values are refused.
        for refused in [
            json!({"transport":"tcp:192.0.2.2:6638"}),
            json!({"backup_coordinator_id":null}),
            json!({}),
            json!({"name":"  "}),
            json!({"autostart":"yes"}),
            json!({"reconnect_limit_seconds":-1}),
            json!({"transmit_power_dbm":200}),
            json!({"logging":{"level":"trace"}}),
            json!({"recovery":"sometimes"}),
            json!({"traffic_statistics":1}),
        ] {
            assert_eq!(
                patch(&before, "zhs", &refused).unwrap_err().status,
                422,
                "{refused}"
            );
        }
        // A driver that does not manage transmit power refuses it by name.
        let error = patch(&before, "znp", &json!({"transmit_power_dbm":3})).unwrap_err();
        assert_eq!(error.code, "unsupported_setting");
        assert!(patch(&before, "znp", &json!({"transmit_power_dbm":null})).is_ok());
        // Traffic statistics switch on and off; off is the default and leaves the file as it was.
        assert!(!before.traffic_statistics);
        let on = patch(&before, "znp", &json!({"traffic_statistics":true})).unwrap();
        assert!(on.traffic_statistics);
        let off = patch(&on, "znp", &json!({"traffic_statistics":false})).unwrap();
        assert!(!off.traffic_statistics);
        assert_eq!(
            serde_json::to_value(&off).unwrap(),
            serde_json::to_value(&before).unwrap()
        );
    }

    #[test]
    fn the_view_hides_connection_settings_without_configuration_access() {
        let entry = entry();
        let network = Network::configured(&entry);
        let open = view(&entry, &network, "7", true);
        assert_eq!(
            open["options"]["connection"]["value"]["transport"],
            "tcp:192.0.2.1:6638"
        );
        assert_eq!(open["options"]["transmit_power_dbm"]["available"], true);
        assert_eq!(open["options"]["backup_radio"]["available"], false);
        assert_eq!(
            open["options"]["backup_radio"]["unavailable_reason"],
            "driver_unsupported"
        );
        assert_eq!(open["configuration_revision"], "7");
        let limited = view(&entry, &network, "7", false);
        assert_eq!(limited["options"]["connection"]["value"], Value::Null);
        assert_eq!(limited["options"]["backup_radio"]["value"], Value::Null);
        assert!(!limited.to_string().contains("192.0.2.1"));
        // An attached session whose firmware lacks channel changes says so.
        let mut attached = network.clone();
        let mut capabilities = crate::model::CoordinatorCapabilities::attach(
            None,
            None,
            None,
            crate::model::PermitJoinScope::Network,
        );
        capabilities.transmit_power_management = true;
        attached.capabilities = Some(capabilities);
        let session = view(&entry, &attached, "7", false);
        assert_eq!(session["options"]["channel"]["available"], false);
        assert_eq!(
            session["options"]["channel"]["unavailable_reason"],
            "firmware_unsupported"
        );
        assert_eq!(session["options"]["transmit_power_dbm"]["available"], true);
        let traffic = &limited["options"]["traffic_statistics"];
        assert_eq!(
            (&traffic["value"], &traffic["default"], &traffic["applies"]),
            (&json!(false), &json!(false), &json!("live"))
        );
        assert_eq!(traffic["bytes_per_device"], 112);
        for name in SETTABLE {
            assert_eq!(
                limited["options"][name]["changed_with"], "network.settings.set",
                "{name}"
            );
        }
    }
}
