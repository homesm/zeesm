//! Credential changes commit hashes, audit and queued cancellation atomically.
use super::*;
use crate::credentials::{Issue, Record, Rotate};

impl Actor {
    pub(super) fn credential_authority(&self, principal: &str, generation: u64) -> ApiResult<()> {
        if generation != crate::credentials::generation(&self.inventory, principal) {
            return Err(crate::credentials::unavailable());
        }
        if let Some(record) = self.inventory.managed_credentials.get(principal) {
            record.policy()?;
        }
        self.policy(principal)?;
        Ok(())
    }
    fn credential_admin(&self, principal: &str) -> ApiResult<()> {
        if !self.policy(principal)?.admin {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "administrator authority required",
            ));
        }
        Ok(())
    }
    pub(super) fn authenticate(&self, hash: &[u8; 32]) -> ApiResult<Value> {
        let mut identity = self.credentials.authenticate(&self.inventory, hash)?;
        self.credential_authority(&identity.principal, identity.generation)?;
        identity.epoch = self.authorization_epoch;
        Ok(json!(identity))
    }
    pub(super) fn credential_metadata(
        &self,
        principal: &str,
        name: Option<&str>,
    ) -> ApiResult<Value> {
        self.credential_admin(principal)?;
        if let Some(name) = name {
            return crate::credentials::metadata(&self.config, &self.inventory, name)
                .ok_or_else(|| ApiError::new(404, "not_found", "credential not found"));
        }
        let names = self
            .config
            .api
            .credentials
            .iter()
            .map(|c| c.principal.as_str())
            .chain(
                self.inventory
                    .managed_credentials
                    .keys()
                    .map(String::as_str),
            )
            .chain(std::iter::once("admin"))
            .collect::<std::collections::BTreeSet<_>>();
        Ok(
            json!({"items":names.into_iter().filter_map(|name|crate::credentials::metadata(&self.config,&self.inventory,name)).collect::<Vec<_>>(),"next_cursor":null}),
        )
    }
    async fn credential_retry(
        &self,
        caller: &str,
        id: Uuid,
        hash: &str,
    ) -> ApiResult<Option<Value>> {
        if let Some(op) = self.previous_request(caller, id).await? {
            if !op.matches_hash(hash) {
                return Err(ApiError::new(
                    409,
                    "idempotency_conflict",
                    "request ID already used",
                ));
            }
            let id = op.operation_id;
            let op = self
                .operation_record(caller, &self.policy(caller)?, id)
                .await?;
            let mut response = op.result.clone().unwrap_or_else(|| json!({}));
            response["operation_id"] = json!(op.operation_id);
            response["secret_available"] = json!(false);
            return Ok(Some(response));
        }
        Ok(None)
    }
    fn credential_admission(&self, deadline: &str) -> ApiResult<()> {
        if deadline.len() > 40 {
            return Err(ApiError::invalid("invalid admission expiry"));
        }
        let duration = DateTime::parse_from_rfc3339(deadline)
            .map_err(|_| ApiError::invalid("invalid admission expiry"))?
            .signed_duration_since(Utc::now())
            .num_milliseconds();
        if duration <= 0 {
            return Err(ApiError::new(410, "request_expired", "admission expired"));
        }
        if duration > 60000 {
            return Err(ApiError::invalid("admission expiry exceeds 60 seconds"));
        }
        if self.operations.len() >= self.operation_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "operation retention quota reached",
            ));
        }
        Ok(())
    }
    pub(super) async fn issue_credential(
        &mut self,
        caller: &str,
        request: Issue,
    ) -> ApiResult<Value> {
        self.credential_admin(caller)?;
        let hash = hex::encode(Sha256::digest(
            serde_json::to_vec(&json!({"action":"credentials.issue","request":request})).unwrap(),
        ));
        if let Some(previous) = self
            .credential_retry(caller, request.request_id, &hash)
            .await?
        {
            return Ok(previous);
        }
        request
            .validate()
            .map_err(|_| ApiError::invalid("invalid credential identity, grants or expiry"))?;
        self.credential_admission(&request.admit_before)?;
        if crate::credentials::metadata(&self.config, &self.inventory, &request.principal).is_some()
        {
            return Err(ApiError::new(
                409,
                "credential_exists",
                "principal exists; rotate its credential explicitly",
            ));
        }
        let names = self
            .config
            .api
            .credentials
            .iter()
            .map(|c| c.principal.as_str())
            .chain(
                self.inventory
                    .managed_credentials
                    .keys()
                    .map(String::as_str),
            )
            .filter(|p| *p != "admin")
            .collect::<std::collections::BTreeSet<_>>();
        if names.len() >= 64 {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "credential quota reached",
            ));
        }
        let (record, token) = Record::new(
            request.principal,
            1,
            request.scopes,
            request.networks,
            request.resources,
            request.expires_at,
        );
        self.commit_credential(
            caller,
            request.request_id,
            "credentials.issue",
            hash,
            record,
            token,
            false,
        )
        .await
    }
    pub(super) async fn rotate_credential(
        &mut self,
        caller: &str,
        name: &str,
        request: Rotate,
        bootstrap: bool,
    ) -> ApiResult<Value> {
        // Bootstrap is admitted only through the protected Unix UID route.
        // It must recover expired API credentials without making ordinary API
        // or queued radio work exempt from credential expiry.
        if bootstrap {
            if caller != "admin" {
                return Err(crate::credentials::unavailable());
            }
        } else {
            self.credential_admin(caller)?;
        }
        if name == "admin" && !bootstrap {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "administrator recovery requires the local bootstrap command",
            ));
        }
        let action = if bootstrap {
            "credentials.bootstrap"
        } else {
            "credentials.rotate"
        };
        let hash = hex::encode(Sha256::digest(
            serde_json::to_vec(&json!({"action":action,"principal":name,"request":request}))
                .unwrap(),
        ));
        if let Some(previous) = self
            .credential_retry(caller, request.request_id, &hash)
            .await?
        {
            return Ok(previous);
        }
        self.credential_admission(&request.admit_before)?;
        let previous = crate::credentials::metadata(&self.config, &self.inventory, name);
        if previous.is_none() && !bootstrap {
            return Err(ApiError::new(404, "not_found", "credential not found"));
        }
        let generation = crate::credentials::generation(&self.inventory, name);
        if request.expected_revision != generation.to_string() {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "credential revision changed",
            ));
        }
        if request.clear_expiry && request.expires_at.is_some() {
            return Err(ApiError::invalid("choose an expiry or clear it"));
        }
        let expiry = if request.clear_expiry {
            None
        } else {
            request.expires_at.or_else(|| {
                previous
                    .as_ref()
                    .and_then(|p| p["expires_at"].as_str().map(String::from))
            })
        };
        if expiry.as_ref().is_some_and(|e| {
            e.len() > 40 || !DateTime::parse_from_rfc3339(e).is_ok_and(|t| t > Utc::now())
        }) {
            return Err(ApiError::invalid("credential expiry must be in the future"));
        }
        let policy = if bootstrap {
            crate::permissions::Policy::resolve(&self.config, "admin")?
        } else if let Some(record) = self.inventory.managed_credentials.get(name) {
            crate::permissions::Policy {
                admin: false,
                scopes: record.scopes.clone(),
                networks: record.networks.clone(),
                resources: record.resources.clone(),
            }
        } else {
            // Rotation can recover an expired/revoked provisioned credential;
            // its grants remain unchanged and expiry requires explicit renewal.
            let c = self
                .config
                .api
                .credentials
                .iter()
                .find(|c| c.principal == name)
                .unwrap();
            crate::permissions::Policy {
                admin: false,
                scopes: c.scopes.clone(),
                networks: c.networks.clone(),
                resources: c.resources.clone(),
            }
        };
        let generation = generation
            .checked_add(1)
            .ok_or_else(|| ApiError::new(409, "revision_limit", "credential revision exhausted"))?;
        let (record, token) = Record::new(
            name.into(),
            generation,
            policy.scopes,
            policy.networks,
            policy.resources,
            expiry,
        );
        self.commit_credential(
            caller,
            request.request_id,
            action,
            hash,
            record,
            token,
            true,
        )
        .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn commit_credential(
        &mut self,
        caller: &str,
        request_id: Uuid,
        action: &str,
        hash: String,
        record: Record,
        token: String,
        cancel_queued: bool,
    ) -> ApiResult<Value> {
        let principal = record.principal.clone();
        let public = record.public(false);
        let timestamp = now();
        let op = Operation {
            operation_id: Uuid::new_v4(),
            request_id,
            target: Target {
                kind: "principal".into(),
                id: principal.clone(),
            },
            action: action.into(),
            status: "succeeded".into(),
            created_at: timestamp.clone(),
            updated_at: timestamp.clone(),
            deadline: timestamp,
            evidence: vec![json!({"kind":"durable_local_commit"})],
            result: Some(json!({"credential":public})),
            error: None,
            progress: None,
            state_expectations: vec![],
            outcomes: vec![],
            principal_id: caller.into(),
            request_hash: hash,
        };
        let mut inventory = self.inventory.clone();
        inventory
            .managed_credentials
            .insert(principal.clone(), record);
        inventory.revoked_principals.remove(&principal);
        crate::credentials::validate_inventory(&self.config, &inventory)
            .map_err(|_| ApiError::new(429, "resource_limit", "credential grant quota reached"))?;
        let mut writes = vec![op.clone()];
        let mut groups = vec![];
        let mut bindings = vec![];
        let mut scenes = vec![];
        if cancel_queued {
            for queued in self
                .operations
                .values()
                .filter(|o| o.principal_id == principal && o.status == "queued")
            {
                let mut queued = queued.clone();
                queued.status = "cancelled".into();
                queued.updated_at = now();
                queued.error = Some(
                    json!({"code":"credential_rotated","message":"credential changed before transmission"}),
                );
                if let Some(group) =
                    crate::groups::interrupted(&mut inventory, queued.operation_id, "cancelled")
                {
                    groups.push(group);
                }
                if let Some(binding) =
                    crate::bindings::interrupted(&mut inventory, queued.operation_id, "cancelled")
                {
                    bindings.push(binding);
                }
                if let Some(scene) =
                    crate::scenes::interrupted(&mut inventory, queued.operation_id, "cancelled")
                {
                    scenes.push(scene);
                }
                writes.push(queued);
            }
        }
        self.store
            .commit(writes.clone(), Some(inventory.clone()))
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.inventory = inventory;
        for update in writes {
            self.operations.insert(update.operation_id, update.clone());
            self.emit("operation", update.target.clone(), json!(update));
        }
        for group in groups {
            self.emit_group(group);
        }
        for binding in bindings {
            self.emit_binding(binding);
        }
        for scene in scenes {
            self.emit_scene(scene);
        }
        Ok(
            json!({"operation_id":op.operation_id,"credential":public,"token":token,"secret_available":true}),
        )
    }
}
