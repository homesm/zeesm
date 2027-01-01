//! Backup-coordinator failover. When reconnection gives up on a network that has a backup
//! radio, the latest snapshot is restored onto the backup radio and the network starts there.
//! The main radio is then probed; the moment it answers, the network is taken off it before
//! anything else uses it. Moving back is a user action. All radio work runs on the existing
//! management executor; the actor keeps one optional active switch, a small queue of networks
//! waiting to switch and one probe record per network on its backup radio.
use super::*;
use crate::{
    configuration_apply::{Input, Work},
    coordinator_switch::{Control, Direction, Probe, Snapshot},
    model::{BackupAddress, BackupRun, MainRadio},
};
use std::time::Duration as Wait;
use tokio::time::Instant as Deadline;

pub(super) struct Active {
    pub id: Uuid,
    pub network: Uuid,
    direction: Direction,
    expected: i64,
    deadline: Deadline,
}
/// The next attempt to reach a main radio, with consecutive failures pacing the attempts.
pub(super) struct Pacing {
    at: Deadline,
    failures: u32,
}
/// Bounds one switch, including inspection, a possible erase and the verified restore.
const SWITCH_WINDOW: Wait = Wait::from_secs(120);
/// Bounds reaching a main radio; erasing it gets its own window.
const PROBE_WINDOW: Wait = Wait::from_secs(4);
/// An uncertain switch keeps its journal and is retried after this pause.
const RETRY_PAUSE: Wait = Wait::from_secs(30);
fn probe_pause(failures: u32) -> Wait {
    Wait::from_secs(match failures {
        0 => 0,
        1 => 5,
        2 => 10,
        3 => 20,
        4 => 40,
        _ => 60,
    })
}
fn bump(n: &mut Network) {
    n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
}

impl Actor {
    /// The radio settings the network uses now: its backup radio while it runs there.
    pub(super) fn network_radio(&self, network: Uuid) -> Option<crate::config::NetworkConfig> {
        let saved = self.config.networks.iter().find(|n| n.id == network)?;
        match self
            .inventory
            .networks
            .get(&network)
            .and_then(|n| n.on_backup.as_ref())
        {
            Some(run) => self
                .config
                .radio(run.backup_coordinator_id)
                .map(|r| r.resolved(saved)),
            None => self.config.resolved_network(saved),
        }
    }
    /// The radio a restore writes: the switch target while one is active.
    pub(super) fn restore_target(
        &self,
        network: Uuid,
    ) -> ApiResult<(crate::config::NetworkConfig, Uuid)> {
        if let Some(active) = self.switching.as_ref().filter(|a| a.network == network) {
            let (config, id) = self.switch_target(network, active.direction)?;
            return Ok((config, id));
        }
        Ok((
            self.recovery_config(network)?,
            self.inventory.networks[&network]
                .coordinator_id
                .unwrap_or(network),
        ))
    }
    fn switch_target(
        &self,
        network: Uuid,
        direction: Direction,
    ) -> ApiResult<(crate::config::NetworkConfig, Uuid)> {
        let saved = self
            .config
            .networks
            .iter()
            .find(|n| n.id == network)
            .ok_or_else(ApiError::unavailable)?;
        let id = match direction {
            Direction::ToBackup => saved.backup_coordinator_id,
            Direction::ToMain => self.inventory.networks[&network]
                .on_backup
                .as_ref()
                .map(|run| run.main_coordinator_id)
                .or(saved.coordinator_id),
        }
        .ok_or_else(|| {
            ApiError::new(
                409,
                "backup_coordinator_unassigned",
                "Choose a backup radio for this network first.",
            )
        })?;
        let radio = self.config.radio(id).ok_or_else(ApiError::unavailable)?;
        Ok((radio.resolved(saved), id))
    }
    /// The switch an unresolved restore journal belongs to, recognized by its target radio.
    pub(super) fn pending_switch(&self, network: Uuid) -> Option<Direction> {
        let intent = self.restores.get(&network)?;
        let saved = self.config.networks.iter().find(|n| n.id == network)?;
        match &self.inventory.networks.get(&network)?.on_backup {
            None if saved.backup_coordinator_id == Some(intent.target_coordinator_id) => {
                Some(Direction::ToBackup)
            }
            Some(run) if run.main_coordinator_id == intent.target_coordinator_id => {
                Some(Direction::ToMain)
            }
            _ => None,
        }
    }
    /// Whether this network may switch to its backup radio at all.
    pub(super) fn failover_ready(&self, network: Uuid) -> ApiResult<()> {
        let saved = self
            .config
            .networks
            .iter()
            .find(|n| n.id == network)
            .ok_or_else(ApiError::unavailable)?;
        let n = &self.inventory.networks[&network];
        if saved.backup_coordinator_id.is_none() {
            return Err(ApiError::new(
                409,
                "backup_coordinator_unassigned",
                "Choose a backup radio for this network first.",
            ));
        }
        if n.on_backup.is_some() {
            return Err(ApiError::new(
                409,
                "already_on_backup",
                "This network already runs on its backup radio.",
            ));
        }
        if n.coordinator_identity.is_none()
            || !self
                .network_radio(network)
                .is_some_and(|c| crate::backup_radio::failover_supported(&c.backend))
            || self.configuration_requests.is_none()
        {
            return Err(ApiError::new(
                422,
                "failover_unavailable",
                "Switching to a backup radio needs an EmberZNet network that has run at least once.",
            ));
        }
        Ok(())
    }
    /// The supervisor gave up reconnecting: queue the switch when a backup radio is set.
    pub(super) async fn failover_after_give_up(&mut self, network: Uuid) -> anyhow::Result<()> {
        if self.failover_ready(network).is_err() {
            return Ok(());
        }
        tracing::warn!(%network, "main coordinator unreachable; switching to the backup radio");
        let mut inventory = self.inventory.clone();
        let n = inventory
            .networks
            .get_mut(&network)
            .ok_or_else(|| anyhow::anyhow!("network missing during failover"))?;
        n.progress = Some(Progress {
            stage: "switching_to_backup".into(),
            completed: 0,
            total: 3,
        });
        bump(n);
        self.inventory = self.store.commit_inventory(vec![], inventory).await?;
        self.switch_queue.insert(network, Deadline::now());
        self.emit_network(network);
        Ok(())
    }
    pub(super) fn failover_deadline(&self) -> Option<Deadline> {
        if self.configuration_pending.is_some() {
            return None;
        }
        // A network whose start is inspecting its coordinator switches after the inspection,
        // whose verdict wakes the actor.
        let switches = self
            .switch_queue
            .iter()
            .filter(|(network, _)| !self.start_lanes.contains_key(network))
            .map(|(_, at)| *at)
            .min();
        if self.configuration_work.is_some() {
            // A due switch preempts an automatic backup; other management work finishes first.
            return switches.filter(|_| self.automatic_backup.is_some());
        }
        switches
            .into_iter()
            .chain(self.probes.values().map(|p| p.at))
            .min()
    }
    pub(super) async fn drive_failover(&mut self) {
        if self.configuration_pending.is_some() || self.stopping.borrow().is_some() {
            return;
        }
        let now = Deadline::now();
        let due = self
            .switch_queue
            .iter()
            .find(|(network, at)| **at <= now && !self.start_lanes.contains_key(network))
            .map(|(id, _)| *id);
        if due.is_some()
            && self.automatic_backup.is_some()
            && let Err(error) = self.yield_automatic_backup().await
        {
            tracing::warn!(code=%error.code, "automatic backup could not yield to a coordinator switch");
        }
        if self.configuration_work.is_some() {
            return;
        }
        if let Some(network) = due {
            self.switch_queue.remove(&network);
            // Starting, stopping or reconfiguring the network meanwhile cancels the switch; an
            // interrupted switch always resumes, since only it can resolve its journal.
            let resumed = self.pending_switch(network) == Some(Direction::ToBackup);
            let current = !self.radios.contains_key(&network)
                && !self.network_transitions.contains_key(&network)
                && self.inventory.networks.get(&network).is_some_and(|n| {
                    resumed
                        || n.desired_state == "running"
                            && matches!(n.state.as_str(), "disconnected" | "stopped")
                });
            if current && (resumed || self.failover_ready(network).is_ok()) {
                match self
                    // Automatic: no device is accepted, so an incomplete snapshot is not used.
                    .admit_switch(network, Direction::ToBackup, "admin", None, vec![])
                    .await
                {
                    Ok(_) => {}
                    // The executor is still finishing yielded work.
                    Err(error) if error.status == 429 || error.code == "management_busy" => {
                        self.switch_queue
                            .insert(network, Deadline::now() + Wait::from_secs(1));
                    }
                    Err(error) => {
                        tracing::warn!(%network, code=%error.code, "backup switch admission failed");
                        self.switch_failed(network, Direction::ToBackup, &error)
                            .await;
                    }
                }
            } else if let Some(n) = self.inventory.networks.get_mut(&network)
                && n.progress
                    .as_ref()
                    .is_some_and(|p| p.stage == "switching_to_backup")
            {
                n.progress = None;
                bump(n);
                self.emit_network(network);
            }
            return;
        }
        let due = self
            .probes
            .iter()
            .find(|(_, p)| p.at <= now)
            .map(|(id, _)| *id);
        if let Some(network) = due {
            let Some(sender) = self.configuration_requests.as_ref() else {
                return;
            };
            let Ok(permit) = sender.try_reserve() else {
                return;
            };
            let id = Uuid::new_v4();
            self.configuration_work = Some(id);
            self.backup_network = Some(network);
            self.probing = Some((id, network));
            permit.send(Work {
                id,
                expected: self.configuration_revision,
                input: Input::Probe,
            });
        }
    }
    /// Admits a switch onto the management executor and records its receipt.
    async fn admit_switch(
        &mut self,
        network: Uuid,
        direction: Direction,
        principal: &str,
        request: Option<(Uuid, String, u64)>,
        incomplete_accepted: Vec<String>,
    ) -> ApiResult<Operation> {
        if self.configuration_work.is_some() || self.configuration_pending.is_some() {
            return Err(ApiError::new(
                409,
                "management_busy",
                "Another configuration, catalog, backup or recovery operation is active.",
            ));
        }
        if self.operations.len() >= self.operation_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "Operation retention quota prevents switching radios.",
            ));
        }
        let (target, target_id) = self.switch_target(network, direction)?;
        let permit = self
            .configuration_requests
            .as_ref()
            .ok_or_else(ApiError::unavailable)?
            .try_reserve()
            .map_err(|_| ApiError::new(429, "resource_limit", "Management executor is busy."))?;
        let (request_id, hash, timeout) = request.unwrap_or_else(|| {
            (
                Uuid::new_v4(),
                String::new(),
                SWITCH_WINDOW.as_millis() as u64,
            )
        });
        let timeout = Wait::from_millis(timeout).min(SWITCH_WINDOW);
        let at = now();
        let op = Operation {
            operation_id: Uuid::new_v4(),
            request_id,
            target: Target {
                kind: "network".into(),
                id: network.to_string(),
            },
            action: direction.action().into(),
            status: "running".into(),
            created_at: at.clone(),
            updated_at: at,
            deadline: (Utc::now() + Duration::milliseconds(timeout.as_millis() as i64))
                .to_rfc3339(),
            state_expectations: vec![],
            evidence: vec![
                json!({"kind":"coordinator_switch","direction":match direction {Direction::ToBackup=>"to_backup",Direction::ToMain=>"to_main"},"target_coordinator_id":target_id}),
            ],
            outcomes: vec![],
            result: None,
            error: None,
            progress: Some(Progress {
                stage: "inspecting_coordinator".into(),
                completed: 0,
                total: 3,
            }),
            principal_id: principal.into(),
            request_hash: if hash.is_empty() {
                crate::coordinator_recovery::fingerprint(&target, target_id)
            } else {
                hash
            },
        };
        // The restore journal requires the stopped owner; the network runs nowhere meanwhile.
        let mut inventory = self.inventory.clone();
        let n = inventory.networks.get_mut(&network).unwrap();
        n.state = "stopped".into();
        n.desired_state = "running".into();
        n.capabilities = None;
        n.diagnostic = None;
        n.error = None;
        n.lifecycle_operation = Some(op.operation_id);
        n.progress = Some(Progress {
            stage: match direction {
                Direction::ToBackup => "switching_to_backup",
                Direction::ToMain => "moving_back",
            }
            .into(),
            completed: 1,
            total: 3,
        });
        bump(n);
        self.inventory = self
            .store
            .commit_inventory(vec![op.clone()], inventory)
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.switching = Some(Active {
            id: op.operation_id,
            network,
            direction,
            expected: self.configuration_revision,
            deadline: Deadline::now() + timeout,
        });
        self.configuration_work = Some(op.operation_id);
        self.backup_network = Some(network);
        self.operations.insert(op.operation_id, op.clone());
        permit.send(Work {
            id: op.operation_id,
            expected: self.configuration_revision,
            input: Input::Switch(incomplete_accepted),
        });
        self.emit("operation", op.target.clone(), json!(op));
        self.emit_network(network);
        Ok(op)
    }
    /// Authority for journal steps of the active switch.
    pub(super) fn switch_operation(&self, id: Uuid, expected: i64) -> ApiResult<Operation> {
        let active = self
            .switching
            .as_ref()
            .filter(|a| a.id == id && a.expected == expected)
            .ok_or_else(ApiError::unavailable)?;
        let op = self.configuration_operation(id)?;
        let n = &self.inventory.networks[&active.network];
        if Deadline::now() >= active.deadline
            || self.stopping.borrow().is_some()
            || self.configuration_revision != expected
            || self.backup_network != Some(active.network)
            || self.radios.contains_key(&active.network)
            || self.network_transitions.contains_key(&active.network)
            || n.state != "stopped"
            || n.lifecycle_operation != Some(id)
            || !self.policy(&op.principal_id).is_ok_and(|p| {
                ["read", "backup.manage", "network.manage"]
                    .iter()
                    .all(|s| p.require(s).is_ok())
                    && p.target(&self.inventory, &op.target)
            })
        {
            return Err(ApiError::new(
                409,
                "switch_authority_changed",
                "The network, its settings or the switch deadline changed; the switch stopped.",
            ));
        }
        Ok(op)
    }
    /// The switch receipt, active or already marked succeeded by the journal's final commit;
    /// terminal operations keep only compact metadata in memory.
    async fn switch_receipt(&self, id: Uuid) -> Option<Operation> {
        self.retained_operation(id).await.ok().flatten()
    }
    pub(super) fn switching(&self, id: Uuid) -> bool {
        self.switching.as_ref().is_some_and(|a| a.id == id)
    }
    /// Applies a verified switch to the stored network, inside the journal's final commit.
    pub(super) fn switched(&self, id: Uuid, n: &mut Network, intent: &crate::recovery::Intent) {
        let Some(active) = self.switching.as_ref().filter(|a| a.id == id) else {
            return;
        };
        let target = intent.target_coordinator_id;
        n.backend = intent.target_backend.clone();
        n.coordinator_id = Some(target);
        n.coordinator_name = self.config.radio(target).map(|r| r.name());
        n.desired_state = "running".into();
        n.reconnect_status = None;
        n.on_backup = match active.direction {
            Direction::ToMain => None,
            Direction::ToBackup => Some(BackupRun {
                main_coordinator_id: self
                    .config
                    .networks
                    .iter()
                    .find(|v| v.id == n.id)
                    .and_then(|v| v.coordinator_id)
                    .unwrap_or(n.id),
                backup_coordinator_id: target,
                since: now(),
                address: if intent.target_coordinator_ieee.is_some() {
                    BackupAddress::Changed
                } else {
                    BackupAddress::Same
                },
                main_radio: MainRadio::Unreachable,
            }),
        };
    }
    async fn switch_failed(&mut self, network: Uuid, direction: Direction, error: &ApiError) {
        let uncertain = self.restores.contains_key(&network);
        let mut inventory = self.inventory.clone();
        let Some(n) = inventory.networks.get_mut(&network) else {
            return;
        };
        n.progress = None;
        n.capabilities = None;
        n.lifecycle_operation = self.restores.get(&network).map(|i| i.operation_id);
        match direction {
            Direction::ToBackup => {
                n.state = "disconnected".into();
                n.diagnostic = Some(CoordinatorDiagnostic::BackupSwitchFailed);
                n.error = Some(format!(
                    "Could not switch to the backup radio: {}",
                    error.message
                ));
            }
            Direction::ToMain => {
                n.state = "stopped".into();
                n.desired_state = "stopped".into();
                n.error = Some(format!(
                    "Could not move back to the main radio: {}",
                    error.message
                ));
            }
        }
        bump(n);
        match self.store.commit_inventory(vec![], inventory).await {
            Ok(saved) => self.inventory = saved,
            Err(error) => tracing::error!(%network, %error, "switch failure could not be recorded"),
        }
        // An uncertain automatic switch keeps its journal; retrying reconciles it. An address
        // takeover whose outcome is open is retried too, before any restore.
        if (uncertain || error.code == "backup_address_uncertain")
            && direction == Direction::ToBackup
        {
            self.switch_queue
                .insert(network, Deadline::now() + RETRY_PAUSE);
        }
        self.emit_network(network);
    }
    pub(super) async fn switch_control(&mut self, command: Control) -> ApiResult<Value> {
        match command {
            Control::Snapshot {
                id,
                expected,
                reply,
            } => {
                self.switch_operation(id, expected)?;
                let active = self.switching.as_ref().unwrap();
                let (network, direction, deadline) =
                    (active.network, active.direction, active.deadline);
                let (target, target_id) = self.switch_target(network, direction)?;
                let saved = self
                    .config
                    .networks
                    .iter()
                    .find(|n| n.id == network)
                    .unwrap();
                let release = match direction {
                    Direction::ToMain => self.inventory.networks[&network]
                        .on_backup
                        .as_ref()
                        .and_then(|run| self.config.radio(run.backup_coordinator_id))
                        .map(|r| r.resolved(saved)),
                    Direction::ToBackup => None,
                };
                let pending = self
                    .restores
                    .get(&network)
                    .filter(|i| i.target_coordinator_id == target_id)
                    .cloned();
                if self.restores.contains_key(&network) && pending.is_none() {
                    return Err(ApiError::new(
                        409,
                        "restore_unresolved",
                        "Another coordinator restore of this network is unresolved.",
                    ));
                }
                let _ = reply.send(Snapshot {
                    network: self.inventory.networks[&network].clone(),
                    target,
                    target_id,
                    direction,
                    takes_address: saved.backup_takes_address,
                    pending,
                    release,
                    deadline,
                });
                Ok(Value::Null)
            }
            Control::Complete {
                id,
                expected,
                error,
                address,
                backup_erased,
                address_released,
                incomplete,
            } => {
                let Some(active) = self.switching.take_if(|a| a.id == id) else {
                    return Ok(Value::Null);
                };
                self.configuration_work = None;
                self.backup_network = None;
                let network = active.network;
                let mut error = error;
                if error.is_none() {
                    let n = &self.inventory.networks[&network];
                    let landed = match active.direction {
                        Direction::ToBackup => n.on_backup.is_some(),
                        Direction::ToMain => n.on_backup.is_none(),
                    };
                    if !landed
                        || self.restores.contains_key(&network)
                        || expected != self.configuration_revision
                    {
                        error = Some(ApiError::unavailable());
                    }
                }
                if let Some(mut op) = self.switch_receipt(id).await {
                    op.status = if error.is_none() {
                        "succeeded"
                    } else if self.restores.contains_key(&network) {
                        "unknown"
                    } else {
                        "failed"
                    }
                    .into();
                    op.updated_at = now();
                    op.progress = None;
                    op.error = error.as_ref().map(ApiError::operation_error);
                    op.result = error.is_none().then(|| {
                        let mut result = json!({"network_id":network,"coordinator_id":self.inventory.networks[&network].coordinator_id,"address":address,"backup_erased":(active.direction==Direction::ToMain).then_some(backup_erased),"backup_address_released":address_released});
                        // Accepted devices the snapshot could not bring back completely.
                        if !incomplete.is_empty() {
                            result["security_state_verified"] = json!(false);
                            result["incomplete_devices"] = json!(incomplete);
                        }
                        result
                    });
                    if let Err(e) = self.store.operation(op.clone()).await {
                        tracing::error!(%network, error=%e, "switch receipt could not be saved");
                    }
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
                if let Some(error) = error {
                    tracing::warn!(%network, code=%error.code, message=%error.message, "coordinator switch failed");
                    self.switch_failed(network, active.direction, &error).await;
                    return Ok(Value::Null);
                }
                let mut inventory = self.inventory.clone();
                let n = inventory.networks.get_mut(&network).unwrap();
                if let (Some(run), Some(address)) = (n.on_backup.as_mut(), address) {
                    run.address = address;
                }
                n.state = "startup".into();
                n.desired_state = "running".into();
                n.lifecycle_operation = None;
                n.error = None;
                n.diagnostic = None;
                n.progress = Some(AttachStage::Transport.progress());
                bump(n);
                self.inventory = self
                    .store
                    .commit_inventory(vec![], inventory)
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                match active.direction {
                    Direction::ToBackup => {
                        tracing::warn!(%network, ?address, "network now runs on its backup radio");
                        self.probes.insert(
                            network,
                            Pacing {
                                at: Deadline::now(),
                                failures: 0,
                            },
                        );
                    }
                    Direction::ToMain => {
                        tracing::info!(%network, backup_erased, "network moved back to its main radio");
                        self.probes.remove(&network);
                    }
                }
                if self.start_network_worker_raw(network).await.is_err() {
                    self.switch_failed(
                        network,
                        active.direction,
                        &ApiError::new(
                            503,
                            "recovery_storage_unavailable",
                            "Could not invalidate the checkpoint before radio ownership.",
                        ),
                    )
                    .await;
                }
                self.emit_network(network);
                Ok(Value::Null)
            }
            Control::Probe { id, reply } => {
                let (_, network) = self
                    .probing
                    .filter(|(p, _)| *p == id)
                    .ok_or_else(ApiError::unavailable)?;
                let n = self
                    .inventory
                    .networks
                    .get(&network)
                    .ok_or_else(ApiError::unavailable)?;
                let run = n.on_backup.as_ref().ok_or_else(ApiError::unavailable)?;
                let saved = self
                    .config
                    .networks
                    .iter()
                    .find(|v| v.id == network)
                    .ok_or_else(ApiError::unavailable)?;
                let main = self
                    .config
                    .radio(run.main_coordinator_id)
                    .ok_or_else(ApiError::unavailable)?
                    .resolved(saved);
                let _ = reply.send(Probe {
                    network: n.clone(),
                    main,
                    deadline: Deadline::now() + PROBE_WINDOW,
                });
                Ok(Value::Null)
            }
            Control::Probed { id, main } => {
                let Some((_, network)) = self.probing.take_if(|(p, _)| *p == id) else {
                    return Ok(Value::Null);
                };
                self.configuration_work = None;
                self.backup_network = None;
                let Some(state) = main else {
                    if let Some(p) = self.probes.get_mut(&network) {
                        p.failures = p.failures.saturating_add(1);
                        p.at = Deadline::now() + probe_pause(p.failures);
                    }
                    return Ok(Value::Null);
                };
                self.probes.remove(&network);
                let mut inventory = self.inventory.clone();
                if let Some(run) = inventory
                    .networks
                    .get_mut(&network)
                    .and_then(|n| n.on_backup.as_mut())
                    && run.main_radio != state
                {
                    run.main_radio = state;
                    bump(inventory.networks.get_mut(&network).unwrap());
                    self.inventory = self
                        .store
                        .commit_inventory(vec![], inventory)
                        .await
                        .map_err(|_| ApiError::unavailable())?;
                    self.emit_network(network);
                }
                Ok(Value::Null)
            }
        }
    }
    /// User actions: switch to the backup radio now, or move back to the main radio.
    pub(super) async fn submit_switch(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        if principal == "mqtt" && !self.config.backup.mqtt_recovery {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "MQTT coordinator recovery is disabled.",
            ));
        }
        let policy = self.policy(principal)?;
        for scope in ["read", "backup.manage", "network.manage"] {
            policy.require(scope)?;
        }
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "Network not found."))?;
        if request.expected_revision.as_ref() != Some(&n.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "Network revision changed.",
            ));
        }
        let direction = if request.action == "network.move_back" {
            Direction::ToMain
        } else {
            Direction::ToBackup
        };
        let pending = self
            .restores
            .contains_key(&network)
            .then(|| self.pending_switch(network) == Some(direction));
        if pending == Some(false) {
            return Err(ApiError::new(
                409,
                "restore_unresolved",
                "Verify the unresolved coordinator restore before changing this network.",
            ));
        }
        if self.radios.contains_key(&network)
            || self.network_transitions.contains_key(&network)
            || !matches!(n.state.as_str(), "stopped" | "disconnected")
        {
            return Err(ApiError::new(
                409,
                "network_stop_required",
                "Stop this network before switching radios.",
            ));
        }
        match direction {
            Direction::ToBackup if pending.is_none() => self.failover_ready(network)?,
            Direction::ToMain if pending.is_none() => {
                let run = n.on_backup.as_ref().ok_or_else(|| {
                    ApiError::new(409, "not_on_backup", "This network runs on its main radio.")
                })?;
                match run.main_radio {
                    MainRadio::Released | MainRadio::Stopped => {}
                    MainRadio::Unreachable => {
                        return Err(ApiError::new(
                            409,
                            "main_radio_unreachable",
                            "The main radio has not answered since the switch; check that it is connected and powered.",
                        ));
                    }
                    MainRadio::OtherNetwork => {
                        return Err(ApiError::new(
                            409,
                            "main_radio_occupied",
                            "The main radio now holds a different Zigbee network.",
                        ));
                    }
                }
            }
            _ => {}
        }
        self.switch_queue.remove(&network);
        let incomplete_accepted = crate::coordinator_recovery::accepted_devices(&request);
        let op = self
            .admit_switch(
                network,
                direction,
                principal,
                Some((request.request_id, hash, request.timeout_ms)),
                incomplete_accepted,
            )
            .await?;
        Ok(accepted(&op))
    }
    /// After a daemon restart: resume an interrupted switch, and keep probing main radios.
    pub(super) fn resume_failover(&mut self) {
        let networks: Vec<_> = self.restores.keys().copied().collect();
        for network in networks {
            if self.pending_switch(network) == Some(Direction::ToBackup) {
                self.switch_queue.insert(network, Deadline::now());
            }
        }
        for n in self.inventory.networks.values() {
            if n.on_backup
                .as_ref()
                .is_some_and(|r| r.main_radio == MainRadio::Unreachable)
            {
                self.probes.insert(
                    n.id,
                    Pacing {
                        at: Deadline::now(),
                        failures: 0,
                    },
                );
            }
        }
    }
}
