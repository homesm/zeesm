use super::*;
use crate::{
    channel_scan::{Control, Prepared},
    configuration_apply::{Input, Work},
};
impl Actor {
    fn channel_scan_operation(&self, id: Uuid, expected: i64) -> ApiResult<Operation> {
        let op = self.configuration_operation(id)?;
        let policy = self.policy(&op.principal_id)?;
        for scope in ["read", "network.manage"] {
            policy.require(scope)?;
        }
        let network = op.target.id.parse::<Uuid>().ok();
        if op.action != crate::channel_scan::ACTION
            || !op.active()
            || !policy.target(&self.inventory, &op.target)
            || network.is_none()
            || network != self.backup_network
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "Scan authority changed.",
            ));
        }
        let network = network.unwrap();
        if expected != self.configuration_revision
            || self.radios.contains_key(&network)
            || self.network_transitions.contains_key(&network)
            || self
                .inventory
                .networks
                .get(&network)
                .is_none_or(|n| n.state != "stopped")
        {
            return Err(ApiError::new(
                409,
                "scan_snapshot_changed",
                "The network or its coordinator changed during the scan.",
            ));
        }
        if DateTime::parse_from_rfc3339(&op.deadline).map_or(true, |d| d <= Utc::now()) {
            return Err(ApiError::new(
                410,
                "operation_expired",
                "Scan deadline elapsed.",
            ));
        }
        Ok(op)
    }
    /// A stopped network scans on an exclusive management connection; a running one scans
    /// through its own radio session instead.
    pub(super) async fn submit_channel_scan(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        let duration =
            crate::channel_scan::duration(&request.arguments).map_err(ApiError::invalid)?;
        let policy = self.policy(principal)?;
        for scope in ["read", "network.manage"] {
            policy.require(scope)?;
        }
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "Network not found."))?;
        if request
            .expected_revision
            .as_ref()
            .is_some_and(|r| r != &n.revision)
        {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "Network revision changed.",
            ));
        }
        let support = crate::channel_scan::support(&n.backend);
        if !support.stopped {
            return Err(if support.running {
                ApiError::new(
                    409,
                    "network_start_required",
                    "This coordinator can scan only while its network runs. Start the network first.",
                )
            } else {
                ApiError::new(
                    422,
                    "scan_unavailable",
                    "This coordinator's driver cannot measure channel energy.",
                )
            });
        }
        if n.coordinator_id.is_none() {
            return Err(ApiError::new(
                409,
                "coordinator_unassigned",
                "Assign a coordinator before scanning.",
            ));
        }
        if n.state != "stopped"
            || n.lifecycle_operation.is_some()
            || self.radios.contains_key(&network)
            || self.network_transitions.contains_key(&network)
        {
            return Err(ApiError::new(
                409,
                "network_busy",
                "Wait for the network to finish starting or stopping.",
            ));
        }
        let config = self
            .config
            .networks
            .iter()
            .find(|c| c.id == network)
            .and_then(|c| self.config.resolved_network(c));
        if config.is_none() {
            return Err(ApiError::new(
                409,
                "coordinator_unassigned",
                "Assign a coordinator before scanning.",
            ));
        }
        if self.configuration_work.is_some() || self.configuration_pending.is_some() {
            return Err(ApiError::new(
                409,
                "management_busy",
                "Another configuration, backup or scan is active. Try again shortly.",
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
            input: Input::ChannelScan(duration),
        });
        self.configuration_work = Some(op.operation_id);
        self.backup_network = Some(network);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }
    pub(super) async fn channel_scan_control(&mut self, control: Control) -> ApiResult<Value> {
        match control {
            Control::Prepare {
                id,
                expected,
                reply,
            } => {
                let mut op = self.channel_scan_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                let config = self
                    .config
                    .networks
                    .iter()
                    .find(|n| n.id == network)
                    .and_then(|n| self.config.resolved_network(n))
                    .ok_or_else(ApiError::unavailable)?;
                let remaining = DateTime::parse_from_rfc3339(&op.deadline)
                    .map_err(|_| ApiError::unavailable())?
                    .signed_duration_since(Utc::now())
                    .num_milliseconds();
                if remaining <= 0 {
                    return Err(ApiError::new(
                        410,
                        "operation_expired",
                        "Scan deadline elapsed.",
                    ));
                }
                op.status = "running".into();
                op.updated_at = now();
                op.progress = Some(Progress {
                    stage: "scanning_channels".into(),
                    completed: 1,
                    total: 2,
                });
                self.store
                    .operation(op.clone())
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                let _ = reply.send(Prepared {
                    config,
                    deadline: tokio::time::Instant::now()
                        + std::time::Duration::from_millis(remaining as u64),
                });
                Ok(Value::Null)
            }
            Control::Finish {
                id,
                expected,
                result,
            } => {
                let mut op = self.channel_scan_operation(id, expected)?;
                op.status = "succeeded".into();
                op.updated_at = now();
                op.progress = Some(Progress {
                    stage: "scanned".into(),
                    completed: 2,
                    total: 2,
                });
                op.result = Some(*result);
                op.evidence.push(
                    json!({"kind":"protocol_response","source":"coordinator_energy_scan","at":op.updated_at}),
                );
                self.store
                    .operation(op.clone())
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                self.operations.insert(id, op.clone());
                self.configuration_work = None;
                self.backup_network = None;
                self.emit("operation", op.target.clone(), json!(op));
                Ok(Value::Null)
            }
        }
    }
}
