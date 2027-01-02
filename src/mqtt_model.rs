//! Protocol-neutral capability projection into MQTT fields. Device decoding stays in profiles.
use crate::model::OperationRequest;
use serde_json::{Value, json};

pub struct Field<'a> {
    pub component: &'a Value,
    pub property: &'a str,
    pub key: String,
    pub domain: &'static str,
    pub device_class: Option<&'static str>,
    pub unit: Option<&'a str>,
    /// The friendly capability property this field projects, when it is one.
    pub semantic: Option<(
        &'static crate::zcl_semantic::Semantic,
        &'static crate::zcl_semantic::Property,
    )>,
    /// The Tuya device and the datapoint that writes or first reports this field, if any.
    pub tuya: Option<(
        &'static crate::tuya::Device,
        &'static crate::tuya::Datapoint,
    )>,
    /// The manufacturer setting this field projects, when it is one.
    pub vendor: Option<&'static crate::vendor::Attribute>,
    /// A read-only value outside those tables: a Lumi report, a battery voltage or a cover
    /// motor state.
    pub reported: Option<crate::vendor::ReportedKind>,
    /// A datapoint or attribute a profile describes itself, by its capability's schema.
    pub described: Option<Described<'a>>,
}
/// A property of a profile-described capability (`zeesm.datapoints`, `zeesm.attributes`).
#[derive(Clone, Copy)]
pub struct Described<'a> {
    pub schema: &'a Value,
    /// The action writing it and the one reading its component again.
    pub set: &'static str,
    pub read: &'static str,
}
impl Described<'_> {
    pub fn writable(&self) -> bool {
        matches!(self.schema["access"].as_str(), Some("read_write" | "write"))
    }
}
impl Field<'_> {
    /// Whether `/set` accepts this field's key.
    pub fn writable(&self) -> bool {
        if let Some(d) = self.described {
            return d.writable();
        }
        if let Some(a) = self.vendor {
            return a.write;
        }
        if let Some((_, d)) = self.tuya {
            return d.write.is_some();
        }
        if let Some((s, p)) = self.semantic {
            return s.actions.iter().any(|a| a.arg.name() == Some(p.name));
        }
        self.reported.is_none() && matches!(self.property, "on" | "level")
    }
    /// The endpoint of the field's component.
    pub fn endpoint(&self) -> u64 {
        self.component["endpoint"].as_u64().unwrap_or(0)
    }
}
pub fn semantics(
    component: &Value,
) -> impl Iterator<Item = &'static crate::zcl_semantic::Semantic> + '_ {
    component["capabilities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            c["id"]
                .as_str()
                .and_then(crate::zcl_semantic::by_capability)
        })
}
/// The fields of a resource. `state` holds the connector's readings (or null): a battery
/// voltage is a field once the device has reported one.
pub fn fields<'a>(resource: &'a Value, state: &Value) -> Vec<Field<'a>> {
    let Some(components) = resource["components"].as_array() else {
        return vec![];
    };
    let mut fields = vec![];
    for (cap, property, key, domain, device_class, unit) in [
        ("zeesm.switch", "on", "state", "switch", None, None),
        (
            "zeesm.temperature",
            "temperature",
            "temperature",
            "sensor",
            Some("temperature"),
            Some("°C"),
        ),
        (
            "zeesm.humidity",
            "humidity",
            "humidity",
            "sensor",
            Some("humidity"),
            Some("%"),
        ),
        (
            "zeesm.battery",
            "battery",
            "battery",
            "sensor",
            Some("battery"),
            Some("%"),
        ),
        (
            "zeesm.illuminance",
            "illuminance",
            "illuminance",
            "sensor",
            Some("illuminance"),
            Some("lx"),
        ),
        (
            "zeesm.power",
            "power",
            "power",
            "sensor",
            Some("power"),
            Some("W"),
        ),
        (
            "zeesm.occupancy",
            "occupancy",
            "occupancy",
            "binary_sensor",
            Some("occupancy"),
            None,
        ),
        ("zeesm.level", "level", "brightness", "number", None, None),
    ] {
        let matching = components
            .iter()
            .filter(|c| {
                c["capabilities"]
                    .as_array()
                    .is_some_and(|v| v.iter().any(|v| v["id"] == cap))
            })
            .collect::<Vec<_>>();
        for component in &matching {
            let suffixed = |key: &str| {
                if matching.len() == 1 {
                    key.to_owned()
                } else {
                    format!("{key}_{}", component["endpoint"].as_u64().unwrap_or(0))
                }
            };
            fields.push(Field {
                component,
                property,
                key: suffixed(key),
                domain,
                device_class,
                unit,
                semantic: None,
                tuya: None,
                vendor: None,
                reported: None,
                described: None,
            });
            // Devices measuring only a voltage report it beside the percentage it becomes.
            if cap == "zeesm.battery"
                && let Some(id) = component["id"].as_str()
                && state
                    .get(format!("{id}/{}", crate::measurement::VOLTAGE_PROPERTY))
                    .is_some()
            {
                fields.push(Field {
                    component,
                    property: crate::measurement::VOLTAGE_PROPERTY,
                    key: suffixed(crate::measurement::VOLTAGE_PROPERTY),
                    domain: "sensor",
                    device_class: Some("voltage"),
                    unit: Some("V"),
                    semantic: None,
                    tuya: None,
                    vendor: None,
                    reported: Some(crate::vendor::ReportedKind::Number),
                    described: None,
                });
            }
        }
    }
    // Friendly standard-cluster capabilities: one field per property; a second component
    // with the same capability gets endpoint-suffixed keys.
    for component in components {
        for s in semantics(component) {
            let shared = components
                .iter()
                .filter(|c| semantics(c).any(|o| o.key == s.key))
                .count()
                > 1;
            for p in s.properties {
                fields.push(Field {
                    component,
                    property: p.name,
                    key: if shared {
                        format!("{}_{}", p.name, component["endpoint"].as_u64().unwrap_or(0))
                    } else {
                        p.name.into()
                    },
                    domain: if matches!(p.decode, crate::zcl_semantic::Decode::Bit(_)) {
                        "binary_sensor"
                    } else {
                        "sensor"
                    },
                    device_class: p.class,
                    unit: (!p.unit.is_empty()).then_some(p.unit),
                    semantic: Some((s, p)),
                    tuya: None,
                    vendor: None,
                    reported: None,
                    described: None,
                });
            }
            // Motors that report what they are doing (`crate::cover::device_limits`).
            let motor = component["capabilities"].as_array().is_some_and(|caps| {
                caps.iter().any(|c| {
                    c["id"] == "zeesm.cover" && c["properties"].get("motor_state").is_some()
                })
            });
            if s.key == "cover" && motor {
                fields.push(Field {
                    component,
                    property: "motor_state",
                    key: if shared {
                        format!(
                            "motor_state_{}",
                            component["endpoint"].as_u64().unwrap_or(0)
                        )
                    } else {
                        "motor_state".into()
                    },
                    domain: "sensor",
                    device_class: None,
                    unit: None,
                    semantic: None,
                    tuya: None,
                    vendor: None,
                    reported: Some(crate::vendor::ReportedKind::Names(
                        &crate::cover::MOTOR_STATES,
                    )),
                    described: None,
                });
            }
        }
    }
    // Tuya datapoints keep their Zigbee2MQTT property names.
    for component in components {
        for device in component["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["id"].as_str().and_then(crate::tuya::by_capability))
        {
            // A datapoint read as several properties projects each of them.
            for d in device.readers() {
                if let crate::tuya::Conv::Phase { names, .. } = d.conv {
                    for (name, unit) in names.into_iter().zip(["V", "A", "W"]) {
                        if !fields.iter().any(|f| f.key == name) {
                            fields.push(Field {
                                component,
                                property: name.get(),
                                key: name.into(),
                                domain: "sensor",
                                device_class: None,
                                unit: Some(unit),
                                semantic: None,
                                tuya: Some((device, d)),
                                vendor: None,
                                reported: None,
                                described: None,
                            });
                        }
                    }
                    continue;
                }
                // Breaker thresholds: each alarm's breaker setting and threshold.
                if let crate::tuya::Conv::Thresholds { .. } = d.conv {
                    use crate::tuya::DatapointExt;
                    for name in d.properties() {
                        if !fields.iter().any(|f| f.key == name) {
                            fields.push(Field {
                                component,
                                property: name,
                                key: name.into(),
                                domain: "sensor",
                                device_class: None,
                                unit: None,
                                semantic: None,
                                tuya: Some((device, d)),
                                vendor: None,
                                reported: None,
                                described: None,
                            });
                        }
                    }
                    continue;
                }
                if fields.iter().any(|f| f.key == d.name) {
                    continue;
                }
                // A property several datapoints report is projected once, through its writer.
                let d = device.named(d.name.get()).unwrap_or(d);
                let boolean = matches!(
                    d.conv,
                    crate::tuya::Conv::Invert
                        | crate::tuya::Conv::Equals(_)
                        | crate::tuya::Conv::Among { .. }
                ) || matches!(
                    (&d.conv, d.write),
                    (crate::tuya::Conv::Raw, Some(crate::tuya::Wire::Bool))
                );
                fields.push(Field {
                    component,
                    property: d.name.get(),
                    key: d.name.into(),
                    domain: if boolean { "binary_sensor" } else { "sensor" },
                    device_class: None,
                    unit: (!d.unit.is_empty()).then_some(d.unit.get()),
                    semantic: None,
                    tuya: Some((device, d)),
                    vendor: None,
                    reported: None,
                    described: None,
                });
            }
        }
    }
    // Manufacturer settings and the Lumi heartbeat keep their Zigbee2MQTT names.
    for component in components {
        for vendor in component["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["id"].as_str().and_then(crate::vendor::by_capability))
        {
            // Standard properties the device reads its own way are the standard fields.
            for a in vendor.attributes().iter().filter(|a| {
                !crate::vendor::standard(a) && !matches!(a.conv, crate::vendor::Conv::Press)
            }) {
                if fields.iter().any(|f| f.key == a.name) {
                    continue;
                }
                let boolean = matches!(a.conv, crate::vendor::Conv::Binary((on, _), _) if matches!(on.get(), "true" | "false"))
                    || matches!(
                        a.conv,
                        crate::vendor::Conv::Frames(..)
                            | crate::vendor::Conv::Purifier(crate::vendor::PURIFIER_FILTER)
                    )
                    || (matches!(a.conv, crate::vendor::Conv::Command(_))
                        && crate::vendor::AttributeExt::schema(a)["type"] == "boolean");
                fields.push(Field {
                    component,
                    property: a.name.get(),
                    key: a.name.into(),
                    domain: if boolean { "binary_sensor" } else { "sensor" },
                    device_class: None,
                    unit: (!a.unit.is_empty()).then_some(a.unit.get()),
                    semantic: None,
                    tuya: None,
                    vendor: Some(a),
                    reported: None,
                    described: None,
                });
            }
            // The Lumi heartbeat and reports: read-only values under their upstream names.
            for r in vendor.reported() {
                if fields.iter().any(|f| f.key == r.name) {
                    continue;
                }
                fields.push(Field {
                    component,
                    property: r.name,
                    key: r.name.into(),
                    domain: if matches!(r.kind, crate::vendor::ReportedKind::Boolean) {
                        "binary_sensor"
                    } else {
                        "sensor"
                    },
                    device_class: None,
                    unit: (!r.unit.is_empty()).then_some(r.unit),
                    semantic: None,
                    tuya: None,
                    vendor: None,
                    reported: Some(r.kind),
                    described: None,
                });
            }
        }
    }
    // Datapoints and attributes a profile describes, by their capability's schema.
    for component in components {
        for capability in component["capabilities"].as_array().into_iter().flatten() {
            let (set, read) = match capability["id"].as_str() {
                Some("zeesm.datapoints") => ("tuya.set", "tuya.query"),
                Some("zeesm.attributes") => ("vendor.set", "vendor.read"),
                _ => continue,
            };
            for (name, schema) in capability["properties"].as_object().into_iter().flatten() {
                if fields.iter().any(|f| f.key == *name) {
                    continue;
                }
                let boolean = schema["type"] == "boolean";
                fields.push(Field {
                    component,
                    property: name.as_str(),
                    key: name.clone(),
                    domain: if boolean { "binary_sensor" } else { "sensor" },
                    device_class: None,
                    unit: schema["unit"].as_str(),
                    semantic: None,
                    tuya: None,
                    vendor: None,
                    reported: None,
                    described: Some(Described { schema, set, read }),
                });
            }
        }
    }
    fields
}
/// The `/set` key of argument-free friendly actions (cover and lock `state`).
pub fn state_key(fields: &[Field<'_>]) -> &'static str {
    if fields.iter().any(|f| f.key == "state") {
        "action_state"
    } else {
        "state"
    }
}
/// Argument-free manufacturer actions under a `/set` key of their own, sent as
/// `{"<key>": "<key>"}`: key, action, the Lumi feature that offers it and a label.
pub const VENDOR_BUTTONS: [(&str, &str, u32, &str); 1] = [(
    "calibrate",
    "vendor.calibrate",
    crate::vendor_lumi_reports::AUTO_CALIBRATION,
    "Calibrate limits",
)];
/// A built-in switch or level field, which light commands combine.
fn plain(field: &Field<'_>) -> bool {
    field.semantic.is_none()
        && field.tuya.is_none()
        && field.vendor.is_none()
        && field.reported.is_none()
        && field.described.is_none()
}
/// A device-supplied key as an error message shows it: at most 64 visible characters.
pub fn shown(key: &str) -> String {
    key.chars().filter(|c| !c.is_control()).take(64).collect()
}
fn envelope(id: &str, action: &str, arguments: Value) -> OperationRequest {
    super::mqtt::envelope("component", id, action, arguments)
}
/// `<device>/<endpoint>/set` and `/get`: keys named as on a one-endpoint device (`state`,
/// `brightness`, `color`…) become the device's keys for that endpoint. Other keys stay as
/// they are and must match a field themselves.
pub fn endpoint_keys(resource: &Value, endpoint: u64, payload: &Value) -> Option<Value> {
    let fields = fields(resource, &Value::Null);
    let suffix = format!("_{endpoint}");
    let mut out = serde_json::Map::new();
    for (key, value) in payload.as_object()? {
        let own = fields
            .iter()
            .find(|f| {
                f.endpoint() == endpoint
                    && (f.key == *key || f.key.strip_suffix(&suffix) == Some(key.as_str()))
            })
            .map(|f| f.key.clone())
            .or_else(|| crate::mqtt_color::endpoint_key(resource, endpoint, key));
        out.insert(own.unwrap_or_else(|| key.clone()), value.clone());
    }
    Some(Value::Object(out))
}
/// Operations for one `/set` or `/get` message, in the order they are admitted: switching and
/// brightness before colour, then every other property. A message is refused as a whole when
/// any key or value is not accepted; the reason names the key. `endpoint` is the endpoint of
/// a `<device>/<endpoint>/set` topic, whose keys are named as on a one-endpoint device.
pub fn commands(
    resource: &Value,
    verb: &str,
    payload: &Value,
    endpoint: Option<u64>,
) -> Result<Vec<OperationRequest>, String> {
    let fields = fields(resource, &Value::Null);
    let renamed;
    let payload = match endpoint {
        Some(endpoint) => {
            renamed = endpoint_keys(resource, endpoint, payload)
                .ok_or("the payload must be a JSON object")?;
            &renamed
        }
        None => payload,
    };
    let arguments = payload
        .as_object()
        .ok_or("the payload must be a JSON object")?;
    match verb {
        "get" => return reads(resource, &fields, arguments),
        "set" if !arguments.is_empty() => {}
        "set" => return Err("the payload names no property".into()),
        _ => return Err("unsupported command".into()),
    }
    let mut rest = arguments.clone();
    let transition = match rest.remove("transition") {
        None => None,
        Some(value) => Some(
            value
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 6553.4)
                .map(|seconds| (seconds * 1000.0).ceil() as u64)
                .ok_or("transition must be 0 to 6553.4 seconds")?,
        ),
    };
    let mut operations = vec![];
    let lit = light(resource, &fields, &mut rest, transition, &mut operations)?;
    if transition.is_some() && !lit {
        return Err("transition applies only to light state, brightness and colour".into());
    }
    if let Some(value) = rest.remove("identify") {
        operations.push(identify(resource, &value)?);
    }
    let state = state_key(&fields);
    // Datapoints of one Tuya device go out in one write.
    let mut tuya: Vec<(String, serde_json::Map<String, Value>)> = vec![];
    for (key, value) in &rest {
        let operation = single(resource, &fields, state, key, value, endpoint)
            .ok_or_else(|| format!("unsupported property or value: {}", shown(key)))?;
        if operation.action == "tuya.set" {
            let Value::Object(values) = operation.arguments else {
                return Err(format!("unsupported property or value: {}", shown(key)));
            };
            match tuya.iter_mut().find(|(id, _)| *id == operation.target.id) {
                Some((_, merged)) => merged.extend(values),
                None => tuya.push((operation.target.id.clone(), values)),
            }
        } else {
            operations.push(operation);
        }
    }
    for (id, values) in tuya {
        operations.push(envelope(&id, "tuya.set", Value::Object(values)));
    }
    Ok(operations)
}
/// `/get`: one read per component the keys name; an empty object reads the first field.
fn reads(
    resource: &Value,
    fields: &[Field<'_>],
    arguments: &serde_json::Map<String, Value>,
) -> Result<Vec<OperationRequest>, String> {
    if arguments.is_empty() {
        let id = fields
            .first()
            .and_then(|f| f.component["id"].as_str())
            .ok_or("the device has no readable property")?;
        return Ok(vec![envelope(id, "device.read", json!({}))]);
    }
    let mut reads: Vec<(String, &'static str)> = vec![];
    for (key, value) in arguments {
        if value != "" {
            return Err(format!("get takes empty values: {}", shown(key)));
        }
        let read = match fields.iter().find(|f| f.key == *key) {
            Some(f) if f.described.is_some() => {
                f.component["id"].as_str().zip(f.described.map(|d| d.read))
            }
            Some(f) if f.tuya.is_some() => f.component["id"].as_str().map(|id| (id, "tuya.query")),
            Some(f) if f.vendor.is_some() => {
                f.component["id"].as_str().map(|id| (id, "vendor.read"))
            }
            Some(f) if plain(f) => f.component["id"].as_str().map(|id| (id, "device.read")),
            Some(_) => None,
            None => crate::mqtt_color::component_of(resource, key).map(|id| (id, "device.read")),
        }
        .ok_or_else(|| format!("unsupported property: {}", shown(key)))?;
        if !reads.iter().any(|(id, _)| id == read.0) {
            reads.push((read.0.to_owned(), read.1));
        }
    }
    Ok(reads
        .into_iter()
        .map(|(id, action)| envelope(&id, action, json!({})))
        .collect())
}
fn switch_command(id: &str, value: &Value) -> Result<OperationRequest, String> {
    match value.as_str() {
        Some("ON") => Ok(envelope(id, "switch.set", json!({"on":true}))),
        Some("OFF") => Ok(envelope(id, "switch.set", json!({"on":false}))),
        Some("TOGGLE") => Ok(envelope(id, "switch.toggle", json!({}))),
        _ => Err("state must be ON, OFF or TOGGLE".into()),
    }
}
fn level(value: &Value) -> Result<u64, String> {
    crate::json_numbers::unsigned(value)
        .filter(|v| *v <= 254)
        .ok_or_else(|| "brightness must be an integer from 0 to 254".into())
}
/// Light keys of every endpoint: `state` with `brightness` becomes one Move to Level with
/// On/Off, as Zigbee2MQTT sends it; colours follow. Returns whether a light key took the
/// transition (plain on/off accepts it and switches at once).
fn light(
    resource: &Value,
    fields: &[Field<'_>],
    rest: &mut serde_json::Map<String, Value>,
    transition: Option<u64>,
    operations: &mut Vec<OperationRequest>,
) -> Result<bool, String> {
    let mut endpoints = fields
        .iter()
        .filter(|f| plain(f) && matches!(f.property, "on" | "level"))
        .map(Field::endpoint)
        .collect::<std::collections::BTreeSet<_>>();
    endpoints.extend(crate::mqtt_color::color_endpoints(resource));
    let mut lit = false;
    let with_transition = |mut arguments: Value| {
        if let Some(ms) = transition {
            arguments["transition_ms"] = json!(ms);
        }
        arguments
    };
    for endpoint in endpoints {
        let find = |property: &str| {
            fields
                .iter()
                .find(|f| plain(f) && f.property == property && f.endpoint() == endpoint)
        };
        let state = find("on").and_then(|f| Some((f, rest.remove(&f.key)?)));
        let brightness = find("level").and_then(|f| Some((f, rest.remove(&f.key)?)));
        let id = |f: &Field<'_>| {
            f.component["id"]
                .as_str()
                .map(String::from)
                .ok_or_else(|| "component without an ID".to_string())
        };
        match (state, brightness) {
            (Some((_, state)), Some((f, value))) => {
                if state != "ON" {
                    return Err("brightness combines only with state ON".into());
                }
                let arguments = json!({"level":level(&value)?,"with_on_off":true});
                operations.push(envelope(&id(f)?, "level.set", with_transition(arguments)));
                lit = true;
            }
            (Some((f, state)), None) => {
                operations.push(switch_command(&id(f)?, &state)?);
                lit = true;
            }
            (None, Some((f, value))) => {
                let arguments = json!({"level":level(&value)?});
                operations.push(envelope(&id(f)?, "level.set", with_transition(arguments)));
                lit = true;
            }
            (None, None) => {}
        }
        let colors = crate::mqtt_color::commands(resource, endpoint, rest, transition)?;
        lit |= !colors.is_empty();
        operations.extend(colors);
    }
    Ok(lit)
}
/// `identify`: `"identify"` (Zigbee2MQTT's value) for the default time, or 0 to 60 seconds.
fn identify(resource: &Value, value: &Value) -> Result<OperationRequest, String> {
    let id = resource["id"].as_str().ok_or("device without an ID")?;
    let arguments = if value == "identify" {
        json!({})
    } else {
        let seconds = crate::json_numbers::unsigned(value)
            .filter(|v| *v <= 60)
            .ok_or("identify takes \"identify\" or 0 to 60 seconds")?;
        json!({"identify_time":seconds})
    };
    Ok(super::mqtt::envelope(
        "resource",
        id,
        "device.identify",
        arguments,
    ))
}
/// One `/set` key outside the light keys.
fn single(
    resource: &Value,
    fields: &[Field<'_>],
    state: &str,
    key: &str,
    value: &Value,
    endpoint: Option<u64>,
) -> Option<OperationRequest> {
    // An endpoint topic addresses only that endpoint's components.
    let components = || {
        resource["components"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(move |c| endpoint.is_none_or(|e| c["endpoint"].as_u64() == Some(e)))
    };
    // On an endpoint topic the cover and lock literals use `state`, as on a one-endpoint device.
    let state = if endpoint.is_some() { "state" } else { state };
    // Argument-free actions: cover and lock `state` literals (under the resource's state
    // key) and keys of their own, such as `trigger_selftest: "test"`.
    for component in components() {
        for s in semantics(component) {
            if let Some(a) = s.actions.iter().find(|a| {
                a.mqtt.is_some_and(|(k, literal)| {
                    value == literal && (if k == "state" { key == state } else { key == k })
                })
            }) {
                return Some(envelope(component["id"].as_str()?, a.name, json!({})));
            }
        }
    }
    // Composite commands such as `{"warning": {"mode": "fire", ...}}`.
    if value.is_object() {
        for component in components() {
            for s in semantics(component) {
                if let Some(a) = s.actions.iter().find(|a| {
                    matches!(a.arg, crate::zcl_semantic::Arg::Fields { key: k, .. } if k == key)
                }) {
                    // Zigbee2MQTT clears a PIN code by setting it to null.
                    if a.name == "lock.pin_code.set" && value["pin_code"].is_null() {
                        return Some(envelope(
                            component["id"].as_str()?,
                            "lock.pin_code.clear",
                            json!({"user": value["user"]}),
                        ));
                    }
                    return Some(envelope(component["id"].as_str()?, a.name, value.clone()));
                }
            }
        }
    }
    // Argument-free manufacturer actions with a key of their own (zeesm extensions).
    if let Some((_, action, feature, _)) = VENDOR_BUTTONS
        .iter()
        .find(|(k, ..)| *k == key && value == *k)
    {
        let component = components().find(|c| {
            c["capabilities"].as_array().into_iter().flatten().any(|v| {
                v["id"]
                    .as_str()
                    .and_then(crate::vendor::by_capability)
                    .is_some_and(|v| v.has(*feature))
            })
        })?;
        return Some(envelope(component["id"].as_str()?, action, json!({})));
    }
    // FP1 presence regions: Zigbee2MQTT's {region_id, zones: [{x, y}]} and {region_id}.
    if matches!(key, "region_upsert" | "region_delete") {
        let component = resource["components"].as_array()?.iter().find(|c| {
            c["capabilities"].as_array().into_iter().flatten().any(|v| {
                v["id"]
                    .as_str()
                    .and_then(crate::vendor::by_capability)
                    .is_some_and(|v| v.has(crate::vendor_lumi_reports::REGIONS))
            })
        })?;
        let region = value["region_id"].as_u64()?;
        let arguments = if key == "region_upsert" {
            let mut zones = 0u64;
            for zone in value["zones"].as_array()? {
                let (x, y) = (zone["x"].as_u64()?, zone["y"].as_u64()?);
                if !(1..=4).contains(&x) || !(1..=7).contains(&y) {
                    return None;
                }
                zones |= 1 << ((y - 1) * 4 + (x - 1));
            }
            json!({"region_id":region,"zones":zones})
        } else {
            json!({"region_id":region})
        };
        return Some(envelope(
            component["id"].as_str()?,
            &format!("vendor.{key}"),
            arguments,
        ));
    }
    if key.starts_with("inching_control_set") {
        return inching_set(fields, key, value);
    }
    let field = fields
        .iter()
        .find(|f| f.key == key && endpoint.is_none_or(|e| f.endpoint() == e))?;
    if let Some(d) = field.described {
        if !d.writable() {
            return None;
        }
        return Some(envelope(
            field.component["id"].as_str()?,
            d.set,
            json!({field.property: value}),
        ));
    }
    if let Some(a) = field.vendor {
        if !a.write {
            return None;
        }
        // Colour lists arrive as {r, g, b} objects.
        let value = match (&a.conv, value) {
            // Segment colours arrive as {segment, color: {r, g, b}} objects.
            (
                crate::vendor::Conv::Segments(_) | crate::vendor::Conv::Strip(false),
                Value::Array(items),
            ) => json!(
                items
                    .iter()
                    .map(|item| {
                        let c = &item["color"];
                        let channel = |n: &str| c[n].as_u64().filter(|v| *v <= 255);
                        Some(format!(
                            "{}=#{:02x}{:02x}{:02x}",
                            item["segment"].as_u64()?,
                            channel("r")?,
                            channel("g")?,
                            channel("b")?
                        ))
                    })
                    .collect::<Option<Vec<_>>>()?
                    .join(";")
            ),
            // Feeder schedules arrive as {days, hour, minute, size} objects.
            (
                crate::vendor::Conv::Message(_, crate::vendor::MESSAGE_SCHEDULE, _),
                Value::Array(items),
            ) => json!(
                items
                    .iter()
                    .map(|i| Some(format!(
                        "{} {:02}:{:02} {}",
                        i["days"].as_str()?,
                        i["hour"].as_u64()?,
                        i["minute"].as_u64()?,
                        i["size"].as_u64()?
                    )))
                    .collect::<Option<Vec<_>>>()?
                    .join("; ")
            ),
            (crate::vendor::Conv::Colors(_), Value::Array(colors)) => json!(
                colors
                    .iter()
                    .map(|c| {
                        let channel = |n: &str| c[n].as_u64().filter(|v| *v <= 255);
                        Some(format!(
                            "#{:02x}{:02x}{:02x}",
                            channel("r")?,
                            channel("g")?,
                            channel("b")?
                        ))
                    })
                    .collect::<Option<Vec<_>>>()?
                    .join(",")
            ),
            _ => value.clone(),
        };
        return Some(envelope(
            field.component["id"].as_str()?,
            "vendor.set",
            json!({a.name: value}),
        ));
    }
    if let Some((_, d)) = field.tuya {
        d.write?;
        // Threshold records are set by their own properties.
        return Some(envelope(
            field.component["id"].as_str()?,
            "tuya.set",
            json!({field.property: value}),
        ));
    }
    if let Some((s, p)) = field.semantic {
        let a = s.actions.iter().find(|a| a.arg.name() == Some(p.name))?;
        return Some(envelope(
            field.component["id"].as_str()?,
            a.name,
            json!({p.name: value}),
        ));
    }
    None
}
/// Zigbee2MQTT exposes of a resource's fields and commands; `state` as for [`fields`].
pub fn exposes(resource: &Value, state: &Value) -> Vec<Value> {
    let fields = fields(resource, state);
    let state_key = state_key(&fields);
    let inching = inching_exposes(&fields);
    let mut exposes=fields.into_iter().map(|f| {
        if let Some(kind) = f.reported {
            use crate::vendor::ReportedKind;
            let mut value = json!({"name":f.property,"property":f.key,"label":f.property.replace('_', " "),"access":5});
            match kind {
                ReportedKind::Boolean => { value["type"]=json!("binary"); value["value_on"]=json!(true); value["value_off"]=json!(false); }
                ReportedKind::Number => { value["type"]=json!("numeric"); }
                ReportedKind::Percent => { value["type"]=json!("numeric"); value["value_min"]=json!(0); value["value_max"]=json!(100); }
                ReportedKind::Names(names) => { value["type"]=json!("enum"); value["values"]=json!(names); }
                ReportedKind::Lookup(values) => { value["type"]=json!("enum"); value["values"]=json!(values.iter().map(|(_, n)| *n).collect::<Vec<_>>()); }
                ReportedKind::Text(_) => { value["type"]=json!("text"); }
            }
            if let Some(unit)=f.unit {value["unit"]=json!(unit);}
            return value;
        }
        if let Some(d) = f.described {
            let access = match d.schema["access"].as_str() { Some("read_write") => 7, Some("write") => 2, _ => 5 };
            let mut value = json!({"name":f.property,"property":f.key,"label":f.property.replace('_'," "),"access":access});
            match d.schema["type"].as_str() {
                Some("boolean") => { value["type"]=json!("binary"); value["value_on"]=json!(true); value["value_off"]=json!(false); }
                Some("string") if d.schema["enum"].is_array() => { value["type"]=json!("enum"); value["values"]=d.schema["enum"].clone(); }
                Some("string") => { value["type"]=json!("text"); }
                _ => {
                    value["type"]=json!("numeric");
                    if !d.schema["minimum"].is_null() { value["value_min"]=d.schema["minimum"].clone(); }
                    if !d.schema["maximum"].is_null() { value["value_max"]=d.schema["maximum"].clone(); }
                }
            }
            if let Some(unit)=f.unit {value["unit"]=json!(unit);}
            return value;
        }
        if let Some(a) = f.vendor {
            // Write-only settings (frames, choices the device never reports) are set-only.
            let write_only = match a.conv {
                crate::vendor::Conv::Frames(..)
                | crate::vendor::Conv::Colors(_)
                | crate::vendor::Conv::Segments(_)
                | crate::vendor::Conv::Strip(_) => true,
                crate::vendor::Conv::Steps(options) => options.iter().all(|(_, read, _)| read.is_none()),
                crate::vendor::Conv::Command(c) => !c.read,
                crate::vendor::Conv::Ewelink(..) => true,
                _ => false,
            };
            let access = match (a.write, write_only) { (true, true) => 2, (true, false) => 7, _ => 5 };
            let mut value = json!({"name":a.name,"property":f.key,"label":a.name.replace('_'," "),"access":access});
            match a.conv {
                crate::vendor::Conv::Lookup(values) => { value["type"]=json!("enum"); value["values"]=json!(values.iter().map(|(n, _)| *n).collect::<Vec<_>>()); }
                crate::vendor::Conv::Steps(options) => { value["type"]=json!("enum"); value["values"]=json!(options.iter().map(|(n, ..)| *n).collect::<Vec<_>>()); }
                crate::vendor::Conv::Clock(_) | crate::vendor::Conv::Minutes(_) | crate::vendor::Conv::Label(true) | crate::vendor::Conv::Version(false) => { value["type"]=json!("text"); }
                crate::vendor::Conv::Frame(_) => {
                    let schema = crate::vendor::AttributeExt::schema(a);
                    if let Some(values) = schema["enum"].as_array() { value["type"]=json!("enum"); value["values"]=json!(values); } else { value["type"]=json!("numeric"); }
                }
                crate::vendor::Conv::Ntc(false) => { value["type"]=json!("numeric"); value["value_min"]=json!(1); value["value_max"]=json!(999); }
                crate::vendor::Conv::Ntc(true) => { value["type"]=json!("numeric"); value["value_min"]=json!(1000); value["value_max"]=json!(9999); }
                crate::vendor::Conv::Segments(max) => {
                    let channel = |n: &str| json!({"type":"numeric","name":n,"property":n,"access":2,"value_min":0,"value_max":255});
                    value["type"]=json!("list");
                    value["item_type"]=json!({"type":"composite","name":"segment_color","label":"segment color","access":2,"features":[
                        {"type":"numeric","name":"segment","property":"segment","access":2,"value_min":1,"value_max":max},
                        {"type":"composite","name":"color","property":"color","access":2,"features":[channel("r"),channel("g"),channel("b")]}]});
                }
                // Zigbee2MQTT lists colours as {r, g, b} objects.
                crate::vendor::Conv::Colors(max) => {
                    let channel = |n: &str| json!({"type":"numeric","name":n,"property":n,"access":2,"value_min":0,"value_max":255});
                    value["type"]=json!("list"); value["length_min"]=json!(1); value["length_max"]=json!(max);
                    value["item_type"]=json!({"type":"composite","name":"color","label":"color","access":2,"features":[channel("r"),channel("g"),channel("b")]});
                }
                crate::vendor::Conv::Command(_) | crate::vendor::Conv::HighByte | crate::vendor::Conv::Inching(..) | crate::vendor::Conv::Affine(..)
                    | crate::vendor::Conv::MaskBit(..) | crate::vendor::Conv::Ewelink(..) => {
                    let schema = crate::vendor::AttributeExt::schema(a);
                    match schema["type"].as_str() {
                        Some("boolean") => { value["type"]=json!("binary"); value["value_on"]=json!(true); value["value_off"]=json!(false); }
                        Some("string") => { value["type"]=json!("enum"); value["values"]=schema["enum"].clone(); }
                        _ => { value["type"]=json!("numeric"); value["value_min"]=schema["minimum"].clone(); value["value_max"]=schema["maximum"].clone(); }
                    }
                }
                crate::vendor::Conv::Binary((on, _), (off, _)) if f.domain != "binary_sensor" => { value["type"]=json!("enum"); value["values"]=json!([on, off]); }
                crate::vendor::Conv::Purifier(_) if crate::vendor::AttributeExt::schema(a)["enum"].is_array() => {
                    value["type"]=json!("enum"); value["values"]=crate::vendor::AttributeExt::schema(a)["enum"].clone();
                }
                _ if f.domain == "binary_sensor" => { value["type"]=json!("binary"); value["value_on"]=json!(true); value["value_off"]=json!(false); }
                _ => { value["type"]=json!("numeric"); }
            }
            if let Some(unit)=f.unit {value["unit"]=json!(unit);}
            return value;
        }
        if let Some((device, d)) = f.tuya {
            use crate::tuya::{DatapointExt, DeviceExt};
            let mut value = json!({"name":f.property,"property":f.key,"label":f.property.replace('_'," "),"access":if d.write.is_some() {7} else {5}});
            match d.conv {
                crate::tuya::Conv::Lookup(_) | crate::tuya::Conv::LookupOr(..) | crate::tuya::Conv::Static(_)
                    | crate::tuya::Conv::Action(..) | crate::tuya::Conv::Texts(_) | crate::tuya::Conv::Power(_)
                    | crate::tuya::Conv::Mode { .. } => { value["type"]=json!("enum"); value["values"]=json!(device.values(d.name.get())); }
                crate::tuya::Conv::Field { names, .. } if !names.is_empty() => { value["type"]=json!("enum"); value["values"]=json!(device.values(d.name.get())); }
                crate::tuya::Conv::Raw if matches!(d.write, Some(crate::tuya::Wire::String)) => { value["type"]=json!("text"); }
                crate::tuya::Conv::Bits { .. } | crate::tuya::Conv::Text | crate::tuya::Conv::Chars { .. } => { value["type"]=json!("text"); }
                crate::tuya::Conv::Schedule { .. } | crate::tuya::Conv::SchedulePairs | crate::tuya::Conv::ScheduleSegments
                    | crate::tuya::Conv::Triples(_) => { value["type"]=json!("text"); }
                crate::tuya::Conv::Faults(_) => {
                    value["type"]=json!("list");
                    value["item_type"]=json!({"type":"enum","name":"fault","label":"fault","access":1,"values":d.schema()["items"]["enum"]});
                }
                // A threshold record's state is ON or OFF; a data format is named.
                crate::tuya::Conv::Thresholds { .. } => {
                    let schema = crate::tuya::property_write_schema(d, f.property);
                    if schema["type"] == "string" { value["type"]=json!("enum"); value["values"]=schema["enum"].clone(); } else { value["type"]=json!("numeric"); }
                }
                _ if f.domain == "binary_sensor" => { value["type"]=json!("binary"); value["value_on"]=json!(true); value["value_off"]=json!(false); }
                _ => { value["type"]=json!("numeric"); }
            }
            if let Some(unit)=f.unit {value["unit"]=json!(unit);}
            return value;
        }
        if let Some((s, p)) = f.semantic {
            use crate::zcl_semantic::Decode;
            let settable = s.actions.iter().any(|a| a.arg.name() == Some(p.name));
            let mut value = json!({"name":p.name,"property":f.key,"label":p.label,"access":if settable {7} else {5}});
            match p.decode {
                Decode::Bit(_) => { value["type"]=json!("binary"); value["value_on"]=json!(true); value["value_off"]=json!(false); }
                Decode::Enum(values) => { value["type"]=json!("enum"); value["values"]=json!(values.iter().map(|(_, n)| *n).collect::<Vec<_>>()); }
                Decode::Inverted => { value["type"]=json!("numeric"); value["value_min"]=json!(0); value["value_max"]=json!(100); }
                Decode::Divide(_) | Decode::Multiply(_) => { value["type"]=json!("numeric"); }
            }
            if let Some(unit)=f.unit {value["unit"]=json!(unit);}
            return value;
        }
        let mut value=json!({"name":f.property,"property":f.key,"label":f.key,"access":if matches!(f.property,"on"|"level") {7} else {5},"type":if matches!(f.property,"on"|"occupancy") {"binary"} else {"numeric"}});
        if f.property=="on" {value["value_on"]=json!("ON");value["value_off"]=json!("OFF");value["value_toggle"]=json!("TOGGLE");}
        if f.property=="occupancy" {value["value_on"]=json!(true);value["value_off"]=json!(false);}
        if f.property=="level" {value["value_min"]=json!(0);value["value_max"]=json!(254);}
        if let Some(unit)=f.unit {value["unit"]=json!(unit);}
        value
    }).collect::<Vec<_>>();
    exposes.extend(crate::mqtt_color::exposes(resource));
    let literals = resource["components"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(semantics)
        .flat_map(|s| s.actions)
        .filter_map(|a| {
            a.mqtt
                .filter(|(k, _)| *k == "state")
                .map(|(_, literal)| literal)
        })
        .collect::<std::collections::BTreeSet<_>>();
    if !literals.is_empty() {
        let key = state_key;
        exposes.push(json!({"name":"state","property":key,"label":"State","type":"enum","access":2,"values":literals}));
    }
    // Argument-free actions with a key of their own (`trigger_selftest`).
    let keyed = resource["components"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(semantics)
        .flat_map(|s| s.actions)
        .filter_map(|a| a.mqtt.filter(|(k, _)| *k != "state"))
        .collect::<std::collections::BTreeSet<_>>();
    for (key, literal) in keyed {
        exposes.push(json!({"name":key,"property":key,"label":key.replace('_', " "),"type":"enum","access":2,"values":[literal]}));
    }
    // Composite commands, in the Zigbee2MQTT composite expose form.
    for a in resource["components"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(semantics)
        .flat_map(|s| s.actions)
    {
        if let crate::zcl_semantic::Arg::Fields { key, fields } = &a.arg {
            let schema = a.arg.schema();
            let features = fields
                .iter()
                .map(|f| {
                    let p = &schema["properties"][f.name];
                    let mut feature = json!({"name":f.name,"property":f.name,"label":f.name.replace('_', " "),"access":2});
                    match p["type"].as_str() {
                        Some("string") if p["enum"].is_array() => {
                            feature["type"] = json!("enum");
                            feature["values"] = p["enum"].clone();
                        }
                        Some("string") => feature["type"] = json!("text"),
                        Some("boolean") => {
                            feature["type"] = json!("binary");
                            feature["value_on"] = json!(true);
                            feature["value_off"] = json!(false);
                        }
                        _ => {
                            feature["type"] = json!("numeric");
                            feature["value_min"] = p["minimum"].clone();
                            feature["value_max"] = p["maximum"].clone();
                        }
                    }
                    feature
                })
                .collect::<Vec<_>>();
            exposes.push(json!({"name":key,"property":key,"label":key.replace('_', " "),"type":"composite","access":2,"features":features}));
        }
    }
    exposes.extend(inching);
    // Upstream names some buttons first (`button_2_single`).
    let first = crate::vendor_lumi::button_first(resource["model"].as_str().unwrap_or(""));
    let actions = resource["components"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|component| {
            let suffix = component["key"]
                .as_str()
                .and_then(|k| k.strip_prefix("button_"));
            component["capabilities"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|c| c["id"] == "zeesm.button")
                .flat_map(|c| {
                    c["events"]["action"]["properties"]["action"]["enum"]
                        .as_array()
                        .into_iter()
                        .flatten()
                })
                .filter_map(Value::as_str)
                .map(move |a| match suffix {
                    Some(s) if first => format!("button_{s}_{a}"),
                    Some(s) => format!("{a}_{s}"),
                    None => a.to_owned(),
                })
        })
        .collect::<std::collections::BTreeSet<_>>();
    if !actions.is_empty() {
        exposes.push(json!({"name":"action","property":"action","label":"Action","type":"enum","access":1,"values":actions}));
    }
    exposes
}
/// Inching settings in Zigbee2MQTT's `inching_control_set` composite: a Tuya switch's flag
/// and time per endpoint in one composite, and each SONOFF channel's flag, time and mode in
/// a composite of its own (`inching_control_set_l2` for a named endpoint). Their features are
/// the flat settings, which zeesm also exposes.
fn inching_exposes(fields: &[Field<'_>]) -> Vec<Value> {
    const NAMES: [&str; 3] = ["inching_control", "inching_time", "inching_mode"];
    let mut composites: Vec<(String, Option<&str>, Vec<Value>)> = vec![];
    for f in fields {
        let Some(a) = f.vendor else { continue };
        let (name, endpoint) = match a.conv {
            crate::vendor::Conv::Inching(_, time) => (NAMES[usize::from(time)], None),
            crate::vendor::Conv::Ewelink(field, ..) => {
                let name = NAMES[usize::from(field.min(2))];
                let endpoint = f.key.strip_prefix(name).and_then(|s| s.strip_prefix('_'));
                (name, endpoint)
            }
            _ => continue,
        };
        let composite = endpoint.map_or_else(
            || "inching_control_set".to_owned(),
            |e| format!("inching_control_set_{e}"),
        );
        let schema = crate::vendor::AttributeExt::schema(a);
        let mut value =
            json!({"name":name,"property":f.key,"label":f.key.replace('_', " "),"access":2});
        if let Some(endpoint) = endpoint {
            value["endpoint"] = json!(endpoint);
        }
        match schema["enum"].as_array() {
            Some(values) => {
                value["type"] = json!("binary");
                value["value_on"] = values[0].clone();
                value["value_off"] = values[1].clone();
            }
            None => {
                value["type"] = json!("numeric");
                value["value_min"] = schema["minimum"].clone();
                value["value_max"] = schema["maximum"].clone();
                value["value_step"] = schema.get("multipleOf").cloned().unwrap_or(json!(1));
                if !a.unit.is_empty() {
                    value["unit"] = json!(a.unit);
                }
            }
        }
        match composites.iter_mut().find(|(k, ..)| *k == composite) {
            Some((.., features)) => features.push(value),
            None => composites.push((composite, endpoint, vec![value])),
        }
    }
    composites
        .into_iter()
        .map(|(key, endpoint, features)| {
            let mut composite = json!({"name":"inching_control_set","property":key,"label":"inching control set","type":"composite","access":2,"features":features});
            if let Some(endpoint) = endpoint {
                composite["endpoint"] = json!(endpoint);
            }
            composite
        })
        .collect()
}
/// A Tuya switch's inching settings also published as Zigbee2MQTT's `inching_control_set`
/// composite, beside their flat keys.
pub fn inching_state(fields: &[Field<'_>], data: &mut serde_json::Map<String, Value>) {
    let composite = fields
        .iter()
        .filter(|f| {
            f.vendor
                .is_some_and(|a| matches!(a.conv, crate::vendor::Conv::Inching(..)))
        })
        .filter_map(|f| {
            data.get(&f.key)
                .filter(|v| !v.is_null())
                .map(|v| (f.key.clone(), v.clone()))
        })
        .collect::<serde_json::Map<_, _>>();
    if !composite.is_empty() {
        data.insert("inching_control_set".into(), Value::Object(composite));
    }
}
/// Zigbee2MQTT's `inching_control_set` composite in a `/set` message: one manufacturer write of
/// the flat settings it names. A SONOFF channel's composite on a named endpoint
/// (`inching_control_set_l2`) names its features without the endpoint.
fn inching_set(fields: &[Field<'_>], key: &str, value: &Value) -> Option<OperationRequest> {
    let suffix = key.strip_prefix("inching_control_set")?;
    let object = value.as_object()?;
    let names = object
        .iter()
        .map(|(k, v)| {
            let name = if suffix.is_empty() || k.ends_with(suffix) {
                k.clone()
            } else {
                format!("{k}{suffix}")
            };
            (name, v.clone())
        })
        .collect::<serde_json::Map<_, _>>();
    let field = fields.iter().find(|f| {
        f.vendor.is_some_and(|a| {
            matches!(
                a.conv,
                crate::vendor::Conv::Inching(..) | crate::vendor::Conv::Ewelink(..)
            ) && names.contains_key(a.name.get())
        })
    })?;
    Some(envelope(
        field.component["id"].as_str()?,
        "vendor.set",
        Value::Object(names),
    ))
}
/// The read-only `linkquality` expose for devices on a backend that reports last-hop LQI:
/// numeric, published in state only (access 1), unit `lqi`, 0-255, a diagnostic. Shape as
/// Zigbee2MQTT declares it in `lib/model/device.ts` (GPL-3.0, facts only, no code copied).
pub fn link_quality_expose() -> Value {
    json!({"type":"numeric","name":"linkquality","property":"linkquality","label":"Link quality",
        "description":"Link quality of the last hop","access":1,"unit":"lqi","value_min":0,
        "value_max":255,"category":"diagnostic"})
}
pub fn value(field: &Field<'_>, state: &Value) -> Value {
    let Some(id) = field.component["id"].as_str() else {
        return Value::Null;
    };
    let observation = &state[format!("{id}/{}", field.property)];
    if observation["quality"] != "known" {
        return Value::Null;
    }
    if field.property == "on" {
        return observation["value"]
            .as_bool()
            .map_or(Value::Null, |v| json!(if v { "ON" } else { "OFF" }));
    }
    observation["value"].clone()
}
#[cfg(test)]
mod tests {
    use super::*;

    /// The one operation a `/set` payload maps to.
    fn one(resource: &Value, payload: Value) -> OperationRequest {
        let mut operations = commands(resource, "set", &payload, None).unwrap();
        assert_eq!(operations.len(), 1, "{payload}");
        operations.remove(0)
    }

    #[test]
    fn vendor_choices_and_colour_lists_project_as_zigbee2mqtt_exposes() {
        let gas = crate::vendor::matching("LUMI", "lumi.sensor_gas.acn02").unwrap();
        let bulb = crate::vendor::matching("LUMI", "lumi.light.agl001").unwrap();
        let resource = json!({"components":[
            {"id":"g","endpoint":1,"capabilities":[gas.capability()]},
            {"id":"b","endpoint":1,"capabilities":[bulb.capability()]}
        ]});
        let exposes = exposes(&resource, &Value::Null);
        let buzzer = exposes.iter().find(|e| e["property"] == "buzzer").unwrap();
        assert_eq!(buzzer["type"], "enum");
        assert_eq!(buzzer["values"], json!(["mute", "alarm"]));
        assert_eq!(buzzer["access"], 2);
        let colors = exposes
            .iter()
            .find(|e| e["property"] == "effect_colors")
            .unwrap();
        assert_eq!(colors["type"], "list");
        assert_eq!(colors["length_max"], 8);
        let set = one(
            &resource,
            json!({"effect_colors":[{"r":255,"g":0,"b":0},{"r":0,"g":0,"b":255}]}),
        );
        assert_eq!(set.action, "vendor.set");
        assert_eq!(set.arguments, json!({"effect_colors":"#ff0000,#0000ff"}));
        assert!(
            commands(
                &resource,
                "set",
                &json!({"effect_colors":[{"r":256,"g":0,"b":0}]}),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn inching_composites_expose_publish_and_write_the_flat_settings() {
        let tuya = crate::vendor::matching("_TZ3000_criiahcg", "TS0002").unwrap();
        let sonoff = crate::vendor::matching("SONOFF", "MINI-ZB2GS").unwrap();
        let device = |vendor: &crate::vendor::Vendor| json!({"components":[{"id":"v","endpoint":1,"capabilities":[vendor.capability()]}]});
        let (tuya, sonoff) = (device(&tuya), device(&sonoff));
        let channel =
            json!({"inching_control_l2":"ENABLE","inching_time_l2":1.5,"inching_mode_l2":"ON"});
        for (resource, payload, arguments) in [
            (
                &tuya,
                json!({"inching_control_set":{"inching_control_1":"ENABLE","inching_time_1":5}}),
                json!({"inching_control_1":"ENABLE","inching_time_1":5}),
            ),
            (
                &sonoff,
                json!({"inching_control_set_l2":channel.clone()}),
                channel.clone(),
            ),
            // Features may also be named without their endpoint.
            (
                &sonoff,
                json!({"inching_control_set_l2":{"inching_control":"ENABLE","inching_time":1.5,"inching_mode":"ON"}}),
                channel.clone(),
            ),
        ] {
            let set = one(resource, payload.clone());
            assert_eq!(set.action, "vendor.set", "{payload}");
            assert_eq!(set.target.id, "v", "{payload}");
            assert_eq!(set.arguments, arguments, "{payload}");
        }
        let features = |resource: &Value, property: &str| {
            let exposes = exposes(resource, &Value::Null);
            let composite = exposes
                .iter()
                .find(|e| e["property"] == property)
                .unwrap_or_else(|| panic!("{property}"))
                .clone();
            assert_eq!(composite["type"], "composite");
            assert_eq!(composite["name"], "inching_control_set");
            assert_eq!(composite["access"], 2);
            composite
        };
        let l2 = features(&sonoff, "inching_control_set_l2");
        assert_eq!(l2["endpoint"], "l2");
        let named = l2["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                (
                    f["name"].clone(),
                    f["property"].clone(),
                    f["endpoint"].clone(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            named,
            [
                (
                    json!("inching_control"),
                    json!("inching_control_l2"),
                    json!("l2")
                ),
                (json!("inching_time"), json!("inching_time_l2"), json!("l2")),
                (json!("inching_mode"), json!("inching_mode_l2"), json!("l2")),
            ]
        );
        let time = &l2["features"][1];
        assert_eq!(
            (&time["value_min"], &time["value_max"], &time["value_step"]),
            (&json!(0.5), &json!(3599.5), &json!(0.5))
        );
        assert_eq!(l2["features"][2]["value_on"], "ON");
        assert!(features(&sonoff, "inching_control_set_l1")["endpoint"] == "l1");
        let one_set = features(&tuya, "inching_control_set");
        assert!(one_set.get("endpoint").is_none());
        let properties = one_set["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["property"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            properties,
            [
                "inching_control_1",
                "inching_time_1",
                "inching_control_2",
                "inching_time_2"
            ]
        );
        assert_eq!(one_set["features"][1]["value_step"], 1);
        // A Tuya switch's observed settings are also published in the composite; SONOFF
        // inching is never reported, so it has none.
        let mut data = serde_json::Map::new();
        data.insert("inching_control_1".into(), json!("ENABLE"));
        data.insert("inching_time_1".into(), json!(5));
        data.insert("inching_time_2".into(), Value::Null);
        inching_state(&fields(&tuya, &Value::Null), &mut data);
        assert_eq!(
            data["inching_control_set"],
            json!({"inching_control_1":"ENABLE","inching_time_1":5})
        );
        let mut data = serde_json::Map::new();
        inching_state(&fields(&sonoff, &Value::Null), &mut data);
        assert!(data.is_empty());
    }

    #[test]
    fn friendly_capabilities_project_fields_exposes_and_set_commands() {
        let resource = json!({"components":[{"id":"c1","endpoint":1,"capabilities":[
            crate::model::capability("zeesm.cover@1"),
            crate::model::capability("zeesm.zcl.closures_window_covering@1")
        ]}]});
        let fields = fields(&resource, &Value::Null);
        assert!(
            fields
                .iter()
                .any(|f| f.key == "position" && f.unit == Some("%"))
        );
        let exposes = exposes(&resource, &Value::Null);
        assert!(
            exposes
                .iter()
                .any(|e| e["property"] == "position" && e["access"] == 7)
        );
        assert!(
            exposes.iter().any(
                |e| e["property"] == "state" && e["values"] == json!(["CLOSE", "OPEN", "STOP"])
            )
        );
        let open = one(&resource, json!({"state":"OPEN"}));
        assert_eq!(open.action, "cover.open");
        let position = one(&resource, json!({"position":40}));
        assert_eq!(
            (position.action.as_str(), &position.arguments),
            ("cover.position.set", &json!({"position":40}))
        );
        assert_eq!(one(&resource, json!({"tilt":"x"})).action, "cover.tilt.set");
    }

    fn light() -> Value {
        let color = crate::color::capability("zeesm.color_xy@1").unwrap();
        let hs = crate::color::capability("zeesm.color_hs@1").unwrap();
        json!({"id":"r","components":[
            {"id":"on1","endpoint":1,"capabilities":[{"id":"zeesm.switch"}]},
            {"id":"lvl1","endpoint":1,"capabilities":[{"id":"zeesm.level"}]},
            {"id":"xy1","endpoint":1,"capabilities":[color]},
            {"id":"hs1","endpoint":1,"capabilities":[hs]},
            {"id":"on2","endpoint":2,"capabilities":[{"id":"zeesm.switch"}]}
        ]})
    }

    #[test]
    fn one_light_message_becomes_level_with_on_off_then_colour_with_the_transition() {
        let resource = light();
        let operations = commands(
            &resource,
            "set",
            &json!({"state_1":"ON","brightness":120,"color":{"h":30,"s":60},"transition":1.25}),
            None,
        )
        .unwrap();
        let summary = operations
            .iter()
            .map(|o| (o.target.id.as_str(), o.action.as_str(), o.arguments.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            summary,
            vec![
                (
                    "lvl1",
                    "level.set",
                    json!({"level":120,"with_on_off":true,"transition_ms":1250})
                ),
                (
                    "hs1",
                    "color.hs.set",
                    json!({"hue":30,"saturation":60,"transition_ms":1250})
                ),
            ]
        );
        // OFF with a brightness, unknown keys and a lone transition refuse the whole message.
        for refused in [
            json!({"state_1":"OFF","brightness":120}),
            json!({"state_1":"ON","unexpected":true}),
            json!({"transition":2}),
            json!({"brightness":255}),
            json!({"brightness":180.5}),
            json!({"state":"ON"}),
            json!({"color":{"x":0.2,"y":0.2,"hue":20}}),
        ] {
            assert!(
                commands(&resource, "set", &refused, None).is_err(),
                "{refused}"
            );
        }
        // Plain on/off accepts a transition and switches at once.
        let off = one(&resource, json!({"state_2":"OFF","transition":3}));
        assert_eq!(
            (off.target.id.as_str(), off.action.as_str()),
            ("on2", "switch.set")
        );
        assert_eq!(off.arguments, json!({"on":false}));
    }

    #[test]
    fn endpoint_topics_and_identify_name_the_devices_own_keys() {
        let resource = light();
        let renamed = endpoint_keys(&resource, 2, &json!({"state":"TOGGLE"})).unwrap();
        assert_eq!(renamed, json!({"state_2":"TOGGLE"}));
        assert_eq!(one(&resource, renamed).action, "switch.toggle");
        let first = endpoint_keys(&resource, 1, &json!({"state":"ON","brightness":3})).unwrap();
        assert_eq!(first, json!({"state_1":"ON","brightness":3}));
        let identify = one(&resource, json!({"identify":"identify"}));
        assert_eq!(
            (identify.target.kind.as_str(), identify.action.as_str()),
            ("resource", "device.identify")
        );
        assert_eq!(identify.arguments, json!({}));
        assert_eq!(
            one(&resource, json!({"identify":5})).arguments,
            json!({"identify_time":5})
        );
        assert!(commands(&resource, "set", &json!({"identify":61}), None).is_err());
        // Reads name each component once, in key order.
        let reads = commands(
            &resource,
            "get",
            &json!({"state_1":"","brightness":"","color":"","color_temp_x":""}),
            None,
        );
        assert!(reads.is_err(), "an unknown key refuses the whole read");
        let reads = commands(
            &resource,
            "get",
            &json!({"state_1":"","brightness":"","color":""}),
            None,
        )
        .unwrap();
        let targets = reads
            .iter()
            .map(|o| o.target.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(targets, vec!["lvl1", "xy1", "on1"]);
        assert!(reads.iter().all(|o| o.action == "device.read"));
        assert!(commands(&resource, "get", &json!({"state_1":"x"}), None).is_err());
    }
}
