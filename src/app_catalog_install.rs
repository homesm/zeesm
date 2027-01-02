use super::*;

impl Actor {
    fn installation(&self, id: Uuid, expected: i64) -> ApiResult<Operation> {
        let op = self.configuration_operation(id)?;
        crate::catalog_install::authorize(&self.policy(&op.principal_id)?)?;
        if op.action != "catalog.install" || !matches!(op.status.as_str(), "queued" | "running") {
            return Err(ApiError::new(
                409,
                "operation_finished",
                "Catalog operation is no longer active.",
            ));
        }
        if expected != self.configuration_revision {
            return Err(ApiError::new(
                409,
                "configuration_changed",
                "Catalog repository configuration changed.",
            ));
        }
        if DateTime::parse_from_rfc3339(&op.deadline).map_or(true, |time| time <= Utc::now()) {
            return Err(ApiError::new(
                410,
                "operation_expired",
                "Catalog installation deadline elapsed.",
            ));
        }
        Ok(op)
    }
    pub(super) async fn install_check(
        &mut self,
        id: Uuid,
        expected: i64,
        starting: bool,
    ) -> ApiResult<Value> {
        let mut op = self.installation(id, expected)?;
        if starting {
            op.status = "running".into();
            op.updated_at = now();
            op.progress = Some(Progress {
                stage: "verifying".into(),
                completed: 0,
                total: 3,
            });
            self.store
                .operation(op.clone())
                .await
                .map_err(|_| ApiError::unavailable())?;
            self.operations.insert(id, op.clone());
            self.emit("operation", op.target.clone(), json!(op));
        }
        Ok(json!({"principal":op.principal_id,"admin":self.policy(&op.principal_id)?.admin}))
    }
    pub(super) async fn install_finish(
        &mut self,
        id: Uuid,
        expected: i64,
        installed: Box<crate::catalog_install::Installed>,
    ) -> ApiResult<Value> {
        let mut op = self.installation(id, expected)?;
        if installed.generation_id != id {
            return Err(ApiError::unavailable());
        }
        installed.charge().map_err(|_| ApiError::unavailable())?;
        op.status = "succeeded".into();
        op.updated_at = now();
        op.result = Some(installed.public());
        op.progress = Some(Progress {
            stage: "installed".into(),
            completed: 3,
            total: 3,
        });
        op.evidence
            .push(json!({"kind":"durable_local_commit","at":op.updated_at,"source":"catalog"}));
        self.store
            .catalog(crate::catalog_install::Request::Finish {
                installed,
                operation: Box::new(op.clone()),
            })
            .await?;
        self.operations.insert(id, op.clone());
        self.configuration_work = None;
        self.emit("operation", op.target.clone(), json!(op));
        Ok(Value::Null)
    }
}
