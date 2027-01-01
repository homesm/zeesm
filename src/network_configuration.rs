//! Typed coordinator editing without a browser TOML parser or a second persistence path.
use crate::{
    config::{Config, CoordinatorConfig, NetworkConfig},
    model::*,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub network: NetworkConfig,
    pub base_revision: String,
    pub base_fingerprint: Option<String>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub networks: Vec<NetworkConfig>,
    pub coordinators: Vec<CoordinatorConfig>,
    /// ZigbeeHostStack changes, such as turning it on with the radios that need it; settings
    /// left out keep their current values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_stack: Option<HostStackPatch>,
}
/// Changes to the ZigbeeHostStack settings; a field left out keeps its current value, and a
/// null busy-channel threshold returns it to the radio's own default.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostStackPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_install_codes: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_unsecured_rejoins: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_direct_children: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csma_backoffs: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_retries: Option<u8>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub cca_threshold_dbm: Option<Option<i8>>,
}
/// A field that is present, even as null, is `Some`.
fn present<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<Option<i8>>, D::Error> {
    Option::<i8>::deserialize(value).map(Some)
}
impl HostStackPatch {
    fn apply(self, host: &mut crate::config::HostStack) {
        if let Some(value) = self.enabled {
            host.enabled = value;
        }
        if let Some(value) = self.require_install_codes {
            host.require_install_codes = value;
        }
        if let Some(value) = self.allow_unsecured_rejoins {
            host.allow_unsecured_rejoins = value;
        }
        if let Some(value) = self.max_direct_children {
            host.max_direct_children = value;
        }
        if let Some(value) = self.csma_backoffs {
            host.csma_backoffs = value;
        }
        if let Some(value) = self.frame_retries {
            host.frame_retries = value;
        }
        if let Some(value) = self.cca_threshold_dbm {
            host.cca_threshold_dbm = value;
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchDraft {
    pub settings: Batch,
    pub base_revision: String,
    pub base_fingerprint: Option<String>,
}
pub fn batch_candidate(
    current: &Config,
    settings: Batch,
) -> Result<Config, crate::configuration::Issue> {
    let mut candidate = current.clone();
    candidate.networks = settings.networks;
    candidate.coordinators = settings.coordinators;
    if let Some(host_stack) = settings.host_stack {
        host_stack.apply(&mut candidate.host_stack);
    }
    let document = toml::to_string(&candidate).map_err(|_| {
        crate::configuration::Issue::new(
            "invalid_configuration",
            "",
            "Configuration cannot be serialized.",
        )
    })?;
    crate::configuration::parse(&document)
}
pub fn independent(action: &str) -> bool {
    matches!(
        action,
        "configuration.network.set" | "configuration.networks.set" | "network.settings.set"
    )
}
pub fn batch_schema() -> Value {
    let mut coordinator = schema();
    // Connection options share the same definitions; network policy is separate.
    let properties = coordinator["properties"].as_object_mut().unwrap();
    properties.remove("coordinator_id");
    properties.remove("mode");
    properties.remove("autostart");
    properties.remove("recovery");
    properties.remove("reconnect");
    properties.remove("reconnect_limit_seconds");
    properties.remove("backup_coordinator_id");
    properties.remove("backup_takes_address");
    properties.remove("transmit_power_dbm");
    properties.remove("logging");
    properties.remove("traffic_statistics");
    let mut radio = coordinator.clone();
    radio["properties"]["name"] = json!({"type":"string","maxLength":128});
    radio["required"] = json!(["id", "backend", "transport"]);
    // Characters are checked by configuration validation.
    let model = json!({"oneOf":[{"type":"string","minLength":1,"maxLength":64},{"const":null}]});
    // A one-radio coordinator may carry its radio inline; devices with several radios list them.
    coordinator["properties"]["model"] = model.clone();
    // A network coordinator's MAC address and a USB coordinator's `vvvv:pppp/serial`, by which a
    // search recognizes it elsewhere; their characters too are checked by validation.
    let mac = json!({"oneOf":[{"type":"string","minLength":17,"maxLength":17},{"const":null}]});
    coordinator["properties"]["mac"] = mac.clone();
    let usb = json!({"oneOf":[{"type":"string","minLength":11,"maxLength":74},{"const":null}]});
    coordinator["properties"]["usb"] = usb.clone();
    coordinator["required"] = json!(["id", "name", "backend", "transport"]);
    let device = crate::actions::object(
        json!({"id":crate::actions::uuid_schema(),"name":{"type":"string","minLength":1,"maxLength":512},"model":model,"mac":mac,"usb":usb,
            "radios":{"type":"array","minItems":1,"maxItems":crate::config::COORDINATOR_RADIOS,"items":radio}}),
        &["id", "name", "radios"],
    );
    crate::actions::object(
        json!({
            "networks":{"type":"array","maxItems":4,"items":schema()},
            "coordinators":{"type":"array","maxItems":crate::config::REGISTRY_RADIOS,"items":{"oneOf":[coordinator,device]}},
            "host_stack":crate::actions::object(json!({"enabled":{"type":"boolean"},"require_install_codes":{"type":"boolean"},"allow_unsecured_rejoins":{"type":"boolean"},
                "max_direct_children":{"type":"integer","minimum":*crate::config::HOST_DIRECT_CHILDREN.start(),"maximum":*crate::config::HOST_DIRECT_CHILDREN.end()},
                "csma_backoffs":{"type":"integer","minimum":*crate::config::HOST_CSMA_BACKOFFS.start(),"maximum":*crate::config::HOST_CSMA_BACKOFFS.end()},
                "frame_retries":{"type":"integer","minimum":*crate::config::HOST_FRAME_RETRIES.start(),"maximum":*crate::config::HOST_FRAME_RETRIES.end()},
                "cca_threshold_dbm":{"oneOf":[{"type":"integer","minimum":*crate::config::HOST_CCA_THRESHOLD_DBM.start(),"maximum":*crate::config::HOST_CCA_THRESHOLD_DBM.end()},{"const":null}]}}),&[])
        }),
        &["networks", "coordinators"],
    )
}
pub struct Prepared {
    pub candidate: Result<Box<Config>, crate::configuration::Issue>,
    pub base_revision: String,
    pub base_fingerprint: Option<String>,
}
pub fn candidate(
    current: &Config,
    network: NetworkConfig,
) -> Result<Config, crate::configuration::Issue> {
    let mut candidate = current.clone();
    if let Some(old) = candidate.networks.iter_mut().find(|n| n.id == network.id) {
        *old = network;
    } else {
        candidate.networks.push(network);
    }
    let document = toml::to_string(&candidate).map_err(|_| {
        crate::configuration::Issue::new(
            "invalid_configuration",
            "",
            "Configuration cannot be serialized.",
        )
    })?;
    crate::configuration::parse(&document)
}
/// The configuration without one network and its MQTT topic override. A registered
/// coordinator stays registered as a spare radio.
pub fn without(
    current: &Config,
    network: uuid::Uuid,
) -> Result<Config, crate::configuration::Issue> {
    let mut candidate = current.clone();
    candidate.networks.retain(|n| n.id != network);
    candidate.mqtt.base_topics.remove(&network);
    let document = toml::to_string(&candidate).map_err(|_| {
        crate::configuration::Issue::new(
            "invalid_configuration",
            "",
            "Configuration cannot be serialized.",
        )
    })?;
    crate::configuration::parse(&document)
}
pub fn schema() -> Value {
    use crate::actions::{object, uuid_schema};
    let path = json!({"type":"string","minLength":1,"maxLength":4096});
    let identity = object(
        json!({"certificate_file":path,"private_key_file":path}),
        &["certificate_file", "private_key_file"],
    );
    object(
        json!({
            "id":uuid_schema(),"coordinator_id":{"oneOf":[uuid_schema(),{"const":null}]},"name":{"type":"string","minLength":1,"maxLength":512},
            "backend":{"enum":["znp","ezsp","ember","espzb","zhs","deconz","xbee","emulator"]},
            "transport":path,"mode":{"enum":["attach","create"]},"autostart":{"type":"boolean"},"recovery":{"enum":["restore_blank","manual"]},
            "reconnect":{"type":"boolean"},"reconnect_limit_seconds":{"type":"integer","minimum":0,"maximum":86400},
            "backup_coordinator_id":{"oneOf":[uuid_schema(),{"const":null}]},"backup_takes_address":{"type":"boolean"},
            "serial":{"oneOf":[object(json!({"baud":{"type":"integer","minimum":9600,"maximum":2000000},"flow_control":{"enum":["none","software","hardware"]}}),&["baud","flow_control"]),{"const":null}]},
            "tls":{"oneOf":[object(json!({"server_name":{"type":"string","minLength":1,"maxLength":253},"ca_file":path,"client_identity":{"oneOf":[identity,{"const":null}]}}),&["server_name","ca_file"]),{"const":null}]},
            "transmit_power_dbm":{"oneOf":[{"type":"integer","minimum":-128,"maximum":127},{"const":null}]},
            "logging":{"oneOf":[object(json!({"level":{"enum":["off","error","warn","info","debug","trace"]},"expires_at":{"oneOf":[{"type":"string","format":"date-time","maxLength":64},{"const":null}]}}),&["level"]),{"const":null}]},
            "traffic_statistics":{"type":"boolean"},
            "xbee":{"oneOf":[object(json!({"api_mode":{"enum":[1,2]}}),&["api_mode"]),{"const":null}]}
        }),
        &["id", "name", "mode"],
    )
}
/// Backends whose `network.channel.set` broadcast and readback are implemented.
pub fn channel_supported(backend: &str) -> bool {
    matches!(
        backend,
        "emulator" | "ezsp" | "ember" | "znp" | "deconz" | "xbee" | "espzb" | "zhs"
    )
}
pub fn power_supported(backend: &str) -> bool {
    matches!(backend, "emulator" | "espzb" | "ezsp" | "ember" | "zhs")
}
/// The drivers in the order the configuration offers them, and whether this build has each.
const DRIVERS: [(&str, bool); 8] = [
    ("znp", cfg!(feature = "radio-znp")),
    ("ezsp", cfg!(feature = "radio-ezsp")),
    ("ember", cfg!(feature = "radio-ezsp")),
    ("espzb", cfg!(feature = "radio-espzb")),
    ("zhs", cfg!(feature = "radio-zhs")),
    ("deconz", cfg!(feature = "radio-deconz")),
    ("xbee", cfg!(feature = "radio-xbee")),
    ("emulator", true),
];
/// Whether this build includes the driver.
pub fn compiled(backend: &str) -> bool {
    DRIVERS.iter().any(|(id, built)| *id == backend && *built)
}
pub fn options() -> Value {
    let drivers = DRIVERS;
    json!({"drivers":drivers.into_iter().map(|(id,compiled)|json!({"id":id,"compiled":compiled,"transmit_power_management":power_supported(id),"channel_management":channel_supported(id)})).collect::<Vec<_>>(),
        "serial_available":cfg!(feature="radio-serial"),"baud_rates":[9600,19200,38400,57600,115200,230400,460800,921600,1000000,2000000],
        "flow_control":["none","software","hardware"],"network_address":"IP address and port","native_modes":["attach"],
        "channel_management":true,"transmit_power_management":true,"per_network_logging":true})
}
pub fn revision(value: &str) -> ApiResult<()> {
    if value.len() > 19
        || value
            .parse::<i64>()
            .map_or(true, |n| n < 1 || n.to_string() != value)
    {
        return Err(ApiError::invalid(
            "configuration revision must be a positive canonical decimal",
        ));
    }
    Ok(())
}

/// Whether an established network may take a radio of `backend` in its settings: it is
/// stopped, and its checkpoint's radio type and the new radio both have restore writers, so
/// `network.recover` can move it there with the requester's acceptance before it starts.
pub fn movable(old: &crate::model::Network, backend: &str) -> bool {
    old.state == "stopped" && movable_between(&old.backend, backend)
}
/// Radio types a network's checkpoint can move between: Z-Stack, EmberZNet, the host stack,
/// deCONZ and ESPZB, except deCONZ and ESPZB networks onto the host stack.
pub fn movable_between(from: &str, to: &str) -> bool {
    crate::coordinator_migration::Destination::of(to).is_some_and(|destination| {
        crate::coordinator_migration::movable(
            crate::coordinator_migration::family(from),
            destination,
        )
    })
}
/// Reassignment of owned security state must use the restore boundary, never a file edit.
pub fn assignment_issues(
    current: &Config,
    candidate: &Config,
    inventory: &Inventory,
) -> Vec<crate::configuration::Issue> {
    let mut issues = vec![];
    for n in &candidate.networks {
        let Some(old) = inventory.networks.get(&n.id) else {
            continue;
        };
        let next = candidate.resolved_network(n);
        let previous = current.networks.iter().find(|v| v.id == n.id);
        let changed = previous.is_some_and(|v| {
            let mut before = current.resolved_network(v);
            let mut after = next.clone();
            for item in [&mut before, &mut after].into_iter().flatten() {
                item.coordinator_id = Some(item.coordinator_id.unwrap_or(item.id));
                item.name.clear();
                item.autostart = false;
                item.recovery = crate::config::RecoveryPolicy::default();
                item.reconnect = true;
                item.reconnect_limit_seconds = crate::config::RECONNECT_LIMIT_DEFAULT;
                // The backup radio is used only after giving up; choosing it attaches nothing.
                item.backup_coordinator_id = None;
                item.backup_takes_address = false;
                // Log levels and traffic statistics apply live to a running network.
                item.logging = None;
                item.traffic_statistics = false;
            }
            serde_json::to_value(before).ok() != serde_json::to_value(after).ok()
        });
        if changed && old.state != "stopped" {
            issues.push(crate::configuration::Issue::new(
                "network_stop_required",
                &format!("networks.{}", n.id),
                "Stop every affected network before changing coordinator assignment, connection or transmit power.",
            ));
        }
        // While the network runs on its backup radio, its settings keep naming the main
        // radio, and both radios stay as they are until it moves back.
        if let Some(run) = &old.on_backup {
            let previous = previous.map(|v| (v.coordinator_id, v.backup_coordinator_id));
            if previous != Some((n.coordinator_id, n.backup_coordinator_id))
                || candidate.radio(run.backup_coordinator_id).is_none()
                || candidate
                    .networks
                    .iter()
                    .any(|v| v.coordinator_id == Some(run.backup_coordinator_id))
            {
                issues.push(crate::configuration::Issue::new(
                    "move_back_required",
                    &format!("networks.{}", n.id),
                    "This network runs on its backup radio. Move it back to the main radio before changing either radio.",
                ));
            }
            continue;
        }
        if next.is_some()
            && !next.as_ref().is_some_and(|r| movable(old, &r.backend))
            && old.coordinator_identity.is_some()
            && n.coordinator_id.unwrap_or(n.id)
                != old
                    .identity_coordinator_id
                    .or(old.coordinator_id)
                    .unwrap_or(old.id)
        {
            issues.push(crate::configuration::Issue::new("migration_required", &format!("networks.{}",n.id),
                "This network has established radio security state. Restore and verify it on the destination coordinator before reassignment; coordinator migration is not implemented in this build."));
        }
    }
    // ZigbeeHostStack settings apply when a network on it starts; turning the driver on or
    // off is checked by configuration validation instead.
    if current.host_stack.network_settings() != candidate.host_stack.network_settings()
        && current.networks.iter().any(|n| {
            current
                .resolved_network(n)
                .is_some_and(|r| r.backend == "zhs")
                && inventory
                    .networks
                    .get(&n.id)
                    .is_some_and(|i| i.state != "stopped")
        })
    {
        issues.push(crate::configuration::Issue::new(
            "network_stop_required",
            "host_stack",
            "Stop every network that runs on ZigbeeHostStack before changing its settings.",
        ));
    }
    issues
}
