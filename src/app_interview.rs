//! What an interview changes beyond the descriptor: automatic names, setting a device up
//! again from scratch, and devices whose join interview failed. Those get an ordinary
//! resource without a descriptor so people can see them and retry the interview.
use super::*;

fn bump(revision: &mut String) {
    *revision = (revision.parse::<u64>().unwrap_or(0) + 1).to_string();
}

/// Longest resource name the rename action accepts, in bytes.
const NAME_BYTES: usize = 128;

/// Whether an interview that began at `began` began after the device left at `left_at`, to
/// the millisecond as zeesm records times: only such an interview tells of a return. A leave
/// time that cannot be read counts as before any interview, as every discovery once brought a
/// device that left back.
pub(super) fn began_after(left_at: &str, began: chrono::DateTime<chrono::Utc>) -> bool {
    match chrono::DateTime::parse_from_rfc3339(left_at) {
        Ok(left) => began.timestamp_millis() > left.timestamp_millis(),
        Err(_) => true,
    }
}

/// The name a device has until someone renames it: the catalog's vendor and description
/// when its identity matches a known device, otherwise the model it reports.
pub(super) fn automatic_name(d: &radio::Descriptor) -> String {
    if let Some(name) = crate::green_power::name(d) {
        return name;
    }
    let mut name = match crate::vendor::matching(&d.manufacturer, &d.model).and_then(|v| v.device) {
        Some(device) if !device.description.is_empty() => {
            format!("{} {}", device.vendor, device.description)
        }
        Some(device) => format!("{} {}", device.vendor, device.model),
        None => d.model.clone(),
    };
    if name.len() > NAME_BYTES {
        let mut end = NAME_BYTES;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
    }
    name
}

/// Whether `ieee` is the IEEE address of `network`'s own coordinator, which is never one of
/// its devices.
pub(super) fn coordinator(inventory: &Inventory, network: Uuid, ieee: &str) -> bool {
    inventory
        .networks
        .get(&network)
        .and_then(|n| n.coordinator_identity.as_ref())
        .is_some_and(|identity| identity.coordinator_ieee.eq_ignore_ascii_case(ieee))
}

/// Drop the device records, current and removed, that name their own network's coordinator
/// and have no components, and return their IDs. A host-stack map scan once recorded the
/// coordinator as an unidentified device; such a record has no components, so nothing refers
/// to it but its own descriptor, setup progress, profile choice and replacement journals.
pub(super) fn drop_coordinator_records(inventory: &mut Inventory) -> Vec<Uuid> {
    let names_coordinator = |r: &Resource| {
        r.components.is_empty()
            && r.external_ids
                .ieee()
                .is_some_and(|ieee| coordinator(inventory, r.network_id, ieee))
    };
    let current = inventory
        .resources
        .values()
        .filter(|r| names_coordinator(r))
        .map(|r| r.id)
        .collect::<Vec<_>>();
    let removed = inventory
        .removed_resources
        .values()
        .filter(|r| names_coordinator(&r.resource))
        .map(|r| r.id)
        .collect::<Vec<_>>();
    for id in &current {
        inventory.resources.remove(id);
        inventory.descriptors.remove(id);
        inventory.device_setup.remove(id);
        inventory.reportings.remove(id);
        inventory.profile_assignments.remove(id);
    }
    if !current.is_empty() {
        inventory
            .replacements
            .retain(|old, journal| !current.contains(old) && !current.contains(&journal.new));
    }
    for id in &removed {
        inventory.removed_resources.remove(id);
    }
    current.into_iter().chain(removed).collect()
}

/// The automatic name to give a device after an interview, or `None` to keep its name.
/// A name someone chose is never replaced; the placeholder, the previous model and the
/// previous automatic name are automatic.
pub(super) fn follow_name(
    resource: &Resource,
    previous: Option<&radio::Descriptor>,
    next: &radio::Descriptor,
) -> Option<String> {
    let automatic = !resource.custom_name
        && (resource.name == radio::UNIDENTIFIED_MODEL
            || resource.name == resource.model
            || previous.is_some_and(|p| resource.name == automatic_name(p)));
    let name = automatic_name(next);
    (automatic && name != resource.name).then_some(name)
}

impl Actor {
    /// Runs before a discovery is applied. Records that use a component the new definition
    /// drops are detached: their bindings are unbound (the record is dropped if the device
    /// does not confirm), and group members and scene targets are removed locally. A fresh
    /// rebuild (an explicit interview or a join) also retires automatic setup, so it runs
    /// again from the start. Returns the records people made that were removed.
    pub(super) async fn rebuild(&mut self, update: &Discovery, fresh: bool) -> Vec<Value> {
        let id = update.resource.id;
        let gone = &update.gone;
        if gone.is_empty() && !fresh {
            return vec![];
        }
        let Some(previous) = self.inventory.resources.get(&id).cloned() else {
            return vec![];
        };
        let key = |component: Uuid| {
            previous
                .components
                .iter()
                .find(|c| c.id == component)
                .map(|c| c.key.as_str())
        };
        let binds = |plan: Option<&Plan>, component: Uuid, cluster: u16| {
            key(component).is_some_and(|key| {
                plan.is_some_and(|p| {
                    p.profile.setup.iter().any(|step| {
                        matches!(step, crate::profiles::SetupStep::Bind { component, cluster: c }
                            if component == key && *c == cluster)
                    })
                })
            })
        };
        let old_plan = self.plans.get(&id);
        let busy = self
            .inventory
            .binding_intents
            .values()
            .map(|i| i.binding.id)
            .collect::<std::collections::BTreeSet<_>>();
        let (mut unbind, mut dropped, mut removed) = (vec![], vec![], vec![]);
        for b in self
            .inventory
            .bindings
            .values()
            .filter(|b| b.status != "removed" && !busy.contains(&b.id))
        {
            let destination = (b.destination.kind == "component")
                .then(|| b.destination.id.parse::<Uuid>().ok())
                .flatten();
            let automatic = previous.components.iter().any(|c| c.id == b.source)
                && crate::bindings::automatic(b, |component, cluster| {
                    binds(old_plan, component, cluster)
                        || binds(update.plan.as_ref(), component, cluster)
                });
            if gone.contains(&b.source) || destination.is_some_and(|d| gone.contains(&d)) {
                unbind.push(b.id);
                if !automatic {
                    removed.push(self.binding_label(b));
                }
            } else if fresh && automatic {
                // Setup binds a still-planned cluster again; anything else is unbound.
                if binds(update.plan.as_ref(), b.source, b.cluster) {
                    dropped.push(b.id);
                } else {
                    unbind.push(b.id);
                }
            }
        }
        for binding in unbind {
            let request = OperationRequest {
                request_id: Uuid::new_v4(),
                admit_before: (Utc::now() + Duration::seconds(30)).to_rfc3339(),
                target: Target {
                    kind: "binding".into(),
                    id: binding.to_string(),
                },
                action: "binding.remove".into(),
                arguments: json!({}),
                timeout_ms: 30_000,
                expected_revision: None,
                confirm_within_ms: None,
            };
            // The device just answered, so it is likely awake; without a radio path the
            // record alone is dropped.
            // Boxed: an unbind admission can complete locally and re-enter discovery handling.
            if let Err(error) = Box::pin(self.submit(super::setup::PRINCIPAL, request)).await {
                tracing::debug!(%binding, code = %error.code, "unbind not submitted; dropping the record");
                dropped.push(binding);
            }
        }
        let at = now();
        for binding in dropped {
            if let Some(b) = self.inventory.bindings.get_mut(&binding) {
                bump(&mut b.revision);
                b.status = "removed".into();
                b.observed_revision = None;
                b.removed_at = Some(at.clone());
                self.emit_binding(binding);
            }
        }
        if gone.is_empty() {
            self.forget_setup(id, fresh);
            return removed;
        }
        let groups = self
            .inventory
            .groups
            .values()
            .filter(|g| {
                g.members
                    .iter()
                    .chain(&g.pending_removals)
                    .chain(&g.confirmed_members)
                    .any(|c| gone.contains(c))
            })
            .map(|g| g.id)
            .collect::<Vec<_>>();
        for group in groups {
            let g = self.inventory.groups.get_mut(&group).unwrap();
            g.members.retain(|c| !gone.contains(c));
            g.pending_removals.retain(|c| !gone.contains(c));
            g.confirmed_members.retain(|c| !gone.contains(c));
            bump(&mut g.revision);
            removed.push(json!({"kind":"group","id":group,"name":g.name}));
            self.emit_group(group);
        }
        let scenes = self
            .inventory
            .scenes
            .values()
            .filter(|s| {
                s.status != "removed"
                    && s.targets
                        .iter()
                        .chain(&s.pending_removals)
                        .any(|v| gone.contains(&v.component_id))
            })
            .map(|s| s.id)
            .collect::<Vec<_>>();
        for scene in scenes {
            let s = self.inventory.scenes.get_mut(&scene).unwrap();
            s.targets.retain(|v| !gone.contains(&v.component_id));
            s.pending_removals
                .retain(|v| !gone.contains(&v.component_id));
            s.target_revisions.retain(|c, _| !gone.contains(c));
            bump(&mut s.revision);
            s.observed_revision = None;
            if s.targets.is_empty() && s.pending_removals.is_empty() {
                s.status = "removed".into();
                s.removed_at = Some(at.clone());
            }
            removed.push(json!({"kind":"scene","id":scene,"name":s.name}));
            self.emit_scene(scene);
        }
        self.forget_setup(id, fresh);
        removed
    }

    /// A fresh rebuild runs automatic setup again from its first step.
    fn forget_setup(&mut self, id: Uuid, fresh: bool) {
        if fresh {
            self.inventory.device_setup.remove(&id);
            self.inventory.reportings.remove(&id);
            self.device_setup.remove(&id);
        }
    }

    fn binding_label(&self, b: &crate::bindings::Binding) -> Value {
        let component = |id: Uuid| {
            self.inventory.resources.values().find_map(|r| {
                r.components
                    .iter()
                    .find(|c| c.id == id)
                    .map(|c| format!("{} · {}", r.name, c.key))
            })
        };
        let destination = match b.destination.kind.as_str() {
            "network" => json!({"kind":"coordinator"}),
            "group" => json!({"kind":"group","name":b.destination.id.parse::<Uuid>().ok()
                .and_then(|g| self.inventory.groups.get(&g)).map(|g| g.name.clone())}),
            _ => {
                json!({"kind":"component","name":b.destination.id.parse::<Uuid>().ok().and_then(component)})
            }
        };
        json!({"kind":"binding","id":b.id,"source":component(b.source),"cluster":b.cluster,"destination":destination})
    }

    /// Remember how the last interview of a device ended, for its page.
    pub(super) fn interview_outcome(&mut self, id: Uuid, outcome: Result<Vec<Value>, &ApiError>) {
        if !self.inventory.resources.contains_key(&id) {
            return;
        }
        let value = match outcome {
            // A clean interview supersedes an earlier warning.
            Ok(removed) if removed.is_empty() => {
                self.interview_outcomes.remove(&id);
                return;
            }
            Ok(removed) => json!({"at":now(),"applied":true,"removed":removed}),
            Err(error) => {
                json!({"at":now(),"applied":false,"error":{"code":error.code,"message":error.message}})
            }
        };
        self.interview_outcomes.insert(id, value);
    }

    /// A device announced that it left (or confirmed our leave request without rejoin). It
    /// keeps its records, unavailable, until it joins again or someone removes it. A device
    /// that left before and leaves again, having announced itself without its return being
    /// recorded yet, takes the time of its latest leave: what began before it does not bring
    /// it back.
    pub(super) async fn mark_left(&mut self, id: Uuid) -> anyhow::Result<()> {
        let Some(r) = self.inventory.resources.get_mut(&id) else {
            return Ok(());
        };
        r.left_at = Some(now());
        r.availability = "unavailable".into();
        bump(&mut r.revision);
        let (network, value) = (r.network_id, json!(r));
        self.interview_addresses.remove(&id);
        self.store.inventory(self.inventory.clone()).await?;
        self.backup_changed(network);
        self.emit(
            "resource.upsert",
            Target {
                kind: "resource".into(),
                id: id.to_string(),
            },
            value,
        );
        Ok(())
    }

    /// A device joined `network`. Its record on a loaded network that is not running is
    /// marked as left there, in memory; the caller stores the inventory when this returns
    /// true. That network cannot hear the device, which now holds another network's key, so
    /// the record is not handed to its radio again and returns through a join interview if
    /// the device comes back, keeping its name and settings. A running network keeps its
    /// record: it would still hear the device, so a device announcing a copied address cannot
    /// take a working device away from it.
    pub(super) fn joined_elsewhere(&mut self, network: Uuid, ieee: &str) -> bool {
        let at = now();
        let left = self
            .inventory
            .resources
            .values()
            .filter(|r| {
                r.network_id != network
                    && !self.radios.contains_key(&r.network_id)
                    && crate::saved_networks::joined_elsewhere(r, ieee)
            })
            .map(|r| r.id)
            .collect::<Vec<_>>();
        for id in &left {
            let Some(r) = self.inventory.resources.get_mut(id) else {
                continue;
            };
            crate::saved_networks::leave(r, &at);
            let (other, value) = (r.network_id, json!(r));
            tracing::info!(network=%other, resource=%id, "device joined another network; its record on a stopped network left");
            self.interview_addresses.remove(id);
            self.backup_changed(other);
            self.emit(
                "resource.upsert",
                Target {
                    kind: "resource".into(),
                    id: id.to_string(),
                },
                value,
            );
        }
        !left.is_empty()
    }
    /// [`Self::depart_saved`] for a join: a failure is logged and leaves the saved records
    /// as they were, so the join itself is unaffected.
    pub(super) async fn depart_saved_logged(&mut self, network: Uuid, ieee: &str) {
        if let Err(error) = self.depart_saved(network, ieee, &now()).await {
            tracing::warn!(error = %format!("{error:#}"), "records of a device that joined another network could not be marked as left on saved networks");
        }
    }

    /// Prepare a definition that starts the device over: its profile choice is forgotten,
    /// it gets its automatic name and default settings, and every record that used it is
    /// detached by the rebuild.
    pub(super) async fn prepare_from_scratch(
        &mut self,
        network: Uuid,
        d: radio::Descriptor,
        began: Option<chrono::DateTime<chrono::Utc>>,
    ) -> ApiResult<Discovery> {
        let id = self.radio_index.get(&(network, d.ieee.clone())).copied();
        let assignment = id.and_then(|id| self.inventory.profile_assignments.remove(&id));
        let mut update = match self.prepare_discovery(network, d, false, began).await {
            Ok(update) => update,
            Err(error) => {
                if let (Some(id), Some(assignment)) = (id, assignment) {
                    self.inventory.profile_assignments.insert(id, assignment);
                }
                return Err(error);
            }
        };
        if let Some(previous) = self.inventory.resources.get(&update.resource.id) {
            update.gone = previous.components.iter().map(|c| c.id).collect();
        }
        let r = &mut update.resource;
        r.name = automatic_name(&update.descriptor);
        r.custom_name = false;
        r.ha_exposure = HaExposure::default();
        bump(&mut r.revision);
        update.changed = true;
        update.reset_state = true;
        Ok(update)
    }

    pub(super) async fn interview_failed(
        &mut self,
        network: Uuid,
        ieee: String,
        address: u16,
        joined: bool,
        began: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<()> {
        if coordinator(&self.inventory, network, &ieee) {
            tracing::warn!(%network, "an interview of the network's own coordinator was not recorded as a device");
            return Ok(());
        }
        if let Some(id) = self.radio_index.get(&(network, ieee.clone())).copied() {
            // A device that left is back once it announced itself or joined after it left,
            // even though the interview that followed failed; it keeps its previous
            // definition until an interview succeeds. The failure of an interview that began
            // before it left says nothing of a return.
            if let Some(r) = self.inventory.resources.get_mut(&id).filter(|r| {
                joined
                    && r.left_at
                        .as_deref()
                        .is_some_and(|left| began_after(left, began))
            }) {
                r.left_at = None;
                r.joined_at = Some(now());
                bump(&mut r.revision);
                let value = json!(r);
                self.store.inventory(self.inventory.clone()).await?;
                self.emit(
                    "resource.upsert",
                    Target {
                        kind: "resource".into(),
                        id: id.to_string(),
                    },
                    value,
                );
            }
            // A failed rejoin interview never discards an earlier valid definition.
            if !self.inventory.descriptors.contains_key(&id)
                && self.inventory.resources.contains_key(&id)
            {
                self.interview_addresses.insert(id, address);
            }
            self.mark_seen(id, Some(radio::Link::default()));
            return Ok(());
        }
        let suppressed = self.inventory.removed_resources.values().any(|r| {
            r.resource.network_id == network
                && r.resource
                    .external_ids
                    .ieee()
                    .is_some_and(|v| v.eq_ignore_ascii_case(&ieee))
        });
        if suppressed
            || !self.inventory.networks.contains_key(&network)
            || self.registered_devices() >= self.config.device_limit()
        {
            tracing::warn!(%network, "device with a failed interview was not recorded");
            return Ok(());
        }
        let id = Uuid::new_v4();
        let resource = Resource {
            id,
            network_id: network,
            revision: "1".into(),
            name: radio::UNIDENTIFIED_MODEL.into(),
            ha_exposure: HaExposure::default(),
            external_ids: crate::model::ExternalIds::zigbee(network, &ieee),
            components: vec![],
            availability: "online".into(),
            manufacturer: radio::UNKNOWN_MANUFACTURER.into(),
            model: radio::UNIDENTIFIED_MODEL.into(),
            profile_id: "unresolved".into(),
            interview: InterviewStatus::Failed,
            custom_name: false,
            left_at: None,
            availability_settings: None,
            // A device whose join interview failed joined all the same.
            joined_at: Some(now()),
        };
        self.inventory.resources.insert(id, resource.clone());
        self.store.inventory(self.inventory.clone()).await?;
        self.radio_index.insert((network, ieee), id);
        self.interview_addresses.insert(id, address);
        self.mark_seen(id, Some(radio::Link::default()));
        self.backup_changed(network);
        self.emit(
            "resource.upsert",
            Target {
                kind: "resource".into(),
                id: id.to_string(),
            },
            json!(resource),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_interview_that_began_after_the_leave_tells_of_a_return() {
        let left = "2026-11-09T10:00:00.250Z";
        let at = |text: &str| {
            chrono::DateTime::parse_from_rfc3339(text)
                .unwrap()
                .with_timezone(&chrono::Utc)
        };
        assert!(!began_after(left, at("2026-11-09T10:00:00.100Z")));
        // The same millisecond: the leave is recorded to the millisecond, so it is not after.
        assert!(!began_after(left, at("2026-11-09T10:00:00.250900Z")));
        assert!(began_after(left, at("2026-11-09T10:00:00.251Z")));
        assert!(began_after("not a time", at("2026-11-09T10:00:00.100Z")));
    }
    fn descriptor(manufacturer: &str, model: &str) -> radio::Descriptor {
        serde_json::from_value(
            json!({"ieee":"0x54ef441012345678","manufacturer":manufacturer,
            "model":model,"endpoint":1,"clusters":[0, 0x0101]}),
        )
        .unwrap()
    }
    fn resource(name: &str, model: &str, custom_name: bool) -> Resource {
        Resource {
            id: Uuid::nil(),
            network_id: Uuid::nil(),
            revision: "1".into(),
            name: name.into(),
            ha_exposure: HaExposure::default(),
            external_ids: Default::default(),
            components: vec![],
            availability: "online".into(),
            manufacturer: "LUMI".into(),
            model: model.into(),
            profile_id: "unresolved".into(),
            interview: InterviewStatus::Complete,
            custom_name,
            left_at: None,
            availability_settings: None,
            joined_at: None,
        }
    }

    fn network(id: Uuid, coordinator: Option<&str>) -> Network {
        let config: crate::config::NetworkConfig = serde_json::from_value(
            json!({"id": id, "name": "Home", "mode": "attach", "autostart": false}),
        )
        .unwrap();
        let mut network = Network::configured(&config);
        network.coordinator_identity = coordinator.map(|ieee| CoordinatorIdentity {
            coordinator_ieee: ieee.into(),
            extended_pan_id: "0x00000000000000aa".into(),
            pan_id: 0x1a62,
        });
        network
    }
    fn record(network: Uuid, ieee: &str, components: Value) -> Resource {
        serde_json::from_value(json!({"id": Uuid::new_v4(), "network_id": network,
            "revision": "1", "name": radio::UNIDENTIFIED_MODEL, "interview": "failed",
            "external_ids": {"protocol": "zigbee", "scope": network, "ieee": ieee},
            "components": components, "availability": "online",
            "manufacturer": radio::UNKNOWN_MANUFACTURER, "model": radio::UNIDENTIFIED_MODEL,
            "profile_id": "unresolved"}))
        .unwrap()
    }

    #[test]
    fn records_naming_their_own_networks_coordinator_are_dropped_with_their_own_records() {
        let (home, other, unidentified) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut inventory = Inventory::default();
        inventory
            .networks
            .insert(home, network(home, Some("0x00124B0000000001")));
        inventory
            .networks
            .insert(other, network(other, Some("0x00124b0000000002")));
        inventory
            .networks
            .insert(unidentified, network(unidentified, None));
        // The record a map scan left, written in other letter case than the identity.
        let stray = record(home, "0x00124b0000000001", json!([]));
        let device = record(home, "0x00124b00000000aa", json!([]));
        // Another network's coordinator can be a device here, and a network whose coordinator
        // is not known yet keeps its records.
        let elsewhere = record(home, "0x00124b0000000002", json!([]));
        let unknown = record(unidentified, "0x00124b0000000001", json!([]));
        // A record with components stays for device.forget, which detaches what uses them.
        let used = record(
            home,
            "0x00124b0000000001",
            json!([{"id": Uuid::new_v4(), "key": "light", "endpoint": 1, "capabilities": []}]),
        );
        let forgotten = record(home, "0x00124b0000000001", json!([]));
        for r in [&stray, &device, &elsewhere, &unknown, &used] {
            inventory.resources.insert(r.id, r.clone());
        }
        inventory.removed_resources.insert(
            forgotten.id,
            RemovedResource {
                id: forgotten.id,
                resource: forgotten.clone(),
                descriptor: None,
                assignment: None,
                removed_at: "2026-10-12T20:32:06Z".into(),
            },
        );
        inventory
            .descriptors
            .insert(stray.id, descriptor("Unknown", radio::UNIDENTIFIED_MODEL));
        inventory
            .profile_assignments
            .insert(stray.id, "standard.composite".into());
        inventory
            .profile_assignments
            .insert(device.id, "standard.composite".into());
        let journal = crate::replacement::Journal {
            new: stray.id,
            name: "Lamp".into(),
            ha_exposure: HaExposure::default(),
            started_at: "2026-10-12T20:33:00Z".into(),
        };
        inventory.replacements.insert(device.id, journal);

        let mut dropped = drop_coordinator_records(&mut inventory);
        dropped.sort();
        let mut expected = vec![stray.id, forgotten.id];
        expected.sort();
        assert_eq!(dropped, expected);
        let mut kept = inventory.resources.keys().copied().collect::<Vec<_>>();
        kept.sort();
        let mut remaining = vec![device.id, elsewhere.id, unknown.id, used.id];
        remaining.sort();
        assert_eq!(kept, remaining);
        assert!(inventory.removed_resources.is_empty());
        assert!(inventory.descriptors.is_empty());
        assert_eq!(
            inventory.profile_assignments.keys().collect::<Vec<_>>(),
            vec![&device.id]
        );
        assert!(inventory.replacements.is_empty());
        assert!(drop_coordinator_records(&mut inventory).is_empty());

        assert!(coordinator(&inventory, home, "0x00124b0000000001"));
        assert!(!coordinator(&inventory, home, "0x00124b0000000002"));
        assert!(!coordinator(&inventory, other, "0x00124b0000000001"));
        assert!(!coordinator(&inventory, unidentified, "0x00124b0000000001"));
    }

    #[test]
    fn identified_devices_replace_automatic_names_only() {
        let aqara = descriptor("LUMI", "lumi.vibration.agl01");
        let placeholder = descriptor("Unknown", radio::UNIDENTIFIED_MODEL);
        let unidentified = radio::UNIDENTIFIED_MODEL;
        assert_eq!(automatic_name(&aqara), "Aqara Vibration sensor T1");
        assert_eq!(automatic_name(&descriptor("Acme", "Relay 2")), "Relay 2");
        let follow = |name: &str, model: &str, custom: bool, previous: &radio::Descriptor| {
            follow_name(&resource(name, model, custom), Some(previous), &aqara)
        };
        let expected = Some("Aqara Vibration sensor T1".to_owned());
        // Joined while unidentified, then identified by an interview or a later join.
        assert_eq!(
            follow(unidentified, unidentified, false, &placeholder),
            expected
        );
        let fresh = resource(unidentified, unidentified, false);
        assert_eq!(follow_name(&fresh, None, &aqara), expected);
        // Stored under the model, or identified before automatic names followed the model.
        let model = "lumi.vibration.agl01";
        assert_eq!(follow(model, model, false, &aqara), expected);
        assert_eq!(follow(unidentified, model, false, &aqara), expected);
        // Already named automatically: nothing changes.
        assert_eq!(
            follow("Aqara Vibration sensor T1", model, false, &aqara),
            None
        );
        // Names someone chose stay, even when they match the placeholder or the model.
        assert_eq!(
            follow("Garden gate", unidentified, false, &placeholder),
            None
        );
        assert_eq!(
            follow("Garden gate", unidentified, true, &placeholder),
            None
        );
        assert_eq!(follow(unidentified, unidentified, true, &placeholder), None);
        assert_eq!(follow(model, model, true, &aqara), None);
        assert!(automatic_name(&descriptor("LUMI", &"x".repeat(300))).len() <= NAME_BYTES);
    }
}
