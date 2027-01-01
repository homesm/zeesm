//! Device replacement as one durable operation. Admission moves the name and settings and
//! records the journal; the main loop then runs the shared group, binding and scene
//! operations one at a time and finally detaches the replaced device into a removed
//! record. Steps are independent: finished steps stay, nothing is compensated, and a retry
//! re-plans from the current records.
use super::*;
use crate::replacement::{self as plan, Item, Kind, Step};

fn bump(revision: &mut String) {
    *revision = (revision.parse::<u64>().unwrap_or(0) + 1).to_string();
}

impl Actor {
    /// The replaced device: a current record, or a removed one with `true`.
    fn replaced(&self, id: Uuid) -> Option<(&Resource, bool)> {
        self.inventory
            .resources
            .get(&id)
            .map(|r| (r, false))
            .or_else(|| {
                self.inventory
                    .removed_resources
                    .get(&id)
                    .map(|r| (&r.resource, true))
            })
    }
    /// Compatible devices and what a replacement of `id` moves, computed on read.
    pub(super) fn replacement_view(
        &self,
        policy: &crate::permissions::Policy,
        id: Uuid,
    ) -> ApiResult<Value> {
        let (old, removed) = self
            .replaced(id)
            .ok_or_else(|| ApiError::new(404, "not_found", "device record not found"))?;
        if !policy.resource(old) {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "resource outside grants",
            ));
        }
        let mut view = plan::view(&self.inventory, policy, old, removed);
        let active = self
            .replacing
            .iter()
            .find(|(_, device)| **device == id)
            .map(|(operation, _)| *operation);
        view["active_operation"] = json!(active);
        Ok(view)
    }
    pub(super) async fn submit_replacement(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        id: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        let policy = self.policy(principal)?;
        let (old, removed) = self
            .replaced(id)
            .map(|(r, removed)| (r.clone(), removed))
            .ok_or_else(|| ApiError::new(404, "not_found", "device record not found"))?;
        if request.expected_revision.as_ref() != Some(&old.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "device revision changed",
            ));
        }
        let new_id = request.arguments["resource_id"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or_else(|| ApiError::invalid("resource_id must name the new device"))?;
        let new = self
            .inventory
            .resources
            .get(&new_id)
            .cloned()
            .ok_or_else(|| ApiError::new(404, "not_found", "replacement device not found"))?;
        if !policy.resource(&new) {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "the new device is outside this principal's grants",
            ));
        }
        if let Some(reason) = plan::incompatible(&old, &new) {
            return Err(ApiError::new(
                422,
                "replacement_incompatible",
                plan::explain(reason),
            ));
        }
        let journal = self.inventory.replacements.get(&id).cloned();
        if journal.as_ref().is_some_and(|j| j.new != new_id) {
            return Err(ApiError::new(
                409,
                "replacement_in_progress",
                "this device is already being replaced by another device; continue with that device or remove it first",
            ));
        }
        if self
            .inventory
            .replacements
            .iter()
            .any(|(other, j)| *other == new_id || j.new == id || (*other != id && j.new == new_id))
        {
            return Err(ApiError::new(
                409,
                "replacement_conflict",
                "one of these devices is part of another unfinished replacement",
            ));
        }
        if self.replacing.values().any(|device| *device == id) {
            return Err(ApiError::new(
                409,
                "operation_conflict",
                "this device's replacement is already running",
            ));
        }
        let records = plan::plan(&self.inventory, &old, removed, &new);
        if records.records() > plan::MAX_RECORDS {
            return Err(ApiError::new(
                422,
                "replacement_too_large",
                "the device is used by more than 64 groups, bindings and scenes; remove some first",
            ));
        }
        // Like a removal, a replacement needs grants covering every record it changes.
        let inventory = &self.inventory;
        let mut outside = false;
        for id in &records.groups {
            outside |= inventory
                .groups
                .get(id)
                .is_some_and(|g| !policy.group(inventory, g));
        }
        for id in &records.bindings {
            outside |= inventory
                .bindings
                .get(id)
                .is_some_and(|b| !policy.binding(inventory, b));
        }
        for id in &records.scenes {
            outside |= inventory
                .scenes
                .get(id)
                .is_some_and(|s| !policy.scene(inventory, s));
        }
        if outside {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "the replacement affects records outside this principal's grants",
            ));
        }
        let radio = !records.takeover().is_empty() || !records.cleanup().is_empty();
        let ready = self
            .inventory
            .networks
            .get(&old.network_id)
            .is_some_and(|n| n.state == "ready");
        if radio && !ready {
            return Err(ApiError::new(
                503,
                "network_unavailable",
                "network is not ready",
            ));
        }
        if !removed && self.inventory.removed_resources.len() >= self.config.device_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "removed-device recovery quota reached",
            ));
        }
        let at = now();
        let mut inventory = self.inventory.clone();
        let moved = journal.is_none();
        let journal = journal.unwrap_or_else(|| plan::Journal {
            new: new_id,
            name: old.name.clone(),
            ha_exposure: old.ha_exposure,
            started_at: at.clone(),
        });
        let mut settings = json!({"item":"settings","kind":"settings","phase":"settings","status":"done","name":journal.name,"replaced_name":plan::replaced_name(&journal.name)});
        if moved {
            let exposure = policy.require("configuration.manage").is_ok();
            // Both names are now chosen, so a later interview keeps them.
            if let Some(device) = inventory.resources.get_mut(&new_id) {
                device.name.clone_from(&journal.name);
                device.custom_name = true;
                if exposure {
                    device.ha_exposure = journal.ha_exposure;
                }
                bump(&mut device.revision);
            }
            let record = if removed {
                inventory
                    .removed_resources
                    .get_mut(&id)
                    .map(|r| &mut r.resource)
            } else {
                inventory.resources.get_mut(&id)
            };
            if let Some(record) = record {
                record.name = plan::replaced_name(&journal.name);
                record.custom_name = true;
                bump(&mut record.revision);
            }
            if exposure || journal.ha_exposure == new.ha_exposure {
                settings["ha_exposure"] = json!(journal.ha_exposure);
            } else {
                // HA exposure is a configuration setting; this principal moves the name only.
                settings["ha_exposure"] = json!(new.ha_exposure);
                settings["reason"] = json!("configuration_permission_required");
            }
            inventory.replacements.insert(id, journal.clone());
        } else {
            settings["reason"] = json!("already_in_place");
        }
        let total = 1 + records.takeover().len() + records.cleanup().len() + usize::from(!removed);
        let op = Operation {
            progress: Some(Progress {
                stage: "settings".into(),
                completed: 1,
                total: u16::try_from(total).unwrap_or(u16::MAX),
            }),
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "running".into(),
            created_at: at.clone(),
            updated_at: at.clone(),
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            evidence: vec![
                json!({"kind":"durable_local_commit","at":at,"source":"device_replacement"}),
            ],
            outcomes: vec![settings],
            result: Some(
                json!({"resource_id":id,"replacement_id":new_id,"same_network":records.same_network,"already_removed":removed}),
            ),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .commit(vec![op.clone()], Some(inventory.clone()))
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.inventory = inventory;
        if moved {
            // The replaced device is renamed first, so one name never names two devices.
            for device in [id, new_id] {
                if let Some(resource) = self.inventory.resources.get(&device).cloned() {
                    self.emit(
                        "resource.upsert",
                        Target {
                            kind: "resource".into(),
                            id: device.to_string(),
                        },
                        json!(resource),
                    );
                }
            }
        }
        self.replacing.insert(op.operation_id, id);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }
    /// Advance running replacements after a loop turn. Local steps finish at once, so a
    /// bounded number runs per turn; a radio step waits for its shared operation.
    pub(super) async fn drive_replacements(&mut self) {
        if self.replacing.is_empty() {
            return;
        }
        for id in self.replacing.keys().copied().collect::<Vec<_>>() {
            for _ in 0..16 {
                match self.advance_replacement(id).await {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        // Progress cannot be saved: stop here; a restart reports the attempt.
                        tracing::error!(%error, operation = %id, "replacement progress could not be saved");
                        self.replacing.remove(&id);
                        break;
                    }
                }
            }
        }
    }
    /// One step of a running replacement; `true` when another may follow at once.
    async fn advance_replacement(&mut self, id: Uuid) -> anyhow::Result<bool> {
        let Some(old) = self.replacing.get(&id).copied() else {
            return Ok(false);
        };
        let running = self.operations.get(&id).filter(|op| op.status == "running");
        let Some(mut op) = running.cloned() else {
            // Ended elsewhere: a network stop or shutdown recorded its outcome.
            self.replacing.remove(&id);
            return Ok(false);
        };
        if let Some(index) = op.outcomes.iter().position(|o| o["status"] == "running") {
            let step = op.outcomes[index]["operation_id"]
                .as_str()
                .and_then(|v| v.parse::<Uuid>().ok());
            if step.is_some_and(|step| self.operations.get(&step).is_some()) {
                return Ok(false);
            }
            let record = match step {
                Some(step) => self.finished_operation(step).await,
                None => None,
            };
            let kind = op.outcomes[index]["kind"]
                .as_str()
                .and_then(Kind::parse)
                .unwrap_or(Kind::Group);
            let mut watch = vec![];
            for value in op.outcomes[index]["watch"].as_array().into_iter().flatten() {
                watch.extend(value.as_str().and_then(|v| v.parse::<Uuid>().ok()));
            }
            let status = plan::evaluate(kind, &watch, record.as_ref());
            let outcome = &mut op.outcomes[index];
            outcome["status"] = json!(status);
            if let Some(object) = outcome.as_object_mut() {
                object.remove("watch");
            }
            if status != "done"
                && let Some(error) = record.as_ref().and_then(|r| r.error.as_ref())
            {
                outcome["message"] = error["message"].clone();
            }
            self.save_replacement(op).await?;
            return Ok(true);
        }
        self.next_replacement_step(old, op).await
    }
    /// Re-plan from the current records and run the first step not yet attempted.
    async fn next_replacement_step(
        &mut self,
        old: Uuid,
        mut op: Operation,
    ) -> anyhow::Result<bool> {
        let journal = self.inventory.replacements.get(&old);
        let parties = journal.and_then(|j| {
            let new = self.inventory.resources.get(&j.new)?.clone();
            let (record, removed) = self.replaced(old)?;
            Some((record.clone(), removed, new))
        });
        let Some((record, removed, new)) = parties else {
            let error = json!({"code":"replacement_cancelled","message":"a device in this replacement was removed or restored before it finished"});
            return self.end_replacement(op, "failed", error).await;
        };
        let records = plan::plan(&self.inventory, &record, removed, &new);
        let attempted = op
            .outcomes
            .iter()
            .filter_map(|o| o["item"].as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let waiting = |items: Vec<Item>| {
            items
                .into_iter()
                .filter(|item| !attempted.contains(item.key().as_str()))
                .collect::<Vec<_>>()
        };
        let takeover = waiting(records.takeover());
        let cleanup = waiting(records.cleanup());
        // Cleanup and removal follow only when every takeover step finished.
        let blocked = op.outcomes.iter().any(|o| {
            o["phase"] == "takeover" && !matches!(o["status"].as_str(), Some("done" | "skipped"))
        });
        if takeover.is_empty() && blocked {
            return self.partial_replacement(op).await;
        }
        let next = match takeover.first() {
            Some(item) => Some(*item),
            None => cleanup.first().copied(),
        };
        let Some(item) = next else {
            return self
                .finish_replacement(op, old, &record, removed, &records)
                .await;
        };
        let remaining = DateTime::parse_from_rfc3339(&op.deadline)
            .map(|d| d.signed_duration_since(Utc::now()).num_milliseconds())
            .unwrap_or(0);
        if remaining <= 0 {
            let error = json!({"code":"deadline_elapsed","message":"the time limit ended before every step ran; finished steps are kept and a retry continues with the rest"});
            return self.end_replacement(op, "failed", error).await;
        }
        let map = plan::components(&record, &new);
        let context = plan::Context {
            inventory: &self.inventory,
            old: &record,
            new: &new,
            removed,
            map: &map,
            old_reachable: !removed && record.availability == "online",
        };
        let step = plan::step(&context, item);
        let left = takeover.len() + cleanup.len() + usize::from(!removed);
        op.progress = Some(Progress {
            stage: item.kind.name().into(),
            completed: u16::try_from(op.outcomes.len()).unwrap_or(u16::MAX),
            total: u16::try_from(op.outcomes.len() + left).unwrap_or(u16::MAX),
        });
        match step {
            Step::Settled { status, reason } => {
                op.outcomes.push(plan::outcome(item, status, Some(reason)));
            }
            Step::Submit {
                target,
                action,
                arguments,
                watch,
                device,
            } => {
                let mut outcome = plan::outcome(item, "running", None);
                if let Some(device) = device {
                    let wake = self
                        .inventory
                        .resources
                        .get(&device)
                        .is_some_and(plan::battery);
                    outcome["device_id"] = json!(device);
                    outcome["wake"] = json!(wake);
                }
                let request = OperationRequest {
                    request_id: Uuid::new_v4(),
                    admit_before: (Utc::now() + Duration::seconds(30))
                        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    target,
                    action: action.into(),
                    arguments,
                    timeout_ms: (remaining as u64).clamp(1_000, plan::STEP_TIMEOUT_MS),
                    expected_revision: None,
                    confirm_within_ms: None,
                };
                let principal = op.principal_id.clone();
                match self.submit(&principal, request).await {
                    Ok(receipt) => {
                        outcome["operation_id"] = receipt["operation_id"].clone();
                        outcome["watch"] = json!(watch);
                    }
                    Err(error) => {
                        // Refused before transmission, for example by pending work on a record.
                        let status = if item.kind.cleanup() {
                            "left_for_cleanup"
                        } else {
                            "failed"
                        };
                        outcome["status"] = json!(status);
                        outcome["reason"] = json!(error.code);
                        outcome["message"] = json!(error.message);
                    }
                }
                op.outcomes.push(outcome);
            }
        }
        self.save_replacement(op).await?;
        Ok(true)
    }
    /// A finished operation's stored body.
    async fn finished_operation(&self, id: Uuid) -> Option<Operation> {
        let row = self.store.operation_record(id).await.ok()?;
        serde_json::from_slice(&row.body).ok()
    }
    async fn save_replacement(&mut self, mut op: Operation) -> anyhow::Result<()> {
        op.updated_at = now();
        self.store.operation(op.clone()).await?;
        self.emit("operation", op.target.clone(), json!(op));
        self.operations.insert(op.operation_id, op);
        Ok(())
    }
    async fn end_replacement(
        &mut self,
        mut op: Operation,
        status: &str,
        error: Value,
    ) -> anyhow::Result<bool> {
        let id = op.operation_id;
        op.status = status.into();
        op.error = Some(error);
        if let Some(progress) = op.progress.as_mut() {
            progress.stage = "finished".into();
        }
        self.save_replacement(op).await?;
        self.replacing.remove(&id);
        Ok(false)
    }
    /// A takeover step did not finish: leave everything as it is for a retry.
    async fn partial_replacement(&mut self, op: Operation) -> anyhow::Result<bool> {
        let uncertain = op
            .outcomes
            .iter()
            .any(|o| o["phase"] == "takeover" && o["status"] == "unknown");
        let status = if uncertain { "unknown" } else { "failed" };
        let error = json!({"code":"partial_completion","message":"some steps did not finish; finished steps are kept, the old device was not removed and a retry continues with the rest"});
        self.end_replacement(op, status, error).await
    }
    /// Every takeover step finished: detach the replaced device into a removed record, or
    /// keep an already removed one, and drop the journal in the same commit.
    async fn finish_replacement(
        &mut self,
        mut op: Operation,
        old: Uuid,
        record: &Resource,
        removed: bool,
        records: &plan::Plan,
    ) -> anyhow::Result<bool> {
        let at = now();
        let mut inventory = self.inventory.clone();
        let journal = inventory.replacements.remove(&old);
        // A group made for one of the old device's controls (direct control) now belongs to
        // the matching control of the new device, whose bindings the takeover recreated.
        if records.same_network
            && let Some(new) = journal.and_then(|j| inventory.resources.get(&j.new).cloned())
        {
            let map = plan::components(record, &new);
            for group in inventory.groups.values_mut() {
                if let Some(next) = group.controller.and_then(|c| map.get(&c).copied()) {
                    group.controller = Some(next);
                    bump(&mut group.revision);
                }
            }
        }
        let mut writes = vec![];
        let mut detached = None;
        let mut removal = json!({"item":"removal","kind":"removal","phase":"removal","status":"skipped","reason":"already_removed"});
        if !removed {
            let mut resource = record.clone();
            // The cleanup steps already asked the old device; what it kept stays on it.
            let detach = self.detach_device(
                &op.principal_id,
                &mut inventory,
                &mut resource,
                true,
                false,
                Some(op.operation_id),
                &at,
                &mut writes,
            );
            match detach {
                Ok(done) => {
                    removal["status"] = json!("done");
                    removal["reason"] = json!("removed_record_kept");
                    detached = Some((resource, done));
                }
                Err(error) => {
                    removal["status"] = json!("failed");
                    removal["reason"] = json!(error.code);
                    removal["message"] = json!(error.message);
                    op.outcomes.push(removal);
                    let error = json!({"code":error.code,"message":"the old device could not be moved to Removed devices; finished steps are kept and a retry continues"});
                    return self.end_replacement(op, "failed", error).await;
                }
            }
        }
        op.outcomes.push(removal);
        op.status = "succeeded".into();
        op.error = None;
        op.updated_at = at.clone();
        let steps = u16::try_from(op.outcomes.len()).unwrap_or(u16::MAX);
        op.progress = Some(Progress {
            stage: "finished".into(),
            completed: steps,
            total: steps,
        });
        op.evidence
            .push(json!({"kind":"durable_local_commit","at":at,"source":"device_replacement"}));
        if let Some(result) = op.result.as_mut() {
            result["old_device_removed"] = json!(true);
            result["cleanup"] = detached
                .as_ref()
                .map_or(Value::Null, |(_, done)| done.summary());
            if !records.same_network {
                // A device on another network takes over the name and settings only.
                result["left_behind"] = json!({"groups":records.groups,"bindings":records.bindings,"scenes":records.scenes});
            }
        }
        let id = op.operation_id;
        writes.push(op);
        self.store
            .commit(writes.clone(), Some(inventory.clone()))
            .await?;
        self.inventory = inventory;
        self.replacing.remove(&id);
        self.backup_changed(record.network_id);
        if let Some((resource, done)) = detached {
            self.forgotten(&resource, done);
        }
        for update in writes {
            self.operations.insert(update.operation_id, update.clone());
            self.emit("operation", update.target.clone(), json!(update));
        }
        Ok(false)
    }
}
