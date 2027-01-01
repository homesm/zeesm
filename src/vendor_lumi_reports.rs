//! Aqara/Xiaomi (Lumi) heartbeat and manufacturer-attribute values. Lumi devices pack readings
//! into TLV heartbeats (Basic 0xFF01, 0xFCC0 0x00F7) and report others as plain 0xFCC0
//! attributes; both share one key space whose meaning depends on the model.
//!
//! Key meanings, model scopes and scales are protocol facts of these devices as documented by
//! zigbee-herdsman-converters (MIT, commit fff5ded, src/lib/lumi.ts `numericAttributes2Payload`);
//! the table form and code are original. Relay states, cover positions and motor states that the
//! standard On/Off and Window Covering clusters already report, keys upstream leaves undecoded,
//! and generic switch settings served by imported manufacturer attributes are not included.
use serde_json::{Value, json};

// Generated tables keep their generator layout; cargo fmt leaves them alone.
#[rustfmt::skip]
#[path = "vendor_lumi_models.rs"]
mod models;

pub struct Model {
    pub key: &'static str,
    pub model: &'static str,
    /// The definition decodes energy, mains voltage, current and power.
    pub metering: bool,
    /// A door sensor reporting contact as the On/Off attribute (0 = closed contact).
    pub contact: bool,
    /// A remote reporting presses as On/Off attribute changes.
    pub onoff_action: bool,
    /// Feature bits below.
    pub features: u32,
    /// Heartbeat voltage (mV) read as 0 % and 100 % battery; (0, 0) when the definition gives
    /// no range.
    pub battery: (u16, u16),
    /// Heartbeat keys of the battery voltage and, when the device reports one, its own battery
    /// percentage (0 when it does not); (1, 0) by default.
    pub battery_keys: (u16, u16),
}
/// Write event mode (0xFCC0 0x0009 = 1) during setup so buttons report events.
pub const EVENT_MODE: u32 = 1;
/// Answer a 0xFCC0 0x00FC "false" report with "true" so the device stays joined.
pub const PREVENT_LEAVE: u32 = 2;
/// Occupancy is only ever reported as detected; the gateway clears it after a timeout.
pub const MOTION: u32 = 4;
/// 0xFCC0 0x0112 reports motion together with illuminance offset by 65536.
pub const MOTION_ILLUMINANCE: u32 = 8;
/// Illuminance Measurement carries plain lux rather than the logarithmic ZCL value.
pub const PLAIN_ILLUMINANCE: u32 = 16;
/// Temperature and pressure readings outside the sensor's range are dropped.
pub const BOUNDED_CLIMATE: u32 = 32;
/// Vibration sensor: shake, triple strike and movement events (lumi.ts `lumiVibration`).
pub const VIBRATION: u32 = 64;
/// Older vibration sensor: vibration, tilt and drop on Door Lock with angles and strength.
pub const VIBRATION_ANALOG: u32 = 128;
/// CO2 Measurement carries ppm rather than the ZCL fraction of one.
pub const PLAIN_CO2: u32 = 256;
/// Press and release are separate On/Off reports; a press held a second is a hold.
pub const PRESS_TIMING: u32 = 512;
/// 0xFCC0 0x01F3 = 1 is a "static" event (lumi.ts `lumiStaticStateAction`).
pub const STATIC_STATE: u32 = 1024;
/// 0xFCC0 0x028C reports slider gestures (lumi.ts `lumiSlider`).
pub const SLIDER: u32 = 2048;
/// Analog Input carries VOC in ppb rather than active power (lumi.ts `lumiVoc`).
pub const VOC: u32 = 4096;
/// Curtain motors whose reported position is unreliable: the gateway reads Analog Output back
/// after any Analog Output report, after Basic 0x0404 reports the motor stopped (0), or
/// after a Multistate Output stop state (above 1) (lumi.ts `lumiReadPositionOnReport`).
pub const READ_POSITION_ANALOG: u32 = 8192;
pub const READ_POSITION_BASIC: u32 = 16384;
pub const READ_POSITION_MULTISTATE: u32 = 32768;
pub const READ_POSITION: u32 =
    READ_POSITION_ANALOG | READ_POSITION_BASIC | READ_POSITION_MULTISTATE;
/// The device forgets its bindings and reporting after a power loss without announcing
/// itself: a rising heartbeat power-outage count runs device setup again (lumi.ts
/// `lumiOutageCountRestoreBindReporting`).
pub const OUTAGE_RESTORE: u32 = 65536;
/// Aqara door locks reporting events and lock states on Door Lock as byte strings (S2,
/// S2 Pro) or numbers (ZNMS11LM), lumi.ts `lumi_door_lock_report`.
pub const LOCK_REPORT: u32 = 131_072;
pub const LOCK_REPORT_NUMERIC: u32 = 262_144;
/// Power Configuration battery alarm mask 1 is a low battery (`lumi_door_lock_low_battery`).
pub const LOCK_LOW_BATTERY: u32 = 524_288;
/// A6121 lock cylinder key reports on Basic 0xFF30 (lumi.ts `lumi_lock_report`).
pub const KEY_REPORT: u32 = 1_048_576;
/// Wireless buttons that report only single presses on endpoints 3 and 4 (lumi.ts
/// `lumiAqaraH2EuShutterSwitchAction`).
pub const SINGLE_PRESS: u32 = 2_097_152;
/// FP1 presence regions: region settings and enter, leave, occupied and unoccupied events on
/// 0xFCC0 0x0151 (lumi.ts `lumi_presence_region_*`).
pub const REGIONS: u32 = 4_194_304;
/// Time cluster reads expect local seconds since 2000 (`customTimeResponse("2000_LOCAL")`).
pub const LOCAL_TIME: u32 = 8_388_608;
/// The older gas detector reports its sensitivity in IAS Zone 0xFFF0 (lumi.ts
/// `lumi_gas_sensitivity` fromZigbee).
pub const GAS_SENSITIVITY_REPORT: u32 = 16_777_216;
/// The cube T1 Pro's operation mode is written while the cube is awake: a failed write is sent
/// again when it next reports (lumi.ts `lumi_cube_operation_mode`).
pub const WAKE_MODE: u32 = 33_554_432;
/// Curtain motors that calibrate their limits automatically: reset, run to one end, mark it,
/// run to the other and mark it (lumi.ts `lumi_curtain_automatic_calibration_ZNCLDJ01LM`).
pub const AUTO_CALIBRATION: u32 = 67_108_864;
/// The W100 asks the gateway for its thermostat state (a 0xFFF2 frame ending 08 00 08 44),
/// which the gateway answers with its desired state (lumi.ts `w100_specific`).
pub const W100: u32 = 134_217_728;
/// The W600: window and valve-alarm flags in heartbeat key 0x9C, and sensor-binding requests
/// for the external temperature (lumi.ts `w600Heartbeat`, `w600ExternalTempSensor`).
pub const W600: u32 = 268_435_456;
/// Multistate Input present values are button actions, whichever endpoint reports them (lumi.ts
/// `lumi_action_multistate`, `lumiAction`).
pub const ACTIONS: u32 = 536_870_912;
/// Analog Input present value is active power, whichever endpoint reports it (lumi.ts
/// `lumi_power`, `lumiPower`).
pub const POWER: u32 = 1_073_741_824;
/// Whether an interviewed Aqara/Xiaomi device reads Time as local seconds since 2000.
pub fn local_epoch(manufacturer: &str, zigbee_model: &str) -> bool {
    (manufacturer.starts_with("LUMI") || zigbee_model.starts_with("lumi."))
        && model(zigbee_model).is_some_and(|m| m.has(LOCAL_TIME))
}
impl Model {
    pub fn has(&self, feature: u32) -> bool {
        self.features & feature != 0
    }
    /// Battery percentage for a heartbeat voltage, linear between the definition's range
    /// and rounded (zigbee-herdsman-converters `toPercentage`).
    pub fn battery_percentage(&self, millivolts: f64) -> Option<f64> {
        let (low, high) = self.battery;
        if high <= low || !millivolts.is_finite() {
            return None;
        }
        let v = millivolts.clamp(low.into(), high.into());
        Some(((v - f64::from(low)) / f64::from(high - low) * 100.0).round())
    }
    /// Seconds after the last detection before occupancy reads as clear: the configured
    /// detection interval when known, otherwise the model's default, plus two seconds.
    pub fn occupancy_timeout(&self, detection_interval: Option<f64>) -> Option<u64> {
        if !self.has(MOTION) {
            return None;
        }
        // `occupancy_with_timeout` (RTCGQ01LM, RTCGQ11LM): 90 s whatever the device's interval.
        if matches!(self.model, "RTCGQ01LM" | "RTCGQ11LM") {
            return Some(90);
        }
        let default = if self.model == "RTCGQ14LM" { 30 } else { 60 };
        let interval = detection_interval
            .filter(|v| v.is_finite() && (1.0..=65535.0).contains(v))
            .map_or(default, |v| v as u64);
        Some(interval + 2)
    }
}

/// The upstream model for an interviewed Lumi Zigbee model ID.
pub fn model(zigbee_model: &str) -> Option<&'static Model> {
    let zigbee_model = zigbee_model.trim_end_matches('\0');
    models::FINGERPRINTS
        .binary_search_by(|(id, _)| (*id).cmp(zigbee_model))
        .ok()
        .map(|i| &models::MODELS[models::FINGERPRINTS[i].1 as usize])
}
/// Every known Lumi Zigbee model ID.
pub fn zigbee_models() -> impl Iterator<Item = &'static str> {
    models::FINGERPRINTS.iter().map(|(id, _)| *id)
}
pub fn by_key(key: &str) -> Option<&'static Model> {
    models::MODELS
        .binary_search_by(|m| m.key.cmp(key))
        .ok()
        .map(|i| &models::MODELS[i])
}

pub enum Read {
    /// Value times the factor.
    Scale(f64),
    /// Value plus the offset.
    Offset(f64),
    /// The low 16 bits plus the offset (counters some routers pad with garbage).
    Low16(f64),
    /// Value times the factor, discarded outside [min, max].
    Bounded(f64, f64, f64),
    /// Values above the limit read as zero.
    Clamp(f64),
    /// True when the value equals this.
    Is(i64),
    /// Named values; 255 reads as unknown where listed.
    Lookup(&'static [(i64, &'static str)]),
    /// Presence: 0 false, 1 true, 255 unknown.
    Presence,
    /// Known key whose value is not reported for this model.
    Ignore,
}
pub enum Scope {
    Models(&'static [&'static str]),
    /// Every model.
    All,
    /// Models whose definitions meter energy.
    Metering,
}
pub struct Entry {
    pub key: u16,
    pub scope: Scope,
    pub property: &'static str,
    pub unit: &'static str,
    pub read: Read,
}
const fn e(
    key: u16,
    models: &'static [&'static str],
    property: &'static str,
    unit: &'static str,
    read: Read,
) -> Entry {
    Entry {
        key,
        scope: Scope::Models(models),
        property,
        unit,
        read,
    }
}
const fn all(key: u16, property: &'static str, unit: &'static str, read: Read) -> Entry {
    Entry {
        key,
        scope: Scope::All,
        property,
        unit,
        read,
    }
}
const fn metering(key: u16, property: &'static str, unit: &'static str, read: Read) -> Entry {
    Entry {
        key,
        scope: Scope::Metering,
        property,
        unit,
        read,
    }
}

const SENSITIVITY: &[(i64, &str)] = &[(1, "low"), (2, "medium"), (3, "high")];
const CUBE_MODE: &[(i64, &str)] = &[(0, "action_mode"), (1, "scene_mode")];
const GAS_SENSITIVITY: &[(i64, &str)] = &[(1, "15%LEL"), (2, "10%LEL")];
const GAS_STATE: &[(i64, &str)] = &[(0, "work"), (1, "preparation")];
const CLICK_MODE: &[(i64, &str)] = &[(1, "fast"), (2, "multi")];
const MONITORING: &[(i64, &str)] = &[(0, "undirected"), (1, "left_right")];
const APPROACH: &[(i64, &str)] = &[(0, "far"), (1, "medium"), (2, "near")];
const GAS: &[&str] = &["JT-BZ-01AQ/A"];
const SMOKE: &[&str] = &["JY-GZ-01AQ"];
const ALARMS: &[&str] = &["JT-BZ-01AQ/A", "JY-GZ-01AQ"];
const FP1: &[&str] = &["RTCZCGQ11LM"];
const CLIMATE: &[&str] = &["WSDCGQ01LM", "WSDCGQ11LM", "WSDCGQ12LM", "VOCKQJK11LM"];
const SLIDERS: &[&str] = &["ZNQBKG42LM", "ZNQBKG43LM", "ZNQBKG44LM", "ZNQBKG45LM"];
/// `lumiKnobRotation` readings that accompany a rotation action.
const KNOBS: &[&str] = &crate::vendor_lumi::KNOB_MODELS;
const CURTAIN_MOTOR: &[(i64, &str)] = &[(0, "closing"), (1, "opening"), (2, "stopped")];

/// Model-scoped entries precede the entry that applies to every other model with the same key.
pub static ENTRIES: &[Entry] = &[
    all(1, "voltage", "mV", Read::Scale(1.0)),
    e(2, GAS, "power_outage_count", "", Read::Offset(-1.0)),
    // A constant 25 °C on these models.
    e(
        3,
        &[
            "WXCJKG11LM",
            "WXCJKG12LM",
            "WXCJKG13LM",
            "MCCGQ14LM",
            "GZCGQ01LM",
            "JY-GZ-01AQ",
            "CTP-R01",
        ],
        "",
        "",
        Read::Ignore,
    ),
    all(3, "device_temperature", "°C", Read::Scale(1.0)),
    e(
        4,
        &[
            "WS-USC01",
            "WS-USC02",
            "WS-EUK01",
            "WS-EUK02",
            "QBKG27LM",
            "QBKG28LM",
            "QBKG29LM",
            "QBKG25LM",
            "QBKG38LM",
            "QBKG39LM",
            "ZNQBKG42LM",
            "ZNQBKG43LM",
            "ZNQBKG44LM",
            "ZNQBKG45LM",
        ],
        "mode_switch",
        "",
        Read::Lookup(&[(4, "anti_flicker_mode"), (1, "quick_mode")]),
    ),
    all(5, "power_outage_count", "", Read::Offset(-1.0)),
    e(
        6,
        &["MCCGQ11LM", "SJCGQ11LM"],
        "trigger_count",
        "",
        Read::Low16(-1.0),
    ),
    e(
        10,
        &["SSM-U01", "DLKZMK11LM", "SSM-U02", "DLKZMK12LM"],
        "switch_type",
        "",
        Read::Lookup(&[(1, "toggle"), (2, "momentary")]),
    ),
    e(11, &["RTCGQ11LM"], "illuminance", "lx", Read::Scale(1.0)),
    e(
        100,
        &["WXKG14LM", "WXKG16LM", "WXKG17LM"],
        "click_mode",
        "",
        Read::Lookup(CLICK_MODE),
    ),
    e(100, &["RTCGQ15LM"], "occupancy", "", Read::Is(1)),
    e(100, &["PS-S04D"], "presence", "", Read::Is(1)),
    e(
        100,
        CLIMATE,
        "temperature",
        "°C",
        Read::Bounded(0.01, -64.99, 64.99),
    ),
    e(100, &["MCCGQ11LM", "MCCGQ14LM"], "contact", "", Read::Is(0)),
    e(100, &["SJCGQ13LM"], "water_leak", "", Read::Is(1)),
    e(
        100,
        &["JTYJ-GD-01LM/BW"],
        "smoke_density",
        "",
        Read::Scale(1.0),
    ),
    e(
        100,
        &["JTQJ-BF-01LM/BW"],
        "gas_density",
        "",
        Read::Scale(1.0),
    ),
    e(561, SLIDERS, "action_slide_time", "ms", Read::Scale(1.0)),
    e(562, SLIDERS, "action_slide_speed", "mm/s", Read::Scale(1.0)),
    e(
        563,
        SLIDERS,
        "action_slide_relative_displacement",
        "",
        Read::Scale(1.0),
    ),
    e(
        769,
        SLIDERS,
        "action_slide_time_delta",
        "ms",
        Read::Scale(1.0),
    ),
    e(558, KNOBS, "action_rotation_angle", "°", Read::Scale(1.0)),
    e(
        560,
        KNOBS,
        "action_rotation_angle_speed",
        "°",
        Read::Scale(1.0),
    ),
    e(561, KNOBS, "action_rotation_time", "ms", Read::Scale(1.0)),
    e(
        562,
        KNOBS,
        "action_rotation_percent_speed",
        "%",
        Read::Scale(1.0),
    ),
    e(563, KNOBS, "action_rotation_percent", "%", Read::Scale(1.0)),
    e(100, &["GZCGQ01LM"], "illuminance", "lx", Read::Scale(1.0)),
    e(
        101,
        &["RTCGQ12LM", "RTCGQ14LM", "RTCGQ15LM"],
        "illuminance",
        "lx",
        Read::Clamp(65000.0),
    ),
    e(
        101,
        CLIMATE,
        "humidity",
        "%",
        Read::Bounded(0.01, 0.0, 100.0),
    ),
    e(
        101,
        &["ZNJLBL01LM", "ZNCLDJ12LM"],
        "battery",
        "%",
        Read::Scale(1.0),
    ),
    e(101, &["ZNCLBL01LM"], "battery", "%", Read::Scale(0.5)),
    e(101, FP1, "presence", "", Read::Presence),
    e(101, &["ZNXDD01LM"], "brightness", "", Read::Scale(1.0)),
    e(102, &["TH-S04D"], "battery", "%", Read::Scale(1.0)),
    e(
        102,
        &["WSDCGQ01LM", "WSDCGQ11LM"],
        "pressure",
        "hPa",
        Read::Scale(0.01),
    ),
    e(102, &["ZNXDD01LM"], "color_temp", "mired", Read::Scale(1.0)),
    e(103, FP1, "monitoring_mode", "", Read::Lookup(MONITORING)),
    e(103, &["PS-S04D"], "pir_detection", "", Read::Is(1)),
    e(
        105,
        &["RTCGQ13LM"],
        "motion_sensitivity",
        "",
        Read::Lookup(SENSITIVITY),
    ),
    e(105, FP1, "approach_distance", "", Read::Lookup(APPROACH)),
    e(
        105,
        &["RTCGQ14LM"],
        "detection_interval",
        "s",
        Read::Scale(1.0),
    ),
    e(
        106,
        &["RTCGQ14LM"],
        "motion_sensitivity",
        "",
        Read::Lookup(SENSITIVITY),
    ),
    e(107, &["RTCGQ14LM"], "trigger_indicator", "", Read::Is(1)),
    e(
        24,
        &["WT-A03E"],
        "battery",
        "%",
        Read::Bounded(1.0, 0.0, 100.0),
    ),
    // The E1 radiator valve's heartbeat (lumi.ts `trv.decodeHeartbeat`): setup mode (preset
    // 3), the setpoint it heats to, valve alarm and battery.
    e(101, &["SRTS-A01"], "setup", "", Read::Is(3)),
    e(
        102,
        &["SRTS-A01"],
        "local_temperature",
        "°C",
        Read::Scale(0.01),
    ),
    e(
        103,
        &["SRTS-A01"],
        "internal_heating_setpoint",
        "°C",
        Read::Scale(0.01),
    ),
    e(104, &["SRTS-A01"], "valve_alarm", "", Read::Is(1)),
    e(
        105,
        &["SRTS-A01"],
        "battery",
        "%",
        Read::Bounded(1.0, 0.0, 100.0),
    ),
    e(
        155,
        &["CTP-R01"],
        "operation_mode",
        "",
        Read::Lookup(CUBE_MODE),
    ),
    e(149, &["LLKZMK12LM"], "energy", "kWh", Read::Scale(0.001)),
    metering(149, "energy", "kWh", Read::Scale(1.0)),
    e(
        150,
        &["KD-R01D", "WS-K05E"],
        "mains_voltage",
        "V",
        Read::Scale(0.01),
    ),
    e(150, &["JTYJ-GD-01LM/BW"], "", "", Read::Ignore),
    metering(150, "mains_voltage", "V", Read::Scale(0.1)),
    e(151, &["LLKZMK11LM"], "current", "A", Read::Scale(1.0)),
    metering(151, "current", "A", Read::Scale(0.001)),
    e(152, &["DJT11LM"], "", "", Read::Ignore),
    metering(152, "power", "W", Read::Scale(1.0)),
    e(
        159,
        GAS,
        "gas_sensitivity",
        "",
        Read::Lookup(GAS_SENSITIVITY),
    ),
    e(
        159,
        &["MCCGQ13LM"],
        "detection_distance",
        "",
        Read::Lookup(&[(1, "10mm"), (2, "20mm"), (3, "30mm")]),
    ),
    e(160, GAS, "gas", "", Read::Is(1)),
    e(160, SMOKE, "smoke", "", Read::Is(1)),
    e(161, GAS, "gas_density", "%LEL", Read::Scale(1.0)),
    e(161, SMOKE, "smoke_density", "", Read::Scale(1.0)),
    e(162, ALARMS, "test", "", Read::Is(1)),
    e(163, ALARMS, "buzzer_manual_mute", "", Read::Is(1)),
    e(164, GAS, "state", "", Read::Lookup(GAS_STATE)),
    e(164, SMOKE, "heartbeat_indicator", "", Read::Is(1)),
    e(165, SMOKE, "linkage_alarm", "", Read::Is(1)),
    e(166, GAS, "linkage_alarm", "", Read::Is(1)),
    e(
        268,
        &["RTCGQ13LM", "RTCGQ14LM", "RTCZCGQ11LM", "PS-S04D"],
        "motion_sensitivity",
        "",
        Read::Lookup(SENSITIVITY),
    ),
    e(
        268,
        GAS,
        "gas_sensitivity",
        "",
        Read::Lookup(GAS_SENSITIVITY),
    ),
    e(294, ALARMS, "buzzer_manual_mute", "", Read::Is(1)),
    e(295, ALARMS, "test", "", Read::Is(1)),
    e(313, GAS, "state", "", Read::Lookup(GAS_STATE)),
    e(314, GAS, "gas", "", Read::Is(1)),
    e(314, SMOKE, "smoke", "", Read::Is(1)),
    e(315, GAS, "gas_density", "%LEL", Read::Scale(1.0)),
    e(315, SMOKE, "smoke_density", "", Read::Scale(1.0)),
    e(316, SMOKE, "heartbeat_indicator", "", Read::Is(1)),
    e(317, ALARMS, "buzzer_manual_alarm", "", Read::Is(1)),
    e(320, &["MCCGQ13LM"], "tamper", "", Read::Is(1)),
    e(
        322,
        &["RTCZCGQ11LM", "PS-S04D"],
        "presence",
        "",
        Read::Presence,
    ),
    e(
        323,
        FP1,
        "presence_event",
        "",
        Read::Lookup(&[
            (0, "enter"),
            (1, "leave"),
            (2, "left_enter"),
            (3, "right_leave"),
            (4, "right_enter"),
            (5, "left_leave"),
            (6, "approach"),
            (7, "away"),
        ]),
    ),
    e(324, FP1, "monitoring_mode", "", Read::Lookup(MONITORING)),
    e(326, FP1, "approach_distance", "", Read::Lookup(APPROACH)),
    e(331, ALARMS, "linkage_alarm", "", Read::Is(1)),
    e(332, ALARMS, "linkage_alarm_state", "", Read::Is(1)),
    e(338, &["RTCGQ14LM"], "trigger_indicator", "", Read::Is(1)),
    e(
        1032,
        &["ZNJLBL01LM"],
        "motor_speed",
        "",
        Read::Lookup(&[(0, "low"), (1, "medium"), (2, "high")]),
    ),
    e(1033, &["ZNJLBL01LM"], "charging_status", "", Read::Is(1)),
    e(1034, &["ZNJLBL01LM"], "battery", "%", Read::Scale(1.0)),
    e(1035, &["ZNCLBL01LM"], "voltage", "mV", Read::Scale(1.0)),
    e(
        1055,
        &["ZNCLBL01LM"],
        "target_position",
        "%",
        Read::Scale(1.0),
    ),
    e(
        1057,
        &["ZNCLBL01LM"],
        "motor_state",
        "",
        Read::Lookup(CURTAIN_MOTOR),
    ),
    e(
        1064,
        &["ZNCLBL01LM"],
        "hooks_state",
        "",
        Read::Lookup(&[
            (0, "unlocked"),
            (1, "locked"),
            (2, "locking"),
            (3, "unlocking"),
        ]),
    ),
    e(
        1065,
        &["ZNCLBL01LM"],
        "illuminance",
        "lx",
        Read::Scale(50.0),
    ),
];

impl Entry {
    fn applies(&self, model: Option<&Model>) -> bool {
        match self.scope {
            Scope::All => true,
            Scope::Metering => model.is_some_and(|m| m.metering),
            Scope::Models(list) => model.is_some_and(|m| list.contains(&m.model)),
        }
    }
    pub fn specific(&self) -> bool {
        matches!(self.scope, Scope::Models(_))
    }
    pub fn schema(&self) -> Value {
        let mut schema = match self.read {
            Read::Is(_) | Read::Presence => json!({"type":"boolean"}),
            Read::Lookup(values) => {
                json!({"type":"string","enum":values.iter().map(|(_, n)| *n).collect::<Vec<_>>()})
            }
            _ => json!({"type":"number"}),
        };
        schema["label"] = json!(self.property.replace('_', " "));
        schema["access"] = json!("read");
        if !self.unit.is_empty() {
            schema["unit"] = json!(self.unit);
        }
        schema
    }
    pub fn read(&self, value: f64) -> Option<Value> {
        Some(match self.read {
            Read::Scale(factor) => json!(value * factor),
            Read::Offset(offset) => json!(value + offset),
            Read::Low16(offset) => json!(((value as i64) & 0xffff) as f64 + offset),
            Read::Bounded(factor, min, max) => {
                let v = value * factor;
                if !(min..=max).contains(&v) {
                    return None;
                }
                json!(v)
            }
            Read::Clamp(limit) => json!(if value > limit { 0.0 } else { value }),
            Read::Is(n) => json!(value as i64 == n),
            Read::Lookup(values) => json!(values.iter().find(|(n, _)| *n == value as i64)?.1),
            Read::Presence => match value as i64 {
                0 => json!(false),
                1 => json!(true),
                255 => Value::Null,
                _ => return None,
            },
            Read::Ignore => return None,
        })
    }
}

/// The entry that decodes this key for this model: a model-scoped entry first, otherwise one
/// that applies to every model (or every metering model).
pub fn entry(key: u16, model: Option<&Model>) -> Option<&'static Entry> {
    let mut candidates = ENTRIES.iter().filter(|e| e.key == key && e.applies(model));
    let first = candidates.next()?;
    if first.specific() {
        return Some(first);
    }
    Some(
        ENTRIES
            .iter()
            .filter(|e| e.key == key && e.applies(model))
            .find(|e| e.specific())
            .unwrap_or(first),
    )
}
/// Every property this model can report, with its entry.
pub fn properties(model: Option<&Model>) -> impl Iterator<Item = &'static Entry> + '_ {
    let mut seen = std::collections::BTreeSet::new();
    ENTRIES
        .iter()
        .filter_map(move |e| entry(e.key, model).filter(|_| seen.insert(e.key)))
        .filter(|e| !matches!(e.read, Read::Ignore))
}
/// Whether plain 0xFCC0 attributes of this model are decoded through the table: every
/// known model reports some of its keys (metering, alarms, settings) that way.
pub fn has_attribute_entries(model: Option<&Model>) -> bool {
    model.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn models_resolve_and_entries_prefer_model_scope() {
        assert!(models::MODELS.windows(2).all(|w| w[0].key < w[1].key));
        assert!(models::FINGERPRINTS.windows(2).all(|w| w[0].0 < w[1].0));
        let weather = model("lumi.weather").unwrap();
        assert_eq!(weather.model, "WSDCGQ11LM");
        assert!(std::ptr::eq(by_key(weather.key).unwrap(), weather));
        assert_eq!(entry(100, Some(weather)).unwrap().property, "temperature");
        assert_eq!(
            entry(100, Some(weather)).unwrap().read(2150.0),
            Some(json!(21.5))
        );
        // Out-of-range temperatures are discarded.
        assert_eq!(entry(100, Some(weather)).unwrap().read(9000.0), None);
        // Model-scoped scales override the metering default; non-metering models get none.
        let relay = by_key("llkzmk12lm").unwrap();
        assert_eq!(
            entry(149, Some(relay)).unwrap().read(2500.0),
            Some(json!(2.5))
        );
        assert!(entry(149, Some(weather)).is_none());
        let opple = by_key("wxcjkg11lm").unwrap();
        assert!(matches!(entry(3, Some(opple)).unwrap().read, Read::Ignore));
        assert!(!properties(Some(opple)).any(|e| e.key == 3));
        // Unknown Lumi devices keep the common heartbeat entries only.
        let common: Vec<_> = properties(None).map(|e| e.property).collect();
        assert_eq!(
            common,
            ["voltage", "device_temperature", "power_outage_count"]
        );
        let motion = by_key("rtcgq14lm").unwrap();
        assert!(motion.has(MOTION) && motion.has(MOTION_ILLUMINANCE));
        assert_eq!(motion.occupancy_timeout(None), Some(32));
        assert_eq!(motion.occupancy_timeout(Some(5.0)), Some(7));
        assert_eq!(
            by_key("rtcgq11lm").unwrap().occupancy_timeout(Some(5.0)),
            Some(90)
        );
        assert_eq!(weather.occupancy_timeout(None), None);
        assert!(weather.has(BOUNDED_CLIMATE));
        // DJT12LM: 2850 mV is empty, 3000 mV full, clamped outside.
        let vibration = model("lumi.vibration.agl01").unwrap();
        assert!(vibration.has(VIBRATION));
        assert_eq!(vibration.battery_percentage(2925.0), Some(50.0));
        assert_eq!(vibration.battery_percentage(3137.0), Some(100.0));
        assert_eq!(vibration.battery_percentage(2700.0), Some(0.0));
        assert_eq!(by_key("sp_euc01").unwrap().battery, (0, 0));
        assert!(by_key("kqjcmb11lm").unwrap().has(PLAIN_CO2));
        assert!(by_key("wxkg01lm").unwrap().has(PRESS_TIMING));
        let natgas = by_key("jtqj_bf_01lm_bw").unwrap();
        assert_eq!(entry(100, Some(natgas)).unwrap().property, "gas_density");
        let fp1 = by_key("rtczcgq11lm").unwrap();
        assert!(has_attribute_entries(Some(fp1)));
        assert_eq!(
            entry(322, Some(fp1)).unwrap().read(255.0),
            Some(Value::Null)
        );
        // Each property keeps one type within a model.
        for m in models::MODELS {
            let mut types = std::collections::BTreeMap::new();
            for e in properties(Some(m)) {
                let t = e.schema()["type"].clone();
                assert_eq!(
                    types.entry(e.property).or_insert(t.clone()),
                    &t,
                    "{} {}",
                    m.model,
                    e.property
                );
            }
        }
    }
}
