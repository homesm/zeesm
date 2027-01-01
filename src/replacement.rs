//! Replacing a failed device with a compatible new one. This module holds the strict
//! compatibility rule, the component map and the bounded step plan; the application
//! actor runs each step through the shared group, binding and scene operations and
//! keeps the durable journal below. Nothing here retains runtime state.
use crate::{
    bindings::Binding,
    model::*,
    permissions::Policy,
    scenes::{Scene, Values},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Groups, bindings and scenes one replacement may change.
pub const MAX_RECORDS: usize = 64;
/// Compatible devices listed for one device.
pub const MAX_CANDIDATES: usize = 64;
/// Longest accepted replacement deadline; each step is a separately bounded operation.
pub const TIMEOUT_MAX_MS: u64 = 600_000;
/// Deadline of one step's shared operation.
pub const STEP_TIMEOUT_MS: u64 = 60_000;
const SUFFIX: &str = " (replaced)";

/// Durable record of an unfinished replacement, keyed by the replaced device. It keeps the
/// replaced device's own name and Home Assistant setting, which move once, when the journal
/// is created, so a retry never renames twice.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, crate::held_bytes::Held)]
pub struct Journal {
    pub new: Uuid,
    pub name: String,
    pub ha_exposure: HaExposure,
    pub started_at: String,
}

/// The name the replaced device keeps: its own name with a marker, within 128 bytes.
pub fn replaced_name(name: &str) -> String {
    let mut end = name.len().min(128 - SUFFIX.len());
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{SUFFIX}", name[..end].trim_end())
}

/// Why `new` cannot take over from `old`, or `None` when it can.
///
/// A replacement has the same manufacturer and model and interprets to the same
/// components: identical component keys, each on the same endpoint with the same
/// capability identifiers. That makes the component map one-to-one, so every group,
/// binding and scene keeps addressing the same feature.
pub fn incompatible(old: &Resource, new: &Resource) -> Option<&'static str> {
    if old.id == new.id {
        return Some("same_device");
    }
    if old.components.is_empty() || new.components.is_empty() || new.profile_id == "unresolved" {
        return Some("definition_required");
    }
    if new.interview != InterviewStatus::Complete {
        return Some("definition_required");
    }
    if new.left_at.is_some() {
        return Some("device_left");
    }
    if old.manufacturer.trim().is_empty()
        || old.model.trim().is_empty()
        || old.manufacturer != new.manufacturer
        || old.model != new.model
    {
        return Some("different_model");
    }
    if old.components.len() != new.components.len() || layout(old) != layout(new) {
        return Some("different_features");
    }
    None
}
/// Plain explanation of an `incompatible` reason.
pub fn explain(reason: &str) -> &'static str {
    match reason {
        "same_device" => "a device cannot replace itself",
        "definition_required" => {
            "both devices need a recognised definition; interview the new device first"
        }
        "device_left" => "the new device left the network; pair it again first",
        "different_model" => "the new device must be the same manufacturer and model",
        _ => "the new device does not offer the same features on the same endpoints",
    }
}
type Layout<'a> = BTreeMap<&'a str, (u8, BTreeSet<&'a str>)>;
fn layout(resource: &Resource) -> Layout<'_> {
    resource
        .components
        .iter()
        .map(|c| {
            let capabilities = c
                .capabilities
                .iter()
                .filter_map(|v| v["id"].as_str())
                .collect::<BTreeSet<_>>();
            (c.key.as_str(), (c.endpoint, capabilities))
        })
        .collect()
}
/// Old component ID to the new device's component with the same key.
pub fn components(old: &Resource, new: &Resource) -> BTreeMap<Uuid, Uuid> {
    old.components
        .iter()
        .filter_map(|c| {
            new.components
                .iter()
                .find(|n| n.key == c.key)
                .map(|n| (c.id, n.id))
        })
        .collect()
}
/// A battery device answers only while awake.
pub fn battery(resource: &Resource) -> bool {
    resource
        .components
        .iter()
        .any(|c| c.capabilities.iter().any(|v| v["id"] == "zeesm.battery"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Group,
    Binding,
    Scene,
    GroupCleanup,
    BindingCleanup,
}
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Group => "group",
            Self::Binding => "binding",
            Self::Scene => "scene",
            Self::GroupCleanup => "group_cleanup",
            Self::BindingCleanup => "binding_cleanup",
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::Group,
            Self::Binding,
            Self::Scene,
            Self::GroupCleanup,
            Self::BindingCleanup,
        ]
        .into_iter()
        .find(|kind| kind.name() == name)
    }
    /// Cleanup clears the replaced device's own copies; its failure never blocks the rest.
    pub fn cleanup(self) -> bool {
        matches!(self, Self::GroupCleanup | Self::BindingCleanup)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    pub kind: Kind,
    pub id: Uuid,
}
impl Item {
    pub fn key(&self) -> String {
        format!("{}:{}", self.kind.name(), self.id)
    }
}

/// Records that refer to the replaced device, found on demand from the current inventory.
pub struct Plan {
    pub removed: bool,
    pub same_network: bool,
    pub groups: Vec<Uuid>,
    pub bindings: Vec<Uuid>,
    pub scenes: Vec<Uuid>,
}
impl Plan {
    pub fn records(&self) -> usize {
        self.groups.len() + self.bindings.len() + self.scenes.len()
    }
    /// Steps giving the new device these records: groups first, so device scenes can name
    /// the new members. A device on another network takes over none of them.
    pub fn takeover(&self) -> Vec<Item> {
        let mut items = vec![];
        if self.same_network {
            for id in &self.groups {
                items.push(item(Kind::Group, *id));
            }
            for id in &self.bindings {
                items.push(item(Kind::Binding, *id));
            }
            for id in &self.scenes {
                items.push(item(Kind::Scene, *id));
            }
        }
        items
    }
    /// Steps clearing the replaced device's own copies, after every takeover step finished.
    /// A removed record already left its groups when it was removed.
    pub fn cleanup(&self) -> Vec<Item> {
        let mut items = vec![];
        if self.same_network {
            if !self.removed {
                for id in &self.groups {
                    items.push(item(Kind::GroupCleanup, *id));
                }
            }
            for id in &self.bindings {
                items.push(item(Kind::BindingCleanup, *id));
            }
        }
        items
    }
}
fn item(kind: Kind, id: Uuid) -> Item {
    Item { kind, id }
}
/// The binding uses one of `ids` as its source or destination component.
pub fn involves(binding: &Binding, ids: &BTreeSet<Uuid>) -> bool {
    ids.contains(&binding.source)
        || destination_component(binding).is_some_and(|d| ids.contains(&d))
}
fn destination_component(binding: &Binding) -> Option<Uuid> {
    if binding.destination.kind == "component" {
        binding.destination.id.parse().ok()
    } else {
        None
    }
}
/// The group's entries for a removed record: removals still pending and copies left on it.
fn removed_entries(g: &Group) -> impl Iterator<Item = &Uuid> {
    g.pending_removals.iter().chain(&g.left_on_devices)
}
/// What refers to `old` now. A removed record is found through what its removal left:
/// pending group and device-scene removals and the copies left on it, which keep its stored
/// values, and orphaned bindings or bindings left on it. Host scenes dropped its values when
/// it was removed.
pub fn plan(inventory: &Inventory, old: &Resource, removed: bool, new: &Resource) -> Plan {
    let ids: BTreeSet<Uuid> = old.components.iter().map(|c| c.id).collect();
    let network = old.network_id;
    let groups = inventory
        .groups
        .values()
        .filter(|g| {
            let listed = if removed {
                removed_entries(g).any(|id| ids.contains(id))
            } else {
                g.members.iter().any(|id| ids.contains(id))
            };
            g.network_id == network && listed
        })
        .map(|g| g.id)
        .collect();
    let bindings = inventory
        .bindings
        .values()
        .filter(|b| {
            let wanted = if removed {
                matches!(b.status.as_str(), "orphaned" | "left_on_device")
            } else {
                !matches!(b.status.as_str(), "removed" | "orphaned" | "left_on_device")
            };
            // Automatic device setup makes the new device's own setup bindings.
            let setup = b.origin == Some(crate::bindings::Origin::DeviceSetup);
            b.network_id == network && wanted && !setup && involves(b, &ids)
        })
        .map(|b| b.id)
        .collect();
    let scenes = inventory
        .scenes
        .values()
        .filter(|s| {
            let referenced = if removed {
                s.execution == "device"
                    && s.pending_removals
                        .iter()
                        .chain(&s.left_on_devices)
                        .any(|v| ids.contains(&v.component_id))
            } else {
                s.targets.iter().any(|v| ids.contains(&v.component_id))
            };
            s.network_id == network && s.status != "removed" && referenced
        })
        .map(|s| s.id)
        .collect();
    Plan {
        removed,
        same_network: network == new.network_id,
        groups,
        bindings,
        scenes,
    }
}

/// Everything a step needs from the current records.
pub struct Context<'a> {
    pub inventory: &'a Inventory,
    pub old: &'a Resource,
    pub new: &'a Resource,
    pub removed: bool,
    pub map: &'a BTreeMap<Uuid, Uuid>,
    /// The replaced device is a current record that last answered.
    pub old_reachable: bool,
}
/// What a step needs now.
pub enum Step {
    /// Nothing to send: already in place, nothing left, or impossible as recorded.
    Settled {
        status: &'static str,
        reason: &'static str,
    },
    /// Run this shared operation. `watch` lists the components whose outcomes decide the
    /// step; `device` is the device that has to answer.
    Submit {
        target: Target,
        action: &'static str,
        arguments: Value,
        watch: Vec<Uuid>,
        device: Option<Uuid>,
    },
}
fn settled(status: &'static str, reason: &'static str) -> Step {
    Step::Settled { status, reason }
}
fn target(kind: &str, id: Uuid) -> Target {
    Target {
        kind: kind.into(),
        id: id.to_string(),
    }
}
/// The device holding a component, current or removed.
fn owner(inventory: &Inventory, component: Uuid) -> Option<Uuid> {
    inventory
        .resources_with_removed()
        .find(|r| r.components.iter().any(|c| c.id == component))
        .map(|r| r.id)
}
/// Judge one step against the current records. Steps re-plan on every attempt, so a
/// retry only sends what is still missing.
pub fn step(context: &Context, item: Item) -> Step {
    match item.kind {
        Kind::Group => group(context, item.id),
        Kind::GroupCleanup => group_cleanup(context, item.id),
        Kind::Binding => binding(context, item.id),
        Kind::BindingCleanup => binding_cleanup(context, item.id),
        Kind::Scene => scene(context, item.id),
    }
}
fn group(c: &Context, id: Uuid) -> Step {
    let Some(g) = c.inventory.groups.get(&id) else {
        return settled("skipped", "record_missing");
    };
    let listed = if c.removed {
        removed_entries(g).collect::<Vec<_>>()
    } else {
        g.members.iter().collect()
    };
    let wanted = listed
        .into_iter()
        .filter_map(|old| c.map.get(old).copied())
        .collect::<Vec<_>>();
    if wanted.is_empty() {
        return settled("skipped", "no_longer_used");
    }
    if wanted
        .iter()
        .all(|n| g.members.contains(n) && g.confirmed_members.contains(n))
    {
        return settled("done", "already_in_place");
    }
    // The replaced device stays a member until cleanup, so its device scenes stay valid.
    let mut members = g.members.clone();
    for n in &wanted {
        if !members.contains(n) {
            members.push(*n);
        }
    }
    if members.len() > 32 && !c.removed {
        // A full group swaps the members in place instead.
        members.clear();
        for member in &g.members {
            let id = c.map.get(member).copied().unwrap_or(*member);
            if !members.contains(&id) {
                members.push(id);
            }
        }
    }
    if members.len() > 32 {
        return settled("failed", "group_full");
    }
    Step::Submit {
        target: target("group", id),
        action: "group.members.set",
        arguments: json!({"members":members}),
        watch: wanted,
        device: Some(c.new.id),
    }
}
fn group_cleanup(c: &Context, id: Uuid) -> Step {
    let Some(g) = c.inventory.groups.get(&id) else {
        return settled("done", "nothing_left");
    };
    let olds = g
        .members
        .iter()
        .filter(|member| c.map.contains_key(*member))
        .copied()
        .collect::<Vec<_>>();
    if olds.is_empty() {
        return settled("done", "nothing_left");
    }
    if !c.old_reachable {
        return settled("left_for_cleanup", "old_device_unreachable");
    }
    // Membership changes wait for device scenes that still name the replaced device.
    let blocked = c.inventory.scenes.values().any(|s| {
        s.status != "removed"
            && s.group_id == Some(id)
            && s.targets
                .iter()
                .chain(&s.pending_removals)
                .any(|v| c.map.contains_key(&v.component_id))
    });
    if blocked {
        return settled("left_for_cleanup", "scene_cleanup_pending");
    }
    let members = g
        .members
        .iter()
        .filter(|member| !c.map.contains_key(*member))
        .copied()
        .collect::<Vec<_>>();
    Step::Submit {
        target: target("group", id),
        action: "group.members.set",
        arguments: json!({"members":members}),
        watch: olds,
        device: Some(c.old.id),
    }
}
fn binding(c: &Context, id: Uuid) -> Step {
    let found = c.inventory.bindings.get(&id);
    let Some(b) = found.filter(|b| b.status != "removed") else {
        return settled("skipped", "record_missing");
    };
    let source = c.map.get(&b.source).copied().unwrap_or(b.source);
    let destination = match destination_component(b).and_then(|d| c.map.get(&d)) {
        Some(new) => target("component", *new),
        None => b.destination.clone(),
    };
    if source == b.source && destination == b.destination {
        return settled("skipped", "no_longer_used");
    }
    let present = c.inventory.bindings.values().any(|x| {
        x.network_id == b.network_id
            && x.source == source
            && x.cluster == b.cluster
            && x.destination == destination
            && x.status == "confirmed"
    });
    if present {
        return settled("done", "already_in_place");
    }
    Step::Submit {
        target: target("network", b.network_id),
        action: "binding.set",
        arguments: json!({"source":source,"cluster":b.cluster,"destination":destination}),
        watch: vec![],
        device: owner(c.inventory, source),
    }
}
fn binding_cleanup(c: &Context, id: Uuid) -> Step {
    let found = c.inventory.bindings.get(&id);
    let Some(b) = found.filter(|b| b.status != "removed") else {
        return settled("done", "nothing_left");
    };
    // The source holds the binding table; the replaced device must answer for its own copy.
    if c.map.contains_key(&b.source) && !c.old_reachable {
        return settled("left_for_cleanup", "old_device_unreachable");
    }
    Step::Submit {
        target: target("binding", id),
        action: "binding.remove",
        arguments: json!({}),
        watch: vec![],
        device: owner(c.inventory, b.source),
    }
}
fn scene(c: &Context, id: Uuid) -> Step {
    let found = c.inventory.scenes.get(&id);
    let Some(s) = found.filter(|s| s.status != "removed") else {
        return settled("skipped", "record_missing");
    };
    let (values, wanted) = if c.removed {
        restored_values(c, s)
    } else {
        moved_values(c, s)
    };
    if wanted.is_empty() {
        return settled("done", "already_in_place");
    }
    let mut arguments = json!({"name":s.name,"execution":s.execution,"values":values});
    if s.execution == "device" {
        arguments["group_id"] = json!(s.group_id);
        arguments["zigbee_scene_id"] = json!(s.zigbee_scene_id);
    }
    Step::Submit {
        target: target("scene", id),
        action: "scene.store",
        arguments,
        watch: wanted,
        device: Some(c.new.id),
    }
}
/// Scene values with the replaced device's targets moved to the new components.
fn moved_values(c: &Context, s: &Scene) -> (Vec<Values>, Vec<Uuid>) {
    let mut values: Vec<Values> = vec![];
    let mut wanted = vec![];
    for t in &s.targets {
        let new = c.map.get(&t.component_id).copied();
        wanted.extend(new);
        let id = new.unwrap_or(t.component_id);
        if !values.iter().any(|v| v.component_id == id) {
            values.push(Values {
                component_id: id,
                values: t.values.clone(),
            });
        }
    }
    (values, wanted)
}
/// Scene values with the removed device's kept values added for the new components.
fn restored_values(c: &Context, s: &Scene) -> (Vec<Values>, Vec<Uuid>) {
    let mut values = s.targets.clone();
    let mut wanted = vec![];
    for kept in s.pending_removals.iter().chain(&s.left_on_devices) {
        if let Some(new) = c.map.get(&kept.component_id).copied()
            && !values.iter().any(|v| v.component_id == new)
        {
            values.push(Values {
                component_id: new,
                values: kept.values.clone(),
            });
            wanted.push(new);
        }
    }
    (values, wanted)
}

/// The step status a finished shared operation established for `watch`. Takeover steps
/// need confirmed evidence; a cleanup step that is not confirmed is left for cleanup.
pub fn evaluate(kind: Kind, watch: &[Uuid], op: Option<&Operation>) -> &'static str {
    let status = match op {
        None => "unknown",
        Some(op) if watch.is_empty() => match op.status.as_str() {
            "succeeded" => "done",
            "unknown" => "unknown",
            _ => "failed",
        },
        Some(op) => {
            let results = watch
                .iter()
                .map(|id| {
                    op.outcomes
                        .iter()
                        .find(|o| o["component_id"] == id.to_string())
                        .and_then(|o| o["status"].as_str())
                })
                .collect::<Vec<_>>();
            if results.iter().all(|s| *s == Some("confirmed")) {
                "done"
            } else if op.status == "unknown"
                || results
                    .iter()
                    .any(|s| matches!(s, Some("unconfirmed" | "unknown")))
            {
                "unknown"
            } else {
                "failed"
            }
        }
    };
    if kind.cleanup() && status != "done" {
        "left_for_cleanup"
    } else {
        status
    }
}
/// One step's entry in the replacement operation's outcomes.
pub fn outcome(item: Item, status: &str, reason: Option<&str>) -> Value {
    let phase = if item.kind.cleanup() {
        "cleanup"
    } else {
        "takeover"
    };
    let mut value = json!({"item":item.key(),"kind":item.kind.name(),"id":item.id,"phase":phase,"status":status});
    if let Some(reason) = reason {
        value["reason"] = json!(reason);
    }
    value
}
/// A restart or shutdown ended the attempt: the step in flight has no known outcome.
pub fn interrupted(op: &mut Operation) {
    for outcome in &mut op.outcomes {
        if outcome["status"] == "running" {
            outcome["status"] = json!("unknown");
            outcome["reason"] = json!("interrupted");
        }
    }
    op.error = Some(
        json!({"code":"interrupted","message":"the gateway stopped during the replacement; finished steps are kept and a retry continues with the rest"}),
    );
}

fn component_label(inventory: &Inventory, id: Uuid) -> Value {
    for r in inventory.resources_with_removed() {
        if let Some(c) = r.components.iter().find(|c| c.id == id) {
            return json!({"kind":"component","id":id,"device_id":r.id,"name":r.name,"component":c.key});
        }
    }
    json!({"kind":"component","id":id})
}
fn destination_label(inventory: &Inventory, destination: &Target) -> Value {
    let id = destination.id.parse::<Uuid>().ok();
    match (destination.kind.as_str(), id) {
        ("component", Some(id)) => component_label(inventory, id),
        ("group", Some(id)) => {
            let name = inventory.groups.get(&id).map(|g| g.name.as_str());
            json!({"kind":"group","id":id,"name":name})
        }
        ("network", Some(id)) => {
            let name = inventory.networks.get(&id).map(|n| n.name.as_str());
            json!({"kind":"network","id":id,"name":name})
        }
        _ => json!({"kind":destination.kind,"id":destination.id}),
    }
}
/// Another unfinished replacement already uses `candidate`.
fn busy(inventory: &Inventory, old: Uuid, candidate: Uuid) -> bool {
    inventory.replacements.contains_key(&candidate)
        || inventory
            .replacements
            .iter()
            .any(|(id, journal)| *id != old && journal.new == candidate)
}
/// The replacement view of `old`, computed on read: compatible devices within the
/// principal's grants and the records a replacement moves. An unfinished replacement
/// offers only its own new device.
pub fn view(inventory: &Inventory, policy: &Policy, old: &Resource, removed: bool) -> Value {
    let journal = inventory.replacements.get(&old.id);
    let mut candidates = inventory
        .resources
        .values()
        .filter(|r| {
            policy.resource(r)
                && incompatible(old, r).is_none()
                && journal.is_none_or(|j| j.new == r.id)
                && !busy(inventory, old.id, r.id)
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        let a_away = a.network_id != old.network_id;
        let b_away = b.network_id != old.network_id;
        a_away
            .cmp(&b_away)
            .then_with(|| a.name.cmp(&b.name))
            .then(a.id.cmp(&b.id))
    });
    let candidates = candidates
        .into_iter()
        .take(MAX_CANDIDATES)
        .map(|r| {
            let network = inventory
                .networks
                .get(&r.network_id)
                .map(|n| n.name.as_str());
            json!({"id":r.id,"name":r.name,"revision":r.revision,"network_id":r.network_id,"network_name":network,
                "same_network":r.network_id==old.network_id,"manufacturer":r.manufacturer,"model":r.model,
                "availability":r.availability,"battery":battery(r),"ieee":r.external_ids.ieee()})
        })
        .collect::<Vec<_>>();
    let records = plan(inventory, old, removed, old);
    let groups = records
        .groups
        .iter()
        .take(MAX_RECORDS)
        .filter_map(|id| inventory.groups.get(id))
        .map(|g| json!({"id":g.id,"name":g.name}))
        .collect::<Vec<_>>();
    let bindings = records
        .bindings
        .iter()
        .take(MAX_RECORDS)
        .filter_map(|id| inventory.bindings.get(id))
        .map(|b| {
            let source = component_label(inventory, b.source);
            let destination = destination_label(inventory, &b.destination);
            json!({"id":b.id,"cluster":b.cluster,"status":b.status,"source":source,"destination":destination})
        })
        .collect::<Vec<_>>();
    let scenes = records
        .scenes
        .iter()
        .take(MAX_RECORDS)
        .filter_map(|id| inventory.scenes.get(id))
        .map(|s| json!({"id":s.id,"name":s.name,"execution":s.execution}))
        .collect::<Vec<_>>();
    let name = journal.map_or(old.name.as_str(), |j| j.name.as_str());
    let network = inventory
        .networks
        .get(&old.network_id)
        .map(|n| n.name.as_str());
    json!({"resource_id":old.id,"name":old.name,"revision":old.revision,"removed":removed,
        "network_id":old.network_id,"network_name":network,
        "journal":journal.map(|j|json!({"replacement_id":j.new,"name":j.name,"started_at":j.started_at})),
        "settings":{"name":name,"replaced_name":replaced_name(name),"ha_exposure":journal.map_or(old.ha_exposure,|j|j.ha_exposure)},
        "records":{"groups":groups,"bindings":bindings,"scenes":scenes,"too_many":records.records()>MAX_RECORDS,
            "host_scenes_kept":!removed},
        "candidates":candidates})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(id: u128, network: u128, model: &str, keys: &[(&str, u8, &str)]) -> Resource {
        Resource {
            ha_exposure: HaExposure::Mqtt,
            id: Uuid::from_u128(id),
            network_id: Uuid::from_u128(network),
            revision: "1".into(),
            name: format!("Device {id}"),
            external_ids: crate::model::ExternalIds::ieee_only(&format!("0x{id:016x}")),
            components: keys
                .iter()
                .enumerate()
                .map(|(index, (key, endpoint, capability))| Component {
                    id: Uuid::from_u128(id * 100 + index as u128),
                    key: (*key).into(),
                    endpoint: *endpoint,
                    capabilities: vec![json!({"id":capability}).into()],
                })
                .collect(),
            availability: "online".into(),
            manufacturer: "Maker".into(),
            model: model.into(),
            profile_id: "standard.on_off".into(),
            interview: InterviewStatus::Complete,
            custom_name: false,
            left_at: None,
            availability_settings: None,
            joined_at: None,
        }
    }
    fn sent(step: Step) -> (Value, Vec<Uuid>) {
        match step {
            Step::Submit {
                target: _,
                action: _,
                arguments,
                watch,
                device: _,
            } => (arguments, watch),
            Step::Settled { .. } => panic!("expected radio work"),
        }
    }
    fn status(step: Step) -> &'static str {
        match step {
            Step::Settled { status, .. } => status,
            Step::Submit { .. } => "submit",
        }
    }
    fn group(id: u128, network: u128, members: Vec<Uuid>) -> Group {
        Group {
            id: Uuid::from_u128(id),
            network_id: Uuid::from_u128(network),
            name: "Kitchen".into(),
            revision: "1".into(),
            zigbee_group_id: 5,
            confirmed_members: members.clone(),
            members,
            pending_removals: vec![],
            observed_revision: Some("1".into()),
            status: "confirmed".into(),
            outcomes: vec![],
            left_on_devices: vec![],
            controller: None,
        }
    }

    #[test]
    fn only_the_same_model_with_the_same_components_is_compatible() {
        let switch = [("output", 1, "zeesm.switch")];
        let old = resource(1, 9, "Plug", &switch);
        assert_eq!(incompatible(&old, &old), Some("same_device"));
        assert_eq!(incompatible(&old, &resource(2, 9, "Plug", &switch)), None);
        // Another network is still compatible; only the plan differs.
        assert_eq!(incompatible(&old, &resource(2, 8, "Plug", &switch)), None);
        assert_eq!(
            incompatible(&old, &resource(2, 9, "Bulb", &switch)),
            Some("different_model")
        );
        let moved = resource(2, 9, "Plug", &[("output", 2, "zeesm.switch")]);
        assert_eq!(incompatible(&old, &moved), Some("different_features"));
        let renamed = resource(2, 9, "Plug", &[("light", 1, "zeesm.switch")]);
        assert_eq!(incompatible(&old, &renamed), Some("different_features"));
        let mut unresolved = resource(2, 9, "Plug", &switch);
        unresolved.profile_id = "unresolved".into();
        assert_eq!(incompatible(&old, &unresolved), Some("definition_required"));
        let mut left = resource(2, 9, "Plug", &switch);
        left.left_at = Some(now());
        assert_eq!(incompatible(&old, &left), Some("device_left"));
        let pair = components(&old, &resource(2, 9, "Plug", &switch));
        assert_eq!(pair[&Uuid::from_u128(100)], Uuid::from_u128(200));
    }

    #[test]
    fn replaced_names_stay_within_the_name_limit() {
        assert_eq!(replaced_name("Kitchen sensor"), "Kitchen sensor (replaced)");
        let long = "é".repeat(64);
        let name = replaced_name(&long);
        assert!(name.len() <= 128 && name.ends_with(" (replaced)"), "{name}");
    }

    #[test]
    fn groups_gain_the_new_member_first_and_lose_the_old_one_in_cleanup() {
        let switch = [("output", 1, "zeesm.switch")];
        let old = resource(1, 9, "Plug", &switch);
        let new = resource(2, 9, "Plug", &switch);
        let (o, n) = (Uuid::from_u128(100), Uuid::from_u128(200));
        let mut inventory = Inventory::default();
        inventory
            .groups
            .insert(Uuid::from_u128(7), group(7, 9, vec![o]));
        let records = plan(&inventory, &old, false, &new);
        assert_eq!(records.groups, vec![Uuid::from_u128(7)]);
        assert_eq!(records.takeover().len(), 1);
        assert_eq!(records.cleanup().len(), 1);
        let map = components(&old, &new);
        let context = Context {
            inventory: &inventory,
            old: &old,
            new: &new,
            removed: false,
            map: &map,
            old_reachable: true,
        };
        let (arguments, watch) = sent(step(&context, records.takeover()[0]));
        assert_eq!(arguments["members"], json!([o, n]));
        assert_eq!(watch, vec![n]);
        let (arguments, watch) = sent(step(&context, records.cleanup()[0]));
        assert_eq!(arguments["members"], json!([]));
        assert_eq!(watch, vec![o]);
        // Unreachable: the old copy is left for cleanup without radio work.
        let unreachable = Context {
            old_reachable: false,
            ..context
        };
        let cleanup = step(&unreachable, records.cleanup()[0]);
        assert_eq!(status(cleanup), "left_for_cleanup");
        // Another network keeps every record.
        let other = resource(3, 8, "Plug", &switch);
        let records = plan(&inventory, &old, false, &other);
        assert!(records.takeover().is_empty() && records.cleanup().is_empty());
        assert_eq!(records.records(), 1);
    }

    #[test]
    fn outcomes_need_confirmed_evidence_and_cleanup_never_blocks() {
        let n = Uuid::from_u128(200);
        let mut op = Operation {
            progress: None,
            operation_id: Uuid::from_u128(1),
            request_id: Uuid::from_u128(2),
            target: target("group", Uuid::from_u128(7)),
            action: "group.members.set".into(),
            status: "failed".into(),
            created_at: now(),
            updated_at: now(),
            deadline: now(),
            evidence: vec![],
            state_expectations: vec![],
            outcomes: vec![json!({"component_id":n,"status":"confirmed"})],
            result: None,
            error: None,
            principal_id: "admin".into(),
            request_hash: String::new(),
        };
        assert_eq!(evaluate(Kind::Group, &[n], Some(&op)), "done");
        op.outcomes = vec![json!({"component_id":n,"status":"unconfirmed"})];
        assert_eq!(evaluate(Kind::Group, &[n], Some(&op)), "unknown");
        assert_eq!(
            evaluate(Kind::GroupCleanup, &[n], Some(&op)),
            "left_for_cleanup"
        );
        op.outcomes.clear();
        assert_eq!(evaluate(Kind::Binding, &[], Some(&op)), "failed");
        assert_eq!(evaluate(Kind::Binding, &[], None), "unknown");
        op.outcomes = vec![json!({"item":"binding:x","status":"running"})];
        interrupted(&mut op);
        assert_eq!(op.outcomes[0]["status"], "unknown");
        assert_eq!(op.error.as_ref().unwrap()["code"], "interrupted");
        assert_eq!(Kind::parse("group_cleanup"), Some(Kind::GroupCleanup));
    }
}
