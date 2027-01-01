//! One coalesced deadline per configured network; capture uses the existing worker.
use super::*;
use std::time::Duration as Wait;
use tokio::{sync::watch, time::Instant as Deadline};
const QUIET: Wait = Wait::from_secs(5);
const COALESCE: Wait = Wait::from_secs(30);
/// The period between automatic refreshes: the configured interval, which debug builds let a
/// test shorten through `ZEESM_TEST_BACKUP_REFRESH_SECONDS`.
fn refresh_period(configured: u64) -> Wait {
    #[cfg(debug_assertions)]
    if let Some(seconds) = std::env::var("ZEESM_TEST_BACKUP_REFRESH_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return Wait::from_secs(seconds);
    }
    Wait::from_secs(configured)
}

pub(super) struct Schedule {
    generation: u64,
    changed: Option<(Deadline, Deadline)>,
    saved: Option<Deadline>,
    retry: Option<Deadline>,
    failures: u8,
}
impl Schedule {
    fn new(now: Deadline) -> Self {
        Self {
            generation: 0,
            changed: Some((now, now + QUIET)),
            saved: None,
            retry: None,
            failures: 0,
        }
    }
    fn changed(&mut self, now: Deadline) {
        self.generation = self.generation.wrapping_add(1);
        let first = self.changed.map_or(now, |(first, _)| first);
        self.changed = Some((first, (now + QUIET).min(first + COALESCE)));
    }
    fn due(&self, period: Wait) -> Deadline {
        let dirty = self.changed.map(|(_, due)| due);
        let periodic = self.saved.map(|saved| saved + period);
        let due = match (dirty, periodic) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => unreachable!("a backup schedule always has a deadline"),
        };
        self.retry.map_or(due, |retry| due.max(retry))
    }
    fn succeeded(&mut self, generation: u64, now: Deadline) {
        self.saved = Some(now);
        self.retry = None;
        self.failures = 0;
        if self.generation == generation {
            self.changed = None;
        }
    }
    fn failed(&mut self, now: Deadline) {
        self.failures = self.failures.saturating_add(1).min(5);
        self.retry = Some(now + Wait::from_secs((60_u64 << (self.failures - 1)).min(900)));
    }
}
pub(super) struct Active {
    id: Uuid,
    network: Uuid,
    cancel: watch::Sender<bool>,
}
pub(super) fn foreground(action: &str) -> bool {
    matches!(
        action,
        "switch.set"
            | "switch.toggle"
            | "level.set"
            | "color.xy.set"
            | "color.hs.set"
            | "color.temperature.set"
            | "device.read"
            | "device.refresh"
            | "group.switch.set"
            | "group.level.set"
            | "group.color.xy.set"
            | "group.color.hs.set"
            | "group.color.temperature.set"
    )
}
/// Coordinator commands that move the radio off its network's channel while they run:
/// Touchlink and a running network's channel energy scan. A live capture would read a
/// changing channel then, so no snapshot starts on that network until the command ends.
fn holds_radio(action: &str) -> bool {
    action == crate::channel_scan::ACTION || crate::touchlink::ACTIONS.contains(&action)
}
impl Actor {
    /// Record an admitted coordinator command on `network` that takes its radio.
    pub(super) fn radio_taken(&mut self, op: &Operation, network: Uuid) {
        if holds_radio(&op.action) {
            self.radio_holders.insert(op.operation_id, network);
        }
    }
    /// Whether an active coordinator command has `network`'s radio off its channel.
    pub(super) fn radio_held(&self, network: Uuid) -> bool {
        self.radio_holders.iter().any(|(id, holder)| {
            *holder == network && self.operations.get(id).is_some_and(|op| op.active())
        })
    }
    fn refresh_supported(&self, network: Uuid) -> bool {
        self.config.backup.automatic_refresh
            && self.configuration_requests.is_some()
            && self
                .inventory
                .networks
                .get(&network)
                .is_some_and(|n| crate::backup_radio::live_capture_supported(&n.backend))
    }
    fn refresh_ready(&self, network: Uuid) -> bool {
        self.refresh_supported(network)
            && !self.network_transitions.contains_key(&network)
            && !self.restores.contains_key(&network)
            && !self.creations.contains_key(&network)
            && self
                .inventory
                .networks
                .get(&network)
                .is_some_and(|n| n.state == "ready")
            && self.radios.contains_key(&network)
            && !self.radio_held(network)
    }
    pub(super) fn backup_changed(&mut self, network: Uuid) {
        if self.refresh_supported(network) {
            let now = Deadline::now();
            self.backup_refresh
                .entry(network)
                .or_insert_with(|| Schedule::new(now))
                .changed(now);
        }
    }
    pub(super) fn backup_generation(&self, network: Uuid) -> u64 {
        self.backup_refresh
            .get(&network)
            .map_or(0, |s| s.generation)
    }
    pub(super) fn backup_cancellation(&self, id: Uuid) -> Option<watch::Receiver<bool>> {
        self.automatic_backup
            .as_ref()
            .filter(|active| active.id == id)
            .map(|active| active.cancel.subscribe())
    }
    pub(super) fn backup_saved(&mut self, network: Uuid, generation: u64) {
        if let Some(schedule) = self.backup_refresh.get_mut(&network) {
            schedule.succeeded(generation, Deadline::now());
        }
    }
    pub(super) fn backup_deadline(&self) -> Option<Deadline> {
        if self.configuration_work.is_some()
            || self.configuration_pending.is_some()
            || self.automatic_backup.is_some()
            || !self.config.backup.automatic_refresh
        {
            return None;
        }
        let period = refresh_period(self.config.backup.refresh_interval_seconds);
        self.backup_refresh
            .iter()
            .filter(|(n, _)| self.refresh_ready(**n))
            .map(|(_, s)| s.due(period))
            .min()
    }
    // A read-only automatic capture must never make a user wait for management.
    pub(super) async fn yield_automatic_backup(&mut self) -> ApiResult<()> {
        let Some(active) = self.automatic_backup.as_ref() else {
            return Ok(());
        };
        let id = active.id;
        let network = active.network;
        if let Some(mut op) = self.operations.get(&id).filter(|op| op.active()).cloned() {
            op.status = "cancelled".into();
            op.updated_at = now();
            op.error = Some(
                json!({"code":"automatic_backup_deferred","message":"Automatic backup yielded to foreground work or a changed network."}),
            );
            self.store
                .operation(op.clone())
                .await
                .map_err(|_| ApiError::unavailable())?;
            self.operations.insert(id, op.clone());
            self.emit("operation", op.target.clone(), json!(op));
        }
        if let Some(active) = self.automatic_backup.take() {
            let _ = active.cancel.send(true);
        }
        if self.configuration_work == Some(id) {
            self.configuration_work = None;
            self.backup_network = None;
        }
        if let Some(schedule) = self.backup_refresh.get_mut(&network) {
            schedule.retry = Some(Deadline::now() + QUIET);
        }
        Ok(())
    }
    pub(super) async fn drive_backup_refresh(&mut self) {
        let operations = &self.operations;
        self.radio_holders
            .retain(|id, _| operations.get(id).is_some_and(|op| op.active()));
        if let Some(active) = &self.automatic_backup {
            if self
                .operations
                .get(&active.id)
                .is_none_or(|op| !op.active())
            {
                let active = self.automatic_backup.take().unwrap();
                if self
                    .operations
                    .status(&active.id)
                    .is_none_or(|status| status != "succeeded")
                    && let Some(schedule) = self.backup_refresh.get_mut(&active.network)
                {
                    schedule.failed(Deadline::now());
                }
            } else if !self.refresh_ready(active.network) {
                if self.yield_automatic_backup().await.is_err() {
                    tracing::warn!("automatic backup cancellation could not be persisted");
                }
                return;
            }
        }
        // Configuration may enable refresh or add/remove networks while running.
        self.backup_refresh.retain(|id, _| {
            self.config.backup.automatic_refresh
                && self
                    .inventory
                    .networks
                    .get(id)
                    .is_some_and(|n| crate::backup_radio::live_capture_supported(&n.backend))
        });
        if self.config.backup.automatic_refresh && self.configuration_requests.is_some() {
            for n in self.inventory.networks.values().filter(|n| {
                n.state == "ready" && crate::backup_radio::live_capture_supported(&n.backend)
            }) {
                self.backup_refresh
                    .entry(n.id)
                    .or_insert_with(|| Schedule::new(Deadline::now()));
            }
        }
        if self
            .backup_deadline()
            .is_none_or(|due| due > Deadline::now())
        {
            return;
        }
        let period = refresh_period(self.config.backup.refresh_interval_seconds);
        let Some(network) = self
            .backup_refresh
            .iter()
            .filter(|(n, _)| self.refresh_ready(**n))
            .min_by_key(|(_, s)| s.due(period))
            .map(|(n, _)| *n)
        else {
            return;
        };
        let request = OperationRequest {
            request_id: Uuid::new_v4(),
            admit_before: (Utc::now() + Duration::seconds(30)).to_rfc3339(),
            target: Target {
                kind: "network".into(),
                id: network.to_string(),
            },
            action: "network.backup".into(),
            arguments: json!({}),
            timeout_ms: 120_000,
            expected_revision: Some(self.inventory.networks[&network].revision.clone()),
            confirm_within_ms: None,
        };
        match self.submit("admin", request).await {
            Ok(_) => {
                let (cancel, _) = watch::channel(false);
                self.automatic_backup = Some(Active {
                    id: self.configuration_work.unwrap(),
                    network,
                    cancel,
                });
            }
            Err(error) => {
                tracing::warn!(code = error.code, "automatic backup admission deferred");
                self.backup_refresh
                    .get_mut(&network)
                    .unwrap()
                    .failed(Deadline::now());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refresh_coalesces_without_postponing_forever_and_preserves_concurrent_changes() {
        let now = Deadline::now();
        let period = Wait::from_secs(86400);
        let mut s = Schedule::new(now);
        for seconds in 0..50 {
            s.changed(now + Wait::from_secs(seconds));
        }
        assert_eq!(s.due(period), now + COALESCE);
        let generation = s.generation;
        s.changed(now + Wait::from_secs(51));
        s.succeeded(generation, now + Wait::from_secs(52));
        assert!(s.changed.is_some());
        s.succeeded(s.generation, now + Wait::from_secs(53));
        assert_eq!(s.due(period), now + Wait::from_secs(53) + period);
    }
    #[test]
    fn backup_policy_defaults_and_invalid_intervals() {
        let defaults: crate::backup_export::Settings = toml::from_str("").unwrap();
        assert!(defaults.automatic_refresh);
        assert_eq!(defaults.refresh_interval_seconds, 86400);
        assert!(defaults.is_default());
        for value in [0, 59, 604801, u64::MAX] {
            let settings = crate::backup_export::Settings {
                refresh_interval_seconds: value,
                ..Default::default()
            };
            assert!(settings.validate().is_err());
        }
    }
    #[test]
    fn refresh_backoff_is_bounded_and_success_resets_it() {
        let now = Deadline::now();
        let mut s = Schedule::new(now);
        let period = Wait::from_secs(86400);
        for expected in [60, 120, 240, 480, 900, 900] {
            s.failed(now);
            s.changed(now + QUIET);
            assert_eq!(s.due(period), now + Wait::from_secs(expected));
        }
        s.succeeded(s.generation, now);
        assert_eq!(s.due(period), now + period);
        assert_eq!(s.failures, 0);
    }
}
