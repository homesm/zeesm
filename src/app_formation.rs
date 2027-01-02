use super::*;
use crate::{
    configuration_apply::{Input, Work},
    formation::{Change, Control, Outcome, Snapshot},
};
impl Actor {
    fn formation_operation(&self, id: Uuid, expected: i64) -> ApiResult<Operation> {
        let op = self.configuration_operation(id)?;
        let policy = self.policy(&op.principal_id)?;
        for scope in ["read", "network.manage"] {
            policy.require(scope)?;
        }
        if op.action == crate::formation::RESET {
            policy.require("backup.manage")?;
        }
        let network = op
            .target
            .id
            .parse::<Uuid>()
            .map_err(|_| ApiError::unavailable())?;
        if !crate::formation::ACTIONS.contains(&op.action.as_str())
            || !op.active()
            || !policy.target(&self.inventory, &op.target)
            || self.backup_network != Some(network)
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "Creation authority or network ownership changed.",
            ));
        }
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
                "creation_snapshot_changed",
                "Network or configuration changed during network creation.",
            ));
        }
        if DateTime::parse_from_rfc3339(&op.deadline).map_or(true, |d| d <= Utc::now()) {
            return Err(ApiError::new(
                410,
                "operation_expired",
                "Network creation deadline elapsed.",
            ));
        }
        Ok(op)
    }
    fn formation_config(&self, network: Uuid) -> ApiResult<crate::config::NetworkConfig> {
        self.network_radio(network).ok_or_else(|| {
            ApiError::new(
                409,
                "coordinator_unassigned",
                "Assign a coordinator before network creation.",
            )
        })
    }
    pub(super) async fn submit_formation(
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
        if request.action == crate::formation::RESET {
            policy.require("backup.manage")?;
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
                "Stop this network before network creation.",
            ));
        }
        // A reset starts the network this record holds over: the coordinator may hold only
        // that network, which it erases, and the fresh network replaces it.
        let reset = request.action == crate::formation::RESET;
        let channel = n.channel;
        if reset {
            if self.creations.contains_key(&network) {
                return Err(ApiError::new(
                    409,
                    "creation_unresolved",
                    "Resume the unfinished network creation with network.create before resetting this network.",
                ));
            }
            if n.coordinator_identity.is_none() {
                return Err(ApiError::new(
                    409,
                    "identity_required",
                    "This network holds no Zigbee network to reset; create one with network.create.",
                ));
            }
            if n.on_backup.is_some() {
                return Err(ApiError::new(
                    409,
                    "network_on_backup",
                    "Move the network back to its main radio before resetting it.",
                ));
            }
        }
        // replace_network gives up the network's old identity for a fresh one; the
        // radio must still prove blank before anything changes. A fresh network also ends an
        // unresolved restore of the old one: its keys and counters no longer matter.
        let replace = reset || request.arguments["replace_network"] == true;
        if !replace
            && (self.restores.contains_key(&network)
                || n.coordinator_identity.is_some()
                || self
                    .inventory
                    .resources
                    .values()
                    .any(|r| r.network_id == network)
                || self
                    .inventory
                    .removed_resources
                    .values()
                    .any(|r| r.resource.network_id == network)
                || self
                    .inventory
                    .groups
                    .values()
                    .any(|r| r.network_id == network))
        {
            return Err(ApiError::new(
                409,
                "network_already_owned",
                "Creation requires an unowned network without retained devices or groups; a network whose radio is blank can start fresh with replace_network.",
            ));
        }
        if !crate::formation::supported(&self.formation_config(network)?.backend) {
            return Err(ApiError::new(
                422,
                "formation_unavailable",
                "This backend does not implement network creation.",
            ));
        }
        if self.configuration_work.is_some() || self.configuration_pending.is_some() {
            return Err(ApiError::new(
                409,
                "management_busy",
                "Another configuration, catalog, backup or recovery operation is active.",
            ));
        }
        // A reset keeps the network's channel unless the request names another one.
        let mut arguments = request.arguments.clone();
        if reset {
            if arguments.get("channel").is_none() {
                arguments["channel"] = json!(channel);
            }
            arguments["replace_network"] = json!(true);
        }
        let options: crate::formation::Options = serde_json::from_value(arguments)
            .map_err(|_| ApiError::invalid("Invalid network creation options."))?;
        options
            .validate()
            .map_err(|_| ApiError::invalid("Invalid network creation options."))?;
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
                total: 3,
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
            input: if reset {
                Input::Reset(options)
            } else {
                Input::Formation(options)
            },
        });
        self.configuration_work = Some(op.operation_id);
        self.backup_network = Some(network);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }
    pub(super) async fn formation_control(&mut self, command: Control) -> ApiResult<Value> {
        match command {
            Control::Snapshot {
                id,
                expected,
                reply,
            } => {
                let mut op = self.formation_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                let config = self.formation_config(network)?;
                let n = self.inventory.networks[&network].clone();
                op.status = "running".into();
                op.updated_at = now();
                op.progress = Some(Progress {
                    stage: "inspecting_coordinator".into(),
                    completed: 1,
                    total: 3,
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
                        "Network creation deadline elapsed.",
                    ));
                }
                let _ = reply.send(Snapshot {
                    network: n,
                    config,
                    pending: self.creations.get(&network).cloned(),
                    deadline: tokio::time::Instant::now()
                        + std::time::Duration::from_millis(ms as u64),
                });
                Ok(Value::Null)
            }
            Control::Check { id, expected } => {
                self.formation_operation(id, expected)?;
                Ok(Value::Null)
            }
            Control::Begin {
                id,
                expected,
                record,
                replace,
                reset,
                reply,
            } => {
                self.formation_operation(id, expected)?;
                if replace {
                    self.abandon_network(self.backup_network.unwrap(), reset.is_some())
                        .await?;
                }
                let mut op = self.formation_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                let config = self.formation_config(network)?;
                let coordinator = self.inventory.networks[&network]
                    .coordinator_id
                    .ok_or_else(ApiError::unavailable)?;
                if self.creations.contains_key(&network)
                    || record.intent.network_id != network
                    || record.intent.operation_id != id
                    || record.intent.coordinator_id != coordinator
                    || record.intent.backend != config.backend
                    || record.intent.completed
                    || record.intent.fingerprint
                        != crate::coordinator_recovery::fingerprint(&config, coordinator)
                {
                    return Err(ApiError::invalid("Creation plan target changed."));
                }
                op.updated_at = now();
                op.progress = Some(Progress {
                    stage: "forming_and_verifying".into(),
                    completed: 2,
                    total: 3,
                });
                let mut result = json!({"creation":{"channel":record.plan.channel,"pan_id":record.plan.pan_id,"extended_pan_id":record.plan.extended_pan_id.external()}});
                if let Some(erased) = reset {
                    result["radio_erased"] = json!(erased);
                }
                op.result = Some(result);
                let intent = record.intent.clone();
                // A fresh network replaces the old one whose restore is unresolved: that restore
                // ends with the plan's pinning, before the radio is written.
                let ends_restore = match self.restores.get(&network).map(|r| r.operation_id) {
                    Some(previous) => {
                        let mut ended = self
                            .retained_operation(previous)
                            .await?
                            .ok_or_else(ApiError::unavailable)?;
                        ended.status = "failed".into();
                        ended.updated_at = now();
                        ended.error = Some(json!({"code":"restore_superseded",
                            "message":"A fresh network replaced the network this restore was writing, so the restore ended.",
                            "replaced_by":id}));
                        Some(Box::new(ended))
                    }
                    None => None,
                };
                let Outcome::Record(Some(record)) = self
                    .store
                    .formation(Change::Begin {
                        expected,
                        record,
                        operation: Box::new(op.clone()),
                        ends_restore: ends_restore.clone(),
                    })
                    .await?
                else {
                    return Err(ApiError::unavailable());
                };
                if let Some(ended) = ends_restore {
                    self.restores.remove(&network);
                    self.operations.insert(ended.operation_id, (*ended).clone());
                    self.emit("operation", ended.target.clone(), json!(ended));
                }
                self.creations.insert(network, intent);
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                let _ = reply.send(record);
                Ok(Value::Null)
            }
            Control::Finish { id, expected } => {
                let mut op = self.formation_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                let intent = self
                    .creations
                    .get(&network)
                    .ok_or_else(ApiError::unavailable)?;
                let Outcome::Record(Some(record)) =
                    self.store.formation(Change::Read(network)).await?
                else {
                    return Err(ApiError::unavailable());
                };
                if record.intent.sha256 != intent.sha256
                    || record.intent.operation_id != intent.operation_id
                    || record.intent.completed
                {
                    return Err(ApiError::unavailable());
                }
                let mut original = if intent.operation_id == id {
                    op.clone()
                } else {
                    self.retained_operation(intent.operation_id)
                        .await?
                        .ok_or_else(ApiError::unavailable)?
                };
                let mut inventory = self.inventory.clone();
                let n = inventory.networks.get_mut(&network).unwrap();
                n.coordinator_identity = Some(record.identity());
                n.identity_coordinator_id = Some(record.intent.coordinator_id);
                n.channel = record.plan.channel;
                n.set_firmware(Some(record.intent.firmware.clone()));
                n.state = "stopped".into();
                n.desired_state = "stopped".into();
                n.error = None;
                n.diagnostic = None;
                n.blank_radio = None;
                n.capabilities = None;
                n.progress = None;
                n.lifecycle_operation = None;
                n.close_pairing();
                n.revision = (n
                    .revision
                    .parse::<u64>()
                    .map_err(|_| ApiError::unavailable())?
                    .checked_add(1)
                    .ok_or_else(ApiError::unavailable)?)
                .to_string();
                let at = now();
                // Devices of a replaced network pair again; their records wait for them.
                let left = inventory
                    .resources
                    .values()
                    .filter(|r| r.network_id == network && r.left_at.is_some())
                    .count();
                let mut result = json!({"network_id":network,"state":"stopped","security_state_verified":crate::formation::key_readback(&record.intent.backend),"created_operation_id":intent.operation_id,"devices_to_pair_again":left});
                // A reset erased the old network from the coordinator, or found it blank, and
                // deleted the private coordinator snapshots when it pinned the new plan.
                if original.action == crate::formation::RESET {
                    let erased = original
                        .result
                        .as_ref()
                        .and_then(|r| r["radio_erased"].as_bool())
                        .ok_or_else(ApiError::unavailable)?;
                    result["radio_erased"] = json!(erased);
                    result["private_snapshots_deleted"] = json!(true);
                }
                for receipt in [&mut original, &mut op] {
                    receipt.status = "succeeded".into();
                    receipt.updated_at = at.clone();
                    receipt.error = None;
                    receipt.result = Some(result.clone());
                    receipt.progress = Some(Progress {
                        stage: "created".into(),
                        completed: 3,
                        total: 3,
                    });
                    receipt.evidence.push(json!({"kind":"coordinator_formation_readback","at":at,"source":record.intent.backend,"reconciled_by":id}));
                    receipt.evidence.push(
                        json!({"kind":"durable_local_commit","at":at,"source":"network_creation"}),
                    );
                }
                let separate = original.operation_id != id;
                let Outcome::Finished(saved) = self
                    .store
                    .formation(Change::Finish {
                        operation: Box::new(original.clone()),
                        reconciliation: separate.then(|| Box::new(op.clone())),
                        network,
                        inventory: Box::new(inventory),
                    })
                    .await?
                else {
                    return Err(ApiError::unavailable());
                };
                self.inventory = *saved;
                self.creations.remove(&network);
                self.configuration_work = None;
                self.backup_network = None;
                self.operations
                    .insert(original.operation_id, original.clone());
                self.emit("operation", original.target.clone(), json!(original));
                if separate {
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
                self.emit_network(network);
                Ok(Value::Null)
            }
        }
    }
    /// A fresh network replaces this record's old one: its coordinator identity is given up;
    /// devices keep their records, marked as left, so pairing them again offers to reuse them;
    /// what lived on the old network's devices ends: bindings and scenes are removed and groups
    /// lose their members. Backups and the old checkpoint stay, except for a reset (`discard`),
    /// whose plan deletes the private coordinator snapshots, so the security state they reported
    /// goes too. Runs only once the radio proved blank, right before the new plan is pinned.
    async fn abandon_network(&mut self, network: Uuid, discard: bool) -> ApiResult<()> {
        let at = now();
        let next = |revision: &mut String| {
            *revision = (revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        };
        let mut inventory = self.inventory.clone();
        let n = inventory
            .networks
            .get_mut(&network)
            .ok_or_else(ApiError::unavailable)?;
        n.coordinator_identity = None;
        n.identity_coordinator_id = None;
        n.blank_radio = None;
        n.key_table = None;
        if discard {
            n.security = None;
            self.closing_counters.remove(&network);
        }
        n.error = None;
        if n.diagnostic == Some(CoordinatorDiagnostic::BlankRadio) {
            n.diagnostic = None;
        }
        next(&mut n.revision);
        let mut devices = vec![];
        for r in inventory
            .resources
            .values_mut_where(|r| r.network_id == network)
        {
            r.left_at.get_or_insert_with(|| at.clone());
            r.availability = "unavailable".into();
            next(&mut r.revision);
            devices.push(r.id);
        }
        for b in inventory
            .bindings
            .values_mut_where(|b| b.network_id == network && b.status != "removed")
        {
            b.status = "removed".into();
            b.removed_at = Some(at.clone());
            next(&mut b.revision);
        }
        for s in inventory
            .scenes
            .values_mut_where(|s| s.network_id == network && s.status != "removed")
        {
            s.status = "removed".into();
            s.removed_at = Some(at.clone());
            next(&mut s.revision);
        }
        for g in inventory
            .groups
            .values_mut_where(|g| g.network_id == network)
        {
            g.members.clear();
            g.confirmed_members.clear();
            g.pending_removals.clear();
            g.observed_revision = None;
            next(&mut g.revision);
        }
        self.inventory = self
            .store
            .commit_inventory(vec![], inventory)
            .await
            .map_err(|_| ApiError::unavailable())?;
        for id in devices {
            self.interview_addresses.remove(&id);
            let value = json!(self.inventory.resources[&id]);
            self.emit(
                "resource.upsert",
                Target {
                    kind: "resource".into(),
                    id: id.to_string(),
                },
                value,
            );
        }
        self.publish_network_operations(network, vec![]);
        Ok(())
    }
}
