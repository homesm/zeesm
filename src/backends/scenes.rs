use super::{
    protocol::{Failure, Manager as Session, NetworkSession, check_temperature, light_command},
    reconcile::Check,
    scene_fields::{self, Field},
    zcl,
};
use crate::radio::{Command, Descriptor};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Scenes cluster commands (ZCL8 3.7.2.4).
pub(super) const ADD: u8 = 0x00;
const VIEW: u8 = 0x01;
pub(super) const REMOVE: u8 = 0x02;
const STORE: u8 = 0x04;
const RECALL: u8 = 0x05;
const ENHANCED_ADD: u8 = 0x40;
/// The ZCL status of a command the device does not implement (UNSUP_COMMAND; ZCL7 and
/// earlier call it UNSUP_CLUSTER_COMMAND).
pub(super) const UNSUPPORTED: u8 = 0x81;
const NOT_FOUND: u8 = 0x8b;

#[derive(Clone, Copy)]
pub(super) struct Target {
    pub address: u16,
    pub endpoint: u8,
    pub group: u16,
    pub scene: u8,
}
/// How a device scene came to be stored on one endpoint.
#[derive(Clone, Copy)]
pub(super) enum Method {
    /// Add Scene with the values: the light does not change.
    Add,
    /// Enhanced Add Scene with the values, from a device that does not implement Add Scene:
    /// the light does not change.
    EnhancedAdd,
    /// The light was set to the values and Store Scene stored its state, from a device that
    /// implements neither add command.
    FromState,
    /// Store Scene stored the light's state as it is (`capture`): the light does not change.
    Current,
}
impl Method {
    fn name(self) -> &'static str {
        match self {
            Self::Add => "add_scene",
            Self::EnhancedAdd => "enhanced_add_scene",
            Self::FromState => "store_scene",
            Self::Current => "store_current_state",
        }
    }
}
/// What storing did on one endpoint, reported with its outcome.
#[derive(Default)]
struct Storing {
    method: Option<Method>,
    /// Commands that change the light's state were sent while storing.
    light_changed: bool,
    /// The values the light holds for the scene, read back after it stored its own state.
    stored: Option<Value>,
}
/// Check a scene command's answer and its status: SUCCESS, or NOT_FOUND for a removal.
pub(super) fn mutated(response: &zcl::Packet, t: Target, command: u8) -> Result<(), Failure> {
    validate(response, t, command)?;
    let status = response.payload[0];
    if status == 0 || (command == REMOVE && status == NOT_FOUND) {
        return Ok(());
    }
    Err(Failure::rejected(format!(
        "device rejected scene mutation with status 0x{status:02x}"
    ))
    .with_status(status))
}
/// The ordinary commands that set a light to scene values, as (cluster, command bytes): on
/// first when the scene turns it on, off last when it turns it off, so a device that ignores
/// level and color commands while off still takes them.
fn state_commands(
    values: &Value,
    descriptor: &Descriptor,
    endpoint: u8,
) -> Result<Vec<(u16, Vec<u8>)>, Failure> {
    let mut light = vec![];
    if let Some(level) = values.get("level") {
        light.push(light_command("level.set", &json!({"level":level}))?);
    }
    let color = if values.get("color_x").is_some() {
        Some((
            "color.xy.set",
            json!({"x":values["color_x"],"y":values["color_y"]}),
        ))
    } else if values.get("hue").is_some() {
        Some((
            "color.hs.set",
            json!({"hue":values["hue"],"saturation":values["saturation"]}),
        ))
    } else {
        values
            .get("color_temperature_mired")
            .map(|mired| ("color.temperature.set", json!({"mired":mired})))
    };
    if let Some((action, arguments)) = color {
        if action == "color.temperature.set" {
            check_temperature(descriptor, endpoint, &arguments)?;
        }
        light.push(light_command(action, &arguments)?);
    }
    Ok(match values.get("on").and_then(Value::as_bool) {
        Some(true) => std::iter::once((6, vec![1])).chain(light).collect(),
        Some(false) => light.into_iter().chain([(6, vec![0])]).collect(),
        None => light,
    })
}
impl<T: NetworkSession> Session<'_, T> {
    async fn host_scene_member(
        &self,
        command: &Command,
        member: &Value,
        address: u16,
        endpoint: u8,
    ) -> Result<(), Failure> {
        let (action, arguments, _) = crate::scene_values::command(&member["values"])
            .map_err(|e| Failure::rejected(e.message))?;
        let (cluster, code, payload, expected) = match action {
            "switch.set" => (
                6,
                u8::from(arguments["on"] == true),
                vec![],
                vec![(0, 0x10, u64::from(arguments["on"] == true))],
            ),
            "level.set" => {
                let level = arguments["level"]
                    .as_u64()
                    .filter(|v| *v <= 254)
                    .ok_or_else(|| Failure::rejected("invalid scene level"))?;
                (8, 0, vec![level as u8, 0, 0], vec![(0, 0x20, level)])
            }
            _ => {
                let (code, payload) =
                    crate::color::payload(action, &arguments).map_err(Failure::rejected)?;
                let word = |i| u64::from(u16::from_le_bytes([payload[i], payload[i + 1]]));
                let expected = match code {
                    7 => vec![(3, 0x21, word(0)), (4, 0x21, word(2)), (8, 0x30, 1)],
                    6 => vec![
                        (0, 0x20, u64::from(payload[0])),
                        (1, 0x20, u64::from(payload[1])),
                        (8, 0x30, 0),
                    ],
                    _ => vec![(7, 0x21, word(0)), (8, 0x30, 2)],
                };
                (768, code, payload, expected)
            }
        };
        self.exchange(
            address,
            endpoint,
            cluster,
            |seq| {
                let mut p = vec![1, seq, code];
                p.extend(payload);
                p
            },
            command.deadline,
            Some(command.id),
        )
        .await?;
        let attributes = expected.iter().map(|v| v.0).collect::<Vec<_>>();
        let readback = self
            .exchange(
                address,
                endpoint,
                cluster,
                |seq| zcl::read_request(seq, &attributes),
                command.deadline,
                Some(command.id),
            )
            .await?;
        let observed = zcl::typed_attributes(&readback).map_err(Failure::unknown)?;
        if expected.iter().any(|(id, kind, value)| {
            observed.iter().filter(|(a, _, _)| a == id).count() != 1
                || !observed
                    .iter()
                    .any(|(a, t, v)| a == id && t == kind && v.as_u64() == Some(*value))
        }) {
            return Err(Failure::unknown("scene recall state not confirmed"));
        }
        Ok(())
    }
    pub(super) async fn scene_request(
        &self,
        t: Target,
        code: u8,
        value: Option<Vec<u8>>,
        command: &Command,
    ) -> Result<zcl::Packet, Failure> {
        self.exchange(
            t.address,
            t.endpoint,
            5,
            |seq| {
                let mut p = vec![1, seq, code];
                p.extend(t.group.to_le_bytes());
                p.push(t.scene);
                if let Some(bytes) = value {
                    // Transition time 0 (seconds, or tenths for Enhanced Add Scene) and an
                    // empty name.
                    p.extend([0, 0, 0]);
                    p.extend(bytes);
                }
                p
            },
            command.deadline,
            Some(command.id),
        )
        .await
    }
    /// The extension sets the device stores for the scene, or `None` when it holds none.
    pub(super) async fn view_scene(
        &self,
        t: Target,
        command: &Command,
        check: &mut Check,
    ) -> Result<Option<BTreeMap<u16, Vec<u8>>>, Failure> {
        let response = self
            .ask(check, self.scene_request(t, VIEW, None, command))
            .await?;
        validate(&response, t, VIEW)?;
        let p = &response.payload;
        if p[0] == NOT_FOUND {
            return Ok(None);
        }
        if p[0] != 0 {
            return Err(Failure::rejected("device rejected scene readback").with_status(p[0]));
        }
        if p.len() < 7 || p[6] == 255 || p[4..6] != [0, 0] {
            return Err(Failure::unknown(
                "invalid scene view or unexpected transition time",
            ));
        }
        let offset = 7 + p[6] as usize;
        let extensions = p
            .get(offset..)
            .ok_or_else(|| Failure::unknown("truncated scene name"))?;
        Ok(Some(scene_fields::decode(extensions)?))
    }
    /// Store the values with Add Scene, or with Enhanced Add Scene when the device answers
    /// that it does not implement Add Scene. Neither changes the light. A device that
    /// implements neither refuses with status UNSUPPORTED.
    pub(super) async fn add_scene(
        &self,
        t: Target,
        fields: &[Field],
        command: &Command,
        check: &mut Check,
    ) -> Result<Method, Failure> {
        let bytes = scene_fields::encode(fields);
        match self
            .ask(
                check,
                self.scene_request(t, ADD, Some(bytes.clone()), command),
            )
            .await
        {
            Ok(response) => {
                mutated(&response, t, ADD)?;
                Ok(Method::Add)
            }
            Err(error) if error.status == Some(UNSUPPORTED) => {
                let response = self
                    .ask(
                        check,
                        self.scene_request(t, ENHANCED_ADD, Some(bytes), command),
                    )
                    .await?;
                mutated(&response, t, ENHANCED_ADD)?;
                Ok(Method::EnhancedAdd)
            }
            Err(error) => Err(error),
        }
    }
    /// The fallback for a device that takes no scene values: set the light to them with
    /// ordinary commands, then Store Scene stores its state. The light changes.
    async fn store_from_state(
        &self,
        t: Target,
        descriptor: &Descriptor,
        values: &Value,
        command: &Command,
        check: &mut Check,
        storing: &mut Storing,
    ) -> Result<(), Failure> {
        let commands = state_commands(values, descriptor, t.endpoint)?;
        storing.light_changed = true;
        for (cluster, bytes) in commands {
            self.ask(
                check,
                self.exchange(
                    t.address,
                    t.endpoint,
                    cluster,
                    |seq| {
                        let mut p = vec![1, seq];
                        p.extend(bytes);
                        p
                    },
                    command.deadline,
                    Some(command.id),
                ),
            )
            .await?;
        }
        let response = self
            .ask(check, self.scene_request(t, STORE, None, command))
            .await?;
        mutated(&response, t, STORE)
    }
    async fn scene_member(
        &self,
        command: &Command,
        member: &Value,
        remove: bool,
        storing: &mut Storing,
    ) -> Result<(), Failure> {
        let ieee = member["ieee"]
            .as_str()
            .ok_or_else(|| Failure::rejected("scene device missing"))?;
        let endpoint = member["endpoint"]
            .as_u64()
            .filter(|v| (1..=240).contains(v))
            .ok_or_else(|| Failure::rejected("scene endpoint missing"))?
            as u8;
        let (address, descriptor) = self.device(ieee)?;
        let args = &command.request.arguments;
        let action = command.request.action.as_str();
        if args["execution"] == "host" {
            if action != "scene.recall" {
                return Err(Failure::rejected("host scene storage must execute locally"));
            }
            return self
                .host_scene_member(command, member, address, endpoint)
                .await;
        }
        if !descriptor
            .endpoints()
            .iter()
            .any(|e| e.id == endpoint && e.input_clusters.contains(&5))
        {
            return Err(Failure::rejected(
                "endpoint does not support Scenes cluster",
            ));
        }
        let group = args["zigbee_group_id"]
            .as_u64()
            .filter(|v| (1..=0xfff7).contains(v))
            .ok_or_else(|| Failure::rejected("scene group missing"))? as u16;
        let scene = args["zigbee_scene_id"]
            .as_u64()
            .filter(|v| *v <= 255)
            .ok_or_else(|| Failure::rejected("scene ID missing"))? as u8;
        let t = Target {
            address,
            endpoint,
            group,
            scene,
        };
        let mut check = Check::default();
        let fields = if remove {
            vec![]
        } else {
            scene_fields::fields(&member["values"])?
        };
        if remove {
            let response = self
                .ask(&mut check, self.scene_request(t, REMOVE, None, command))
                .await?;
            mutated(&response, t, REMOVE)?;
        } else if action == "scene.store" && args["capture"] == true {
            // The light stores its own state; one that refuses takes the values the gateway
            // observed, as an ordinary store.
            let captured = self
                .ask(&mut check, self.scene_request(t, STORE, None, command))
                .await
                .and_then(|response| mutated(&response, t, STORE));
            storing.method = Some(match captured {
                Ok(()) => Method::Current,
                Err(error) if error.status.is_some() => {
                    match self.add_scene(t, &fields, command, &mut check).await {
                        Ok(method) => method,
                        Err(error) => return Err(error),
                    }
                }
                Err(error) => return Err(error),
            });
        } else if action == "scene.store" {
            storing.method = Some(
                match self.add_scene(t, &fields, command, &mut check).await {
                    Ok(method) => method,
                    // Only a device that implements neither add command is set and stored.
                    Err(error) if error.status == Some(UNSUPPORTED) => {
                        self.store_from_state(
                            t,
                            &descriptor,
                            &member["values"],
                            command,
                            &mut check,
                            storing,
                        )
                        .await?;
                        Method::FromState
                    }
                    Err(error) => return Err(error),
                },
            );
        }
        let stored = self.view_scene(t, command, &mut check).await?;
        if remove {
            return if stored.is_none() {
                Ok(())
            } else {
                Err(Failure::rejected("scene removal not confirmed"))
            };
        }
        if matches!(storing.method, Some(Method::Current)) {
            // What the light stored is its own: the readback says what that is.
            let stored = stored.ok_or_else(|| Failure::rejected("the light stored no scene"))?;
            storing.stored = Some(scene_fields::stored_values(&stored, &member["values"]));
            return Ok(());
        }
        if !stored
            .as_ref()
            .is_some_and(|stored| scene_fields::holds(stored, &fields))
        {
            return Err(Failure::rejected(
                "stored scene does not match requested values",
            ));
        }
        if action != "scene.recall" {
            return Ok(());
        }
        self.ask(&mut check, self.scene_request(t, RECALL, None, command))
            .await?;
        for field in fields {
            let attrs = field.expected.iter().map(|v| v.0).collect::<Vec<_>>();
            let response = self
                .exchange(
                    address,
                    endpoint,
                    field.cluster,
                    |seq| zcl::read_request(seq, &attrs),
                    command.deadline,
                    Some(command.id),
                )
                .await?;
            if !scene_fields::matches(&response, &field)? {
                return Err(Failure::unknown("scene recall state not confirmed"));
            }
        }
        Ok(())
    }
    pub(super) async fn scene_command(&self, command: &Command) -> Result<Value, Failure> {
        let args = &command.request.arguments;
        let members = args["members"]
            .as_array()
            .filter(|m| m.len() <= 32)
            .ok_or_else(|| Failure::rejected("invalid scene targets"))?;
        let removals = args["remove_members"]
            .as_array()
            .filter(|m| m.len() <= 32)
            .ok_or_else(|| Failure::rejected("invalid scene removals"))?;
        let storing_action = command.request.action == "scene.store";
        let mut outcomes = vec![];
        for (member, remove) in members
            .iter()
            .map(|m| (m, command.request.action == "scene.remove"))
            .chain(removals.iter().map(|m| (m, true)))
        {
            let mut storing = Storing::default();
            let (status, evidence) = if tokio::time::Instant::now() >= command.deadline {
                (
                    "not_transmitted",
                    "scene deadline elapsed before target transmission".into(),
                )
            } else {
                match self
                    .scene_member(command, member, remove, &mut storing)
                    .await
                {
                    Ok(()) if storing.light_changed => (
                        "confirmed",
                        "the device does not take scene values (it refused Add Scene and Enhanced Add Scene), so the light was set to them and Store Scene stored its state; View Scene readback".into(),
                    ),
                    Ok(()) if storing.stored.is_some() => (
                        "confirmed",
                        "Store Scene stored the light's state as it is; View Scene readback".into(),
                    ),
                    Ok(()) => ("confirmed", "ZCL response and scene/state readback".into()),
                    Err(error) => (
                        if error.uncertain { "unknown" } else { "failed" },
                        error.message,
                    ),
                }
            };
            let first = outcomes.len();
            crate::scene_values::outcomes(&mut outcomes, member, status, &evidence);
            // How each stored target was stored, and whether storing changed its light.
            if storing_action && !remove {
                for outcome in &mut outcomes[first..] {
                    outcome["stored_with"] = json!(storing.method.map(Method::name));
                    outcome["light_changed"] = json!(storing.light_changed);
                    if let Some(stored) = &storing.stored {
                        outcome["stored"] = stored.clone();
                    }
                }
            }
        }
        Ok(json!({"members":outcomes,"source":self.backend_name(),"execution":args["execution"]}))
    }
}
fn validate(packet: &zcl::Packet, t: Target, command: u8) -> Result<(), Failure> {
    let p = &packet.payload;
    if packet.frame_type != 1
        || packet.command != command
        || p.len() < 4
        || u16::from_le_bytes([p[1], p[2]]) != t.group
        || p[3] != t.scene
        || ((command != VIEW || p[0] != 0) && p.len() != 4)
    {
        return Err(Failure::unknown("invalid scene response"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A colour temperature light whose interview read a physical range of 153-454 mired.
    fn descriptor() -> Descriptor {
        let range = |attribute, value| json!({"endpoint":1,"cluster":768,"attribute":attribute,"data_type":0x21,"value":value});
        serde_json::from_value(json!({"ieee":"0x0000000000000001","manufacturer":"Maker","model":"Bulb","endpoint":1,
            "clusters":[0,3,4,5,6,8,768],"interview_attributes":[range(0x400b,153),range(0x400c,454)]}))
        .unwrap()
    }

    #[test]
    fn a_scene_is_set_on_first_and_off_last() {
        let d = descriptor();
        let on = state_commands(&json!({"on":true,"level":200}), &d, 1).unwrap();
        assert_eq!(on, [(6, vec![1]), (8, vec![0, 200, 0, 0])]);
        let off = state_commands(&json!({"on":false,"level":10}), &d, 1).unwrap();
        assert_eq!(off, [(8, vec![0, 10, 0, 0]), (6, vec![0])]);
        let temperature = state_commands(&json!({"color_temperature_mired":370}), &d, 1).unwrap();
        assert_eq!(temperature.len(), 1);
        assert_eq!(temperature[0].0, 0x0300);
        // Values outside the light's physical range are refused before anything is sent.
        assert!(state_commands(&json!({"color_temperature_mired":500}), &d, 1).is_err());
    }

    #[test]
    fn a_removal_of_a_missing_scene_is_done_and_other_refusals_keep_their_status() {
        let t = Target {
            address: 1,
            endpoint: 1,
            group: 7,
            scene: 2,
        };
        let answer = |command: u8, status: u8| zcl::Packet {
            frame_type: 1,
            server_to_client: true,
            disable_default_response: true,
            manufacturer: None,
            sequence: 1,
            command,
            payload: vec![status, 7, 0, 2],
        };
        assert!(mutated(&answer(REMOVE, NOT_FOUND), t, REMOVE).is_ok());
        assert!(mutated(&answer(ADD, 0), t, ADD).is_ok());
        let full = mutated(&answer(ADD, 0x89), t, ADD).unwrap_err();
        assert!(!full.uncertain);
        assert_eq!(full.status, Some(0x89));
        assert!(mutated(&answer(ADD, NOT_FOUND), t, ADD).is_err());
        // An answer for another scene is not this one's.
        assert!(mutated(&answer(ADD, 0), Target { scene: 3, ..t }, ADD).is_err());
    }
}
