//! Original translation of the pinned Z2M public wire shapes; no device logic.
use crate::model::*;
use serde_json::{Value, json};
use uuid::Uuid;
#[path = "mqtt_device_requests.rs"]
mod devices;
#[path = "mqtt_groups.rs"]
mod groups;
#[path = "mqtt_options.rs"]
pub mod options;
pub use devices::{DeviceRequest, availability_option};
pub use groups::GroupRequest;
pub(crate) use groups::command as group_command;

/// Most operations one management request runs.
pub const STEP_LIMIT: u16 = 64;
/// What `network/recover` may accept; failover and move back accept only the first.
const RESTORE_ARGUMENTS: &[&str] = &[
    "accept_incomplete_devices",
    "accept_firmware_change",
    "adopt_radio",
    "replace_network",
    "erase_other_network",
];
/// `bridge/info` `supported_operations`: every request topic this connector serves.
pub const SUPPORTED: &[&str] = &[
    "permit_join",
    "install_code/add",
    "health_check",
    "coordinator_check",
    "networkmap",
    "runtime",
    "device/interview",
    "device/rename",
    "device/remove",
    "device/options",
    "device/configure",
    "device/reporting/configure",
    "device/configure_reporting",
    "device/reporting/read",
    "device/bind",
    "device/unbind",
    "device/binds/clear",
    "device/ota_update/check",
    "device/ota_update/update",
    "device/ota_update/schedule",
    "device/ota_update/unschedule",
    "group/add",
    "group/rename",
    "group/remove",
    "group/members/add",
    "group/members/remove",
    "group/members/remove_all",
    "group/options",
    "network/create",
    "network/start",
    "network/stop",
    "network/restart",
    "network/map/scan",
    "network/channel/scan",
    "network/settings",
    "network/settings/set",
    "touchlink/scan",
    "touchlink/identify",
    "touchlink/factory_reset",
    "action",
    "restart",
    "network/backup",
    "network/backup/export",
    "network/recover",
    "network/failover",
    "network/move_back",
    "device/ota_update/check/downgrade",
    "device/ota_update/update/downgrade",
    "device/ota_update/update/abort",
    "device/ota_update/schedule/downgrade",
    "options",
    "backup",
    "device/generate_external_definition",
    "extension/save",
    "extension/remove",
    "converter/save",
    "converter/remove",
];
pub use devices::{BIND_CANDIDATES, render_graphviz, render_plantuml};
/// A cluster as a number, a zigbee-herdsman name or a zeesm standard cluster name.
pub fn devices_cluster(value: &Value) -> Option<u16> {
    devices::cluster(value)
}
/// The zigbee-herdsman name of a cluster, or its number.
pub fn devices_cluster_name(id: u16) -> Value {
    devices::cluster_name(id)
}
/// An attribute's zigbee-herdsman name where zeesm knows it, otherwise its number.
pub fn devices_attribute_name(cluster: u16, attribute: u16) -> Value {
    devices::attribute_name(cluster, attribute)
}
/// An attribute as a number or a zigbee-herdsman name.
pub fn devices_attribute(cluster: u16, value: &Value) -> Option<u16> {
    devices::attribute(cluster, value)
}
/// A device by unique MQTT name or IEEE address within one network.
pub fn device<'a>(inventory: &'a Inventory, network: Uuid, name: &str) -> ApiResult<&'a Resource> {
    groups::device(inventory, network, name)
}
/// A group by unique name or Zigbee group number within one network.
pub fn group<'a>(inventory: &'a Inventory, network: Uuid, name: &str) -> ApiResult<&'a Group> {
    groups::group(inventory, network, name)
}
/// The component an endpoint selector (number, component key or `default`) names.
pub fn endpoint_component<'a>(
    resource: &'a Resource,
    selector: &Value,
) -> ApiResult<&'a Component> {
    groups::component(resource, selector)
}
/// A finished step as a request's reply needs it.
pub fn outcome(operation: &Value) -> Value {
    let mut v = json!({"status":operation["status"],"action":operation["action"]});
    if let Some(message) = operation["error"]["message"].as_str() {
        v["error"] = json!(message);
    }
    if operation["action"] == "reporting.read" {
        v["result"] = json!({"configuration":operation["result"]["configuration"]});
    }
    v
}

#[derive(Clone)]
pub enum Request {
    /// Without `device` the whole network opens; `"coordinator"` opens only the
    /// coordinator; another value names the router to pair through.
    PermitJoin {
        seconds: u8,
        device: Option<String>,
    },
    /// Z2M `install_code/add`: the code text, which names the device's IEEE address. It
    /// opens the whole network for the longest window and is never echoed.
    InstallCode(age::secrecy::zeroize::Zeroizing<String>),
    Health,
    Network(&'static str),
    /// `network/recover`, `network/failover` or `network/move_back` with what it accepts:
    /// devices a snapshot cannot restore completely, other coordinator firmware or another
    /// radio co-processor.
    Restore {
        action: &'static str,
        arguments: serde_json::Map<String, Value>,
    },
    Create(crate::formation::Options),
    /// `network/settings/set`: the network's own settings to change (`network.settings.set`).
    Settings(serde_json::Map<String, Value>),
    /// Zigbee2MQTT's `options`: the network's log level and transmit power, as
    /// `network.settings.set` arguments without the debug expiry.
    Options(serde_json::Map<String, Value>),
    /// Zigbee2MQTT's `restart`: this network's coordinator session (`network.restart`).
    Restart,
    Interview(String),
    /// Without `artifact_id`, the image the device's latest firmware check found.
    OtaUpdate {
        id: String,
        artifact_id: Option<Uuid>,
        allow_downgrade: bool,
    },
    OtaCheck(String),
    /// Install the device's latest checked update in a window: the given RFC 3339 `start` and
    /// `end`, or from now for four hours.
    OtaSchedule {
        id: String,
        window: Option<(String, String)>,
    },
    OtaUnschedule(String),
    Rename {
        from: String,
        to: String,
    },
    Group(GroupRequest),
    Device(DeviceRequest),
    Touchlink(Touchlink),
}
/// A Zigbee2MQTT Touchlink request, or its `action` request `philips_hue_factory_reset`, as
/// the shared `network.touchlink.*` operation it runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Touchlink {
    pub action: &'static str,
    pub arguments: Value,
    /// The request as Zigbee2MQTT clients wrote it, normalized; replies echo `ieee_address`
    /// and `channel` where the request named them.
    pub canonical: Value,
}
/// Zigbee2MQTT's `action` name for the Hue reset by serial number.
pub const HUE_RESET_ACTION: &str = "philips_hue_factory_reset";
fn hex64(value: &Value) -> Option<u64> {
    value
        .as_str()
        .and_then(|v| v.strip_prefix("0x"))
        .filter(|v| v.len() == 16)
        .and_then(|v| u64::from_str_radix(v, 16).ok())
        .filter(|v| ![0, u64::MAX].contains(v))
}
impl Touchlink {
    /// `{ieee_address, channel}` as Zigbee2MQTT clients send them.
    fn target(payload: &Value) -> ApiResult<(String, u64)> {
        let ieee = hex64(&payload["ieee_address"]).ok_or_else(|| {
            ApiError::invalid("ieee_address must be 0x and 16 hexadecimal digits")
        })?;
        let channel = crate::json_numbers::unsigned(&payload["channel"])
            .filter(|c| (11..=26).contains(c))
            .ok_or_else(|| ApiError::invalid("channel must be 11..26"))?;
        Ok((format!("0x{ieee:016x}"), channel))
    }
    fn parse(operation: &str, payload: &Value) -> ApiResult<Self> {
        let fields = |allowed: &[&str]| {
            payload.as_object().is_some_and(|v| {
                v.keys()
                    .all(|k| k == "transaction" || allowed.contains(&k.as_str()))
            })
        };
        let empty = payload == "" || payload.is_null() || fields(&[]);
        match operation {
            "touchlink/scan" if empty => Ok(Self {
                action: crate::touchlink::SCAN,
                arguments: json!({}),
                canonical: json!({}),
            }),
            // Without a device, the first device that answers a scan is reset.
            "touchlink/factory_reset" if empty => Ok(Self {
                action: crate::touchlink::RESET,
                arguments: json!({}),
                canonical: json!({}),
            }),
            "touchlink/identify" | "touchlink/factory_reset"
                if fields(&["ieee_address", "channel"]) =>
            {
                let (ieee, channel) = Self::target(payload)?;
                Ok(Self {
                    action: if operation == "touchlink/identify" {
                        crate::touchlink::IDENTIFY
                    } else {
                        crate::touchlink::RESET
                    },
                    arguments: json!({"ieee":ieee,"channel":channel}),
                    canonical: json!({"ieee_address":ieee,"channel":channel}),
                })
            }
            "action" if fields(&["action", "params"]) => {
                if payload["action"] != HUE_RESET_ACTION {
                    return Err(ApiError::new(
                        422,
                        "unsupported_request",
                        "zeesm does not send raw ZDO or ZCL frames requested over MQTT; the only action is philips_hue_factory_reset",
                    ));
                }
                let empty = json!({});
                let params = payload.get("params").unwrap_or(&empty);
                let allowed = params.as_object().is_some_and(|p| {
                    p.keys()
                        .all(|k| ["serial_numbers", "extended_pan_id"].contains(&k.as_str()))
                });
                let serials = params["serial_numbers"]
                    .as_array()
                    .filter(|s| {
                        allowed && !s.is_empty() && s.len() <= crate::touchlink::MAX_SERIALS
                    })
                    .ok_or_else(|| {
                        ApiError::invalid(format!(
                            "params.serial_numbers must list 1..{} serial numbers",
                            crate::touchlink::MAX_SERIALS
                        ))
                    })?
                    .iter()
                    .map(|s| {
                        s.as_str()
                            .and_then(crate::touchlink::serial)
                            .map(|s| format!("{s:06x}"))
                            .ok_or_else(|| {
                                ApiError::invalid(
                                    "serial_numbers must be six-character hexadecimal strings",
                                )
                            })
                    })
                    .collect::<ApiResult<Vec<_>>>()?;
                let mut arguments = json!({"serial_numbers":serials});
                if let Some(id) = params.get("extended_pan_id") {
                    let id = hex64(id).ok_or_else(|| {
                        ApiError::invalid("extended_pan_id must be 0x and 16 hexadecimal digits")
                    })?;
                    arguments["extended_pan_id"] = json!(format!("0x{id:016x}"));
                }
                Ok(Self {
                    action: crate::touchlink::HUE_RESET,
                    canonical: json!({"action":HUE_RESET_ACTION,"params":arguments}),
                    arguments,
                })
            }
            _ => Err(ApiError::invalid(
                "unsupported or invalid management request",
            )),
        }
    }
    /// Reply data in Zigbee2MQTT's shapes.
    fn success(&self, result: &Value) -> Value {
        match self.action {
            crate::touchlink::SCAN => {
                let found: Vec<Value> = result["devices"]
                    .as_array()
                    .map(|d| {
                        d.iter()
                            .map(|d| json!({"ieee_address":d["ieee"],"channel":d["channel"]}))
                            .collect()
                    })
                    .unwrap_or_default();
                json!({"found":found})
            }
            crate::touchlink::HUE_RESET => json!({}),
            _ => self.canonical.clone(),
        }
    }
}
impl Request {
    pub fn parse(operation: &str, payload: &Value) -> ApiResult<Self> {
        let invalid = || ApiError::invalid("unsupported or invalid management request");
        let object = |allowed: &[&str]| {
            payload.as_object().is_some_and(|v| {
                v.keys()
                    .all(|k| k == "transaction" || allowed.contains(&k.as_str()))
            })
        };
        if let Some(reason) = devices::unsupported(operation) {
            return Err(ApiError::new(422, "unsupported_request", reason));
        }
        if operation.starts_with("touchlink/") || operation == "action" {
            return Touchlink::parse(operation, payload).map(Self::Touchlink);
        }
        if let Some(request) = DeviceRequest::parse(operation, payload) {
            return request.map(Self::Device);
        }
        match operation {
            operation if operation.starts_with("group/") => {
                groups::GroupRequest::parse(operation, payload).map(Self::Group)
            }
            "device/rename" if object(&["from", "to", "last", "homeassistant_rename"]) => {
                if payload.get("last").is_some_and(|v| v != false)
                    || payload
                        .get("homeassistant_rename")
                        .is_some_and(|v| v != false)
                {
                    return Err(ApiError::invalid(
                        "last-device selection and HA registry rename are unavailable",
                    ));
                }
                Ok(Self::Rename {
                    from: groups::text(&payload["from"])?,
                    to: groups::name(&payload["to"])?,
                })
            }
            "permit_join" => {
                let device = match payload.get("device") {
                    None => None,
                    Some(Value::String(v)) if !v.is_empty() && v.len() <= 128 => Some(v.clone()),
                    Some(_) => return Err(invalid()),
                };
                let time = if object(&["time", "device"]) {
                    crate::json_numbers::unsigned(&payload["time"])
                } else if let Some(value) = payload.as_str() {
                    value.parse::<u64>().ok()
                } else {
                    crate::json_numbers::unsigned(payload)
                };
                time.filter(|v| *v <= 254)
                    .map(|v| Self::PermitJoin {
                        seconds: v as u8,
                        device,
                    })
                    .ok_or_else(invalid)
            }
            "install_code/add" => {
                let value = if object(&["value"]) {
                    &payload["value"]
                } else {
                    payload
                };
                value
                    .as_str()
                    .filter(|v| !v.is_empty() && v.len() <= crate::install_code::MAX_TEXT)
                    .map(|v| Self::InstallCode(v.to_owned().into()))
                    .ok_or_else(invalid)
            }
            "network/start" | "network/stop" | "network/restart" if object(&[]) => {
                Ok(Self::Network(match operation {
                    "network/start" => "network.start",
                    "network/stop" => "network.stop",
                    _ => "network.restart",
                }))
            }
            "network/create"
                if object(&["channel", "pan_id", "extended_pan_id", "replace_network"]) =>
            {
                let mut value = payload.clone();
                value.as_object_mut().unwrap().remove("transaction");
                let options: crate::formation::Options =
                    serde_json::from_value(value).map_err(|_| invalid())?;
                options.validate().map_err(|_| invalid())?;
                Ok(Self::Create(options))
            }
            "network/recover" | "network/failover" | "network/move_back"
                if object(if operation == "network/recover" {
                    RESTORE_ARGUMENTS
                } else {
                    &RESTORE_ARGUMENTS[..1]
                }) =>
            {
                let action = match operation {
                    "network/recover" => "network.recover",
                    "network/failover" => "network.failover",
                    _ => "network.move_back",
                };
                let mut arguments = payload.as_object().cloned().unwrap_or_default();
                arguments.remove("transaction");
                Ok(if arguments.is_empty() {
                    Self::Network(action)
                } else {
                    Self::Restore { action, arguments }
                })
            }
            "network/settings/set" => {
                let mut settings = payload.as_object().cloned().ok_or_else(invalid)?;
                settings.remove("transaction");
                if settings.is_empty() {
                    return Err(invalid());
                }
                Ok(Self::Settings(settings))
            }
            "options" => options::parse(payload).map(Self::Options),
            "restart" if payload == "" || object(&[]) => Ok(Self::Restart),
            "network/backup" if object(&[]) => Ok(Self::Network("network.backup")),
            "network/backup/export" if object(&[]) => Ok(Self::Network("network.backup.export")),
            "network/map/scan" if object(&[]) => Ok(Self::Network("network.map.scan")),
            "network/channel/scan" if object(&[]) => Ok(Self::Network("network.channel.scan")),
            "health_check" if payload == "" || object(&[]) => Ok(Self::Health),
            "device/interview" if object(&["id"]) => payload["id"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .map(|id| Self::Interview(id.into()))
                .ok_or_else(invalid),
            // An explicitly staged artifact, or the image the device's latest check found.
            "device/ota_update/update" if object(&["id", "artifact_id", "allow_downgrade"]) => {
                let id = payload["id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && id.len() <= 128)
                    .ok_or_else(invalid)?;
                let artifact_id = payload["artifact_id"]
                    .as_str()
                    .and_then(|v| v.parse::<Uuid>().ok());
                if payload.get("artifact_id").is_some() && artifact_id.is_none() {
                    return Err(ApiError::invalid("artifact_id must name a staged image"));
                }
                let allow_downgrade = payload
                    .get("allow_downgrade")
                    .map(|v| v.as_bool().ok_or_else(invalid))
                    .transpose()?
                    .unwrap_or(false);
                if allow_downgrade && artifact_id.is_none() {
                    return Err(ApiError::invalid(
                        "allow_downgrade needs the artifact_id of a staged image; checked updates are never downgrades",
                    ));
                }
                Ok(Self::OtaUpdate {
                    id: id.into(),
                    artifact_id,
                    allow_downgrade,
                })
            }
            // A schedule installs the latest checked update; a request names no image or index.
            "device/ota_update/schedule" if object(&["id", "start", "end", "url"]) => {
                if payload.get("url").is_some_and(|v| !v.is_null()) {
                    return Err(ApiError::invalid(
                        "custom image URLs are not accepted; check for updates first",
                    ));
                }
                let id = payload["id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && id.len() <= 128)
                    .ok_or_else(invalid)?;
                let text = |key: &str| {
                    payload
                        .get(key)
                        .map(|v| v.as_str().map(String::from).ok_or_else(invalid))
                        .transpose()
                };
                let window = match (text("start")?, text("end")?) {
                    (Some(start), Some(end)) => Some((start, end)),
                    (None, None) => None,
                    _ => {
                        return Err(ApiError::invalid(
                            "a schedule names both start and end, or neither",
                        ));
                    }
                };
                Ok(Self::OtaSchedule {
                    id: id.into(),
                    window,
                })
            }
            "device/ota_update/unschedule" if object(&["id"]) => payload["id"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .map(|id| Self::OtaUnschedule(id.into()))
                .ok_or_else(invalid),
            // Sources come from `[ota].index_sources`; a request cannot name another index.
            "device/ota_update/check" if object(&["id", "url"]) => {
                if payload.get("url").is_some_and(|v| !v.is_null()) {
                    return Err(ApiError::invalid(
                        "custom index URLs are not accepted; configure [ota].index_sources",
                    ));
                }
                payload["id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && id.len() <= 128)
                    .map(|id| Self::OtaCheck(id.into()))
                    .ok_or_else(invalid)
            }
            _ => Err(invalid()),
        }
    }
    pub fn cost(&self) -> usize {
        match self {
            Self::Create(o) => o.extended_pan_id.as_ref().map_or(0, String::capacity),
            Self::Interview(id)
            | Self::OtaUpdate { id, .. }
            | Self::OtaCheck(id)
            | Self::OtaUnschedule(id) => id.capacity(),
            Self::OtaSchedule { id, window } => {
                id.capacity()
                    + window
                        .as_ref()
                        .map_or(0, |(s, e)| s.capacity() + e.capacity())
            }
            Self::InstallCode(code) => code.capacity(),
            Self::PermitJoin {
                device: Some(device),
                ..
            } => device.capacity(),
            Self::Rename { from, to } => from.capacity() + to.capacity(),
            Self::Group(request) => request.cost(),
            Self::Device(request) => request.cost(),
            Self::Restore { arguments, .. }
            | Self::Settings(arguments)
            | Self::Options(arguments) => {
                crate::app::scheduling::value_cost(&Value::Object(arguments.clone()))
            }
            // At most sixteen serial numbers or an address and channel.
            Self::Touchlink(_) => 512,
            _ => 0,
        }
    }
    /// Removes or replaces what repeating a request cannot bring back; served only while
    /// `[mqtt].destructive_requests` is on.
    pub fn destructive(&self) -> bool {
        match self {
            Self::Device(request) => request.destructive(),
            Self::Touchlink(request) => crate::touchlink::destructive(request.action),
            Self::Create(options) => options.replace_network,
            Self::Restore { .. } => true,
            _ => false,
        }
    }
    pub fn canonical(&self) -> Value {
        match self {
            Self::PermitJoin { seconds, device } => {
                let mut data = json!({"time":seconds});
                if let Some(device) = device {
                    data["device"] = json!(device);
                }
                data
            }
            Self::Create(options) => {
                let mut v = json!(options);
                v.as_object_mut().unwrap().retain(|_, v| !v.is_null());
                v
            }
            Self::Health
            | Self::Network(_)
            | Self::InstallCode(_)
            | Self::Options(_)
            | Self::Restart => json!({}),
            Self::Restore { arguments, .. } | Self::Settings(arguments) => {
                Value::Object(arguments.clone())
            }
            Self::Interview(id) | Self::OtaCheck(id) | Self::OtaUnschedule(id) => json!({"id":id}),
            Self::OtaSchedule { id, window } => match window {
                Some((start, end)) => json!({"id":id,"start":start,"end":end}),
                None => json!({"id":id}),
            },
            Self::OtaUpdate {
                id,
                artifact_id: Some(artifact_id),
                allow_downgrade,
            } => json!({"id":id,"artifact_id":artifact_id,"allow_downgrade":allow_downgrade}),
            Self::OtaUpdate {
                id,
                artifact_id: None,
                ..
            } => json!({"id":id}),
            Self::Rename { from, to } => json!({"from":from,"to":to,"homeassistant_rename":false}),
            Self::Group(request) => request.canonical(),
            Self::Device(request) => request.canonical(),
            Self::Touchlink(request) => request.canonical.clone(),
        }
    }
    /// Answered from data the gateway holds, without an operation.
    pub fn query(&self) -> bool {
        matches!(self, Self::Device(request) if request.query())
    }
    /// The reply to a query with the data the gateway answered.
    pub fn answer(&self, data: Value, transaction: Value) -> Value {
        response(data, None, transaction)
    }
    /// Whether another step follows the one that just finished.
    pub fn continues(&self, step: u16, operation: &Value) -> bool {
        match self {
            Self::Device(request) => request.continues(step, operation),
            _ => false,
        }
    }
    /// Remember what a finished step touched.
    pub fn record(&mut self, detail: &Value) {
        if let Self::Device(request) = self {
            request.record(detail);
        }
    }
    /// The reply when no step is left to run.
    pub fn finished(&self, outcomes: &[Value], transaction: Value) -> Value {
        match self {
            Self::Device(request) => request.finished(outcomes, transaction),
            _ => response(self.canonical(), None, transaction),
        }
    }
    /// The reply when a step was refused before it ran.
    pub fn refused(&self, message: &str, transaction: Value) -> Value {
        response(json!({}), Some(message), transaction)
    }
    pub fn operation(&self, inventory: &Inventory, network: Uuid) -> ApiResult<OperationRequest> {
        Ok(match self {
            Self::Device(_) => {
                return Err(ApiError::invalid(
                    "device requests resolve in the application task",
                ));
            }
            Self::Create(_) => {
                let mut r = Self::Network("network.create").operation(inventory, network)?;
                r.arguments = self.canonical();
                r
            }
            Self::Network(action) => {
                let n = inventory
                    .networks
                    .get(&network)
                    .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
                let mut request =
                    crate::mqtt::envelope("network", &network.to_string(), action, json!({}));
                request.expected_revision = Some(n.revision.clone());
                request
            }
            Self::Restore { action, arguments } => {
                let mut r = Self::Network(action).operation(inventory, network)?;
                r.arguments = Value::Object(arguments.clone());
                r
            }
            Self::Settings(settings) => {
                let mut r = Self::Network("network.settings.set").operation(inventory, network)?;
                r.arguments = Value::Object(settings.clone());
                r
            }
            Self::Options(settings) => {
                let mut r = Self::Network("network.settings.set").operation(inventory, network)?;
                r.arguments = options::arguments(settings);
                r
            }
            Self::Restart => Self::Network("network.restart").operation(inventory, network)?,
            Self::Group(request) => request.operation(inventory, network)?,
            Self::Touchlink(touchlink) => {
                let n = inventory
                    .networks
                    .get(&network)
                    .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
                let mut request = crate::mqtt::envelope(
                    "network",
                    &network.to_string(),
                    touchlink.action,
                    touchlink.arguments.clone(),
                );
                request.expected_revision = Some(n.revision.clone());
                // A scan of every channel, or the Hue reset on each of them, takes 10 to 20 s.
                request.timeout_ms = 60_000;
                request
            }
            Self::Rename { from, to } => {
                let resource = groups::device(inventory, network, from)?;
                if inventory.resources.values().any(|r| {
                    r.network_id == network
                        && r.id != resource.id
                        && (r.name == *to || r.external_ids.ieee_is(to))
                }) || inventory.groups.values().any(|g| {
                    g.network_id == network
                        && (g.name == *to || g.zigbee_group_id.to_string() == *to)
                }) {
                    return Err(ApiError::invalid(
                        "MQTT name already identifies another device or group",
                    ));
                }
                let mut request = crate::mqtt::envelope(
                    "resource",
                    &resource.id.to_string(),
                    "device.rename",
                    json!({"name":to}),
                );
                request.expected_revision = Some(resource.revision.clone());
                request
            }
            Self::PermitJoin { seconds, device } => {
                // A friendly name or IEEE address within this network names the router.
                let via = match device.as_deref() {
                    None => None,
                    Some("coordinator") => Some(json!("coordinator")),
                    Some(name) => Some(json!(groups::device(inventory, network, name)?.id)),
                };
                let mut arguments = json!({"seconds":seconds});
                if let Some(via) = via {
                    arguments["via"] = via;
                }
                crate::mqtt::envelope(
                    "network",
                    &network.to_string(),
                    "network.permit_join",
                    arguments,
                )
            }
            Self::InstallCode(code) => crate::mqtt::envelope(
                "network",
                &network.to_string(),
                "network.permit_join",
                json!({"seconds":254,"install_code":{"code":code.as_str()}}),
            ),
            Self::Health => crate::mqtt::envelope(
                "network",
                &network.to_string(),
                "diagnostics.scan",
                json!({}),
            ),
            Self::OtaUpdate {
                id,
                artifact_id,
                allow_downgrade,
            } => {
                let mut request = Self::Interview(id.clone()).operation(inventory, network)?;
                request.action = "device.ota.update".into();
                // Without an artifact the actor names the device's latest checked update.
                request.arguments = match artifact_id {
                    Some(artifact_id) => {
                        json!({"artifact_id":artifact_id,"allow_downgrade":allow_downgrade})
                    }
                    None => json!({}),
                };
                request.timeout_ms = crate::ota::TIMEOUT_MAX_MS;
                request
            }
            Self::OtaSchedule { id, window } => {
                let mut request = Self::Interview(id.clone()).operation(inventory, network)?;
                request.action = "device.ota.schedule".into();
                // The actor adds the `check_id` of the device's latest checked update.
                let (start, end) = window.clone().unwrap_or_else(|| {
                    let now = chrono::Utc::now();
                    (
                        crate::ota_schedule::format(now),
                        crate::ota_schedule::format(
                            now + chrono::Duration::milliseconds(
                                crate::ota_schedule::WINDOW_MAX_MS as i64,
                            ),
                        ),
                    )
                });
                request.arguments = json!({"start":start,"end":end});
                request
            }
            Self::OtaUnschedule(id) => {
                let mut request = Self::Interview(id.clone()).operation(inventory, network)?;
                request.action = "device.ota.unschedule".into();
                request
            }
            Self::OtaCheck(id) => {
                let mut request = Self::Interview(id.clone()).operation(inventory, network)?;
                request.action = "device.ota.check".into();
                request.expected_revision = None;
                request.timeout_ms = 120_000;
                request
            }
            Self::Interview(name) => {
                let mut found = inventory.resources.values().filter(|r| {
                    r.network_id == network && (r.name == *name || r.external_ids.ieee_is(name))
                });
                let resource = found
                    .next()
                    .ok_or_else(|| ApiError::invalid("unknown MQTT device"))?;
                if found.next().is_some() {
                    return Err(ApiError::invalid(
                        "ambiguous MQTT device name; use IEEE address",
                    ));
                }
                let mut request = crate::mqtt::envelope(
                    "resource",
                    &resource.id.to_string(),
                    "device.interview",
                    json!({}),
                );
                request.expected_revision = Some(resource.revision.clone());
                request
            }
        })
    }
    pub fn response(&self, operation: &Value, outcomes: &[Value], transaction: Value) -> Value {
        if let Self::Device(request) = self {
            return request.response(operation, outcomes, transaction);
        }
        // A check that could not determine an answer is an error with its plain reason.
        if let Self::OtaCheck(id) = self
            && operation["status"] == "succeeded"
        {
            let result = &operation["result"];
            if result["status"] == "unknown" {
                return response(
                    self.canonical(),
                    Some(
                        result["reason"]["message"]
                            .as_str()
                            .unwrap_or("the firmware check did not finish"),
                    ),
                    transaction,
                );
            }
            let mut data = json!({"id":id,"update_available":result["status"]=="update_available"});
            if let Some(url) = result["image"]["url"].as_str() {
                data["source"] = json!(url);
            }
            if let Some(notes) = result["image"]["release_notes_url"].as_str() {
                data["release_notes"] = json!(notes);
            }
            return response(data, None, transaction);
        }
        if operation["status"] == "succeeded" {
            let data = match self {
                Self::Health => json!({"healthy":true}),
                // The device's address, never the code.
                Self::InstallCode(_) => json!({"ieee":operation["result"]["install_code"]["ieee"]}),
                Self::Network(_) | Self::Restore { .. } | Self::Create(_) => {
                    operation["result"].clone()
                }
                // Settings over MQTT apply live or are refused; none waits for a restart.
                Self::Options(_) => json!({"restart_required":false}),
                Self::Restart => json!({}),
                Self::OtaUpdate { id, .. } => {
                    json!({"id":id,"from":{"file_version":operation["result"]["previous_file_version"]},
                        "to":{"file_version":operation["result"]["file_version"]}})
                }
                Self::OtaSchedule { id, .. } => {
                    let schedule = &operation["result"]["schedule"];
                    json!({"id":id,"start":schedule["start"],"end":schedule["end"],
                        "to":{"file_version":schedule["image"]["file_version"]}})
                }
                Self::Touchlink(request) => request.success(&operation["result"]),
                Self::Group(request) => match request.success(operation) {
                    Ok(data) => data,
                    Err(error) => {
                        return response(request.canonical(), Some(&error.message), transaction);
                    }
                },
                _ => self.canonical(),
            };
            response(data, None, transaction)
        } else {
            response(
                self.canonical(),
                Some(
                    operation["error"]["message"]
                        .as_str()
                        .unwrap_or("operation did not succeed"),
                ),
                transaction,
            )
        }
    }
}
/// The refusal of a destructive request while `[mqtt].destructive_requests` is off.
pub fn destructive_disabled() -> ApiError {
    ApiError::new(
        403,
        "destructive_requests_disabled",
        "Destructive requests over MQTT are disabled ([mqtt].destructive_requests); use the web interface, the HTTP API or MCP",
    )
}
pub fn transaction(payload: &Value) -> ApiResult<Value> {
    match payload.get("transaction") {
        None => Ok(Value::Null),
        Some(Value::String(value)) if value.len() <= 128 => Ok(json!(value)),
        Some(Value::Number(value))
            if value
                .as_i64()
                .is_some_and(|v| v.unsigned_abs() <= 9_007_199_254_740_991)
                || value.as_u64().is_some_and(|v| v <= 9_007_199_254_740_991) =>
        {
            Ok(json!(value))
        }
        _ => Err(ApiError::invalid(
            "transaction must be a string of at most 128 bytes or a safe JSON integer",
        )),
    }
}
pub fn response(data: Value, error: Option<&str>, transaction: Value) -> Value {
    let mut value = json!({"data":data,"status":if error.is_some(){"error"}else{"ok"}});
    if let Some(error) = error {
        value["error"] = json!(error);
    }
    if !transaction.is_null() {
        value["transaction"] = transaction;
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ota_check_maps_to_the_shared_check_and_answers_with_z2m_fields() {
        let check = Request::parse(
            "device/ota_update/check",
            &json!({"id":"kitchen","transaction":"t"}),
        )
        .unwrap();
        assert_eq!(check.canonical(), json!({"id":"kitchen"}));
        assert!(
            Request::parse(
                "device/ota_update/check",
                &json!({"id":"kitchen","url":"https://example.org/index.json"})
            )
            .is_err()
        );
        assert!(
            Request::parse(
                "device/ota_update/check",
                &json!({"id":"kitchen","url":null})
            )
            .is_ok()
        );
        let found = json!({"status":"succeeded","result":{"status":"update_available",
            "image":{"url":"https://example.org/a.ota","release_notes_url":"https://example.org/notes"}}});
        assert_eq!(
            check.response(&found, &[], json!("t")),
            json!({"data":{"id":"kitchen","update_available":true,"source":"https://example.org/a.ota",
                "release_notes":"https://example.org/notes"},"status":"ok","transaction":"t"})
        );
        let current = json!({"status":"succeeded","result":{"status":"up_to_date"}});
        assert_eq!(
            check.response(&current, &[], Value::Null)["data"],
            json!({"id":"kitchen","update_available":false})
        );
        let unknown = json!({"status":"succeeded","result":{"status":"unknown",
            "reason":{"code":"not_listed","message":"The update source lists no firmware for this device."}}});
        let reply = check.response(&unknown, &[], Value::Null);
        assert_eq!(reply["status"], "error");
        assert_eq!(
            reply["error"],
            "The update source lists no firmware for this device."
        );
    }

    #[test]
    fn restores_carry_what_they_accept_and_are_destructive() {
        let firmware = json!({"from":"EZSP/14/8020","to":"EZSP/19/9110"});
        let other = json!({"coordinator_ieee":"0x00124b0000000000",
            "extended_pan_id":"0xdd0df0adde000011","pan_id":4369});
        for (topic, payload, action) in [
            (
                "network/recover",
                json!({"accept_firmware_change":firmware,"transaction":"t"}),
                "network.recover",
            ),
            (
                "network/recover",
                json!({"adopt_radio":"0x00124b0000000002","transaction":"t"}),
                "network.recover",
            ),
            (
                "network/recover",
                json!({"accept_incomplete_devices":["0x00124b0000000001"]}),
                "network.recover",
            ),
            (
                "network/recover",
                json!({"erase_other_network":other,"transaction":"t"}),
                "network.recover",
            ),
            (
                "network/failover",
                json!({"accept_incomplete_devices":["0x00124b0000000001"]}),
                "network.failover",
            ),
            (
                "network/move_back",
                json!({"accept_incomplete_devices":["0x00124b0000000001"]}),
                "network.move_back",
            ),
        ] {
            let request = Request::parse(topic, &payload).unwrap();
            let Request::Restore {
                action: parsed,
                arguments,
            } = &request
            else {
                panic!("{topic} did not keep what it accepts");
            };
            assert_eq!(*parsed, action);
            let mut expected = payload.clone();
            expected.as_object_mut().unwrap().remove("transaction");
            assert_eq!(Value::Object(arguments.clone()), expected);
            assert_eq!(request.canonical(), expected);
            assert!(request.destructive(), "{topic} {payload}");
        }
        // Failover and move back accept only incomplete devices.
        for topic in ["network/failover", "network/move_back"] {
            for payload in [
                json!({"adopt_radio":"0x00124b0000000002"}),
                json!({"accept_firmware_change":firmware}),
                json!({"erase_other_network":other}),
            ] {
                assert_eq!(Request::parse(topic, &payload).err().unwrap().status, 422);
            }
        }
        for topic in ["network/recover", "network/failover", "network/move_back"] {
            let plain = Request::parse(topic, &json!({"transaction":"t"})).unwrap();
            assert!(matches!(plain, Request::Network(_)));
            assert!(!plain.destructive());
        }
    }
    #[test]
    fn fresh_networks_replacing_a_record_are_destructive() {
        let replace = Request::parse(
            "network/create",
            &json!({"channel":20,"replace_network":true,"transaction":"t"}),
        )
        .unwrap();
        assert!(matches!(&replace, Request::Create(o) if o.replace_network));
        assert!(replace.destructive());
        for payload in [
            json!({"channel":20}),
            json!({"channel":20,"replace_network":false}),
        ] {
            let create = Request::parse("network/create", &payload).unwrap();
            assert!(matches!(create, Request::Create(_)));
            assert!(!create.destructive(), "{payload}");
        }
        assert!(
            Request::parse(
                "network/create",
                &json!({"channel":20,"erase_existing":true})
            )
            .is_err()
        );
    }
    #[test]
    fn device_removal_is_the_destructive_device_request() {
        let remove = Request::parse("device/remove", &json!({"id":"lamp"})).unwrap();
        assert!(remove.destructive());
        let interview = Request::parse("device/interview", &json!({"id":"lamp"})).unwrap();
        assert!(!interview.destructive());
        let rename = Request::parse("device/rename", &json!({"from":"lamp","to":"desk"})).unwrap();
        assert!(!rename.destructive());
    }

    #[test]
    fn device_requests_follow_the_pinned_shapes_and_refuse_what_zeesm_cannot_do() {
        let remove = Request::parse(
            "device/remove",
            &json!({"id":"lamp","force":true,"block":false,"keep_config":false,"transaction":"t"}),
        )
        .unwrap();
        assert_eq!(
            remove.canonical(),
            json!({"id":"lamp","block":false,"force":true,"keep_config":false,"clear_cache":false})
        );
        for invalid in [
            json!({"id":"lamp","force":"yes"}),
            json!({"id":"lamp","purge":true}),
            json!({"id":""}),
        ] {
            assert!(
                Request::parse("device/remove", &invalid).is_err(),
                "{invalid}"
            );
        }
        // Forced removal is one step; otherwise the device is asked to leave first.
        let succeeded = json!({"status":"succeeded"});
        assert!(!remove.continues(0, &succeeded));
        let leave = Request::parse("device/remove", &json!({"id":"lamp"})).unwrap();
        assert!(leave.continues(0, &succeeded));
        assert!(!leave.continues(0, &json!({"status":"unknown"})));
        assert!(!leave.continues(1, &succeeded));
        // The map is read with or without its object form, never with routes.
        assert!(
            Request::parse("networkmap", &json!("graphviz"))
                .unwrap()
                .query()
        );
        assert!(
            Request::parse("networkmap", &json!({"type":"raw","routes":false}))
                .unwrap()
                .query()
        );
        assert!(Request::parse("networkmap", &json!({"type":"raw","routes":true})).is_err());
        assert!(Request::parse("networkmap", &json!({"type":"svg"})).is_err());
        assert!(
            Request::parse("coordinator_check", &json!(""))
                .unwrap()
                .query()
        );
        for (operation, payload) in [
            (
                "device/bind",
                json!({"from":"a","to":"b","skip_disable_reporting":false}),
            ),
            ("device/bind", json!({"from":"a","to":"b","clusters":[]})),
            ("device/bind", json!({"from":"a","to":true})),
            (
                "device/reporting/configure",
                json!({"id":"a","cluster":6,"attribute":0,"minimum_report_interval":0,"maximum_report_interval":65536}),
            ),
            (
                "device/reporting/read",
                json!({"id":"a","cluster":6,"configs":[{"attribute":0,"direction":1}]}),
            ),
            ("device/options", json!({"id":"a","options":{}})),
            ("group/options", json!({"id":"1","options":{"retain":true}})),
            (
                "group/members/remove_all",
                json!({"device":"a","skip_disable_reporting":false}),
            ),
        ] {
            assert!(
                Request::parse(operation, &payload).is_err(),
                "{operation} {payload}"
            );
        }
        for operation in [
            "device/ota_update/update/abort",
            "device/ota_update/schedule/downgrade",
            "backup",
            "converter/save",
        ] {
            let Err(error) = Request::parse(operation, &json!({"id":"a"})) else {
                panic!("{operation} accepted");
            };
            assert_eq!(error.code, "unsupported_request", "{operation}");
        }
    }

    #[test]
    fn every_request_of_the_pinned_contract_is_listed_as_answered() {
        // Every `bridge/request/...` topic of `lib/types/api.ts` at the pinned commit.
        for operation in [
            "action",
            "backup",
            "converter/remove",
            "converter/save",
            "coordinator_check",
            "device/bind",
            "device/binds/clear",
            "device/configure",
            "device/generate_external_definition",
            "device/interview",
            "device/options",
            "device/ota_update/check",
            "device/ota_update/check/downgrade",
            "device/ota_update/schedule",
            "device/ota_update/schedule/downgrade",
            "device/ota_update/unschedule",
            "device/ota_update/update",
            "device/ota_update/update/abort",
            "device/ota_update/update/downgrade",
            "device/remove",
            "device/rename",
            "device/reporting/configure",
            "device/reporting/read",
            "device/unbind",
            "extension/remove",
            "extension/save",
            "group/add",
            "group/members/add",
            "group/members/remove",
            "group/members/remove_all",
            "group/options",
            "group/remove",
            "group/rename",
            "health_check",
            "install_code/add",
            "networkmap",
            "options",
            "permit_join",
            "restart",
            "touchlink/factory_reset",
            "touchlink/identify",
            "touchlink/scan",
        ] {
            assert!(SUPPORTED.contains(&operation), "{operation}");
        }
    }

    #[test]
    fn restart_is_the_networks_session_restart_and_options_change_its_own_settings() {
        for payload in [json!(""), json!({}), json!({"transaction":"t"})] {
            let restart = Request::parse("restart", &payload).unwrap();
            assert!(matches!(restart, Request::Restart), "{payload}");
            assert!(!restart.destructive());
            let done = restart.response(
                &json!({"status":"succeeded","result":{"state":"ready"}}),
                &[],
                json!("t"),
            );
            assert_eq!(done, json!({"data":{},"status":"ok","transaction":"t"}));
        }
        assert!(Request::parse("restart", &json!({"force":true})).is_err());
        let failed = Request::Restart.response(
            &json!({"status":"failed","error":{"message":"coordinator unreachable"}}),
            &[],
            Value::Null,
        );
        assert_eq!(
            failed,
            json!({"data":{},"status":"error","error":"coordinator unreachable"})
        );
        let options = Request::parse(
            "options",
            &json!({"options":{"advanced":{"log_level":"info"}}}),
        )
        .unwrap();
        assert!(!options.destructive());
        let applied =
            options.response(&json!({"status":"succeeded","result":{}}), &[], Value::Null);
        assert_eq!(
            applied,
            json!({"data":{"restart_required":false},"status":"ok"})
        );
        let refused = Request::parse(
            "options",
            &json!({"options":{"homeassistant":{"enabled":true}}}),
        )
        .err()
        .unwrap();
        assert_eq!(refused.code, "unsupported_setting");
    }

    #[test]
    fn ota_update_without_an_artifact_installs_the_checked_image_and_never_downgrades() {
        let update = Request::parse("device/ota_update/update", &json!({"id":"kitchen"})).unwrap();
        assert!(matches!(
            update,
            Request::OtaUpdate {
                artifact_id: None,
                allow_downgrade: false,
                ..
            }
        ));
        assert_eq!(update.canonical(), json!({"id":"kitchen"}));
        assert!(
            Request::parse(
                "device/ota_update/update",
                &json!({"id":"kitchen","allow_downgrade":true})
            )
            .is_err()
        );
        assert!(
            Request::parse(
                "device/ota_update/update",
                &json!({"id":"kitchen","artifact_id":"not-a-uuid"})
            )
            .is_err()
        );
    }

    #[test]
    fn ota_schedules_take_both_window_ends_or_neither_and_never_an_image_url() {
        let plain = Request::parse("device/ota_update/schedule", &json!({"id":"kitchen"})).unwrap();
        assert!(matches!(plain, Request::OtaSchedule { window: None, .. }));
        assert_eq!(plain.canonical(), json!({"id":"kitchen"}));
        let window =
            json!({"id":"kitchen","start":"2026-10-14T02:00:00Z","end":"2026-10-14T05:00:00Z"});
        let timed = Request::parse("device/ota_update/schedule", &window).unwrap();
        assert_eq!(timed.canonical(), window);
        for bad in [
            json!({"id":"kitchen","start":"2026-10-14T02:00:00Z"}),
            json!({"id":"kitchen","url":"https://example.org/a.ota"}),
            json!({"id":"kitchen","start":2,"end":3}),
            json!({"id":""}),
        ] {
            assert!(
                Request::parse("device/ota_update/schedule", &bad).is_err(),
                "{bad}"
            );
        }
        let removed =
            Request::parse("device/ota_update/unschedule", &json!({"id":"kitchen"})).unwrap();
        assert!(matches!(removed, Request::OtaUnschedule(_)));
        // The answer names the window and the version that will be installed.
        let answer = timed.response(
            &json!({"status":"succeeded","result":{"schedule":{"start":"2026-10-14T02:00:00.000Z",
                "end":"2026-10-14T05:00:00.000Z","image":{"file_version":7}}}}),
            &[],
            Value::Null,
        );
        assert_eq!(answer["status"], "ok");
        assert_eq!(answer["data"]["start"], "2026-10-14T02:00:00.000Z");
        assert_eq!(answer["data"]["to"]["file_version"], 7);
    }

    #[test]
    fn touchlink_requests_follow_the_z2m_shapes_and_map_to_the_shared_actions() {
        let scan = Request::parse("touchlink/scan", &json!("")).unwrap();
        let Request::Touchlink(t) = &scan else {
            panic!("not a Touchlink request");
        };
        assert_eq!(
            (t.action, &t.arguments),
            (crate::touchlink::SCAN, &json!({}))
        );
        let reply = scan.response(
            &json!({"status":"succeeded","result":{"devices":[{"ieee":"0x0017880100abcdef","channel":20,"rssi_dbm":-50}]}}),
            &[],
            json!("t"),
        );
        assert_eq!(
            reply,
            json!({"data":{"found":[{"ieee_address":"0x0017880100abcdef","channel":20}]},"status":"ok","transaction":"t"})
        );
        let identify = Request::parse(
            "touchlink/identify",
            &json!({"ieee_address":"0x0017880100ABCDEF","channel":20,"transaction":"i"}),
        )
        .unwrap();
        let Request::Touchlink(t) = &identify else {
            panic!("not a Touchlink request");
        };
        assert_eq!(t.action, crate::touchlink::IDENTIFY);
        assert_eq!(
            t.arguments,
            json!({"ieee":"0x0017880100abcdef","channel":20})
        );
        assert_eq!(
            identify.response(&json!({"status":"succeeded","result":{}}), &[], Value::Null),
            json!({"data":{"ieee_address":"0x0017880100abcdef","channel":20},"status":"ok"})
        );
        // An empty factory reset resets the first device that answers, as Zigbee2MQTT does.
        let Request::Touchlink(first) =
            Request::parse("touchlink/factory_reset", &json!({"transaction":"f"})).unwrap()
        else {
            panic!("not a Touchlink request");
        };
        assert_eq!(
            (first.action, &first.arguments),
            (crate::touchlink::RESET, &json!({}))
        );
        let Request::Touchlink(hue) = Request::parse(
            "action",
            &json!({"action":"philips_hue_factory_reset","params":{"serial_numbers":["A1B2C3"],"extended_pan_id":"0x00124B0000ABCDEF"}}),
        )
        .unwrap() else {
            panic!("not a Touchlink request");
        };
        assert_eq!(hue.action, crate::touchlink::HUE_RESET);
        assert_eq!(
            hue.arguments,
            json!({"serial_numbers":["a1b2c3"],"extended_pan_id":"0x00124b0000abcdef"})
        );
        for (operation, payload) in [
            (
                "touchlink/identify",
                json!({"ieee_address":"0x0017880100abcdef"}),
            ),
            (
                "touchlink/identify",
                json!({"ieee_address":"0x0017880100abcdef","channel":10}),
            ),
            (
                "touchlink/identify",
                json!({"ieee_address":"17880100abcdef","channel":20}),
            ),
            ("touchlink/factory_reset", json!({"channel":20})),
            ("touchlink/scan", json!({"channel":20})),
            (
                "action",
                json!({"action":"philips_hue_factory_reset","params":{"serial_numbers":["a1b2c"]}}),
            ),
            (
                "action",
                json!({"action":"philips_hue_factory_reset","params":{"serial_numbers":[]}}),
            ),
            (
                "action",
                json!({"action":"philips_hue_factory_reset","params":{"serial_numbers":["a1b2c3"],"other":1}}),
            ),
        ] {
            assert!(
                Request::parse(operation, &payload).is_err(),
                "{operation} {payload}"
            );
        }
        let Err(error) = Request::parse("action", &json!({"action":"raw","params":{}})) else {
            panic!("raw frames accepted");
        };
        assert_eq!(error.code, "unsupported_request");
        assert!(SUPPORTED.contains(&"touchlink/factory_reset") && SUPPORTED.contains(&"action"));
    }
}
