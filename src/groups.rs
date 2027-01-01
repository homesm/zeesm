//! Group intent is durable before transmission; readback is distinct from desired membership.
use crate::model::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct Intent {
    pub group: Group,
    pub action: String,
    pub wire_arguments: Value,
    pub expected_revision: String,
}
/// Leftover memberships kept per group; beyond it the oldest entries are forgotten.
pub const LEFT_LIMIT: usize = 32;
/// At most this many groups, current and removed, are kept on the gateway.
pub const QUOTA: usize = 256;
/// Endpoint components one group holds at most.
pub const MAX_MEMBERS: usize = 32;
/// The component a group membership of a device endpoint uses: the endpoint's switch
/// component where it has one, otherwise its first component by key.
pub fn endpoint_component(resource: &Resource, endpoint: u8) -> Option<&Component> {
    resource
        .components
        .iter()
        .filter(|c| c.endpoint == endpoint)
        .min_by_key(|c| {
            (
                !c.capabilities.iter().any(|v| v["id"] == "zeesm.switch"),
                &c.key,
            )
        })
}
/// Keep `components` of removed devices as leftovers of `group`, within [`LEFT_LIMIT`].
pub fn leave_on_devices(group: &mut Group, components: impl IntoIterator<Item = Uuid>) {
    for id in components {
        if !group.left_on_devices.contains(&id) {
            group.left_on_devices.push(id);
        }
    }
    let excess = group.left_on_devices.len().saturating_sub(LEFT_LIMIT);
    group.left_on_devices.drain(..excess);
}
/// What a finished group operation established.
pub struct Finished {
    pub group: Uuid,
    pub complete: bool,
    /// Desired members whose membership the last readback had confirmed and this one did
    /// not find: the device lost it.
    pub drifted: Vec<Uuid>,
    /// Bindings and device scenes a removal with `detach` removed with the group.
    pub bindings: Vec<Uuid>,
    pub scenes: Vec<Uuid>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remove {
    #[serde(default)]
    detach: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    name: String,
    /// Absent: the lowest free ID of the network is chosen.
    zigbee_group_id: Option<u16>,
    members: Vec<Uuid>,
    #[serde(default)]
    controller: Option<Uuid>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Members {
    members: Vec<Uuid>,
}
/// A light control that a group offers through its members' endpoints.
pub struct Light {
    /// Key in the group control summary.
    pub key: &'static str,
    pub action: &'static str,
    /// The endpoint command each receiving member gets.
    pub device_action: &'static str,
    pub capability: &'static str,
}
pub static LIGHTS: [Light; 4] = [
    Light {
        key: "level",
        action: "group.level.set",
        device_action: "level.set",
        capability: "zeesm.level",
    },
    Light {
        key: "color_temperature",
        action: "group.color.temperature.set",
        device_action: "color.temperature.set",
        capability: "zeesm.color_temperature",
    },
    Light {
        key: "color_xy",
        action: "group.color.xy.set",
        device_action: "color.xy.set",
        capability: "zeesm.color_xy",
    },
    Light {
        key: "color_hs",
        action: "group.color.hs.set",
        device_action: "color.hs.set",
        capability: "zeesm.color_hs",
    },
];
pub fn light(action: &str) -> Option<&'static Light> {
    LIGHTS.iter().find(|light| light.action == action)
}
/// The component on a member's endpoint that offers `capability`, from stored interview data.
/// Color temperature counts only with a verified physical range, which is returned with it.
pub fn endpoint_control(
    inventory: &Inventory,
    member: Uuid,
    capability: &str,
) -> Option<(Uuid, Option<(u64, u64)>)> {
    let resource = inventory
        .resources
        .values()
        .find(|r| r.components.iter().any(|c| c.id == member))?;
    let own = resource.components.iter().find(|c| c.id == member)?;
    resource
        .components
        .iter()
        .filter(|c| c.endpoint == own.endpoint)
        .find_map(|c| {
            let cap = c.capabilities.iter().find(|v| v["id"] == capability)?;
            if capability != "zeesm.color_temperature" {
                return Some((c.id, None));
            }
            let command = &cap["commands"]["color.temperature.set"];
            if command["available"] == false {
                return None;
            }
            let mired = &command["arguments"]["mired"];
            let range = (mired["minimum"].as_u64()?, mired["maximum"].as_u64()?);
            Some((c.id, Some(range)))
        })
}
/// The desired members that would receive a group light control.
pub struct Offer {
    pub receivers: BTreeSet<Uuid>,
    /// Receivers whose membership the last readback confirmed.
    pub confirmed: usize,
    /// Color temperature limits every receiver accepts; empty when the ranges do not overlap.
    pub range: Option<(u64, u64)>,
}
pub fn offer(inventory: &Inventory, group: &Group, light: &Light) -> Offer {
    let mut offer = Offer {
        receivers: BTreeSet::new(),
        confirmed: 0,
        range: None,
    };
    for member in &group.members {
        let Some((_, limits)) = endpoint_control(inventory, *member, light.capability) else {
            continue;
        };
        offer.receivers.insert(*member);
        if group.confirmed_members.contains(member) {
            offer.confirmed += 1;
        }
        if let Some((low, high)) = limits {
            let (l, h) = offer.range.unwrap_or((low, high));
            offer.range = Some((l.max(low), h.min(high)));
        }
    }
    offer
}
/// Light controls a group offers, derived on read from its members' stored capabilities: a
/// control is offered when at least one confirmed member supports it.
pub fn controls(inventory: &Inventory, group: &Group) -> Value {
    let mut controls = serde_json::Map::new();
    for light in &LIGHTS {
        let found = offer(inventory, group, light);
        if found.confirmed == 0 {
            continue;
        }
        let mut control = json!({"action":light.action,"members":found.receivers.len(),"confirmed_members":found.confirmed});
        if let Some((low, high)) = found.range {
            control["minimum"] = json!(low);
            control["maximum"] = json!(high);
            if low > high {
                control["unavailable_reason"] = json!("color_temperature_ranges_disjoint");
            }
        }
        controls.insert(light.key.into(), control);
    }
    Value::Object(controls)
}
/// Members that receive a group light control, after checking that a confirmed member offers
/// it and that a color temperature suits every receiver's verified physical range.
fn light_receivers(
    inventory: &Inventory,
    group: &Group,
    light: &Light,
    request: &OperationRequest,
) -> ApiResult<BTreeSet<Uuid>> {
    let found = offer(inventory, group, light);
    if found.confirmed == 0 {
        return Err(ApiError::new(
            422,
            "unsupported_action",
            "no confirmed group member offers this control",
        ));
    }
    if let Some((low, high)) = found.range {
        if low > high {
            return Err(ApiError::new(
                422,
                "invalid_device_range",
                "the members' color temperature ranges do not overlap",
            ));
        }
        let mired = request.arguments["mired"].as_u64().unwrap_or(0);
        if mired < low || mired > high {
            return Err(ApiError::invalid(format!(
                "color temperature must be {low}-{high} mired for every member"
            )));
        }
    }
    Ok(found.receivers)
}
/// The lowest unused Zigbee group ID of a network. IDs whose decimal text names one of its
/// devices or groups are skipped, so MQTT topics and command aliases stay unambiguous.
pub fn free_zigbee_group_id(inventory: &Inventory, network: Uuid) -> ApiResult<u16> {
    let mut used = BTreeSet::new();
    let mut names = vec![];
    for g in inventory.groups.values() {
        if g.network_id == network {
            used.insert(g.zigbee_group_id);
            names.push(&g.name);
        }
    }
    for r in inventory.resources.values() {
        if r.network_id == network {
            names.push(&r.name);
        }
    }
    for name in names {
        if let Ok(id) = name.parse::<u16>()
            && id.to_string() == *name
        {
            used.insert(id);
        }
    }
    (1..=0xfff7)
        .find(|id| !used.contains(id))
        .ok_or_else(|| ApiError::new(409, "group_ids_exhausted", "no free Zigbee group ID"))
}

pub fn prepare(inventory: &Inventory, request: &OperationRequest) -> ApiResult<Option<Intent>> {
    if !request.action.starts_with("group.") {
        return Ok(None);
    }
    let target = request
        .target
        .id
        .parse::<Uuid>()
        .map_err(|_| ApiError::invalid("invalid target"))?;
    let (mut group, expected_revision) = if request.action == "group.create" {
        if request.target.kind != "network" {
            return Err(ApiError::invalid("group.create targets a network"));
        }
        let network = inventory
            .networks
            .get(&target)
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        let args: Create = serde_json::from_value(request.arguments.clone())
            .map_err(|e| ApiError::invalid(e.to_string()))?;
        let id_valid = match args.zigbee_group_id {
            Some(id) => (1..=0xfff7).contains(&id),
            None => true,
        };
        if args.name.trim().is_empty() || args.name.len() > 128 || !id_valid {
            return Err(ApiError::invalid(
                "name must be 1..128 bytes and Zigbee group ID must be 1..65527",
            ));
        }
        if args
            .controller
            .is_some_and(|c| !crate::direct_control::controller(inventory, target, c))
        {
            return Err(ApiError::invalid(
                "controller must be a component in this network that sends On/Off commands",
            ));
        }
        if inventory.groups.len() + inventory.removed_groups.len() >= QUOTA {
            return Err(ApiError::new(429, "resource_limit", "group quota reached"));
        }
        let zigbee_group_id = match args.zigbee_group_id {
            Some(id) => id,
            None => free_zigbee_group_id(inventory, target)?,
        };
        if inventory
            .groups
            .values()
            .any(|g| g.network_id == target && g.zigbee_group_id == zigbee_group_id)
        {
            return Err(ApiError::new(
                409,
                "group_exists",
                "Zigbee group ID already assigned in this network",
            ));
        }
        (
            Group {
                id: Uuid::new_v4(),
                network_id: target,
                name: args.name,
                revision: "1".into(),
                zigbee_group_id,
                members: args.members,
                pending_removals: vec![],
                confirmed_members: vec![],
                observed_revision: None,
                status: "pending".into(),
                outcomes: vec![],
                left_on_devices: vec![],
                controller: args.controller,
            },
            network.revision.clone(),
        )
    } else {
        if request.target.kind != "group" {
            return Err(ApiError::invalid("group action requires a group target"));
        }
        let mut group = inventory
            .groups
            .get(&target)
            .cloned()
            .ok_or_else(|| ApiError::new(404, "not_found", "group not found"))?;
        if inventory
            .group_intents
            .values()
            .any(|i| i.group.id == target)
        {
            return Err(ApiError::new(
                409,
                "operation_in_progress",
                "group already has pending work",
            ));
        }
        let revision = group.revision.clone();
        match request.action.as_str() {
            "group.members.set" => {
                let args: Members = serde_json::from_value(request.arguments.clone())
                    .map_err(|e| ApiError::invalid(e.to_string()))?;
                group.pending_removals.extend(
                    group
                        .members
                        .iter()
                        .filter(|id| !args.members.contains(id))
                        .copied(),
                );
                group
                    .pending_removals
                    .retain(|id| !args.members.contains(id));
                group.pending_removals.sort_unstable();
                group.pending_removals.dedup();
                if group.pending_removals.len() > 32 {
                    return Err(ApiError::new(
                        409,
                        "reconciliation_required",
                        "finish pending group removals before replacing more members",
                    ));
                }
                group.members = args.members;
            }
            "group.read" => {
                if request.arguments != json!({}) {
                    return Err(ApiError::invalid("action takes no arguments"));
                }
            }
            // Its `detach` argument is read below.
            "group.remove" => {}
            "group.switch.set" => {
                if !group.pending_removals.is_empty() {
                    return Err(ApiError::new(
                        409,
                        "reconciliation_required",
                        "finish pending group removals before group control",
                    ));
                }
                if request.arguments.as_object().is_none_or(|o| o.len() != 1)
                    || !request.arguments["on"].is_boolean()
                {
                    return Err(ApiError::invalid(
                        "group.switch.set requires only boolean on",
                    ));
                }
            }
            // Arguments are already checked against the action schema.
            action if light(action).is_some() => {
                if !group.pending_removals.is_empty() {
                    return Err(ApiError::new(
                        409,
                        "reconciliation_required",
                        "finish pending group removals before group control",
                    ));
                }
            }
            _ => {
                return Err(ApiError::new(
                    422,
                    "unsupported_action",
                    "unknown group action",
                ));
            }
        }
        if request.action == "group.members.set" {
            group.revision = (revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        }
        (group, revision)
    };
    if group.members.len() > MAX_MEMBERS
        || group.members.iter().collect::<BTreeSet<_>>().len() != group.members.len()
    {
        return Err(ApiError::invalid(
            "group requires at most 32 unique endpoint components",
        ));
    }
    let mut endpoints = Vec::new();
    let mut unbind = vec![];
    if request.action == "group.remove" {
        let detach = serde_json::from_value::<Remove>(request.arguments.clone())
            .map_err(|e| ApiError::invalid(e.to_string()))?
            .detach;
        let (bindings, scenes) = dependents(inventory, group.id);
        if !detach && (!bindings.is_empty() || !scenes.is_empty()) {
            return Err(ApiError::new(
                409,
                "dependent_configuration",
                "the group has bindings or device scenes; remove them first or remove the group with detach",
            ));
        }
        if inventory
            .binding_intents
            .values()
            .any(|i| bindings.contains(&i.binding.id))
            || inventory
                .scene_intents
                .values()
                .any(|i| scenes.contains(&i.scene.id))
        {
            return Err(ApiError::new(
                409,
                "operation_in_progress",
                "a binding or scene of this group has pending work",
            ));
        }
        // Bindings live in their source devices' tables; each is unbound there first.
        for id in bindings {
            let b = &inventory.bindings[&id];
            if let Some((r, c)) = inventory.resources.values().find_map(|r| {
                r.components
                    .iter()
                    .find(|c| c.id == b.source)
                    .map(|c| (r, c))
            }) {
                unbind.push(json!({"binding_id":b.id,"source":{"ieee":r.external_ids.ieee(),"endpoint":c.endpoint},
                    "cluster":b.cluster,"destination":{"kind":"group","zigbee_group_id":group.zigbee_group_id}}));
            }
        }
    }
    if request.action == "group.members.set"
        && inventory.scenes.values().any(|s| {
            s.status != "removed"
                && s.group_id == Some(group.id)
                && s.targets
                    .iter()
                    .chain(&s.pending_removals)
                    .any(|v| !endpoint_member(inventory, v.component_id, &group.members))
        })
    {
        return Err(ApiError::new(
            409,
            "dependent_configuration",
            "remove affected scene targets before changing group membership",
        ));
    }
    let receivers = match light(&request.action) {
        Some(light) => Some(light_receivers(inventory, &group, light, request)?),
        None => None,
    };
    for id in &group.members {
        let (r, c) = inventory
            .resources
            .values()
            .find_map(|r| r.components.iter().find(|c| c.id == *id).map(|c| (r, c)))
            .ok_or_else(|| ApiError::new(404, "not_found", "member component not found"))?;
        if r.network_id != group.network_id {
            return Err(ApiError::invalid("group membership cannot cross networks"));
        }
        if request.action == "group.switch.set"
            && !c.capabilities.iter().any(|c| c["id"] == "zeesm.switch")
        {
            return Err(ApiError::invalid("every member must expose switch control"));
        }
        let mut endpoint =
            json!({"component_id":id,"ieee":r.external_ids.ieee(),"endpoint":c.endpoint});
        // A member the last readback confirmed is only read back again; the others are added.
        if request.action == "group.members.set" {
            endpoint["add"] = json!(!group.confirmed_members.contains(id));
        }
        // Members whose endpoint lacks the light control keep their membership readback
        // but receive no command.
        if let Some(receivers) = &receivers {
            endpoint["control"] = json!(receivers.contains(id));
        }
        endpoints.push(endpoint);
    }
    let mut remove_members = vec![];
    for id in &group.pending_removals {
        let (r, c) = inventory
            .resources_with_removed()
            .find_map(|r| r.components.iter().find(|c| c.id == *id).map(|c| (r, c)))
            .ok_or_else(|| {
                ApiError::new(
                    409,
                    "reconciliation_required",
                    "removed group endpoint is unavailable",
                )
            })?;
        remove_members
            .push(json!({"component_id":id,"ieee":r.external_ids.ieee(),"endpoint":c.endpoint}));
    }
    let mut wire_arguments = json!({"zigbee_group_id":group.zigbee_group_id,"members":endpoints,"remove_members":remove_members});
    if request.action == "group.remove" {
        wire_arguments["unbind"] = json!(unbind);
    }
    if request.action == "group.switch.set" {
        wire_arguments["on"] = request.arguments["on"].clone();
    }
    if receivers.is_some() {
        for (key, value) in request.arguments.as_object().into_iter().flatten() {
            wire_arguments[key.as_str()] = value.clone();
        }
    }
    group.status = "pending".into();
    group.outcomes.clear();
    Ok(Some(Intent {
        group,
        action: request.action.clone(),
        wire_arguments,
        expected_revision,
    }))
}

pub fn finish(inventory: &mut Inventory, id: Uuid, result: &Value) -> ApiResult<Finished> {
    let intent = inventory
        .group_intents
        .get(&id)
        .cloned()
        .ok_or_else(|| ApiError::invalid("group intent missing"))?;
    let outcomes = result["members"]
        .as_array()
        .ok_or_else(|| ApiError::invalid("coordinator omitted member results"))?;
    let confirmed = result["confirmed_members"]
        .as_array()
        .ok_or_else(|| ApiError::invalid("coordinator omitted membership readback"))?;
    if outcomes.len() > 64 || confirmed.len() > 64 {
        return Err(ApiError::invalid("group reply exceeds member budget"));
    }
    let allowed: BTreeSet<Uuid> = intent
        .group
        .members
        .iter()
        .chain(&intent.group.pending_removals)
        .copied()
        .collect();
    let mut seen = BTreeSet::new();
    for item in outcomes {
        let component = item["component_id"]
            .as_str()
            .and_then(|s| s.parse::<Uuid>().ok())
            .ok_or_else(|| ApiError::invalid("invalid member result"))?;
        if !allowed.contains(&component)
            || !seen.insert(component)
            || !matches!(
                item["status"].as_str(),
                Some("confirmed" | "unconfirmed" | "failed")
            )
        {
            return Err(ApiError::invalid("unexpected or duplicate member result"));
        }
    }
    if seen != allowed {
        return Err(ApiError::invalid("incomplete member results"));
    }
    let mut observed = Vec::new();
    for item in confirmed {
        let component = item
            .as_str()
            .and_then(|s| s.parse::<Uuid>().ok())
            .ok_or_else(|| ApiError::invalid("invalid observed member"))?;
        // A removed device that kept its membership may still be reported in the group.
        if intent.group.left_on_devices.contains(&component) {
            continue;
        }
        if !allowed.contains(&component) || observed.contains(&component) {
            return Err(ApiError::invalid("unexpected observed member"));
        }
        observed.push(component);
    }
    // A removal with `detach` first unbinds the bindings to the group in their sources.
    let mut unbound = BTreeSet::new();
    let mut unbinds_complete = true;
    if intent.action == "group.remove" {
        let asked = intent.wire_arguments["unbind"]
            .as_array()
            .map_or_else(Vec::new, |v| {
                v.iter().map(|b| b["binding_id"].clone()).collect()
            });
        let answered = result["bindings"].as_array().map_or(&[][..], Vec::as_slice);
        if answered.len() != asked.len()
            || answered
                .iter()
                .any(|b| !asked.contains(&b["binding_id"]) || b["status"].as_str().is_none())
        {
            return Err(ApiError::invalid("incomplete binding results"));
        }
        for b in answered {
            if b["status"] == "confirmed" {
                unbound.extend(
                    b["binding_id"]
                        .as_str()
                        .and_then(|v| v.parse::<Uuid>().ok()),
                );
            } else {
                unbinds_complete = false;
            }
        }
    }
    let complete = unbinds_complete
        && outcomes.iter().all(|o| o["status"] == "confirmed")
        && if intent.action == "group.remove" {
            observed.is_empty()
        } else {
            observed.iter().copied().collect::<BTreeSet<_>>()
                == intent.group.members.iter().copied().collect()
        };
    let confirmed_outcome = |component: &Uuid| {
        outcomes
            .iter()
            .any(|o| o["component_id"] == component.to_string() && o["status"] == "confirmed")
    };
    let mut group = intent.group;
    // A removal on a removed device that did not confirm stays only as a leftover.
    let (left, pending): (Vec<Uuid>, Vec<Uuid>) = group
        .pending_removals
        .iter()
        .copied()
        .filter(|id| observed.contains(id) || !confirmed_outcome(id))
        .partition(|id| inventory.removed_component(*id));
    group.pending_removals = pending;
    // A membership left on a removed device is no confirmed membership of the group.
    observed.retain(|c| !left.contains(c));
    leave_on_devices(&mut group, left);
    // Members the previous readback confirmed that this one read as absent were lost on the
    // device: the drift is recorded and reconciliation puts them back. A member that did not
    // answer proves nothing.
    let failed = |component: &Uuid| {
        outcomes
            .iter()
            .any(|o| o["component_id"] == component.to_string() && o["status"] == "failed")
    };
    let drifted = if intent.action == "group.remove" {
        vec![]
    } else {
        group
            .members
            .iter()
            .filter(|m| group.confirmed_members.contains(m) && !observed.contains(m) && failed(m))
            .copied()
            .collect::<Vec<_>>()
    };
    group.confirmed_members = observed;
    group.observed_revision = complete.then(|| group.revision.clone());
    group.status = if complete {
        "confirmed"
    } else if !drifted.is_empty() {
        "drifted"
    } else {
        "partial"
    }
    .into();
    group.outcomes = outcomes.clone();
    let group_id = group.id;
    let mut removed_bindings = vec![];
    let mut removed_scenes = vec![];
    let at = now();
    if intent.action == "group.remove" {
        let (bindings, scenes) = dependents(inventory, group_id);
        // Bindings left on removed devices end with the group; the others once unbound.
        let left = inventory
            .bindings
            .values()
            .filter(|b| b.status == "left_on_device" && b.destination.kind == "group")
            .filter(|b| b.destination.id == group_id.to_string())
            .map(|b| b.id)
            .collect::<Vec<_>>();
        for binding in bindings.into_iter().chain(left) {
            if !(complete || unbound.contains(&binding)) {
                continue;
            }
            if let Some(b) = inventory.bindings.get_mut(&binding) {
                b.revision = (b.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
                b.status = "removed".into();
                b.observed_revision = None;
                b.removed_at = Some(at.clone());
                removed_bindings.push(binding);
            }
        }
        // ZCL asks a member that leaves a group to remove that group's scenes, and a scene of a
        // group the device left cannot be recalled: the device scenes end with the group.
        if complete {
            for scene in scenes {
                if let Some(s) = inventory.scenes.get_mut(&scene) {
                    s.revision = (s.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
                    s.status = "removed".into();
                    s.observed_revision = None;
                    s.removed_at = Some(at.clone());
                    removed_scenes.push(scene);
                }
            }
        }
    }
    if intent.action == "group.remove" && complete {
        inventory.removed_groups.insert(
            group_id,
            RemovedGroup {
                group,
                removed_at: at,
            },
        );
        inventory.groups.remove(&group_id);
    } else {
        inventory.groups.insert(group_id, group);
    }
    inventory.group_intents.remove(&id);
    Ok(Finished {
        group: group_id,
        complete,
        drifted,
        bindings: removed_bindings,
        scenes: removed_scenes,
    })
}

/// Bindings to a group and its device scenes: what a group removal has to detach. Bindings
/// left on removed devices are not among them.
pub fn dependents(inventory: &Inventory, group: Uuid) -> (Vec<Uuid>, Vec<Uuid>) {
    let bindings = inventory
        .bindings
        .values()
        .filter(|b| !matches!(b.status.as_str(), "removed" | "left_on_device"))
        .filter(|b| b.destination.kind == "group" && b.destination.id == group.to_string())
        .map(|b| b.id)
        .collect();
    let scenes = inventory
        .scenes
        .values()
        .filter(|s| s.status != "removed" && s.group_id == Some(group))
        .map(|s| s.id)
        .collect();
    (bindings, scenes)
}

pub fn interrupted(inventory: &mut Inventory, id: Uuid, status: &str) -> Option<Uuid> {
    let intent = inventory.group_intents.remove(&id)?;
    if let Some(group) = inventory.groups.get_mut(&intent.group.id) {
        group.status = status.into();
        group.observed_revision = None;
    }
    Some(intent.group.id)
}

fn endpoint_member(inventory: &Inventory, component: Uuid, members: &[Uuid]) -> bool {
    inventory.resources_with_removed().any(|r| {
        r.components
            .iter()
            .find(|c| c.id == component)
            .is_some_and(|c| {
                r.components
                    .iter()
                    .any(|other| other.endpoint == c.endpoint && members.contains(&other.id))
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn component(id: Uuid, key: &str, capability: Value) -> Component {
        Component {
            id,
            key: key.into(),
            endpoint: 1,
            capabilities: vec![capability.into()],
        }
    }
    /// A color lamp; its color temperature range is unverified when `range` is absent.
    fn add_lamp(inventory: &mut Inventory, name: &str, range: Option<(u64, u64)>) -> Uuid {
        let id = Uuid::new_v4();
        let member = Uuid::new_v4();
        let mut temperature = crate::color::capability("zeesm.color_temperature@1").unwrap();
        let command = &mut temperature["commands"]["color.temperature.set"];
        match range {
            Some((low, high)) => {
                command["arguments"]["mired"]["minimum"] = json!(low);
                command["arguments"]["mired"]["maximum"] = json!(high);
            }
            None => command["available"] = json!(false),
        }
        let switch = crate::model::capability("zeesm.switch@1");
        let level = crate::model::capability("zeesm.level@1");
        let resource = Resource {
            ha_exposure: HaExposure::default(),
            interview: Default::default(),
            custom_name: false,
            left_at: None,
            availability_settings: None,
            joined_at: None,
            id,
            network_id: Uuid::nil(),
            revision: "1".into(),
            name: name.into(),
            external_ids: crate::model::ExternalIds::ieee_only("0x00124b0000000001"),
            components: vec![
                component(member, "output", switch),
                component(Uuid::new_v4(), "level", level),
                component(Uuid::new_v4(), "color_temperature", temperature),
            ],
            availability: "online".into(),
            manufacturer: String::new(),
            model: String::new(),
            profile_id: String::new(),
        };
        inventory.resources.insert(id, resource);
        member
    }
    fn group(members: Vec<Uuid>) -> Group {
        Group {
            id: Uuid::new_v4(),
            network_id: Uuid::nil(),
            name: "Lamps".into(),
            revision: "1".into(),
            zigbee_group_id: 1,
            members,
            pending_removals: vec![],
            confirmed_members: vec![],
            observed_revision: None,
            status: "partial".into(),
            outcomes: vec![],
            left_on_devices: vec![],
            controller: None,
        }
    }

    #[test]
    fn light_controls_follow_confirmed_members_and_shared_ranges() {
        let mut inventory = Inventory::default();
        let warm = add_lamp(&mut inventory, "Warm lamp", Some((153, 370)));
        let wide = add_lamp(&mut inventory, "Wide lamp", Some((250, 454)));
        let unverified = add_lamp(&mut inventory, "Old lamp", None);
        let mut lamps = group(vec![warm, wide, unverified]);
        // Nothing is offered until a member has confirmed its membership.
        assert_eq!(controls(&inventory, &lamps), json!({}));
        lamps.confirmed_members = vec![unverified];
        let summary = controls(&inventory, &lamps);
        assert_eq!(summary["level"]["members"], 3);
        assert_eq!(summary["level"]["confirmed_members"], 1);
        // An unverified range neither offers nor narrows color temperature.
        assert!(summary.get("color_temperature").is_none());
        lamps.confirmed_members = vec![warm, unverified];
        let summary = controls(&inventory, &lamps);
        assert_eq!(summary["color_temperature"]["members"], 2);
        assert_eq!(summary["color_temperature"]["minimum"], 250);
        assert_eq!(summary["color_temperature"]["maximum"], 370);
        let temperature = light("group.color.temperature.set").unwrap();
        let found = offer(&inventory, &lamps, temperature);
        assert_eq!(found.receivers, BTreeSet::from([warm, wide]));
        let narrow = add_lamp(&mut inventory, "Narrow lamp", Some((400, 500)));
        lamps.members.push(narrow);
        let summary = controls(&inventory, &lamps);
        assert_eq!(
            summary["color_temperature"]["unavailable_reason"],
            "color_temperature_ranges_disjoint"
        );
    }

    #[test]
    fn free_group_ids_skip_used_numbers_and_numeric_names() {
        let mut inventory = Inventory::default();
        add_lamp(&mut inventory, "2", None);
        add_lamp(&mut inventory, "05", None);
        let mut named = group(vec![]);
        named.name = "3".into();
        inventory.groups.insert(named.id, named);
        assert_eq!(free_zigbee_group_id(&inventory, Uuid::nil()).unwrap(), 4);
        // Other networks have their own IDs.
        let other = Uuid::new_v4();
        assert_eq!(free_zigbee_group_id(&inventory, other).unwrap(), 1);
    }
}
