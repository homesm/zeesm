//! Automatic upkeep of groups, bindings and device scenes: erasing a removed device's copies
//! right after its removal, and reconciling a device against the records when there is a
//! reason to, never on a timer. Jobs are runtime state bounded by the inventory; the record
//! states (`drifted`, `reapplying`, `failed`) are durable, so a restart finds the devices that
//! still need work and waits for each to be heard.
use super::*;
use std::collections::VecDeque;
use tokio::time::Instant as Clock;

/// Retry delay when admission is temporarily refused (pending work, capacity).
const DEFERRAL: std::time::Duration = std::time::Duration::from_secs(2);
/// Shortest time between two automatic reconciliations of one device.
const SPACING: std::time::Duration = std::time::Duration::from_secs(60);
/// Automatic attempts for one reason; the records then stay `failed` until the next reason.
const ATTEMPTS: u8 = 3;
/// Refused admissions one cleanup step waits through before it is dropped.
const REFUSALS: u8 = 15;
/// Deadline of one automatic operation, shorter for battery devices that may sleep.
const DEADLINE_MS: u64 = 30_000;
const SLEEPY_DEADLINE_MS: u64 = 15_000;

/// Why a device is reconciled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reason {
    /// It joined again and may have been reset.
    Joined,
    /// A readback found it lost something the records hold.
    Drift,
    /// Its records still wait for it: drift, re-application or removals left from before.
    Pending,
}
impl Reason {
    fn name(self) -> &'static str {
        match self {
            Self::Joined => "joined",
            Self::Drift => "drift",
            Self::Pending => "pending",
        }
    }
}
pub(super) struct Job {
    reason: Reason,
    attempts: u8,
    /// Waits for the next frame from the device before it runs.
    heard: bool,
    not_before: Clock,
    request: Option<Uuid>,
}
/// A reconciliation the radio is executing, with the plan it was given.
struct Flight {
    plan: Value,
}
#[derive(Clone, Copy, Debug)]
enum Step {
    Scene(Uuid),
    Group(Uuid),
    Binding(Uuid),
    /// A group direct control made for a removed device's control.
    ControllerGroup(Uuid),
}
struct Cleanup {
    network: Uuid,
    step: Step,
    refusals: u8,
    not_before: Clock,
    request: Option<Uuid>,
}
#[derive(Default)]
pub(super) struct Work {
    jobs: BTreeMap<Uuid, Job>,
    flights: BTreeMap<Uuid, Flight>,
    cleanup: VecDeque<Cleanup>,
}

fn request(target: Target, action: &str, arguments: Value, timeout_ms: u64) -> OperationRequest {
    OperationRequest {
        request_id: Uuid::new_v4(),
        admit_before: (Utc::now() + Duration::seconds(30))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        target,
        action: action.into(),
        arguments,
        timeout_ms,
        expected_revision: None,
        confirm_within_ms: None,
    }
}
fn target(kind: &str, id: Uuid) -> Target {
    Target {
        kind: kind.into(),
        id: id.to_string(),
    }
}

impl Actor {
    /// After a restart: records left being re-applied are drifted again, and every device
    /// whose records wait for it is reconciled once it is heard.
    pub(super) fn start_management(&mut self) {
        let mut inventory = self.inventory.clone();
        let mut changed = false;
        for g in inventory
            .groups
            .values_mut_where(|g| g.status == "reapplying")
        {
            g.status = "drifted".into();
            changed = true;
        }
        for b in inventory
            .bindings
            .values_mut_where(|b| b.status == "reapplying")
        {
            b.status = "drifted".into();
            changed = true;
        }
        for s in inventory
            .scenes
            .values_mut_where(|s| s.status == "reapplying")
        {
            s.status = "drifted".into();
            changed = true;
        }
        if changed {
            self.inventory = inventory;
            self.dirty = true;
        }
        // A device on mains is reconciled once its network is ready; a battery device when
        // it is next heard.
        for id in waiting_devices(&self.inventory) {
            let sleepy = self
                .inventory
                .resources
                .get(&id)
                .is_some_and(availability_tracking::passive);
            self.queue_reconcile(id, Reason::Pending, sleepy);
        }
    }

    /// Reconcile `id` for `reason`; `wait` holds it until the device is next heard.
    pub(super) fn queue_reconcile(&mut self, id: Uuid, reason: Reason, wait: bool) {
        if !crate::reconcile::has_records(&self.inventory, id) {
            return;
        }
        match self.management.jobs.get_mut(&id) {
            Some(job) => {
                // A new reason starts its own attempts; a join does not wait.
                if job.reason != reason && job.request.is_none() {
                    job.reason = reason;
                    job.attempts = 0;
                }
                job.heard &= wait;
            }
            None => {
                self.management.jobs.insert(
                    id,
                    Job {
                        reason,
                        attempts: 0,
                        heard: wait,
                        not_before: Clock::now(),
                        request: None,
                    },
                );
            }
        }
    }

    /// Readbacks found these components' devices missing what the records hold. A device
    /// on mains is reconciled at once; a battery device when it is next heard.
    pub(super) fn reconcile_drift(&mut self, components: &[Uuid]) {
        let devices = components
            .iter()
            .filter_map(|c| {
                self.inventory
                    .resources
                    .values()
                    .find(|r| r.components.iter().any(|x| x.id == *c))
                    .map(|r| (r.id, availability_tracking::passive(r)))
            })
            .collect::<BTreeMap<_, _>>();
        for (id, sleepy) in devices {
            self.queue_reconcile(id, Reason::Drift, sleepy);
        }
    }

    /// A frame from the device: a reconciliation waiting for it may run.
    pub(super) fn reconcile_heard(&mut self, id: Uuid) {
        if let Some(job) = self.management.jobs.get_mut(&id) {
            job.heard = false;
        }
    }

    /// The device was removed: nothing more is reconciled for it.
    pub(super) fn reconcile_forget(&mut self, id: Uuid) {
        self.management.jobs.remove(&id);
    }

    /// Erase a just-removed device's copies where the records say they remain: its stored
    /// scenes, then its group memberships, then bindings (those it holds while it answers,
    /// and those other devices hold towards it), then the groups direct control made for it.
    pub(super) fn queue_removal_cleanup(
        &mut self,
        resource: &Resource,
        removal: &lifecycle::Detached,
    ) {
        let network = resource.network_id;
        let mut steps = vec![];
        if removal.cleanup {
            steps.extend(removal.scenes.iter().map(|id| Step::Scene(*id)));
            steps.extend(removal.groups.iter().map(|id| Step::Group(*id)));
        }
        steps.extend(removal.bindings.iter().map(|id| Step::Binding(*id)));
        steps.extend(
            removal
                .controlled
                .iter()
                .map(|id| Step::ControllerGroup(*id)),
        );
        for step in steps {
            self.management.cleanup.push_back(Cleanup {
                network,
                step,
                refusals: 0,
                not_before: Clock::now(),
                request: None,
            });
        }
    }

    /// The operation a cleanup step needs now, from the current records; `None` when
    /// nothing is left to do.
    fn cleanup_request(&self, step: Step) -> Option<OperationRequest> {
        let inventory = &self.inventory;
        let sleepy = |component: Uuid| {
            inventory
                .resources_with_removed()
                .find(|r| r.components.iter().any(|c| c.id == component))
                .is_some_and(availability_tracking::passive)
        };
        let deadline = |component: Option<Uuid>| {
            if component.is_some_and(sleepy) {
                SLEEPY_DEADLINE_MS
            } else {
                DEADLINE_MS
            }
        };
        match step {
            Step::Scene(id) => {
                let s = inventory
                    .scenes
                    .get(&id)
                    .filter(|s| s.status != "removed" && !s.pending_removals.is_empty())?;
                let first = s.pending_removals.first().map(|v| v.component_id);
                Some(if s.targets.is_empty() {
                    request(
                        target("scene", id),
                        "scene.remove",
                        json!({}),
                        deadline(first),
                    )
                } else {
                    let mut arguments =
                        json!({"name":s.name,"execution":s.execution,"values":s.targets});
                    arguments["group_id"] = json!(s.group_id);
                    arguments["zigbee_scene_id"] = json!(s.zigbee_scene_id);
                    request(
                        target("scene", id),
                        "scene.store",
                        arguments,
                        deadline(first),
                    )
                })
            }
            Step::Group(id) => {
                let g = inventory
                    .groups
                    .get(&id)
                    .filter(|g| !g.pending_removals.is_empty())?;
                let first = g.pending_removals.first().copied();
                Some(request(
                    target("group", id),
                    "group.members.set",
                    json!({"members":g.members}),
                    deadline(first),
                ))
            }
            Step::Binding(id) => {
                let b = inventory
                    .bindings
                    .get(&id)
                    .filter(|b| b.status == "orphaned")?;
                Some(request(
                    target("binding", id),
                    "binding.remove",
                    json!({}),
                    deadline(Some(b.source)),
                ))
            }
            Step::ControllerGroup(id) => {
                let g = inventory.groups.get(&id)?;
                let (bindings, scenes) = crate::groups::dependents(inventory, id);
                let ended = g.controller.is_some_and(|c| inventory.removed_component(c));
                (ended && bindings.is_empty() && scenes.is_empty() && g.pending_removals.is_empty())
                    .then(|| request(target("group", id), "group.remove", json!({}), DEADLINE_MS))
            }
        }
    }

    /// A reconciliation ended without the device's answer: its re-applied records stay
    /// drifted, or failed once the job gives up.
    async fn reconcile_unanswered(&mut self, plan: &Value, give_up: bool) {
        let mut inventory = self.inventory.clone();
        let changed = crate::reconcile::unresolved(&mut inventory, plan, give_up);
        if changed.is_empty() {
            return;
        }
        match self.store.commit(vec![], Some(inventory.clone())).await {
            Ok(()) => self.inventory = inventory,
            Err(error) => {
                tracing::error!(%error, "reconciliation outcome could not be saved");
                return;
            }
        }
        for (kind, id) in changed {
            match kind.as_str() {
                "group" => self.emit_group(id),
                "binding" => self.emit_binding(id),
                _ => self.emit_scene(id),
            }
        }
    }

    /// Advance automatic cleanup and reconciliation: at most one such operation per
    /// network at a time, never while client operations need the retention it would use.
    pub(super) async fn drive_management(&mut self) {
        // Reconciliations that ended without an answer.
        let ended = self
            .management
            .flights
            .keys()
            .filter(|id| self.operations.get(id).is_none())
            .copied()
            .collect::<Vec<_>>();
        for id in ended {
            if let Some(flight) = self.management.flights.remove(&id) {
                self.reconcile_unanswered(&flight.plan, false).await;
            }
        }
        if self.management.jobs.is_empty() && self.management.cleanup.is_empty() {
            return;
        }
        let now = Clock::now();
        let mut busy = std::collections::BTreeSet::new();
        // Finished reconciliations.
        let mut give_up = vec![];
        let resources = &self.inventory.resources;
        self.management
            .jobs
            .retain(|id, _| resources.contains_key(id));
        for (id, job) in &mut self.management.jobs {
            let Some(request) = job.request else {
                continue;
            };
            match self
                .operations
                .request_status(setup::PRINCIPAL, request)
                .unwrap_or("failed")
            {
                "queued" | "running" => {
                    busy.insert(resources[id].network_id);
                }
                "succeeded" => {
                    job.request = None;
                    job.attempts = ATTEMPTS;
                }
                _ => {
                    job.request = None;
                    job.attempts += 1;
                    if job.attempts >= ATTEMPTS {
                        give_up.push(*id);
                    } else {
                        // Tried again once the device is heard, not on a timer.
                        job.heard = true;
                        job.not_before = now + SPACING;
                    }
                }
            }
        }
        self.management
            .jobs
            .retain(|_, j| j.request.is_some() || j.attempts < ATTEMPTS);
        for id in give_up {
            tracing::info!(resource = %id, "reconciliation gave up; the records stay failed until the device joins again or someone reconciles it");
            if let Some(plan) = crate::reconcile::plan(&self.inventory, id) {
                self.reconcile_unanswered(&plan, true).await;
            }
        }
        // Finished cleanup steps.
        for step in &self.management.cleanup {
            if step.request.is_some_and(|request| {
                self.operations
                    .request_status(setup::PRINCIPAL, request)
                    .is_some_and(|s| matches!(s, "queued" | "running"))
            }) {
                busy.insert(step.network);
            }
        }
        let operations = &self.operations;
        self.management.cleanup.retain(|step| {
            step.request.is_none_or(|request| {
                operations
                    .request_status(setup::PRINCIPAL, request)
                    .is_some_and(|s| matches!(s, "queued" | "running"))
            })
        });
        // Automatic work never consumes the operation retention needed by clients.
        if self.operations.len() * 2 >= self.operation_limit() {
            return;
        }
        let ready = |actor: &Self, network: Uuid| {
            actor.radios.contains_key(&network)
                && actor
                    .inventory
                    .networks
                    .get(&network)
                    .is_some_and(|n| n.state == "ready")
        };
        // The next cleanup step of each idle network, in removal order.
        let mut index = 0;
        while index < self.management.cleanup.len() {
            let (network, step, waiting) = {
                let c = &self.management.cleanup[index];
                (c.network, c.step, c.request.is_some() || c.not_before > now)
            };
            if waiting || busy.contains(&network) || !ready(self, network) {
                busy.insert(network);
                index += 1;
                continue;
            }
            let Some(request) = self.cleanup_request(step) else {
                self.management.cleanup.remove(index);
                continue;
            };
            let id = request.request_id;
            match Box::pin(self.submit(setup::PRINCIPAL, request)).await {
                Ok(_) => {
                    self.management.cleanup[index].request = Some(id);
                    busy.insert(network);
                    index += 1;
                }
                Err(error) if matches!(error.status, 409 | 429 | 503) => {
                    let c = &mut self.management.cleanup[index];
                    c.refusals += 1;
                    if c.refusals > REFUSALS {
                        tracing::info!(
                            ?step,
                            code = error.code,
                            "removal cleanup step dropped after repeated refusals"
                        );
                        self.management.cleanup.remove(index);
                    } else {
                        c.not_before = now + DEFERRAL;
                        busy.insert(network);
                        index += 1;
                    }
                }
                Err(error) => {
                    tracing::info!(?step, code = error.code, "removal cleanup step refused");
                    self.management.cleanup.remove(index);
                }
            }
        }
        // Due reconciliations on idle networks.
        let due = self
            .management
            .jobs
            .iter()
            .filter(|(_, j)| j.request.is_none() && !j.heard && j.not_before <= now)
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in due {
            let Some(r) = self.inventory.resources.get(&id) else {
                continue;
            };
            let network = r.network_id;
            if busy.contains(&network) || !ready(self, network) {
                continue;
            }
            let timeout = if availability_tracking::passive(r) {
                SLEEPY_DEADLINE_MS
            } else {
                DEADLINE_MS
            };
            let reason = self.management.jobs[&id].reason;
            let request = request(
                target("resource", id),
                crate::reconcile::ACTION,
                json!({}),
                timeout,
            );
            let request_id = request.request_id;
            match Box::pin(self.submit(setup::PRINCIPAL, request)).await {
                Ok(_) => {
                    tracing::debug!(resource = %id, reason = reason.name(), "reconciliation started");
                    if let Some(job) = self.management.jobs.get_mut(&id) {
                        job.request = Some(request_id);
                    }
                    busy.insert(network);
                }
                Err(error) if error.code == "nothing_to_reconcile" => {
                    self.management.jobs.remove(&id);
                }
                Err(error) if matches!(error.status, 409 | 429 | 503) => {
                    if let Some(job) = self.management.jobs.get_mut(&id) {
                        job.not_before = now + DEFERRAL;
                    }
                }
                Err(error) => {
                    tracing::info!(resource = %id, code = error.code, "reconciliation refused");
                    self.management.jobs.remove(&id);
                }
            }
        }
    }

    /// The next time automatic management work becomes due.
    pub(super) fn management_deadline(&self) -> Option<Clock> {
        let now = Clock::now();
        let jobs = self
            .management
            .jobs
            .values()
            .filter(|j| j.request.is_none() && !j.heard && j.not_before > now)
            .map(|j| j.not_before);
        let steps = self
            .management
            .cleanup
            .iter()
            .filter(|c| c.request.is_none() && c.not_before > now)
            .map(|c| c.not_before);
        jobs.chain(steps).min()
    }

    /// `device.reconcile`: plan from the current records, mark drifted records as being
    /// re-applied in the admission commit, and send the plan to the device's radio as one
    /// command of that device, so it runs beside other devices' work.
    pub(super) async fn submit_reconcile(
        &mut self,
        principal: &str,
        mut request: OperationRequest,
        hash: String,
        id: Uuid,
    ) -> ApiResult<Value> {
        let r = self
            .inventory
            .resources
            .get(&id)
            .cloned()
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        if request
            .expected_revision
            .as_ref()
            .is_some_and(|v| *v != r.revision)
        {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "target revision changed",
            ));
        }
        if r.left_at.is_some() {
            return Err(ApiError::new(
                409,
                "device_left",
                "the device left the network; it is reconciled when it joins again",
            ));
        }
        if self
            .operations
            .values()
            .any(|o| o.action == crate::reconcile::ACTION && o.target == request.target)
        {
            return Err(ApiError::new(
                409,
                "operation_in_progress",
                "this device is already being reconciled",
            ));
        }
        let plan = crate::reconcile::plan(&self.inventory, id).ok_or_else(|| {
            ApiError::new(
                409,
                "nothing_to_reconcile",
                "the device holds no groups, bindings or device scenes to check",
            )
        })?;
        let network = r.network_id;
        if self
            .inventory
            .networks
            .get(&network)
            .is_none_or(|n| n.state != "ready")
        {
            return Err(ApiError::new(
                503,
                "network_unavailable",
                "network is not ready",
            ));
        }
        let ieee = r
            .external_ids
            .ieee()
            .map(String::from)
            .ok_or_else(|| ApiError::invalid("device has no IEEE address"))?;
        request.arguments = plan.clone();
        let reservation = self
            .queue_budgets
            .reserve(network, Some(ieee.as_str()), &request)?;
        let permit = self
            .radios
            .get(&network)
            .ok_or_else(ApiError::unavailable)?
            .commands
            .clone()
            .try_reserve_owned()
            .map_err(|_| ApiError::new(429, "resource_limit", "radio queue full"))?;
        let created = now();
        let op = Operation {
            progress: None,
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "queued".into(),
            created_at: created.clone(),
            updated_at: created,
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            evidence: vec![],
            outcomes: vec![],
            result: None,
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        let mut inventory = self.inventory.clone();
        crate::reconcile::reapplying(&mut inventory, &plan);
        self.inventory = self
            .store
            .commit_inventory(vec![op.clone()], inventory)
            .await
            .map_err(|_| ApiError::unavailable())?;
        let (groups, bindings, scenes) = crate::reconcile::records(&plan);
        for id in groups {
            self.emit_group(id);
        }
        for id in bindings {
            self.emit_binding(id);
        }
        for id in scenes {
            self.emit_scene(id);
        }
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(request.timeout_ms);
        let result = accepted(&op);
        self.management
            .flights
            .insert(op.operation_id, Flight { plan });
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        permit.send(radio::Command {
            _reservation: Some(reservation),
            id: op.operation_id,
            request,
            ieee: Some(ieee),
            endpoint: None,
            address: None,
            deadline,
        });
        Ok(result)
    }

    /// The device answered a reconciliation: record its evidence and the outcome.
    pub(super) async fn finish_reconcile(
        &mut self,
        network: Uuid,
        id: Uuid,
        result: Value,
    ) -> anyhow::Result<()> {
        let Some(flight) = self.management.flights.remove(&id) else {
            return Ok(());
        };
        let Some(mut op) = self.operations.get(&id).filter(|o| o.active()).cloned() else {
            return Ok(());
        };
        let mut inventory = self.inventory.clone();
        let source = self
            .inventory
            .networks
            .get(&network)
            .map_or("unknown", |n| n.backend.as_str())
            .to_owned();
        op.updated_at = now();
        let touched = match crate::reconcile::apply(&mut inventory, &flight.plan, &result) {
            Ok(applied) => {
                op.status = if applied.complete {
                    "succeeded"
                } else if applied.uncertain {
                    "unknown"
                } else {
                    "failed"
                }
                .into();
                op.evidence
                    .push(json!({"kind":"protocol_response","at":now(),"source":source}));
                let reapplied = applied
                    .outcomes
                    .iter()
                    .filter(|o| o["status"] == "reapplied")
                    .count();
                op.result = Some(
                    json!({"resource_id":op.target.id,"checked":applied.outcomes.len(),"reapplied":reapplied,
                        "truncated":flight.plan["truncated"],"source":source}),
                );
                if !applied.complete {
                    op.error = Some(
                        json!({"code":"partial_completion","message":"the device did not confirm every record; it is tried again when it is next heard"}),
                    );
                }
                op.outcomes = applied.outcomes;
                (applied.groups, applied.bindings, applied.scenes)
            }
            Err(error) => {
                op.status = "unknown".into();
                op.error =
                    Some(json!({"code":"invalid_coordinator_reply","message":error.message}));
                crate::reconcile::unresolved(&mut inventory, &flight.plan, false);
                crate::reconcile::records(&flight.plan)
            }
        };
        self.inventory = self
            .store
            .commit_inventory(vec![op.clone()], inventory)
            .await?;
        for id in touched.0 {
            self.emit_group(id);
        }
        for id in touched.1 {
            self.emit_binding(id);
        }
        for id in touched.2 {
            self.emit_scene(id);
        }
        self.operations.insert(id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(())
    }
}

/// Devices whose records wait for them: drifted or re-applied records, removals pending on
/// a current device, and bindings it holds that are to be erased.
fn waiting_devices(inventory: &Inventory) -> std::collections::BTreeSet<Uuid> {
    let owner = |component: Uuid| {
        inventory
            .resources
            .values()
            .find(|r| r.components.iter().any(|c| c.id == component))
            .map(|r| r.id)
    };
    let mut devices = std::collections::BTreeSet::new();
    // Records that failed earlier wait for the next reason (a join or an explicit request).
    let stale = |status: &str| matches!(status, "drifted" | "reapplying");
    for g in inventory.groups.values() {
        let members: Box<dyn Iterator<Item = &Uuid>> = if stale(&g.status) {
            Box::new(g.members.iter().chain(&g.pending_removals))
        } else {
            Box::new(g.pending_removals.iter())
        };
        devices.extend(members.filter_map(|c| owner(*c)));
    }
    for b in inventory.bindings.values() {
        if stale(&b.status) || b.status == "orphaned" {
            devices.extend(owner(b.source));
        }
    }
    for s in inventory
        .scenes
        .values()
        .filter(|s| s.execution == "device")
    {
        let entries: Box<dyn Iterator<Item = &crate::scenes::Values>> = if stale(&s.status) {
            Box::new(s.targets.iter().chain(&s.pending_removals))
        } else {
            Box::new(s.pending_removals.iter())
        };
        devices.extend(entries.filter_map(|v| owner(v.component_id)));
    }
    devices
}
