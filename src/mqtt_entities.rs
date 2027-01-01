//! Home Assistant MQTT discovery planned per entity: an endpoint's switch, level and colour
//! become one light, a covering, lock, thermostat, fan or siren one entity of its kind,
//! writable settings selects, numbers, switches and texts, and the remaining values sensors.
//! Payload fields follow Home Assistant's documented MQTT discovery schemas
//! (home-assistant.io/integrations/mqtt and the per-component `<component>.mqtt` pages); the
//! code is original.
use crate::mqtt_model::{Field, fields, semantics, state_key};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// What every entity of one network shares.
pub struct Context<'a> {
    pub network: &'a str,
    pub base: &'a str,
    /// Discovery prefix (`[mqtt].discovery_prefix`).
    pub prefix: &'a str,
    /// The bridge availability topic `<base>/bridge/state`.
    pub bridge: &'a str,
    /// `[mqtt].ota_updates`: the update entity offers installation.
    pub ota_updates: bool,
    /// The backend reports last-hop LQI, so devices have a link quality sensor.
    pub linkquality: bool,
    /// `[mqtt].health_interval_minutes` is set: the bridge device has gateway and coordinator
    /// sensors.
    pub health: bool,
}
/// One retained discovery record.
#[derive(Default)]
pub struct Entity {
    pub topic: String,
    pub payload: Value,
    /// The function it presents, by which an imported identity finds it.
    pub role: Role,
}
/// What an entity presents, in the terms of the installations whose identities a device may
/// carry: Zigbee2MQTT's object ID for the same function, and the tails of ZHA unique IDs
/// (after the device address) for it, most specific first.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Role {
    pub z2m: Option<String>,
    pub zha: Vec<String>,
}
impl Role {
    fn new(z2m: Option<&str>, zha: Vec<String>) -> Self {
        Self {
            z2m: z2m.map(str::to_owned),
            zha,
        }
    }
}
/// ZCL clusters of the plain capabilities' values, as ZHA names their entities.
fn plain_clusters(property: &str) -> &'static [u16] {
    match property {
        "on" => &[0x0006],
        "level" => &[0x0008],
        "temperature" => &[0x0402],
        "humidity" => &[0x0405],
        "battery" => &[0x0001],
        "illuminance" => &[0x0400],
        "power" => &[0x0b04, 0x0702],
        "occupancy" => &[0x0406],
        _ => &[],
    }
}
/// Zigbee2MQTT names a value by its property; a key zeesm suffixed with an endpoint has no
/// counterpart, because Zigbee2MQTT suffixes the endpoint names its definitions choose.
fn z2m_object(field: &Field<'_>) -> Option<String> {
    (field.key == field.property).then(|| field.key.clone())
}
/// ZHA unique-ID tails of a value: its endpoint and cluster, then with the property.
fn zha_tails(field: &Field<'_>, bare: bool) -> Vec<String> {
    let endpoint = field.endpoint();
    let clusters = match field.semantic {
        Some((s, _)) => vec![s.cluster],
        None if plain(field) => plain_clusters(field.property).to_vec(),
        None => vec![],
    };
    let mut out = vec![];
    for c in clusters {
        if bare {
            out.push(format!("{endpoint}-{c}"));
        }
        out.push(format!("{endpoint}-{c}-{}", field.property));
    }
    out
}
/// The light state a device publishes on its own topic for one endpoint, with the keys a
/// one-endpoint device uses, when its main state names them differently.
pub struct Light<'a> {
    pub endpoint: u64,
    /// The switch component, which names the light entity.
    pub component: &'a str,
    pub state: String,
    pub brightness: Option<String>,
    pub color: Option<String>,
    pub color_temp: Option<String>,
    pub color_mode: Option<String>,
    /// `<base>/<ieee>/<endpoint>` carries this light's state and takes its commands.
    pub own_topic: bool,
}
/// Availability from `{"state": "online"}`. The connector removes a gone device's or network's
/// retained availability with an empty message, which Home Assistant can still deliver to the
/// entity while it removes it. An empty message renders nothing instead of a template error:
/// Home Assistant ignores an availability value that is neither `online` nor `offline`, and a
/// binary sensor ignores empty template output, so the message changes no state.
pub(crate) const AVAILABILITY_TEMPLATE: &str =
    "{{ value_json.state if value_json is defined else '' }}";
const DIAGNOSTIC: &[&str] = &[
    "battery",
    "battery_voltage",
    "battery_low",
    "linkquality",
    "device_temperature",
    "enrolled",
    "zone_type",
    "trouble",
    "mains_fault",
];
/// Modes Home Assistant's MQTT climate accepts, under the ZCL names that mean them.
const HA_MODES: [&str; 6] = ["off", "auto", "cool", "heat", "dry", "fan_only"];
/// Home Assistant climate actions under the running-state names devices report.
const ACTIONS: &str = "{% set r = value_json.running_state %}{% if r == 'heat' %}heating{% elif r == 'cool' %}cooling{% elif r == 'fan_only' %}fan{% elif r == 'idle' %}idle{% else %}None{% endif %}";

pub fn origin() -> Value {
    json!({"name":"zeesm","sw_version":env!("CARGO_PKG_VERSION")})
}
pub fn bridge_identifier(network: &str) -> String {
    format!("zeesm_bridge_{network}")
}
/// A role in an object ID: allowed characters and at most 48 of them, otherwise a digest.
fn role(value: &str) -> String {
    if !value.is_empty()
        && value.len() <= 48
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        value.to_owned()
    } else {
        format!("h{}", &hex::encode(Sha256::digest(value.as_bytes()))[..16])
    }
}
fn quote(key: &str) -> String {
    Value::String(key.to_owned()).to_string()
}
/// `{"key": <value>}` as a command template; strings are quoted by the template.
fn template(key: &str, text: bool) -> String {
    if text {
        format!("{{{}: {{{{ value | tojson }}}}}}", quote(key))
    } else {
        format!("{{{}: {{{{ value }}}}}}", quote(key))
    }
}
fn read(key: &str) -> String {
    format!("{{{{ value_json.{key} }}}}")
}
pub struct Device<'a> {
    ieee: &'a str,
    block: Value,
    context: &'a Context<'a>,
    /// The identities earlier installations gave the device (`crate::identity_map`).
    identity: Value,
}
impl<'a> Device<'a> {
    pub fn new(resource: &'a Value, facts: &Value, context: &'a Context<'a>) -> Option<Self> {
        let ieee = resource["external_ids"]["ieee"].as_str()?;
        let id = resource["id"].as_str()?;
        let identity = facts["identity"].clone();
        let own = format!("zeesm_{}_{id}", context.network);
        // Zigbee2MQTT's identifier names the Home Assistant device it registered, which keeps
        // its area and name; Home Assistant adds zeesm's identifier to it.
        let identifiers = if identity["zigbee2mqtt"].is_string() {
            json!([format!("zigbee2mqtt_{}", ieee.to_ascii_lowercase()), own])
        } else {
            json!([own])
        };
        let mut block = json!({"identifiers":identifiers,
            "name":resource["name"],"manufacturer":resource["manufacturer"],"model":resource["model"],
            "via_device":bridge_identifier(context.network)});
        if let Some(firmware) = facts["firmware"].as_str() {
            block["sw_version"] = json!(firmware);
        }
        // The area a ZHA device was in; Home Assistant uses it for a device it creates.
        if let Some(area) = identity["area"].as_str() {
            block["suggested_area"] = json!(area);
        }
        Some(Self {
            ieee,
            block,
            context,
            identity,
        })
    }
    /// Gives entities the identities an earlier installation gave them: a Zigbee2MQTT entity
    /// keeps its unique ID and discovery topic, so Home Assistant updates that entity in place
    /// and keeps its entity ID and settings; a ZHA entity's ID becomes the entity ID Home
    /// Assistant gives the new entity (`default_entity_id`, and `object_id` for Home Assistant
    /// before 2025.10, which ignores the former). Each identity names one entity at most.
    fn adopt(&self, entities: &mut [Entity]) {
        let ieee = self.ieee.to_ascii_lowercase();
        let base = self.identity["zigbee2mqtt"].as_str();
        let zha = self.identity["zha"].as_object();
        let mut z2m_taken = std::collections::BTreeSet::new();
        let mut zha_taken = std::collections::BTreeSet::new();
        for entity in entities {
            let Some(domain) = entity.topic.split('/').nth(1).map(str::to_owned) else {
                continue;
            };
            if let (Some(base), Some(object)) = (base, entity.role.z2m.as_deref())
                && crate::mqtt_discovery::segment(object)
                && z2m_taken.insert((domain.clone(), object.to_owned()))
            {
                if domain != "device_automation" {
                    entity.payload["unique_id"] = json!(format!("{ieee}_{object}_{base}"));
                }
                entity.topic = format!("{}/{domain}/{ieee}/{object}/config", self.context.prefix);
            }
            let Some(zha) = zha.filter(|_| domain != "device_automation") else {
                continue;
            };
            if let Some(id) = entity.role.zha.iter().find_map(|tail| {
                zha.get(&format!("{domain}:{tail}"))
                    .and_then(Value::as_str)
                    .filter(|id| !zha_taken.contains(*id))
            }) {
                zha_taken.insert(id.to_owned());
                entity.payload["default_entity_id"] = json!(id);
                if let Some((_, object)) = id.split_once('.') {
                    entity.payload["object_id"] = json!(object);
                }
            }
        }
    }
    fn state_topic(&self) -> String {
        format!("{}/{}", self.context.base, self.ieee)
    }
    fn command_topic(&self, endpoint: Option<u64>) -> String {
        match endpoint {
            Some(endpoint) => format!("{}/{}/{endpoint}/set", self.context.base, self.ieee),
            None => format!("{}/{}/set", self.context.base, self.ieee),
        }
    }
    /// The common payload of one entity: names follow `has_entity_name`, so `null` makes the
    /// entity the device's main feature and other names never repeat the device name.
    fn entity(
        &self,
        domain: &str,
        object: &str,
        name: Value,
        role: Role,
        entities: &mut Vec<Entity>,
    ) -> usize {
        let base = self.context.base;
        let mut payload = json!({"name":name,"unique_id":format!("zeesm_{}_{object}",self.context.network),
            "availability":[{"topic":self.context.bridge,"value_template":AVAILABILITY_TEMPLATE},
                {"topic":format!("{base}/{}/availability",self.ieee),"value_template":AVAILABILITY_TEMPLATE}],
            "availability_mode":"all","device":self.block,"origin":origin()});
        if domain == "device_automation" {
            payload = json!({"device":self.block,"origin":origin()});
        }
        entities.push(Entity {
            topic: format!("{}/{domain}/zeesm_{object}/config", self.context.prefix),
            payload,
            role,
        });
        entities.len() - 1
    }
}
/// The object ID of a value entity: its component, plus the property unless the component
/// projected only that one value before entities were planned per function (those IDs keep
/// existing Home Assistant entities). A setting added beside a typed value (a switch's
/// power-on behavior) does not count, so the value keeps its ID.
fn value_object(field: &Field<'_>, all: &[Field<'_>]) -> String {
    let id = field.component["id"].as_str().unwrap_or("");
    let setting = |f: &Field<'_>| {
        f.semantic
            .is_some_and(|(s, _)| crate::zcl_semantic::is_setting(s))
    };
    let legacy = all
        .iter()
        .filter(|f| f.reported.is_none() && f.component["id"] == id && !setting(f))
        .count();
    if legacy == 1 && field.reported.is_none() && !setting(field) {
        id.to_owned()
    } else {
        format!("{id}_{}", role(field.property))
    }
}
/// A label for an entity name: the property's own label, with its endpoint when the key
/// carries one.
fn label(field: &Field<'_>) -> String {
    let text = field
        .semantic
        .map(|(_, p)| p.label.to_owned())
        .unwrap_or_else(|| {
            let mut text = field.property.replace('_', " ");
            if let Some(first) = text.get(..1) {
                text.replace_range(..1, &first.to_uppercase());
            }
            text
        });
    if field.key != field.property
        && let Some(endpoint) = field.key.rsplit_once('_').map(|(_, e)| e)
        && endpoint.parse::<u8>().is_ok()
    {
        return format!("{text} {endpoint}");
    }
    text
}
/// Light endpoints: a switch with a level or colour on the same endpoint.
pub fn lights<'a>(resource: &'a Value, fields: &[Field<'a>]) -> Vec<Light<'a>> {
    let colors = crate::mqtt_color::color_endpoints(resource);
    let mut out = vec![];
    for switch in fields.iter().filter(|f| plain(f) && f.property == "on") {
        let endpoint = switch.endpoint();
        let level = fields
            .iter()
            .find(|f| plain(f) && f.property == "level" && f.endpoint() == endpoint);
        if level.is_none() && !colors.contains(&endpoint) {
            continue;
        }
        let key = |name: &str| crate::mqtt_color::endpoint_key(resource, endpoint, name);
        let light = Light {
            endpoint,
            component: switch.component["id"].as_str().unwrap_or(""),
            state: switch.key.clone(),
            brightness: level.map(|f| f.key.clone()),
            color: key("color"),
            color_temp: key("color_temp"),
            color_mode: key("color_mode"),
            own_topic: false,
        };
        let own_topic = light.state != "state"
            || light
                .brightness
                .as_deref()
                .is_some_and(|k| k != "brightness")
            || light.color.as_deref().is_some_and(|k| k != "color")
            || light
                .color_temp
                .as_deref()
                .is_some_and(|k| k != "color_temp")
            || light
                .color_mode
                .as_deref()
                .is_some_and(|k| k != "color_mode");
        out.push(Light { own_topic, ..light });
    }
    out
}
impl Light<'_> {
    /// The endpoint's light state under one-endpoint keys, from the device's main state.
    pub fn state(&self, data: &serde_json::Map<String, Value>) -> Value {
        let mut out = serde_json::Map::new();
        for (name, key) in [
            ("state", Some(&self.state)),
            ("brightness", self.brightness.as_ref()),
            ("color", self.color.as_ref()),
            ("color_temp", self.color_temp.as_ref()),
            ("color_mode", self.color_mode.as_ref()),
        ] {
            if let Some(value) = key.and_then(|k| data.get(k)) {
                out.insert(name.into(), value.clone());
            }
        }
        Value::Object(out)
    }
}
fn plain(field: &Field<'_>) -> bool {
    field.semantic.is_none()
        && field.tuya.is_none()
        && field.vendor.is_none()
        && field.reported.is_none()
        && field.described.is_none()
}
/// Every discovery record of one device. `state` holds the connector's readings and `facts`
/// what the gateway knows about the device beyond its components.
pub fn plan(resource: &Value, state: &Value, facts: &Value, context: &Context) -> Vec<Entity> {
    let Some(device) = Device::new(resource, facts, context) else {
        return vec![];
    };
    let fields = fields(resource, state);
    let mut used = vec![false; fields.len()];
    let mut entities = vec![];
    let position = |key: &str| fields.iter().position(|f| f.key == key);
    lights_of(&device, resource, &fields, &mut used, &mut entities);
    composites(&device, resource, &fields, &mut used, &mut entities);
    climate_by_name(&device, &fields, &mut used, &mut entities);
    fan_by_name(&device, &fields, &mut used, &mut entities);
    for (index, field) in fields.iter().enumerate() {
        if used[index] {
            continue;
        }
        value_entity(&device, field, &fields, state, &mut entities);
    }
    buttons(&device, resource, facts, &mut entities);
    events(&device, resource, &mut entities);
    if facts["ota"] == true {
        update(&device, resource, &mut entities);
    }
    if context.linkquality
        && let Some(id) = resource["id"].as_str()
        && position("linkquality").is_none()
    {
        let i = device.entity(
            "sensor",
            &format!("{id}_linkquality"),
            json!("Linkquality"),
            Role::new(Some("linkquality"), vec![]),
            &mut entities,
        );
        let p = &mut entities[i].payload;
        p["state_topic"] = json!(device.state_topic());
        p["value_template"] = json!(read("linkquality"));
        p["unit_of_measurement"] = json!("lqi");
        p["state_class"] = json!("measurement");
        p["entity_category"] = json!("diagnostic");
        p["enabled_by_default"] = json!(false);
        p["icon"] = json!("mdi:signal");
    }
    device.adopt(&mut entities);
    entities
}
fn lights_of<'a>(
    device: &Device,
    resource: &'a Value,
    fields: &[Field<'a>],
    used: &mut [bool],
    entities: &mut Vec<Entity>,
) {
    let lights = lights(resource, fields);
    let several = lights.len() > 1;
    for light in &lights {
        for (index, f) in fields.iter().enumerate() {
            if plain(f) && f.endpoint() == light.endpoint && matches!(f.property, "on" | "level") {
                used[index] = true;
            }
        }
        let components = color_components(resource, light.endpoint);
        let name = if several {
            json!(format!("Light {}", light.endpoint))
        } else {
            Value::Null
        };
        let i = device.entity(
            "light",
            &format!("{}_light", light.component),
            name,
            Role::new(
                (!several).then_some("light"),
                vec![light.endpoint.to_string()],
            ),
            entities,
        );
        let p = &mut entities[i].payload;
        let (state, command) = if light.own_topic {
            (
                format!("{}/{}", device.state_topic(), light.endpoint),
                device.command_topic(Some(light.endpoint)),
            )
        } else {
            (device.state_topic(), device.command_topic(None))
        };
        p["schema"] = json!("json");
        p["state_topic"] = json!(state);
        p["command_topic"] = json!(command);
        p["brightness"] = json!(light.brightness.is_some());
        p["brightness_scale"] = json!(254);
        p["flash"] = json!(false);
        let mut modes = vec![];
        if components.xy {
            modes.push("xy");
        }
        if components.hs {
            modes.push("hs");
        }
        if let Some((min, max)) = components.temperature {
            modes.push("color_temp");
            p["min_mireds"] = json!(min);
            p["max_mireds"] = json!(max);
        }
        if modes.is_empty() {
            modes.push(if light.brightness.is_some() {
                "brightness"
            } else {
                "onoff"
            });
        }
        p["supported_color_modes"] = json!(modes);
    }
}
struct ColorComponents {
    xy: bool,
    hs: bool,
    /// The physical mired range, when colour temperature can be commanded.
    temperature: Option<(u64, u64)>,
}
fn color_components(resource: &Value, endpoint: u64) -> ColorComponents {
    let mut out = ColorComponents {
        xy: false,
        hs: false,
        temperature: None,
    };
    for component in resource["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["endpoint"].as_u64() == Some(endpoint))
    {
        for capability in component["capabilities"].as_array().into_iter().flatten() {
            match capability["id"].as_str() {
                Some("zeesm.color_xy") => out.xy = true,
                Some("zeesm.color_hs") => out.hs = true,
                Some("zeesm.color_temperature") => {
                    let command = &capability["commands"]["color.temperature.set"];
                    let mired = &command["arguments"]["mired"];
                    if command["available"] != false
                        && let (Some(min), Some(max)) =
                            (mired["minimum"].as_u64(), mired["maximum"].as_u64())
                    {
                        out.temperature = Some((min, max));
                    }
                }
                _ => {}
            }
        }
    }
    out
}
/// Entities of friendly standard clusters that combine several values: covering, lock,
/// thermostat (with a fan on its endpoint), fan and siren.
fn composites(
    device: &Device,
    resource: &Value,
    fields: &[Field<'_>],
    used: &mut [bool],
    entities: &mut Vec<Entity>,
) {
    let state_literal = state_key(fields);
    let components = resource["components"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let count = |key: &str| {
        components
            .iter()
            .filter(|c| semantics(c).any(|s| s.key == key))
            .count()
    };
    for component in &components {
        let Some(id) = component["id"].as_str() else {
            continue;
        };
        let endpoint = component["endpoint"].as_u64().unwrap_or(0);
        for s in semantics(component) {
            // A device with several of a kind addresses each through its endpoint topic.
            let several = count(s.key) > 1;
            let own = |property: &str| {
                fields
                    .iter()
                    .position(|f| f.component["id"] == id && f.property == property)
            };
            let key = |property: &str| own(property).map(|i| fields[i].key.clone());
            let command = device.command_topic(several.then_some(endpoint));
            // Commands to an endpoint topic use one-endpoint keys.
            let set_key = |property: &str| {
                if several {
                    property.to_owned()
                } else {
                    key(property).unwrap_or_else(|| property.to_owned())
                }
            };
            let literal = if several { "state" } else { state_literal };
            let name = |kind: &str| {
                if several {
                    json!(format!("{kind} {endpoint}"))
                } else {
                    Value::Null
                }
            };
            // Zigbee2MQTT names one of a kind by its kind; ZHA by the endpoint, or the
            // endpoint and the cluster.
            let role = |kind: &str, tails: &[String]| {
                Role::new((!several).then_some(kind), tails.to_vec())
            };
            let (bare, clustered) = (endpoint.to_string(), format!("{endpoint}-{}", s.cluster));
            match s.key {
                "cover" => {
                    let i = device.entity(
                        "cover",
                        &format!("{id}_cover"),
                        name("Cover"),
                        role("cover", &[bare.clone(), clustered.clone()]),
                        entities,
                    );
                    let p = &mut entities[i].payload;
                    p["command_topic"] = json!(command);
                    for (field, value) in [
                        ("payload_open", "OPEN"),
                        ("payload_close", "CLOSE"),
                        ("payload_stop", "STOP"),
                    ] {
                        p[field] = json!(json!({literal: value}).to_string());
                    }
                    for (property, status, status_template, set_topic, set_template, variable) in [
                        (
                            "position",
                            "position_topic",
                            "position_template",
                            "set_position_topic",
                            "set_position_template",
                            "position",
                        ),
                        (
                            "tilt",
                            "tilt_status_topic",
                            "tilt_status_template",
                            "tilt_command_topic",
                            "tilt_command_template",
                            "tilt_position",
                        ),
                    ] {
                        // Motors moving only through Analog Output have no tilt
                        // (`crate::cover::device_limits`).
                        let declared = component["capabilities"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .find(|c| c["id"] == "zeesm.cover")
                            .and_then(|c| c["properties"].as_object());
                        let has = declared.is_none_or(|p| p.contains_key(property));
                        if let Some(k) = key(property).filter(|_| has) {
                            p[status] = json!(device.state_topic());
                            p[status_template] = json!(read(&k));
                            p[set_topic] = json!(command);
                            p[set_template] = json!(format!(
                                "{{{}: {{{{ {variable} }}}}}}",
                                quote(&set_key(property))
                            ));
                        }
                    }
                    if let Some(k) = key("motor_state") {
                        p["state_topic"] = json!(device.state_topic());
                        p["value_template"] = json!(format!(
                            "{{% set m = value_json.{k} %}}{{% if m in ['opening', 'closing', 'stopped'] %}}{{{{ m }}}}{{% else %}}None{{% endif %}}"
                        ));
                    }
                    for property in ["position", "tilt", "motor_state"] {
                        if let Some(i) = own(property) {
                            used[i] = true;
                        }
                    }
                }
                "lock" => {
                    let Some(k) = key("lock_state") else {
                        continue;
                    };
                    let i = device.entity(
                        "lock",
                        &format!("{id}_lock"),
                        name("Lock"),
                        role("lock", &[clustered.clone(), bare.clone()]),
                        entities,
                    );
                    let p = &mut entities[i].payload;
                    p["command_topic"] = json!(command);
                    p["payload_lock"] = json!(json!({literal: "LOCK"}).to_string());
                    p["payload_unlock"] = json!(json!({literal: "UNLOCK"}).to_string());
                    p["state_topic"] = json!(device.state_topic());
                    p["value_template"] = json!(read(&k));
                    p["state_locked"] = json!("locked");
                    p["state_unlocked"] = json!("unlocked");
                    p["state_jammed"] = json!("not_fully_locked");
                    if let Some(i) = own("lock_state") {
                        used[i] = true;
                    }
                }
                "thermostat" => {
                    let i = device.entity(
                        "climate",
                        &format!("{id}_climate"),
                        name("Thermostat"),
                        role("climate", &[bare.clone(), clustered.clone()]),
                        entities,
                    );
                    let p = &mut entities[i].payload;
                    let topic = device.state_topic();
                    if let Some(k) = key("local_temperature") {
                        p["current_temperature_topic"] = json!(topic);
                        p["current_temperature_template"] = json!(read(&k));
                    }
                    if let Some(k) = key("heating_setpoint") {
                        p["temperature_state_topic"] = json!(topic);
                        p["temperature_state_template"] = json!(read(&k));
                        p["temperature_command_topic"] = json!(command);
                        p["temperature_command_template"] =
                            json!(template(&set_key("heating_setpoint"), false));
                    }
                    if let Some(k) = key("system_mode") {
                        p["mode_state_topic"] = json!(topic);
                        p["mode_state_template"] = json!(format!(
                            "{{% set m = value_json.{k} %}}{{% if m in {modes:?} %}}{{{{ m }}}}{{% else %}}None{{% endif %}}",
                            modes = HA_MODES
                        ));
                        p["mode_command_topic"] = json!(command);
                        p["mode_command_template"] = json!(template(&set_key("system_mode"), true));
                        p["modes"] = json!(HA_MODES);
                    }
                    if let (Some(h), Some(c)) = (key("heating"), key("cooling")) {
                        let mode = key("system_mode").unwrap_or_else(|| "system_mode".into());
                        p["action_topic"] = json!(topic);
                        p["action_template"] = json!(format!(
                            "{{% if value_json.{mode} == 'off' %}}off{{% elif value_json.{h} %}}heating{{% elif value_json.{c} %}}cooling{{% elif value_json.{h} is none and value_json.{c} is none %}}None{{% else %}}idle{{% endif %}}"
                        ));
                    }
                    p["min_temp"] = json!(5);
                    p["max_temp"] = json!(35);
                    p["temp_step"] = json!(0.5);
                    p["precision"] = json!(0.1);
                    p["temperature_unit"] = json!("C");
                    // A fan control on the same endpoint is the thermostat's fan mode.
                    let fan = components.iter().find(|c| {
                        c["endpoint"].as_u64() == Some(endpoint)
                            && semantics(c).any(|s| s.key == "fan")
                    });
                    if let Some(fan) = fan
                        && let Some(f) = fields.iter().position(|f| {
                            f.component["id"] == fan["id"] && f.property == "fan_mode"
                        })
                    {
                        p["fan_mode_state_topic"] = json!(topic);
                        p["fan_mode_state_template"] = json!(read(&fields[f].key));
                        p["fan_mode_command_topic"] = json!(command);
                        p["fan_mode_command_template"] = json!(template(
                            if several { "fan_mode" } else { &fields[f].key },
                            true
                        ));
                        p["fan_modes"] = json!(enum_values(&fields[f]));
                        used[f] = true;
                    }
                    for property in [
                        "local_temperature",
                        "heating_setpoint",
                        "system_mode",
                        "heating",
                        "cooling",
                    ] {
                        if let Some(i) = own(property) {
                            used[i] = true;
                        }
                    }
                }
                "fan" => {
                    let Some(f) = own("fan_mode") else {
                        continue;
                    };
                    if used[f] {
                        continue;
                    }
                    let k = fields[f].key.clone();
                    let i = device.entity(
                        "fan",
                        &format!("{id}_fan"),
                        name("Fan"),
                        role("fan", std::slice::from_ref(&clustered)),
                        entities,
                    );
                    let p = &mut entities[i].payload;
                    let mode = set_key("fan_mode");
                    p["command_topic"] = json!(command);
                    p["payload_on"] = json!(json!({&mode: "on"}).to_string());
                    p["payload_off"] = json!(json!({&mode: "off"}).to_string());
                    p["state_topic"] = json!(device.state_topic());
                    p["state_value_template"] = json!(format!(
                        "{{% set m = value_json.{k} %}}{{% if m is none %}}None{{% elif m == 'off' %}}OFF{{% else %}}ON{{% endif %}}"
                    ));
                    let presets = enum_values(&fields[f])
                        .into_iter()
                        .filter(|v| v != "off" && v != "on")
                        .collect::<Vec<_>>();
                    p["preset_mode_command_topic"] = json!(command);
                    p["preset_mode_command_template"] = json!(template(&mode, true));
                    p["preset_mode_state_topic"] = json!(device.state_topic());
                    p["preset_mode_value_template"] = json!(format!(
                        "{{% set m = value_json.{k} %}}{{% if m in {presets:?} %}}{{{{ m }}}}{{% else %}}None{{% endif %}}"
                    ));
                    p["preset_modes"] = json!(presets);
                    used[f] = true;
                }
                "warning_device" => {
                    let i = device.entity(
                        "siren",
                        &format!("{id}_siren"),
                        name("Siren"),
                        role("siren", &[bare.clone(), clustered.clone()]),
                        entities,
                    );
                    let p = &mut entities[i].payload;
                    let tones = crate::zcl_semantic::action("warning.start")
                        .and_then(|(_, a)| match &a.arg {
                            crate::zcl_semantic::Arg::Fields { fields, .. } => {
                                fields.iter().find(|f| f.name == "mode")
                            }
                            _ => None,
                        })
                        .and_then(|f| match f.kind {
                            crate::zcl_semantic::FieldKind::Choice(values) => Some(
                                values
                                    .iter()
                                    .map(|(_, n)| *n)
                                    .filter(|n| *n != "stop")
                                    .collect::<Vec<_>>(),
                            ),
                            _ => None,
                        })
                        .unwrap_or_default();
                    p["command_topic"] = json!(command);
                    p["available_tones"] = json!(tones);
                    p["support_duration"] = json!(true);
                    p["support_volume_set"] = json!(true);
                    p["command_template"] = json!(
                        "{\"warning\": {\"mode\": \"{{ tone | default('emergency', true) }}\", \"duration\": {{ duration | default(10, true) | int }}, \"level\": \"{% set v = volume_level | default(0.5, true) %}{% if v < 0.25 %}low{% elif v < 0.5 %}medium{% elif v < 0.75 %}high{% else %}very_high{% endif %}\"}}"
                    );
                    p["command_off_template"] = json!("{\"warning\": {\"mode\": \"stop\"}}");
                    p["optimistic"] = json!(true);
                }
                _ => {}
            }
        }
    }
}
/// Values an enumerated field takes, from whichever table describes it.
fn enum_values(field: &Field<'_>) -> Vec<String> {
    use crate::tuya::DeviceExt;
    let names = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect();
    if let Some((_, p)) = field.semantic {
        return match p.decode {
            crate::zcl_semantic::Decode::Enum(values) => {
                values.iter().map(|(_, n)| (*n).to_owned()).collect()
            }
            _ => vec![],
        };
    }
    if let Some((device, d)) = field.tuya {
        return names(&device.values(d.name.get()));
    }
    if let Some(d) = field.described {
        return d.schema["enum"]
            .as_array()
            .map(|v| {
                v.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
    }
    if let Some(a) = field.vendor {
        return crate::vendor::AttributeExt::schema(a)["enum"]
            .as_array()
            .map(|v| {
                v.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
    }
    match field.reported {
        Some(crate::vendor::ReportedKind::Names(values)) => names(values),
        Some(crate::vendor::ReportedKind::Lookup(values)) => {
            values.iter().map(|(_, n)| (*n).to_owned()).collect()
        }
        _ => vec![],
    }
}
/// Tuya and manufacturer thermostats, recognised by their upstream property names.
fn climate_by_name(
    device: &Device,
    fields: &[Field<'_>],
    used: &mut [bool],
    entities: &mut Vec<Entity>,
) {
    let free = |name: &str, writable: bool| {
        fields.iter().position(|f| {
            f.key == name && (f.tuya.is_some() || f.vendor.is_some()) && (!writable || f.writable())
        })
    };
    let Some(setpoint) = ["current_heating_setpoint", "occupied_heating_setpoint"]
        .into_iter()
        .find_map(|name| free(name, true))
    else {
        return;
    };
    let Some(id) = fields[setpoint].component["id"].as_str() else {
        return;
    };
    let topic = device.state_topic();
    let command = device.command_topic(None);
    let i = device.entity(
        "climate",
        &format!("{id}_climate"),
        Value::Null,
        Role::new(Some("climate"), vec![]),
        entities,
    );
    let p = &mut entities[i].payload;
    let target = fields[setpoint].key.clone();
    p["temperature_state_topic"] = json!(topic);
    p["temperature_state_template"] = json!(read(&target));
    p["temperature_command_topic"] = json!(command);
    p["temperature_command_template"] = json!(template(&target, false));
    if let Some(a) = fields[setpoint].vendor {
        let schema = crate::vendor::AttributeExt::schema(a);
        if let (Some(min), Some(max)) = (schema["minimum"].as_f64(), schema["maximum"].as_f64()) {
            p["min_temp"] = json!(min);
            p["max_temp"] = json!(max);
        }
    }
    p["temp_step"] = json!(0.5);
    p["precision"] = json!(0.1);
    p["temperature_unit"] = json!("C");
    used[setpoint] = true;
    if let Some(current) = free("local_temperature", false) {
        p["current_temperature_topic"] = json!(topic);
        p["current_temperature_template"] = json!(read(&fields[current].key));
        used[current] = true;
    }
    match free("system_mode", true) {
        Some(mode) => {
            let modes = enum_values(&fields[mode])
                .into_iter()
                .filter(|m| HA_MODES.contains(&m.as_str()))
                .collect::<Vec<_>>();
            let k = &fields[mode].key;
            p["mode_state_topic"] = json!(topic);
            p["mode_state_template"] = json!(format!(
                "{{% set m = value_json.{k} %}}{{% if m in {modes:?} %}}{{{{ m }}}}{{% else %}}None{{% endif %}}"
            ));
            p["mode_command_topic"] = json!(command);
            p["mode_command_template"] = json!(template(k, true));
            p["modes"] = json!(modes);
            used[mode] = true;
        }
        // Without a mode setting the thermostat only heats.
        None => {
            p["modes"] = json!(["heat"]);
            p["mode_state_topic"] = json!(topic);
            p["mode_state_template"] = json!("heat");
        }
    }
    if let Some(running) = fields
        .iter()
        .position(|f| f.key == "running_state" && (f.tuya.is_some() || f.vendor.is_some()))
    {
        p["action_topic"] = json!(topic);
        p["action_template"] = json!(ACTIONS.replace("running_state", &fields[running].key));
        used[running] = true;
    }
    if let Some(preset) = free("preset", true) {
        let k = fields[preset].key.clone();
        let presets = enum_values(&fields[preset])
            .into_iter()
            .filter(|v| v != "none")
            .collect::<Vec<_>>();
        p["preset_mode_state_topic"] = json!(topic);
        p["preset_mode_value_template"] = json!(format!(
            "{{% set m = value_json.{k} %}}{{% if m in {presets:?} %}}{{{{ m }}}}{{% else %}}None{{% endif %}}"
        ));
        p["preset_mode_command_topic"] = json!(command);
        p["preset_mode_command_template"] = json!(template(&k, true));
        p["preset_modes"] = json!(presets);
        used[preset] = true;
    }
}
/// Manufacturer and Tuya fans (the IKEA STARKVIND air purifier), recognised by their upstream
/// `fan_state` and `fan_mode` names: one fan whose presets are the modes other than off.
fn fan_by_name(
    device: &Device,
    fields: &[Field<'_>],
    used: &mut [bool],
    entities: &mut Vec<Entity>,
) {
    let free = |name: &str| {
        fields
            .iter()
            .position(|f| f.key == name && (f.tuya.is_some() || f.vendor.is_some()) && f.writable())
    };
    let (Some(state), Some(mode)) = (free("fan_state"), free("fan_mode")) else {
        return;
    };
    if used[state] || used[mode] {
        return;
    }
    let Some(id) = fields[state].component["id"].as_str() else {
        return;
    };
    let (state_key, mode_key) = (fields[state].key.clone(), fields[mode].key.clone());
    let presets = enum_values(&fields[mode])
        .into_iter()
        .filter(|m| m != "off")
        .collect::<Vec<_>>();
    let topic = device.state_topic();
    let command = device.command_topic(None);
    let i = device.entity(
        "fan",
        &format!("{id}_fan"),
        Value::Null,
        Role::new(Some("fan"), vec![]),
        entities,
    );
    let p = &mut entities[i].payload;
    p["state_topic"] = json!(topic);
    p["state_value_template"] = json!(read(&state_key));
    p["command_topic"] = json!(command);
    p["payload_on"] = json!(json!({&state_key: "ON"}).to_string());
    p["payload_off"] = json!(json!({&state_key: "OFF"}).to_string());
    p["preset_mode_state_topic"] = json!(topic);
    p["preset_mode_value_template"] = json!(format!(
        "{{% set m = value_json.{mode_key} %}}{{% if m in {presets:?} %}}{{{{ m }}}}{{% else %}}None{{% endif %}}"
    ));
    p["preset_mode_command_topic"] = json!(command);
    p["preset_mode_command_template"] = json!(template(&mode_key, true));
    p["preset_modes"] = json!(presets);
    used[state] = true;
    used[mode] = true;
}
/// Device class and state class of a numeric reading from its name and unit, only where
/// Home Assistant accepts that unit for the class.
fn measurement_class(name: &str, unit: Option<&str>) -> Option<&'static str> {
    let has = |part: &str| name.split('_').any(|p| p == part) || name == part;
    Some(match unit? {
        "°C" if name.contains("temperature") => "temperature",
        "%" if has("humidity") => "humidity",
        "%" if has("battery") => "battery",
        "%" if has("moisture") => "moisture",
        "hPa" if has("pressure") => "pressure",
        "lx" => "illuminance",
        "W" | "kW" => "power",
        "V" | "mV" => "voltage",
        "A" | "mA" => "current",
        "kWh" | "Wh" | "MWh" => "energy",
        "VA" => "apparent_power",
        "Hz" => "frequency",
        "ppm" if has("co2") => "carbon_dioxide",
        "ppm" if has("co") => "carbon_monoxide",
        "ppb" if has("voc") => "volatile_organic_compounds_parts",
        "µg/m³" if has("pm25") => "pm25",
        "µg/m³" if has("pm10") => "pm10",
        "m/s" => "wind_speed",
        "s" | "min" | "h" => "duration",
        _ => return None,
    })
}
fn binary_class(name: &str) -> Option<&'static str> {
    Some(match name {
        "occupancy" => "occupancy",
        "presence" => "presence",
        "contact" => "door",
        "water_leak" => "moisture",
        "smoke" => "smoke",
        "gas" => "gas",
        "carbon_monoxide" => "carbon_monoxide",
        "vibration" => "vibration",
        "tamper" => "tamper",
        "battery_low" => "battery",
        "window_open" => "window",
        "trouble" | "mains_fault" | "keyerror" | "valve_alarm" => "problem",
        _ => return None,
    })
}
/// The class of an IAS zone alarm from the zone type the device reported at setup.
fn zone_class(zone: &Value) -> &'static str {
    match zone.as_str() {
        Some("motion") => "motion",
        Some("contact") => "opening",
        Some("fire") => "smoke",
        Some("water") => "moisture",
        Some("carbon_monoxide") => "carbon_monoxide",
        Some("vibration") => "vibration",
        _ => "safety",
    }
}
/// A sensor, binary sensor or setting for one remaining field.
fn value_entity(
    device: &Device,
    field: &Field<'_>,
    all: &[Field<'_>],
    state: &Value,
    entities: &mut Vec<Entity>,
) {
    let object = value_object(field, all);
    let key = field.key.clone();
    let topic = device.state_topic();
    let several = |property: &str| {
        all.iter()
            .filter(|f| plain(f) && f.property == property)
            .count()
            > 1
    };
    if plain(field) && field.property == "on" {
        let name = if several("on") {
            json!(format!("Switch {}", field.endpoint()))
        } else {
            Value::Null
        };
        let endpoint = field.endpoint();
        let role = Role::new(
            (!several("on")).then_some("switch"),
            vec![endpoint.to_string(), format!("{endpoint}-6")],
        );
        let i = device.entity("switch", &object, name, role, entities);
        let p = &mut entities[i].payload;
        p["state_topic"] = json!(topic);
        p["value_template"] = json!(read(&key));
        p["command_topic"] = json!(device.command_topic(None));
        p["payload_on"] = json!(json!({&key:"ON"}).to_string());
        p["payload_off"] = json!(json!({&key:"OFF"}).to_string());
        p["state_on"] = json!("ON");
        p["state_off"] = json!("OFF");
        return;
    }
    // A level without a switch on its endpoint stays a number from 0 to 254.
    if plain(field) && field.property == "level" {
        let name = if several("level") {
            format!("Level {}", field.endpoint())
        } else {
            "Level".into()
        };
        let role = Role::new(None, vec![format!("{}-8", field.endpoint())]);
        let i = device.entity("number", &object, json!(name), role, entities);
        let p = &mut entities[i].payload;
        p["state_topic"] = json!(topic);
        p["value_template"] = json!(read(&key));
        p["command_topic"] = json!(device.command_topic(None));
        p["command_template"] = json!(format!("{{{}: {{{{ value | int }}}}}}", quote(&key)));
        p["min"] = json!(0);
        p["max"] = json!(254);
        p["step"] = json!(1);
        p["mode"] = json!("slider");
        return;
    }
    if field.writable() {
        if let Some(schema) = write_schema(field) {
            setting(device, field, &object, &schema, entities);
        }
        return;
    }
    if field.domain == "binary_sensor" {
        let role = Role::new(z2m_object(field).as_deref(), zha_tails(field, true));
        let i = device.entity(
            "binary_sensor",
            &object,
            json!(label(field)),
            role,
            entities,
        );
        let p = &mut entities[i].payload;
        p["state_topic"] = json!(topic);
        p["value_template"] = json!(format!(
            "{{{{ 'None' if value_json.{key} is none else (value_json.{key} | tojson) }}}}"
        ));
        // Zigbee2MQTT's `contact` is true while closed; Home Assistant's door is on while open.
        let (on, off) = if field.property == "contact" {
            ("false", "true")
        } else {
            ("true", "false")
        };
        p["payload_on"] = json!(on);
        p["payload_off"] = json!(off);
        let class = match field.semantic {
            Some((s, prop)) if s.key == "ias_zone" && matches!(prop.name, "alarm" | "alarm_2") => {
                let zone = field.component["id"]
                    .as_str()
                    .map(|id| &state[format!("{id}/zone_type")]["value"])
                    .unwrap_or(&Value::Null);
                Some(zone_class(zone))
            }
            _ => field.device_class.or_else(|| binary_class(field.property)),
        };
        if let Some(class) = class {
            p["device_class"] = json!(class);
        }
        if DIAGNOSTIC.contains(&field.property) {
            p["entity_category"] = json!("diagnostic");
        }
        return;
    }
    let values = enum_values(field);
    let text = matches!(field.reported, Some(crate::vendor::ReportedKind::Text(_)))
        || field.vendor.is_some_and(|a| {
            crate::vendor::AttributeExt::schema(a)["type"] == "string" && values.is_empty()
        })
        || field.tuya.is_some_and(|(_, d)| {
            use crate::tuya::DatapointExt;
            d.schema()["type"] == "string" && values.is_empty()
        })
        || field
            .described
            .is_some_and(|d| d.schema["type"] == "string" && values.is_empty());
    let role = Role::new(z2m_object(field).as_deref(), zha_tails(field, true));
    let i = device.entity("sensor", &object, json!(label(field)), role, entities);
    let p = &mut entities[i].payload;
    p["state_topic"] = json!(topic);
    p["value_template"] = json!(read(&key));
    if !values.is_empty() {
        p["device_class"] = json!("enum");
        p["options"] = json!(values);
    } else if !text {
        if let Some(unit) = field.unit {
            p["unit_of_measurement"] = json!(unit);
        }
        let class = field
            .device_class
            .or_else(|| measurement_class(field.property, field.unit));
        if let Some(class) = class {
            p["device_class"] = json!(class);
        }
        if class == Some("energy") {
            p["state_class"] = json!("total_increasing");
        } else if class.is_some() || field.unit.is_some() {
            p["state_class"] = json!("measurement");
        }
    }
    if DIAGNOSTIC.contains(&field.property) {
        p["entity_category"] = json!("diagnostic");
    }
}
/// The schema of the values `/set` accepts for a writable field.
fn write_schema(field: &Field<'_>) -> Option<Value> {
    if let Some(d) = field.described {
        let mut schema = d.schema.clone();
        if let Some(o) = schema.as_object_mut() {
            o.remove("label");
            o.remove("access");
            o.remove("unit");
        }
        return Some(schema);
    }
    if let Some(a) = field.vendor {
        // Colour lists and segment colours have no Home Assistant control, nor does a SONOFF
        // inching field, which is written only with the channel's other two.
        if matches!(
            a.conv,
            crate::vendor::Conv::Colors(_)
                | crate::vendor::Conv::Segments(_)
                | crate::vendor::Conv::Strip(_)
                | crate::vendor::Conv::Message(_, crate::vendor::MESSAGE_SCHEDULE, _)
                | crate::vendor::Conv::Ewelink(..)
        ) {
            return None;
        }
        let mut schema = crate::vendor::AttributeExt::schema(a);
        if let crate::vendor::Conv::Numeric(scale) = a.conv {
            schema["step"] = json!(1.0 / scale);
        }
        return Some(schema);
    }
    if let Some((_, d)) = field.tuya {
        let mut schema = crate::tuya::property_write_schema(d, field.property);
        if let crate::tuya::Conv::Scale(f) | crate::tuya::Conv::ScaleFrom(f) = d.conv {
            schema["step"] = json!(1.0 / f);
        }
        // A number takes whole steps where writes round or require them, else the steps its
        // decimals or divisor give.
        if let crate::tuya::Conv::Number(n) = d.conv {
            let n = &n[0];
            schema["step"] = json!(if n.step != crate::tuya::STEP_ANY {
                1.0
            } else if n.decimals >= 0 {
                10f64.powi(-i32::from(n.decimals))
            } else if n.divisor > 1.0 {
                1.0 / n.divisor
            } else {
                1.0
            });
        }
        if matches!(d.conv, crate::tuya::Conv::Schedule { .. }) {
            schema["type"] = json!("string");
        }
        return Some(schema);
    }
    if let Some((s, p)) = field.semantic {
        let action = s.actions.iter().find(|a| a.arg.name() == Some(p.name))?;
        let mut schema = action.arg.schema()["properties"][p.name].clone();
        if let crate::zcl_semantic::Arg::Number { factor, .. } = action.arg {
            schema["step"] = json!(1.0 / factor);
        }
        return Some(schema);
    }
    None
}
/// A writable value as a configuration entity: a switch for on/off values, a select for
/// named values, a number for numbers and a text for free text.
fn setting(
    device: &Device,
    field: &Field<'_>,
    object: &str,
    schema: &Value,
    entities: &mut Vec<Entity>,
) {
    let key = field.key.clone();
    let topic = device.state_topic();
    let command = device.command_topic(None);
    // Write-only settings have no reported state: Home Assistant keeps their last command.
    let write_only = field.vendor.is_some_and(|a| {
        !a.read
            || matches!(a.conv, crate::vendor::Conv::Frames(..))
            || matches!(a.conv, crate::vendor::Conv::Steps(o) if o.iter().all(|(_, r, _)| r.is_none()))
            || matches!(a.conv, crate::vendor::Conv::Command(c) if !c.read)
    }) || field.tuya.is_some_and(|(device, d)| {
        device.readers().all(|x| x.name != d.name)
    });
    let options = schema["enum"].as_array().map(|v| {
        v.iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect::<Vec<_>>()
    });
    let on_off = options.as_ref().is_some_and(|o| {
        o.len() == 2 && o.iter().any(|v| v == "ON") && o.iter().any(|v| v == "OFF")
    });
    let (domain, mut p) = if schema["type"] == "boolean" || on_off {
        let (on, off) = if on_off {
            (json!("ON"), json!("OFF"))
        } else {
            (json!(true), json!(false))
        };
        let mut p = json!({"command_topic":command,
            "payload_on":json!({&key: on}).to_string(),"payload_off":json!({&key: off}).to_string()});
        if !write_only {
            p["state_topic"] = json!(topic);
            p["value_template"] = json!(if on_off {
                read(&key)
            } else {
                format!("{{{{ value_json.{key} | tojson }}}}")
            });
            p["state_on"] = json!(if on_off { "ON" } else { "true" });
            p["state_off"] = json!(if on_off { "OFF" } else { "false" });
        } else {
            p["optimistic"] = json!(true);
        }
        ("switch", p)
    } else if let Some(options) = options {
        let mut p = json!({"command_topic":command,"command_template":template(&key, true),"options":options});
        if !write_only {
            p["state_topic"] = json!(topic);
            p["value_template"] = json!(read(&key));
        } else {
            p["optimistic"] = json!(true);
        }
        ("select", p)
    } else if matches!(schema["type"].as_str(), Some("number" | "integer")) {
        let integer = schema["type"] == "integer";
        let step = schema["step"]
            .as_f64()
            .unwrap_or(if integer { 1.0 } else { 0.1 });
        // Without declared bounds a value takes the signed 32-bit range of its wire value.
        let min = schema["minimum"]
            .as_f64()
            .unwrap_or(-2_147_483_648.0 * step.min(1.0));
        let max = schema["maximum"]
            .as_f64()
            .unwrap_or(2_147_483_647.0 * step.min(1.0));
        let mut p = json!({"command_topic":command,"command_template":template(&key, false),
            "min":min,"max":max,"step":step,"mode":if (max - min) / step > 1000.0 {"box"} else {"auto"}});
        if let Some(unit) = field.unit {
            p["unit_of_measurement"] = json!(unit);
        }
        if !write_only {
            p["state_topic"] = json!(topic);
            p["value_template"] = json!(read(&key));
        } else {
            p["optimistic"] = json!(true);
        }
        ("number", p)
    } else if schema["type"] == "string" {
        let max = schema["maxLength"].as_u64().unwrap_or(255).min(255);
        let mut p = json!({"command_topic":command,"command_template":template(&key, true),
            "min":schema["minLength"].as_u64().unwrap_or(0),"max":max,"mode":"text"});
        if !write_only {
            p["state_topic"] = json!(topic);
            p["value_template"] = json!(read(&key));
        }
        ("text", p)
    } else {
        return;
    };
    p["entity_category"] = json!("config");
    // Zigbee2MQTT's switches of a setting carry the `switch_` prefix; ZHA names settings by
    // their attribute, so only the property's own name can match.
    let z2m = z2m_object(field).map(|o| {
        if domain == "switch" {
            format!("switch_{o}")
        } else {
            o
        }
    });
    let role = Role::new(z2m.as_deref(), zha_tails(field, false));
    let i = device.entity(domain, object, json!(label(field)), role, entities);
    if let (Value::Object(target), Value::Object(fields)) = (&mut entities[i].payload, p.take()) {
        target.extend(fields);
    }
}
/// Self-test (argument-free actions with a key of their own) and identify buttons.
fn buttons(device: &Device, resource: &Value, facts: &Value, entities: &mut Vec<Entity>) {
    for component in resource["components"].as_array().into_iter().flatten() {
        let Some(id) = component["id"].as_str() else {
            continue;
        };
        for vendor in component["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["id"].as_str().and_then(crate::vendor::by_capability))
        {
            for (key, _, feature, label) in crate::mqtt_model::VENDOR_BUTTONS {
                if vendor.has(feature) {
                    let i = device.entity(
                        "button",
                        &format!("{id}_{key}"),
                        json!(label),
                        Role::new(Some(key), vec![]),
                        entities,
                    );
                    let p = &mut entities[i].payload;
                    p["command_topic"] = json!(device.command_topic(None));
                    p["payload_press"] = json!(json!({key: key}).to_string());
                    p["entity_category"] = json!("config");
                }
            }
        }
        for s in semantics(component) {
            for a in s.actions {
                if let Some((key, literal)) = a.mqtt.filter(|(k, _)| *k != "state") {
                    let object = format!("{id}_{}", role(key));
                    let role = Role::new(Some(key), vec![]);
                    let i = device.entity("button", &object, json!(a.summary), role, entities);
                    let p = &mut entities[i].payload;
                    p["command_topic"] = json!(device.command_topic(None));
                    p["payload_press"] = json!(json!({key: literal}).to_string());
                    p["entity_category"] = json!("diagnostic");
                }
            }
        }
    }
    if facts["identify"] == true
        && let Some(id) = resource["id"].as_str()
    {
        let i = device.entity(
            "button",
            &format!("{id}_identify"),
            Value::Null,
            Role::new(Some("identify"), vec![]),
            entities,
        );
        let p = &mut entities[i].payload;
        p["command_topic"] = json!(device.command_topic(None));
        p["payload_press"] = json!(json!({"identify":"identify"}).to_string());
        p["device_class"] = json!("identify");
        p["entity_category"] = json!("diagnostic");
    }
}
/// Every action name a device publishes, as `crate::mqtt` names them.
pub fn action_names(resource: &Value) -> Vec<String> {
    let first = crate::vendor_lumi::button_first(resource["model"].as_str().unwrap_or(""));
    let mut out = std::collections::BTreeSet::new();
    for component in resource["components"].as_array().into_iter().flatten() {
        let suffix = component["key"]
            .as_str()
            .and_then(|k| k.strip_prefix("button_"));
        for capability in component["capabilities"].as_array().into_iter().flatten() {
            if capability["id"] != "zeesm.button" {
                continue;
            }
            for action in capability["events"]["action"]["properties"]["action"]["enum"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                out.insert(match suffix {
                    Some(s) if first => format!("button_{s}_{action}"),
                    Some(s) => format!("{action}_{s}"),
                    None => action.to_owned(),
                });
            }
        }
    }
    out.into_iter().collect()
}
/// Button presses as one event entity and one device trigger per action.
fn events(device: &Device, resource: &Value, entities: &mut Vec<Entity>) {
    let actions = action_names(resource);
    let Some(id) = resource["id"].as_str() else {
        return;
    };
    if actions.is_empty() {
        return;
    }
    let i = device.entity(
        "event",
        &format!("{id}_action"),
        json!("Action"),
        Role::new(Some("action"), vec![]),
        entities,
    );
    let p = &mut entities[i].payload;
    p["state_topic"] = json!(device.state_topic());
    p["event_types"] = json!(actions);
    // Messages without an action render nothing, which Home Assistant ignores.
    p["value_template"] = json!(
        "{% if value_json.action is defined and value_json.action %}{{ {'event_type': value_json.action} | tojson }}{% endif %}"
    );
    p["device_class"] = json!("button");
    for action in &actions {
        // Zigbee2MQTT's trigger of the same action keeps the automations that use it.
        let i = device.entity(
            "device_automation",
            &format!("{id}_action_{}", role(action)),
            Value::Null,
            Role::new(Some(&format!("action_{action}")), vec![]),
            entities,
        );
        let p = &mut entities[i].payload;
        p["automation_type"] = json!("trigger");
        p["topic"] = json!(device.state_topic());
        p["type"] = json!("action");
        p["subtype"] = json!(action);
        p["payload"] = json!(action);
        p["value_template"] = json!("{{ value_json.action }}");
    }
}
/// Firmware: the versions the device's checks and updates found, and installation when MQTT
/// updates are allowed.
fn update(device: &Device, resource: &Value, entities: &mut Vec<Entity>) {
    let Some(id) = resource["id"].as_str() else {
        return;
    };
    let ieee = device.ieee;
    let base = device.context.base;
    let allowed = device.context.ota_updates;
    let i = device.entity(
        "update",
        &format!("{id}_update"),
        Value::Null,
        Role::new(Some("update"), vec![]),
        entities,
    );
    let p = &mut entities[i].payload;
    p["device_class"] = json!("firmware");
    p["entity_category"] = json!("config");
    p["state_topic"] = json!(device.state_topic());
    p["value_template"] = json!(
        "{% set u = value_json['update'] if value_json['update'] is defined else none %}{% if u is none %}{% else %}{{ {'installed_version': (u.installed_version | string) if u.installed_version is not none else none, 'latest_version': (u.latest_version | string) if u.latest_version is not none else none, 'in_progress': u.state == 'updating'} | tojson }}{% endif %}"
    );
    if allowed {
        p["command_topic"] = json!(format!("{base}/bridge/request/device/ota_update/update"));
        p["payload_install"] = json!(json!({"id":ieee}).to_string());
    }
}
/// The gateway's own Home Assistant device for one network: connection, version and pairing,
/// and with health reports its coordinator's identity from `bridge/info` and the gateway's
/// health from `bridge/health`.
pub fn bridge(context: &Context, name: &str) -> Vec<Entity> {
    let block = json!({"identifiers":[bridge_identifier(context.network)],"name":name,
        "manufacturer":"zeesm","model":"Zigbee gateway","sw_version":env!("CARGO_PKG_VERSION")});
    let base = context.base;
    let entity = |domain: &str, role: &str, name: &str, fields: Value| {
        let mut payload = json!({"name":name,"unique_id":format!("zeesm_bridge_{}_{role}",context.network),
            "device":block,"origin":origin()});
        if let (Value::Object(target), Value::Object(fields)) = (&mut payload, fields) {
            target.extend(fields);
        }
        Entity {
            topic: format!(
                "{}/{domain}/zeesm_bridge_{}_{role}/config",
                context.prefix, context.network
            ),
            payload,
            role: Role::default(),
        }
    };
    let mut entities = vec![
        entity(
            "binary_sensor",
            "connection_state",
            "Connection state",
            json!({"state_topic":context.bridge,"value_template":AVAILABILITY_TEMPLATE,
                "payload_on":"online","payload_off":"offline","device_class":"connectivity",
                "entity_category":"diagnostic"}),
        ),
        entity(
            "sensor",
            "version",
            "Version",
            json!({"state_topic":format!("{base}/bridge/info"),"value_template":"{{ value_json.version }}",
                "availability_topic":context.bridge,"availability_template":AVAILABILITY_TEMPLATE,
                "entity_category":"diagnostic","icon":"mdi:zigbee"}),
        ),
        entity(
            "switch",
            "permit_join",
            "Permit join",
            json!({"state_topic":format!("{base}/bridge/info"),
                "value_template":"{{ 'ON' if value_json.permit_join else 'OFF' }}",
                "command_topic":format!("{base}/bridge/request/permit_join"),
                "payload_on":"{\"time\": 254}","payload_off":"{\"time\": 0}",
                "availability_topic":context.bridge,"availability_template":AVAILABILITY_TEMPLATE,
                "entity_category":"config","icon":"mdi:human-greeting-proximity"}),
        ),
        // `restart` restarts this network's coordinator session.
        entity(
            "button",
            "restart",
            "Restart network",
            json!({"command_topic":format!("{base}/bridge/request/restart"),"payload_press":"",
                "device_class":"restart","availability_topic":context.bridge,
                "availability_template":AVAILABILITY_TEMPLATE,"entity_category":"config"}),
        ),
        // The network's log level through `options`; a network whose logging is off has no
        // Zigbee2MQTT name, and "None" leaves the select unknown.
        entity(
            "select",
            "log_level",
            "Log level",
            json!({"state_topic":format!("{base}/bridge/info"),
                "value_template":"{{ value_json.log_level if value_json.log_level is defined else 'None' }}",
                "command_topic":format!("{base}/bridge/request/options"),
                "command_template":"{\"options\": {\"advanced\": {\"log_level\": \"{{ value }}\"}}}",
                "options":["error","warning","info","debug"],
                "availability_topic":context.bridge,"availability_template":AVAILABILITY_TEMPLATE,
                "entity_category":"config"}),
        ),
    ];
    if !context.health {
        return entities;
    }
    // Diagnostic sensors of one value each, shown as `shown`. A retained topic cleared on
    // removal leaves `value_json` undefined and a missing value is null: both render "None",
    // which Home Assistant shows as unknown.
    let guarded = |value: &str, shown: &str| {
        format!("{{{{ ({shown}) if value_json is defined and {value} is not none else 'None' }}}}")
    };
    let sensor = |role: &str, name: &str, topic: &str, value: &str, fields: Value| {
        let mut payload = json!({"state_topic":format!("{base}/bridge/{topic}"),
            "value_template":guarded(value, value),
            "availability_topic":context.bridge,"availability_template":AVAILABILITY_TEMPLATE,
            "entity_category":"diagnostic"});
        if let (Value::Object(target), Value::Object(fields)) = (&mut payload, fields) {
            target.extend(fields);
        }
        entity("sensor", role, name, payload)
    };
    let mib = json!({"unit_of_measurement":"MiB","device_class":"data_size","state_class":"measurement",
        "suggested_display_precision":0});
    let count = |icon: &str| json!({"state_class":"measurement","icon":icon});
    entities.extend([
        sensor(
            "coordinator_firmware",
            "Coordinator firmware",
            "info",
            "value_json.coordinator.meta.firmware",
            json!({"icon":"mdi:chip"}),
        ),
        sensor(
            "coordinator_ieee",
            "Coordinator IEEE address",
            "info",
            "value_json.coordinator.ieee_address",
            json!({"icon":"mdi:identifier"}),
        ),
        sensor(
            "channel",
            "Channel",
            "info",
            "value_json.network.channel",
            json!({"icon":"mdi:radio-tower"}),
        ),
        // The PAN ID as the four hexadecimal digits Zigbee tools show.
        sensor(
            "pan_id",
            "PAN ID",
            "info",
            "value_json.network.pan_id",
            json!({"icon":"mdi:identifier","value_template":guarded("value_json.network.pan_id",
                "'0x%04x' % value_json.network.pan_id")}),
        ),
        sensor(
            "extended_pan_id",
            "Extended PAN ID",
            "info",
            "value_json.network.extended_pan_id",
            json!({"icon":"mdi:identifier"}),
        ),
        sensor(
            "started",
            "Started",
            "health",
            "value_json.process.started_at",
            json!({"device_class":"timestamp"}),
        ),
        sensor(
            "memory_used",
            "Memory used",
            "health",
            "value_json.process.memory_used_mb",
            mib.clone(),
        ),
        sensor(
            "cpu",
            "CPU",
            "health",
            "value_json.process.cpu_percent",
            json!({"unit_of_measurement":"%","state_class":"measurement","icon":"mdi:cpu-64-bit",
                "suggested_display_precision":1}),
        ),
        sensor(
            "devices",
            "Devices",
            "health",
            "value_json.network.devices",
            count("mdi:counter"),
        ),
        sensor(
            "devices_online",
            "Devices online",
            "health",
            "value_json.network.devices_online",
            count("mdi:lan-connect"),
        ),
        sensor(
            "disk_free",
            "Free disk space",
            "health",
            "value_json.storage.free_mb",
            mib,
        ),
    ]);
    entities
}

#[cfg(test)]
#[path = "mqtt_entities_tests.rs"]
mod tests;
