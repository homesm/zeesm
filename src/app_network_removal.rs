//! Complete removal of a stopped logical network from this gateway. The saved
//! definition leaves the configuration file through the configuration executor;
//! its records leave SQLite in that activation's final transaction. The radio is
//! never contacted.
use super::*;
use crate::configuration_apply::{Input, Work};
use std::collections::BTreeSet;

/// Inventory records removed with a network, reported in the operation result.
pub(super) struct Removed {
    ids: BTreeSet<Uuid>,
    /// Active and removed device records, whose battery history is deleted too.
    devices: Vec<Uuid>,
    resources: usize,
    groups: usize,
    bindings: usize,
    scenes: usize,
}
impl Removed {
    pub(super) fn summary(&self) -> Value {
        json!({"devices":self.resources,"groups":self.groups,"bindings":self.bindings,"scenes":self.scenes})
    }
}
/// Strip every inventory record owned by `network`.
pub(super) fn purge(inventory: &mut Inventory, network: Uuid) -> Removed {
    let resources = inventory
        .resources_with_removed()
        .filter(|r| r.network_id == network)
        .collect::<Vec<_>>();
    let mut ids = resources
        .iter()
        .flat_map(|r| std::iter::once(r.id).chain(r.components.iter().map(|c| c.id)))
        .collect::<BTreeSet<_>>();
    let devices = resources.len();
    let device_ids = resources.iter().map(|r| r.id).collect();
    ids.insert(network);
    inventory.networks.remove(&network);
    inventory.topology.remove(&network);
    inventory.resources.retain(|_, r| r.network_id != network);
    inventory
        .removed_resources
        .retain(|_, r| r.resource.network_id != network);
    inventory.descriptors.retain(|id, _| !ids.contains(id));
    inventory
        .profile_assignments
        .retain(|id, _| !ids.contains(id));
    inventory.device_setup.retain(|id, _| !ids.contains(id));
    inventory.reportings.retain(|id, _| !ids.contains(id));
    inventory.state.retain(|path, _| {
        path.split_once('/')
            .is_none_or(|(c, _)| !c.parse::<Uuid>().is_ok_and(|id| ids.contains(&id)))
    });
    let groups = inventory
        .groups
        .values()
        .filter(|g| g.network_id == network)
        .count();
    let bindings = inventory
        .bindings
        .values()
        .filter(|b| b.network_id == network && b.status != "removed")
        .count();
    let scenes = inventory
        .scenes
        .values()
        .filter(|s| s.network_id == network && s.status != "removed")
        .count();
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
    inventory.groups.retain(|_, g| g.network_id != network);
    inventory
        .removed_groups
        .retain(|_, g| g.group.network_id != network);
    inventory
        .group_intents
        .retain(|_, i| i.group.network_id != network);
    inventory.bindings.retain(|_, b| b.network_id != network);
    inventory
        .binding_intents
        .retain(|_, i| i.binding.network_id != network);
    inventory.scenes.retain(|_, s| s.network_id != network);
    inventory
        .scene_intents
        .retain(|_, i| i.scene.network_id != network);
    inventory
        .replacements
        .retain(|old, journal| !ids.contains(old) && !ids.contains(&journal.new));
    inventory.bridge_requests.retain(|_, b| {
        !b.request
            .target
            .id
            .parse::<Uuid>()
            .is_ok_and(|id| ids.contains(&id))
    });
    Removed {
        ids,
        devices: device_ids,
        resources: devices,
        groups,
        bindings,
        scenes,
    }
}
impl Actor {
    /// Removal needs a quiet, stopped network: no session, transition or accepted work.
    pub(super) fn removal_ready(&self, network: Uuid, except: Option<Uuid>) -> ApiResult<()> {
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        if n.state != "stopped"
            || self.radios.contains_key(&network)
            || self.network_transitions.contains_key(&network)
            || self.automatic_starts.contains_key(&network)
            || self.backup_network == Some(network)
            || self.ota_jobs.contains_key(&network)
        {
            return Err(ApiError::new(
                409,
                "network_stop_required",
                "Stop this network before removing it.",
            ));
        }
        if self.operations.values().any(|op| {
            op.active()
                && Some(op.operation_id) != except
                && self.operation_network(op) == Some(network)
        }) {
            return Err(ApiError::new(
                409,
                "operation_conflict",
                "Wait for this network's operations to finish before removing it.",
            ));
        }
        Ok(())
    }
    pub(super) async fn submit_removal(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        crate::configuration::authorize(&self.policy(principal)?)?;
        let revision = self
            .inventory
            .networks
            .get(&network)
            .map(|n| n.revision.clone())
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        if request.expected_revision.as_ref() != Some(&revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "network revision changed",
            ));
        }
        if !self.config.networks.iter().any(|n| n.id == network) {
            return Err(ApiError::new(
                409,
                "configuration_changed",
                "This network is no longer configured.",
            ));
        }
        if !self.network_transitions.is_empty() || !self.automatic_starts.is_empty() {
            return Err(ApiError::new(
                409,
                "network_transition_conflict",
                "A network is starting or stopping; change settings or catalogs when it has finished.",
            ));
        }
        self.removal_ready(network, None)?;
        if self.configuration_work.is_some() || self.configuration_pending.is_some() {
            return Err(ApiError::new(
                409,
                "configuration_in_progress",
                "A configuration operation is already pending.",
            ));
        }
        let sender = self.configuration_requests.as_ref().ok_or_else(|| {
            ApiError::new(
                503,
                "configuration_executor_unavailable",
                "Configuration executor unavailable.",
            )
        })?;
        let permit = sender
            .try_reserve()
            .map_err(|_| ApiError::new(429, "resource_limit", "Configuration executor is busy."))?;
        let created = now();
        let operation = Operation {
            progress: Some(Progress {
                stage: "queued".into(),
                completed: 0,
                total: 3,
            }),
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target,
            action: request.action,
            status: "queued".into(),
            created_at: created.clone(),
            updated_at: created,
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![],
            outcomes: vec![],
            result: Some(
                json!({"keep_backups":request.arguments.get("keep_backups").and_then(Value::as_bool).unwrap_or(true)}),
            ),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .operation(operation.clone())
            .await
            .map_err(|_| ApiError::unavailable())?;
        permit.send(Work {
            id: operation.operation_id,
            expected: self.configuration_revision,
            input: Input::Remove(network),
        });
        self.configuration_work = Some(operation.operation_id);
        self.operations
            .insert(operation.operation_id, operation.clone());
        self.emit("operation", operation.target.clone(), json!(operation));
        Ok(accepted(&operation))
    }
    /// Removal is a live change for its own network; validation stays unchanged otherwise.
    pub(super) fn removal_review(
        &self,
        operation: &Operation,
        review: &mut Value,
    ) -> ApiResult<()> {
        let network = operation
            .target
            .id
            .parse::<Uuid>()
            .map_err(|_| ApiError::invalid("invalid target ID"))?;
        self.removal_ready(network, Some(operation.operation_id))?;
        let path = format!("networks.{network}");
        if let Some(changes) = review["changes"].as_array_mut() {
            for change in changes.iter_mut().filter(|c| c["path"] == path) {
                change["activation"] = json!("live");
            }
        }
        let restart = review["changes"]
            .as_array()
            .is_some_and(|c| c.iter().any(|v| v["activation"] == "restart"));
        if let Some(errors) = review["errors"].as_array_mut() {
            errors.retain(|e| {
                !((e["code"] == "network_in_use" && e["path"] == path)
                    || (e["code"] == "accepted_work" && !restart))
            });
        }
        review["restart_required"] = json!(restart);
        review["valid"] = json!(review["errors"].as_array().is_some_and(|e| e.is_empty()));
        if restart {
            return Err(ApiError::new(
                409,
                "network_stop_required",
                "Removing this network would require a gateway restart; review other pending settings first.",
            ));
        }
        Ok(())
    }
    /// Called from activation before its durable commit: strips the inventory clone and
    /// returns what storage must delete in the same transaction.
    pub(super) fn removal_plan(
        &self,
        op: &mut Operation,
        inventory: &mut Inventory,
    ) -> Option<(crate::storage::activation::Removal, Removed)> {
        let network = op.target.id.parse::<Uuid>().ok()?;
        let keep_backups = op
            .result
            .as_ref()
            .and_then(|r| r["keep_backups"].as_bool())
            .unwrap_or(true);
        let removed = purge(inventory, network);
        if let Some(result) = &mut op.result {
            result["removed"] = removed.summary();
            result["private_snapshots_deleted"] = json!(true);
            result["encrypted_exports_kept"] = json!(keep_backups);
            result["radio_changed"] = json!(false);
        }
        Some((
            crate::storage::activation::Removal {
                network,
                keep_exports: keep_backups,
            },
            removed,
        ))
    }
    /// Drop runtime state for a removed network once its records are durable.
    pub(super) fn forget_network(&mut self, network: Uuid, removed: &Removed) {
        // The Green Power table holds that network's GPD keys; it goes with the network.
        #[cfg(feature = "green-power")]
        tokio::task::spawn_blocking(move || {
            if let Err(error) = crate::backends::green_power::remove(network) {
                tracing::warn!(%error, %network, "Green Power table not removed");
            }
        });
        // A host-stack network's record holds its keys and counters: as with the private
        // checkpoints, no key material stays behind; encrypted exports remain the way back.
        #[cfg(feature = "radio-zhs")]
        tokio::task::spawn_blocking(move || {
            match crate::backends::zhs_state::path(network)
                .and_then(|path| crate::backends::zhs_state::remove(&path))
            {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(error=%format!("{error:#}"), %network, "host stack network state not removed")
                }
            }
        });
        self.restores.remove(&network);
        self.creations.remove(&network);
        self.closing_counters.remove(&network);
        self.topology_pending.remove(&network);
        self.topology_sessions.remove(&network);
        self.ready_since.remove(&network);
        self.reconnect_switches.remove(&network);
        self.fast_poll.remove(&network);
        self.backup_refresh.remove(&network);
        self.radio_index.retain(|(n, _), _| *n != network);
        self.plans.retain(|id, _| !removed.ids.contains(id));
        self.device_setup.retain(|id, _| !removed.ids.contains(id));
        self.arrow_holds.retain(|id, _| !removed.ids.contains(id));
        self.arrow_released
            .retain(|id, _| !removed.ids.contains(id));
        self.recent_presses.retain(|id| !removed.ids.contains(id));
        self.dirty_observations.retain(|path| {
            path.split_once('/')
                .is_none_or(|(c, _)| !c.parse::<Uuid>().is_ok_and(|id| removed.ids.contains(&id)))
        });
        self.forget_battery(removed.devices.clone());
        // Identities other installations gave the network's devices go with the network.
        self.store.forget_identities(network);
        self.emit(
            "network.removed",
            super::network_runtime::target(network),
            json!({"id":network}),
        );
    }
}
