use super::*;
use crate::{
    configuration_apply::{Command, Work, catalog},
    storage::activation::Change,
};
pub(super) fn mutation(action: &Action) -> bool {
    match action {
        Action::Submit(_)
        | Action::IssueCredential(_)
        | Action::RotateCredential { .. }
        | Action::Revoke { .. }
        | Action::Cancel { .. } => true,
        #[cfg(feature = "mqtt")]
        Action::MqttCommand { .. } | Action::MqttManagement { .. } => true,
        #[cfg(feature = "zha")]
        Action::Zha(_) => true,
        _ => false,
    }
}

impl Actor {
    pub(super) fn check_catalog(&self, prepared: &catalog::Prepared) -> ApiResult<()> {
        self.check_catalog_selection(prepared, None)
    }
    pub(super) fn check_catalog_selection(
        &self,
        prepared: &catalog::Prepared,
        selection: Option<&crate::catalog_selection::Prepared>,
    ) -> ApiResult<()> {
        if !prepared.devices.keys().eq(self.inventory.resources.keys()) {
            return Err(ApiError::new(
                409,
                "catalog_inventory_changed",
                "Device inventory changed during catalog preparation; review and retry.",
            ));
        }
        for (id, entry) in &prepared.devices {
            if catalog::Device::fingerprint(&self.inventory, *id) != entry.baseline {
                return Err(ApiError::new(
                    409,
                    "catalog_inventory_changed",
                    "A device interview or interpretation changed during catalog preparation; review and retry.",
                ));
            }
            if let Some(descriptor) = self.inventory.descriptors.get(id) {
                let components = match selection {
                    Some(selection) => {
                        self.selection_components(*id, descriptor, entry.plan.as_ref(), selection)?
                    }
                    None => profile_components(
                        *id,
                        descriptor,
                        entry.plan.as_ref(),
                        &self.inventory.resources[id].components,
                    ),
                };
                let changed = self.inventory.resources[id]
                    .components
                    .iter()
                    .filter(|old| {
                        !components.iter().any(|new| {
                            new.id == old.id
                                && new.endpoint == old.endpoint
                                && new.capabilities == old.capabilities
                        })
                    })
                    .map(|c| c.id)
                    .collect();
                if self.component_dependencies(&changed) {
                    return Err(ApiError::new(
                        409,
                        "catalog_dependency_conflict",
                        "Candidate catalog changes components used by a group, binding or scene; reconcile those records first.",
                    ));
                }
            }
        }
        Ok(())
    }
    pub(super) async fn recover_catalog(&mut self) -> anyhow::Result<()> {
        if self.selected_catalog.is_some() {
            let mut prepared = catalog::Prepared::new(self.catalog.clone())?;
            for id in self.inventory.resources.keys() {
                prepared
                    .device(catalog::Device::read(
                        &self.inventory,
                        &self.local_profiles.catalog,
                        *id,
                    ))
                    .await?;
            }
            self.check_catalog(&prepared)
                .map_err(|e| anyhow::anyhow!("{}", e.message))?;
            self.plans = prepared
                .devices
                .into_iter()
                .filter_map(|(id, e)| e.plan.map(|p| (id, p)))
                .collect();
        }
        let Some(pending) = &self.configuration_pending else {
            return Ok(());
        };
        let Some(result) = &pending.operation.result else {
            return Ok(());
        };
        if let Some(expected) = result["catalog_fingerprint"].as_str() {
            anyhow::ensure!(
                expected == hex::encode(self.catalog.fingerprint()),
                "committed catalog generation changed; previous configuration recovery required"
            );
        }
        if result["catalog_preflight"] == true {
            let mut prepared = catalog::Prepared::new(self.catalog.clone())?;
            for id in self.inventory.resources.keys() {
                prepared
                    .device(catalog::Device::read(
                        &self.inventory,
                        &self.local_profiles.catalog,
                        *id,
                    ))
                    .await?;
            }
            self.check_catalog(&prepared)
                .map_err(|error| anyhow::anyhow!("{}", error.message))?;
        }
        Ok(())
    }
    async fn configuration_capacity(
        &self,
        candidate: &Config,
    ) -> ApiResult<Vec<crate::configuration::Issue>> {
        let mut issues = self
            .store
            .capacity(self.inventory.clone())
            .await
            .map_err(|_| ApiError::unavailable())?;
        if self.selected_catalog.is_some()
            && candidate.development_catalog != self.config.development_catalog
        {
            issues.push(crate::configuration::Issue::new(
                "catalog_managed",
                "development_catalog",
                "A managed catalog is selected; use catalog management to change its interpretation.",
            ));
        }
        Ok(issues)
    }
    pub(super) async fn review_configuration(
        &self,
        principal: &str,
        mut candidate: Result<Box<Config>, crate::configuration::Issue>,
        base_fingerprint: Option<String>,
        base_revision: Option<String>,
    ) -> ApiResult<Value> {
        crate::configuration::authorize(&self.policy(principal)?)?;
        let base = base_revision
            .as_ref()
            .map(|value| value.parse::<i64>().unwrap_or(-1));
        if base.is_some_and(|base| base != self.configuration_revision) {
            // A draft made before networks were saved or loaded is moved onto the current
            // set of loaded networks; any other change since requires a reload.
            let mut networks = candidate
                .as_ref()
                .map(|c| c.networks.clone())
                .unwrap_or_default();
            self.rebase_networks(base.unwrap_or(-1), &mut networks)?;
            if let Ok(value) = candidate {
                let mut value = *value;
                value.networks = networks;
                candidate = crate::configuration::check(value).map(Box::new);
            }
        } else if base_fingerprint
            .as_ref()
            .is_some_and(|value| value != &crate::configuration::fingerprint(&self.config))
        {
            return Err(ApiError::new(
                409,
                "configuration_changed",
                "Reload the effective configuration before validating this draft.",
            ));
        }
        let mut capacity = match &candidate {
            Ok(value) => self.configuration_capacity(value).await?,
            Err(_) => vec![],
        };
        if let Ok(value) = &candidate {
            capacity.extend(self.saved_conflicts(value).await?);
        }
        let mut review = crate::configuration::review(
            &self.config,
            self.configuration_revision,
            candidate.map(|v| *v),
            &self.inventory,
            self.operations.values().count(),
        );
        if !capacity.is_empty() {
            review["valid"] = json!(false);
            review["errors"]
                .as_array_mut()
                .unwrap()
                .extend(capacity.into_iter().map(|issue| json!(issue)));
        }
        review["apply_available"] = json!(self.configuration_requests.is_some());
        if review["resource_estimate"].is_object() {
            review["resource_estimate"]["saved_networks"] = json!(self.saved_count().await);
            review["resource_estimate"]["running_networks"] = json!(self.running_networks());
        }
        Ok(review)
    }
    pub(super) async fn review_network_configuration(
        &self,
        principal: &str,
        draft: crate::network_configuration::Prepared,
    ) -> ApiResult<Value> {
        crate::configuration::authorize(&self.policy(principal)?)?;
        let owned_driver_change = draft.candidate.as_ref().is_ok_and(|candidate| {
            candidate.networks.iter().any(|network| {
                self.inventory.networks.get(&network.id).is_some_and(|old| {
                    old.coordinator_identity.is_some()
                        && candidate.resolved_network(network).is_some_and(|n| {
                            old.backend != n.backend
                                && !crate::network_configuration::movable(old, &n.backend)
                        })
                })
            })
        });
        let mut review = self
            .review_configuration(
                principal,
                draft.candidate,
                draft.base_fingerprint,
                Some(draft.base_revision),
            )
            .await?;
        if owned_driver_change {
            review["valid"] = json!(false);
            review["errors"]
                .as_array_mut()
                .unwrap()
                .push(json!(crate::configuration::Issue::new(
                    "migration_required",
                    "network.backend",
                    "Changing an owned coordinator driver requires explicit migration."
                )));
        }
        if review["restart_required"] == true {
            review["valid"] = json!(false);
            review["errors"]
                .as_array_mut()
                .unwrap()
                .push(json!(crate::configuration::Issue::new(
                    "network_stop_required",
                    "network",
                    "Stop the selected coordinator before changing its transport or driver options."
                )));
        }
        Ok(review)
    }
    /// Saved networks keep their radios, connections and MQTT topics, whatever a
    /// configuration change does to the loaded networks.
    async fn check_saved_networks(&self, candidate: &Config) -> ApiResult<()> {
        if let Some(issue) = self.saved_conflicts(candidate).await? {
            return Err(ApiError::new(409, issue.code, issue.message));
        }
        Ok(())
    }
    pub(super) fn independent_configuration(&self) -> bool {
        self.configuration_pending.as_ref().is_some_and(|p| {
            crate::network_configuration::independent(&p.operation.action)
                && p.operation
                    .result
                    .as_ref()
                    .is_some_and(|v| v["independent_network_edit"] == true)
        })
    }
    pub(super) fn pending_configuration(&self, op: &Operation) -> bool {
        self.configuration_pending
            .as_ref()
            .is_some_and(|p| p.operation.operation_id == op.operation_id)
    }
    pub(super) async fn submit_configuration(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        if !self.network_transitions.is_empty() || !self.automatic_starts.is_empty() {
            return Err(ApiError::new(
                409,
                "network_transition_conflict",
                "A network is starting or stopping; change settings or catalogs when it has finished.",
            ));
        }
        if request.target.kind != "service" || request.target.id != "daemon" {
            return Err(ApiError::invalid(
                "configuration requires the daemon service target",
            ));
        }
        let selection = matches!(
            request.action.as_str(),
            "catalog.activate" | "catalog.rollback"
        );
        let revision = if selection {
            self.inventory.catalog_revision().to_owned()
        } else {
            self.configuration_revision.to_string()
        };
        let mut request = request;
        if request.expected_revision.as_ref() != Some(&revision) {
            if selection {
                return Err(ApiError::new(
                    409,
                    "catalog_changed",
                    "Reload the catalog selection before retrying.",
                ));
            }
            // Only saves and loads of networks since the draft: move it onto the current set.
            let base = request
                .expected_revision
                .as_ref()
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(-1);
            self.rebase_request(base, &mut request)?;
            request.expected_revision = Some(revision.clone());
        }
        if !selection {
            self.load_named_networks(&request).await?;
        }
        let input = if selection {
            crate::catalog_install::authorize(&self.policy(principal)?)?;
            crate::configuration_apply::Input::Selection(crate::catalog_activation::Activate {
                generation_id: if request.action == "catalog.activate" {
                    Some(
                        request.arguments["generation_id"]
                            .as_str()
                            .unwrap()
                            .parse()
                            .map_err(|_| ApiError::invalid("invalid catalog generation"))?,
                    )
                } else {
                    None
                },
                revision: revision.parse().map_err(|_| ApiError::unavailable())?,
            })
        } else if request.action == "catalog.install" {
            crate::catalog_install::authorize(&self.policy(principal)?)?;
            if self.config.catalog_repository.is_none() {
                return Err(ApiError::new(
                    409,
                    "catalog_repository_unconfigured",
                    "Configure the address of a catalog package list first.",
                ));
            }
            let target = request.arguments["target"].as_str().unwrap();
            crate::package_list::catalog_target(target)
                .map_err(|_| ApiError::invalid("invalid catalog target name"))?;
            crate::configuration_apply::Input::Catalog(crate::catalog_install::Install {
                artifact_id: request.arguments["artifact_id"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .map_err(|_| ApiError::invalid("invalid artifact ID"))?,
                target: target.into(),
            })
        } else if request.action == "configuration.networks.set" {
            crate::configuration::authorize(&self.policy(principal)?)?;
            let settings = serde_json::from_value(request.arguments["settings"].clone())
                .map_err(|_| ApiError::invalid("invalid network and coordinator settings"))?;
            crate::configuration_apply::Input::Networks(settings)
        } else if request.action == "configuration.connectors.set" {
            crate::configuration::authorize(&self.policy(principal)?)?;
            let settings = serde_json::from_value(request.arguments["settings"].clone())
                .map_err(|_| ApiError::invalid("invalid connector settings"))?;
            crate::configuration_apply::Input::Connectors(Box::new(settings))
        } else if request.action == "configuration.network.set" {
            crate::configuration::authorize(&self.policy(principal)?)?;
            let network = serde_json::from_value(request.arguments["network"].clone())
                .map_err(|_| ApiError::invalid("invalid coordinator configuration"))?;
            crate::configuration_apply::Input::Network(Box::new(network))
        } else if request.action == crate::storage_migration::ACTION {
            crate::configuration::authorize(&self.policy(principal)?)?;
            let to = std::path::PathBuf::from(
                request.arguments["data_dir"]
                    .as_str()
                    .ok_or_else(|| ApiError::invalid("data_dir required"))?,
            );
            crate::storage_migration::check_path(&self.config.data_dir, &to)?;
            crate::configuration_apply::Input::Storage(to)
        } else {
            let document = request.arguments["document"].as_str().unwrap();
            if document.len() > crate::configuration::SOURCE_BYTES {
                return Err(ApiError::new(
                    413,
                    "source_limit",
                    "Configuration exceeds 64 KiB of UTF-8 text.",
                ));
            }
            crate::configuration_apply::Input::Configuration(document.to_owned())
        };
        if self.configuration_work.is_some() {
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
            input,
        });
        self.configuration_work = Some(operation.operation_id);
        self.operations
            .insert(operation.operation_id, operation.clone());
        self.emit("operation", operation.target.clone(), json!(operation));
        Ok(accepted(&operation))
    }
    pub(super) fn configuration_operation(&self, id: Uuid) -> ApiResult<Operation> {
        if self.configuration_work != Some(id) {
            return Err(ApiError::new(
                409,
                "configuration_changed",
                "Configuration operation is no longer active.",
            ));
        }
        self.operations.get(&id).cloned().ok_or_else(|| {
            ApiError::new(
                409,
                "operation_finished",
                "Configuration operation has already finished.",
            )
        })
    }
    fn check_configuration(&self, operation: &Operation, candidate: &Config) -> ApiResult<Value> {
        let removing = (operation.action == "network.remove")
            .then(|| operation.target.id.parse::<Uuid>().ok())
            .flatten();
        // An unresolved creation pins the network's settings until it is resumed; a removed
        // network's creation leaves with it. An unresolved restore does not hold the settings
        // back: its next check reviews the restore again against the radio as configured then.
        for id in self.creations.keys().filter(|id| Some(**id) != removing) {
            let current = self
                .config
                .networks
                .iter()
                .find(|n| n.id == *id)
                .and_then(|n| self.config.resolved_network(n));
            let next = candidate
                .networks
                .iter()
                .find(|n| n.id == *id)
                .and_then(|n| candidate.resolved_network(n));
            if serde_json::to_value(current).ok() != serde_json::to_value(next).ok() {
                return Err(ApiError::new(
                    409,
                    "restore_unresolved",
                    "Resolve coordinator restoration before changing its network settings.",
                ));
            }
        }
        if self.selected_catalog.is_some()
            && candidate.development_catalog != self.config.development_catalog
        {
            return Err(ApiError::new(
                409,
                "catalog_selection_active",
                "A managed catalog is selected; use catalog management to change its interpretation.",
            ));
        }
        let policy = self.policy(&operation.principal_id)?;
        if operation.action == "network.settings.set" {
            // A network's own settings need that network's management grant, checked again
            // against current credentials before each step.
            policy.require("network.manage")?;
            let network = operation
                .target
                .id
                .parse::<Uuid>()
                .map_err(|_| ApiError::invalid("invalid target ID"))?;
            if !policy.network(network) {
                return Err(ApiError::new(
                    403,
                    "permission_denied",
                    "network outside grants",
                ));
            }
            // The recovery policy decides whether Start writes a private checkpoint onto a
            // blank radio by itself: changing it is backup authority, like an explicit
            // restore, and over MQTT it also needs the recovery opt-in.
            let recovery = |config: &Config| {
                config
                    .networks
                    .iter()
                    .find(|n| n.id == network)
                    .map(|n| n.recovery)
            };
            if recovery(&self.config) != recovery(candidate) {
                policy.require("backup.manage")?;
                if operation.principal_id == "mqtt" && !self.config.backup.mqtt_recovery {
                    return Err(ApiError::new(
                        403,
                        "permission_denied",
                        "MQTT coordinator recovery is disabled.",
                    ));
                }
            }
        } else {
            crate::configuration::authorize(&policy)?;
        }
        if DateTime::parse_from_rfc3339(&operation.deadline)
            .map_or(true, |deadline| deadline <= Utc::now())
        {
            return Err(ApiError::new(
                410,
                "operation_expired",
                "Configuration deadline elapsed.",
            ));
        }
        let mut review = crate::configuration::review(
            &self.config,
            self.configuration_revision,
            Ok(candidate.clone()),
            &self.inventory,
            self.operations
                .values()
                .filter(|op| op.operation_id != operation.operation_id)
                .count(),
        );
        if removing.is_some() {
            self.removal_review(operation, &mut review)?;
        }
        if crate::network_configuration::independent(&operation.action)
            && review["restart_required"] == true
        {
            return Err(ApiError::new(
                409,
                "network_stop_required",
                "Stop the selected coordinator before changing its transport or driver options.",
            ));
        }
        if review["valid"] != true {
            return Err(ApiError::new(
                409,
                "configuration_conflict",
                "The configuration no longer fits current state; validate the draft again.",
            ));
        }
        if candidate.data_dir != self.config.data_dir {
            return Err(ApiError::new(
                422,
                "migration_required",
                "Move the data directory with the storage.migrate operation; settings cannot change it.",
            ));
        }
        for network in &candidate.networks {
            if self.inventory.networks.get(&network.id).is_some_and(|old| {
                old.coordinator_identity.is_some()
                    && candidate.resolved_network(network).is_some_and(|n| {
                        old.backend != n.backend
                            && !crate::network_configuration::movable(old, &n.backend)
                    })
            }) {
                return Err(ApiError::new(
                    422,
                    "migration_required",
                    "This radio type cannot take the network's coordinator state; moves between Z-Stack, EmberZNet and host-stack radios are saved here and completed with network.recover.",
                ));
            }
        }
        crate::credentials::validate_inventory(candidate, &self.inventory).map_err(|_| {
            ApiError::new(
                422,
                "credential_quota",
                "Combined credential/grant quota exceeded.",
            )
        })?;
        Ok(review)
    }
    pub(super) async fn configuration_control(&mut self, command: Command) -> ApiResult<Value> {
        match command {
            Command::Snapshot(control) => self.snapshot_control(control).await,
            Command::ChannelScan(control) => self.channel_scan_control(control).await,
            Command::Formation(control) => self.formation_control(control).await,
            Command::Attach(control) => self.attach_control(control).await,
            Command::Recovery(control) => self.recovery_control(control).await,
            Command::Switch(control) => self.switch_control(control).await,
            Command::AutomaticStart(control) => self.automatic_start_control(control).await,
            Command::BackupCheck { id, expected } => {
                self.backup_operation(id, expected)?;
                Ok(Value::Null)
            }
            Command::BackupSnapshot {
                id,
                expected,
                reply,
            } => {
                let snapshot = self.backup_snapshot(id, expected).await?;
                let _ = reply.send(snapshot);
                Ok(Value::Null)
            }
            Command::BackupFinish {
                id,
                expected,
                metadata,
                fingerprint,
                recovery_checkpoint_retained,
                security_state_complete,
                format,
            } => {
                self.backup_finish(
                    id,
                    expected,
                    metadata,
                    fingerprint,
                    (
                        recovery_checkpoint_retained,
                        security_state_complete,
                        format,
                    ),
                )
                .await
            }
            Command::SelectionCheck {
                id,
                expected,
                starting,
            } => self.selection_check(id, expected, starting).await,
            Command::SelectionSnapshot {
                id,
                expected,
                reply,
            } => {
                self.selection_operation(id, expected)?;
                let _ = reply.send(self.catalog.clone());
                Ok(Value::Null)
            }
            Command::SelectionCommit {
                id,
                expected,
                prepared,
            } => self.selection_commit(id, expected, prepared).await,
            Command::InstallCheck {
                id,
                expected,
                starting,
            } => self.install_check(id, expected, starting).await,
            Command::InstallFinish {
                id,
                expected,
                installed,
            } => self.install_finish(id, expected, installed).await,
            Command::CatalogNext { id, after, reply } => {
                let op = self.configuration_operation(id)?;
                if matches!(op.action.as_str(), "catalog.activate" | "catalog.rollback") {
                    crate::catalog_install::authorize(&self.policy(&op.principal_id)?)?;
                } else {
                    crate::configuration::authorize(&self.policy(&op.principal_id)?)?;
                }
                if DateTime::parse_from_rfc3339(&op.deadline)
                    .map_or(true, |deadline| deadline <= Utc::now())
                {
                    return Err(ApiError::new(
                        410,
                        "operation_expired",
                        "Configuration deadline elapsed.",
                    ));
                }
                use std::ops::Bound::{Excluded, Unbounded};
                let item = self
                    .inventory
                    .resources
                    .range((after.map_or(Unbounded, Excluded), Unbounded))
                    .next()
                    .map(|(id, _)| {
                        catalog::Device::read(&self.inventory, &self.local_profiles.catalog, *id)
                    });
                let _ = reply.send(item);
                Ok(Value::Null)
            }
            Command::Prepare { id, candidate } => {
                let mut op = self.configuration_operation(id)?;
                let mut review = self.check_configuration(&op, &candidate)?;
                self.check_saved_networks(&candidate).await?;
                review["catalog_fingerprint"] = json!(hex::encode(self.catalog.fingerprint()));
                if !self.configuration_capacity(&candidate).await?.is_empty() {
                    return Err(ApiError::new(
                        409,
                        "configuration_capacity",
                        "Retained data or loaded profiles exceed the selected resource profile.",
                    ));
                }
                op.status = "running".into();
                op.updated_at = now();
                op.progress = Some(Progress {
                    stage: "preparing".into(),
                    completed: 0,
                    total: 3,
                });
                self.store
                    .operation(op.clone())
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                Ok(review)
            }
            Command::Commit {
                id,
                expected,
                candidate,
                source,
                restart,
                catalog_fingerprint,
                catalog,
            } => {
                let mut op = self.configuration_operation(id)?;
                self.check_configuration(&op, &candidate)?;
                self.check_saved_networks(&candidate).await?;
                if !self.configuration_capacity(&candidate).await?.is_empty() {
                    return Err(ApiError::new(
                        409,
                        "configuration_capacity",
                        "Retained data or loaded profiles no longer fit the selected resource profile.",
                    ));
                }
                if restart && self.operations.values().any(|op| op.operation_id != id) {
                    return Err(ApiError::new(
                        409,
                        "accepted_work",
                        "Wait for accepted operations before restarting.",
                    ));
                }
                if expected != self.configuration_revision {
                    return Err(ApiError::new(
                        409,
                        "configuration_changed",
                        "Configuration revision changed.",
                    ));
                }
                let previous = self.catalog.fingerprint();
                let needs_catalog = catalog_fingerprint != previous;
                if needs_catalog != catalog.is_some() {
                    return Err(ApiError::unavailable());
                }
                if let Some(prepared) = catalog {
                    if prepared.catalog.fingerprint() != catalog_fingerprint {
                        return Err(ApiError::unavailable());
                    }
                    self.check_catalog(&prepared)?;
                }
                let mut result = json!({"catalog_fingerprint":hex::encode(catalog_fingerprint),"previous_catalog_fingerprint":hex::encode(previous),"catalog_preflight":needs_catalog,"independent_network_edit":crate::network_configuration::independent(&op.action) && !restart});
                if let Some(keep) = op.result.as_ref().and_then(|r| r.get("keep_backups")) {
                    result["keep_backups"] = keep.clone();
                }
                op.result = Some(result);
                let value = self
                    .store
                    .activation(Change::Commit {
                        config: candidate,
                        expected,
                        source: source.clone(),
                        operation: Box::new(op.clone()),
                    })
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                let mut persisted: Operation = serde_json::from_value(value["operation"].clone())
                    .map_err(|_| ApiError::unavailable())?;
                persisted.principal_id = op.principal_id;
                persisted.request_hash = op.request_hash;
                let op = persisted;
                self.configuration_pending = Some(crate::storage::activation::Pending {
                    operation: op.clone(),
                    source,
                    rollback: false,
                });
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                Ok(value)
            }
            Command::Activate {
                id,
                candidate,
                credentials,
            } => {
                let mut op = self.configuration_operation(id)?;
                let pending = self
                    .configuration_pending
                    .as_ref()
                    .ok_or_else(ApiError::unavailable)?;
                if pending.operation.operation_id != id {
                    return Err(ApiError::unavailable());
                }
                let revision = op
                    .result
                    .as_ref()
                    .and_then(|r| r["configuration_revision"].as_str())
                    .and_then(|r| r.parse::<i64>().ok())
                    .ok_or_else(ApiError::unavailable)?;
                let credentials = if crate::network_configuration::independent(&op.action) {
                    self.credentials.clone()
                } else {
                    credentials
                };
                let authorization_changed = self.credentials != credentials
                    || json!(self.config.api.credentials) != json!(candidate.api.credentials);
                let epoch = if authorization_changed {
                    self.authorization_epoch
                        .checked_add(1)
                        .ok_or_else(ApiError::unavailable)?
                } else {
                    self.authorization_epoch
                };
                let mut inventory = self.inventory.clone();
                let mut updates = vec![];
                if authorization_changed {
                    for queued in self
                        .operations
                        .values()
                        .filter(|o| o.status == "queued" && o.operation_id != id)
                    {
                        let mut cancelled = queued.clone();
                        cancelled.status = "cancelled".into();
                        cancelled.updated_at = now();
                        cancelled.error = Some(
                            json!({"code":"configuration_authority_changed","message":"Credential configuration changed before execution."}),
                        );
                        crate::groups::interrupted(
                            &mut inventory,
                            cancelled.operation_id,
                            "cancelled",
                        );
                        crate::bindings::interrupted(
                            &mut inventory,
                            cancelled.operation_id,
                            "cancelled",
                        );
                        crate::scenes::interrupted(
                            &mut inventory,
                            cancelled.operation_id,
                            "cancelled",
                        );
                        updates.push(cancelled);
                    }
                }
                let removal = (op.action == "network.remove" && !pending.rollback)
                    .then(|| self.removal_plan(&mut op, &mut inventory))
                    .flatten();
                let mut networks = vec![];
                let mut added = vec![];
                for saved in &candidate.networks {
                    let resolved = candidate.resolved_network(saved);
                    let configured = resolved.as_ref().unwrap_or(saved);
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        inventory.networks.entry(configured.id)
                    {
                        let mut network = Network::configured(configured);
                        network.coordinator_name = candidate.coordinator_name(saved);
                        entry.insert(network.clone());
                        networks.push(network);
                        if configured.autostart {
                            added.push(configured.id);
                        }
                        continue;
                    }
                    if let Some(network) = inventory.networks.get_mut(&configured.id)
                        && (self
                            .config
                            .networks
                            .iter()
                            .find(|n| n.id == configured.id)
                            .is_none_or(|n| {
                                json!(self.config.resolved_network(n)) != json!(resolved)
                                    || json!(n) != json!(saved)
                            })
                            || network.coordinator_name != candidate.coordinator_name(saved))
                    {
                        network.name = configured.name.clone();
                        if !configured.backend.is_empty() {
                            network.backend = configured.backend.clone();
                        }
                        // The settings passed the same checks a loaded file's radio failed.
                        if network.diagnostic == Some(CoordinatorDiagnostic::MigrationRequired) {
                            network.diagnostic = None;
                            network.error = None;
                        }
                        // A network on its backup radio keeps running there.
                        match network
                            .on_backup
                            .as_ref()
                            .map(|run| run.backup_coordinator_id)
                        {
                            Some(backup) => {
                                network.coordinator_id = Some(backup);
                                network.coordinator_name =
                                    candidate.radio(backup).map(|r| r.name());
                            }
                            None => {
                                network.coordinator_id = saved
                                    .coordinator_id
                                    .or_else(|| resolved.as_ref().map(|_| saved.id));
                                network.coordinator_name = candidate.coordinator_name(saved);
                            }
                        }
                        network.autostart = configured.autostart;
                        network.reconnect = configured.reconnect;
                        network.reconnect_limit_seconds = configured.reconnect_limit_seconds;
                        network.transmit_power_dbm = configured.transmit_power_dbm;
                        network.revision = network
                            .revision
                            .parse::<u64>()
                            .ok()
                            .and_then(|n| n.checked_add(1))
                            .ok_or_else(ApiError::unavailable)?
                            .to_string();
                        networks.push(network.clone());
                    }
                }
                op.status = if pending.rollback {
                    "failed"
                } else {
                    "succeeded"
                }
                .into();
                op.updated_at = now();
                op.progress = Some(Progress {
                    stage: if pending.rollback {
                        "rolled_back"
                    } else {
                        "activated"
                    }
                    .into(),
                    completed: 3,
                    total: 3,
                });
                if !pending.rollback {
                    op.evidence.push(json!({"kind":"durable_local_commit","at":op.updated_at,"source":"configuration"}));
                }
                if let Some(result) = &mut op.result {
                    result["file_reconciled"] = json!(true);
                }
                updates.push(op.clone());
                let (storage_removal, removed) = removal.unzip();
                if let Some(r) = &storage_removal {
                    self.availability_reset(r.network);
                }
                self.inventory = self
                    .store
                    .finish_activation(updates.clone(), inventory, storage_removal)
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                crate::fault::point("configuration.finished");
                for network in &networks {
                    self.migration_blocked.remove(&network.id);
                }
                let radios = self.radio_connections();
                if let Some(removed) = &removed {
                    self.forget_network(
                        op.target.id.parse().map_err(|_| ApiError::unavailable())?,
                        removed,
                    );
                }
                self.config = *candidate;
                self.radios_reconfigured(&radios);
                crate::logging::configure(
                    self.config
                        .networks
                        .iter()
                        .map(|n| (n.id, n.logging.as_ref())),
                );
                // Traffic statistics start or stop, and free their memory, with the setting.
                self.traffic_configure();
                #[cfg(feature = "mcp")]
                {
                    self.mcp_fingerprint = self.config.mcp.fingerprint();
                }
                self.configuration_revision = revision;
                self.credentials = credentials;
                self.authorization_epoch = epoch;
                self.configuration_pending = None;
                self.configuration_work = None;
                for network in added {
                    self.start_network_worker(network)
                        .await
                        .map_err(|_| ApiError::unavailable())?;
                }
                for op in updates {
                    self.operations.insert(op.operation_id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
                for network in networks {
                    self.emit(
                        "network",
                        Target {
                            kind: "network".into(),
                            id: network.id.to_string(),
                        },
                        json!(network),
                    );
                }
                self.reconnect_settings_changed().await;
                self.emit("configuration",Target{kind:"service".into(),id:"daemon".into()},json!({"revision":revision.to_string(),"fingerprint":crate::configuration::fingerprint(&self.config)}));
                Ok(json!({"revision":revision.to_string()}))
            }
            Command::Failed { id, error } => {
                if self.configuration_pending.is_some() {
                    return Err(ApiError::new(
                        409,
                        "configuration_recovery_required",
                        "Committed configuration needs recovery.",
                    ));
                }
                if let Some(mut op) = self.operations.get(&id).filter(|op| op.active()).cloned() {
                    let creation = crate::formation::ACTIONS.contains(&op.action.as_str());
                    let pending = self.backup_network.and_then(|n| {
                        if creation {
                            self.creations.get(&n).map(|i| i.operation_id)
                        } else if matches!(
                            op.action.as_str(),
                            "network.recover" | crate::coordinator_recovery::IMPORT
                        ) {
                            self.restores.get(&n).map(|i| i.operation_id)
                        } else {
                            None
                        }
                    });
                    // A review the request must accept first (the radio of an unfinished restore
                    // holds nothing of it) changed nothing: it is the request's refusal, with the
                    // review to accept, while the unfinished restore stays pending.
                    let review = error.get("radio_move").is_some()
                        || error.get("radio_change").is_some()
                        || error.get("reviewed_again").is_some();
                    let uncertain = pending.is_some() && !review;
                    op.status = if uncertain { "unknown" } else { "failed" }.into();
                    op.updated_at = now();
                    op.error = Some(if uncertain {
                        json!({"code":if creation {"creation_unresolved"} else {"restore_unresolved"},"message":if creation {"Network creation needs reconciliation before starting."} else {"Coordinator restoration needs a fresh recovery check before the network can start."},"cause":error["code"]})
                    } else {
                        error
                    });
                    if uncertain {
                        let network = self.backup_network.unwrap();
                        let mut inventory = self.inventory.clone();
                        let n = inventory
                            .networks
                            .get_mut(&network)
                            .ok_or_else(ApiError::unavailable)?;
                        n.lifecycle_operation = pending;
                        n.error=Some(if creation {"Network creation requires reconciliation before starting."} else {"Coordinator restore requires verified recovery before this network can start."}.into());
                        self.inventory = self
                            .store
                            .commit_inventory(vec![op.clone()], inventory)
                            .await
                            .map_err(|_| ApiError::unavailable())?;
                        self.emit_network(network);
                    } else {
                        self.store
                            .operation(op.clone())
                            .await
                            .map_err(|_| ApiError::unavailable())?;
                    }
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
                if self.configuration_work == Some(id) {
                    self.configuration_work = None;
                    self.backup_network = None;
                }
                Ok(Value::Null)
            }
            Command::Rollback { id, error } => {
                let mut op = self.configuration_operation(id)?;
                op.error = Some(error);
                let value = self
                    .store
                    .activation(Change::Rollback {
                        operation: Box::new(op.clone()),
                    })
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                let mut operation: Operation = serde_json::from_value(value["operation"].clone())
                    .map_err(|_| ApiError::unavailable())?;
                operation.principal_id = op.principal_id;
                operation.request_hash = op.request_hash;
                if let Some(pending) = &mut self.configuration_pending {
                    pending.rollback = true;
                    pending.operation = operation.clone();
                }
                self.operations.insert(id, operation);
                Ok(value)
            }
            Command::StorageCheck { id, expected, to } => {
                let mut op = self.configuration_operation(id)?;
                if expected != self.configuration_revision {
                    return Err(ApiError::new(
                        409,
                        "configuration_changed",
                        "Configuration revision changed.",
                    ));
                }
                if self.configuration_pending.is_some() {
                    return Err(ApiError::new(
                        409,
                        "configuration_in_progress",
                        "A configuration operation is already pending.",
                    ));
                }
                if self.operations.values().any(|op| op.operation_id != id) {
                    return Err(ApiError::new(
                        409,
                        "accepted_work",
                        "Wait for accepted operations before moving the data directory.",
                    ));
                }
                op.status = "running".into();
                op.updated_at = now();
                op.result = Some(json!({"previous_data_dir":self.config.data_dir,"data_dir":to}));
                op.progress = Some(Progress {
                    stage: "copying".into(),
                    completed: 1,
                    total: 3,
                });
                self.store
                    .operation(op.clone())
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                self.storage_migration = Some(id);
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                Ok(json!({"deadline":op.deadline}))
            }
            Command::FinishRecovery => {
                let Some(pending) = self.configuration_pending.clone() else {
                    return Ok(Value::Null);
                };
                let credentials = self.credentials.clone();
                Box::pin(self.configuration_control(Command::Activate {
                    id: pending.operation.operation_id,
                    candidate: Box::new(self.config.clone()),
                    credentials,
                }))
                .await
            }
        }
    }
}
