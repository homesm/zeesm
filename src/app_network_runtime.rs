//! Per-network transitions share the actor; stopped networks own no worker or timer.
use super::*;
use std::time::Duration as Wait;
use tokio::time::Instant as Deadline;

pub(super) fn action(name: &str) -> bool {
    matches!(name, "network.start" | "network.stop" | "network.restart")
}
use crate::coordinator_checkpoint::{Report as CheckpointReport, Snapshot as CheckpointSnapshot};
/// Concurrent stopped-coordinator captures outside the management executor; each holds one
/// coordinator session for at most its capture deadline.
const CAPTURE_LANES: usize = 2;
/// Bound of a capture that continues after its Stop finished; an export allows as long.
const FOLLOW_UP: Wait = Wait::from_secs(120);
/// A lane reports by event before its deadline; this much later it is given up.
const LANE_GRACE: Wait = Wait::from_secs(2);
const SAVING: &str = "saving_checkpoint";
/// A running stopped-coordinator capture; dropping it stops the task and its session.
pub(super) struct CaptureLane {
    id: Uuid,
    network: Uuid,
    transport: String,
    expected: i64,
    deadline: Deadline,
    /// The follow-up operation it runs for; none while it runs inside Stop's window.
    follow_up: Option<Uuid>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for CaptureLane {
    fn drop(&mut self) {
        self.task.abort();
    }
}
/// A capture Stop could not finish within its window, waiting for a free lane.
pub(super) struct FollowUp {
    operation: Uuid,
    deadline: Deadline,
}

enum Phase {
    Checkpoint {
        pairing_closed: bool,
        dispatched: bool,
    },
    Starting {
        ready: bool,
    },
    Stopping {
        closure: Option<Uuid>,
        pending: Option<Box<radio::Command>>,
        pairing_closed: bool,
    },
}
pub(super) struct Transition {
    operation: Uuid,
    deadline: Deadline,
    stop_deadline: Deadline,
    retry: Option<Deadline>,
    phase: Phase,
    checkpoint: Option<CheckpointReport>,
    /// Why the transition failed, when more than its code is known.
    failure: Option<ApiError>,
}
pub(super) async fn wait(deadline: Option<Deadline>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}
pub(super) fn target(network: Uuid) -> Target {
    Target {
        kind: "network".into(),
        id: network.to_string(),
    }
}
fn bump(n: &mut Network) {
    n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
}
/// The loaded configuration gives an established network a radio its coordinator state cannot
/// move to; the same change through the settings is refused with this code.
pub(super) fn migration_required() -> ApiError {
    ApiError::new(
        422,
        "migration_required",
        "The configuration assigns this network a radio that cannot take its coordinator state. Assign its previous radio again, or a Z-Stack, EmberZNet, ZigbeeHostStack, deCONZ or ESPZB radio and move the network there with network.recover.",
    )
}
impl Actor {
    pub(super) async fn start_network_worker(&mut self, network: Uuid) -> anyhow::Result<()> {
        if self.automatic_start_supported(network) {
            self.queue_automatic_start(network);
            return Ok(());
        }
        self.start_network_worker_raw(network).await
    }
    pub(super) async fn start_network_worker_raw(&mut self, network: Uuid) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.restores.contains_key(&network) && !self.creations.contains_key(&network),
            "unresolved restore prevents network startup"
        );
        anyhow::ensure!(
            !self.migration_blocked.contains(&network),
            "the configured radio cannot take this network's coordinator state"
        );
        let Some(config) = self.network_radio(network) else {
            return Ok(());
        };
        // This commit must precede transport ownership, including every restart.
        self.store
            .recovery(crate::recovery::Change::Invalidate { network })
            .await
            .map_err(|_| anyhow::anyhow!("could not invalidate stale coordinator checkpoints"))?;
        // A new owner session can transmit; an earlier closing reading no longer bounds it.
        self.closing_counters.remove(&network);
        // A device that left is not known to the radio: it returns through its join interview.
        let known = self
            .inventory
            .descriptors
            .iter()
            .filter(|(id, _)| {
                self.inventory
                    .resources
                    .get(id)
                    .is_some_and(|r| r.network_id == network && r.left_at.is_none())
            })
            .map(|(_, d)| d.clone())
            .collect();
        let events = self.radio_events.network();
        self.reconnect_switches
            .insert(network, events.slow_switch());
        self.fast_poll.insert(network, events.fast_poll());
        self.radios.insert(
            network,
            radio::start(
                config,
                self.config.device_limit(),
                &self.config.host_stack,
                known,
                events,
            ),
        );
        Ok(())
    }
    pub(super) fn current_radio_event(&self, event: &radio::events::Queued) -> bool {
        // OTA jobs use their own sender; their events are matched to the active job.
        matches!(
            event.event,
            radio::Event::Ota { .. }
                | radio::Event::StartInspection { .. }
                | radio::Event::CheckpointCaptured { .. }
        ) || matches!(&event.event, radio::Event::Progress { id, .. } if self.ota_radio_owned(*id))
            || self
                .radios
                .values()
                .any(|worker| worker.generation == event.generation)
    }
    pub(super) fn emit_network(&mut self, network: Uuid) {
        if let Some(n) = self.inventory.networks.get(&network) {
            self.emit("network", target(network), json!(n));
        }
    }
    /// Show the link-key table use a just-saved checkpoint counted. Like the reconnection
    /// status, it is runtime information: it changes no revision and is stored with the next
    /// inventory commit.
    pub(super) fn key_table_saved(&mut self, network: Uuid, table: Option<crate::model::KeyTable>) {
        let Some(table) = table else {
            return;
        };
        if let Some(n) = self.inventory.networks.get_mut(&network)
            && n.key_table.as_ref() != Some(&table)
        {
            n.key_table = Some(table);
            self.emit_network(network);
        }
    }
    /// Show the security counters a just-saved checkpoint or snapshot recorded. Like the
    /// key table, it changes no revision and is stored with the next inventory commit.
    pub(super) fn security_saved(&mut self, network: Uuid, security: crate::model::SecurityState) {
        if let Some(n) = self.inventory.networks.get_mut(&network)
            && n.security.as_ref() != Some(&security)
        {
            n.security = Some(security);
            self.emit_network(network);
        }
    }
    pub(super) fn operation_network(&self, op: &Operation) -> Option<Uuid> {
        if let Some(i) = self.inventory.group_intents.get(&op.operation_id) {
            return Some(i.group.network_id);
        }
        if let Some(i) = self.inventory.binding_intents.get(&op.operation_id) {
            return Some(i.binding.network_id);
        }
        if let Some(i) = self.inventory.scene_intents.get(&op.operation_id) {
            return Some(i.scene.network_id);
        }
        self.target_network(&op.target)
    }
    pub(super) fn target_network(&self, target: &Target) -> Option<Uuid> {
        let id = target.id.parse::<Uuid>().ok()?;
        match target.kind.as_str() {
            "network" => Some(id),
            "resource" => self.inventory.resource_metadata(id).map(|r| r.network_id),
            "component" => self
                .inventory
                .resources_with_removed()
                .find(|r| r.components.iter().any(|c| c.id == id))
                .map(|r| r.network_id),
            "group" => self.inventory.groups.get(&id).map(|v| v.network_id),
            "binding" => self.inventory.bindings.get(&id).map(|v| v.network_id),
            "scene" => self.inventory.scenes.get(&id).map(|v| v.network_id),
            _ => None,
        }
    }
    pub(super) fn interrupted_network(
        &self,
        inventory: &mut Inventory,
        network: Uuid,
        queued_only: bool,
        except: Uuid,
    ) -> Vec<Operation> {
        self.operations.values().filter(|op| op.operation_id != except && op.active()
            && (!queued_only || op.status == "queued") && self.operation_network(op) == Some(network))
            .map(|original| {
                let mut op = original.clone();
                let queued = op.status == "queued";
                op.status = if queued { "cancelled" } else { "unknown" }.into();
                op.updated_at = now();
                op.error = Some(json!({"code":if queued {"network_stopped"} else {"network_stop_uncertain"},
                    "message":if queued {"network stopped before execution"} else {"network stopped before final evidence; no replay"}}));
                crate::groups::interrupted(inventory, op.operation_id, &op.status);
                crate::bindings::interrupted(inventory, op.operation_id, &op.status);
                crate::scenes::interrupted(inventory, op.operation_id, &op.status);
                op
            }).collect()
    }
    pub(super) fn publish_network_operations(&mut self, network: Uuid, writes: Vec<Operation>) {
        for op in writes {
            let id = op.operation_id;
            self.operations.insert(id, op.clone());
            self.emit("operation", op.target.clone(), json!(op));
        }
        // Management intents can have changed alongside cancellation/uncertainty.
        for id in self
            .inventory
            .groups
            .values()
            .filter(|v| v.network_id == network)
            .map(|v| v.id)
            .collect::<Vec<_>>()
        {
            self.emit_group(id);
        }
        for id in self
            .inventory
            .bindings
            .values()
            .filter(|v| v.network_id == network)
            .map(|v| v.id)
            .collect::<Vec<_>>()
        {
            self.emit_binding(id);
        }
        for id in self
            .inventory
            .scenes
            .values()
            .filter(|v| v.network_id == network)
            .map(|v| v.id)
            .collect::<Vec<_>>()
        {
            self.emit_scene(id);
        }
        self.emit_network(network);
    }
    pub(super) async fn submit_network(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        if let Some(transition) = self.network_transitions.get(&network) {
            return Err(ApiError::new(
                409,
                "network_transition_conflict",
                format!(
                    "network transition {} is still active",
                    transition.operation
                ),
            ));
        }
        if self.configuration_work.is_some() && self.backup_network.is_none_or(|id| id == network) {
            return Err(ApiError::new(
                409,
                "configuration_conflict",
                "wait for configuration or catalog work to finish",
            ));
        }
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        if request.expected_revision.as_ref() != Some(&n.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "network revision changed",
            ));
        }
        if !self.config.networks.iter().any(|n| n.id == network) {
            return Err(ApiError::unavailable());
        }
        if request.action != "network.stop" && self.network_radio(network).is_none() {
            return Err(ApiError::new(
                409,
                "coordinator_unassigned",
                "Assign a coordinator before starting this network.",
            ));
        }
        if request.action != "network.stop" && self.migration_blocked.contains(&network) {
            return Err(migration_required());
        }
        let deadline = Deadline::now() + Wait::from_millis(request.timeout_ms);
        let stop_deadline = deadline.min(Deadline::now() + Wait::from_secs(10));
        let stopping = request.action != "network.start";
        let ready = n.state == "ready";
        let has_worker = self.radios.contains_key(&network);
        let already = if stopping {
            !has_worker && request.action == "network.stop"
        } else {
            ready
        };
        let at = now();
        let op = Operation {
            progress: Some(Progress { stage: if already { "complete" } else if stopping { "draining" } else { "opening_transport" }.into(), completed: u16::from(already), total: 1 }),
            state_expectations: vec![], operation_id: Uuid::new_v4(), request_id: request.request_id,
            target: request.target.clone(), action: request.action.clone(), status: if already {"succeeded"} else {"running"}.into(),
            created_at: at.clone(), updated_at: at.clone(), deadline: (Utc::now()+Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![json!({"kind":"durable_local_commit","at":at,"source":"network_runtime"})], outcomes: vec![],
            result: already.then(|| json!({"network_id":network,"state":if stopping {"stopped"} else {"ready"},"already_in_state":true})),
            error: None, principal_id: principal.into(), request_hash: hash,
        };
        let mut inventory = self.inventory.clone();
        let mut writes = if stopping {
            self.interrupted_network(&mut inventory, network, true, op.operation_id)
        } else {
            vec![]
        };
        let n = inventory.networks.get_mut(&network).unwrap();
        // An explicit lifecycle operation replaces automatic reconnection.
        n.reconnect_status = None;
        if already && stopping && n.state == "disconnected" {
            // A worker released after giving up leaves nothing running.
            n.state = "stopped".into();
            n.diagnostic = None;
            n.error = None;
        }
        n.desired_state = if request.action == "network.stop" {
            "stopped"
        } else {
            "running"
        }
        .into();
        n.lifecycle_operation = (!already).then_some(op.operation_id);
        n.progress = (!already).then(|| op.progress.clone()).flatten();
        if !already {
            n.state = if self.restores.contains_key(&network) {
                "stopped"
            } else if stopping {
                "stopping"
            } else {
                "startup"
            }
            .into();
            if !has_worker {
                n.capabilities = None;
                n.diagnostic = None;
                n.error = None;
                n.blank_radio = None;
            }
        }
        bump(n);
        writes.push(op.clone());
        self.inventory = self
            .store
            .commit_inventory(writes.clone(), inventory)
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.reconnect_clear(network);
        self.publish_network_operations(network, writes);
        if already {
            return Ok(accepted(&op));
        }
        let phase = if stopping {
            self.availability(network, false);
            self.dirty = true;
            let closure = (ready && has_worker).then(Uuid::new_v4);
            let pending = closure.map(|id| {
                Box::new(radio::Command {
                    _reservation: None,
                    id,
                    ieee: None,
                    endpoint: None,
                    address: None,
                    deadline: stop_deadline,
                    request: OperationRequest {
                        request_id: id,
                        admit_before: now(),
                        target: target(network),
                        action: "network.permit_join".into(),
                        arguments: json!({"seconds":0}),
                        timeout_ms: request.timeout_ms.min(10_000),
                        expected_revision: None,
                        confirm_within_ms: None,
                    },
                })
            });
            Phase::Stopping {
                closure,
                pending,
                pairing_closed: false,
            }
        } else {
            Phase::Starting { ready: false }
        };
        if !stopping && !has_worker {
            self.begin_start(network, op.operation_id, deadline).await?;
            return Ok(accepted(&op));
        }
        self.network_transitions.insert(
            network,
            Transition {
                operation: op.operation_id,
                deadline,
                stop_deadline,
                retry: None,
                phase,
                checkpoint: None,
                failure: None,
            },
        );
        Ok(accepted(&op))
    }
    /// Open the coordinator for a Start operation already recorded on the network.
    pub(super) async fn begin_start(
        &mut self,
        network: Uuid,
        operation: Uuid,
        deadline: Deadline,
    ) -> ApiResult<()> {
        self.network_transitions.insert(
            network,
            Transition {
                operation,
                deadline,
                stop_deadline: deadline.min(Deadline::now() + Wait::from_secs(10)),
                retry: None,
                phase: Phase::Starting { ready: false },
                checkpoint: None,
                failure: None,
            },
        );
        if self.start_network_worker(network).await.is_err() {
            self.finish_network(network, false, "recovery_storage_unavailable", false)
                .await
                .map_err(|_| ApiError::unavailable())?;
        }
        Ok(())
    }
    /// Record why a transition failed before it finishes.
    pub(super) fn transition_failure(&mut self, network: Uuid, error: &ApiError) {
        if let Some(t) = self.network_transitions.get_mut(&network) {
            t.failure = Some(error.clone());
        }
    }
    pub(super) fn network_transition_context(&self, network: Uuid) -> Option<(Uuid, Deadline)> {
        self.network_transitions.get(&network).and_then(|t| {
            matches!(t.phase, Phase::Starting { .. }).then_some((t.operation, t.deadline))
        })
    }
    fn transition_authorized(&self, transition: &Transition) -> bool {
        let op = self
            .operations
            .get(&transition.operation)
            .expect("active lifecycle operation");
        self.policy(&op.principal_id).is_ok_and(|p| {
            p.require("network.manage").is_ok() && p.target(&self.inventory, &op.target)
        })
    }
    pub(super) fn network_deadline(&self) -> Option<Deadline> {
        self.network_transitions
            .values()
            .map(|t| {
                if let Some(retry) = t.retry {
                    return retry;
                }
                match t.phase {
                    // The lane reports by event; the timer only gives up on a lost one.
                    Phase::Checkpoint {
                        dispatched: true, ..
                    } if t.checkpoint.is_none() => t.stop_deadline + LANE_GRACE,
                    Phase::Starting { .. } => t.deadline,
                    Phase::Stopping { .. } | Phase::Checkpoint { .. } => t.stop_deadline,
                }
            })
            .chain(
                self.follow_ups
                    .values()
                    .map(|f| (Deadline::now() + Wait::from_millis(200)).min(f.deadline)),
            )
            .chain(
                self.capture_lanes
                    .values()
                    .filter(|l| l.follow_up.is_some())
                    .map(|l| l.deadline + LANE_GRACE),
            )
            .chain(self.automatic_start_deadline())
            .chain(self.reconnect_deadline())
            .chain(self.failover_deadline())
            .min()
    }
    pub(super) async fn drive_networks(&mut self) {
        self.drive_reconnects().await;
        self.drive_failover().await;
        if let Err(error) = self.drive_follow_ups().await {
            tracing::error!(%error, "checkpoint follow-up persistence failed");
        }
        for network in self.network_transitions.keys().copied().collect::<Vec<_>>() {
            if self.network_transitions[&network]
                .retry
                .is_some_and(|at| at > Deadline::now())
            {
                continue;
            }
            if let Err(error) = self.drive_network(network).await {
                tracing::error!(%network,%error,"network transition persistence failed");
                if let Some(t) = self.network_transitions.get_mut(&network) {
                    t.retry = Some(Deadline::now() + Wait::from_secs(1));
                }
            }
        }
    }
    async fn drive_network(&mut self, network: Uuid) -> anyhow::Result<()> {
        let t = &self.network_transitions[&network];
        let authorized = self.transition_authorized(t);
        let id = t.operation;
        match t.phase {
            Phase::Checkpoint {
                pairing_closed,
                dispatched,
            } => {
                if !dispatched && self.network_transitions[&network].checkpoint.is_none() {
                    self.dispatch_network_checkpoint(network, authorized)
                        .await?;
                } else if dispatched
                    && self.network_transitions[&network].checkpoint.is_none()
                    && Deadline::now()
                        >= self.network_transitions[&network].stop_deadline + LANE_GRACE
                {
                    // The lane never reported; stopping it closes its session.
                    self.capture_lanes.remove(&network);
                    self.network_transitions
                        .get_mut(&network)
                        .unwrap()
                        .checkpoint = Some(CheckpointReport::DeadlineElapsed);
                }
                if self.network_transitions[&network].checkpoint.is_some() {
                    self.resume_after_checkpoint(network, pairing_closed)
                        .await?;
                }
            }
            Phase::Starting { ready } => {
                if !authorized || Deadline::now() >= t.deadline || ready {
                    let success = authorized && ready && Deadline::now() < t.deadline;
                    if !success {
                        self.radios.remove(&network);
                        self.end_ota(network).await?;
                        tokio::task::yield_now().await;
                        self.availability(network, false);
                    }
                    self.finish_network(
                        network,
                        success,
                        if !authorized {
                            "credential_unavailable"
                        } else {
                            "network_start_timeout"
                        },
                        false,
                    )
                    .await?;
                }
            }
            Phase::Stopping { .. } => {
                let t = self.network_transitions.get_mut(&network).unwrap();
                let Phase::Stopping {
                    closure, pending, ..
                } = &mut t.phase
                else {
                    unreachable!()
                };
                if let Some(command) = pending.take() {
                    if authorized && let Some(worker) = self.radios.get(&network) {
                        match worker.try_reserve() {
                            Ok(permit) => {
                                permit.send(*command);
                            }
                            Err(mpsc::error::TrySendError::Full(())) => *pending = Some(command),
                            Err(mpsc::error::TrySendError::Closed(_)) => *closure = None,
                        }
                    } else {
                        *closure = None;
                    }
                }
                let t = &self.network_transitions[&network];
                let Phase::Stopping {
                    closure,
                    pairing_closed,
                    ..
                } = t.phase
                else {
                    unreachable!()
                };
                let stop_deadline = t.stop_deadline;
                // A device-driven OTA job or a firmware check is not queued radio work; Stop
                // interrupts it.
                let drained = closure.is_none()
                    && !self.operations.values().any(|op| {
                        op.operation_id != id
                            && op.active()
                            && !matches!(
                                op.action.as_str(),
                                "device.ota.update"
                                    | "device.ota.check"
                                    | "network.ota.check"
                                    | "vendor.upload_schedule"
                            )
                            && self.operation_network(op) == Some(network)
                    });
                if !authorized || drained || Deadline::now() >= stop_deadline {
                    self.retain_closing_counters(network).await;
                    self.radios.remove(&network);
                    self.end_ota(network).await?;
                    tokio::task::yield_now().await;
                    if authorized {
                        self.prepare_network_checkpoint(network, pairing_closed)
                            .await?;
                    } else {
                        self.finish_network(
                            network,
                            false,
                            "credential_unavailable",
                            pairing_closed,
                        )
                        .await?;
                    }
                }
            }
        }
        Ok(())
    }
    async fn prepare_network_checkpoint(
        &mut self,
        network: Uuid,
        pairing_closed: bool,
    ) -> anyhow::Result<()> {
        // The drain keeps its ten seconds; an explicit Stop then gives the snapshot up to 30
        // seconds of its own (slow links and firmware that must start networking). Restart
        // keeps two thirds of the time it has left, up to 20 seconds, for starting again (a
        // Z-Stack coordinator over a VPN link took 11 seconds to start) and gives the capture
        // the rest: a capture that cannot finish in that window is reported, not a failed
        // Restart. A capture that ends early leaves all of its time to the start.
        let restart = self
            .operations
            .get(&self.network_transitions[&network].operation)
            .is_some_and(|op| op.action == "network.restart");
        let t = self.network_transitions.get_mut(&network).unwrap();
        let drained = Deadline::now();
        let window = if restart {
            let left = t.deadline.saturating_duration_since(drained);
            let start = Wait::from_secs(20).min(left * 2 / 3);
            Wait::from_secs(30).min(left.saturating_sub(start))
        } else {
            Wait::from_secs(30)
        };
        t.stop_deadline = t.deadline.min(drained + window);
        let t = &self.network_transitions[&network];
        let id = t.operation;
        let eligibility = self.checkpoint_snapshot(network, t.stop_deadline);
        if let Err(report) = eligibility {
            self.network_transitions
                .get_mut(&network)
                .unwrap()
                .checkpoint = Some(report);
            return self.resume_after_checkpoint(network, pairing_closed).await;
        }
        let mut inventory = self.inventory.clone();
        let mut writes = self.interrupted_network(&mut inventory, network, false, id);
        let n = inventory.networks.get_mut(&network).unwrap();
        n.state = "stopped".into();
        n.capabilities = None;
        n.progress = Some(Progress {
            stage: "capturing_checkpoint".into(),
            completed: 0,
            total: 1,
        });
        if pairing_closed {
            n.close_pairing();
        }
        bump(n);
        let mut op = self
            .operations
            .get(&id)
            .expect("active lifecycle operation")
            .clone();
        op.progress = n.progress.clone();
        op.updated_at = now();
        writes.push(op);
        self.inventory = self
            .store
            .commit_inventory(writes.clone(), inventory)
            .await?;
        self.publish_network_operations(network, writes);
        let t = self.network_transitions.get_mut(&network).unwrap();
        t.phase = Phase::Checkpoint {
            pairing_closed,
            dispatched: false,
        };
        t.retry = Some(Deadline::now());
        Ok(())
    }
    fn checkpoint_snapshot(
        &self,
        network: Uuid,
        deadline: Deadline,
    ) -> Result<CheckpointSnapshot, CheckpointReport> {
        if self.restores.contains_key(&network) || self.creations.contains_key(&network) {
            return Err(CheckpointReport::UnresolvedSecurity);
        }
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or(CheckpointReport::IdentityUnavailable)?;
        if n.coordinator_identity.is_none() {
            return Err(CheckpointReport::IdentityUnavailable);
        }
        let config = self
            .network_radio(network)
            .ok_or(CheckpointReport::IdentityUnavailable)?;
        if !crate::backup_radio::checkpoint_supported(&config.backend) {
            return Err(CheckpointReport::BackendUnavailable);
        }
        Ok(CheckpointSnapshot {
            network: n.clone(),
            config,
            deadline,
            evidence: self.closing_counters.get(&network).copied(),
        })
    }
    async fn dispatch_network_checkpoint(
        &mut self,
        network: Uuid,
        authorized: bool,
    ) -> anyhow::Result<()> {
        let deadline = self.network_transitions[&network].stop_deadline;
        let snapshot = if !authorized {
            Err(CheckpointReport::AuthorityChanged)
        } else if Deadline::now() >= deadline {
            // Not dispatched: this network's coordinator stayed busy or no lane was free for
            // the whole window, or the window left no time at all.
            Err(if self.capture_lane_ready(network) {
                CheckpointReport::DeadlineElapsed
            } else {
                CheckpointReport::Deferred
            })
        } else {
            self.checkpoint_snapshot(network, deadline)
        };
        let report = match snapshot {
            Err(report) => Some(report),
            Ok(snapshot) => {
                // Another network's management work never holds this capture back.
                if self.capture_lane_ready(network) {
                    self.admit_capture_lane(network, snapshot, None);
                    if let Phase::Checkpoint { dispatched, .. } =
                        &mut self.network_transitions.get_mut(&network).unwrap().phase
                    {
                        *dispatched = true;
                    }
                }
                None
            }
        };
        let t = self.network_transitions.get_mut(&network).unwrap();
        t.checkpoint = report;
        t.retry = if matches!(
            t.phase,
            Phase::Checkpoint {
                dispatched: false,
                ..
            }
        ) && report.is_none()
        {
            Some((Deadline::now() + Wait::from_millis(100)).min(deadline))
        } else {
            None
        };
        Ok(())
    }
    /// A capture may open this network's coordinator now: no configuration change is
    /// activating, no management work, radio switch or other capture involves this network
    /// or its radio, and a lane is free.
    fn capture_lane_ready(&self, network: Uuid) -> bool {
        self.configuration_pending.is_none()
            && self.backup_network != Some(network)
            && self.switching.as_ref().is_none_or(|a| a.network != network)
            && !self.switch_queue.contains_key(&network)
            && !self.capture_holds(network)
            && self.capture_lanes.len() < CAPTURE_LANES
    }
    /// A capture, or one stopped but not yet ended, holds this network's coordinator.
    pub(super) fn capture_holds(&self, network: Uuid) -> bool {
        let transport = self.network_radio(network).map(|c| c.transport);
        self.capture_lanes
            .values()
            .chain(&self.released_captures)
            .any(|l| {
                (l.network == network || transport.as_ref() == Some(&l.transport))
                    && !l.task.is_finished()
            })
    }
    fn admit_capture_lane(
        &mut self,
        network: Uuid,
        snapshot: CheckpointSnapshot,
        follow_up: Option<Uuid>,
    ) {
        let id = Uuid::new_v4();
        let transport = snapshot.config.transport.clone();
        let deadline = snapshot.deadline;
        let task = tokio::spawn(crate::coordinator_checkpoint::lane(
            snapshot,
            self.store.clone(),
            id,
            self.radio_events.network(),
        ));
        self.capture_lanes.insert(
            network,
            CaptureLane {
                id,
                network,
                transport,
                expected: self.configuration_revision,
                deadline,
                follow_up,
                task,
            },
        );
    }
    /// A capture lane's result: Stop's or Restart's checkpoint, or a follow-up's snapshot.
    pub(super) async fn checkpoint_captured(
        &mut self,
        network: Uuid,
        id: Uuid,
        result: Result<Box<crate::recovery::Checkpoint>, CheckpointReport>,
    ) -> anyhow::Result<()> {
        if self.capture_lanes.get(&network).is_none_or(|l| l.id != id) {
            return Ok(());
        }
        let lane = self.capture_lanes.remove(&network).expect("checked lane");
        let current = lane.expected == self.configuration_revision
            && !self.radios.contains_key(&network)
            && self.stopping.borrow().is_none();
        if let Some(operation) = lane.follow_up {
            return self
                .finish_follow_up(network, operation, lane.expected, current, result)
                .await;
        }
        let Some(t) = self.network_transitions.get(&network).filter(|t| {
            matches!(
                t.phase,
                Phase::Checkpoint {
                    dispatched: true,
                    ..
                }
            ) && t.checkpoint.is_none()
        }) else {
            return Ok(());
        };
        let report = if !current || !self.transition_authorized(t) {
            CheckpointReport::AuthorityChanged
        } else if Deadline::now() >= t.stop_deadline {
            CheckpointReport::DeadlineElapsed
        } else {
            match result {
                Err(report) => report,
                Ok(value) => {
                    let key_table = value.key_table();
                    let security = value.security_state();
                    let saved = self
                        .store
                        .recovery(crate::recovery::Change::Checkpoint {
                            expected: lane.expected,
                            value,
                        })
                        .await;
                    match saved {
                        Ok(crate::recovery::Outcome::Checkpoint(Some(_))) => {
                            self.key_table_saved(network, key_table);
                            self.security_saved(network, security);
                            CheckpointReport::Saved
                        }
                        _ => CheckpointReport::StorageFailed,
                    }
                }
            }
        };
        self.network_transitions
            .get_mut(&network)
            .unwrap()
            .checkpoint = Some(report);
        Ok(())
    }
    /// A Stop whose capture missed its window queues one more capture of the stopped
    /// coordinator, bounded like an export, as its own operation.
    fn follow_up_operation(&self, network: Uuid, stop: &Operation) -> Option<Operation> {
        let config = self.network_radio(network)?;
        let n = self.inventory.networks.get(&network)?;
        let at = now();
        Some(Operation {
            operation_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            target: target(network),
            action: "network.backup".into(),
            status: "queued".into(),
            created_at: at.clone(),
            updated_at: at,
            deadline: (Utc::now() + Duration::milliseconds(FOLLOW_UP.as_millis() as i64))
                .to_rfc3339(),
            state_expectations: vec![],
            evidence: vec![
                json!({"kind":"checkpoint_follow_up","parent_operation_id":stop.operation_id}),
            ],
            outcomes: vec![],
            result: None,
            error: None,
            progress: Some(Progress {
                stage: "queued".into(),
                completed: 0,
                total: 2,
            }),
            principal_id: stop.principal_id.clone(),
            request_hash: crate::coordinator_recovery::fingerprint(
                &config,
                n.coordinator_id.unwrap_or(network),
            ),
        })
    }
    fn follow_up_authorized(&self, op: &Operation) -> bool {
        self.policy(&op.principal_id).is_ok_and(|p| {
            p.require("network.manage").is_ok() && p.target(&self.inventory, &op.target)
        })
    }
    /// The network is still stopped and loaded: it has not started, been removed or saved.
    fn follow_up_current(&self, network: Uuid) -> bool {
        self.inventory
            .networks
            .get(&network)
            .is_some_and(|n| n.state == "stopped")
            && !self.radios.contains_key(&network)
    }
    /// Other work on the stopped network holds it for now; the follow-up waits.
    fn follow_up_held(&self, network: Uuid) -> bool {
        self.network_transitions.contains_key(&network)
            || self.restores.contains_key(&network)
            || self.creations.contains_key(&network)
            || self
                .inventory
                .networks
                .get(&network)
                .is_some_and(|n| n.lifecycle_operation.is_some())
            || !self.capture_lane_ready(network)
    }
    /// A follow-up is queued or capturing for this network.
    pub(super) fn follow_up_active(&self, network: Uuid) -> bool {
        self.follow_ups.contains_key(&network)
            || self
                .capture_lanes
                .get(&network)
                .is_some_and(|l| l.follow_up.is_some())
    }
    async fn drive_follow_ups(&mut self) -> anyhow::Result<()> {
        self.released_captures.retain(|l| !l.task.is_finished());
        // A follow-up lane that never reported is given up.
        for network in self
            .capture_lanes
            .iter()
            .filter(|(_, l)| l.follow_up.is_some() && Deadline::now() >= l.deadline + LANE_GRACE)
            .map(|(n, _)| *n)
            .collect::<Vec<_>>()
        {
            let lane = self.capture_lanes.remove(&network).unwrap();
            self.finish_follow_up(
                network,
                lane.follow_up.unwrap(),
                lane.expected,
                true,
                Err(CheckpointReport::DeadlineElapsed),
            )
            .await?;
        }
        for network in self.follow_ups.keys().copied().collect::<Vec<_>>() {
            let follow = &self.follow_ups[&network];
            let (operation, deadline) = (follow.operation, follow.deadline);
            let Some(op) = self
                .operations
                .get(&operation)
                .filter(|op| op.active())
                .cloned()
            else {
                self.follow_ups.remove(&network);
                continue;
            };
            let refused = if !self.follow_up_current(network) {
                Some(Err(CheckpointReport::UnresolvedSecurity))
            } else if !self.follow_up_authorized(&op) {
                Some(Err(CheckpointReport::AuthorityChanged))
            } else if Deadline::now() >= deadline {
                Some(Err(CheckpointReport::Deferred))
            } else if self.follow_up_held(network) {
                None
            } else {
                match self.checkpoint_snapshot(network, deadline) {
                    Err(report) => Some(Err(report)),
                    Ok(snapshot) => {
                        let mut op = op;
                        op.status = "running".into();
                        op.updated_at = now();
                        op.progress = Some(Progress {
                            stage: "capturing_coordinator".into(),
                            completed: 1,
                            total: 2,
                        });
                        self.store.operation(op.clone()).await?;
                        self.operations.insert(operation, op.clone());
                        self.emit("operation", op.target.clone(), json!(op));
                        self.follow_ups.remove(&network);
                        self.admit_capture_lane(network, snapshot, Some(operation));
                        continue;
                    }
                }
            };
            if let Some(result) = refused {
                self.follow_ups.remove(&network);
                let expected = self.configuration_revision;
                self.finish_follow_up(network, operation, expected, true, result)
                    .await?;
            }
        }
        Ok(())
    }
    /// Settle a follow-up: retain its snapshot, or record why it could not be taken and warn
    /// on the network while it stays stopped.
    async fn finish_follow_up(
        &mut self,
        network: Uuid,
        operation: Uuid,
        expected: i64,
        current: bool,
        result: Result<Box<crate::recovery::Checkpoint>, CheckpointReport>,
    ) -> anyhow::Result<()> {
        let Some(mut op) = self
            .operations
            .get(&operation)
            .filter(|op| op.active())
            .cloned()
        else {
            return Ok(());
        };
        let current = current
            && self.follow_up_current(network)
            && !self.network_transitions.contains_key(&network)
            && !self.restores.contains_key(&network)
            && !self.creations.contains_key(&network);
        op.updated_at = now();
        let report = match result {
            _ if !current => Err(CheckpointReport::UnresolvedSecurity),
            _ if !self.follow_up_authorized(&op) => Err(CheckpointReport::AuthorityChanged),
            Err(report) => Err(report),
            Ok(value) if !value.matches_network(&self.inventory.networks[&network]) => {
                Err(CheckpointReport::CaptureFailed)
            }
            Ok(value) => {
                let key_table = value.key_table();
                let security = value.security_state();
                let mut result = json!({"network_id":network,"captured_at":value.metadata.captured_at,"retained":true,"restorable":value.metadata.restorable,"source_state":"stopped"});
                let incomplete = crate::coordinator_recovery::incomplete_devices(&value);
                if !incomplete.is_empty() {
                    result["incomplete_devices"] = json!(incomplete);
                }
                if let Some(table) = &key_table {
                    result["key_table"] = json!({"used":table.used,"size":table.size});
                }
                let mut saved = op.clone();
                saved.status = "succeeded".into();
                saved.progress = Some(Progress {
                    stage: "saved".into(),
                    completed: 2,
                    total: 2,
                });
                saved.result = Some(result);
                saved.evidence.push(json!({"kind":"durable_local_commit","source":"coordinator_snapshot","at":saved.updated_at}));
                match self
                    .store
                    .recovery(crate::recovery::Change::Snapshot {
                        expected,
                        value,
                        operation: Box::new(saved.clone()),
                    })
                    .await
                {
                    Ok(_) => {
                        self.key_table_saved(network, key_table);
                        self.security_saved(network, security);
                        op = saved;
                        Ok(())
                    }
                    Err(_) => Err(CheckpointReport::StorageFailed),
                }
            }
        };
        let warning = match report {
            Ok(()) => None,
            Err(report) => {
                // A network that changed or started again owes no warning; the capture just
                // no longer applies.
                let (code, message) = if current {
                    (
                        serde_json::to_value(report)?,
                        json!(report.warning().unwrap_or("Coordinator capture failed.")),
                    )
                } else {
                    (
                        json!("checkpoint_cancelled"),
                        json!(
                            "The network started or changed before its stopped coordinator was captured."
                        ),
                    )
                };
                op.status = if current { "failed" } else { "cancelled" }.into();
                op.progress = Some(Progress {
                    stage: "failed".into(),
                    completed: 2,
                    total: 2,
                });
                op.error = Some(json!({"code":code,"message":message}));
                self.store.operation(op.clone()).await?;
                current.then(|| report.warning()).flatten()
            }
        };
        self.operations.insert(operation, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        // Runtime information like the reconnection status: no revision change; stored with
        // the next inventory commit.
        if let Some(n) = self.inventory.networks.get_mut(&network) {
            if n.progress.as_ref().is_some_and(|p| p.stage == SAVING) {
                n.progress = None;
            }
            if let Some(warning) = warning {
                n.error = Some(match n.error.take() {
                    Some(prior) => format!("{prior} {warning}"),
                    None => warning.into(),
                });
            }
            self.emit_network(network);
        }
        Ok(())
    }
    /// Stop a running follow-up capture and wait, briefly, until its coordinator session has
    /// closed; one that does not end at once holds the coordinator until it has.
    async fn stop_follow_up_lane(&mut self, network: Uuid) -> Option<(Uuid, Deadline)> {
        if self
            .capture_lanes
            .get(&network)
            .is_none_or(|l| l.follow_up.is_none())
        {
            return None;
        }
        let mut lane = self.capture_lanes.remove(&network).unwrap();
        lane.task.abort();
        let stopped = (lane.follow_up.unwrap(), lane.deadline);
        if tokio::time::timeout(Wait::from_secs(1), &mut lane.task)
            .await
            .is_err()
        {
            self.released_captures.push(lane);
        }
        Some(stopped)
    }
    /// A later request on a stopped network comes first, as automatic backups yield: a running
    /// follow-up capture stops before the request runs and waits until the request's work no
    /// longer holds the coordinator. It ends if the network starts or goes, or a backup saves
    /// the checkpoint instead; otherwise it captures again within its original bound.
    pub(super) async fn pause_follow_up(&mut self, network: Uuid) -> ApiResult<()> {
        let Some((operation, deadline)) = self.stop_follow_up_lane(network).await else {
            return Ok(());
        };
        self.follow_ups.insert(
            network,
            FollowUp {
                operation,
                deadline,
            },
        );
        if let Some(mut op) = self
            .operations
            .get(&operation)
            .filter(|op| op.active())
            .cloned()
        {
            op.updated_at = now();
            op.progress = Some(Progress {
                stage: "queued".into(),
                completed: 0,
                total: 2,
            });
            self.store
                .operation(op.clone())
                .await
                .map_err(|_| ApiError::unavailable())?;
            self.operations.insert(operation, op.clone());
            self.emit("operation", op.target.clone(), json!(op));
        }
        Ok(())
    }
    /// A backup of the stopped network saved its checkpoint, so its follow-up is not needed.
    pub(super) async fn replace_follow_up(&mut self, network: Uuid) -> ApiResult<()> {
        self.end_follow_up(
            network,
            "checkpoint_replaced",
            "A later backup of the stopped coordinator saved its recovery checkpoint.",
        )
        .await
    }
    async fn end_follow_up(&mut self, network: Uuid, code: &str, message: &str) -> ApiResult<()> {
        let operation = match self.follow_ups.remove(&network) {
            Some(follow) => Some(follow.operation),
            None => self.stop_follow_up_lane(network).await.map(|(id, _)| id),
        };
        let Some(id) = operation else {
            return Ok(());
        };
        if let Some(mut op) = self.operations.get(&id).filter(|op| op.active()).cloned() {
            op.status = "cancelled".into();
            op.updated_at = now();
            op.error = Some(json!({"code":code,"message":message}));
            self.store
                .operation(op.clone())
                .await
                .map_err(|_| ApiError::unavailable())?;
            self.operations.insert(id, op.clone());
            self.emit("operation", op.target.clone(), json!(op));
        }
        if let Some(n) = self.inventory.networks.get_mut(&network)
            && n.progress.as_ref().is_some_and(|p| p.stage == SAVING)
        {
            n.progress = None;
            self.emit_network(network);
        }
        Ok(())
    }
    /// Stop every capture for shutdown and wait until their sessions have closed; queued and
    /// running follow-ups are cancelled.
    pub(super) async fn release_captures(&mut self, until: Deadline) -> anyhow::Result<()> {
        for network in self
            .capture_lanes
            .iter()
            .filter(|(_, l)| l.follow_up.is_some())
            .map(|(n, _)| *n)
            .chain(self.follow_ups.keys().copied())
            .collect::<Vec<_>>()
        {
            self.end_follow_up(
                network,
                "shutdown_cancelled",
                "The daemon stopped before the stopped coordinator was captured.",
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        }
        let lanes = std::mem::take(&mut self.capture_lanes);
        self.released_captures.extend(lanes.into_values());
        for lane in &mut self.released_captures {
            lane.task.abort();
            let _ = tokio::time::timeout_at(until, &mut lane.task).await;
        }
        self.released_captures.clear();
        Ok(())
    }
    async fn resume_after_checkpoint(
        &mut self,
        network: Uuid,
        pairing_closed: bool,
    ) -> anyhow::Result<()> {
        let t = &self.network_transitions[&network];
        let id = t.operation;
        let authorized = self.transition_authorized(t);
        let restart = self
            .operations
            .get(&id)
            .expect("active lifecycle operation")
            .action
            == "network.restart"
            && authorized
            && Deadline::now() < t.deadline;
        if restart {
            let mut inventory = self.inventory.clone();
            let n = inventory.networks.get_mut(&network).unwrap();
            n.state = "startup".into();
            n.progress = Some(AttachStage::Transport.progress());
            bump(n);
            self.inventory = self.store.commit_inventory(vec![], inventory).await?;
            self.emit_network(network);
            let t = self.network_transitions.get_mut(&network).unwrap();
            t.phase = Phase::Starting { ready: false };
            t.retry = None;
            if self.start_network_worker(network).await.is_err() {
                self.finish_network(network, false, "recovery_storage_unavailable", false)
                    .await?;
            }
        } else {
            self.finish_network(
                network,
                authorized
                    && self
                        .operations
                        .get(&id)
                        .expect("active lifecycle operation")
                        .action
                        == "network.stop",
                if !authorized {
                    "credential_unavailable"
                } else {
                    "network_restart_timeout"
                },
                pairing_closed,
            )
            .await?;
        }
        Ok(())
    }
    pub(super) fn checkpoint_operation(&self, id: Uuid) -> bool {
        self.network_transitions
            .values()
            .any(|t| t.operation == id && matches!(t.phase, Phase::Checkpoint { .. }))
    }
    pub(super) fn shutdown_checkpoint_networks(&self) -> Vec<Uuid> {
        self.inventory
            .networks
            .keys()
            .filter(|id| {
                self.radios.contains_key(id)
                    || self
                        .network_transitions
                        .get(id)
                        .is_some_and(|t| matches!(t.phase, Phase::Checkpoint { .. }))
            })
            .copied()
            .collect()
    }
    /// Bound the counters an Ember owner may have used before its link is released for
    /// the stopped capture. One short read on the live link; no link is retained afterwards.
    pub(super) async fn retain_closing_counters(&mut self, network: Uuid) {
        // A host-stack network writes its state with the frame counters heard since the last
        // write, takes its radio off the air and stops before its worker is released.
        #[cfg(feature = "radio-zhs")]
        if let Some(lease) = self
            .radios
            .get(&network)
            .and_then(|r| r.host.as_ref())
            .and_then(|s| s.lease())
            && let Err(error) = lease.close(Deadline::now() + Wait::from_secs(1)).await
        {
            tracing::warn!(%network, error=%format!("{error:#}"), "host stack did not write its final state before stopping");
        }
        #[cfg(feature = "radio-ezsp")]
        let value = match self
            .radios
            .get(&network)
            .and_then(|r| r.capture.as_ref())
            .and_then(|s| s.lease())
        {
            Some(lease) => crate::backends::ezsp_backup::closing_counters(
                lease.link,
                Deadline::now() + Wait::from_secs(1),
            )
            .await
            .map_err(|error| tracing::warn!(%network,%error,"closing counter read failed; checkpoint will not be restorable"))
            .ok(),
            None => None,
        };
        #[cfg(not(feature = "radio-ezsp"))]
        let value = None;
        match value {
            Some(value) => {
                self.closing_counters.insert(network, value);
            }
            None => {
                self.closing_counters.remove(&network);
            }
        }
    }
    pub(super) async fn capture_shutdown_checkpoints(
        &mut self,
        networks: Vec<Uuid>,
        deadline: Deadline,
    ) -> anyhow::Result<bool> {
        let expected = match &self.configuration_pending {
            Some(pending) => pending
                .operation
                .result
                .as_ref()
                .and_then(|result| result["configuration_revision"].as_str())
                .and_then(|revision| revision.parse::<i64>().ok())
                .ok_or_else(|| {
                    anyhow::anyhow!("committed configuration revision missing during shutdown")
                })?,
            None => self.configuration_revision,
        };
        let mut failed = false;
        let eligible: Vec<_> = networks
            .into_iter()
            .filter(|n| self.checkpoint_snapshot(*n, deadline).is_ok())
            .collect();
        let this = &*self;
        let reports = in_turns(eligible, deadline, |network, until| {
            let snapshot = this
                .checkpoint_snapshot(network, until)
                .expect("prevalidated shutdown checkpoint");
            async move {
                match crate::coordinator_checkpoint::capture(snapshot, &this.store).await {
                    Ok(value) => match this
                        .store
                        .recovery(crate::recovery::Change::Checkpoint { expected, value })
                        .await
                    {
                        Ok(crate::recovery::Outcome::Checkpoint(Some(_))) => {
                            CheckpointReport::Saved
                        }
                        _ => CheckpointReport::StorageFailed,
                    },
                    Err(report) => report,
                }
            }
        })
        .await;
        for (network, report) in reports {
            if let Some(warning) = report.warning() {
                failed = true;
                let n = self.inventory.networks.get_mut(&network).unwrap();
                n.error = Some(match n.error.take() {
                    Some(prior) => format!("{prior} {warning}"),
                    None => warning.into(),
                });
            }
            tracing::info!(%network,checkpoint_refresh=?serde_json::to_value(report).unwrap(),"shutdown checkpoint capture completed");
        }
        if failed {
            self.store.inventory(self.inventory.clone()).await?;
        }
        Ok(failed)
    }
    pub(super) async fn finish_network(
        &mut self,
        network: Uuid,
        success: bool,
        error: &str,
        pairing_closed: bool,
    ) -> anyhow::Result<()> {
        let t = &self.network_transitions[&network];
        let checkpoint = t.checkpoint;
        let failure = t.failure.clone();
        let mut op = self
            .operations
            .get(&t.operation)
            .expect("active lifecycle operation")
            .clone();
        let stopped = !self.radios.contains_key(&network);
        if stopped {
            self.availability(network, false);
        }
        let mut inventory = self.inventory.clone();
        let mut writes = if stopped {
            self.interrupted_network(&mut inventory, network, false, op.operation_id)
        } else {
            vec![]
        };
        let n = inventory.networks.get_mut(&network).unwrap();
        n.state = if stopped { "stopped" } else { "ready" }.into();
        n.lifecycle_operation = None;
        n.progress = None;
        if stopped {
            n.capabilities = None;
            n.desired_state = "stopped".into();
            if pairing_closed {
                n.close_pairing();
            }
            if n.permit_join_until.is_some() && !pairing_closed {
                n.error = Some("coordinator session stopped; pairing closure unconfirmed".into());
            }
        }
        bump(n);
        op.status = if success { "succeeded" } else { "failed" }.into();
        op.updated_at = now();
        op.progress = Some(Progress {
            stage: if success { "complete" } else { "failed" }.into(),
            completed: 1,
            total: 1,
        });
        op.result = Some(
            json!({"network_id":network,"state":n.state,"pairing_closed":pairing_closed,"autostart":n.autostart}),
        );
        // A Stop whose capture missed its window continues it after the network is down.
        let follow_up = (stopped
            && success
            && op.action == "network.stop"
            && matches!(
                checkpoint,
                Some(CheckpointReport::Deferred | CheckpointReport::DeadlineElapsed)
            ))
        .then(|| self.follow_up_operation(network, &op))
        .flatten();
        if let Some(report) = checkpoint {
            op.result.as_mut().unwrap()["checkpoint_refresh"] = json!(report);
            if let Some(follow) = &follow_up {
                op.result.as_mut().unwrap()["checkpoint_follow_up"] = json!(follow.operation_id);
                n.progress = Some(Progress {
                    stage: SAVING.into(),
                    completed: 0,
                    total: 1,
                });
            } else if stopped && let Some(warning) = report.warning() {
                n.error = Some(match n.error.take() {
                    Some(prior) => format!("{prior} {warning}"),
                    None => warning.into(),
                });
            }
        }
        op.error = (!success).then(|| match &failure {
            Some(f) => {
                let mut e = json!({"code":f.code,"message":f.message});
                if let Some(details) = &f.details {
                    e["details"] = details.clone();
                }
                e
            }
            None => {
                json!({"code":error,"message":"network transition did not complete; coordinator session released"})
            }
        });
        if success && !stopped {
            op.evidence
                .push(json!({"kind":"coordinator_ready","at":op.updated_at,"source":n.backend}));
        }
        op.evidence.push(
            json!({"kind":"durable_local_commit","at":op.updated_at,"source":"network_runtime"}),
        );
        writes.push(op);
        let follow_up = follow_up.map(|follow| {
            writes.push(follow.clone());
            FollowUp {
                operation: follow.operation_id,
                deadline: Deadline::now() + FOLLOW_UP,
            }
        });
        self.inventory = self
            .store
            .commit_inventory(writes.clone(), inventory)
            .await?;
        self.network_transitions.remove(&network);
        if let Some(follow) = follow_up {
            self.follow_ups.insert(network, follow);
        }
        self.publish_network_operations(network, writes);
        Ok(())
    }
    pub(super) async fn network_radio_event(&mut self, event: radio::Event) -> anyhow::Result<()> {
        let closure_id = match &event {
            radio::Event::Started { id, .. }
            | radio::Event::Completed { id, .. }
            | radio::Event::Failed { id, .. }
            | radio::Event::Expired { id }
            | radio::Event::Transmitted { id, .. } => Some(*id),
            _ => None,
        };
        if let Some((network, authorized)) = closure_id.and_then(|id| {
            self.network_transitions.iter().find_map(|(n, t)| {
                if matches!(&t.phase,Phase::Stopping{closure:Some(v),..} if *v==id) {
                    Some((*n, self.transition_authorized(t)))
                } else {
                    None
                }
            })
        }) {
            let t = self.network_transitions.get_mut(&network).unwrap();
            let Phase::Stopping {
                closure,
                pairing_closed,
                ..
            } = &mut t.phase
            else {
                unreachable!()
            };
            match event {
                radio::Event::Started { permit, .. } => {
                    let _ = permit.send(authorized && Deadline::now() < t.stop_deadline);
                }
                radio::Event::Completed { result, .. } => {
                    *pairing_closed = result.get("permit_join_until") == Some(&Value::Null);
                    *closure = None;
                }
                radio::Event::Failed { .. } | radio::Event::Expired { .. } => *closure = None,
                _ => {}
            }
            return Ok(());
        }
        let stopped_network = match &event {
            radio::Event::TopologyPage { network, .. }
            | radio::Event::Identity { network, .. }
            | radio::Event::Online { network, .. }
            | radio::Event::Offline { network, .. }
            | radio::Event::Overloaded { network }
            | radio::Event::InputLost { network }
            | radio::Event::InventoryPage { network, .. }
            | radio::Event::Device { network, .. }
            | radio::Event::InterviewFailed { network, .. }
            | radio::Event::Left { network, .. }
            | radio::Event::Rejoined { network, .. }
            | radio::Event::Heard { network, .. }
            | radio::Event::Undelivered { network, .. }
            | radio::Event::TimeRequested { network, .. }
            | radio::Event::AttachProgress { network, .. }
            | radio::Event::Reports { network, .. }
            | radio::Event::ClusterCommand { network, .. } => Some(*network),
            _ => None,
        }
        .is_some_and(|n| {
            self.network_transitions
                .get(&n)
                .is_some_and(|t| matches!(t.phase, Phase::Stopping { .. }))
        });
        if stopped_network {
            if let radio::Event::Identity { permit, .. } = event {
                let _ = permit.send(Err("network stopping".into()));
            }
            return Ok(());
        }
        if let radio::Event::Offline { network, .. } | radio::Event::Overloaded { network } = &event
            && let Some(t) = self.network_transitions.get_mut(network)
            && let Phase::Starting { ready } = &mut t.phase
        {
            *ready = false;
        }
        let online = match &event {
            radio::Event::Online { network, .. } => Some(*network),
            _ => None,
        };
        let settings_failed = match &event {
            radio::Event::Offline {
                network,
                diagnostic: CoordinatorDiagnostic::SettingsFailed,
            } => Some(*network),
            _ => None,
        };
        // A host-stack network the host holds no record of has nothing to reconnect to.
        let missing = match &event {
            radio::Event::Offline {
                network,
                diagnostic: CoordinatorDiagnostic::BlankRadio,
            } => Some(*network),
            _ => None,
        };
        // A Start whose coordinator answers that it runs no network and has none saved ends now:
        // retrying until the Start's deadline cannot change that answer.
        let blank_start = match &event {
            radio::Event::Offline {
                network,
                diagnostic: CoordinatorDiagnostic::NoSavedNetwork,
            } if self
                .network_transitions
                .get(network)
                .is_some_and(|t| matches!(t.phase, Phase::Starting { .. })) =>
            {
                Some(*network)
            }
            _ => None,
        };
        // A failed settings write requires an explicit retry, so it is not reconnected.
        let failed = match &event {
            radio::Event::Offline { network, .. }
                if settings_failed.is_none() && missing.is_none() && blank_start.is_none() =>
            {
                Some(*network)
            }
            radio::Event::Overloaded { network } => Some(*network),
            _ => None,
        };
        let give_up = failed.is_some_and(|n| self.reconnect_failure(n));
        let revision = failed
            .and_then(|n| self.inventory.networks.get(&n))
            .map(|n| n.revision.clone());
        self.radio_event(event).await?;
        if let Some(network) = missing {
            return self.host_network_missing(network).await;
        }
        if let Some(network) = blank_start {
            self.radios.remove(&network);
            self.end_ota(network).await?;
            tokio::task::yield_now().await;
            self.availability(network, false);
            self.reconnect_clear(network);
            self.transition_failure(
                network,
                &ApiError::new(
                    409,
                    "no_saved_network",
                    CoordinatorDiagnostic::NoSavedNetwork.message(),
                ),
            );
            return self
                .finish_network(network, false, "no_saved_network", false)
                .await;
        }
        if let Some(network) = online {
            self.reconnect_clear(network);
        }
        if let Some(network) = failed {
            if give_up {
                self.reconnect_gave_up(network).await?;
                return Ok(());
            }
            // Repeated failures leave the state unchanged; publish the new attempt.
            if self.reconnects.contains_key(&network)
                && let Some(n) = self.inventory.networks.get_mut(&network)
                && Some(&n.revision) == revision.as_ref()
            {
                bump(n);
                self.emit_network(network);
            }
        }
        if let Some(network) = settings_failed {
            // Require an explicit retry after a failed settings write/readback.
            // A new connection must not convert this failed Start into success.
            self.radios.remove(&network);
            if self
                .network_transitions
                .get(&network)
                .is_some_and(|t| matches!(t.phase, Phase::Starting { .. }))
            {
                self.finish_network(network, false, "network_settings_failed", false)
                    .await?;
            }
            return Ok(());
        }
        for n in self
            .network_transitions
            .iter()
            .filter_map(|(n, t)| matches!(t.phase, Phase::Stopping { .. }).then_some(*n))
            .collect::<Vec<_>>()
        {
            self.availability(n, false);
        }
        if let Some(network) = online
            && let Some(t) = self.network_transitions.get_mut(&network)
            && let Phase::Starting { ready } = &mut t.phase
        {
            *ready = true;
        }
        Ok(())
    }
}
/// Runs each capture with an even share of the time left before `deadline`. One that ran out of
/// its share, as a capture that projects past it gives up at once, goes again after the others
/// with all the time they left, so a slow coordinator neither takes the others' time nor is
/// denied what remains. Each network is reported once.
async fn in_turns<F, Fut>(
    mut pending: Vec<Uuid>,
    deadline: Deadline,
    mut capture: F,
) -> Vec<(Uuid, CheckpointReport)>
where
    F: FnMut(Uuid, Deadline) -> Fut,
    Fut: std::future::Future<Output = CheckpointReport>,
{
    let (mut reports, mut again, mut second) = (vec![], vec![], false);
    loop {
        let Some(network) = pending.pop() else {
            if second || again.is_empty() {
                return reports;
            }
            second = true;
            pending = std::mem::take(&mut again);
            continue;
        };
        let share =
            deadline.saturating_duration_since(Deadline::now()) / (pending.len() as u32 + 1);
        let report = capture(network, Deadline::now() + share).await;
        if matches!(report, CheckpointReport::DeadlineElapsed)
            && !second
            && Deadline::now() < deadline
        {
            again.push(network);
            continue;
        }
        reports.push((network, report));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    /// A capture that needs `needs`: it gives up at once when its window is shorter, as a
    /// Z-Stack capture does when its address table projects past the deadline.
    async fn projected(needs: Wait, until: Deadline) -> CheckpointReport {
        if until.saturating_duration_since(Deadline::now()) < needs {
            return CheckpointReport::DeadlineElapsed;
        }
        tokio::time::sleep(needs).await;
        CheckpointReport::Saved
    }
    #[tokio::test(start_paused = true)]
    async fn a_capture_that_outgrows_its_share_saves_with_the_time_the_others_left() {
        let start = Deadline::now();
        let deadline = start + Wait::from_secs(30);
        let (fast, other, slow) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut windows = vec![];
        let reports = in_turns(vec![fast, other, slow], deadline, |network, until| {
            windows.push((network, until.duration_since(Deadline::now())));
            let needs = Wait::from_secs(if network == slow { 15 } else { 1 });
            projected(needs, until)
        })
        .await;
        assert_eq!(
            windows,
            [
                (slow, Wait::from_secs(10)),
                (other, Wait::from_secs(15)),
                (fast, Wait::from_secs(29)),
                (slow, Wait::from_secs(28)),
            ]
        );
        assert_eq!(
            reports,
            [
                (other, CheckpointReport::Saved),
                (fast, CheckpointReport::Saved),
                (slow, CheckpointReport::Saved),
            ]
        );
        assert_eq!(Deadline::now() - start, Wait::from_secs(17));
    }
    #[tokio::test(start_paused = true)]
    async fn a_capture_that_outgrows_all_remaining_time_is_reported_once() {
        let deadline = Deadline::now() + Wait::from_secs(30);
        let (fast, slow) = (Uuid::new_v4(), Uuid::new_v4());
        let mut attempts = 0;
        let reports = in_turns(vec![fast, slow], deadline, |network, until| {
            attempts += 1;
            let needs = Wait::from_secs(if network == slow { 40 } else { 1 });
            projected(needs, until)
        })
        .await;
        assert_eq!(attempts, 3);
        assert_eq!(
            reports,
            [
                (fast, CheckpointReport::Saved),
                (slow, CheckpointReport::DeadlineElapsed),
            ]
        );
    }
}
