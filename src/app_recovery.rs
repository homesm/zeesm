use super::*;
use crate::{
    configuration_apply::{Input, Work},
    coordinator_recovery::{Control, Snapshot},
    recovery::{Change, Intent, Outcome},
};
/// Device records an import added: resource ID, IEEE address and network address.
type Added = Vec<(Uuid, String, Option<u16>)>;
/// What an import adds to the inventory: the devices waiting for their interview, the devices
/// a data directory described with their profile resolved, the groups and what was left out.
struct ImportedRecords {
    inventory: Inventory,
    added: Added,
    described: Vec<Discovery>,
    groups: Vec<Uuid>,
    left_out: Value,
    /// Zigbee2MQTT's Home Assistant identities of the added devices, written with them.
    identities: Option<crate::storage::identities::Import>,
}
impl ImportedRecords {
    /// The statements that write the import's identities in the inventory's transaction.
    fn identity_writes(&mut self) -> crate::storage::Extra {
        match self.identities.take() {
            Some(import) => {
                Box::new(move |conn| crate::storage::identities::replace(conn, &import))
            }
            None => Box::new(|_| Ok(())),
        }
    }
}
impl Actor {
    fn recovery_operation(&self, id: Uuid, expected: i64) -> ApiResult<Operation> {
        if self.switching(id) {
            return self.switch_operation(id, expected);
        }
        if self.automatic_start.is_some_and(|a| a.id == id) {
            let op = self.automatic_start_operation(id, expected)?;
            let network = self.backup_network.ok_or_else(ApiError::unavailable)?;
            if !self.automatic_restore_enabled(network)
                || self.inventory.networks[&network].state != "stopped"
            {
                return Err(ApiError::new(
                    409,
                    "recovery_snapshot_changed",
                    "Recovery policy or stopped owner changed.",
                ));
            }
            return Ok(op);
        }
        let op = self.configuration_operation(id)?;
        let policy = self.policy(&op.principal_id)?;
        if op.principal_id == "mqtt" && !self.config.backup.mqtt_recovery {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "MQTT coordinator recovery is disabled.",
            ));
        }
        for scope in ["read", "backup.manage", "network.manage"] {
            policy.require(scope)?;
        }
        let network = op
            .target
            .id
            .parse::<Uuid>()
            .map_err(|_| ApiError::unavailable())?;
        if !matches!(
            op.action.as_str(),
            "network.recover" | crate::coordinator_recovery::IMPORT
        ) || !op.active()
            || !policy.target(&self.inventory, &op.target)
            || self.backup_network != Some(network)
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "Recovery authority or network ownership changed.",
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
                "recovery_snapshot_changed",
                "Network or configuration changed during coordinator recovery.",
            ));
        }
        if DateTime::parse_from_rfc3339(&op.deadline).map_or(true, |d| d <= Utc::now()) {
            return Err(ApiError::new(
                410,
                "operation_expired",
                "Coordinator recovery deadline elapsed.",
            ));
        }
        Ok(op)
    }
    pub(super) fn recovery_config(&self, network: Uuid) -> ApiResult<crate::config::NetworkConfig> {
        self.network_radio(network).ok_or_else(|| {
            ApiError::new(
                409,
                "coordinator_unassigned",
                "Assign the owning coordinator before recovery.",
            )
        })
    }
    pub(super) async fn submit_recovery(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        if principal == "mqtt" && !self.config.backup.mqtt_recovery {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "MQTT coordinator recovery is disabled.",
            ));
        }
        let policy = self.policy(principal)?;
        for scope in ["read", "backup.manage", "network.manage"] {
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
        if n.state != "stopped"
            || self.radios.contains_key(&network)
            || self.network_transitions.contains_key(&network)
        {
            return Err(ApiError::new(
                409,
                "network_stop_required",
                "Stop this network before coordinator recovery.",
            ));
        }
        if n.coordinator_identity.is_none() {
            return Err(ApiError::new(
                409,
                "identity_required",
                "Recovery requires the retained coordinator identity.",
            ));
        }
        if self.migration_blocked.contains(&network) {
            return Err(super::network_runtime::migration_required());
        }
        if !crate::backup_radio::restore_supported(&self.recovery_config(network)?.backend) {
            return Err(ApiError::new(
                422,
                "security_restore_unavailable",
                "This backend does not yet implement complete security restoration.",
            ));
        }
        // The network whose copy the radio holds is checked again when the restore runs; it is
        // loaded now when it was saved to disk, and only within the requester's grants.
        let acceptance = crate::coordinator_recovery::acceptance(&request)?;
        // Another network on the radio is erased through the driver's formation session; a host
        // stack's radio co-processor holds no network of its own.
        if acceptance.erase.is_some() {
            let backend = self.recovery_config(network)?.backend;
            if crate::backup_radio::host_stack(&backend) {
                return Err(ApiError::invalid(
                    "A ZigbeeHostStack radio co-processor holds no network of its own to erase.",
                ));
            }
            if !crate::formation::supported(&backend) {
                return Err(ApiError::new(
                    422,
                    "erase_unavailable",
                    "This radio driver cannot erase the network the radio holds; nothing was written.",
                ));
            }
        }
        if let Some(partner) = acceptance.replace {
            if partner == network || !self.policy(principal)?.network(partner) {
                return Err(ApiError::new(
                    403,
                    "permission_denied",
                    "replace_network names a network outside this request's authority.",
                ));
            }
            if !self.inventory.networks.contains_key(&partner)
                && self.saved_record(partner).await?.is_some()
            {
                self.load_network(partner).await?;
            }
            if !self.inventory.networks.contains_key(&partner) {
                return Err(ApiError::new(
                    404,
                    "not_found",
                    "The network named in replace_network was not found.",
                ));
            }
        }
        if self.configuration_work.is_some() || self.configuration_pending.is_some() {
            return Err(ApiError::new(
                409,
                "management_busy",
                "Another configuration, catalog, backup or recovery operation is active.",
            ));
        }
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
            input: Input::Recovery(acceptance),
        });
        self.configuration_work = Some(op.operation_id);
        self.backup_network = Some(network);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }
    pub(super) async fn recovery_control(&mut self, command: Control) -> ApiResult<Value> {
        match command {
            Control::Snapshot {
                id,
                expected,
                reply,
            } => {
                let mut op = self.recovery_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                let config = self.recovery_config(network)?;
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
                        "Coordinator recovery deadline elapsed.",
                    ));
                }
                let roles = self
                    .inventory
                    .resources
                    .values()
                    .filter(|r| r.network_id == network)
                    .filter_map(|r| {
                        let ieee = crate::recovery::ieee(r.external_ids.ieee()?)?;
                        let node = self.inventory.descriptors.get(&r.id)?.node?;
                        Some((ieee, node.logical_type))
                    })
                    .collect();
                let recorded = self
                    .inventory
                    .resources
                    .values()
                    .filter(|r| {
                        r.network_id == network
                            && r.left_at.is_none()
                            && r.profile_id != crate::profiles::GREEN_POWER_PROFILE
                    })
                    .filter_map(|r| crate::recovery::ieee(r.external_ids.ieee()?))
                    .collect();
                let _ = reply.send(Snapshot {
                    network: n,
                    config,
                    pending: self.restores.get(&network).cloned(),
                    deadline: tokio::time::Instant::now()
                        + std::time::Duration::from_millis(ms as u64),
                    roles,
                    recorded,
                });
                Ok(Value::Null)
            }
            Control::Check { id, expected } => {
                self.recovery_operation(id, expected)?;
                Ok(Value::Null)
            }
            Control::Attempt {
                id,
                expected,
                counters,
                running,
            } => {
                self.recovery_operation(id, expected)?;
                let network = self.backup_network.ok_or_else(ApiError::unavailable)?;
                let intent = self
                    .restores
                    .get(&network)
                    .ok_or_else(ApiError::unavailable)?;
                // Taken before the record is saved, and so before the attempt's first write.
                let attempts = crate::recovery::Attempts::with(
                    intent.attempts.as_ref(),
                    counters,
                    running.then(now),
                );
                self.store
                    .recovery(Change::Attempt {
                        network,
                        operation: intent.operation_id,
                        attempts: attempts.clone(),
                    })
                    .await?;
                if let Some(intent) = self.restores.get_mut(&network) {
                    intent.attempts = Some(attempts);
                }
                Ok(Value::Null)
            }
            Control::Holder {
                id,
                expected,
                identity,
                reply,
            } => {
                self.recovery_operation(id, expected)?;
                let network = self.backup_network.ok_or_else(ApiError::unavailable)?;
                let holds = |n: &Network| {
                    n.id != network
                        && n.coordinator_identity.as_ref().is_some_and(|held| {
                            crate::coordinator_recovery::same_identity(held, &identity)
                        })
                };
                let loaded = self
                    .inventory
                    .networks
                    .values()
                    .find(|n| holds(n))
                    .map(|n| n.id);
                let holder = match loaded {
                    Some(holder) => Some(holder),
                    None => self
                        .saved_records()
                        .await?
                        .iter()
                        .find(|n| holds(n))
                        .map(|n| n.id),
                };
                let _ = reply.send(holder);
                Ok(Value::Null)
            }
            Control::Partner {
                id,
                expected,
                network: partner,
                previous_radio,
                reply,
            } => {
                let op = self.recovery_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                if partner == network || !self.policy(&op.principal_id)?.network(partner) {
                    return Err(ApiError::new(
                        403,
                        "permission_denied",
                        "replace_network names a network outside this request's authority.",
                    ));
                }
                let n = self.inventory.networks.get(&partner).ok_or_else(|| {
                    ApiError::new(
                        404,
                        "not_found",
                        "The network named in replace_network was not found.",
                    )
                })?;
                if n.state != "stopped"
                    || self.radios.contains_key(&partner)
                    || self.network_transitions.contains_key(&partner)
                    || self.restores.contains_key(&partner)
                    || self.creations.contains_key(&partner)
                {
                    return Err(ApiError::new(
                        409,
                        "replace_unsafe",
                        "The network named in replace_network must be stopped, with no unfinished restore or creation; nothing was written.",
                    ));
                }
                let saved = self
                    .config
                    .networks
                    .iter()
                    .find(|c| c.id == network)
                    .ok_or_else(ApiError::unavailable)?;
                let previous = previous_radio.and_then(|radio| {
                    let config = self.config.radio(radio)?.resolved(saved);
                    let running = self.inventory.networks.values().any(|other| {
                        other.coordinator_id == Some(radio)
                            && (other.state != "stopped" || self.radios.contains_key(&other.id))
                    });
                    Some((config, running))
                });
                let _ = reply.send(crate::coordinator_recovery::Partner {
                    network: n.clone(),
                    coordinator: n.coordinator_id,
                    previous,
                });
                Ok(Value::Null)
            }
            Control::Begin {
                id,
                expected,
                source,
                derived,
                target_ieee,
                replaces,
            } => {
                let mut op = self.recovery_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                // Recovery journals a source converted for another radio type, and an import the
                // backup it rewrote; only a switch names a target address of its own.
                if source.network_id != network
                    || derived.as_ref().is_some_and(|d| d.metadata != source)
                    || target_ieee.is_some() && !self.switching(id)
                {
                    return Err(ApiError::invalid("Recovery checkpoint target mismatch."));
                }
                let (config, coordinator) = self.restore_target(network)?;
                let fingerprint = crate::coordinator_recovery::fingerprint(&config, coordinator);
                op.updated_at = now();
                op.progress = Some(Progress {
                    stage: "restoring_and_verifying".into(),
                    completed: 2,
                    total: 3,
                });
                // A restore reviewed again and accepted replaces the unfinished one (its radio
                // holds nothing of it, or its radio settings changed): that restore ends failed,
                // and this one is journaled.
                if let Some(previous) = replaces {
                    let pending = self
                        .restores
                        .get(&network)
                        .ok_or_else(ApiError::unavailable)?;
                    let Some(derived) = derived.filter(|_| pending.operation_id == previous) else {
                        return Err(ApiError::new(
                            409,
                            "restore_target_changed",
                            "The unfinished restore changed before it was replaced.",
                        ));
                    };
                    let mut superseded = self
                        .retained_operation(previous)
                        .await?
                        .ok_or_else(ApiError::unavailable)?;
                    superseded.status = "failed".into();
                    superseded.updated_at = now();
                    superseded.error = Some(json!({"code":"restore_superseded",
                        "message":"This restore was checked again and could not continue as it began, so a new review of it replaced it.",
                        "replaced_by":id}));
                    let intent = Intent {
                        operation_id: id,
                        source,
                        target_coordinator_id: coordinator,
                        target_backend: config.backend,
                        target_fingerprint: fingerprint,
                        created_at: now(),
                        target_coordinator_ieee: None,
                        // The counters the replaced move's attempts spent are in this move's
                        // record: its review raised the record's bound above them.
                        attempts: None,
                    };
                    self.store
                        .recovery(Change::Replace {
                            expected,
                            previous,
                            intent: Box::new(intent.clone()),
                            security: Box::new(derived.security),
                            native: derived.native,
                            operation: Box::new(op.clone()),
                            superseded: Box::new(superseded.clone()),
                        })
                        .await?;
                    self.restores.insert(network, intent);
                    self.operations
                        .insert(superseded.operation_id, superseded.clone());
                    self.emit("operation", superseded.target.clone(), json!(superseded));
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                    return Ok(Value::Null);
                }
                if let Some(pending) = self.restores.get(&network) {
                    if pending.source != source
                        || pending.target_coordinator_id != coordinator
                        || pending.target_backend != config.backend
                        || pending.target_fingerprint != fingerprint
                    {
                        return Err(ApiError::new(
                            409,
                            "restore_target_changed",
                            "The pinned restore source or destination changed.",
                        ));
                    }
                    self.store
                        .operation(op.clone())
                        .await
                        .map_err(|_| ApiError::unavailable())?;
                } else {
                    let intent = Intent {
                        operation_id: id,
                        source,
                        target_coordinator_id: coordinator,
                        target_backend: config.backend,
                        target_fingerprint: fingerprint,
                        created_at: now(),
                        target_coordinator_ieee: target_ieee,
                        attempts: None,
                    };
                    let change = match derived {
                        // A switch journals the source it derived from the saved snapshot.
                        Some(derived) => Change::Begin {
                            expected,
                            intent: Box::new(intent.clone()),
                            security: Box::new(derived.security),
                            native: derived.native,
                            operation: Box::new(op.clone()),
                        },
                        None => Change::BeginSaved {
                            expected,
                            intent: Box::new(intent.clone()),
                            operation: Box::new(op.clone()),
                        },
                    };
                    self.store.recovery(change).await?;
                    self.restores.insert(network, intent);
                }
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                Ok(Value::Null)
            }
            Control::Finish {
                id,
                expected,
                checkpoint,
                incomplete,
                details,
            } => {
                let mut op = self.recovery_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                let intent = self
                    .restores
                    .get(&network)
                    .ok_or_else(ApiError::unavailable)?;
                if checkpoint.metadata.network_id != network {
                    return Err(ApiError::invalid("Recovery result target mismatch."));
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
                n.coordinator_identity = Some(checkpoint.security.identity());
                n.identity_coordinator_id = Some(checkpoint.metadata.coordinator_id);
                n.channel = checkpoint.security.channel;
                n.set_firmware(Some(checkpoint.metadata.firmware.clone()));
                n.state = "stopped".into();
                n.desired_state = if self.automatic_start.is_some_and(|a| a.id == id) {
                    "running"
                } else {
                    "stopped"
                }
                .into();
                n.error = None;
                n.diagnostic = None;
                n.blank_radio = None;
                n.capabilities = None;
                n.progress = None;
                n.lifecycle_operation = None;
                n.close_pairing();
                self.switched(id, n, intent);
                n.revision = (n
                    .revision
                    .parse::<u64>()
                    .map_err(|_| ApiError::unavailable())?
                    .checked_add(1)
                    .ok_or_else(ApiError::unavailable)?)
                .to_string();
                let at = now();
                // Accepted devices the checkpoint could not restore completely make the restore
                // partial: everything else is verified by readback.
                let mut result = json!({"network_id":network,"state":"stopped","security_state_verified":incomplete.is_empty(),"restored_operation_id":intent.operation_id});
                if !incomplete.is_empty() {
                    result["incomplete_devices"] = json!(incomplete);
                }
                // An accepted restore onto other coordinator firmware.
                if intent.source.firmware != checkpoint.metadata.firmware {
                    let label = |raw: &str| {
                        crate::firmware_label::label(raw).unwrap_or_else(|| raw.to_owned())
                    };
                    result["firmware_change"] = json!({"from":intent.source.firmware,"to":checkpoint.metadata.firmware,"from_label":label(&intent.source.firmware),"to_label":label(&checkpoint.metadata.firmware)});
                }
                // A move to another radio, an address written or an import report.
                if let Value::Object(details) = details {
                    for (key, value) in details {
                        result[key] = value;
                    }
                }
                for receipt in [&mut original, &mut op] {
                    receipt.status = "succeeded".into();
                    receipt.updated_at = at.clone();
                    receipt.error = None;
                    receipt.result = Some(result.clone());
                    receipt.progress = Some(Progress {
                        stage: "recovered".into(),
                        completed: 3,
                        total: 3,
                    });
                    receipt.evidence.push(json!({"kind":"coordinator_security_readback","at":at,"source":checkpoint.metadata.backend,"reconciled_by":id}));
                    receipt.evidence.push(json!({"kind":"durable_local_commit","at":at,"source":"coordinator_recovery"}));
                    // A switch still erases and starts a radio: only its completion is terminal,
                    // so a poller never sees two different final results.
                    if receipt.operation_id == id && self.switching(id) {
                        receipt.status = "running".into();
                        receipt.result = None;
                    }
                }
                let separate = original.operation_id != id;
                let Outcome::Finished(saved) = self
                    .store
                    .recovery(Change::Finish {
                        operation: Box::new(original.clone()),
                        reconciliation: separate.then(|| Box::new(op.clone())),
                        checkpoint,
                        inventory: Box::new(inventory),
                    })
                    .await?
                else {
                    return Err(ApiError::unavailable());
                };
                self.inventory = *saved;
                self.restores.remove(&network);
                if self.automatic_start.is_none_or(|a| a.id != id) && !self.switching(id) {
                    self.configuration_work = None;
                    self.backup_network = None;
                }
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
            Control::Moved {
                id,
                expected,
                checkpoint,
                radio,
            } => {
                let mut op = self.recovery_operation(id, expected)?;
                let network = self.backup_network.unwrap();
                if self.restores.contains_key(&network)
                    || checkpoint.metadata.network_id != network
                    || !checkpoint.matches_network(&self.inventory.networks[&network])
                {
                    return Err(ApiError::new(
                        409,
                        "recovery_snapshot_changed",
                        "Network changed while it moved to another radio.",
                    ));
                }
                let at = now();
                op.status = "succeeded".into();
                op.updated_at = at.clone();
                op.error = None;
                op.progress = Some(Progress {
                    stage: "moved".into(),
                    completed: 3,
                    total: 3,
                });
                op.result = Some(
                    json!({"network_id":network,"state":"stopped","security_state_verified":true,"radio_adopted":radio}),
                );
                op.evidence.push(json!({"kind":"coordinator_security_readback","at":at,"source":checkpoint.metadata.backend}));
                op.evidence.push(
                    json!({"kind":"durable_local_commit","at":at,"source":"coordinator_move"}),
                );
                let firmware = checkpoint.metadata.firmware.clone();
                // The stopped record read back after the move is the network's checkpoint.
                self.store
                    .recovery(Change::Snapshot {
                        expected,
                        value: checkpoint,
                        operation: Box::new(op.clone()),
                    })
                    .await?;
                // The radio the network refused at its last start now serves it.
                let mut inventory = self.inventory.clone();
                let n = inventory
                    .networks
                    .get_mut(&network)
                    .ok_or_else(ApiError::unavailable)?;
                if n.diagnostic == Some(CoordinatorDiagnostic::IdentityMismatch) {
                    n.diagnostic = None;
                    n.error = None;
                }
                n.set_firmware(Some(firmware));
                n.revision = (n
                    .revision
                    .parse::<u64>()
                    .map_err(|_| ApiError::unavailable())?
                    .checked_add(1)
                    .ok_or_else(ApiError::unavailable)?)
                .to_string();
                self.inventory = self
                    .store
                    .commit_inventory(vec![], inventory)
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                self.configuration_work = None;
                self.backup_network = None;
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                self.emit_network(network);
                Ok(Value::Null)
            }
            Control::Prepare {
                id,
                expected,
                identity,
                channel,
                devices,
                records,
            } => {
                self.recovery_operation(id, expected)?;
                let network = self.backup_network.ok_or_else(ApiError::unavailable)?;
                let (_, coordinator) = self.restore_target(network)?;
                let mut imported = self
                    .imported_records(
                        id,
                        network,
                        (&identity, channel, coordinator),
                        &devices,
                        records.as_deref(),
                    )
                    .await?;
                let inventory = std::mem::take(&mut imported.inventory);
                let identities = imported.identity_writes();
                self.inventory = self
                    .store
                    .commit_inventory_with(vec![], inventory, identities)
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                let left_out = self.imported_published(network, imported);
                Ok(json!({"left_out": left_out}))
            }
            Control::Adopted {
                id,
                expected,
                identity,
                devices,
                records,
                checkpoint,
                details,
            } => {
                let mut op = self.recovery_operation(id, expected)?;
                let network = self.backup_network.ok_or_else(ApiError::unavailable)?;
                if checkpoint.metadata.network_id != network
                    || checkpoint.security.identity() != identity
                {
                    return Err(ApiError::invalid("Imported coordinator target mismatch."));
                }
                let mut imported = self
                    .imported_records(
                        id,
                        network,
                        (
                            &identity,
                            checkpoint.security.channel,
                            checkpoint.metadata.coordinator_id,
                        ),
                        &devices,
                        records.as_deref(),
                    )
                    .await?;
                let mut inventory = std::mem::take(&mut imported.inventory);
                if let Some(n) = inventory.networks.get_mut(&network) {
                    n.set_firmware(Some(checkpoint.metadata.firmware.clone()));
                }
                let identities = imported.identity_writes();
                self.inventory = self
                    .store
                    .commit_inventory_with(vec![], inventory, identities)
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                let left_out = self.imported_published(network, imported);
                let restorable = checkpoint.metadata.restorable;
                // The capture of the radio this network runs on becomes its checkpoint.
                self.store
                    .recovery(Change::Checkpoint {
                        expected,
                        value: checkpoint,
                    })
                    .await?;
                let at = now();
                let mut result = json!({"network_id":network,"state":"stopped","coordinator_checkpoint_restorable":restorable});
                if let Value::Object(details) = details {
                    for (key, value) in details {
                        result[key] = value;
                    }
                }
                if !left_out.is_null() {
                    result["records_left_out"] = left_out;
                }
                op.status = "succeeded".into();
                op.updated_at = at.clone();
                op.error = None;
                op.result = Some(result);
                op.progress = Some(Progress {
                    stage: "imported".into(),
                    completed: 3,
                    total: 3,
                });
                op.evidence.push(json!({"kind":"coordinator_security_readback","at":at,"source":"coordinator_import"}));
                op.evidence.push(
                    json!({"kind":"durable_local_commit","at":at,"source":"coordinator_import"}),
                );
                self.store
                    .operation(op.clone())
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                self.configuration_work = None;
                self.backup_network = None;
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                self.emit_network(network);
                Ok(Value::Null)
            }
            Control::Checked {
                id,
                expected,
                result,
            } => {
                let mut op = self.recovery_operation(id, expected)?;
                op.status = "succeeded".into();
                op.updated_at = now();
                op.error = None;
                op.result = Some(result);
                op.progress = Some(Progress {
                    stage: "checked".into(),
                    completed: 3,
                    total: 3,
                });
                self.store
                    .operation(op.clone())
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                self.configuration_work = None;
                self.backup_network = None;
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                Ok(Value::Null)
            }
            Control::Release { id, error } => {
                // Only this executor's current recovery releases, and only the intent it
                // journaled itself; its authority may have lapsed, since nothing was written.
                let network = self.backup_network.ok_or_else(ApiError::unavailable)?;
                let mut op = self
                    .operations
                    .get(&id)
                    .filter(|op| {
                        self.configuration_work == Some(id)
                            && !self.switching(id)
                            && op.active()
                            && op.action == "network.recover"
                    })
                    .cloned()
                    .ok_or_else(|| {
                        ApiError::new(
                            409,
                            "recovery_snapshot_changed",
                            "The recovery is no longer this network's current work.",
                        )
                    })?;
                if self
                    .restores
                    .get(&network)
                    .is_none_or(|intent| intent.operation_id != id)
                {
                    return Err(ApiError::new(
                        409,
                        "restore_target_changed",
                        "The pinned restore belongs to another recovery.",
                    ));
                }
                op.status = "failed".into();
                op.updated_at = now();
                op.error = Some(error);
                self.store
                    .recovery(Change::Release {
                        operation: Box::new(op.clone()),
                    })
                    .await?;
                self.restores.remove(&network);
                self.operations.insert(id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
                self.emit_network(network);
                Ok(Value::Null)
            }
        }
    }
    /// The network takes an imported backup's coordinator identity, and every device the backup
    /// or data directory names gets a record: described by the data directory's interview,
    /// with its profile resolved, its name and its reporting, or otherwise waiting for its
    /// interview. The data directory's groups follow with their members' components. The
    /// network must still have neither identity nor devices.
    async fn imported_records(
        &self,
        operation: Uuid,
        network: Uuid,
        (identity, channel, coordinator): (&CoordinatorIdentity, u8, Uuid),
        devices: &[(String, Option<u16>)],
        records: Option<&crate::z2m_import::Records>,
    ) -> ApiResult<ImportedRecords> {
        if self
            .inventory
            .networks
            .get(&network)
            .is_none_or(|n| n.coordinator_identity.is_some())
            || self
                .inventory
                .resources_with_removed()
                .any(|r| r.network_id == network)
        {
            return Err(ApiError::new(
                409,
                "network_in_use",
                "Import into a network that has no coordinator identity or devices.",
            ));
        }
        if self.inventory.resources.len() + devices.len() > self.config.device_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "The backup's devices exceed this gateway's device limit.",
            ));
        }
        let mut inventory = self.inventory.clone();
        let n = inventory
            .networks
            .get_mut(&network)
            .ok_or_else(ApiError::unavailable)?;
        n.coordinator_identity = Some(identity.clone());
        n.identity_coordinator_id = Some(coordinator);
        n.channel = channel;
        n.blank_radio = None;
        if n.diagnostic == Some(CoordinatorDiagnostic::BlankRadio) {
            n.diagnostic = None;
        }
        n.error = None;
        n.revision = (n
            .revision
            .parse::<u64>()
            .map_err(|_| ApiError::unavailable())?
            .checked_add(1)
            .ok_or_else(ApiError::unavailable)?)
        .to_string();
        let mut added: Added = vec![];
        let mut described = vec![];
        for (ieee, nwk) in devices {
            if ieee.eq_ignore_ascii_case(&identity.coordinator_ieee)
                || added
                    .iter()
                    .any(|(_, known, _)| known.eq_ignore_ascii_case(ieee))
            {
                continue;
            }
            let ieee = ieee.to_ascii_lowercase();
            let record = records.and_then(|r| r.devices.iter().find(|d| d.ieee == ieee));
            let mut resource = match record.and_then(|r| r.descriptor.clone()) {
                // Described as zeesm's own interview would: the profile resolves now, and the
                // device is unavailable until a frame proves it reachable.
                Some(description) => {
                    let mut discovery = self
                        .prepare_discovery(
                            network,
                            radio::Descriptor::from(description),
                            false,
                            None,
                        )
                        .await?;
                    discovery.resource.availability = "unavailable".into();
                    let resource = discovery.resource.clone();
                    described.push(discovery);
                    resource
                }
                None => {
                    let id = Uuid::new_v4();
                    Resource {
                        id,
                        network_id: network,
                        revision: "1".into(),
                        name: radio::UNIDENTIFIED_MODEL.into(),
                        ha_exposure: HaExposure::default(),
                        external_ids: crate::model::ExternalIds::zigbee(network, &ieee),
                        components: vec![],
                        // Unavailable until a frame proves the device reachable.
                        availability: "unavailable".into(),
                        manufacturer: radio::UNKNOWN_MANUFACTURER.into(),
                        model: radio::UNIDENTIFIED_MODEL.into(),
                        profile_id: "unresolved".into(),
                        interview: InterviewStatus::Failed,
                        custom_name: false,
                        left_at: None,
                        availability_settings: None,
                        joined_at: None,
                    }
                }
            };
            if let Some(name) = record.and_then(|r| r.name.clone()) {
                resource.name = name;
                resource.custom_name = true;
            }
            if let Some(discovery) = described
                .last_mut()
                .filter(|d| d.resource.id == resource.id)
            {
                discovery.resource = resource.clone();
                inventory
                    .descriptors
                    .insert(resource.id, discovery.descriptor.clone());
            }
            if let Some(r) = record.filter(|r| !r.reportings.is_empty()) {
                inventory
                    .reportings
                    .insert(resource.id, r.reportings.clone());
            }
            added.push((resource.id, ieee, *nwk));
            inventory.resources.insert(resource.id, resource);
        }
        // Profiles of every described device fit the shared working set together.
        let plans = described
            .iter()
            .filter_map(|d| d.plan.as_ref())
            .collect::<Vec<_>>();
        self.plans_fit(&plans)?;
        let mut groups = vec![];
        let mut members_left_out = 0;
        let mut groups_left_out = vec![];
        for g in records.into_iter().flat_map(|r| &r.groups) {
            if inventory.groups.len() + inventory.removed_groups.len() >= crate::groups::QUOTA {
                groups_left_out.push(g.id);
                continue;
            }
            let mut members = vec![];
            for (ieee, endpoint) in &g.members {
                let component = added
                    .iter()
                    .find(|(_, known, _)| known == ieee)
                    .and_then(|(id, _, _)| inventory.resources.get(id))
                    .and_then(|r| crate::groups::endpoint_component(r, *endpoint))
                    .map(|c| c.id);
                match component {
                    Some(c) if members.len() < 32 && !members.contains(&c) => members.push(c),
                    Some(c) if members.contains(&c) => {}
                    _ => members_left_out += 1,
                }
            }
            let id = Uuid::new_v4();
            // The devices hold their memberships; none is confirmed until a device reads
            // back, as after an archive restore.
            inventory.groups.insert(
                id,
                Group {
                    id,
                    network_id: network,
                    name: g.name.clone(),
                    revision: "1".into(),
                    zigbee_group_id: g.id,
                    members,
                    pending_removals: vec![],
                    confirmed_members: vec![],
                    observed_revision: None,
                    status: "unknown".into(),
                    outcomes: vec![],
                    left_on_devices: vec![],
                    controller: None,
                },
            );
            groups.push(id);
        }
        let left_out = if records.is_some() {
            json!({"group_members":members_left_out,"groups":groups_left_out})
        } else {
            Value::Null
        };
        // Zigbee2MQTT's Home Assistant identities of every device brought over, so discovery
        // keeps the entities Home Assistant already has for them.
        let identities = match records.and_then(|r| r.discovery.as_ref()) {
            Some(d) => {
                let rows = added
                    .iter()
                    .map(|(_, ieee, _)| crate::storage::identities::Row {
                        ieee: ieee.clone(),
                        key: crate::identity_map::BASE_TOPIC.into(),
                        value: d.base_topic.clone(),
                    })
                    .collect::<Vec<_>>();
                let stored = self
                    .store
                    .identity_rows()
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                if stored + rows.len() as i64 > crate::storage::identities::ROWS {
                    return Err(ApiError::new(
                        429,
                        "resource_limit",
                        "The gateway's external identity records are full.",
                    ));
                }
                Some(crate::storage::identities::Import {
                    network,
                    source: crate::storage::identities::Source::Zigbee2mqtt,
                    provenance: json!({"input":d.input,"files":d.files,"devices":rows.len(),
                        "imported_at":now(),"operation_id":operation}),
                    rows,
                })
            }
            None => None,
        };
        Ok(ImportedRecords {
            inventory,
            added,
            described,
            groups,
            left_out,
            identities,
        })
    }
    /// Indexes and announces the records an import added; returns what it left out.
    fn imported_published(&mut self, network: Uuid, imported: ImportedRecords) -> Value {
        let described = imported
            .described
            .iter()
            .map(|d| d.resource.id)
            .collect::<std::collections::BTreeSet<_>>();
        for (id, ieee, nwk) in &imported.added {
            self.radio_index.insert((network, ieee.clone()), *id);
            if let Some(address) = nwk
                && !described.contains(id)
            {
                self.interview_addresses.insert(*id, *address);
            }
            if !described.contains(id)
                && let Some(resource) = self.inventory.resources.get(id)
            {
                let value = json!(resource);
                self.emit(
                    "resource.upsert",
                    Target {
                        kind: "resource".into(),
                        id: id.to_string(),
                    },
                    value,
                );
            }
        }
        for discovery in imported.described {
            self.emit_discovery(discovery, vec![]);
        }
        for group in imported.groups {
            self.emit_group(group);
        }
        self.emit_network(network);
        imported.left_out
    }
}
