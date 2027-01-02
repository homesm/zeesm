//! `network.attach` admission and its management-executor steps: the coordinator is read
//! outside the actor; the identity it holds is recorded here in one transaction with the
//! operation's outcome.
use super::*;
use crate::{
    configuration_apply::{Input, Work},
    network_attach::{ACTION, Control, Snapshot},
};
impl Actor {
    fn attach_operation(&self, id: Uuid, expected: i64) -> ApiResult<Operation> {
        let op = self.configuration_operation(id)?;
        let policy = self.policy(&op.principal_id)?;
        for scope in ["read", "network.manage"] {
            policy.require(scope)?;
        }
        let network = op
            .target
            .id
            .parse::<Uuid>()
            .map_err(|_| ApiError::unavailable())?;
        if op.action != ACTION
            || !op.active()
            || !policy.target(&self.inventory, &op.target)
            || self.backup_network != Some(network)
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "Attach authority or network ownership changed.",
            ));
        }
        if expected != self.configuration_revision
            || self.radios.contains_key(&network)
            || self.network_transitions.contains_key(&network)
            || self.creations.contains_key(&network)
            || self.restores.contains_key(&network)
            || self
                .inventory
                .networks
                .get(&network)
                .is_none_or(|n| n.state != "stopped" || n.coordinator_identity.is_some())
        {
            return Err(ApiError::new(
                409,
                "attach_snapshot_changed",
                "The network or configuration changed while the coordinator was read.",
            ));
        }
        if DateTime::parse_from_rfc3339(&op.deadline).map_or(true, |d| d <= Utc::now()) {
            return Err(ApiError::new(
                410,
                "operation_expired",
                "The attach deadline elapsed.",
            ));
        }
        Ok(op)
    }
    pub(super) async fn submit_attach(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        let policy = self.policy(principal)?;
        for scope in ["read", "network.manage"] {
            policy.require(scope)?;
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
        // Refusals follow discovery's order of unavailable reasons.
        if !crate::formation::attach_supported(&n.backend) {
            return Err(ApiError::new(
                422,
                "attach_unavailable",
                "This radio driver cannot read a network to take over; the host stack keeps its networks on this gateway.",
            ));
        }
        if self.network_radio(network).is_none() {
            return Err(ApiError::new(
                409,
                "coordinator_unassigned",
                "Assign a coordinator before taking over its network.",
            ));
        }
        if n.state != "stopped"
            || self.radios.contains_key(&network)
            || self.network_transitions.contains_key(&network)
        {
            return Err(ApiError::new(
                409,
                "network_stop_required",
                "Stop this network before taking over its coordinator's network.",
            ));
        }
        if self.creations.contains_key(&network) {
            return Err(ApiError::new(
                409,
                "creation_unresolved",
                "Reconcile network creation before changing this network.",
            ));
        }
        if self.restores.contains_key(&network) {
            return Err(ApiError::new(
                409,
                "restore_unresolved",
                "Verify the unresolved coordinator restore before changing this network.",
            ));
        }
        if n.coordinator_identity.is_some() {
            return Err(ApiError::new(
                409,
                "network_already_owned",
                "This network already holds a Zigbee network; attach takes over a coordinator's network for a network that has none.",
            ));
        }
        if self.configuration_work.is_some() || self.configuration_pending.is_some() {
            return Err(ApiError::new(
                409,
                "management_busy",
                "Another configuration, catalog, backup or recovery operation is active.",
            ));
        }
        let check_only = request.arguments["check_only"] == true;
        let sender = self
            .configuration_requests
            .as_ref()
            .ok_or_else(ApiError::unavailable)?;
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
            input: Input::Attach { check_only },
        });
        self.configuration_work = Some(op.operation_id);
        self.backup_network = Some(network);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }
    pub(super) async fn attach_control(&mut self, command: Control) -> ApiResult<Value> {
        match command {
            Control::Snapshot {
                id,
                expected,
                reply,
            } => {
                let mut op = self.attach_operation(id, expected)?;
                let network = self.backup_network.ok_or_else(ApiError::unavailable)?;
                let config = self
                    .network_radio(network)
                    .ok_or_else(ApiError::unavailable)?;
                op.status = "running".into();
                op.updated_at = now();
                op.progress = Some(Progress {
                    stage: "reading_coordinator".into(),
                    completed: 1,
                    total: 2,
                });
                self.store
                    .operation(op.clone())
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                let ms = DateTime::parse_from_rfc3339(&op.deadline)
                    .map_err(|_| ApiError::unavailable())?
                    .signed_duration_since(Utc::now())
                    .num_milliseconds();
                if ms <= 0 {
                    return Err(ApiError::new(
                        410,
                        "operation_expired",
                        "The attach deadline elapsed.",
                    ));
                }
                let _ = reply.send(Snapshot {
                    network: self.inventory.networks[&network].clone(),
                    config,
                    deadline: tokio::time::Instant::now()
                        + std::time::Duration::from_millis(ms as u64),
                });
                Ok(Value::Null)
            }
            Control::Finish {
                id,
                expected,
                check_only,
                found,
            } => {
                let mut op = self.attach_operation(id, expected)?;
                let network = self.backup_network.ok_or_else(ApiError::unavailable)?;
                let backend = self
                    .network_radio(network)
                    .ok_or_else(ApiError::unavailable)?
                    .backend;
                let at = now();
                op.status = "succeeded".into();
                op.updated_at = at.clone();
                op.error = None;
                op.result = Some(crate::network_attach::result(network, &found, !check_only));
                op.progress = Some(Progress {
                    stage: if check_only { "checked" } else { "attached" }.into(),
                    completed: 2,
                    total: 2,
                });
                op.evidence
                    .push(json!({"kind":"coordinator_identity_readback","at":at,"source":backend}));
                if check_only {
                    self.store
                        .operation(op.clone())
                        .await
                        .map_err(|_| ApiError::unavailable())?;
                } else {
                    let crate::network_attach::Found { held, firmware, .. } = *found;
                    let held = held.ok_or_else(ApiError::unavailable)?;
                    op.evidence.push(
                        json!({"kind":"durable_local_commit","at":at,"source":"network_attach"}),
                    );
                    let mut inventory = self.inventory.clone();
                    let n = inventory
                        .networks
                        .get_mut(&network)
                        .ok_or_else(ApiError::unavailable)?;
                    n.coordinator_identity = Some(held.identity);
                    n.identity_coordinator_id = Some(n.coordinator_id.unwrap_or(n.id));
                    n.channel = held.channel;
                    n.set_firmware(Some(firmware));
                    n.blank_radio = None;
                    n.diagnostic = None;
                    n.error = None;
                    n.revision = (n
                        .revision
                        .parse::<u64>()
                        .map_err(|_| ApiError::unavailable())?
                        .checked_add(1)
                        .ok_or_else(ApiError::unavailable)?)
                    .to_string();
                    self.inventory = self
                        .store
                        .commit_inventory(vec![op.clone()], inventory)
                        .await
                        .map_err(|_| ApiError::unavailable())?;
                    self.emit_network(network);
                }
                self.configuration_work = None;
                self.backup_network = None;
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                Ok(Value::Null)
            }
        }
    }
}
