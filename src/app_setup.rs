//! Automatic device setup: after interview, apply the profile's setup plan one step at a time
//! through ordinary operations (binding readback and reporting verification are the evidence).
//! Pending jobs are runtime state bounded by the inventory; the durable outcome per device is
//! `Inventory::device_setup`, so restarts do not repeat completed plans. An explicit interview
//! or a join forgets that outcome, and the plan runs again from its first step.
use super::*;
use crate::{device_setup::Record, profiles::SetupStep};
use tokio::time::Instant as Clock;

/// Retry delay when admission is temporarily refused (startup, capacity, pending work).
const DEFERRAL: std::time::Duration = std::time::Duration::from_secs(2);
/// Finished setup operations the index keeps before they move to their compact entries
/// together, one sort of the compact entries per batch.
const RETIRE_BATCH: usize = 256;

pub(super) struct Job {
    profile: String,
    step: usize,
    attempts: u8,
    incomplete: bool,
    request: Option<Uuid>,
    not_before: Clock,
    /// A wait step's pause has been scheduled.
    waited: bool,
}

pub(super) const PRINCIPAL: &str = "admin";

impl Actor {
    /// Queue the device's plan when it was never applied, its profile changed or, after a new
    /// interview, the last attempt was incomplete.
    pub(super) fn queue_device_setup(&mut self, id: Uuid, retry_incomplete: bool) {
        if !self.config.device_setup.enabled {
            return;
        }
        let Some(plan) = self.plans.get(&id).filter(|p| !p.profile.setup.is_empty()) else {
            return;
        };
        let profile = crate::device_setup::profile_key(&plan.profile);
        let done = self
            .inventory
            .device_setup
            .get(&id)
            .is_some_and(|r| r.profile == profile && (r.complete || !retry_incomplete));
        let queued = self
            .device_setup
            .get(&id)
            .is_some_and(|j| j.profile == profile);
        if done || queued {
            return;
        }
        self.device_setup.insert(
            id,
            Job {
                profile,
                step: 0,
                attempts: 0,
                incomplete: false,
                request: None,
                not_before: Clock::now(),
                waited: false,
            },
        );
    }

    /// Run the device's plan again from its first step, whatever its last outcome: a device
    /// that forgets its bindings and reporting after a power loss.
    pub(super) fn restore_device_setup(&mut self, id: Uuid) {
        if !self.config.device_setup.enabled || self.device_setup.contains_key(&id) {
            return;
        }
        let Some(plan) = self.plans.get(&id).filter(|p| !p.profile.setup.is_empty()) else {
            return;
        };
        let profile = crate::device_setup::profile_key(&plan.profile);
        self.device_setup.insert(
            id,
            Job {
                profile,
                step: 0,
                attempts: 0,
                incomplete: false,
                request: None,
                not_before: Clock::now(),
                waited: false,
            },
        );
    }

    /// Periodic scan: devices whose plan was never applied or whose profile changed.
    pub(super) fn scan_device_setup(&mut self) {
        let ids = self.plans.keys().copied().collect::<Vec<_>>();
        for id in ids {
            self.queue_device_setup(id, false);
        }
    }

    /// Advance setup jobs: at most one setup operation in flight per network.
    pub(super) async fn drive_device_setup(&mut self) {
        if self.device_setup.is_empty() {
            return;
        }
        let now = Clock::now();
        let attempts = self.config.device_setup.attempts;
        // Collect finished operations first.
        let mut busy = std::collections::BTreeSet::new();
        let mut finished = vec![];
        let resources = &self.inventory.resources;
        self.device_setup.retain(|id, _| resources.contains_key(id));
        for (id, job) in &mut self.device_setup {
            let Some(request) = job.request else {
                continue;
            };
            let status = self
                .operations
                .request_status(PRINCIPAL, request)
                .unwrap_or("failed");
            match status {
                "queued" | "running" => {
                    busy.insert(resources[id].network_id);
                }
                "succeeded" => {
                    job.request = None;
                    job.step += 1;
                    job.attempts = 0;
                }
                _ => {
                    job.request = None;
                    Self::setup_failed(job, attempts, now);
                }
            }
        }
        // Start the next due step on each idle network.
        let due = self
            .device_setup
            .iter()
            .filter(|(_, j)| j.request.is_none() && j.not_before <= now)
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in due {
            let network = self.inventory.resources[&id].network_id;
            // Automatic work never consumes the operation retention needed by clients.
            if busy.contains(&network)
                || !self.radios.contains_key(&network)
                || self.operations.len() * 2 >= self.operation_limit()
            {
                continue;
            }
            let steps = self
                .plans
                .get(&id)
                .filter(|p| {
                    crate::device_setup::profile_key(&p.profile) == self.device_setup[&id].profile
                })
                .map(|p| p.profile.setup.clone());
            let Some(steps) = steps else {
                // The profile changed under the job; the next scan queues the new plan.
                self.device_setup.remove(&id);
                continue;
            };
            // Satisfied or inapplicable steps advance without radio work.
            loop {
                let job = &self.device_setup[&id];
                let Some(step) = steps.get(job.step) else {
                    finished.push(id);
                    break;
                };
                if let SetupStep::Wait { seconds, .. } = step {
                    let job = self.device_setup.get_mut(&id).unwrap();
                    if job.waited {
                        job.waited = false;
                        job.step += 1;
                        continue;
                    }
                    job.waited = true;
                    job.not_before = now + std::time::Duration::from_secs((*seconds).into());
                    break;
                }
                match self.setup_request(id, step) {
                    Ok(None) => {
                        // Already satisfied (a confirmed coordinator binding exists).
                        let job = self.device_setup.get_mut(&id).unwrap();
                        job.step += 1;
                        job.attempts = 0;
                        continue;
                    }
                    Ok(Some(request)) => {
                        let request_id = request.request_id;
                        self.setup_submission = true;
                        let result = self.submit(PRINCIPAL, request).await;
                        self.setup_submission = false;
                        let job = self.device_setup.get_mut(&id).unwrap();
                        match result {
                            Ok(receipt) => {
                                job.request = Some(request_id);
                                busy.insert(network);
                                let operation = receipt["operation_id"]
                                    .as_str()
                                    .and_then(|id| id.parse::<Uuid>().ok())
                                    .expect("an admitted operation's receipt names it");
                                self.operations.mark_automatic(operation);
                            }
                            // Transient admission refusals defer without consuming an attempt.
                            Err(error) if matches!(error.status, 409 | 429 | 503) => {
                                tracing::debug!(resource=%id, code=error.code, "device setup step deferred");
                                job.not_before = now + DEFERRAL;
                            }
                            Err(error) => {
                                tracing::debug!(resource=%id, code=error.code, "device setup step refused");
                                Self::setup_failed(job, attempts, now);
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(resource=%id, code=error.code, "device setup step not applicable");
                        let job = self.device_setup.get_mut(&id).unwrap();
                        job.incomplete = true;
                        job.step += 1;
                        job.attempts = 0;
                        continue;
                    }
                }
                break;
            }
        }
        for id in finished {
            let Some(job) = self.device_setup.remove(&id) else {
                continue;
            };
            if job.incomplete {
                tracing::warn!(resource=%id, profile=%job.profile, "device setup incomplete; a new interview retries it");
            }
            self.inventory.device_setup.insert(
                id,
                Record {
                    profile: job.profile,
                    complete: !job.incomplete,
                },
            );
            self.dirty = true;
        }
        // Finished setup operations need no recent window: move them in batches.
        if self.operations.automatic_finished() >= RETIRE_BATCH {
            self.operations.retire();
        }
        // Persist outcomes once a burst drains instead of once per device.
        if self.dirty && self.device_setup.is_empty() {
            self.checkpoint().await;
            // A setup burst commits many full inventory copies. glibc keeps freed arena
            // pages after such bursts; return them once instead of holding the peak.
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            // SAFETY: malloc_trim only releases free pages held by the allocator.
            unsafe {
                libc::malloc_trim(0);
            }
        }
    }

    /// Remember an Aqara reset announcement; the device keeps its settings only if the
    /// keep-settings write follows. Bounded: excess announcements wait for the device to repeat.
    /// Next future retry, so a deferred step does not wait for unrelated activity. Due steps
    /// blocked by a busy network or missing radio resume on that work's own events.
    pub(super) fn setup_deadline(&self) -> Option<Clock> {
        let now = Clock::now();
        self.device_setup
            .values()
            .filter(|j| j.request.is_none() && j.not_before > now)
            .map(|j| j.not_before)
            .min()
    }

    fn setup_failed(job: &mut Job, attempts: u8, now: Clock) {
        job.attempts += 1;
        if job.attempts >= attempts {
            job.incomplete = true;
            job.step += 1;
            job.attempts = 0;
            job.not_before = now;
        } else {
            job.not_before = now + crate::device_setup::backoff(job.attempts);
        }
    }

    fn setup_request(&self, id: Uuid, step: &SetupStep) -> ApiResult<Option<OperationRequest>> {
        let r = &self.inventory.resources[&id];
        let component = r
            .components
            .iter()
            .find(|c| c.key == step.component())
            .ok_or_else(|| ApiError::invalid("setup component missing"))?;
        let request = |target: Target, action: &str, arguments: Value, revision| OperationRequest {
            request_id: Uuid::new_v4(),
            admit_before: (Utc::now() + Duration::seconds(30)).to_rfc3339(),
            target,
            action: action.into(),
            arguments,
            timeout_ms: 30_000,
            expected_revision: revision,
            confirm_within_ms: None,
        };
        let component_target = || Target {
            kind: "component".into(),
            id: component.id.to_string(),
        };
        Ok(Some(match step {
            SetupStep::Bind { cluster, .. } => {
                let destination = Target {
                    kind: "network".into(),
                    id: r.network_id.to_string(),
                };
                if self.inventory.bindings.values().any(|b| {
                    b.source == component.id
                        && b.cluster == *cluster
                        && b.destination == destination
                        && b.status == "confirmed"
                }) {
                    return Ok(None);
                }
                request(
                    Target {
                        kind: "network".into(),
                        id: r.network_id.to_string(),
                    },
                    "binding.set",
                    json!({"source":component.id,"cluster":cluster,"destination":destination}),
                    None,
                )
            }
            SetupStep::Report {
                property,
                minimum_interval_s,
                maximum_interval_s,
                change_raw,
                ..
            } => {
                let mut arguments = json!({"property":property,"minimum_interval_s":minimum_interval_s,"maximum_interval_s":maximum_interval_s});
                if let Some(change) = change_raw {
                    arguments["change_raw"] = json!(change);
                }
                request(
                    Target {
                        kind: "component".into(),
                        id: component.id.to_string(),
                    },
                    "reporting.configure",
                    arguments,
                    Some(r.revision.clone()),
                )
            }
            SetupStep::Read { attributes, .. } => request(
                component_target(),
                "zcl.read",
                json!({"attributes":attributes}),
                None,
            ),
            SetupStep::Write {
                attribute,
                value,
                coordinator_ieee,
                ..
            } => {
                let value = if *coordinator_ieee {
                    json!(
                        self.inventory
                            .networks
                            .get(&r.network_id)
                            .and_then(|n| n.coordinator_identity.as_ref())
                            .ok_or_else(|| ApiError::invalid("coordinator address unknown"))?
                            .coordinator_ieee
                    )
                } else {
                    value
                        .as_ref()
                        .ok_or_else(|| ApiError::invalid("setup write value missing"))?
                        .json()
                };
                request(
                    component_target(),
                    "zcl.write",
                    json!({"attribute":attribute,"value":value}),
                    None,
                )
            }
            SetupStep::Command {
                command, arguments, ..
            } => request(
                component_target(),
                "zcl.command",
                json!({"command":command,"arguments":arguments.iter().map(|(k, v)| (k.clone(), v.json())).collect::<serde_json::Map<_, _>>()}),
                None,
            ),
            SetupStep::Wait { .. } => return Ok(None),
            SetupStep::Action { action, .. } => {
                request(component_target(), action, json!({}), None)
            }
        }))
    }
}
