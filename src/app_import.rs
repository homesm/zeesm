//! `backup.import_coordinator`: admits a coordinator backup another application wrote
//! (Zigbee2MQTT's `coordinator_backup.json`, ZHA's or zigpy's backup download) or a whole
//! Zigbee2MQTT data directory (an uploaded ZIP archive of it, or a folder on the gateway host)
//! for a stopped network that has neither a coordinator identity nor devices. The input is
//! read and validated on the blocking pool while the actor waits (a backup file at most 4 MiB,
//! an archive at most 32 MiB); the radio work runs on the management executor through the
//! shared restore journal.
use super::*;
use crate::{
    configuration_apply::{Input, Work},
    coordinator_recovery::{IMPORT, ImportRequest},
};

impl Actor {
    pub(super) async fn submit_import(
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
                "Stop this network before importing a coordinator backup into it.",
            ));
        }
        if self.restores.contains_key(&network) || self.creations.contains_key(&network) {
            return Err(ApiError::new(
                409,
                "restore_unresolved",
                "Resolve the network's unfinished restore or creation first.",
            ));
        }
        if n.coordinator_identity.is_some()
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
        let check_only = request.arguments["check_only"] == true;
        // The person importing states that the application which ran this network no longer
        // does: two coordinators must never run one network.
        if !check_only && request.arguments["source_retired"] != true {
            return Err(ApiError::new(
                422,
                "source_retirement_required",
                "Stop the application that ran this network for good, then repeat the import with source_retired.",
            ));
        }
        self.recovery_config(network)?;
        if self.configuration_work.is_some() || self.configuration_pending.is_some() {
            return Err(ApiError::new(
                409,
                "management_busy",
                "Another configuration, catalog, backup or recovery operation is active.",
            ));
        }
        // An uploaded file, or a Zigbee2MQTT data directory on this host: reading a host path
        // needs the gateway configuration authority that names host paths elsewhere.
        let folder = match &request.arguments["path"] {
            Value::Null => None,
            Value::String(path) => {
                policy.require("configuration.manage")?;
                let path = std::path::PathBuf::from(path);
                if !path.is_absolute() {
                    return Err(ApiError::invalid(
                        "path must name the data directory with an absolute path",
                    ));
                }
                Some(path)
            }
            _ => return Err(ApiError::invalid("path")),
        };
        let (read, artifact_id) = match folder {
            Some(path) => (
                tokio::task::spawn_blocking(move || -> anyhow::Result<Read> {
                    crate::z2m_import::read_folder(&path).map(Read::Directory)
                })
                .await,
                None,
            ),
            None => {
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
                    .ok_or_else(|| ApiError::new(404, "not_found", "Backup file not found."))?;
                if metadata.length > crate::z2m_import::ARCHIVE_LIMIT {
                    return Err(ApiError::new(
                        422,
                        "backup_invalid",
                        "Coordinator backups are at most 4 MiB, and Zigbee2MQTT archives at most 32 MiB.",
                    ));
                }
                let lease = self.artifacts.lease(artifact_id)?;
                let path = self.artifacts.path(artifact_id);
                let length = metadata.length;
                let read = tokio::task::spawn_blocking(move || -> anyhow::Result<Read> {
                    use std::io::{Read as _, Seek as _};
                    let mut file = std::fs::File::open(path)?;
                    let mut prefix = [0; 4];
                    let start = file.read(&mut prefix)?;
                    file.rewind()?;
                    if crate::zip_input::is_zip(&prefix[..start]) {
                        crate::z2m_import::read_archive(file, length).map(Read::Directory)
                    } else {
                        anyhow::ensure!(
                            length <= crate::coordinator_backup::LIMIT as u64,
                            "coordinator backups are at most 4 MiB"
                        );
                        crate::coordinator_import::Imported::read(&mut file).map(Read::Backup)
                    }
                })
                .await;
                drop(lease);
                (read, Some(artifact_id))
            }
        };
        let (imported, records, zigbee2mqtt) = match read {
            Ok(Ok(Read::Backup(imported))) => (imported, None, None),
            Ok(Ok(Read::Directory(directory))) => (
                directory.imported,
                Some(Box::new(directory.records)),
                Some(directory.summary),
            ),
            // Fixed categories only: never parser excerpts or key material.
            Ok(Err(error)) => {
                if let Some(refusal) = error.downcast_ref::<crate::z2m_import::Refusal>() {
                    return Err(ApiError::new(
                        422,
                        refusal.code,
                        format!(
                            "The Zigbee2MQTT data directory cannot be taken over: {refusal}. Nothing was imported."
                        ),
                    ));
                }
                return Err(ApiError::new(
                    422,
                    "backup_invalid",
                    format!(
                        "The input is not a coordinator backup or Zigbee2MQTT data directory zeesm can import: {error:#}."
                    ),
                ));
            }
            Err(_) => return Err(ApiError::unavailable()),
        };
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
            action: IMPORT.into(),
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
            input: Input::Import(Box::new(ImportRequest {
                imported,
                check_only,
                artifact: artifact_id,
                records,
                zigbee2mqtt,
            })),
        });
        self.configuration_work = Some(op.operation_id);
        self.backup_network = Some(network);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }
}
/// What an import input held.
enum Read {
    Backup(crate::coordinator_import::Imported),
    Directory(crate::z2m_import::Directory),
}
