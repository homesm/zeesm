//! Known devices coming back on the air, and each device's own availability settings.
//!
//! A rejoin or announcement proves the device is reachable, so it is online at once unless it
//! left; a device that left and announces itself at its old address returns through a join
//! interview, as a device that announces a new address does. Rejoins are announced on the
//! change stream as `resource.rejoined`; the most recent one per device stays in runtime state.
use super::*;

/// Yandex switches whose announcement may carry endpoints their earlier interview lacked
/// (yandex.ts `reinterview`): each announcement runs their interview again, after which
/// automatic setup binds their On/Off command endpoints to the coordinator, as upstream binds
/// them after its re-interview.
const REINTERVIEW_ON_ANNOUNCE: [&str; 4] = ["YNDX-00531", "YNDX-00532", "YNDX-00537", "YNDX-00538"];

impl Actor {
    /// A radio driver reported that a known device rejoined or announced itself.
    pub(super) async fn device_rejoined(
        &mut self,
        network: Uuid,
        ieee: String,
        kind: radio::Rejoin,
    ) -> anyhow::Result<()> {
        let Some(id) = self.radio_index.get(&(network, ieee)).copied() else {
            // A device the gateway does not know is added by its join interview.
            return Ok(());
        };
        self.availability_rejoined(id, kind);
        // Tuya definitions that ask for it query the device's datapoints on its announcement.
        self.tuya_base_announced(id);
        let Some(resource) = self.inventory.resources.get(&id) else {
            return Ok(());
        };
        let left = resource.left_at.is_some();
        let revision = resource.revision.clone();
        let target = Target {
            kind: "resource".into(),
            id: id.to_string(),
        };
        self.emit(
            "resource.rejoined",
            target.clone(),
            json!({"resource_id":id,"network_id":network,"kind":kind,"at":now(),"left":left}),
        );
        // A device that left keeps its tracked address on drivers that do not see leaves, so
        // its announcement there is not followed by an interview: the gateway asks for one, as
        // it does for the models that are interviewed again at every announcement.
        let reinterviews = self
            .inventory
            .descriptors
            .get(&id)
            .is_some_and(|d| REINTERVIEW_ON_ANNOUNCE.contains(&d.model.trim_end_matches('\0')));
        if (left || reinterviews) && kind == radio::Rejoin::Announce {
            let request = OperationRequest {
                request_id: Uuid::new_v4(),
                admit_before: (Utc::now() + Duration::seconds(30))
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                target,
                action: "device.interview".into(),
                arguments: json!({}),
                timeout_ms: 60_000,
                expected_revision: Some(revision),
                confirm_within_ms: None,
            };
            // Refused only while another interview or work holds the device or the queue is
            // full; its next announcement asks again.
            if let Err(error) = Box::pin(self.submit(setup::PRINCIPAL, request)).await {
                tracing::info!(resource = %id, code = error.code, "the returning device's interview was not admitted");
            }
        }
        Ok(())
    }

    /// `device.availability.set`: change a device's own availability settings. A field given
    /// replaces that setting, null returns it to the gateway's and a field left out stays.
    pub(super) async fn device_availability(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        id: Uuid,
    ) -> ApiResult<Value> {
        let mut resource = self
            .inventory
            .resources
            .get(&id)
            .cloned()
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        if request.expected_revision.as_ref() != Some(&resource.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "resource revision changed",
            ));
        }
        let mut own = resource.availability_settings.unwrap_or_default();
        let arguments = &request.arguments;
        if let Some(value) = arguments.get("tracked") {
            own.tracked = value.as_bool();
        }
        if let Some(value) = arguments.get("timeout_seconds") {
            own.timeout_seconds = value.as_u64();
        }
        if let Some(value) = arguments.get("ping") {
            own.ping = value.as_bool();
        }
        own.validate().map_err(ApiError::invalid)?;
        resource.availability_settings = (!own.is_empty()).then_some(own);
        resource.revision = (resource.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        let policy = self.availability_policy(&resource);
        let mut inventory = self.inventory.clone();
        inventory.resources.insert(id, resource.clone());
        let created = now();
        let operation = Operation {
            progress: None,
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action,
            status: "succeeded".into(),
            created_at: created.clone(),
            updated_at: created.clone(),
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![
                json!({"kind":"durable_local_commit","at":created,"source":"device_availability"}),
            ],
            outcomes: vec![],
            result: Some(
                json!({"resource_id":id,"availability_settings":resource.availability_settings,
                "effective":availability_view(&policy, availability_tracking::passive(&resource), resource.availability_settings.is_some()),
                "revision":resource.revision}),
            ),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .commit(vec![operation.clone()], Some(inventory.clone()))
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.inventory = inventory;
        self.operations
            .insert(operation.operation_id, operation.clone());
        self.emit("resource.upsert", request.target.clone(), json!(resource));
        self.emit("operation", request.target, json!(operation));
        Ok(accepted(&operation))
    }
}

/// The availability rule a device follows, as the signal record and the operation result
/// report it.
pub(super) fn availability_view(
    policy: &crate::availability::Policy,
    battery: bool,
    own: bool,
) -> Value {
    json!({"tracked":policy.tracked,"timeout_seconds":policy.timeout.as_secs(),"ping":policy.ping,
        "battery":battery,"own_settings":own})
}
