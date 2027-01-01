//! Saved networks: a network that is not running keeps its settings and records on disk only.
//! Saving splits every inventory entry the network owns into one stored part and moves its
//! configuration entry out of the configuration file; loading merges both back. While saved,
//! a network keeps no records in memory: lists and checks read its stored row when they need it.
use crate::{config::NetworkConfig, model::*, section::Section};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Networks one gateway holds in total, running or stopped, loaded or saved. Settings changes
/// that would add a network beyond it are refused.
pub const NETWORK_LIMIT: usize = 16;
/// Saved network rows storage accepts: a bound on stored rows, above [`NETWORK_LIMIT`] so a
/// store written by an earlier version, which allowed this many, still opens.
pub const LIMIT: usize = 1000;
/// Networks the configuration file may hold at once; every network fits.
pub const LOADED_LIMIT: usize = NETWORK_LIMIT;
/// A stopped network stays loaded this long after it was last needed, so Stop, edit and Start
/// do not save and load it in between.
pub const DELAY: std::time::Duration = std::time::Duration::from_secs(300);
/// [`DELAY`], which debug builds let tests shorten through `ZEESM_TEST_SAVE_AFTER_SECONDS`.
pub fn delay() -> std::time::Duration {
    #[cfg(debug_assertions)]
    if let Some(seconds) = std::env::var("ZEESM_TEST_SAVE_AFTER_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return std::time::Duration::from_secs(seconds);
    }
    DELAY
}

/// A saved network's settings: its configuration entry and its MQTT base-topic override,
/// which the configuration may only hold for configured networks. Connector exclusions and
/// credential grants keep naming the network in the configuration; unknown IDs are ignored.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub network: NetworkConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mqtt_base_topic: Option<String>,
}

/// One saved network as lists show it: its stored record marked saved, with its device count.
pub fn listed(mut record: Network, devices: usize) -> Network {
    record.saved = true;
    record.device_count = Some(devices);
    record
}

/// Move every key that `owned` selects out of `from`. An untouched section keeps its
/// generation, so storage does not rewrite it.
fn take<K: Ord + Clone, V: Clone>(
    from: &mut Section<BTreeMap<K, V>>,
    owned: impl Fn(&K, &V) -> bool,
) -> Section<BTreeMap<K, V>> {
    let keys = from
        .iter()
        .filter(|&(k, v)| owned(k, v))
        .map(|(k, _)| k.clone())
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return Section::default();
    }
    let mut taken = BTreeMap::new();
    for key in keys {
        if let Some(value) = from.remove(&key) {
            taken.insert(key, value);
        }
    }
    taken.into()
}
fn put<K: Ord + Clone, V: Clone>(
    into: &mut Section<BTreeMap<K, V>>,
    from: Section<BTreeMap<K, V>>,
) -> Result<()> {
    if from.is_empty() {
        return Ok(());
    }
    ensure!(
        from.keys().all(|k| !into.contains_key(k)),
        "saved network records collide with loaded records"
    );
    into.extend(from);
    Ok(())
}
/// [`take`] for a stamped section: the moved entries get fresh stamps where they land.
fn take_stamped<K: Ord + Clone, V: Clone>(
    from: &mut Section<crate::section::Stamped<K, V>>,
    owned: impl Fn(&K, &V) -> bool,
) -> Section<crate::section::Stamped<K, V>> {
    let keys = from
        .iter()
        .filter(|&(k, v)| owned(k, v))
        .map(|(k, _)| k.clone())
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return Section::default();
    }
    let mut taken = crate::section::Stamped::default();
    for key in keys {
        if let Some(value) = from.remove(&key) {
            taken.insert(key, value);
        }
    }
    taken.into()
}
/// [`put`] for a stamped section.
fn put_stamped<K: Ord + Clone, V: Clone>(
    into: &mut Section<crate::section::Stamped<K, V>>,
    from: Section<crate::section::Stamped<K, V>>,
) -> Result<()> {
    if from.is_empty() {
        return Ok(());
    }
    ensure!(
        from.keys().all(|k| !into.contains_key(k)),
        "saved network records collide with loaded records"
    );
    into.extend(from);
    Ok(())
}
/// The state key's component, when it names one.
fn state_owner(path: &str) -> Option<Uuid> {
    path.split_once('/').and_then(|(c, _)| c.parse().ok())
}

/// Every entry `network` owns, moved out of `inventory`, with the IDs of the network, its
/// devices, components, groups, bindings and scenes.
pub fn split(inventory: &mut Inventory, network: Uuid) -> (Inventory, BTreeSet<Uuid>) {
    let mut part = Inventory::default();
    let mut ids = inventory
        .resources_with_removed()
        .filter(|r| r.network_id == network)
        .flat_map(|r| std::iter::once(r.id).chain(r.components.iter().map(|c| c.id)))
        .collect::<BTreeSet<_>>();
    ids.insert(network);
    ids.extend(
        inventory
            .groups
            .values()
            .filter(|g| g.network_id == network)
            .map(|g| g.id)
            .chain(
                inventory
                    .removed_groups
                    .values()
                    .filter(|g| g.group.network_id == network)
                    .map(|g| g.group.id),
            )
            .chain(
                inventory
                    .bindings
                    .values()
                    .filter(|b| b.network_id == network)
                    .map(|b| b.id),
            )
            .chain(
                inventory
                    .scenes
                    .values()
                    .filter(|s| s.network_id == network)
                    .map(|s| s.id),
            ),
    );
    part.networks = take(&mut inventory.networks, |id, _| *id == network);
    part.topology = take_stamped(&mut inventory.topology, |id, _| *id == network);
    part.resources = take_stamped(&mut inventory.resources, |_, r| r.network_id == network);
    part.removed_resources = take_stamped(&mut inventory.removed_resources, |_, r| {
        r.resource.network_id == network
    });
    part.descriptors = take_stamped(&mut inventory.descriptors, |id, _| ids.contains(id));
    part.profile_assignments = take(&mut inventory.profile_assignments, |id, _| ids.contains(id));
    part.device_setup = take_stamped(&mut inventory.device_setup, |id, _| ids.contains(id));
    part.reportings = take_stamped(&mut inventory.reportings, |id, _| ids.contains(id));
    let paths = inventory
        .state
        .keys()
        .filter(|path| state_owner(path).is_some_and(|id| ids.contains(&id)))
        .cloned()
        .collect::<Vec<_>>();
    if !paths.is_empty() {
        let mut state = crate::section::Stamped::default();
        for path in paths {
            if let Some(value) = inventory.state.remove(&path) {
                state.insert(path, value);
            }
        }
        part.state = state.into();
    }
    part.groups = take_stamped(&mut inventory.groups, |_, g| g.network_id == network);
    part.removed_groups = take(&mut inventory.removed_groups, |_, g| {
        g.group.network_id == network
    });
    part.group_intents = take(&mut inventory.group_intents, |_, i| {
        i.group.network_id == network
    });
    part.bindings = take_stamped(&mut inventory.bindings, |_, b| b.network_id == network);
    part.binding_intents = take(&mut inventory.binding_intents, |_, i| {
        i.binding.network_id == network
    });
    part.scenes = take_stamped(&mut inventory.scenes, |_, s| s.network_id == network);
    part.scene_intents = take(&mut inventory.scene_intents, |_, i| {
        i.scene.network_id == network
    });
    part.replacements = take(&mut inventory.replacements, |old, journal| {
        ids.contains(old) || ids.contains(&journal.new)
    });
    // A saved network keeps its devices' firmware schedules; a window that passes while it
    // is saved is recorded as missed when it loads again.
    part.ota_schedules = take(&mut inventory.ota_schedules, |id, _| ids.contains(id));
    part.bridge_requests = take(&mut inventory.bridge_requests, |_, b| {
        b.request
            .target
            .id
            .parse::<Uuid>()
            .is_ok_and(|id| ids.contains(&id))
    });
    (part, ids)
}

/// Check that a stored part holds one network's records and nothing shared.
pub fn check(part: &Inventory, network: Uuid) -> Result<()> {
    ensure!(
        part.networks.len() == 1
            && part.networks.get(&network).is_some_and(|n| n.id == network)
            && part.topology.keys().all(|id| *id == network)
            && part
                .resources
                .iter()
                .all(|(id, r)| *id == r.id && r.network_id == network)
            && part.removed_resources.iter().all(|(id, r)| *id == r.id
                && *id == r.resource.id
                && r.resource.network_id == network)
            && part.groups.values().all(|g| g.network_id == network)
            && part
                .removed_groups
                .values()
                .all(|g| g.group.network_id == network)
            && part
                .group_intents
                .values()
                .all(|i| i.group.network_id == network)
            && part.bindings.values().all(|b| b.network_id == network)
            && part
                .binding_intents
                .values()
                .all(|i| i.binding.network_id == network)
            && part.scenes.values().all(|s| s.network_id == network)
            && part
                .scene_intents
                .values()
                .all(|i| i.scene.network_id == network)
            && part.catalog_revision.is_empty()
            && part.revoked_principals.is_empty()
            && part.managed_credentials.is_empty()
            && part.browser_password.is_none(),
        "saved network records are inconsistent; preserve data for recovery"
    );
    Ok(())
}

/// Merge a saved network's records back into the loaded inventory.
pub fn merge(inventory: &mut Inventory, part: Inventory, network: Uuid) -> Result<()> {
    check(&part, network)?;
    ensure!(
        part.resources
            .keys()
            .chain(part.removed_resources.keys())
            .all(|id| !inventory.resources.contains_key(id)
                && !inventory.removed_resources.contains_key(id)),
        "saved network records collide with loaded records"
    );
    let Inventory {
        networks,
        topology,
        resources,
        removed_resources,
        descriptors,
        profile_assignments,
        device_setup,
        reportings,
        state,
        groups,
        removed_groups,
        group_intents,
        bindings,
        binding_intents,
        scenes,
        scene_intents,
        replacements,
        bridge_requests,
        ota_schedules,
        ..
    } = part;
    ensure!(
        state.keys().all(|k| !inventory.state.contains_key(k)),
        "saved network records collide with loaded records"
    );
    put(&mut inventory.networks, networks)?;
    put_stamped(&mut inventory.topology, topology)?;
    put_stamped(&mut inventory.resources, resources)?;
    put_stamped(&mut inventory.removed_resources, removed_resources)?;
    put_stamped(&mut inventory.descriptors, descriptors)?;
    put(&mut inventory.profile_assignments, profile_assignments)?;
    put_stamped(&mut inventory.device_setup, device_setup)?;
    put_stamped(&mut inventory.reportings, reportings)?;
    if !state.is_empty() {
        inventory.state.extend(state);
    }
    put_stamped(&mut inventory.groups, groups)?;
    put(&mut inventory.removed_groups, removed_groups)?;
    put(&mut inventory.group_intents, group_intents)?;
    put_stamped(&mut inventory.bindings, bindings)?;
    put(&mut inventory.binding_intents, binding_intents)?;
    put_stamped(&mut inventory.scenes, scenes)?;
    put(&mut inventory.scene_intents, scene_intents)?;
    put(&mut inventory.replacements, replacements)?;
    put(&mut inventory.bridge_requests, bridge_requests)?;
    put(&mut inventory.ota_schedules, ota_schedules)?;
    Ok(())
}

/// Whether `r` is a current record of the device with IEEE address `ieee`, which has just
/// joined another network. A Zigbee device belongs to one network at a time, so the record
/// is then left. A Green Power device can be commissioned to several sinks at once and stays.
pub fn joined_elsewhere(r: &Resource, ieee: &str) -> bool {
    r.left_at.is_none()
        && r.profile_id != crate::profiles::GREEN_POWER_PROFILE
        && r.external_ids
            .ieee()
            .is_some_and(|v| v.eq_ignore_ascii_case(ieee))
}
/// Mark a device record as left at `at`: unavailable, with a new revision.
pub fn leave(r: &mut Resource, at: &str) {
    r.left_at = Some(at.to_owned());
    r.availability = "unavailable".into();
    r.revision = (r.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
}
/// Mark the records in a saved part of the device with IEEE address `ieee`, which joined
/// another network, as left at `at`; returns them as changed.
pub fn depart(part: &mut Inventory, ieee: &str, at: &str) -> Vec<Resource> {
    let ids = part
        .resources
        .values()
        .filter(|r| joined_elsewhere(r, ieee))
        .map(|r| r.id)
        .collect::<Vec<_>>();
    ids.into_iter()
        .filter_map(|id| {
            let r = part.resources.get_mut(&id)?;
            leave(r, at);
            Some(r.clone())
        })
        .collect()
}

/// Device records of a part (active and removed), whose battery history stays while saved.
pub fn devices(part: &Inventory) -> Vec<Uuid> {
    part.resources
        .keys()
        .chain(part.removed_resources.keys())
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn network(id: Uuid) -> Network {
        let config: NetworkConfig = serde_json::from_value(json!({
            "id": id, "name": "Saved", "mode": "attach", "autostart": false
        }))
        .unwrap();
        Network::configured(&config)
    }
    fn resource(id: Uuid, network: Uuid, component: Uuid) -> Resource {
        serde_json::from_value(json!({
            "id": id, "network_id": network, "revision": "1", "name": "Lamp",
            "external_ids": {"ieee": "0x0011223344556677"},
            "components": [{"id": component, "key": "light", "endpoint": 1, "capabilities": []}],
            "availability": "unavailable", "manufacturer": "M", "model": "X", "profile_id": "p"
        }))
        .unwrap()
    }

    #[test]
    fn split_and_merge_move_only_one_networks_records() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let (lamp, other) = (Uuid::new_v4(), Uuid::new_v4());
        let (light, other_light) = (Uuid::new_v4(), Uuid::new_v4());
        let mut inventory = Inventory::default();
        inventory.networks.insert(a, network(a));
        inventory.networks.insert(b, network(b));
        inventory.resources.insert(lamp, resource(lamp, a, light));
        inventory
            .resources
            .insert(other, resource(other, b, other_light));
        inventory.profile_assignments.insert(lamp, "p".into());
        let observation = Observation {
            value: json!(true),
            quality: "reported".into(),
            observed_at: None,
            source: "radio".into(),
            revision: 1,
            stale: true,
        };
        inventory
            .state
            .insert(format!("{light}/on"), observation.clone());
        inventory
            .state
            .insert(format!("{other_light}/on"), observation);
        let before = serde_json::to_value(&inventory).unwrap();
        let untouched = inventory.groups.generation();
        let (part, ids) = split(&mut inventory, a);
        assert!(ids.contains(&lamp) && ids.contains(&light) && !ids.contains(&other));
        assert_eq!(
            inventory.groups.generation(),
            untouched,
            "a section without the network's records is not rewritten"
        );
        assert_eq!(inventory.networks.len(), 1);
        assert_eq!(inventory.resources.len(), 1);
        assert_eq!(inventory.state.len(), 1);
        assert!(inventory.profile_assignments.is_empty());
        check(&part, a).unwrap();
        assert!(check(&part, b).is_err());
        let stored = serde_json::to_string(&part).unwrap();
        let part: Inventory = serde_json::from_str(&stored).unwrap();
        assert_eq!(devices(&part), vec![lamp]);
        merge(&mut inventory, part.clone(), a).unwrap();
        assert_eq!(serde_json::to_value(&inventory).unwrap(), before);
        assert!(
            merge(&mut inventory, part, a).is_err(),
            "records already loaded are never duplicated"
        );
    }
    #[test]
    fn a_device_that_joined_elsewhere_leaves_the_saved_part_once() {
        let a = Uuid::new_v4();
        let (lamp, switch, button) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut part = Inventory::default();
        part.networks.insert(a, network(a));
        part.resources
            .insert(lamp, resource(lamp, a, Uuid::new_v4()));
        let mut other = resource(switch, a, Uuid::new_v4());
        other.external_ids = crate::model::ExternalIds::ieee_only("0x0011223344556688");
        part.resources.insert(switch, other);
        let mut gpd = resource(button, a, Uuid::new_v4());
        gpd.profile_id = crate::profiles::GREEN_POWER_PROFILE.into();
        part.resources.insert(button, gpd);
        let left = depart(&mut part, "0X0011223344556677", "2026-10-08T12:00:00Z");
        assert_eq!(
            left.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![lamp],
            "only that address's Zigbee record leaves; a Green Power record with it stays"
        );
        let lamp = &part.resources[&lamp];
        assert_eq!(lamp.left_at.as_deref(), Some("2026-10-08T12:00:00Z"));
        assert_eq!(lamp.availability, "unavailable");
        assert_eq!(lamp.revision, "2");
        assert!(part.resources[&switch].left_at.is_none());
        assert!(part.resources[&button].left_at.is_none());
        assert!(
            depart(&mut part, "0x0011223344556677", "2026-10-08T13:00:00Z").is_empty(),
            "a record that already left keeps its departure"
        );
        check(&part, a).unwrap();
    }
}
