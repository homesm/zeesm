use super::{
    protocol::{Failure, Manager as Session, NetworkSession, check_temperature, light_command},
    zcl,
};
use crate::radio::Command;
use serde_json::{Value, json};

/// Get Group Membership for one group.
pub(super) fn membership_frame(group: u16) -> impl FnOnce(u8) -> Vec<u8> + Send {
    move |seq| {
        let mut p = vec![1, seq, 2, 1];
        p.extend(group.to_le_bytes());
        p
    }
}
/// Whether the device's answer to [`membership_frame`] lists the group.
pub(super) fn membership_answer(response: &zcl::Packet, group: u16) -> Result<bool, Failure> {
    let p = &response.payload;
    if response.frame_type != 1
        || response.command != 2
        || p.len() < 2
        || p[1] > 1
        || p.len() != 2 + 2 * p[1] as usize
    {
        return Err(Failure::unknown("invalid group membership response"));
    }
    if p[1] == 0 {
        return Ok(false);
    }
    if u16::from_le_bytes([p[2], p[3]]) != group {
        return Err(Failure::unknown("unexpected group membership"));
    }
    Ok(true)
}
/// Add Group (`removal` false) or Remove Group.
pub(super) fn mutation_frame(group: u16, removal: bool) -> impl FnOnce(u8) -> Vec<u8> + Send {
    move |seq| {
        let mut p = vec![1, seq, if removal { 3 } else { 0 }];
        p.extend(group.to_le_bytes());
        if !removal {
            p.push(0);
        }
        p
    }
}
/// The device's answer to [`mutation_frame`]: DUPLICATE_EXISTS for an add and NOT_FOUND for a
/// removal mean the device already holds the wanted state.
pub(super) fn mutation_answer(
    response: &zcl::Packet,
    group: u16,
    removal: bool,
) -> Result<(), Failure> {
    let zcl_command = if removal { 3 } else { 0 };
    let p = &response.payload;
    if response.frame_type != 1
        || response.command != zcl_command
        || p.len() != 3
        || u16::from_le_bytes([p[1], p[2]]) != group
    {
        return Err(Failure::unknown("invalid group mutation response"));
    }
    let already = p[0] == if removal { 0x8b } else { 0x8a };
    if p[0] != 0 && !already {
        return Err(Failure::rejected(format!(
            "device rejected group mutation with status {}",
            p[0]
        ))
        .with_status(p[0]));
    }
    Ok(())
}

impl<T: NetworkSession> Session<'_, T> {
    async fn membership(
        &self,
        address: u16,
        endpoint: u8,
        group: u16,
        command: &Command,
    ) -> Result<bool, Failure> {
        let response = self
            .exchange(
                address,
                endpoint,
                4,
                membership_frame(group),
                command.deadline,
                Some(command.id),
            )
            .await?;
        membership_answer(&response, group)
    }
    async fn group_member(
        &self,
        command: &Command,
        member: &Value,
        group: u16,
        removal: bool,
    ) -> Result<bool, Failure> {
        let ieee = member["ieee"]
            .as_str()
            .ok_or_else(|| Failure::rejected("group member IEEE missing"))?;
        let endpoint = member["endpoint"]
            .as_u64()
            .filter(|e| (1..=240).contains(e))
            .ok_or_else(|| Failure::rejected("group endpoint missing"))?
            as u8;
        let (address, descriptor) = self.device(ieee)?;
        if !descriptor
            .endpoints()
            .iter()
            .any(|e| e.id == endpoint && e.input_clusters.contains(&4))
        {
            return Err(Failure::rejected(
                "endpoint does not support Groups cluster",
            ));
        }
        let action = command.request.action.as_str();
        // A member the last readback confirmed (`add` false) is only read back.
        if matches!(
            action,
            "group.create" | "group.members.set" | "group.remove"
        ) && (removal || member["add"] != false)
        {
            self.change_membership(address, endpoint, group, removal, command)
                .await?;
        }
        let present = self.membership(address, endpoint, group, command).await?;
        if action == "group.switch.set" && present {
            let on = u8::from(command.request.arguments["on"] == true);
            self.exchange(
                address,
                endpoint,
                6,
                |seq| vec![1, seq, on],
                command.deadline,
                Some(command.id),
            )
            .await?;
        }
        // Light commands go to members whose endpoint offers the control, as their own
        // endpoint commands with the same physical-range checks.
        if let Some(light) = crate::groups::light(action)
            && present
            && member["control"] == true
        {
            let arguments = &command.request.arguments;
            if light.device_action == "color.temperature.set" {
                check_temperature(&descriptor, endpoint, arguments)?;
            }
            let (cluster, payload) = light_command(light.device_action, arguments)?;
            self.exchange(
                address,
                endpoint,
                cluster,
                |seq| {
                    let mut p = vec![1, seq];
                    p.extend(payload);
                    p
                },
                command.deadline,
                Some(command.id),
            )
            .await?;
        }
        Ok(present)
    }
    /// Add (`removal` false) or remove one endpoint's membership.
    async fn change_membership(
        &self,
        address: u16,
        endpoint: u8,
        group: u16,
        removal: bool,
        command: &Command,
    ) -> Result<(), Failure> {
        let response = self
            .exchange(
                address,
                endpoint,
                4,
                mutation_frame(group, removal),
                command.deadline,
                Some(command.id),
            )
            .await?;
        mutation_answer(&response, group, removal)
    }
    pub(super) async fn group_command(&self, command: &Command) -> Result<Value, Failure> {
        let args = &command.request.arguments;
        let group = args["zigbee_group_id"]
            .as_u64()
            .filter(|g| (1..=0xfff7).contains(g))
            .ok_or_else(|| Failure::rejected("invalid group identifier"))?
            as u16;
        let members = args["members"]
            .as_array()
            .filter(|m| m.len() <= 32)
            .ok_or_else(|| Failure::rejected("invalid group members"))?;
        let removed = args["remove_members"]
            .as_array()
            .filter(|m| m.len() <= 32)
            .ok_or_else(|| Failure::rejected("invalid group removals"))?;
        // A removal with `detach` unbinds the bindings to the group in their sources first.
        let mut bindings = vec![];
        if command.request.action == "group.remove" {
            let unbind = args["unbind"]
                .as_array()
                .filter(|b| b.len() <= 64)
                .ok_or_else(|| Failure::rejected("invalid group bindings"))?;
            for binding in unbind {
                let mut wanted = binding.clone();
                wanted["present"] = json!(false);
                bindings.extend(
                    self.reconcile_bindings(std::slice::from_ref(&wanted), command)
                        .await
                        .into_iter()
                        .map(|mut o| {
                            if o["status"] == "reapplied" {
                                o["status"] = json!("confirmed");
                            }
                            o
                        }),
                );
            }
        }
        let mut outcomes = vec![];
        let mut confirmed = vec![];
        let light = crate::groups::light(&command.request.action).is_some();
        for (member, removal) in members
            .iter()
            .map(|m| (m, command.request.action == "group.remove"))
            .chain(removed.iter().map(|m| (m, true)))
        {
            let result = if tokio::time::Instant::now() >= command.deadline {
                Err(Failure::unknown(
                    "deadline elapsed before member transmission",
                ))
            } else {
                self.group_member(command, member, group, removal).await
            };
            let (status, evidence) = match result {
                Ok(present) => {
                    if present {
                        confirmed.push(member["component_id"].clone());
                    }
                    (
                        if present != removal {
                            "confirmed"
                        } else {
                            "failed"
                        },
                        "ZCL membership readback and requested command response".to_owned(),
                    )
                }
                Err(error) => (
                    if error.uncertain {
                        "unconfirmed"
                    } else {
                        "failed"
                    },
                    error.message,
                ),
            };
            let mut outcome =
                json!({"component_id":member["component_id"],"status":status,"evidence":evidence});
            if light && member["control"] != true {
                outcome["control"] = json!("not_offered");
            }
            outcomes.push(outcome);
        }
        let mut result = json!({"members":outcomes,"confirmed_members":confirmed,"delivery":"individual_endpoint_requests","source":self.backend_name()});
        if command.request.action == "group.remove" {
            result["bindings"] = json!(bindings);
        }
        Ok(result)
    }
}
