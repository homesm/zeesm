//! Aqara/Xiaomi (Lumi) behavior that standard ZCL does not describe: button actions
//! reported as Multistate Input present values, and power reported as Analog Input.
//!
//! Value meanings and button endpoint names are protocol facts of these devices as documented
//! by zigbee-herdsman-converters (MIT, commit fff5ded, src/lib/lumi.ts `lumi_action_multistate`
//! and `lumiPower`); the implementation here is original.

pub const MULTISTATE_INPUT: u16 = 0x0012;
pub const ANALOG_INPUT: u16 = 0x000c;
pub const PRESENT_VALUE: u16 = 0x0055;
pub const ACTION_PRIMITIVE: &str = "lumi.multistate_action";
pub const POWER_PRIMITIVE: &str = "lumi.power";
/// Presses reported as On/Off attribute changes: any value is one press.
pub const ONOFF_ACTION_PRIMITIVE: &str = "lumi.onoff_action";
/// WXKG11LM: On/Off true is one press; attribute 0x8000 counts multiple presses.
pub const ONOFF_CLICKS_PRIMITIVE: &str = "lumi.onoff_clicks";
pub const ON_OFF: u16 = 0x0006;
pub const ONOFF_ACTIONS: [&str; 4] = ["single", "double", "triple", "quadruple"];
/// WXKG01LM: On/Off 0 is a press, 1 its release, and 0x8000 counts multiple clicks.
pub const CLICK_PRIMITIVE: &str = "lumi.click";
pub const CLICK_ACTIONS: [&str; 7] = [
    "hold",
    "release",
    "single",
    "double",
    "triple",
    "quadruple",
    "many",
];
/// Older vibration sensor: Door Lock attribute 0x0055 is 1 vibration, 2 tilt, 3 drop
/// (lumi.ts `lumi_vibration_analog`).
pub const VIBRATION_ANALOG_PRIMITIVE: &str = "lumi.vibration_analog";
pub const DOOR_LOCK: u16 = 0x0101;
pub const VIBRATION_ANALOG_ACTIONS: [&str; 3] = ["vibration", "tilt", "drop"];
/// P100 static state (0xFCC0 0x01F3 = 1) and slider gestures (0xFCC0 0x028C).
pub const STATIC_PRIMITIVE: &str = "lumi.static";
pub const STATIC_ACTIONS: [&str; 1] = ["static"];
pub const SLIDER_PRIMITIVE: &str = "lumi.slider";
pub const SLIDER_ACTIONS: [&str; 5] = [
    "slider_single",
    "slider_double",
    "slider_hold",
    "slider_up",
    "slider_down",
];
pub const STATIC_ATTRIBUTE: u16 = 0x01f3;
pub const SLIDER_ATTRIBUTE: u16 = 0x028c;
/// Older no-neutral wall switches: On/Off 0 is a held rocker, 1 its release, 2 a double press.
pub const WALL_PRIMITIVE: &str = "lumi.wall_button";
/// "single" is a release without a preceding hold (src/app_lumi.rs).
pub const WALL_ACTIONS: [&str; 4] = ["hold", "release", "single", "double"];
/// Older wall switches (lumi.ts `lumi_on_off`) report rocker presses as On/Off changes on
/// endpoints 4 to 6; those endpoints are buttons, not relays.
pub fn onoff_presses(manufacturer: &str, model: &str) -> bool {
    is_lumi(manufacturer, model)
        && matches!(
            model.trim_end_matches('\0'),
            "lumi.ctrl_neutral1"
                | "lumi.ctrl_neutral2"
                | "lumi.ctrl_ln1"
                | "lumi.ctrl_ln1.aq1"
                | "lumi.ctrl_ln2"
                | "lumi.ctrl_ln2.aq1"
                | "lumi.switch.b1lacn02"
                | "lumi.switch.b2lacn02"
        )
}
/// Rocker names by endpoint of the no-neutral models whose On/Off presses are decoded
/// (lumi.ts `lumi_action`: QBKG04LM and QBKG21LM use endpoint 4 only). The models with a
/// neutral wire report their presses through Multistate Input instead.
pub fn wall_buttons(model: &str) -> &'static [(u8, &'static str)] {
    match model.trim_end_matches('\0') {
        "lumi.ctrl_neutral1" | "lumi.switch.b1lacn02" => &[(4, "button")],
        "lumi.ctrl_neutral2" | "lumi.switch.b2lacn02" => {
            &[(4, "button_left"), (5, "button_right"), (6, "button_both")]
        }
        _ => &[],
    }
}
/// The press an On/Off attribute report carries for these remotes.
pub fn onoff_action(
    primitive: &str,
    attribute: u16,
    value: &serde_json::Value,
) -> Option<&'static str> {
    let n = match value {
        serde_json::Value::Bool(b) => u64::from(*b),
        v => v.as_u64()?,
    };
    match (primitive, attribute) {
        (CLICK_PRIMITIVE, 0x0000) => match n {
            0 => Some("hold"),
            1 => Some("release"),
            _ => None,
        },
        (CLICK_PRIMITIVE, 0x8000) => Some(match n {
            1 => "single",
            2 => "double",
            3 => "triple",
            4 => "quadruple",
            _ => "many",
        }),
        (WALL_PRIMITIVE, 0x0000) => match n {
            0 => Some("hold"),
            1 => Some("release"),
            2 => Some("double"),
            _ => None,
        },
        (ONOFF_ACTION_PRIMITIVE, 0x0000) => Some("single"),
        (ONOFF_CLICKS_PRIMITIVE, 0x0000) if n == 1 => Some("single"),
        (ONOFF_CLICKS_PRIMITIVE, 0x8000) => ONOFF_ACTIONS
            .get(usize::try_from(n).ok()?.checked_sub(1)?)
            .copied(),
        _ => None,
    }
}
pub const ACTIONS: [&str; 9] = [
    "hold",
    "single",
    "double",
    "triple",
    "quadruple",
    "quintuple",
    "many",
    "release",
    "shake",
];

pub fn is_lumi(manufacturer: &str, model: &str) -> bool {
    let manufacturer = manufacturer.trim_end_matches('\0');
    let model = model.trim_end_matches('\0');
    manufacturer.starts_with("LUMI") || model.starts_with("lumi.")
}
/// Cubes encode gestures in these clusters and are not plain buttons or meters.
fn cube(model: &str) -> bool {
    model.contains("cube") || model.trim_end_matches('\0') == "lumi.remote.cagl02"
}
/// Vibration sensor events: IAS Zone attribute 0x002D (1 shake, 2 triple strike), Multistate
/// Input present value 1 (triple strike) and 0xFCC0 0x0118 = 1 (movement), lumi.ts
/// `lumiVibration`.
pub const VIBRATION_ZONE_PRIMITIVE: &str = "lumi.vibration_zone";
pub const VIBRATION_INPUT_PRIMITIVE: &str = "lumi.vibration_input";
pub const VIBRATION_MOVEMENT_PRIMITIVE: &str = "lumi.vibration_movement";
pub const IAS_ZONE: u16 = 0x0500;
pub const VIBRATION_ZONE_ATTRIBUTE: u16 = 0x002d;
pub const MOVEMENT_ATTRIBUTE: u16 = 0x0118;
pub const VIBRATION_ZONE_ACTIONS: [&str; 2] = ["shake", "triple_strike"];
pub const VIBRATION_INPUT_ACTIONS: [&str; 1] = ["triple_strike"];
pub const VIBRATION_MOVEMENT_ACTIONS: [&str; 1] = ["movement"];
/// The vibration event a report carries.
pub fn vibration(
    primitive: &str,
    attribute: u16,
    value: &serde_json::Value,
) -> Option<&'static str> {
    let v = value.as_u64()?;
    match (primitive, attribute, v) {
        (VIBRATION_ZONE_PRIMITIVE, VIBRATION_ZONE_ATTRIBUTE, 1) => Some("shake"),
        (VIBRATION_ZONE_PRIMITIVE, VIBRATION_ZONE_ATTRIBUTE, 2) => Some("triple_strike"),
        (VIBRATION_INPUT_PRIMITIVE, PRESENT_VALUE, 1) => Some("triple_strike"),
        (VIBRATION_MOVEMENT_PRIMITIVE, MOVEMENT_ATTRIBUTE, 1) => Some("movement"),
        (STATIC_PRIMITIVE, STATIC_ATTRIBUTE, 1) => Some("static"),
        (SLIDER_PRIMITIVE, SLIDER_ATTRIBUTE, 1..=5) => Some(SLIDER_ACTIONS[v as usize - 1]),
        (VIBRATION_ANALOG_PRIMITIVE, PRESENT_VALUE, 1) => Some("vibration"),
        (VIBRATION_ANALOG_PRIMITIVE, PRESENT_VALUE, 2) => Some("tilt"),
        (VIBRATION_ANALOG_PRIMITIVE, PRESENT_VALUE, 3) => Some("drop"),
        _ => None,
    }
}
/// Aqara door locks (lumi.ts `lumi_door_lock_report`): Door Lock attributes the S2 and S2 Pro
/// (ZNMS12LM, ZNMS13LM) report as byte strings and the ZNMS11LM as numbers. Lock status,
/// openings, failed attempts, user changes, the doorbell and language changes are events.
pub const LOCK_PRIMITIVE: &str = "lumi.lock_report";
pub const LOCK_NUMERIC_PRIMITIVE: &str = "lumi.lock_report_numeric";
pub const LOCK_ACTIONS: [&str; 17] = [
    "finger_not_match",
    "password_not_match",
    "reverse_lock",
    "reverse_lock_cancel",
    "locked",
    "lock_opened",
    "finger_add",
    "finger_delete",
    "password_add",
    "password_delete",
    "lock_opened_inside",
    "lock_opened_outside",
    "ring_bell",
    "change_language_to",
    "finger_open",
    "password_open",
    "door_closed",
];
/// Final lock status (S2, S2 Pro): also read as the `state` and `reverse` lock states.
pub const LOCK_STATUS: u16 = 0xfff6;
const LOCK_OPENED: u16 = 0xff10;
const LOCK_FAILED: u16 = 0xff11;
const LOCK_USERS: u16 = 0xff01;
const LOCK_LANGUAGE: u16 = 0xfff2;
fn lock_bytes(value: &serde_json::Value) -> Option<Vec<u8>> {
    match value {
        serde_json::Value::String(s) => Some(s.as_bytes().to_vec()),
        serde_json::Value::Object(o) => hex::decode(o.get("hex")?.as_str()?).ok(),
        _ => None,
    }
}
/// (action, state, reverse lock) of an S2 or S2 Pro final status code (bytes 3 and 4).
fn lock_status(code: u16) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match code {
        0x0301 | 0x0341 => ("reverse_lock_cancel", "UNLOCK", "UNLOCK"),
        0x0311 | 0x0351 => ("reverse_lock_cancel", "LOCK", "UNLOCK"),
        0x0205 | 0x0245 => ("reverse_lock", "UNLOCK", "LOCK"),
        0x0215 | 0x0255 | 0x1355 => ("reverse_lock", "LOCK", "LOCK"),
        0x0111 | 0x1351 | 0x1451 => ("locked", "LOCK", "UNLOCK"),
        0x0b00 | 0x0640 | 0x0600 => ("lock_opened_outside", "UNLOCK", "UNLOCK"),
        0x0c00 | 0x2300 | 0x0540 | 0x0440 => ("lock_opened_inside", "UNLOCK", "UNLOCK"),
        0x2400 | 0x2401 => ("door_closed", "UNLOCK", "UNLOCK"),
        _ => return None,
    })
}
/// The `state` and `reverse` lock states a final status report sets.
pub fn lock_state(
    attribute: u16,
    value: &serde_json::Value,
) -> Vec<(&'static str, serde_json::Value)> {
    let status = (attribute == LOCK_STATUS)
        .then(|| lock_bytes(value))
        .flatten()
        .filter(|b| b.len() >= 5)
        .and_then(|b| lock_status(u16::from_be_bytes([b[3], b[4]])));
    match status {
        Some((_, state, reverse)) => vec![
            ("state", serde_json::json!(state)),
            ("reverse", serde_json::json!(reverse)),
        ],
        None => vec![],
    }
}
/// The event a lock report carries, with the user, user type, repeat count or language.
pub fn lock_event(
    primitive: &str,
    attribute: u16,
    value: &serde_json::Value,
) -> Option<(&'static str, serde_json::Map<String, serde_json::Value>)> {
    use serde_json::json;
    let mut extra = serde_json::Map::new();
    let opened = |command: u8,
                  admin: bool,
                  user: u8,
                  extra: &mut serde_json::Map<String, serde_json::Value>| {
        extra.insert("user".into(), json!(user));
        extra.insert(
            "user_type".into(),
            json!(if admin { "admin" } else { "user" }),
        );
        match command {
            1 => Some("finger_open"),
            2 => Some("password_open"),
            _ => None,
        }
    };
    let failed =
        |kind: u8, times: u8, extra: &mut serde_json::Map<String, serde_json::Value>| match kind {
            0x40 | 0x02 => {
                extra.insert("repeat".into(), json!(times));
                Some(if kind == 0x40 {
                    "finger_not_match"
                } else {
                    "password_not_match"
                })
            }
            0x00 => Some("ring_bell"),
            _ => None,
        };
    let action = if primitive == LOCK_NUMERIC_PRIMITIVE {
        // ZNMS11LM: hexadecimal digits of the number, as upstream reads them.
        let digits = format!("{:x}", value.as_u64().filter(|v| *v > 0)?);
        let digit = |i: usize| u8::from_str_radix(digits.get(i..i + 1)?, 16).ok();
        let pair = |i: usize| u8::from_str_radix(digits.get(i..i + 2)?, 16).ok();
        match attribute {
            LOCK_OPENED => opened(digit(0)?, digit(1)? == 1, pair(5)?, &mut extra)?,
            LOCK_FAILED => failed(pair(5)?, digit(0)?, &mut extra)?,
            _ => return None,
        }
    } else {
        let b = lock_bytes(value)?;
        let byte = |i: usize| b.get(i).copied();
        match attribute {
            LOCK_STATUS => lock_status(u16::from_be_bytes([byte(3)?, byte(4)?]))?.0,
            LOCK_OPENED => opened(byte(3)?, byte(4)? >> 4 == 1, byte(6)?, &mut extra)?,
            LOCK_FAILED => failed(byte(6)?, byte(3)?, &mut extra)?,
            LOCK_USERS => {
                extra.insert("user".into(), json!(byte(6)?));
                match byte(9)? {
                    1 => "finger_add",
                    2 => "finger_delete",
                    3 => "password_add",
                    4 => "password_delete",
                    _ => return None,
                }
            }
            LOCK_LANGUAGE => {
                let english = byte(3)? == 2;
                extra.insert(
                    "language".into(),
                    json!(if english { "english" } else { "chinese" }),
                );
                "change_language_to"
            }
            _ => return None,
        }
    };
    Some((action, extra))
}
/// Actions single 0xFCC0 attributes report (lumi.ts `numericAttributes2Payload` and
/// `lumiKnobRotation`): the Cube T1 Pro's side up (0x0149, side = value + 1), the ZNCLBL01LM
/// curtain's manual open and close (0x0425: 1 open, 2 close) and the knob rotation of
/// ZNXNKG01LM, ZNXNKG02LM and KD-R01D (0x023A: 1 start, 2 rotating, 3 stop; bit 0x80 the button
/// held while rotating).
pub const ATTRIBUTE_ACTION_PRIMITIVE: &str = "lumi.attribute_action";
pub const ATTRIBUTE_ACTIONS: [&str; 6] = [
    "side_up",
    "manual_open",
    "manual_close",
    "start_rotating",
    "rotation",
    "stop_rotating",
];
pub const SIDE_UP_ACTIONS: [&str; 1] = ["side_up"];
pub const MANUAL_ACTIONS: [&str; 2] = ["manual_open", "manual_close"];
pub const KNOB_ACTIONS: [&str; 3] = ["start_rotating", "rotation", "stop_rotating"];
/// Models whose definitions use `lumiKnobRotation`.
pub const KNOB_MODELS: [&str; 3] = ["ZNXNKG01LM", "ZNXNKG02LM", "KD-R01D"];
pub fn attribute_action(
    attribute: u16,
    value: &serde_json::Value,
) -> Option<(&'static str, serde_json::Map<String, serde_json::Value>)> {
    let v = value.as_u64()?;
    let mut extra = serde_json::Map::new();
    let action = match (attribute, v) {
        (0x0149, 0..=5) => {
            extra.insert("side".into(), serde_json::json!(v + 1));
            "side_up"
        }
        (0x0425, 1) => "manual_open",
        (0x0425, 2) => "manual_close",
        (0x023a, _) => {
            let state = if v & 0x80 != 0 { "pressed" } else { "released" };
            extra.insert("button_state".into(), serde_json::json!(state));
            match v & !0x80 {
                1 => "start_rotating",
                2 => "rotation",
                3 => "stop_rotating",
                _ => return None,
            }
        }
        _ => return None,
    };
    Some((action, extra))
}
/// FP1 presence region events: 0xFCC0 0x0151 carries the region and the event type (1 enter,
/// 2 leave, 4 occupied, 8 unoccupied), lumi.ts `lumi_presence_region_events`.
pub const REGION_PRIMITIVE: &str = "lumi.region";
pub const REGION_ATTRIBUTE: u16 = 0x0151;
pub const REGION_ACTIONS: [&str; 4] = ["enter", "leave", "occupied", "unoccupied"];
pub fn region_event(
    attribute: u16,
    value: &serde_json::Value,
) -> Option<(&'static str, serde_json::Map<String, serde_json::Value>)> {
    if attribute != REGION_ATTRIBUTE {
        return None;
    }
    let bytes = lock_bytes(value)?;
    let (region, kind) = (*bytes.first()?, *bytes.get(1)?);
    let action = match kind {
        1 => "enter",
        2 => "leave",
        4 => "occupied",
        8 => "unoccupied",
        _ => return None,
    };
    let mut extra = serde_json::Map::new();
    extra.insert("region".into(), serde_json::json!(region));
    Some((action, extra))
}
/// A6121 lock cylinder (lumi.ts `lumi_lock_report`): Basic 0xFF30 reports inserted, refused
/// and forgotten keys. Upstream reads digit pairs of the number's hexadecimal form as decimal.
pub const KEY_ATTRIBUTE: u16 = 0xff30;
pub fn key_report(value: &serde_json::Value) -> Vec<(&'static str, serde_json::Value)> {
    use serde_json::json;
    let Some(n) = value.as_u64() else {
        return vec![];
    };
    let digits = format!("{n:x}");
    let pair = |i: usize| digits.get(i..i + 2).and_then(|d| d.parse::<u8>().ok());
    let key = pair(4).map(|k| json!(k.to_string()));
    match (pair(0), pair(2)) {
        (Some(11), Some(1)) => vec![("keyerror", json!(true)), ("inserted", json!("unknown"))],
        (Some(11), Some(3)) => key
            .map(|k| vec![("keyerror", json!(true)), ("inserted", k)])
            .unwrap_or_default(),
        (Some(11), Some(7)) => vec![("keyerror", json!(true)), ("inserted", json!("strange"))],
        (Some(12), Some(1)) => key.map(|k| vec![("inserted", k)]).unwrap_or_default(),
        (Some(12), Some(11)) => pair(4)
            .map(|k| vec![("forgotten", json!(k))])
            .unwrap_or_default(),
        _ => vec![],
    }
}
/// Gestures of the original cube (MFKZQ01LM) on Multistate Input.
pub const CUBE_PRIMITIVE: &str = "lumi.cube";
/// Gestures of the Cube T1 Pro (CTP-R01) on Multistate Input.
pub const CUBE_T1_PRIMITIVE: &str = "lumi.cube_t1";
/// Rotation angle in degrees on Analog Input (negative is left).
pub const ROTATION_PRIMITIVE: &str = "lumi.cube_rotation";
pub const CUBE_ACTIONS: [&str; 11] = [
    "shake",
    "throw",
    "wakeup",
    "fall",
    "tap",
    "slide",
    "flip180",
    "flip90",
    "hold",
    "flip_to_side",
    "1_min_inactivity",
];
pub const ROTATION_ACTIONS: [&str; 2] = ["rotate_left", "rotate_right"];
/// The gesture primitive of a cube model.
pub fn cube_primitive(manufacturer: &str, model: &str) -> Option<&'static str> {
    if !is_lumi(manufacturer, model) {
        return None;
    }
    match model.trim_end_matches('\0') {
        "lumi.sensor_cube" | "lumi.sensor_cube.aqgl01" => Some(CUBE_PRIMITIVE),
        "lumi.remote.cagl02" => Some(CUBE_T1_PRIMITIVE),
        _ => None,
    }
}
/// A cube gesture and its sides (lumi.ts `lumi_action_multistate`). Sides follow the
/// upstream numbering: 0-5 on the original cube, 1-6 on the T1 Pro.
pub fn cube_gesture(
    primitive: &str,
    value: f64,
) -> Option<(&'static str, serde_json::Map<String, serde_json::Value>)> {
    if !value.is_finite() || !(0.0..=2047.0).contains(&value) {
        return None;
    }
    let v = value as i64;
    let mut extra = serde_json::Map::new();
    let mut side = |name: &str, n: i64| {
        extra.insert(name.into(), n.into());
    };
    let action = if primitive == CUBE_PRIMITIVE {
        match v {
            0 => "shake",
            1 => "throw",
            2 => "wakeup",
            3 => "fall",
            512.. => {
                side("side", v - 512);
                "tap"
            }
            256.. => {
                side("side", v - 256);
                "slide"
            }
            128.. => {
                side("side", v - 128);
                "flip180"
            }
            64.. => {
                side("side", v % 8);
                side("from_side", (v - 64) / 8);
                "flip90"
            }
            _ => return None,
        }
    } else {
        match v {
            0 => "shake",
            1 => "throw",
            2 => "1_min_inactivity",
            4 => "hold",
            1024.. => {
                side("side", v - 1023);
                "flip_to_side"
            }
            512.. => {
                side("side", v - 511);
                "tap"
            }
            256.. => {
                side("side", v - 255);
                "slide"
            }
            128.. => {
                side("side", v - 127);
                side("from_side", 134 - v);
                "flip180"
            }
            64.. => {
                side("side", v % 8 + 1);
                side("from_side", (v - 64) / 8 + 1);
                "flip90"
            }
            _ => return None,
        }
    };
    Some((action, extra))
}
/// A rotation report: direction and angle in degrees, truncated to two decimals.
pub fn cube_rotation(
    value: f64,
) -> Option<(&'static str, serde_json::Map<String, serde_json::Value>)> {
    if !value.is_finite() || value.abs() > 100_000.0 {
        return None;
    }
    let angle = (value * 100.0).floor() / 100.0;
    let mut extra = serde_json::Map::new();
    extra.insert("angle".into(), serde_json::json!(angle));
    Some((
        if value < 0.0 {
            "rotate_left"
        } else {
            "rotate_right"
        },
        extra,
    ))
}

/// The action a Multistate Input present value reports.
pub fn action(value: f64) -> Option<&'static str> {
    Some(match value as i64 {
        0 | 16 => "hold",
        1 => "single",
        2 => "double",
        3 => "triple",
        5 => "quintuple",
        6 => "many",
        17 | 255 => "release",
        18 => "shake",
        _ => return None,
    })
}

/// The actions a model's Multistate Input values name (lumi.ts `lumi_action_multistate` and the
/// definitions' `lumiAction` lookups, which win where a definition has both); upstream names no
/// other value, so the button offers only these.
pub fn action_names(model: &str) -> &'static [&'static str] {
    const LEGACY: &[&str] = &["hold", "single", "double", "triple", "release"];
    const MINI: &[&str] = &["hold", "single", "double", "triple", "release", "shake"];
    const MANY: &[&str] = &[
        "hold",
        "single",
        "double",
        "triple",
        "quintuple",
        "many",
        "release",
    ];
    const SINGLE_DOUBLE: &[&str] = &["single", "double"];
    const HOLD_RELEASE: &[&str] = &["hold", "single", "double", "release"];
    match model.trim_end_matches(' ') {
        "lumi.sensor_switch.aq3" | "lumi.sensor_swit" => MINI,
        "lumi.remote.b1acn02"
        | "lumi.remote.b286acn03"
        | "lumi.remote.b286opcn01"
        | "lumi.remote.b486opcn01"
        | "lumi.remote.b686opcn01" => MANY,
        "lumi.switch.b1lacn01"
        | "lumi.switch.b2lacn01"
        | "lumi.switch.b1nacn01"
        | "lumi.switch.b2nacn01"
        | "lumi.switch.b3l01"
        | "lumi.switch.b3n01"
        | "lumi.switch.acn061" => SINGLE_DOUBLE,
        "lumi.remote.rkba01"
        | "lumi.switch.acn049"
        | "lumi.switch.acn054"
        | "lumi.switch.acn055"
        | "lumi.switch.acn057"
        | "lumi.switch.acn058"
        | "lumi.switch.acn059"
        | "lumi.plug.aeu002"
        | "lumi.switch.rkna01"
        | "lumi.switch.agl004"
        | "lumi.switch.agl005"
        | "lumi.switch.agl006"
        | "lumi.switch.agl007"
        | "lumi.switch.agl009"
        | "lumi.switch.agl010"
        | "lumi.switch.agl011"
        | "lumi.sensor_ht.agl001" => HOLD_RELEASE,
        "lumi.switch.acn047" | "lumi.switch.acn048" | "lumi.switch.acn056" => &["single"],
        _ => LEGACY,
    }
}
/// Button names by endpoint for multi-button models; other models use one button per endpoint.
fn buttons(model: &str) -> &'static [(u8, &'static str)] {
    const LEFT_RIGHT: &[(u8, &str)] = &[(1, "left"), (2, "right"), (3, "both")];
    const LOWER: &[(u8, &str)] = &[(5, "left"), (6, "right"), (7, "both")];
    const WALL_PAIR: &[(u8, &str)] = &[(41, "left"), (42, "right"), (51, "both")];
    const WALL_TRIPLE: &[(u8, &str)] = &[
        (41, "left"),
        (42, "center"),
        (43, "right"),
        (51, "left_center"),
        (52, "left_right"),
        (53, "center_right"),
        (61, "all"),
    ];
    match model {
        "lumi.remote.acn004"
        | "lumi.remote.acn009"
        | "lumi.sensor_86sw2"
        | "lumi.sensor_86sw2.es1"
        | "lumi.remote.b286acn01"
        | "lumi.remote.b286acn02"
        | "lumi.remote.b28ac1" => LEFT_RIGHT,
        "lumi.ctrl_ln2" | "lumi.ctrl_ln2.aq1" | "lumi.switch.b2nacn02" => LOWER,
        "lumi.switch.acn030"
        | "lumi.switch.b2lacn01"
        | "lumi.switch.b2lc04"
        | "lumi.switch.b2nacn01"
        | "lumi.switch.b2nc01"
        | "lumi.switch.l2acn1"
        | "lumi.switch.l2aeu1"
        | "lumi.switch.n2acn1"
        | "lumi.switch.n2aeu1" => WALL_PAIR,
        "lumi.switch.acn031" | "lumi.switch.acn040" | "lumi.switch.b3l01" | "lumi.switch.b3n01"
        | "lumi.switch.l3acn1" | "lumi.switch.l3acn3" | "lumi.switch.n3acn1"
        | "lumi.switch.n3acn3" => WALL_TRIPLE,
        "lumi.switch.acn049" => &[(1, "top"), (2, "bottom")],
        "lumi.switch.acn054" => &[(1, "top"), (2, "center"), (3, "bottom")],
        "lumi.switch.acn055" => &[(1, "top"), (2, "center"), (3, "bottom"), (4, "wireless")],
        "lumi.switch.b2laus01" | "lumi.switch.b2naus01" => {
            &[(41, "top"), (42, "bottom"), (51, "both")]
        }
        // `lumiAction` endpoint names with the definitions' endpoints.
        "lumi.switch.acn047" => &[(1, "l1"), (2, "l2")],
        "lumi.switch.acn057" => &[(1, "top"), (2, "bottom")],
        "lumi.switch.agl005" => &[(1, "up"), (2, "down")],
        "lumi.switch.acn058" => &[(1, "top"), (2, "center"), (3, "bottom")],
        "lumi.switch.acn059" | "lumi.switch.agl006" => {
            &[(1, "top"), (2, "center"), (3, "bottom"), (4, "wireless")]
        }
        "lumi.plug.aeu002" => &[(1, "1"), (2, "2")],
        "lumi.switch.agl009" => &[(1, "up"), (4, "down")],
        "lumi.switch.agl010" => &[
            (1, "left"),
            (2, "right"),
            (4, "left_down"),
            (5, "right_down"),
        ],
        "lumi.switch.agl007" => &[(1, "power"), (2, "bright"), (3, "dim")],
        "lumi.switch.agl004" => &[(1, "top"), (4, "wireless")],
        "lumi.sensor_ht.agl001" => &[(1, "plus"), (2, "center"), (3, "minus")],
        _ => &[],
    }
}
/// How a model's Multistate Input buttons are laid out. Upstream decodes presses whichever
/// endpoint reports them, and some firmware does not advertise the button endpoints (Opple
/// remotes, H1 switches' 41, 42 and 51), so the buttons do not depend on the descriptor.
pub enum Layout {
    /// These endpoints are these buttons; presses from other endpoints are ignored.
    Named(&'static [(u8, &'static str)]),
    /// One button on each endpoint 1 to n (`button_<n>_<action>` upstream).
    Numbered(u8),
    /// One button, whichever endpoint reports it.
    Single,
}
pub fn layout(model: &str, single_press: bool) -> Layout {
    let model = model.trim_end_matches('\0');
    if single_press {
        // lumi.ts `lumiAqaraH2EuShutterSwitchAction`: endpoints 3 and 4.
        return Layout::Named(&[(3, "3"), (4, "4")]);
    }
    match model {
        "lumi.remote.b286opcn01" => Layout::Numbered(2),
        "lumi.remote.b286acn03" => Layout::Numbered(3),
        "lumi.remote.b486opcn01" => Layout::Numbered(4),
        "lumi.remote.b686opcn01" => Layout::Numbered(6),
        _ => match buttons(model) {
            [] => Layout::Single,
            names => Layout::Named(names),
        },
    }
}
/// Models whose upstream actions name the button first (`button_2_single`): the Opple remotes
/// and WXKG04LM (lumi.ts `lumi_action_multistate`) and the H2 shutter switch's wireless
/// buttons (`lumiAqaraH2EuShutterSwitchAction`). Other buttons are named last (`single_left`).
pub fn button_first(model: &str) -> bool {
    matches!(
        model.trim_end_matches(' '),
        "lumi.remote.b286acn03"
            | "lumi.remote.b286opcn01"
            | "lumi.remote.b486opcn01"
            | "lumi.remote.b686opcn01"
            | "lumi.switch.aeu003"
    )
}
/// The (endpoint, component key) of each Multistate Input button. A single button sits on the
/// first endpoint advertising Multistate Input, or on `first`.
pub fn multistate_buttons(
    model: &str,
    single_press: bool,
    advertised: &[u8],
    first: u8,
) -> Vec<(u8, String)> {
    match layout(model, single_press) {
        Layout::Named(names) => names
            .iter()
            .map(|(e, name)| (*e, format!("button_{name}")))
            .collect(),
        Layout::Numbered(n) => (1..=n).map(|e| (e, format!("button_{e}"))).collect(),
        Layout::Single => vec![(
            advertised.first().copied().unwrap_or(first),
            "button".into(),
        )],
    }
}

/// Component keys for the endpoints that report button actions.
pub fn action_components(manufacturer: &str, model: &str, endpoints: &[u8]) -> Vec<(u8, String)> {
    if !is_lumi(manufacturer, model) || cube(model) {
        return vec![];
    }
    let model = model.trim_end_matches('\0');
    let names = buttons(model);
    endpoints
        .iter()
        .map(|&endpoint| {
            let key = names
                .iter()
                .find(|(e, _)| *e == endpoint)
                .map(|(_, name)| format!("button_{name}"))
                .unwrap_or_else(|| {
                    if endpoints.len() == 1 {
                        "button".to_owned()
                    } else {
                        format!("button_{endpoint}")
                    }
                });
            (endpoint, key)
        })
        .collect()
}

#[cfg(test)]
mod lock_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lock_reports_become_events_and_lock_states() {
        // S2: final status bytes 3-4 0x0111 is locked (state LOCK, reverse UNLOCK).
        let status = json!({"hex":"aa0102011100"});
        let (action, _) = lock_event(LOCK_PRIMITIVE, LOCK_STATUS, &status).unwrap();
        assert_eq!(action, "locked");
        assert_eq!(
            lock_state(LOCK_STATUS, &status),
            [("state", json!("LOCK")), ("reverse", json!("UNLOCK"))]
        );
        assert!(lock_state(LOCK_STATUS, &json!({"hex":"aa0102ffff00"})).is_empty());
        // Opened by fingerprint (command 1) by admin user 5.
        let (action, extra) =
            lock_event(LOCK_PRIMITIVE, 0xff10, &json!({"hex":"00000001100005"})).unwrap();
        assert_eq!(action, "finger_open");
        assert_eq!(extra["user"], 5);
        assert_eq!(extra["user_type"], "admin");
        // Third wrong password, the doorbell, a deleted fingerprint, English.
        let (action, extra) =
            lock_event(LOCK_PRIMITIVE, 0xff11, &json!({"hex":"00000003000002"})).unwrap();
        assert_eq!(
            (action, extra["repeat"].clone()),
            ("password_not_match", json!(3))
        );
        assert_eq!(
            lock_event(LOCK_PRIMITIVE, 0xff11, &json!({"hex":"00000001000000"}))
                .unwrap()
                .0,
            "ring_bell"
        );
        let (action, extra) = lock_event(
            LOCK_PRIMITIVE,
            0xff01,
            &json!({"hex":"00000000000007000002"}),
        )
        .unwrap();
        assert_eq!((action, extra["user"].clone()), ("finger_delete", json!(7)));
        let (_, extra) = lock_event(LOCK_PRIMITIVE, 0xfff2, &json!({"hex":"00000002"})).unwrap();
        assert_eq!(extra["language"], "english");
        assert!(lock_event(LOCK_PRIMITIVE, 0xff10, &json!({"hex":"00"})).is_none());
        // ZNMS11LM: password (2) by user (2) 3, from hexadecimal digits 0x2200003.
        let (action, extra) =
            lock_event(LOCK_NUMERIC_PRIMITIVE, 0xff10, &json!(0x2200003)).unwrap();
        assert_eq!(action, "password_open");
        assert_eq!(
            (extra["user"].clone(), extra["user_type"].clone()),
            (json!(3), json!("user"))
        );
        // A6121: a known key 4 inserted, an unknown key refused.
        assert_eq!(key_report(&json!(0x12010400)), [("inserted", json!("4"))]);
        assert_eq!(
            key_report(&json!(0x11010000)),
            [("keyerror", json!(true)), ("inserted", json!("unknown"))]
        );
        assert!(key_report(&json!(5)).is_empty());
        // FP1: region 3 entered.
        let (action, extra) = region_event(REGION_ATTRIBUTE, &json!({"hex":"0301"})).unwrap();
        assert_eq!((action, extra["region"].clone()), ("enter", json!(3)));
        assert!(region_event(REGION_ATTRIBUTE, &json!({"hex":"0303"})).is_none());
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_and_buttons_follow_the_device_tables() {
        assert_eq!(action(1.0), Some("single"));
        assert_eq!(action(255.0), Some("release"));
        // No upstream lookup names 4.
        assert_eq!(action(4.0), None);
        assert_eq!(action_names("lumi.switch.b2lacn01"), ["single", "double"]);
        assert!(action_names("lumi.remote.b486opcn01").contains(&"many"));
        assert_eq!(action(42.0), None);
        assert_eq!(
            action_components("LUMI", "lumi.switch.l3acn3", &[41, 51]),
            [
                (41, "button_left".to_owned()),
                (51, "button_left_center".to_owned())
            ]
        );
        assert_eq!(
            action_components("LUMI", "lumi.remote.b1acn01", &[1]),
            [(1, "button".to_owned())]
        );
        assert_eq!(
            action_components("LUMI", "lumi.remote.b1acn02", &[1, 2]),
            [(1, "button_1".to_owned()), (2, "button_2".to_owned())]
        );
        assert!(action_components("LUMI", "lumi.sensor_cube.aqgl01", &[2]).is_empty());
        assert!(action_components("IKEA", "TRADFRI remote control", &[1]).is_empty());
        // Upstream button layouts, whatever the descriptor advertises.
        assert_eq!(
            multistate_buttons("lumi.switch.l2aeu1", false, &[1, 2], 1),
            [
                (41, "button_left".to_owned()),
                (42, "button_right".to_owned()),
                (51, "button_both".to_owned())
            ]
        );
        assert_eq!(
            multistate_buttons("lumi.remote.b486opcn01", false, &[], 1).len(),
            4
        );
        assert_eq!(
            multistate_buttons("lumi.switch.l1aeu1", false, &[1, 41], 1),
            [(1, "button".to_owned())]
        );
        assert_eq!(
            multistate_buttons("lumi.remote.b1acn02", false, &[], 1),
            [(1, "button".to_owned())]
        );
        assert_eq!(
            multistate_buttons("lumi.switch.agl009", false, &[1], 1)[1],
            (4, "button_down".to_owned())
        );
        assert_eq!(
            multistate_buttons("lumi.switch.agl002", true, &[1, 2, 3, 4], 1),
            [(3, "button_3".to_owned()), (4, "button_4".to_owned())]
        );
    }

    #[test]
    fn cube_gestures_rotation_and_wall_rockers_follow_the_device_tables() {
        use serde_json::json;
        let gesture = |p, v| {
            let (action, extra) = cube_gesture(p, v).unwrap();
            let mut all = extra;
            all.insert("action".into(), action.into());
            serde_json::Value::Object(all)
        };
        assert_eq!(
            gesture(CUBE_PRIMITIVE, 75.0),
            json!({"action":"flip90","side":3,"from_side":1})
        );
        assert_eq!(
            gesture(CUBE_PRIMITIVE, 130.0),
            json!({"action":"flip180","side":2})
        );
        assert_eq!(
            gesture(CUBE_PRIMITIVE, 261.0),
            json!({"action":"slide","side":5})
        );
        assert_eq!(gesture(CUBE_PRIMITIVE, 3.0), json!({"action":"fall"}));
        assert!(cube_gesture(CUBE_PRIMITIVE, 40.0).is_none());
        assert_eq!(
            gesture(CUBE_T1_PRIMITIVE, 1029.0),
            json!({"action":"flip_to_side","side":6})
        );
        assert_eq!(
            gesture(CUBE_T1_PRIMITIVE, 75.0),
            json!({"action":"flip90","side":4,"from_side":2})
        );
        assert_eq!(gesture(CUBE_T1_PRIMITIVE, 4.0), json!({"action":"hold"}));
        assert!(cube_gesture(CUBE_T1_PRIMITIVE, 3.0).is_none());
        assert!(cube_gesture(CUBE_T1_PRIMITIVE, f64::NAN).is_none());
        let (action, extra) = cube_rotation(12.345).unwrap();
        assert_eq!((action, &extra["angle"]), ("rotate_right", &json!(12.34)));
        assert_eq!(cube_rotation(-3.0).unwrap().0, "rotate_left");
        assert_eq!(
            cube_primitive("LUMI", "lumi.remote.cagl02"),
            Some(CUBE_T1_PRIMITIVE)
        );
        assert!(action_components("LUMI", "lumi.remote.cagl02", &[1]).is_empty());
        assert_eq!(onoff_action(WALL_PRIMITIVE, 0, &json!(0)), Some("hold"));
        assert_eq!(onoff_action(WALL_PRIMITIVE, 0, &json!(1)), Some("release"));
        assert_eq!(onoff_action(WALL_PRIMITIVE, 0, &json!(2)), Some("double"));
        assert_eq!(onoff_action(WALL_PRIMITIVE, 0xf000, &json!(1)), None);
        assert!(onoff_presses("LUMI", "lumi.ctrl_ln2.aq1"));
        assert!(!onoff_presses("LUMI", "lumi.switch.n2acn1"));
        assert_eq!(wall_buttons("lumi.switch.b1lacn02"), &[(4, "button")]);
        assert!(wall_buttons("lumi.ctrl_ln2").is_empty());
        assert_eq!(
            vibration(
                VIBRATION_ZONE_PRIMITIVE,
                VIBRATION_ZONE_ATTRIBUTE,
                &json!(2)
            ),
            Some("triple_strike")
        );
        assert_eq!(
            vibration(VIBRATION_INPUT_PRIMITIVE, PRESENT_VALUE, &json!(1)),
            Some("triple_strike")
        );
        assert_eq!(
            vibration(VIBRATION_MOVEMENT_PRIMITIVE, MOVEMENT_ATTRIBUTE, &json!(1)),
            Some("movement")
        );
        assert_eq!(vibration(VIBRATION_ZONE_PRIMITIVE, 0x0002, &json!(1)), None);
        assert_eq!(
            vibration(VIBRATION_ANALOG_PRIMITIVE, PRESENT_VALUE, &json!(3)),
            Some("drop")
        );
        // WXKG01LM: press, release and counted clicks.
        assert_eq!(
            onoff_action(CLICK_PRIMITIVE, 0, &json!(false)),
            Some("hold")
        );
        assert_eq!(
            onoff_action(CLICK_PRIMITIVE, 0, &json!(true)),
            Some("release")
        );
        assert_eq!(
            onoff_action(CLICK_PRIMITIVE, 0x8000, &json!(3)),
            Some("triple")
        );
        assert_eq!(
            onoff_action(CLICK_PRIMITIVE, 0x8000, &json!(9)),
            Some("many")
        );
        assert_eq!(
            vibration(SLIDER_PRIMITIVE, SLIDER_ATTRIBUTE, &json!(4)),
            Some("slider_up")
        );
        assert_eq!(
            vibration(SLIDER_PRIMITIVE, SLIDER_ATTRIBUTE, &json!(6)),
            None
        );
        assert_eq!(
            vibration(STATIC_PRIMITIVE, STATIC_ATTRIBUTE, &json!(1)),
            Some("static")
        );
    }
}
