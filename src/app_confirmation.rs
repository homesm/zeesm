//! Confirmation by the device's report (`confirm_within_ms`). A caller may ask that a command's
//! operation stay open after the device acknowledged it, until the device reports the state
//! the command asked for ([`crate::evidence::settled`]) or the time asked for is up. Meanwhile
//! the operation is `running` with progress stage `confirming`; it then succeeds as the
//! acknowledgement alone would have, with the device's reports as its `observed_state`
//! evidence. Without the option nothing here runs.
use super::*;

/// The progress stage of an acknowledged command waiting for the device's report.
pub(super) const STAGE: &str = "confirming";
/// The longest wait a caller may ask for: a covering's travel.
pub(super) const MAX_MS: u64 = 120_000;
/// Commands waiting for their device's report at once; more are refused (429).
pub(super) const LIMIT: usize = 256;

#[derive(Default)]
pub(super) struct Confirmations {
    /// Admitted commands whose caller asked for confirmation, by operation.
    entries: BTreeMap<Uuid, Entry>,
    /// Waiting operations a report of one of their paths touched since the last pass.
    touched: std::collections::BTreeSet<Uuid>,
}
struct Entry {
    within: std::time::Duration,
    /// Reports from the command's admission on count, also those before its acknowledgement.
    since: Stamp,
    /// When the wait ends, once the device acknowledged.
    deadline: Option<tokio::time::Instant>,
}

impl Actor {
    /// Check a request's `confirm_within_ms`: within 1 ms to two minutes, for a command on a
    /// component, group or scene, and within the number of commands waiting at once.
    pub(super) fn confirmation_admit(&self, request: &OperationRequest) -> ApiResult<()> {
        let Some(ms) = request.confirm_within_ms else {
            return Ok(());
        };
        if !(1..=MAX_MS).contains(&ms) {
            return Err(ApiError::invalid(format!(
                "confirm_within_ms is 1 to {MAX_MS} milliseconds"
            )));
        }
        if !matches!(
            request.target.kind.as_str(),
            "component" | "group" | "scene"
        ) {
            return Err(ApiError::invalid(
                "confirm_within_ms applies to commands on a component, group or scene",
            ));
        }
        if self.confirmations.entries.len() >= LIMIT {
            return Err(ApiError::new(
                429,
                "resource_limit",
                format!("{LIMIT} commands are waiting for their devices' reports already"),
            ));
        }
        Ok(())
    }

    /// An admitted command whose caller asked for confirmation and that expects a state.
    pub(super) fn confirmation_requested(&mut self, request: &OperationRequest, op: &Operation) {
        if let Some(ms) = request.confirm_within_ms
            && !op.state_expectations.is_empty()
        {
            self.confirmations.entries.insert(
                op.operation_id,
                Entry {
                    within: std::time::Duration::from_millis(ms),
                    since: Stamp::parse(&op.created_at).unwrap_or_else(Stamp::now),
                    deadline: None,
                },
            );
        }
    }

    pub(super) fn confirmation_wanted(&self, id: Uuid) -> bool {
        self.confirmations.entries.contains_key(&id)
    }

    /// The device acknowledged a command whose caller asked for confirmation. When its reports
    /// already show the state asked for, the operation succeeds with them; otherwise it waits
    /// (`running`, stage `confirming`) and this returns true.
    pub(super) fn confirmation_acknowledged(&mut self, op: &mut Operation, source: &str) -> bool {
        let Some(entry) = self.confirmations.entries.get_mut(&op.operation_id) else {
            return false;
        };
        let state = &self.inventory.state;
        if op.status != "succeeded" || crate::evidence::settled(op, |p| state.get(p), entry.since) {
            if let Some(evidence) =
                crate::evidence::observed_in(op, |p| state.get(p), Some(entry.since), source, true)
            {
                op.evidence.push(evidence);
            }
            self.confirmations.entries.remove(&op.operation_id);
            return false;
        }
        entry.deadline = Some(tokio::time::Instant::now() + entry.within);
        op.status = "running".into();
        op.progress = Some(Progress {
            stage: STAGE.into(),
            completed: 0,
            total: 1,
        });
        true
    }

    /// A report changed `path`: the commands waiting for it are looked at in the next pass.
    pub(super) fn confirmation_report(&mut self, path: &str) {
        if self.confirmations.entries.is_empty() {
            return;
        }
        for (id, entry) in &self.confirmations.entries {
            if entry.deadline.is_some()
                && self
                    .operations
                    .get(id)
                    .is_some_and(|op| op.state_expectations.iter().any(|e| e.path == path))
            {
                self.confirmations.touched.insert(*id);
            }
        }
    }

    pub(super) fn confirmation_deadline(&self) -> Option<tokio::time::Instant> {
        self.confirmations
            .entries
            .values()
            .filter_map(|e| e.deadline)
            .min()
    }

    /// Ends the waits whose device reported the state asked for, or whose time is up, and
    /// forgets requests whose operation ended before the device acknowledged.
    pub(super) async fn drive_confirmations(&mut self) {
        if self.confirmations.entries.is_empty() {
            return;
        }
        let now = tokio::time::Instant::now();
        let operations = &self.operations;
        self.confirmations.entries.retain(|id, entry| {
            entry.deadline.is_some() || operations.get(id).is_some_and(|op| op.active())
        });
        let touched = std::mem::take(&mut self.confirmations.touched);
        let state = &self.inventory.state;
        let due: Vec<Uuid> = self
            .confirmations
            .entries
            .iter()
            .filter(|(id, entry)| {
                entry.deadline.is_some_and(|deadline| {
                    deadline <= now
                        || touched.contains(*id)
                            && self.operations.get(id).is_some_and(|op| {
                                crate::evidence::settled(op, |p| state.get(p), entry.since)
                            })
                })
            })
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            self.confirmation_end(id).await;
        }
    }

    /// Every wait ends now, as at its time: on shutdown.
    pub(super) async fn confirmations_end(&mut self) {
        let waiting: Vec<Uuid> = self
            .confirmations
            .entries
            .iter()
            .filter(|(_, e)| e.deadline.is_some())
            .map(|(id, _)| *id)
            .collect();
        for id in waiting {
            self.confirmation_end(id).await;
        }
    }

    async fn confirmation_end(&mut self, id: Uuid) {
        let Some(entry) = self.confirmations.entries.remove(&id) else {
            return;
        };
        let Some(mut op) = self
            .operations
            .get(&id)
            .filter(|op| op.status == "running")
            .cloned()
        else {
            return;
        };
        let network = self.operation_network(&op);
        let source = network
            .and_then(|n| self.inventory.networks.get(&n))
            .map_or("unknown", |n| n.backend.as_str());
        let state = &self.inventory.state;
        if let Some(evidence) =
            crate::evidence::observed_in(&op, |p| state.get(p), Some(entry.since), source, true)
        {
            op.evidence.push(evidence);
        }
        op.status = "succeeded".into();
        op.progress = None;
        op.updated_at = now();
        if let Err(error) = self.store.operation(op.clone()).await {
            tracing::error!(%error, operation = %id, "a confirmed command's outcome was not stored");
        }
        self.operations.insert(id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
    }
}
