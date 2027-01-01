//! Stateless standard-command events, separate from replaceable observations.
//! Independently implemented from the standard wire fields. Reference facts:
//! zigbee-herdsman 4320ae9432a91414c3fc023a42ad39e7d64e364f,
//! src/zspec/zcl/definition/cluster.ts, genOnOff and genLevelCtrl commands.
use crate::radio;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct ClusterCommand {
    pub ieee: String,
    pub endpoint: u8,
    pub cluster: u16,
    pub command: u8,
    pub sequence: u8,
    pub server_to_client: bool,
    pub manufacturer: Option<u16>,
    pub payload: Vec<u8>,
}
impl ClusterCommand {
    pub fn valid(&self) -> bool {
        self.ieee.len() == 18
            && self.ieee.starts_with("0x")
            && self.ieee[2..].bytes().all(|c| c.is_ascii_hexdigit())
            && ((1..=240).contains(&self.endpoint)
                || (self.endpoint == crate::green_power::ENDPOINT
                    && self.cluster == crate::green_power::CLUSTER
                    && crate::green_power::source(&self.ieee).is_some()))
            && self.payload.len() <= 237
    }
    pub fn owned_bytes(&self) -> usize {
        self.ieee.capacity() + self.payload.capacity()
    }
}

/// Application answer to a device-originated cluster command. `Status` produces a ZCL
/// Default Response; `Frame` produces a cluster-specific response with the device's
/// sequence number, as the OTA Upgrade server requires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum CommandReply {
    Status(u8),
    Frame { command: u8, payload: Vec<u8> },
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    pub component: String,
    pub primitive: String,
    pub endpoint: u8,
    pub actions: Vec<String>,
}
/// Color Control client commands raised as events (Zigbee2MQTT action names).
pub const COLOR_ACTIONS: [&str; 13] = [
    "color_temperature_move",
    "color_temperature_move_up",
    "color_temperature_move_down",
    "color_temperature_move_stop",
    "color_temperature_step_up",
    "color_temperature_step_down",
    "stop_move_step",
    "move_to_hue_and_saturation",
    "color_hue_step_up",
    "color_hue_step_down",
    "color_saturation_step_up",
    "color_saturation_step_down",
    "move_to_color",
];
pub fn family(primitive: &str) -> Option<(u16, &'static [&'static str])> {
    match primitive {
        "zcl.color_commands" => Some((0x0300, &COLOR_ACTIONS)),
        "zcl.on_off_commands" => Some((6, &["off", "on", "toggle"])),
        "zcl.level_commands" => Some((
            8,
            &[
                "brightness_move_to_level",
                "brightness_move_up",
                "brightness_move_down",
                "brightness_step_up",
                "brightness_step_down",
                "brightness_stop",
            ],
        )),
        crate::vendor_ikea::ARROWS_PRIMITIVE => Some((
            crate::vendor_ikea::SCENES,
            &crate::vendor_ikea::ARROW_ACTIONS,
        )),
        crate::vendor_ikea::TRADFRI_LEVEL_PRIMITIVE => {
            Some((8, &crate::vendor_ikea::TRADFRI_LEVEL_ACTIONS))
        }
        crate::vendor_lumi::ONOFF_ACTION_PRIMITIVE | crate::vendor_lumi::ONOFF_CLICKS_PRIMITIVE => {
            Some((
                crate::vendor_lumi::ON_OFF,
                &crate::vendor_lumi::ONOFF_ACTIONS,
            ))
        }
        crate::vendor_lumi::CUBE_PRIMITIVE | crate::vendor_lumi::CUBE_T1_PRIMITIVE => Some((
            crate::vendor_lumi::MULTISTATE_INPUT,
            &crate::vendor_lumi::CUBE_ACTIONS,
        )),
        crate::vendor_lumi::ROTATION_PRIMITIVE => Some((
            crate::vendor_lumi::ANALOG_INPUT,
            &crate::vendor_lumi::ROTATION_ACTIONS,
        )),
        crate::vendor_lumi::VIBRATION_ZONE_PRIMITIVE => Some((
            crate::vendor_lumi::IAS_ZONE,
            &crate::vendor_lumi::VIBRATION_ZONE_ACTIONS,
        )),
        crate::vendor_lumi::VIBRATION_INPUT_PRIMITIVE => Some((
            crate::vendor_lumi::MULTISTATE_INPUT,
            &crate::vendor_lumi::VIBRATION_INPUT_ACTIONS,
        )),
        crate::vendor_lumi::VIBRATION_MOVEMENT_PRIMITIVE => Some((
            crate::vendor::LUMI_CLUSTER,
            &crate::vendor_lumi::VIBRATION_MOVEMENT_ACTIONS,
        )),
        crate::vendor_lumi::STATIC_PRIMITIVE => Some((
            crate::vendor::LUMI_CLUSTER,
            &crate::vendor_lumi::STATIC_ACTIONS,
        )),
        crate::vendor_lumi::SLIDER_PRIMITIVE => Some((
            crate::vendor::LUMI_CLUSTER,
            &crate::vendor_lumi::SLIDER_ACTIONS,
        )),
        crate::vendor_lumi::CLICK_PRIMITIVE => Some((
            crate::vendor_lumi::ON_OFF,
            &crate::vendor_lumi::CLICK_ACTIONS,
        )),
        crate::vendor_lumi::VIBRATION_ANALOG_PRIMITIVE => Some((
            crate::vendor_lumi::DOOR_LOCK,
            &crate::vendor_lumi::VIBRATION_ANALOG_ACTIONS,
        )),
        crate::vendor_lumi::LOCK_PRIMITIVE | crate::vendor_lumi::LOCK_NUMERIC_PRIMITIVE => Some((
            crate::vendor_lumi::DOOR_LOCK,
            &crate::vendor_lumi::LOCK_ACTIONS,
        )),
        crate::vendor_lumi::ATTRIBUTE_ACTION_PRIMITIVE => Some((
            crate::vendor::LUMI_CLUSTER,
            &crate::vendor_lumi::ATTRIBUTE_ACTIONS,
        )),
        crate::vendor_lumi::REGION_PRIMITIVE => Some((
            crate::vendor::LUMI_CLUSTER,
            &crate::vendor_lumi::REGION_ACTIONS,
        )),
        crate::vendor_lumi::WALL_PRIMITIVE => Some((
            crate::vendor_lumi::ON_OFF,
            &crate::vendor_lumi::WALL_ACTIONS,
        )),
        crate::vendor_lumi::ACTION_PRIMITIVE => Some((
            crate::vendor_lumi::MULTISTATE_INPUT,
            &crate::vendor_lumi::ACTIONS,
        )),
        _ => crate::vendor_buttons::family(primitive).or_else(|| {
            crate::green_power::table(primitive).map(|t| (crate::green_power::CLUSTER, t.actions))
        }),
    }
}
pub fn capability(actions: impl IntoIterator<Item = String>) -> Value {
    let actions: std::collections::BTreeSet<_> = actions.into_iter().collect();
    json!({"id":"zeesm.button","schema_major":1,"properties":{},"commands":{},
        "events":{"action":{"type":"object","required":["action"],"additionalProperties":false,
            "properties":{"action":{"type":"string","enum":actions},
                "level":{"type":"integer","minimum":0,"maximum":255},
                "rate":{"type":"integer","minimum":0,"maximum":65535},
                "step_size":{"type":"integer","minimum":0,"maximum":65535},
                "mired":{"type":"integer","minimum":0,"maximum":65535},
                "minimum_mired":{"type":"integer","minimum":0,"maximum":65535},
                "maximum_mired":{"type":"integer","minimum":0,"maximum":65535},
                "hue":{"type":"integer","minimum":0,"maximum":255},
                "saturation":{"type":"integer","minimum":0,"maximum":255},
                "color_x":{"type":"integer","minimum":0,"maximum":65535},
                "color_y":{"type":"integer","minimum":0,"maximum":65535},
                "transition_ms":{"type":"integer","minimum":0,"maximum":6553400},
                "default_transition":{"type":"boolean"},"with_on_off":{"type":"boolean"},
                "options_mask":{"type":"integer","minimum":0,"maximum":255},
                "options_override":{"type":"integer","minimum":0,"maximum":255},
                "side":{"type":"integer","minimum":0,"maximum":7},
                "from_side":{"type":"integer","minimum":0,"maximum":7},
                "angle":{"type":"number","minimum":-100000,"maximum":100000},
                "user":{"type":"integer","minimum":0,"maximum":255},
                "user_type":{"enum":["admin","user"]},
                "repeat":{"type":"integer","minimum":0,"maximum":255},
                "language":{"enum":["english","chinese"]},
                "region":{"type":"integer","minimum":0,"maximum":255}}},
            "gap":{"type":"object","required":["reason"],"additionalProperties":false,
                "properties":{"reason":{"enum":["coordinator_input_lost","coordinator_disconnected"]}}}}})
}

/// Preserve each delivered frame. ZCL's eight-bit sequence is neither a durable
/// identity nor sufficient evidence for suppressing an identical button press; only the
/// device-specific presses whose upstream converter drops repeats are filtered, by the event
/// owner (`crate::vendor_buttons::deduplicated`).
pub fn decode(mapping: &Mapping, input: &ClusterCommand) -> Result<Value, u8> {
    // Device-specific commands (Tuya scene buttons, Hue and IKEA dot remotes, Sengled): the
    // decoder checks their manufacturer code and direction.
    if let Some(decoded) = crate::vendor_buttons::decode(&mapping.primitive, input) {
        if !input.valid()
            || input.endpoint != mapping.endpoint
            || family(&mapping.primitive).ok_or(0x81)?.0 != input.cluster
        {
            return Err(0x81);
        }
        let value = decoded?;
        let known = mapping.actions.iter().any(|a| value["action"] == *a);
        return if known { Ok(value) } else { Err(0x81) };
    }
    let arrows = mapping.primitive == crate::vendor_ikea::ARROWS_PRIMITIVE;
    if input.manufacturer.is_some()
        && !(arrows && input.manufacturer == Some(crate::vendor_ikea::MANUFACTURER))
    {
        return Err(0x83);
    }
    if !input.valid()
        || input.server_to_client
        || input.endpoint != mapping.endpoint
        || family(&mapping.primitive).ok_or(0x81)?.0 != input.cluster
    {
        return Err(0x81);
    }
    let bytes = &input.payload;
    // A GPD command: its product's table names the action.
    if input.cluster == crate::green_power::CLUSTER {
        let value = crate::green_power::decode(&mapping.primitive, input.command, bytes)?;
        let known = mapping.actions.iter().any(|a| value["action"] == *a);
        return if known { Ok(value) } else { Err(0x81) };
    }
    if arrows {
        // A release names no direction; the event owner resolves it from the hold.
        let value = crate::vendor_ikea::arrow(input.command, bytes).ok_or(0x81)?;
        let known = value["action"] == "arrow_release"
            || mapping.actions.iter().any(|a| value["action"] == *a);
        return if known { Ok(value) } else { Err(0x81) };
    }
    let mut value = if input.cluster == 0x0300 {
        color_command(input.command, bytes)?
    } else if input.cluster == 6 {
        if !bytes.is_empty() {
            return Err(0x80);
        }
        json!({"action":match input.command {0=>"off",1=>"on",2=>"toggle",_=>return Err(0x81)}})
    } else {
        if input.command > 7 {
            return Err(0x81);
        }
        let required = [3, 2, 4, 0][usize::from(input.command & 3)];
        if bytes.len() != required && bytes.len() != required + 2 {
            return Err(0x80);
        }
        let mut value = json!({"with_on_off":input.command >= 4});
        let transition = |raw: &[u8], value: &mut Value| {
            let ticks = u16::from_le_bytes([raw[0], raw[1]]);
            if ticks == 65535 {
                value["default_transition"] = json!(true);
            } else {
                value["transition_ms"] = json!(u32::from(ticks) * 100);
            }
        };
        match input.command & 3 {
            0 => {
                value["action"] = json!("brightness_move_to_level");
                value["level"] = json!(bytes[0]);
                transition(&bytes[1..3], &mut value);
            }
            1 | 2 => {
                if bytes[0] > 1 {
                    return Err(0x85);
                }
                let action = match (input.command & 3, bytes[0]) {
                    (1, 0) => "brightness_move_up",
                    (1, _) => "brightness_move_down",
                    (2, 0) => "brightness_step_up",
                    _ => "brightness_step_down",
                };
                value["action"] = json!(action);
                if input.command & 3 == 1 {
                    value["rate"] = json!(bytes[1]);
                } else {
                    value["step_size"] = json!(bytes[1]);
                    transition(&bytes[2..4], &mut value);
                }
            }
            _ => value["action"] = json!("brightness_stop"),
        }
        if bytes.len() > required {
            value["options_mask"] = json!(bytes[required]);
            value["options_override"] = json!(bytes[required + 1]);
        }
        if mapping.primitive == crate::vendor_ikea::TRADFRI_LEVEL_PRIMITIVE {
            value["action"] =
                json!(crate::vendor_ikea::tradfri_level_action(input.command).ok_or(0x81)?);
        }
        value
    };
    mapping
        .actions
        .iter()
        .any(|a| value["action"] == *a)
        .then(|| value.take())
        .ok_or(0x81)
}

/// One Color Control client command: its action and parameters. Field layouts follow the ZCL
/// Color Control cluster; each command may carry the two optional option bytes.
fn color_command(command: u8, bytes: &[u8]) -> Result<Value, u8> {
    let required = match command {
        0x02 | 0x05 => 3,
        0x06 | 0x0a => 4,
        0x07 => 6,
        0x47 => 0,
        0x4b => 7,
        0x4c => 9,
        _ => return Err(0x81),
    };
    if bytes.len() != required && bytes.len() != required + 2 {
        return Err(0x80);
    }
    let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let ticks = |t: u32| json!(t * 100);
    let mut value = match command {
        0x0a => json!({"action":"color_temperature_move","mired":u16_at(0),
            "transition_ms":ticks(u16_at(2).into())}),
        0x4b => {
            let action = match bytes[0] {
                0 => "color_temperature_move_stop",
                1 => "color_temperature_move_up",
                3 => "color_temperature_move_down",
                _ => return Err(0x85),
            };
            json!({"action":action,"rate":u16_at(1),"minimum_mired":u16_at(3),"maximum_mired":u16_at(5)})
        }
        0x4c => {
            let action = match bytes[0] {
                1 => "color_temperature_step_up",
                3 => "color_temperature_step_down",
                _ => return Err(0x85),
            };
            json!({"action":action,"step_size":u16_at(1),"transition_ms":ticks(u16_at(3).into()),
                "minimum_mired":u16_at(5),"maximum_mired":u16_at(7)})
        }
        0x47 => json!({"action":"stop_move_step"}),
        0x06 => json!({"action":"move_to_hue_and_saturation","hue":bytes[0],"saturation":bytes[1],
            "transition_ms":ticks(u16_at(2).into())}),
        0x02 | 0x05 => {
            let (up, down) = if command == 0x02 {
                ("color_hue_step_up", "color_hue_step_down")
            } else {
                ("color_saturation_step_up", "color_saturation_step_down")
            };
            let action = match bytes[0] {
                1 => up,
                3 => down,
                _ => return Err(0x85),
            };
            json!({"action":action,"step_size":bytes[1],"transition_ms":ticks(bytes[2].into())})
        }
        _ => json!({"action":"move_to_color","color_x":u16_at(0),"color_y":u16_at(2),
            "transition_ms":ticks(u16_at(4).into())}),
    };
    if bytes.len() > required {
        value["options_mask"] = json!(bytes[required]);
        value["options_override"] = json!(bytes[required + 1]);
    }
    Ok(value)
}

pub const DOOR_LOCK: u16 = 0x0101;
const LOCK_SOURCES: &[(u8, &str)] = &[
    (0, "keypad"),
    (1, "rf"),
    (2, "manual"),
    (3, "rfid"),
    (0xff, "indeterminate"),
];
pub const LOCK_ACTIONS: &[&str] = &[
    "unknown",
    "lock",
    "unlock",
    "lock_failure_invalid_pin_or_id",
    "lock_failure_invalid_schedule",
    "unlock_failure_invalid_pin_or_id",
    "unlock_failure_invalid_schedule",
    "one_touch_lock",
    "key_lock",
    "key_unlock",
    "auto_lock",
    "schedule_lock",
    "schedule_unlock",
    "manual_lock",
    "manual_unlock",
    "non_access_user_operational_event",
];
pub const LOCK_PROGRAMMING: &[&str] = &[
    "unknown",
    "master_code_changed",
    "pin_code_added",
    "pin_code_deleted",
    "pin_code_changed",
    "rfid_code_added",
    "rfid_code_deleted",
];
/// Door Lock Operation (0x20) and Programming (0x21) Event Notifications: event name and
/// parameters. The notification's PIN, local time and data fields are never read, so a
/// credential a lock reports cannot reach events, state or logs.
pub fn lock_event(input: &ClusterCommand) -> Option<(&'static str, Value)> {
    if input.cluster != DOOR_LOCK || !input.server_to_client || input.manufacturer.is_some() {
        return None;
    }
    let (event, actions) = match input.command {
        0x20 => ("lock_action", LOCK_ACTIONS),
        0x21 => ("programming", LOCK_PROGRAMMING),
        _ => return None,
    };
    let [source, code, user_low, user_high, ..] = input.payload[..] else {
        return None;
    };
    let source = LOCK_SOURCES
        .iter()
        .find(|(raw, _)| *raw == source)
        .map_or("indeterminate", |(_, name)| *name);
    let action = actions.get(usize::from(code)).copied().unwrap_or("unknown");
    let user = u16::from_le_bytes([user_low, user_high]);
    Some((event, json!({"action":action,"source":source,"user":user})))
}
/// Event schemas of the friendly door lock capability.
pub fn lock_events() -> Value {
    let event = |actions: &[&str]| {
        json!({"type":"object","required":["action","source","user"],"additionalProperties":false,
            "properties":{"action":{"type":"string","enum":actions},
                "source":{"type":"string","enum":LOCK_SOURCES.iter().map(|(_, n)| *n).collect::<Vec<_>>()},
                "user":{"type":"integer","minimum":0,"maximum":65535}}})
    };
    json!({"lock_action":event(LOCK_ACTIONS),"programming":event(LOCK_PROGRAMMING)})
}

/// Shared by all four native indications; parsing/ownership occur once.
pub const IAS_ZONE: u16 = 0x0500;
/// Zone ID assigned in automatic enroll responses.
pub const IAS_ZONE_ID: u8 = 23;
pub fn indication(
    network: Uuid,
    ieee: String,
    endpoint: u8,
    cluster: u16,
    packet: crate::backends::zcl::Packet,
) -> Result<Option<radio::Event>> {
    // IAS Zone status notifications and enroll requests carry zone state; they become
    // ordinary observations of the Zone Status and Zone Type attributes.
    if packet.frame_type == 1
        && cluster == IAS_ZONE
        && packet.server_to_client
        && packet.manufacturer.is_none()
    {
        let attribute = match packet.command {
            0 => 0x0002,
            1 => 0x0001,
            _ => return Ok(None),
        };
        let Some(raw) = packet.payload.get(..2) else {
            return Ok(None);
        };
        let value = serde_json::json!(u16::from_le_bytes([raw[0], raw[1]]));
        return Ok(Some(radio::Event::Reports {
            network,
            reports: vec![radio::Report {
                ieee,
                endpoint,
                cluster,
                attribute,
                value,
            }],
            link: radio::Link::default(),
        }));
    }
    // Tuya datapoint reports become observations of attribute = datapoint number; a time
    // synchronization request is answered by the indication owner.
    if packet.frame_type == 1 && cluster == crate::tuya::CLUSTER && packet.server_to_client {
        let reports = match packet.command {
            0x01 | 0x02 | 0x05 | 0x06 => crate::tuya::parse(&packet.payload)?
                .into_iter()
                .map(|(dp, value)| radio::Report {
                    ieee: ieee.clone(),
                    endpoint,
                    cluster,
                    attribute: dp.into(),
                    value,
                })
                .collect(),
            0x24 => vec![],
            _ => return Ok(None),
        };
        return Ok(Some(radio::Event::Reports {
            network,
            reports,
            link: radio::Link::default(),
        }));
    }
    if packet.frame_type == 1 {
        let command = ClusterCommand {
            ieee,
            endpoint,
            cluster,
            command: packet.command,
            sequence: packet.sequence,
            server_to_client: packet.server_to_client,
            manufacturer: packet.manufacturer,
            payload: packet.payload,
        };
        return Ok(command.valid().then_some(radio::Event::ClusterCommand {
            network,
            command,
            response: None,
            link: radio::Link::default(),
        }));
    }
    // A remote writing the scene a button selects into Basic 0x4005 on the coordinator, an
    // observation of that attribute, which the remote's profile reads as the press. Other
    // attributes a device writes are not its state.
    if !packet.server_to_client && cluster == crate::vendor_buttons::BASIC {
        let reports = crate::backends::zcl::written_attributes(&packet)?
            .into_iter()
            .filter(|(attribute, ..)| *attribute == crate::vendor_buttons::SCENE_WRITE)
            .map(|(attribute, _, value)| radio::Report {
                ieee: ieee.clone(),
                endpoint,
                cluster,
                attribute,
                value,
            })
            .collect::<Vec<_>>();
        return Ok((!reports.is_empty()).then_some(radio::Event::Reports {
            network,
            reports,
            link: radio::Link::default(),
        }));
    }
    if !packet.server_to_client {
        return Ok(None);
    }
    // A manufacturer-specific report is kept only for identifiers the standard cluster
    // does not define, so it can never be read as a standard attribute.
    let manufacturer = packet.manufacturer.is_some();
    let standard = crate::zcl_types::cluster(cluster);
    let reports = crate::backends::zcl::observation_attributes(cluster, &packet)?
        .into_iter()
        .filter(|(attribute, v)| {
            !v.is_null()
                && (!manufacturer || standard.is_none_or(|c| c.attribute(*attribute).is_none()))
        })
        .map(|(attribute, value)| radio::Report {
            ieee: ieee.clone(),
            endpoint,
            cluster,
            attribute,
            value,
        })
        .collect::<Vec<_>>();
    Ok((!reports.is_empty()).then_some(radio::Event::Reports {
        network,
        reports,
        link: radio::Link::default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(cluster: u16, command: u8, payload: Vec<u8>) -> Result<Option<radio::Event>> {
        let packet = crate::backends::zcl::Packet {
            frame_type: 0,
            server_to_client: false,
            disable_default_response: false,
            manufacturer: Some(0x121b),
            sequence: 7,
            command,
            payload,
        };
        indication(Uuid::nil(), "0x00124b0000000001".into(), 1, cluster, packet)
    }

    #[test]
    fn scene_writes_on_basic_become_reports_and_other_writes_do_not() {
        // Write Attributes of Basic 0x4005, uint8 3, from a remote.
        let Some(radio::Event::Reports { reports, .. }) =
            written(0, 2, vec![0x05, 0x40, 0x20, 3]).unwrap()
        else {
            panic!("no scene report");
        };
        assert_eq!(
            reports
                .iter()
                .map(|r| (r.endpoint, r.cluster, r.attribute, r.value.clone()))
                .collect::<Vec<_>>(),
            [(1, 0, 0x4005, json!(3))]
        );
        // Write Attributes No Response alike.
        let Some(radio::Event::Reports { reports, .. }) =
            written(0, 5, vec![0x05, 0x40, 0x20, 9]).unwrap()
        else {
            panic!("no scene report");
        };
        assert_eq!(reports[0].value, json!(9));
        // Other attributes and clusters a device writes are not its state.
        assert!(written(0, 2, vec![0x06, 0x40, 0x20, 3]).unwrap().is_none());
        assert!(written(6, 2, vec![0x05, 0x40, 0x20, 3]).unwrap().is_none());
        // A truncated record is refused, not read as a scene.
        assert!(written(0, 2, vec![0x05, 0x40, 0x20]).is_err());
    }
}
