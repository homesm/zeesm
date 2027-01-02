//! Reconciliation of one device against the records: the group memberships, bindings and
//! device scenes it should hold. The plan is computed from the current inventory on demand;
//! the device answers each entry with what it held and whether a re-applied entry was
//! confirmed by readback; [`apply`] turns that evidence into record states. Nothing here
//! keeps runtime state.
use crate::{model::*, scenes::Values};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub const ACTION: &str = "device.reconcile";
/// Entries one reconciliation checks; a device with more records is checked again for the
/// rest by the next one.
pub const MAX_ENTRIES: usize = 64;

/// The device's components and its network.
fn device(inventory: &Inventory, id: Uuid) -> Option<(&Resource, BTreeSet<Uuid>)> {
    let r = inventory.resources.get(&id)?;
    Some((r, r.components.iter().map(|c| c.id).collect()))
}
fn endpoint_of(r: &Resource, component: Uuid) -> Option<u8> {
    r.components
        .iter()
        .find(|c| c.id == component)
        .map(|c| c.endpoint)
}
fn binding_destination(inventory: &Inventory, b: &crate::bindings::Binding) -> Option<Value> {
    let id = b.destination.id.parse::<Uuid>().ok()?;
    match b.destination.kind.as_str() {
        "component" => inventory.resources_with_removed().find_map(|r| {
            let c = r.components.iter().find(|c| c.id == id)?;
            Some(json!({"kind":"device","ieee":r.external_ids.ieee(),"endpoint":c.endpoint}))
        }),
        "network" => {
            let identity = inventory.networks.get(&id)?.coordinator_identity.as_ref()?;
            Some(json!({"kind":"device","ieee":identity.coordinator_ieee,"endpoint":1}))
        }
        "group" => {
            let g = inventory.groups.get(&id)?;
            Some(json!({"kind":"group","zigbee_group_id":g.zigbee_group_id}))
        }
        _ => None,
    }
}

/// The wire plan for one device: `groups`, `bindings` and `scenes` entries, each with the
/// record revision it was planned from and whether the device should hold it (`present`).
/// Entries that need repair come first. `None` when the device has nothing to check.
pub fn plan(inventory: &Inventory, id: Uuid) -> Option<Value> {
    let (r, ids) = device(inventory, id)?;
    let ieee = r.external_ids.ieee();
    let busy_groups = inventory
        .group_intents
        .values()
        .map(|i| i.group.id)
        .collect::<BTreeSet<_>>();
    let busy_bindings = inventory
        .binding_intents
        .values()
        .map(|i| i.binding.id)
        .collect::<BTreeSet<_>>();
    let busy_scenes = inventory
        .scene_intents
        .values()
        .map(|i| i.scene.id)
        .collect::<BTreeSet<_>>();
    let mut entries: Vec<(bool, &'static str, Value)> = vec![];
    for g in inventory.groups.values() {
        if g.network_id != r.network_id || busy_groups.contains(&g.id) {
            continue;
        }
        let mut endpoints: BTreeMap<u8, (Vec<Uuid>, bool, bool)> = BTreeMap::new();
        for (component, present) in g
            .members
            .iter()
            .map(|c| (*c, true))
            .chain(g.pending_removals.iter().map(|c| (*c, false)))
        {
            if !ids.contains(&component) {
                continue;
            }
            let Some(endpoint) = endpoint_of(r, component) else {
                continue;
            };
            let entry = endpoints.entry(endpoint).or_default();
            entry.0.push(component);
            // One membership per endpoint: kept when any of its components is a member.
            entry.1 |= present;
            entry.2 |= !present || !g.confirmed_members.contains(&component);
        }
        for (endpoint, (components, present, repair)) in endpoints {
            entries.push((repair || g.status == "drifted", "groups", json!({"group_id":g.id,"revision":g.revision,
                "zigbee_group_id":g.zigbee_group_id,"ieee":ieee,"endpoint":endpoint,"component_ids":components,"present":present})));
        }
    }
    for b in inventory.bindings.values() {
        if !ids.contains(&b.source) || busy_bindings.contains(&b.id) {
            continue;
        }
        let Some(present) = b.wanted() else {
            continue;
        };
        let (Some(endpoint), Some(destination)) =
            (endpoint_of(r, b.source), binding_destination(inventory, b))
        else {
            continue;
        };
        entries.push((b.status != "confirmed", "bindings", json!({"binding_id":b.id,"revision":b.revision,
            "source":{"ieee":ieee,"endpoint":endpoint},"cluster":b.cluster,"destination":destination,"present":present})));
    }
    for s in inventory.scenes.values() {
        if s.execution != "device" || s.status == "removed" || busy_scenes.contains(&s.id) {
            continue;
        }
        let Some(group) = s.group_id.and_then(|g| inventory.groups.get(&g)) else {
            continue;
        };
        let member = |v: &Values| {
            endpoint_of(r, v.component_id).map(|endpoint| json!({"component_id":v.component_id,"ieee":ieee,"endpoint":endpoint,"values":v.values}))
        };
        let members = s.targets.iter().filter_map(member).collect::<Vec<_>>();
        let removals = s
            .pending_removals
            .iter()
            .filter_map(member)
            .collect::<Vec<_>>();
        let Ok((members, removals)) = crate::scene_values::coalesce(members, removals) else {
            continue;
        };
        let confirmed = |component: &Value| {
            s.outcomes
                .iter()
                .any(|o| o["component_id"] == *component && o["status"] == "confirmed")
        };
        for (entry, present) in members
            .into_iter()
            .map(|m| (m, true))
            .chain(removals.into_iter().map(|m| (m, false)))
        {
            let ids = entry["component_ids"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let repair = !present || !ids.iter().all(confirmed) || s.status == "drifted";
            entries.push((repair, "scenes", json!({"scene_id":s.id,"revision":s.revision,"zigbee_group_id":group.zigbee_group_id,
                "zigbee_scene_id":s.zigbee_scene_id,"ieee":ieee,"endpoint":entry["endpoint"],"component_ids":ids,
                "values":present.then(|| entry["values"].clone()),"present":present})));
        }
    }
    if entries.is_empty() {
        return None;
    }
    // Entries that need repair first; a stable order otherwise.
    entries.sort_by_key(|(repair, _, _)| !*repair);
    let truncated = entries.len() > MAX_ENTRIES;
    let mut plan = json!({"groups":[],"bindings":[],"scenes":[],"truncated":truncated});
    for (_, kind, entry) in entries.into_iter().take(MAX_ENTRIES) {
        plan[kind].as_array_mut().unwrap().push(entry);
    }
    Some(plan)
}
/// The device holds records reconciliation checks.
pub fn has_records(inventory: &Inventory, id: Uuid) -> bool {
    plan(inventory, id).is_some()
}
/// Records a plan names, by kind.
pub fn records(plan: &Value) -> (BTreeSet<Uuid>, BTreeSet<Uuid>, BTreeSet<Uuid>) {
    let ids = |kind: &str, key: &str| {
        plan[kind]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e[key].as_str().and_then(|v| v.parse().ok()))
            .collect::<BTreeSet<Uuid>>()
    };
    (
        ids("groups", "group_id"),
        ids("bindings", "binding_id"),
        ids("scenes", "scene_id"),
    )
}
/// Mark the plan's records that were drifted or failed as being re-applied.
pub fn reapplying(inventory: &mut Inventory, plan: &Value) {
    let (groups, bindings, scenes) = records(plan);
    for id in groups {
        if let Some(g) = inventory.groups.get_mut(&id)
            && matches!(g.status.as_str(), "drifted" | "failed")
        {
            g.status = "reapplying".into();
        }
    }
    for id in bindings {
        if let Some(b) = inventory.bindings.get_mut(&id)
            && matches!(b.status.as_str(), "drifted" | "failed")
        {
            b.status = "reapplying".into();
        }
    }
    for id in scenes {
        if let Some(s) = inventory.scenes.get_mut(&id)
            && matches!(s.status.as_str(), "drifted" | "failed")
        {
            s.status = "reapplying".into();
        }
    }
}
/// Records still being re-applied once their reconciliation ended without an outcome: they
/// stay drifted, or failed once `give_up`.
pub fn unresolved(inventory: &mut Inventory, plan: &Value, give_up: bool) -> Vec<(String, Uuid)> {
    let status = if give_up { "failed" } else { "drifted" };
    let (groups, bindings, scenes) = records(plan);
    let mut changed = vec![];
    for id in groups {
        if let Some(g) = inventory.groups.get_mut(&id)
            && matches!(g.status.as_str(), "reapplying" | "drifted")
        {
            g.status = status.into();
            changed.push(("group".to_owned(), id));
        }
    }
    for id in bindings {
        if let Some(b) = inventory.bindings.get_mut(&id)
            && matches!(b.status.as_str(), "reapplying" | "drifted")
        {
            b.status = status.into();
            changed.push(("binding".to_owned(), id));
        }
    }
    for id in scenes {
        if let Some(s) = inventory.scenes.get_mut(&id)
            && matches!(s.status.as_str(), "reapplying" | "drifted")
        {
            s.status = status.into();
            changed.push(("scene".to_owned(), id));
        }
    }
    changed
}
const STATUSES: [&str; 4] = ["confirmed", "reapplied", "failed", "unknown"];
fn good(status: &str) -> bool {
    matches!(status, "confirmed" | "reapplied")
}
/// What a finished reconciliation established.
pub struct Applied {
    /// One outcome per entry: `kind`, record `id`, `endpoint`, `status` and `evidence`.
    pub outcomes: Vec<Value>,
    /// Every entry ended confirmed or re-applied.
    pub complete: bool,
    /// Some entry has no known outcome.
    pub uncertain: bool,
    pub groups: BTreeSet<Uuid>,
    pub bindings: BTreeSet<Uuid>,
    pub scenes: BTreeSet<Uuid>,
}
/// Check the device's answer against the plan, then record its evidence. Records changed
/// since the plan was made keep their newer state; the outcome still reports the answer.
pub fn apply(inventory: &mut Inventory, plan: &Value, result: &Value) -> ApiResult<Applied> {
    let mut applied = Applied {
        outcomes: vec![],
        complete: true,
        uncertain: false,
        groups: BTreeSet::new(),
        bindings: BTreeSet::new(),
        scenes: BTreeSet::new(),
    };
    // Scenes being repaired that the device did not answer for.
    let mut unanswered = BTreeSet::new();
    for (kind, key) in [
        ("groups", "group_id"),
        ("bindings", "binding_id"),
        ("scenes", "scene_id"),
    ] {
        let asked = plan[kind].as_array().map_or(&[][..], Vec::as_slice);
        let answered = result[kind].as_array().map_or(&[][..], Vec::as_slice);
        if asked.len() != answered.len() {
            return Err(ApiError::invalid("incomplete reconciliation results"));
        }
        for (entry, answer) in asked.iter().zip(answered) {
            let status = answer["status"].as_str().unwrap_or("");
            if answer[key] != entry[key]
                || (kind != "bindings" && answer["endpoint"] != entry["endpoint"])
                || !STATUSES.contains(&status)
            {
                return Err(ApiError::invalid("unexpected reconciliation result"));
            }
            applied.complete &= good(status);
            applied.uncertain |= status == "unknown";
            let id = entry[key]
                .as_str()
                .and_then(|v| v.parse::<Uuid>().ok())
                .ok_or_else(|| ApiError::invalid("invalid reconciliation entry"))?;
            let kind_name = &kind[..kind.len() - 1];
            applied.outcomes.push(
                json!({"kind":kind_name,"id":id,"endpoint":entry["endpoint"],
                "present":entry["present"],"status":status,"evidence":answer["evidence"]}),
            );
            let fresh = |revision: &str| entry["revision"] == revision;
            let components = entry["component_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().and_then(|v| v.parse::<Uuid>().ok()))
                .collect::<Vec<_>>();
            let present = entry["present"] == true;
            match kind {
                "groups" => {
                    let Some(g) = inventory.groups.get_mut(&id).filter(|g| fresh(&g.revision))
                    else {
                        continue;
                    };
                    if present && good(status) {
                        for c in &components {
                            if !g.confirmed_members.contains(c) {
                                g.confirmed_members.push(*c);
                            }
                        }
                    } else if present && status == "failed" {
                        g.confirmed_members.retain(|c| !components.contains(c));
                    } else if !present && good(status) {
                        g.pending_removals.retain(|c| !components.contains(c));
                        g.confirmed_members.retain(|c| !components.contains(c));
                    }
                    applied.groups.insert(id);
                }
                "bindings" => {
                    let Some(b) = inventory
                        .bindings
                        .get_mut(&id)
                        .filter(|b| fresh(&b.revision))
                    else {
                        continue;
                    };
                    if present && good(status) {
                        b.status = "confirmed".into();
                        b.observed_revision = Some(b.revision.clone());
                    } else if present && (status == "failed" || b.status == "reapplying") {
                        // The device lacks it, or was being repaired and did not answer.
                        b.status = "drifted".into();
                        b.observed_revision = None;
                    } else if !present && good(status) {
                        b.status = "removed".into();
                        b.observed_revision = None;
                        b.removed_at = Some(now());
                    }
                    applied.bindings.insert(id);
                }
                _ => {
                    let Some(s) = inventory.scenes.get_mut(&id).filter(|s| fresh(&s.revision))
                    else {
                        continue;
                    };
                    if status == "unknown" && s.status == "reapplying" {
                        unanswered.insert(id);
                    }
                    // A stored entry replaces its endpoint's old values, so a removal on that
                    // endpoint is done once the entry is confirmed.
                    if good(status) {
                        s.pending_removals
                            .retain(|v| !components.contains(&v.component_id));
                    }
                    // An unanswered check keeps the earlier evidence.
                    if present && status != "unknown" {
                        let label = if good(status) { "confirmed" } else { status };
                        s.outcomes.retain(|o| {
                            !components
                                .iter()
                                .any(|c| o["component_id"] == c.to_string())
                        });
                        for c in &components {
                            s.outcomes.push(json!({"component_id":c,"status":label,"evidence":answer["evidence"]}));
                        }
                    }
                    applied.scenes.insert(id);
                }
            }
        }
    }
    // Each touched record's state follows from all its evidence, not only this answer.
    for id in &applied.groups {
        if let Some(g) = inventory.groups.get_mut(id) {
            let settled = g.pending_removals.is_empty()
                && g.members.iter().all(|m| g.confirmed_members.contains(m));
            g.observed_revision = settled.then(|| g.revision.clone());
            g.status = if settled {
                "confirmed"
            } else if g.members.iter().all(|m| g.confirmed_members.contains(m)) {
                "unconfirmed"
            } else {
                "drifted"
            }
            .into();
        }
    }
    for id in &applied.scenes {
        if let Some(s) = inventory.scenes.get_mut(id) {
            let stored = s.targets.iter().all(|t| {
                s.outcomes.iter().any(|o| {
                    o["component_id"] == t.component_id.to_string() && o["status"] == "confirmed"
                })
            });
            if s.targets.is_empty() && s.pending_removals.is_empty() {
                s.status = "removed".into();
                s.removed_at = Some(now());
            } else if unanswered.contains(id) {
                s.status = "drifted".into();
                s.observed_revision = None;
            } else if stored && s.pending_removals.is_empty() {
                s.status = "confirmed".into();
                s.observed_revision = Some(s.revision.clone());
            } else if stored {
                s.status = "partial".into();
            } else {
                s.status = "drifted".into();
                s.observed_revision = None;
            }
        }
    }
    if result["truncated"] == true || plan["truncated"] == true {
        applied.complete = false;
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bindings::Binding, scenes::Scene};

    fn resource(id: u128, network: Uuid) -> Resource {
        Resource {
            ha_exposure: HaExposure::Mqtt,
            id: Uuid::from_u128(id),
            network_id: network,
            revision: "1".into(),
            name: format!("Light {id}"),
            external_ids: crate::model::ExternalIds::ieee_only(&format!("0x{id:016x}")),
            components: vec![
                Component {
                    id: Uuid::from_u128(id * 100),
                    key: "output".into(),
                    endpoint: 1,
                    capabilities: vec![json!({"id":"zeesm.switch"}).into()],
                },
                Component {
                    id: Uuid::from_u128(id * 100 + 1),
                    key: "level".into(),
                    endpoint: 1,
                    capabilities: vec![json!({"id":"zeesm.level"}).into()],
                },
            ],
            availability: "online".into(),
            manufacturer: "Maker".into(),
            model: "Bulb".into(),
            profile_id: "standard.light".into(),
            interview: InterviewStatus::Complete,
            custom_name: false,
            left_at: None,
            availability_settings: None,
            joined_at: None,
        }
    }
    fn inventory() -> (Inventory, Uuid) {
        let network = Uuid::from_u128(9);
        let mut inventory = Inventory::default();
        for id in [1, 2] {
            inventory
                .resources
                .insert(Uuid::from_u128(id), resource(id, network));
        }
        let (a, b) = (Uuid::from_u128(100), Uuid::from_u128(200));
        inventory.groups.insert(
            Uuid::from_u128(7),
            Group {
                id: Uuid::from_u128(7),
                network_id: network,
                name: "Hall".into(),
                revision: "3".into(),
                zigbee_group_id: 7,
                members: vec![a, b],
                pending_removals: vec![],
                confirmed_members: vec![a, b],
                observed_revision: Some("3".into()),
                status: "confirmed".into(),
                outcomes: vec![],
                left_on_devices: vec![],
                controller: None,
            },
        );
        inventory.bindings.insert(
            Uuid::from_u128(8),
            Binding {
                id: Uuid::from_u128(8),
                network_id: network,
                revision: "2".into(),
                source: a,
                cluster: 6,
                destination: Target {
                    kind: "component".into(),
                    id: b.to_string(),
                },
                observed_revision: Some("2".into()),
                status: "confirmed".into(),
                removed_at: None,
                origin: None,
                removing: false,
            },
        );
        inventory.scenes.insert(
            Uuid::from_u128(10),
            Scene {
                id: Uuid::from_u128(10),
                network_id: network,
                name: "Evening".into(),
                revision: "4".into(),
                execution: "device".into(),
                group_id: Some(Uuid::from_u128(7)),
                zigbee_scene_id: Some(2),
                targets: vec![
                    Values {
                        component_id: a,
                        values: [("on".to_owned(), json!(true))].into(),
                    },
                    Values {
                        component_id: Uuid::from_u128(101),
                        values: [("level".to_owned(), json!(90))].into(),
                    },
                ],
                pending_removals: vec![],
                left_on_devices: vec![],
                target_revisions: BTreeMap::new(),
                observed_revision: Some("4".into()),
                status: "confirmed".into(),
                removed_at: None,
                outcomes: vec![
                    json!({"component_id":a,"status":"confirmed"}),
                    json!({"component_id":Uuid::from_u128(101),"status":"confirmed"}),
                ],
            },
        );
        (inventory, network)
    }

    #[test]
    fn a_plan_names_one_entry_per_endpoint_and_puts_repairs_first() {
        let (mut inventory, _) = inventory();
        let plan = plan(&inventory, Uuid::from_u128(1)).unwrap();
        assert_eq!(plan["groups"].as_array().unwrap().len(), 1);
        assert_eq!(plan["groups"][0]["present"], true);
        assert_eq!(
            plan["bindings"][0]["destination"]["ieee"],
            "0x0000000000000002"
        );
        // The two scene values of endpoint 1 travel as one stored entry.
        let scene = &plan["scenes"][0];
        assert_eq!(scene["values"], json!({"on":true,"level":90}));
        assert_eq!(scene["component_ids"].as_array().unwrap().len(), 2);
        // The other device holds only its membership; nothing of the first device.
        let other = super::plan(&inventory, Uuid::from_u128(2)).unwrap();
        assert!(other["bindings"].as_array().unwrap().is_empty());
        assert_eq!(
            other["groups"][0]["component_ids"],
            json!([Uuid::from_u128(200)])
        );
        // A pending removal is planned as absent and ahead of confirmed entries.
        let g = inventory.groups.get_mut(&Uuid::from_u128(7)).unwrap();
        g.members.retain(|m| *m != Uuid::from_u128(100));
        g.pending_removals.push(Uuid::from_u128(100));
        let plan = super::plan(&inventory, Uuid::from_u128(1)).unwrap();
        assert_eq!(plan["groups"][0]["present"], false);
        // Records with pending work are left to it.
        let pending = inventory.groups[&Uuid::from_u128(7)].clone();
        inventory.group_intents.insert(
            Uuid::from_u128(99),
            crate::groups::Intent {
                group: pending,
                action: "group.read".into(),
                wire_arguments: json!({}),
                expected_revision: "3".into(),
            },
        );
        let plan = super::plan(&inventory, Uuid::from_u128(1)).unwrap();
        assert!(plan["groups"].as_array().unwrap().is_empty());
    }

    #[test]
    fn answers_restore_confirmed_state_and_report_what_stays_lost() {
        let (mut inventory, _) = inventory();
        let id = Uuid::from_u128(1);
        inventory
            .groups
            .get_mut(&Uuid::from_u128(7))
            .unwrap()
            .status = "drifted".into();
        inventory
            .scenes
            .get_mut(&Uuid::from_u128(10))
            .unwrap()
            .status = "drifted".into();
        inventory
            .groups
            .get_mut(&Uuid::from_u128(7))
            .unwrap()
            .confirmed_members
            .retain(|m| *m != Uuid::from_u128(100));
        let plan = plan(&inventory, id).unwrap();
        reapplying(&mut inventory, &plan);
        assert_eq!(inventory.groups[&Uuid::from_u128(7)].status, "reapplying");
        let answer = |plan: &Value, status: &[&str; 3]| {
            let mut result = json!({});
            for (index, (kind, key)) in [
                ("groups", "group_id"),
                ("bindings", "binding_id"),
                ("scenes", "scene_id"),
            ]
            .into_iter()
            .enumerate()
            {
                result[kind] = json!(
                    plan[kind]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|e| json!({key:e[key],
                    "endpoint":e["endpoint"],"status":status[index],"evidence":"readback"}))
                        .collect::<Vec<_>>()
                );
            }
            result
        };
        let applied = apply(
            &mut inventory,
            &plan,
            &answer(&plan, &["reapplied", "failed", "unknown"]),
        )
        .unwrap();
        assert!(!applied.complete && applied.uncertain);
        let g = &inventory.groups[&Uuid::from_u128(7)];
        assert_eq!(g.status, "confirmed");
        assert!(g.confirmed_members.contains(&Uuid::from_u128(100)));
        assert_eq!(inventory.bindings[&Uuid::from_u128(8)].status, "drifted");
        assert_eq!(inventory.scenes[&Uuid::from_u128(10)].status, "drifted");
        // A wrong record in the answer is refused before anything changes.
        let mut wrong = answer(&plan, &["confirmed", "confirmed", "confirmed"]);
        wrong["groups"][0]["group_id"] = json!(Uuid::from_u128(5));
        assert!(apply(&mut inventory, &plan, &wrong).is_err());
        // Without an answer the re-applied records stay drifted, then fail.
        let plan = super::plan(&inventory, id).unwrap();
        reapplying(&mut inventory, &plan);
        assert_eq!(inventory.bindings[&Uuid::from_u128(8)].status, "reapplying");
        unresolved(&mut inventory, &plan, false);
        assert_eq!(inventory.bindings[&Uuid::from_u128(8)].status, "drifted");
        unresolved(&mut inventory, &plan, true);
        assert_eq!(inventory.bindings[&Uuid::from_u128(8)].status, "failed");
        // A record changed since the plan keeps its newer state.
        let plan = super::plan(&inventory, id).unwrap();
        inventory
            .bindings
            .get_mut(&Uuid::from_u128(8))
            .unwrap()
            .revision = "3".into();
        apply(
            &mut inventory,
            &plan,
            &answer(&plan, &["confirmed", "confirmed", "confirmed"]),
        )
        .unwrap();
        assert_eq!(inventory.bindings[&Uuid::from_u128(8)].status, "failed");
        assert_eq!(inventory.scenes[&Uuid::from_u128(10)].status, "confirmed");
    }
}
