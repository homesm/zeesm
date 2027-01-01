//! Out-of-band shutdown cannot be delayed by a full application command queue.
use super::*;
use std::time::Duration as Wait;

/// The longest a shutdown takes: in-flight work drains, then recovery checkpoints are taken,
/// then final durable state is saved. A Z-Stack coordinator reached over TCP takes about 28 s
/// to capture (2026-10-22: its 457-entry address manager table alone, read one entry per
/// request, took 12.6 s), so checkpoints get until two seconds before this; a shutdown whose
/// captures are quick ends long before it.
pub const SHUTDOWN: Wait = Wait::from_secs(45);

/// A shutdown that stopped every network and saved its state but left warnings on some of
/// them: a pairing closure the coordinator did not confirm, or a recovery checkpoint that could
/// not be refreshed. The warnings stay on those networks; settings committed for a restart
/// still start.
#[derive(Debug)]
pub struct ShutdownWarnings(pub String);
impl std::fmt::Display for ShutdownWarnings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ShutdownWarnings {}
/// How the application actor stopped, when it did not stop cleanly.
#[derive(Clone, Debug)]
pub(super) enum Stopped {
    Warnings(String),
    Failed(String),
}
impl Stopped {
    pub(super) fn from(error: anyhow::Error) -> Self {
        if error.is::<ShutdownWarnings>() {
            Self::Warnings(format!("{error:#}"))
        } else {
            Self::Failed(format!("{error:#}"))
        }
    }
}
pub(super) fn unavailable() -> ApiResult<Value> {
    Err(ApiError::new(
        503,
        "shutting_down",
        "the daemon is stopping",
    ))
}
impl App {
    pub fn begin_shutdown(&self) {
        self.stopping.send_if_modified(|start| {
            if start.is_some() {
                false
            } else {
                *start = Some(tokio::time::Instant::now());
                true
            }
        });
    }
    pub async fn shutdown(&self) -> anyhow::Result<()> {
        self.begin_shutdown();
        let mut done = self.stopped.clone();
        let result = done
            .wait_for(Option::is_some)
            .await
            .map_err(|_| anyhow::anyhow!("application stopped without shutdown acknowledgement"))?
            .clone()
            .unwrap();
        result.map_err(|stopped| match stopped {
            Stopped::Warnings(message) => ShutdownWarnings(message).into(),
            Stopped::Failed(message) => anyhow::Error::msg(message),
        })
    }
}
impl Actor {
    async fn cancel_for_shutdown(&mut self, queued_only: bool) -> anyhow::Result<()> {
        let mut inventory = self.inventory.clone();
        let mut writes = Vec::new();
        for original in self.operations.values().filter(|op| {
            op.active()
                && (!queued_only || op.status == "queued")
                && !self.pending_configuration(op)
                && self.storage_migration != Some(op.operation_id)
        }) {
            let mut op = original.clone();
            let queued = op.status == "queued";
            op.status = if queued { "cancelled" } else { "unknown" }.into();
            op.updated_at = now();
            op.error = Some(
                json!({"code":if queued{"shutdown_cancelled"}else{"shutdown_uncertain"},"message":if queued{"daemon stopped before transmission"}else{"shutdown deadline elapsed after execution started; no replay"}}),
            );
            if op.action == "device.replace" {
                crate::replacement::interrupted(&mut op);
            }
            crate::groups::interrupted(&mut inventory, op.operation_id, &op.status);
            crate::bindings::interrupted(&mut inventory, op.operation_id, &op.status);
            crate::scenes::interrupted(&mut inventory, op.operation_id, &op.status);
            writes.push(op);
        }
        self.store
            .commit(writes.clone(), Some(inventory.clone()))
            .await?;
        self.inventory = inventory;
        for op in writes {
            self.operations.insert(op.operation_id, op);
        }
        Ok(())
    }
    pub(super) async fn shutdown(
        &mut self,
        start: tokio::time::Instant,
        events: &mut mpsc::Receiver<radio::events::Queued>,
    ) -> anyhow::Result<()> {
        // In-flight work drains for eight seconds; recovery checkpoints may then take until two
        // seconds before the process deadline, which are kept for final durable state.
        let drain_until = start + Wait::from_secs(8);
        // Commands waiting for their devices' reports end at once, as at their time.
        self.confirmations_end().await;
        self.yield_automatic_backup()
            .await
            .map_err(|_| anyhow::anyhow!("could not cancel automatic backup"))?;
        // Stop's captures are taken again below once owners are gone; follow-ups end here.
        self.release_captures(drain_until).await?;
        self.cancel_for_shutdown(true).await?;
        let mut closures = BTreeMap::new();
        let mut pending = VecDeque::new();
        for (network, worker) in &self.radios {
            let Some(record) = self.inventory.networks.get(network) else {
                continue;
            };
            if record.state != "ready" || worker.is_closed() {
                continue;
            }
            let id = Uuid::new_v4();
            closures.insert(id, *network);
            pending.push_back((
                *network,
                radio::Command {
                    _reservation: None,
                    id,
                    ieee: None,
                    endpoint: None,
                    address: None,
                    deadline: drain_until,
                    request: OperationRequest {
                        request_id: id,
                        admit_before: now(),
                        target: Target {
                            kind: "network".into(),
                            id: network.to_string(),
                        },
                        action: "network.permit_join".into(),
                        arguments: json!({"seconds":0}),
                        timeout_ms: 8000,
                        expected_revision: None,
                        confirm_within_ms: None,
                    },
                },
            ));
        }
        let mut failure = false;
        // A replacement starts no further steps while stopping; only its current step drains.
        while !closures.is_empty()
            || self.operations.values().any(|op| {
                op.active()
                    && op.action != "device.replace"
                    && !self.pending_configuration(op)
                    && !self.checkpoint_operation(op.operation_id)
            })
        {
            for _ in 0..pending.len() {
                let (network, command) = pending.pop_front().unwrap();
                match self.radios[&network].try_send(command) {
                    Ok(()) => {}
                    Err(tokio::sync::mpsc::error::TrySendError::Full(command)) => {
                        pending.push_back((network, command))
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(command)) => {
                        closures.remove(&command.id);
                        failure = true;
                        self.inventory.networks.get_mut(&network).unwrap().error =
                            Some("shutdown pairing closure unconfirmed".into());
                    }
                }
            }
            let event = match tokio::time::timeout_at(drain_until, events.recv()).await {
                Ok(Some(event)) => event,
                _ => break,
            };
            if !self.current_radio_event(&event) {
                continue;
            }
            match event.event {
                radio::Event::Started { id, permit } => {
                    let _ = permit.send(closures.contains_key(&id));
                }
                radio::Event::Identity { permit, .. } => {
                    let _ = permit.send(Err("daemon stopping".into()));
                }
                radio::Event::Completed {
                    id,
                    network,
                    result,
                    ..
                } if closures.contains_key(&id) => {
                    closures.remove(&id);
                    if let Some(record) = self.inventory.networks.get_mut(&network) {
                        if result.get("permit_join_until") == Some(&Value::Null) {
                            record.close_pairing();
                        } else {
                            record.error = Some("shutdown pairing closure unconfirmed".into());
                            failure = true;
                        }
                    }
                }
                radio::Event::Failed { id, .. } | radio::Event::Expired { id }
                    if closures.contains_key(&id) =>
                {
                    let network = closures.remove(&id).unwrap();
                    failure = true;
                    self.inventory.networks.get_mut(&network).unwrap().error =
                        Some("shutdown pairing closure unconfirmed".into());
                }
                radio::Event::Device { .. }
                | radio::Event::InterviewFailed { .. }
                | radio::Event::Online { .. }
                | radio::Event::InventoryPage { .. } => {}
                event => self.radio_event(event).await?,
            }
        }
        let checkpoint_networks = self.shutdown_checkpoint_networks();
        for network in &checkpoint_networks {
            self.retain_closing_counters(*network).await;
        }
        // Stop transport owners before taking the final snapshot. A granted operation with
        // no final response is uncertain even if its transmitted event has not arrived.
        self.radios.clear();
        tokio::task::yield_now().await;
        for network in closures.values() {
            failure = true;
            self.inventory.networks.get_mut(network).unwrap().error =
                Some("shutdown pairing closure unconfirmed".into());
        }
        for n in self.inventory.networks.values_mut() {
            n.state = "stopped".into();
            n.desired_state = "stopped".into();
            n.lifecycle_operation = None;
            n.progress = None;
            n.capabilities = None;
            n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        }
        for r in self.inventory.resources.values_mut() {
            r.availability = "unavailable".into();
        }
        for value in self.inventory.state.values_mut() {
            value.stale = true;
        }
        self.cancel_for_shutdown(false).await?;
        let checkpoint_failed = self
            .capture_shutdown_checkpoints(
                checkpoint_networks,
                start + SHUTDOWN - Wait::from_secs(2),
            )
            .await?;
        self.flush_battery().await;
        self.store.shutdown().await?;
        if checkpoint_failed {
            return Err(ShutdownWarnings(
                "shutdown completed without fresh recovery checkpoints for every eligible coordinator; retained network diagnostics".into(),
            )
            .into());
        }
        if failure {
            return Err(ShutdownWarnings(
                "shutdown completed with unconfirmed pairing closure; retained expiry and network diagnostics".into(),
            )
            .into());
        }
        Ok(())
    }
}
