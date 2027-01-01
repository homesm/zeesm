//! zeesm's devices in HomeSM's model (`docs/homesm-module.md`): parts from components grouped
//! by endpoint, catalogue capabilities and units, declared kinds from what a device says it is,
//! readings, and button events with one part per button. A zeesm capability without a
//! catalogue counterpart is left out.

use homesm_base::{Color, Data};
use homesm_protocol::{Availability, Device, Identifier, Limits, Part, PartCapability, Versions};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use uuid::Uuid;

/// The largest XY coordinate Zigbee's Color Control encodes (65279/65536).
pub const XY_MAX: f64 = crate::color::XY_MAX;
/// The buttons a remote's On/Off and Level Control commands become.
const REMOTE_BUTTONS: [&str; 4] = ["on", "off", "up", "down"];

/// How one zeesm property becomes one catalogue value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conv {
    /// The same number or boolean.
    Same,
    /// A boolean negated: zeesm's `contact` is true when closed, HomeSM's `open` when open.
    Not,
    /// Zigbee's level 0-254 to percent: 1 is 0 %, 254 is 100 %.
    Level,
    /// Mireds to kelvin.
    Mired,
    /// Kilo to base unit (kWh to Wh).
    Kilo,
    /// Milli to base unit (mV to V).
    Milli,
    /// One coordinate of the colour: the reading is the whole colour.
    ColorX,
    ColorY,
    Hue,
    Saturation,
    /// The same text (a fan's mode).
    Text,
    /// `ON`/`OFF` text, or a boolean, as a boolean.
    OnText,
    /// A covering's motor: `opening`, `closing`, `stopped` (`UP`, `DOWN`, `STOP`; `blocked` is
    /// stopped).
    Moving,
    /// A thermostat's system mode as the catalogue's: emergency heating is heating,
    /// precooling is cooling; other modes have no counterpart.
    Mode,
    /// A thermostat's running state text: heating, cooling, the fan, or idle.
    Running,
    /// A thermostat's running state bits: heating (this one) or cooling (the sibling).
    Heating,
    Cooling,
    /// A lock's state: a lock not fully locked is jammed.
    LockState,
    /// A fan's mode as its speed: off 0 %, low 33 %, medium 67 %, high and on 100 %.
    FanSpeed,
    /// A valve's `open`/`close` text.
    Valve,
}

/// One zeesm property a command writes: the action that writes it and its argument's name.
#[derive(Clone, Debug, PartialEq)]
pub struct Write {
    pub component: Uuid,
    pub action: String,
    pub argument: String,
}

/// A thermostat's commands.
#[derive(Clone, Debug, PartialEq)]
pub struct Thermostat {
    pub setpoint: Option<Write>,
    /// The device's setpoint range, °C.
    pub range: (f64, f64),
    /// Its mode, with the catalogue's modes and the device's word for each.
    pub mode: Option<(Write, Vec<(&'static str, String)>)>,
}

/// A siren's commands: an IAS warning device, or a maker's alarm setting.
#[derive(Clone, Debug, PartialEq)]
pub enum Siren {
    Warning(Uuid),
    Setting { write: Write, on: Value, off: Value },
}

/// A maker's covering: its position setting and its motor command (open, close, stop words).
#[derive(Clone, Debug, PartialEq)]
pub struct VendorCover {
    pub position: Option<Write>,
    pub motor: Option<(Write, [String; 3])>,
}

/// Where one zeesm property goes.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub part: String,
    pub capability: &'static str,
    pub value: &'static str,
    pub conv: Conv,
}

/// What a command on one part's capability is sent to.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Switch(Uuid),
    Level(Uuid),
    ColorTemperature {
        component: Uuid,
        /// The device's range in mireds, when its interview read it.
        mireds: Option<(u32, u32)>,
    },
    Color {
        xy: Option<Uuid>,
        hs: Option<Uuid>,
    },
    Identify,
    /// A Window Covering cluster: zeesm's `cover.*` actions, position and tilt in % open.
    Cover {
        component: Uuid,
        tilt: bool,
    },
    VendorCover(VendorCover),
    Thermostat(Thermostat),
    Lock(Uuid),
    /// Fan Control: its modes, as the device names them.
    Fan {
        component: Uuid,
        modes: Vec<String>,
    },
    Siren(Siren),
}

/// A press as HomeSM's `button` capability names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    Pressed,
    Multi(u8),
    Long,
    Released,
    /// A Level Control stop: the release of whichever of `up` and `down` was held.
    Stop,
}

/// The button parts one zeesm button component feeds, by action name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Buttons {
    pub actions: BTreeMap<String, (String, Press)>,
}

/// One zeesm resource as a HomeSM device, and how its readings, commands and events travel.
#[derive(Clone, Debug, PartialEq)]
pub struct Mapped {
    pub resource: Uuid,
    pub network: Uuid,
    pub device: Device,
    /// `<component>/<property>` to the values it feeds.
    pub routes: HashMap<String, Vec<Route>>,
    /// (part, capability) to what its commands go to.
    pub controls: HashMap<(String, String), Control>,
    /// Button components by id.
    pub buttons: HashMap<Uuid, Buttons>,
    /// The part that carries the device-wide `signal` and `identify`.
    pub main: String,
}

/// The HomeSM device id of a zeesm IEEE address (`0x` and 16 lower-case hex digits).
pub fn device_id(ieee: &str) -> Option<String> {
    let hex = ieee.strip_prefix("0x")?;
    (hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("0x{}", hex.to_ascii_lowercase()))
}

/// `00:0b:57:ff:fe:8a:1c:22`, as HomeSM writes an IEEE address identifier.
fn ieee_identifier(id: &str) -> String {
    let hex = id.trim_start_matches("0x");
    hex.as_bytes()
        .chunks(2)
        .map(|pair| String::from_utf8_lossy(pair).into_owned())
        .collect::<Vec<_>>()
        .join(":")
}

/// What zeesm's state holds for one property, as the translation needs it.
pub type State<'a> = dyn Fn(&str) -> Option<&'a Value> + 'a;

/// One endpoint's routes, controls and buttons before parts are named.
#[derive(Default)]
struct Endpoint {
    values: Vec<(String, &'static str, &'static str, Conv)>,
    controls: Vec<(&'static str, Control)>,
    features: BTreeMap<&'static str, BTreeSet<&'static str>>,
    limits: BTreeMap<(&'static str, &'static str), Limits>,
    buttons: Vec<(Uuid, Vec<String>)>,
}

impl Endpoint {
    fn value(&mut self, path: String, capability: &'static str, value: &'static str, conv: Conv) {
        let colour = matches!(
            conv,
            Conv::ColorX
                | Conv::ColorY
                | Conv::Hue
                | Conv::Saturation
                | Conv::Heating
                | Conv::Cooling
        );
        // A value the endpoint already has from another cluster (power from both metering and
        // electrical measurement): the first one stays. The colour, and a thermostat's action
        // from its heating and cooling bits, are made of several.
        if !colour
            && self
                .values
                .iter()
                .any(|(_, c, v, _)| *c == capability && *v == value)
        {
            return;
        }
        self.values.push((path, capability, value, conv));
    }
    /// A lamp with both XY and hue/saturation reports its colour as XY.
    fn settle_colour(&mut self) {
        if self.values.iter().any(|(_, _, _, c)| *c == Conv::ColorX) {
            self.values
                .retain(|(_, _, _, c)| !matches!(c, Conv::Hue | Conv::Saturation));
        }
    }
}

/// The unit a zeesm property declares, if any.
fn unit(schema: &Value) -> &str {
    schema["unit"].as_str().unwrap_or("")
}

/// Values of a manufacturer capability (`zeesm.vendor.*`, `zeesm.tuya.*`) that have a
/// catalogue counterpart, by property name and unit.
fn vendor_value(name: &str, schema: &Value) -> Option<(&'static str, &'static str, Conv)> {
    let boolean = schema["type"] == "boolean";
    let u = unit(schema);
    Some(match name {
        "contact" if boolean => ("contact", "open", Conv::Not),
        "water_leak" if boolean => ("water_leak", "leak", Conv::Same),
        "occupancy" | "presence" if boolean => ("occupancy", "occupied", Conv::Same),
        "temperature" if u == "°C" => ("temperature_measurement", "temperature", Conv::Same),
        "humidity" if u == "%" => ("humidity_measurement", "humidity", Conv::Same),
        "illuminance" | "illuminance_lux" if u == "lx" => {
            ("illuminance_measurement", "illuminance", Conv::Same)
        }
        "battery" if u == "%" => ("battery", "level", Conv::Same),
        "battery_low" if boolean => ("battery", "low", Conv::Same),
        "voltage" | "battery_voltage" if u == "mV" => ("battery", "voltage", Conv::Milli),
        "battery_voltage" if u == "V" => ("battery", "voltage", Conv::Same),
        "voltage" if u == "V" => ("power_measurement", "voltage", Conv::Same),
        "power" if u == "W" => ("power_measurement", "power", Conv::Same),
        "current" if u == "A" => ("power_measurement", "current", Conv::Same),
        "current" if u == "mA" => ("power_measurement", "current", Conv::Milli),
        "energy" if u == "kWh" => ("energy_meter", "imported", Conv::Kilo),
        "energy" if u == "Wh" => ("energy_meter", "imported", Conv::Same),
        "local_temperature" if u == "°C" => ("temperature_measurement", "temperature", Conv::Same),
        "current_heating_setpoint" | "occupied_heating_setpoint" if u == "°C" => {
            ("thermostat", "setpoint", Conv::Same)
        }
        "system_mode" if enumeration(schema) => ("thermostat", "mode", Conv::Mode),
        "running_state" if enumeration(schema) => ("thermostat", "action", Conv::Running),
        "position" if u == "%" => ("window_covering", "position", Conv::Same),
        "motor_state" | "moving" if enumeration(schema) => {
            ("window_covering", "moving", Conv::Moving)
        }
        "co2" if u == "ppm" => ("co2_measurement", "co2", Conv::Same),
        "pm25" if u == "µg/m³" => ("pm25_measurement", "pm25", Conv::Same),
        "pm10" if u == "µg/m³" => ("pm10_measurement", "pm10", Conv::Same),
        "voc" if u == "ppb" => ("tvoc_measurement", "tvoc", Conv::Milli),
        "voc" if u == "ppm" => ("tvoc_measurement", "tvoc", Conv::Same),
        "pressure" if u == "hPa" => ("pressure_measurement", "pressure", Conv::Same),
        "smoke" if boolean => ("smoke", "detected", Conv::Same),
        "carbon_monoxide" if boolean => ("carbon_monoxide", "detected", Conv::Same),
        "valve_state" | "valve" if enumeration(schema) => ("valve", "state", Conv::Valve),
        _ => return None,
    })
}

/// The commands a maker's capability takes through its settings (`tuya.set`, `vendor.set`):
/// a thermostat's setpoint and mode, a covering's position and motor, a siren's alarm.
fn vendor_controls(ep: &mut Endpoint, component: Uuid, cap: &Value) {
    let (action, settable) = match ["tuya.set", "vendor.set"].into_iter().find_map(|a| {
        Some((
            a,
            cap["commands"].get(a)?["arguments"]["properties"].as_object()?,
        ))
    }) {
        Some(found) => found,
        None => return,
    };
    let write = |argument: &str| Write {
        component,
        action: action.to_owned(),
        argument: argument.to_owned(),
    };
    let names = |schema: &Value| -> Vec<String> {
        schema["enum"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    };
    let props = &cap["properties"];
    // A thermostat or radiator valve.
    let setpoint = ["current_heating_setpoint", "occupied_heating_setpoint"]
        .into_iter()
        .find(|p| settable.contains_key(*p) && unit(&props[*p]) == "°C");
    let mode = settable
        .get("system_mode")
        .filter(|s| enumeration(s))
        .map(|s| (write("system_mode"), thermostat_modes(&names(s))))
        .filter(|(_, modes)| !modes.is_empty());
    if setpoint.is_some() || mode.is_some() {
        let range = setpoint.map_or((5.0, 35.0), |p| {
            (
                settable[p]["minimum"].as_f64().unwrap_or(5.0),
                settable[p]["maximum"].as_f64().unwrap_or(35.0),
            )
        });
        if setpoint.is_some() {
            ep.limits
                .insert(("thermostat", "setpoint"), Limits::range(range.0, range.1));
        }
        if let Some((_, modes)) = &mode {
            ep.limits.insert(
                ("thermostat", "mode"),
                Limits::new().options(
                    modes
                        .iter()
                        .map(|(m, _)| (*m).to_owned())
                        .collect::<Vec<_>>(),
                ),
            );
        }
        ep.controls.push((
            "thermostat",
            Control::Thermostat(Thermostat {
                setpoint: setpoint.map(write),
                range,
                mode,
            }),
        ));
    }
    // A covering: its position in % open, and its motor's words.
    let position = settable
        .get("position")
        .filter(|_| unit(&props["position"]) == "%")
        .map(|_| write("position"));
    let motor = settable
        .get("state")
        .filter(|s| enumeration(s))
        .and_then(|s| {
            let words = names(s);
            let find = |w: &str| words.iter().find(|x| x.eq_ignore_ascii_case(w)).cloned();
            Some((
                write("state"),
                [find("open")?, find("close")?, find("stop")?],
            ))
        });
    if position.is_some() || motor.is_some() {
        if position.is_some() {
            ep.features
                .entry("window_covering")
                .or_default()
                .insert("position");
        }
        ep.controls.push((
            "window_covering",
            Control::VendorCover(VendorCover { position, motor }),
        ));
    }
    // A siren whose alarm is a setting.
    if let Some(alarm) = settable.get("alarm") {
        let words = names(alarm);
        let (on, off) = if alarm["type"] == "boolean" {
            (Value::Bool(true), Value::Bool(false))
        } else if words.iter().any(|w| w == "ON") && words.iter().any(|w| w == "OFF") {
            (Value::from("ON"), Value::from("OFF"))
        } else {
            return;
        };
        ep.value(
            format!("{component}/alarm"),
            "siren",
            "active",
            Conv::OnText,
        );
        ep.controls.push((
            "siren",
            Control::Siren(Siren::Setting {
                write: write("alarm"),
                on,
                off,
            }),
        ));
    }
}

/// Whether a property is text from a list.
fn enumeration(schema: &Value) -> bool {
    schema["type"] == "string" && schema["enum"].is_array()
}

/// The catalogue's thermostat modes a device's mode names cover, with the device's word.
fn thermostat_modes(names: &[String]) -> Vec<(&'static str, String)> {
    let mut modes = Vec::new();
    for name in names {
        let lower = name.to_ascii_lowercase();
        if let Data::Text(mode) = convert(Conv::Mode, &Value::String(lower), &|_| None)
            && let Some(m) = ["off", "heat", "cool", "auto", "fan_only", "dry"]
                .iter()
                .find(|m| **m == mode)
            && !modes.iter().any(|(k, _): &(&str, String)| k == m)
        {
            modes.push((*m, name.clone()));
        }
    }
    modes
}

/// The HomeSM button and press a zeesm action names, or `None` when the catalogue has no
/// counterpart (a cube's rotation, a remote's colour commands). `None` as the button means the
/// component's own part.
pub fn press(action: &str) -> Option<(Option<String>, Press)> {
    let button = |name: &str| Some(name.to_owned());
    // Commands a remote sends to lamps.
    match action {
        "on" => return Some((button("on"), Press::Pressed)),
        "off" => return Some((button("off"), Press::Pressed)),
        "toggle" => return Some((None, Press::Pressed)),
        "brightness_step_up" => return Some((button("up"), Press::Pressed)),
        "brightness_step_down" => return Some((button("down"), Press::Pressed)),
        "brightness_move_up" => return Some((button("up"), Press::Long)),
        "brightness_move_down" => return Some((button("down"), Press::Long)),
        "brightness_stop" => return Some((None, Press::Stop)),
        "brightness_move_to_level" => return None,
        _ => {}
    }
    if crate::device_events::COLOR_ACTIONS.contains(&action) {
        return None;
    }
    let tokens: Vec<&str> = action.split('_').filter(|t| !t.is_empty()).collect();
    let mut press = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let t = tokens[i];
        let next = tokens.get(i + 1).copied();
        let word = match (t, next) {
            // A press and its release reported apart: the release completes a short press.
            ("press", Some("release")) => {
                i += 1;
                Some(Press::Pressed)
            }
            ("hold", Some("release")) | ("long", Some("release")) => {
                i += 1;
                Some(Press::Released)
            }
            ("long", Some("press")) => {
                i += 1;
                Some(Press::Long)
            }
            ("single" | "click" | "press" | "short", _) => Some(Press::Pressed),
            ("double", _) => Some(Press::Multi(2)),
            ("triple", _) => Some(Press::Multi(3)),
            ("quadruple", _) => Some(Press::Multi(4)),
            ("hold" | "long", _) => Some(Press::Long),
            ("release", _) => Some(Press::Released),
            _ => None,
        };
        match word {
            Some(w) if press.is_none() => press = Some(w),
            Some(_) => return None,
            None => rest.push(t),
        }
        i += 1;
    }
    let press = press?;
    let name = rest.join("_");
    if name.is_empty() {
        return Some((None, press));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return None;
    }
    let name = if name.bytes().all(|b| b.is_ascii_digit()) {
        format!("button_{name}")
    } else {
        name
    };
    // Words the catalogue has no button for (a cube's sides, a shake).
    if name.len() > 32
        || ["shake", "flip", "rotate", "tap", "slide", "throw", "drop"]
            .iter()
            .any(|w| name.starts_with(w))
    {
        return None;
    }
    Some((Some(name), press))
}

/// The kind a Zigbee endpoint's device type declares, from the Home Automation (0x0104) and
/// ZLL (0xC05E) profiles' device identifiers. IAS zones declare themselves by zone type.
fn declared_kind(
    profile: Option<u64>,
    device: u64,
    zone_type: Option<&str>,
) -> Option<&'static str> {
    match profile.unwrap_or(0x0104) {
        0xC05E => match device {
            0x0000 | 0x0100 | 0x0200 | 0x0210 | 0x0220 => Some("light"),
            0x0010 | 0x0110 => Some("plug"),
            0x0800 | 0x0810 | 0x0820 | 0x0830 => Some("remote"),
            _ => None,
        },
        0x0104 => match device {
            0x0100 | 0x0101 | 0x0102 | 0x010C | 0x010D => Some("light"),
            0x0009 | 0x0051 | 0x010A | 0x010B => Some("plug"),
            0x0103 | 0x0104 => Some("switch"),
            0x0006 | 0x0800 | 0x0810 | 0x0820 | 0x0830 => Some("remote"),
            0x0106 => Some("light_sensor"),
            0x0107 => Some("motion_sensor"),
            0x000A => Some("lock"),
            0x0202 => Some("blind"),
            0x0301 => Some("thermostat"),
            0x0302 | 0x0305 => Some("climate_sensor"),
            0x0307 => Some("air_conditioner"),
            0x0403 => Some("siren"),
            0x0402 => match zone_type {
                Some("contact") => Some("contact_sensor"),
                Some("water") => Some("leak_sensor"),
                Some("motion") => Some("motion_sensor"),
                Some("fire" | "carbon_monoxide") => Some("smoke_sensor"),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// A declared kind holds only if the part has what such a device has: a device that says it
/// is a light but has no on/off is not believed.
fn consistent(kind: &str, capabilities: &BTreeSet<&str>) -> bool {
    let has = |c: &str| capabilities.contains(c);
    match kind {
        "light" | "plug" => has("onoff"),
        "switch" => has("onoff") || has("button"),
        "remote" => has("button"),
        "motion_sensor" => has("occupancy"),
        "contact_sensor" => has("contact"),
        "leak_sensor" => has("water_leak"),
        "climate_sensor" => {
            has("temperature_measurement")
                || has("humidity_measurement")
                || has("pressure_measurement")
        }
        "thermostat" => has("thermostat") || has("temperature_measurement"),
        "air_conditioner" => has("thermostat"),
        "blind" => has("window_covering"),
        "lock" => has("lock"),
        "siren" => has("siren"),
        "smoke_sensor" => has("smoke") || has("carbon_monoxide"),
        "light_sensor" => has("illuminance_measurement"),
        _ => false,
    }
}

/// Makers whose devices are known to report device types that do not say what they are.
fn kind_untrusted(manufacturer: &str) -> bool {
    manufacturer.starts_with("_T") || manufacturer.is_empty()
}

/// A device's catalogue entry, when zeesm knows its Zigbee identity: the maker, the product
/// code (Zigbee2MQTT's `model`, such as `E22x4`) and the product's name for people (its
/// `description`, such as "TRETAKT smart plug").
struct Product {
    maker: String,
    code: String,
    name: String,
}

fn product(manufacturer: &str, model: &str) -> Option<Product> {
    let device = crate::vendor::matching(manufacturer, model)?.device?;
    Some(Product {
        maker: device.vendor.to_string(),
        code: device.model.to_string(),
        name: device.description.to_string(),
    })
}

/// What a device is called for people: the product's name from the catalogue, else the model
/// identifier the device reports, else the catalogue's product code; and the product's name
/// alone as the name HomeSM may give it.
fn naming(product: Option<&Product>, model_id: &str) -> (Option<String>, Option<String>) {
    let given = |s: &str| {
        let s = s.trim_end_matches('\0').trim();
        (!s.is_empty() && s != crate::radio::UNIDENTIFIED_MODEL).then(|| truncate(s, 100))
    };
    let name = product.and_then(|p| given(&p.name));
    let model = name
        .clone()
        .or_else(|| given(model_id))
        .or_else(|| product.and_then(|p| given(&p.code)));
    (model, name)
}

/// One of zeesm's instants of a device as HomeSM's, ms since 1970: when it last joined its
/// network (`joined_at`) or left it (`left_at`, which zeesm clears when it is back).
fn instant(resource: &Value, field: &str) -> Option<i64> {
    resource[field]
        .as_str()
        .and_then(homesm_base::time::parse_rfc3339)
}

/// Translates one zeesm resource. `endpoints` are its interviewed endpoints (device types and
/// clusters); `state` reads zeesm's current observation of a `<component>/<property>` path.
pub fn map(
    resource: &Value,
    endpoints: &[Value],
    firmware: Option<&str>,
    state: &State<'_>,
    availability: Availability,
) -> Option<Mapped> {
    let resource_id: Uuid = resource["id"].as_str()?.parse().ok()?;
    let network: Uuid = resource["network_id"].as_str()?.parse().ok()?;
    let ieee = resource["external_ids"]["ieee"].as_str()?;
    let id = device_id(ieee)?;
    let manufacturer = resource["manufacturer"].as_str().unwrap_or_default();
    let model_id = resource["model"].as_str().unwrap_or_default();
    let mut eps: BTreeMap<u8, Endpoint> = BTreeMap::new();
    let components = resource["components"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for component in &components {
        let Some(cid) = component["id"]
            .as_str()
            .and_then(|c| c.parse::<Uuid>().ok())
        else {
            continue;
        };
        let endpoint = component["endpoint"]
            .as_u64()
            .and_then(|e| u8::try_from(e).ok())
            .unwrap_or(1);
        let ep = eps.entry(endpoint).or_default();
        let path = |property: &str| format!("{cid}/{property}");
        for cap in component["capabilities"].as_array().into_iter().flatten() {
            let cap_id = cap["id"].as_str().unwrap_or_default();
            let props = &cap["properties"];
            let has = |p: &str| props.get(p).is_some();
            match cap_id {
                "zeesm.switch" if has("on") => {
                    ep.value(path("on"), "onoff", "on", Conv::Same);
                    ep.controls.push(("onoff", Control::Switch(cid)));
                }
                "zeesm.level" if has("level") => {
                    ep.value(path("level"), "level", "level", Conv::Level);
                    ep.controls.push(("level", Control::Level(cid)));
                    ep.features.entry("level").or_default().insert("transition");
                }
                "zeesm.color_temperature" if has("color_temperature_mired") => {
                    ep.value(
                        path("color_temperature_mired"),
                        "color_temperature",
                        "kelvin",
                        Conv::Mired,
                    );
                    let command = &cap["commands"]["color.temperature.set"];
                    let mireds = (command["available"] != false)
                        .then(|| {
                            let a = &command["arguments"]["mired"];
                            let low = a["minimum"].as_u64()?;
                            let high = a["maximum"].as_u64()?;
                            (low >= 1 && low <= high).then_some((low as u32, high as u32))
                        })
                        .flatten();
                    if let Some((low, high)) = mireds {
                        let min = (1_000_000.0 / f64::from(high)).round().max(1000.0);
                        let max = (1_000_000.0 / f64::from(low)).round().min(10_000.0);
                        if min < max {
                            ep.limits
                                .insert(("color_temperature", "kelvin"), Limits::range(min, max));
                        }
                    }
                    ep.controls.push((
                        "color_temperature",
                        Control::ColorTemperature {
                            component: cid,
                            mireds,
                        },
                    ));
                }
                "zeesm.color_xy" if has("color_x") && has("color_y") => {
                    ep.value(path("color_x"), "color", "color", Conv::ColorX);
                    ep.value(path("color_y"), "color", "color", Conv::ColorY);
                    merge_color(&mut ep.controls, Some(cid), None);
                }
                "zeesm.color_hs" if has("hue") && has("saturation") => {
                    ep.value(path("hue"), "color", "color", Conv::Hue);
                    ep.value(path("saturation"), "color", "color", Conv::Saturation);
                    merge_color(&mut ep.controls, None, Some(cid));
                }
                "zeesm.temperature" if has("temperature") => ep.value(
                    path("temperature"),
                    "temperature_measurement",
                    "temperature",
                    Conv::Same,
                ),
                "zeesm.humidity" if has("humidity") => ep.value(
                    path("humidity"),
                    "humidity_measurement",
                    "humidity",
                    Conv::Same,
                ),
                "zeesm.illuminance" if has("illuminance") => ep.value(
                    path("illuminance"),
                    "illuminance_measurement",
                    "illuminance",
                    Conv::Same,
                ),
                "zeesm.occupancy" if has("occupancy") => {
                    ep.value(path("occupancy"), "occupancy", "occupied", Conv::Same)
                }
                "zeesm.battery" if has("battery") => {
                    ep.value(path("battery"), "battery", "level", Conv::Same)
                }
                "zeesm.power" if has("power") => {
                    ep.value(path("power"), "power_measurement", "power", Conv::Same)
                }
                "zeesm.electrical" => {
                    for (p, v) in [
                        ("active_power", "power"),
                        ("rms_voltage", "voltage"),
                        ("rms_current", "current"),
                    ] {
                        if has(p) {
                            ep.value(path(p), "power_measurement", v, Conv::Same);
                        }
                    }
                }
                "zeesm.metering" => {
                    if has("summation_delivered") && unit(&props["summation_delivered"]) == "kWh" {
                        ep.value(
                            path("summation_delivered"),
                            "energy_meter",
                            "imported",
                            Conv::Kilo,
                        );
                    }
                    if has("instantaneous_demand") && unit(&props["instantaneous_demand"]) == "W" {
                        ep.value(
                            path("instantaneous_demand"),
                            "power_measurement",
                            "power",
                            Conv::Same,
                        );
                    }
                }
                "zeesm.ias_zone" => {
                    let zone = state(&path("zone_type")).and_then(|o| o["value"].as_str());
                    match zone {
                        Some("contact") => ep.value(path("alarm"), "contact", "open", Conv::Same),
                        Some("water") => ep.value(path("alarm"), "water_leak", "leak", Conv::Same),
                        Some("motion") => {
                            ep.value(path("alarm"), "occupancy", "occupied", Conv::Same)
                        }
                        Some("fire") => ep.value(path("alarm"), "smoke", "detected", Conv::Same),
                        Some("carbon_monoxide") => {
                            ep.value(path("alarm"), "carbon_monoxide", "detected", Conv::Same)
                        }
                        _ => {}
                    }
                    if has("battery_low") {
                        ep.value(path("battery_low"), "battery", "low", Conv::Same);
                    }
                }
                "zeesm.button" => {
                    let actions: Vec<String> =
                        cap["events"]["action"]["properties"]["action"]["enum"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|a| a.as_str().map(str::to_owned))
                            .collect();
                    ep.buttons.push((cid, actions));
                }
                "zeesm.cover" => {
                    if has("position") {
                        ep.value(path("position"), "window_covering", "position", Conv::Same);
                        ep.features
                            .entry("window_covering")
                            .or_default()
                            .insert("position");
                    }
                    let tilt = has("tilt") && cap["commands"].get("cover.tilt.set").is_some();
                    if has("tilt") {
                        ep.value(path("tilt"), "window_covering", "tilt", Conv::Same);
                        ep.features
                            .entry("window_covering")
                            .or_default()
                            .insert("tilt");
                    }
                    if has("motor_state") {
                        ep.value(
                            path("motor_state"),
                            "window_covering",
                            "moving",
                            Conv::Moving,
                        );
                    }
                    if cap["commands"].get("cover.open").is_some() {
                        ep.controls.push((
                            "window_covering",
                            Control::Cover {
                                component: cid,
                                tilt,
                            },
                        ));
                    }
                }
                "zeesm.thermostat" => {
                    if has("local_temperature") {
                        ep.value(
                            path("local_temperature"),
                            "temperature_measurement",
                            "temperature",
                            Conv::Same,
                        );
                    }
                    // One setpoint: the heating one where the device has it.
                    let setpoint = ["heating_setpoint", "cooling_setpoint"]
                        .into_iter()
                        .find(|p| has(p));
                    if let Some(p) = setpoint {
                        ep.value(path(p), "thermostat", "setpoint", Conv::Same);
                    }
                    if has("system_mode") {
                        ep.value(path("system_mode"), "thermostat", "mode", Conv::Mode);
                    }
                    if has("heating") {
                        ep.value(path("heating"), "thermostat", "action", Conv::Heating);
                    }
                    if has("cooling") {
                        ep.value(path("cooling"), "thermostat", "action", Conv::Cooling);
                    }
                    let commands = &cap["commands"];
                    let write = setpoint.and_then(|p| {
                        let action = format!("thermostat.{p}.set");
                        commands.get(&action).map(|c| {
                            let a = &c["arguments"]["properties"][p];
                            let range = (
                                a["minimum"].as_f64().unwrap_or(5.0),
                                a["maximum"].as_f64().unwrap_or(35.0),
                            );
                            (
                                Write {
                                    component: cid,
                                    action,
                                    argument: p.to_owned(),
                                },
                                range,
                            )
                        })
                    });
                    let mode = commands.get("thermostat.mode.set").map(|_| {
                        let names: Vec<String> = props["system_mode"]["enum"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect();
                        (
                            Write {
                                component: cid,
                                action: "thermostat.mode.set".into(),
                                argument: "system_mode".into(),
                            },
                            thermostat_modes(&names),
                        )
                    });
                    if let Some((_, (min, max))) = &write {
                        ep.limits
                            .insert(("thermostat", "setpoint"), Limits::range(*min, *max));
                    }
                    if write.is_some() || mode.is_some() {
                        let range = write.as_ref().map_or((5.0, 35.0), |(_, r)| *r);
                        ep.controls.push((
                            "thermostat",
                            Control::Thermostat(Thermostat {
                                setpoint: write.map(|(w, _)| w),
                                range,
                                mode,
                            }),
                        ));
                    }
                }
                "zeesm.lock" if has("lock_state") => {
                    ep.value(path("lock_state"), "lock", "state", Conv::LockState);
                    if cap["commands"].get("lock.lock").is_some() {
                        ep.controls.push(("lock", Control::Lock(cid)));
                    }
                }
                "zeesm.fan" if has("fan_mode") => {
                    ep.value(path("fan_mode"), "fan", "speed", Conv::FanSpeed);
                    ep.value(path("fan_mode"), "fan", "mode", Conv::Text);
                    let modes: Vec<String> = props["fan_mode"]["enum"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect();
                    ep.limits
                        .insert(("fan", "mode"), Limits::new().options(modes.clone()));
                    if cap["commands"].get("fan.mode.set").is_some() {
                        ep.controls.push((
                            "fan",
                            Control::Fan {
                                component: cid,
                                modes,
                            },
                        ));
                    }
                }
                "zeesm.warning_device" if cap["commands"].get("warning.start").is_some() => {
                    ep.controls
                        .push(("siren", Control::Siren(Siren::Warning(cid))));
                }
                "zeesm.pressure" if unit(&props["pressure"]) == "hPa" => ep.value(
                    path("pressure"),
                    "pressure_measurement",
                    "pressure",
                    Conv::Same,
                ),
                "zeesm.co2" if unit(&props["co2"]) == "ppm" => {
                    ep.value(path("co2"), "co2_measurement", "co2", Conv::Same)
                }
                "zeesm.pm25" if unit(&props["pm25"]) == "µg/m³" => {
                    ep.value(path("pm25"), "pm25_measurement", "pm25", Conv::Same)
                }
                id if id.starts_with("zeesm.vendor.") || id.starts_with("zeesm.tuya.") => {
                    for (name, schema) in props.as_object().into_iter().flatten() {
                        if let Some((c, v, conv)) = vendor_value(name, schema) {
                            ep.value(path(name), c, v, conv);
                        }
                    }
                    vendor_controls(ep, cid, cap);
                }
                _ => {}
            }
        }
    }
    for ep in eps.values_mut() {
        ep.settle_colour();
    }
    // Device types and the Identify cluster, per endpoint.
    let mut device_types: BTreeMap<u8, (Option<u64>, u64)> = BTreeMap::new();
    let mut identify = false;
    for e in endpoints {
        let Some(id) = e["id"].as_u64().and_then(|e| u8::try_from(e).ok()) else {
            continue;
        };
        if let Some(device) = e["device_id"].as_u64() {
            device_types.insert(id, (e["profile_id"].as_u64(), device));
        }
        if e["input_clusters"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c.as_u64() == Some(3)))
        {
            identify = true;
        }
    }
    // Parts: the lowest endpoint with anything mapped is `main`, others `ep<N>`.
    let mapped: Vec<u8> = eps
        .iter()
        .filter(|(_, e)| !e.values.is_empty() || !e.controls.is_empty() || !e.buttons.is_empty())
        .map(|(n, _)| *n)
        .collect();
    let main_endpoint = mapped.first().copied().unwrap_or(1);
    let part_name = |n: u8| {
        if n == main_endpoint {
            "main".to_owned()
        } else {
            format!("ep{n}")
        }
    };
    let mut parts: BTreeMap<String, BTreeMap<&'static str, PartCapability>> = BTreeMap::new();
    let mut part_order: Vec<String> = Vec::new();
    let mut part_endpoint: BTreeMap<String, u8> = BTreeMap::new();
    let mut routes: HashMap<String, Vec<Route>> = HashMap::new();
    let mut controls = HashMap::new();
    let mut buttons = HashMap::new();
    let add_part = |name: &str, order: &mut Vec<String>| {
        if !order.iter().any(|p| p == name) {
            order.push(name.to_owned());
        }
    };
    for (n, ep) in &eps {
        let name = part_name(*n);
        // power_measurement and energy_meter need their required value.
        let has_value =
            |c: &str, v: &str| ep.values.iter().any(|(_, cc, vv, _)| *cc == c && *vv == v);
        for (path, capability, value, conv) in &ep.values {
            if *capability == "power_measurement" && !has_value("power_measurement", "power") {
                continue;
            }
            let entry = parts.entry(name.clone()).or_default();
            let pc = entry
                .entry(capability)
                .or_insert_with(|| PartCapability::new(capability));
            if optional(capability, value) && !pc.values.iter().any(|v| v == value) {
                pc.values.push((*value).to_owned());
            }
            routes.entry(path.clone()).or_default().push(Route {
                part: name.clone(),
                capability,
                value,
                conv: *conv,
            });
            add_part(&name, &mut part_order);
            part_endpoint.insert(name.clone(), *n);
        }
        for (capability, control) in &ep.controls {
            let entry = parts.entry(name.clone()).or_default();
            entry
                .entry(capability)
                .or_insert_with(|| PartCapability::new(capability));
            controls.insert((name.clone(), (*capability).to_owned()), control.clone());
            add_part(&name, &mut part_order);
            part_endpoint.insert(name.clone(), *n);
        }
        for (capability, features) in &ep.features {
            if let Some(pc) = parts.get_mut(&name).and_then(|p| p.get_mut(capability)) {
                pc.features = features.iter().map(|f| (*f).to_owned()).collect();
            }
        }
        for ((capability, value), limits) in &ep.limits {
            if let Some(pc) = parts.get_mut(&name).and_then(|p| p.get_mut(capability)) {
                pc.limits.insert((*value).to_owned(), limits.clone());
            }
        }
        for (component, actions) in &ep.buttons {
            let mut map = Buttons::default();
            let releases: BTreeSet<&str> = actions
                .iter()
                .filter_map(|a| a.strip_suffix("_release"))
                .collect();
            for action in actions {
                // A press reported again when it is released: the release is the short press.
                if releases.contains(action.as_str()) && action.ends_with("_press") {
                    continue;
                }
                let Some((button, kind)) = press(action) else {
                    continue;
                };
                // The buttons of a remote that sends from several endpoints are told apart by
                // their endpoint: `on` of the second is `ep2_on`.
                let part = match button {
                    Some(b) if name != "main" && REMOTE_BUTTONS.contains(&b.as_str()) => {
                        format!("{name}_{b}")
                    }
                    Some(b) => b,
                    None => name.clone(),
                };
                map.actions.insert(action.clone(), (part, kind));
            }
            // A stop releases up or down, whichever was held; without either it is the
            // component's own part.
            let up = if name == "main" {
                "up".to_owned()
            } else {
                format!("{name}_up")
            };
            let has_up = map.actions.values().any(|(p, _)| *p == up);
            for (part, kind) in map.actions.values_mut() {
                if *kind == Press::Stop {
                    *part = if has_up { up.clone() } else { name.clone() };
                }
            }
            let mut features: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
            for (part, kind) in map.actions.values() {
                let f = features.entry(part.clone()).or_default();
                match kind {
                    Press::Multi(_) => {
                        f.insert("multi_press");
                    }
                    Press::Long => {
                        f.insert("long_press");
                    }
                    _ => {}
                }
            }
            for (part, f) in features {
                let entry = parts.entry(part.clone()).or_default();
                let pc = entry
                    .entry("button")
                    .or_insert_with(|| PartCapability::new("button"));
                for feature in f {
                    if !pc.features.iter().any(|x| x == feature) {
                        pc.features.push(feature.to_owned());
                    }
                }
                pc.features.sort();
                add_part(&part, &mut part_order);
                part_endpoint.entry(part).or_insert(*n);
            }
            if !map.actions.is_empty() {
                buttons.insert(*component, map);
            }
        }
    }
    // Device-wide: identify and the signal of the last frame, on the main part.
    let main = "main".to_owned();
    {
        let entry = parts.entry(main.clone()).or_default();
        if identify {
            entry
                .entry("identify")
                .or_insert_with(|| PartCapability::new("identify"));
            controls.insert((main.clone(), "identify".into()), Control::Identify);
        }
        entry
            .entry("signal")
            .or_insert_with(|| PartCapability::new("signal").with_values(&["strength", "quality"]));
        part_endpoint.entry(main.clone()).or_insert(main_endpoint);
        if !part_order.contains(&main) {
            part_order.push(main.clone());
        }
    }
    // The main part first, then the other endpoints in order, then buttons.
    part_order.sort_by_key(|p| part_rank(p));
    // Kinds: what each part's endpoint says it is, believed only when consistent.
    let trusted = !kind_untrusted(manufacturer);
    let mut kinds: BTreeMap<String, &'static str> = BTreeMap::new();
    for (part, caps) in &parts {
        let Some(endpoint) = part_endpoint.get(part) else {
            continue;
        };
        let Some((profile, device)) = device_types.get(endpoint) else {
            continue;
        };
        // An IAS zone's type is a reading of the zone component on that endpoint.
        let zone = components
            .iter()
            .filter(|c| c["endpoint"].as_u64() == Some(u64::from(*endpoint)))
            .filter(|c| {
                c["capabilities"]
                    .as_array()
                    .is_some_and(|caps| caps.iter().any(|x| x["id"] == "zeesm.ias_zone"))
            })
            .find_map(|c| state(&format!("{}/zone_type", c["id"].as_str()?))?["value"].as_str());
        let names: BTreeSet<&str> = caps.keys().copied().collect();
        if trusted
            && let Some(kind) = declared_kind(*profile, *device, zone)
            && consistent(kind, &names)
        {
            kinds.insert(part.clone(), kind);
        }
    }
    let device_kind = kinds.get(&main).copied().or_else(|| {
        let distinct: BTreeSet<&str> = kinds.values().copied().collect();
        (distinct.len() == 1)
            .then(|| distinct.into_iter().next())
            .flatten()
    });
    let parts: Vec<Part> = part_order
        .iter()
        .filter_map(|name| {
            let caps = parts.remove(name)?;
            let kind = kinds.get(name).copied().filter(|k| Some(*k) != device_kind);
            let mut capabilities: Vec<PartCapability> = caps.into_values().collect();
            capabilities.sort_by_key(|c| order(&c.capability));
            (!capabilities.is_empty()).then(|| Part::new(name.clone(), capabilities).kind(kind))
        })
        .collect();
    // The catalogue's product code has no field of its own in HomeSM's device: it is left out.
    let product = product(manufacturer, model_id);
    let maker = product
        .as_ref()
        .map_or(manufacturer, |p| p.maker.as_str())
        .to_owned();
    let (model, name) = naming(product.as_ref(), model_id);
    let text = |s: String| {
        (!s.is_empty() && s != crate::radio::UNIDENTIFIED_MODEL).then(|| truncate(&s, 100))
    };
    let device = Device::new(
        id.clone(),
        vec![Identifier::new("zigbee_ieee", ieee_identifier(&id))],
        availability,
        parts,
    )
    .maker(text(maker))
    .model(model)
    .model_id(text(model_id.to_owned()))
    .suggested_name(name)
    .versions(versions(firmware))
    .kind(device_kind)
    .network(network.to_string())
    .joined_at(instant(resource, "joined_at"))
    .left_at(instant(resource, "left_at"));
    Some(Mapped {
        resource: resource_id,
        network,
        device,
        routes,
        controls,
        buttons,
        main,
    })
}

/// Software version from the interview, when it read one.
pub fn versions(firmware: Option<&str>) -> Option<Versions> {
    firmware
        .filter(|f| !f.is_empty())
        .map(|f| Versions::new().software(truncate(f, 100)))
}

fn truncate(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// Where a part comes in the device's list: `main`, the other endpoints by number, then
/// buttons, the usual remote buttons first.
fn part_rank(part: &str) -> (u8, u32, String) {
    if part == "main" {
        return (0, 0, String::new());
    }
    if let Some(n) = part.strip_prefix("ep").and_then(|n| n.parse::<u32>().ok()) {
        return (1, n, String::new());
    }
    let usual = ["on", "off", "up", "down", "left", "right", "both"];
    match usual.iter().position(|u| *u == part) {
        Some(i) => (2, i as u32, String::new()),
        None => (3, 0, part.to_owned()),
    }
}

/// Whether the catalogue lists the value as optional, so a part names it under `values`.
fn optional(capability: &str, value: &str) -> bool {
    matches!(
        (capability, value),
        ("battery", _)
            | ("power_measurement", "voltage" | "current")
            | ("signal", _)
            | ("window_covering", _)
            | ("thermostat", "action")
            | ("fan", "mode")
            | ("valve", "level")
    )
}

/// Capabilities in a stable order: controls first, diagnostics last.
fn order(capability: &str) -> usize {
    [
        "onoff",
        "level",
        "color_temperature",
        "color",
        "window_covering",
        "thermostat",
        "lock",
        "fan",
        "valve",
        "siren",
        "button",
        "contact",
        "water_leak",
        "smoke",
        "carbon_monoxide",
        "occupancy",
        "temperature_measurement",
        "humidity_measurement",
        "pressure_measurement",
        "illuminance_measurement",
        "co2_measurement",
        "pm25_measurement",
        "pm10_measurement",
        "tvoc_measurement",
        "power_measurement",
        "energy_meter",
        "battery",
        "identify",
        "signal",
    ]
    .iter()
    .position(|c| *c == capability)
    .unwrap_or(usize::MAX)
}

fn merge_color(controls: &mut Vec<(&'static str, Control)>, xy: Option<Uuid>, hs: Option<Uuid>) {
    for (c, control) in controls.iter_mut() {
        if *c == "color"
            && let Control::Color { xy: x, hs: h } = control
        {
            *x = x.or(xy);
            *h = h.or(hs);
            return;
        }
    }
    controls.push(("color", Control::Color { xy, hs }));
}

/// The catalogue value of one zeesm observation value. Colour coordinates need their sibling
/// property, read through `sibling`.
pub fn convert(conv: Conv, value: &Value, sibling: &dyn Fn(&str) -> Option<f64>) -> Data {
    let number = |n: Option<f64>| match n {
        Some(n) if n.is_finite() => Data::Number(n),
        _ => Data::Null,
    };
    match conv {
        Conv::Same => match value {
            Value::Bool(b) => Data::Bool(*b),
            Value::Number(n) => number(n.as_f64()),
            Value::String(s) => Data::Text(s.clone()),
            _ => Data::Null,
        },
        Conv::Not => value.as_bool().map_or(Data::Null, |b| Data::Bool(!b)),
        Conv::Text => value
            .as_str()
            .map_or(Data::Null, |s| Data::Text(s.to_owned())),
        Conv::OnText => match value {
            Value::Bool(b) => Data::Bool(*b),
            Value::String(s) if s.eq_ignore_ascii_case("on") => Data::Bool(true),
            Value::String(s) if s.eq_ignore_ascii_case("off") => Data::Bool(false),
            _ => Data::Null,
        },
        Conv::Moving | Conv::Mode | Conv::Running | Conv::LockState | Conv::Valve => {
            let Some(text) = value.as_str().map(str::to_ascii_lowercase) else {
                return Data::Null;
            };
            let word = match (conv, text.as_str()) {
                (Conv::Moving, "opening" | "up") => "opening",
                (Conv::Moving, "closing" | "down") => "closing",
                (Conv::Moving, "stopped" | "stop" | "blocked") => "stopped",
                (Conv::Mode, "off") => "off",
                (Conv::Mode, "heat" | "emergency_heating") => "heat",
                (Conv::Mode, "cool" | "precooling") => "cool",
                (Conv::Mode, "auto") => "auto",
                (Conv::Mode, "fan_only") => "fan_only",
                (Conv::Mode, "dry") => "dry",
                (Conv::Running, "heat" | "heating") => "heating",
                (Conv::Running, "cool" | "cooling") => "cooling",
                (Conv::Running, "fan_only" | "fan") => "fan",
                (Conv::Running, t) if t.starts_with("idle") => "idle",
                (Conv::LockState, "locked") => "locked",
                (Conv::LockState, "unlocked") => "unlocked",
                (Conv::LockState, "not_fully_locked") => "jammed",
                (Conv::Valve, "open") => "open",
                (Conv::Valve, "close" | "closed") => "closed",
                _ => return Data::Null,
            };
            Data::Text(word.to_owned())
        }
        Conv::Heating | Conv::Cooling => {
            let own = value.as_bool();
            let other = sibling(if conv == Conv::Heating {
                "cooling"
            } else {
                "heating"
            })
            .map(|v| v != 0.0);
            let (heating, cooling) = if conv == Conv::Heating {
                (own, other)
            } else {
                (other, own)
            };
            match (heating, cooling) {
                (Some(true), _) => Data::Text("heating".into()),
                (_, Some(true)) => Data::Text("cooling".into()),
                (Some(false), _) | (_, Some(false)) => Data::Text("idle".into()),
                _ => Data::Null,
            }
        }
        Conv::FanSpeed => match value.as_str() {
            Some("off") => Data::Number(0.0),
            Some("low") => Data::Number(33.0),
            Some("medium") => Data::Number(67.0),
            Some("high" | "on") => Data::Number(100.0),
            _ => Data::Null,
        },
        Conv::Level => number(value.as_f64().map(level_percent)),
        Conv::Mired => number(
            value
                .as_f64()
                .filter(|m| *m >= 1.0)
                .map(|m| (1_000_000.0 / m).round()),
        ),
        Conv::Kilo => number(value.as_f64().map(|v| (v * 1000.0).round())),
        Conv::Milli => number(
            value
                .as_f64()
                .map(|v| (v / 1000.0 * 1000.0).round() / 1000.0),
        ),
        Conv::ColorX | Conv::ColorY => {
            let (x, y) = if conv == Conv::ColorX {
                (value.as_f64(), sibling("color_y"))
            } else {
                (sibling("color_x"), value.as_f64())
            };
            match (x, y) {
                (Some(x), Some(y)) => Data::Color(Color {
                    xy: Some([round4(x), round4(y)]),
                    hs: None,
                    rgb: None,
                }),
                _ => Data::Null,
            }
        }
        Conv::Hue | Conv::Saturation => {
            let (h, s) = if conv == Conv::Hue {
                (value.as_f64(), sibling("saturation"))
            } else {
                (sibling("hue"), value.as_f64())
            };
            match (h, s) {
                (Some(h), Some(s)) => Data::Color(Color {
                    xy: None,
                    hs: Some([round4(h).clamp(0.0, 360.0), round4(s).clamp(0.0, 100.0)]),
                    rgb: None,
                }),
                _ => Data::Null,
            }
        }
    }
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// Zigbee level (0-254) as percent: 1 is the lowest level, 0 %; 254 is 100 %.
pub fn level_percent(level: f64) -> f64 {
    ((level.clamp(1.0, 254.0) - 1.0) / 253.0 * 100.0).round()
}

/// Percent as Zigbee level 1-254.
pub fn percent_level(percent: f64) -> u64 {
    (1.0 + percent.clamp(0.0, 100.0) * 253.0 / 100.0).round() as u64
}

/// sRGB (0-255 per channel) to CIE 1931 xy, as zeesm converts it ([`crate::color::rgb_xy`]);
/// black, which has no chromaticity, as D65 white.
pub fn rgb_to_xy(r: u8, g: u8, b: u8) -> (f64, f64) {
    crate::color::rgb_xy(r, g, b).unwrap_or((0.3127, 0.3290))
}

/// How far a device's network is from reaching it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The network runs: zeesm's own availability holds.
    Running,
    /// The network starts: what zeesm said before is not known yet.
    Starting,
    /// The network is stopped or failed: none of its devices is reached.
    Down,
}

/// The zeesm availability of a resource as the protocol's: a device that left is offline; while
/// its network starts, one not heard yet is unknown, not offline (HomeSM would tell people it
/// stopped answering, then that it answers again); one not heard since its network started is
/// unknown; one its network cannot reach is offline.
pub fn availability(resource: &Value, network: Reach) -> Availability {
    if resource["left_at"].is_string() {
        return Availability::Offline;
    }
    match (resource["availability"].as_str(), network) {
        (_, Reach::Down) => Availability::Offline,
        (Some("online"), _) => Availability::Online,
        (_, Reach::Starting) => Availability::Unknown,
        (Some("offline"), Reach::Running) => Availability::Offline,
        _ => Availability::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// While its network starts a device is unknown, not offline; a stopped or failed network's
    /// devices are offline; a running one's say what zeesm says, unknown until heard.
    #[test]
    fn availability_follows_the_network() {
        let said = |a: &str| json!({"availability": a});
        let none = json!({});
        assert_eq!(
            availability(&said("offline"), Reach::Starting),
            Availability::Unknown
        );
        assert_eq!(availability(&none, Reach::Starting), Availability::Unknown);
        assert_eq!(
            availability(&said("online"), Reach::Starting),
            Availability::Online
        );
        assert_eq!(availability(&none, Reach::Down), Availability::Offline);
        assert_eq!(
            availability(&said("online"), Reach::Down),
            Availability::Offline,
            "none is reached"
        );
        assert_eq!(
            availability(&said("offline"), Reach::Running),
            Availability::Offline
        );
        assert_eq!(availability(&none, Reach::Running), Availability::Unknown);
    }

    fn component(id: &str, endpoint: u8, caps: Value) -> Value {
        json!({"id":id,"key":format!("ep{endpoint}.x"),"endpoint":endpoint,"capabilities":caps})
    }
    fn resource(manufacturer: &str, model: &str, components: Vec<Value>) -> Value {
        json!({"id":"6f4f4d43-0a4c-4d37-9d61-2f2d3e5c8a01","network_id":"ed977a34-3374-4351-a328-53d363f0a376",
            "external_ids":{"ieee":"0x000B57FFFE8A1C22"},"manufacturer":manufacturer,"model":model,
            "availability":"online","components":components})
    }
    const SW: &str = "11111111-1111-5111-8111-111111111111";
    const LV: &str = "22222222-2222-5222-8222-222222222222";
    const CT: &str = "33333333-3333-5333-8333-333333333333";
    const XY: &str = "44444444-4444-5444-8444-444444444444";
    const ZN: &str = "55555555-5555-5555-8555-555555555555";
    const BT: &str = "66666666-6666-5666-8666-666666666666";

    fn none(_: &str) -> Option<&'static Value> {
        None
    }

    #[test]
    fn a_white_spectrum_lamp_is_one_light_part_with_kelvin_limits() {
        let r = resource(
            "IKEA of Sweden",
            "TRADFRI bulb E27 WS opal 980lm",
            vec![
                component(SW, 1, json!([crate::model::capability("zeesm.switch@1")])),
                component(LV, 1, json!([crate::model::capability("zeesm.level@1")])),
                component(
                    CT,
                    1,
                    json!([{"id":"zeesm.color_temperature","properties":{"color_temperature_mired":{"type":"integer","unit":"mired"}},
                    "commands":{"color.temperature.set":{"arguments":{"mired":{"minimum":250,"maximum":454}}}}}]),
                ),
            ],
        );
        let endpoints = [
            json!({"id":1,"profile_id":260,"device_id":0x010C,"input_clusters":[0,3,4,5,6,8,768]}),
        ];
        let m = map(&r, &endpoints, None, &none, Availability::Online).unwrap();
        assert_eq!(m.device.device, "0x000b57fffe8a1c22");
        assert_eq!(m.device.identifiers[0].value, "00:0b:57:ff:fe:8a:1c:22");
        assert_eq!(m.device.kind.as_deref(), Some("light"));
        assert_eq!(m.device.parts.len(), 1);
        let main = &m.device.parts[0];
        assert_eq!(main.part, "main");
        let names: Vec<&str> = main
            .capabilities
            .iter()
            .map(|c| c.capability.as_str())
            .collect();
        assert_eq!(
            names,
            ["onoff", "level", "color_temperature", "identify", "signal"]
        );
        let ct = &main.capabilities[2];
        assert_eq!(ct.limits["kelvin"].min, Some(2203.0));
        assert_eq!(ct.limits["kelvin"].max, Some(4000.0));
        assert_eq!(main.capabilities[1].features, ["transition"]);
        assert_eq!(m.routes[&format!("{LV}/level")][0].conv, Conv::Level);
        assert!(matches!(
            m.controls[&("main".into(), "onoff".into())],
            Control::Switch(_)
        ));
    }

    #[test]
    fn a_light_type_without_on_off_declares_no_kind() {
        let r = resource(
            "zeesm emulator",
            "Emulated temperature",
            vec![component(
                SW,
                1,
                json!([crate::model::capability("zeesm.temperature@1")]),
            )],
        );
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x0100,"input_clusters":[0,1026]})];
        let m = map(&r, &endpoints, None, &none, Availability::Online).unwrap();
        assert_eq!(m.device.kind, None);
        assert_eq!(
            m.device.parts[0].capabilities[0].capability,
            "temperature_measurement"
        );
    }

    #[test]
    fn tuya_devices_declare_no_kind_from_their_device_type() {
        let r = resource(
            "_TZ3000_abc",
            "TS011F",
            vec![component(
                SW,
                1,
                json!([crate::model::capability("zeesm.switch@1")]),
            )],
        );
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x0100,"input_clusters":[0,6]})];
        assert_eq!(
            map(&r, &endpoints, None, &none, Availability::Online)
                .unwrap()
                .device
                .kind,
            None
        );
    }

    #[test]
    fn an_ias_contact_zone_reports_open_and_declares_a_door_sensor() {
        let r = resource(
            "Acme",
            "door",
            vec![component(
                ZN,
                1,
                json!([crate::model::capability("zeesm.ias_zone@1")]),
            )],
        );
        let zone = json!({"value":"contact","quality":"known"});
        let state = |p: &str| (p == format!("{ZN}/zone_type")).then_some(&zone);
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x0402,"input_clusters":[0,1,0x500]})];
        let m = map(&r, &endpoints, None, &state, Availability::Online).unwrap();
        assert_eq!(m.device.kind.as_deref(), Some("contact_sensor"));
        let route = &m.routes[&format!("{ZN}/alarm")][0];
        assert_eq!(
            (route.capability, route.value, route.conv),
            ("contact", "open", Conv::Same)
        );
        assert_eq!(
            m.routes[&format!("{ZN}/battery_low")][0].capability,
            "battery"
        );
    }

    #[test]
    fn a_vendor_contact_is_inverted_and_millivolts_become_volts() {
        let cap = json!({"id":"zeesm.vendor.lumi.magnet","properties":{"contact":{"type":"boolean"},"voltage":{"type":"number","unit":"mV"},"power_outage_count":{"type":"number"}}});
        let r = resource(
            "LUMI",
            "lumi.sensor_magnet.aq2",
            vec![component(ZN, 1, json!([cap]))],
        );
        let m = map(&r, &[], None, &none, Availability::Online).unwrap();
        assert_eq!(m.routes[&format!("{ZN}/contact")][0].conv, Conv::Not);
        assert_eq!(m.routes[&format!("{ZN}/voltage")][0].capability, "battery");
        assert!(!m.routes.contains_key(&format!("{ZN}/power_outage_count")));
        assert_eq!(
            convert(Conv::Not, &json!(true), &|_| None),
            Data::Bool(false)
        );
        assert_eq!(
            convert(Conv::Milli, &json!(3005), &|_| None),
            Data::Number(3.005)
        );
        let names: Vec<&str> = m.device.parts[0]
            .capabilities
            .iter()
            .map(|c| c.capability.as_str())
            .collect();
        assert_eq!(names, ["contact", "battery", "signal"]);
        assert_eq!(m.device.parts[0].capabilities[1].values, ["voltage"]);
    }

    #[test]
    fn a_remote_has_one_part_per_button_and_its_commands_become_presses() {
        let cap = crate::device_events::capability(
            [
                "on",
                "off",
                "brightness_move_up",
                "brightness_move_down",
                "brightness_stop",
                "brightness_step_up",
            ]
            .iter()
            .map(|s| (*s).to_owned()),
        );
        let r = resource(
            "IKEA of Sweden",
            "TRADFRI on/off switch",
            vec![component(BT, 1, json!([cap]))],
        );
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x0820,"input_clusters":[0,1,3]})];
        let m = map(&r, &endpoints, None, &none, Availability::Online).unwrap();
        let parts: Vec<&str> = m.device.parts.iter().map(|p| p.part.as_str()).collect();
        assert_eq!(parts, ["main", "on", "off", "up", "down"]);
        let b = &m.buttons[&BT.parse().unwrap()];
        assert_eq!(b.actions["on"], ("on".into(), Press::Pressed));
        assert_eq!(
            b.actions["brightness_move_down"],
            ("down".into(), Press::Long)
        );
        assert_eq!(b.actions["brightness_stop"], ("up".into(), Press::Stop));
        let up = m.device.parts.iter().find(|p| p.part == "up").unwrap();
        assert_eq!(up.capabilities[0].features, ["long_press"]);
        // The endpoint says it is a controller; its button parts carry the kind, so the device
        // is a remote while its main part holds only identify and signal.
        assert_eq!(m.device.kind.as_deref(), Some("remote"));
        assert!(m.device.parts.iter().all(|p| p.kind.is_none()));
    }

    #[test]
    fn a_remote_sending_from_two_endpoints_has_buttons_per_endpoint() {
        let cap = || {
            crate::device_events::capability(
                ["on", "off", "brightness_move_up", "brightness_stop"]
                    .iter()
                    .map(|s| (*s).to_owned()),
            )
        };
        let r = resource(
            "Acme",
            "two-gang remote",
            vec![
                component(BT, 1, json!([cap()])),
                component(SW, 2, json!([cap()])),
            ],
        );
        let m = map(&r, &[], None, &none, Availability::Online).unwrap();
        let parts: Vec<&str> = m.device.parts.iter().map(|p| p.part.as_str()).collect();
        assert_eq!(
            parts,
            ["main", "on", "off", "up", "ep2_off", "ep2_on", "ep2_up"]
        );
        let second = &m.buttons[&SW.parse().unwrap()];
        assert_eq!(second.actions["on"], ("ep2_on".into(), Press::Pressed));
        assert_eq!(
            second.actions["brightness_stop"],
            ("ep2_up".into(), Press::Stop)
        );
    }

    #[test]
    fn named_button_actions_split_into_button_and_press() {
        assert_eq!(press("single"), Some((None, Press::Pressed)));
        assert_eq!(
            press("double_left"),
            Some((Some("left".into()), Press::Multi(2)))
        );
        assert_eq!(press("hold_both"), Some((Some("both".into()), Press::Long)));
        assert_eq!(
            press("button_2_single"),
            Some((Some("button_2".into()), Press::Pressed))
        );
        assert_eq!(
            press("1_double"),
            Some((Some("button_1".into()), Press::Multi(2)))
        );
        assert_eq!(
            press("on_press_release"),
            Some((Some("on".into()), Press::Pressed))
        );
        assert_eq!(
            press("up_hold_release"),
            Some((Some("up".into()), Press::Released))
        );
        assert_eq!(
            press("arrow_left_click"),
            Some((Some("arrow_left".into()), Press::Pressed))
        );
        assert_eq!(press("shake"), None);
        assert_eq!(press("rotate_left"), None);
        assert_eq!(press("color_temperature_move"), None);
        assert_eq!(press("brightness_move_to_level"), None);
    }

    #[test]
    fn units_convert_to_the_catalogue() {
        assert_eq!(level_percent(1.0), 0.0);
        assert_eq!(level_percent(254.0), 100.0);
        assert_eq!(level_percent(0.0), 0.0);
        assert_eq!(percent_level(0.0), 1);
        assert_eq!(percent_level(100.0), 254);
        assert_eq!(percent_level(60.0), 153);
        assert_eq!(level_percent(153.0), 60.0);
        assert_eq!(
            convert(Conv::Mired, &json!(250), &|_| None),
            Data::Number(4000.0)
        );
        assert_eq!(
            convert(Conv::Kilo, &json!(1.5), &|_| None),
            Data::Number(1500.0)
        );
        let xy = convert(Conv::ColorX, &json!(0.3), &|p| {
            (p == "color_y").then_some(0.4)
        });
        assert_eq!(
            xy,
            Data::Color(Color {
                xy: Some([0.3, 0.4]),
                hs: None,
                rgb: None
            })
        );
        let (x, y) = rgb_to_xy(255, 255, 255);
        assert!((x - 0.3127).abs() < 0.001 && (y - 0.329).abs() < 0.001);
        let (x, y) = rgb_to_xy(255, 0, 0);
        assert!((x - 0.64).abs() < 0.001 && (y - 0.33).abs() < 0.001);
    }

    #[test]
    fn a_colour_lamp_with_xy_and_hue_reports_its_colour_as_xy() {
        let r = resource(
            "Signify Netherlands B.V.",
            "LCT015",
            vec![
                component(SW, 1, json!([crate::model::capability("zeesm.switch@1")])),
                component(XY, 1, json!([crate::model::capability("zeesm.color_xy@1")])),
                component(LV, 1, json!([crate::model::capability("zeesm.color_hs@1")])),
            ],
        );
        let m = map(&r, &[], None, &none, Availability::Online).unwrap();
        assert!(m.routes.contains_key(&format!("{XY}/color_x")));
        assert!(!m.routes.contains_key(&format!("{LV}/hue")));
        let control = &m.controls[&("main".into(), "color".into())];
        assert_eq!(
            control,
            &Control::Color {
                xy: Some(XY.parse().unwrap()),
                hs: Some(LV.parse().unwrap())
            }
        );
    }

    #[test]
    fn a_window_covering_device_is_a_blind_with_position_and_tilt() {
        let r = resource(
            "Acme",
            "roller",
            vec![component(
                SW,
                1,
                json!([crate::model::capability("zeesm.cover@1")]),
            )],
        );
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x0202,"input_clusters":[0,0x102]})];
        let m = map(&r, &endpoints, None, &none, Availability::Online).unwrap();
        assert_eq!(m.device.kind.as_deref(), Some("blind"));
        let wc = &m.device.parts[0].capabilities[0];
        assert_eq!(wc.capability, "window_covering");
        assert_eq!(wc.features, ["position", "tilt"]);
        // zeesm already counts position in percent open, as the catalogue does.
        assert_eq!(m.routes[&format!("{SW}/position")][0].conv, Conv::Same);
        assert!(matches!(
            m.controls[&("main".into(), "window_covering".into())],
            Control::Cover { tilt: true, .. }
        ));
    }

    #[test]
    fn a_thermostat_maps_setpoint_mode_and_action() {
        let r = resource(
            "Acme",
            "stat",
            vec![component(
                SW,
                1,
                json!([crate::model::capability("zeesm.thermostat@1")]),
            )],
        );
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x0301,"input_clusters":[0,0x201]})];
        let m = map(&r, &endpoints, None, &none, Availability::Online).unwrap();
        assert_eq!(m.device.kind.as_deref(), Some("thermostat"));
        assert_eq!(
            m.routes[&format!("{SW}/heating_setpoint")][0].value,
            "setpoint"
        );
        assert_eq!(m.routes[&format!("{SW}/system_mode")][0].conv, Conv::Mode);
        assert_eq!(
            m.routes[&format!("{SW}/local_temperature")][0].capability,
            "temperature_measurement"
        );
        let Control::Thermostat(t) = &m.controls[&("main".into(), "thermostat".into())] else {
            panic!("no thermostat control");
        };
        assert_eq!(
            t.setpoint.as_ref().unwrap().action,
            "thermostat.heating_setpoint.set"
        );
        assert_eq!(t.range, (5.0, 35.0));
        let mode = |v: &str| convert(Conv::Mode, &json!(v), &|_| None);
        assert_eq!(mode("emergency_heating"), Data::Text("heat".into()));
        assert_eq!(mode("precooling"), Data::Text("cool".into()));
        assert_eq!(mode("sleep"), Data::Null);
        // The running state bits: heating wins, then cooling, else idle.
        assert_eq!(
            convert(Conv::Heating, &json!(false), &|p| (p == "cooling")
                .then_some(1.0)),
            Data::Text("cooling".into())
        );
        assert_eq!(
            convert(Conv::Cooling, &json!(false), &|p| (p == "heating")
                .then_some(0.0)),
            Data::Text("idle".into())
        );
    }

    #[test]
    fn a_tuya_radiator_valve_maps_its_settings_but_declares_no_kind() {
        let cap = json!({"id":"zeesm.tuya.trv","properties":{
            "local_temperature":{"type":"number","unit":"°C"},
            "current_heating_setpoint":{"type":"number","unit":"°C"},
            "system_mode":{"type":"string","enum":["heat","off"]},
            "running_state":{"type":"string","enum":["heat","idle"]},
            "child_lock":{"type":"string","enum":["LOCK","UNLOCK"]}},
            "commands":{"tuya.set":{"arguments":{"type":"object","properties":{
                "current_heating_setpoint":{"type":"number","minimum":5,"maximum":30},
                "system_mode":{"type":"string","enum":["heat","off"]},
                "child_lock":{"type":"string","enum":["LOCK","UNLOCK"]}}}}}});
        let r = resource(
            "_TZE200_abc",
            "TS0601",
            vec![component(ZN, 1, json!([cap]))],
        );
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x0051,"input_clusters":[0,0xef00]})];
        let m = map(&r, &endpoints, None, &none, Availability::Online).unwrap();
        assert_eq!(m.device.kind, None);
        let names: Vec<&str> = m.device.parts[0]
            .capabilities
            .iter()
            .map(|c| c.capability.as_str())
            .collect();
        assert_eq!(names, ["thermostat", "temperature_measurement", "signal"]);
        let t = &m.device.parts[0].capabilities[0];
        assert_eq!(t.limits["setpoint"].max, Some(30.0));
        assert_eq!(
            t.limits["mode"].options,
            Some(vec!["heat".to_owned(), "off".to_owned()])
        );
        let Control::Thermostat(c) = &m.controls[&("main".into(), "thermostat".into())] else {
            panic!("no thermostat control");
        };
        assert_eq!(c.setpoint.as_ref().unwrap().action, "tuya.set");
        assert_eq!(c.range, (5.0, 30.0));
        assert_eq!(
            convert(Conv::Running, &json!("idle"), &|_| None),
            Data::Text("idle".into())
        );
    }

    #[test]
    fn smoke_and_carbon_monoxide_zones_are_smoke_sensors() {
        for (zone, capability) in [("fire", "smoke"), ("carbon_monoxide", "carbon_monoxide")] {
            let r = resource(
                "Acme",
                "alarm",
                vec![component(
                    ZN,
                    1,
                    json!([crate::model::capability("zeesm.ias_zone@1")]),
                )],
            );
            let zone_value = json!({"value":zone,"quality":"known"});
            let state = |p: &str| (p == format!("{ZN}/zone_type")).then_some(&zone_value);
            let endpoints =
                [json!({"id":1,"profile_id":260,"device_id":0x0402,"input_clusters":[0,0x500]})];
            let m = map(&r, &endpoints, None, &state, Availability::Online).unwrap();
            assert_eq!(m.device.kind.as_deref(), Some("smoke_sensor"), "{zone}");
            let route = &m.routes[&format!("{ZN}/alarm")][0];
            assert_eq!((route.capability, route.value), (capability, "detected"));
        }
    }

    #[test]
    fn a_lock_a_siren_and_their_device_types() {
        let r = resource(
            "Acme",
            "lock",
            vec![component(
                SW,
                1,
                json!([crate::model::capability("zeesm.lock@1")]),
            )],
        );
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x000A,"input_clusters":[0,0x101]})];
        let m = map(&r, &endpoints, None, &none, Availability::Online).unwrap();
        assert_eq!(m.device.kind.as_deref(), Some("lock"));
        assert_eq!(
            convert(Conv::LockState, &json!("not_fully_locked"), &|_| None),
            Data::Text("jammed".into())
        );
        let r = resource(
            "Acme",
            "siren",
            vec![component(
                SW,
                1,
                json!([crate::model::capability("zeesm.warning_device@1")]),
            )],
        );
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x0403,"input_clusters":[0,0x502]})];
        let m = map(&r, &endpoints, None, &none, Availability::Online).unwrap();
        assert_eq!(m.device.kind.as_deref(), Some("siren"));
        assert!(matches!(
            m.controls[&("main".into(), "siren".into())],
            Control::Siren(Siren::Warning(_))
        ));
    }

    #[test]
    fn a_tuya_curtain_motor_and_air_sensor_values() {
        let cap = json!({"id":"zeesm.tuya.curtain","properties":{
            "position":{"type":"number","unit":"%"},
            "state":{"type":"string","enum":["OPEN","STOP","CLOSE"]},
            "moving":{"type":"string","enum":["UP","STOP","DOWN"]},
            "co2":{"type":"number","unit":"ppm"},"voc":{"type":"number","unit":"ppb"},
            "pm10":{"type":"number","unit":"µg/m³"}},
            "commands":{"tuya.set":{"arguments":{"type":"object","properties":{
                "position":{"type":"number","minimum":0,"maximum":100},
                "state":{"type":"string","enum":["OPEN","STOP","CLOSE"]}}}}}});
        let r = resource(
            "_TZE200_cur",
            "TS0601",
            vec![component(ZN, 1, json!([cap]))],
        );
        let m = map(&r, &[], None, &none, Availability::Online).unwrap();
        let Control::VendorCover(c) = &m.controls[&("main".into(), "window_covering".into())]
        else {
            panic!("no covering control");
        };
        assert_eq!(
            c.motor.as_ref().unwrap().1,
            ["OPEN".to_owned(), "CLOSE".to_owned(), "STOP".to_owned()]
        );
        assert_eq!(
            convert(Conv::Moving, &json!("DOWN"), &|_| None),
            Data::Text("closing".into())
        );
        assert_eq!(m.routes[&format!("{ZN}/voc")][0].conv, Conv::Milli);
        assert_eq!(
            m.routes[&format!("{ZN}/pm10")][0].capability,
            "pm10_measurement"
        );
        assert_eq!(
            convert(Conv::FanSpeed, &json!("low"), &|_| None),
            Data::Number(33.0)
        );
    }

    #[test]
    fn metering_and_electrical_power_keep_one_power_value() {
        let r = resource(
            "Acme",
            "plug",
            vec![
                component(SW, 1, json!([crate::model::capability("zeesm.switch@1")])),
                component(
                    LV,
                    1,
                    json!([crate::model::capability("zeesm.electrical@1")]),
                ),
                component(CT, 1, json!([crate::model::capability("zeesm.metering@1")])),
            ],
        );
        let endpoints = [
            json!({"id":1,"profile_id":260,"device_id":0x0051,"input_clusters":[0,6,0x702,0xb04]}),
        ];
        let m = map(&r, &endpoints, None, &none, Availability::Online).unwrap();
        assert_eq!(m.device.kind.as_deref(), Some("plug"));
        let powers: Vec<_> = m
            .routes
            .values()
            .flatten()
            .filter(|r| r.value == "power")
            .collect();
        assert_eq!(powers.len(), 1);
        assert_eq!(
            m.routes[&format!("{CT}/summation_delivered")][0].conv,
            Conv::Kilo
        );
        let pm = m.device.parts[0]
            .capabilities
            .iter()
            .find(|c| c.capability == "power_measurement")
            .unwrap();
        assert_eq!(pm.values, ["voltage", "current"]);
    }

    #[test]
    fn a_device_is_named_by_its_product_and_reports_its_own_model_identifier() {
        let plug = || {
            resource(
                "IKEA of Sweden",
                "TRETAKT Smart plug",
                vec![component(
                    SW,
                    1,
                    json!([crate::model::capability("zeesm.switch@1")]),
                )],
            )
        };
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x010a,"input_clusters":[0,3,4,5,6]})];
        let m = map(&plug(), &endpoints, None, &none, Availability::Online).unwrap();
        // The catalogue's description, not its product code E22x4.
        assert_eq!(m.device.maker.as_deref(), Some("IKEA"));
        assert_eq!(m.device.model.as_deref(), Some("TRETAKT smart plug"));
        assert_eq!(m.device.model_id.as_deref(), Some("TRETAKT Smart plug"));
        assert_eq!(
            m.device.suggested_name.as_deref(),
            Some("TRETAKT smart plug")
        );
        let text = serde_json::to_string(&m.device).unwrap();
        assert!(!text.contains("E22x4"), "{text}");
        assert!(
            m.device.parts[0]
                .capabilities
                .iter()
                .any(|c| c.capability == "identify"),
            "{text}"
        );
        // A device the catalogue does not know is its own model identifier, with no name.
        let r = resource(
            "Acme",
            "AC-1 relay",
            vec![component(
                SW,
                1,
                json!([crate::model::capability("zeesm.switch@1")]),
            )],
        );
        let m = map(&r, &[], None, &none, Availability::Online).unwrap();
        assert_eq!(m.device.maker.as_deref(), Some("Acme"));
        assert_eq!(m.device.model.as_deref(), Some("AC-1 relay"));
        assert_eq!(m.device.suggested_name, None);
        // Without a name or a model identifier, the catalogue's product code.
        let coded = Product {
            maker: "IKEA".into(),
            code: "E22x4".into(),
            name: String::new(),
        };
        assert_eq!(naming(Some(&coded), ""), (Some("E22x4".into()), None));
        assert_eq!(
            naming(Some(&coded), crate::radio::UNIDENTIFIED_MODEL),
            (Some("E22x4".into()), None)
        );
        assert_eq!(
            naming(None, "lumi.weather\0"),
            (Some("lumi.weather".into()), None)
        );
        assert_eq!(naming(None, ""), (None, None));
    }

    #[test]
    fn a_device_that_left_says_when_until_it_joins_again() {
        let mut r = resource(
            "Acme",
            "AC-1 relay",
            vec![component(
                SW,
                1,
                json!([crate::model::capability("zeesm.switch@1")]),
            )],
        );
        // zeesm recorded when it joined.
        r["joined_at"] = json!("2026-11-08T10:00:00.000Z");
        let joined = homesm_base::time::parse_rfc3339("2026-11-08T10:00:00.000Z").unwrap();
        let m = map(&r, &[], None, &none, Availability::Online).unwrap();
        assert_eq!((m.device.joined_at, m.device.left_at), (Some(joined), None));
        // It left after it joined: offline, with when it left.
        r["left_at"] = json!("2026-11-08T10:05:00.000Z");
        r["availability"] = json!("unavailable");
        let left = homesm_base::time::parse_rfc3339("2026-11-08T10:05:00.000Z").unwrap();
        let availability = availability(&r, Reach::Running);
        assert_eq!(availability, Availability::Offline);
        assert_eq!(
            super::availability(&r, Reach::Starting),
            Availability::Offline,
            "it left, starting or not"
        );
        let m = map(&r, &[], None, &none, availability).unwrap();
        assert_eq!(
            (m.device.joined_at, m.device.left_at),
            (Some(joined), Some(left))
        );
        // Back: zeesm cleared its leaving and recorded the new join.
        r.as_object_mut().unwrap().remove("left_at");
        r["joined_at"] = json!("2026-11-08T10:05:02.000Z");
        let m = map(&r, &[], None, &none, Availability::Online).unwrap();
        assert_eq!(
            (m.device.joined_at, m.device.left_at),
            (Some(left + 2_000), None)
        );
        // A device zeesm did not see join says nothing of it.
        r.as_object_mut().unwrap().remove("joined_at");
        let m = map(&r, &[], None, &none, Availability::Online).unwrap();
        assert_eq!((m.device.joined_at, m.device.left_at), (None, None));
    }
}
