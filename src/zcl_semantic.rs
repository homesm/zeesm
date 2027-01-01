//! Friendly capabilities for standard clusters. One table entry per cluster names its
//! state properties (decoding, unit, automatic reporting) and its commands (one typed
//! argument mapped onto one ZCL command or attribute write). Every attribute or command an
//! entry leaves out stays reachable through the generic `zeesm.zcl.<cluster>` capability
//! that composition adds to the same component.
//!
//! Adding a cluster: append an entry to `SEMANTICS` (sorted by cluster ID); the unit test
//! checks every attribute, command and argument against the generated ZCL definitions.
//!
//! `SETTINGS` holds settings of clusters a typed capability already presents (a light's
//! On/Off cluster is the switch). Composition adds such an entry's capability to that
//! component when the interview found the device answers the attribute, and the value reads
//! after interview and at attach read it (`crate::backends::protocol::read_values`).
use crate::zcl_types;
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

pub enum Decode {
    /// Raw number divided by the factor (0.01 °C units use 100).
    Divide(f64),
    /// Raw number multiplied by the factor (fractional concentrations use 1e6 for ppm).
    Multiply(f64),
    /// 100 − raw percentage: ZCL closure percentages count closed, not open.
    Inverted,
    /// One bit of a bitmap.
    Bit(u8),
    /// Named values of an enumeration.
    Enum(&'static [(u16, &'static str)]),
}
pub struct Report {
    pub min: u16,
    pub max: u16,
    /// Raw reportable change for analog attributes; ignored for discrete ones.
    pub change: u32,
}
pub struct Property {
    pub name: &'static str,
    pub label: &'static str,
    pub attribute: u16,
    pub decode: Decode,
    pub unit: &'static str,
    /// Raw value the cluster defines as invalid or unknown.
    pub invalid: Option<i64>,
    pub report: Option<Report>,
    /// Home Assistant device class for MQTT discovery.
    pub class: Option<&'static str>,
}
pub enum Arg {
    None,
    /// A number in property units, multiplied by `factor` for the raw wire value.
    Number {
        name: &'static str,
        min: f64,
        max: f64,
        factor: f64,
    },
    /// An open percentage (0–100), sent as 100 − value.
    Inverted {
        name: &'static str,
    },
    Choice {
        name: &'static str,
        values: &'static [(u16, &'static str)],
    },
    /// Fixed command parameter values; the action takes no arguments.
    Fixed(&'static [i64]),
    /// Several optional named fields packed into command parameters (bit fields of a
    /// bitmap or whole parameters). `key` is the Zigbee2MQTT composite `/set` key.
    Fields {
        key: &'static str,
        fields: &'static [Field],
    },
}
pub struct Field {
    pub name: &'static str,
    /// Command parameter index and bit offset within it.
    pub parameter: usize,
    pub shift: u8,
    pub kind: FieldKind,
    /// Raw value when the field is omitted.
    pub default: i64,
    pub required: bool,
}
pub enum FieldKind {
    Choice(&'static [(u16, &'static str)]),
    Number {
        min: i64,
        max: i64,
    },
    /// Raw values for true and false.
    Flag(i64, i64),
    /// A credential of decimal digits, sent as an octet string. It never enters operation
    /// records, request digests or logs.
    Secret {
        min_len: usize,
        max_len: usize,
    },
}
pub enum Wire {
    Command(u8),
    Write(u16),
}
pub struct Action {
    pub name: &'static str,
    pub summary: &'static str,
    pub arg: Arg,
    pub wire: Wire,
    /// MQTT `/set` key and literal that request the action, for argument-free actions.
    pub mqtt: Option<(&'static str, &'static str)>,
}
/// Setup beyond the bind and report steps derived from reportable properties.
pub enum Step {
    /// Write the coordinator's IEEE address to an attribute (IAS CIE address).
    WriteCoordinator(&'static str),
    /// Send a command with integer arguments.
    Command(&'static str, &'static [(&'static str, i64)]),
    /// Read attributes once after interview.
    Read(&'static [&'static str]),
    /// Read the scaling factors of the cluster's readings before its reporting is configured,
    /// so the first reports it sets off are scaled (meter multipliers and divisors).
    Factors(&'static [&'static str]),
}
const SOUND_VOLUMES: &[(u16, &str)] = &[(0, "silent_mode"), (1, "low_volume"), (2, "high_volume")];
/// Door Lock Set PIN Code: user ID, user status (1 enabled, 3 disabled), user type and the
/// PIN as an octet string.
const PIN_CODE: &[Field] = &[
    Field {
        name: "user",
        parameter: 0,
        shift: 0,
        kind: FieldKind::Number { min: 0, max: 65534 },
        default: 0,
        required: true,
    },
    Field {
        name: "user_enabled",
        parameter: 1,
        shift: 0,
        kind: FieldKind::Flag(1, 3),
        default: 1,
        required: false,
    },
    Field {
        name: "user_type",
        parameter: 2,
        shift: 0,
        kind: FieldKind::Choice(&[
            (0, "unrestricted"),
            (1, "year_day_schedule_user"),
            (2, "week_day_schedule_user"),
            (3, "master_user"),
            (4, "non_access_user"),
        ]),
        default: 0,
        required: false,
    },
    Field {
        name: "pin_code",
        parameter: 3,
        shift: 0,
        kind: FieldKind::Secret {
            min_len: 4,
            max_len: 8,
        },
        default: 0,
        required: true,
    },
];
/// Request content with every credential field replaced by a keyed digest. The key exists
/// only in this process, so the digest identifies a retry without storing anything that
/// could recover the credential.
pub fn conceal(
    request: &crate::model::OperationRequest,
) -> std::borrow::Cow<'_, crate::model::OperationRequest> {
    use sha2::{Digest, Sha256};
    use std::sync::OnceLock;
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    let secrets = action(&request.action)
        .map(|(_, a)| match &a.arg {
            Arg::Fields { fields, .. } => fields
                .iter()
                .filter(|f| matches!(f.kind, FieldKind::Secret { .. }))
                .map(|f| f.name)
                .collect::<Vec<_>>(),
            _ => vec![],
        })
        .unwrap_or_default();
    if secrets.is_empty() {
        return std::borrow::Cow::Borrowed(request);
    }
    let key = KEY.get_or_init(rand::random);
    let mut concealed = request.clone();
    for name in secrets {
        if let Some(value) = concealed.arguments.get_mut(name) {
            let digest = Sha256::new()
                .chain_update(key)
                .chain_update(value.to_string())
                .finalize();
            *value = json!(hex::encode(digest));
        }
    }
    std::borrow::Cow::Owned(concealed)
}
const WARNING_LEVELS: &[(u16, &str)] = &[(0, "low"), (1, "medium"), (2, "high"), (3, "very_high")];
/// The Zigbee model IDs of Develco sirens and smoke detectors that take Start Warning's info
/// byte with its fields reversed: mode in bits 0-3, strobe in bit 4 and siren level in bits 6-7
/// (modernExtend.ts `iasWarning({reversePayload: true})`, develco.ts HESZB-120, SMSZB-120,
/// SIRZB-110 and SIRZB-111).
pub const REVERSED_WARNING: [&str; 5] = [
    "HESZB-120",
    "SMSZB-120",
    "GWA1512_SmokeSensor",
    "SIRZB-110",
    "SIRZB-111",
];
/// A prepared Start Warning for a device in [`REVERSED_WARNING`]: its info byte with the
/// fields moved to their reversed positions; other actions and devices are unchanged.
pub fn device_warning(model: &str, action: &str, prepared: Value) -> Result<Value> {
    if action != "warning.start" || !REVERSED_WARNING.contains(&model.trim_end_matches('\0')) {
        return Ok(prepared);
    }
    let mut prepared = prepared;
    let mut payload = hex::decode(
        prepared["payload_hex"]
            .as_str()
            .context("prepared payload")?,
    )?;
    let info = *payload.first().context("empty warning payload")?;
    let (mode, strobe, level) = (info >> 4, (info >> 2) & 1, info & 3);
    payload[0] = mode | (strobe << 4) | (level << 6);
    prepared["payload_hex"] = json!(hex::encode(payload));
    Ok(prepared)
}
/// IAS WD Start Warning: warning info packs mode (bits 4-7), strobe (bit 2) and siren level
/// (bits 0-1), followed by duration, strobe duty cycle and strobe level. Omitted fields use
/// the common Zigbee2MQTT defaults: emergency, medium, strobe on, 10 s, duty cycle 50.
const WARNING: &[Field] = &[
    Field {
        name: "mode",
        parameter: 0,
        shift: 4,
        kind: FieldKind::Choice(&[
            (0, "stop"),
            (1, "burglar"),
            (2, "fire"),
            (3, "emergency"),
            (4, "police_panic"),
            (5, "fire_panic"),
            (6, "emergency_panic"),
        ]),
        default: 3,
        required: false,
    },
    Field {
        name: "strobe",
        parameter: 0,
        shift: 2,
        kind: FieldKind::Flag(1, 0),
        default: 1,
        required: false,
    },
    Field {
        name: "level",
        parameter: 0,
        shift: 0,
        kind: FieldKind::Choice(WARNING_LEVELS),
        default: 1,
        required: false,
    },
    Field {
        name: "duration",
        parameter: 1,
        shift: 0,
        kind: FieldKind::Number { min: 0, max: 65535 },
        default: 10,
        required: false,
    },
    Field {
        name: "strobe_duty_cycle",
        parameter: 2,
        shift: 0,
        kind: FieldKind::Number { min: 0, max: 100 },
        default: 50,
        required: false,
    },
    Field {
        name: "strobe_level",
        parameter: 3,
        shift: 0,
        kind: FieldKind::Choice(WARNING_LEVELS),
        default: 0,
        required: false,
    },
];
/// IAS WD Squawk: mode (bits 4-7), strobe (bit 3) and level (bits 0-1).
const SQUAWK: &[Field] = &[
    Field {
        name: "mode",
        parameter: 0,
        shift: 4,
        kind: FieldKind::Choice(&[(0, "system_is_armed"), (1, "system_is_disarmed")]),
        default: 0,
        required: false,
    },
    Field {
        name: "strobe",
        parameter: 0,
        shift: 3,
        kind: FieldKind::Flag(1, 0),
        default: 1,
        required: false,
    },
    Field {
        name: "level",
        parameter: 0,
        shift: 0,
        kind: FieldKind::Choice(WARNING_LEVELS),
        default: 0,
        required: false,
    },
];

pub struct Semantic {
    pub cluster: u16,
    /// Component key, primitive suffix and capability suffix.
    pub key: &'static str,
    pub label: &'static str,
    pub properties: &'static [Property],
    pub actions: &'static [Action],
    pub setup: &'static [Step],
}

const fn measured(
    name: &'static str,
    label: &'static str,
    decode: Decode,
    unit: &'static str,
    invalid: Option<i64>,
    change: u32,
    class: Option<&'static str>,
) -> Property {
    Property {
        name,
        label,
        attribute: 0,
        decode,
        unit,
        invalid,
        report: Some(Report {
            min: 10,
            max: 3600,
            change,
        }),
        class,
    }
}
const fn status(
    name: &'static str,
    label: &'static str,
    attribute: u16,
    decode: Decode,
) -> Property {
    Property {
        name,
        label,
        attribute,
        decode,
        unit: "",
        invalid: None,
        report: None,
        class: None,
    }
}
/// A measurement cluster with one reportable `measured_value` and no commands.
macro_rules! measurement {
    ($cluster:expr, $key:expr, $label:expr, $decode:expr, $unit:expr, $invalid:expr, $change:expr, $class:expr) => {
        Semantic {
            cluster: $cluster,
            key: $key,
            label: $label,
            properties: &[measured(
                $key, $label, $decode, $unit, $invalid, $change, $class,
            )],
            actions: &[],
            setup: &[],
        }
    };
}
/// A concentration cluster: single-precision fraction of one, reported in ppm.
macro_rules! concentration {
    ($cluster:expr, $key:expr, $label:expr) => {
        measurement!(
            $cluster,
            $key,
            $label,
            Decode::Multiply(1e6),
            "ppm",
            None,
            0,
            None
        )
    };
}

const SYSTEM_MODES: &[(u16, &str)] = &[
    (0, "off"),
    (1, "auto"),
    (3, "cool"),
    (4, "heat"),
    (5, "emergency_heating"),
    (6, "precooling"),
    (7, "fan_only"),
    (8, "dry"),
    (9, "sleep"),
];
const FAN_MODES: &[(u16, &str)] = &[
    (0, "off"),
    (1, "low"),
    (2, "medium"),
    (3, "high"),
    (4, "on"),
    (5, "auto"),
    (6, "smart"),
];
const ZONE_TYPES: &[(u16, &str)] = &[
    (0x0000, "standard_cie"),
    (0x000d, "motion"),
    (0x0015, "contact"),
    (0x0028, "fire"),
    (0x002a, "water"),
    (0x002b, "carbon_monoxide"),
    (0x002c, "personal_emergency"),
    (0x002d, "vibration"),
    (0x010f, "remote_control"),
    (0x0115, "key_fob"),
    (0x021d, "keypad"),
    (0x0225, "standard_warning"),
    (0x0226, "glass_break"),
    (0x0229, "security_repeater"),
];

pub static SEMANTICS: &[Semantic] = &[
    Semantic {
        cluster: 0x0002,
        key: "device_temperature",
        label: "Device temperature",
        properties: &[Property {
            name: "device_temperature",
            label: "Device temperature",
            attribute: 0,
            decode: Decode::Divide(1.0),
            unit: "°C",
            invalid: Some(-32768),
            report: None,
            class: Some("temperature"),
        }],
        actions: &[],
        setup: &[],
    },
    Semantic {
        cluster: 0x000c,
        key: "analog_input",
        label: "Analog input",
        properties: &[status(
            "present_value",
            "Value",
            0x0055,
            Decode::Divide(1.0),
        )],
        actions: &[],
        setup: &[],
    },
    Semantic {
        cluster: 0x000f,
        key: "binary_input",
        label: "Binary input",
        properties: &[status("active", "Active", 0x0055, Decode::Bit(0))],
        actions: &[],
        setup: &[],
    },
    Semantic {
        cluster: 0x0012,
        key: "multistate_input",
        label: "Multistate input",
        properties: &[status(
            "present_value",
            "State",
            0x0055,
            Decode::Divide(1.0),
        )],
        actions: &[],
        setup: &[],
    },
    Semantic {
        cluster: 0x0101,
        key: "lock",
        label: "Door lock",
        properties: &[
            Property {
                report: Some(Report {
                    min: 0,
                    max: 3600,
                    change: 0,
                }),
                ..status(
                    "lock_state",
                    "Lock",
                    0x0000,
                    Decode::Enum(&[(0, "not_fully_locked"), (1, "locked"), (2, "unlocked")]),
                )
            },
            status(
                "door_state",
                "Door",
                0x0003,
                Decode::Enum(&[
                    (0, "open"),
                    (1, "closed"),
                    (2, "jammed"),
                    (3, "forced_open"),
                    (4, "error"),
                ]),
            ),
            Property {
                unit: "s",
                ..status(
                    "auto_relock_time",
                    "Auto-relock time",
                    0x0023,
                    Decode::Divide(1.0),
                )
            },
            status(
                "sound_volume",
                "Sound volume",
                0x0024,
                Decode::Enum(SOUND_VOLUMES),
            ),
        ],
        actions: &[
            Action {
                name: "lock.lock",
                summary: "Lock the door",
                arg: Arg::None,
                wire: Wire::Command(0),
                mqtt: Some(("state", "LOCK")),
            },
            Action {
                name: "lock.unlock",
                summary: "Unlock the door",
                arg: Arg::None,
                wire: Wire::Command(1),
                mqtt: Some(("state", "UNLOCK")),
            },
            Action {
                name: "lock.pin_code.set",
                summary: "Set a user's PIN code",
                arg: Arg::Fields {
                    key: "pin_code",
                    fields: PIN_CODE,
                },
                wire: Wire::Command(5),
                mqtt: None,
            },
            Action {
                name: "lock.pin_code.clear",
                summary: "Remove a user's PIN code",
                arg: Arg::Number {
                    name: "user",
                    min: 0.0,
                    max: 65534.0,
                    factor: 1.0,
                },
                wire: Wire::Command(7),
                mqtt: None,
            },
            Action {
                name: "lock.auto_relock_time.set",
                summary: "Set how long the lock waits before relocking",
                arg: Arg::Number {
                    name: "auto_relock_time",
                    min: 0.0,
                    max: 3600.0,
                    factor: 1.0,
                },
                wire: Wire::Write(0x0023),
                mqtt: None,
            },
            Action {
                name: "lock.sound_volume.set",
                summary: "Set the lock's sound volume",
                arg: Arg::Choice {
                    name: "sound_volume",
                    values: SOUND_VOLUMES,
                },
                wire: Wire::Write(0x0024),
                mqtt: None,
            },
        ],
        setup: &[],
    },
    Semantic {
        cluster: 0x0102,
        key: "cover",
        label: "Window covering",
        properties: &[
            Property {
                name: "position",
                label: "Position",
                attribute: 0x0008,
                decode: Decode::Inverted,
                unit: "%",
                invalid: Some(255),
                report: Some(Report {
                    min: 1,
                    max: 3600,
                    change: 1,
                }),
                class: None,
            },
            Property {
                name: "tilt",
                label: "Tilt",
                attribute: 0x0009,
                decode: Decode::Inverted,
                unit: "%",
                invalid: Some(255),
                report: None,
                class: None,
            },
        ],
        actions: &[
            Action {
                name: "cover.open",
                summary: "Open the covering",
                arg: Arg::None,
                wire: Wire::Command(0),
                mqtt: Some(("state", "OPEN")),
            },
            Action {
                name: "cover.close",
                summary: "Close the covering",
                arg: Arg::None,
                wire: Wire::Command(1),
                mqtt: Some(("state", "CLOSE")),
            },
            Action {
                name: "cover.stop",
                summary: "Stop the covering",
                arg: Arg::None,
                wire: Wire::Command(2),
                mqtt: Some(("state", "STOP")),
            },
            Action {
                name: "cover.position.set",
                summary: "Move to an open percentage (100 is fully open)",
                arg: Arg::Inverted { name: "position" },
                wire: Wire::Command(5),
                mqtt: None,
            },
            Action {
                name: "cover.tilt.set",
                summary: "Tilt to an open percentage (100 is fully open)",
                arg: Arg::Inverted { name: "tilt" },
                wire: Wire::Command(8),
                mqtt: None,
            },
        ],
        setup: &[],
    },
    Semantic {
        cluster: 0x0201,
        key: "thermostat",
        label: "Thermostat",
        properties: &[
            Property {
                name: "local_temperature",
                label: "Temperature",
                attribute: 0x0000,
                decode: Decode::Divide(100.0),
                unit: "°C",
                invalid: Some(-32768),
                report: Some(Report {
                    min: 10,
                    max: 3600,
                    change: 10,
                }),
                class: Some("temperature"),
            },
            Property {
                name: "heating_demand",
                label: "Heating demand",
                attribute: 0x0008,
                decode: Decode::Divide(1.0),
                unit: "%",
                invalid: None,
                report: None,
                class: None,
            },
            Property {
                name: "cooling_setpoint",
                label: "Cooling setpoint",
                attribute: 0x0011,
                decode: Decode::Divide(100.0),
                unit: "°C",
                invalid: None,
                report: None,
                class: None,
            },
            Property {
                name: "heating_setpoint",
                label: "Heating setpoint",
                attribute: 0x0012,
                decode: Decode::Divide(100.0),
                unit: "°C",
                invalid: None,
                report: Some(Report {
                    min: 0,
                    max: 3600,
                    change: 10,
                }),
                class: None,
            },
            Property {
                report: Some(Report {
                    min: 0,
                    max: 3600,
                    change: 0,
                }),
                ..status("system_mode", "Mode", 0x001c, Decode::Enum(SYSTEM_MODES))
            },
            status("heating", "Heating", 0x0029, Decode::Bit(0)),
            status("cooling", "Cooling", 0x0029, Decode::Bit(1)),
        ],
        actions: &[
            Action {
                name: "thermostat.heating_setpoint.set",
                summary: "Set the occupied heating setpoint",
                arg: Arg::Number {
                    name: "heating_setpoint",
                    min: 5.0,
                    max: 35.0,
                    factor: 100.0,
                },
                wire: Wire::Write(0x0012),
                mqtt: None,
            },
            Action {
                name: "thermostat.cooling_setpoint.set",
                summary: "Set the occupied cooling setpoint",
                arg: Arg::Number {
                    name: "cooling_setpoint",
                    min: 5.0,
                    max: 35.0,
                    factor: 100.0,
                },
                wire: Wire::Write(0x0011),
                mqtt: None,
            },
            Action {
                name: "thermostat.mode.set",
                summary: "Set the thermostat system mode",
                arg: Arg::Choice {
                    name: "system_mode",
                    values: SYSTEM_MODES,
                },
                wire: Wire::Write(0x001c),
                mqtt: None,
            },
        ],
        setup: &[],
    },
    Semantic {
        cluster: 0x0202,
        key: "fan",
        label: "Fan",
        properties: &[status(
            "fan_mode",
            "Fan mode",
            0x0000,
            Decode::Enum(FAN_MODES),
        )],
        actions: &[Action {
            name: "fan.mode.set",
            summary: "Set the fan mode",
            arg: Arg::Choice {
                name: "fan_mode",
                values: FAN_MODES,
            },
            wire: Wire::Write(0x0000),
            mqtt: None,
        }],
        setup: &[Step::Read(&["fan_mode"])],
    },
    Semantic {
        cluster: 0x0204,
        key: "thermostat_ui",
        label: "Thermostat interface",
        properties: &[
            status(
                "temperature_display_mode",
                "Display unit",
                0x0000,
                Decode::Enum(&[(0, "celsius"), (1, "fahrenheit")]),
            ),
            status(
                "keypad_lockout",
                "Keypad lockout",
                0x0001,
                Decode::Divide(1.0),
            ),
        ],
        actions: &[Action {
            name: "thermostat.keypad_lockout.set",
            summary: "Set the keypad lockout level (0 unlocked … 5)",
            arg: Arg::Number {
                name: "keypad_lockout",
                min: 0.0,
                max: 5.0,
                factor: 1.0,
            },
            wire: Wire::Write(0x0001),
            mqtt: None,
        }],
        setup: &[],
    },
    // MeasuredValue is 0.1 kPa, which is one hectopascal.
    measurement!(
        0x0403,
        "pressure",
        "Pressure",
        Decode::Divide(1.0),
        "hPa",
        Some(-32768),
        1,
        Some("pressure")
    ),
    measurement!(
        0x0404,
        "flow",
        "Flow",
        Decode::Divide(10.0),
        "m³/h",
        Some(65535),
        1,
        None
    ),
    measurement!(
        0x0407,
        "leaf_wetness",
        "Leaf wetness",
        Decode::Divide(100.0),
        "%",
        Some(65535),
        100,
        None
    ),
    measurement!(
        0x0408,
        "soil_moisture",
        "Soil moisture",
        Decode::Divide(100.0),
        "%",
        Some(65535),
        100,
        Some("moisture")
    ),
    measurement!(
        0x0409,
        "ph",
        "pH",
        Decode::Divide(100.0),
        "pH",
        Some(65535),
        10,
        None
    ),
    measurement!(
        0x040a,
        "electrical_conductivity",
        "Electrical conductivity",
        Decode::Divide(1.0),
        "mS/m",
        Some(65535),
        1,
        None
    ),
    measurement!(
        0x040b,
        "wind_speed",
        "Wind speed",
        Decode::Divide(100.0),
        "m/s",
        Some(65535),
        10,
        Some("wind_speed")
    ),
    concentration!(0x040c, "carbon_monoxide", "Carbon monoxide"),
    concentration!(0x040d, "co2", "Carbon dioxide"),
    concentration!(0x040e, "ethylene", "Ethylene"),
    concentration!(0x040f, "ethylene_oxide", "Ethylene oxide"),
    concentration!(0x0410, "hydrogen", "Hydrogen"),
    concentration!(0x0411, "hydrogen_sulfide", "Hydrogen sulfide"),
    concentration!(0x0412, "nitric_oxide", "Nitric oxide"),
    concentration!(0x0413, "nitrogen_dioxide", "Nitrogen dioxide"),
    concentration!(0x0414, "oxygen", "Oxygen"),
    concentration!(0x0415, "ozone", "Ozone"),
    concentration!(0x0416, "sulfur_dioxide", "Sulfur dioxide"),
    concentration!(0x0417, "dissolved_oxygen", "Dissolved oxygen"),
    concentration!(0x0418, "bromate", "Bromate"),
    concentration!(0x0419, "chloramines", "Chloramines"),
    concentration!(0x041a, "chlorine", "Chlorine"),
    concentration!(0x041b, "fecal_coliform", "Fecal coliform and E. coli"),
    concentration!(0x041c, "fluoride", "Fluoride"),
    concentration!(0x041d, "haloacetic_acids", "Haloacetic acids"),
    concentration!(0x041e, "total_trihalomethanes", "Total trihalomethanes"),
    concentration!(0x041f, "total_coliform", "Total coliform bacteria"),
    concentration!(0x0420, "turbidity", "Turbidity"),
    concentration!(0x0421, "copper", "Copper"),
    concentration!(0x0422, "lead", "Lead"),
    concentration!(0x0423, "manganese", "Manganese"),
    concentration!(0x0424, "sulfate", "Sulfate"),
    concentration!(0x0425, "bromodichloromethane", "Bromodichloromethane"),
    concentration!(0x0426, "bromoform", "Bromoform"),
    concentration!(0x0427, "chlorodibromomethane", "Chlorodibromomethane"),
    concentration!(0x0428, "chloroform", "Chloroform"),
    concentration!(0x0429, "sodium", "Sodium"),
    measurement!(
        0x042a,
        "pm25",
        "PM2.5",
        Decode::Divide(1.0),
        "µg/m³",
        None,
        0,
        Some("pm25")
    ),
    concentration!(0x042b, "formaldehyde", "Formaldehyde"),
    Semantic {
        cluster: 0x0500,
        key: "ias_zone",
        label: "Security sensor",
        properties: &[
            status(
                "enrolled",
                "Enrolled",
                0x0000,
                Decode::Enum(&[(0, "not_enrolled"), (1, "enrolled")]),
            ),
            status("zone_type", "Sensor type", 0x0001, Decode::Enum(ZONE_TYPES)),
            status("alarm", "Alarm", 0x0002, Decode::Bit(0)),
            status("alarm_2", "Alarm 2", 0x0002, Decode::Bit(1)),
            status("tamper", "Tamper", 0x0002, Decode::Bit(2)),
            status("battery_low", "Battery low", 0x0002, Decode::Bit(3)),
            status("trouble", "Trouble", 0x0002, Decode::Bit(6)),
            status("mains_fault", "Mains fault", 0x0002, Decode::Bit(7)),
        ],
        actions: &[Action {
            name: "ias_zone.self_test",
            summary: "Start a self-test",
            // Initiate Test Mode: one second at the sensor's default sensitivity level.
            arg: Arg::Fixed(&[1, 1]),
            wire: Wire::Command(2),
            mqtt: Some(("trigger_selftest", "test")),
        }],
        // Enrollment: the CIE address directs notifications to the coordinator; the
        // unsolicited enroll response covers devices that never send an enroll request.
        setup: &[
            Step::WriteCoordinator("ias_cie_addr"),
            Step::Command("enroll_rsp", &[("enrollrspcode", 0), ("zoneid", 23)]),
            Step::Read(&["zone_state", "zone_type", "zone_status"]),
        ],
    },
    Semantic {
        cluster: 0x0502,
        key: "warning_device",
        label: "Siren",
        properties: &[Property {
            name: "max_duration",
            label: "Maximum alarm duration",
            attribute: 0x0000,
            decode: Decode::Divide(1.0),
            unit: "s",
            invalid: None,
            report: None,
            class: None,
        }],
        actions: &[
            Action {
                name: "warning.start",
                summary: "Sound the siren and flash the strobe",
                arg: Arg::Fields {
                    key: "warning",
                    fields: WARNING,
                },
                wire: Wire::Command(0),
                mqtt: None,
            },
            Action {
                name: "warning.stop",
                summary: "Stop the warning",
                arg: Arg::None,
                wire: Wire::Command(0),
                mqtt: None,
            },
            Action {
                name: "warning.squawk",
                summary: "Confirm arming or disarming with a short sound",
                arg: Arg::Fields {
                    key: "squawk",
                    fields: SQUAWK,
                },
                wire: Wire::Command(1),
                mqtt: None,
            },
            Action {
                name: "warning.max_duration.set",
                summary: "Set the longest alarm the siren sounds",
                arg: Arg::Number {
                    name: "max_duration",
                    min: 0.0,
                    max: 65534.0,
                    factor: 1.0,
                },
                wire: Wire::Write(0x0000),
                mqtt: None,
            },
        ],
        setup: &[Step::Read(&["max_duration"])],
    },
    Semantic {
        cluster: 0x0702,
        key: "metering",
        label: "Metering",
        // Multiplier and divisor scale these to kWh and W (`crate::measurement`), or the
        // profile's explicit scaling where it has one.
        properties: &[
            Property {
                name: "summation_delivered",
                label: "Energy delivered",
                attribute: 0x0000,
                decode: Decode::Divide(1.0),
                unit: "kWh",
                invalid: None,
                report: Some(Report {
                    min: 10,
                    max: 3600,
                    change: 1,
                }),
                class: None,
            },
            Property {
                name: "summation_received",
                label: "Energy received",
                attribute: 0x0001,
                decode: Decode::Divide(1.0),
                unit: "kWh",
                invalid: None,
                report: None,
                class: None,
            },
            Property {
                name: "instantaneous_demand",
                label: "Power",
                attribute: 0x0400,
                decode: Decode::Divide(1.0),
                unit: "W",
                invalid: None,
                report: Some(Report {
                    min: 5,
                    max: 3600,
                    change: 1,
                }),
                class: Some("power"),
            },
        ],
        actions: &[],
        setup: &[Step::Factors(&["multiplier", "divisor", "unit_of_measure"])],
    },
    Semantic {
        cluster: 0x0b04,
        key: "electrical",
        label: "Electrical measurement",
        // AC multipliers and divisors scale these to V, A, W and VA (`crate::measurement`), or
        // the profile's explicit scaling where it has one.
        properties: &[
            Property {
                name: "rms_voltage",
                label: "Voltage",
                attribute: 0x0505,
                decode: Decode::Divide(1.0),
                unit: "V",
                invalid: Some(65535),
                report: Some(Report {
                    min: 5,
                    max: 3600,
                    change: 1,
                }),
                class: Some("voltage"),
            },
            Property {
                name: "rms_current",
                label: "Current",
                attribute: 0x0508,
                decode: Decode::Divide(1.0),
                unit: "A",
                invalid: Some(65535),
                report: Some(Report {
                    min: 5,
                    max: 3600,
                    change: 1,
                }),
                class: Some("current"),
            },
            Property {
                name: "active_power",
                label: "Power",
                attribute: 0x050b,
                decode: Decode::Divide(1.0),
                unit: "W",
                invalid: Some(-32768),
                report: Some(Report {
                    min: 5,
                    max: 3600,
                    change: 1,
                }),
                class: Some("power"),
            },
            Property {
                name: "apparent_power",
                label: "Apparent power",
                attribute: 0x050f,
                decode: Decode::Divide(1.0),
                unit: "VA",
                invalid: Some(65535),
                report: None,
                class: Some("apparent_power"),
            },
            status("power_factor", "Power factor", 0x0510, Decode::Divide(1.0)),
        ],
        actions: &[],
        setup: &[Step::Factors(&[
            "ac_voltage_multiplier",
            "ac_voltage_divisor",
            "ac_current_multiplier",
            "ac_current_divisor",
            "ac_power_multiplier",
            "ac_power_divisor",
        ])],
    },
];

/// On/Off StartUpOnOff values (ZCL 3.8.2.2.5), named as Zigbee2MQTT's `power_on_behavior`.
pub const POWER_ON_BEHAVIORS: &[(u16, &str)] =
    &[(0, "off"), (1, "on"), (2, "toggle"), (255, "previous")];
/// The On/Off cluster's StartUpOnOff attribute, a setting of the switch it belongs to.
pub const START_UP_ON_OFF: u16 = 0x4003;
pub static SETTINGS: &[Semantic] = &[Semantic {
    cluster: 0x0006,
    key: "power_on",
    label: "Power-on behavior",
    properties: &[status(
        "power_on_behavior",
        "Power-on behavior",
        START_UP_ON_OFF,
        Decode::Enum(POWER_ON_BEHAVIORS),
    )],
    actions: &[Action {
        name: "switch.power_on.set",
        summary: "Set what the device does when its power returns",
        arg: Arg::Choice {
            name: "power_on_behavior",
            values: POWER_ON_BEHAVIORS,
        },
        wire: Wire::Write(START_UP_ON_OFF),
        mqtt: None,
    }],
    setup: &[],
}];

pub fn for_cluster(cluster: u16) -> Option<&'static Semantic> {
    SEMANTICS
        .binary_search_by_key(&cluster, |s| s.cluster)
        .ok()
        .map(|i| &SEMANTICS[i])
}
/// Every entry: the clusters' own capabilities, then the settings of typed ones.
fn all() -> impl Iterator<Item = &'static Semantic> {
    SEMANTICS.iter().chain(SETTINGS)
}
pub fn by_primitive(primitive: &str) -> Option<&'static Semantic> {
    let key = primitive.strip_prefix("zcl.")?;
    all().find(|s| s.key == key)
}
pub fn by_capability(id: &str) -> Option<&'static Semantic> {
    let key = id.strip_prefix("zeesm.")?;
    let key = key.strip_suffix("@1").unwrap_or(key);
    all().find(|s| s.key == key)
}
pub fn action(name: &str) -> Option<(&'static Semantic, &'static Action)> {
    all().find_map(|s| s.actions.iter().find(|a| a.name == name).map(|a| (s, a)))
}
pub fn actions() -> impl Iterator<Item = &'static Action> {
    all().flat_map(|s| s.actions)
}
/// Whether the entry is a setting of a cluster a typed capability presents.
pub fn is_setting(s: &Semantic) -> bool {
    SETTINGS.iter().any(|x| std::ptr::eq(x, s))
}
/// The setting entry for an attribute of a cluster a typed capability presents.
pub fn setting(cluster: u16, attribute: u16) -> Option<&'static Semantic> {
    SETTINGS
        .iter()
        .find(|s| s.cluster == cluster && s.properties.iter().any(|p| p.attribute == attribute))
}

impl Semantic {
    pub fn primitive(&self) -> String {
        format!("zcl.{}", self.key)
    }
    pub fn capability_id(&self) -> String {
        format!("zeesm.{}@1", self.key)
    }
    /// Distinct mapped attributes in table order.
    pub fn attributes(&self) -> impl Iterator<Item = u16> + '_ {
        self.properties
            .iter()
            .enumerate()
            .filter(|(i, p)| {
                !self.properties[..*i]
                    .iter()
                    .any(|q| q.attribute == p.attribute)
            })
            .map(|(_, p)| p.attribute)
    }
    pub fn capability(&self) -> Value {
        let mut properties = Map::new();
        for p in self.properties {
            let mut schema = match p.decode {
                Decode::Divide(_) | Decode::Multiply(_) => json!({"type":"number"}),
                Decode::Inverted => json!({"type":"integer","minimum":0,"maximum":100}),
                Decode::Bit(_) => json!({"type":"boolean"}),
                Decode::Enum(values) => {
                    json!({"type":"string","enum":values.iter().map(|(_, n)| *n).collect::<Vec<_>>()})
                }
            };
            schema["label"] = json!(p.label);
            schema["access"] = json!(
                if self.actions.iter().any(|a| a.arg.name() == Some(p.name)) {
                    "read_write"
                } else {
                    "read"
                }
            );
            if !p.unit.is_empty() {
                schema["unit"] = json!(p.unit);
            }
            properties.insert(p.name.into(), schema);
        }
        let commands = self
            .actions
            .iter()
            .map(|a| {
                (
                    a.name.to_owned(),
                    {
                        let mut command = json!({"summary":a.summary,"arguments":a.arg.schema(),"permission":"control","idempotent":true});
                        // Fields are sent together as one command, not one per field; clients
                        // prefill the values used when a field is omitted.
                        if let Arg::Fields { fields, .. } = &a.arg {
                            command["composite"] = json!(true);
                            command["fields"] = json!(fields.iter().map(|f| f.name).collect::<Vec<_>>());
                            command["defaults"] = fields
                                .iter()
                                .map(|f| {
                                    let value = match f.kind {
                                        FieldKind::Choice(values) => json!(
                                            values
                                                .iter()
                                                .find(|(raw, _)| i64::from(*raw) == f.default)
                                                .map(|(_, n)| *n)
                                        ),
                                        FieldKind::Number { .. } => json!(f.default),
                                        FieldKind::Flag(on, _) => json!(f.default == on),
                                        FieldKind::Secret { .. } => Value::Null,
                                    };
                                    (f.name.to_owned(), value)
                                })
                                .collect::<Map<_, _>>()
                                .into();
                        }
                        command
                    },
                )
            })
            .collect::<Map<_, _>>();
        json!({"id":format!("zeesm.{}",self.key),"schema_major":1,"label":self.label,"properties":properties,"commands":commands,
            "events":if self.cluster == crate::device_events::DOOR_LOCK { crate::device_events::lock_events() } else { json!({}) }})
    }
    /// Every property carried by one report of `attribute`.
    pub fn decode<'a>(
        &'a self,
        attribute: u16,
        value: &'a Value,
        scale: Option<(i64, i64)>,
    ) -> impl Iterator<Item = (&'static str, Value)> + 'a {
        self.properties
            .iter()
            .filter(move |p| p.attribute == attribute)
            .filter_map(move |p| Some((p.name, p.value(value, scale)?)))
    }
}
fn raw_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse::<i64>().ok().map(|v| v as f64),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}
impl Property {
    /// The decoded value; `Null` for a defined invalid raw value, `None` when malformed.
    pub fn value(&self, raw: &Value, scale: Option<(i64, i64)>) -> Option<Value> {
        if raw.is_null() {
            return Some(Value::Null);
        }
        let n = raw_number(raw)?;
        if self.invalid.is_some_and(|i| n == i as f64) {
            return Some(Value::Null);
        }
        let value = match self.decode {
            Decode::Divide(d) => n / d,
            Decode::Multiply(m) => n * m,
            Decode::Inverted => {
                return (0.0..=100.0).contains(&n).then(|| json!(100 - n as i64));
            }
            Decode::Bit(bit) => return Some(json!((n as u64) >> bit & 1 == 1)),
            Decode::Enum(values) => {
                return values
                    .iter()
                    .find(|(v, _)| f64::from(*v) == n)
                    .map(|(_, name)| json!(name));
            }
        };
        let value = match scale {
            Some((numerator, denominator)) => value * numerator as f64 / denominator as f64,
            None => value,
        };
        value.is_finite().then(|| json!(value))
    }
}
impl Arg {
    pub fn name(&self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Number { name, .. } | Self::Inverted { name } | Self::Choice { name, .. } => {
                Some(name)
            }
            Self::Fields { .. } | Self::Fixed(_) => None,
        }
    }
    pub fn schema(&self) -> Value {
        let properties = match self {
            Self::None | Self::Fixed(_) => json!({}),
            Self::Number { name, min, max, .. } => {
                json!({*name:{"type":"number","minimum":min,"maximum":max}})
            }
            Self::Inverted { name } => json!({*name:{"type":"integer","minimum":0,"maximum":100}}),
            Self::Choice { name, values } => {
                json!({*name:{"type":"string","enum":values.iter().map(|(_, n)| *n).collect::<Vec<_>>()}})
            }
            Self::Fields { fields, .. } => Value::Object(
                fields
                    .iter()
                    .map(|f| {
                        let schema = match f.kind {
                            FieldKind::Choice(values) => {
                                json!({"type":"string","enum":values.iter().map(|(_, n)| *n).collect::<Vec<_>>()})
                            }
                            FieldKind::Number { min, max } => {
                                json!({"type":"integer","minimum":min,"maximum":max})
                            }
                            FieldKind::Flag(..) => json!({"type":"boolean"}),
                            FieldKind::Secret { min_len, max_len } => {
                                json!({"type":"string","format":"digits","minLength":min_len,"maxLength":max_len,"writeOnly":true})
                            }
                        };
                        (f.name.to_owned(), schema)
                    })
                    .collect(),
            ),
        };
        let required = match self {
            Self::Fields { fields, .. } => fields
                .iter()
                .filter(|f| f.required)
                .map(|f| f.name)
                .collect(),
            _ => self.name().into_iter().collect::<Vec<_>>(),
        };
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
    }
    /// The raw integer wire value of the validated argument.
    fn raw(&self, arguments: &Value) -> Result<Option<i64>> {
        Ok(match self {
            Self::None => None,
            Self::Number {
                name,
                min,
                max,
                factor,
            } => {
                let v = arguments[*name]
                    .as_f64()
                    .filter(|v| (*min..=*max).contains(v))
                    .with_context(|| format!("{name} must be between {min} and {max}"))?;
                Some((v * factor).round() as i64)
            }
            Self::Inverted { name } => {
                let v = arguments[*name]
                    .as_i64()
                    .filter(|v| (0..=100).contains(v))
                    .with_context(|| format!("{name} must be 0–100"))?;
                Some(100 - v)
            }
            Self::Choice { name, values } => {
                let v = arguments[*name].as_str().unwrap_or_default();
                let (raw, _) = values
                    .iter()
                    .find(|(_, n)| *n == v)
                    .with_context(|| format!("unknown {name}"))?;
                Some(i64::from(*raw))
            }
            Self::Fields { .. } | Self::Fixed(_) => None,
        })
    }
    /// Command parameter values of validated fields; omitted fields take their defaults.
    /// Integer fields sharing a parameter are packed by their bit offsets.
    fn parameters(fields: &[Field], arguments: &Value) -> Result<Vec<Value>> {
        let mut out: Vec<Value> = vec![];
        for f in fields {
            let v = &arguments[f.name];
            if out.len() <= f.parameter {
                out.resize(f.parameter + 1, json!(0));
            }
            if let FieldKind::Secret { min_len, max_len } = f.kind {
                let digits = v
                    .as_str()
                    .filter(|d| {
                        (min_len..=max_len).contains(&d.len())
                            && d.bytes().all(|b| b.is_ascii_digit())
                    })
                    .with_context(|| format!("{} must be {min_len}–{max_len} digits", f.name))?;
                out[f.parameter] = json!(digits);
                continue;
            }
            let raw = match (&f.kind, v) {
                (_, Value::Null) if f.required => bail!("{} is required", f.name),
                (_, Value::Null) => f.default,
                (FieldKind::Choice(values), Value::String(s)) => values
                    .iter()
                    .find(|(_, n)| n == s)
                    .map(|(raw, _)| i64::from(*raw))
                    .with_context(|| format!("unknown {}", f.name))?,
                (FieldKind::Number { min, max }, v) => v
                    .as_i64()
                    .filter(|v| (*min..=*max).contains(v))
                    .with_context(|| format!("{} must be {min}–{max}", f.name))?,
                (FieldKind::Flag(on, off), Value::Bool(b)) => {
                    if *b {
                        *on
                    } else {
                        *off
                    }
                }
                _ => bail!("invalid {}", f.name),
            };
            out[f.parameter] = json!(out[f.parameter].as_i64().unwrap_or(0) | raw << f.shift);
        }
        Ok(out)
    }
}
/// Validate a semantic action and return the generic wire arguments (`op` selects the
/// shared read/write/command exchange).
pub fn prepare(action: &Action, cluster: u16, arguments: &Value) -> Result<Value> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    let known = |k: &str| match &action.arg {
        Arg::Fields { fields, .. } => fields.iter().any(|f| f.name == k),
        arg => arg.name() == Some(k),
    };
    if object.keys().any(|k| !known(k)) {
        bail!("unknown argument");
    }
    let raw = action.arg.raw(arguments)?;
    let packed = match &action.arg {
        Arg::Fields { fields, .. } => Arg::parameters(fields, arguments)?,
        Arg::Fixed(values) => values.iter().map(|v| json!(v)).collect(),
        _ => vec![],
    };
    let spec = zcl_types::cluster(cluster).context("unknown cluster")?;
    match action.wire {
        Wire::Write(attribute) => {
            let a = spec.attribute(attribute).context("unknown attribute")?;
            let value = json!(raw.context("write requires an argument")?);
            let bytes = zcl_types::encode(a.kind, &value)?;
            let mut prepared = json!({"op":"zcl.write","cluster":cluster,"attribute":attribute,"type":a.kind,"value":value,"value_hex":hex::encode(bytes)});
            // A setting is neither reported nor among the values read at attach: the device's
            // answer to a read after the write is what the state shows.
            if SETTINGS
                .iter()
                .any(|s| s.actions.iter().any(|x| std::ptr::eq(x, action)))
            {
                prepared["read_back"] = json!(true);
            }
            Ok(prepared)
        }
        Wire::Command(id) => {
            let command = spec
                .commands
                .iter()
                .find(|c| c.id == id)
                .context("unknown command")?;
            let mut payload = vec![];
            for (i, p) in command.parameters.iter().enumerate() {
                let value = match (i, raw) {
                    (0, Some(raw)) => json!(raw),
                    _ if i < packed.len() => packed[i].clone(),
                    _ if matches!(p.kind, 0x41 | 0x42) => json!(""),
                    _ => json!(0),
                };
                payload.extend(zcl_types::encode(p.kind, &value)?);
            }
            Ok(
                json!({"op":"zcl.command","cluster":cluster,"command":id,"name":command.name,"payload_hex":hex::encode(payload)}),
            )
        }
    }
}

/// The capability's automatic setup on one component: bind and report the reportable
/// properties, then the entry's own steps.
pub fn setup(s: &Semantic, component: &str) -> Vec<crate::profiles::SetupStep> {
    use crate::profiles::{SetupStep, SetupValue};
    let spec = zcl_types::cluster(s.cluster);
    let reports = s
        .properties
        .iter()
        .filter_map(|p| {
            let report = p.report.as_ref()?;
            let kind = spec?.attribute(p.attribute)?.kind;
            let (_, bytes, max, _) = crate::reporting::shape(kind)?;
            Some(SetupStep::Report {
                component: component.into(),
                property: p.name.into(),
                minimum_interval_s: report.min,
                maximum_interval_s: report.max,
                change_raw: (bytes > 0).then(|| report.change.min(max as u32)),
            })
        })
        .collect::<Vec<_>>();
    // Factor reads come first: a meter's multiplier and divisor are then known before the
    // reports that configuring its reporting sets off, which they scale.
    let mut steps = s
        .setup
        .iter()
        .filter_map(|step| match step {
            Step::Factors(attributes) => Some(SetupStep::Read {
                component: component.into(),
                attributes: attributes.iter().map(|a| (*a).to_owned()).collect(),
            }),
            _ => None,
        })
        .collect::<Vec<_>>();
    if !reports.is_empty() {
        steps.push(SetupStep::Bind {
            component: component.into(),
            cluster: s.cluster,
        });
    }
    steps.extend(reports);
    steps.extend(s.setup.iter().filter_map(|step| {
        Some(match step {
            Step::WriteCoordinator(attribute) => SetupStep::Write {
                component: component.into(),
                attribute: (*attribute).into(),
                value: None,
                coordinator_ieee: true,
            },
            Step::Command(command, arguments) => SetupStep::Command {
                component: component.into(),
                command: (*command).into(),
                arguments: arguments
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), SetupValue::Integer(*v)))
                    .collect(),
            },
            Step::Read(attributes) => SetupStep::Read {
                component: component.into(),
                attributes: attributes.iter().map(|a| (*a).to_owned()).collect(),
            },
            Step::Factors(_) => return None,
        })
    }));
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meters_read_their_multiplier_and_divisor_before_reporting_starts() {
        use crate::profiles::SetupStep;
        for cluster in [0x0702, 0x0b04] {
            let steps = setup(for_cluster(cluster).unwrap(), "meter");
            let SetupStep::Read { attributes, .. } = &steps[0] else {
                panic!("{steps:?}");
            };
            assert!(
                attributes.iter().any(|a| a.ends_with("divisor")),
                "{attributes:?}"
            );
            assert!(matches!(steps[1], SetupStep::Bind { .. }), "{steps:?}");
            assert!(
                steps[2..]
                    .iter()
                    .all(|s| matches!(s, SetupStep::Report { .. }))
            );
        }
        // An IAS zone reads its state after enrollment, not before.
        let steps = setup(for_cluster(0x0500).unwrap(), "zone");
        assert!(
            matches!(
                steps[0],
                SetupStep::Write {
                    coordinator_ieee: true,
                    ..
                }
            ),
            "{steps:?}"
        );
        assert!(
            matches!(steps.last(), Some(SetupStep::Read { .. })),
            "{steps:?}"
        );
    }

    #[test]
    fn a_setting_write_is_read_back_and_other_writes_are_not() {
        let (s, power_on) = action("switch.power_on.set").unwrap();
        assert!(is_setting(s));
        let prepared = prepare(power_on, 6, &json!({"power_on_behavior":"off"})).unwrap();
        assert_eq!(
            prepared,
            json!({"op":"zcl.write","cluster":6,"attribute":0x4003,"type":0x30,"value":0,"value_hex":"00","read_back":true})
        );
        let previous = prepare(power_on, 6, &json!({"power_on_behavior":"previous"})).unwrap();
        assert_eq!(
            (previous["value"].clone(), previous["value_hex"].clone()),
            (json!(255), json!("ff"))
        );
        let (fan, mode) = action("fan.mode.set").unwrap();
        assert!(!is_setting(fan));
        let prepared = prepare(mode, 0x0202, &json!({"fan_mode":"auto"})).unwrap();
        assert!(prepared.get("read_back").is_none(), "{prepared}");
    }
    #[test]
    fn table_is_sorted_and_consistent_with_the_zcl_definitions() {
        assert!(SEMANTICS.windows(2).all(|w| w[0].cluster < w[1].cluster));
        let mut actions = std::collections::BTreeSet::new();
        for s in all() {
            let spec =
                zcl_types::cluster(s.cluster).unwrap_or_else(|| panic!("{:#06x}", s.cluster));
            assert!(all().filter(|o| o.key == s.key).count() == 1, "{}", s.key);
            for p in s.properties {
                let a = spec
                    .attribute(p.attribute)
                    .unwrap_or_else(|| panic!("{} {}", s.key, p.name));
                assert!(
                    zcl_types::json_type(a.kind).is_some(),
                    "{} {}",
                    s.key,
                    p.name
                );
                assert_eq!(s.properties.iter().filter(|q| q.name == p.name).count(), 1);
            }
            for a in s.actions {
                assert!(actions.insert(a.name), "duplicate action {}", a.name);
                assert!(a.name.contains('.'));
                match a.wire {
                    Wire::Write(id) => assert!(spec.attribute(id).is_some_and(|x| x.writable())),
                    Wire::Command(id) => {
                        let c = spec.commands.iter().find(|c| c.id == id).unwrap();
                        assert!(zcl_types::sendable(c), "{}", a.name);
                    }
                }
                // A written argument is the property it sets; command arguments need not be.
                if let (Some(name), Wire::Write(_)) = (a.arg.name(), &a.wire) {
                    assert!(s.properties.iter().any(|p| p.name == name), "{}", a.name);
                }
            }
            for step in s.setup {
                match step {
                    Step::WriteCoordinator(name) => {
                        assert_eq!(spec.attribute_named(name).unwrap().kind, 0xf0)
                    }
                    Step::Command(name, args) => {
                        let c = spec.command_named(name).unwrap();
                        assert_eq!(c.parameters.len(), args.len());
                    }
                    Step::Read(names) | Step::Factors(names) => {
                        for n in *names {
                            assert!(spec.attribute_named(n).is_some(), "{} {n}", s.key);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn properties_decode_units_bits_enums_and_invalid_values() {
        let zone = for_cluster(0x0500).unwrap();
        let decoded = zone.decode(2, &json!(0b1101), None).collect::<Vec<_>>();
        assert_eq!(decoded[0], ("alarm", json!(true)));
        assert_eq!(decoded[1], ("alarm_2", json!(false)));
        assert_eq!(decoded[2], ("tamper", json!(true)));
        assert_eq!(decoded[3], ("battery_low", json!(true)));
        assert_eq!(
            zone.decode(1, &json!(0x15), None).next(),
            Some(("zone_type", json!("contact")))
        );
        let thermostat = for_cluster(0x0201).unwrap();
        assert_eq!(
            thermostat.decode(0, &json!(2150), None).next(),
            Some(("local_temperature", json!(21.5)))
        );
        assert_eq!(
            thermostat.decode(0, &json!(-32768), None).next(),
            Some(("local_temperature", Value::Null))
        );
        let cover = for_cluster(0x0102).unwrap();
        assert_eq!(
            cover.decode(8, &json!(30), None).next(),
            Some(("position", json!(70)))
        );
        let co2 = for_cluster(0x040d).unwrap();
        let (_, ppm) = co2.decode(0, &json!(0.000_412), None).next().unwrap();
        assert!((ppm.as_f64().unwrap() - 412.0).abs() < 0.01);
        let metering = for_cluster(0x0702).unwrap();
        assert_eq!(
            metering
                .decode(0, &json!("1234567"), Some((1, 1000)))
                .next(),
            Some(("summation_delivered", json!(1234.567)))
        );
    }

    #[test]
    fn actions_encode_writes_and_commands_from_validated_arguments() {
        let (s, a) = action("thermostat.heating_setpoint.set").unwrap();
        let wire = prepare(a, s.cluster, &json!({"heating_setpoint":21.5})).unwrap();
        assert_eq!(wire["op"], "zcl.write");
        assert_eq!(wire["value_hex"], "6608");
        assert!(prepare(a, s.cluster, &json!({"heating_setpoint":60})).is_err());
        assert!(prepare(a, s.cluster, &json!({"other":1})).is_err());
        let (s, a) = action("cover.position.set").unwrap();
        let wire = prepare(a, s.cluster, &json!({"position":70})).unwrap();
        assert_eq!(
            (wire["command"].as_u64(), wire["payload_hex"].as_str()),
            (Some(5), Some("1e"))
        );
        let (s, a) = action("lock.lock").unwrap();
        assert_eq!(
            prepare(a, s.cluster, &json!({})).unwrap()["payload_hex"],
            "00"
        );
        let (s, a) = action("thermostat.mode.set").unwrap();
        assert_eq!(
            prepare(a, s.cluster, &json!({"system_mode":"heat"})).unwrap()["value_hex"],
            "04"
        );
        assert!(prepare(a, s.cluster, &json!({"system_mode":"boost"})).is_err());
    }

    #[test]
    fn reversed_warning_devices_take_their_info_byte_reversed() {
        let (s, a) = action("warning.start").unwrap();
        let wire = prepare(
            a,
            s.cluster,
            &json!({"mode":"police_panic","level":"very_high","strobe":true}),
        )
        .unwrap();
        let standard = wire["payload_hex"].as_str().unwrap().to_owned();
        // Mode 4 (police panic) in bits 4-7, strobe in bit 2 and level 3 in bits 0-1.
        assert_eq!(&standard[..2], "47");
        let reversed = device_warning("SIRZB-110\0", "warning.start", wire.clone()).unwrap();
        // Mode in bits 0-3, strobe in bit 4 and level in bits 6-7; the rest unchanged.
        assert_eq!(reversed["payload_hex"], format!("d4{}", &standard[2..]));
        assert_eq!(
            device_warning("SIRZB-120", "warning.start", wire.clone()).unwrap(),
            wire
        );
        let (s, a) = action("warning.squawk").unwrap();
        let squawk = prepare(a, s.cluster, &json!({})).unwrap();
        assert_eq!(
            device_warning("HESZB-120", "warning.squawk", squawk.clone()).unwrap(),
            squawk
        );
    }
}
