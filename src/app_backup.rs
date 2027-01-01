use super::*;
use crate::{
    backup_export::{Export, Snapshot},
    configuration_apply::{Input, Work},
};
impl Actor {
    pub(super) fn backup_operation(&self, id: Uuid, expected: i64) -> ApiResult<Operation> {
        let operation = self.configuration_operation(id)?;
        let policy = self.policy(&operation.principal_id)?;
        policy.require("backup.manage")?;
        policy.require("read")?;
        if operation.action != "network.backup.export"
            || !operation.active()
            || !policy.target(&self.inventory, &operation.target)
            || operation.target.id.parse::<Uuid>().ok() != self.backup_network
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "Backup authority or network ownership changed.",
            ));
        }
        if expected != self.configuration_revision
            || self.backup_network.is_none_or(|id| {
                self.radios.contains_key(&id)
                    || self
                        .inventory
                        .networks
                        .get(&id)
                        .is_none_or(|n| n.state != "stopped")
            })
        {
            return Err(ApiError::new(
                409,
                "backup_snapshot_changed",
                "Network or configuration changed during backup.",
            ));
        }
        if DateTime::parse_from_rfc3339(&operation.deadline)
            .map_or(true, |deadline| deadline <= Utc::now())
        {
            return Err(ApiError::new(
                410,
                "operation_expired",
                "Backup deadline elapsed.",
            ));
        }
        Ok(operation)
    }
    pub(super) async fn submit_backup(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        self.policy(principal)?.require("read")?;
        if principal == "mqtt" && !self.config.backup.mqtt_exports {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "MQTT backup export is disabled.",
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
        if n.state != "stopped"
            || self.radios.contains_key(&network)
            || self.network_transitions.contains_key(&network)
        {
            return Err(ApiError::new(
                409,
                "network_stop_required",
                "Stop this network before exporting its security state.",
            ));
        }
        if n.coordinator_identity.is_none() {
            return Err(ApiError::new(
                409,
                "identity_required",
                "A verified coordinator identity is required.",
            ));
        }
        let configured = self.network_radio(network).ok_or_else(|| {
            ApiError::new(
                409,
                "coordinator_unassigned",
                "Assign the owning coordinator before backup.",
            )
        })?;
        if !crate::backup_radio::export_supported(&configured.backend) {
            return Err(ApiError::new(
                422,
                "security_export_unavailable",
                "This backend does not yet support complete security-state export.",
            ));
        }
        let mut input: Export = serde_json::from_value(request.arguments)
            .map_err(|_| ApiError::invalid("Invalid backup arguments."))?;
        if principal == "mqtt" && !input.recipients.is_empty() {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "MQTT exports use only administrator-configured recipients.",
            ));
        }
        if input.recipients.is_empty() {
            input.recipients = self.config.backup.recipients.clone();
        }
        input.recipients = crate::backup_export::recipients(&input.recipients)?;
        if self.configuration_work.is_some() || self.configuration_pending.is_some() {
            return Err(ApiError::new(
                409,
                "management_busy",
                "Another configuration, catalog or backup operation is active.",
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
        let operation = Operation {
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
                total: 3,
            }),
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .operation(operation.clone())
            .await
            .map_err(|_| ApiError::unavailable())?;
        permit.send(Work {
            id: operation.operation_id,
            expected: self.configuration_revision,
            input: Input::Backup(input),
        });
        self.configuration_work = Some(operation.operation_id);
        self.backup_network = Some(network);
        self.operations
            .insert(operation.operation_id, operation.clone());
        self.emit("operation", operation.target.clone(), json!(operation));
        Ok(accepted(&operation))
    }
    pub(super) async fn backup_snapshot(&mut self, id: Uuid, expected: i64) -> ApiResult<Snapshot> {
        let mut op = self.backup_operation(id, expected)?;
        let network_id = self.backup_network.unwrap();
        let application = crate::backup_application::Snapshot::capture(&self.inventory, network_id)
            .map_err(|_| {
                ApiError::new(
                    409,
                    "backup_snapshot_unavailable",
                    "Reconcile pending management or invalid records before backup.",
                )
            })?;
        let network = self
            .network_radio(network_id)
            .ok_or_else(ApiError::unavailable)?;
        let catalog = json!({"format":"zeesm-catalog-reference","schema_version":1,"fingerprint":hex::encode(self.catalog.fingerprint()),
            "revision":self.inventory.catalog_revision(),"selection":self.selected_catalog,"trust":self.catalog_trust});
        let connectors = json!({"format":"zeesm-connector-settings","schema_version":1,"network_id":network_id,
            "mqtt":{"base_topic":self.config.mqtt.base_topics.get(&network_id).cloned().unwrap_or_else(||format!("zeesm/{network_id}")),"discovery":self.config.mqtt.discovery},
            "host_credentials_included":false});
        op.status = "running".into();
        op.updated_at = now();
        op.progress = Some(Progress {
            stage: "capturing_and_encrypting".into(),
            completed: 1,
            total: 3,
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
                "Backup deadline elapsed.",
            ));
        }
        let coordinator_id = self
            .inventory
            .networks
            .get(&network_id)
            .and_then(|n| n.identity_coordinator_id.or(n.coordinator_id))
            .unwrap_or(network_id);
        let radio = self
            .inventory
            .networks
            .get(&network_id)
            .map_or(network_id, crate::coordinator_recovery::assigned_radio);
        Ok(Snapshot {
            application,
            network,
            coordinator_id,
            radio,
            catalog,
            connectors,
            principal: op.principal_id,
            deadline: tokio::time::Instant::now()
                + std::time::Duration::from_millis(remaining as u64),
        })
    }
    pub(super) async fn backup_finish(
        &mut self,
        id: Uuid,
        expected: i64,
        metadata: crate::artifacts::Metadata,
        fingerprint: String,
        (recovery_checkpoint_retained, security_state_complete, format): (bool, bool, &str),
    ) -> ApiResult<Value> {
        let mut op = self.backup_operation(id, expected)?;
        if fingerprint != hex::encode(self.catalog.fingerprint()) || metadata.artifact_id != id {
            return Err(ApiError::new(
                409,
                "backup_snapshot_changed",
                "Backup catalog or artifact changed.",
            ));
        }
        op.status = "succeeded".into();
        op.updated_at = now();
        op.progress = Some(Progress {
            stage: "exported".into(),
            completed: 3,
            total: 3,
        });
        op.result = Some(
            json!({"artifact":metadata.public(),"network_id":self.backup_network,"security_state_complete":security_state_complete,"recovery_checkpoint_retained":recovery_checkpoint_retained,"format":format}),
        );
        op.evidence.push(
            json!({"kind":"durable_local_commit","source":"encrypted_backup","at":op.updated_at}),
        );
        self.store
            .artifact(crate::artifacts::Request::PublishBackup {
                metadata,
                operation: Box::new(op.clone()),
            })
            .await?;
        self.operations.insert(id, op.clone());
        let network = self.backup_network.take();
        self.configuration_work = None;
        self.emit("operation", op.target.clone(), json!(op));
        if recovery_checkpoint_retained && let Some(network) = network {
            self.replace_follow_up(network).await?;
        }
        Ok(Value::Null)
    }
}
