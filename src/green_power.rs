//! Green Power devices as the application sees them: identity, descriptor and the actions
//! their GPD commands mean. Frame handling and security live in the backends' sink
//! (`backends::green_power`).
//!
//! Wire facts follow the CSA Green Power Basic specification 1.1.2 (14-0563-19). The SrcID
//! identity form, the `GreenPower_<DeviceID>` model, the generic command names and the
//! per-model command tables follow zigbee-herdsman 4320ae9 and zigbee-herdsman-converters
//! fff5ded (both MIT; tables transcribed as data, no code copied), so MQTT consumers see the
//! names they already use.
use crate::radio::Descriptor;
use serde_json::{Value, json};

/// The Green Power endpoint (A.3.6.1.1) and profile, and the Green Power cluster.
pub const ENDPOINT: u8 = 242;
pub const PROFILE: u16 = 0xa1e0;
pub const CLUSTER: u16 = 0x0021;
/// Event primitive of the generic GPD command table.
pub const PRIMITIVE: &str = "zcl.green_power_commands";
/// Manufacturer named for a GPD no reference definition identifies.
pub const MANUFACTURER: &str = "Green Power";

/// A SrcID-addressed GPD is registered under its 32-bit SrcID with zero upper bytes, as
/// Zigbee2MQTT and zigpy do. 0x00000000 is unspecified and 0xfffffff9 and above are
/// reserved or "all" (A.1.4.1.4).
pub fn valid_source(source: u32) -> bool {
    source != 0 && source < 0xffff_fff9
}
pub fn ieee(source: u32) -> String {
    format!("0x{source:016x}")
}
/// The SrcID of a Green Power identity, or `None` for any other address.
pub fn source(ieee: &str) -> Option<u32> {
    let value = u64::from_str_radix(ieee.strip_prefix("0x")?, 16).ok()?;
    let source = u32::try_from(value).ok()?;
    (ieee.len() == 18 && valid_source(source)).then_some(source)
}

/// A descriptor is a Green Power device's when it has only the Green Power endpoint and a
/// SrcID identity.
pub fn is_descriptor(d: &crate::radio::Description) -> bool {
    d.endpoint == ENDPOINT
        && d.profile_id == Some(PROFILE)
        && d.additional_endpoints.is_empty()
        && source(&d.ieee).is_some()
}

/// GPD DeviceIDs (Green Power Device IDs, A.4.3) in plain words, for names.
fn kind(device_id: u8) -> &'static str {
    match device_id {
        0x00 => "Green Power one-state switch",
        0x01 => "Green Power two-state switch",
        0x02 => "Green Power on/off switch",
        0x03 => "Green Power dimmer switch",
        0x04 => "Green Power sensor",
        0x05..=0x07 => "Green Power switch",
        0x08 => "Green Power color dimmer switch",
        0x10 => "Green Power light sensor",
        0x11 => "Green Power occupancy sensor",
        0x20 => "Green Power door lock controller",
        0x30 => "Green Power temperature sensor",
        0x31 => "Green Power pressure sensor",
        0x32 => "Green Power flow sensor",
        0x33 => "Green Power indoor environment sensor",
        _ => "Green Power device",
    }
}

/// The description of a commissioned GPD. It has no Zigbee endpoints of its own; its
/// commands arrive on the Green Power endpoint, as Zigbee2MQTT models them.
pub fn descriptor(source: u32, device_id: u8) -> Descriptor {
    let manufacturer = model(source, device_id).map_or(MANUFACTURER, |m| m.vendor);
    crate::radio::Description {
        ieee: ieee(source),
        manufacturer: manufacturer.into(),
        model: format!("GreenPower_{device_id}"),
        endpoint: ENDPOINT,
        clusters: vec![],
        profile_id: Some(PROFILE),
        device_id: Some(device_id.into()),
        device_version: None,
        output_clusters: vec![CLUSTER],
        firmware: None,
        identity_bytes: Default::default(),
        interview_attributes: vec![],
        additional_endpoints: vec![],
        node: None,
    }
    .into()
}

/// The automatic name of a Green Power device: the identified product, otherwise its kind.
pub fn name(d: &Descriptor) -> Option<String> {
    if !is_descriptor(d) {
        return None;
    }
    let device_id = d.device_id.and_then(|v| u8::try_from(v).ok())?;
    let source = source(&d.ieee)?;
    Some(match model(source, device_id) {
        Some(m) => format!("{} {}", m.vendor, m.description),
        None => kind(device_id).into(),
    })
}

/// What a GPD command's first payload byte must be for a table entry to apply.
#[derive(Clone, Copy)]
enum Payload {
    Any,
    Empty,
    First(u8),
}
/// One command table: the event primitive and the action each GPD command means.
pub struct Table {
    pub primitive: &'static str,
    entries: &'static [(u8, Payload, &'static str)],
    /// The distinct action names, in table order.
    pub actions: &'static [&'static str],
}
impl Table {
    fn action(&self, command: u8, payload: &[u8]) -> Option<&'static str> {
        self.entries.iter().find_map(|(id, p, action)| {
            let applies = *id == command
                && match p {
                    Payload::Any => true,
                    Payload::Empty => payload.is_empty(),
                    Payload::First(b) => payload.first() == Some(b),
                };
            applies.then_some(*action)
        })
    }
}
macro_rules! table {
    ($name:ident, $primitive:literal, [$(($id:literal, $action:literal)),* $(,)?]) => {
        pub const $name: Table = Table {
            primitive: $primitive,
            entries: &[$(($id, Payload::Any, $action)),*],
            actions: &[$($action),*],
        };
    };
}
// Generic GPD data commands (GP Basic 1.1.2 Table 54 and 55; Zigbee2MQTT names, including
// its "step_huw_down" spelling, which automations already match).
table!(
    GENERIC,
    "zcl.green_power_commands",
    [
        (0x00, "identify"),
        (0x10, "recall_scene0"),
        (0x11, "recall_scene1"),
        (0x12, "recall_scene2"),
        (0x13, "recall_scene3"),
        (0x14, "recall_scene4"),
        (0x15, "recall_scene5"),
        (0x16, "recall_scene6"),
        (0x17, "recall_scene7"),
        (0x18, "store_scene0"),
        (0x19, "store_scene1"),
        (0x1a, "store_scene2"),
        (0x1b, "store_scene3"),
        (0x1c, "store_scene4"),
        (0x1d, "store_scene5"),
        (0x1e, "store_scene6"),
        (0x1f, "store_scene7"),
        (0x20, "off"),
        (0x21, "on"),
        (0x22, "toggle"),
        (0x23, "release"),
        (0x30, "move_up"),
        (0x31, "move_down"),
        (0x32, "step_up"),
        (0x33, "step_down"),
        (0x34, "level_control_stop"),
        (0x35, "move_up_with_on_off"),
        (0x36, "move_down_with_on_off"),
        (0x37, "step_up_with_on_off"),
        (0x38, "step_down_with_on_off"),
        (0x40, "move_hue_stop"),
        (0x41, "move_hue_up"),
        (0x42, "move_hue_down"),
        (0x43, "step_hue_up"),
        (0x44, "step_huw_down"),
        (0x45, "move_saturation_stop"),
        (0x46, "move_saturation_up"),
        (0x47, "move_saturation_down"),
        (0x48, "step_saturation_up"),
        (0x49, "step_saturation_down"),
        (0x4a, "move_color"),
        (0x4b, "step_color"),
        (0x50, "lock_door"),
        (0x51, "unlock_door"),
        (0x60, "press11"),
        (0x61, "release11"),
        (0x62, "press12"),
        (0x63, "release12"),
        (0x64, "press22"),
        (0x65, "release22"),
        (0x66, "short_press11"),
        (0x67, "short_press12"),
        (0x68, "short_press22"),
        (0x69, "press_8bit_vector"),
        (0x6a, "release_8bit_vector"),
        (0xa0, "attribute_reporting"),
        (0xa1, "manufacture_specific_attr_reporting"),
        (0xa2, "multi_cluster_reporting"),
        (0xa3, "manufacturer_specific_mcluster_reporting"),
        (0xa4, "request_attributes"),
        (0xa5, "read_attributes_response"),
        (0xa6, "zcl_tunneling"),
        (0xa8, "compact_attribute_reporting"),
        (0xaf, "any_sensor_command_a0_a3"),
    ]
);
// EnOcean PTM 215Z: buttons A0, A1, B0 and B1 are 1 to 4.
table!(
    ENOCEAN_PTM215Z,
    "green_power.enocean_ptm215z",
    [
        (16, "press_1"),
        (20, "release_1"),
        (17, "press_2"),
        (21, "release_2"),
        (19, "press_3"),
        (23, "release_3"),
        (18, "press_4"),
        (22, "release_4"),
        (100, "press_1_and_3"),
        (101, "release_1_and_3"),
        (98, "press_2_and_4"),
        (99, "release_2_and_4"),
        (34, "press_energy_bar"),
    ]
);
table!(
    ENOCEAN_PTM215ZE,
    "green_power.enocean_ptm215ze",
    [
        (34, "press_1"),
        (35, "release_1"),
        (24, "press_2"),
        (25, "release_2"),
        (20, "press_3"),
        (21, "release_3"),
        (18, "press_4"),
        (19, "release_4"),
        (100, "press_1_and_2"),
        (101, "release_1_and_2"),
        (98, "press_1_and_3"),
        (99, "release_1_and_3"),
        (30, "press_1_and_4"),
        (31, "release_1_and_4"),
        (28, "press_2_and_3"),
        (29, "release_2_and_3"),
        (26, "press_2_and_4"),
        (27, "release_2_and_4"),
        (22, "press_3_and_4"),
        (23, "release_3_and_4"),
        (16, "press_energy_bar"),
        (17, "release_energy_bar"),
        (0, "press_or_release_all"),
        (80, "lock"),
        (81, "unlock"),
        (82, "half_open"),
        (83, "tilt"),
    ]
);
/// EnOcean PTM 216Z: 8-bit vector presses (0x69) name the buttons in their first payload
/// byte; a release (0x6A) carries 0; a short press of 2 of 2 (0x68) carries nothing.
pub const ENOCEAN_PTM216Z: Table = Table {
    primitive: "green_power.enocean_ptm216z",
    entries: &[
        (105, Payload::First(1), "press_1"),
        (105, Payload::First(2), "press_2"),
        (105, Payload::First(3), "press_1_and_2"),
        (105, Payload::First(4), "press_3"),
        (105, Payload::First(5), "press_1_and_3"),
        (105, Payload::First(6), "press_2_and_3"),
        (105, Payload::First(7), "press_1_and_2_and_3"),
        (105, Payload::First(8), "press_4"),
        (105, Payload::First(9), "press_1_and_4"),
        (105, Payload::First(10), "press_2_and_4"),
        (105, Payload::First(11), "press_1_and_2_and_4"),
        (105, Payload::First(12), "press_3_and_4"),
        (105, Payload::First(13), "press_1_and_3_and_4"),
        (105, Payload::First(14), "press_2_and_3_and_4"),
        (105, Payload::First(15), "press_all"),
        (105, Payload::First(16), "press_energy_bar"),
        (106, Payload::First(0), "release"),
        (104, Payload::Empty, "short_press_2_of_2"),
    ],
    actions: &[
        "press_1",
        "press_2",
        "press_1_and_2",
        "press_3",
        "press_1_and_3",
        "press_2_and_3",
        "press_1_and_2_and_3",
        "press_4",
        "press_1_and_4",
        "press_2_and_4",
        "press_1_and_2_and_4",
        "press_3_and_4",
        "press_1_and_3_and_4",
        "press_2_and_3_and_4",
        "press_all",
        "press_energy_bar",
        "release",
        "short_press_2_of_2",
    ],
};
// Philips Hue tap; the combined presses come from PTM 215Z modules in the same SrcID range.
table!(
    HUE_TAP,
    "green_power.hue_tap",
    [
        (34, "press_1"),
        (16, "press_2"),
        (17, "press_3"),
        (18, "press_4"),
        (98, "press_3_and_4"),
        (99, "release_3_and_4"),
        (100, "press_1_and_2"),
        (101, "release_1_and_2"),
    ]
);
table!(
    LEGRAND,
    "green_power.legrand",
    [
        (16, "home_arrival"),
        (17, "home_departure"),
        (18, "daytime_day"),
        (19, "daytime_night"),
        (20, "press_1"),
        (21, "press_2"),
        (22, "press_3"),
        (23, "press_4"),
        (34, "press_once"),
        (32, "press_twice"),
        (51, "down_hold"),
        (52, "stop"),
        (53, "up"),
        (54, "down"),
        (55, "up_hold"),
    ]
);
table!(
    SUNRICHER_2801K2,
    "green_power.sunricher_2801k2",
    [
        (33, "press_on"),
        (32, "press_off"),
        (52, "release"),
        (53, "hold_on"),
        (54, "hold_off"),
    ]
);
table!(
    SUNRICHER_2801K4,
    "green_power.sunricher_2801k4",
    [
        (33, "press_on"),
        (32, "press_off"),
        (55, "press_high"),
        (56, "press_low"),
        (53, "hold_high"),
        (54, "hold_low"),
        (52, "release"),
    ]
);
table!(
    SUNRICHER_2801K5C,
    "green_power.sunricher_2801k5c",
    [
        (33, "press_on"),
        (32, "press_off"),
        (55, "press_high"),
        (56, "press_low"),
        (53, "hold_high"),
        (54, "hold_low"),
        (52, "high_low_release"),
        (99, "cw_ww_release"),
        (98, "cw_dec_ww_inc"),
        (100, "ww_inc_cw_dec"),
        (65, "r_g_b"),
        (66, "b_g_r"),
        (64, "rgb_release"),
    ]
);
table!(
    LED_TRADING_9133,
    "green_power.led_trading_9133",
    [
        (19, "press_1"),
        (20, "press_2"),
        (21, "press_3"),
        (22, "press_4"),
        (27, "hold_1"),
        (28, "hold_2"),
        (29, "hold_3"),
        (30, "hold_4"),
    ]
);
const TABLES: [&Table; 10] = [
    &GENERIC,
    &ENOCEAN_PTM215Z,
    &ENOCEAN_PTM215ZE,
    &ENOCEAN_PTM216Z,
    &HUE_TAP,
    &LEGRAND,
    &SUNRICHER_2801K2,
    &SUNRICHER_2801K4,
    &SUNRICHER_2801K5C,
    &LED_TRADING_9133,
];
pub fn table(primitive: &str) -> Option<&'static Table> {
    TABLES.into_iter().find(|t| t.primitive == primitive)
}

/// A product the reference definitions identify by GPD DeviceID and the SrcID range its
/// vendor assigns. The vendor is inferred from that range, as the references do; a GPD
/// reports no manufacturer of its own unless its commissioning carries one.
pub struct Model {
    pub vendor: &'static str,
    pub model: &'static str,
    pub description: &'static str,
    device_id: u8,
    /// (value, mask) of matching SrcIDs.
    sources: &'static [(u32, u32)],
    pub table: Option<&'static Table>,
}
const fn prefix(value: u32, digits: u32) -> (u32, u32) {
    (value, !(u32::MAX >> (digits * 4)))
}
const MODELS: [Model; 13] = [
    Model {
        vendor: "EnOcean",
        model: "PTM 215Z",
        description: "Pushbutton transmitter module",
        device_id: 2,
        sources: &[prefix(0x0170_0000, 3), prefix(0x01a4_0000, 4)],
        table: Some(&ENOCEAN_PTM215Z),
    },
    Model {
        vendor: "EnOcean",
        model: "PTM 215ZE",
        description: "Pushbutton transmitter module",
        device_id: 2,
        sources: &[prefix(0x0150_0000, 3)],
        table: Some(&ENOCEAN_PTM215ZE),
    },
    Model {
        vendor: "EnOcean",
        model: "PTM 216Z",
        description: "Pushbutton transmitter module",
        device_id: 7,
        sources: &[prefix(0x0150_0000, 3)],
        table: Some(&ENOCEAN_PTM216Z),
    },
    Model {
        vendor: "LED-Trading",
        model: "9133",
        description: "Pushbutton transmitter module",
        device_id: 2,
        sources: &[prefix(0x4270_0000, 3)],
        table: Some(&LED_TRADING_9133),
    },
    Model {
        vendor: "Legrand",
        model: "ZLGP14/ZLGP15/ZLGP16",
        description: "Wireless and batteryless scenario switch",
        device_id: 254,
        sources: &[prefix(0x0050_0000, 3)],
        table: Some(&LEGRAND),
    },
    Model {
        vendor: "Legrand",
        model: "ZLGP17/ZLGP18",
        description: "Wireless and batteryless (double) lighting control",
        device_id: 2,
        sources: &[prefix(0x0050_0000, 3)],
        table: Some(&LEGRAND),
    },
    Model {
        vendor: "Legrand",
        model: "600087L",
        description: "Wireless and batteryless blind control switch",
        device_id: 3,
        sources: &[prefix(0x0050_0000, 3)],
        table: Some(&LEGRAND),
    },
    Model {
        vendor: "Philips",
        model: "8718696743133",
        description: "Hue tap",
        device_id: 2,
        sources: &[prefix(0x0040_0000, 3)],
        table: Some(&HUE_TAP),
    },
    Model {
        vendor: "ELKO",
        model: "EKO01825",
        description: "PowerTag power sensor",
        device_id: 254,
        sources: &[(0xe205_567e, u32::MAX)],
        table: None,
    },
    Model {
        vendor: "Schneider Electric",
        model: "A9MEM1570",
        description: "PowerTag power sensor",
        device_id: 254,
        sources: &[prefix(0xe000_0000, 1)],
        table: None,
    },
    Model {
        vendor: "Sunricher",
        model: "SR-ZGP2801K2-DIM",
        description: "Pushbutton transmitter module",
        device_id: 2,
        sources: &[prefix(0x0100_0000, 3), prefix(0x01b0_0000, 3)],
        table: Some(&SUNRICHER_2801K2),
    },
    Model {
        vendor: "Sunricher",
        model: "SR-ZGP2801K4-DIM",
        description: "Pushbutton transmitter module",
        device_id: 2,
        sources: &[
            prefix(0x5d50_0000, 3),
            prefix(0x57e0_0000, 3),
            prefix(0x1fa0_0000, 3),
            prefix(0x34b0_0000, 3),
            prefix(0xf120_0000, 3),
            prefix(0x39a0_0000, 3),
            prefix(0x6750_0000, 3),
        ],
        table: Some(&SUNRICHER_2801K4),
    },
    Model {
        vendor: "Sunricher",
        model: "SR-ZGP2801K-5C",
        description: "Pushbutton transmitter module",
        device_id: 2,
        sources: &[prefix(0xaaf0_0000, 3)],
        table: Some(&SUNRICHER_2801K5C),
    },
];
/// The most specific product matching a GPD, if any.
pub fn model(source: u32, device_id: u8) -> Option<&'static Model> {
    MODELS
        .iter()
        .filter(|m| m.device_id == device_id)
        .filter_map(|m| {
            m.sources
                .iter()
                .filter(|(value, mask)| source & mask == *value)
                .map(|(_, mask)| mask.count_ones())
                .max()
                .map(|bits| (bits, m))
        })
        .max_by_key(|(bits, _)| *bits)
        .map(|(_, m)| m)
}
/// The command table a commissioned GPD's events use: its product's, otherwise the
/// generic one.
pub fn device_table(d: &Descriptor) -> &'static Table {
    let device_id = d.device_id.and_then(|v| u8::try_from(v).ok());
    match (source(&d.ieee), device_id) {
        (Some(source), Some(device_id)) => model(source, device_id)
            .and_then(|m| m.table)
            .unwrap_or(&GENERIC),
        _ => &GENERIC,
    }
}

/// The action a received GPD command means under `primitive`'s table, or the ZCL status
/// that refuses it (0x81: no table or no action for this command).
pub fn decode(primitive: &str, command: u8, payload: &[u8]) -> Result<Value, u8> {
    let table = table(primitive).ok_or(0x81)?;
    table
        .action(command, payload)
        .map(|action| json!({"action":action}))
        .ok_or(0x81)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_identities_round_trip_and_refuse_other_addresses() {
        assert_eq!(ieee(0x0170_1234), "0x0000000001701234");
        assert_eq!(source("0x0000000001701234"), Some(0x0170_1234));
        assert_eq!(source("0x00124b0001701234"), None);
        assert_eq!(source("0x0000000000000000"), None);
        assert_eq!(source("0x00000000fffffff9"), None);
        assert_eq!(source("0x1701234"), None);
        let d = descriptor(0x0170_1234, 2);
        assert!(d.validate() && is_descriptor(&d));
        assert_eq!(d.model, "GreenPower_2");
        assert_eq!(d.manufacturer, "EnOcean");
        assert_eq!(name(&d).unwrap(), "EnOcean Pushbutton transmitter module");
        let unknown = descriptor(0x1234_5678, 2);
        assert_eq!(unknown.manufacturer, MANUFACTURER);
        assert_eq!(name(&unknown).unwrap(), "Green Power on/off switch");
    }

    #[test]
    fn products_are_chosen_by_device_id_and_the_most_specific_range() {
        assert_eq!(model(0x0150_0001, 2).unwrap().model, "PTM 215ZE");
        assert_eq!(model(0x0150_0001, 7).unwrap().model, "PTM 216Z");
        assert_eq!(model(0x01a4_0001, 2).unwrap().model, "PTM 215Z");
        assert_eq!(model(0xe205_567e, 254).unwrap().vendor, "ELKO");
        assert_eq!(
            model(0xe205_567f, 254).unwrap().vendor,
            "Schneider Electric"
        );
        assert!(model(0x0040_0001, 7).is_none());
        let tap = descriptor(0x0040_0001, 2);
        assert_eq!(device_table(&tap).primitive, "green_power.hue_tap");
        assert_eq!(
            device_table(&descriptor(0x0999_0001, 2)).primitive,
            PRIMITIVE
        );
    }

    #[test]
    fn commands_decode_to_their_table_actions() {
        assert_eq!(decode(PRIMITIVE, 0x22, &[]).unwrap()["action"], "toggle");
        assert_eq!(decode(PRIMITIVE, 0xe0, &[]), Err(0x81));
        let tap = HUE_TAP.primitive;
        assert_eq!(decode(tap, 34, &[]).unwrap()["action"], "press_1");
        assert_eq!(decode(tap, 0x20, &[]), Err(0x81));
        let ptm = ENOCEAN_PTM216Z.primitive;
        assert_eq!(decode(ptm, 105, &[5]).unwrap()["action"], "press_1_and_3");
        assert_eq!(decode(ptm, 106, &[0]).unwrap()["action"], "release");
        assert_eq!(
            decode(ptm, 104, &[]).unwrap()["action"],
            "short_press_2_of_2"
        );
        assert_eq!(decode(ptm, 104, &[1]), Err(0x81));
        for t in TABLES {
            assert!(t.entries.iter().all(|(_, _, a)| t.actions.contains(a)));
            assert!(
                t.actions
                    .iter()
                    .all(|a| t.entries.iter().any(|(_, _, e)| e == a))
            );
        }
    }
}
