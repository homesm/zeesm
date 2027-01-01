//! Supervised reconnection of running networks after a lost coordinator link.
//!
//! The radio worker keeps its command queue and retries by itself, sleeping
//! `radio::reconnect_delay` between attempts; a waiting network owns no extra task or timer.
//! The actor keeps one record per lost network, shares the aggregate network deadline for
//! the reconnection limit, and applies the per-network switch. At the limit a network with
//! a backup radio gives up and switches to it; any other network keeps its worker and
//! retries every few minutes (`radio::slow_reconnect_delay`) until the coordinator answers
//! or the network is stopped. Giving up removes the worker; reconnection never forms, erases
//! or resets the network, and explicit lifecycle operations replace the record.
use super::*;
use crate::model::{ReconnectState, ReconnectStatus};
use tokio::time::Instant as Deadline;

pub(super) struct Lost {
    since: Deadline,
    since_at: DateTime<Utc>,
    /// Failed attachments since the loss; the worker's pause schedule uses the same count.
    failures: u32,
    /// Past the limit: retrying slowly, with no deadline of its own.
    slow: bool,
}
fn timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
fn later(seconds: u64) -> String {
    timestamp(Utc::now() + Duration::seconds(seconds as i64))
}
/// The reported state of a lost network after attempt `lost.failures`.
fn slow_or_fast(lost: &Lost, limit: u64) -> ReconnectStatus {
    if lost.slow {
        ReconnectStatus {
            status: ReconnectState::RetryingSlowly,
            attempt: lost.failures,
            since: timestamp(lost.since_at),
            next_attempt_at: Some(later(crate::radio::slow_reconnect_delay().as_secs())),
            give_up_at: None,
        }
    } else {
        ReconnectStatus {
            status: ReconnectState::Reconnecting,
            attempt: lost.failures,
            since: timestamp(lost.since_at),
            next_attempt_at: Some(later(
                crate::radio::reconnect_delay(lost.failures).as_secs(),
            )),
            give_up_at: (limit > 0)
                .then(|| timestamp(lost.since_at + Duration::seconds(limit as i64))),
        }
    }
}
impl Actor {
    /// Records a failed attachment of a running network's current worker. Returns true when
    /// the supervisor must stop retrying now. Explicit Start/Restart own their own deadline.
    pub(super) fn reconnect_failure(&mut self, network: Uuid) -> bool {
        if self.network_transitions.contains_key(&network) || !self.radios.contains_key(&network) {
            return false;
        }
        let backup = self.failover_ready(network).is_ok();
        let Some(n) = self.inventory.networks.get_mut(&network) else {
            return false;
        };
        let lost = self.reconnects.entry(network).or_insert_with(|| Lost {
            since: Deadline::now(),
            since_at: Utc::now(),
            failures: 0,
            slow: false,
        });
        lost.failures = lost.failures.saturating_add(1);
        let limit = u64::from(n.reconnect_limit_seconds);
        let passed = limit > 0 && lost.since.elapsed().as_secs() >= limit;
        // Only a backup radio ends the attempts at the limit; otherwise they slow down.
        let give_up = !n.reconnect || passed && backup;
        if !give_up {
            if passed && !lost.slow {
                lost.slow = true;
                if let Some(switch) = self.reconnect_switches.get(&network) {
                    switch.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            // The failed attempt's attach stage is no longer in progress while waiting.
            n.progress = None;
            n.reconnect_status = Some(slow_or_fast(lost, limit));
        }
        give_up
    }
    /// The link is attached again, or a lifecycle operation took over the network.
    pub(super) fn reconnect_clear(&mut self, network: Uuid) {
        self.reconnects.remove(&network);
    }
    pub(super) fn reconnect_deadline(&self) -> Option<Deadline> {
        self.reconnects
            .iter()
            .filter(|(_, lost)| !lost.slow)
            .filter_map(|(id, lost)| {
                let n = self.inventory.networks.get(id)?;
                (n.reconnect && n.reconnect_limit_seconds > 0).then(|| {
                    lost.since + std::time::Duration::from_secs(n.reconnect_limit_seconds.into())
                })
            })
            .min()
    }
    /// Give up on networks past their limit or whose switch was turned off, and forget
    /// records a transition or attachment made obsolete.
    pub(super) async fn drive_reconnects(&mut self) {
        let now = Deadline::now();
        for network in self.reconnects.keys().copied().collect::<Vec<_>>() {
            let current = self.radios.contains_key(&network)
                && !self.network_transitions.contains_key(&network)
                && self
                    .inventory
                    .networks
                    .get(&network)
                    .is_some_and(|n| n.state != "ready");
            if !current {
                self.reconnects.remove(&network);
                continue;
            }
            let n = &self.inventory.networks[&network];
            let limit = std::time::Duration::from_secs(n.reconnect_limit_seconds.into());
            let passed =
                n.reconnect_limit_seconds > 0 && self.reconnects[&network].since + limit <= now;
            if !n.reconnect || passed && self.failover_ready(network).is_ok() {
                if let Err(error) = self.reconnect_gave_up(network).await {
                    tracing::error!(%network, %error, "reconnection give-up could not be persisted");
                }
            } else if passed != self.reconnects[&network].slow {
                // The limit passed between attempts, or a longer one was saved: change pace.
                self.reconnect_pace(network, passed);
            }
        }
    }
    /// Switch a lost network between its quick schedule and slow attempts.
    fn reconnect_pace(&mut self, network: Uuid, slow: bool) {
        let (Some(lost), Some(n)) = (
            self.reconnects.get_mut(&network),
            self.inventory.networks.get_mut(&network),
        ) else {
            return;
        };
        lost.slow = slow;
        if let Some(switch) = self.reconnect_switches.get(&network) {
            switch.store(slow, std::sync::atomic::Ordering::Relaxed);
        }
        let mut status = slow_or_fast(lost, u64::from(n.reconnect_limit_seconds));
        // The worker's current pause is unchanged, so its next attempt is still the one
        // already reported; the new pace applies from the pause after it.
        status.next_attempt_at = n
            .reconnect_status
            .as_ref()
            .and_then(|s| s.next_attempt_at.clone());
        n.reconnect_status = Some(status);
        n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        tracing::warn!(%network, slow, "coordinator reconnection pace changed");
        self.emit_network(network);
    }
    /// Saved settings changed: refresh the shown limit of networks still reconnecting.
    pub(super) async fn reconnect_settings_changed(&mut self) {
        for network in self.reconnects.keys().copied().collect::<Vec<_>>() {
            let Some(n) = self.inventory.networks.get_mut(&network) else {
                continue;
            };
            let lost = &self.reconnects[&network];
            let limit = n.reconnect_limit_seconds;
            if let Some(status) = n.reconnect_status.as_mut()
                && status.status == ReconnectState::Reconnecting
            {
                let give_up_at =
                    (limit > 0).then(|| timestamp(lost.since_at + Duration::seconds(limit.into())));
                if status.give_up_at != give_up_at {
                    status.give_up_at = give_up_at;
                    n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
                    self.emit_network(network);
                }
            }
        }
        self.drive_reconnects().await;
    }
    /// Stop retrying: release the radio worker and leave the network waiting for Start.
    /// The saved network, its devices and the desired running state are retained, so the
    /// next daemon start or an explicit Start attaches again. Backup-coordinator failover
    /// continues from this point.
    pub(super) async fn reconnect_gave_up(&mut self, network: Uuid) -> anyhow::Result<()> {
        let Some(lost) = self.reconnects.remove(&network) else {
            return Ok(());
        };
        self.radios.remove(&network);
        self.end_ota(network).await?;
        tokio::task::yield_now().await;
        self.availability(network, false);
        let mut inventory = self.inventory.clone();
        let writes = self.interrupted_network(&mut inventory, network, false, Uuid::nil());
        let n = inventory
            .networks
            .get_mut(&network)
            .ok_or_else(|| anyhow::anyhow!("network missing during reconnection give-up"))?;
        n.state = "disconnected".into();
        n.capabilities = None;
        n.progress = None;
        // A mismatched coordinator keeps its more specific explanation.
        if n.diagnostic != Some(CoordinatorDiagnostic::IdentityMismatch) {
            n.diagnostic = Some(CoordinatorDiagnostic::ReconnectStopped);
            n.error = Some(CoordinatorDiagnostic::ReconnectStopped.message().into());
        }
        n.reconnect_status = Some(ReconnectStatus {
            status: ReconnectState::GaveUp,
            attempt: lost.failures,
            since: timestamp(lost.since_at),
            next_attempt_at: None,
            give_up_at: None,
        });
        n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        tracing::warn!(%network, failures = lost.failures, "coordinator reconnection stopped");
        self.inventory = self
            .store
            .commit_inventory(writes.clone(), inventory)
            .await?;
        self.publish_network_operations(network, writes);
        self.failover_after_give_up(network).await
    }
}
