//! Scheduled firmware updates in the actor: admitting and removing schedules, the one deadline
//! the actor waits for, and starting the ordinary update when a window opens. A schedule never
//! holds the network's transfer slot before its window: the update runs like an installed check
//! (download, verification, transfer, version confirmation) once the window opens and the
//! network is ready and free, with the window's close as its deadline.
use super::*;
use crate::ota_schedule::{Due, Schedule};

/// Runtime state of the schedules: when to look again, whether something changed that may let
/// a waiting window start, and why each open window could not start yet.
pub(super) struct Schedules {
    next: Option<tokio::time::Instant>,
    kick: bool,
    blocked: BTreeMap<Uuid, &'static str>,
}
impl Schedules {
    /// The first actor turn looks at the schedules loaded with the inventory.
    pub(super) fn starting() -> Self {
        Self {
            next: None,
            kick: true,
            blocked: BTreeMap::new(),
        }
    }
}

impl Actor {
    pub(super) async fn submit_ota_schedule(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        target: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        let policy = self.policy(principal)?;
        if principal == "mqtt" && !self.config.mqtt.ota_updates {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "MQTT firmware updates are disabled.",
            ));
        }
        let resource = self
            .inventory
            .resources
            .get(&target)
            .cloned()
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        if request.expected_revision.as_ref() != Some(&resource.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "Device revision changed.",
            ));
        }
        let mut inventory = self.inventory.clone();
        let result = if request.action == "device.ota.unschedule" {
            let removed = inventory.ota_schedules.remove(&target).is_some();
            json!({"resource_id":target,"removed":removed})
        } else {
            self.inventory
                .descriptors
                .get(&target)
                .and_then(super::ota_check::ota_client_endpoint)
                .ok_or_else(|| {
                    ApiError::new(
                        422,
                        "ota_unsupported",
                        "The device did not advertise an OTA Upgrade client.",
                    )
                })?;
            let check = request.arguments["check_id"]
                .as_str()
                .and_then(|v| v.parse::<Uuid>().ok())
                .ok_or_else(|| ApiError::invalid("check_id"))?;
            let (start, end) = crate::ota_schedule::window(
                &request.arguments["start"],
                &request.arguments["end"],
                Utc::now(),
            )
            .map_err(ApiError::invalid)?;
            let shared = principal == "mqtt";
            let (image, from) = self
                .checked_image(principal, policy.admin || shared, check, &request.target)
                .await?;
            let replaced = inventory.ota_schedules.contains_key(&target);
            if !replaced && inventory.ota_schedules.len() >= self.config.device_limit() {
                return Err(ApiError::new(
                    429,
                    "resource_limit",
                    "firmware schedule capacity reached",
                ));
            }
            let schedule = Schedule {
                resource: target,
                network: resource.network_id,
                start,
                end,
                image,
                from_file_version: from,
                check_id: check,
                principal: principal.into(),
                created_at: now(),
            };
            let view = schedule.view();
            inventory.ota_schedules.insert(target, schedule);
            json!({"schedule":view,"replaced":replaced})
        };
        let at = now();
        let op = Operation {
            progress: None,
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "succeeded".into(),
            created_at: at.clone(),
            updated_at: at.clone(),
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            evidence: vec![json!({"kind":"durable_local_commit","at":at,"source":"ota_schedule"})],
            outcomes: vec![],
            result: Some(result),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .commit(vec![op.clone()], Some(inventory.clone()))
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.inventory = inventory;
        self.schedules.blocked.remove(&target);
        self.schedules.kick = true;
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }

    /// The firmware schedules the principal may see, by device, a page at a time.
    pub(super) fn ota_schedule_page(
        &self,
        policy: &crate::permissions::Policy,
        id: Option<String>,
        limit: usize,
        cursor: Option<String>,
    ) -> ApiResult<Value> {
        let visible = |schedule: &&Schedule| {
            self.inventory
                .resources
                .get(&schedule.resource)
                .is_some_and(|r| policy.resource(r))
        };
        // Each schedule names its device as it is called now, bounded like check results.
        let view = |schedule: &Schedule| {
            let mut value = schedule.view();
            if let Some(resource) = self.inventory.resources.get(&schedule.resource) {
                value["name"] = json!(resource.name.chars().take(64).collect::<String>());
            }
            value
        };
        if let Some(id) = id {
            let id = id
                .parse::<Uuid>()
                .map_err(|_| ApiError::invalid("invalid ID"))?;
            return self
                .inventory
                .ota_schedules
                .get(&id)
                .filter(visible)
                .map(view)
                .ok_or_else(|| ApiError::new(404, "not_found", "no firmware update is scheduled"));
        }
        let after = cursor
            .map(|c| c.parse::<Uuid>())
            .transpose()
            .map_err(|_| ApiError::invalid("invalid cursor"))?;
        let range = match after {
            Some(after) => self
                .inventory
                .ota_schedules
                .range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded)),
            None => self.inventory.ota_schedules.range(..),
        };
        let mut visible = range.filter(|(_, s)| visible(s)).peekable();
        let mut items = vec![];
        let mut last = None;
        while items.len() < limit
            && let Some((id, schedule)) = visible.next()
        {
            items.push(view(schedule));
            last = Some(*id);
        }
        // A cursor only while more schedules follow.
        let next = visible.peek().and(last).map(|id| id.to_string());
        Ok(json!({"items":items,"next_cursor":next}))
    }

    pub(super) fn ota_schedule_deadline(&self) -> Option<tokio::time::Instant> {
        if self.schedules.kick {
            return Some(tokio::time::Instant::now());
        }
        self.schedules.next
    }
    /// Something that may let an open window start happened (a transfer ended, a device left).
    pub(super) fn kick_ota_schedules(&mut self) {
        self.schedules.kick = true;
    }

    /// Start the updates whose windows are open and whose networks are ready and free, record
    /// the windows that closed without one, and set the next deadline.
    pub(super) async fn drive_ota_schedules(&mut self) {
        let wake = tokio::time::Instant::now();
        if !self.schedules.kick && self.schedules.next.is_none_or(|next| next > wake) {
            return;
        }
        self.schedules.kick = false;
        self.schedules.next = None;
        if self.inventory.ota_schedules.is_empty() {
            self.schedules.blocked.clear();
            return;
        }
        let now = Utc::now();
        let mut later: Option<chrono::DateTime<Utc>> = None;
        let (mut open, mut gone, mut missed) = (vec![], vec![], vec![]);
        for (id, schedule) in self.inventory.ota_schedules.iter() {
            if !self.inventory.resources.contains_key(id) {
                // A forgotten device takes its schedule with it.
                gone.push(*id);
                continue;
            }
            // A device that already reported the scheduled version or a newer one (installed
            // meanwhile) needs no scheduled update.
            if self
                .ota_identities
                .borrow()
                .get(id)
                .is_some_and(|i| i.file_version >= schedule.image.file_version)
            {
                gone.push(*id);
                continue;
            }
            match crate::ota_schedule::due(schedule, now) {
                Due::Later(at) => later = Some(later.map_or(at, |l| l.min(at))),
                Due::Open(end) => {
                    later = Some(later.map_or(end, |l| l.min(end)));
                    open.push(*id);
                }
                Due::Missed => missed.push((
                    *id,
                    self.schedules
                        .blocked
                        .get(id)
                        .copied()
                        .unwrap_or("not_started"),
                )),
            }
        }
        for id in open {
            match self.start_scheduled(id).await {
                Ok(()) => gone.push(id),
                Err(Some(code)) => {
                    self.schedules.blocked.insert(id, code);
                }
                Err(None) => missed.push((
                    id,
                    self.schedules
                        .blocked
                        .get(&id)
                        .copied()
                        .unwrap_or("not_started"),
                )),
            }
        }
        if !gone.is_empty() || !missed.is_empty() {
            let mut inventory = self.inventory.clone();
            let mut writes = vec![];
            for id in &gone {
                inventory.ota_schedules.remove(id);
            }
            for (id, code) in &missed {
                if let Some(schedule) = inventory.ota_schedules.remove(id) {
                    writes.push(missed_operation(&schedule, code));
                }
            }
            if let Err(error) = self
                .store
                .commit(writes.clone(), Some(inventory.clone()))
                .await
            {
                // Nothing changed; the same schedules are looked at again shortly.
                tracing::error!(%error, "firmware schedule outcome could not be saved");
                self.schedules.next = Some(wake + crate::ota_schedule::RETRY);
                return;
            }
            self.inventory = inventory;
            for id in gone.iter().chain(missed.iter().map(|(id, _)| id)) {
                self.schedules.blocked.remove(id);
            }
            for op in writes {
                self.operations.insert(op.operation_id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
            }
        }
        let mut next =
            later.map(|at| wake + (at - now).to_std().unwrap_or(std::time::Duration::ZERO));
        // An open window waiting for its network looks again shortly; a finished transfer or a
        // started network also kicks it.
        if !self.schedules.blocked.is_empty() {
            let retry = wake + crate::ota_schedule::RETRY;
            next = Some(next.map_or(retry, |n| n.min(retry)));
        }
        self.schedules.next = next;
    }

    /// Start one open window's update. `Err(Some(code))` waits (network not ready or busy);
    /// `Err(None)` can never start (its outcome is recorded with the last waiting reason, or
    /// the refusal itself).
    async fn start_scheduled(&mut self, id: Uuid) -> Result<(), Option<&'static str>> {
        let Some(schedule) = self.inventory.ota_schedules.get(&id).cloned() else {
            return Err(None);
        };
        let Some((_, end)) = schedule.window() else {
            return Err(None);
        };
        let refuse = |actor: &mut Self, code: &'static str| {
            actor.schedules.blocked.insert(id, code);
            Err(None)
        };
        let target = Target {
            kind: "resource".into(),
            id: id.to_string(),
        };
        let remaining = (end - Utc::now()).num_milliseconds();
        let request = OperationRequest {
            request_id: Uuid::new_v4(),
            admit_before: (Utc::now() + Duration::seconds(30))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            target: target.clone(),
            action: "device.ota.update".into(),
            arguments: json!({"schedule":{"start":schedule.start,"end":schedule.end}}),
            timeout_ms: u64::try_from(remaining).unwrap_or(0),
            expected_revision: None,
            confirm_within_ms: None,
        };
        if request.timeout_ms == 0 {
            return Err(None);
        }
        // The schedule runs under its owner's current authority, including the MQTT opt-in
        // that let the connector schedule it.
        if self
            .policy(&schedule.principal)
            .and_then(|p| p.operation(&self.inventory, &request))
            .is_err()
            || (schedule.principal == "mqtt" && !self.config.mqtt.ota_updates)
        {
            return refuse(self, "permission_denied");
        }
        if !self.config.ota.configured(&schedule.image.index_url) {
            return refuse(self, "source_removed");
        }
        if schedule
            .image
            .validate(&self.config.ota.image_hosts)
            .is_err()
        {
            return refuse(self, "image_not_allowed");
        }
        let resource = self.inventory.resources.get(&id);
        let (Some(ieee), Some(endpoint)) = (
            resource.and_then(|r| r.external_ids.ieee().map(String::from)),
            self.inventory
                .descriptors
                .get(&id)
                .and_then(super::ota_check::ota_client_endpoint),
        ) else {
            return refuse(self, "device_unavailable");
        };
        let network = schedule.network;
        if !self.radios.contains_key(&network)
            || self
                .inventory
                .networks
                .get(&network)
                .is_none_or(|n| n.state != "ready")
        {
            return Err(Some("network_not_ready"));
        }
        if self.ota_jobs.contains_key(&network) {
            return Err(Some("ota_busy"));
        }
        let hash = hex::encode(Sha256::digest(
            serde_json::to_vec(&request).map_err(|_| None)?,
        ));
        let receipt = match self
            .start_index_ota(
                &schedule.principal,
                request,
                hash,
                (network, ieee, endpoint),
                schedule.image.clone(),
            )
            .await
        {
            Ok(receipt) => receipt,
            // The download slot or storage was not available; the window may still allow it.
            Err(error) if error.status == 429 || error.status == 503 => {
                return Err(Some("ota_busy"));
            }
            Err(_) => return refuse(self, "device_unavailable"),
        };
        let started = receipt["operation_id"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok());
        if let Some(op) = started.and_then(|id| self.operations.get_mut(&id)) {
            op.evidence.push(json!({"kind":"scheduled_start","at":now(),
                "window":{"start":schedule.start,"end":schedule.end}}));
            op.result = Some(
                json!({"scheduled":{"start":schedule.start,"end":schedule.end,
                "check_id":schedule.check_id}}),
            );
            let op = op.clone();
            if self.store.operation(op.clone()).await.is_err() {
                tracing::error!(operation = %op.operation_id, "scheduled start evidence could not be saved");
            }
            self.operations.insert(op.operation_id, op.clone());
            self.emit("operation", op.target.clone(), json!(op));
        }
        Ok(())
    }
}

/// The durable record of a window that closed before its update started.
fn missed_operation(schedule: &Schedule, code: &str) -> Operation {
    let at = now();
    Operation {
        progress: Some(Progress {
            stage: "not_applied".into(),
            completed: 0,
            total: 1000,
        }),
        state_expectations: vec![],
        operation_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
        target: Target {
            kind: "resource".into(),
            id: schedule.resource.to_string(),
        },
        action: "device.ota.update".into(),
        status: "failed".into(),
        created_at: at.clone(),
        updated_at: at.clone(),
        deadline: schedule.end.clone(),
        evidence: vec![json!({"kind":"schedule_missed","at":at,
            "window":{"start":schedule.start,"end":schedule.end}})],
        outcomes: vec![],
        result: Some(
            json!({"scheduled":{"start":schedule.start,"end":schedule.end,
            "check_id":schedule.check_id},"previous_file_version":schedule.from_file_version,
            "offered_file_version":schedule.image.file_version}),
        ),
        error: Some(json!({"code":"schedule_missed","reason":code,
            "message":crate::ota_schedule::missed_reason(code)})),
        principal_id: schedule.principal.clone(),
        request_hash: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missed_window_is_a_failed_update_with_its_window_and_plain_reason() {
        let resource = Uuid::new_v4();
        let schedule = Schedule {
            resource,
            network: Uuid::new_v4(),
            start: "2026-10-13T02:00:00.000Z".into(),
            end: "2026-10-13T03:00:00.000Z".into(),
            image: crate::ota_index::Entry {
                file_version: 9,
                size: Some(10),
                url: "https://example.org/a.ota".into(),
                digest: crate::ota_sources::Digest::sha512(&"ab".repeat(64)).unwrap(),
                index_url: crate::ota_index::DEFAULT_SOURCE.into(),
                digest_source: None,
                release_notes_url: None,
            },
            from_file_version: 7,
            check_id: Uuid::new_v4(),
            principal: "admin".into(),
            created_at: "2026-10-13T01:00:00.000Z".into(),
        };
        let op = missed_operation(&schedule, "network_not_ready");
        assert_eq!(
            (op.action.as_str(), op.status.as_str()),
            ("device.ota.update", "failed")
        );
        assert_eq!(op.target.id, resource.to_string());
        assert_eq!(op.principal_id, "admin");
        let error = op.error.unwrap();
        assert_eq!(error["code"], "schedule_missed");
        assert_eq!(error["reason"], "network_not_ready");
        assert_eq!(
            error["message"],
            "The network was not running during the scheduled window."
        );
        let result = op.result.unwrap();
        assert_eq!(result["scheduled"]["end"], "2026-10-13T03:00:00.000Z");
        assert_eq!(
            (
                result["previous_file_version"].clone(),
                result["offered_file_version"].clone()
            ),
            (json!(7), json!(9))
        );
        assert_eq!(op.evidence[0]["kind"], "schedule_missed");
    }
}
