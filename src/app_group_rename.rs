use super::*;

impl Actor {
    pub(super) async fn group_rename(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        id: Uuid,
    ) -> ApiResult<Value> {
        let mut group = self
            .inventory
            .groups
            .get(&id)
            .cloned()
            .ok_or_else(|| ApiError::new(404, "not_found", "group not found"))?;
        if request.expected_revision.as_ref() != Some(&group.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "group revision changed",
            ));
        }
        if self
            .inventory
            .group_intents
            .values()
            .any(|intent| intent.group.id == id)
        {
            return Err(ApiError::new(
                409,
                "operation_in_progress",
                "group has pending work",
            ));
        }
        let name = request.arguments["name"].as_str().unwrap_or("").trim();
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            return Err(ApiError::invalid(
                "name must be 1..128 bytes of visible text",
            ));
        }
        group.name = name.into();
        let observed = group.observed_revision.as_ref() == Some(&group.revision);
        group.revision = (group.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        if observed {
            group.observed_revision = Some(group.revision.clone());
        }
        let mut inventory = self.inventory.clone();
        inventory.groups.insert(id, group.clone());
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
                json!({"kind":"durable_local_commit","at":created,"source":"group_settings"}),
            ],
            outcomes: vec![],
            result: Some(
                json!({"group_id":id,"zigbee_group_id":group.zigbee_group_id,"name":group.name,"revision":group.revision}),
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
        self.emit_group(id);
        self.emit("operation", request.target, json!(operation));
        Ok(accepted(&operation))
    }
}
