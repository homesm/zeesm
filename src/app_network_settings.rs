//! One network's settings: the read-only view with each option's availability and how it
//! applies, and `network.settings.set`, a network-scoped change of the options that name no
//! host path, file or endpoint. The change goes through the configuration executor like any
//! network edit, so validation, activation and recovery are the shared ones.
use super::*;
use crate::configuration_apply::{Input, Work};

impl Actor {
    /// `GET /api/v1/networks/{id}/settings`: `read` and the network's grant; connection
    /// settings only with gateway configuration authority.
    pub(super) fn network_settings_view(
        &self,
        policy: &crate::permissions::Policy,
        id: Option<String>,
    ) -> ApiResult<Value> {
        let network = id
            .as_deref()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or_else(|| ApiError::invalid("network ID required"))?;
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        if !policy.network(network) {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "network outside grants",
            ));
        }
        let entry = self
            .config
            .networks
            .iter()
            .find(|c| c.id == network)
            .ok_or_else(|| ApiError::new(404, "not_found", "network is not configured"))?;
        Ok(crate::network_settings::view(
            entry,
            n,
            &self.configuration_revision.to_string(),
            crate::configuration::authorize(policy).is_ok(),
        ))
    }

    /// `network.settings.set`: the network's own configuration entry with the named settings
    /// changed, activated by the configuration executor.
    pub(super) async fn submit_network_settings(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        let (revision, backend) = self
            .inventory
            .networks
            .get(&network)
            .map(|n| (n.revision.clone(), n.backend.clone()))
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        if request.expected_revision.as_ref() != Some(&revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "network revision changed",
            ));
        }
        let entry = self
            .config
            .networks
            .iter()
            .find(|n| n.id == network)
            .ok_or_else(|| {
                ApiError::new(
                    409,
                    "configuration_changed",
                    "This network is no longer configured.",
                )
            })?;
        let next = crate::network_settings::patch(entry, &backend, &request.arguments)?;
        let stopped = self
            .inventory
            .networks
            .get(&network)
            .is_some_and(|n| n.state == "stopped")
            && !self.radios.contains_key(&network);
        if next.transmit_power_dbm != entry.transmit_power_dbm && !stopped {
            return Err(ApiError::new(
                409,
                "network_stop_required",
                "Stop the network before changing its transmit power.",
            ));
        }
        if !self.network_transitions.is_empty() || !self.automatic_starts.is_empty() {
            return Err(ApiError::new(
                409,
                "network_transition_conflict",
                "A network is starting or stopping; change settings or catalogs when it has finished.",
            ));
        }
        if self.configuration_work.is_some() || self.configuration_pending.is_some() {
            return Err(ApiError::new(
                409,
                "configuration_in_progress",
                "A configuration operation is already pending.",
            ));
        }
        let sender = self.configuration_requests.as_ref().ok_or_else(|| {
            ApiError::new(
                503,
                "configuration_executor_unavailable",
                "Configuration executor unavailable.",
            )
        })?;
        let permit = sender
            .try_reserve()
            .map_err(|_| ApiError::new(429, "resource_limit", "Configuration executor is busy."))?;
        let created = now();
        let operation = Operation {
            progress: Some(Progress {
                stage: "queued".into(),
                completed: 0,
                total: 3,
            }),
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target,
            action: request.action,
            status: "queued".into(),
            created_at: created.clone(),
            updated_at: created,
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![],
            outcomes: vec![],
            result: None,
            error: None,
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
            input: Input::Network(Box::new(next)),
        });
        self.configuration_work = Some(operation.operation_id);
        self.operations
            .insert(operation.operation_id, operation.clone());
        self.emit("operation", operation.target.clone(), json!(operation));
        Ok(accepted(&operation))
    }
}
