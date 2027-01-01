use super::*;
use std::collections::BTreeSet;

fn bump(revision: &mut String) {
    *revision = (revision.parse::<u64>().unwrap_or(0) + 1).to_string();
}
/// A restored record's leftovers become pending removals and orphaned bindings again.
fn restore_leftovers(inventory: &mut Inventory, resource: &Resource) {
    let ids = resource
        .components
        .iter()
        .map(|c| c.id)
        .collect::<BTreeSet<_>>();
    let groups = inventory
        .groups
        .values()
        .filter(|g| g.left_on_devices.iter().any(|c| ids.contains(c)))
        .map(|g| g.id)
        .collect::<Vec<_>>();
    for id in groups {
        let g = inventory.groups.get_mut(&id).unwrap();
        let back = g
            .left_on_devices
            .iter()
            .filter(|c| ids.contains(c))
            .copied()
            .collect::<Vec<_>>();
        g.left_on_devices.retain(|c| !ids.contains(c));
        for c in back {
            if !g.pending_removals.contains(&c) {
                g.pending_removals.push(c);
            }
        }
        bump(&mut g.revision);
        g.observed_revision = None;
        g.status = "unconfirmed".into();
    }
    let scenes = inventory
        .scenes
        .values()
        .filter(|s| {
            s.status != "removed"
                && s.left_on_devices
                    .iter()
                    .any(|v| ids.contains(&v.component_id))
        })
        .map(|s| s.id)
        .collect::<Vec<_>>();
    for id in scenes {
        let s = inventory.scenes.get_mut(&id).unwrap();
        let back = s
            .left_on_devices
            .iter()
            .filter(|v| ids.contains(&v.component_id))
            .cloned()
            .collect::<Vec<_>>();
        s.left_on_devices.retain(|v| !ids.contains(&v.component_id));
        for v in back {
            if !s
                .pending_removals
                .iter()
                .any(|p| p.component_id == v.component_id)
            {
                s.pending_removals.push(v);
            }
        }
        bump(&mut s.revision);
        s.observed_revision = None;
        s.status = "partial".into();
    }
    let bindings = inventory
        .bindings
        .values()
        .filter(|b| b.status == "left_on_device" && ids.contains(&b.source))
        .map(|b| b.id)
        .collect::<Vec<_>>();
    for id in bindings {
        let b = inventory.bindings.get_mut(&id).unwrap();
        bump(&mut b.revision);
        b.status = "orphaned".into();
    }
}
/// Records a device removal detached, reported and published after the commit.
pub(super) struct Detached {
    pub(super) groups: BTreeSet<Uuid>,
    pub(super) bindings: BTreeSet<Uuid>,
    pub(super) scenes: BTreeSet<Uuid>,
    /// Groups direct control made for one of the device's controls.
    pub(super) controlled: BTreeSet<Uuid>,
    /// The device was reachable: its copies are erased on it right after the commit.
    pub(super) cleanup: bool,
}
impl Detached {
    pub(super) fn summary(&self) -> Value {
        json!({"groups":self.groups,"bindings":self.bindings,"scenes":self.scenes,
            "direct_control_groups":self.controlled,"device_cleanup":self.cleanup})
    }
}
impl Actor {
    pub(super) async fn local_device_lifecycle(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        id: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        let restore = request.action == "device.restore_record";
        let mut inventory = self.inventory.clone();
        let mut resource = if restore {
            inventory
                .removed_resources
                .get(&id)
                .map(|v| v.resource.clone())
        } else {
            inventory.resources.get(&id).cloned()
        }
        .ok_or_else(|| ApiError::new(404, "not_found", "device record not found"))?;
        if request.expected_revision.as_ref() != Some(&resource.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "device revision changed",
            ));
        }
        let mut writes = vec![];
        let at = now();
        let result;
        let mut detached = None;
        if restore {
            if inventory.resources.len() + self.saved_devices >= self.config.device_limit() {
                return Err(ApiError::new(
                    429,
                    "resource_limit",
                    "device capacity reached",
                ));
            }
            if self.operations.values().any(|op| {
                op.active() && op.action == "device.replace" && op.target.id == id.to_string()
            }) {
                return Err(ApiError::new(
                    409,
                    "operation_conflict",
                    "a replacement of this device is running; wait for its outcome before restoring",
                ));
            }
            let old = inventory.removed_resources.remove(&id).unwrap();
            resource.availability = "unavailable".into();
            bump(&mut resource.revision);
            if let Some(d) = old.descriptor {
                // Preserve historical component references until a fresh interview can reconcile them.
                inventory.descriptors.insert(id, d);
            }
            if let Some(assignment) = old.assignment {
                inventory.profile_assignments.insert(id, assignment);
            }
            // Restoring the record abandons an unfinished replacement of it.
            inventory.replacements.remove(&id);
            // What its removal left on the device is pending cleanup again, as for any
            // current device: reconciliation erases it once the device answers.
            restore_leftovers(&mut inventory, &resource);
            inventory.resources.insert(id, resource.clone());
            result = json!({"resource_id":id,"restored":true,"fresh_interview_required":true,"revision":resource.revision});
        } else {
            // A device that answers on a running network is asked to erase its copies.
            let reachable = resource.availability == "online"
                && resource.left_at.is_none()
                && self.radios.contains_key(&resource.network_id)
                && inventory
                    .networks
                    .get(&resource.network_id)
                    .is_some_and(|n| n.state == "ready");
            let removal = self.detach_device(
                principal,
                &mut inventory,
                &mut resource,
                request.arguments["detach"] == true,
                reachable,
                None,
                &at,
                &mut writes,
            )?;
            result = json!({"resource_id":id,"local_record_removed":true,"rediscovery_suppressed":true,"departure_observed":false,
                "cleanup":removal.summary(),"revision":resource.revision});
            detached = Some(removal);
        }
        let op = Operation {
            progress: None,
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action,
            status: "succeeded".into(),
            created_at: at.clone(),
            updated_at: at.clone(),
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![
                json!({"kind":"durable_local_commit","at":at,"source":"device_lifecycle"}),
            ],
            outcomes: vec![],
            result: Some(result),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        writes.push(op.clone());
        self.store
            .commit(writes.clone(), Some(inventory.clone()))
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.inventory = inventory;
        self.backup_changed(resource.network_id);
        if restore {
            if let Some(ieee) = resource.external_ids.ieee() {
                self.radio_index
                    .insert((resource.network_id, ieee.to_owned()), id);
            }
            self.plans.remove(&id);
            self.emit("resource.upsert", request.target.clone(), json!(resource));
        } else if let Some(removal) = detached {
            self.forgotten(&resource, removal);
        }
        for update in writes {
            self.operations.insert(update.operation_id, update.clone());
            self.emit("operation", update.target.clone(), json!(update));
        }
        Ok(accepted(&op))
    }
    /// Remove a current device from `inventory`, keeping a recovery record. When `cleanup`
    /// (the device answers), groups and device scenes keep its endpoints as pending removals
    /// and the bindings it holds become orphaned, for the cleanup that follows the commit;
    /// otherwise they are left on the device at once. Bindings other devices hold towards it
    /// become orphaned either way. Queued dependent work is cancelled into `writes`. `owner`
    /// is an operation that performs the removal itself and is not a conflict.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn detach_device(
        &self,
        principal: &str,
        inventory: &mut Inventory,
        resource: &mut Resource,
        detach: bool,
        cleanup: bool,
        owner: Option<Uuid>,
        at: &str,
        writes: &mut Vec<Operation>,
    ) -> ApiResult<Detached> {
        let id = resource.id;
        let ids = resource
            .components
            .iter()
            .map(|c| c.id)
            .collect::<BTreeSet<_>>();
        let groups = inventory
            .groups
            .values()
            .filter(|g| {
                g.members
                    .iter()
                    .chain(&g.pending_removals)
                    .any(|id| ids.contains(id))
            })
            .map(|g| g.id)
            .collect::<BTreeSet<_>>();
        let bindings = inventory
            .bindings
            .values()
            .filter(|b| {
                b.status != "removed"
                    && (ids.contains(&b.source)
                        || b.destination.kind == "component"
                            && b.destination
                                .id
                                .parse::<Uuid>()
                                .is_ok_and(|v| ids.contains(&v)))
            })
            .map(|b| b.id)
            .collect::<BTreeSet<_>>();
        let scenes = inventory
            .scenes
            .values()
            .filter(|s| {
                s.status != "removed"
                    && s.targets
                        .iter()
                        .chain(&s.pending_removals)
                        .any(|v| ids.contains(&v.component_id))
            })
            .map(|s| s.id)
            .collect::<BTreeSet<_>>();
        if inventory.removed_resources.len() >= self.config.device_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "removed-device recovery quota reached",
            ));
        }
        if !detach && (!groups.is_empty() || !bindings.is_empty() || !scenes.is_empty()) {
            return Err(ApiError::new(
                409,
                "device_dependency_conflict",
                "device is used by groups, bindings or scenes; review deletion with detach enabled",
            ));
        }
        let policy = self.policy(principal)?;
        let current: &Inventory = inventory;
        if groups
            .iter()
            .any(|id| !policy.group(current, &current.groups[id]))
            || bindings
                .iter()
                .any(|id| !policy.binding(current, &current.bindings[id]))
            || scenes
                .iter()
                .any(|id| !policy.scene(current, &current.scenes[id]))
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "deletion affects records outside this principal's grants",
            ));
        }
        for op in self
            .operations
            .values()
            .filter(|op| op.active() && Some(op.operation_id) != owner)
        {
            let target = op.target.id.parse::<Uuid>().ok();
            // A running replacement by this device also depends on it.
            let replacing = op.action == "device.replace"
                && target
                    .and_then(|v| inventory.replacements.get(&v))
                    .is_some_and(|journal| journal.new == id);
            let direct = target.is_some_and(|v| {
                v == id
                    || ids.contains(&v)
                    || groups.contains(&v)
                    || bindings.contains(&v)
                    || scenes.contains(&v)
            });
            let affected = direct
                || replacing
                || inventory
                    .group_intents
                    .get(&op.operation_id)
                    .is_some_and(|i| groups.contains(&i.group.id))
                || inventory
                    .binding_intents
                    .get(&op.operation_id)
                    .is_some_and(|i| bindings.contains(&i.binding.id))
                || inventory
                    .scene_intents
                    .get(&op.operation_id)
                    .is_some_and(|i| scenes.contains(&i.scene.id));
            if !affected {
                continue;
            }
            if op.status == "running" {
                return Err(ApiError::new(
                    409,
                    "operation_conflict",
                    "a device or dependent operation is already running; wait for its outcome before deleting",
                ));
            }
            let mut cancelled = op.clone();
            cancelled.status = "cancelled".into();
            cancelled.updated_at = at.to_owned();
            cancelled.error = Some(
                json!({"code":"device_removed","message":"device deleted before this operation started"}),
            );
            crate::groups::interrupted(inventory, op.operation_id, "cancelled");
            crate::bindings::interrupted(inventory, op.operation_id, "cancelled");
            crate::scenes::interrupted(inventory, op.operation_id, "cancelled");
            writes.push(cancelled);
        }
        for id in &groups {
            let g = inventory.groups.get_mut(id).unwrap();
            let removed = g
                .members
                .iter()
                .chain(&g.pending_removals)
                .filter(|id| ids.contains(id))
                .copied()
                .collect::<Vec<_>>();
            g.members.retain(|id| !ids.contains(id));
            g.pending_removals.retain(|id| !ids.contains(id));
            g.confirmed_members.retain(|id| !ids.contains(id));
            if cleanup {
                g.pending_removals.extend(removed);
            } else {
                crate::groups::leave_on_devices(g, removed);
            }
            bump(&mut g.revision);
            // The remaining members' confirmed memberships still hold.
            let settled = g.pending_removals.is_empty()
                && g.members.iter().all(|m| g.confirmed_members.contains(m));
            g.observed_revision = settled.then(|| g.revision.clone());
            g.status = if !g.pending_removals.is_empty() {
                "unconfirmed"
            } else if settled {
                "confirmed"
            } else {
                "partial"
            }
            .into();
            g.outcomes = vec![if cleanup {
                json!({"status":"unconfirmed","message":"the removed device is asked to leave the group"})
            } else {
                json!({"status":"left_on_device","message":"the removed device was not reachable; its membership stays on it"})
            }];
        }
        for id in &bindings {
            let b = inventory.bindings.get_mut(id).unwrap();
            bump(&mut b.revision);
            b.observed_revision = None;
            // The source holds the binding: another device's binding to this one is still
            // erased from that device.
            b.status = if cleanup || !ids.contains(&b.source) {
                "orphaned"
            } else {
                "left_on_device"
            }
            .into();
        }
        for id in &scenes {
            let s = inventory.scenes.get_mut(id).unwrap();
            let remove_host =
                s.execution == "host" && s.targets.iter().all(|v| ids.contains(&v.component_id));
            if s.execution == "device" {
                let removed = s
                    .targets
                    .iter()
                    .chain(&s.pending_removals)
                    .filter(|v| ids.contains(&v.component_id))
                    .cloned()
                    .collect::<Vec<_>>();
                s.pending_removals
                    .retain(|v| !ids.contains(&v.component_id));
                if cleanup {
                    s.pending_removals.extend(removed);
                } else {
                    crate::scenes::leave_on_devices(s, removed);
                }
            }
            s.targets.retain(|v| !ids.contains(&v.component_id));
            s.target_revisions.retain(|id, _| !ids.contains(id));
            bump(&mut s.revision);
            s.observed_revision = None;
            s.status = if s.execution == "host" {
                "confirmed"
            } else {
                "unconfirmed"
            }
            .into();
            if remove_host || s.targets.is_empty() && s.pending_removals.is_empty() {
                s.status = "removed".into();
                s.removed_at = Some(at.to_owned());
            }
            s.outcomes.clear();
        }
        // Direct control by this device ends: the groups made for its controls are removed
        // after the commit when nothing else uses them.
        let controlled = inventory
            .groups
            .values()
            .filter(|g| g.controller.is_some_and(|c| ids.contains(&c)))
            .map(|g| g.id)
            .collect::<BTreeSet<_>>();
        let descriptor = inventory.descriptors.remove(&id);
        inventory.device_setup.remove(&id);
        inventory.reportings.remove(&id);
        let assignment = inventory.profile_assignments.remove(&id);
        inventory.resources.remove(&id);
        inventory.state.retain(|path, _| {
            path.split_once('/')
                .is_none_or(|(c, _)| !c.parse::<Uuid>().is_ok_and(|id| ids.contains(&id)))
        });
        // A removed device no longer takes part in an unfinished replacement.
        inventory
            .replacements
            .retain(|old, journal| *old != id && journal.new != id);
        bump(&mut resource.revision);
        resource.availability = "unavailable".into();
        inventory.removed_resources.insert(
            id,
            RemovedResource {
                id,
                resource: resource.clone(),
                descriptor,
                assignment,
                removed_at: at.to_owned(),
            },
        );
        Ok(Detached {
            groups,
            bindings,
            scenes,
            controlled,
            cleanup,
        })
    }
    /// Publish a committed device removal, drop its runtime routing and start erasing its
    /// copies where the records say they remain.
    pub(super) fn forgotten(&mut self, resource: &Resource, removal: Detached) {
        let id = resource.id;
        self.queue_removal_cleanup(resource, &removal);
        self.reconcile_forget(id);
        self.radio_index.retain(|_, v| *v != id);
        self.interview_addresses.remove(&id);
        self.interview_outcomes.remove(&id);
        self.plans.remove(&id);
        // Battery history is observed state; it leaves with the device's readings.
        self.forget_battery(vec![id]);
        // A scheduled firmware update leaves with the device.
        self.kick_ota_schedules();
        self.emit(
            "resource.removed",
            Target {
                kind: "resource".into(),
                id: id.to_string(),
            },
            json!({"id":id,"network_id":resource.network_id}),
        );
        for id in removal.groups {
            self.emit_group(id)
        }
        for id in removal.bindings {
            self.emit_binding(id)
        }
        for id in removal.scenes {
            self.emit_scene(id)
        }
    }
}
