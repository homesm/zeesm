//! Bounded, authenticated configuration work coordinated with the process owner.
use crate::{
    app::{Action, App},
    config::Config,
    credentials::Registry,
    model::*,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;
use uuid::Uuid;
#[path = "catalog_preflight.rs"]
pub mod catalog;

pub struct Work {
    pub id: Uuid,
    pub expected: i64,
    pub input: Input,
}
pub enum Input {
    Snapshot,
    ChannelScan(u8),
    AutomaticStart,
    Formation(crate::formation::Options),
    /// `network.reset`: erase the network this record holds from its coordinator, then create
    /// a fresh one with these options.
    Reset(crate::formation::Options),
    /// `network.attach`: read the network the coordinator holds and, unless only checking,
    /// record it as this network's.
    Attach {
        check_only: bool,
    },
    /// Devices the requester accepted that the snapshot cannot restore completely.
    Recovery(crate::coordinator_recovery::Acceptance),
    /// Import another application's coordinator backup into a network without an identity.
    Import(Box<crate::coordinator_recovery::ImportRequest>),
    /// Move a network between its main and backup radios (with accepted devices, as above).
    Switch(Vec<String>),
    /// Try to reach a main radio and take the network off it.
    Probe,
    Backup(crate::backup_export::Export),
    Configuration(String),
    Network(Box<crate::config::NetworkConfig>),
    Networks(crate::network_configuration::Batch),
    /// Delete one stopped network's definition (`network.remove`).
    Remove(uuid::Uuid),
    Connectors(Box<crate::connector_settings::Settings>),
    Catalog(crate::catalog_install::Install),
    Selection(crate::catalog_activation::Activate),
    /// Move the data directory to this new location (`storage.migrate`).
    Storage(PathBuf),
}
/// Work ready for the process owner: a configuration change to commit, or a storage
/// migration to run while the runtime is stopped.
pub enum Executed {
    Change(Box<PreparedChange>),
    Migration(crate::storage_migration::Plan),
}
pub enum Command {
    Snapshot(crate::backup_snapshot::Control),
    ChannelScan(crate::channel_scan::Control),
    AutomaticStart(crate::coordinator_start::Control),
    Formation(crate::formation::Control),
    Attach(crate::network_attach::Control),
    Recovery(crate::coordinator_recovery::Control),
    Switch(crate::coordinator_switch::Control),
    BackupCheck {
        id: Uuid,
        expected: i64,
    },
    BackupSnapshot {
        id: Uuid,
        expected: i64,
        reply: tokio::sync::oneshot::Sender<crate::backup_export::Snapshot>,
    },
    BackupFinish {
        id: Uuid,
        expected: i64,
        metadata: crate::artifacts::Metadata,
        fingerprint: String,
        recovery_checkpoint_retained: bool,
        security_state_complete: bool,
        /// `zeesm` (an encrypted gateway archive) or `open_coordinator_backup`.
        format: &'static str,
    },
    SelectionCheck {
        id: Uuid,
        expected: i64,
        starting: bool,
    },
    SelectionSnapshot {
        id: Uuid,
        expected: i64,
        reply: tokio::sync::oneshot::Sender<Arc<crate::profiles::Catalog>>,
    },
    SelectionCommit {
        id: Uuid,
        expected: i64,
        prepared: Box<crate::catalog_selection::Prepared>,
    },
    InstallCheck {
        id: Uuid,
        expected: i64,
        starting: bool,
    },
    InstallFinish {
        id: Uuid,
        expected: i64,
        installed: Box<crate::catalog_install::Installed>,
    },
    CatalogNext {
        id: Uuid,
        after: Option<Uuid>,
        reply: tokio::sync::oneshot::Sender<Option<catalog::Device>>,
    },
    Prepare {
        id: Uuid,
        candidate: Box<Config>,
    },
    Commit {
        id: Uuid,
        expected: i64,
        candidate: Box<Config>,
        source: PathBuf,
        restart: bool,
        catalog_fingerprint: [u8; 32],
        catalog: Option<Arc<catalog::Prepared>>,
    },
    Activate {
        id: Uuid,
        candidate: Box<Config>,
        credentials: Registry,
    },
    Failed {
        id: Uuid,
        error: Value,
    },
    Rollback {
        id: Uuid,
        error: Value,
    },
    FinishRecovery,
    /// The destination passed its checks: record the migration and hold new mutations.
    StorageCheck {
        id: Uuid,
        expected: i64,
        to: PathBuf,
    },
}
pub struct Controller {
    pub source: PathBuf,
    requests: mpsc::Receiver<Work>,
}
impl Controller {
    pub fn new(source: PathBuf) -> (Self, mpsc::Sender<Work>) {
        let (sender, requests) = mpsc::channel(1);
        (Self { source, requests }, sender)
    }
    pub async fn next(&mut self) -> Option<Work> {
        self.requests.recv().await
    }
    pub async fn command(app: &App, command: Command) -> Result<Value> {
        app.call("admin", Action::ConfigurationControl(command))
            .await
            .map_err(|error| match error.code.as_str() {
                "catalog_inventory_changed" => catalog::Failure::InventoryChanged.into(),
                "catalog_dependency_conflict" => catalog::Failure::Dependency.into(),
                _ => anyhow::anyhow!("{}", error.message),
            })
    }
    /// Prepare or commit a change. Both check it again against current state and authority;
    /// a refusal (`restore_unresolved`, `catalog_selection_active`, `migration_required`,
    /// `permission_denied`, ...) reaches the operation with its own code and message, and only
    /// an internal failure stays generic.
    async fn checked(app: &App, command: Command) -> Result<Value> {
        app.call("admin", Action::ConfigurationControl(command))
            .await
            .map_err(|error| match error.code.as_str() {
                "catalog_inventory_changed" => catalog::Failure::InventoryChanged.into(),
                "catalog_dependency_conflict" => catalog::Failure::Dependency.into(),
                _ if error.status < 500 => Refused(error).into(),
                _ => anyhow::anyhow!("{}", error.message),
            })
    }
    /// Run a creation or a reset; a refusal or failure becomes the operation's outcome.
    async fn formation(
        app: &App,
        id: Uuid,
        expected: i64,
        options: crate::formation::Options,
        reset: bool,
    ) -> Result<()> {
        if let Err(error) = crate::formation::execute(app, id, expected, options, reset).await {
            Self::command(
                app,
                Command::Failed {
                    id,
                    error: json!({"code":error.code,"message":error.message}),
                },
            )
            .await?;
        }
        Ok(())
    }
    pub async fn replace(&self, config: &Config) -> Result<()> {
        let source = self.source.clone();
        let document = toml::to_string(config)?;
        tokio::task::spawn_blocking(move || crate::configuration_file::replace(&source, &document))
            .await?
    }
    /// Run one piece of configuration work: management work through [`Self::manage`], a
    /// storage move as a migration plan, and a configuration change prepared for
    /// [`Self::commit`]. `listeners` are the API's; a process without an API (HomeSM's module
    /// role) passes none and changes its networks the same way, its API settings never.
    pub async fn execute(
        &self,
        app: &App,
        current: &Config,
        listeners: Option<&crate::server::Prepared>,
        work: Work,
    ) -> Result<Option<Executed>> {
        let work = match work {
            Work {
                id,
                expected,
                input: Input::Storage(to),
            } => {
                return match migration(app, current, id, expected, to).await {
                    Ok(plan) => Ok(Some(Executed::Migration(plan))),
                    Err(error) => {
                        Self::command(
                            app,
                            Command::Failed {
                                id,
                                error: error.operation_error(),
                            },
                        )
                        .await?;
                        Ok(None)
                    }
                };
            }
            work => work,
        };
        let Some(work) = Self::manage(app, current, work).await? else {
            return Ok(None);
        };
        let id = work.id;
        let prepared = self.prepare(app, current, listeners, work).await;
        match prepared {
            Ok(prepared) => Ok(Some(Executed::Change(Box::new(prepared)))),
            Err(error) => {
                let error = public_error(
                    &error,
                    || json!({"code":"configuration_preparation_failed","message":"Configuration could not be prepared. Check draft validity, referenced files, listener availability and current capacity."}),
                );
                Self::command(app, Command::Failed { id, error }).await?;
                Ok(None)
            }
        }
    }
    /// Run network management work: start, creation, reset, attach, restore, import, channel
    /// scan, radio switch, snapshot, export and catalog work. None of it needs the API's
    /// listeners, so a process without an API (HomeSM's module role) runs it too. Configuration
    /// changes and storage moves are handed back.
    pub async fn manage(app: &App, current: &Config, work: Work) -> Result<Option<Work>> {
        let work = match work {
            Work {
                id,
                expected,
                input: Input::AutomaticStart,
            } => {
                crate::coordinator_start::execute(app, id, expected)
                    .await
                    .map_err(|e| anyhow::anyhow!("{}", e.message))?;
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::Formation(options),
            } => {
                Self::formation(app, id, expected, options, false).await?;
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::Reset(options),
            } => {
                Self::formation(app, id, expected, options, true).await?;
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::Attach { check_only },
            } => {
                if let Err(error) =
                    crate::network_attach::execute(app, id, expected, check_only).await
                {
                    Self::command(
                        app,
                        Command::Failed {
                            id,
                            error: json!({"code":error.code,"message":error.message}),
                        },
                    )
                    .await?;
                }
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::Import(request),
            } => {
                // The uploaded backup holds the network key in the clear: once the import
                // has applied it, the file leaves the disk instead of waiting for expiry. A
                // folder on the host stays as it is.
                let consumed = (!request.check_only).then_some(request.artifact).flatten();
                let result = crate::coordinator_recovery::import(app, id, expected, request).await;
                if result.is_ok()
                    && let Some(artifact) = consumed
                {
                    app.artifacts
                        .store
                        .artifact(crate::artifacts::Request::Consume(artifact))
                        .await
                        .map_err(|e| anyhow::anyhow!("{}", e.message))?;
                }
                if let Err(error) = result {
                    Self::command(
                        app,
                        Command::Failed {
                            id,
                            error: error.operation_error(),
                        },
                    )
                    .await?;
                }
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::Recovery(accepted),
            } => {
                if let Err(error) =
                    crate::coordinator_recovery::execute(app, id, expected, &accepted).await
                {
                    Self::command(
                        app,
                        Command::Failed {
                            id,
                            error: error.operation_error(),
                        },
                    )
                    .await?;
                }
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::ChannelScan(duration),
            } => {
                if let Err(error) = crate::channel_scan::execute(app, id, expected, duration).await
                {
                    Self::command(
                        app,
                        Command::Failed {
                            id,
                            error: json!({"code":error.code,"message":error.message}),
                        },
                    )
                    .await?;
                }
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::Switch(accepted),
            } => {
                crate::coordinator_switch::execute(app, id, expected, &accepted)
                    .await
                    .map_err(|e| anyhow::anyhow!("{}", e.message))?;
                return Ok(None);
            }
            Work {
                id,
                input: Input::Probe,
                ..
            } => {
                crate::coordinator_switch::probe(app, id)
                    .await
                    .map_err(|e| anyhow::anyhow!("{}", e.message))?;
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::Snapshot,
            } => {
                if let Err(error) = crate::backup_snapshot::execute(app, id, expected).await {
                    Self::command(
                        app,
                        Command::Failed {
                            id,
                            error: json!({"code":error.code,"message":error.message}),
                        },
                    )
                    .await?;
                }
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::Backup(input),
            } => {
                if let Err(error) =
                    crate::backup_export::execute(app, current, id, expected, input).await
                {
                    Self::command(
                        app,
                        Command::Failed {
                            id,
                            error: json!({"code":error.code,"message":error.message}),
                        },
                    )
                    .await?;
                }
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::Selection(input),
            } => {
                if let Err(error) =
                    crate::catalog_activation::execute(app, current, id, expected, input).await
                {
                    Self::command(
                        app,
                        Command::Failed {
                            id,
                            error: json!({"code":error.code,"message":error.message}),
                        },
                    )
                    .await?;
                }
                return Ok(None);
            }
            Work {
                id,
                expected,
                input: Input::Catalog(input),
            } => {
                if let Err(error) =
                    crate::catalog_install::execute(app, current, id, expected, input).await
                {
                    Self::command(
                        app,
                        Command::Failed {
                            id,
                            error: json!({"code":error.code,"message":error.message}),
                        },
                    )
                    .await?;
                }
                return Ok(None);
            }
            work => work,
        };
        Ok(Some(work))
    }
    async fn prepare(
        &self,
        app: &App,
        current: &Config,
        listeners: Option<&crate::server::Prepared>,
        work: Work,
    ) -> Result<PreparedChange> {
        let network_edit = matches!(
            work.input,
            Input::Network(_) | Input::Networks(_) | Input::Remove(_)
        );
        let base = current.clone();
        let candidate = tokio::task::spawn_blocking(move || {
            match work.input {
                Input::Configuration(document) => crate::configuration::parse(&document),
                Input::Network(network) => crate::network_configuration::candidate(&base, *network),
                Input::Networks(settings) => {
                    crate::network_configuration::batch_candidate(&base, settings)
                }
                Input::Remove(network) => crate::network_configuration::without(&base, network),
                Input::Connectors(settings) => {
                    crate::connector_settings::candidate(&base, *settings)
                }
                _ => return Err(anyhow::anyhow!("invalid configuration input")),
            }
            .map_err(|_| anyhow::anyhow!("invalid configuration draft"))
        })
        .await??;
        let review = Self::checked(
            app,
            Command::Prepare {
                id: work.id,
                candidate: Box::new(candidate.clone()),
            },
        )
        .await?;
        let restart = review["restart_required"] == true;
        let selected =
            crate::catalog_activation::selected(&app.artifacts.store, &candidate).await?;
        let inputs = tokio::task::spawn_blocking({
            let candidate = candidate.clone();
            move || -> Result<_> {
                let credentials = Registry::load(&candidate)?;
                let ui = crate::api::prepare_assets(&candidate)?;
                for network in candidate
                    .networks
                    .iter()
                    .filter(|n| n.autostart)
                    .filter_map(|n| candidate.resolved_network(n))
                {
                    if let Some(tls) = &network.tls {
                        crate::transport::client_tls_config(tls)?;
                    }
                }
                let catalog = match selected {
                    Some((catalog, _, _)) => catalog,
                    None => Arc::new(match &candidate.development_catalog {
                        Some(path) => crate::profiles::Catalog::load(path)?,
                        None => crate::profiles::Catalog::builtin(),
                    }),
                };
                ensure!(
                    catalog.owned_bytes() <= 4 * 1024 * 1024,
                    "resident catalog index exceeds budget"
                );
                #[cfg(feature = "mqtt")]
                let mqtt = if candidate.mqtt.enabled {
                    Some(crate::mqtt::Prepared::new(candidate.clone())?)
                } else {
                    None
                };
                Ok(Inputs {
                    catalog,
                    credentials,
                    ui,
                    #[cfg(feature = "mqtt")]
                    mqtt,
                })
            }
        })
        .await??;
        let catalog_fingerprint = inputs.catalog.fingerprint();
        let changed = review["catalog_fingerprint"] != hex::encode(catalog_fingerprint);
        let catalog = if changed {
            Some(Arc::new(
                catalog::Prepared::prepare(app, work.id, inputs.catalog.clone()).await?,
            ))
        } else {
            None
        };
        let reserved = match listeners {
            Some(listeners) => Some(listeners.reconfigure(&current.api, &candidate.api).await?),
            None => {
                ensure!(
                    serde_json::to_value(&current.api)? == serde_json::to_value(&candidate.api)?,
                    "This process serves no API, so its API settings cannot change."
                );
                None
            }
        };
        let tls_changed = listeners
            .zip(reserved.as_ref())
            .is_some_and(|(listeners, reserved)| listeners.tls_changed(reserved));
        let restart = restart || changed || tls_changed;
        ensure!(
            !network_edit || !restart,
            "Network editing requires the coordinator stopped and unchanged unrelated runtime inputs."
        );
        // Every recoverable local preparation error occurs before the durable intent.
        Ok(PreparedChange {
            id: work.id,
            expected: work.expected,
            candidate,
            inputs,
            network_edit,
            restart,
            catalog,
            catalog_fingerprint,
            _listeners: reserved,
        })
    }
    pub async fn commit(
        &self,
        app: &App,
        change: &PreparedChange,
        current: &Config,
    ) -> Result<bool> {
        if let Err(error) = Self::checked(
            app,
            Command::Commit {
                id: change.id,
                expected: change.expected,
                candidate: Box::new(change.candidate.clone()),
                source: self.source.clone(),
                restart: change.restart,
                catalog_fingerprint: change.catalog_fingerprint,
                catalog: change.catalog.clone(),
            },
        )
        .await
        {
            let error = public_error(
                &error,
                || json!({"code":"configuration_commit_failed","message":"Configuration could not be committed; the active settings were preserved."}),
            );
            Self::command(
                app,
                Command::Failed {
                    id: change.id,
                    error,
                },
            )
            .await?;
            return Ok(false);
        }
        crate::fault::point("configuration.committed");
        // Debug builds let tests hold a committed activation open, to observe what it blocks.
        #[cfg(debug_assertions)]
        if let Some(ms) = std::env::var("ZEESM_TEST_ACTIVATION_HOLD_MS")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        }
        if let Err(error) = self.replace(&change.candidate).await {
            tracing::warn!(error = %format!("{error:#}"), "the configuration file could not be written; the previous settings stay active");
            Self::command(
                app,
                Command::Rollback {
                    id: change.id,
                    error: crate::configuration_file::failure(&error),
                },
            )
            .await?;
            // Only a failure after the rename left the new settings in the file. When the
            // previous ones cannot be written back either, the intent stays for startup
            // recovery and the daemon stops.
            if error
                .downcast_ref::<crate::configuration_file::Replaced>()
                .is_some()
            {
                self.replace(current)
                    .await
                    .context("restore the previous configuration file")?;
            }
            let credentials = Registry::load(current)?;
            Self::command(
                app,
                Command::Activate {
                    id: change.id,
                    candidate: Box::new(current.clone()),
                    credentials,
                },
            )
            .await?;
            return Ok(false);
        }
        crate::fault::point("configuration.source_replaced");
        Ok(true)
    }
}
/// A preparation or commitment refusal whose code and message reach the operation unchanged.
#[derive(Debug)]
struct Refused(ApiError);
impl Refused {
    /// The refusal as the operation records it, with the retry delay of a transient one.
    fn operation_error(&self) -> Value {
        let mut error = self.0.operation_error();
        if let Some(ms) = self.0.retry_after_ms {
            error["retry_after_ms"] = json!(ms);
        }
        error
    }
}
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.message)
    }
}
impl std::error::Error for Refused {}
/// The operation error of a failed preparation or commitment: a refusal or a catalog failure
/// as it is, anything else as `generic`.
fn public_error(error: &anyhow::Error, generic: impl FnOnce() -> Value) -> Value {
    if let Some(refused) = error.downcast_ref::<Refused>() {
        return refused.operation_error();
    }
    error
        .downcast_ref::<catalog::Failure>()
        .map_or_else(generic, catalog::Failure::public)
}
pub struct Inputs {
    pub catalog: Arc<crate::profiles::Catalog>,
    pub credentials: Registry,
    pub ui: crate::api::PreparedUi,
    #[cfg(feature = "mqtt")]
    pub mqtt: Option<crate::mqtt::Prepared>,
}
pub struct PreparedChange {
    pub id: Uuid,
    pub expected: i64,
    pub candidate: Config,
    pub inputs: Inputs,
    pub restart: bool,
    pub network_edit: bool,
    pub catalog: Option<Arc<catalog::Prepared>>,
    pub catalog_fingerprint: [u8; 32],
    // Keep any newly bound addresses reserved until activation or restart.
    _listeners: Option<crate::server::Prepared>,
}
/// Check the destination and record the migration; the copy runs once the runtime stops.
async fn migration(
    app: &App,
    current: &Config,
    id: Uuid,
    expected: i64,
    to: PathBuf,
) -> ApiResult<crate::storage_migration::Plan> {
    let from = current.data_dir.clone();
    tokio::task::spawn_blocking({
        let (from, to) = (from.clone(), to.clone());
        move || crate::storage_migration::check_destination(&from, &to)
    })
    .await
    .map_err(|_| ApiError::unavailable())??;
    let recorded = app
        .call(
            "admin",
            Action::ConfigurationControl(Command::StorageCheck {
                id,
                expected,
                to: to.clone(),
            }),
        )
        .await?;
    let deadline = recorded["deadline"]
        .as_str()
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .ok_or_else(ApiError::unavailable)?
        .with_timezone(&chrono::Utc);
    Ok(crate::storage_migration::Plan {
        operation: id,
        from,
        to,
        deadline,
    })
}
/// Called under the data-directory lease, before selecting runtime or radios: finish a
/// configuration change the previous run committed, or roll it back when it cannot reach the
/// configuration file this run starts with. Returns the settings to start with when they
/// differ from `config`.
pub fn recover_source(config: &Config, source: &Path) -> Result<Option<Config>> {
    let Some((pending, record)) = crate::storage::activation::recover(&config.data_dir)? else {
        return Ok(None);
    };
    // The daemon starts with another configuration file than the one the change was saved to:
    // that file decides, and the change did not complete.
    if pending.source != source {
        tracing::warn!(
            "a configuration change saved to another configuration file did not complete; it was rolled back and this file's settings are used"
        );
        abandon(
            &config.data_dir,
            json!({"code":"configuration_source_changed","message":"The gateway started with another configuration file before these settings were applied, so they were not applied. The gateway uses the settings in that file."}),
        )?;
        return Ok(None);
    }
    let recovered = record.decode()?;
    ensure!(
        recovered.data_dir == config.data_dir,
        "configuration data directory migration requires recovery"
    );
    recovered.validate()?;
    if let Err(error) = crate::configuration_file::replace(&pending.source, &record.document) {
        tracing::warn!(error = %format!("{error:#}"), "the configuration file could not be written to finish a configuration change; it was rolled back");
        abandon(&config.data_dir, crate::configuration_file::failure(&error))?;
        // A failure after the rename left the committed document in the file.
        return Config::load(source).map(Some);
    }
    Ok(Some(recovered))
}
/// End a pending activation as failed and keep the previous settings, before the runtime
/// starts.
fn abandon(dir: &Path, error: Value) -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let (store, _) = crate::storage::Store::open(dir)?;
            let result = store
                .activation(crate::storage::activation::Change::Abandon { error })
                .await;
            store.shutdown().await?;
            result.map(drop)
        })
}
/// A failed local startup after commit restores the previous document and keeps
/// the operation pending until that configuration has actually started.
pub async fn rollback_source(config: &Config, source: &Path) -> Result<Option<Config>> {
    let Some((pending, previous)) =
        crate::storage::activation::recovery_previous(&config.data_dir, source)?
    else {
        return Ok(None);
    };
    if pending.rollback {
        return Ok(None);
    }
    previous.validate()?;
    let (store, _) = crate::storage::Store::open(&config.data_dir)?;
    let mut operation = pending.operation;
    operation.error = Some(
        json!({"code":"configuration_startup_failed","message":"Committed settings could not start; previous settings were restored."}),
    );
    let result = store
        .activation(crate::storage::activation::Change::Rollback {
            operation: Box::new(operation),
        })
        .await;
    store.shutdown().await?;
    result?;
    crate::configuration_file::replace(source, &toml::to_string(&previous)?)?;
    Ok(Some(previous))
}
pub fn discovery(
    config: &Config,
    revision: i64,
    catalog_revision: &str,
    local_revision: &str,
    available: bool,
    policy: &crate::permissions::Policy,
) -> ApiResult<Value> {
    policy.require("read")?;
    if crate::configuration::authorize(policy).is_err()
        && crate::catalog_install::authorize(policy).is_err()
    {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "Global configuration or profile authority required.",
        ));
    }
    let mut items = vec![];
    for (name, permitted, configured) in [
        (
            "configuration.apply",
            crate::configuration::authorize(policy).is_ok(),
            true,
        ),
        (
            "configuration.network.set",
            crate::configuration::authorize(policy).is_ok(),
            true,
        ),
        (
            "configuration.networks.set",
            crate::configuration::authorize(policy).is_ok(),
            true,
        ),
        (
            "configuration.connectors.set",
            crate::configuration::authorize(policy).is_ok(),
            true,
        ),
        (
            crate::storage_migration::ACTION,
            crate::configuration::authorize(policy).is_ok(),
            true,
        ),
        (
            "catalog.install",
            crate::catalog_install::authorize(policy).is_ok(),
            config.catalog_repository.is_some(),
        ),
        (
            "catalog.activate",
            crate::catalog_install::authorize(policy).is_ok(),
            true,
        ),
        (
            "catalog.rollback",
            crate::catalog_install::authorize(policy).is_ok(),
            true,
        ),
        (
            "profile.local.install",
            crate::catalog_install::authorize(policy).is_ok(),
            true,
        ),
        (
            "profile.local.remove",
            crate::catalog_install::authorize(policy).is_ok(),
            true,
        ),
    ] {
        if !permitted {
            continue;
        }
        let mut item = serde_json::to_value(crate::actions::definition(name).unwrap()).unwrap();
        // Local profiles change through the application, without the configuration executor.
        if name.starts_with("profile.local.") {
            item["available"] = json!(true);
            item["revision"] = json!(local_revision);
            items.push(item);
            continue;
        }
        item["available"] = json!(available && configured);
        if matches!(name, "catalog.activate" | "catalog.rollback") {
            item["revision"] = json!(catalog_revision);
        }
        if !available {
            item["unavailable_reason"] = json!("configuration_executor_unavailable");
        } else if !configured {
            item["unavailable_reason"] = json!("catalog_repository_unconfigured");
        }
        items.push(item);
    }
    Ok(
        json!({"target":{"kind":"service","id":"daemon"},"revision":revision.to_string(),"items":items}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_keep_their_code_and_only_transient_ones_say_when_to_retry() {
        let unresolved = anyhow::Error::from(Refused(ApiError::new(
            409,
            "restore_unresolved",
            "Resolve coordinator restoration before changing its network settings.",
        )));
        let error = public_error(&unresolved, || json!({"code":"generic"}));
        assert_eq!(
            error,
            json!({"code":"restore_unresolved","message":"Resolve coordinator restoration before changing its network settings."})
        );
        let starting = anyhow::Error::from(Refused(ApiError::new(
            409,
            "network_transition_conflict",
            "A network is starting or stopping; change settings or catalogs when it has finished.",
        )));
        let error = public_error(&starting, || json!({"code":"generic"}));
        assert_eq!(error["code"], "network_transition_conflict");
        assert_eq!(error["retry_after_ms"], 1000);
        let failure = anyhow::Error::from(catalog::Failure::Dependency);
        assert_eq!(
            public_error(&failure, || json!({"code":"generic"}))["code"],
            "catalog_dependency_conflict"
        );
        let internal = anyhow::anyhow!("service is unavailable");
        assert_eq!(
            public_error(&internal, || json!({"code":"generic"})),
            json!({"code":"generic"})
        );
    }
}
