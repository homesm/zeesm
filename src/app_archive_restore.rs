//! `backup.restore`: restore an uploaded encrypted gateway archive into a stopped, empty,
//! configured network of the running daemon, or, with `replace_records`,
//! back into the same network whose records it then replaces (a radio found blank). The archive is decrypted with the
//! administrator-provisioned identity file on the blocking pool; the key never travels
//! through the API. Records and the coordinator checkpoint follow the offline restore rules.
use super::*;

/// Live restores pause the application actor while the archive validates; keep it short.
const ARCHIVE_BYTES: u64 = 32 * 1024 * 1024;

impl Actor {
    pub(super) async fn submit_archive_restore(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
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
                "Stop this network before restoring an archive into it.",
            ));
        }
        // The same network's own archive may replace its records; another network's may not.
        let replace = request.arguments["replace_records"] == true;
        if self.restores.contains_key(&network) || self.creations.contains_key(&network) {
            return Err(ApiError::new(
                409,
                "restore_unresolved",
                "Resolve the network's unfinished restore or creation first.",
            ));
        }
        let in_use = !replace
            && (n.coordinator_identity.is_some()
                || self
                    .inventory
                    .resources_with_removed()
                    .any(|r| r.network_id == network)
                || self
                    .inventory
                    .groups
                    .values()
                    .any(|g| g.network_id == network)
                || self
                    .inventory
                    .bindings
                    .values()
                    .any(|b| b.network_id == network)
                || self
                    .inventory
                    .scenes
                    .values()
                    .any(|s| s.network_id == network));
        if in_use {
            return Err(ApiError::new(
                409,
                "network_in_use",
                "Restore into a configured network that has no coordinator identity, devices or dependent records.",
            ));
        }
        if self.configuration_work.is_some() || self.configuration_pending.is_some() {
            return Err(ApiError::new(
                409,
                "management_busy",
                "Another configuration, catalog, backup or recovery operation is active.",
            ));
        }
        let identity = self
            .config
            .backup
            .restore_identity_file
            .clone()
            .ok_or_else(|| {
                ApiError::new(
                    422,
                    "restore_identity_unconfigured",
                    "Configure backup.restore_identity_file with the archive's private age identity.",
                )
            })?;
        let config = self.recovery_config(network)?;
        let artifact_id = request.arguments["artifact_id"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or_else(|| ApiError::invalid("artifact_id"))?;
        let metadata = self
            .artifacts
            .store
            .artifact(crate::artifacts::Request::Get(artifact_id))
            .await?
            .filter(|m| {
                m.ready
                    && m.kind == crate::artifacts::Kind::BackupImport
                    && (policy.admin || m.principal == principal)
                    && m.expires_at > Utc::now().timestamp()
            })
            .ok_or_else(|| ApiError::new(404, "not_found", "Backup archive not found."))?;
        if metadata.length > ARCHIVE_BYTES {
            return Err(ApiError::new(
                422,
                "archive_too_large",
                "Restore archives through the API are limited to 32 MiB; use zeesm backup restore offline.",
            ));
        }
        let source_retired = request.arguments["source_retired"] == true;
        let check_only = request.arguments["check_only"] == true;
        let lease = self.artifacts.lease(artifact_id)?;
        let created = now();
        let mut op = Operation {
            progress: Some(Progress {
                stage: "validating_archive".into(),
                completed: 0,
                total: 2,
            }),
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "running".into(),
            created_at: created.clone(),
            updated_at: created,
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            evidence: vec![],
            outcomes: vec![],
            result: None,
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .operation(op.clone())
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        let path = self.artifacts.path(artifact_id);
        let validated = tokio::task::spawn_blocking(move || {
            crate::backup_bundle::validate_file(&path, &identity)
        })
        .await;
        drop(lease);
        let outcome = match validated {
            Ok(Ok(bundle)) => {
                self.apply_archive(
                    network,
                    &config,
                    bundle,
                    (source_retired, replace, check_only),
                )
                .await
            }
            Ok(Err(error)) => Err(ApiError::new(
                422,
                "archive_invalid",
                format!("Archive validation failed: {error}"),
            )),
            Err(_) => Err(ApiError::unavailable()),
        };
        op.updated_at = now();
        match outcome {
            Ok(result) => {
                op.status = "succeeded".into();
                op.progress = Some(Progress {
                    stage: if check_only { "checked" } else { "complete" }.into(),
                    completed: 2,
                    total: 2,
                });
                // A check changes nothing.
                if !check_only {
                    op.evidence
                        .push(json!({"kind":"durable_local_commit","at":now(),"source":"archive"}));
                }
                op.result = Some(result);
            }
            Err(error) => {
                op.status = "failed".into();
                op.progress = Some(Progress {
                    stage: "not_applied".into(),
                    completed: 0,
                    total: 2,
                });
                op.error = Some(error.operation_error());
            }
        }
        self.store
            .operation(op.clone())
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }

    /// The destination checks of an archive restore, reported whether or not they pass:
    /// network and radio type, capacity and record ownership, the installed catalog against
    /// the profiles the archive assigns explicitly, and whether the coordinator state can
    /// rebuild a radio.
    fn archive_preflight(
        &self,
        (network, config): (Uuid, &crate::config::NetworkConfig),
        manifest: &crate::backup_archive::Manifest,
        archived: &Inventory,
        report: &Value,
        (source_retired, replace, bounded): (bool, bool, bool),
    ) -> (Value, Vec<String>) {
        let known: std::collections::BTreeSet<&str> =
            self.catalog.summaries().map(|(id, _, _)| id).collect();
        let mut missing: Vec<String> = archived
            .profile_assignments
            .values()
            .filter(|p| !known.contains(p.as_str()))
            .cloned()
            .collect();
        missing.sort();
        missing.dedup();
        let reinterpreted = archived
            .resources
            .values()
            .filter(|r| r.profile_id != "unresolved" && !known.contains(r.profile_id.as_str()))
            .count();
        let installed = hex::encode(self.catalog.fingerprint());
        let mut candidate = self.inventory.clone();
        if replace {
            network_removal::purge(&mut candidate, network);
        } else {
            candidate.networks.remove(&network);
        }
        let conflict = crate::backup_restore::merge(&mut candidate, archived.clone())
            .err()
            .map(|e| e.to_string());
        let devices_after = candidate.resources.len();
        let complete = manifest.security_state_complete;
        let preflight = json!({
            "network_matches": manifest.network_id == network,
            "backend_compatible": crate::backup_restore::family(&config.backend)
                == crate::backup_restore::family(&manifest.source_backend),
            "source_backend": manifest.source_backend,
            "created_at": manifest.created_at,
            "devices": archived.resources.len(),
            "groups": archived.groups.len(),
            "conflict": conflict,
            "devices_after": devices_after,
            "device_limit": self.config.device_limit(),
            "catalog": {"archived": report["catalog_fingerprint"], "installed": installed,
                "same": report["catalog_fingerprint"].as_str() == Some(installed.as_str()),
                "missing_profiles": missing.iter().take(32).collect::<Vec<_>>(),
                "devices_reinterpreted": reinterpreted},
            "security_state_complete": complete,
            "counter_bound": bounded,
            "source_retired": source_retired,
            "radio_restorable": source_retired && complete && bounded,
        });
        (preflight, missing)
    }

    async fn apply_archive(
        &mut self,
        network: Uuid,
        config: &crate::config::NetworkConfig,
        bundle: crate::backup_bundle::Bundle,
        (source_retired, replace, check_only): (bool, bool, bool),
    ) -> ApiResult<Value> {
        let report = bundle.report();
        let (manifest, archived, coordinator, native) = bundle.into_parts();
        let bounded = crate::backup_radio::restore_supported(&config.backend)
            && native.as_ref().is_none_or(|n| n.counter_bound.is_some());
        let (preflight, missing) = self.archive_preflight(
            (network, config),
            &manifest,
            &archived,
            &report,
            (source_retired, replace, bounded),
        );
        if check_only {
            return Ok(json!({"applied": false, "preflight": preflight, "archive": report}));
        }
        // Explicit profile choices need their profiles installed: without them the devices
        // would silently fall back to another interpretation.
        if !missing.is_empty() {
            return Err(ApiError::new(
                422,
                "catalog_profiles_missing",
                format!(
                    "The archive assigns {} profile(s) the installed catalog does not have; install a catalog with them first. Nothing was restored.",
                    missing.len()
                ),
            )
            .with_details(json!({ "preflight": preflight })));
        }
        if manifest.network_id != network {
            return Err(ApiError::new(
                422,
                "archive_network_mismatch",
                "The archive belongs to another network ID; configure a network with that ID.",
            ));
        }
        if crate::backup_restore::family(&config.backend)
            != crate::backup_restore::family(&manifest.source_backend)
        {
            return Err(ApiError::new(
                422,
                "archive_backend_mismatch",
                format!(
                    "A {} coordinator archive cannot restore into a {} network.",
                    manifest.source_backend, config.backend
                ),
            ));
        }
        let devices = archived.resources.len();
        let restored_ids = archived.resources.keys().copied().collect::<Vec<_>>();
        let mut candidate = self.inventory.clone();
        let existing = candidate
            .networks
            .get(&network)
            .cloned()
            .ok_or_else(ApiError::unavailable)?;
        // Replacing: the archive's records take the place of everything the network holds.
        let replaced = if replace {
            network_removal::purge(&mut candidate, network).summary()
        } else {
            candidate.networks.remove(&network);
            Value::Null
        };
        crate::backup_restore::merge(&mut candidate, archived)
            .map_err(|e| ApiError::new(409, "archive_conflict", e.to_string()))?;
        if candidate.resources.len() > self.config.device_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "Restored devices exceed the resource profile's device limit.",
            ));
        }
        // Keep this gateway's configured runtime fields; take identity from the archive.
        let archived_network = candidate
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::invalid("archive network missing"))?
            .clone();
        let coordinator_id = existing.coordinator_id.unwrap_or(network);
        let mut restored = existing;
        restored.coordinator_identity = archived_network.coordinator_identity;
        restored.channel = archived_network.channel;
        restored.set_firmware(archived_network.firmware);
        restored.identity_coordinator_id = Some(coordinator_id);
        restored.blank_radio = None;
        if restored.diagnostic == Some(CoordinatorDiagnostic::BlankRadio) {
            restored.diagnostic = None;
        }
        restored.error = None;
        restored.revision = (restored.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        candidate.networks.insert(network, restored.clone());
        let bounded = crate::backup_radio::restore_supported(&restored.backend)
            && native.as_ref().is_none_or(|n| n.counter_bound.is_some());
        let restorable = source_retired && manifest.security_state_complete && bounded;
        let mut checkpoint = crate::recovery::Checkpoint {
            metadata: crate::recovery::Metadata {
                network_id: network,
                coordinator_id,
                backend: config.backend.clone(),
                firmware: manifest.source_firmware.clone(),
                captured_at: manifest.created_at.clone(),
                sha256: String::new(),
                restorable,
            },
            security: coordinator,
            native: native.map(Box::new),
        };
        if !checkpoint.matches_network(&restored) {
            return Err(ApiError::new(
                422,
                "archive_inconsistent",
                "The archived coordinator does not match the archived network identity.",
            ));
        }
        checkpoint
            .encoded()
            .map_err(|_| ApiError::invalid("archived coordinator state cannot be retained"))?;
        // Records first: a failed checkpoint then leaves evidence-only records, never a
        // radio-restorable checkpoint without its devices.
        self.inventory = self
            .store
            .commit_inventory(vec![], candidate)
            .await
            .map_err(|_| ApiError::unavailable())?;
        if replace {
            self.radio_index.retain(|(n, _), _| *n != network);
        }
        for id in &restored_ids {
            if let Some(ieee) = self.inventory.resources[id].external_ids.ieee() {
                self.radio_index.insert((network, ieee.to_owned()), *id);
            }
        }
        self.emit_network(network);
        for id in &restored_ids {
            let value = json!(self.inventory.resources[id]);
            self.emit(
                "resource.upsert",
                Target {
                    kind: "resource".into(),
                    id: id.to_string(),
                },
                value,
            );
        }
        self.store
            .recovery(crate::recovery::Change::Checkpoint {
                expected: self.configuration_revision,
                value: Box::new(checkpoint),
            })
            .await
            .map_err(|e| {
                ApiError::new(
                    503,
                    "checkpoint_unavailable",
                    format!(
                        "Records were restored but the coordinator checkpoint was not retained: {}",
                        e.message
                    ),
                )
            })?;
        Ok(json!({
            "network_id": network,
            "devices_restored": devices,
            "coordinator_checkpoint_restorable": restorable,
            "replaced": replaced,
            "next_step": if restorable {
                "Start the network with a blank compatible radio; managed recovery writes it before attaching."
            } else if !source_retired {
                "The checkpoint is evidence only: confirm that the source radio is retired to allow radio recovery, or attach the original radio."
            } else {
                "The archive lacks complete security state or a counter bound; attach the original radio or re-pair devices."
            },
            "archive": report,
        }))
    }
}
