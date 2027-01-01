//! One shared on-demand export job. Only an atomic publication exposes its file.
use crate::{
    app::{Action, App},
    artifacts::{Kind, Metadata, Request},
    configuration_apply::Command,
    model::*,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    #[serde(skip_serializing_if = "is_true")]
    pub automatic_refresh: bool,
    #[serde(skip_serializing_if = "is_daily")]
    pub refresh_interval_seconds: u64,
    pub recipients: Vec<String>,
    pub mqtt_exports: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mqtt_snapshots: bool,
    pub mqtt_recovery: bool,
    /// Private age identity used by `backup.restore` for uploaded archives; the key never
    /// travels through the API.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore_identity_file: Option<std::path::PathBuf>,
}
fn is_true(value: &bool) -> bool {
    *value
}
fn is_daily(value: &u64) -> bool {
    *value == 86400
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            automatic_refresh: true,
            refresh_interval_seconds: 86400,
            recipients: vec![],
            mqtt_exports: false,
            mqtt_snapshots: false,
            mqtt_recovery: false,
            restore_identity_file: None,
        }
    }
}
impl Settings {
    pub fn is_default(&self) -> bool {
        self.automatic_refresh
            && self.refresh_interval_seconds == 86400
            && self.recipients.is_empty()
            && !self.mqtt_exports
            && !self.mqtt_recovery
            && !self.mqtt_snapshots
            && self.restore_identity_file.is_none()
    }
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            REFRESH_INTERVAL_SECONDS.contains(&self.refresh_interval_seconds),
            "backup refresh interval must be 60 through 604800 seconds"
        );
        if !self.recipients.is_empty() {
            recipients(&self.recipients)
                .map_err(|_| anyhow::anyhow!("invalid backup recipients"))?;
        }
        anyhow::ensure!(
            !self.mqtt_exports || !self.recipients.is_empty(),
            "MQTT backup export requires configured recipients"
        );
        anyhow::ensure!(
            self.restore_identity_file
                .as_ref()
                .is_none_or(|p| p.is_absolute()),
            "backup.restore_identity_file must be an absolute path"
        );
        Ok(())
    }
}
pub const REFRESH_INTERVAL_SECONDS: std::ops::RangeInclusive<u64> = 60..=604_800;
pub const RECIPIENTS: usize = 8;
pub const RECIPIENT_BYTES: usize = 128;
pub fn recipients(values: &[String]) -> ApiResult<Vec<String>> {
    if !(1..=RECIPIENTS).contains(&values.len()) {
        return Err(ApiError::invalid(
            "Backup requires one through eight X25519 recipients.",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    values
        .iter()
        .map(|v| {
            if v.len() > RECIPIENT_BYTES {
                return Err(ApiError::invalid("Invalid backup recipient."));
            }
            let key: crate::backup_archive::Recipient = v
                .parse()
                .map_err(|_| ApiError::invalid("Invalid X25519 backup recipient."))?;
            let key = key.to_string();
            if !seen.insert(key.clone()) {
                return Err(ApiError::invalid("Duplicate backup recipient."));
            }
            Ok(key)
        })
        .collect()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Export {
    #[serde(default)]
    pub recipients: Vec<String>,
    /// `zeesm` (the default) exports the encrypted gateway archive; `open_coordinator_backup`
    /// exports only the coordinator, as the Open Coordinator Backup v1 file Zigbee2MQTT and
    /// ZHA import, encrypted to the same recipients.
    #[serde(default)]
    pub format: Option<String>,
}
/// The Open Coordinator Backup v1 export format.
pub const OPEN_FORMAT: &str = "open_coordinator_backup";
pub struct Snapshot {
    pub application: crate::backup_application::Snapshot,
    pub network: crate::config::NetworkConfig,
    /// The coordinator the live network is bound to. The application records are restore
    /// candidates without host coordinator assignments, so it is carried separately.
    pub coordinator_id: Uuid,
    /// The registered radio the live network is assigned to, which the capture reads.
    pub radio: Uuid,
    pub catalog: Value,
    pub connectors: Value,
    pub principal: String,
    pub deadline: Instant,
}
struct Owner {
    _lease: crate::artifacts::Lease,
    _cleanup: crate::artifacts::UploadGuard,
}
struct Cancellation(Arc<AtomicBool>);
impl Drop for Cancellation {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}
struct Output<'a> {
    file: &'a mut std::fs::File,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
}
impl Write for Output<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if Instant::now() >= self.deadline || self.cancelled.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("backup cancelled or expired"));
        }
        self.file.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}
fn failed() -> ApiError {
    ApiError::new(
        422,
        "backup_export_failed",
        "Backup capture or encrypted export failed; check coordinator identity, compatibility and local storage.",
    )
}
pub(crate) async fn execute(
    app: &App,
    config: &crate::config::Config,
    id: Uuid,
    expected: i64,
    input: Export,
) -> ApiResult<()> {
    let (sender, receive) = tokio::sync::oneshot::channel();
    app.call(
        "admin",
        Action::ConfigurationControl(Command::BackupSnapshot {
            id,
            expected,
            reply: sender,
        }),
    )
    .await?;
    let snapshot = receive.await.map_err(|_| failed())?;
    let deadline = snapshot.deadline;
    let catalog_fingerprint = snapshot.catalog["fingerprint"]
        .as_str()
        .ok_or_else(failed)?
        .to_owned();
    let recipients = recipients(&input.recipients)?;
    let lease = app.artifacts.lease(id)?;
    app.artifacts.cleanup().await?;
    let created_at = chrono::Utc::now().timestamp();
    let mut metadata = Metadata {
        artifact_id: id,
        kind: Kind::BackupExport,
        length: crate::backup_archive::ENCRYPTED_LIMIT,
        sha256: "0".repeat(64),
        created_at,
        expires_at: created_at + crate::artifacts::TRANSFER_SECONDS as i64,
        principal: snapshot.principal.clone(),
        ready: false,
    };
    app.artifacts
        .store
        .artifact(Request::Reserve(metadata.clone()))
        .await?;
    let owner = Arc::new(Owner {
        _lease: lease,
        _cleanup: crate::artifacts::UploadGuard {
            id,
            store: app.artifacts.store.clone(),
        },
    });
    let cancelled = Cancellation(Arc::new(AtomicBool::new(false)));
    let directory = config.data_dir.join("artifacts");
    crate::artifacts::directory(&directory).await?;
    let network = snapshot
        .application
        .inventory
        .networks
        .get(&snapshot.network.id)
        .ok_or_else(failed)?;
    let expected_identity = network.coordinator_identity.as_ref().ok_or_else(failed)?;
    // A radio the network moved away from holds only an older copy, which never becomes the
    // checkpoint.
    crate::coordinator_recovery::current_copy(
        &app.artifacts.store,
        network,
        &snapshot.network.backend,
        snapshot.radio,
    )
    .await?;
    // Retire prior stopped-source authority before resetting a native radio. A failed
    // state check must not leave an older snapshot authorized for recovery.
    let mut evidence = None;
    if matches!(snapshot.network.backend.as_str(), "ezsp" | "ember") {
        evidence = crate::backup_radio::prior_evidence(&app.artifacts.store, network.id).await;
        app.artifacts
            .store
            .recovery(crate::recovery::Change::Invalidate {
                network: network.id,
            })
            .await?;
    }
    let crate::backup_radio::ExportCapture {
        security: coordinator,
        firmware,
        native,
    } = crate::backup_radio::export(&snapshot.network, expected_identity, deadline, evidence)
        .await
        .map_err(|_| failed())?;
    if !coordinator.matches_application(network) {
        return Err(failed());
    }
    app.call(
        "admin",
        Action::ConfigurationControl(Command::BackupCheck { id, expected }),
    )
    .await?;
    let checkpoint = crate::recovery::Checkpoint {
        metadata: crate::recovery::Metadata {
            network_id: network.id,
            coordinator_id: snapshot.coordinator_id,
            backend: network.backend.clone(),
            firmware: firmware.clone(),
            captured_at: now(),
            sha256: String::new(),
            restorable: crate::backup_radio::restorable(&network.backend, native.as_ref()),
        },
        security: coordinator,
        native: native.map(Box::new),
    };
    let crate::recovery::Outcome::Checkpoint(Some(checkpoint)) = app
        .artifacts
        .store
        .recovery(crate::recovery::Change::Checkpoint {
            expected,
            value: Box::new(checkpoint),
        })
        .await?
    else {
        return Err(failed());
    };
    let recovery_checkpoint_retained = true;
    // Another application continues from the file with whatever counters it holds, so the
    // file carries them at the source's established bound.
    let open = input.format.as_deref() == Some(OPEN_FORMAT);
    let bound = if open {
        Some(
            crate::coordinator_migration::checkpoint_bound(&checkpoint).map_err(|_| {
                ApiError::new(
                    409,
                    "export_unbounded",
                    "The coordinator's frame counters have no established bound yet: start the network, stop it again, then export.",
                )
            })?,
        )
    } else {
        None
    };
    let origin = crate::coordinator_migration::Origin::of(&checkpoint.metadata.backend, &firmware);
    let coordinator = checkpoint.security;
    let native = checkpoint.native;
    // Zigbee 4.0 authentication tokens are permanent device state that EZSP cannot import,
    // so the capture leaves them out and the archive is not a complete security capture.
    let security_state_complete = native
        .as_ref()
        .is_none_or(|n| n.authentication_tokens.is_empty());
    let path = app.artifacts.path(id);
    let writing = tokio::task::spawn_blocking({
        let owner = owner.clone();
        let cancelled = cancelled.0.clone();
        move || -> Result<(u64, String)> {
            let _owner = owner;
            let network_id = snapshot.network.id;
            let mut file = crate::catalog_package::create(&path)?;
            if let Some(bound) = bound {
                let created = now();
                let (length, hash) = crate::backup_archive::write_portable(
                    Output {
                        file: &mut file,
                        deadline,
                        cancelled,
                    },
                    &recipients,
                    &|w| {
                        crate::coordinator_migration::write_open(
                            &coordinator,
                            bound,
                            &created,
                            origin,
                            w,
                        )
                    },
                )?;
                file.sync_all()?;
                #[cfg(unix)]
                std::fs::File::open(&directory)?.sync_all()?;
                return Ok((length, hash));
            }
            let manifest = crate::backup_archive::Manifest {
                kind: "zeesm-backup".into(),
                schema_version: 1,
                created_at: now(),
                network_id,
                source_backend: snapshot.network.backend,
                source_firmware: firmware,
                coordinator_ieee: coordinator.identity().coordinator_ieee,
                security_state_complete,
                // Zigbee 4.0 authentication tokens the coordinator capture left out (EZSP
                // cannot import them); the native record names the devices.
                exclusions: [
                    "api_credentials",
                    "browser_sessions",
                    "tls_private_keys",
                    "broker_credentials",
                    "transient_observations",
                    "temporary_join_authorizations",
                ]
                .into_iter()
                .chain((!security_state_complete).then_some("zigbee4_authentication_tokens"))
                .map(String::from)
                .collect(),
                files: vec![],
            };
            let identities = json!({"format":"zeesm-identity-map","schema_version":1,"network_id":network_id,
                "source":"zeesm","canonical_records":"application.cbor","external_aliases":[]});
            let app = |w: &mut dyn Write| snapshot.application.write(w);
            let radio = |w: &mut dyn Write| Ok(serde_json::to_writer(w, &coordinator)?);
            let catalog = |w: &mut dyn Write| Ok(serde_json::to_writer(w, &snapshot.catalog)?);
            let identity = |w: &mut dyn Write| Ok(serde_json::to_writer(w, &identities)?);
            let connectors =
                |w: &mut dyn Write| Ok(serde_json::to_writer(w, &snapshot.connectors)?);
            let native_encode = |w: &mut dyn Write| {
                native
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("native state missing"))?
                    .write(&coordinator, w)
            };
            let mut inputs = vec![
                crate::backup_archive::Input {
                    name: "application.cbor",
                    encode: &app,
                },
                crate::backup_archive::Input {
                    name: "coordinator.json",
                    encode: &radio,
                },
                crate::backup_archive::Input {
                    name: "catalog.json",
                    encode: &catalog,
                },
                crate::backup_archive::Input {
                    name: "identity-map.json",
                    encode: &identity,
                },
                crate::backup_archive::Input {
                    name: "connectors.json",
                    encode: &connectors,
                },
            ];
            if native.is_some() {
                inputs.push(crate::backup_archive::Input {
                    name: "coordinator.native",
                    encode: &native_encode,
                });
            }
            let (_, length, hash) = crate::backup_archive::write(
                Output {
                    file: &mut file,
                    deadline,
                    cancelled,
                },
                &recipients,
                manifest,
                &inputs,
            )?;
            file.sync_all()?;
            #[cfg(unix)]
            std::fs::File::open(&directory)?.sync_all()?;
            Ok((length, hash))
        }
    });
    let (length, sha256) = tokio::time::timeout_at(deadline, writing)
        .await
        .map_err(|_| failed())?
        .map_err(|_| failed())?
        .map_err(|_| failed())?;
    metadata.length = length;
    metadata.sha256 = sha256;
    metadata.ready = true;
    metadata.expires_at = created_at + crate::artifacts::RETENTION_SECONDS;
    app.call(
        "admin",
        Action::ConfigurationControl(Command::BackupFinish {
            id,
            expected,
            metadata,
            fingerprint: catalog_fingerprint,
            recovery_checkpoint_retained,
            security_state_complete,
            format: if open { OPEN_FORMAT } else { "zeesm" },
        }),
    )
    .await?;
    drop(owner);
    Ok(())
}
