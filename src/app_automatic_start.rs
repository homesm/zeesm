//! Bounded pending starts: one per configured network, no additional idle task.
//!
//! A start first inspects the coordinator read-only in a bounded per-network task, outside
//! the management executor, so another network's backup, catalog or settings work never
//! delays it. Only a restore of a blank coordinator (or of an interrupted restore) goes to
//! the executor, which inspects again before writing and stays exclusive with configuration
//! activation and every other management write.
use super::*;
use crate::{
    configuration_apply::{Input, Work},
    coordinator_start::{Control, Snapshot, Verdict},
};
use tokio::time::Instant as Deadline;
/// Concurrent start inspections; each holds one coordinator session briefly.
const LANES: usize = 2;
/// Pause before trying again to inspect a coordinator that is busy or out of lanes.
const LANE_RETRY: std::time::Duration = std::time::Duration::from_millis(200);
/// How long the daemon's own start of a network may take once its inspection decided to
/// restore a blank coordinator: the bound of an explicit recovery or export.
const AUTOSTART_RESTORE: std::time::Duration = std::time::Duration::from_secs(120);
#[derive(Clone, Copy)]
pub(super) struct Pending {
    parent: Option<Uuid>,
    deadline: Deadline,
    retry: Deadline,
    /// The inspection found a blank coordinator or an interrupted restore: the start waits
    /// for the management executor, which inspects again and restores.
    restore: bool,
}
/// A running read-only start inspection; dropping it stops the task and its session.
pub(super) struct Lane {
    id: Uuid,
    expected: i64,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Lane {
    fn drop(&mut self) {
        self.task.abort();
    }
}
#[derive(Clone, Copy)]
pub(super) struct Active {
    pub id: Uuid,
    network: Uuid,
    pending: Pending,
    expected: i64,
}
impl Actor {
    pub(super) fn automatic_start_supported(&self, network: Uuid) -> bool {
        self.configuration_requests.is_some()
            && self
                .inventory
                .networks
                .get(&network)
                .is_some_and(|n| n.coordinator_identity.is_some())
            && self
                .network_radio(network)
                .is_some_and(|n| crate::backup_radio::restore_supported(&n.backend))
    }
    pub(super) fn automatic_restore_enabled(&self, network: Uuid) -> bool {
        self.automatic_start_supported(network)
            && self.config.networks.iter().any(|n| {
                n.id == network && n.recovery == crate::config::RecoveryPolicy::RestoreBlank
            })
    }
    pub(super) fn queue_automatic_start(&mut self, network: Uuid) {
        let now = Deadline::now();
        let (parent, deadline) = self
            .network_transition_context(network)
            .map_or((None, now + inspection_window()), |(id, deadline)| {
                (Some(id), deadline)
            });
        self.automatic_starts.entry(network).or_insert(Pending {
            parent,
            deadline,
            retry: now,
            restore: false,
        });
    }
    /// A start inspection may open this network's coordinator now: no configuration change
    /// is activating, no management work, backup-radio switch or stopped capture involves
    /// this network or its radio, and a lane is free. Probes of a main radio while the
    /// network runs on its backup radio open only that main radio, so they do not hold a
    /// start back; a due switch waits for a running inspection instead (`drive_failover`).
    fn lane_ready(&self, network: Uuid) -> bool {
        self.configuration_pending.is_none()
            && self.backup_network != Some(network)
            && self.switching.as_ref().is_none_or(|a| a.network != network)
            && !self.switch_queue.contains_key(&network)
            && !self.capture_holds(network)
            && self.start_lanes.len() < LANES
    }
    fn admit_start_lane(&mut self, network: Uuid, pending: Pending) {
        let (Some(n), Ok(config)) = (
            self.inventory.networks.get(&network),
            self.recovery_config(network),
        ) else {
            if let Some(p) = self.automatic_starts.get_mut(&network) {
                p.retry = Deadline::now() + LANE_RETRY;
            }
            return;
        };
        let snapshot = Snapshot {
            network: n.clone(),
            config,
            pending: false,
            deadline: pending.deadline,
            devices: self.network_devices(network),
        };
        let id = Uuid::new_v4();
        let task = tokio::spawn(crate::coordinator_start::lane(
            snapshot,
            self.store.clone(),
            id,
            self.radio_events.network(),
        ));
        self.start_lanes.insert(
            network,
            Lane {
                id,
                expected: self.configuration_revision,
                task,
            },
        );
    }
    /// A start inspection's verdict: start the network, hand a restore to the executor, or
    /// fail the start with the inspection's reason.
    pub(super) async fn start_inspection_event(
        &mut self,
        network: Uuid,
        id: Uuid,
        verdict: Verdict,
    ) -> anyhow::Result<()> {
        if self.start_lanes.get(&network).is_none_or(|l| l.id != id) {
            return Ok(());
        }
        let lane = self.start_lanes.remove(&network).expect("checked lane");
        let Some(pending) = self.automatic_starts.get(&network).copied() else {
            return Ok(());
        };
        let error = if Deadline::now() >= pending.deadline {
            Some(ApiError::new(
                410,
                "network_start_timeout",
                "Coordinator startup deadline elapsed.",
            ))
        } else if !self.start_authorized(network, pending)
            || self.configuration_revision != lane.expected
        {
            Some(ApiError::new(
                409,
                "startup_authority_changed",
                "Startup authority, deadline or configuration changed; the coordinator was only inspected.",
            ))
        } else {
            match verdict {
                Verdict::Intact => None,
                Verdict::Restore => {
                    if let Some(p) = self.automatic_starts.get_mut(&network) {
                        p.restore = true;
                        p.retry = Deadline::now();
                        // The daemon's own start gives a restore the window of a recovery: a
                        // Z-Stack restore took 93 s over a 100 ms-per-request link. A start a
                        // client requested keeps the deadline the client chose.
                        if p.parent.is_none() {
                            p.deadline = p.deadline.max(Deadline::now() + AUTOSTART_RESTORE);
                        }
                    }
                    return Ok(());
                }
                Verdict::Refused(error) => Some(error),
            }
        };
        self.automatic_starts.remove(&network);
        let error = match error {
            Some(error) => Some(error),
            None => self.owned_start(network, pending.parent).await.err(),
        };
        match error {
            Some(error) => self
                .fail_automatic_start(network, &error)
                .await
                .map_err(|e| anyhow::anyhow!("{}", e.message)),
            None => {
                self.emit_network(network);
                Ok(())
            }
        }
    }
    /// Hand an inspected coordinator to its radio worker, keeping the network record owned by
    /// the start that asked for it.
    async fn owned_start(&mut self, network: Uuid, parent: Option<Uuid>) -> ApiResult<()> {
        let n = &self.inventory.networks[&network];
        if n.state != "startup" || n.desired_state != "running" || n.lifecycle_operation != parent {
            let mut inventory = self.inventory.clone();
            let n = inventory.networks.get_mut(&network).unwrap();
            n.state = "startup".into();
            n.desired_state = "running".into();
            n.error = None;
            n.blank_radio = None;
            if n.diagnostic == Some(CoordinatorDiagnostic::BlankRadio) {
                n.diagnostic = None;
            }
            n.lifecycle_operation = parent;
            n.progress = Some(AttachStage::Transport.progress());
            n.revision = (n
                .revision
                .parse::<u64>()
                .map_err(|_| ApiError::unavailable())?
                + 1)
            .to_string();
            self.inventory = self
                .store
                .commit_inventory(vec![], inventory)
                .await
                .map_err(|_| ApiError::unavailable())?;
        }
        self.start_network_worker_raw(network).await.map_err(|_| {
            ApiError::new(
                503,
                "recovery_storage_unavailable",
                "Could not invalidate the checkpoint before radio ownership.",
            )
        })
    }
    fn start_authorized(&self, network: Uuid, pending: Pending) -> bool {
        if Deadline::now() >= pending.deadline
            || self.stopping.borrow().is_some()
            || self.radios.contains_key(&network)
            || self.creations.contains_key(&network)
        {
            return false;
        }
        match pending.parent {
            Some(id) => {
                self.network_transition_context(network)
                    .is_some_and(|(parent, _)| parent == id)
                    && self.operations.get(&id).is_some_and(|op| {
                        self.policy(&op.principal_id).is_ok_and(|p| {
                            p.require("network.manage").is_ok()
                                && p.target(&self.inventory, &op.target)
                        })
                    })
            }
            None => {
                self.config
                    .networks
                    .iter()
                    .any(|n| n.id == network && n.autostart)
                    && self
                        .inventory
                        .networks
                        .get(&network)
                        .is_some_and(|n| n.desired_state == "running")
            }
        }
    }
    pub(super) fn automatic_start_operation(
        &self,
        id: Uuid,
        expected: i64,
    ) -> ApiResult<Operation> {
        self.check_automatic_start(id, expected)?;
        self.configuration_operation(id)
    }
    fn check_automatic_start(&self, id: Uuid, expected: i64) -> ApiResult<Active> {
        let active = self
            .automatic_start
            .filter(|a| a.id == id && a.expected == expected)
            .ok_or_else(ApiError::unavailable)?;
        if self.configuration_work != Some(id)
            || self.backup_network != Some(active.network)
            || self.configuration_revision != expected
            || !self.start_authorized(active.network, active.pending)
        {
            return Err(ApiError::new(
                409,
                "startup_authority_changed",
                "Startup authority, deadline or network ownership changed; coordinator execution is stopped.",
            ));
        }
        Ok(active)
    }
    pub(super) fn automatic_start_deadline(&self) -> Option<Deadline> {
        let executor_free =
            self.configuration_work.is_none() && self.configuration_pending.is_none();
        self.automatic_starts
            .iter()
            .map(|(network, p)| {
                // A running inspection reports by event; only its deadline needs a timer.
                if !self.start_lanes.contains_key(network) && (!p.restore || executor_free) {
                    p.retry.min(p.deadline)
                } else {
                    p.deadline
                }
            })
            .min()
    }
    pub(super) async fn drive_automatic_starts(&mut self) {
        let networks: Vec<_> = self.automatic_starts.keys().copied().collect();
        for network in networks {
            let pending = self.automatic_starts[&network];
            if pending.retry > Deadline::now() && pending.deadline > Deadline::now() {
                continue;
            }
            if !self.start_authorized(network, pending) {
                self.start_lanes.remove(&network);
                if self
                    .fail_automatic_start(
                        network,
                        &ApiError::new(
                            409,
                            "startup_authority_changed",
                            "Startup authority or deadline changed.",
                        ),
                    )
                    .await
                    .is_ok()
                {
                    self.automatic_starts.remove(&network);
                } else if let Some(p) = self.automatic_starts.get_mut(&network) {
                    p.retry = Deadline::now() + std::time::Duration::from_secs(1);
                    p.deadline = p.retry;
                }
                continue;
            }
            if self.start_lanes.contains_key(&network) || pending.retry > Deadline::now() {
                continue;
            }
            if !pending.restore && !self.restores.contains_key(&network) {
                // Inspect outside the management executor; only a restore needs it.
                if self.lane_ready(network) {
                    self.admit_start_lane(network, pending);
                } else if let Some(p) = self.automatic_starts.get_mut(&network) {
                    p.retry = Deadline::now() + LANE_RETRY;
                }
                continue;
            }
            if self.configuration_work.is_some() || self.configuration_pending.is_some() {
                continue;
            }
            if let Err(error) = self.admit_automatic_start(network, pending).await {
                tracing::warn!(%network, code=%error.code, "automatic start admission failed");
                if let Some(p) = self.automatic_starts.get_mut(&network) {
                    p.retry = Deadline::now() + std::time::Duration::from_secs(1);
                }
            }
        }
    }
    async fn admit_automatic_start(&mut self, network: Uuid, pending: Pending) -> ApiResult<()> {
        let permit = self
            .configuration_requests
            .as_ref()
            .ok_or_else(ApiError::unavailable)?
            .try_reserve()
            .map_err(|_| ApiError::unavailable())?;
        let id = Uuid::new_v4();
        self.configuration_work = Some(id);
        self.backup_network = Some(network);
        self.automatic_start = Some(Active {
            id,
            network,
            pending,
            expected: self.configuration_revision,
        });
        self.automatic_starts.remove(&network);
        permit.send(Work {
            id,
            expected: self.configuration_revision,
            input: Input::AutomaticStart,
        });
        Ok(())
    }
    fn automatic_start_receipt(&self, active: Active) -> ApiResult<Operation> {
        if self.operations.len() >= self.operation_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "Operation retention quota prevents automatic restoration.",
            ));
        }
        let Active {
            id,
            network,
            pending,
            ..
        } = active;
        let at = now();
        let parent = pending.parent.and_then(|id| self.operations.get(&id));
        let op = Operation {
            operation_id: id,
            request_id: Uuid::new_v4(),
            target: Target {
                kind: "network".into(),
                id: network.to_string(),
            },
            action: "network.recover".into(),
            status: "running".into(),
            created_at: at.clone(),
            updated_at: at,
            deadline: (Utc::now()
                + Duration::milliseconds(
                    pending
                        .deadline
                        .saturating_duration_since(Deadline::now())
                        .as_millis() as i64,
                ))
            .to_rfc3339(),
            state_expectations: vec![],
            evidence: vec![
                json!({"kind":"automatic_network_start","configuration_revision":active.expected.to_string(),"parent_operation_id":pending.parent,"recovery_policy":self.recovery_config(network)?.recovery}),
            ],
            outcomes: vec![],
            result: None,
            error: None,
            progress: Some(Progress {
                stage: "inspecting_coordinator".into(),
                completed: 0,
                total: 3,
            }),
            principal_id: parent.map_or_else(|| "admin".into(), |op| op.principal_id.clone()),
            request_hash: crate::coordinator_recovery::fingerprint(
                &self.recovery_config(network)?,
                self.inventory.networks[&network]
                    .coordinator_id
                    .unwrap_or(network),
            ),
        };
        Ok(op)
    }
    /// The network's devices, including those that left.
    pub(super) fn network_devices(&self, network: Uuid) -> usize {
        self.inventory
            .resources
            .values()
            .filter(|r| r.network_id == network)
            .count()
    }
    /// A host-stack network's radio task found no network record on the host, so there is
    /// nothing to start or retry. A network never created reports a blank radio that offers
    /// creation; a created one goes through the start inspection, which also offers its
    /// checkpoint.
    pub(super) async fn host_network_missing(&mut self, network: Uuid) -> anyhow::Result<()> {
        self.radios.remove(&network);
        self.reconnect_clear(network);
        if self.automatic_start_supported(network) {
            self.queue_automatic_start(network);
            return Ok(());
        }
        let Some(backend) = self.network_radio(network).map(|n| n.backend) else {
            return Ok(());
        };
        let choices = crate::coordinator_start::blank_choices(
            &backend,
            BlankChoice::unavailable("checkpoint_missing"),
            self.network_devices(network),
        );
        let error = crate::coordinator_start::blank_radio(
            choices,
            "The radio holds no Zigbee network yet. Create a network on it, or restore a backup.",
        );
        self.fail_automatic_start(network, &error)
            .await
            .map_err(|e| anyhow::anyhow!("{}", e.message))
    }
    async fn fail_automatic_start(&mut self, network: Uuid, error: &ApiError) -> ApiResult<()> {
        self.radios.remove(&network);
        self.availability(network, false);
        if self.network_transitions.contains_key(&network) {
            self.transition_failure(network, error);
            self.finish_network(network, false, &error.code, false)
                .await
                .map_err(|_| ApiError::unavailable())?;
        }
        let mut inventory = self.inventory.clone();
        let n = inventory
            .networks
            .get_mut(&network)
            .ok_or_else(ApiError::unavailable)?;
        n.state = "stopped".into();
        n.desired_state = "stopped".into();
        n.capabilities = None;
        n.progress = None;
        n.lifecycle_operation = self.restores.get(&network).map(|p| p.operation_id);
        n.error = Some(error.message.clone());
        // A blank radio, or one holding another network, keeps the ways to bring the network
        // back on its record.
        n.blank_radio = matches!(
            error.code.as_str(),
            "blank_radio" | "coordinator_identity_mismatch"
        )
        .then(|| error.details.clone())
        .flatten()
        .and_then(|d| serde_json::from_value(d).ok());
        if n.blank_radio.is_some() {
            n.diagnostic = Some(CoordinatorDiagnostic::BlankRadio);
        }
        // The inspection found another network, or another radio co-processor than the one a
        // host-stack network runs on.
        if matches!(
            error.code.as_str(),
            "coordinator_identity_mismatch" | "radio_changed"
        ) {
            n.diagnostic = Some(CoordinatorDiagnostic::IdentityMismatch);
        }
        n.revision = (n
            .revision
            .parse::<u64>()
            .map_err(|_| ApiError::unavailable())?
            + 1)
        .to_string();
        self.inventory = self
            .store
            .commit_inventory(vec![], inventory)
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.emit_network(network);
        Ok(())
    }
    pub(super) async fn automatic_start_control(&mut self, command: Control) -> ApiResult<Value> {
        match command {
            Control::Snapshot {
                id,
                expected,
                reply,
            } => {
                let active = self.check_automatic_start(id, expected)?;
                let _ = reply.send(Snapshot {
                    network: self.inventory.networks[&active.network].clone(),
                    config: self.recovery_config(active.network)?,
                    pending: self.restores.contains_key(&active.network),
                    deadline: active.pending.deadline,
                    devices: self.network_devices(active.network),
                });
            }
            Control::PrepareRestore { id, expected } => {
                let active = self.check_automatic_start(id, expected)?;
                if !self.automatic_restore_enabled(active.network) {
                    return Err(ApiError::new(
                        409,
                        "manual_recovery_required",
                        "Automatic recovery is disabled.",
                    ));
                }
                let op = self.automatic_start_receipt(active)?;
                // Retain the stopped-owner invariant used by the durable restore journal.
                let mut inventory = self.inventory.clone();
                let n = inventory.networks.get_mut(&active.network).unwrap();
                n.state = "stopped".into();
                n.progress = Some(Progress {
                    stage: "restoring_coordinator".into(),
                    completed: 1,
                    total: 3,
                });
                n.revision = (n
                    .revision
                    .parse::<u64>()
                    .map_err(|_| ApiError::unavailable())?
                    + 1)
                .to_string();
                self.inventory = self
                    .store
                    .commit_inventory(vec![op.clone()], inventory)
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                self.emit_network(active.network);
            }
            Control::Complete {
                id,
                expected,
                error,
            } => {
                let Some(active) = self.automatic_start.filter(|a| a.id == id) else {
                    return Ok(Value::Null);
                };
                let mut error = if Deadline::now() >= active.pending.deadline {
                    Some(ApiError::new(
                        410,
                        "network_start_timeout",
                        "Coordinator startup deadline elapsed.",
                    ))
                } else {
                    error.or_else(|| self.check_automatic_start(id, expected).err())
                };
                if let Some(mut op) = self.operations.get(&id).cloned() {
                    op.status = if self.restores.contains_key(&active.network) {
                        "unknown"
                    } else if error.is_some() {
                        "failed"
                    } else {
                        "succeeded"
                    }
                    .into();
                    op.updated_at = now();
                    op.progress = None;
                    op.error = error
                        .as_ref()
                        .map(|e| json!({"code":e.code,"message":e.message}));
                    op.result = error
                        .is_none()
                        .then(|| json!({"network_id":active.network,"coordinator_intact":true}));
                    self.store
                        .operation(op.clone())
                        .await
                        .map_err(|_| ApiError::unavailable())?;
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
                if error.is_none() {
                    error = self
                        .owned_start(active.network, active.pending.parent)
                        .await
                        .err();
                }
                if let Some(error) = error {
                    self.fail_automatic_start(active.network, &error).await?;
                } else {
                    self.emit_network(active.network);
                }
                self.automatic_start = None;
                self.configuration_work = None;
                self.backup_network = None;
            }
        }
        Ok(Value::Null)
    }
}

/// How long an automatic start has to inspect a radio: 30 seconds, which debug builds let a
/// test shorten through `ZEESM_TEST_AUTOSTART_WINDOW_SECONDS`.
fn inspection_window() -> std::time::Duration {
    #[cfg(debug_assertions)]
    if let Some(seconds) = std::env::var("ZEESM_TEST_AUTOSTART_WINDOW_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return std::time::Duration::from_secs(seconds);
    }
    std::time::Duration::from_secs(30)
}
