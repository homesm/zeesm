//! Button presses and motion that specific devices send outside the standard On/Off, Level
//! and Color client commands: Tuya scene switches (On/Off commands 0xFD and 0xFC), the IKEA
//! TRADFRI motion sensor (On with timed off), Philips Hue remotes (0xFC00 notifications), IKEA
//! SOMRIG and SYMFONISK gen 2 dot buttons (0xFC80 and 0xFC7F), the SYMFONISK gen 2 media
//! buttons (Level Control commands named as volume and track presses), the IKEA BILRESA double
//! presses (IKEA's Scenes command 0x07), the Sengled E1E-G7F switch (0xFC10), SONOFF ZBM5 wall
//! switches (Toggle from endpoints that list no On/Off client), presses that Konke and
//! Third Reality buttons report as attribute values, the scene buttons of Tuya TS0726
//! switches (On/Off command 0xFD named after the endpoint that sends it), ShinaSystem SiHAS
//! and easyiot remotes (standard On/Off commands named as numbered presses), SONOFF and Develco
//! buttons (standard On/Off commands named as presses, fromZigbee.ts `ewelink_action`), the Konke
//! scene switch (Scenes recalls of scenes 241-244), the Lidl FB20-002 remote (Tuya's 0xFD as On),
//! the BTicino K4003C input (Binary Input present values), ORVIBO and LivingWise scene switches
//! (raw frames of cluster 0x0017) and Slacky-DIY firmware buttons (Multistate Input present
//! values).
//!
//! Command identifiers, payload layouts, models and action names are protocol facts of these
//! devices as documented by zigbee-herdsman-converters (MIT, commit fff5ded: src/lib/tuya.ts
//! `on_off_action` and `multi_action`, src/devices/tuya.ts (`TS0726_action`), src/lib/ikea.ts `tradfriOccupancy`,
//! `ikeaDotsClick`, `ikeaMediaCommands` and `ikeaBilresaDouble`, src/devices/ikea.ts E2123,
//! E2489 and E2490, src/lib/philips.ts `hue_dimmer_switch`, `hue_tap_dial`, `hue_wall_switch`
//! and `hue_smart_button_event`,
//! src/devices/philips.ts, src/devices/sengled.ts `sengledSwitchAction`, src/devices/sonoff.ts
//! ZBM5, src/devices/konke.ts `konke_action`, src/devices/third_reality.ts,
//! src/devices/shinasystem.ts `sihas_action`, src/devices/slacky_diy.ts `localActionExtend`,
//! src/devices/easyiot.ts `easyiot_action`, src/devices/orvibo.ts `orvibo_raw_1` and
//! `orvibo_raw_2`)
//! and ZHA quirks
//! (Apache-2.0, commit d6fcec5: zhaquirks/tuya/__init__.py, zhaquirks/ikea/__init__.py,
//! zhaquirks/sonoff/zbm5.py, zhaquirks/konke/__init__.py); the implementation is original.
use crate::device_events::ClusterCommand;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const SCENES: u16 = 0x0005;
pub const ON_OFF: u16 = 0x0006;
pub const LEVEL_CONTROL: u16 = 0x0008;
pub const MULTISTATE_INPUT: u16 = 0x0012;
pub const PHILIPS: u16 = 0xfc00;
pub const SENGLED: u16 = 0xfc10;
/// The cluster ORVIBO scene switches send their presses on, as raw frames.
pub const ORVIBO: u16 = 0x0017;
pub const IKEA_SHORTCUT_V1: u16 = 0xfc7f;
pub const IKEA_SHORTCUT: u16 = 0xfc80;
const PHILIPS_MANUFACTURER: u16 = 0x100b;
const IKEA_MANUFACTURER: u16 = 0x117c;
const SENGLED_MANUFACTURER: u16 = 0x1160;
const PRESENT_VALUE: u16 = 0x0055;

pub const TUYA_PRIMITIVE: &str = "tuya.scene_button";
pub const TUYA_SCENE_PRIMITIVE: &str = "tuya.scene_endpoint";
pub const SIHAS_PRIMITIVE: &str = "shinasystem.button";
pub const SIHAS_NUMBERED_PRIMITIVE: &str = "shinasystem.buttons";
pub const EASYIOT_PRIMITIVE: &str = "easyiot.buttons";
pub const EWELINK_PRIMITIVE: &str = "ewelink.button";
pub const KONKE_SCENE_PRIMITIVE: &str = "konke.scene";
pub const LIDL_REMOTE_PRIMITIVE: &str = "lidl.remote";
pub const BINARY_INPUT_PRIMITIVE: &str = "bticino.binary_input";
pub const BINARY_INPUT: u16 = 0x000f;
pub const ORVIBO_PRIMITIVE: &str = "orvibo.raw_buttons";
pub const ORVIBO_STICKER_PRIMITIVE: &str = "orvibo.sticker_buttons";
pub const IKEA_MOTION_PRIMITIVE: &str = "ikea.timed_occupancy";
pub const PHILIPS_DIMMER_PRIMITIVE: &str = "philips.dimmer";
pub const PHILIPS_TAP_DIAL_PRIMITIVE: &str = "philips.tap_dial";
pub const PHILIPS_WALL_PRIMITIVE: &str = "philips.wall_switch";
pub const PHILIPS_SMART_BUTTON_PRIMITIVE: &str = "philips.smart_button";
pub const IKEA_SHORTCUT_PRIMITIVE: &str = "ikea.shortcut";
pub const IKEA_SHORTCUT_V1_PRIMITIVE: &str = "ikea.shortcut_v1";
pub const IKEA_MEDIA_PRIMITIVE: &str = "ikea.media";
pub const IKEA_BILRESA_PRIMITIVE: &str = "ikea.bilresa_double";
pub const SENGLED_PRIMITIVE: &str = "sengled.switch";
pub const KONKE_PRIMITIVE: &str = "konke.button";
pub const THIRD_REALITY_PRIMITIVE: &str = "thirdreality.button";
pub const SLACKY_PRIMITIVE: &str = "slacky.multistate";
pub const DNCKAT_PRIMITIVE: &str = "dnckat.button";
/// Remotes that select a scene by writing its number into Basic 0x4005 on the coordinator
/// (muller_licht.ts `tint_scene`, sunricher.ts `ZG2858A`): the write is the press `scene_<n>`.
pub const SCENE_WRITE_PRIMITIVE: &str = "basic.scene_write";
pub const BASIC: u16 = 0x0000;
pub const SCENE_WRITE: u16 = 0x4005;

/// Tuya presses (0xFD: 0 single, 1 double, 2 hold), knob rotation (0xFC: 0 right, 1 left) and
/// the standard On/Off commands a TS004F in command mode sends from the same endpoint.
pub const TUYA_ACTIONS: [&str; 8] = [
    "single",
    "double",
    "hold",
    "rotate_left",
    "rotate_right",
    "off",
    "on",
    "toggle",
];
/// TS0726 scene buttons: command 0xFD from endpoint n is scene n, whatever its payload.
pub const TUYA_SCENE_ACTIONS: [&str; 8] = [
    "scene_1", "scene_2", "scene_3", "scene_4", "scene_5", "scene_6", "scene_7", "scene_8",
];
/// SiHAS remotes: Off is a single press, On a double press and Toggle a long press; the
/// remotes with several buttons prefix the button, which is the sending endpoint (1-4).
/// easyiot remotes name every press by its button (1-8): Toggle is a single press, On a
/// double press and Off a long press.
pub const SIHAS_ACTIONS: [&str; 3] = ["single", "double", "long"];
/// SONOFF SNZB-01 and Develco SBTZB-110 buttons: Toggle is a single press, On a double press
/// and Off a long press, sent from the button's endpoint.
pub const EWELINK_ACTIONS: [&str; 3] = ["single", "double", "long"];
/// Konke KK-TQ-J01W: its four keys recall scenes 241-244 (konke.ts `command_recall_konke`).
pub const KONKE_SCENE_ACTIONS: [&str; 4] = ["hexagon", "square", "triangle", "circle"];
/// Lidl FB20-002: Off is off, and On or Tuya's command 0xFD (whatever its payload) is on
/// (lidl.ts `FB20002_on`); a toggle is no press.
pub const LIDL_REMOTE_ACTIONS: [&str; 2] = ["off", "on"];
/// BTicino K4003C: a Binary Input present value of 1 is off and any other on
/// (bticino.ts `K4003C_binary_input`).
pub const BINARY_INPUT_ACTIONS: [&str; 2] = ["off", "on"];
/// ORVIBO scene switches: buttons 1-7, each clicked, held and released (orvibo.ts
/// `orvibo_raw_2`; the sticker switch's four buttons come as codes 3, 11, 7 and 15, `orvibo_raw_1`).
pub static ORVIBO_ACTIONS: [&str; 21] = [
    "button_1_click",
    "button_1_hold",
    "button_1_release",
    "button_2_click",
    "button_2_hold",
    "button_2_release",
    "button_3_click",
    "button_3_hold",
    "button_3_release",
    "button_4_click",
    "button_4_hold",
    "button_4_release",
    "button_5_click",
    "button_5_hold",
    "button_5_release",
    "button_6_click",
    "button_6_hold",
    "button_6_release",
    "button_7_click",
    "button_7_hold",
    "button_7_release",
];
pub static NUMBERED_ACTIONS: [&str; 24] = [
    "1_single", "1_double", "1_long", "2_single", "2_double", "2_long", "3_single", "3_double",
    "3_long", "4_single", "4_double", "4_long", "5_single", "5_double", "5_long", "6_single",
    "6_double", "6_long", "7_single", "7_double", "7_long", "8_single", "8_double", "8_long",
];
/// Not an event: the motion sensor's command sets the occupancy state.
pub const OCCUPANCY_ACTION: &str = "occupancy";
const IKEA_MOTION_ACTIONS: [&str; 1] = [OCCUPANCY_ACTION];
pub const PHILIPS_DIMMER_ACTIONS: [&str; 16] = [
    "on_press",
    "on_hold",
    "on_press_release",
    "on_hold_release",
    "up_press",
    "up_hold",
    "up_press_release",
    "up_hold_release",
    "down_press",
    "down_hold",
    "down_press_release",
    "down_hold_release",
    "off_press",
    "off_hold",
    "off_press_release",
    "off_hold_release",
];
pub const PHILIPS_TAP_DIAL_ACTIONS: [&str; 22] = [
    "button_1_press",
    "button_1_hold",
    "button_1_press_release",
    "button_1_hold_release",
    "button_2_press",
    "button_2_hold",
    "button_2_press_release",
    "button_2_hold_release",
    "button_3_press",
    "button_3_hold",
    "button_3_press_release",
    "button_3_hold_release",
    "button_4_press",
    "button_4_hold",
    "button_4_press_release",
    "button_4_hold_release",
    "dial_rotate_left_step",
    "dial_rotate_left_slow",
    "dial_rotate_left_fast",
    "dial_rotate_right_step",
    "dial_rotate_right_slow",
    "dial_rotate_right_fast",
];
/// The Hue wall switch module's two inputs (button 1 left, 2 right).
pub const PHILIPS_WALL_ACTIONS: [&str; 8] = [
    "left_press",
    "left_hold",
    "left_press_release",
    "left_hold_release",
    "right_press",
    "right_hold",
    "right_press_release",
    "right_hold_release",
];
/// The Hue smart button: its notifications always come from button 1; both release types are
/// a release.
pub const PHILIPS_SMART_BUTTON_ACTIONS: [&str; 3] = ["press", "hold", "release"];
pub const IKEA_SHORTCUT_ACTIONS: [&str; 5] = [
    "initial_press",
    "long_press",
    "short_release",
    "long_release",
    "double_press",
];
/// Older SYMFONISK gen 2 firmware names the dot in the payload.
pub const IKEA_SHORTCUT_V1_ACTIONS: [&str; 6] = [
    "1_initial_press",
    "1_double_press",
    "1_long_press",
    "2_initial_press",
    "2_double_press",
    "2_long_press",
];
/// SYMFONISK gen 2 volume and track buttons: Move with On/Off is a volume press, Move a volume
/// hold and Step a track skip (move or step mode 1 is down or previous).
pub const IKEA_MEDIA_ACTIONS: [&str; 6] = [
    "track_previous",
    "track_next",
    "volume_up",
    "volume_down",
    "volume_up_hold",
    "volume_down_hold",
];
/// BILRESA double presses arrive as IKEA's Scenes command 0x07; value 257 is the off button.
pub const IKEA_BILRESA_ACTIONS: [&str; 2] = ["off_double", "on_double"];
/// Upstream appends `_long` to the press code when the long-press marker is set; only these
/// combinations name presses the switch sends.
pub const SENGLED_ACTIONS: [&str; 10] = [
    "on",
    "up",
    "down",
    "off",
    "on_double",
    "on_long",
    "off_double",
    "off_long",
    "up_long",
    "down_long",
];
pub const KONKE_ACTIONS: [&str; 3] = ["single", "double", "hold"];
/// DNCKAT wall switch keys: a key's relay state change is also its press (custom_devices_diy.ts
/// `DNCKAT_S00X_buttons`: on is a release, off a hold).
pub const DNCKAT_ACTIONS: [&str; 2] = ["release", "hold"];
/// The scenes these remotes select: the tint remote's ten; definitions that name any scene
/// (`scene_*`) offer the same ten, and the six-scene remotes the first six.
pub const SCENE_WRITE_ACTIONS: [&str; 10] = [
    "scene_1", "scene_2", "scene_3", "scene_4", "scene_5", "scene_6", "scene_7", "scene_8",
    "scene_9", "scene_10",
];
/// The DNCKAT keys' upstream endpoint names by key count (endpoints 1 to n).
const DNCKAT_KEYS: [&[&str]; 3] = [
    &["left", "right"],
    &["left", "center", "right"],
    &["bottom_left", "bottom_right", "top_left", "top_right"],
];
pub const THIRD_REALITY_ACTIONS: [&str; 7] = [
    "hold",
    "single",
    "double",
    "triple",
    "quadruple",
    "release",
    "many",
];
/// The S3 scene button's three buttons report only these values.
const THIRD_REALITY_SCENE_ACTIONS: [&str; 4] = ["hold", "single", "double", "release"];
const STANDARD_ON_OFF_ACTIONS: [&str; 3] = ["off", "on", "toggle"];
/// Slacky-DIY firmware presses: Multistate Input present values 0-5, and 255 for a release.
pub const SLACKY_ACTIONS: [&str; 7] = [
    "hold",
    "single",
    "double",
    "triple",
    "quadruple",
    "quintuple",
    "release",
];

/// The event cluster and actions of one of these primitives.
pub fn family(primitive: &str) -> Option<(u16, &'static [&'static str])> {
    match primitive {
        TUYA_PRIMITIVE => Some((ON_OFF, &TUYA_ACTIONS)),
        TUYA_SCENE_PRIMITIVE => Some((ON_OFF, &TUYA_SCENE_ACTIONS)),
        SIHAS_PRIMITIVE => Some((ON_OFF, &SIHAS_ACTIONS)),
        SIHAS_NUMBERED_PRIMITIVE => Some((ON_OFF, &NUMBERED_ACTIONS[..12])),
        EASYIOT_PRIMITIVE => Some((ON_OFF, &NUMBERED_ACTIONS)),
        EWELINK_PRIMITIVE => Some((ON_OFF, &EWELINK_ACTIONS)),
        KONKE_SCENE_PRIMITIVE => Some((SCENES, &KONKE_SCENE_ACTIONS)),
        LIDL_REMOTE_PRIMITIVE => Some((ON_OFF, &LIDL_REMOTE_ACTIONS)),
        BINARY_INPUT_PRIMITIVE => Some((BINARY_INPUT, &BINARY_INPUT_ACTIONS)),
        ORVIBO_PRIMITIVE | ORVIBO_STICKER_PRIMITIVE => Some((ORVIBO, &ORVIBO_ACTIONS)),
        IKEA_MOTION_PRIMITIVE => Some((ON_OFF, &IKEA_MOTION_ACTIONS)),
        PHILIPS_DIMMER_PRIMITIVE => Some((PHILIPS, &PHILIPS_DIMMER_ACTIONS)),
        PHILIPS_TAP_DIAL_PRIMITIVE => Some((PHILIPS, &PHILIPS_TAP_DIAL_ACTIONS)),
        PHILIPS_WALL_PRIMITIVE => Some((PHILIPS, &PHILIPS_WALL_ACTIONS)),
        PHILIPS_SMART_BUTTON_PRIMITIVE => Some((PHILIPS, &PHILIPS_SMART_BUTTON_ACTIONS)),
        IKEA_SHORTCUT_PRIMITIVE => Some((IKEA_SHORTCUT, &IKEA_SHORTCUT_ACTIONS)),
        IKEA_SHORTCUT_V1_PRIMITIVE => Some((IKEA_SHORTCUT_V1, &IKEA_SHORTCUT_V1_ACTIONS)),
        IKEA_MEDIA_PRIMITIVE => Some((LEVEL_CONTROL, &IKEA_MEDIA_ACTIONS)),
        IKEA_BILRESA_PRIMITIVE => Some((SCENES, &IKEA_BILRESA_ACTIONS)),
        SENGLED_PRIMITIVE => Some((SENGLED, &SENGLED_ACTIONS)),
        KONKE_PRIMITIVE => Some((ON_OFF, &KONKE_ACTIONS)),
        THIRD_REALITY_PRIMITIVE => Some((MULTISTATE_INPUT, &THIRD_REALITY_ACTIONS)),
        SLACKY_PRIMITIVE => Some((MULTISTATE_INPUT, &SLACKY_ACTIONS)),
        DNCKAT_PRIMITIVE => Some((ON_OFF, &DNCKAT_ACTIONS)),
        SCENE_WRITE_PRIMITIVE => Some((BASIC, &SCENE_WRITE_ACTIONS)),
        _ => crate::vendor_presses::family(primitive),
    }
}
/// Whether a press reported as an attribute value also changes the reported state: a DNCKAT
/// key's relay switches with the press.
pub fn keeps_state(primitive: &str) -> bool {
    primitive == DNCKAT_PRIMITIVE
}
/// The capability of the component that owns this primitive's events.
pub fn event_capability(primitive: &str) -> &'static str {
    if primitive == IKEA_MOTION_PRIMITIVE {
        "zeesm.occupancy@1"
    } else {
        "zeesm.button@1"
    }
}
/// Presses these devices repeat with the same ZCL sequence number when an answer is missed;
/// zigbee-herdsman-converters (and ZHA for Tuya) drop the repeat.
pub fn deduplicated(primitive: &str) -> bool {
    matches!(
        primitive,
        TUYA_PRIMITIVE
            | PHILIPS_DIMMER_PRIMITIVE
            | PHILIPS_TAP_DIAL_PRIMITIVE
            | PHILIPS_WALL_PRIMITIVE
            | IKEA_MEDIA_PRIMITIVE
            | IKEA_BILRESA_PRIMITIVE
    ) || crate::vendor_presses::deduplicated(primitive)
}
/// Whether a manufacturer-specific frame may reach these decoders: Tuya presses with any code,
/// and the vendor clusters with their own vendor's code. The matched model's mapping decides.
pub fn manufacturer_frame(cluster: u16, command: u8, manufacturer: Option<u16>) -> bool {
    match (cluster, manufacturer) {
        (ON_OFF, Some(_)) => matches!(command, 0xfc | 0xfd),
        (PHILIPS, Some(PHILIPS_MANUFACTURER))
        | (IKEA_SHORTCUT | IKEA_SHORTCUT_V1, Some(IKEA_MANUFACTURER))
        | (SENGLED, Some(SENGLED_MANUFACTURER)) => true,
        (cluster, Some(code)) => crate::vendor_presses::manufacturer_frame(cluster, code),
        _ => manufacturer.is_none(),
    }
}

/// Decode one command for a mapping with one of these primitives; `None` for other
/// primitives. The caller checks the endpoint, cluster and the mapping's actions.
pub fn decode(primitive: &str, input: &ClusterCommand) -> Option<Result<Value, u8>> {
    family(primitive)?;
    Some(decode_inner(primitive, input))
}
fn decode_inner(primitive: &str, input: &ClusterCommand) -> Result<Value, u8> {
    if let Some(decoded) = crate::vendor_presses::command(primitive, input) {
        return decoded;
    }
    let manufacturer_allowed = match primitive {
        TUYA_PRIMITIVE | TUYA_SCENE_PRIMITIVE | LIDL_REMOTE_PRIMITIVE => true,
        PHILIPS_DIMMER_PRIMITIVE
        | PHILIPS_TAP_DIAL_PRIMITIVE
        | PHILIPS_WALL_PRIMITIVE
        | PHILIPS_SMART_BUTTON_PRIMITIVE => {
            input.manufacturer.is_none_or(|m| m == PHILIPS_MANUFACTURER)
        }
        IKEA_SHORTCUT_PRIMITIVE | IKEA_SHORTCUT_V1_PRIMITIVE | IKEA_BILRESA_PRIMITIVE => {
            input.manufacturer.is_none_or(|m| m == IKEA_MANUFACTURER)
        }
        SENGLED_PRIMITIVE => input.manufacturer.is_none_or(|m| m == SENGLED_MANUFACTURER),
        _ => input.manufacturer.is_none(),
    };
    if !manufacturer_allowed {
        return Err(0x83);
    }
    // Hue notifications are cluster responses (server to client); the raw vendor frames are
    // taken in either direction, as upstream does; the rest are client commands.
    let direction = match primitive {
        PHILIPS_DIMMER_PRIMITIVE
        | PHILIPS_TAP_DIAL_PRIMITIVE
        | PHILIPS_WALL_PRIMITIVE
        | PHILIPS_SMART_BUTTON_PRIMITIVE => input.server_to_client,
        IKEA_SHORTCUT_V1_PRIMITIVE
        | SENGLED_PRIMITIVE
        | ORVIBO_PRIMITIVE
        | ORVIBO_STICKER_PRIMITIVE => true,
        _ => !input.server_to_client,
    };
    if !direction {
        return Err(0x81);
    }
    let bytes = &input.payload;
    let action = match primitive {
        SIHAS_PRIMITIVE | SIHAS_NUMBERED_PRIMITIVE => {
            let press = match input.command {
                0 => 0,
                1 => 1,
                2 => 2,
                _ => return Err(0x81),
            };
            if primitive == SIHAS_PRIMITIVE {
                SIHAS_ACTIONS[press]
            } else {
                let button = usize::from(input.endpoint)
                    .checked_sub(1)
                    .filter(|b| *b < 4)
                    .ok_or(0x85)?;
                NUMBERED_ACTIONS[button * 3 + press]
            }
        }
        EASYIOT_PRIMITIVE => {
            let press = match input.command {
                2 => 0,
                1 => 1,
                0 => 2,
                _ => return Err(0x81),
            };
            let button = usize::from(input.endpoint)
                .checked_sub(1)
                .filter(|b| *b < 8)
                .ok_or(0x85)?;
            NUMBERED_ACTIONS[button * 3 + press]
        }
        EWELINK_PRIMITIVE => match input.command {
            2 => EWELINK_ACTIONS[0],
            1 => EWELINK_ACTIONS[1],
            0 => EWELINK_ACTIONS[2],
            _ => return Err(0x81),
        },
        // Recall Scene: group ID (two bytes), scene ID.
        KONKE_SCENE_PRIMITIVE => match input.command {
            0x05 => {
                let scene = *bytes.get(2).ok_or(0x80)?;
                *KONKE_SCENE_ACTIONS
                    .get(usize::from(scene.checked_sub(241).ok_or(0x85)?))
                    .ok_or(0x85)?
            }
            _ => return Err(0x81),
        },
        LIDL_REMOTE_PRIMITIVE => match input.command {
            0xfd | 0x01 => "on",
            0x00 => "off",
            _ => return Err(0x81),
        },
        TUYA_SCENE_PRIMITIVE => match input.command {
            0xfd => *TUYA_SCENE_ACTIONS
                .get(usize::from(input.endpoint).wrapping_sub(1))
                .ok_or(0x85)?,
            _ => return Err(0x81),
        },
        TUYA_PRIMITIVE => match input.command {
            0xfd => match *bytes.first().ok_or(0x80)? {
                0 => "single",
                1 => "double",
                2 => "hold",
                _ => return Err(0x85),
            },
            0xfc => match *bytes.first().ok_or(0x80)? {
                0 => "rotate_right",
                1 => "rotate_left",
                _ => return Err(0x85),
            },
            0..=2 if bytes.is_empty() => STANDARD_ON_OFF_ACTIONS[usize::from(input.command)],
            0..=2 => return Err(0x80),
            _ => return Err(0x81),
        },
        IKEA_MOTION_PRIMITIVE => {
            // On with timed off: control bits, on time (tenths of a second), off wait time.
            if input.command != 0x42 {
                return Err(0x81);
            }
            let [control, low, high, _, _, ..] = bytes[..] else {
                return Err(0x80);
            };
            return Ok(json!({"action":OCCUPANCY_ACTION,
                "on_time_ds":u16::from_le_bytes([low, high]),
                "only_when_on":control & 1 != 0}));
        }
        PHILIPS_DIMMER_PRIMITIVE
        | PHILIPS_TAP_DIAL_PRIMITIVE
        | PHILIPS_WALL_PRIMITIVE
        | PHILIPS_SMART_BUTTON_PRIMITIVE => {
            // Button, three unknown bytes, press type, an unknown byte, time, direction.
            if input.command != 0 {
                return Err(0x81);
            }
            let [button, _, _, _, kind, _, time, direction, ..] = bytes[..] else {
                return Err(0x80);
            };
            return philips(primitive, button, kind, time, direction)
                .map(|a| json!({"action":a}))
                .ok_or(0x85);
        }
        IKEA_SHORTCUT_PRIMITIVE => {
            if bytes.is_empty() {
                return Err(0x80);
            }
            match input.command {
                1 => "initial_press",
                2 => "long_press",
                3 => "short_release",
                4 => "long_release",
                6 => "double_press",
                _ => return Err(0x81),
            }
        }
        IKEA_SHORTCUT_V1_PRIMITIVE => {
            // Upstream reads the dot and the press at frame offsets 5 and 6.
            let button = raw(input, 5).ok_or(0x80)?;
            let press = raw(input, 6).ok_or(0x80)?;
            let press = match press {
                1 => "initial_press",
                2 => "double_press",
                3 => "long_press",
                _ => return Err(0x85),
            };
            return Ok(json!({"action":format!("{button}_{press}")}));
        }
        IKEA_MEDIA_PRIMITIVE => {
            // Move with On/Off and Move carry the move mode and rate, Step the step mode,
            // step size and transition time; upstream names any mode but 1 up or next.
            let required = match input.command {
                0x01 | 0x05 => 2,
                0x02 => 4,
                _ => return Err(0x81),
            };
            if bytes.len() < required {
                return Err(0x80);
            }
            let down = bytes[0] == 1;
            match (input.command, down) {
                (0x05, false) => "volume_up",
                (0x05, true) => "volume_down",
                (0x01, false) => "volume_up_hold",
                (0x01, true) => "volume_down_hold",
                (_, false) => "track_next",
                (_, true) => "track_previous",
            }
        }
        IKEA_BILRESA_PRIMITIVE => {
            if input.command != 0x07 {
                return Err(0x81);
            }
            let [low, high, ..] = bytes[..] else {
                return Err(0x80);
            };
            if u16::from_le_bytes([low, high]) == 257 {
                "off_double"
            } else {
                "on_double"
            }
        }
        SENGLED_PRIMITIVE => {
            // Upstream reads the press at frame offset 5 and the long-press marker at 7.
            let code = raw(input, 5).ok_or(0x80)?;
            let name = match code {
                1 => "on",
                2 => "up",
                3 => "down",
                4 => "off",
                5 => "on_double",
                6 => "on_long",
                7 => "off_double",
                8 => "off_long",
                _ => return Err(0x85),
            };
            if raw(input, 7) == Some(2) {
                return Ok(json!({"action":format!("{name}_long")}));
            }
            name
        }
        ORVIBO_PRIMITIVE | ORVIBO_STICKER_PRIMITIVE => {
            // Upstream reads the button at frame offset 3 and the press at 5, whatever the
            // command; a frame naming no listed button or press is no press.
            let code = raw(input, 3).ok_or(0x80)?;
            let button = if primitive == ORVIBO_STICKER_PRIMITIVE {
                match code {
                    3 => 1,
                    11 => 2,
                    7 => 3,
                    15 => 4,
                    _ => return Err(0x85),
                }
            } else if (1..=7).contains(&code) {
                code
            } else {
                return Err(0x85);
            };
            let press = match raw(input, 5).ok_or(0x80)? {
                0 => 0,
                2 => 1,
                3 => 2,
                _ => return Err(0x85),
            };
            ORVIBO_ACTIONS[usize::from(button - 1) * 3 + press]
        }
        // Attribute presses: no command carries them.
        _ => return Err(0x81),
    };
    Ok(json!({"action":action}))
}
/// The byte at `index` of the whole ZCL frame, as upstream's raw converters index it: the
/// header is five bytes with a manufacturer code and three without.
fn raw(input: &ClusterCommand, index: usize) -> Option<u8> {
    let header = if input.manufacturer.is_some() { 5 } else { 3 };
    input.payload.get(index.checked_sub(header)?).copied()
}
fn philips(primitive: &str, button: u8, kind: u8, time: u8, direction: u8) -> Option<String> {
    let press = |kind: u8| match kind {
        0 => Some("press"),
        1 => Some("hold"),
        2 => Some("press_release"),
        3 => Some("hold_release"),
        _ => None,
    };
    if primitive == PHILIPS_SMART_BUTTON_PRIMITIVE {
        return Some(
            match kind {
                0 => "press",
                1 => "hold",
                2 | 3 => "release",
                _ => return None,
            }
            .to_owned(),
        );
    }
    if primitive == PHILIPS_WALL_PRIMITIVE {
        let side = match button {
            1 => "left",
            2 => "right",
            _ => return None,
        };
        return Some(format!("{side}_{}", press(kind)?));
    }
    if primitive == PHILIPS_DIMMER_PRIMITIVE {
        let button = match button {
            1 => "on",
            2 => "up",
            3 => "down",
            4 => "off",
            _ => return None,
        };
        return Some(format!("{button}_{}", press(kind)?));
    }
    match button {
        1..=4 => Some(format!("button_{button}_{}", press(kind)?)),
        20 => {
            // The direction byte is below 127 for a right turn; a left turn's time counts
            // down from 256.
            let right = direction < 127;
            let time = if right {
                u16::from(time)
            } else {
                256 - u16::from(time)
            };
            let speed = match time {
                0..=25 => "step",
                26..=75 => "slow",
                _ => "fast",
            };
            Some(format!(
                "dial_rotate_{}_{speed}",
                if right { "right" } else { "left" }
            ))
        }
        _ => None,
    }
}

/// A button press reported as an attribute value: Konke On/Off 0x0000 values 0x80-0x82, and
/// Third Reality and Slacky-DIY Multistate Input present values. Slacky firmware also reports
/// 300 when no press is pending, which upstream publishes as "N/A"; it is no press.
pub fn attribute_action(primitive: &str, attribute: u16, value: &Value) -> Option<&'static str> {
    match primitive {
        KONKE_PRIMITIVE if attribute == 0x0000 => match value.as_u64()? {
            0x80 => Some("single"),
            0x81 => Some("double"),
            0x82 => Some("hold"),
            _ => None,
        },
        THIRD_REALITY_PRIMITIVE if attribute == PRESENT_VALUE => {
            let value = value.as_f64().filter(|v| v.fract() == 0.0 && *v >= 0.0)?;
            Some(match value as u64 {
                0 => "hold",
                1 => "single",
                2 => "double",
                3 => "triple",
                4 => "quadruple",
                255 => "release",
                _ => "many",
            })
        }
        SLACKY_PRIMITIVE if attribute == PRESENT_VALUE => {
            let value = value.as_f64().filter(|v| v.fract() == 0.0 && *v >= 0.0)?;
            match value as u64 {
                255 => Some("release"),
                n => SLACKY_ACTIONS[..6].get(usize::try_from(n).ok()?).copied(),
            }
        }
        // On/Off 1 is a release and anything else a hold, as upstream compares `onOff === 1`.
        DNCKAT_PRIMITIVE if attribute == 0x0000 => {
            let on = match value {
                Value::Bool(b) => *b,
                v => v.as_u64()? == 1,
            };
            Some(if on { "release" } else { "hold" })
        }
        BINARY_INPUT_PRIMITIVE if attribute == PRESENT_VALUE => {
            let one = match value {
                Value::Bool(b) => *b,
                v => v.as_f64()? == 1.0,
            };
            Some(if one { "off" } else { "on" })
        }
        SCENE_WRITE_PRIMITIVE if attribute == SCENE_WRITE => {
            let scene = usize::try_from(value.as_u64()?).ok()?;
            SCENE_WRITE_ACTIONS.get(scene.checked_sub(1)?).copied()
        }
        _ => None,
    }
}

/// One component a device's presses or motion arrive on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub key: String,
    pub endpoint: u8,
    pub primitive: &'static str,
    pub actions: Vec<&'static str>,
    /// Bind the event cluster to the coordinator in automatic setup.
    pub bind: bool,
}
/// How a matched device's profile changes: its press components, the (endpoint, cluster)
/// pairs whose standard capabilities they replace, and whether battery reporting is left
/// unconfigured (the battery stays readable).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    pub buttons: Vec<Button>,
    pub replaced: Vec<(u8, u16)>,
    pub quiet_battery: bool,
}

const TUYA_MODELS: [&str; 8] = [
    "TS0041", "TS0041A", "TS0042", "TS0043", "TS0044", "TS0045", "TS0046", "TS004F",
];
fn key(prefix: &str, endpoint: u8, single: bool) -> String {
    if single {
        prefix.to_owned()
    } else {
        format!("{prefix}_{endpoint}")
    }
}
fn has(endpoint: &crate::radio::Endpoint, cluster: u16) -> bool {
    endpoint.input_clusters.contains(&cluster) || endpoint.output_clusters.contains(&cluster)
}

/// The press layout of a matched model, if it is one of these devices. Models match the
/// upstream definitions' Zigbee model IDs.
pub fn layout(
    manufacturer: &str,
    model: &str,
    endpoints: &[crate::radio::Endpoint],
) -> Option<Layout> {
    let manufacturer = manufacturer.trim_end_matches('\0');
    let model = model.trim_end_matches('\0');
    let exists = |id: u8| endpoints.iter().find(|e| e.id == id);
    let button = |key: String, endpoint: u8, primitive, actions: &[&'static str], bind| Button {
        key,
        endpoint,
        primitive,
        actions: actions.to_vec(),
        bind,
    };
    let mut layout = Layout::default();
    if TUYA_MODELS.contains(&model) {
        // Upstream numbers buttons by endpoint 1-8; the one-button models have one button
        // whatever endpoints they list.
        let mut presses: Vec<_> = endpoints
            .iter()
            .filter(|e| (1..=8).contains(&e.id) && has(e, ON_OFF))
            .collect();
        if presses.is_empty() {
            presses.extend(endpoints.first());
        }
        if matches!(model, "TS0041" | "TS0041A") {
            presses.truncate(1);
        }
        let single = presses.len() == 1;
        for e in presses {
            let mut actions = vec!["single", "double", "hold"];
            // Knobs (one endpoint) also turn; a TS004F in command mode sends standard On/Off.
            if model == "TS004F" && single {
                actions.extend(["rotate_left", "rotate_right"]);
            }
            let client = e.output_clusters.contains(&ON_OFF);
            if client {
                actions.extend(STANDARD_ON_OFF_ACTIONS);
            }
            layout.buttons.push(button(
                key("button", e.id, single),
                e.id,
                TUYA_PRIMITIVE,
                &actions[..],
                client,
            ));
            layout.replaced.push((e.id, ON_OFF));
        }
        // Battery reporting makes the scene switches drop off the network and drains them;
        // upstream still binds and reports it on the TS004F knob and scene remote.
        layout.quiet_battery = model != "TS004F";
        return Some(layout);
    }
    match model {
        // TS0726 switches: a scene button on each endpoint 1-8 with On/Off, beside its relay.
        "TS0726" => {
            let scenes: Vec<_> = endpoints
                .iter()
                .filter(|e| (1..=8).contains(&e.id) && has(e, ON_OFF))
                .collect();
            let single = scenes.len() == 1;
            for e in scenes {
                let action = TUYA_SCENE_ACTIONS[usize::from(e.id) - 1];
                layout.buttons.push(button(
                    key("scene", e.id, single),
                    e.id,
                    TUYA_SCENE_PRIMITIVE,
                    &[action],
                    true,
                ));
            }
        }
        // SiHAS remotes: presses are standard On/Off commands from each button's endpoint,
        // bound at setup as upstream binds them. The DIO-300Z's input is not transcribed.
        "BSM-300Z" | "SBM300ZB1" | "SBM300ZC1" => {
            let e = endpoints
                .iter()
                .find(|e| e.output_clusters.contains(&ON_OFF))
                .or_else(|| endpoints.first())?;
            layout.buttons.push(button(
                "button".into(),
                e.id,
                SIHAS_PRIMITIVE,
                &SIHAS_ACTIONS,
                true,
            ));
            layout.replaced.push((e.id, ON_OFF));
        }
        // SiHAS and easyiot remotes with several buttons: the actions carry the button's
        // number, so their components are named by endpoint like other per-endpoint
        // components ("buttons", "ep2.buttons") and MQTT adds no second number.
        "SBM300ZB2" | "SBM300ZC2" | "SBM300ZB3" | "SBM300ZC3" | "SBM300ZB4" | "SBM300ZC4"
        | "MSM-300Z" | "SQM300ZC4" | "ZB-WB01" | "ZB-WB02" | "ZB-WB03" | "ZB-WB08" => {
            let (buttons, primitive) = match model {
                "ZB-WB01" => (1, EASYIOT_PRIMITIVE),
                "ZB-WB02" => (2, EASYIOT_PRIMITIVE),
                "ZB-WB03" => (3, EASYIOT_PRIMITIVE),
                "ZB-WB08" => (8, EASYIOT_PRIMITIVE),
                _ => match model.as_bytes().last() {
                    Some(b'2') => (2, SIHAS_NUMBERED_PRIMITIVE),
                    Some(b'3') => (3, SIHAS_NUMBERED_PRIMITIVE),
                    _ => (4, SIHAS_NUMBERED_PRIMITIVE),
                },
            };
            for endpoint in 1..=buttons {
                let Some(e) = exists(endpoint) else {
                    continue;
                };
                let first = usize::from(endpoint - 1) * 3;
                layout.buttons.push(button(
                    if endpoint == 1 {
                        "buttons".into()
                    } else {
                        format!("ep{endpoint}.buttons")
                    },
                    e.id,
                    primitive,
                    &NUMBERED_ACTIONS[first..first + 3],
                    true,
                ));
                layout.replaced.push((e.id, ON_OFF));
            }
        }
        // Hue wall switch modules and the smart button: notifications from endpoint 1, bound
        // as upstream binds them, beside their standard On/Off and Level commands.
        "RDM001" | "9290030171" | "RDM004" | "ROM002" | "ROM001" | "RDM003" => {
            let wall = !matches!(model, "ROM001" | "RDM003");
            let (primitive, actions): (_, &[&'static str]) = if wall {
                (PHILIPS_WALL_PRIMITIVE, &PHILIPS_WALL_ACTIONS)
            } else {
                (
                    PHILIPS_SMART_BUTTON_PRIMITIVE,
                    &PHILIPS_SMART_BUTTON_ACTIONS,
                )
            };
            exists(1)?;
            layout
                .buttons
                .push(button("buttons".into(), 1, primitive, actions, true));
        }
        // Konke KK-TQ-J01W: Scenes recalls from the remote's endpoint.
        "3AFE241000040002" => {
            let e = endpoints
                .iter()
                .find(|e| e.output_clusters.contains(&SCENES))
                .or_else(|| endpoints.first())?;
            layout.buttons.push(button(
                "button".into(),
                e.id,
                KONKE_SCENE_PRIMITIVE,
                &KONKE_SCENE_ACTIONS,
                false,
            ));
            layout.replaced.push((e.id, SCENES));
        }
        // Lidl FB20-002: its On button sends Tuya's 0xFD; Off stays the standard command.
        "TS1001" if manufacturer == "_TYZB01_bngwdjsr" => {
            let e = endpoints
                .iter()
                .find(|e| e.output_clusters.contains(&ON_OFF))
                .or_else(|| endpoints.first())?;
            layout.buttons.push(button(
                "button".into(),
                e.id,
                LIDL_REMOTE_PRIMITIVE,
                &LIDL_REMOTE_ACTIONS,
                false,
            ));
            layout.replaced.push((e.id, ON_OFF));
        }
        // BTicino K4003C: the input's Binary Input reports are presses; upstream binds the
        // cluster.
        " Light switch with neutral" => {
            let e = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&BINARY_INPUT))
                .or_else(|| endpoints.first())?;
            layout.buttons.push(button(
                "button".into(),
                e.id,
                BINARY_INPUT_PRIMITIVE,
                &BINARY_INPUT_ACTIONS,
                true,
            ));
            layout.replaced.push((e.id, BINARY_INPUT));
        }
        // SONOFF SNZB-01 (and its relabels) and Develco SBTZB-110: presses are standard On/Off
        // commands from the button's endpoint, bound at setup as upstream binds them.
        "WB01" | "WB-01" | "SNZB-01" | "CK-TLSR8656-SS5-01(7000)" | "SBTZB-110" | "SNZB-01P" => {
            let e = endpoints
                .iter()
                .find(|e| e.output_clusters.contains(&ON_OFF))
                .or_else(|| endpoints.first())?;
            layout.buttons.push(button(
                "button".into(),
                e.id,
                EWELINK_PRIMITIVE,
                &EWELINK_ACTIONS,
                true,
            ));
            layout.replaced.push((e.id, ON_OFF));
        }
        "TRADFRI motion sensor" if manufacturer.starts_with("IKEA") => {
            let e = endpoints
                .iter()
                .find(|e| e.output_clusters.contains(&ON_OFF))
                .or_else(|| endpoints.first())?;
            layout.buttons.push(button(
                "occupancy".into(),
                e.id,
                IKEA_MOTION_PRIMITIVE,
                &IKEA_MOTION_ACTIONS,
                true,
            ));
            layout.replaced.push((e.id, ON_OFF));
        }
        "RWL020" | "RWL021" | "RWL022" | "RDM002" => {
            let (endpoint, primitive) = match model {
                "RWL020" | "RWL021" => (2, PHILIPS_DIMMER_PRIMITIVE),
                "RWL022" => (1, PHILIPS_DIMMER_PRIMITIVE),
                _ => (1, PHILIPS_TAP_DIAL_PRIMITIVE),
            };
            let (_, actions) = family(primitive)?;
            exists(endpoint)?;
            layout
                .buttons
                .push(button("buttons".into(), endpoint, primitive, actions, true));
            // Upstream ignores the dimmers' standard On/Off and level commands, and the tap
            // dial's On/Off commands.
            layout.replaced.push((1, ON_OFF));
            if primitive == PHILIPS_DIMMER_PRIMITIVE {
                layout.replaced.push((1, 0x0008));
            }
        }
        "SOMRIG shortcut button" | "SYMFONISK sound remote gen2" => {
            let (dots, prefix) = if model.starts_with("SOMRIG") {
                ([1, 2], "button")
            } else {
                ([2, 3], "dots")
            };
            for (index, endpoint) in dots.into_iter().enumerate() {
                let Some(e) = exists(endpoint) else {
                    continue;
                };
                layout.buttons.push(button(
                    format!("{prefix}_{}", index + 1),
                    e.id,
                    IKEA_SHORTCUT_PRIMITIVE,
                    &IKEA_SHORTCUT_ACTIONS,
                    true,
                ));
            }
            // Older SYMFONISK gen 2 firmware sends both dots on endpoint 1's 0xFC7F.
            if let Some(e) = exists(1).filter(|e| has(e, IKEA_SHORTCUT_V1)) {
                layout.buttons.push(button(
                    "dots".into(),
                    e.id,
                    IKEA_SHORTCUT_V1_PRIMITIVE,
                    &IKEA_SHORTCUT_V1_ACTIONS,
                    e.output_clusters.contains(&IKEA_SHORTCUT_V1),
                ));
            }
            // The SYMFONISK's volume and track buttons send Level Control commands from
            // endpoint 1, bound as upstream binds them (`ikeaMediaCommands`).
            if !model.starts_with("SOMRIG")
                && let Some(e) = exists(1).filter(|e| e.output_clusters.contains(&LEVEL_CONTROL))
            {
                layout.buttons.push(button(
                    "media".into(),
                    e.id,
                    IKEA_MEDIA_PRIMITIVE,
                    &IKEA_MEDIA_ACTIONS,
                    true,
                ));
                layout.replaced.push((e.id, LEVEL_CONTROL));
            }
        }
        // BILRESA remotes (E2489 buttons, E2490 scroll wheel): double presses as IKEA's Scenes
        // command from the endpoints that send Scenes commands, beside their standard On/Off and
        // Level commands; upstream binds no Scenes destination for them.
        "09B9" | "09BA" => {
            let mut senders = endpoints
                .iter()
                .filter(|e| e.output_clusters.contains(&SCENES))
                .collect::<Vec<_>>();
            if senders.is_empty() {
                senders.extend(endpoints.first());
            }
            let single = senders.len() == 1;
            for e in senders {
                layout.buttons.push(button(
                    if single {
                        "double_press".into()
                    } else {
                        format!("ep{}.double_press", e.id)
                    },
                    e.id,
                    IKEA_BILRESA_PRIMITIVE,
                    &IKEA_BILRESA_ACTIONS,
                    false,
                ));
            }
        }
        // ORVIBO MixSwitch (T20S3Z three buttons, T40S6Z six), LivingWise LVS-SC7 (seven) and the
        // ORVIBO sticker switch CR11S8UZ (four): raw frames of cluster 0x0017, which upstream takes
        // from any endpoint; the endpoint listing the cluster, or the first, owns the buttons.
        "cef8701bb8664a67a83033c071ef05f2"
        | "bcb949e87e8c4ea6bc2803052dd8fbf5"
        | "75d430d66c164c26ac8601c05932dc94"
        | "3c4e4fc81ed442efaf69353effcdfc5f"
        | "51725b7bcba945c8a595b325127461e9" => {
            let (primitive, buttons) = match model {
                "cef8701bb8664a67a83033c071ef05f2" => (ORVIBO_PRIMITIVE, 3),
                "bcb949e87e8c4ea6bc2803052dd8fbf5" => (ORVIBO_PRIMITIVE, 6),
                "75d430d66c164c26ac8601c05932dc94" => (ORVIBO_PRIMITIVE, 7),
                _ => (ORVIBO_STICKER_PRIMITIVE, 4),
            };
            let e = endpoints
                .iter()
                .find(|e| has(e, ORVIBO))
                .or_else(|| endpoints.first())?;
            layout.buttons.push(button(
                "buttons".into(),
                e.id,
                primitive,
                &ORVIBO_ACTIONS[..buttons * 3],
                false,
            ));
        }
        "E1E-G7F" => {
            let e = endpoints.first()?;
            layout.buttons.push(button(
                "buttons".into(),
                e.id,
                SENGLED_PRIMITIVE,
                &SENGLED_ACTIONS,
                false,
            ));
        }
        "ZBM5-1C-120" | "ZBM5-1C-80/86" | "ZBM5-2C-120" | "ZBM5-2C-80/86" | "ZBM5-3C-120"
        | "ZBM5-3C-80/86" => {
            // Toggle presses from each channel's endpoint, which lists no On/Off client;
            // upstream does not bind them (`commandsOnOff({bind: false})`).
            let channels = model.as_bytes()[5] - b'0';
            for endpoint in 1..=channels {
                let Some(e) = exists(endpoint) else {
                    continue;
                };
                let key = if e.id == 1 {
                    "on_off_actions".to_owned()
                } else {
                    format!("ep{}.on_off_actions", e.id)
                };
                layout.buttons.push(button(
                    key,
                    e.id,
                    "zcl.on_off_commands",
                    &STANDARD_ON_OFF_ACTIONS,
                    false,
                ));
            }
        }
        // Remotes writing the selected scene into Basic 0x4005: Müller Licht tint remotes
        // (404022/404049C, and MLI-404011/MLI-404049 with six scenes), Paul Neuhaus Q-REMOTE
        // and Paulmann 500.67 on their first endpoint, beside their standard command
        // components; Sunricher ZG2858A on each of its three endpoints, with Basic's client
        // bound as upstream binds it.
        "tint-Remote-white"
        | "NLG-remote"
        | "Neuhaus remote"
        | "RemoteControl"
        | "50067"
        | "ZBT-Remote-ALL-RGBW" => {
            let e = endpoints.first()?;
            let actions = if model == "ZBT-Remote-ALL-RGBW" {
                &SCENE_WRITE_ACTIONS[..6]
            } else {
                &SCENE_WRITE_ACTIONS[..]
            };
            layout.buttons.push(button(
                "scene".into(),
                e.id,
                SCENE_WRITE_PRIMITIVE,
                actions,
                false,
            ));
        }
        "Remote Control" if manufacturer == "MLI" => {
            let e = endpoints.first()?;
            layout.buttons.push(button(
                "scene".into(),
                e.id,
                SCENE_WRITE_PRIMITIVE,
                &SCENE_WRITE_ACTIONS,
                false,
            ));
        }
        "ZG2858A" => {
            for endpoint in 1..=3 {
                let Some(e) = exists(endpoint) else {
                    continue;
                };
                layout.buttons.push(button(
                    format!("scene_{endpoint}"),
                    e.id,
                    SCENE_WRITE_PRIMITIVE,
                    &SCENE_WRITE_ACTIONS[..6],
                    true,
                ));
            }
        }
        // DNCKAT wall switches: each key's relay state report is also a press, named by the
        // key's upstream endpoint name; the relays stay switches and nothing is bound for it.
        "DNCKAT_S002" | "DNCKAT_S003" | "DNCKAT_S004" => {
            let names = DNCKAT_KEYS[usize::from(model.as_bytes()[10] - b'2')];
            for (index, name) in names.iter().enumerate() {
                let Some(e) = exists(index as u8 + 1) else {
                    continue;
                };
                layout.buttons.push(button(
                    format!("button_{name}"),
                    e.id,
                    DNCKAT_PRIMITIVE,
                    &DNCKAT_ACTIONS,
                    false,
                ));
            }
        }
        "3AFE170100510001" | "3AFE280100510001" => {
            let e = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&ON_OFF))
                .or_else(|| endpoints.first())?;
            layout.buttons.push(button(
                "button".into(),
                e.id,
                KONKE_PRIMITIVE,
                &KONKE_ACTIONS,
                false,
            ));
            layout.replaced.push((e.id, ON_OFF));
        }
        "3RSB22BZ" => {
            let e = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&MULTISTATE_INPUT))
                .or_else(|| endpoints.first())?;
            layout.buttons.push(button(
                "button".into(),
                e.id,
                THIRD_REALITY_PRIMITIVE,
                &THIRD_REALITY_ACTIONS,
                false,
            ));
            layout.replaced.push((e.id, MULTISTATE_INPUT));
        }
        "3RSB01085Z" => {
            for endpoint in 1..=3 {
                let Some(e) = exists(endpoint) else {
                    continue;
                };
                layout.buttons.push(button(
                    format!("button_{endpoint}"),
                    e.id,
                    THIRD_REALITY_PRIMITIVE,
                    &THIRD_REALITY_SCENE_ACTIONS,
                    false,
                ));
                layout.replaced.push((e.id, MULTISTATE_INPUT));
            }
        }
        // Slacky-DIY firmware (`localActionExtend` without reporting): one button on the
        // endpoint that lists Multistate Input, or one per numbered endpoint, named by it as
        // upstream's endpoint names are; the input cluster is bound. The FreePad keypads'
        // standard command and switch settings components alone fill a profile (32), so
        // they get no layout.
        "QS-Zigbee-SEC01-Mod" | "TSM1-SlD" | "TSM1-0025-SlD" => {
            let e = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&MULTISTATE_INPUT))
                .or_else(|| endpoints.first())?;
            layout.buttons.push(button(
                "button".into(),
                e.id,
                SLACKY_PRIMITIVE,
                &SLACKY_ACTIONS,
                true,
            ));
            layout.replaced.push((e.id, MULTISTATE_INPUT));
        }
        "TS0041-M001-SlD"
        | "TS0041-M002-SlD"
        | "TS0041-M005-SlD"
        | "QS-Zigbee-SEC02-Mod"
        | "TS0042-M003-SlD"
        | "TS0042-M006-SlD"
        | "TS0042-z-SlD"
        | "TS0043-M007-SlD"
        | "TS0043-z-SlD"
        | "TS0044-M004-SlD"
        | "TS0044-z-SlD"
        | "TS0046-z-SlD" => {
            let count = match model {
                "QS-Zigbee-SEC02-Mod" => 2,
                // TS004n: n buttons (TS0046: six).
                _ => model.as_bytes()[5] - b'0',
            };
            for endpoint in 1..=count {
                let Some(e) = exists(endpoint) else {
                    continue;
                };
                layout.buttons.push(button(
                    format!("button_{endpoint}"),
                    e.id,
                    SLACKY_PRIMITIVE,
                    &SLACKY_ACTIONS,
                    true,
                ));
                layout.replaced.push((e.id, MULTISTATE_INPUT));
            }
        }
        _ => return crate::vendor_presses::layout(manufacturer, model, endpoints),
    }
    Some(layout)
}

/// Recently delivered ZCL sequence numbers per device endpoint, for the presses upstream
/// de-duplicates: the last five within ten seconds, for at most `RECENT_ENDPOINTS` endpoints.
#[derive(Default)]
pub struct Recent(BTreeMap<(Uuid, u8), Vec<(u8, Instant)>>);
const RECENT_ENDPOINTS: usize = 1024;
const RECENT_KEEP: usize = 5;
const RECENT_WINDOW: Duration = Duration::from_secs(10);
impl Recent {
    /// Whether this frame repeats a sequence number delivered recently; otherwise records it.
    pub fn repeated(&mut self, device: Uuid, endpoint: u8, sequence: u8, now: Instant) -> bool {
        let fresh = |at: &Instant| now.saturating_duration_since(*at) < RECENT_WINDOW;
        let key = (device, endpoint);
        if !self.0.contains_key(&key) && self.0.len() >= RECENT_ENDPOINTS {
            self.0
                .retain(|_, seen| seen.iter().any(|(_, at)| fresh(at)));
            if self.0.len() >= RECENT_ENDPOINTS {
                self.0.pop_first();
            }
        }
        let seen = self.0.entry(key).or_default();
        seen.retain(|(_, at)| fresh(at));
        if seen.iter().any(|(s, _)| *s == sequence) {
            return true;
        }
        seen.insert(0, (sequence, now));
        seen.truncate(RECENT_KEEP);
        false
    }
    /// Forget devices that are no longer kept.
    pub fn retain(&mut self, keep: impl Fn(&Uuid) -> bool) {
        self.0.retain(|(device, _), _| keep(device));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn command(cluster: u16, command: u8, payload: &[u8]) -> ClusterCommand {
        ClusterCommand {
            ieee: "0x00124b0000000001".into(),
            endpoint: 1,
            cluster,
            command,
            sequence: 1,
            server_to_client: false,
            manufacturer: None,
            payload: payload.to_vec(),
        }
    }
    fn action(primitive: &str, input: &ClusterCommand) -> Result<Value, u8> {
        decode(primitive, input)
            .unwrap()
            .map(|v| v["action"].clone())
    }
    #[test]
    fn tuya_presses_rotation_and_standard_commands() {
        let p = TUYA_PRIMITIVE;
        assert_eq!(action(p, &command(6, 0xfd, &[0])), Ok(json!("single")));
        assert_eq!(action(p, &command(6, 0xfd, &[1, 9])), Ok(json!("double")));
        assert_eq!(action(p, &command(6, 0xfd, &[2])), Ok(json!("hold")));
        assert_eq!(action(p, &command(6, 0xfd, &[3])), Err(0x85));
        assert_eq!(action(p, &command(6, 0xfd, &[])), Err(0x80));
        assert_eq!(
            action(p, &command(6, 0xfc, &[0])),
            Ok(json!("rotate_right"))
        );
        assert_eq!(action(p, &command(6, 0xfc, &[1])), Ok(json!("rotate_left")));
        assert_eq!(action(p, &command(6, 2, &[])), Ok(json!("toggle")));
        assert_eq!(action(p, &command(6, 0x40, &[])), Err(0x81));
        let mut coded = command(6, 0xfd, &[0]);
        coded.manufacturer = Some(0x1002);
        assert_eq!(action(p, &coded), Ok(json!("single")));
        coded.server_to_client = true;
        assert_eq!(action(p, &coded), Err(0x81));
        assert!(decode("zcl.on_off_commands", &coded).is_none());
    }
    #[test]
    fn hue_wall_switch_and_smart_button_notifications() {
        let notification = |button: u8, kind: u8| {
            let mut input = command(PHILIPS, 0, &[button, 0, 0x30, 0, kind, 0, 8, 0]);
            input.server_to_client = true;
            input
        };
        let wall = PHILIPS_WALL_PRIMITIVE;
        assert_eq!(action(wall, &notification(1, 0)), Ok(json!("left_press")));
        assert_eq!(
            action(wall, &notification(2, 3)),
            Ok(json!("right_hold_release"))
        );
        assert_eq!(action(wall, &notification(3, 0)), Err(0x85));
        let smart = PHILIPS_SMART_BUTTON_PRIMITIVE;
        assert_eq!(action(smart, &notification(1, 1)), Ok(json!("hold")));
        assert_eq!(action(smart, &notification(1, 3)), Ok(json!("release")));
        assert_eq!(action(smart, &notification(1, 4)), Err(0x85));
        let mut foreign = notification(1, 0);
        foreign.manufacturer = Some(0x117c);
        assert_eq!(action(wall, &foreign), Err(0x83));
        assert!(deduplicated(wall) && !deduplicated(smart));
        let endpoint = crate::radio::Endpoint {
            id: 1,
            profile_id: Some(0x0104),
            device_id: None,
            device_version: None,
            input_clusters: vec![0, 1, PHILIPS],
            output_clusters: vec![6, 8],
        };
        let layout = super::layout("Signify Netherlands B.V.", "RDM001", &[endpoint]).unwrap();
        assert_eq!(layout.buttons[0].primitive, wall);
        // The standard toggle and brightness commands stay events of their own.
        assert!(layout.replaced.is_empty());
    }
    #[test]
    fn sihas_presses_are_named_and_numbered_by_button() {
        assert_eq!(
            action(SIHAS_PRIMITIVE, &command(6, 0, &[])),
            Ok(json!("single"))
        );
        assert_eq!(
            action(SIHAS_PRIMITIVE, &command(6, 1, &[])),
            Ok(json!("double"))
        );
        assert_eq!(
            action(SIHAS_PRIMITIVE, &command(6, 2, &[])),
            Ok(json!("long"))
        );
        assert_eq!(action(SIHAS_PRIMITIVE, &command(6, 0x40, &[])), Err(0x81));
        let mut input = command(6, 2, &[]);
        input.endpoint = 3;
        assert_eq!(
            action(SIHAS_NUMBERED_PRIMITIVE, &input),
            Ok(json!("3_long"))
        );
        input.endpoint = 5;
        assert_eq!(action(SIHAS_NUMBERED_PRIMITIVE, &input), Err(0x85));
        input.endpoint = 1;
        input.manufacturer = Some(0x1234);
        assert_eq!(action(SIHAS_NUMBERED_PRIMITIVE, &input), Err(0x83));
        // easyiot: Toggle, On and Off are a single, double and long press of buttons 1-8.
        let mut input = command(6, 2, &[]);
        input.endpoint = 8;
        assert_eq!(action(EASYIOT_PRIMITIVE, &input), Ok(json!("8_single")));
        input.command = 0;
        assert_eq!(action(EASYIOT_PRIMITIVE, &input), Ok(json!("8_long")));
        input.command = 1;
        input.endpoint = 2;
        assert_eq!(action(EASYIOT_PRIMITIVE, &input), Ok(json!("2_double")));
        input.endpoint = 9;
        assert_eq!(action(EASYIOT_PRIMITIVE, &input), Err(0x85));
        input.endpoint = 1;
        input.command = 0x40;
        assert_eq!(action(EASYIOT_PRIMITIVE, &input), Err(0x81));
        // SONOFF and Develco buttons: Toggle, On and Off are a single, double and long press.
        for (id, expected) in [(2, "single"), (1, "double"), (0, "long")] {
            assert_eq!(
                action(EWELINK_PRIMITIVE, &command(6, id, &[])),
                Ok(json!(expected))
            );
        }
        assert_eq!(action(EWELINK_PRIMITIVE, &command(6, 0x40, &[])), Err(0x81));
        let mut input = command(6, 2, &[]);
        input.manufacturer = Some(0x1234);
        assert_eq!(action(EWELINK_PRIMITIVE, &input), Err(0x83));
        // Konke: scenes 241-244 of any group; other scenes are no press.
        assert_eq!(
            action(KONKE_SCENE_PRIMITIVE, &command(5, 5, &[0x01, 0x00, 243])),
            Ok(json!("triangle"))
        );
        assert_eq!(
            action(KONKE_SCENE_PRIMITIVE, &command(5, 5, &[0, 0, 244, 0, 0])),
            Ok(json!("circle"))
        );
        assert_eq!(
            action(KONKE_SCENE_PRIMITIVE, &command(5, 5, &[0, 0, 240])),
            Err(0x85)
        );
        assert_eq!(
            action(KONKE_SCENE_PRIMITIVE, &command(5, 5, &[0, 0, 245])),
            Err(0x85)
        );
        assert_eq!(
            action(KONKE_SCENE_PRIMITIVE, &command(5, 5, &[0, 0])),
            Err(0x80)
        );
        assert_eq!(
            action(KONKE_SCENE_PRIMITIVE, &command(5, 6, &[0, 0, 241])),
            Err(0x81)
        );
        // Lidl FB20-002: 0xFD with any payload and On are on, Off is off, Toggle no press.
        assert_eq!(
            action(LIDL_REMOTE_PRIMITIVE, &command(6, 0xfd, &[0])),
            Ok(json!("on"))
        );
        assert_eq!(
            action(LIDL_REMOTE_PRIMITIVE, &command(6, 1, &[])),
            Ok(json!("on"))
        );
        assert_eq!(
            action(LIDL_REMOTE_PRIMITIVE, &command(6, 0, &[])),
            Ok(json!("off"))
        );
        assert_eq!(
            action(LIDL_REMOTE_PRIMITIVE, &command(6, 2, &[])),
            Err(0x81)
        );
        // BTicino: present value 1 (or true) is off, anything else on.
        assert_eq!(
            attribute_action(BINARY_INPUT_PRIMITIVE, 0x55, &json!(1)),
            Some("off")
        );
        assert_eq!(
            attribute_action(BINARY_INPUT_PRIMITIVE, 0x55, &json!(true)),
            Some("off")
        );
        assert_eq!(
            attribute_action(BINARY_INPUT_PRIMITIVE, 0x55, &json!(0)),
            Some("on")
        );
        assert_eq!(
            attribute_action(BINARY_INPUT_PRIMITIVE, 0x51, &json!(1)),
            None
        );
        let endpoint = |id: u8| crate::radio::Endpoint {
            id,
            profile_id: Some(0x0104),
            device_id: None,
            device_version: None,
            input_clusters: vec![0, 1],
            output_clusters: vec![6],
        };
        let layout =
            super::layout("ShinaSystem", "SBM300ZB2", &[endpoint(1), endpoint(2)]).unwrap();
        let buttons = layout
            .buttons
            .iter()
            .map(|b| (b.key.as_str(), b.endpoint, b.actions.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            buttons,
            [
                ("buttons", 1, vec!["1_single", "1_double", "1_long"]),
                ("ep2.buttons", 2, vec!["2_single", "2_double", "2_long"])
            ]
        );
        assert_eq!(layout.replaced, [(1, ON_OFF), (2, ON_OFF)]);
        let remote = super::layout("easyiot", "ZB-WB01", &[endpoint(1), endpoint(2)]).unwrap();
        assert_eq!(
            remote
                .buttons
                .iter()
                .map(|b| (b.key.as_str(), b.primitive, b.bind))
                .collect::<Vec<_>>(),
            [("buttons", EASYIOT_PRIMITIVE, true)]
        );
        let single = super::layout("ShinaSystem", "BSM-300Z", &[endpoint(1)]).unwrap();
        assert_eq!(single.buttons[0].actions, SIHAS_ACTIONS);
    }
    #[test]
    fn orvibo_raw_frames_name_the_button_and_press() {
        // Upstream's sample frame 25,0,8,3,0,2: header (control, sequence, command 8), then the
        // button at frame offset 3 and the press at 5; the cluster's frames come in either
        // direction.
        let mut frame = command(ORVIBO, 8, &[3, 0, 2]);
        frame.server_to_client = true;
        assert_eq!(
            action(ORVIBO_STICKER_PRIMITIVE, &frame),
            Ok(json!("button_1_hold"))
        );
        assert_eq!(action(ORVIBO_PRIMITIVE, &frame), Ok(json!("button_3_hold")));
        frame.payload = vec![15, 0, 3];
        assert_eq!(
            action(ORVIBO_STICKER_PRIMITIVE, &frame),
            Ok(json!("button_4_release"))
        );
        assert_eq!(action(ORVIBO_PRIMITIVE, &frame), Err(0x85));
        frame.payload = vec![7, 0, 0];
        assert_eq!(
            action(ORVIBO_PRIMITIVE, &command(ORVIBO, 1, &[7, 0, 0])),
            Ok(json!("button_7_click"))
        );
        assert_eq!(
            action(ORVIBO_STICKER_PRIMITIVE, &frame),
            Ok(json!("button_3_click"))
        );
        // A press code upstream does not name, a short frame and a manufacturer-specific frame
        // are no press.
        assert_eq!(
            action(ORVIBO_PRIMITIVE, &command(ORVIBO, 8, &[1, 0, 1])),
            Err(0x85)
        );
        assert_eq!(
            action(ORVIBO_PRIMITIVE, &command(ORVIBO, 8, &[1, 0])),
            Err(0x80)
        );
        let mut coded = command(ORVIBO, 8, &[0, 0, 1, 0, 0]);
        coded.manufacturer = Some(0x1234);
        assert_eq!(action(ORVIBO_PRIMITIVE, &coded), Err(0x83));
        // The three-button MixSwitch offers its three buttons on the endpoint listing 0x0017.
        let endpoint = |id: u8, clusters: Vec<u16>| crate::radio::Endpoint {
            id,
            profile_id: Some(0x0104),
            device_id: None,
            device_version: None,
            input_clusters: clusters,
            output_clusters: vec![],
        };
        let layout = super::layout(
            "ORVIBO",
            "cef8701bb8664a67a83033c071ef05f2",
            &[endpoint(1, vec![0]), endpoint(2, vec![0, ORVIBO])],
        )
        .unwrap();
        assert_eq!(layout.buttons.len(), 1);
        assert_eq!(layout.buttons[0].endpoint, 2);
        assert_eq!(layout.buttons[0].actions, ORVIBO_ACTIONS[..9]);
        let sticker = super::layout(
            "ORVIBO",
            "51725b7bcba945c8a595b325127461e9",
            &[endpoint(1, vec![0])],
        )
        .unwrap();
        assert_eq!(sticker.buttons[0].primitive, ORVIBO_STICKER_PRIMITIVE);
        assert_eq!(sticker.buttons[0].actions.len(), 12);
    }
    #[test]
    fn ts0726_scenes_are_named_by_their_endpoint() {
        let p = TUYA_SCENE_PRIMITIVE;
        let mut input = command(6, 0xfd, &[0]);
        input.endpoint = 3;
        assert_eq!(action(p, &input), Ok(json!("scene_3")));
        // Upstream ignores the press value and the manufacturer code.
        input.payload = vec![2];
        input.manufacturer = Some(0x1002);
        assert_eq!(action(p, &input), Ok(json!("scene_3")));
        input.endpoint = 9;
        assert_eq!(action(p, &input), Err(0x85));
        input.endpoint = 1;
        input.command = 0xfc;
        assert_eq!(action(p, &input), Err(0x81));
        input.command = 0xfd;
        input.server_to_client = true;
        assert_eq!(action(p, &input), Err(0x81));
        // One scene button per endpoint with On/Off; the relays stay switches.
        let endpoint = |id: u8, clusters: Vec<u16>| crate::radio::Endpoint {
            id,
            profile_id: Some(0x0104),
            device_id: None,
            device_version: None,
            input_clusters: clusters,
            output_clusters: vec![],
        };
        let layout = super::layout(
            "_TZ3002_1s0vfmtv",
            "TS0726",
            &[
                endpoint(1, vec![0, 6]),
                endpoint(2, vec![6]),
                endpoint(242, vec![]),
            ],
        )
        .unwrap();
        let buttons = layout
            .buttons
            .iter()
            .map(|b| (b.key.as_str(), b.endpoint, b.actions.clone(), b.bind))
            .collect::<Vec<_>>();
        assert_eq!(
            buttons,
            [
                ("scene_1", 1, vec!["scene_1"], true),
                ("scene_2", 2, vec!["scene_2"], true)
            ]
        );
        assert!(layout.replaced.is_empty());
        let single = super::layout("_TZ3002_l8bfzlcd", "TS0726", &[endpoint(1, vec![6])]).unwrap();
        assert_eq!(single.buttons[0].key, "scene");
    }
    #[test]
    fn ikea_motion_carries_the_on_time_and_night_flag() {
        let input = command(6, 0x42, &[1, 0x08, 0x07, 0, 0]);
        assert_eq!(
            decode(IKEA_MOTION_PRIMITIVE, &input).unwrap(),
            Ok(json!({"action":"occupancy","on_time_ds":1800,"only_when_on":true}))
        );
        assert_eq!(
            action(IKEA_MOTION_PRIMITIVE, &command(6, 0x42, &[0, 1])),
            Err(0x80)
        );
        assert_eq!(
            action(IKEA_MOTION_PRIMITIVE, &command(6, 1, &[])),
            Err(0x81)
        );
    }
    #[test]
    fn hue_notifications_name_button_and_press() {
        let mut input = command(PHILIPS, 0, &[2, 0, 0x30, 0, 1, 0, 8, 0]);
        input.server_to_client = true;
        input.manufacturer = Some(PHILIPS_MANUFACTURER);
        assert_eq!(
            action(PHILIPS_DIMMER_PRIMITIVE, &input),
            Ok(json!("up_hold"))
        );
        assert_eq!(
            action(PHILIPS_TAP_DIAL_PRIMITIVE, &input),
            Ok(json!("button_2_hold"))
        );
        input.payload = vec![20, 0, 0, 0, 2, 0, 0xf0, 0xff];
        assert_eq!(
            action(PHILIPS_TAP_DIAL_PRIMITIVE, &input),
            Ok(json!("dial_rotate_left_step"))
        );
        input.payload = vec![20, 0, 0, 0, 2, 0, 50, 0];
        assert_eq!(
            action(PHILIPS_TAP_DIAL_PRIMITIVE, &input),
            Ok(json!("dial_rotate_right_slow"))
        );
        assert_eq!(action(PHILIPS_DIMMER_PRIMITIVE, &input), Err(0x85));
        input.payload.truncate(7);
        assert_eq!(action(PHILIPS_TAP_DIAL_PRIMITIVE, &input), Err(0x80));
        input.server_to_client = false;
        assert_eq!(action(PHILIPS_DIMMER_PRIMITIVE, &input), Err(0x81));
        input.manufacturer = Some(IKEA_MANUFACTURER);
        assert_eq!(action(PHILIPS_DIMMER_PRIMITIVE, &input), Err(0x83));
    }
    #[test]
    fn ikea_dots_and_sengled_raw_offsets() {
        let mut input = command(IKEA_SHORTCUT, 6, &[0]);
        input.manufacturer = Some(IKEA_MANUFACTURER);
        assert_eq!(
            action(IKEA_SHORTCUT_PRIMITIVE, &input),
            Ok(json!("double_press"))
        );
        input.command = 5;
        assert_eq!(action(IKEA_SHORTCUT_PRIMITIVE, &input), Err(0x81));
        // With a manufacturer code the payload starts at frame offset 5.
        let mut v1 = command(IKEA_SHORTCUT_V1, 1, &[2, 3]);
        v1.manufacturer = Some(IKEA_MANUFACTURER);
        assert_eq!(
            action(IKEA_SHORTCUT_V1_PRIMITIVE, &v1),
            Ok(json!("2_long_press"))
        );
        v1.manufacturer = None;
        v1.payload = vec![0, 0, 1, 1];
        assert_eq!(
            action(IKEA_SHORTCUT_V1_PRIMITIVE, &v1),
            Ok(json!("1_initial_press"))
        );
        let mut sengled = command(SENGLED, 0, &[2, 0, 2]);
        sengled.manufacturer = Some(SENGLED_MANUFACTURER);
        assert_eq!(action(SENGLED_PRIMITIVE, &sengled), Ok(json!("up_long")));
        sengled.payload = vec![7, 0, 1];
        assert_eq!(action(SENGLED_PRIMITIVE, &sengled), Ok(json!("off_double")));
        sengled.payload = vec![9];
        assert_eq!(action(SENGLED_PRIMITIVE, &sengled), Err(0x85));
        assert!(manufacturer_frame(SENGLED, 0, Some(SENGLED_MANUFACTURER)));
        assert!(!manufacturer_frame(SENGLED, 0, Some(IKEA_MANUFACTURER)));
        assert!(manufacturer_frame(ON_OFF, 0xfd, Some(0x1234)));
        assert!(!manufacturer_frame(ON_OFF, 0x01, Some(0x1234)));
    }
    #[test]
    fn symfonisk_media_and_bilresa_double_presses() {
        let media = |command: u8, payload: &[u8]| {
            action(
                IKEA_MEDIA_PRIMITIVE,
                &command_on(LEVEL_CONTROL, command, payload),
            )
        };
        // Move with On/Off (mode, rate), Move (mode, rate) and Step (mode, size, time).
        assert_eq!(media(0x05, &[0, 0xc3]), Ok(json!("volume_up")));
        assert_eq!(media(0x05, &[1, 0xc3]), Ok(json!("volume_down")));
        assert_eq!(media(0x01, &[0, 0xc3]), Ok(json!("volume_up_hold")));
        assert_eq!(media(0x01, &[1, 0xc3]), Ok(json!("volume_down_hold")));
        assert_eq!(media(0x02, &[0, 1, 0, 0]), Ok(json!("track_next")));
        assert_eq!(media(0x02, &[1, 1, 0, 0]), Ok(json!("track_previous")));
        // Upstream names any mode but 1 up.
        assert_eq!(media(0x05, &[3, 0xc3]), Ok(json!("volume_up")));
        // Short frames, Stop and other commands are no presses.
        assert_eq!(media(0x02, &[1, 1, 0]), Err(0x80));
        assert_eq!(media(0x05, &[1]), Err(0x80));
        assert_eq!(media(0x03, &[]), Err(0x81));
        assert_eq!(media(0x00, &[10, 0, 0]), Err(0x81));
        let mut coded = command_on(LEVEL_CONTROL, 0x05, &[0, 0xc3]);
        coded.manufacturer = Some(IKEA_MANUFACTURER);
        assert_eq!(action(IKEA_MEDIA_PRIMITIVE, &coded), Err(0x83));
        // BILRESA: IKEA's Scenes command 0x07, value 257 for the off button.
        let mut double = command_on(SCENES, 0x07, &[0x01, 0x01, 0x0d, 0x00]);
        double.manufacturer = Some(IKEA_MANUFACTURER);
        assert_eq!(
            action(IKEA_BILRESA_PRIMITIVE, &double),
            Ok(json!("off_double"))
        );
        double.payload = vec![0x00, 0x01, 0x0d, 0x00];
        assert_eq!(
            action(IKEA_BILRESA_PRIMITIVE, &double),
            Ok(json!("on_double"))
        );
        double.manufacturer = None;
        assert_eq!(
            action(IKEA_BILRESA_PRIMITIVE, &double),
            Ok(json!("on_double"))
        );
        double.payload = vec![0x01];
        assert_eq!(action(IKEA_BILRESA_PRIMITIVE, &double), Err(0x80));
        double.command = 0x08;
        double.payload = vec![0x01, 0x0d];
        assert_eq!(action(IKEA_BILRESA_PRIMITIVE, &double), Err(0x81));
        double.command = 0x07;
        double.manufacturer = Some(0x100b);
        assert_eq!(action(IKEA_BILRESA_PRIMITIVE, &double), Err(0x83));
        assert!(deduplicated(IKEA_MEDIA_PRIMITIVE) && deduplicated(IKEA_BILRESA_PRIMITIVE));

        let endpoint = |id: u8, input: Vec<u16>, output: Vec<u16>| crate::radio::Endpoint {
            id,
            profile_id: Some(0x0104),
            device_id: Some(0),
            device_version: Some(1),
            input_clusters: input,
            output_clusters: output,
        };
        // SYMFONISK gen 2: dots on endpoints 2 and 3, media commands from endpoint 1.
        let gen2 = layout(
            "IKEA of Sweden",
            "SYMFONISK sound remote gen2",
            &[
                endpoint(1, vec![0, 1, 3, 0x20], vec![3, 4, 6, 8, 0x19]),
                endpoint(2, vec![0, 0xfc80], vec![3, 4]),
                endpoint(3, vec![0, 0xfc80], vec![3, 4]),
            ],
        )
        .unwrap();
        let media = gen2.buttons.iter().find(|b| b.key == "media").unwrap();
        assert_eq!(media.endpoint, 1);
        assert_eq!(media.actions, IKEA_MEDIA_ACTIONS);
        assert!(media.bind);
        assert_eq!(gen2.replaced, [(1, LEVEL_CONTROL)]);
        // SOMRIG has no media buttons.
        let somrig = layout(
            "IKEA of Sweden",
            "SOMRIG shortcut button",
            &[
                endpoint(1, vec![0, 0xfc80], vec![6, 8]),
                endpoint(2, vec![0, 0xfc80], vec![]),
            ],
        )
        .unwrap();
        assert!(somrig.buttons.iter().all(|b| b.key != "media"));
        assert!(somrig.replaced.is_empty());
        // BILRESA: one double-press component on the Scenes sender, not bound.
        let bilresa = layout(
            "IKEA of Sweden",
            "09B9",
            &[endpoint(1, vec![0, 1, 3], vec![3, 4, 5, 6, 8])],
        )
        .unwrap();
        assert_eq!(bilresa.buttons.len(), 1);
        assert_eq!(bilresa.buttons[0].key, "double_press");
        assert_eq!(bilresa.buttons[0].primitive, IKEA_BILRESA_PRIMITIVE);
        assert!(!bilresa.buttons[0].bind && bilresa.replaced.is_empty());
        let two = layout(
            "IKEA of Sweden",
            "09BA",
            &[
                endpoint(1, vec![0, 1], vec![5, 6]),
                endpoint(2, vec![0], vec![5, 8]),
            ],
        )
        .unwrap();
        assert_eq!(
            two.buttons
                .iter()
                .map(|b| b.key.as_str())
                .collect::<Vec<_>>(),
            ["ep1.double_press", "ep2.double_press"]
        );
    }
    fn command_on(cluster: u16, id: u8, payload: &[u8]) -> ClusterCommand {
        command(cluster, id, payload)
    }
    #[test]
    fn attribute_presses_and_layouts() {
        assert_eq!(
            attribute_action(KONKE_PRIMITIVE, 0, &json!(0x81)),
            Some("double")
        );
        assert_eq!(attribute_action(KONKE_PRIMITIVE, 0, &json!(1)), None);
        assert_eq!(
            attribute_action(THIRD_REALITY_PRIMITIVE, 0x55, &json!(255.0)),
            Some("release")
        );
        assert_eq!(
            attribute_action(THIRD_REALITY_PRIMITIVE, 0x55, &json!(7)),
            Some("many")
        );
        assert_eq!(
            attribute_action(THIRD_REALITY_PRIMITIVE, 0x55, &json!(1.5)),
            None
        );
        // Slacky-DIY: 5 is a fifth press, 255 a release; 300 (nothing pending) and other
        // values are no press.
        assert_eq!(
            attribute_action(SLACKY_PRIMITIVE, 0x55, &json!(5)),
            Some("quintuple")
        );
        assert_eq!(
            attribute_action(SLACKY_PRIMITIVE, 0x55, &json!(255.0)),
            Some("release")
        );
        assert_eq!(
            attribute_action(SLACKY_PRIMITIVE, 0x55, &json!(0)),
            Some("hold")
        );
        for value in [json!(300), json!(6), json!(-1), json!(2.5)] {
            assert_eq!(
                attribute_action(SLACKY_PRIMITIVE, 0x55, &value),
                None,
                "{value}"
            );
        }
        assert_eq!(attribute_action(SLACKY_PRIMITIVE, 0x0051, &json!(1)), None);
        // DNCKAT keys: on is a release, off a hold; the relay keeps its state.
        assert_eq!(
            attribute_action(DNCKAT_PRIMITIVE, 0, &json!(true)),
            Some("release")
        );
        assert_eq!(
            attribute_action(DNCKAT_PRIMITIVE, 0, &json!(0)),
            Some("hold")
        );
        assert_eq!(attribute_action(DNCKAT_PRIMITIVE, 0x4003, &json!(1)), None);
        assert!(keeps_state(DNCKAT_PRIMITIVE) && !keeps_state(KONKE_PRIMITIVE));
        // Scene writes: Basic 0x4005 n is scene_n, for the scenes the remotes offer.
        assert_eq!(
            attribute_action(SCENE_WRITE_PRIMITIVE, SCENE_WRITE, &json!(3)),
            Some("scene_3")
        );
        assert_eq!(
            attribute_action(SCENE_WRITE_PRIMITIVE, SCENE_WRITE, &json!(10)),
            Some("scene_10")
        );
        for value in [json!(0), json!(11), json!(-1), json!("2")] {
            assert_eq!(
                attribute_action(SCENE_WRITE_PRIMITIVE, SCENE_WRITE, &value),
                None,
                "{value}"
            );
        }
        assert_eq!(
            attribute_action(SCENE_WRITE_PRIMITIVE, 0x4004, &json!(3)),
            None
        );
        let endpoint = |id: u8, input: Vec<u16>, output: Vec<u16>| crate::radio::Endpoint {
            id,
            profile_id: Some(0x0104),
            device_id: Some(0),
            device_version: Some(1),
            input_clusters: input,
            output_clusters: output,
        };
        let tuya = layout(
            "_TZ3000_bi6lpsew",
            "TS0043",
            &[
                endpoint(1, vec![0, 1, 6], vec![0x19]),
                endpoint(2, vec![1, 6], vec![]),
                endpoint(3, vec![1, 6], vec![]),
            ],
        )
        .unwrap();
        assert_eq!(
            tuya.buttons
                .iter()
                .map(|b| b.key.as_str())
                .collect::<Vec<_>>(),
            ["button_1", "button_2", "button_3"]
        );
        assert_eq!(tuya.buttons[0].actions, ["single", "double", "hold"]);
        assert_eq!(tuya.replaced, [(1, 6), (2, 6), (3, 6)]);
        assert!(tuya.quiet_battery);
        let knob = layout(
            "_TZ3000_4fjiwweb",
            "TS004F",
            &[endpoint(1, vec![0, 1, 6], vec![6, 8])],
        )
        .unwrap();
        assert_eq!(knob.buttons[0].key, "button");
        assert!(!knob.quiet_battery);
        assert!(knob.buttons[0].actions.contains(&"rotate_left"));
        assert!(knob.buttons[0].actions.contains(&"toggle"));
        assert!(knob.buttons[0].bind);
        let zbm5 = layout(
            "SONOFF",
            "ZBM5-2C-120",
            &[
                endpoint(1, vec![0, 6], vec![]),
                endpoint(2, vec![6], vec![]),
            ],
        )
        .unwrap();
        assert_eq!(zbm5.buttons[1].key, "ep2.on_off_actions");
        assert!(zbm5.replaced.is_empty() && !zbm5.buttons[0].bind);
        // DNCKAT: keys named by their upstream endpoint names, beside the relays.
        let dnckat = layout(
            "",
            "DNCKAT_S004",
            &(1..=4)
                .map(|id| endpoint(id, vec![6], vec![]))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(
            dnckat
                .buttons
                .iter()
                .map(|b| (b.key.as_str(), b.endpoint))
                .collect::<Vec<_>>(),
            [
                ("button_bottom_left", 1),
                ("button_bottom_right", 2),
                ("button_top_left", 3),
                ("button_top_right", 4)
            ]
        );
        assert!(dnckat.replaced.is_empty() && !dnckat.buttons[0].bind);
        // Scene-writing remotes: one scene button beside the standard command components;
        // "Remote Control" is the tint remote only from MLI; ZG2858A has one per endpoint.
        let tint = layout("MLI", "Remote Control", &[endpoint(1, vec![0], vec![6, 8])]).unwrap();
        assert_eq!(
            (
                tint.buttons[0].key.as_str(),
                tint.buttons[0].primitive,
                tint.buttons[0].actions.len()
            ),
            ("scene", SCENE_WRITE_PRIMITIVE, 10)
        );
        assert!(tint.replaced.is_empty() && !tint.buttons[0].bind);
        assert!(layout("Other", "Remote Control", &[endpoint(1, vec![0], vec![6])]).is_none());
        let rgbw = layout(
            "MLI",
            "ZBT-Remote-ALL-RGBW",
            &[endpoint(1, vec![0], vec![6])],
        )
        .unwrap();
        assert_eq!(rgbw.buttons[0].actions.last(), Some(&"scene_6"));
        let zg2858a = layout(
            "Sunricher",
            "ZG2858A",
            &(1..=3)
                .map(|id| endpoint(id, vec![0, 1], vec![0, 6, 8]))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(
            zg2858a
                .buttons
                .iter()
                .map(|b| (b.key.as_str(), b.endpoint, b.bind, b.actions.len()))
                .collect::<Vec<_>>(),
            [
                ("scene_1", 1, true, 6),
                ("scene_2", 2, true, 6),
                ("scene_3", 3, true, 6)
            ]
        );
        // Slacky-DIY: one bound button per numbered endpoint the device has (TS0043: three,
        // two present here), or one on the Multistate Input endpoint.
        let slacky = layout(
            "Slacky-DIY",
            "TS0043-z-SlD",
            &[
                endpoint(1, vec![0, 0x12], vec![6]),
                endpoint(3, vec![0x12], vec![6]),
            ],
        )
        .unwrap();
        assert_eq!(
            slacky
                .buttons
                .iter()
                .map(|b| (b.key.as_str(), b.endpoint, b.bind))
                .collect::<Vec<_>>(),
            [("button_1", 1, true), ("button_3", 3, true)]
        );
        assert_eq!(slacky.replaced, [(1, 0x12), (3, 0x12)]);
        let module = layout(
            "Slacky-DIY",
            "QS-Zigbee-SEC01-Mod",
            &[
                endpoint(1, vec![0, 6], vec![]),
                endpoint(2, vec![0x12], vec![6]),
            ],
        )
        .unwrap();
        assert_eq!(
            (module.buttons[0].key.as_str(), module.buttons[0].endpoint),
            ("button", 2)
        );
        assert_eq!(module.buttons[0].primitive, SLACKY_PRIMITIVE);
        assert!(layout("Vendor", "Relay", &[endpoint(1, vec![6], vec![])]).is_none());
        assert!(
            layout(
                "Signify Netherlands B.V.",
                "RWL021",
                &[endpoint(1, vec![0], vec![6])]
            )
            .is_none()
        );
    }
    #[test]
    fn repeated_sequences_are_bounded() {
        let mut recent = Recent::default();
        let device = Uuid::nil();
        let now = Instant::now();
        assert!(!recent.repeated(device, 1, 7, now));
        assert!(recent.repeated(device, 1, 7, now));
        assert!(!recent.repeated(device, 2, 7, now));
        assert!(!recent.repeated(device, 1, 7, now + Duration::from_secs(11)));
        for s in 0..5 {
            recent.repeated(device, 1, s, now + Duration::from_secs(12));
        }
        // Only the last five are kept.
        assert!(!recent.repeated(device, 1, 7, now + Duration::from_secs(12)));
        for e in 0..=RECENT_ENDPOINTS {
            recent.repeated(Uuid::from_u128(e as u128 + 1), 1, 0, now);
        }
        assert!(recent.0.len() <= RECENT_ENDPOINTS);
        recent.retain(|_| false);
        assert!(recent.0.is_empty());
    }
}
