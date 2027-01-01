//! Administrator browser password state. Hashing runs outside the actor; the
//! actor checks setup codes and commits new password generations atomically.
use super::*;
use crate::browser_password::{self as password, SetupCode};

impl Actor {
    pub(super) fn password_authority(&self, principal: &str, generation: u64) -> ApiResult<()> {
        if principal != "admin"
            || self
                .inventory
                .browser_password
                .as_ref()
                .is_none_or(|p| p.generation != generation)
        {
            return Err(crate::credentials::unavailable());
        }
        self.policy(principal)?;
        Ok(())
    }
    fn browser_sign_in_enabled(&self) -> ApiResult<()> {
        if !self.config.ui.enabled {
            return Err(ApiError::new(
                404,
                "not_found",
                "browser sign-in requires the web UI",
            ));
        }
        Ok(())
    }
    fn active_setup_code(&mut self) -> bool {
        if self.setup_code.as_ref().is_some_and(SetupCode::expired) {
            self.setup_code = None;
            password::remove_file(&self.config.data_dir);
        }
        self.setup_code.is_some()
    }
    /// Replace any active code. The display value is logged and written privately once.
    fn new_setup_code(&mut self, expires: Option<std::time::Instant>) -> String {
        let (code, display) = SetupCode::generate(expires);
        self.setup_code = Some(code);
        if let Err(error) = password::write_file(&self.config.data_dir, &display) {
            tracing::warn!(error = %error, "cannot write the private setup-code file");
        }
        display
    }
    /// First start: without a password, offer a code until it is claimed or the daemon restarts.
    pub(super) fn ensure_setup_code(&mut self) {
        if !self.config.ui.enabled || self.inventory.browser_password.is_some() {
            if self.setup_code.is_none() {
                password::remove_file(&self.config.data_dir);
            }
            return;
        }
        if !self.active_setup_code() {
            let code = self.new_setup_code(None);
            tracing::info!(
                setup_code = %code,
                "web UI setup: open the web UI and enter this one-time code to choose the administrator password"
            );
        }
    }
    pub(super) fn sign_in_status(&mut self) -> ApiResult<Value> {
        self.browser_sign_in_enabled()?;
        self.ensure_setup_code();
        Ok(json!({
            "password_set": self.inventory.browser_password.as_ref().is_some_and(|p| !p.open),
            "open_access": self.inventory.browser_password.as_ref().is_some_and(|p| p.open),
            "setup_code_active": self.active_setup_code(),
            "password_min_length": password::MIN_CHARS,
            "password_max_length": password::MAX_CHARS,
        }))
    }
    pub(super) fn check_setup_code(&mut self, candidate: &[u8; 32]) -> ApiResult<Value> {
        self.browser_sign_in_enabled()?;
        if !self.active_setup_code() || !self.setup_code.as_ref().unwrap().matches(candidate) {
            return Err(ApiError::new(
                401,
                "unauthenticated",
                "invalid or expired setup code",
            ));
        }
        let generation = self
            .inventory
            .browser_password
            .as_ref()
            .map_or(0, |p| p.generation);
        Ok(json!({"generation":generation}))
    }
    /// The stored verifier never leaves the process; the API verifies it off-actor.
    pub(super) fn password_verifier(&self) -> ApiResult<(password::Record, u64)> {
        self.browser_sign_in_enabled()?;
        self.inventory
            .browser_password
            .clone()
            .filter(|record| !record.open)
            .map(|record| (record, self.authorization_epoch))
            .ok_or_else(|| ApiError::new(401, "unauthenticated", "invalid password"))
    }
    /// Open access grants administrator authority bound to the current generation.
    pub(super) fn open_access(&self) -> ApiResult<Value> {
        self.browser_sign_in_enabled()?;
        match &self.inventory.browser_password {
            Some(record) if record.open => {
                Ok(json!({"generation":record.generation,"epoch":self.authorization_epoch}))
            }
            _ => Err(ApiError::new(
                401,
                "unauthenticated",
                "open access is not enabled",
            )),
        }
    }
    /// Commit a record derived for `generation`. A setup code, the first local
    /// choice or the verified previous generation authorizes it; each is
    /// rechecked here, so a concurrent commit wins at most once.
    pub(super) async fn commit_password(
        &mut self,
        proof: password::Proof,
        record: password::Record,
    ) -> ApiResult<Value> {
        self.browser_sign_in_enabled()?;
        let current = self
            .inventory
            .browser_password
            .as_ref()
            .map_or(0, |p| p.generation);
        let authorized = match proof {
            password::Proof::Code(candidate) => {
                self.active_setup_code() && self.setup_code.as_ref().unwrap().matches(&candidate)
            }
            password::Proof::FirstLocal => current == 0,
            password::Proof::Current => current != 0,
        };
        let setup = !matches!(proof, password::Proof::Current);
        if !authorized {
            return Err(ApiError::new(
                401,
                "unauthenticated",
                "invalid or expired setup code",
            ));
        }
        if Some(record.generation) != current.checked_add(1) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "password changed; sign in again",
            ));
        }
        record.validate().map_err(|_| ApiError::unavailable())?;
        if self.operations.len() >= self.operation_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "operation retention quota reached",
            ));
        }
        let timestamp = now();
        let action = if setup {
            "browser_password.setup"
        } else {
            "browser_password.change"
        };
        let op = Operation {
            operation_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            target: Target {
                kind: "principal".into(),
                id: "admin".into(),
            },
            action: action.into(),
            status: "succeeded".into(),
            created_at: timestamp.clone(),
            updated_at: timestamp.clone(),
            deadline: timestamp,
            evidence: vec![json!({"kind":"durable_local_commit"})],
            result: Some(json!({"revision":record.generation.to_string()})),
            error: None,
            progress: None,
            state_expectations: vec![],
            outcomes: vec![],
            principal_id: "admin".into(),
            // No request body is retained; the hash identifies the change itself.
            request_hash: hex::encode(Sha256::digest(
                serde_json::to_vec(&json!({"action":action,"revision":record.generation})).unwrap(),
            )),
        };
        let generation = record.generation;
        let mut inventory = self.inventory.clone();
        inventory.browser_password = Some(record);
        self.store
            .commit(vec![op.clone()], Some(inventory.clone()))
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.inventory = inventory;
        if setup {
            self.setup_code = None;
            password::remove_file(&self.config.data_dir);
        }
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        if self
            .inventory
            .browser_password
            .as_ref()
            .is_some_and(|p| p.open)
        {
            tracing::warn!(
                action,
                "web UI open access enabled: browser sessions need no password"
            );
        } else {
            tracing::info!(action, "administrator browser password changed");
        }
        Ok(json!({"generation":generation,"epoch":self.authorization_epoch}))
    }
    /// Local recovery: a short-lived code that allows choosing a new password.
    pub(super) fn issue_setup_code(&mut self, caller: &str) -> ApiResult<Value> {
        if caller != "admin" {
            return Err(crate::credentials::unavailable());
        }
        self.browser_sign_in_enabled()?;
        let expires = std::time::Duration::from_secs(password::RECOVERY_SECONDS);
        let code = self.new_setup_code(Some(std::time::Instant::now() + expires));
        tracing::info!("administrator issued a web UI recovery setup code");
        Ok(json!({
            "setup_code": code,
            "expires_at": (Utc::now() + chrono::Duration::seconds(password::RECOVERY_SECONDS as i64)).to_rfc3339(),
            "password_set": self.inventory.browser_password.is_some(),
        }))
    }
}
