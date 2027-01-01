use super::*;
use crate::{
    backup_snapshot::{Control, Snapshot, Source},
    configuration_apply::{Input, Work},
};
impl Actor {
    pub(super) fn snapshot_operation(&self, id: Uuid, expected: i64) -> ApiResult<Operation> {
        let op = self.configuration_operation(id)?;
        let policy = self.policy(&op.principal_id)?;
        policy.require("backup.manage")?;
        policy.require("read")?;
        if op.action != "network.backup"
            || !op.active()
            || !policy.target(&self.inventory, &op.target)
            || op.target.id.parse::<Uuid>().ok() != self.backup_network
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "Snapshot authority changed.",
            ));
        }
        if expected != self.configuration_revision
            || self.backup_network.is_none_or(|n| {
                self.network_transitions.contains_key(&n)
                    || self
                        .inventory
                        .networks
                        .get(&n)
                        .is_none_or(|v| !matches!(v.state.as_str(), "ready" | "stopped"))
            })
        {
            return Err(ApiError::new(
                409,
                "backup_snapshot_changed",
                "Network or configuration changed during capture.",
            ));
        }
        if DateTime::parse_from_rfc3339(&op.deadline).map_or(true, |d| d <= Utc::now()) {
            return Err(ApiError::new(
                410,
                "operation_expired",
                "Snapshot deadline elapsed.",
            ));
        }
        Ok(op)
    }
    pub(super) fn snapshot_source(&self, network: Uuid) -> ApiResult<Source> {
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(ApiError::unavailable)?;
        if n.state == "stopped" && !self.radios.contains_key(&network) {
            return Ok(Source::Stopped);
        }
        if n.state == "ready" && n.backend == "emulator" && self.radios.contains_key(&network) {
            return self
                .topology_sessions
                .get(&network)
                .copied()
                .map(Source::LiveEmulator)
                .ok_or_else(ApiError::unavailable);
        }
        #[cfg(feature = "radio-ezsp")]
        if n.state == "ready"
            && let Some(lease) = self
                .radios
                .get(&network)
                .and_then(|r| r.capture.as_ref())
                .and_then(|s| s.lease())
        {
            return Ok(Source::Ember(lease));
        }
        #[cfg(feature = "radio-zhs")]
        if n.state == "ready"
            && let Some(lease) = self
                .radios
                .get(&network)
                .and_then(|r| r.host.as_ref())
                .and_then(|s| s.lease())
        {
            return Ok(Source::HostStack(lease));
        }
        Err(ApiError::new(
            409,
            "snapshot_session_unavailable",
            "A ready or stopped coordinator is required for snapshot capture.",
        ))
    }
    pub(super) async fn submit_snapshot(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        self.policy(principal)?.require("read")?;
        if principal == "mqtt" && !self.config.backup.mqtt_snapshots {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "MQTT coordinator snapshots are disabled.",
            ));
        }
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "Network not found."))?;
        if request.expected_revision.as_ref() != Some(&n.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "Network revision changed.",
            ));
        }
        if n.coordinator_identity.is_none() {
            return Err(ApiError::new(
                409,
                "identity_required",
                "Verify coordinator identity before backup.",
            ));
        }
        if !crate::backup_radio::checkpoint_supported(&n.backend) {
            return Err(ApiError::new(
                422,
                "security_export_unavailable",
                "Coordinator snapshot capture is unavailable for this driver.",
            ));
        }
        self.snapshot_source(network)?;
        // A live capture would read the channel Touchlink or a channel scan moved the radio to.
        if self.radio_held(network) {
            return Err(ApiError::new(
                409,
                "network_maintenance",
                "The selected network's coordinator is away from its channel for Touchlink or a channel scan. Try again shortly.",
            ));
        }
        if self.configuration_work.is_some()
            || self.configuration_pending.is_some()
            || self.network_transitions.contains_key(&network)
        {
            return Err(ApiError::new(
                409,
                "management_busy",
                "Another management operation is active.",
            ));
        }
        let sender = self.configuration_requests.as_ref().ok_or_else(|| {
            ApiError::new(
                503,
                "management_unavailable",
                "Management executor unavailable.",
            )
        })?;
        let permit = sender
            .try_reserve()
            .map_err(|_| ApiError::new(429, "resource_limit", "Management executor is busy."))?;
        let created = now();
        let op = Operation {
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target,
            action: request.action,
            status: "queued".into(),
            created_at: created.clone(),
            updated_at: created,
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            state_expectations: vec![],
            evidence: vec![],
            outcomes: vec![],
            result: None,
            error: None,
            progress: Some(Progress {
                stage: "queued".into(),
                completed: 0,
                total: 2,
            }),
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .operation(op.clone())
            .await
            .map_err(|_| ApiError::unavailable())?;
        permit.send(Work {
            id: op.operation_id,
            expected: self.configuration_revision,
            input: Input::Snapshot,
        });
        self.configuration_work = Some(op.operation_id);
        self.backup_network = Some(network);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }
    pub(super) async fn snapshot_control(&mut self, control: Control) -> ApiResult<Value> {
        match control {
            Control::Prepare {
                id,
                expected,
                reply,
            } => {
                let mut op = self.snapshot_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                let source = self.snapshot_source(network)?;
                let config = self
                    .network_radio(network)
                    .ok_or_else(ApiError::unavailable)?;
                op.status = "running".into();
                op.updated_at = now();
                op.progress = Some(Progress {
                    stage: "capturing_coordinator".into(),
                    completed: 1,
                    total: 2,
                });
                self.store
                    .operation(op.clone())
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                let remaining = DateTime::parse_from_rfc3339(&op.deadline)
                    .map_err(|_| ApiError::unavailable())?
                    .signed_duration_since(Utc::now())
                    .num_milliseconds();
                if remaining <= 0 {
                    return Err(ApiError::new(
                        410,
                        "operation_expired",
                        "Snapshot deadline elapsed.",
                    ));
                }
                let _ = reply.send(Snapshot {
                    network: self.inventory.networks[&network].clone(),
                    config,
                    source,
                    generation: self.backup_generation(network),
                    cancel: self.backup_cancellation(id),
                    deadline: tokio::time::Instant::now()
                        + std::time::Duration::from_millis(remaining as u64),
                });
                Ok(Value::Null)
            }
            Control::Finish {
                id,
                expected,
                source,
                generation,
                value,
            } => {
                let mut op = self.snapshot_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                let current = self.snapshot_source(network)?;
                let same = match (&source, &current) {
                    (Source::Stopped, Source::Stopped) => true,
                    (Source::LiveEmulator(a), Source::LiveEmulator(b)) => a == b,
                    #[cfg(feature = "radio-ezsp")]
                    (Source::Ember(lease), Source::Ember(_)) => self
                        .radios
                        .get(&network)
                        .and_then(|r| r.capture.as_ref())
                        .is_some_and(|s| s.matches(lease)),
                    #[cfg(feature = "radio-zhs")]
                    (Source::HostStack(lease), Source::HostStack(_)) => self
                        .radios
                        .get(&network)
                        .and_then(|r| r.host.as_ref())
                        .is_some_and(|s| s.matches(lease)),
                    _ => false,
                };
                if !same || !value.matches_network(&self.inventory.networks[&network]) {
                    return Err(ApiError::new(
                        409,
                        "backup_snapshot_changed",
                        "Coordinator session or identity changed during capture.",
                    ));
                }
                op.status = "succeeded".into();
                op.updated_at = now();
                op.progress = Some(Progress {
                    stage: "saved".into(),
                    completed: 2,
                    total: 2,
                });
                let mut result = json!({"network_id":network,"captured_at":value.metadata.captured_at,"retained":true,"restorable":value.metadata.restorable,"source_state":if matches!(source,Source::Stopped){"stopped"}else{"ready"}});
                // Zigbee 4.0 devices a restore of this snapshot could not bring back completely.
                let incomplete = crate::coordinator_recovery::incomplete_devices(&value);
                if !incomplete.is_empty() {
                    result["incomplete_devices"] = json!(incomplete);
                }
                let key_table = value.key_table();
                let security = value.security_state();
                if let Some(table) = &key_table {
                    result["key_table"] = json!({"used":table.used,"size":table.size});
                }
                op.result = Some(result);
                op.evidence.push(json!({"kind":"durable_local_commit","source":"coordinator_snapshot","at":op.updated_at}));
                self.store
                    .recovery(crate::recovery::Change::Snapshot {
                        expected,
                        value,
                        operation: Box::new(op.clone()),
                    })
                    .await?;
                self.backup_saved(network, generation);
                self.key_table_saved(network, key_table);
                self.security_saved(network, security);
                self.operations.insert(id, op.clone());
                self.configuration_work = None;
                self.backup_network = None;
                self.emit("operation", op.target.clone(), json!(op));
                if matches!(source, Source::Stopped) {
                    self.replace_follow_up(network).await?;
                }
                Ok(Value::Null)
            }
        }
    }
}
