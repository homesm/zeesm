//! Shared manufacturer-attribute handler. Imported device definitions name manufacturer
//! specific attributes (custom clusters such as Aqara 0xFCC0 or SONOFF 0xFC11, or
//! attributes with a manufacturer code) with their type, conversion and access. Aqara and
//! Xiaomi devices additionally report a TLV heartbeat (Basic 0xFF01, 0xFCC0 0x00F7) whose
//! common entries are decoded for every Lumi device.
use crate::vendor_lumi_reports::{self as reports, Model};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use zeesm_tables::vendor as spec;
pub use zeesm_tables::vendor::{
    Attribute, BATH_FIELDS, Command, Conv, Device, EWELINK_CONTROL, EWELINK_MODE, EWELINK_TIME,
    FRAME_FIELDS, LIGHT_ON_FIRST, LIGHT_STANDARD, LIGHT_TUYA_LEVEL, MESSAGE_SCHEDULE, MESSAGE_SIZE,
    MESSAGE_SOURCE, PURIFIER_FIELDS, Str,
};
/// The level a light taking Tuya's Move To Level reports, 0-1000, in Level Control attribute
/// 0xF000 ([`LIGHT_TUYA_LEVEL`]).
pub const TUYA_LEVEL_PRIMITIVE: &str = "tuya.level";
pub const TUYA_LEVEL_ATTRIBUTE: u16 = 0xf000;

pub const PRIMITIVE: &str = "vendor.attribute";
pub const ACTIONS: [&str; 10] = [
    "vendor.set",
    "vendor.read",
    "vendor.keep_settings",
    "vendor.configure",
    "vendor.prevent_leave",
    "vendor.read_position",
    "vendor.region_upsert",
    "vendor.region_delete",
    "vendor.calibrate",
    "vendor.upload_schedule",
];
/// Curtain limit calibration on 0xFCC0 0x0407: 0 reset, 1 first end, 2 second end.
const LIMITS_CALIBRATION: u16 = 0x0407;
/// FP1 presence regions (lumi.ts `lumi_presence_region_upsert`/`_delete`): a 7-byte octet
/// string to 0xFCC0 0x0150 of command (1 create, 3 delete), region 1-10, the zones as one
/// 4-bit row mask per row 1-7 (bit x-1 of row y), and a suffix (0xFF create, 0 delete).
const REGION_CONFIG: u16 = 0x0150;
/// The 28 zone bits of a region: bit (y - 1) * 4 + (x - 1) for column x 1-4 and row y 1-7.
const REGION_ZONES: u32 = (1 << 28) - 1;
/// Lumi devices announce a pending factory reset after power loss with a Basic 0xFFF0 report
/// starting with these bytes; the keep-settings write cancels it.
const RESET_ANNOUNCEMENT: [u8; 5] = [0xaa, 0x10, 0x05, 0x41, 0x87];
const KEEP_SETTINGS: [u8; 9] = [0xaa, 0x10, 0x05, 0x41, 0x47, 0x01, 0x01, 0x10, 0x01];
pub const LUMI_CLUSTER: u16 = 0xfcc0;
const LUMI_MANUFACTURER: u16 = 0x115f;
/// On/Off attribute that Lumi door sensors use for contact.
const CONTACT: (u16, u16) = (0x0006, 0x0000);
/// TLV heartbeat sources: (cluster, attribute).
pub const TLV_SOURCES: [(u16, u16); 2] = [(0x0000, 0xff01), (LUMI_CLUSTER, 0x00f7)];
/// Lumi event mode (0 command, 1 event) and the "stay joined" flag on 0xFCC0.
const EVENT_MODE: u16 = 0x0009;
const STAY_JOINED: u16 = 0x00fc;
/// Motion with illuminance offset by 65536 (RTCGQ12LM, RTCGQ14LM, RTCGQ15LM).
const MOTION_ILLUMINANCE: u16 = 0x0112;
/// Analog Input present value (VOC in ppb on the air monitor).
const ANALOG_INPUT: (u16, u16) = (0x000c, 0x0055);
/// Analog Output carries the position of Aqara curtain motors.
pub const ANALOG_OUTPUT: u16 = 0x000d;
pub const MULTISTATE_OUTPUT: u16 = 0x0013;
pub const PRESENT_VALUE: u16 = 0x0055;
/// The older vibration sensor (DJT11LM) reports on Door Lock: tilt angle (0x0503), vibration
/// strength (0x0505) and accelerometer axes (0x0508), lumi.ts `lumi_vibration_analog`.
const DOOR_LOCK: u16 = 0x0101;
/// IAS Zone 0xFFF0 of the older gas detector: the top byte 2, then the sensitivity 1-3.
const GAS_SENSITIVITY: (u16, u16) = (0x0500, 0xfff0);
/// Power Configuration battery alarm mask: 1 is a low battery on the Aqara S2 lock.
const BATTERY_ALARM_MASK: (u16, u16) = (0x0001, 0x0035);
const TILT_ANGLE: u16 = 0x0503;
const STRENGTH: u16 = 0x0505;
const AXES: u16 = 0x0508;

/// JY-GZ-01AQ smoke density 0-10 in dB/m.
const SMOKE_DBM: [f64; 11] = [
    0.0, 0.085, 0.088, 0.093, 0.095, 0.1, 0.105, 0.11, 0.115, 0.12, 0.125,
];
/// A matched device: an imported definition, the common Lumi heartbeat, or both.
#[derive(Clone, Copy)]
pub struct Vendor {
    pub device: Option<&'static Device>,
    pub lumi: bool,
    /// The upstream Lumi model, which selects model-specific report entries.
    pub model: Option<&'static Model>,
}

pub fn devices() -> &'static [Device] {
    &spec::DEVICES
}
pub fn fingerprints() -> &'static [(spec::Str, spec::Str, u16)] {
    &spec::FINGERPRINTS
}
fn is_lumi(manufacturer: &str, model: &str) -> bool {
    manufacturer.starts_with("LUMI") || model.starts_with("lumi.")
}
/// The handler for an interviewed (manufacturer name, model ID).
pub fn matching(manufacturer: &str, model: &str) -> Option<Vendor> {
    let manufacturer = manufacturer.trim_end_matches('\0');
    let model = model.trim_end_matches('\0');
    let find = |m: &str| {
        spec::FINGERPRINTS
            .binary_search_by(|(id, name, _)| (id.get(), name.get()).cmp(&(model, m)))
            .ok()
            .map(|i| &spec::DEVICES[spec::FINGERPRINTS[i].2 as usize])
    };
    let device = find(manufacturer).or_else(|| find(""));
    let lumi = is_lumi(manufacturer, model)
        || device.is_some_and(|d| matches!(d.vendor.get(), "Aqara" | "Xiaomi"));
    let lumi_model = lumi.then(|| reports::model(model)).flatten();
    (device.is_some() || lumi).then_some(Vendor {
        device,
        lumi,
        model: lumi_model,
    })
}
pub fn by_capability(id: &str) -> Option<Vendor> {
    let key = id.strip_prefix("zeesm.vendor.")?;
    let key = key.strip_suffix("@1").unwrap_or(key);
    // "<device>", "<device>+lumi[.<model>]" or "lumi[.<model>]".
    let (device, lumi) = match key.split_once("+lumi") {
        Some((device, rest)) => (Some(device), Some(rest)),
        None if key == "lumi" || key.starts_with("lumi.") => (None, key.strip_prefix("lumi")),
        None => (Some(key), None),
    };
    let model = match lumi.unwrap_or("") {
        "" => None,
        rest => Some(reports::by_key(rest.strip_prefix('.')?)?),
    };
    let device = match device {
        Some(key) => Some(
            &spec::DEVICES[spec::DEVICES
                .binary_search_by(|d| d.key.get().cmp(key))
                .ok()?],
        ),
        None => None,
    };
    Some(Vendor {
        device,
        lumi: lumi.is_some(),
        model,
    })
}

/// What a reported, read-only Lumi property holds.
#[derive(Clone, Copy)]
pub enum ReportedKind {
    Boolean,
    Number,
    /// A whole percentage.
    Percent,
    Names(&'static [&'static str]),
    Lookup(&'static [(i64, &'static str)]),
    /// Text of at most this many characters.
    Text(u8),
}
/// A property the Lumi heartbeat and report decoding produce for a model.
#[derive(Clone, Copy)]
pub struct Reported {
    pub name: &'static str,
    /// Label when it is not the name with spaces for underscores.
    pub label: Option<&'static str>,
    pub kind: ReportedKind,
    pub unit: &'static str,
    /// From the model's report table rather than the heartbeat and fixed reports.
    pub entry: bool,
}
const LOCK_STATES: &[&str] = &["LOCK", "UNLOCK"];
const VIBRATION_NUMBERS: [&str; 10] = [
    "angle",
    "strength",
    "x_axis",
    "y_axis",
    "z_axis",
    "angle_x",
    "angle_y",
    "angle_z",
    "angle_x_absolute",
    "angle_y_absolute",
];
impl Reported {
    const fn new(name: &'static str, kind: ReportedKind, unit: &'static str) -> Self {
        Self {
            name,
            label: None,
            kind,
            unit,
            entry: false,
        }
    }
    pub fn schema(&self) -> Value {
        let mut schema = match self.kind {
            ReportedKind::Boolean => json!({"type":"boolean"}),
            ReportedKind::Number | ReportedKind::Percent => json!({"type":"number"}),
            ReportedKind::Names(names) => json!({"type":"string","enum":names}),
            ReportedKind::Lookup(values) => {
                json!({"type":"string","enum":values.iter().map(|(_, n)| *n).collect::<Vec<_>>()})
            }
            ReportedKind::Text(max) => json!({"type":"string","maxLength":max}),
        };
        schema["label"] = json!(
            self.label
                .map_or_else(|| self.name.replace('_', " "), String::from)
        );
        schema["access"] = json!("read");
        if !self.unit.is_empty() {
            schema["unit"] = json!(self.unit);
        }
        if matches!(self.kind, ReportedKind::Percent) {
            schema["minimum"] = json!(0);
            schema["maximum"] = json!(100);
        }
        schema
    }
}
impl Vendor {
    fn key(&self) -> String {
        let lumi = match self.model {
            Some(m) => format!("lumi.{}", m.key),
            None => "lumi".into(),
        };
        match (self.device, self.lumi) {
            (Some(d), false) => d.key.into(),
            (Some(d), true) => format!("{}+{lumi}", d.key),
            (None, _) => lumi,
        }
    }
    pub fn capability_id(&self) -> String {
        format!("zeesm.vendor.{}@1", self.key())
    }
    pub fn attributes(&self) -> &'static [Attribute] {
        self.device.map_or(&[], |d| d.attributes.get())
    }
    /// How the device's light takes its level ([`LIGHT_STANDARD`], [`LIGHT_ON_FIRST`] or
    /// [`LIGHT_TUYA_LEVEL`]).
    pub fn light(&self) -> u8 {
        self.device.map_or(LIGHT_STANDARD, |d| d.light)
    }
    /// Whether a manufacturer table entry or a Lumi model table describes the device.
    pub fn has_definition(&self) -> bool {
        self.device.is_some() || self.model.is_some()
    }
    /// A Lumi model feature (`vendor_lumi_reports` bits).
    pub fn has(&self, feature: u32) -> bool {
        self.lumi && self.model.is_some_and(|m| m.has(feature))
    }
    /// Whether any imported setting is read from an attribute.
    pub fn reads(&self) -> bool {
        self.attributes().iter().any(readable)
    }
    /// Mapped (endpoint, cluster, attribute) wire keys: imported attributes, then heartbeat
    /// sources. A `None` endpoint is the vendor component's own.
    pub fn wire(&self) -> impl Iterator<Item = (Option<u8>, u16, u16)> + '_ {
        self.attributes()
            .iter()
            .filter(|a| readable(a) || matches!(a.conv, Conv::Press))
            .map(|a| (a.endpoint, a.cluster, a.attribute))
            .chain(
                TLV_SOURCES
                    .into_iter()
                    .filter(|_| self.lumi)
                    .map(|(c, a)| (None, c, a)),
            )
            .chain(
                (self.lumi && reports::has_attribute_entries(self.model)).then_some((
                    None,
                    LUMI_CLUSTER,
                    crate::zcl_types::ALL_ATTRIBUTES,
                )),
            )
            .chain(
                self.model
                    .filter(|m| m.contact)
                    .map(|_| (None, CONTACT.0, CONTACT.1)),
            )
            .chain(self.has(reports::VIBRATION_ANALOG).then_some((
                None,
                DOOR_LOCK,
                crate::zcl_types::ALL_ATTRIBUTES,
            )))
            .chain(
                self.has(reports::VOC)
                    .then_some((None, ANALOG_INPUT.0, ANALOG_INPUT.1)),
            )
            .chain(self.has(reports::GAS_SENSITIVITY_REPORT).then_some((
                None,
                GAS_SENSITIVITY.0,
                GAS_SENSITIVITY.1,
            )))
            .chain(self.has(reports::LOCK_REPORT).then_some((
                None,
                DOOR_LOCK,
                crate::vendor_lumi::LOCK_STATUS,
            )))
            .chain(self.has(reports::LOCK_LOW_BATTERY).then_some((
                None,
                BATTERY_ALARM_MASK.0,
                BATTERY_ALARM_MASK.1,
            )))
            .chain(self.has(reports::KEY_REPORT).then_some((
                None,
                0x0000,
                crate::vendor_lumi::KEY_ATTRIBUTE,
            )))
    }
    /// Whether a wire key has no endpoint of its own: zigbee-herdsman-converters then decodes
    /// it whichever endpoint reports it.
    pub fn unpinned(&self, cluster: u16, attribute: u16) -> bool {
        self.wire()
            .any(|(w, c, a)| w.is_none() && (c, a) == (cluster, attribute))
    }
    /// The read-only properties the Lumi heartbeat and reports produce for this model, in the
    /// order the capability lists them.
    pub fn reported(&self) -> Vec<Reported> {
        use ReportedKind::*;
        let mut out = vec![];
        if !self.lumi {
            return out;
        }
        if self.has(reports::MOTION_ILLUMINANCE) {
            out.push(Reported::new("occupancy", Boolean, ""));
            out.push(Reported::new("illuminance", Number, "lx"));
        }
        if self
            .model
            .is_some_and(|m| m.battery != (0, 0) || m.battery_keys.1 != 0)
        {
            out.push(Reported::new("battery", Percent, "%"));
        }
        if self.has(reports::VOC) {
            out.push(Reported::new("voc", Number, "ppb"));
        }
        if self.has(reports::VIBRATION_ANALOG) {
            out.push(Reported::new("vibration", Boolean, ""));
            out.extend(VIBRATION_NUMBERS.map(|name| Reported::new(name, Number, "")));
        }
        if self.has(reports::LOCK_REPORT) {
            out.push(Reported::new("state", Names(LOCK_STATES), ""));
            out.push(Reported::new("reverse", Names(LOCK_STATES), ""));
        }
        if self.model.is_some_and(|m| m.model == "JY-GZ-01AQ") {
            out.push(Reported::new("smoke_density_dbm", Number, "dB/m"));
        }
        if self.has(reports::LOCK_LOW_BATTERY) {
            out.push(Reported::new("battery_low", Boolean, ""));
        }
        if self.has(reports::KEY_REPORT) {
            out.push(Reported::new("inserted", Text(16), ""));
            out.push(Reported {
                label: Some("key error"),
                ..Reported::new("keyerror", Boolean, "")
            });
            out.push(Reported::new("forgotten", Number, ""));
        }
        if self.has(reports::W600) {
            out.push(Reported::new("window_open", Boolean, ""));
            out.push(Reported::new("valve_alarm", Boolean, ""));
        }
        if self.model.is_some_and(|m| m.contact) {
            out.push(Reported::new("contact", Boolean, ""));
        }
        for entry in reports::properties(self.model) {
            if out.iter().any(|r| r.name == entry.property) {
                continue;
            }
            let kind = match entry.read {
                reports::Read::Is(_) | reports::Read::Presence => Boolean,
                reports::Read::Lookup(values) => Lookup(values),
                _ => Number,
            };
            out.push(Reported {
                entry: true,
                ..Reported::new(entry.property, kind, entry.unit)
            });
        }
        out
    }
    pub fn capability(&self) -> Value {
        let mut properties = Map::new();
        let mut settable = Map::new();
        // Standard properties the device reads its own way belong to the standard capability.
        for a in self
            .attributes()
            .iter()
            .filter(|a| !standard(a) && !matches!(a.conv, Conv::Press))
        {
            let mut schema = a.schema();
            schema["label"] = json!(a.name.replace('_', " "));
            // A per-endpoint setting names its endpoint, as upstream does ("left", "l2").
            if let (Some(name), Some(endpoint)) = (a.endpoint_label(), a.endpoint) {
                let full = a.name.get();
                let base = &full[..full.len() - name.len() - 1];
                schema["label"] = json!(format!("{} ({name})", base.replace('_', " ")));
                schema["endpoint"] = json!(endpoint);
                schema["endpoint_name"] = json!(name);
            }
            schema["access"] = json!(match (a.write, &a.conv) {
                (true, _) if !a.read => "write",
                (true, Conv::Frames(..) | Conv::Colors(_) | Conv::Segments(_) | Conv::Strip(_)) => {
                    "write"
                }
                (true, Conv::Steps(options))
                    if options.iter().all(|(_, read, _)| read.is_none()) =>
                {
                    "write"
                }
                (true, Conv::Command(c)) if !c.read => "write",
                (true, Conv::Ewelink(..)) => "write",
                (true, _) => "read_write",
                _ => "read",
            });
            if !a.unit.is_empty() {
                schema["unit"] = json!(a.unit);
            }
            if a.write {
                settable.insert(a.name.into(), a.schema());
            }
            properties.insert(a.name.into(), schema);
        }
        // Report table entries never replace a setting of the same name.
        for r in self.reported() {
            if !r.entry || !properties.contains_key(r.name) {
                properties.insert(r.name.into(), r.schema());
            }
        }
        let mut commands = Map::new();
        if !settable.is_empty() {
            commands.insert(
                "vendor.set".into(),
                json!({"summary":"Set a manufacturer setting","arguments":{"type":"object","properties":settable,"required":[],"additionalProperties":false},"permission":"control","idempotent":true}),
            );
        }
        if self.reads() {
            commands.insert(
                "vendor.read".into(),
                json!({"summary":"Read manufacturer settings","arguments":{"type":"object","properties":{},"required":[],"additionalProperties":false},"permission":"read","idempotent":true}),
            );
        }
        if self.lumi {
            commands.insert(
                "vendor.keep_settings".into(),
                json!({"summary":"Keep settings after a power loss","arguments":{"type":"object","properties":{},"required":[],"additionalProperties":false},"permission":"control","idempotent":true}),
            );
        }
        if self.has(reports::W600) {
            let day = json!({"type":"string","maxLength":200});
            commands.insert(
                "vendor.upload_schedule".into(),
                json!({"summary":"Upload the weekly schedule: per day, comma-separated HH:MM/preset changes","arguments":{"type":"object","properties":
                    W600_DAYS.iter().map(|(name, _)| ((*name).to_owned(), day.clone())).collect::<Map<_, _>>(),
                    "required":[],"additionalProperties":false},"permission":"control","idempotent":false}),
            );
        }
        if self.has(reports::EVENT_MODE) {
            commands.insert(
                "vendor.configure".into(),
                json!({"summary":"Make the buttons report events","arguments":{"type":"object","properties":{},"required":[],"additionalProperties":false},"permission":"control","idempotent":true}),
            );
        }
        if self.has(reports::READ_POSITION) {
            commands.insert(
                "vendor.read_position".into(),
                json!({"summary":"Read the cover position","arguments":{"type":"object","properties":{},"required":[],"additionalProperties":false},"permission":"read","idempotent":true}),
            );
        }
        if self.has(reports::AUTO_CALIBRATION) {
            commands.insert(
                "vendor.calibrate".into(),
                json!({"summary":"Calibrate the curtain limits automatically","arguments":{"type":"object","properties":{},"required":[],"additionalProperties":false},"permission":"control","idempotent":false}),
            );
        }
        if self.has(reports::REGIONS) {
            commands.insert(
                "vendor.region_upsert".into(),
                json!({"summary":"Set a presence region","composite":true,"fields":["region_id","zones"],
                    "arguments":{"type":"object","properties":{"region_id":{"type":"integer","minimum":1,"maximum":10},
                    "zones":{"type":"integer","minimum":1,"maximum":REGION_ZONES}},"required":["region_id","zones"],"additionalProperties":false},
                    "permission":"control","idempotent":true}),
            );
            commands.insert(
                "vendor.region_delete".into(),
                json!({"summary":"Delete a presence region","arguments":{"type":"object","properties":{"region_id":{"type":"integer","minimum":1,"maximum":10}},
                    "required":["region_id"],"additionalProperties":false},"permission":"control","idempotent":true}),
            );
        }
        if self.has(reports::PREVENT_LEAVE) {
            commands.insert(
                "vendor.prevent_leave".into(),
                json!({"summary":"Keep the device joined","arguments":{"type":"object","properties":{},"required":[],"additionalProperties":false},"permission":"control","idempotent":true}),
            );
        }
        let label = match (self.device, self.model) {
            (Some(d), _) => format!("{} {}", d.vendor, d.model),
            (None, Some(m)) => format!("Aqara/Xiaomi {}", m.model),
            (None, None) => "Aqara/Xiaomi".to_owned(),
        };
        json!({"id":format!("zeesm.vendor.{}",self.key()),"schema_major":1,"label":label,
            "description":"Manufacturer attributes imported from zigbee-herdsman-converters; physical compatibility unverified.",
            "properties":properties,"commands":commands,"events":{}})
    }
    /// Every property one report from `endpoint` carries.
    pub fn decode(
        &self,
        endpoint: u8,
        cluster: u16,
        attribute: u16,
        value: &Value,
    ) -> Vec<(&'static str, Value)> {
        // An imported definition of the same property takes precedence over the entries every
        // model shares; entries transcribed for this model describe the same value and stay.
        let entry = |key: u16, v: f64| {
            // Models whose battery voltage and percentage use their own keys (P100).
            if let Some(m) = self.model.filter(|m| m.battery_keys != (1, 0)) {
                if key == m.battery_keys.0 {
                    return Some(("voltage", json!(v)));
                }
                if key == m.battery_keys.1 {
                    return (0.0..=100.0).contains(&v).then(|| ("battery", json!(v)));
                }
            }
            let entry = reports::entry(key, self.model)?;
            if !entry.specific() && self.attributes().iter().any(|a| a.name == entry.property) {
                return None;
            }
            Some((entry.property, entry.read(v)?))
        };
        if (cluster, attribute) == ANALOG_INPUT && self.has(reports::VOC) {
            return value
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| vec![("voc", json!(v))])
                .unwrap_or_default();
        }
        if cluster == DOOR_LOCK && self.has(reports::VIBRATION_ANALOG) {
            return vibration_analog(attribute, value);
        }
        if (cluster, attribute) == GAS_SENSITIVITY && self.has(reports::GAS_SENSITIVITY_REPORT) {
            // Wide values arrive as decimal strings.
            let n = match value {
                Value::String(s) => s.parse::<u64>().ok(),
                v => v.as_u64(),
            };
            let bytes = n.map(u64::to_be_bytes).unwrap_or_default();
            let top = bytes.iter().position(|b| *b != 0);
            return match top.and_then(|i| Some((bytes[i], *bytes.get(i + 1)?))) {
                Some((2, level @ 1..=3)) => {
                    vec![(
                        "sensitivity",
                        json!(["low", "medium", "high"][usize::from(level) - 1]),
                    )]
                }
                _ => vec![],
            };
        }
        if cluster == DOOR_LOCK && self.has(reports::LOCK_REPORT) {
            return crate::vendor_lumi::lock_state(attribute, value);
        }
        if (cluster, attribute) == BATTERY_ALARM_MASK && self.has(reports::LOCK_LOW_BATTERY) {
            return value
                .as_u64()
                .map(|v| vec![("battery_low", json!(v == 1))])
                .unwrap_or_default();
        }
        if (cluster, attribute) == (0x0000, crate::vendor_lumi::KEY_ATTRIBUTE)
            && self.has(reports::KEY_REPORT)
        {
            return crate::vendor_lumi::key_report(value);
        }
        if (cluster, attribute) == CONTACT && self.model.is_some_and(|m| m.contact) {
            let closed = match value {
                Value::Bool(on) => !on,
                v => v.as_u64() == Some(0),
            };
            return vec![("contact", json!(closed))];
        }
        if self.lumi && TLV_SOURCES.contains(&(cluster, attribute)) {
            let bytes = tlv_bytes(value);
            let mut decoded: Vec<_> = bytes
                .as_deref()
                .and_then(|bytes| tlv(bytes).ok())
                .into_iter()
                .flatten()
                .filter_map(|(tag, v)| entry(tag.into(), v))
                .collect();
            // The W600's window and valve-alarm flags: byte 4 of the octet string at key 0x9C
            // (0 neither, 0x0D or 0x0E an open window, 0x10 a valve alarm).
            if self.has(reports::W600)
                && let Some(flags) = bytes.as_deref().and_then(|b| tlv_octets(b, 0x9c))
                && flags.len() >= 8
            {
                match flags[4] {
                    0x00 => decoded
                        .extend([("window_open", json!(false)), ("valve_alarm", json!(false))]),
                    0x0d | 0x0e => decoded
                        .extend([("window_open", json!(true)), ("valve_alarm", json!(false))]),
                    0x10 => decoded.push(("valve_alarm", json!(true))),
                    _ => {}
                }
            }
            self.battery(&mut decoded);
            return decoded;
        }
        // The E1 radiator valve also reports a valve alarm as 4 (lumi.ts `lumi_trv`).
        if (cluster, attribute) == (LUMI_CLUSTER, 0x0275)
            && self.model.is_some_and(|m| m.model == "SRTS-A01")
            && value.as_u64() == Some(4)
        {
            return vec![("valve_alarm", json!(true))];
        }
        // A per-endpoint setting reported by its own endpoint takes precedence.
        let same =
            |a: &&Attribute| a.cluster == cluster && a.attribute == attribute && !standard(a);
        let scoped = self
            .attributes()
            .iter()
            .any(|a| same(&a) && a.endpoint == Some(endpoint));
        let imported: Vec<_> = self
            .attributes()
            .iter()
            .filter(same)
            .filter(|a| a.endpoint == scoped.then_some(endpoint))
            .filter_map(|a| Some((a.name.get(), a.decode(value)?)))
            .collect();
        if imported.is_empty()
            && cluster == LUMI_CLUSTER
            && attribute == MOTION_ILLUMINANCE
            && self.has(reports::MOTION_ILLUMINANCE)
        {
            // Some units report implausibly high values in the dark.
            return value
                .as_f64()
                .map(|v| {
                    let lux = if v > 130_536.0 { 0.0 } else { v - 65_536.0 };
                    vec![
                        ("occupancy", json!(true)),
                        ("illuminance", json!(lux.max(0.0))),
                    ]
                })
                .unwrap_or_default();
        }
        if imported.is_empty() && self.lumi && cluster == LUMI_CLUSTER {
            let number = match value {
                Value::Bool(b) => Some(f64::from(u8::from(*b))),
                v => v.as_f64(),
            };
            let mut decoded: Vec<_> = number
                .and_then(|v| entry(attribute, v))
                .into_iter()
                .collect();
            self.battery(&mut decoded);
            return decoded;
        }
        imported
    }
    /// Add the battery percentage the model's voltage range gives for a decoded voltage, and
    /// the JY-GZ-01AQ's smoke density in dB/m (lumi.ts `numericAttributes2Payload` keys 161
    /// and 315).
    fn battery(&self, decoded: &mut Vec<(&'static str, Value)>) {
        if self.model.is_some_and(|m| m.model == "JY-GZ-01AQ")
            && let Some(dbm) = decoded
                .iter()
                .find(|(p, _)| *p == "smoke_density")
                .and_then(|(_, v)| v.as_u64())
                .and_then(|v| SMOKE_DBM.get(usize::try_from(v).ok()?))
        {
            decoded.push(("smoke_density_dbm", json!(dbm)));
        }
        let percentage = self.model.and_then(|m| {
            let (_, v) = decoded.iter().find(|(p, _)| *p == "voltage")?;
            m.battery_percentage(v.as_f64()?)
        });
        if let Some(p) = percentage {
            decoded.push(("battery", json!(p)));
        }
    }
}
/// Whether a setting is read from its attribute: every one except write-only settings and
/// commands.
pub fn readable(a: &Attribute) -> bool {
    a.read
        && !matches!(a.conv, Conv::Command(c) if !c.read)
        && !matches!(a.conv, Conv::Ewelink(..) | Conv::Press)
}
/// Whether a table entry is a property of the standard capability of its cluster that the
/// device reads its own way ([`Attribute::standard`]) rather than a manufacturer setting: it is
/// decoded onto the standard component, and the standard decoding of the same name from that
/// attribute gives way to it.
pub fn standard(a: &Attribute) -> bool {
    a.standard
}
impl Vendor {
    /// The standard properties one report carries under the device's own reading: every
    /// standard entry of the attribute by name, with its value or `None` when the report is no
    /// reading for it (the standard decoding of that name is dropped either way).
    pub fn standard_decode(
        &self,
        cluster: u16,
        attribute: u16,
        value: &Value,
    ) -> Vec<(&'static str, Option<Value>)> {
        self.attributes()
            .iter()
            .filter(|a| standard(a) && a.read && a.cluster == cluster && a.attribute == attribute)
            .map(|a| (a.name.get(), a.decode(value)))
            .collect()
    }
    /// The writable standard property of a cluster the device takes with its own values
    /// (Acova's system modes), which a standard action writing that property sends instead.
    pub fn redefined(&self, cluster: u16, property: &str) -> Option<&'static Attribute> {
        self.attributes().iter().find(|a| {
            a.standard
                && matches!(a.conv, Conv::Lookup(_))
                && a.write
                && a.cluster == cluster
                && a.name == property
        })
    }
}
/// The write of a standard action's argument through the device's own values for that
/// property ([`Vendor::redefined`]): the same generic attribute write the standard action
/// prepares, with the device's raw value.
pub fn standard_write(a: &Attribute, arguments: &Value) -> Result<Value> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    ensure!(
        object.len() == 1 && object.contains_key(a.name.get()),
        "set exactly {}",
        a.name
    );
    let value = a
        .encode(&object[a.name.get()])
        .with_context(|| format!("invalid {}", a.name))?;
    let bytes = crate::zcl_types::encode(a.kind.into(), &value)?;
    Ok(
        json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
        "manufacturer":a.manufacturer,"value":value,"value_hex":hex::encode(bytes)}),
    )
}
/// Local time in seconds since 2000-01-01 (the Zigbee epoch), from a Unix time and the local
/// offset from UTC in seconds, as Sinopé thermostats display it.
pub fn local_seconds_since_2000(unix: i64, offset: i64) -> u32 {
    const ZIGBEE_EPOCH: i64 = 946_684_800;
    u32::try_from((unix + offset - ZIGBEE_EPOCH).max(0)).unwrap_or(u32::MAX)
}
/// Cluster 0xE000 command 0xFB: one inching record of a Tuya switch.
const INCHING_COMMAND: u8 = 0xfb;
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
/// Three bytes as four base64 characters.
fn base64_record(bytes: [u8; 3]) -> String {
    let n = u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
    (0..4)
        .rev()
        .map(|i| char::from(BASE64[((n >> (6 * i)) & 0x3f) as usize]))
        .collect()
}
/// Four base64 characters as three bytes.
fn base64_bytes(text: &[u8]) -> Option<[u8; 3]> {
    if text.len() != 4 {
        return None;
    }
    let mut n = 0u32;
    for c in text {
        n = (n << 6) | BASE64.iter().position(|b| b == c)? as u32;
    }
    let [_, a, b, c] = n.to_be_bytes();
    Some([a, b, c])
}
/// The endpoint (1-8) an inching record's state byte names: 1 for 0 and 1, n for 2^(n-1)
/// plus the enable bit.
fn inching_endpoint(state: u8) -> u8 {
    if state <= 1 {
        1
    } else {
        8 - state.leading_zeros() as u8
    }
}
/// The endpoint of one four-character inching record, as a device keeping one record per
/// endpoint replaces it.
pub fn inching_record_endpoint(record: &[u8]) -> Option<u8> {
    base64_bytes(record).map(|[state, ..]| inching_endpoint(state))
}
/// One endpoint's inching record in the device's text: (enabled, seconds).
fn inching_record(raw: &Value, index: u8) -> Option<(bool, u16)> {
    raw.as_str()?
        .as_bytes()
        .chunks(4)
        .filter_map(base64_bytes)
        .find_map(|[state, high, low]| {
            (inching_endpoint(state) == index)
                .then(|| (state % 2 == 1, u16::from_be_bytes([high, low])))
        })
}
/// Tuya inching settings written at once: one three-byte record per endpoint they name, sent
/// together in command 0xFB as upstream sends its `inching_control_set` composite. An endpoint
/// given only its flag takes its observed time (a flag is not sent with a guessed time), and one
/// given only its time its observed flag, or inching off before the device reported it.
fn tuya_inching(
    settings: &[&Attribute],
    object: &Map<String, Value>,
    observed: &dyn Fn(&str) -> Option<Value>,
) -> Result<Value> {
    let mut endpoints: Vec<u8> = settings
        .iter()
        .filter_map(|a| match a.conv {
            Conv::Inching(index, _) => Some(index),
            _ => None,
        })
        .collect();
    endpoints.sort_unstable();
    endpoints.dedup();
    let mut text = String::new();
    for index in endpoints {
        let control = format!("inching_control_{index}");
        let time = format!("inching_time_{index}");
        let enabled = match object.get(&control) {
            Some(v) => match v.as_str() {
                Some("ENABLE") => true,
                Some("DISABLE") => false,
                _ => bail!("invalid {control}: ENABLE or DISABLE required"),
            },
            None => {
                observed(&control).and_then(|v| v.as_str().map(|s| s == "ENABLE")) == Some(true)
            }
        };
        let seconds = match object.get(&time) {
            Some(v) => crate::json_numbers::integer(v)
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| *n >= 1)
                .with_context(|| format!("invalid {time}: 1 to 65535 seconds required"))?,
            None => observed(&time)
                .and_then(|v| v.as_u64())
                .and_then(|v| u16::try_from(v).ok())
                .filter(|v| *v >= 1)
                .with_context(|| {
                    format!("invalid {control}: {time} is not known; set or read it first")
                })?,
        };
        let state = (if index <= 1 {
            0
        } else {
            1u8 << (index - 1).min(7)
        }) + u8::from(enabled);
        let [high, low] = seconds.to_be_bytes();
        text.push_str(&base64_record([state, high, low]));
    }
    let a = settings[0];
    Ok(
        json!({"op":"zcl.command","cluster":a.cluster,"command":INCHING_COMMAND,"manufacturer":a.manufacturer,
        "endpoint":a.endpoint,"value":Value::Object(object.clone()),"payload_hex":hex::encode(text.as_bytes())}),
    )
}
/// eWeLink protocol data subcommand and length of an inching setting.
const EWELINK_INCHING: [u8; 4] = [0x01, 0x17, 0x07, 0x80];
const EWELINK_PROTOCOL_DATA: u8 = 0x01;
/// A SONOFF channel's inching: its flag, time and mode in one eWeLink protocol command
/// (sonoff.ts `inchingControlSet`): the subcommand header, a mode byte (0x80 enabled, 0x01
/// switching on after the time), the channel, the time in half seconds (little endian), two
/// reserved bytes and the XOR of the bytes before. The device does not report it, so the three
/// fields of one channel are written together.
fn ewelink_inching(settings: &[&Attribute], object: &Map<String, Value>) -> Result<Value> {
    let fields = settings
        .iter()
        .map(|a| match a.conv {
            Conv::Ewelink(field, channel, max) => Ok((a, field, channel, max)),
            _ => bail!("{} is written on its own", a.name),
        })
        .collect::<Result<Vec<_>>>()?;
    let (first, _, channel, max) = fields[0];
    ensure!(
        fields.iter().all(|(_, _, c, _)| *c == channel)
            && [EWELINK_CONTROL, EWELINK_TIME, EWELINK_MODE]
                .iter()
                .all(|f| fields.iter().filter(|(_, field, ..)| field == f).count() == 1),
        "set one channel's inching_control, inching_time and inching_mode together"
    );
    let value = |field: u8| {
        let (a, ..) = fields.iter().find(|(_, f, ..)| *f == field).unwrap();
        (a.name.get(), &object[a.name.get()])
    };
    let (name, control) = value(EWELINK_CONTROL);
    let enabled = match control.as_str() {
        Some("ENABLE") => true,
        Some("DISABLE") => false,
        _ => bail!("invalid {name}: ENABLE or DISABLE required"),
    };
    let (name, mode) = value(EWELINK_MODE);
    let on = match mode.as_str() {
        Some("ON") => true,
        Some("OFF") => false,
        _ => bail!("invalid {name}: ON or OFF required"),
    };
    let (name, time) = value(EWELINK_TIME);
    let halves = time
        .as_f64()
        .filter(|t| t.is_finite())
        .map(|t| (t * 2.0).round())
        .filter(|h| *h >= 1.0 && *h <= f64::from(max))
        .with_context(|| {
            format!(
                "invalid {name}: 0.5 to {} seconds required",
                f64::from(max) / 2.0
            )
        })? as u16;
    let mut payload = EWELINK_INCHING.to_vec();
    payload.push((u8::from(enabled) << 7) | u8::from(on));
    payload.push(channel);
    payload.extend(halves.to_le_bytes());
    payload.extend([0, 0]);
    payload.push(payload.iter().fold(0, |x, b| x ^ b));
    Ok(
        json!({"op":"zcl.command","cluster":first.cluster,"command":EWELINK_PROTOCOL_DATA,"manufacturer":first.manufacturer,
        "endpoint":first.endpoint,"value":Value::Object(object.clone()),"payload_hex":hex::encode(payload)}),
    )
}
/// The number a command setting sends for a value.
fn command_value(c: &Command, value: &Value) -> Result<u64> {
    if !c.values.is_empty() {
        let name = match value {
            Value::Bool(true) => "true",
            Value::Bool(false) => "false",
            Value::String(s) => s.as_str(),
            _ => bail!("a named value required"),
        };
        let raw = c
            .values
            .iter()
            .find(|(n, _)| *n == name)
            .with_context(|| format!("unknown value {name}"))?
            .1;
        return u64::try_from(raw).context("negative command value");
    }
    let max = command_maximum(c);
    crate::json_numbers::integer(value)
        .and_then(|n| u64::try_from(n).ok())
        .filter(|n| *n <= max)
        .with_context(|| format!("integer from 0 to {max} required"))
}
fn command_maximum(c: &Command) -> u64 {
    match c.maximum {
        0 => u64::MAX >> (64 - 8 * u32::from(c.width.clamp(1, 8))),
        max => max.into(),
    }
}
/// Typed reading and writing of one imported manufacturer attribute.
pub trait AttributeExt {
    fn schema(&self) -> Value;
    fn decode(&self, raw: &Value) -> Option<Value>;
    fn encode(&self, value: &Value) -> Result<Value>;
}
impl AttributeExt for Attribute {
    fn schema(&self) -> Value {
        match self.conv {
            Conv::Numeric(_) | Conv::Metered => json!({"type":"number"}),
            Conv::Binary((on, _), _) if matches!(on.get(), "true" | "false") => {
                json!({"type":"boolean"})
            }
            Conv::Binary((on, _), (off, _)) => json!({"type":"string","enum":[on, off]}),
            Conv::Lookup(values) => {
                json!({"type":"string","enum":values.iter().map(|(n, _)| *n).collect::<Vec<_>>()})
            }
            Conv::Flags(_) => json!({"type":"string","maxLength":254}),
            Conv::Frames(..) => json!({"type":"boolean"}),
            Conv::Steps(options) => {
                json!({"type":"string","enum":options.iter().map(|(n, ..)| *n).collect::<Vec<_>>()})
            }
            Conv::Bits(_, width) => {
                json!({"type":"integer","minimum":0,"maximum":(1u64 << (8 * u32::from(width))) - 1})
            }
            Conv::Reach(_, width, step) => {
                json!({"type":"number","minimum":0,"maximum":f64::from(width) * 8.0 * step})
            }
            Conv::Clock(_) => json!({"type":"string","minLength":3,"maxLength":5}),
            Conv::Colors(max) => {
                json!({"type":"string","minLength":7,"maxLength":usize::from(max) * 8 - 1})
            }
            Conv::Segments(_) | Conv::Strip(false) => {
                json!({"type":"string","minLength":9,"maxLength":254})
            }
            Conv::Strip(true) => json!({"type":"string","maxLength":254}),
            Conv::Bath(field) => match field {
                0 => json!({"type":"number","minimum":16,"maximum":45}),
                1 => json!({"type":"number"}),
                2 => json!({"type":"string","enum":["off","warm","dry","fan_only","exhaust"]}),
                3 => json!({"type":"string","enum":["off","heat","dry","fan_only"]}),
                4 => json!({"type":"string","enum":["idle","heat","fan_only"]}),
                5 => json!({"type":"boolean"}),
                6 => json!({"type":"string","enum":["low","medium","high"]}),
                _ => json!({"type":"string","enum":["off","on"]}),
            },
            Conv::Minutes(_) => json!({"type":"string","minLength":3,"maxLength":5}),
            Conv::Message(_, MESSAGE_SCHEDULE, _) => json!({"type":"string","maxLength":254}),
            Conv::Message(_, _, values) if !values.is_empty() => {
                json!({"type":"string","enum":values.iter().map(|(n, _)| *n).collect::<Vec<_>>()})
            }
            Conv::Message(..) => json!({"type":"integer","minimum":0,"maximum":u32::MAX}),
            Conv::Label(false) => json!({"type":"integer","minimum":1,"maximum":11}),
            Conv::Label(true) => json!({"type":"string","maxLength":32}),
            Conv::Running => json!({"type":"string","enum":["heat","idle"]}),
            Conv::AtLeast(_, on, _) if matches!(on.get(), "true" | "false") => {
                json!({"type":"boolean"})
            }
            Conv::AtLeast(_, on, off) => json!({"type":"string","enum":[on.get(), off.get()]}),
            Conv::Sentinel(_, _, name) => {
                json!({"oneOf":[{"type":"number"},{"type":"string","enum":[name.get()]}]})
            }
            Conv::Rgb => json!({"type":"string","minLength":7,"maxLength":7}),
            Conv::Press => json!({"type":"null"}),
            Conv::DayTime => json!({"type":"string","minLength":4,"maxLength":5}),
            Conv::LocalTime => {
                json!({"oneOf":[{"type":"integer","minimum":0,"maximum":u32::MAX},{"type":"string","enum":["","now"]}]})
            }
            Conv::Frame(field) => match field {
                0 => json!({"type":"string","enum":["internal","external"]}),
                1 => json!({"type":"number","minimum":-100,"maximum":100}),
                2 => json!({"type":"number","minimum":0,"maximum":100}),
                3 => json!({"type":"string","enum":["ON","OFF"]}),
                4 => json!({"type":"string","enum":["off","heat","cool","auto"]}),
                5 => json!({"type":"number","minimum":5,"maximum":30}),
                6 => json!({"type":"string","enum":["auto","low","medium","high"]}),
                7 => json!({"type":"integer","minimum":0,"maximum":9}),
                8 | 10 => json!({"type":"string","enum":["internal","external"]}),
                11 => json!({"type":"string","maxLength":64}),
                _ => json!({"type":"number","minimum":-40,"maximum":125}),
            },
            Conv::Ntc(false) => json!({"type":"integer","minimum":1,"maximum":999}),
            Conv::Ntc(true) => json!({"type":"integer","minimum":1000,"maximum":9999}),
            Conv::Purifier(field) => match field {
                PURIFIER_STATE => json!({"type":"string","enum":["ON","OFF"]}),
                PURIFIER_SPEED => json!({"type":"number","minimum":0,"maximum":9}),
                PURIFIER_QUALITY => json!({"type":"string","enum":AIR_QUALITY}),
                PURIFIER_FILTER => json!({"type":"boolean"}),
                _ => json!({"type":"number","minimum":0}),
            },
            Conv::Command(c) if c.values.is_empty() => {
                json!({"type":"integer","minimum":0,"maximum":command_maximum(&c)})
            }
            Conv::Command(c) => {
                let names = c.values.iter().map(|(n, _)| n.get()).collect::<Vec<_>>();
                if names.iter().all(|n| matches!(*n, "true" | "false")) {
                    json!({"type":"boolean"})
                } else {
                    json!({"type":"string","enum":names})
                }
            }
            Conv::HighByte => json!({"type":"integer","minimum":0,"maximum":255}),
            Conv::Affine(_, _, minimum, maximum) => {
                json!({"type":"integer","minimum":minimum,"maximum":maximum})
            }
            Conv::Version(false) => json!({"type":"string","maxLength":254}),
            Conv::Version(true) => json!({"type":"integer","minimum":0}),
            Conv::Inching(_, false) => json!({"type":"string","enum":["ENABLE","DISABLE"]}),
            Conv::Inching(_, true) => json!({"type":"integer","minimum":1,"maximum":65535}),
            Conv::MaskBit(_, on, _) if matches!(on.get(), "true" | "false") => {
                json!({"type":"boolean"})
            }
            Conv::MaskBit(_, on, off) => json!({"type":"string","enum":[on.get(), off.get()]}),
            Conv::Ewelink(EWELINK_CONTROL, ..) => {
                json!({"type":"string","enum":["ENABLE","DISABLE"]})
            }
            Conv::Ewelink(EWELINK_MODE, ..) => json!({"type":"string","enum":["ON","OFF"]}),
            Conv::Ewelink(_, _, max) => {
                json!({"type":"number","minimum":0.5,"maximum":f64::from(max) / 2.0,"multipleOf":0.5})
            }
        }
    }
    fn decode(&self, raw: &Value) -> Option<Value> {
        // A write-only setting decodes no report.
        if !self.read {
            return None;
        }
        match self.conv {
            Conv::Frames(..) | Conv::Colors(_) | Conv::Segments(_) | Conv::Strip(_) => return None,
            Conv::Bath(field) => return bath_field(field, packed(raw)?),
            Conv::Message(code, width, values) => {
                return message_value(code, width, values.get(), &tlv_bytes(raw)?);
            }
            Conv::Frame(0) => {
                return match raw.as_u64()? {
                    0 | 1 => Some(json!("internal")),
                    2 | 3 => Some(json!("external")),
                    _ => None,
                };
            }
            Conv::Frame(8) => {
                return match raw.as_u64()? {
                    0 => Some(json!("internal")),
                    1 => Some(json!("external")),
                    _ => None,
                };
            }
            Conv::Frame(9) => return None,
            Conv::Frame(10) => {
                return match raw.as_u64()? {
                    0 => Some(json!("internal")),
                    1 | 2 => Some(json!("external")),
                    _ => None,
                };
            }
            Conv::Frame(11) => return e1_schedule_text(&tlv_bytes(raw)?).map(|s| json!(s)),
            Conv::Frame(field) => return pmtsd_field(field, &tlv_bytes(raw)?),
            Conv::Running => {
                let position = raw.as_f64().filter(|p| p.is_finite() && *p >= 0.0)?;
                return Some(json!(if position > 0.0 { "heat" } else { "idle" }));
            }
            Conv::Sentinel(scale, raw_name, name) => {
                let n = raw.as_f64().filter(|n| n.is_finite())?;
                if n == raw_name as f64 {
                    return Some(json!(name.get()));
                }
                let v = n / scale;
                return Some(json!(match self.precision {
                    Some(p) => {
                        let factor = 10f64.powi(p.into());
                        (v * factor).round() / factor
                    }
                    None => v,
                }));
            }
            Conv::DayTime => {
                // Upstream formats the seconds as a time of day (`toISOString`), so whole days
                // wrap.
                let seconds = raw.as_u64()? % 86_400;
                return Some(json!(format!(
                    "{:02}:{:02}",
                    seconds / 3600,
                    seconds % 3600 / 60
                )));
            }
            // Write-only: nothing reports them; a press is the press component's.
            Conv::Rgb | Conv::LocalTime | Conv::Press => return None,
            Conv::AtLeast(threshold, on, off) => {
                let n = match raw {
                    Value::Bool(b) => f64::from(u8::from(*b)),
                    v => v.as_f64().filter(|n| n.is_finite())?,
                };
                return Some(match if n >= threshold { on.get() } else { off.get() } {
                    "true" => json!(true),
                    "false" => json!(false),
                    name => json!(name),
                });
            }
            Conv::Label(text) => {
                let bytes = tlv_bytes(raw)?;
                return if text {
                    std::str::from_utf8(bytes.get(1..)?).ok().map(|t| json!(t))
                } else {
                    bytes.first().map(|icon| json!(icon))
                };
            }
            Conv::Minutes(end) => {
                let window = u32::try_from(raw.as_u64()?).ok()?;
                let (start, finish) = (window & 0xffff, window >> 16);
                if start >= 1440 || finish >= 1440 {
                    return None;
                }
                let minutes = if end { finish } else { start };
                return Some(json!(format!("{:02}:{:02}", minutes / 60, minutes % 60)));
            }
            Conv::Ntc(false) => {
                let ohms = raw.as_f64().filter(|v| v.is_finite() && *v >= 0.0)?;
                return Some(json!(if ohms >= 1000.0 { ohms / 1000.0 } else { ohms }));
            }
            Conv::Ntc(true) => {
                let v = raw.as_f64().filter(|v| v.is_finite())?;
                if v.fract() == 0.0 {
                    return Some(json!(v));
                }
                return Some(json!((v as f32).to_bits() & 0xffff));
            }
            Conv::Purifier(field) => return purifier_field(field, raw.as_u64()?),
            Conv::Command(c) if !c.read => return None,
            Conv::HighByte => return Some(json!((raw.as_u64()? >> 8) & 0xff)),
            Conv::Affine(scale, offset, ..) => {
                let v = ((raw.as_f64()? - offset) / scale).round();
                return v.is_finite().then(|| json!(v as i64));
            }
            Conv::Version(digits) => {
                let bytes = tlv_bytes(raw).filter(|b| !b.is_empty())?;
                let parts = bytes.iter().map(u8::to_string).collect::<Vec<_>>();
                return Some(if digits {
                    json!(parts.concat().parse::<u64>().ok()?)
                } else {
                    json!(parts.join("."))
                });
            }
            Conv::Inching(index, time) => {
                let (enabled, seconds) = inching_record(raw, index)?;
                return Some(if time {
                    json!(seconds)
                } else {
                    json!(if enabled { "ENABLE" } else { "DISABLE" })
                });
            }
            Conv::Bits(prefix, width) => return Some(json!(mask(raw, prefix.get(), width)?)),
            Conv::MaskBit(bit, on, off) => {
                let set = raw.as_u64()? & (1u64 << bit.min(63)) != 0;
                return Some(match if set { on.get() } else { off.get() } {
                    "true" => json!(true),
                    "false" => json!(false),
                    name => json!(name),
                });
            }
            // Write-only: the device reports no inching.
            Conv::Ewelink(..) => return None,
            Conv::Reach(prefix, width, step) => {
                // The highest set zone bounds the covered distance.
                let zones = 64 - mask(raw, prefix.get(), width)?.leading_zeros();
                return Some(json!(f64::from(zones) * step));
            }
            Conv::Clock(end) => {
                let [start_hour, start_minute, end_hour, end_minute] =
                    u32::try_from(raw.as_u64()?).ok()?.to_le_bytes();
                if start_hour > 23 || end_hour > 23 || start_minute > 59 || end_minute > 59 {
                    return None;
                }
                let (hour, minute) = if end {
                    (end_hour, end_minute)
                } else {
                    (start_hour, start_minute)
                };
                return Some(json!(format!("{hour:02}:{minute:02}")));
            }
            _ => {}
        }
        let n = match raw {
            Value::Bool(b) => f64::from(u8::from(*b)),
            Value::String(s) => s.parse().ok()?,
            v => v.as_f64()?,
        };
        Some(match self.conv {
            // The meter's factors scale it where the reading is observed.
            Conv::Metered => json!(n),
            Conv::Numeric(scale) => {
                let v = n / scale;
                json!(match self.precision {
                    Some(p) => {
                        let factor = 10f64.powi(p.into());
                        (v * factor).round() / factor
                    }
                    None => v,
                })
            }
            Conv::Binary((on, on_value), (off, _)) => {
                // Upstream reads every value other than "on" as "off".
                let state = if n == on_value as f64 { on } else { off };
                match state.get() {
                    "true" => json!(true),
                    "false" => json!(false),
                    s => json!(s),
                }
            }
            Conv::Lookup(values) => json!(values.iter().find(|(_, v)| *v as f64 == n)?.0),
            // A reported command setting: its named value, or the number.
            Conv::Command(c) if c.values.is_empty() => json!(n),
            Conv::Command(c) => match c.values.iter().find(|(_, v)| *v as f64 == n)?.0.get() {
                "true" => json!(true),
                "false" => json!(false),
                name => json!(name),
            },
            Conv::Steps(options) => json!(
                options
                    .iter()
                    .find(|(_, read, _)| read.is_some_and(|v| v as f64 == n))?
                    .0
            ),
            Conv::Flags(bits) => {
                let raw = n as u64;
                let set: Vec<_> = bits
                    .iter()
                    .filter(|(bit, _)| raw & (1 << bit) != 0)
                    .map(|(_, name)| *name)
                    .collect();
                json!(if set.is_empty() {
                    "normal".to_owned()
                } else {
                    set.join(" | ")
                })
            }
            Conv::Frames(..)
            | Conv::Bits(..)
            | Conv::Reach(..)
            | Conv::Clock(_)
            | Conv::Colors(_)
            | Conv::Segments(_)
            | Conv::Strip(_)
            | Conv::Bath(_)
            | Conv::Minutes(_)
            | Conv::Message(..)
            | Conv::Label(_)
            | Conv::Frame(_)
            | Conv::Running
            | Conv::AtLeast(..)
            | Conv::Sentinel(..)
            | Conv::Rgb
            | Conv::LocalTime
            | Conv::Press
            | Conv::DayTime
            | Conv::Ntc(_)
            | Conv::Purifier(_)
            | Conv::HighByte
            | Conv::Affine(..)
            | Conv::Version(_)
            | Conv::Inching(..)
            | Conv::MaskBit(..)
            | Conv::Ewelink(..) => {
                unreachable!("decoded above")
            }
        })
    }
    fn encode(&self, value: &Value) -> Result<Value> {
        Ok(match self.conv {
            Conv::Numeric(scale) => {
                let v = value
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .context("number required")?
                    * scale;
                if matches!(self.kind, 0x38..=0x3a) {
                    json!(v)
                } else if self.kind == 0x10 {
                    json!(v.round() != 0.0)
                } else {
                    json!(v.round() as i64)
                }
            }
            Conv::Binary((on, on_value), (off, off_value)) => {
                let name = match value {
                    Value::Bool(true) => "true",
                    Value::Bool(false) => "false",
                    Value::String(s) => s.as_str(),
                    _ => bail!("on/off value required"),
                };
                let raw = if name == on {
                    on_value
                } else if name == off {
                    off_value
                } else {
                    bail!("expected {on} or {off}")
                };
                if self.kind == 0x10 {
                    json!(raw != 0)
                } else {
                    json!(raw)
                }
            }
            Conv::Lookup(values) => {
                let name = value.as_str().context("name required")?;
                let raw = values
                    .iter()
                    .find(|(n, _)| *n == name)
                    .with_context(|| format!("unknown value {name}"))?
                    .1;
                // Boolean attributes take their lookup value as a boolean (upstream writes the
                // number with the BOOLEAN type).
                if self.kind == 0x10 {
                    json!(raw != 0)
                } else {
                    json!(raw)
                }
            }
            Conv::Flags(_) => bail!("status bitmaps are read-only"),
            Conv::Frames(..)
            | Conv::Steps(_)
            | Conv::Clock(_)
            | Conv::Segments(_)
            | Conv::Strip(_)
            | Conv::Bath(_)
            | Conv::Minutes(_)
            | Conv::Message(..)
            | Conv::Label(_)
            | Conv::Frame(_)
            | Conv::Command(_)
            | Conv::Inching(..)
            | Conv::MaskBit(..)
            | Conv::Ewelink(..) => {
                bail!("written through their own writes")
            }
            Conv::HighByte => {
                let n = crate::json_numbers::integer(value)
                    .and_then(|n| u8::try_from(n).ok())
                    .context("integer from 0 to 255 required")?;
                json!((u16::from(n) << 8) | 0xff)
            }
            Conv::Affine(scale, offset, minimum, maximum) => {
                let v = crate::json_numbers::integer(value)
                    .filter(|n| (i128::from(minimum)..=i128::from(maximum)).contains(n))
                    .with_context(|| format!("integer from {minimum} to {maximum} required"))?;
                json!((offset + v as f64 * scale).round() as i64)
            }
            Conv::Running | Conv::AtLeast(..) | Conv::Version(_) | Conv::Press | Conv::Metered => {
                bail!("read-only")
            }
            Conv::Sentinel(scale, raw, name) => {
                if value.as_str() == Some(name.get()) {
                    json!(raw)
                } else {
                    let v = value
                        .as_f64()
                        .filter(|v| v.is_finite())
                        .with_context(|| format!("number or {name} required"))?;
                    json!((v * scale).round() as i64)
                }
            }
            Conv::DayTime => {
                let (hour, minute) = clock(value).context("time required as HH:MM")?;
                json!(u32::from(hour) * 3600 + u32::from(minute) * 60)
            }
            Conv::Rgb => {
                let (r, g, b) = value
                    .as_str()
                    .and_then(rgb)
                    .context("colour required as #rrggbb")?;
                json!(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
            }
            Conv::LocalTime => match value {
                Value::String(s) if s.is_empty() || s == "now" => json!(local_seconds_since_2000(
                    chrono::Utc::now().timestamp(),
                    chrono::Local::now().offset().local_minus_utc().into()
                )),
                v => json!(
                    crate::json_numbers::integer(v)
                        .and_then(|n| u32::try_from(n).ok())
                        .context("seconds since 2000 or now required")?
                ),
            },
            // Upstream starts the fan in auto mode when it is switched on.
            Conv::Purifier(PURIFIER_STATE) => match value.as_str() {
                Some("ON") => json!(1),
                Some("OFF") => json!(0),
                _ => bail!("ON or OFF required"),
            },
            Conv::Purifier(_) => bail!("read-only"),
            Conv::Colors(max) => {
                let colors = value
                    .as_str()
                    .context("colours required")?
                    .split(',')
                    .map(|c| rgb(c.trim()))
                    .collect::<Option<Vec<_>>>()
                    .context("colours required as #rrggbb separated by commas")?;
                ensure!(
                    (1..=usize::from(max)).contains(&colors.len()),
                    "1 to {max} colours required"
                );
                let mut bytes = vec![0, colors.len() as u8];
                for (r, g, b) in colors {
                    let (x, y) = xy(r, g, b);
                    bytes.extend(x.to_be_bytes());
                    bytes.extend(y.to_be_bytes());
                }
                json!({"hex":hex::encode(bytes)})
            }
            Conv::Ntc(false) => json!(
                crate::json_numbers::integer(value)
                    .filter(|v| (1..=999).contains(v))
                    .context("whole kΩ from 1 to 999 required")?
            ),
            Conv::Ntc(true) => {
                let beta = crate::json_numbers::integer(value)
                    .filter(|v| (1000..=9999).contains(v))
                    .context("beta from 1000 to 9999 required")? as u32;
                // The float closest to the beta whose low 16 bits are the beta, skipping whole
                // numbers, which the device reports after a power cycle.
                let float = (0x3f80u32..=0x47ff)
                    .map(|high| f32::from_bits((high << 16) | beta))
                    .filter(|f| f.fract() != 0.0)
                    .min_by(|a, b| {
                        (f64::from(*a) - f64::from(beta))
                            .abs()
                            .total_cmp(&(f64::from(*b) - f64::from(beta)).abs())
                    })
                    .context("no float carries this beta")?;
                json!(f64::from(float))
            }
            Conv::Bits(prefix, width) => {
                let max = (1u64 << (8 * u32::from(width))) - 1;
                let n = crate::json_numbers::integer(value)
                    .and_then(|n| u64::try_from(n).ok())
                    .filter(|n| *n <= max)
                    .with_context(|| format!("integer from 0 to {max} required"))?;
                octets(prefix.get(), width, n)
            }
            Conv::Reach(prefix, width, step) => {
                let zones = u32::from(width) * 8;
                let reach = f64::from(zones) * step;
                let v = value
                    .as_f64()
                    .filter(|v| v.is_finite() && (0.0..=reach).contains(v))
                    .with_context(|| format!("distance from 0 to {reach} required"))?;
                // Every zone up to the distance: a mask of its low bits.
                let covered = ((v / step).round() as u32).min(zones);
                let n = if covered == 0 {
                    0
                } else {
                    u64::MAX >> (64 - covered)
                };
                octets(prefix.get(), width, n)
            }
        })
    }
}
/// [`Conv::Purifier`] fields (see [`PURIFIER_FIELDS`]).
pub const PURIFIER_STATE: u8 = 0;
pub const PURIFIER_SPEED: u8 = 1;
pub const PURIFIER_PM25: u8 = 2;
pub const PURIFIER_QUALITY: u8 = 3;
pub const PURIFIER_FILTER: u8 = 4;
/// Air quality of the STARKVIND's PM2.5 reading on the EU air quality index scale, as
/// zigbee-herdsman-converters (ikea.ts `ikeaAirPurifier`) names it.
const AIR_QUALITY: [&str; 8] = [
    "excellent",
    "good",
    "moderate",
    "poor",
    "unhealthy",
    "hazardous",
    "out_of_range",
    "unknown",
];
/// Filter run time after which the filter needs replacing: six months in minutes.
const FILTER_LIFE_MINUTES: u64 = 259_200;
/// One STARKVIND value from its raw attribute (ikea.ts `ikeaAirPurifier`).
fn purifier_field(field: u8, raw: u64) -> Option<Value> {
    Some(match field {
        // Fan mode: 1 auto, 10-50 a speed; anything else is off.
        PURIFIER_STATE => json!(if raw == 1 || raw >= 10 { "ON" } else { "OFF" }),
        // Fan speed in the fan mode's units: 10 is speed 1, 50 speed 9, below 10 stopped.
        PURIFIER_SPEED => json!(if raw >= 10 {
            (raw as f64 - 5.0) / 5.0
        } else {
            0.0
        }),
        PURIFIER_PM25 if raw == 0xffff => Value::Null,
        PURIFIER_PM25 => json!(raw),
        PURIFIER_QUALITY => json!(match raw {
            0..=10 => "excellent",
            11..=20 => "good",
            21..=25 => "moderate",
            26..=50 => "poor",
            51..=75 => "unhealthy",
            76..=800 => "hazardous",
            801..=0xfffe => "out_of_range",
            _ => "unknown",
        }),
        PURIFIER_FILTER => json!(raw >= FILTER_LIFE_MINUTES),
        _ => return None,
    })
}
/// The gateway's Aqara hub address in the W100's thermostat-mode frame (lumi.ts `w100_mode`).
const HUB_MAC: [u8; 6] = [0x54, 0xef, 0x44, 0x80, 0x71, 0x1a];
/// The fictive sensor address the external sensor frames name (lumi.ts `lumiExternalSensor`).
const FICTIVE_SENSOR: [u8; 8] = [0x00, 0x15, 0x8d, 0x00, 0x01, 0x9d, 0x1b, 0x98];
/// The P, M, T, S and D values in a W100 report: "P0_M1_T22.5_S0_D0" after the 08 44 marker.
fn pmtsd_values(bytes: &[u8]) -> Option<Vec<(char, String)>> {
    let marker = bytes.windows(2).position(|w| w == [0x08, 0x44])?;
    let len = usize::from(*bytes.get(marker + 2)?);
    let text = std::str::from_utf8(bytes.get(marker + 3..marker + 3 + len)?).ok()?;
    // Device text: a field may start with any character, so split at a character boundary.
    Some(
        text.split('_')
            .filter_map(|p| {
                let mut chars = p.chars();
                let key = chars.next().filter(char::is_ascii)?;
                let value = chars.as_str();
                (!value.is_empty()).then(|| (key.to_ascii_lowercase(), value.to_owned()))
            })
            .collect(),
    )
}
const PMTSD_MODES: [&str; 3] = ["cool", "heat", "auto"];
const PMTSD_FANS: [&str; 4] = ["auto", "low", "medium", "high"];
/// One W100 thermostat field from a report of its PMTSD values (`None` when it lacks it).
fn pmtsd_field(field: u8, bytes: &[u8]) -> Option<Value> {
    let values = pmtsd_values(bytes)?;
    let get = |key: char| {
        values
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
    };
    match field {
        4 => match (get('p')?, get('m')) {
            ("1", _) => Some(json!("off")),
            (_, Some(m)) => PMTSD_MODES.get(m.parse::<usize>().ok()?).map(|m| json!(m)),
            _ => None,
        },
        5 => get('t')?
            .parse::<f64>()
            .ok()
            .filter(|t| t.is_finite())
            .map(|t| json!(t)),
        6 => PMTSD_FANS
            .get(get('s')?.parse::<usize>().ok()?)
            .map(|f| json!(f)),
        7 => get('d')?.parse::<u8>().ok().map(|d| json!(d)),
        _ => None,
    }
}
/// The header of a framed hub message: counter, integrity byte (the header sums to 0 mod
/// 256), action, octet-string type and length.
fn hub_header(counter: u8, len: u8, action: u8) -> Vec<u8> {
    let head = [0xaa, 0x71, len + 3, 0x44, counter];
    let sum = head.iter().fold(0u8, |s, b| s.wrapping_add(*b));
    let mut out = head.to_vec();
    out.extend([0u8.wrapping_sub(sum), action, 0x41, len]);
    out
}
/// The framed 0xFFF2 writes of an external-sensor or W100 setting. `ieee` is the device's
/// address ("0x..."); other values come from the device's observed state.
fn frame_writes(
    field: u8,
    value: &Value,
    ieee: &str,
    observed: &dyn Fn(&str) -> Option<Value>,
) -> Result<Vec<Vec<u8>>> {
    let device = u64::from_str_radix(ieee.trim_start_matches("0x"), 16)
        .context("device address unknown")?
        .to_be_bytes();
    let text = value.as_str().unwrap_or_default();
    Ok(match field {
        0 => {
            let external = match text {
                "external" => true,
                "internal" => false,
                _ => bail!("internal or external required"),
            };
            let timestamp = (chrono::Utc::now().timestamp() as u32).to_be_bytes();
            [(0x12u8, 0x15u8, 0x02u8, 0x65u8), (0x13, 0x14, 0x01, 0x63)]
                .iter()
                .map(|&(counter, kind, channel, tail)| {
                    let mut params = timestamp.to_vec();
                    params.push(kind);
                    params.extend(device);
                    if external {
                        // The fictive sensor's temperature (1) or humidity (2) channel.
                        params.extend(FICTIVE_SENSOR);
                        params.extend([
                            0x00, channel, 0x00, 0x55, 0x15, 0x0a, 0x01, 0x00, 0x00, 0x01, 0x06,
                        ]);
                        params.extend(if channel == 1 {
                            [0xe6, 0xb8, 0xa9, 0xe5, 0xba, 0xa6]
                        } else {
                            [0xe6, 0xb9, 0xbf, 0xe5, 0xba, 0xa6]
                        });
                        params.extend([
                            0,
                            0,
                            0,
                            0,
                            0,
                            0x01,
                            0x02,
                            if channel == 1 { 0x07 } else { 0x08 },
                            tail,
                        ]);
                    } else {
                        params.extend([0; 12]);
                    }
                    let mut frame = hub_header(
                        counter,
                        params.len() as u8,
                        if external { 0x02 } else { 0x04 },
                    );
                    frame.extend(params);
                    frame
                })
                .collect()
        }
        1 | 2 => {
            ensure!(
                observed("sensor")
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .as_deref()
                    == Some("external"),
                "the display must use the external sensor first"
            );
            let v = value
                .as_f64()
                .filter(|v| v.is_finite())
                .context("number required")?;
            let mut params = FICTIVE_SENSOR.to_vec();
            params.extend([0x00, field, 0x00, 0x55]);
            params.extend(((v * 100.0).round() as f32).to_be_bytes());
            let mut frame = hub_header(0x12, params.len() as u8, 0x05);
            frame.extend(params);
            vec![frame]
        }
        3 => {
            let random = || rand::random::<u8>();
            match text {
                "ON" => {
                    let mut frame = vec![0xaa, 0x71, 0x32, 0x44, random(), random()];
                    frame.extend([0x02, 0x41, 0x2f, 0x68, 0x91, random(), random(), 0x18]);
                    frame.extend(device);
                    frame.extend([0x00, 0x00]);
                    frame.extend(HUB_MAC);
                    frame.extend(hex::decode(
                        "08000844150a0109e7a9bae8b083e58a9f000000000001012a40",
                    )?);
                    vec![frame]
                }
                "OFF" => {
                    let mut frame = vec![
                        0xaa, 0x71, 0x1c, 0x44, 0x69, 0x1c, 0x04, 0x41, 0x19, 0x68, 0x91,
                    ];
                    frame.extend([random(), random(), 0x18]);
                    frame.extend(device);
                    frame.resize(34, 0);
                    vec![frame]
                }
                _ => bail!("ON or OFF required"),
            }
        }
        4..=7 => {
            // The whole desired state: the written field and the others as observed.
            let known = |name: &str| observed(name);
            let mode = |name: &str| known(name).and_then(|v| v.as_str().map(str::to_owned));
            let mut system = mode("system_mode").unwrap_or_else(|| "off".into());
            let mut setpoint = known("occupied_heating_setpoint")
                .and_then(|v| v.as_f64())
                .unwrap_or(15.0);
            let mut fan = mode("fan_mode").unwrap_or_else(|| "auto".into());
            let mut unused = known("unused").and_then(|v| v.as_u64()).unwrap_or(0);
            let last_mode = PMTSD_MODES.iter().position(|m| *m == system).unwrap_or(0);
            match field {
                4 => {
                    ensure!(
                        text == "off" || PMTSD_MODES.contains(&text),
                        "off, heat, cool or auto required"
                    );
                    system = text.into();
                }
                5 => {
                    setpoint = value
                        .as_f64()
                        .filter(|t| (5.0..=30.0).contains(t))
                        .context("setpoint from 5 to 30 required")?;
                }
                6 => {
                    ensure!(
                        PMTSD_FANS.contains(&text),
                        "auto, low, medium or high required"
                    );
                    fan = text.into();
                }
                _ => {
                    unused = value
                        .as_u64()
                        .filter(|d| *d <= 9)
                        .context("0 to 9 required")?
                }
            }
            let power = u8::from(system == "off");
            let m = PMTSD_MODES
                .iter()
                .position(|m| *m == system)
                .unwrap_or(last_mode);
            let s = PMTSD_FANS.iter().position(|f| *f == fan).unwrap_or(0);
            let pmtsd = format!("P{power}_M{m}_T{setpoint}_S{s}_D{unused}");
            let mut frame = vec![
                0xaa,
                0x71,
                0x1f,
                0x44,
                rand::random(),
                0x00,
                0x05,
                0x41,
                0x1c,
                0x00,
                0x00,
                0x54,
                0xef,
                0x44,
                0x80,
                0x71,
                0x1a,
                0x08,
                0x00,
                0x08,
                0x44,
            ];
            frame.push(pmtsd.len() as u8);
            frame.extend(pmtsd.as_bytes());
            vec![frame]
        }
        10 => {
            let external = match text {
                "external" => true,
                "internal" => false,
                _ => bail!("internal or external required"),
            };
            let timestamp = (chrono::Utc::now().timestamp() as u32).to_be_bytes();
            // Temperature (0x3D04) and availability (0x3D05) channels; unbinding names them
            // in the other order.
            let channels: [(u8, u8, &str); 2] = if external {
                [
                    (
                        0x12,
                        0x04,
                        "00010055 130a0200006404cec2b6c80000000000013d6465",
                    ),
                    (
                        0x13,
                        0x05,
                        "080007fd 160a020ac9e8b1b8d4dacfdfc0eb00000000 00013d0465",
                    ),
                ]
            } else {
                [(0x12, 0x05, ""), (0x13, 0x04, "")]
            };
            channels
                .iter()
                .map(|&(counter, channel, tail)| {
                    let mut params = timestamp.to_vec();
                    params.extend([0x3d, channel]);
                    params.extend(device);
                    if external {
                        params.extend(FICTIVE_SENSOR);
                        params.extend(hex::decode(tail.replace(' ', ""))?);
                    } else {
                        params.extend([0; 12]);
                    }
                    let mut frame = hub_header(
                        counter,
                        params.len() as u8,
                        if external { 0x02 } else { 0x04 },
                    );
                    frame.extend(params);
                    Ok(frame)
                })
                .collect::<Result<_>>()?
        }
        _ => bail!("unknown setting"),
    })
}
const E1_DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
/// The E1 radiator valve's schedule (lumi.ts `trv.encodeSchedule`): "mon,tue|8:00,24.0|..."
/// with days and four time/temperature changes, as 26 bytes: 0x04, the day bits (Monday bit
/// 1 to Sunday bit 7), then per change the minutes (BE, bit 15 when past midnight), two zero
/// bytes and the temperature in centidegrees (BE). Changes are 5-30 °C, at least an hour
/// apart and span at most a day.
fn e1_schedule_bytes(text: &str) -> Result<Vec<u8>> {
    let mut parts = text.split('|');
    let days = parts.next().unwrap_or_default();
    let mut out = vec![0u8; 26];
    out[0] = 0x04;
    for day in days.split(',').map(str::trim).filter(|d| !d.is_empty()) {
        let index = E1_DAYS
            .iter()
            .position(|d| *d == day)
            .with_context(|| format!("unknown day {day}"))?;
        out[1] |= 1 << (index + 1);
    }
    let events = parts
        .map(|event| {
            let (time, temperature) = event
                .split_once(',')
                .context("changes are time,temperature")?;
            let (h, m) = time
                .trim()
                .split_once(':')
                .and_then(|(h, m)| Some((h.parse::<u16>().ok()?, m.parse::<u16>().ok()?)))
                .filter(|(h, m)| *h < 24 && *m < 60)
                .with_context(|| format!("invalid time {time}"))?;
            let temperature = temperature
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|t| (5.0..=30.0).contains(t))
                .context("temperatures are 5 to 30 °C")?;
            Ok((h * 60 + m, temperature))
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(events.len() == 4, "four time,temperature changes required");
    let mut total = 0;
    for (i, (time, temperature)) in events.iter().enumerate() {
        let mut minutes = *time;
        if i > 0 {
            let previous = events[i - 1].0;
            let next_day = *time < previous;
            let duration = if next_day {
                1440 - previous + time
            } else {
                time - previous
            };
            ensure!(duration >= 60, "changes must be at least an hour apart");
            total += duration;
            if next_day {
                minutes |= 0x8000;
            }
        }
        let at = 2 + i * 6;
        out[at..at + 2].copy_from_slice(&minutes.to_be_bytes());
        out[at + 4..at + 6].copy_from_slice(&((temperature * 100.0).round() as u16).to_be_bytes());
    }
    ensure!(total <= 1440, "the changes must span at most a day");
    Ok(out)
}
/// The schedule text of a reported E1 schedule (empty right after pairing: nothing).
fn e1_schedule_text(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 26 {
        return None;
    }
    let days: Vec<_> = (0..7)
        .filter(|i| bytes[1] >> (i + 1) & 1 == 1)
        .map(|i| E1_DAYS[i])
        .collect();
    let mut text = days.join(",");
    for i in 0..4 {
        let at = 2 + i * 6;
        let minutes = u16::from_be_bytes([bytes[at], bytes[at + 1]]) & 0x7fff;
        let temperature = f64::from(u16::from_be_bytes([bytes[at + 4], bytes[at + 5]])) / 100.0;
        let temperature = if temperature.fract() == 0.0 {
            format!("{temperature:.1}")
        } else {
            temperature.to_string()
        };
        text.push_str(&format!(
            "|{}:{:02},{temperature}",
            minutes / 60,
            minutes % 60
        ));
    }
    Some(text)
}
/// The W600 sensor-binding channels: slot, marker and descriptor (temperature, then the
/// availability channel that tells the W600 the external sensor is present).
const W600_CHANNELS: [(u8, [u8; 4], &str); 2] = [
    (
        0x14,
        [0x00, 0x01, 0x00, 0x55],
        "150a01000001 06e6b8a9e5baa60000000000010107 65",
    ),
    (
        0x17,
        [0x08, 0x00, 0x07, 0xfd],
        "150a0109e8aebee5a487e59ca8 000000000001010365",
    ),
];
/// Sensor-binding frame counter; the W600 needs only that frames differ.
static W600_COUNTER: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0x12);
fn w600_frame(action: u8, body: &[u8]) -> Vec<u8> {
    let counter = W600_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut frame = hub_header(counter, body.len() as u8, action);
    frame.extend(body);
    frame
}
/// The W600 temperature source writes: binding frames for both channels (action 2) and the
/// source (0xFCC0 0x0280 = 1) for external; the source (0) and unbinding frames (action 4)
/// for internal. Each write: (attribute, ZCL type, wire bytes).
fn w600_source_writes(external: bool, ieee: &str) -> Result<Vec<(u16, u8, Vec<u8>)>> {
    let device = u64::from_str_radix(ieee.trim_start_matches("0x"), 16)
        .context("device address unknown")?
        .to_be_bytes();
    let time = (chrono::Utc::now().timestamp() as u32).to_be_bytes();
    let mut frames = vec![];
    for (slot, marker, descriptor) in W600_CHANNELS {
        let mut body = time.to_vec();
        body.push(slot);
        body.extend(device);
        if external {
            body.extend(FICTIVE_SENSOR);
            body.extend(marker);
            body.extend(hex::decode(descriptor.replace(' ', ""))?);
        } else {
            body.extend([0; 12]);
        }
        let frame = w600_frame(if external { 2 } else { 4 }, &body);
        let mut wire = vec![frame.len() as u8];
        wire.extend(frame);
        frames.push((0xfff2, 0x41, wire));
    }
    let source = (0x0280, 0x20, vec![u8::from(external)]);
    Ok(if external {
        frames.into_iter().chain([source]).collect()
    } else {
        [source].into_iter().chain(frames).collect()
    })
}
/// The W600 external temperature frames: the sample (centidegrees as a float) and the
/// availability channel (1).
fn w600_sample_frames(celsius: f64) -> Vec<Vec<u8>> {
    W600_CHANNELS
        .iter()
        .enumerate()
        .map(|(i, (_, marker, _))| {
            let mut body = FICTIVE_SENSOR.to_vec();
            body.extend(marker);
            if i == 0 {
                body.extend(((celsius * 100.0).round() as f32).to_be_bytes());
            } else {
                body.extend(1u32.to_be_bytes());
            }
            w600_frame(5, &body)
        })
        .collect()
}
/// Whether a 0xFCC0 0xFFF2 report is a W600 asking for its external temperature.
pub fn requests_external_temperature(
    vendor: &Vendor,
    cluster: u16,
    attribute: u16,
    value: &Value,
) -> bool {
    vendor.has(reports::W600)
        && (cluster, attribute) == (LUMI_CLUSTER, 0xfff2)
        && tlv_bytes(value).is_some_and(|b| {
            b.len() == 21
                && b[..4] == [0xaa, 0x71, 15, 0x84]
                && b[6..8] == [6, 0x41]
                && matches!(b[8], 12 | 15)
                && b[..6].iter().fold(0u8, |s, x| s.wrapping_add(*x)) == 0
                && b[9..17] == FICTIVE_SENSOR
                && W600_CHANNELS
                    .iter()
                    .any(|(_, marker, _)| b[17..21] == *marker)
        })
}
/// The value of an octet-string entry in a Lumi heartbeat.
fn tlv_octets(bytes: &[u8], key: u8) -> Option<&[u8]> {
    let mut rest = bytes;
    while rest.len() >= 2 {
        let (tag, kind) = (rest[0], rest[1]);
        let (start, len) = match kind {
            0x41 | 0x42 => (3, usize::from(*rest.get(2)?)),
            _ => (2, tlv_width(kind)?),
        };
        let value = rest.get(start..start + len)?;
        if tag == key && kind == 0x41 {
            return Some(value);
        }
        rest = &rest[start + len..];
    }
    None
}
/// W600 schedule days and their record masks (Sunday is bit 0).
const W600_DAYS: [(&str, u8); 7] = [
    ("sunday", 0x01),
    ("monday", 0x02),
    ("tuesday", 0x04),
    ("wednesday", 0x08),
    ("thursday", 0x10),
    ("friday", 0x20),
    ("saturday", 0x40),
];
const W600_PRESETS: [(&str, u8); 5] = [
    ("home", 1),
    ("away", 2),
    ("sleep", 3),
    ("vacation", 5),
    ("wind_down", 6),
];
/// CRC-32 (IEEE, reflected) over the schedule sub-element.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for b in bytes {
        crc ^= u32::from(*b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
/// The W600 weekly schedule as the OTA data image the device fetches (lumi.ts
/// `w600WeeklySchedule`): a 56-byte OTA header (manufacturer 0x115F, image type 0x1400, file
/// version 0x100, stack version 2, header string "ROUTERX-ENCRYPTEDO00") and one 0xF006
/// sub-element holding a 0x014F block with its CRC-32 at offset 10 and the SCH2 records (day
/// mask, minutes LE, 0x01, preset id; 12 bytes each, sorted by day, time and preset). Returns
/// the image and the record count. Days left out are empty; no days clears the schedule.
pub fn w600_schedule_image(arguments: &Value) -> Result<(Vec<u8>, usize)> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    let mut records = vec![];
    for (name, value) in object {
        let mask = W600_DAYS
            .iter()
            .find(|(day, _)| day == name)
            .with_context(|| format!("unknown day {name}"))?
            .1;
        let text: String = value
            .as_str()
            .with_context(|| format!("{name} must be text"))?
            .split_whitespace()
            .collect();
        let mut seen = vec![];
        for part in text.split(',').filter(|_| !text.is_empty()) {
            let (time, preset) = part
                .split_once('/')
                .with_context(|| format!("{name}: entries are HH:MM/preset, such as 08:00/home"))?;
            let (hours, minutes) = time
                .split_once(':')
                .and_then(|(h, m)| Some((h.parse::<u16>().ok()?, m.parse::<u16>().ok()?)))
                .filter(|(h, m)| *h < 24 && *m < 60 && time.len() >= 4)
                .with_context(|| format!("{name}: invalid time {time}"))?;
            let minutes = hours * 60 + minutes;
            ensure!(
                !seen.contains(&minutes),
                "{name}: more than one entry for {time}"
            );
            seen.push(minutes);
            let preset = W600_PRESETS
                .iter()
                .find(|(p, _)| *p == preset)
                .with_context(|| format!("{name}: unknown preset {preset}"))?
                .1;
            records.push((mask, minutes, preset));
        }
    }
    records.sort();
    ensure!(
        records.len() <= 255,
        "the weekly schedule has too many entries"
    );
    let mut sch2 = b"SCH2".to_vec();
    sch2.push(records.len() as u8);
    for (mask, minutes, preset) in &records {
        let mut record = [0u8; 12];
        record[0] = *mask;
        record[1..3].copy_from_slice(&minutes.to_le_bytes());
        record[3] = 0x01;
        record[4] = *preset;
        sch2.extend(record);
    }
    let mut element = vec![0u8; 35];
    element[..4].copy_from_slice(&0x014fu32.to_le_bytes());
    element[4..8].copy_from_slice(&(sch2.len() as u32 + 21).to_le_bytes());
    element[22] = 0x01;
    element[23] = 0x04;
    element[24] = 0x01;
    element[34] = 0x04;
    element.extend(&sch2);
    let crc = crc32(&element);
    element[10..14].copy_from_slice(&crc.to_le_bytes());
    let mut image = 0x0bee_f11eu32.to_le_bytes().to_vec();
    image.extend(0x0100u16.to_le_bytes());
    image.extend(56u16.to_le_bytes());
    image.extend(0u16.to_le_bytes());
    image.extend(LUMI_MANUFACTURER.to_le_bytes());
    image.extend(0x1400u16.to_le_bytes());
    image.extend(0x0100u32.to_le_bytes());
    image.extend(2u16.to_le_bytes());
    let mut name = [0u8; 32];
    name[..20].copy_from_slice(b"ROUTERX-ENCRYPTEDO00");
    image.extend(name);
    let total = 56 + 6 + element.len() as u32;
    image.extend(total.to_le_bytes());
    image.extend(0xf006u16.to_le_bytes());
    image.extend((element.len() as u32).to_le_bytes());
    image.extend(element);
    Ok((image, records.len()))
}
/// Whether a 0xFCC0 0xFFF2 report is a W100 asking for its thermostat state.
pub fn requests_thermostat_state(
    vendor: &Vendor,
    cluster: u16,
    attribute: u16,
    value: &Value,
) -> bool {
    vendor.has(reports::W100)
        && (cluster, attribute) == (LUMI_CLUSTER, 0xfff2)
        && tlv_bytes(value).is_some_and(|b| b.ends_with(&[0x08, 0x00, 0x08, 0x44]))
}
/// Feeder schedule days by mask (Monday is bit 0).
const FEEDER_DAYS: [(&str, u8); 12] = [
    ("everyday", 127),
    ("workdays", 31),
    ("weekend", 96),
    ("mon", 1),
    ("tue", 2),
    ("wed", 4),
    ("thu", 8),
    ("fri", 16),
    ("sat", 32),
    ("sun", 64),
    ("mon-wed-fri-sun", 85),
    ("tue-thu-sat", 42),
];
/// The value a Lumi message carries for this code, or None for other codes.
fn message_value(code: u32, width: u8, values: &[(spec::Str, i64)], bytes: &[u8]) -> Option<Value> {
    if bytes.len() < 8 || u32::from_be_bytes([bytes[3], bytes[4], bytes[5], bytes[6]]) != code {
        return None;
    }
    let value = bytes.get(8..8 + usize::from(bytes[7]))?;
    let text = || std::str::from_utf8(value).ok();
    match width {
        MESSAGE_SCHEDULE => {
            // Hex items of days, hour, minute and portions, "//" for none.
            let items = text()?
                .trim_end_matches('\0')
                .split(',')
                .filter(|i| *i != "//" && !i.is_empty())
                .map(|item| {
                    let b = hex::decode(item).ok()?;
                    let first = *b.first()?;
                    let days = FEEDER_DAYS.iter().find(|(_, m)| *m == first)?.0;
                    Some(format!(
                        "{days} {:02}:{:02} {}",
                        b.get(1)?,
                        b.get(2)?,
                        b.get(3)?
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            Some(json!(items.join("; ")))
        }
        // The feeding report text: source in its first two characters, size in its fourth.
        MESSAGE_SOURCE => {
            let source: i64 = text()?.get(0..2)?.parse().ok()?;
            values
                .iter()
                .find(|(_, v)| *v == source)
                .map(|(n, _)| json!(n))
        }
        MESSAGE_SIZE => text()?.get(3..4)?.parse::<u32>().ok().map(|n| json!(n)),
        _ => {
            let n = value
                .iter()
                .take(4)
                .fold(0i64, |n, b| (n << 8) | i64::from(*b));
            if values.is_empty() {
                Some(json!(n))
            } else {
                values
                    .iter()
                    .find(|(_, v)| *v == n)
                    .map(|(name, _)| match name.get() {
                        "true" => json!(true),
                        "false" => json!(false),
                        name => json!(name),
                    })
            }
        }
    }
}
/// A Lumi message write: the frame for one code and value.
fn message_frame(
    code: u32,
    width: u8,
    values: &[(spec::Str, i64)],
    value: &Value,
) -> Result<Vec<u8>> {
    let payload = if width == MESSAGE_SCHEDULE {
        // "everyday 07:30 2; workdays 18:00 1": hex items joined by commas, then a zero.
        let items = value
            .as_str()
            .context("schedule text required")?
            .split(';')
            .map(str::trim)
            .filter(|i| !i.is_empty())
            .map(|item| {
                let mut parts = item.split_whitespace();
                let days = parts
                    .next()
                    .and_then(|d| FEEDER_DAYS.iter().find(|(n, _)| *n == d))?
                    .1;
                let (hour, minute) = clock(&json!(parts.next()?))?;
                let size = parts.next()?.parse::<u8>().ok()?;
                parts
                    .next()
                    .is_none()
                    .then(|| hex::encode([days, hour, minute, size, 0]))
            })
            .collect::<Option<Vec<_>>>()
            .context("schedule items like \"everyday 07:30 2\" required")?;
        ensure!(items.len() <= 10, "at most 10 schedule items");
        let mut bytes = items.join(",").into_bytes();
        bytes.push(0);
        bytes
    } else {
        let n = if values.is_empty() {
            crate::json_numbers::integer(value)
                .and_then(|n| u32::try_from(n).ok())
                .context("whole number required")?
                .into()
        } else {
            let name = match value {
                Value::Bool(b) => b.to_string(),
                v => v.as_str().context("value required")?.to_owned(),
            };
            values
                .iter()
                .find(|(n, _)| *n == name)
                .with_context(|| format!("unknown value {name}"))?
                .1
        };
        let bytes = n.to_be_bytes();
        bytes[8 - usize::from(width.min(4))..].to_vec()
    };
    ensure!(payload.len() < 240, "message too long");
    let mut frame = vec![0x00, 0x02, rand::random::<u8>()];
    frame.extend(code.to_be_bytes());
    frame.push(payload.len() as u8);
    frame.extend(payload);
    Ok(frame)
}
/// The bath heater's packed state: wide values arrive as decimal strings.
fn packed(raw: &Value) -> Option<u64> {
    match raw {
        Value::String(s) => s.parse().ok(),
        v => v.as_u64(),
    }
}
const BATH_MODES: [(&str, u64); 4] = [("warm", 0), ("dry", 3), ("fan_only", 4), ("exhaust", 5)];
const BATH_FANS: [(&str, u64); 3] = [("low", 0), ("medium", 1), ("high", 2)];
/// One bath heater field from its packed state: target and current temperature (bits 63-48,
/// 47-32, hundredths of a degree, all ones unknown), control (31-24: 1 in the high nibble when
/// powered, the mode in the low one) and fan (23-16: speed in the high nibble, swing 0xC on,
/// 0xD off).
fn bath_field(field: u8, packed: u64) -> Option<Value> {
    let temperature = |shift: u32| {
        let raw = (packed >> shift) & 0xffff;
        (raw != 0xffff).then(|| json!(raw as f64 / 100.0))
    };
    let control = (packed >> 24) & 0xff;
    let fan = (packed >> 16) & 0xff;
    let powered = control >> 4 == 1;
    let mode = BATH_MODES
        .iter()
        .find(|(_, v)| *v == control & 0x0f)
        .map(|(n, _)| *n);
    match field {
        0 => temperature(48),
        1 => temperature(32),
        2..=5 if control == 0xff => None,
        2 if !powered => Some(json!("off")),
        2 => mode.map(|m| json!(m)),
        3 if !powered => Some(json!("off")),
        3 => mode.map(|m| {
            json!(if m == "warm" {
                "heat"
            } else if m == "exhaust" {
                "fan_only"
            } else {
                m
            })
        }),
        4 if !powered => Some(json!("idle")),
        4 => mode.map(|m| json!(if m == "warm" { "heat" } else { "fan_only" })),
        5 => Some(json!(powered)),
        6 if fan != 0xff => BATH_FANS
            .iter()
            .find(|(_, v)| *v == fan >> 4)
            .map(|(n, _)| json!(n)),
        7 if !powered && control != 0xff => Some(json!("off")),
        7 if fan != 0xff => match fan & 0x0f {
            0x0c => Some(json!("on")),
            0x0d => Some(json!("off")),
            _ => None,
        },
        _ => None,
    }
}
/// The packed state a bath heater write sends: the written fields, the rest all ones.
fn bath_write(field: u8, value: &Value, observed: &dyn Fn(&str) -> Option<Value>) -> Result<u64> {
    let text = value.as_str().unwrap_or_default();
    let fan_byte = |speed: &str, swing: &str| -> Result<u64> {
        let speed = BATH_FANS
            .iter()
            .find(|(n, _)| *n == speed)
            .context("fan_mode low, medium or high required")?
            .1;
        let swing = match swing {
            "on" => 0x0c,
            "off" => 0x0d,
            _ => bail!("swing_mode on or off required"),
        };
        // The fan byte and the speed's state word (0xFFFD-0xFFFF) in the low bits.
        Ok(0xffff_ffff_ff00_0000 | (((speed << 4) | swing) << 16) | (0xfffd + speed))
    };
    let known = |name: &str| observed(name).and_then(|v| v.as_str().map(str::to_owned));
    Ok(match field {
        0 => {
            let t = value
                .as_f64()
                .filter(|t| (16.0..=45.0).contains(t))
                .context("target temperature from 16 to 45 required")?;
            (((t * 100.0).round() as u64) << 48) | 0x0000_ffff_ffff_ffff
        }
        2 | 3 => {
            let mode = match (field, text) {
                (_, "off") => None,
                (3, "heat") => Some("warm"),
                (3, "dry" | "fan_only") | (2, "warm" | "dry" | "fan_only" | "exhaust") => {
                    Some(text)
                }
                _ => bail!("unknown mode {text}"),
            };
            match mode {
                None => 0xffff_ffff_0fff_fffc,
                Some(mode) => {
                    let code = BATH_MODES
                        .iter()
                        .find(|(n, _)| *n == mode)
                        .map_or(0, |(_, v)| *v);
                    0xffff_ffff_00ff_ffff | ((0x10 | code) << 24)
                }
            }
        }
        // Speed and swing share a byte: the other keeps its observed value.
        6 => fan_byte(
            text,
            &known("swing_mode").context("swing_mode must be known before fan_mode is set")?,
        )?,
        7 => fan_byte(
            &known("fan_mode").context("fan_mode must be known before swing_mode is set")?,
            text,
        )?,
        _ => bail!("read-only"),
    })
}
/// The mask of a prefixed octet string: `width` little-endian bytes after the prefix.
fn mask(raw: &Value, prefix: &str, width: u8) -> Option<u64> {
    let bytes = tlv_bytes(raw)?;
    let start = prefix.len() / 2;
    let field = bytes.get(start..start + usize::from(width))?;
    Some(field.iter().rev().fold(0, |n, b| (n << 8) | u64::from(*b)))
}
/// The octet string value of a prefixed mask, as reports carry it.
fn octets(prefix: &str, width: u8, n: u64) -> Value {
    json!({"hex":format!("{prefix}{}", hex::encode(&n.to_le_bytes()[..usize::from(width)]))})
}
/// A segment mask (bit 63 is segment 1) and its RGB colour.
type SegmentGroup = (u64, (u8, u8, u8));
/// Segments 1 to `max` named by numbers, ranges ("1-10") and the patterns odd, even,
/// first-half, last-half, first-third, middle-third and last-third, separated by commas;
/// empty or "all" is every segment. Bit 63 of the mask is segment 1.
fn segment_mask(text: &str, max: u8) -> Option<u64> {
    let max = max.clamp(1, 64);
    let bit = |segment: u8| 1u64 << (64 - u32::from(segment));
    let span = |first: u8, last: u8| (first..=last).fold(0, |m, s| m | bit(s));
    let text = text.trim().to_ascii_lowercase();
    if text.is_empty() || text == "all" {
        return Some(span(1, max));
    }
    let half = max.div_ceil(2);
    let third = max.div_ceil(3);
    let mut mask = 0;
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        mask |= match part {
            "odd" => (1..=max).step_by(2).fold(0, |m, s| m | bit(s)),
            "even" => (2..=max).step_by(2).fold(0, |m, s| m | bit(s)),
            "first-half" => span(1, half),
            "last-half" => span(max - half + 1, max),
            "first-third" => span(1, third),
            "last-third" => span(max - third + 1, max),
            "middle-third" => span(max / 3 + 1, (max / 3 + third).min(max)),
            _ => {
                let (first, last) = match part.split_once('-') {
                    Some((a, b)) => (a.trim().parse::<u8>().ok()?, b.trim().parse::<u8>().ok()?),
                    None => {
                        let n = part.parse::<u8>().ok()?;
                        (n, n)
                    }
                };
                if first == 0 || first > last || last > max {
                    return None;
                }
                span(first, last)
            }
        };
    }
    (mask != 0).then_some(mask)
}
/// Segment colour groups ("1-5,7=#ff0000;8=#00ff00"): one mask per colour, at most 8
/// colours, each segment once.
fn segment_groups(text: &str, max: u8) -> Option<Vec<SegmentGroup>> {
    let mut groups: Vec<SegmentGroup> = vec![];
    let mut seen = 0u64;
    for group in text.split(';') {
        let (segments, color) = group.trim().split_once('=')?;
        if segments.trim().is_empty() {
            return None;
        }
        let color = rgb(color.trim())?;
        let mask = segment_mask(segments, max)?;
        if mask & seen != 0 {
            return None;
        }
        seen |= mask;
        match groups.iter_mut().find(|(_, c)| *c == color) {
            Some((m, _)) => *m |= mask,
            None => groups.push((mask, color)),
        }
    }
    (!groups.is_empty() && groups.len() <= 8).then_some(groups)
}
/// "#rrggbb" as red, green and blue.
fn rgb(text: &str) -> Option<(u8, u8, u8)> {
    let digits = text.strip_prefix('#').filter(|d| d.len() == 6)?;
    let channel = |i: usize| u8::from_str_radix(digits.get(i..i + 2)?, 16).ok();
    Some((channel(0)?, channel(2)?, channel(4)?))
}
/// sRGB (D65) to CIE xy chromaticity ([`crate::color::rgb_xy`]), each scaled to 0..=65535;
/// black is (0, 0).
fn xy(r: u8, g: u8, b: u8) -> (u16, u16) {
    let scale = |v: f64| (v * 65535.0).round() as u16;
    crate::color::rgb_xy(r, g, b).map_or((0, 0), |(x, y)| (scale(x), scale(y)))
}
/// "H:MM" or "HH:MM" with hours 0-23 and minutes 0-59.
fn clock(value: &Value) -> Option<(u8, u8)> {
    let (hour, minute) = value.as_str()?.trim().split_once(':')?;
    let digits = |s: &str| (1..=2).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(hour) || !digits(minute) {
        return None;
    }
    let (hour, minute) = (hour.parse::<u8>().ok()?, minute.parse::<u8>().ok()?);
    (hour <= 23 && minute <= 59).then_some((hour, minute))
}
/// One `vendor.read` request: endpoint override, cluster, manufacturer code, attributes.
type ReadGroup = (Option<u8>, u16, Option<u16>, Vec<u16>);
/// Validate a vendor action and return the generic wire arguments.
pub fn prepare(vendor: &Vendor, action: &str, arguments: &Value) -> Result<Value> {
    prepare_with(vendor, action, arguments, &|_| None)
}
/// [`prepare`] with the component's observed values, which a setting sharing its attribute
/// with another (one end of a time window) keeps.
pub fn prepare_with(
    vendor: &Vendor,
    action: &str,
    arguments: &Value,
    observed: &dyn Fn(&str) -> Option<Value>,
) -> Result<Value> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    match action {
        "vendor.set" => {
            // Inching settings are written as records the device takes together.
            // Standard properties and presses the table reads are no settings.
            let setting = |name: &str| {
                vendor
                    .attributes()
                    .iter()
                    .find(|a| a.name == name && !standard(a) && !matches!(a.conv, Conv::Press))
                    .with_context(|| format!("unknown setting {name}"))
            };
            let inching = object
                .keys()
                .map(|name| setting(name))
                .collect::<Result<Vec<_>>>()?;
            if !inching.is_empty() && inching.iter().all(|a| matches!(a.conv, Conv::Inching(..))) {
                return tuya_inching(&inching, object, observed);
            }
            if inching.iter().any(|a| matches!(a.conv, Conv::Ewelink(..))) {
                return ewelink_inching(&inching, object);
            }
            ensure!(object.len() == 1, "set exactly one manufacturer setting");
            let (name, value) = object.iter().next().unwrap();
            let a = setting(name)?;
            ensure!(a.write, "{name} is read-only");
            if let Conv::Frames(on, off) = a.conv {
                let frames = match value {
                    Value::Bool(true) => on,
                    Value::Bool(false) => off,
                    _ => bail!("invalid {name}: on/off value required"),
                };
                // Octet strings carry their length first.
                let writes = frames
                    .iter()
                    .map(|frame| {
                        let bytes = hex::decode(frame).context("invalid frame")?;
                        ensure!(bytes.len() < 255, "frame too long");
                        let mut wire = vec![bytes.len() as u8];
                        wire.extend(&bytes);
                        Ok(json!({"value_hex":hex::encode(wire)}))
                    })
                    .collect::<Result<Vec<_>>>()?;
                ensure!(!writes.is_empty(), "no frames for {name}");
                return Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                    "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":{"hex":frames[frames.len() - 1]},
                    "value_hex":writes[0]["value_hex"],"writes":writes}),
                );
            }
            if let Conv::Command(c) = a.conv {
                let n = command_value(&c, value).with_context(|| format!("invalid {name}"))?;
                let mut payload = hex::decode(c.prefix.get()).context("invalid command prefix")?;
                for _ in 0..c.repeat {
                    payload.extend(&n.to_le_bytes()[..usize::from(c.width.clamp(1, 8))]);
                }
                payload.extend(hex::decode(c.suffix.get()).context("invalid command suffix")?);
                return Ok(
                    json!({"op":"zcl.command","cluster":a.cluster,"command":c.id,"manufacturer":a.manufacturer,
                    "endpoint":a.endpoint,"value":value,"payload_hex":hex::encode(payload)}),
                );
            }
            // The strip has five segments per metre of its observed length (2 m before a
            // report) and takes the light's observed level with each colour.
            let strip_segments = || {
                let metres = observed("length").and_then(|v| v.as_f64()).unwrap_or(2.0);
                (metres * 5.0).round().clamp(1.0, 64.0) as u8
            };
            if let Conv::Strip(true) = a.conv {
                let mask = segment_mask(value.as_str().unwrap_or_default(), strip_segments())
                    .with_context(|| {
                        format!("invalid {name}: segments like 1-5,7 or odd required")
                    })?;
                let mut wire = vec![8];
                wire.extend(mask.to_be_bytes());
                return Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                    "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":{"hex":hex::encode(&wire[1..])},
                    "value_hex":hex::encode(wire)}),
                );
            }
            if let Conv::Segments(_) | Conv::Strip(false) = a.conv {
                let strip = matches!(a.conv, Conv::Strip(false));
                let max = match a.conv {
                    Conv::Segments(max) => max.min(32),
                    _ => strip_segments(),
                };
                let groups =
                    segment_groups(value.as_str().unwrap_or_default(), max).with_context(|| {
                        format!("invalid {name}: groups like 1-5,7=#ff0000;8=#00ff00 required")
                    })?;
                let level = observed("level")
                    .and_then(|v| v.as_f64())
                    .map_or(254, |v| v.clamp(0.0, 254.0).round() as u8);
                let writes = groups
                    .iter()
                    .map(|(mask, (r, g, b))| {
                        let (x, y) = xy(*r, *g, *b);
                        let mut frame = if strip {
                            // Strip: a header with the level, the 8-byte mask, the colour, a trailer.
                            let mut f = vec![19, 1, 1, 1, 0x0f, level];
                            f.extend(mask.to_be_bytes());
                            f
                        } else {
                            // T1M: the 4-byte mask and four zero bytes.
                            let mut f = vec![12];
                            f.extend(((mask >> 32) as u32).to_be_bytes());
                            f.extend([0; 4]);
                            f
                        };
                        frame.extend(x.to_be_bytes());
                        frame.extend(y.to_be_bytes());
                        if strip {
                            frame.extend([0x00, 0x14]);
                        }
                        json!({"value_hex":hex::encode(frame)})
                    })
                    .collect::<Vec<_>>();
                return Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                    "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":{"hex":writes[0]["value_hex"]},
                    "value_hex":writes[0]["value_hex"],"writes":writes}),
                );
            }
            if let Conv::Steps(options) = a.conv {
                let choice = value.as_str().unwrap_or_default();
                let (choice, read, steps) = options
                    .iter()
                    .find(|(n, ..)| *n == choice)
                    .with_context(|| format!("invalid {name}: unknown choice"))?;
                ensure!(
                    !steps.is_empty(),
                    "{choice} is reported by the device, not set"
                );
                let writes = steps
                    .iter()
                    .map(|(cluster, attribute, kind, value)| {
                        json!({"cluster":cluster,"attribute":attribute,"type":kind,"value_hex":value})
                    })
                    .collect::<Vec<_>>();
                return Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                    "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":read.map_or(json!(choice), |v| json!(v)),
                    "value_hex":steps[0].3,"writes":writes}),
                );
            }
            if let Conv::Frame(8) = a.conv {
                let external = match value.as_str() {
                    Some("external") => true,
                    Some("internal") => false,
                    _ => bail!("invalid {name}: internal or external required"),
                };
                let ieee = observed("$ieee")
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let writes = w600_source_writes(external, &ieee)?
                    .into_iter()
                    .map(|(attribute, kind, wire)| {
                        json!({"cluster":LUMI_CLUSTER,"attribute":attribute,"type":kind,"value_hex":hex::encode(wire)})
                    })
                    .collect::<Vec<_>>();
                return Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                    "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":u8::from(external),
                    "value_hex":writes[0]["value_hex"],"writes":writes}),
                );
            }
            if let Conv::Frame(11) = a.conv {
                let bytes = e1_schedule_bytes(value.as_str().unwrap_or_default())
                    .with_context(|| format!("invalid {name}"))?;
                let mut wire = vec![bytes.len() as u8];
                wire.extend(&bytes);
                return Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                    "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":{"hex":hex::encode(&bytes)},
                    "value_hex":hex::encode(wire)}),
                );
            }
            if let Conv::Frame(9) = a.conv {
                ensure!(
                    observed("sensor")
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .as_deref()
                        == Some("external"),
                    "invalid {name}: the temperature source must be external first"
                );
                let celsius = value
                    .as_f64()
                    .filter(|v| (-40.0..=125.0).contains(v))
                    .with_context(|| format!("invalid {name}: -40 to 125 °C required"))?;
                let writes = w600_sample_frames(celsius)
                    .iter()
                    .map(|f| {
                        let mut wire = vec![f.len() as u8];
                        wire.extend(f);
                        json!({"cluster":LUMI_CLUSTER,"attribute":0xfff2,"type":0x41,"value_hex":hex::encode(wire)})
                    })
                    .collect::<Vec<_>>();
                return Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                    "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":celsius,
                    "value_hex":writes[0]["value_hex"],"writes":writes}),
                );
            }
            if let Conv::Frame(field) = a.conv {
                // `$ieee` is the device address the application supplies with observed state.
                let ieee = observed("$ieee")
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let frames = frame_writes(field, value, &ieee, observed)
                    .with_context(|| format!("invalid {name}"))?;
                let writes = frames
                    .iter()
                    .map(|f| {
                        let mut wire = vec![f.len() as u8];
                        wire.extend(f);
                        json!({"cluster":LUMI_CLUSTER,"attribute":0xfff2,"type":0x41,"value_hex":hex::encode(wire)})
                    })
                    .collect::<Vec<_>>();
                return Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                    "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":value,
                    "value_hex":writes[0]["value_hex"],"writes":writes}),
                );
            }
            if let Conv::Label(text) = a.conv {
                // The other half keeps its observed value: icon 1 and no text before a report.
                let sibling = vendor
                    .attributes()
                    .iter()
                    .find(|b| {
                        b.attribute == a.attribute && matches!(b.conv, Conv::Label(t) if t != text)
                    })
                    .and_then(|b| observed(b.name.get()));
                let (icon, label) = if text {
                    let label = value.as_str().context("text required")?.to_owned();
                    (sibling.and_then(|v| v.as_u64()).unwrap_or(1), label)
                } else {
                    let icon = value
                        .as_u64()
                        .filter(|i| (1..=11).contains(i))
                        .context("icon from 1 to 11 required")?;
                    (
                        icon,
                        sibling
                            .and_then(|v| v.as_str().map(str::to_owned))
                            .unwrap_or_default(),
                    )
                };
                ensure!(
                    label.len() <= 32 && label.is_ascii(),
                    "text of at most 32 ASCII characters required"
                );
                let mut bytes = vec![icon as u8];
                bytes.extend(label.as_bytes());
                let mut wire = vec![bytes.len() as u8];
                wire.extend(&bytes);
                return Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                    "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":{"hex":hex::encode(&bytes)},
                    "value_hex":hex::encode(wire)}),
                );
            }
            if let Conv::Message(code, width, values) = a.conv {
                ensure!(
                    !matches!(width, MESSAGE_SOURCE | MESSAGE_SIZE),
                    "{name} is reported, not set"
                );
                let frame = message_frame(code, width, values.get(), value)
                    .with_context(|| format!("invalid {name}"))?;
                let mut wire = vec![frame.len() as u8];
                wire.extend(&frame);
                return Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                    "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":{"hex":hex::encode(&frame)},
                    "value_hex":hex::encode(wire)}),
                );
            }
            let raw = if let Conv::Bath(field) = a.conv {
                json!(
                    bath_write(field, value, observed)
                        .with_context(|| format!("invalid {name}"))?
                )
            } else if let Conv::Minutes(end) = a.conv {
                // The other end keeps its observed time, or midnight before any report.
                let minutes = |v: &Value| clock(v).map(|(h, m)| u32::from(h) * 60 + u32::from(m));
                let other = vendor
                    .attributes()
                    .iter()
                    .find(|b| {
                        b.attribute == a.attribute && matches!(b.conv, Conv::Minutes(e) if e != end)
                    })
                    .and_then(|b| observed(b.name.get()))
                    .and_then(|v| minutes(&v))
                    .unwrap_or(0);
                let this =
                    minutes(value).with_context(|| format!("invalid {name}: HH:MM required"))?;
                let (start, finish) = if end { (other, this) } else { (this, other) };
                json!(start | (finish << 16))
            } else if let Conv::Clock(end) = a.conv {
                // The other end keeps its observed time, or midnight before any report.
                let other = vendor
                    .attributes()
                    .iter()
                    .find(|b| {
                        b.cluster == a.cluster
                            && b.attribute == a.attribute
                            && b.endpoint == a.endpoint
                            && matches!(b.conv, Conv::Clock(e) if e != end)
                    })
                    .and_then(|b| observed(b.name.get()))
                    .and_then(|v| clock(&v))
                    .unwrap_or((0, 0));
                let this =
                    clock(value).with_context(|| format!("invalid {name}: HH:MM required"))?;
                let ((start_hour, start_minute), (end_hour, end_minute)) =
                    if end { (other, this) } else { (this, other) };
                json!(u32::from_le_bytes([
                    start_hour,
                    start_minute,
                    end_hour,
                    end_minute
                ]))
            } else if let Conv::MaskBit(bit, on, off) = a.conv {
                // Boolean bits take true and false.
                let named = match value {
                    Value::Bool(true) => Some("true"),
                    Value::Bool(false) => Some("false"),
                    v => v.as_str(),
                };
                let set = match named {
                    Some(v) if on == v => true,
                    Some(v) if off == v => false,
                    _ => bail!("invalid {name}: {on} or {off} required"),
                };
                // The other bits of the bitmap keep their observed settings, clear where unknown.
                let others = vendor
                    .attributes()
                    .iter()
                    .filter(|b| {
                        (b.endpoint, b.cluster, b.attribute) == (a.endpoint, a.cluster, a.attribute)
                            && !std::ptr::eq(*b, a)
                    })
                    .filter_map(|b| match b.conv {
                        Conv::MaskBit(other, on, _) => observed(b.name.get())
                            .filter(|v| match v {
                                Value::Bool(set) => on == if *set { "true" } else { "false" },
                                v => v.as_str() == Some(on.get()),
                            })
                            .map(|_| 1u64 << other.min(63)),
                        _ => None,
                    })
                    .fold(0u64, |m, b| m | b);
                json!(others | (u64::from(set) << bit.min(63)))
            } else {
                a.encode(value).with_context(|| format!("invalid {name}"))?
            };
            let bytes = match (&raw, a.kind) {
                // Octet strings carry their length first.
                (Value::Object(_), 0x41) => {
                    let value = tlv_bytes(&raw).context("invalid octet string")?;
                    ensure!(value.len() < 255, "octet string too long");
                    let mut bytes = vec![value.len() as u8];
                    bytes.extend(value);
                    bytes
                }
                _ => crate::zcl_types::encode(a.kind.into(), &raw)?,
            };
            Ok(
                json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.kind,
                "manufacturer":a.manufacturer,"endpoint":a.endpoint,"value":raw,"value_hex":hex::encode(bytes)}),
            )
        }
        "vendor.read" => {
            ensure!(object.is_empty(), "vendor.read takes no arguments");
            // One read per (endpoint, cluster, manufacturer) group, in table order.
            let mut groups: Vec<ReadGroup> = vec![];
            for a in vendor.attributes().iter().filter(|a| readable(a)) {
                match groups.iter_mut().find(|(e, c, m, _)| {
                    *e == a.endpoint && *c == a.cluster && *m == a.manufacturer
                }) {
                    // Settings sharing an attribute (the purifier's fan mode and state) read
                    // it once.
                    Some((.., ids)) if ids.contains(&a.attribute) => {}
                    Some((.., ids)) => ids.push(a.attribute),
                    None => groups.push((a.endpoint, a.cluster, a.manufacturer, vec![a.attribute])),
                }
            }
            ensure!(!groups.is_empty(), "no manufacturer settings to read");
            // The component's own endpoint first; per-endpoint settings follow.
            groups.sort_by_key(|(e, ..)| e.is_some());
            Ok(
                json!({"op":"zcl.read","groups":groups.iter().map(|(e, c, m, ids)| json!({"endpoint":e,"cluster":c,"manufacturer":m,"attributes":ids})).collect::<Vec<_>>()}),
            )
        }
        "vendor.configure" => {
            ensure!(
                vendor.has(reports::EVENT_MODE),
                "no setup write for this device"
            );
            ensure!(object.is_empty(), "vendor.configure takes no arguments");
            // Devices without the setting refuse the write; upstream sends it to every model
            // of the family, so a refusal is an outcome, not a failure.
            Ok(
                json!({"op":"zcl.write","cluster":LUMI_CLUSTER,"attribute":EVENT_MODE,"type":0x20,
                "manufacturer":LUMI_MANUFACTURER,"endpoint":1,"value":1,"value_hex":"01","tolerate_refusal":true}),
            )
        }
        "vendor.calibrate" => {
            ensure!(
                vendor.has(reports::AUTO_CALIBRATION),
                "no automatic calibration on this device"
            );
            ensure!(object.is_empty(), "vendor.calibrate takes no arguments");
            // Upstream refuses a calibrated motor: its limits are reset first.
            ensure!(
                observed("calibrated") != Some(json!(true)),
                "the limits are already calibrated; reset them first"
            );
            // The first step resets the limits; the daemon runs the rest (src/app_lumi.rs).
            Ok(
                json!({"op":"zcl.write","cluster":LUMI_CLUSTER,"attribute":LIMITS_CALIBRATION,"type":0x20,
                "manufacturer":LUMI_MANUFACTURER,"endpoint":1,"value":0,"value_hex":"00"}),
            )
        }
        "vendor.region_upsert" | "vendor.region_delete" => {
            ensure!(
                vendor.has(reports::REGIONS),
                "no presence regions on this device"
            );
            let region = object
                .get("region_id")
                .and_then(Value::as_u64)
                .filter(|r| (1..=10).contains(r))
                .context("region_id from 1 to 10 required")? as u8;
            let config = if action == "vendor.region_upsert" {
                ensure!(object.len() == 2, "region_id and zones required");
                let zones = object
                    .get("zones")
                    .and_then(Value::as_u64)
                    .filter(|z| (1..=u64::from(REGION_ZONES)).contains(z))
                    .context("zones required as a non-empty 28-bit mask")?
                    as u32;
                let [a, b, c, d] = zones.to_le_bytes();
                [1, region, a, b, c, d, 0xff]
            } else {
                ensure!(object.len() == 1, "region_id required");
                [3, region, 0, 0, 0, 0, 0]
            };
            let mut bytes = vec![config.len() as u8];
            bytes.extend(config);
            Ok(
                json!({"op":"zcl.write","cluster":LUMI_CLUSTER,"attribute":REGION_CONFIG,"type":0x41,
                "manufacturer":LUMI_MANUFACTURER,"endpoint":1,"value":{"hex":hex::encode(config)},"value_hex":hex::encode(bytes)}),
            )
        }
        "vendor.prevent_leave" => {
            ensure!(
                vendor.has(reports::PREVENT_LEAVE),
                "not supported by this device"
            );
            ensure!(object.is_empty(), "vendor.prevent_leave takes no arguments");
            Ok(
                json!({"op":"zcl.write","cluster":LUMI_CLUSTER,"attribute":STAY_JOINED,"type":0x10,
                "manufacturer":LUMI_MANUFACTURER,"endpoint":1,"value":true,"value_hex":"01"}),
            )
        }
        "vendor.read_position" => {
            ensure!(
                vendor.has(reports::READ_POSITION),
                "not a covering that reads back its position"
            );
            ensure!(object.is_empty(), "vendor.read_position takes no arguments");
            // Analog Output present value on endpoint 1 (lumi.ts `lumiReadPositionOnReport`).
            Ok(
                json!({"op":"zcl.read","groups":[{"endpoint":1,"cluster":ANALOG_OUTPUT,"manufacturer":null,"attributes":[PRESENT_VALUE]}]}),
            )
        }
        "vendor.keep_settings" => {
            ensure!(vendor.lumi, "not an Aqara/Xiaomi device");
            ensure!(object.is_empty(), "vendor.keep_settings takes no arguments");
            let mut bytes = vec![KEEP_SETTINGS.len() as u8];
            bytes.extend(KEEP_SETTINGS);
            Ok(
                json!({"op":"zcl.write","cluster":0,"attribute":0xfff0,"type":0x41,"manufacturer":LUMI_MANUFACTURER,
                "value":{"hex":hex::encode(KEEP_SETTINGS)},"value_hex":hex::encode(bytes)}),
            )
        }
        _ => bail!("unknown vendor action"),
    }
}
/// Door Lock readings of the older vibration sensor: tilt angle, strength (the first two
/// bytes, swapped) and the accelerometer axes with their angles from vertical.
fn vibration_analog(attribute: u16, value: &Value) -> Vec<(&'static str, Value)> {
    let Some(raw) = value.as_u64() else {
        return vec![];
    };
    match attribute {
        TILT_ANGLE => vec![("angle", json!(raw))],
        STRENGTH => {
            let data = (raw >> 8) & 0xffff;
            vec![("strength", json!(((data & 0xff) << 8) | (data >> 8)))]
        }
        AXES => {
            let axis = |i: u32| f64::from((raw >> (16 * i)) as u16 as i16);
            let (x, y, z) = (axis(0), axis(1), axis(2));
            let degrees = |v: f64, a: f64, b: f64| {
                let r = (a * a + b * b).sqrt();
                if r == 0.0 && v == 0.0 {
                    return Value::Null;
                }
                json!((v.atan2(r).to_degrees()).round())
            };
            // The angle to the axis itself (upstream `acos(v / R)`).
            let length = (x * x + y * y + z * z).sqrt();
            let absolute = |v: f64| {
                if length == 0.0 {
                    return Value::Null;
                }
                json!((v / length).clamp(-1.0, 1.0).acos().to_degrees().round())
            };
            vec![
                ("x_axis", json!(x)),
                ("y_axis", json!(y)),
                ("z_axis", json!(z)),
                ("angle_x", degrees(x, y, z)),
                ("angle_y", degrees(y, x, z)),
                ("angle_z", degrees(z, x, y)),
                ("angle_x_absolute", absolute(x)),
                ("angle_y_absolute", absolute(y)),
            ]
        }
        _ => vec![],
    }
}
/// A 0xFCC0 0x00FC "false" report: the device is about to leave unless told to stay.
pub fn announces_leave(vendor: &Vendor, cluster: u16, attribute: u16, value: &Value) -> bool {
    vendor.has(reports::PREVENT_LEAVE)
        && (cluster, attribute) == (LUMI_CLUSTER, STAY_JOINED)
        && (value == &Value::Bool(false) || value.as_u64() == Some(0))
}
/// A Basic 0xFFF0 report announcing that the device will reset its settings.
pub fn announces_reset(cluster: u16, attribute: u16, value: &Value) -> bool {
    cluster == 0
        && attribute == 0xfff0
        && tlv_bytes(value).is_some_and(|b| b.starts_with(&RESET_ANNOUNCEMENT))
}
fn tlv_bytes(value: &Value) -> Option<Vec<u8>> {
    match value {
        Value::Object(o) => hex::decode(o.get("hex")?.as_str()?).ok(),
        Value::String(s) => Some(s.as_bytes().to_vec()),
        _ => None,
    }
}
/// The width of a fixed-size heartbeat entry's ZCL type.
fn tlv_width(kind: u8) -> Option<usize> {
    Some(match kind {
        0x10 | 0x18 | 0x20 | 0x28 | 0x30 => 1,
        0x19 | 0x21 | 0x29 | 0x31 => 2,
        0x1a | 0x22 | 0x2a => 3,
        0x1b | 0x23 | 0x2b | 0x39 => 4,
        0x24 | 0x2c => 5,
        0x25 | 0x2d => 6,
        0x26 | 0x2e => 7,
        0x27 | 0x2f | 0x3a => 8,
        _ => return None,
    })
}
/// Lumi heartbeat entries: tag, ZCL type, value. Numeric entries only: octet and character
/// strings are skipped, and parsing stops at the first type whose width is unknown.
pub fn tlv(bytes: &[u8]) -> Result<Vec<(u8, f64)>> {
    let mut out = vec![];
    let mut rest = bytes;
    while rest.len() >= 2 && out.len() < 64 {
        let (tag, kind) = (rest[0], rest[1]);
        if matches!(kind, 0x41 | 0x42) {
            let len = usize::from(*rest.get(2).context("truncated heartbeat entry")?);
            rest = rest.get(3 + len..).context("truncated heartbeat entry")?;
            continue;
        }
        let Some(width) = tlv_width(kind) else { break };
        let data = rest
            .get(2..2 + width)
            .context("truncated heartbeat entry")?;
        let mut raw = [0u8; 8];
        raw[..width].copy_from_slice(data);
        let value = match kind {
            0x39 => f64::from(f32::from_le_bytes(data.try_into()?)),
            0x3a => f64::from_le_bytes(data.try_into()?),
            0x28..=0x2f => {
                let shift = 64 - 8 * width as u32;
                ((i64::from_le_bytes(raw) << shift) >> shift) as f64
            }
            _ => u64::from_le_bytes(raw) as f64,
        };
        out.push((tag, value));
        rest = &rest[2 + width..];
    }
    Ok(out)
}
pub fn lumi_manufacturer() -> u16 {
    LUMI_MANUFACTURER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_table_is_sorted_and_consistent() {
        assert!(spec::DEVICES.windows(2).all(|w| w[0].key < w[1].key));
        assert!(
            spec::FINGERPRINTS
                .windows(2)
                .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1))
        );
        for d in &spec::DEVICES {
            let v = Vendor {
                device: Some(d),
                lumi: false,
                model: None,
            };
            assert!(
                by_capability(&v.capability_id()).is_some_and(|x| x.device.unwrap().key == d.key)
            );
            for a in d.attributes {
                // Standard attributes imported for settings no capability exposes: the
                // dimmers' On Transition Time, the curtain motors' Window Covering Mode, the
                // Tuya switches' countdown read from On/Off On Time, the IAS sensitivity level
                // the TS0210 writes, and Basic HWVersion, the total powers of Electrical
                // Measurement, the thermostat's MinSetpointDeadBand (Lytko hysteresis) and the
                // PushOk pulse counters' Analog Output frequency and count, which no capability
                // reads. Device-file converters that read or write standard identifiers their own
                // way are decoded beside the standard capability (`Plan::decode_all`): Basic's
                // model ID Sunricher writes, Leviton's current level as state, Bacchus's Time
                // cluster local time and day window, present values of Binary, Multistate and
                // Analog Inputs and Outputs (Legrand, KMPCIL, PushOk, Perenio), Develco's
                // Binary Input reliability and fault, PushOk thermostat sensor source and alarms,
                // Heiman's formaldehyde, IAS zone status bits, IAS WD maximum duration, metering
                // summations, tariffs, formatting and demand (Bacchus, BITUO, LiXee, Schneider
                // heaters) and Perenio's link diagnostics; a standard entry reads a standard
                // property the device's own way. Otherwise standard clusters carry only
                // identifiers they do not define.
                assert!(
                    a.cluster >= 0xfc00
                        || a.manufacturer.is_some()
                        || crate::zcl_types::cluster(a.cluster)
                            .is_none_or(|c| c.attribute(a.attribute).is_none())
                        || matches!(
                            (a.cluster, a.attribute),
                            (0x0008, 0x0012)
                                | (0x0102, 0x0017)
                                | (0x0204, 0x0002)
                                | (0x0201, 0x0024)
                                | (0x0006, 0x4001)
                                | (0x0500, 0x0013)
                                | (0x0000, 0x0003)
                                | (0x0b04, 0x0304..=0x0306)
                                | (0x0201, 0x0019)
                                | (0x000d, 0x0055 | 0x0100)
                                | (0x0000, 0x0005)
                                | (0x0008, 0x0000)
                                | (0x000a, 0x0003 | 0x0004 | 0x0007)
                                | (0x000f, 0x0055 | 0x0067 | 0x006f)
                                | (0x0010 | 0x0012 | 0x0014, 0x0055)
                                | (0x0201, 0x001a | 0x001d)
                                | (0x042b, 0x0000)
                                | (0x0500, 0x0002)
                                | (0x0502, 0x0000)
                                | (0x0702, 0x0000 | 0x0100..=0x0106 | 0x0300..=0x0302 | 0x0400)
                                | (0x0b05, 0x011c | 0x011d)
                        )
                        || standard(a),
                    "{} {}",
                    d.key,
                    a.name
                );
                assert!(
                    crate::zcl_types::json_type(a.kind.into()).is_some(),
                    "{} {}",
                    d.key,
                    a.name
                );
            }
        }
    }

    #[test]
    fn heartbeats_decode_metering_entries_with_their_scales() {
        let lumi = matching("LUMI", "lumi.plug.maeu01").unwrap();
        // 150: 2301 (0.1 V), 151: 520 mA, 152: 12.5 W as float, 149: 3.25 kWh as float.
        let mut bytes = vec![150, 0x21];
        bytes.extend(2301u16.to_le_bytes());
        bytes.extend([151, 0x21]);
        bytes.extend(520u16.to_le_bytes());
        bytes.extend([152, 0x39]);
        bytes.extend(12.5f32.to_le_bytes());
        bytes.extend([149, 0x39]);
        bytes.extend(3.25f32.to_le_bytes());
        let decoded = lumi.decode(1, 0xfcc0, 0x00f7, &json!({"hex":hex::encode(bytes)}));
        let value = |name: &str| {
            decoded
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap()
                .1
                .as_f64()
                .unwrap()
        };
        assert!((value("mains_voltage") - 230.1).abs() < 1e-9);
        assert!((value("current") - 0.52).abs() < 1e-9);
        assert_eq!(value("power"), 12.5);
        assert_eq!(value("energy"), 3.25);
    }

    #[test]
    fn heartbeats_decode_common_entries_and_settings_encode_typed_writes() {
        // Tag 1 uint16 3005 mV, tag 3 int8 -2 °C, tag 5 uint16 7 power-ups, tag 100 bool.
        let bytes = [
            1, 0x21, 0xbd, 0x0b, 3, 0x28, 0xfe, 5, 0x21, 7, 0, 100, 0x10, 1,
        ];
        let lumi = Vendor {
            device: None,
            lumi: true,
            model: None,
        };
        let decoded = lumi.decode(1, 0, 0xff01, &json!({"hex":hex::encode(bytes)}));
        assert_eq!(
            decoded,
            [
                ("voltage", json!(3005.0)),
                ("device_temperature", json!(-2.0)),
                ("power_outage_count", json!(6.0))
            ]
        );
        // A setting: standard entries are written by the standard action.
        let setting = |a: &Attribute| a.write && !standard(a) && matches!(a.conv, Conv::Lookup(_));
        let device = spec::DEVICES
            .iter()
            .find(|d| d.attributes.iter().any(setting))
            .unwrap();
        let (model, manufacturer) = device_model(device);
        let vendor = matching(manufacturer, model).unwrap();
        let a = device.attributes.iter().find(|a| setting(a)).unwrap();
        let Conv::Lookup(values) = a.conv else {
            unreachable!()
        };
        let wire = prepare(&vendor, "vendor.set", &json!({a.name: values[0].0})).unwrap();
        assert_eq!(wire["attribute"], a.attribute);
        assert_eq!(wire["manufacturer"], json!(a.manufacturer));
        assert_eq!(a.decode(&wire["value"]), Some(json!(values[0].0)));
        assert!(prepare(&vendor, "vendor.set", &json!({a.name: "nope"})).is_err());
        assert!(
            prepare(&vendor, "vendor.read", &json!({})).unwrap()["groups"]
                .as_array()
                .is_some_and(|g| !g.is_empty())
        );
    }

    #[test]
    fn per_endpoint_settings_motion_reports_and_device_requests() {
        // WS-K02E: decoupled mode of the top rocker (endpoint 1), multi-click of the wireless
        // button (endpoint 4), both on 0xFCC0.
        let switch = matching("LUMI", "lumi.switch.agl004").unwrap();
        let wireless = switch
            .attributes()
            .iter()
            .find(|a| a.name == "multi_click_wireless")
            .unwrap();
        assert_eq!(wireless.endpoint, Some(4));
        assert!(
            switch
                .wire()
                .any(|w| w == (Some(4), LUMI_CLUSTER, wireless.attribute))
        );
        assert_eq!(
            switch.decode(4, LUMI_CLUSTER, wireless.attribute, &json!(2)),
            [("multi_click_wireless", json!(true))]
        );
        let wire = prepare(
            &switch,
            "vendor.set",
            &json!({"operation_mode_top":"decoupled"}),
        )
        .unwrap();
        assert_eq!(
            (wire["endpoint"].clone(), wire["value"].clone()),
            (json!(1), json!(0))
        );
        let read = prepare(&switch, "vendor.read", &json!({})).unwrap();
        let groups = read["groups"].as_array().unwrap();
        assert!(groups[0]["endpoint"].is_null());
        assert!(groups.iter().any(|g| g["endpoint"] == 4));
        // RTCGQ14LM: motion with illuminance offset by 65536; implausible values read as dark.
        let motion = matching("LUMI", "lumi.motion.ac02").unwrap();
        assert_eq!(
            motion.decode(1, LUMI_CLUSTER, 0x0112, &json!(65_656)),
            [("occupancy", json!(true)), ("illuminance", json!(120.0))]
        );
        assert_eq!(
            motion.decode(1, LUMI_CLUSTER, 0x0112, &json!(200_000)),
            [("occupancy", json!(true)), ("illuminance", json!(0.0))]
        );
        assert!(motion.capability()["properties"]["occupancy"].is_object());
        // Event mode and staying joined are offered only where the definition uses them.
        let k05 = matching("LUMI", "lumi.switch.agl007").unwrap();
        assert_eq!(
            prepare(&k05, "vendor.configure", &json!({})).unwrap()["attribute"],
            json!(EVENT_MODE)
        );
        assert!(announces_leave(
            &k05,
            LUMI_CLUSTER,
            STAY_JOINED,
            &json!(false)
        ));
        assert!(!announces_leave(
            &k05,
            LUMI_CLUSTER,
            STAY_JOINED,
            &json!(true)
        ));
        assert!(!announces_leave(
            &motion,
            LUMI_CLUSTER,
            STAY_JOINED,
            &json!(false)
        ));
        assert!(prepare(&motion, "vendor.configure", &json!({})).is_err());
        assert!(k05.capability()["commands"]["vendor.prevent_leave"].is_object());
        // DJT12LM: battery percentage from the heartbeat voltage (2850-3000 mV).
        let vibration = matching("LUMI", "lumi.vibration.agl01").unwrap();
        let decoded = vibration.decode(1, 0, 0xff01, &json!({"hex":"01217d0b"}));
        assert_eq!(
            decoded,
            [("voltage", json!(2941.0)), ("battery", json!(61.0))]
        );
        assert_eq!(vibration.capability()["properties"]["battery"]["unit"], "%");
        // DJT11LM: Door Lock strength swaps its first two bytes; axes are signed 16-bit.
        let analog = matching("LUMI", "lumi.vibration.aq1").unwrap();
        assert!(
            analog
                .wire()
                .any(|w| w == (None, DOOR_LOCK, crate::zcl_types::ALL_ATTRIBUTES))
        );
        assert_eq!(
            analog.decode(1, DOOR_LOCK, STRENGTH, &json!(0x0034_1200u64)),
            [("strength", json!(0x1234))]
        );
        // x = 0, y = 0, z = 1000: lying flat.
        let axes = analog.decode(1, DOOR_LOCK, AXES, &json!(1000u64 << 32));
        assert_eq!(axes[2], ("z_axis", json!(1000.0)));
        assert_eq!(axes[5], ("angle_z", json!(90.0)));
        assert_eq!(axes[3], ("angle_x", json!(0.0)));
        assert_eq!(
            analog.decode(1, DOOR_LOCK, TILT_ANGLE, &json!(12)),
            [("angle", json!(12))]
        );
        // P100: battery voltage and percentage on their own keys; radiator valve settings.
        let p100 = matching("LUMI", "lumi.vibration.agl002").unwrap();
        assert_eq!(
            p100.decode(1, LUMI_CLUSTER, 0x0018, &json!(87)),
            [("battery", json!(87.0))]
        );
        assert_eq!(
            p100.decode(1, LUMI_CLUSTER, 0x0017, &json!(3010)),
            [("voltage", json!(3010.0))]
        );
        // Typed declarative extends (m.enumLookup<...>) are imported like plain ones.
        assert!(
            matching("LUMI", "lumi.vibration.agl002")
                .unwrap()
                .attributes()
                .iter()
                .any(|a| a.name == "device_mode")
        );
        let trv = matching("LUMI", "lumi.airrtc.agl001").unwrap();
        let away = trv
            .attributes()
            .iter()
            .find(|a| a.name == "away_preset_temperature")
            .unwrap();
        assert_eq!(away.decode(&json!(1650)), Some(json!(16.5)));
        // VOCKQJK11LM: Analog Input is VOC in ppb on the vendor component.
        let voc = matching("LUMI", "lumi.airmonitor.acn01").unwrap();
        assert_eq!(
            voc.decode(1, 0x000c, 0x0055, &json!(120.0)),
            [("voc", json!(120.0))]
        );
        assert!(voc.wire().any(|w| w == (None, 0x000c, 0x0055)));
        // ZNCZ02LM: power-outage memory is two Basic 0xFFF0 frames, each with its length.
        let plug = matching("LUMI", "lumi.plug").unwrap();
        let wire = prepare(&plug, "vendor.set", &json!({"power_outage_memory": true})).unwrap();
        let writes = wire["writes"].as_array().unwrap();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0]["value_hex"], "09aa8005d14707011001");
        assert_eq!(writes[1]["value_hex"], "07aa8003d3070801");
        assert!(prepare(&plug, "vendor.set", &json!({"power_outage_memory": "on"})).is_err());
        assert_eq!(
            plug.capability()["properties"]["power_outage_memory"]["access"],
            "write"
        );
        // Opple remotes write event mode in their own configure.
        assert!(
            matching("LUMI", "lumi.remote.b286opcn01")
                .unwrap()
                .has(reports::EVENT_MODE)
        );
    }

    #[test]
    fn older_gas_detector_reports_its_sensitivity() {
        let gas = matching("LUMI", "lumi.sensor_natgas").unwrap();
        assert_eq!(
            gas.decode(1, 0x0500, 0xfff0, &json!("144678138029277184")),
            [("sensitivity", json!("medium"))]
        );
        assert!(gas.decode(1, 0x0500, 0xfff0, &json!(5)).is_empty());
    }

    #[test]
    fn fp1_regions_write_their_zone_rows() {
        let fp1 = matching("LUMI", "lumi.motion.ac01").unwrap();
        // Region 2: zones (1,1), (2,1) and (4,3): rows 1 = 0b0011, 3 = 0b1000.
        let zones = 0b11 | (0b1000 << 8);
        let wire = prepare(
            &fp1,
            "vendor.region_upsert",
            &json!({"region_id": 2, "zones": zones}),
        )
        .unwrap();
        assert_eq!(wire["value_hex"], "07010203080000ff");
        let wire = prepare(&fp1, "vendor.region_delete", &json!({"region_id": 10})).unwrap();
        assert_eq!(wire["value_hex"], "07030a0000000000");
        assert!(
            prepare(
                &fp1,
                "vendor.region_upsert",
                &json!({"region_id": 11, "zones": 1})
            )
            .is_err()
        );
        assert!(
            prepare(
                &fp1,
                "vendor.region_upsert",
                &json!({"region_id": 1, "zones": 0})
            )
            .is_err()
        );
        assert!(fp1.capability()["commands"]["vendor.region_upsert"]["composite"] == true);
        let fp300 = matching("LUMI", "lumi.sensor_occupy.agl8").unwrap();
        assert!(prepare(&fp300, "vendor.region_delete", &json!({"region_id": 1})).is_err());
    }

    #[test]
    fn w500_ntc_settings_encode_their_resistance_and_beta() {
        let w500 = matching("LUMI", "lumi.airrtc.aeu001").unwrap();
        let attribute = |name: &str| w500.attributes().iter().find(|a| a.name == name).unwrap();
        let beta = attribute("ntc_beta");
        let wire = prepare(&w500, "vendor.set", &json!({"ntc_beta": 3950})).unwrap();
        // The preset float upstream writes for beta 3950.
        assert_eq!(wire["value_hex"], "6e0f7745");
        assert_eq!(beta.decode(&wire["value"]), Some(json!(3950)));
        assert_eq!(beta.decode(&json!(3950.0)), Some(json!(3950.0)));
        let r25 = attribute("ntc_r25");
        assert_eq!(r25.decode(&json!(10_000)), Some(json!(10.0)));
        assert_eq!(r25.decode(&json!(50)), Some(json!(50.0)));
        assert!(prepare(&w500, "vendor.set", &json!({"ntc_r25": 1000})).is_err());
        let preset = prepare(&w500, "vendor.set", &json!({"ntc_sensor_type": "ntc_50k"})).unwrap();
        assert_eq!(preset["writes"][0]["value_hex"], "32000000");
        assert_eq!(preset["writes"][1]["value_hex"], "6e0f7745");
    }

    #[test]
    fn t1m_segment_colours_write_one_mask_per_colour() {
        let t1m = matching("LUMI", "lumi.light.acn032").unwrap();
        let wire = prepare(
            &t1m,
            "vendor.set",
            &json!({"segment_colors": "1-2,9=#ff0000; 3=#000000"}),
        )
        .unwrap();
        let writes = wire["writes"].as_array().unwrap();
        assert_eq!(writes.len(), 2);
        let (x, y) = xy(255, 0, 0);
        // Segments 1, 2 and 9: bits 31, 30 and 23.
        assert_eq!(
            writes[0]["value_hex"],
            format!("0cc080000000000000{x:04x}{y:04x}")
        );
        assert_eq!(writes[1]["value_hex"], "0c200000000000000000000000");
        for invalid in [
            "",
            "0=#ff0000",
            "27=#ff0000",
            "1=#ff0000;1=#00ff00",
            "1=red",
        ] {
            assert!(
                prepare(&t1m, "vendor.set", &json!({"segment_colors": invalid})).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn e1_valve_schedule_and_external_sensor() {
        let e1 = matching("LUMI", "lumi.airrtc.agl001").unwrap();
        let text = "mon,tue,wed,thu,fri|8:00,24.0|18:00,17.0|23:00,22.0|8:00,22.5";
        let wire = prepare(&e1, "vendor.set", &json!({"schedule_settings": text})).unwrap();
        assert_eq!(wire["attribute"], 0x0276);
        let bytes = hex::decode(wire["value"]["hex"].as_str().unwrap()).unwrap();
        assert_eq!(&bytes[..4], &[0x04, 0x3e, 0x01, 0xe0]);
        // 08:00 the next day carries bit 15.
        assert_eq!(&bytes[20..22], &(0x8000u16 | 480).to_be_bytes());
        assert_eq!(&bytes[24..26], &2250u16.to_be_bytes());
        assert_eq!(e1_schedule_text(&bytes).unwrap(), text);
        for bad in [
            "mon|8:00,24|9:00,20|10:00,20",
            "mon|8:00,24|8:30,20|12:00,20|13:00,20",
            "mon|8:00,35|12:00,20|16:00,20|20:00,20",
            "someday|8:00,24|12:00,20|16:00,20|20:00,20",
        ] {
            assert!(
                prepare(&e1, "vendor.set", &json!({"schedule_settings": bad})).is_err(),
                "{bad}"
            );
        }
        let observed = |name: &str| (name == "$ieee").then(|| json!("0x54ef441000000002"));
        let wire =
            prepare_with(&e1, "vendor.set", &json!({"sensor": "external"}), &observed).unwrap();
        let frames = wire["writes"].as_array().unwrap();
        assert_eq!(frames.len(), 2);
        let first = hex::decode(frames[0]["value_hex"].as_str().unwrap()).unwrap();
        // Length, header with counter 0x12, action 2, then time, 0x3D 0x04 and the device.
        assert_eq!(&first[1..2], &[0xaa]);
        assert_eq!(first[5], 0x12);
        assert_eq!(first[7], 0x02);
        assert_eq!(&first[14..16], &[0x3d, 0x04]);
        assert_eq!(
            e1.decode(1, LUMI_CLUSTER, 0x027e, &json!(2)),
            [("sensor", json!("external"))]
        );
        assert!(
            prepare_with(
                &e1,
                "vendor.set",
                &json!({"external_temperature_input": 20}),
                &observed
            )
            .is_err()
        );
    }

    #[test]
    fn w600_schedule_image_follows_the_ota_layout() {
        let (image, records) =
            w600_schedule_image(&json!({"monday":"19:00/away, 8:00/home","sunday":"07:30/sleep"}))
                .unwrap();
        assert_eq!(records, 3);
        let parsed = crate::ota::validate_data(&image).unwrap();
        assert_eq!(
            (
                parsed.manufacturer_code,
                parsed.image_type,
                parsed.file_version,
                parsed.zigbee_stack_version
            ),
            (0x115f, 0x1400, 0x100, 2)
        );
        assert_eq!(parsed.header_string, "ROUTERX-ENCRYPTEDO00");
        let element = &image[62..];
        assert_eq!(&element[35..40], b"SCH2\x03");
        // Sunday 07:30 sleep first, then Monday 08:00 home and 19:00 away.
        assert_eq!(&element[40..45], &[0x01, 0xc2, 0x01, 0x01, 3]);
        assert_eq!(&element[52..57], &[0x02, 0xe0, 0x01, 0x01, 1]);
        let mut zeroed = element.to_vec();
        zeroed[10..14].fill(0);
        assert_eq!(element[10..14], crc32(&zeroed).to_le_bytes());
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(w600_schedule_image(&json!({})).unwrap().1, 0);
        for bad in [
            json!({"monday":"25:00/home"}),
            json!({"monday":"08:00/party"}),
            json!({"monday":"08:00/home,08:00/away"}),
            json!({"someday":""}),
        ] {
            assert!(w600_schedule_image(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn w600_external_temperature_and_heartbeat_flags() {
        let w600 = matching("LUMI", "lumi.airrtc.aeu005").unwrap();
        let observed = |name: &str| match name {
            "$ieee" => Some(json!("0x54ef441000000001")),
            "sensor" => Some(json!("external")),
            _ => None,
        };
        // External: bind both channels, then select the external source.
        let wire = prepare_with(
            &w600,
            "vendor.set",
            &json!({"sensor": "external"}),
            &observed,
        )
        .unwrap();
        let writes = wire["writes"].as_array().unwrap();
        assert_eq!(writes.len(), 3);
        assert_eq!(
            writes[2],
            json!({"cluster":0xfcc0,"attribute":0x0280,"type":0x20,"value_hex":"01"})
        );
        let bind = hex::decode(writes[0]["value_hex"].as_str().unwrap()).unwrap();
        assert_eq!(&bind[1..5], &[0xaa, 0x71, bind[0] - 6, 0x44]);
        assert_eq!(bind[1..7].iter().fold(0u8, |s, x| s.wrapping_add(*x)), 0);
        assert_eq!(bind[7], 2);
        // The sample: centidegrees as a float, then availability.
        let wire = prepare_with(
            &w600,
            "vendor.set",
            &json!({"external_temperature_input": 21.5}),
            &observed,
        )
        .unwrap();
        let sample = hex::decode(wire["writes"][0]["value_hex"].as_str().unwrap()).unwrap();
        assert_eq!(&sample[sample.len() - 4..], &2150f32.to_be_bytes());
        let internal = |name: &str| (name == "$ieee").then(|| json!("0x54ef441000000001"));
        assert!(
            prepare_with(
                &w600,
                "vendor.set",
                &json!({"external_temperature_input": 21.5}),
                &internal
            )
            .is_err()
        );
        // A request for the temperature channel.
        let mut request = vec![0xaa, 0x71, 15, 0x84, 0x07, 0x00, 6, 0x41, 12];
        request[5] = 0u8.wrapping_sub(request[..5].iter().fold(0u8, |s, x| s.wrapping_add(*x)));
        request.extend(FICTIVE_SENSOR);
        request.extend([0x00, 0x01, 0x00, 0x55]);
        assert!(requests_external_temperature(
            &w600,
            LUMI_CLUSTER,
            0xfff2,
            &json!({"hex":hex::encode(&request)})
        ));
        // Heartbeat key 0x9C: an open window; the battery (key 0x18) after it still decodes.
        let heartbeat = "9c4108000000000d0000001820 4b".replace(' ', "");
        let decoded = w600.decode(1, LUMI_CLUSTER, 0x00f7, &json!({"hex":heartbeat}));
        assert!(
            decoded.contains(&("window_open", json!(true))),
            "{decoded:?}"
        );
        assert!(decoded.contains(&("battery", json!(75.0))), "{decoded:?}");
    }

    #[test]
    fn w600_modes_presets_and_valve() {
        let w600 = matching("LUMI", "lumi.airrtc.aeu005").unwrap();
        let wire = prepare(&w600, "vendor.set", &json!({"system_mode": "auto"})).unwrap();
        assert_eq!(
            wire["writes"],
            json!([
                {"cluster":0xfcc0,"attribute":0x0271,"type":0x20,"value_hex":"01"},
                {"cluster":0xfcc0,"attribute":0x027d,"type":0x20,"value_hex":"01"}
            ])
        );
        assert_eq!(
            w600.decode(1, LUMI_CLUSTER, 0x0360, &json!(35.5)),
            [("running_state", json!("heat")), ("position", json!(35.5))]
        );
        assert_eq!(
            w600.decode(1, LUMI_CLUSTER, 0x0311, &json!(5)),
            [("preset", json!("vacation"))]
        );
        let wire = prepare(
            &w600,
            "vendor.set",
            &json!({"temperature_setpoint_hold_duration": 90}),
        )
        .unwrap();
        assert_eq!(
            (wire["cluster"].clone(), wire["manufacturer"].clone()),
            (json!(0x0201), Value::Null)
        );
    }

    #[test]
    fn w100_frames_carry_the_desired_thermostat_state() {
        let w100 = matching("LUMI", "lumi.sensor_ht.agl001").unwrap();
        // A report of its own changes: "P0_M1_T22.5_S2_D0".
        let text = "P0_M1_T22.5_S2_D0";
        let mut report = vec![
            0xaa,
            0x71,
            0x1f,
            0x44,
            0,
            0,
            0x05,
            0x41,
            0x1c,
            0x08,
            0x44,
            text.len() as u8,
        ];
        report.extend(text.as_bytes());
        let decoded = w100.decode(
            1,
            LUMI_CLUSTER,
            0xfff2,
            &json!({"hex":hex::encode(&report)}),
        );
        let get = |name: &str| {
            decoded
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("system_mode"), Some(json!("heat")));
        assert_eq!(get("occupied_heating_setpoint"), Some(json!(22.5)));
        assert_eq!(get("fan_mode"), Some(json!("medium")));
        assert_eq!(get("unused"), Some(json!(0)));
        assert_eq!(get("thermostat_mode"), None);
        // Device text whose field starts with a multi-byte character is skipped, not sliced
        // inside the character; the other fields still decode.
        let text = "P0_éX_M1_T21";
        let mut odd = report[..11].to_vec();
        odd.push(text.len() as u8);
        odd.extend(text.as_bytes());
        let decoded = w100.decode(1, LUMI_CLUSTER, 0xfff2, &json!({"hex":hex::encode(&odd)}));
        let value = |name: &str| {
            decoded
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(value("system_mode"), Some(json!("heat")));
        assert_eq!(value("occupied_heating_setpoint"), Some(json!(21.0)));
        // Setting the setpoint sends the whole state with the observed others.
        let observed = |name: &str| match name {
            "$ieee" => Some(json!("0x00158d0000000001")),
            "system_mode" => Some(json!("cool")),
            "fan_mode" => Some(json!("high")),
            _ => None,
        };
        let wire = prepare_with(
            &w100,
            "vendor.set",
            &json!({"occupied_heating_setpoint": 21}),
            &observed,
        )
        .unwrap();
        let frame = hex::decode(wire["writes"][0]["value_hex"].as_str().unwrap()).unwrap();
        assert!(frame[1..].ends_with(b"P0_M0_T21_S3_D0"), "{frame:?}");
        assert_eq!(&frame[1..5], &[0xaa, 0x71, 0x1f, 0x44]);
        assert!(
            prepare_with(
                &w100,
                "vendor.set",
                &json!({"occupied_heating_setpoint": 31}),
                &observed
            )
            .is_err()
        );
        // Thermostat mode carries the device and hub addresses.
        let wire = prepare_with(
            &w100,
            "vendor.set",
            &json!({"thermostat_mode": "ON"}),
            &observed,
        )
        .unwrap();
        let frame = hex::decode(wire["writes"][0]["value_hex"].as_str().unwrap()).unwrap();
        assert_eq!(&frame[15..23], &[0x00, 0x15, 0x8d, 0, 0, 0, 0, 1]);
        assert_eq!(&frame[25..31], &HUB_MAC);
        // The external sensor: two frames to 0xFFF2; values only once it is selected.
        let wire = prepare_with(
            &w100,
            "vendor.set",
            &json!({"sensor": "external"}),
            &observed,
        )
        .unwrap();
        assert_eq!(wire["writes"].as_array().unwrap().len(), 2);
        assert_eq!(wire["writes"][0]["attribute"], 0xfff2);
        assert!(
            prepare_with(
                &w100,
                "vendor.set",
                &json!({"external_temperature": 20}),
                &observed
            )
            .is_err()
        );
        let external = |name: &str| match name {
            "sensor" => Some(json!("external")),
            "$ieee" => Some(json!("0x54ef441000000001")),
            _ => None,
        };
        let wire = prepare_with(
            &w100,
            "vendor.set",
            &json!({"external_temperature": 20.5}),
            &external,
        )
        .unwrap();
        let frame = hex::decode(wire["writes"][0]["value_hex"].as_str().unwrap()).unwrap();
        assert_eq!(&frame[frame.len() - 4..], &2050f32.to_be_bytes());
        // A request for its state: a frame ending 08 00 08 44.
        assert!(requests_thermostat_state(
            &w100,
            LUMI_CLUSTER,
            0xfff2,
            &json!({"hex":"aa711a440000080008 44".replace(' ', "")})
        ));
        assert_eq!(
            hub_header(0x12, 0x20, 0x02)
                .iter()
                .take(6)
                .fold(0u8, |s, b| s.wrapping_add(*b)),
            0
        );
    }

    #[test]
    fn starkvind_purifier_values_follow_their_raw_attributes() {
        const PURIFIER: u16 = 0xfc7d;
        let purifier = matching("IKEA of Sweden", "STARKVIND Air purifier table").unwrap();
        let decode = |attribute: u16, raw: Value| {
            let mut values = purifier.decode(1, PURIFIER, attribute, &raw);
            values.sort_by_key(|(name, _)| *name);
            values
        };
        // Fan mode 25 is speed 4; the fan is on.
        assert_eq!(
            decode(0x0006, json!(25)),
            [("fan_mode", json!("4")), ("fan_state", json!("ON"))]
        );
        assert_eq!(
            decode(0x0006, json!(1)),
            [("fan_mode", json!("auto")), ("fan_state", json!("ON"))]
        );
        // A mode below 10 other than auto is off; 12 names no mode.
        assert_eq!(decode(0x0006, json!(5)), [("fan_state", json!("OFF"))]);
        assert_eq!(decode(0x0006, json!(12)), [("fan_state", json!("ON"))]);
        assert_eq!(decode(0x0007, json!(50)), [("fan_speed", json!(9.0))]);
        assert_eq!(decode(0x0007, json!(9)), [("fan_speed", json!(0.0))]);
        // The air quality bands' upper bounds belong to them.
        for (pm25, quality) in [
            (10, "excellent"),
            (11, "good"),
            (20, "good"),
            (25, "moderate"),
            (50, "poor"),
            (75, "unhealthy"),
            (800, "hazardous"),
            (801, "out_of_range"),
            (65534, "out_of_range"),
        ] {
            assert_eq!(
                decode(0x0004, json!(pm25)),
                [("air_quality", json!(quality)), ("pm25", json!(pm25))],
                "{pm25}"
            );
        }
        assert_eq!(
            decode(0x0004, json!(65535)),
            [("air_quality", json!("unknown")), ("pm25", Value::Null)]
        );
        assert_eq!(
            decode(0x0000, json!(259_199)),
            [
                ("filter_age", json!(259_199.0)),
                ("replace_filter", json!(false))
            ]
        );
        assert_eq!(
            decode(0x0000, json!(259_200)),
            [
                ("filter_age", json!(259_200.0)),
                ("replace_filter", json!(true))
            ]
        );
        // The LED setting is on when the panel light attribute is false.
        assert_eq!(decode(0x0003, json!(false)), [("led_enable", json!(true))]);
        // Switching on starts auto mode; switching off is mode 0; readings are not settable.
        let set =
            |name: &str, value: Value| prepare(&purifier, "vendor.set", &json!({name: value}));
        let on = set("fan_state", json!("ON")).unwrap();
        assert_eq!(
            (
                on["attribute"].clone(),
                on["manufacturer"].clone(),
                on["value_hex"].clone()
            ),
            (json!(6), json!(0x117c), json!("01"))
        );
        assert_eq!(set("fan_state", json!("OFF")).unwrap()["value_hex"], "00");
        assert_eq!(set("fan_mode", json!("2")).unwrap()["value_hex"], "0f");
        assert_eq!(set("led_enable", json!(true)).unwrap()["value_hex"], "00");
        assert!(set("fan_state", json!("on")).is_err());
        assert!(set("pm25", json!(3)).is_err());
        assert!(set("fan_mode", json!("10")).is_err());
    }

    #[test]
    fn smart_panel_labels_keep_their_other_half() {
        let panel = matching("LUMI", "lumi.switch.n4acn4").unwrap();
        assert_eq!(
            panel.decode(
                1,
                LUMI_CLUSTER,
                0x0224,
                &json!({"hex":"03"
                .to_owned() + &hex::encode("Lamp")})
            ),
            [
                ("switch_2_icon", json!(3)),
                ("switch_2_text", json!("Lamp"))
            ]
        );
        let observed = |name: &str| (name == "switch_2_icon").then(|| json!(3));
        let wire = prepare_with(
            &panel,
            "vendor.set",
            &json!({"switch_2_text": "Fan"}),
            &observed,
        )
        .unwrap();
        assert_eq!(wire["value_hex"], format!("0403{}", hex::encode("Fan")));
        assert!(prepare(&panel, "vendor.set", &json!({"switch_1_icon": 12})).is_err());
        let wire = prepare(&panel, "vendor.set", &json!({"beep_volume": "low"})).unwrap();
        assert_eq!(wire["attribute"], 0x0212);
    }

    #[test]
    fn feeder_and_toilet_messages_read_and_write_their_values() {
        let feeder = matching("LUMI", "aqara.feeder.acn001").unwrap();
        let attribute = |name: &str| feeder.attributes().iter().find(|a| a.name == name).unwrap();
        // 0x0d680055 portions per day: 2 bytes, 6.
        let report = json!({"hex":"0002050d6800550200 06".replace(' ', "")});
        assert_eq!(
            attribute("portions_per_day").decode(&report),
            Some(json!(6))
        );
        assert_eq!(attribute("child_lock").decode(&report), None);
        // Schedule text both ways.
        let schedule = hex::encode(b"7f07000200,1f12000100\0");
        let report = json!({"hex":format!("000209080008c8{:02x}{schedule}", schedule.len() / 2)});
        assert_eq!(
            attribute("schedule").decode(&report),
            Some(json!("everyday 07:00 2; workdays 18:00 1"))
        );
        let wire = prepare(
            &feeder,
            "vendor.set",
            &json!({"schedule": "everyday 07:00 2; workdays 18:00 1"}),
        )
        .unwrap();
        let frame = hex::decode(wire["value"]["hex"].as_str().unwrap()).unwrap();
        assert_eq!(&frame[3..8], &[0x08, 0x00, 0x08, 0xc8, 22]);
        assert_eq!(&frame[8..], b"7f07000200,1f12000100\0");
        // Feeding report "01 2": manual, two portions.
        let report =
            json!({"hex":format!("0002090415 02bc04{}", hex::encode("01 2")).replace(' ', "")});
        assert_eq!(
            attribute("feeding_source").decode(&report),
            Some(json!("manual"))
        );
        assert_eq!(attribute("feeding_size").decode(&report), Some(json!(2)));
        assert!(prepare(&feeder, "vendor.set", &json!({"feeding_size": 1})).is_err());
        let wire = prepare(&feeder, "vendor.set", &json!({"serving_size": 3})).unwrap();
        let frame = hex::decode(wire["value"]["hex"].as_str().unwrap()).unwrap();
        assert_eq!(&frame[3..], &[0x0e, 0x5c, 0x00, 0x55, 4, 0, 0, 0, 3]);
        let toilet = matching("LUMI", "aqara.toilet.acn002").unwrap();
        let wire = prepare(&toilet, "vendor.set", &json!({"water_temp": "temp_35c"})).unwrap();
        let frame = hex::decode(wire["value"]["hex"].as_str().unwrap()).unwrap();
        assert_eq!(&frame[3..], &[0x0e, 0x32, 0x00, 0x55, 4, 0, 0, 0, 3]);
        let occupancy = toilet
            .attributes()
            .iter()
            .find(|a| a.name == "occupancy_status")
            .unwrap();
        assert_eq!(
            occupancy.decode(&json!({"hex":"0002010301005501 01".replace(' ', "")})),
            Some(json!(true))
        );
    }

    #[test]
    fn bath_heater_packed_state_reads_and_writes_its_fields() {
        let heater = matching("LUMI", "lumi.bhf_light.acn001").unwrap();
        // Target 22.5 °C, current 21.0 °C, powered warm mode, medium fan with swing on.
        let packed: u64 = (2250 << 48) | (2100 << 32) | (0x10 << 24) | (0x1c << 16) | 0xfffe;
        let decoded = heater.decode(1, LUMI_CLUSTER, 0x024f, &json!(packed.to_string()));
        let get = |name: &str| {
            decoded
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("current_heating_setpoint"), Some(json!(22.5)));
        assert_eq!(get("local_temperature"), Some(json!(21.0)));
        assert_eq!(get("operating_mode"), Some(json!("warm")));
        assert_eq!(get("system_mode"), Some(json!("heat")));
        assert_eq!(get("running_state"), Some(json!("heat")));
        assert_eq!(get("heater_power"), Some(json!(true)));
        assert_eq!(get("fan_mode"), Some(json!("medium")));
        assert_eq!(get("swing_mode"), Some(json!("on")));
        let wire = prepare(
            &heater,
            "vendor.set",
            &json!({"current_heating_setpoint": 30}),
        )
        .unwrap();
        assert_eq!(wire["value"], (3000u64 << 48) | 0x0000_ffff_ffff_ffff);
        let wire = prepare(&heater, "vendor.set", &json!({"system_mode": "off"})).unwrap();
        assert_eq!(wire["value"], 0xffff_ffff_0fff_fffc_u64);
        let wire = prepare(&heater, "vendor.set", &json!({"operating_mode": "dry"})).unwrap();
        assert_eq!(wire["value"], 0xffff_ffff_13ff_ffff_u64);
        // Fan speed keeps the observed swing.
        let observed = |name: &str| (name == "swing_mode").then(|| json!("off"));
        let wire = prepare_with(
            &heater,
            "vendor.set",
            &json!({"fan_mode": "high"}),
            &observed,
        )
        .unwrap();
        assert_eq!(wire["value"], 0xffff_ffff_ff2d_ffff_u64);
        assert!(prepare(&heater, "vendor.set", &json!({"fan_mode": "high"})).is_err());
        assert!(
            prepare(
                &heater,
                "vendor.set",
                &json!({"current_heating_setpoint": 50})
            )
            .is_err()
        );
        // The prompt-tone mute hours are minutes since midnight in two halves.
        assert_eq!(
            heater.decode(1, LUMI_CLUSTER, 0x0257, &json!((420u32 << 16) | 1320)),
            [
                ("mute_prompt_start_time", json!("22:00")),
                ("mute_prompt_end_time", json!("07:00"))
            ]
        );
        let observed = |name: &str| (name == "mute_prompt_end_time").then(|| json!("07:00"));
        let wire = prepare_with(
            &heater,
            "vendor.set",
            &json!({"mute_prompt_start_time": "21:30"}),
            &observed,
        )
        .unwrap();
        assert_eq!(wire["value"], (420u32 << 16) | 1290);
    }

    #[test]
    fn strip_segments_follow_its_length_and_level() {
        let strip = matching("LUMI", "lumi.light.acn132").unwrap();
        // 3 m: 15 segments; level 100.
        let observed = |name: &str| match name {
            "length" => Some(json!(3.0)),
            "level" => Some(json!(100)),
            _ => None,
        };
        let wire = prepare_with(
            &strip,
            "vendor.set",
            &json!({"effect_segments": "odd"}),
            &observed,
        )
        .unwrap();
        // Segments 1, 3, ..., 15: bits 63, 61, ..., 49.
        assert_eq!(wire["value_hex"], "08aaaa000000000000");
        let wire = prepare_with(
            &strip,
            "vendor.set",
            &json!({"segment_colors": "1-2=#000000"}),
            &observed,
        )
        .unwrap();
        assert_eq!(
            wire["writes"][0]["value_hex"],
            "130101010f64c000000000000000000000000014"
        );
        assert!(
            prepare_with(
                &strip,
                "vendor.set",
                &json!({"effect_segments": "16"}),
                &observed
            )
            .is_err()
        );
        // Without a reported length the strip is taken as 2 m (10 segments).
        assert_eq!(
            prepare(&strip, "vendor.set", &json!({"effect_segments": ""})).unwrap()["value_hex"],
            "08ffc0000000000000"
        );
        assert_eq!(segment_mask("middle-third", 15), segment_mask("6-10", 15));
    }

    #[test]
    fn effect_colours_encode_as_scaled_xy() {
        let bulb = matching("LUMI", "lumi.light.agl001").unwrap();
        let wire = prepare(
            &bulb,
            "vendor.set",
            &json!({"effect_colors": "#ff0000, #000000"}),
        )
        .unwrap();
        // Two colours: red at x 0.6400, y 0.3300 (sRGB primary), then black.
        let (x, y) = xy(255, 0, 0);
        assert_eq!((x, y), (41942, 21627));
        assert_eq!(wire["value_hex"], format!("0a0002{x:04x}{y:04x}00000000"));
        assert_eq!(
            bulb.capability()["properties"]["effect_colors"]["access"],
            "write"
        );
        for invalid in [
            "",
            "#ff00",
            "red",
            "#ff0000,#ff0000,#ff0000,#ff0000,#ff0000,#ff0000,#ff0000,#ff0000,#ff0000",
        ] {
            assert!(
                prepare(&bulb, "vendor.set", &json!({"effect_colors": invalid})).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn choices_zone_masks_and_time_windows_encode_their_own_writes() {
        // JT-BZ-01AQ/A: the buzzer writes a command value, then the manual-mute flag.
        let gas = matching("LUMI", "lumi.sensor_gas.acn02").unwrap();
        let wire = prepare(&gas, "vendor.set", &json!({"buzzer": "alarm"})).unwrap();
        assert_eq!(
            wire["writes"],
            json!([
                {"cluster":0xfcc0,"attribute":0x013f,"type":0x23,"value_hex":"013c0000"},
                {"cluster":0xfcc0,"attribute":0x0126,"type":0x20,"value_hex":"00"}
            ])
        );
        assert_eq!(wire["manufacturer"], 0x115f);
        assert!(prepare(&gas, "vendor.set", &json!({"buzzer": "loud"})).is_err());
        assert_eq!(gas.capability()["properties"]["buzzer"]["access"], "write");
        // The smoke detector uses 0x013E.
        let smoke = matching("LUMI", "lumi.sensor_smoke.acn03").unwrap();
        let wire = prepare(&smoke, "vendor.set", &json!({"buzzer": "mute"})).unwrap();
        assert_eq!(wire["writes"][0]["attribute"], 0x013e);
        assert_eq!(wire["writes"][0]["value_hex"], "003c0000");
        // ZNCLDJ14LM: calibration reads back; open moves through Multistate Output, and the
        // reported state cannot be set.
        let c2 = matching("LUMI", "lumi.curtain.hagl07").unwrap();
        assert_eq!(
            c2.decode(1, LUMI_CLUSTER, 0x0402, &json!(true)),
            [("limits_calibration", json!("calibrated"))]
        );
        let open = prepare(&c2, "vendor.set", &json!({"limits_calibration": "open"})).unwrap();
        assert_eq!(
            open["writes"],
            json!([{"cluster":0x0013,"attribute":0x0055,"type":0x21,"value_hex":"0100"}])
        );
        assert!(
            prepare(
                &c2,
                "vendor.set",
                &json!({"limits_calibration": "calibrated"})
            )
            .is_err()
        );
        assert_eq!(
            c2.capability()["properties"]["limits_calibration"]["access"],
            "read_write"
        );
        // FP300: the zone mask after its prefix; FP310: the distance its low zones cover.
        let fp300 = matching("LUMI", "lumi.sensor_occupy.agl8").unwrap();
        assert_eq!(
            fp300.decode(1, LUMI_CLUSTER, 0x019a, &json!({"hex":"0003ff0f00"})),
            [("detection_range", json!(4095))]
        );
        let wire = prepare(&fp300, "vendor.set", &json!({"detection_range": 4095})).unwrap();
        assert_eq!(wire["value_hex"], "050003ff0f00");
        assert!(
            prepare(
                &fp300,
                "vendor.set",
                &json!({"detection_range": 16_777_216})
            )
            .is_err()
        );
        assert!(prepare(&fp300, "vendor.set", &json!({"detection_range": -1})).is_err());
        let fp310 = matching("LUMI", "lumi.sensor_occupy.acn1").unwrap();
        assert_eq!(
            fp310.decode(1, LUMI_CLUSTER, 0x019a, &json!({"hex":"00033f0000"})),
            [("detection_range", json!(1.5))]
        );
        let wire = prepare(&fp310, "vendor.set", &json!({"detection_range": 2.0})).unwrap();
        assert_eq!(wire["value_hex"], "050003ff0000");
        assert_eq!(
            prepare(&fp310, "vendor.set", &json!({"detection_range": 0})).unwrap()["value_hex"],
            "050003000000"
        );
        assert!(prepare(&fp310, "vendor.set", &json!({"detection_range": 6.5})).is_err());
        // Both ends of the LED-off window share one uint32; setting one keeps the other.
        let window = u32::from_le_bytes([22, 0, 7, 30]);
        assert_eq!(
            fp300.decode(1, LUMI_CLUSTER, 0x023e, &json!(window)),
            [
                ("schedule_start_time", json!("22:00")),
                ("schedule_end_time", json!("07:30"))
            ]
        );
        assert!(
            fp300
                .decode(1, LUMI_CLUSTER, 0x023e, &json!(u32::MAX))
                .is_empty()
        );
        let observed = |name: &str| (name == "schedule_end_time").then(|| json!("07:30"));
        let wire = prepare_with(
            &fp300,
            "vendor.set",
            &json!({"schedule_start_time": "21:05"}),
            &observed,
        )
        .unwrap();
        assert_eq!(wire["value"], u32::from_le_bytes([21, 5, 7, 30]));
        // Without an observed start, the other end is midnight.
        let wire = prepare(&fp300, "vendor.set", &json!({"schedule_end_time": "6:30"})).unwrap();
        assert_eq!(wire["value"], u32::from_le_bytes([0, 0, 6, 30]));
        for invalid in ["24:00", "7", "07:60", "a:00", "007:00"] {
            assert!(
                prepare(
                    &fp300,
                    "vendor.set",
                    &json!({"schedule_start_time": invalid})
                )
                .is_err(),
                "{invalid}"
            );
        }
        // Curtain motors that read their position back after reports.
        let curtain = matching("LUMI", "lumi.curtain.hagl04").unwrap();
        assert!(curtain.has(reports::READ_POSITION_ANALOG));
        assert_eq!(
            prepare(&curtain, "vendor.read_position", &json!({})).unwrap()["groups"],
            json!([{"endpoint":1,"cluster":0x000d,"manufacturer":null,"attributes":[0x0055]}])
        );
        assert!(curtain.capability()["commands"]["vendor.read_position"].is_object());
        assert!(prepare(&fp300, "vendor.read_position", &json!({})).is_err());
        assert!(
            matching("LUMI", "lumi.curtain")
                .unwrap()
                .has(reports::READ_POSITION_BASIC)
        );
        assert!(
            matching("LUMI", "lumi.curtain.acn002")
                .unwrap()
                .has(reports::READ_POSITION_MULTISTATE)
        );
        assert!(
            matching("LUMI", "lumi.airmonitor.acn01")
                .unwrap()
                .has(reports::OUTAGE_RESTORE)
        );
    }

    #[test]
    fn tuya_commands_inching_and_derived_values() {
        // TS0002 relay: each endpoint's countdown is On With Timed Off (0x42) with the time
        // twice after a zero control byte, and reads back from its own endpoint's 0x4001.
        let relay = matching("_TZ3210_5ksufhqi", "TS0002").unwrap();
        let wire = prepare(&relay, "vendor.set", &json!({"countdown_l2": 300})).unwrap();
        assert_eq!(
            (
                &wire["op"],
                &wire["cluster"],
                &wire["command"],
                &wire["endpoint"]
            ),
            (&json!("zcl.command"), &json!(6), &json!(0x42), &json!(2))
        );
        assert_eq!(wire["payload_hex"], "002c012c01");
        assert!(prepare(&relay, "vendor.set", &json!({"countdown_l1": 43_201})).is_err());
        assert_eq!(
            relay.decode(2, 0x0006, 0x4001, &json!(300)),
            [("countdown_l2", json!(300.0))]
        );
        // Inching records: endpoint 1 enabled for 30 s, endpoint 2 (state 2 + 1) for 30 s.
        assert_eq!(
            relay.decode(1, 0xe000, 0xd003, &json!("AQAeAwAe")),
            [
                ("inching_control_1", json!("ENABLE")),
                ("inching_time_1", json!(30)),
                ("inching_control_2", json!("ENABLE")),
                ("inching_time_2", json!(30))
            ]
        );
        // A flag is sent with the observed time only; a time keeps the observed flag, or off.
        assert!(
            prepare(
                &relay,
                "vendor.set",
                &json!({"inching_control_2": "ENABLE"})
            )
            .is_err()
        );
        let time = |name: &str| (name == "inching_time_2").then(|| json!(30));
        let wire = prepare_with(
            &relay,
            "vendor.set",
            &json!({"inching_control_2": "ENABLE"}),
            &time,
        )
        .unwrap();
        assert_eq!(
            (&wire["cluster"], &wire["command"], &wire["payload_hex"]),
            (&json!(0xe000), &json!(0xfb), &json!(hex::encode("AwAe")))
        );
        let wire = prepare(&relay, "vendor.set", &json!({"inching_time_1": 45})).unwrap();
        assert_eq!(wire["payload_hex"], hex::encode("AAAt"));
        let enabled = |name: &str| (name == "inching_control_1").then(|| json!("ENABLE"));
        let wire = prepare_with(
            &relay,
            "vendor.set",
            &json!({"inching_time_1": 45}),
            &enabled,
        )
        .unwrap();
        assert_eq!(wire["payload_hex"], hex::encode("AQAt"));
        assert!(prepare(&relay, "vendor.set", &json!({"inching_time_1": 0})).is_err());
        // RGBCCT controller: do not disturb and the start-up colour are write-only commands.
        let light = matching("_TZ3210_hzy4rjz3", "TS0505B").unwrap();
        let wire = prepare(&light, "vendor.set", &json!({"do_not_disturb": true})).unwrap();
        assert_eq!(
            (&wire["cluster"], &wire["command"], &wire["payload_hex"]),
            (&json!(0x0300), &json!(0xfa), &json!("01"))
        );
        let wire = prepare(
            &light,
            "vendor.set",
            &json!({"color_power_on_behavior": "previous"}),
        )
        .unwrap();
        assert_eq!(wire["payload_hex"], "000100000000000000000000");
        assert!(
            prepare(
                &light,
                "vendor.set",
                &json!({"color_power_on_behavior": "last"})
            )
            .is_err()
        );
        assert_eq!(
            light.capability()["properties"]["do_not_disturb"]["access"],
            "write"
        );
        assert!(light.decode(1, 0x0300, 0x0000, &json!(1)).is_empty());
        assert!(light.wire().all(|(_, cluster, _)| cluster != 0x0300));
        // NodOn pilot wire: set with its cluster's command 0x00 and NodOn's code, read back
        // from the reported mode attribute.
        let heater = matching("NodOn", "SIN-4-FP-21").unwrap();
        let wire = prepare(&heater, "vendor.set", &json!({"pilot_wire_mode": "eco"})).unwrap();
        assert_eq!(
            (
                &wire["cluster"],
                &wire["command"],
                &wire["manufacturer"],
                &wire["payload_hex"]
            ),
            (&json!(0xfc00), &json!(0), &json!(0x128b), &json!("02"))
        );
        assert_eq!(
            heater.decode(1, 0xfc00, 0x0000, &json!(4)),
            [("pilot_wire_mode", json!("comfort_-1"))]
        );
        assert!(heater.decode(1, 0xfc00, 0x0000, &json!(6)).is_empty());
        assert!(
            heater
                .wire()
                .any(|(_, cluster, attribute)| (cluster, attribute) == (0xfc00, 0))
        );
        assert_eq!(
            heater.capability()["properties"]["pilot_wire_mode"]["access"],
            "read_write"
        );
        // Dimmer: the minimum brightness is the high byte, written with 0xFF below it.
        let dimmer = matching("_TYZB01_qezuin6k", "TS110F").unwrap();
        assert_eq!(
            dimmer.decode(1, 0x0008, 0xfc00, &json!(0x0aff)),
            [("min_brightness", json!(10))]
        );
        let wire = prepare(&dimmer, "vendor.set", &json!({"min_brightness": 20})).unwrap();
        assert_eq!(
            (&wire["value"], &wire["value_hex"]),
            (&json!(0x14ff), &json!("ff14"))
        );
        assert!(prepare(&dimmer, "vendor.set", &json!({"min_brightness": 256})).is_err());
        // Candeo: level 10 is kept as 4 + round(10 × 4.6615756) = 51; levels 0 to 50.
        let candeo = matching("Candeo", "C203").unwrap();
        assert_eq!(
            candeo.decode(1, 0x0000, 0x7809, &json!(51)),
            [("minimum_brightness_level", json!(10))]
        );
        let wire = prepare(
            &candeo,
            "vendor.set",
            &json!({"minimum_brightness_level": 10}),
        )
        .unwrap();
        assert_eq!(
            (&wire["value"], &wire["value_hex"]),
            (&json!(51), &json!("33"))
        );
        for invalid in [json!(51), json!(-1), json!(2.5)] {
            assert!(
                prepare(
                    &candeo,
                    "vendor.set",
                    &json!({"minimum_brightness_level": invalid})
                )
                .is_err(),
                "{invalid}"
            );
        }
        // Develco and frient: the primary software version joined with dots, the hardware
        // version as one number; both read-only.
        let plug = matching("frient A/S", "SPLZB-131").unwrap();
        assert_eq!(
            plug.decode(2, 0x0000, 0x8000, &json!({"hex":"010402"})),
            [("software_build_id", json!("1.4.2"))]
        );
        assert_eq!(
            plug.decode(2, 0x0000, 0x8020, &json!({"hex":"010402"})),
            [("hardware_version", json!(142))]
        );
        assert!(prepare(&plug, "vendor.set", &json!({"software_build_id": "1.4.3"})).is_err());
    }

    #[test]
    fn write_only_settings_send_their_value_and_decode_no_report() {
        // Schneider CCT5015-0001 `lift_duration`: Window Covering 0xE000 with the Schneider
        // code, written and never read; Stello STLO-23 `peak_demand_icon`: hours kept as seconds.
        for (model, name, value, raw, attribute) in [
            (
                "PUCK/SHUTTER/1",
                "lift_duration",
                json!(120),
                json!(120),
                0xe000,
            ),
            ("STLO-23", "peak_demand_icon", json!(2), json!(7200), 0x4105),
        ] {
            let vendor = matching("", model).unwrap();
            let device = vendor.device.unwrap();
            let a = device.attributes.iter().find(|a| a.name == name).unwrap();
            assert!(!a.read && !readable(a), "{name}");
            assert_eq!(a.decode(&raw), None, "{name}: a report is no reading");
            assert!(!vendor.wire().any(|(_, _, id)| id == attribute), "{name}");
            let wire = prepare(&vendor, "vendor.set", &json!({name: value})).unwrap();
            assert_eq!(wire["op"], "zcl.write");
            assert_eq!(wire["attribute"], attribute);
            assert_eq!(wire["value"], raw, "{name}");
            assert_eq!(vendor.capability()["properties"][name]["access"], "write");
            // Both devices have no other setting: nothing is read, at setup or on request.
            assert!(!vendor.reads(), "{name}");
            assert!(
                prepare(&vendor, "vendor.read", &json!({})).is_err(),
                "{name}"
            );
        }
        let schneider = matching("", "PUCK/SHUTTER/1").unwrap();
        assert_eq!(
            prepare(&schneider, "vendor.set", &json!({"lift_duration": 120})).unwrap()["manufacturer"],
            0x105e
        );
    }

    #[test]
    fn standard_properties_read_and_write_the_devices_own_way() {
        // Stelpro: heating while the demand is 10 % or more, eco mode (0x401C 5) as auto.
        let stelpro = matching("", "MaestroStat").unwrap();
        for (demand, heating) in [(10, true), (100, true), (9, false), (0, false)] {
            assert_eq!(
                stelpro.standard_decode(0x0201, 0x0008, &json!(demand)),
                [("heating", Some(json!(heating)))]
            );
        }
        assert_eq!(
            stelpro.standard_decode(0x0201, 0x401c, &json!(5)),
            [("system_mode", Some(json!("auto")))]
        );
        assert_eq!(
            stelpro.standard_decode(0x0201, 0x401c, &json!(4)),
            [("system_mode", None)]
        );
        assert!(
            stelpro
                .standard_decode(0x0201, 0x0012, &json!(2000))
                .is_empty()
        );
        // Read-only, so no standard action is redirected; the table's own capability keeps
        // its settings and leaves standard properties to the thermostat.
        assert!(stelpro.redefined(0x0201, "system_mode").is_none());
        let capability = stelpro.capability();
        assert!(capability["properties"].get("heating").is_none());
        assert_eq!(
            capability["properties"]["outdoor_temperature_display"]["access"],
            "write"
        );
        // Acova: its own system mode values, written instead of the standard ones; ALCANTARA2's
        // local temperature is no reading.
        let acova = matching("", "ALCANTARA2 D1.00P1.01Z1.00").unwrap();
        assert_eq!(
            acova.standard_decode(0x0201, 0x001c, &json!(3)),
            [("system_mode", Some(json!("auto")))]
        );
        assert_eq!(
            acova.standard_decode(0x0201, 0x0000, &json!(2150)),
            [("local_temperature", None)]
        );
        let a = acova.redefined(0x0201, "system_mode").unwrap();
        let wire = standard_write(a, &json!({"system_mode": "away_or_vacation"})).unwrap();
        assert_eq!(
            (
                &wire["op"],
                &wire["attribute"],
                &wire["value"],
                &wire["value_hex"]
            ),
            (&json!("zcl.write"), &json!(0x001c), &json!(4), &json!("04"))
        );
        assert!(standard_write(a, &json!({"system_mode": "cool"})).is_err());
        assert!(standard_write(a, &json!({"system_mode": "heat", "other": 1})).is_err());
        assert!(
            acova
                .redefined(0x0201, "occupied_heating_setpoint")
                .is_none()
        );
    }

    #[test]
    fn sentinels_colours_clocks_times_and_presses_convert_as_devices_keep_them() {
        let attribute = |v: &Vendor, name: &str| {
            v.attributes()
                .iter()
                .find(|a| a.name == name)
                .unwrap_or_else(|| panic!("{name}"))
        };
        // Sinopé floor limits: -32768 is off; the auxiliary load 65535 is disabled.
        let thermostat = matching("", "TH1400ZB").unwrap();
        let floor = attribute(&thermostat, "floor_max_heat_setpoint");
        assert_eq!(floor.decode(&json!(-32768)), Some(json!("off")));
        assert_eq!(
            floor.decode(&json!(2850)).and_then(|v| v.as_f64()),
            Some(28.5)
        );
        assert_eq!(floor.encode(&json!("off")).unwrap(), json!(-32768));
        assert_eq!(floor.encode(&json!(28.5)).unwrap(), json!(2850));
        assert!(floor.encode(&json!("on")).is_err());
        let aux = attribute(&thermostat, "aux_connected_load");
        assert_eq!(aux.decode(&json!(65535)), Some(json!("disabled")));
        assert_eq!(
            aux.decode(&json!(1500)).and_then(|v| v.as_f64()),
            Some(1500.0)
        );
        // The displayed time: written as seconds since 2000 or "now", never read.
        let time = attribute(&thermostat, "thermostat_time");
        assert!(!readable(time) && time.decode(&json!(1)).is_none());
        assert_eq!(time.encode(&json!(86_400)).unwrap(), json!(86_400));
        assert!(time.encode(&json!(-1)).is_err());
        assert!(time.encode(&json!("now")).unwrap().as_u64().unwrap() > 800_000_000);
        assert_eq!(local_seconds_since_2000(946_684_800 + 3600, 7200), 3 * 3600);
        assert_eq!(local_seconds_since_2000(0, 0), 0);
        // LED colours: red + green × 256 + blue × 65536, write-only.
        let switch = matching("", "SW2500ZB").unwrap();
        let led = attribute(&switch, "led_color_on");
        assert_eq!(
            led.encode(&json!("#0a1428")).unwrap(),
            json!(0x0a | (0x14 << 8) | (0x28 << 16))
        );
        assert!(led.encode(&json!("0a1428")).is_err());
        assert!(led.decode(&json!(5)).is_none());
        // The action report only configures reporting: no setting, reading or write.
        let press = attribute(&switch, "action_report");
        assert!(!readable(press) && press.decode(&json!(2)).is_none());
        assert!(press.encode(&json!(1)).is_err());
        assert!(
            switch.capability()["properties"]
                .get("action_report")
                .is_none()
        );
        assert!(
            switch
                .wire()
                .any(|(_, cluster, id)| (cluster, id) == (0xff01, 0x0054))
        );
        // Times of day kept as seconds; whole days wrap.
        let sensor = matching("", "Presence_Sensor_v2").unwrap();
        let start = attribute(&sensor, "min_time");
        assert_eq!(start.decode(&json!(27_000 + 86_400)), Some(json!("07:30")));
        assert_eq!(start.encode(&json!("22:15")).unwrap(), json!(80_100));
        assert!(start.encode(&json!("25:00")).is_err());
        // A state from a threshold, read as a Boolean.
        let din = matching("", " DIN power consumption module").unwrap();
        let alarm = attribute(&din, "power_alarm_active");
        assert_eq!(alarm.decode(&json!(1)), Some(json!(true)));
        assert_eq!(alarm.decode(&json!(0)), Some(json!(false)));
        assert!(alarm.encode(&json!(true)).is_err());
    }

    fn device_model(device: &Device) -> (&'static str, &'static str) {
        let (model, manufacturer, _) = spec::FINGERPRINTS
            .iter()
            .find(|(_, _, i)| std::ptr::eq(&spec::DEVICES[*i as usize], device))
            .unwrap();
        (model, manufacturer)
    }
}
