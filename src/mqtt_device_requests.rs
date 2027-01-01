//! Device, binding, reporting and network-map management requests of the pinned Zigbee2MQTT
//! wire contract (`lib/types/api.ts`, GPL-3.0: field names and shapes only, no code). Requests
//! made of several operations run one step at a time; the application task resolves each
//! step against the current inventory (`crate::app` `mqtt_management`).
use crate::model::*;
use serde_json::{Map, Value, json};
use uuid::Uuid;

/// Zigbee cluster names as zigbee-herdsman names them (MIT, protocol identifiers only), for
/// requests naming clusters that way.
pub const CLUSTERS: [(&str, u16); 36] = [
    ("genBasic", 0x0000),
    ("genPowerCfg", 0x0001),
    ("genDeviceTempCfg", 0x0002),
    ("genIdentify", 0x0003),
    ("genGroups", 0x0004),
    ("genScenes", 0x0005),
    ("genOnOff", 0x0006),
    ("genOnOffSwitchCfg", 0x0007),
    ("genLevelCtrl", 0x0008),
    ("genAlarms", 0x0009),
    ("genTime", 0x000a),
    ("genAnalogInput", 0x000c),
    ("genBinaryInput", 0x000f),
    ("genMultistateInput", 0x0012),
    ("genOta", 0x0019),
    ("genPollCtrl", 0x0020),
    ("closuresDoorLock", 0x0101),
    ("closuresWindowCovering", 0x0102),
    ("hvacThermostat", 0x0201),
    ("hvacFanCtrl", 0x0202),
    ("hvacUserInterfaceCfg", 0x0204),
    ("lightingColorCtrl", 0x0300),
    ("msIlluminanceMeasurement", 0x0400),
    ("msTemperatureMeasurement", 0x0402),
    ("msPressureMeasurement", 0x0403),
    ("msFlowMeasurement", 0x0404),
    ("msRelativeHumidity", 0x0405),
    ("msOccupancySensing", 0x0406),
    ("msSoilMoisture", 0x0408),
    ("msCO2", 0x040d),
    ("pm25Measurement", 0x042a),
    ("ssIasZone", 0x0500),
    ("ssIasWd", 0x0502),
    ("seMetering", 0x0702),
    ("haElectricalMeasurement", 0x0b04),
    ("manuSpecificTuya", 0xef00),
];
/// Clusters `device/bind` tries when the request names none (Zigbee2MQTT's candidates).
pub const BIND_CANDIDATES: [u16; 11] = [
    0x0005, 0x0006, 0x0008, 0x0300, 0x0102, 0x0201, 0x0400, 0x0402, 0x0405, 0x0408, 0x040d,
];
/// Attribute names zigbee-herdsman gives the attributes zeesm configures reporting for.
const ATTRIBUTES: [(u16, &str, u16); 13] = [
    (0x0001, "batteryVoltage", 0x0020),
    (0x0001, "batteryPercentageRemaining", 0x0021),
    (0x0006, "onOff", 0x0000),
    (0x0008, "currentLevel", 0x0000),
    (0x0300, "currentHue", 0x0000),
    (0x0300, "currentSaturation", 0x0001),
    (0x0300, "currentX", 0x0003),
    (0x0300, "currentY", 0x0004),
    (0x0300, "colorTemperature", 0x0007),
    (0x0400, "measuredValue", 0x0000),
    (0x0402, "measuredValue", 0x0000),
    (0x0405, "measuredValue", 0x0000),
    (0x0406, "occupancy", 0x0000),
];
/// An attribute's zigbee-herdsman name where zeesm knows it, otherwise its number, as
/// Zigbee2MQTT reports attributes it has no name for.
pub fn attribute_name(cluster: u16, attribute: u16) -> Value {
    ATTRIBUTES
        .iter()
        .find(|(c, _, a)| *c == cluster && *a == attribute)
        .map_or_else(|| json!(attribute), |(_, name, _)| json!(name))
}
/// A cluster as a number, a zigbee-herdsman name or a zeesm standard cluster name.
pub fn cluster(value: &Value) -> Option<u16> {
    if let Some(n) = crate::json_numbers::unsigned(value) {
        return u16::try_from(n).ok();
    }
    let name = value.as_str()?;
    CLUSTERS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, id)| *id)
        .or_else(|| {
            crate::zcl_types::clusters()
                .iter()
                .find(|c| c.key == name)
                .map(|c| c.id)
        })
}
/// The herdsman name of a cluster, or its number.
pub fn cluster_name(id: u16) -> Value {
    CLUSTERS
        .iter()
        .find(|(_, c)| *c == id)
        .map_or_else(|| json!(id), |(n, _)| json!(n))
}
/// An attribute of a cluster as a number or a zigbee-herdsman name.
pub fn attribute(cluster: u16, value: &Value) -> Option<u16> {
    if let Some(n) = crate::json_numbers::unsigned(value) {
        return u16::try_from(n).ok();
    }
    let name = value.as_str()?;
    ATTRIBUTES
        .iter()
        .find(|(c, n, _)| *c == cluster && *n == name)
        .map(|(_, _, a)| *a)
}

#[derive(Clone)]
pub enum DeviceRequest {
    /// Leave (unless forced), then delete the record. Rediscovery stays suppressed until the
    /// record is restored, whatever `block` says.
    Remove {
        id: String,
        force: bool,
        block: bool,
    },
    /// Options zeesm models: `ha_exposure` and writable device properties.
    Options {
        id: String,
        options: Map<String, Value>,
    },
    /// Interview again, which runs the device's setup plan again.
    Configure(String),
    Reporting {
        id: String,
        endpoint: Value,
        cluster: Value,
        attribute: Value,
        minimum: u64,
        maximum: u64,
        change: Option<u64>,
    },
    ReportingRead {
        id: String,
        endpoint: Value,
        cluster: Value,
        attributes: Vec<Value>,
    },
    Bind {
        unbind: bool,
        from: String,
        from_endpoint: Value,
        to: Value,
        to_endpoint: Option<Value>,
        clusters: Option<Vec<Value>>,
    },
    /// Remove the binding records of a device (all, or those to the listed devices).
    BindsClear {
        target: String,
        ieee_list: Option<Vec<String>>,
        attempted: Vec<Uuid>,
    },
    /// Remove one device endpoint from every group.
    MembersRemoveAll {
        device: String,
        endpoint: Value,
        attempted: Vec<Uuid>,
    },
    CoordinatorCheck,
    NetworkMap {
        kind: &'static str,
    },
}
/// Requests that are part of the pinned contract but that zeesm answers with an error, and why.
pub fn unsupported(operation: &str) -> Option<&'static str> {
    Some(match operation {
        "device/ota_update/check/downgrade" => {
            "Firmware sources list newer images only; stage an older image and request device/ota_update/update with its artifact_id and allow_downgrade"
        }
        "device/ota_update/update/downgrade" => {
            "Downgrades install a staged image: request device/ota_update/update with its artifact_id and allow_downgrade"
        }
        "device/ota_update/update/abort" => {
            "A transfer the device has started is not aborted over MQTT; cancel the update operation through the web interface, the HTTP API or MCP"
        }
        "device/ota_update/schedule/downgrade" => {
            "Scheduled updates install the update a firmware check found, never an older image; downgrades install a staged image with device/ota_update/update"
        }
        "device/generate_external_definition" => {
            "zeesm does not run external converters; device support comes from compiled profiles"
        }
        "backup" => {
            "Backups over MQTT use the zeesm network/backup and network/backup/export extensions"
        }
        "extension/save" | "extension/remove" | "converter/save" | "converter/remove" => {
            "zeesm does not run external code supplied over MQTT"
        }
        _ => return None,
    })
}
/// Zigbee2MQTT device options (`Zigbee2MQTTDeviceOptions` and the device settings schema of the
/// pinned contract) that zeesm does not have, and why.
pub fn device_option_refusal(key: &str) -> Option<&'static str> {
    Some(match key {
        "friendly_name" => "rename a device with device/rename",
        "retain"
        | "qos"
        | "retention"
        | "throttle"
        | "debounce"
        | "debounce_ignore"
        | "filtered_attributes" => {
            "MQTT publication settings apply to the whole connector ([mqtt].retain_state); zeesm has no per-device publication settings"
        }
        "optimistic" | "filtered_optimistic" => {
            "zeesm publishes only state a device reported; requested state is never published as state"
        }
        "filtered_cache" => "zeesm keeps no attribute cache to filter",
        "disabled" => {
            "zeesm does not disable devices; ha_exposure none keeps a device out of Home Assistant and device/remove removes it"
        }
        "description" => "zeesm devices have a name only; change it with device/rename",
        "icon" => "device icons name files or URLs; zeesm stores none",
        "homeassistant" => {
            "Home Assistant entities follow the device's capabilities; rename them in Home Assistant"
        }
        "disable_automatic_update_check" => {
            "zeesm never checks for firmware updates on its own; checks run only on request"
        }
        _ => return None,
    })
}
fn text(value: &Value) -> ApiResult<String> {
    value
        .as_str()
        .filter(|v| !v.trim().is_empty() && v.len() <= 128 && !v.chars().any(char::is_control))
        .map(String::from)
        .ok_or_else(|| ApiError::invalid("identifier must be 1..128 bytes of visible text"))
}
fn shape(value: &Value, keys: &[&str]) -> ApiResult<()> {
    if value.as_object().is_some_and(|v| {
        v.keys()
            .all(|k| k == "transaction" || keys.contains(&k.as_str()))
    }) {
        Ok(())
    } else {
        Err(ApiError::invalid("unsupported request fields"))
    }
}
fn flag(value: &Value, key: &str) -> ApiResult<bool> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(v)) => Ok(*v),
        Some(_) => Err(ApiError::invalid(format!("{key} must be a boolean"))),
    }
}
/// An endpoint selector: a number from 1 to 240, a component key or `default`.
fn endpoint(value: Option<&Value>) -> ApiResult<Value> {
    let value = value.cloned().unwrap_or(json!("default"));
    let valid = value
        .as_str()
        .is_some_and(|v| !v.is_empty() && v.len() <= 64 && !v.chars().any(char::is_control))
        || crate::json_numbers::unsigned(&value).is_some_and(|n| (1..=240).contains(&n));
    if valid {
        Ok(value)
    } else {
        Err(ApiError::invalid(
            "endpoint must be a bounded name or integer in 1..240",
        ))
    }
}
/// The `device.availability.set` arguments for a Zigbee2MQTT per-device `availability` option:
/// `false` stops tracking, `true` tracks with the gateway's timeout, an object tracks with its
/// own `timeout` in minutes (1 to 10,080) and, as a zeesm extension, its own `ping`; null returns
/// every setting to the gateway's.
pub fn availability_option(value: &Value) -> ApiResult<Value> {
    match value {
        Value::Null => Ok(json!({"tracked":null,"timeout_seconds":null,"ping":null})),
        Value::Bool(tracked) => Ok(json!({"tracked":tracked})),
        Value::Object(object) => {
            if object.is_empty() || object.keys().any(|k| k != "timeout" && k != "ping") {
                return Err(ApiError::invalid(
                    "availability takes true, false, null or an object with timeout (minutes) and ping",
                ));
            }
            let mut arguments = json!({"tracked":true});
            if let Some(timeout) = object.get("timeout") {
                let minutes = crate::json_numbers::unsigned(timeout)
                    .filter(|m| (1..=10_080).contains(m))
                    .ok_or_else(|| {
                        ApiError::invalid("availability timeout must be 1 to 10080 minutes")
                    })?;
                arguments["timeout_seconds"] = json!(minutes * 60);
            }
            if let Some(ping) = object.get("ping") {
                arguments["ping"] = json!(
                    ping.as_bool()
                        .ok_or_else(|| ApiError::invalid("availability ping must be a boolean"))?
                );
            }
            Ok(arguments)
        }
        _ => Err(ApiError::invalid(
            "availability takes true, false, null or an object with timeout (minutes) and ping",
        )),
    }
}
fn interval(value: &Value, key: &str) -> ApiResult<u64> {
    crate::json_numbers::unsigned(&value[key])
        .filter(|v| *v <= 65535)
        .ok_or_else(|| ApiError::invalid(format!("{key} must be an integer from 0 to 65535")))
}
impl DeviceRequest {
    pub fn parse(operation: &str, value: &Value) -> Option<ApiResult<Self>> {
        Some(match operation {
            "device/remove" => (|| {
                shape(
                    value,
                    &["id", "force", "block", "keep_config", "clear_cache"],
                )?;
                flag(value, "keep_config")?;
                flag(value, "clear_cache")?;
                Ok(Self::Remove {
                    id: text(&value["id"])?,
                    force: flag(value, "force")?,
                    block: flag(value, "block")?,
                })
            })(),
            "device/options" => (|| {
                shape(value, &["id", "options"])?;
                let options = value["options"]
                    .as_object()
                    .filter(|o| !o.is_empty() && o.len() <= 32)
                    .cloned()
                    .ok_or_else(|| ApiError::invalid("options must name 1 to 32 options"))?;
                // Refused before any option applies.
                if let Some((key, reason)) = options
                    .keys()
                    .find_map(|k| device_option_refusal(k).map(|r| (k, r)))
                {
                    return Err(ApiError::new(
                        422,
                        "unsupported_setting",
                        format!("options.{key}: {reason}"),
                    ));
                }
                Ok(Self::Options {
                    id: text(&value["id"])?,
                    options,
                })
            })(),
            "device/configure" => (|| {
                let id = if value.is_string() {
                    value
                } else {
                    shape(value, &["id"])?;
                    &value["id"]
                };
                Ok(Self::Configure(text(id)?))
            })(),
            "device/reporting/configure" | "device/configure_reporting" => (|| {
                shape(
                    value,
                    &[
                        "id",
                        "endpoint",
                        "cluster",
                        "attribute",
                        "minimum_report_interval",
                        "maximum_report_interval",
                        "reportable_change",
                        "option",
                    ],
                )?;
                if value
                    .get("option")
                    .is_some_and(|o| o.as_object().is_none_or(|o| !o.is_empty()))
                {
                    return Err(ApiError::invalid(
                        "reporting options (manufacturer codes) are not accepted; zeesm uses the profile's mapping",
                    ));
                }
                let change = match value.get("reportable_change") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(
                        crate::json_numbers::unsigned(v)
                            .filter(|v| *v <= 65534)
                            .ok_or_else(|| {
                                ApiError::invalid("reportable_change must be 0 to 65534")
                            })?,
                    ),
                };
                Ok(Self::Reporting {
                    id: text(&value["id"])?,
                    endpoint: endpoint(value.get("endpoint"))?,
                    cluster: value["cluster"].clone(),
                    attribute: value["attribute"].clone(),
                    minimum: interval(value, "minimum_report_interval")?,
                    maximum: interval(value, "maximum_report_interval")?,
                    change,
                })
            })(),
            "device/reporting/read" => (|| {
                shape(
                    value,
                    &["id", "endpoint", "cluster", "configs", "manufacturer_code"],
                )?;
                if value.get("manufacturer_code").is_some_and(|v| !v.is_null()) {
                    return Err(ApiError::invalid(
                        "manufacturer_code is not accepted; zeesm uses the profile's mapping",
                    ));
                }
                let attributes = value["configs"]
                    .as_array()
                    .filter(|c| !c.is_empty() && c.len() <= 8)
                    .ok_or_else(|| ApiError::invalid("configs must list 1 to 8 attributes"))?
                    .iter()
                    .map(|c| {
                        if c.get("direction").is_some_and(|d| *d != 0) {
                            return Err(ApiError::invalid(
                                "only reports the device sends (direction 0) are read",
                            ));
                        }
                        Ok(c["attribute"].clone())
                    })
                    .collect::<ApiResult<Vec<_>>>()?;
                Ok(Self::ReportingRead {
                    id: text(&value["id"])?,
                    endpoint: endpoint(value.get("endpoint"))?,
                    cluster: value["cluster"].clone(),
                    attributes,
                })
            })(),
            "device/bind" | "device/unbind" => (|| {
                shape(
                    value,
                    &[
                        "from",
                        "from_endpoint",
                        "to",
                        "to_endpoint",
                        "clusters",
                        "skip_disable_reporting",
                    ],
                )?;
                if value
                    .get("skip_disable_reporting")
                    .is_some_and(|v| *v != true)
                {
                    return Err(ApiError::invalid(
                        "automatic reporting suppression is unavailable; retain existing reporting",
                    ));
                }
                let to = match &value["to"] {
                    Value::String(_) => json!(text(&value["to"])?),
                    v if crate::json_numbers::unsigned(v).is_some_and(|n| n <= 65527) => v.clone(),
                    _ => {
                        return Err(ApiError::invalid(
                            "to must name a device, a group or the coordinator",
                        ));
                    }
                };
                let clusters = match value.get("clusters") {
                    None | Some(Value::Null) => None,
                    Some(Value::Array(c)) if !c.is_empty() && c.len() <= 16 => Some(c.clone()),
                    Some(_) => {
                        return Err(ApiError::invalid("clusters must list 1 to 16 clusters"));
                    }
                };
                Ok(Self::Bind {
                    unbind: operation == "device/unbind",
                    from: text(&value["from"])?,
                    from_endpoint: endpoint(value.get("from_endpoint"))?,
                    to,
                    to_endpoint: match value.get("to_endpoint") {
                        None | Some(Value::Null) => None,
                        Some(v) => Some(endpoint(Some(v))?),
                    },
                    clusters,
                })
            })(),
            "device/binds/clear" => (|| {
                shape(value, &["target", "ieee_list"])?;
                let ieee_list = match value.get("ieee_list") {
                    None | Some(Value::Null) => None,
                    Some(Value::Array(list)) if list.len() <= 256 => Some(
                        list.iter()
                            .map(|v| {
                                v.as_str()
                                    .filter(|v| crate::topology::ieee(v))
                                    .map(str::to_ascii_lowercase)
                                    .ok_or_else(|| {
                                        ApiError::invalid("ieee_list must list IEEE addresses")
                                    })
                            })
                            .collect::<ApiResult<Vec<_>>>()?,
                    ),
                    Some(_) => return Err(ApiError::invalid("ieee_list must list IEEE addresses")),
                };
                Ok(Self::BindsClear {
                    target: text(&value["target"])?,
                    ieee_list,
                    attempted: vec![],
                })
            })(),
            "group/members/remove_all" => (|| {
                shape(value, &["device", "endpoint", "skip_disable_reporting"])?;
                if value
                    .get("skip_disable_reporting")
                    .is_some_and(|v| *v != true)
                {
                    return Err(ApiError::invalid(
                        "automatic reporting suppression is unavailable; retain existing reporting",
                    ));
                }
                Ok(Self::MembersRemoveAll {
                    device: text(&value["device"])?,
                    endpoint: endpoint(value.get("endpoint"))?,
                    attempted: vec![],
                })
            })(),
            "group/options" => (|| {
                shape(value, &["id", "options"])?;
                text(&value["id"])?;
                Err(ApiError::invalid(
                    "zeesm groups have no options; rename a group with group/rename",
                ))
            })(),
            "coordinator_check" => (|| {
                if value != "" {
                    shape(value, &[])?;
                }
                Ok(Self::CoordinatorCheck)
            })(),
            "networkmap" => (|| {
                let (kind, routes) = match value {
                    Value::String(kind) => (kind.as_str(), false),
                    _ => {
                        shape(value, &["type", "routes"])?;
                        (value["type"].as_str().unwrap_or(""), flag(value, "routes")?)
                    }
                };
                if routes {
                    return Err(ApiError::invalid(
                        "routing tables are not collected; request the map with routes false",
                    ));
                }
                let kind = match kind {
                    "raw" => "raw",
                    "graphviz" => "graphviz",
                    "plantuml" => "plantuml",
                    _ => return Err(ApiError::invalid("type must be raw, graphviz or plantuml")),
                };
                Ok(Self::NetworkMap { kind })
            })(),
            _ => return None,
        })
    }
    pub fn cost(&self) -> usize {
        match self {
            Self::Remove { id, .. } | Self::Configure(id) => id.capacity(),
            Self::Options { id, options } => {
                id.capacity() + crate::app::scheduling::value_cost(&Value::Object(options.clone()))
            }
            Self::Reporting { id, .. } | Self::ReportingRead { id, .. } => id.capacity() + 256,
            Self::Bind { from, clusters, .. } => {
                from.capacity() + 256 + clusters.as_ref().map_or(0, |c| c.len() * 64)
            }
            Self::BindsClear {
                target, ieee_list, ..
            } => {
                target.capacity()
                    + ieee_list.as_ref().map_or(0, |l| l.len() * 24)
                    + super::STEP_LIMIT as usize * 16
            }
            Self::MembersRemoveAll { device, .. } => {
                device.capacity() + super::STEP_LIMIT as usize * 16
            }
            Self::CoordinatorCheck | Self::NetworkMap { .. } => 0,
        }
    }
    /// Device removal: the device leaves and its record is deleted.
    pub fn destructive(&self) -> bool {
        matches!(self, Self::Remove { .. })
    }
    /// Answered from data the gateway holds, without an operation.
    pub fn query(&self) -> bool {
        matches!(self, Self::CoordinatorCheck | Self::NetworkMap { .. })
    }
    pub fn canonical(&self) -> Value {
        match self {
            Self::Remove { id, force, block } => {
                json!({"id":id,"block":block,"force":force,"keep_config":false,"clear_cache":false})
            }
            Self::Options { id, .. } | Self::Configure(id) => json!({"id":id}),
            Self::Reporting {
                id,
                endpoint,
                cluster,
                attribute,
                minimum,
                maximum,
                change,
            } => {
                let mut v = json!({"id":id,"endpoint":endpoint,"cluster":cluster,"attribute":attribute,
                    "minimum_report_interval":minimum,"maximum_report_interval":maximum});
                if let Some(change) = change {
                    v["reportable_change"] = json!(change);
                }
                v
            }
            Self::ReportingRead {
                id,
                endpoint,
                cluster,
                ..
            } => json!({"id":id,"endpoint":endpoint,"cluster":cluster}),
            Self::Bind {
                from,
                from_endpoint,
                to,
                to_endpoint,
                ..
            } => {
                json!({"from":from,"from_endpoint":from_endpoint,"to":to,"to_endpoint":to_endpoint})
            }
            Self::BindsClear {
                target, ieee_list, ..
            } => {
                let mut v = json!({"target":target});
                if let Some(list) = ieee_list {
                    v["ieee_list"] = json!(list);
                }
                v
            }
            Self::MembersRemoveAll {
                device, endpoint, ..
            } => json!({"device":device,"endpoint":endpoint}),
            Self::CoordinatorCheck | Self::NetworkMap { .. } => json!({}),
        }
    }
    /// Whether another step follows the one that just finished.
    pub fn continues(&self, step: u16, operation: &Value) -> bool {
        let succeeded = operation["status"] == "succeeded";
        match self {
            Self::Remove { force, .. } => !force && step == 0 && succeeded,
            Self::Options { .. }
            | Self::ReportingRead { .. }
            | Self::Bind { .. }
            | Self::BindsClear { .. }
            | Self::MembersRemoveAll { .. } => true,
            _ => false,
        }
    }
    /// Remember what a finished step touched, so the next resolution moves past it.
    pub fn record(&mut self, detail: &Value) {
        let id = detail["record"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok());
        match (self, id) {
            (Self::BindsClear { attempted, .. }, Some(id))
            | (Self::MembersRemoveAll { attempted, .. }, Some(id)) => attempted.push(id),
            _ => {}
        }
    }
    /// The reply once no step is left, from the steps' outcomes.
    pub fn finished(&self, outcomes: &[Value], transaction: Value) -> Value {
        let failed = outcomes.iter().filter(|o| o["status"] != "succeeded");
        let first_error = failed
            .clone()
            .find_map(|o| o["error"].as_str().map(String::from));
        match self {
            Self::Bind { .. } => {
                let names = |ok: bool| {
                    outcomes
                        .iter()
                        .filter(|o| (o["status"] == "succeeded") == ok)
                        .map(|o| o["detail"]["cluster"].clone())
                        .collect::<Vec<_>>()
                };
                let (done, failed) = (names(true), names(false));
                if done.is_empty() {
                    let message = if failed.is_empty() {
                        "no cluster of the source endpoint can be bound to the target".to_owned()
                    } else {
                        first_error.unwrap_or_else(|| "no cluster could be bound".into())
                    };
                    return super::response(json!({}), Some(&message), transaction);
                }
                let mut data = self.canonical();
                data["clusters"] = json!(done);
                data["failed"] = json!(failed);
                super::response(data, None, transaction)
            }
            Self::ReportingRead { .. } => {
                if let Some(error) = first_error {
                    return super::response(json!({}), Some(&error), transaction);
                }
                let mut data = self.canonical();
                data["configs"] = json!(
                    outcomes
                        .iter()
                        .map(|o| {
                            let c = &o["result"]["configuration"];
                            let mut v = json!({"attribute":o["detail"]["attribute"],"status":0,"direction":0,
                                "minimum_report_interval":c["minimum_interval_s"],
                                "maximum_report_interval":c["maximum_interval_s"]});
                            if !c["change_raw"].is_null() {
                                v["reportable_change"] = c["change_raw"].clone();
                            }
                            v
                        })
                        .collect::<Vec<_>>()
                );
                super::response(data, None, transaction)
            }
            Self::Options { options, .. } => {
                if let Some(error) = first_error {
                    return super::response(json!({}), Some(&error), transaction);
                }
                let mut from = Map::new();
                for outcome in outcomes {
                    if let Some(previous) = outcome["detail"]["from"].as_object() {
                        from.extend(previous.clone());
                    }
                }
                let mut data = self.canonical();
                data["from"] = Value::Object(from);
                data["to"] = Value::Object(options.clone());
                data["restart_required"] = json!(false);
                super::response(data, None, transaction)
            }
            _ => match first_error {
                Some(error) => super::response(json!({}), Some(&error), transaction),
                None => super::response(self.canonical(), None, transaction),
            },
        }
    }
    /// The reply when the last step ends the request.
    pub fn response(&self, operation: &Value, outcomes: &[Value], transaction: Value) -> Value {
        if operation["status"] != "succeeded" {
            let message = operation["error"]["message"]
                .as_str()
                .unwrap_or("operation did not succeed");
            let message = match self {
                Self::Remove { force: false, .. } if outcomes.len() == 1 => format!(
                    "{message}. The device did not confirm leaving; request again with force true to delete its record"
                ),
                _ => message.to_owned(),
            };
            return super::response(json!({}), Some(&message), transaction);
        }
        self.finished(outcomes, transaction)
    }
}
/// A node's label line: its name, IEEE address and network address.
fn node_label(node: &Value) -> String {
    let address = node["networkAddress"]
        .as_u64()
        .map_or_else(|| "unknown".to_owned(), |a| format!("0x{a:04x}"));
    format!(
        "{}|{} ({address})|{}",
        node["friendlyName"].as_str().unwrap_or(""),
        node["ieeeAddr"].as_str().unwrap_or(""),
        node["type"].as_str().unwrap_or("")
    )
}
/// Text for a quoted Graphviz or PlantUML string: quotes and backslashes dropped.
fn quoted(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '"' | '\\') && !c.is_control())
        .collect()
}
/// A raw network map as Graphviz: one record per node, one edge per neighbor observation
/// labelled with its LQI, solid towards routers and dashed towards end devices.
pub fn render_graphviz(map: &Value) -> String {
    let mut out = String::from("digraph G {\nnode[shape=record];\n");
    for node in map["nodes"].as_array().into_iter().flatten() {
        let style = match node["type"].as_str() {
            Some("Coordinator") => "bold, filled",
            Some("Router") => "rounded, filled",
            _ => "rounded, dashed",
        };
        out.push_str(&format!(
            "  \"{}\" [style=\"{style}\", label=\"{{{}}}\"];\n",
            quoted(node["ieeeAddr"].as_str().unwrap_or("")),
            quoted(&node_label(node))
        ));
    }
    for link in map["links"].as_array().into_iter().flatten() {
        let style = if link["deviceType"] == 2 {
            "dashed"
        } else {
            "solid"
        };
        out.push_str(&format!(
            "  \"{}\" -> \"{}\" [style={style}, label=\"{}\"];\n",
            quoted(link["source"]["ieeeAddr"].as_str().unwrap_or("")),
            quoted(link["target"]["ieeeAddr"].as_str().unwrap_or("")),
            link["lqi"]
        ));
    }
    out.push_str("}\n");
    out
}
/// A raw network map as PlantUML: one card per node and one labelled arrow per neighbor
/// observation.
pub fn render_plantuml(map: &Value) -> String {
    let alias = |ieee: &str| format!("n{}", quoted(ieee).trim_start_matches("0x"));
    let mut out = String::from("@startuml\n");
    for node in map["nodes"].as_array().into_iter().flatten() {
        let ieee = node["ieeeAddr"].as_str().unwrap_or("");
        out.push_str(&format!(
            "card \"{}\" as {}\n",
            quoted(&node_label(node).replace('|', " ")),
            alias(ieee)
        ));
    }
    for link in map["links"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "{} --> {} : {}\n",
            alias(link["source"]["ieeeAddr"].as_str().unwrap_or("")),
            alias(link["target"]["ieeeAddr"].as_str().unwrap_or("")),
            link["lqi"]
        ));
    }
    out.push_str("@enduml\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zigbee2mqtt_device_options_zeesm_lacks_are_refused_before_any_applies() {
        for key in [
            "friendly_name",
            "retain",
            "qos",
            "retention",
            "throttle",
            "debounce",
            "debounce_ignore",
            "filtered_attributes",
            "filtered_cache",
            "optimistic",
            "filtered_optimistic",
            "disabled",
            "description",
            "icon",
            "homeassistant",
            "disable_automatic_update_check",
        ] {
            let request = json!({"id":"lamp","options":{"ha_exposure":"none",key:true}});
            let Some(Err(error)) = DeviceRequest::parse("device/options", &request) else {
                panic!("{key} accepted");
            };
            assert_eq!(error.code, "unsupported_setting", "{key}");
            assert!(
                error.message.starts_with(&format!("options.{key}: ")),
                "{}",
                error.message
            );
        }
        // Exposure, availability and writable properties resolve against the device later.
        for options in [
            json!({"ha_exposure":"mqtt"}),
            json!({"availability":{"timeout":5}}),
            json!({"power_on_behavior":"previous"}),
        ] {
            let request = json!({"id":"lamp","options":options});
            assert!(
                matches!(
                    DeviceRequest::parse("device/options", &request),
                    Some(Ok(_))
                ),
                "{options}"
            );
        }
    }

    #[test]
    fn availability_options_map_to_device_availability_settings() {
        assert_eq!(
            availability_option(&json!(false)).unwrap(),
            json!({"tracked":false})
        );
        assert_eq!(
            availability_option(&json!(true)).unwrap(),
            json!({"tracked":true})
        );
        assert_eq!(
            availability_option(&Value::Null).unwrap(),
            json!({"tracked":null,"timeout_seconds":null,"ping":null})
        );
        assert_eq!(
            availability_option(&json!({"timeout":10})).unwrap(),
            json!({"tracked":true,"timeout_seconds":600})
        );
        assert_eq!(
            availability_option(&json!({"timeout":1440,"ping":false})).unwrap(),
            json!({"tracked":true,"timeout_seconds":86400,"ping":false})
        );
        for refused in [
            json!({}),
            json!({"timeout":0}),
            json!({"timeout":10081}),
            json!({"timeout":"10"}),
            json!({"ping":"yes"}),
            json!({"active":{"timeout":10}}),
            json!(10),
            json!("off"),
        ] {
            let error = availability_option(&refused).unwrap_err();
            assert_eq!(error.status, 422, "{refused}");
        }
    }
}
