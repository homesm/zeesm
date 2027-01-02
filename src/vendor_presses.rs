//! Presses that further devices report as attribute values or send as their own commands,
//! beside the families of `crate::vendor_buttons`: Multistate Input present values (STREDA
//! rockers and doorbell button, JetHome inputs, ptvo firmware, the LeTV eight-key remote),
//! manufacturer attributes (SONOFF SNZB-01M keys, the SONOFF ZBMINIR2 external switch,
//! Schneider Wiser keys), Binary Input and On/Off reports (Gewiss push button, Candeo kinetic
//! switch hub, Telink remotes), J.XUAN's 0xFE05 and IAS zone statuses that encode a button
//! (Linxura, zunzunbee, IMOU).
//!
//! Attributes, values, models and action names are protocol facts of these devices as
//! documented by zigbee-herdsman-converters (MIT, commit fff5ded: src/devices/streda.ts
//! `rockerButtons`, jethome.ts `multiStateAction`, custom_devices_diy.ts
//! `ptvo_multistate_action`, letv.ts `qlwz_letv8key_switch`, sonoff.ts `key_action_event` and
//! `zbminiR2ExternalSwitchActions`, schneider_electric.ts `visaKeyEventNotification`,
//! gewiss.ts GWA1241, candeo.ts `kinetic_rf_button_multi_press`, tuya.ts `TLSR82xxAction`,
//! jxuan.ts `WSZ01_on_off_action`, linxura.ts `linxuraButton`, zunzunbee.ts
//! `fzZunzunbeeSlateSwitchIAS`, imou.ts `imouAlarmButton`); the tables and code are original.
//! Each press carries its upstream action name, endpoint names included, so a device's buttons
//! keep Zigbee2MQTT's names.
use crate::vendor_buttons::{Button, Layout};
use serde_json::Value;

const MULTISTATE_INPUT: u16 = 0x0012;
const BINARY_INPUT: u16 = 0x000f;
const ON_OFF: u16 = 0x0006;
const IAS_ZONE: u16 = 0x0500;
const PRESENT_VALUE: u16 = 0x0055;

pub const STREDA_PRIMITIVE: &str = "streda.rocker_1";
pub const STREDA_SECOND_PRIMITIVE: &str = "streda.rocker_2";
pub const STREDA_DOORBELL_PRIMITIVE: &str = "streda.doorbell_button";
pub const JETHOME_PRIMITIVE: &str = "jethome.input";
pub const PTVO_PRIMITIVE: &str = "ptvo.multistate";
pub const LETV_PRIMITIVE: &str = "letv.keys";
pub const SNZB01M_PRIMITIVE: &str = "sonoff.key_action";
pub const ZBMINIR2_PRIMITIVE: &str = "sonoff.external_switch";
pub const VISA_PRIMITIVE: &str = "schneider.key_event";
pub const GEWISS_PRIMITIVE: &str = "gewiss.binary_input";
pub const KINETIC_PRIMITIVE: &str = "candeo.kinetic";
pub const TELINK_PRIMITIVE: &str = "telink.on_off_report";
pub const JXUAN_PRIMITIVE: &str = "jxuan.click";
pub const LINXURA_PRIMITIVE: &str = "linxura.zone";
pub const ZUNZUNBEE_PRIMITIVE: &str = "zunzunbee.zone";
pub const IMOU_PRIMITIVE: &str = "imou.zone";
pub const SINOPE_PRIMITIVE: &str = "sinope.action_report";
/// Sinopé switches (sinope.ts `sinope`): 0xFF01 0x0054, its rocker's half and press.
const SINOPE_REPORTS: [(u64, &str); 8] = [
    (1, "up_clickdown"),
    (2, "up_single"),
    (3, "up_hold"),
    (4, "up_double"),
    (17, "down_clickdown"),
    (18, "down_single"),
    (19, "down_hold"),
    (20, "down_double"),
];
static SINOPE_ACTIONS: [&str; 8] = [
    "up_clickdown",
    "up_single",
    "up_hold",
    "up_double",
    "down_clickdown",
    "down_single",
    "down_hold",
    "down_double",
];

/// The Multistate Input values of a STREDA rocker (streda.ts `ROCKER_ACTIONS`).
const ROCKER: [(u64, &str); 8] = [
    (1, "single_up"),
    (2, "double_up"),
    (3, "release_up"),
    (4, "hold_up"),
    (11, "single_down"),
    (12, "double_down"),
    (13, "release_down"),
    (14, "hold_down"),
];
static STREDA_ACTIONS: [&str; 16] = [
    "single_up_button_1",
    "double_up_button_1",
    "release_up_button_1",
    "hold_up_button_1",
    "single_down_button_1",
    "double_down_button_1",
    "release_down_button_1",
    "hold_down_button_1",
    "single_up_button_2",
    "double_up_button_2",
    "release_up_button_2",
    "hold_up_button_2",
    "single_down_button_2",
    "double_down_button_2",
    "release_down_button_2",
    "hold_down_button_2",
];
static STREDA_DOORBELL_ACTIONS: [&str; 4] = [
    "single_doorbell_button",
    "double_doorbell_button",
    "release_doorbell_button",
    "hold_doorbell_button",
];
/// JetHome WS7 inputs in1-in3: the low byte of the present value (0 release, 1 single, 2
/// double, 3 triple, 4 hold) under a high byte of 0, 1, 2 or 4.
static JETHOME_ACTIONS: [&str; 15] = [
    "release_in1",
    "single_in1",
    "double_in1",
    "triple_in1",
    "hold_in1",
    "release_in2",
    "single_in2",
    "double_in2",
    "triple_in2",
    "hold_in2",
    "release_in3",
    "single_in3",
    "double_in3",
    "triple_in3",
    "hold_in3",
];
/// ptvo firmware (DIYRuZ R8-8, relays l1-l8): 0 release, 1 single, 2 double, 3 "tripple" (as
/// upstream spells it), 4 hold.
static PTVO_ACTIONS: [&str; 40] = [
    "release_l1",
    "single_l1",
    "double_l1",
    "tripple_l1",
    "hold_l1",
    "release_l2",
    "single_l2",
    "double_l2",
    "tripple_l2",
    "hold_l2",
    "release_l3",
    "single_l3",
    "double_l3",
    "tripple_l3",
    "hold_l3",
    "release_l4",
    "single_l4",
    "double_l4",
    "tripple_l4",
    "hold_l4",
    "release_l5",
    "single_l5",
    "double_l5",
    "tripple_l5",
    "hold_l5",
    "release_l6",
    "single_l6",
    "double_l6",
    "tripple_l6",
    "hold_l6",
    "release_l7",
    "single_l7",
    "double_l7",
    "tripple_l7",
    "hold_l7",
    "release_l8",
    "single_l8",
    "double_l8",
    "tripple_l8",
    "hold_l8",
];
/// LeTV eight-key remote: each key on its own endpoint (1 back, 2 down, 3 right, 4 up, 5 left,
/// 6 voice, 7 play, 8 center), pressed 0 hold, 1 single, 2 double or 3 "tripple".
static LETV_ACTIONS: [&str; 32] = [
    "hold_back",
    "single_back",
    "double_back",
    "tripple_back",
    "hold_down",
    "single_down",
    "double_down",
    "tripple_down",
    "hold_right",
    "single_right",
    "double_right",
    "tripple_right",
    "hold_up",
    "single_up",
    "double_up",
    "tripple_up",
    "hold_left",
    "single_left",
    "double_left",
    "tripple_left",
    "hold_voice",
    "single_voice",
    "double_voice",
    "tripple_voice",
    "hold_play",
    "single_play",
    "double_play",
    "tripple_play",
    "hold_center",
    "single_center",
    "double_center",
    "tripple_center",
];
/// SONOFF SNZB-01M: 0xFC12 0x0000 of each button's endpoint (1 single, 2 double, 3 long, 4
/// triple).
static SNZB01M_ACTIONS: [&str; 16] = [
    "single_button_1",
    "double_button_1",
    "long_button_1",
    "triple_button_1",
    "single_button_2",
    "double_button_2",
    "long_button_2",
    "triple_button_2",
    "single_button_3",
    "double_button_3",
    "long_button_3",
    "triple_button_3",
    "single_button_4",
    "double_button_4",
    "long_button_4",
    "triple_button_4",
];
/// SONOFF ZBMINIR2's external switch (0xFC11 0x0028: 2 double click, 3 long press); its single
/// presses are standard Toggle commands.
static ZBMINIR2_ACTIONS: [&str; 2] = ["double_click", "long_press"];
/// Schneider Wiser key event notifications: a report of 0xFC04 0x0020-0x0023, whatever its
/// value, is a press of key 1-4.
static VISA_ACTIONS: [&str; 4] = ["scene_1", "scene_2", "scene_3", "scene_4"];
/// Gewiss GWA1241: Binary Input present value 1 on endpoint 1 (top) or 10 (bottom).
static GEWISS_ACTIONS: [&str; 2] = ["press_top", "press_bottom"];
/// Candeo C-RFZB-HUB: any On/Off report from button endpoint n is its single press.
static KINETIC_ACTIONS: [&str; 8] = [
    "button_1_single_pressed",
    "button_2_single_pressed",
    "button_3_single_pressed",
    "button_4_single_pressed",
    "button_5_single_pressed",
    "button_6_single_pressed",
    "button_7_single_pressed",
    "button_8_single_pressed",
];
/// Telink two-button remotes: an On/Off report from endpoint n is `on_n` or `off_n`.
static TELINK_ACTIONS: [&str; 4] = ["on_1", "off_1", "on_2", "off_2"];
/// J.XUAN WSZ01: 0xFE05 0x0001 (0 release, 1 single, 2 double, 3 hold).
static JXUAN_ACTIONS: [&str; 4] = ["release", "single", "double", "hold"];
/// Linxura remotes: a zone status of 6 (b - 1) + 1, + 3 or + 5 is button b clicked, double
/// clicked or held.
static LINXURA_ACTIONS: [&str; 36] = [
    "button_1_click",
    "button_1_double_click",
    "button_1_hold",
    "button_2_click",
    "button_2_double_click",
    "button_2_hold",
    "button_3_click",
    "button_3_double_click",
    "button_3_hold",
    "button_4_click",
    "button_4_double_click",
    "button_4_hold",
    "button_5_click",
    "button_5_double_click",
    "button_5_hold",
    "button_6_click",
    "button_6_double_click",
    "button_6_hold",
    "button_7_click",
    "button_7_double_click",
    "button_7_hold",
    "button_8_click",
    "button_8_double_click",
    "button_8_hold",
    "button_9_click",
    "button_9_double_click",
    "button_9_hold",
    "button_10_click",
    "button_10_double_click",
    "button_10_hold",
    "button_11_click",
    "button_11_double_click",
    "button_11_hold",
    "button_12_click",
    "button_12_double_click",
    "button_12_hold",
];
/// zunzunbee SSWZ8T: zone status bit 0 is a long press, and one of bits 1-8 the button.
static ZUNZUNBEE_ACTIONS: [&str; 16] = [
    "button_1_short_press",
    "button_1_long_press",
    "button_2_short_press",
    "button_2_long_press",
    "button_3_short_press",
    "button_3_long_press",
    "button_4_short_press",
    "button_4_long_press",
    "button_5_short_press",
    "button_5_long_press",
    "button_6_short_press",
    "button_6_long_press",
    "button_7_short_press",
    "button_7_long_press",
    "button_8_short_press",
    "button_8_long_press",
];
/// IMOU ZE1-EN: a zone status of exactly 2 is a press.
static IMOU_ACTIONS: [&str; 1] = ["press"];

pub const LEGRAND_GROUP_PRIMITIVE: &str = "legrand.scene_group";
pub const LEGRAND_AMBIANCE_PRIMITIVE: &str = "legrand.ambiance";
pub const LEGRAND_CENTER_PRIMITIVE: &str = "legrand.center";
pub const SHELLY_TOGGLE_PRIMITIVE: &str = "shelly.toggle";
pub const SHELLY_RECALL_PRIMITIVE: &str = "shelly.recall";
pub const HEIMAN_SCENES_PRIMITIVE: &str = "heiman.scenes";
pub const SIGLIS_PRIMITIVE: &str = "siglis.button";
pub const ADEO_PRIMITIVE: &str = "adeo.button";
pub const TERNCY_PRIMITIVE: &str = "terncy.raw_button";
const SCENES: u16 = 0x0005;
const LEGRAND: u16 = 0xfc01;
const LEGRAND_MANUFACTURER: u16 = 0x1021;
const HEIMAN_SCENES: u16 = 0xfc80;
const HEIMAN_MANUFACTURER: u16 = 0x120b;
const SIGLIS: u16 = 0xfc42;
const SIGLIS_MANUFACTURER: u16 = 0x129c;
const ADEO: u16 = 0xfe00;
const TERNCY: u16 = 0xfccc;
const TERNCY_MANUFACTURER: u16 = 0x1228;
/// Legrand scene remotes (legrand.ts `command_recall_by_groupid`): a Scenes recall of group
/// 0xFFED-0xFFEA is button 1-4.
static LEGRAND_GROUP_ACTIONS: [&str; 4] = ["button_1", "button_2", "button_3", "button_4"];
/// Legrand scene switches (lib/legrand.ts `scenes`): Scenes recalls named by their group, any
/// other group being `default`.
static LEGRAND_AMBIANCE_ACTIONS: [&str; 8] = [
    "enter",
    "leave",
    "sleep",
    "wakeup",
    "ambiance_I",
    "ambiance_II",
    "ambiance_III",
    "default",
];
const LEGRAND_AMBIANCE_GROUPS: [(u16, &str); 7] = [
    (65527, "enter"),
    (65526, "leave"),
    (65524, "sleep"),
    (65525, "wakeup"),
    (65518, "ambiance_I"),
    (65519, "ambiance_II"),
    (65520, "ambiance_III"),
];
/// The Legrand wake-up/sleep switch's centre key (lib/legrand.ts `master_switch_center`): the
/// whole frame 15 21 10 00 03 ff, Legrand's command 0x03 with 0xFF from sequence number 0.
static LEGRAND_CENTER_ACTIONS: [&str; 1] = ["center"];
/// Shelly BLU Button Tough (shelly.ts `one_button_events`, `one_button_scene_events`): Toggle
/// from endpoint 1-3 is a single, double or triple press, a Scenes recall the long one.
static SHELLY_TOGGLE_ACTIONS: [&str; 3] = ["single", "double", "triple"];
static SHELLY_RECALL_ACTIONS: [&str; 3] = ["single_long", "double_long", "triple_long"];
/// Heiman scene switch (heiman.ts `heiman_scenes`): 0xFC80 commands 0xF0-0xF4 (Heiman code).
static HEIMAN_SCENES_ACTIONS: [&str; 5] = ["cinema", "at_home", "sleep", "go_out", "repast"];
/// Siglis zigfred (siglis.ts `zifgredFromZigbeeButtonEvent`): 0xFC42 command 0x02 (Siglis code)
/// with the button (0-3) and the press (0 release, 1 single, 2 double, 3 hold).
static SIGLIS_ACTIONS: [&str; 16] = [
    "button_1_release",
    "button_1_single",
    "button_1_double",
    "button_1_hold",
    "button_2_release",
    "button_2_single",
    "button_2_double",
    "button_2_hold",
    "button_3_release",
    "button_3_single",
    "button_3_double",
    "button_3_hold",
    "button_4_release",
    "button_4_single",
    "button_4_double",
    "button_4_hold",
];
/// ADEO ZB-Remote-D0001 (adeo.ts `adeo_button_65024`): byte 6 of a raw 0xFE00 frame.
static ADEO_ACTIONS: [&str; 3] = ["single", "double", "hold"];
/// TERNCY buttons (terncy.ts `terncy_raw`): a raw 0xFCCC frame with byte 4 zero counts its
/// clicks in byte 6.
static TERNCY_ACTIONS: [&str; 3] = ["single", "double", "triple"];

/// The byte at `index` of the whole ZCL frame, as upstream's raw converters index it: after the
/// frame control, the manufacturer code (when present, little endian), the sequence number and
/// the command, then the payload. The frame control itself is not kept and reads as nothing.
fn raw(input: &crate::device_events::ClusterCommand, index: usize) -> Option<u8> {
    let header = if input.manufacturer.is_some() { 5 } else { 3 };
    if let Some(i) = index.checked_sub(header) {
        return input.payload.get(i).copied();
    }
    match (input.manufacturer, index) {
        (_, 0) => None,
        (Some(code), 1 | 2) => Some(code.to_le_bytes()[index - 1]),
        (Some(_), 3) | (None, 1) => Some(input.sequence),
        _ => Some(input.command),
    }
}
/// Whether a manufacturer-specific frame may reach these decoders: the vendor clusters with
/// their own vendor's code.
pub fn manufacturer_frame(cluster: u16, manufacturer: u16) -> bool {
    matches!(
        (cluster, manufacturer),
        (LEGRAND, LEGRAND_MANUFACTURER)
            | (HEIMAN_SCENES, HEIMAN_MANUFACTURER)
            | (SIGLIS, SIGLIS_MANUFACTURER)
            | (TERNCY, TERNCY_MANUFACTURER)
    )
}
/// Presses these devices repeat under one sequence number, which upstream drops.
pub fn deduplicated(primitive: &str) -> bool {
    matches!(primitive, SHELLY_TOGGLE_PRIMITIVE | SHELLY_RECALL_PRIMITIVE)
}
/// The press one command carries, for these command primitives: `None` for other primitives,
/// otherwise the action or the ZCL status refusing the frame.
pub fn command(
    primitive: &str,
    input: &crate::device_events::ClusterCommand,
) -> Option<Result<serde_json::Value, u8>> {
    let expected = match primitive {
        LEGRAND_CENTER_PRIMITIVE => Some(LEGRAND_MANUFACTURER),
        HEIMAN_SCENES_PRIMITIVE => Some(HEIMAN_MANUFACTURER),
        SIGLIS_PRIMITIVE => Some(SIGLIS_MANUFACTURER),
        TERNCY_PRIMITIVE => Some(TERNCY_MANUFACTURER),
        LEGRAND_GROUP_PRIMITIVE
        | LEGRAND_AMBIANCE_PRIMITIVE
        | SHELLY_TOGGLE_PRIMITIVE
        | SHELLY_RECALL_PRIMITIVE
        | ADEO_PRIMITIVE => None,
        _ => return None,
    };
    if input.manufacturer != expected {
        return Some(Err(0x83));
    }
    // The raw vendor frames are taken in either direction, as upstream does; the rest are
    // client commands.
    if !matches!(
        primitive,
        LEGRAND_CENTER_PRIMITIVE | SIGLIS_PRIMITIVE | ADEO_PRIMITIVE | TERNCY_PRIMITIVE
    ) && input.server_to_client
    {
        return Some(Err(0x81));
    }
    let bytes = &input.payload;
    let group = || -> Result<u16, u8> {
        let [low, high, ..] = bytes[..] else {
            return Err(0x80);
        };
        Ok(u16::from_le_bytes([low, high]))
    };
    let action = match primitive {
        LEGRAND_GROUP_PRIMITIVE if input.command == 0x05 => group().and_then(|g| {
            0xffed_u16
                .checked_sub(g)
                .filter(|i| *i < 4)
                .map(|i| LEGRAND_GROUP_ACTIONS[usize::from(i)])
                .ok_or(0x85)
        }),
        LEGRAND_AMBIANCE_PRIMITIVE if input.command == 0x05 => group().map(|g| {
            LEGRAND_AMBIANCE_GROUPS
                .iter()
                .find(|(id, _)| *id == g)
                .map_or("default", |(_, name)| *name)
        }),
        LEGRAND_CENTER_PRIMITIVE
            if input.command == 0x03 && input.sequence == 0 && bytes[..] == [0xff] =>
        {
            Ok(LEGRAND_CENTER_ACTIONS[0])
        }
        SHELLY_TOGGLE_PRIMITIVE if input.command == 0x02 => SHELLY_TOGGLE_ACTIONS
            .get(usize::from(input.endpoint).wrapping_sub(1))
            .copied()
            .ok_or(0x85),
        SHELLY_RECALL_PRIMITIVE if input.command == 0x05 => SHELLY_RECALL_ACTIONS
            .get(usize::from(input.endpoint).wrapping_sub(1))
            .copied()
            .ok_or(0x85),
        HEIMAN_SCENES_PRIMITIVE => input
            .command
            .checked_sub(0xf0)
            .and_then(|i| HEIMAN_SCENES_ACTIONS.get(usize::from(i)))
            .copied()
            .ok_or(0x81),
        SIGLIS_PRIMITIVE if input.command == 0x02 => match bytes[..] {
            [button @ 0..=3, kind @ 0..=3, _, _, ..] => {
                Ok(SIGLIS_ACTIONS[usize::from(button) * 4 + usize::from(kind)])
            }
            [_, _, _, _, ..] => Err(0x85),
            _ => Err(0x80),
        },
        ADEO_PRIMITIVE => match raw(input, 6) {
            Some(press @ 1..=3) => Ok(ADEO_ACTIONS[usize::from(press - 1)]),
            Some(_) => Err(0x85),
            None => Err(0x80),
        },
        TERNCY_PRIMITIVE => match (raw(input, 4), raw(input, 6)) {
            (Some(0), Some(clicks @ 1..=3)) => Ok(TERNCY_ACTIONS[usize::from(clicks - 1)]),
            (Some(_), Some(_)) => Err(0x85),
            _ => Err(0x80),
        },
        _ => Err(0x81),
    };
    Some(action.map(|a| serde_json::json!({"action":a})))
}

/// The event cluster and every action of one of these primitives.
pub fn family(primitive: &str) -> Option<(u16, &'static [&'static str])> {
    Some(match primitive {
        LEGRAND_GROUP_PRIMITIVE => (SCENES, &LEGRAND_GROUP_ACTIONS),
        LEGRAND_AMBIANCE_PRIMITIVE => (SCENES, &LEGRAND_AMBIANCE_ACTIONS),
        LEGRAND_CENTER_PRIMITIVE => (LEGRAND, &LEGRAND_CENTER_ACTIONS),
        SHELLY_TOGGLE_PRIMITIVE => (ON_OFF, &SHELLY_TOGGLE_ACTIONS),
        SHELLY_RECALL_PRIMITIVE => (SCENES, &SHELLY_RECALL_ACTIONS),
        HEIMAN_SCENES_PRIMITIVE => (HEIMAN_SCENES, &HEIMAN_SCENES_ACTIONS),
        SIGLIS_PRIMITIVE => (SIGLIS, &SIGLIS_ACTIONS),
        ADEO_PRIMITIVE => (ADEO, &ADEO_ACTIONS),
        TERNCY_PRIMITIVE => (TERNCY, &TERNCY_ACTIONS),
        STREDA_PRIMITIVE => (MULTISTATE_INPUT, &STREDA_ACTIONS[..8]),
        STREDA_SECOND_PRIMITIVE => (MULTISTATE_INPUT, &STREDA_ACTIONS[8..]),
        STREDA_DOORBELL_PRIMITIVE => (MULTISTATE_INPUT, &STREDA_DOORBELL_ACTIONS),
        JETHOME_PRIMITIVE => (MULTISTATE_INPUT, &JETHOME_ACTIONS),
        PTVO_PRIMITIVE => (MULTISTATE_INPUT, &PTVO_ACTIONS),
        LETV_PRIMITIVE => (MULTISTATE_INPUT, &LETV_ACTIONS),
        SNZB01M_PRIMITIVE => (0xfc12, &SNZB01M_ACTIONS),
        ZBMINIR2_PRIMITIVE => (0xfc11, &ZBMINIR2_ACTIONS),
        VISA_PRIMITIVE => (0xfc04, &VISA_ACTIONS),
        GEWISS_PRIMITIVE => (BINARY_INPUT, &GEWISS_ACTIONS),
        KINETIC_PRIMITIVE => (ON_OFF, &KINETIC_ACTIONS),
        TELINK_PRIMITIVE => (ON_OFF, &TELINK_ACTIONS),
        JXUAN_PRIMITIVE => (0xfe05, &JXUAN_ACTIONS),
        LINXURA_PRIMITIVE => (IAS_ZONE, &LINXURA_ACTIONS),
        ZUNZUNBEE_PRIMITIVE => (IAS_ZONE, &ZUNZUNBEE_ACTIONS),
        IMOU_PRIMITIVE => (IAS_ZONE, &IMOU_ACTIONS),
        SINOPE_PRIMITIVE => (0xff01, &SINOPE_ACTIONS),
        _ => return None,
    })
}

/// A whole non-negative number reported as a number, a boolean or a decimal string.
fn whole(value: &Value) -> Option<u64> {
    match value {
        Value::Bool(b) => Some(u64::from(*b)),
        Value::String(s) => s.parse().ok(),
        v => v.as_u64().or_else(|| {
            v.as_f64()
                .filter(|f| f.fract() == 0.0 && *f >= 0.0)
                .map(|f| f as u64)
        }),
    }
}
/// The action of the press `(index within the endpoint's actions)` of the `endpoint`-th group of
/// `per` actions, if the endpoint has one.
fn nth(
    actions: &'static [&'static str],
    group: u64,
    per: usize,
    index: usize,
) -> Option<&'static str> {
    let group = usize::try_from(group).ok()?.checked_sub(1)?;
    (index < per)
        .then(|| actions.get(group * per + index))
        .flatten()
        .copied()
}
/// The press one attribute report of an endpoint carries, if it is one; any other report of the
/// cluster is decoded as usual.
pub fn attribute_action(
    primitive: &str,
    endpoint: u8,
    attribute: u16,
    value: &Value,
) -> Option<&'static str> {
    let ep = u64::from(endpoint);
    match primitive {
        // The doorbell button sends only the "up" codes.
        STREDA_PRIMITIVE | STREDA_SECOND_PRIMITIVE | STREDA_DOORBELL_PRIMITIVE
            if attribute == PRESENT_VALUE =>
        {
            let index = ROCKER.iter().position(|(v, _)| Some(*v) == whole(value))?;
            match primitive {
                STREDA_DOORBELL_PRIMITIVE => STREDA_DOORBELL_ACTIONS.get(index).copied(),
                STREDA_PRIMITIVE => STREDA_ACTIONS.get(index).copied(),
                _ => STREDA_ACTIONS.get(8 + index).copied(),
            }
        }
        JETHOME_PRIMITIVE if attribute == PRESENT_VALUE => {
            let v = whole(value)?;
            if !matches!(v >> 8, 0 | 1 | 2 | 4) || v & 0xff > 4 {
                return None;
            }
            nth(&JETHOME_ACTIONS, ep, 5, (v & 0xff) as usize)
        }
        PTVO_PRIMITIVE if attribute == PRESENT_VALUE => {
            nth(&PTVO_ACTIONS, ep, 5, usize::try_from(whole(value)?).ok()?)
        }
        LETV_PRIMITIVE if attribute == PRESENT_VALUE => {
            nth(&LETV_ACTIONS, ep, 4, usize::try_from(whole(value)?).ok()?)
        }
        SNZB01M_PRIMITIVE if attribute == 0x0000 => {
            let press = usize::try_from(whole(value)?).ok()?.checked_sub(1)?;
            nth(&SNZB01M_ACTIONS, ep, 4, press)
        }
        ZBMINIR2_PRIMITIVE if attribute == 0x0028 => match whole(value)? {
            2 => Some(ZBMINIR2_ACTIONS[0]),
            3 => Some(ZBMINIR2_ACTIONS[1]),
            _ => None,
        },
        VISA_PRIMITIVE => VISA_ACTIONS
            .get(usize::from(attribute.checked_sub(0x0020)?))
            .copied(),
        GEWISS_PRIMITIVE if attribute == PRESENT_VALUE && whole(value)? == 1 => match endpoint {
            1 => Some(GEWISS_ACTIONS[0]),
            10 => Some(GEWISS_ACTIONS[1]),
            _ => None,
        },
        KINETIC_PRIMITIVE if attribute == 0x0000 => nth(&KINETIC_ACTIONS, ep, 1, 0),
        TELINK_PRIMITIVE if attribute == 0x0000 => {
            nth(&TELINK_ACTIONS, ep, 2, usize::from(whole(value)? != 1))
        }
        JXUAN_PRIMITIVE if attribute == 0x0001 => JXUAN_ACTIONS
            .get(usize::try_from(whole(value)?).ok()?)
            .copied(),
        LINXURA_PRIMITIVE if attribute == 0x0002 => {
            let v = whole(value)?.checked_sub(1)?;
            let (button, offset) = (v / 6 + 1, v % 6);
            if offset % 2 == 1 {
                return None;
            }
            nth(&LINXURA_ACTIONS, button, 3, (offset / 2) as usize)
        }
        ZUNZUNBEE_PRIMITIVE if attribute == 0x0002 => {
            let v = whole(value)?;
            let masked = v & 0x01fe;
            if !masked.is_power_of_two() {
                return None;
            }
            nth(
                &ZUNZUNBEE_ACTIONS,
                u64::from(masked.trailing_zeros()),
                2,
                usize::from(v & 1 == 1),
            )
        }
        IMOU_PRIMITIVE if attribute == 0x0002 => (whole(value)? == 2).then_some(IMOU_ACTIONS[0]),
        SINOPE_PRIMITIVE if attribute == 0x0054 => {
            let v = whole(value)?;
            SINOPE_REPORTS
                .iter()
                .find(|(raw, _)| *raw == v)
                .map(|(_, name)| *name)
        }
        _ => None,
    }
}

fn button(key: String, endpoint: u8, primitive: &'static str, actions: &[&'static str]) -> Button {
    Button {
        key,
        endpoint,
        primitive,
        actions: actions.to_vec(),
        bind: false,
    }
}
fn key(endpoint: u8) -> String {
    if endpoint == 1 {
        "buttons".into()
    } else {
        format!("ep{endpoint}.buttons")
    }
}

/// The press layout of these devices, by the upstream definitions' Zigbee model IDs: one
/// component per sending endpoint, whose actions are the upstream names of its presses.
pub fn layout(
    manufacturer: &str,
    model: &str,
    endpoints: &[crate::radio::Endpoint],
) -> Option<Layout> {
    let exists = |id: u8| endpoints.iter().any(|e| e.id == id);
    // The endpoint that sends (or lists) a cluster, else the first endpoint.
    let sender = |cluster: u16| {
        endpoints
            .iter()
            .find(|e| e.output_clusters.contains(&cluster))
            .or_else(|| {
                endpoints
                    .iter()
                    .find(|e| e.input_clusters.contains(&cluster))
            })
            .or_else(|| endpoints.first())
            .map(|e| e.id)
    };
    let mut layout = Layout::default();
    let mut per = |primitive: &'static str, cluster: u16, numbered: &[(u8, &[&'static str])]| {
        for (endpoint, actions) in numbered {
            if exists(*endpoint) {
                layout
                    .buttons
                    .push(button(key(*endpoint), *endpoint, primitive, actions));
                layout.replaced.push((*endpoint, cluster));
            }
        }
    };
    match model {
        // The rockers' endpoints (button_1 and button_2): 3 and 4 on the BN0 remotes, 4 and 5
        // on the SN3 sockets.
        "BN0-S-03/PW" => per(
            STREDA_PRIMITIVE,
            MULTISTATE_INPUT,
            &[(3, &STREDA_ACTIONS[..8])],
        ),
        "BN0-T-03/PW" => {
            per(
                STREDA_PRIMITIVE,
                MULTISTATE_INPUT,
                &[(3, &STREDA_ACTIONS[..8])],
            );
            per(
                STREDA_SECOND_PRIMITIVE,
                MULTISTATE_INPUT,
                &[(4, &STREDA_ACTIONS[8..])],
            );
        }
        "SN3-1TB5-03/PW" | "HNB-W-1TB5-03/PW" | "SN3-1TB5K-03/PW" | "HNB-W-1TB5K-03/PW" => {
            per(
                STREDA_PRIMITIVE,
                MULTISTATE_INPUT,
                &[(4, &STREDA_ACTIONS[..8])],
            );
            per(
                STREDA_SECOND_PRIMITIVE,
                MULTISTATE_INPUT,
                &[(5, &STREDA_ACTIONS[8..])],
            );
            if model.contains("1TB5K") {
                per(
                    STREDA_DOORBELL_PRIMITIVE,
                    MULTISTATE_INPUT,
                    &[(8, &STREDA_DOORBELL_ACTIONS)],
                );
            }
        }
        "WS7" if manufacturer == "JetHome" => per(
            JETHOME_PRIMITIVE,
            MULTISTATE_INPUT,
            &[
                (1, &JETHOME_ACTIONS[..5]),
                (2, &JETHOME_ACTIONS[5..10]),
                (3, &JETHOME_ACTIONS[10..]),
            ],
        ),
        "DIYRuZ_R8_8" => {
            let numbered: Vec<(u8, &[&'static str])> = (1..=8u8)
                .map(|e| (e, &PTVO_ACTIONS[usize::from(e - 1) * 5..usize::from(e) * 5]))
                .collect();
            per(PTVO_PRIMITIVE, MULTISTATE_INPUT, &numbered);
        }
        "qlwz.letv8key.10" => {
            let numbered: Vec<(u8, &[&'static str])> = (1..=8u8)
                .map(|e| (e, &LETV_ACTIONS[usize::from(e - 1) * 4..usize::from(e) * 4]))
                .collect();
            per(LETV_PRIMITIVE, MULTISTATE_INPUT, &numbered);
        }
        "SNZB-01M" => {
            let numbered: Vec<(u8, &[&'static str])> = (1..=4u8)
                .map(|e| {
                    (
                        e,
                        &SNZB01M_ACTIONS[usize::from(e - 1) * 4..usize::from(e) * 4],
                    )
                })
                .collect();
            per(SNZB01M_PRIMITIVE, 0xfc12, &numbered);
        }
        "ZBMINIR2" | "MINI-ZBD" => {
            // Beside the relay and the standard Toggle presses; the attribute reports only
            // reach this component.
            let e = endpoints.first()?.id;
            layout.buttons.push(button(
                "external_switch".into(),
                e,
                ZBMINIR2_PRIMITIVE,
                &ZBMINIR2_ACTIONS,
            ));
        }
        "E8332RWMZB" | "E8334RWMZB" => {
            let keys = if model == "E8332RWMZB" { 2 } else { 4 };
            let e = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&0xfc04))
                .or_else(|| endpoints.first())?
                .id;
            layout.buttons.push(button(
                "keys".into(),
                e,
                VISA_PRIMITIVE,
                &VISA_ACTIONS[..keys],
            ));
        }
        "GWA1241_PUSH_BUTTON_2_CH" => per(
            GEWISS_PRIMITIVE,
            BINARY_INPUT,
            &[(1, &GEWISS_ACTIONS[..1]), (10, &GEWISS_ACTIONS[1..])],
        ),
        "C-RFZB-HUB" if manufacturer == "Candeo" => {
            let numbered: Vec<(u8, &[&'static str])> = endpoints
                .iter()
                .filter(|e| (1..=8).contains(&e.id) && e.input_clusters.contains(&ON_OFF))
                .map(|e| {
                    (
                        e.id,
                        &KINETIC_ACTIONS[usize::from(e.id - 1)..usize::from(e.id)],
                    )
                })
                .collect();
            per(KINETIC_PRIMITIVE, ON_OFF, &numbered);
        }
        "TLSR82xx" if manufacturer == "TELINK" => per(
            TELINK_PRIMITIVE,
            ON_OFF,
            &[(1, &TELINK_ACTIONS[..2]), (2, &TELINK_ACTIONS[2..])],
        ),
        "JD-SWITCH\u{0}02" | "JD-SWITCH" => {
            let e = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&0xfe05))
                .or_else(|| endpoints.first())?
                .id;
            layout
                .buttons
                .push(button("button".into(), e, JXUAN_PRIMITIVE, &JXUAN_ACTIONS));
        }
        "Smart Controller" | "Aura Smart Button" if manufacturer == "Linxura" => {
            let buttons = if model == "Smart Controller" { 4 } else { 12 };
            let e = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&IAS_ZONE))
                .or_else(|| endpoints.first())?
                .id;
            layout.buttons.push(button(
                "buttons".into(),
                e,
                LINXURA_PRIMITIVE,
                &LINXURA_ACTIONS[..buttons * 3],
            ));
        }
        "SSWZ8T" if manufacturer == "zunzunbee" => {
            let e = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&IAS_ZONE))
                .or_else(|| endpoints.first())?
                .id;
            layout.buttons.push(button(
                "buttons".into(),
                e,
                ZUNZUNBEE_PRIMITIVE,
                &ZUNZUNBEE_ACTIONS,
            ));
        }
        // Legrand scene remotes and switches: Scenes recalls from the endpoint that sends them;
        // the wake-up/sleep switch's centre key arrives on Legrand's cluster.
        " Pocket remote" | " Wireless Scenes Command" | " Wired Scenes Command" => {
            let e = sender(SCENES)?;
            layout.buttons.push(button(
                "scenes".into(),
                e,
                LEGRAND_GROUP_PRIMITIVE,
                &LEGRAND_GROUP_ACTIONS,
            ));
            layout.replaced.push((e, SCENES));
        }
        " Wireless Color Dimmer" | "Remote switch Wake up / Sleep" => {
            let e = sender(SCENES)?;
            layout.buttons.push(button(
                "scenes".into(),
                e,
                LEGRAND_AMBIANCE_PRIMITIVE,
                &LEGRAND_AMBIANCE_ACTIONS,
            ));
            layout.replaced.push((e, SCENES));
            if model.starts_with("Remote switch") {
                layout.buttons.push(button(
                    "center".into(),
                    e,
                    LEGRAND_CENTER_PRIMITIVE,
                    &LEGRAND_CENTER_ACTIONS,
                ));
            }
        }
        "BLU Button Tough 1 ZB" if manufacturer == "Shelly" => {
            for e in (1..=3u8).filter(|e| exists(*e)) {
                let index = usize::from(e - 1);
                let long = if e == 1 {
                    "long".to_owned()
                } else {
                    format!("ep{e}.long")
                };
                layout.buttons.push(button(
                    key(e),
                    e,
                    SHELLY_TOGGLE_PRIMITIVE,
                    &SHELLY_TOGGLE_ACTIONS[index..=index],
                ));
                layout.buttons.push(button(
                    long,
                    e,
                    SHELLY_RECALL_PRIMITIVE,
                    &SHELLY_RECALL_ACTIONS[index..=index],
                ));
                layout.replaced.extend([(e, ON_OFF), (e, SCENES)]);
            }
        }
        "SceneSwitch-EM-3.0" | "SceneSwitch-EF-3.0" if manufacturer == "HEIMAN" => {
            let e = sender(HEIMAN_SCENES)?;
            layout.buttons.push(Button {
                bind: true,
                ..button(
                    "scenes".into(),
                    e,
                    HEIMAN_SCENES_PRIMITIVE,
                    &HEIMAN_SCENES_ACTIONS,
                )
            });
        }
        "zigfred plus" | "zigfred uno" => {
            // The button events come from endpoint 5 when no endpoint lists the cluster.
            let listed = endpoints.iter().find(|e| {
                e.input_clusters.contains(&SIGLIS) || e.output_clusters.contains(&SIGLIS)
            });
            let e = listed
                .map(|e| e.id)
                .or_else(|| exists(5).then_some(5))
                .or_else(|| endpoints.first().map(|e| e.id))?;
            layout.buttons.push(button(
                "buttons".into(),
                e,
                SIGLIS_PRIMITIVE,
                &SIGLIS_ACTIONS,
            ));
        }
        "ZB-Remote-D0001" => {
            let e = endpoints.first()?.id;
            layout
                .buttons
                .push(button("button".into(), e, ADEO_PRIMITIVE, &ADEO_ACTIONS));
        }
        "TERNCY-LS01" => {
            let e = sender(TERNCY)?;
            layout.buttons.push(button(
                "button".into(),
                e,
                TERNCY_PRIMITIVE,
                &TERNCY_ACTIONS,
            ));
        }
        // Sinopé switch: its manufacturer cluster's action reports, bound as upstream binds it.
        "SW2500ZB" => {
            let e = sender(0xff01)?;
            layout.buttons.push(Button {
                bind: true,
                ..button("rocker".into(), e, SINOPE_PRIMITIVE, &SINOPE_ACTIONS)
            });
        }
        "ZE1-EN" => {
            let e = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&IAS_ZONE))
                .or_else(|| endpoints.first())?
                .id;
            layout
                .buttons
                .push(button("button".into(), e, IMOU_PRIMITIVE, &IMOU_ACTIONS));
        }
        _ => return None,
    }
    Some(layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn frame(
        endpoint: u8,
        cluster: u16,
        command: u8,
        manufacturer: Option<u16>,
        payload: &[u8],
    ) -> crate::device_events::ClusterCommand {
        crate::device_events::ClusterCommand {
            ieee: "0x00124b0000000001".into(),
            endpoint,
            cluster,
            command,
            sequence: 7,
            server_to_client: false,
            manufacturer,
            payload: payload.to_vec(),
        }
    }
    fn endpoint(id: u8, input: &[u16], output: &[u16]) -> crate::radio::Endpoint {
        crate::radio::Endpoint {
            id,
            profile_id: Some(0x0104),
            device_id: None,
            device_version: None,
            input_clusters: input.to_vec(),
            output_clusters: output.to_vec(),
        }
    }

    #[test]
    fn attribute_values_name_their_presses() {
        let cases: [(&str, u8, u16, Value, Option<&str>); 30] = [
            (
                STREDA_PRIMITIVE,
                4,
                PRESENT_VALUE,
                json!(1),
                Some("single_up_button_1"),
            ),
            (
                STREDA_SECOND_PRIMITIVE,
                5,
                PRESENT_VALUE,
                json!(14.0),
                Some("hold_down_button_2"),
            ),
            (
                STREDA_DOORBELL_PRIMITIVE,
                8,
                PRESENT_VALUE,
                json!(2),
                Some("double_doorbell_button"),
            ),
            (STREDA_PRIMITIVE, 4, PRESENT_VALUE, json!(5), None),
            (STREDA_PRIMITIVE, 4, 0x0051, json!(1), None),
            // JetHome: the high byte 0, 1, 2 or 4 above the press.
            (
                JETHOME_PRIMITIVE,
                2,
                PRESENT_VALUE,
                json!(0x0103),
                Some("triple_in2"),
            ),
            (
                JETHOME_PRIMITIVE,
                3,
                PRESENT_VALUE,
                json!(0x0400),
                Some("release_in3"),
            ),
            (JETHOME_PRIMITIVE, 1, PRESENT_VALUE, json!(0x0301), None),
            (JETHOME_PRIMITIVE, 1, PRESENT_VALUE, json!(5), None),
            (
                PTVO_PRIMITIVE,
                8,
                PRESENT_VALUE,
                json!(3),
                Some("tripple_l8"),
            ),
            (
                LETV_PRIMITIVE,
                6,
                PRESENT_VALUE,
                json!(0),
                Some("hold_voice"),
            ),
            (
                SNZB01M_PRIMITIVE,
                3,
                0x0000,
                json!(3),
                Some("long_button_3"),
            ),
            (SNZB01M_PRIMITIVE, 3, 0x0000, json!(0), None),
            (ZBMINIR2_PRIMITIVE, 1, 0x0028, json!(3), Some("long_press")),
            (ZBMINIR2_PRIMITIVE, 1, 0x0028, json!(1), None),
            (VISA_PRIMITIVE, 21, 0x0022, json!(0), Some("scene_3")),
            (
                GEWISS_PRIMITIVE,
                10,
                PRESENT_VALUE,
                json!(true),
                Some("press_bottom"),
            ),
            (GEWISS_PRIMITIVE, 1, PRESENT_VALUE, json!(false), None),
            (
                KINETIC_PRIMITIVE,
                6,
                0x0000,
                json!(false),
                Some("button_6_single_pressed"),
            ),
            (TELINK_PRIMITIVE, 2, 0x0000, json!(true), Some("on_2")),
            (TELINK_PRIMITIVE, 1, 0x0000, json!(false), Some("off_1")),
            (JXUAN_PRIMITIVE, 1, 0x0001, json!(3), Some("hold")),
            // Linxura: 6 (b - 1) + 1, + 3 or + 5.
            (
                LINXURA_PRIMITIVE,
                1,
                0x0002,
                json!(1),
                Some("button_1_click"),
            ),
            (
                LINXURA_PRIMITIVE,
                1,
                0x0002,
                json!(17),
                Some("button_3_hold"),
            ),
            (LINXURA_PRIMITIVE, 1, 0x0002, json!(2), None),
            // zunzunbee: one button bit, bit 0 a long press.
            (
                ZUNZUNBEE_PRIMITIVE,
                1,
                0x0002,
                json!(0x0009),
                Some("button_3_long_press"),
            ),
            (ZUNZUNBEE_PRIMITIVE, 1, 0x0002, json!(0x0006), None),
            (IMOU_PRIMITIVE, 1, 0x0002, json!(2), Some("press")),
            (SINOPE_PRIMITIVE, 1, 0x0054, json!(19), Some("down_hold")),
            (SINOPE_PRIMITIVE, 1, 0x0054, json!(5), None),
        ];
        for (primitive, endpoint, attribute, value, expected) in cases {
            assert_eq!(
                attribute_action(primitive, endpoint, attribute, &value),
                expected,
                "{primitive} {endpoint} {attribute:#06x} {value}"
            );
            let (_, actions) = family(primitive).unwrap();
            assert!(
                expected.is_none_or(|a| actions.contains(&a)),
                "{primitive} {expected:?}"
            );
        }
    }

    #[test]
    fn vendor_commands_name_their_presses_and_refuse_other_frames() {
        let press = |primitive: &str, f: crate::device_events::ClusterCommand| {
            command(primitive, &f).unwrap()
        };
        let named = |action: &str| Ok(json!({ "action": action }));
        // Legrand: a recall of group 0xFFEB is button 3; another group is no button.
        let recall = |group: u16| {
            let [low, high] = group.to_le_bytes();
            frame(1, SCENES, 5, None, &[low, high, 1])
        };
        assert_eq!(
            press(LEGRAND_GROUP_PRIMITIVE, recall(0xffeb)),
            named("button_3")
        );
        assert_eq!(press(LEGRAND_GROUP_PRIMITIVE, recall(0x0001)), Err(0x85));
        assert_eq!(
            press(LEGRAND_AMBIANCE_PRIMITIVE, recall(65524)),
            named("sleep")
        );
        assert_eq!(
            press(LEGRAND_AMBIANCE_PRIMITIVE, recall(2)),
            named("default")
        );
        assert_eq!(
            press(LEGRAND_AMBIANCE_PRIMITIVE, frame(1, SCENES, 5, None, &[2])),
            Err(0x80)
        );
        // The centre key: Legrand's command 3 with 0xFF from sequence number 0 only.
        let mut center = frame(1, LEGRAND, 3, Some(LEGRAND_MANUFACTURER), &[0xff]);
        assert_eq!(press(LEGRAND_CENTER_PRIMITIVE, center.clone()), Err(0x81));
        center.sequence = 0;
        assert_eq!(
            press(LEGRAND_CENTER_PRIMITIVE, center.clone()),
            named("center")
        );
        center.manufacturer = None;
        assert_eq!(press(LEGRAND_CENTER_PRIMITIVE, center), Err(0x83));
        assert_eq!(
            press(SHELLY_TOGGLE_PRIMITIVE, frame(2, ON_OFF, 2, None, &[])),
            named("double")
        );
        assert_eq!(
            press(
                SHELLY_RECALL_PRIMITIVE,
                frame(3, SCENES, 5, None, &[0, 0, 0])
            ),
            named("triple_long")
        );
        assert!(deduplicated(SHELLY_TOGGLE_PRIMITIVE) && !deduplicated(HEIMAN_SCENES_PRIMITIVE));
        let heiman = |command: u8, code: u16| frame(1, HEIMAN_SCENES, command, Some(code), &[]);
        assert_eq!(
            press(HEIMAN_SCENES_PRIMITIVE, heiman(0xf3, HEIMAN_MANUFACTURER)),
            named("go_out")
        );
        assert_eq!(
            press(HEIMAN_SCENES_PRIMITIVE, heiman(0xf5, HEIMAN_MANUFACTURER)),
            Err(0x81)
        );
        assert_eq!(
            press(HEIMAN_SCENES_PRIMITIVE, heiman(0xf0, 0x1234)),
            Err(0x83)
        );
        let siglis = |payload: &[u8]| frame(5, SIGLIS, 2, Some(SIGLIS_MANUFACTURER), payload);
        assert_eq!(
            press(SIGLIS_PRIMITIVE, siglis(&[2, 3, 0, 0])),
            named("button_3_hold")
        );
        assert_eq!(press(SIGLIS_PRIMITIVE, siglis(&[4, 1, 0, 0])), Err(0x85));
        assert_eq!(press(SIGLIS_PRIMITIVE, siglis(&[1])), Err(0x80));
        // Raw frames counted from the ZCL header: byte 6 of a frame without a manufacturer code
        // is the fourth payload byte; with one, byte 4 is the command and byte 6 the second.
        assert_eq!(
            press(ADEO_PRIMITIVE, frame(1, ADEO, 0, None, &[0, 0, 0, 2])),
            named("double")
        );
        assert_eq!(
            press(ADEO_PRIMITIVE, frame(1, ADEO, 0, None, &[0, 0])),
            Err(0x80)
        );
        let terncy = |command: u8, payload: &[u8]| {
            frame(1, TERNCY, command, Some(TERNCY_MANUFACTURER), payload)
        };
        assert_eq!(press(TERNCY_PRIMITIVE, terncy(0, &[8, 1])), named("single"));
        assert_eq!(press(TERNCY_PRIMITIVE, terncy(0, &[2, 3])), named("triple"));
        // A motion frame (command 4) is no press.
        assert_eq!(press(TERNCY_PRIMITIVE, terncy(4, &[167, 0, 7])), Err(0x85));
        assert_eq!(press(TERNCY_PRIMITIVE, terncy(0, &[8])), Err(0x80));
        assert!(command("zcl.on_off", &frame(1, ON_OFF, 1, None, &[])).is_none());
        assert!(manufacturer_frame(HEIMAN_SCENES, HEIMAN_MANUFACTURER));
        assert!(!manufacturer_frame(HEIMAN_SCENES, LEGRAND_MANUFACTURER));
    }

    #[test]
    fn layouts_follow_the_sending_endpoints() {
        let rockers = layout(
            "STREDA",
            "SN3-1TB5K-03/PW",
            &[
                endpoint(1, &[6], &[]),
                endpoint(4, &[0x0012], &[]),
                endpoint(5, &[0x0012], &[]),
                endpoint(8, &[0x0012], &[]),
            ],
        )
        .unwrap();
        assert_eq!(
            rockers
                .buttons
                .iter()
                .map(|b| (b.key.as_str(), b.endpoint, b.primitive))
                .collect::<Vec<_>>(),
            [
                ("ep4.buttons", 4, STREDA_PRIMITIVE),
                ("ep5.buttons", 5, STREDA_SECOND_PRIMITIVE),
                ("ep8.buttons", 8, STREDA_DOORBELL_PRIMITIVE)
            ]
        );
        assert_eq!(
            rockers.replaced,
            [
                (4, MULTISTATE_INPUT),
                (5, MULTISTATE_INPUT),
                (8, MULTISTATE_INPUT)
            ]
        );
        // The plain socket has no doorbell button.
        let socket = layout(
            "STREDA",
            "SN3-1TB5-03/PW",
            &[endpoint(4, &[0x0012], &[]), endpoint(5, &[0x0012], &[])],
        )
        .unwrap();
        assert_eq!(socket.buttons.len(), 2);
        let scenes = [endpoint(1, &[0], &[HEIMAN_SCENES])];
        let heiman = layout("HEIMAN", "SceneSwitch-EM-3.0", &scenes).unwrap();
        assert!(heiman.buttons[0].bind && heiman.buttons[0].actions.len() == 5);
        assert!(layout("Other", "SceneSwitch-EM-3.0", &scenes).is_none());
        let shelly = layout(
            "Shelly",
            "BLU Button Tough 1 ZB",
            &[endpoint(1, &[], &[6, 5]), endpoint(2, &[], &[6, 5])],
        )
        .unwrap();
        assert_eq!(
            shelly
                .buttons
                .iter()
                .map(|b| (b.key.as_str(), b.actions.clone()))
                .collect::<Vec<_>>(),
            [
                ("buttons", vec!["single"]),
                ("long", vec!["single_long"]),
                ("ep2.buttons", vec!["double"]),
                ("ep2.long", vec!["double_long"])
            ]
        );
        let zone = [endpoint(1, &[IAS_ZONE], &[])];
        let linxura = layout("Linxura", "Smart Controller", &zone).unwrap();
        assert_eq!(linxura.buttons[0].actions.len(), 12);
        assert!(layout("Linxura", "Unknown", &zone).is_none());
    }
}
