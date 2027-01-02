//! Device support recordings in the application: the recording actions, the operations a
//! recording keeps, and its views (the recording, the draft profile and the support file).
use super::*;

impl Actor {
    /// `device.support.start`, `.step`, `.stop` and `.clear`: runtime recording changes with
    /// a durable operation record.
    pub(super) async fn support_action(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        id: Uuid,
    ) -> ApiResult<Value> {
        if request.target.kind != "resource" {
            return Err(ApiError::invalid("support recordings target a resource"));
        }
        let resource = self
            .inventory
            .resources
            .get(&id)
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        let recorder = crate::support::global();
        let result = match request.action.as_str() {
            "device.support.start" => {
                let ieee = resource
                    .external_ids
                    .ieee()
                    .filter(|_| self.inventory.descriptors.contains_key(&id))
                    .ok_or_else(|| {
                        ApiError::new(409, "interview_required", "device interview required")
                    })?;
                let seconds = request
                    .arguments
                    .get("duration_s")
                    .and_then(Value::as_u64)
                    .unwrap_or(crate::support::DURATION_DEFAULT_S);
                if !crate::support::DURATION_RANGE_S.contains(&seconds) {
                    return Err(ApiError::invalid("duration_s must be 60-1800"));
                }
                recorder
                    .start(
                        id,
                        resource.network_id,
                        ieee,
                        std::time::Duration::from_secs(seconds),
                    )
                    .map_err(|r| r.error())?
            }
            "device.support.step" => {
                let key = request.arguments["key"].as_str().unwrap_or_default();
                if !(1..=64).contains(&key.len())
                    || !key
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                {
                    return Err(ApiError::invalid(
                        "key must be 1-64 lowercase letters, digits or underscores",
                    ));
                }
                let note = request.arguments.get("note").and_then(Value::as_str);
                if note.is_some_and(|n| n.len() > 256 || n.chars().any(char::is_control)) {
                    return Err(ApiError::invalid(
                        "note must be at most 256 bytes of visible text",
                    ));
                }
                let index = recorder.step(id, key, note).map_err(|r| r.error())?;
                json!({"step":index})
            }
            "device.support.stop" => recorder.stop(id).map_err(|r| r.error())?,
            "device.support.clear" => {
                recorder.clear(id).map_err(|r| r.error())?;
                json!({"cleared":true})
            }
            _ => return Err(ApiError::invalid("unknown support recording action")),
        };
        let created = now();
        let operation = Operation {
            progress: None,
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "succeeded".into(),
            created_at: created.clone(),
            updated_at: created.clone(),
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![
                json!({"kind":"durable_local_commit","at":created,"source":"support_recording"}),
            ],
            outcomes: vec![],
            result: Some(result),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .commit(vec![operation.clone()], None)
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.operations
            .insert(operation.operation_id, operation.clone());
        self.emit("operation", request.target, json!(operation));
        Ok(accepted(&operation))
    }
    /// Keep a finished operation on the recorded device or one of its components.
    pub(super) fn record_operation(&self, target: &Target, data: &Value) {
        let Some(status) = data["status"]
            .as_str()
            .filter(|s| !matches!(*s, "queued" | "running"))
        else {
            return;
        };
        let Some(recorded) = crate::support::global().active_resource() else {
            return;
        };
        let Ok(id) = target.id.parse::<Uuid>() else {
            return;
        };
        let on_device = match target.kind.as_str() {
            "resource" => id == recorded,
            "component" => self
                .inventory
                .resources
                .get(&recorded)
                .is_some_and(|r| r.components.iter().any(|c| c.id == id)),
            _ => false,
        };
        let action = data["action"].as_str().unwrap_or_default();
        // The recording's own changes are its steps and state, not device traffic.
        let own = matches!(
            action,
            "device.support.start"
                | "device.support.step"
                | "device.support.stop"
                | "device.support.clear"
        );
        if on_device && !own {
            crate::support::global().operation(
                recorded,
                action,
                status,
                data["error"]["code"].as_str(),
            );
        }
    }
    /// The arguments of `device.support.discover`: every server cluster of every endpoint,
    /// manufacturer-specific ones with the node descriptor's manufacturer code.
    pub(super) fn discovery_arguments(&self, id: Uuid) -> ApiResult<(Value, u8)> {
        if !crate::support::global().recording(id) {
            return Err(crate::support::Refusal::Inactive.error());
        }
        let descriptor =
            self.inventory.descriptors.get(&id).ok_or_else(|| {
                ApiError::new(409, "interview_required", "device interview required")
            })?;
        let manufacturer = descriptor.node.map(|n| n.manufacturer_code);
        let targets = descriptor
            .endpoints()
            .iter()
            .flat_map(|e| e.input_clusters.iter().map(move |c| (e.id, *c)))
            .take(crate::support::DISCOVERY_CLUSTERS)
            .map(|(endpoint, cluster)| {
                json!({"endpoint":endpoint,"cluster":cluster,
                    "manufacturer":if cluster >= 0xfc00 {manufacturer} else {None}})
            })
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return Err(ApiError::new(
                422,
                "unsupported_action",
                "the device lists no server clusters to ask",
            ));
        }
        Ok((
            json!({"op":"zcl.discover","targets":targets}),
            descriptor.endpoint,
        ))
    }
    /// `GET /api/v1/resources/{id}/support`, `/support/draft` and `/support/bundle`.
    pub(super) fn support_query(
        &self,
        policy: &crate::permissions::Policy,
        view: &str,
        id: Option<String>,
        after: Option<String>,
    ) -> ApiResult<Value> {
        policy.require("diagnostics")?;
        let id = id
            .ok_or_else(|| ApiError::invalid("resource ID required"))?
            .parse::<Uuid>()
            .map_err(|_| ApiError::invalid("invalid ID"))?;
        let resource = self
            .inventory
            .resources
            .get(&id)
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        if !policy.resource(resource) {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "resource outside grants",
            ));
        }
        let recorder = crate::support::global();
        match view {
            "support" => {
                let after = after
                    .map(|a| a.parse::<u64>())
                    .transpose()
                    .map_err(|_| ApiError::invalid("after must be a record sequence"))?;
                Ok(recorder.page(id, after).unwrap_or_else(|| {
                    json!({"resource_id":id,"state":"none","records":[],"steps":[],"discovery":[],"next":null,"more":false,
                        "limits":{"records":crate::support::RECORDS,"bytes":crate::support::BYTES}})
                }))
            }
            "support-draft" | "support-bundle" => {
                let descriptor = self.inventory.descriptors.get(&id).ok_or_else(|| {
                    ApiError::new(409, "interview_required", "device interview required")
                })?;
                let recording = recorder.snapshot(id);
                let draft = crate::support_draft::draft(
                    descriptor,
                    resource,
                    self.local_profiles.profile(&resource.profile_id),
                    recording.as_ref(),
                )
                .map_err(|e| ApiError::new(409, "identity_required", e.to_string()))?;
                if view == "support-draft" {
                    return Ok(draft);
                }
                let network = self.inventory.networks.get(&resource.network_id);
                Ok(crate::support_draft::bundle(
                    descriptor,
                    resource,
                    self.inventory.profile_assignments.get(&id),
                    self.plans.get(&id).map(|p| p.profile.version.as_str()),
                    network.map_or("unknown", |n| n.backend.as_str()),
                    network.and_then(|n| n.firmware.as_deref()),
                    recording.as_ref(),
                    draft,
                ))
            }
            _ => Err(ApiError::new(404, "not_found", "collection not found")),
        }
    }
}
