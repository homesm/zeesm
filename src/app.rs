#[path = "app_admission.rs"]
mod admission;
#[path = "app_archive_restore.rs"]
mod archive_restore;
#[path = "app_attach.rs"]
mod attach;
#[path = "app_automatic_start.rs"]
mod automatic_start;
#[path = "app_availability.rs"]
mod availability_tracking;
#[path = "app_backup.rs"]
mod backup;
#[path = "app_backup_refresh.rs"]
mod backup_refresh;
#[path = "app_backup_snapshot.rs"]
mod backup_snapshot;
#[path = "app_battery.rs"]
pub(crate) mod battery_planner;
#[path = "app_browser_password.rs"]
mod browser_password;
#[path = "app_catalog_install.rs"]
mod catalog_install;
#[path = "app_catalog_selection.rs"]
mod catalog_selection;
#[path = "app_channel_scan.rs"]
mod channel_scan;
#[path = "app_configuration.rs"]
mod configuration;
#[path = "app_credentials.rs"]
mod credentials;
#[path = "app_replacement.rs"]
mod device_replacement;
#[path = "app_failover.rs"]
mod failover;
#[path = "app_formation.rs"]
mod formation;
#[path = "app_group_rename.rs"]
mod group_rename;
#[path = "app_identities.rs"]
mod identities;
#[path = "app_import.rs"]
mod import;
#[path = "app_interview.rs"]
mod interview;
#[path = "app_last_actions.rs"]
mod last_actions;
#[path = "app_lifecycle.rs"]
mod lifecycle;
#[path = "app_local_profiles.rs"]
mod local_profile_changes;
#[path = "app_lumi.rs"]
mod lumi;
#[path = "app_management.rs"]
mod management_work;
#[path = "app_measurement.rs"]
mod measurement_readings;
#[path = "app_memory.rs"]
mod memory;
#[cfg(feature = "mqtt")]
#[path = "app_mqtt_management.rs"]
mod mqtt_management;
#[cfg(feature = "mqtt")]
#[path = "app_mqtt_requests.rs"]
mod mqtt_requests;
#[path = "app_network_removal.rs"]
mod network_removal;
#[path = "app_network_runtime.rs"]
mod network_runtime;
#[path = "app_network_settings.rs"]
mod network_settings;
#[path = "app_objects.rs"]
mod objects;
#[path = "app_ota_check.rs"]
mod ota_check;
#[path = "app_ota.rs"]
mod ota_jobs;
#[path = "app_ota_schedule.rs"]
mod ota_schedules;
#[path = "app_ota_version.rs"]
mod ota_versions;
#[path = "app_pages.rs"]
mod pages;
#[path = "app_reconnect.rs"]
mod reconnect;
#[path = "app_recovery.rs"]
mod recovery;
#[path = "app_rejoin.rs"]
mod rejoin;
#[path = "app_replay.rs"]
mod replay;
#[path = "app_operations.rs"]
mod retained_operations;
#[path = "app_saved_networks.rs"]
pub(crate) mod saving;
#[path = "app_scheduling.rs"]
pub(crate) mod scheduling;
#[path = "app_setup.rs"]
mod setup;
#[path = "app_shutdown.rs"]
mod shutdown;
#[path = "app_support.rs"]
mod support_recording;
#[path = "app_tuya_base.rs"]
mod tuya_base;
#[path = "app_ui_settings.rs"]
mod ui_settings;
pub use shutdown::{SHUTDOWN, ShutdownWarnings};
#[path = "app_stream_snapshot.rs"]
pub(crate) mod stream_snapshot;
use crate::profiles::{Catalog, Plan};
use crate::{
    config::Config,
    model::*,
    radio,
    storage::{Loaded, Store},
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    time::Instant,
};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

/// `device.refresh` reads one device's values at most this often.
const REFRESH_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
/// An admission commit slower than this is logged as a warning: the actor serves nothing
/// else while it waits (docs/decisions.md, "Operation admission commit").
const ADMISSION_COMMIT_WARNING: std::time::Duration = std::time::Duration::from_millis(500);
/// How often the periodic checkpoint commits changed state.
const CHECKPOINT: std::time::Duration = std::time::Duration::from_secs(30);
/// Readings are replaceable: they are saved with every fourth periodic checkpoint, two minutes
/// apart, because each save writes their table's pages to flash again.
const READINGS_CHECKPOINTS: u8 = 4;
/// Changed readings that are saved without waiting for their checkpoint.
const READINGS_PENDING: usize = 500;
/// [`CHECKPOINT`], which debug builds let tests shorten through `ZEESM_TEST_CHECKPOINT_MS`.
fn checkpoint_period() -> std::time::Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("ZEESM_TEST_CHECKPOINT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    CHECKPOINT
}

/// The MCP HTTP request an application call belongs to: its OAuth principal, configuration
/// fingerprint, token expiry and the token's scopes, which narrow the subject's configured
/// scopes for every check the call makes.
#[cfg(feature = "mcp")]
#[derive(Clone)]
struct OAuth {
    principal: String,
    fingerprint: [u8; 32],
    expires: i64,
    scopes: std::sync::Arc<[String]>,
}

#[derive(Clone)]
pub struct App {
    binding: Option<(String, crate::credentials::Authority)>,
    #[cfg(feature = "mcp")]
    oauth: Option<OAuth>,
    stopping: tokio::sync::watch::Sender<Option<tokio::time::Instant>>,
    stopped: tokio::sync::watch::Receiver<Option<Result<(), shutdown::Stopped>>>,
    tx: mpsc::Sender<Message>,
    admission: std::sync::Arc<tokio::sync::Semaphore>,
    updates: tokio::sync::watch::Receiver<u64>,
    snapshots: std::sync::Arc<tokio::sync::Semaphore>,
    pub(crate) outbound_bytes: std::sync::Arc<tokio::sync::Semaphore>,
    pub(crate) artifacts: crate::artifacts::Service,
    pub(crate) radio_checks: std::sync::Arc<crate::radio_check::Service>,
    /// Counts saves and loads of networks, which change the configuration file.
    memberships: tokio::sync::watch::Receiver<u64>,
    ota_identities: tokio::sync::watch::Receiver<BTreeMap<Uuid, crate::ota_index::Identity>>,
    sizing: std::sync::Arc<crate::sizing::Sizing>,
    /// Clients following the change stream; the replay ring keeps changes while any do.
    followers: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}
/// A client following the change stream, from [`App::follow`] until dropped.
pub struct Follower(std::sync::Arc<std::sync::atomic::AtomicUsize>);
impl Drop for Follower {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}
pub enum Action {
    ConfigurationControl(crate::configuration_apply::Command),
    Authenticate([u8; 32]),
    BootstrapMetadata,
    /// Public browser sign-in state; never reveals a code or verifier.
    SignInStatus,
    CheckSetupCode([u8; 32]),
    PasswordVerifier,
    OpenAccess,
    CommitPassword {
        proof: crate::browser_password::Proof,
        record: Box<crate::browser_password::Record>,
    },
    IssueSetupCode,
    /// Check that the principal holds a scope; for routes served outside operations.
    RequireScope(&'static str),
    /// Which daemon log lines the principal may read (`diagnostics`, network grants).
    LogAccess,
    /// The current stream cursor, for a live subscription that takes no snapshot.
    StreamCursor(crate::stream_filter::Filter),
    /// A configured radio's settings for a firmware check, and the network using it.
    RadioCheckTarget(Uuid),
    /// Saved firmware checks of the configured radios.
    RadioChecks,
    /// A radio check started or finished; published on the event stream.
    RadioCheckChanged(Uuid, Value),
    CredentialMetadata(Option<String>),
    IssueCredential(crate::credentials::Issue),
    RotateCredential {
        principal: String,
        request: crate::credentials::Rotate,
        bootstrap: bool,
    },
    #[cfg(feature = "zha")]
    Zha(crate::zha::Request),
    #[cfg(feature = "mqtt")]
    DiscoveryLedger(crate::mqtt_discovery::Request),
    #[cfg(feature = "mqtt")]
    MqttCommand {
        network: Uuid,
        name: String,
        verb: String,
        payload: Value,
        /// The endpoint of a `<device>/<endpoint>/set` topic.
        endpoint: Option<u8>,
    },
    /// The MQTT connector's change batch, with the last-hop LQI of each device whose state
    /// changed in it, so its state payloads carry `linkquality` without another request.
    #[cfg(feature = "mqtt")]
    MqttChanges {
        after: Option<Cursor>,
        filter: crate::stream_filter::Filter,
    },
    /// What the gateway knows of one network's devices beyond their components (firmware,
    /// node type, identify and OTA support, network address), their last-hop LQI and whether
    /// the backend reports LQI, read once per complete MQTT republication.
    #[cfg(feature = "mqtt")]
    MqttDeviceFacts(Uuid),
    /// The external identities imported for a network's devices, by IEEE address, read when
    /// the connector plans Home Assistant discovery.
    #[cfg(feature = "mqtt")]
    MqttIdentities(Uuid),
    /// A management request answered from data the gateway holds (network map, coordinator
    /// check).
    #[cfg(feature = "mqtt")]
    MqttQuery {
        network: Uuid,
        request: crate::mqtt_management::Request,
    },
    Authorize,
    ConfigurationAccess,
    ValidateConfiguration {
        candidate: Result<Box<Config>, crate::configuration::Issue>,
        base_fingerprint: Option<String>,
        base_revision: Option<String>,
        allocation_cost: usize,
    },
    Access,
    ValidateNetworkConfiguration(Box<crate::network_configuration::Prepared>),
    /// Read-only validation of local profile source and the devices it would apply to.
    ValidateLocalProfile(String),
    ArtifactAccess {
        kind: crate::artifacts::Kind,
        download: bool,
        id: Option<Uuid>,
    },
    Revoke {
        principal: String,
        request: CancellationRequest,
    },
    Query {
        collection: String,
        id: Option<String>,
        limit: usize,
        cursor: Option<String>,
    },
    Submit(OperationRequest),
    Discover(Target),
    #[cfg(feature = "mqtt")]
    MqttManagement {
        network: Uuid,
        key: Option<String>,
        payload_hash: String,
        request: crate::mqtt_management::Request,
        /// The step of a request made of several operations.
        step: u16,
    },
    Cancel {
        operation: Uuid,
        request: CancellationRequest,
    },
    Changes(Option<Cursor>),
    FilteredChanges {
        after: Option<Cursor>,
        filter: crate::stream_filter::Filter,
    },
    FreezeStreamSnapshot {
        filter: crate::stream_filter::Filter,
        /// Saved networks' records read outside the actor, bounded by `saving::SAVED_READS`.
        saved: Option<saving::Prefetched>,
        reply: oneshot::Sender<ApiResult<stream_snapshot::Frozen>>,
    },
    /// Battery-powered devices the principal may read, for a battery planner estimate, with
    /// the saved networks' devices from records read outside the actor.
    BatteryDevices {
        network: Option<String>,
        saved: Option<saving::Prefetched>,
        reply: oneshot::Sender<ApiResult<(Vec<Uuid>, Vec<battery_planner::SavedBattery>)>>,
    },
    /// Freeze a battery planner listing from storage estimates; returns its first page.
    BatteryPage {
        network: Option<String>,
        estimates: Vec<(Uuid, crate::battery::Estimate)>,
        saved: Vec<battery_planner::SavedBattery>,
        limit: usize,
    },
    /// The configuration in effect, including networks saved or loaded since it was read.
    CurrentConfiguration(oneshot::Sender<Box<Config>>),
    /// Read the image the device's OTA Upgrade client runs, once in this run, when zeesm does
    /// not know it; it arrives in [`App::ota_identities`].
    ReadOtaVersion(Uuid),
}
struct Message {
    credential_generation: Option<crate::credentials::Authority>,
    #[cfg(feature = "mcp")]
    oauth: Option<OAuth>,
    _admission: tokio::sync::OwnedSemaphorePermit,
    action: Action,
    principal: String,
    reply: oneshot::Sender<ApiResult<Value>>,
}
struct Snapshot {
    collection: String,
    principal: String,
    items: pages::Items,
    at: Cursor,
    created: Instant,
}
struct Discovery {
    resource: Resource,
    descriptor: radio::Descriptor,
    plan: Option<Plan>,
    changed: bool,
    reset_state: bool,
    /// Previous components the new definition drops or moves to another endpoint.
    gone: std::collections::BTreeSet<Uuid>,
}
#[path = "app_checkup.rs"]
mod checkup;
#[path = "app_confirmation.rs"]
mod confirmation;
#[path = "app_pairing.rs"]
mod pairing_admission;
#[path = "app_radio_check.rs"]
mod radio_check_actor;
#[path = "app_topology.rs"]
mod topology;
#[path = "app_traffic.rs"]
mod traffic_statistics;
struct Actor {
    credentials: crate::credentials::Registry,
    queue_budgets: scheduling::Budgets,
    stopping: tokio::sync::watch::Receiver<Option<tokio::time::Instant>>,
    config: Config,
    configuration_revision: i64,
    authorization_epoch: u64,
    setup_code: Option<crate::browser_password::SetupCode>,
    #[cfg(feature = "mcp")]
    mcp_fingerprint: [u8; 32],
    /// The OAuth principal and token scopes of the MCP HTTP call being handled.
    #[cfg(feature = "mcp")]
    token_scopes: Option<(String, std::sync::Arc<[String]>)>,
    configuration_requests: Option<mpsc::Sender<crate::configuration_apply::Work>>,
    configuration_work: Option<Uuid>,
    backup_network: Option<Uuid>,
    backup_refresh: BTreeMap<Uuid, backup_refresh::Schedule>,
    automatic_backup: Option<backup_refresh::Active>,
    /// Admitted coordinator commands that take the radio off its network's channel, by
    /// operation; an entry is dropped once its operation is no longer active.
    radio_holders: BTreeMap<Uuid, Uuid>,
    restores: BTreeMap<Uuid, crate::recovery::Intent>,
    /// Final native counter reading per stopping network, consumed by its checkpoint capture.
    closing_counters: BTreeMap<Uuid, crate::backup_radio::CounterEvidence>,
    creations: BTreeMap<Uuid, crate::formation::Intent>,
    /// Established networks whose loaded configuration file gives them a radio their coordinator
    /// state cannot move to: they stay stopped until their settings change.
    migration_blocked: std::collections::BTreeSet<Uuid>,
    configuration_pending: Option<crate::storage::activation::Pending>,
    /// Frozen stream snapshots still being delivered, by equivalence, for sharing.
    shared_snapshots: Vec<(String, std::sync::Weak<stream_snapshot::Shared>)>,
    /// A storage migration whose copy begins once the runtime stops.
    storage_migration: Option<Uuid>,
    inventory: Inventory,
    operations: crate::operation_log::Log,
    store: Store,
    radios: BTreeMap<Uuid, radio::Worker>,
    /// At most one device-driven firmware transfer per network.
    ota_jobs: BTreeMap<Uuid, ota_jobs::Job>,
    /// Each running worker's fast-poll target, which check-ins of an update's device follow;
    /// bounded by networks.
    fast_poll: BTreeMap<Uuid, std::sync::Arc<crate::ota::FastPoll>>,
    /// Fast Poll Stop commands of finished updates until the radio reports them.
    ota_stops: VecDeque<Uuid>,
    /// The one firmware update check in progress.
    ota_check: Option<ota_check::Check>,
    /// OTA identities devices reported since start, at most one per registered device, for
    /// those who follow them ([`App::ota_identities`]).
    ota_identities: tokio::sync::watch::Sender<BTreeMap<Uuid, crate::ota_index::Identity>>,
    /// The OTA client version reads callers asked for.
    ota_version_reads: ota_versions::Reads,
    /// Per device, the latest single-device check that found an update (MQTT installs).
    ota_checks: BTreeMap<Uuid, Uuid>,
    /// When to look at the firmware schedules again and which open windows wait.
    schedules: ota_schedules::Schedules,
    availability_tracker: availability_tracking::Tracker,
    /// Acknowledged commands waiting for their devices' reports (`confirm_within_ms`).
    confirmations: confirmation::Confirmations,
    /// When each device's values were last read by `device.refresh`, within [`REFRESH_EVERY`].
    refreshes: BTreeMap<Uuid, std::time::Instant>,
    /// Traffic statistics of the networks whose setting is on; empty, and holding no memory,
    /// while every network has it off.
    traffic: std::collections::HashMap<Uuid, crate::traffic::Table>,
    /// Measurement reads of devices that do not report them (`measurement_readings`).
    measurement_poll: measurement_readings::Poller,
    /// Time pushes and datapoint queries Tuya definitions ask for (`tuya_base`).
    tuya_base: tuya_base::TuyaBase,
    device_setup: BTreeMap<Uuid, setup::Job>,
    /// Automatic removal cleanup and reconciliation (`management_work`).
    management: management_work::Work,
    /// Running device replacements: operation ID to the replaced device.
    replacing: BTreeMap<Uuid, Uuid>,
    /// Direction of the IKEA arrow hold each component is in, for naming its release.
    arrow_holds: BTreeMap<Uuid, &'static str>,
    /// When each STYRBAR last released an arrow; its trailing On is not a press.
    arrow_released: BTreeMap<Uuid, std::time::Instant>,
    /// Recent sequence numbers of presses that upstream de-duplicates (Tuya, Hue remotes).
    recent_presses: crate::vendor_buttons::Recent,
    /// Each event component's latest action since the gateway started.
    last_actions: BTreeMap<Uuid, last_actions::LastAction>,
    /// Aqara/Xiaomi device requests, occupancy timers and rocker holds.
    lumi: lumi::Lumi,
    artifacts: crate::artifacts::Service,
    radio_checks: std::sync::Arc<crate::radio_check::Service>,
    radio_events: radio::events::Hub,
    network_transitions: BTreeMap<Uuid, network_runtime::Transition>,
    automatic_starts: BTreeMap<Uuid, automatic_start::Pending>,
    reconnects: BTreeMap<Uuid, reconnect::Lost>,
    /// Each running worker's switch for slow reconnection attempts; bounded by networks.
    reconnect_switches: BTreeMap<Uuid, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Running read-only start inspections, at most two.
    start_lanes: BTreeMap<Uuid, automatic_start::Lane>,
    /// Running stopped-coordinator captures, at most two, and stopped ones whose tasks have
    /// not ended yet.
    capture_lanes: BTreeMap<Uuid, network_runtime::CaptureLane>,
    released_captures: Vec<network_runtime::CaptureLane>,
    /// Captures Stop could not finish in its window, waiting for a lane; one per network.
    follow_ups: BTreeMap<Uuid, network_runtime::FollowUp>,
    switching: Option<failover::Active>,
    switch_queue: BTreeMap<Uuid, tokio::time::Instant>,
    probes: BTreeMap<Uuid, failover::Pacing>,
    probing: Option<(Uuid, Uuid)>,
    automatic_start: Option<automatic_start::Active>,
    topology_pending: BTreeMap<Uuid, crate::topology::Scan>,
    topology_sessions: BTreeMap<Uuid, Uuid>,
    topology_outcomes: BTreeMap<Uuid, Operation>,
    topology_retry: Option<tokio::time::Instant>,
    epoch: Uuid,
    /// When each network last became ready; read by the on-demand runtime summary.
    ready_since: BTreeMap<Uuid, std::time::Instant>,
    started: std::time::Instant,
    seq: u64,
    replay: replay::Ring,
    snapshots: BTreeMap<Uuid, Snapshot>,
    snapshot_quota: std::sync::Arc<tokio::sync::Semaphore>,
    outbound_bytes: std::sync::Arc<tokio::sync::Semaphore>,
    dirty: bool,
    dirty_observations: std::collections::BTreeSet<String>,
    /// Periodic checkpoints since the readings were last saved.
    readings_waited: u8,
    /// First battery readings of the day awaiting the next checkpoint.
    battery_pending: Vec<crate::battery::Pending>,
    checkpoint_retry: Option<Instant>,
    catalog: std::sync::Arc<Catalog>,
    plans: BTreeMap<Uuid, Plan>,
    selected_catalog: Option<crate::catalog_selection::Point>,
    catalog_trust: String,
    retired_catalog: Option<catalog_selection::Retired>,
    radio_index: BTreeMap<(Uuid, String), Uuid>,
    /// Join addresses of devices whose interview failed, until a descriptor is recorded.
    /// Bounded by the inventory; not persisted because addresses change after rejoin.
    interview_addresses: BTreeMap<Uuid, u16>,
    /// Last interview outcome per device for its page: what a rebuild removed, or why a
    /// new definition was not applied. Bounded by the inventory; not persisted.
    interview_outcomes: BTreeMap<Uuid, Value>,
    /// Set while automatic device setup submits, so its bindings record their origin.
    setup_submission: bool,
    /// Active interview operations that start the device from scratch (`keep: false`).
    reset_interviews: std::collections::BTreeSet<Uuid>,
    updates: tokio::sync::watch::Sender<u64>,
    /// The configuration file this daemon rewrites when networks are saved or loaded.
    source: Option<std::path::PathBuf>,
    /// Whether loaded networks that are stopped and idle are saved to disk; the HomeSM module
    /// role keeps them loaded ([`App::start_keeping_networks`]).
    save_stopped: bool,
    membership: tokio::sync::watch::Sender<u64>,
    /// When each loaded, stopped and idle network is saved to disk.
    saving: BTreeMap<Uuid, tokio::time::Instant>,
    saving_checked: Option<tokio::time::Instant>,
    /// The runtime summary's latest memory parts.
    memory_parts: Option<memory::Measured>,
    saving_recheck: Option<tokio::time::Instant>,
    /// Devices saved networks hold on disk; they count toward the device limit.
    saved_devices: usize,
    /// Starts of saved networks waiting for the configuration executor.
    pending_loads: BTreeMap<Uuid, saving::PendingLoad>,
    /// Recent configuration revisions that only saved or loaded a network.
    memberships: VecDeque<saving::Membership>,
    /// Shared pools sized from the running networks and loaded devices.
    sizing: std::sync::Arc<crate::sizing::Sizing>,
    /// Recent Touchlink starts per network, for its rate limit.
    touchlink_starts: crate::touchlink::Starts,
    /// Profiles installed on this gateway: the second matching layer.
    local_profiles: crate::local_profiles::Set,
}
fn profile_components(
    id: Uuid,
    descriptor: &radio::Descriptor,
    plan: Option<&Plan>,
    existing: &[Component],
) -> Vec<Component> {
    plan.map(|p| {
        p.profile
            .components
            .iter()
            .map(|c| {
                let endpoint = p
                    .profile
                    .mappings
                    .iter()
                    .find(|m| m.component == c.key)
                    .map(|m| m.endpoint)
                    .or_else(|| {
                        p.profile
                            .events
                            .iter()
                            .find(|m| m.component == c.key)
                            .map(|m| m.endpoint)
                    })
                    .or_else(|| p.profile.custom_endpoint(&c.key))
                    .unwrap_or(descriptor.endpoint);
                Component {
                    id: existing
                        .iter()
                        .find(|old| old.key == c.key)
                        .map_or_else(|| Uuid::new_v5(&id, c.key.as_bytes()), |old| old.id),
                    key: c.key.clone(),
                    endpoint,
                    capabilities: c
                        .capabilities
                        .iter()
                        .map(|s| {
                            let mut definition = if s == "zeesm.button@1" {
                                crate::device_events::capability(
                                    p.profile
                                        .events
                                        .iter()
                                        .filter(|m| m.component == c.key)
                                        .flat_map(|m| m.actions.iter().cloned()),
                                )
                            } else if s == crate::profiles::DATAPOINTS_CAPABILITY {
                                p.profile.datapoints_capability(&c.key)
                            } else if s == crate::profiles::ATTRIBUTES_CAPABILITY {
                                p.profile.attributes_capability(&c.key)
                            } else {
                                capability(s)
                            };
                            crate::color::device_limits(&mut definition, descriptor, endpoint);
                            crate::cover::device_limits(
                                &mut definition,
                                crate::cover::kind(&descriptor.manufacturer, &descriptor.model),
                                descriptor.endpoints().iter().any(|e| {
                                    e.input_clusters.contains(&crate::cover::WINDOW_COVERING)
                                }),
                            );
                            definition.into()
                        })
                        .collect(),
                }
            })
            .collect()
    })
    .unwrap_or_default()
}
impl App {
    pub async fn start(config: Config) -> anyhow::Result<Self> {
        Self::start_inner(config, None, None, true).await
    }
    /// Run with the configuration executor. `source` is the configuration file, which the
    /// daemon also rewrites when it saves stopped networks to disk or loads them back.
    pub async fn start_managed(
        config: Config,
        requests: mpsc::Sender<crate::configuration_apply::Work>,
        source: std::path::PathBuf,
    ) -> anyhow::Result<Self> {
        Self::start_inner(config, Some(requests), Some(source), true).await
    }
    /// Run with the configuration executor as [`App::start_managed`] does, keeping every
    /// network in the configuration file and in memory while it is stopped: the HomeSM
    /// module role, whose networks are the entries of its settings file, which its set-up
    /// conversations read. A network saved to disk earlier still loads on request.
    #[cfg(feature = "homesm-module")]
    pub async fn start_keeping_networks(
        config: Config,
        requests: mpsc::Sender<crate::configuration_apply::Work>,
        source: std::path::PathBuf,
    ) -> anyhow::Result<Self> {
        Self::start_inner(config, Some(requests), Some(source), false).await
    }
    async fn start_inner(
        config: Config,
        configuration_requests: Option<mpsc::Sender<crate::configuration_apply::Work>>,
        source: Option<std::path::PathBuf>,
        save_stopped: bool,
    ) -> anyhow::Result<Self> {
        crate::logging::configure(config.networks.iter().map(|n| (n.id, n.logging.as_ref())));
        let credentials = crate::credentials::Registry::load(&config)?;
        let development = if let Some(path) = config.development_catalog.clone() {
            let directory = config.data_dir.clone();
            tokio::task::spawn_blocking(move || -> anyhow::Result<Option<Catalog>> {
                if Store::catalog_selected(&directory)? {
                    return Ok(None);
                }
                let catalog = Catalog::load(&path)?;
                anyhow::ensure!(
                    catalog.owned_bytes() <= 4 * 1024 * 1024,
                    "resident catalog index exceeds budget"
                );
                Ok(Some(catalog))
            })
            .await??
        } else {
            None
        };
        let (
            store,
            Loaded {
                mut inventory,
                operations,
                activation,
                restores,
                creations,
                saved,
                local_profiles,
            },
        ) = Store::open(&config.data_dir)?;
        let local_profiles = match crate::local_profiles::Set::load(&local_profiles) {
            Ok(set) => set,
            Err(error) => {
                store.shutdown().await?;
                return Err(error);
            }
        };
        #[cfg(feature = "radio-zhs")]
        crate::backends::zhs_state::set_directory(config.data_dir.join("zhs"));
        #[cfg(feature = "green-power")]
        crate::backends::green_power::set_directory(config.data_dir.join("green-power"));
        let selected = crate::catalog_activation::selected(&store, &config).await;
        let (catalog, selected_catalog, catalog_trust) = match selected {
            Ok(Some((catalog, point, trust))) => (catalog, Some(point), trust),
            Ok(None) => {
                if config.development_catalog.is_some() && development.is_none() {
                    store.shutdown().await?;
                    anyhow::bail!("catalog selection changed during startup preparation");
                }
                let catalog = development.unwrap_or_else(Catalog::builtin);
                if catalog.owned_bytes() > 4 * 1024 * 1024 {
                    anyhow::bail!("resident catalog index exceeds budget");
                }
                (
                    std::sync::Arc::new(catalog),
                    None,
                    if config.development_catalog.is_some() {
                        "unsigned-development"
                    } else {
                        "bundled"
                    }
                    .into(),
                )
            }
            Err(error) => {
                store.shutdown().await?;
                return Err(error);
            }
        };
        crate::credentials::validate_inventory(&config, &inventory)?;
        for value in inventory.state.values_mut() {
            value.stale = true;
        }
        for resource in inventory.resources.values_mut() {
            resource.availability = "unavailable".into();
            let descriptor = inventory.descriptors.get(&resource.id);
            resource.interview =
                descriptor.map_or(InterviewStatus::Failed, |d| d.interview_status());
            // A device identified after it was stored under the placeholder takes its name now.
            if let Some(d) = descriptor
                && resource.name == radio::UNIDENTIFIED_MODEL
                && let Some(name) = interview::follow_name(resource, Some(d), d)
            {
                resource.name = name;
                resource.revision = (resource.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
            }
        }
        // A network's own coordinator is not one of its devices; records that name it go.
        for id in interview::drop_coordinator_records(&mut inventory) {
            tracing::warn!(resource = %id, "a device record of the network's own coordinator was removed");
        }
        let (tx, mut rx) = mpsc::channel::<Message>(256);
        let (event_tx, mut events) = radio::events::channel();
        let radio_index = inventory
            .resources
            .values()
            .filter_map(|r| {
                r.external_ids
                    .ieee()
                    .map(|ieee| ((r.network_id, ieee.to_string()), r.id))
            })
            .collect();
        let (update_tx, update_rx) = tokio::sync::watch::channel(0);
        let followers = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (membership, memberships) = tokio::sync::watch::channel(0);
        let (ota_identities, ota_identities_rx) = tokio::sync::watch::channel(BTreeMap::new());
        let (stopping, mut shutdown_request) = tokio::sync::watch::channel(None);
        let (shutdown_done, stopped) = tokio::sync::watch::channel(None);
        let snapshot_quota = std::sync::Arc::new(tokio::sync::Semaphore::new(2));
        // Shared pools start sized for the networks that start with the gateway and the
        // devices loaded now, and follow the load from then on.
        let sizing = crate::sizing::Sizing::new(1);
        sizing.resize(sizing.units_for(
            config.networks.iter().filter(|n| n.autostart).count(),
            inventory.resources.len(),
        ));
        // Retained snapshots and MQTT publication ownership share one pool.
        // Unused permits allocate no payload storage; optional connectors only
        // receive a handle when initialized.
        let outbound_bytes = sizing.outbound.semaphore();
        let artifacts =
            crate::artifacts::Service::new(store.clone(), config.data_dir.join("artifacts"));
        let radio_checks = crate::radio_check::Service::open(&config.data_dir);
        let managed = configuration_requests.is_some();
        let mut actor = Actor {
            credentials,
            queue_budgets: Default::default(),
            stopping: shutdown_request.clone(),
            config: config.clone(),
            configuration_revision: 0,
            authorization_epoch: 0,
            setup_code: None,
            #[cfg(feature = "mcp")]
            mcp_fingerprint: config.mcp.fingerprint(),
            #[cfg(feature = "mcp")]
            token_scopes: None,
            backup_network: None,
            backup_refresh: BTreeMap::new(),
            automatic_backup: None,
            radio_holders: BTreeMap::new(),
            restores,
            closing_counters: BTreeMap::new(),
            creations,
            migration_blocked: Default::default(),
            configuration_work: activation
                .as_ref()
                .map(|pending| pending.operation.operation_id),
            configuration_pending: activation,
            storage_migration: None,
            shared_snapshots: Vec::new(),
            configuration_requests,
            inventory,
            operations,
            store,
            radios: BTreeMap::new(),
            ota_jobs: BTreeMap::new(),
            fast_poll: BTreeMap::new(),
            ota_stops: VecDeque::new(),
            ota_check: None,
            ota_identities,
            ota_version_reads: Default::default(),
            ota_checks: BTreeMap::new(),
            schedules: ota_schedules::Schedules::starting(),
            availability_tracker: Default::default(),
            confirmations: Default::default(),
            refreshes: BTreeMap::new(),
            traffic: std::collections::HashMap::new(),
            measurement_poll: Default::default(),
            tuya_base: Default::default(),
            device_setup: BTreeMap::new(),
            management: Default::default(),
            replacing: BTreeMap::new(),
            lumi: lumi::Lumi::default(),
            arrow_holds: BTreeMap::new(),
            arrow_released: BTreeMap::new(),
            recent_presses: Default::default(),
            last_actions: BTreeMap::new(),
            artifacts: artifacts.clone(),
            radio_checks: radio_checks.clone(),
            radio_events: event_tx,
            network_transitions: BTreeMap::new(),
            automatic_starts: BTreeMap::new(),
            reconnects: BTreeMap::new(),
            reconnect_switches: BTreeMap::new(),
            start_lanes: BTreeMap::new(),
            capture_lanes: BTreeMap::new(),
            released_captures: Vec::new(),
            follow_ups: BTreeMap::new(),
            switching: None,
            switch_queue: BTreeMap::new(),
            probes: BTreeMap::new(),
            probing: None,
            automatic_start: None,
            topology_pending: BTreeMap::new(),
            topology_sessions: BTreeMap::new(),
            topology_outcomes: BTreeMap::new(),
            topology_retry: None,
            epoch: Uuid::new_v4(),
            ready_since: BTreeMap::new(),
            started: crate::runtime_summary::started().0,
            seq: 0,
            replay: replay::Ring::new(followers.clone()),
            snapshots: BTreeMap::new(),
            snapshot_quota: snapshot_quota.clone(),
            outbound_bytes: outbound_bytes.clone(),
            dirty: false,
            dirty_observations: Default::default(),
            readings_waited: 0,
            battery_pending: Vec::new(),
            checkpoint_retry: None,
            catalog,
            selected_catalog,
            catalog_trust,
            retired_catalog: None,
            plans: BTreeMap::new(),
            radio_index,
            interview_addresses: BTreeMap::new(),
            interview_outcomes: BTreeMap::new(),
            setup_submission: false,
            reset_interviews: Default::default(),
            updates: update_tx,
            // Unmanaged runs have no file to move networks out of; they keep them loaded.
            source: source.filter(|_| managed),
            save_stopped,
            membership,
            saving: BTreeMap::new(),
            saving_checked: None,
            memory_parts: None,
            saving_recheck: None,
            saved_devices: 0,
            pending_loads: BTreeMap::new(),
            memberships: VecDeque::new(),
            sizing: sizing.clone(),
            touchlink_starts: Default::default(),
            local_profiles,
        };
        if let Err(error) = actor.recover_catalog().await {
            actor.store.shutdown().await?;
            return Err(error);
        }
        actor.traffic_configure();
        for mut op in actor.operations.values().cloned().collect::<Vec<_>>() {
            if actor
                .configuration_pending
                .as_ref()
                .is_some_and(|pending| pending.operation.operation_id == op.operation_id)
            {
                continue;
            }
            if op.active() && op.action == crate::storage_migration::ACTION {
                // The copy ran between two processes: its report in the directory this
                // process uses says how it ended.
                crate::storage_migration::outcome(&actor.config.data_dir, &mut op)?;
                actor.store.commit(vec![op.clone()], None).await?;
                crate::storage_migration::reported(&actor.config.data_dir)?;
            } else if op.active()
                && matches!(op.action.as_str(), "catalog.activate" | "catalog.rollback")
            {
                // A selection commits with its outcome in one transaction: one still running
                // was not applied, and the previous selection stays active.
                op.status = "failed".into();
                op.updated_at = now();
                op.error = Some(
                    json!({"code":"catalog_selection_interrupted","message":"The gateway stopped before the catalog selection was committed; the previous selection stays active."}),
                );
                actor.store.commit(vec![op.clone()], None).await?;
            } else if op.status == "running"
                && op
                    .progress
                    .as_ref()
                    .is_some_and(|p| p.stage == confirmation::STAGE)
            {
                // The device acknowledged it; the stop ended the wait for its report.
                op.status = "succeeded".into();
                op.progress = None;
                op.updated_at = now();
                actor.store.commit(vec![op.clone()], None).await?;
            } else if op.active() {
                op.status = "unknown".into();
                op.updated_at = now();
                op.error = Some(
                    json!({"code":"interrupted","message":"daemon stopped before final outcome; not retransmitted"}),
                );
                if op.action == "device.replace" {
                    // Finished steps stay; the journal lets a retry continue with the rest.
                    crate::replacement::interrupted(&mut op);
                }
                crate::groups::interrupted(&mut actor.inventory, op.operation_id, "unknown");
                crate::bindings::interrupted(&mut actor.inventory, op.operation_id, "unknown");
                crate::scenes::interrupted(&mut actor.inventory, op.operation_id, "unknown");
                actor
                    .store
                    .commit(vec![op.clone()], Some(actor.inventory.clone()))
                    .await?;
            }
            actor.operations.insert(op.operation_id, op);
        }
        actor.start_management();
        // A network interrupted while moving to or from its saved row is loaded first.
        actor.reconcile_saved(saved).await?;
        actor.saved_devices = actor.saved_device_count().await?;
        let config = actor.config.clone();
        for saved in &config.networks {
            let resolved = config.resolved_network(saved);
            let n = resolved.as_ref().unwrap_or(saved);
            actor.inventory.networks.entry(n.id).or_insert(Network {
                coordinator_id: saved
                    .coordinator_id
                    .or_else(|| resolved.as_ref().map(|_| saved.id)),
                coordinator_name: config.coordinator_name(saved),
                identity_coordinator_id: None,
                id: n.id,
                name: n.name.clone(),
                backend: n.backend.clone(),
                state: "startup".into(),
                revision: "1".into(),
                channel: 15,
                permit_join_until: None,
                permit_join_scope: None,
                permit_join_via: None,
                firmware: None,
                firmware_version: None,
                zigbee_version: None,
                zigbee4_keys: None,
                coordinator_identity: None,
                error: None,
                capabilities: None,
                diagnostic: None,
                autostart: n.autostart,
                reconnect: n.reconnect,
                reconnect_limit_seconds: n.reconnect_limit_seconds,
                reconnect_status: None,
                on_backup: None,
                key_table: None,
                security: None,
                transmit_power_dbm: n.transmit_power_dbm,
                desired_state: if n.autostart { "running" } else { "stopped" }.into(),
                lifecycle_operation: None,
                progress: None,
                saved: false,
                device_count: None,
                blank_radio: None,
            });
            if let Some(record) = actor.inventory.networks.get_mut(&n.id)
                && record.name != n.name
            {
                record.name = n.name.clone();
                record.revision = record
                    .revision
                    .parse::<u64>()?
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("network revision exhausted"))?
                    .to_string();
            }
            // A network on its backup radio keeps naming the main radio in its settings.
            let backup = actor
                .inventory
                .networks
                .get(&n.id)
                .and_then(|old| old.on_backup.as_ref())
                .map(|run| run.backup_coordinator_id);
            // A loaded file changes an established network's radio as a settings change would:
            // a radio its checkpoint can move onto gives the record its driver and waits for
            // `network.recover`; any other radio leaves the record as it was, and the network
            // stays stopped with `migration_required` until its settings change.
            let configured_backend = n.backend.clone();
            let blocked = actor.inventory.networks.get(&n.id).is_some_and(|old| {
                old.coordinator_identity.is_some()
                    && !configured_backend.is_empty()
                    && !crate::network_configuration::movable_between(
                        &old.backend,
                        &configured_backend,
                    )
                    && (old.backend != configured_backend
                        || backup.unwrap_or(saved.coordinator_id.unwrap_or(saved.id))
                            != old
                                .identity_coordinator_id
                                .or(old.coordinator_id)
                                .unwrap_or(old.id))
            });
            if blocked {
                tracing::warn!(network=%n.id, backend=%configured_backend, "the configuration gives an established network a radio its coordinator state cannot move to; the network stays stopped");
                actor.migration_blocked.insert(n.id);
            }
            let autostart = n.autostart;
            if let Some(n) = actor.inventory.networks.get_mut(&n.id) {
                if !blocked {
                    n.coordinator_id = backup.or_else(|| {
                        saved
                            .coordinator_id
                            .or_else(|| resolved.as_ref().map(|_| saved.id))
                    });
                    n.coordinator_name = match backup {
                        Some(id) => config.radio(id).map(|r| r.name()),
                        None => config.coordinator_name(saved),
                    };
                    if !configured_backend.is_empty() && n.backend != configured_backend {
                        n.backend = configured_backend.clone();
                        n.revision = n
                            .revision
                            .parse::<u64>()?
                            .checked_add(1)
                            .ok_or_else(|| anyhow::anyhow!("network revision exhausted"))?
                            .to_string();
                    }
                }
                n.autostart = autostart;
                n.reconnect = saved.reconnect;
                n.reconnect_limit_seconds = saved.reconnect_limit_seconds;
                n.reconnect_status = None;
                n.transmit_power_dbm = saved.transmit_power_dbm;
                n.desired_state = if autostart { "running" } else { "stopped" }.into();
                n.lifecycle_operation = None;
                n.progress = None;
                n.state = if autostart { "startup" } else { "stopped" }.into();
                n.close_pairing();
                n.capabilities = None;
                n.diagnostic = None;
                n.blank_radio = None;
                n.error = None;
                if let Some(intent) = actor.creations.get(&n.id) {
                    n.state = "stopped".into();
                    n.desired_state = "stopped".into();
                    n.lifecycle_operation = Some(intent.operation_id);
                    n.error =
                        Some("Network creation requires reconciliation before starting.".into());
                }
                if let Some(intent) = actor.restores.get(&n.id) {
                    n.state = "stopped".into();
                    n.desired_state = if autostart
                        && saved.recovery == crate::config::RecoveryPolicy::RestoreBlank
                        && actor.configuration_requests.is_some()
                        && crate::backup_radio::restore_supported(&n.backend)
                    {
                        "running"
                    } else {
                        "stopped"
                    }
                    .into();
                    n.lifecycle_operation = Some(intent.operation_id);
                    n.error=Some("Coordinator restore requires verified recovery before this network can start.".into());
                }
                if blocked {
                    n.state = "stopped".into();
                    n.desired_state = "stopped".into();
                    n.diagnostic = Some(CoordinatorDiagnostic::MigrationRequired);
                    n.error = Some(CoordinatorDiagnostic::MigrationRequired.message().into());
                }
            }
        }
        actor.prune_operations().await?;
        actor.store.inventory(actor.inventory.clone()).await?;
        actor.configuration_revision = actor.store.configuration(&config).await?;
        actor.ensure_setup_code();
        if actor.config.ui.enabled
            && actor
                .inventory
                .browser_password
                .as_ref()
                .is_some_and(|p| p.open)
        {
            tracing::warn!("web UI open access: browser sessions need no password");
        }
        // No radio side effect precedes the durable startup configuration.
        for n in config.networks.iter().filter(|n| n.autostart) {
            if (!actor.restores.contains_key(&n.id) || actor.automatic_restore_enabled(n.id))
                && !actor.creations.contains_key(&n.id)
                && !actor.migration_blocked.contains(&n.id)
                && actor.pending_switch(n.id).is_none()
            {
                actor.start_network_worker(n.id).await?;
            }
        }
        actor.resume_failover();
        tokio::spawn(async move {
            let mut checkpoint = tokio::time::interval(checkpoint_period());
            loop {
                tokio::select! {
                                    _=shutdown_request.changed()=>{
                                        let requested=*shutdown_request.borrow();
                                        if let Some(start)=requested {
                                            rx.close();
                                            while let Ok(msg)=rx.try_recv(){let _=msg.reply.send(shutdown::unavailable());}
                                            let result=actor.shutdown(start,&mut events).await.map_err(shutdown::Stopped::from);
                                            let _=shutdown_done.send(Some(result));break;
                                        }
                                    }
                                    Some(msg)=rx.recv() => {
                                        if actor.stopping.borrow().is_some(){let _=msg.reply.send(shutdown::unavailable());continue;}
                                        #[cfg(feature="mcp")]
                                        if let Some(oauth)=&msg.oauth
                                            && (oauth.fingerprint!=actor.mcp_fingerprint || oauth.expires<=Utc::now().timestamp() || actor.policy(&msg.principal).is_err()) {
                                                let _=msg.reply.send(Err(crate::credentials::unavailable()));continue;
                                        }
                                        if let Some(authority)=msg.credential_generation {
                                            if authority.epoch!=actor.authorization_epoch {let _=msg.reply.send(Err(crate::credentials::unavailable()));continue;}
                                            let checked=if authority.password {actor.password_authority(&msg.principal,authority.generation)} else {actor.credential_authority(&msg.principal,authority.generation)};
                                            if let Err(error)=checked {let _=msg.reply.send(Err(error));continue;}
                                        }
                                        actor.snapshots.retain(|_,s|s.created.elapsed().as_secs()<10);
                                        if (actor.configuration_pending.is_some() && !actor.independent_configuration() || actor.storage_migration.is_some()) && configuration::mutation(&msg.action) {let _=msg.reply.send(Err(ApiError::new(503,"configuration_activating","Configuration activation is in progress; retry after it completes.")));continue;}
                                        // Token scopes narrow this call's checks only; queued work is rechecked later
                                        // against the subject's configured scopes.
                                        #[cfg(feature="mcp")]
                                        {actor.token_scopes=msg.oauth.as_ref().map(|oauth|(oauth.principal.clone(),oauth.scopes.clone()));}
                                        let result=match msg.action {
                                            Action::ConfigurationControl(command)=>actor.configuration_control(command).await,
                                            Action::Authenticate(hash)=>actor.authenticate(&hash),
                                            Action::SignInStatus=>actor.sign_in_status(),
                                            Action::CheckSetupCode(hash)=>actor.check_setup_code(&hash),
                                            Action::OpenAccess=>actor.open_access(),
                                            Action::PasswordVerifier=>actor.password_verifier().map(|(record,epoch)|json!({"record":record,"epoch":epoch})),
                                            Action::CommitPassword{proof,record}=>actor.commit_password(proof,*record).await,
                                            Action::IssueSetupCode=>actor.issue_setup_code(&msg.principal),
                                            Action::BootstrapMetadata=>Ok(json!({"principal":"admin","revision":crate::credentials::generation(&actor.inventory,"admin").to_string(),"credential":crate::credentials::metadata(&actor.config,&actor.inventory,"admin")})),
                                            Action::RequireScope(scope)=>actor.policy(&msg.principal).and_then(|p|p.require(scope)).map(|_|json!({})),
                                            Action::LogAccess=>actor.policy(&msg.principal).and_then(|p|crate::logging::ring::access(&p)).map(|access|json!(access)),
                                            Action::StreamCursor(filter)=>actor.stream_cursor(&msg.principal,&filter),
                                            Action::RadioCheckTarget(id)=>actor.radio_check_target(&msg.principal,id),
                                            Action::RadioChecks=>actor.radio_checks_view(&msg.principal),
                                            Action::RadioCheckChanged(id,value)=>actor.policy(&msg.principal).and_then(|p|crate::configuration::authorize(&p)).and_then(|_|actor.radio_check_changed(id,value)),
                                            Action::CredentialMetadata(name)=>actor.credential_metadata(&msg.principal,name.as_deref()),
                                            Action::IssueCredential(request)=>actor.issue_credential(&msg.principal,request).await,
                                            Action::RotateCredential{principal,request,bootstrap}=>actor.rotate_credential(&msg.principal,&principal,request,bootstrap).await,
                                            #[cfg(feature="mqtt")]
                                            Action::DiscoveryLedger(request)=>actor.discovery_ledger(&msg.principal,request).await,
                                            #[cfg(feature="zha")]
                                            Action::Zha(request)=>actor.zha(&msg.principal,request).await,
                                            #[cfg(feature="mqtt")]
                                            Action::MqttCommand{network,name,verb,payload,endpoint}=>actor.mqtt_command(&msg.principal,network,&name,&verb,&payload,endpoint).await,
                                            #[cfg(feature="mqtt")]
                                            Action::MqttChanges{after,filter}=>actor.mqtt_changes(&msg.principal,after,&filter),
                                            #[cfg(feature="mqtt")]
                                            Action::MqttDeviceFacts(network)=>actor.mqtt_device_facts(&msg.principal,network),
                                            #[cfg(feature="mqtt")]
                                            Action::MqttIdentities(network)=>actor.mqtt_identities(&msg.principal,network).await,
                                            #[cfg(feature="mqtt")]
                                            Action::MqttQuery{network,request}=>actor.mqtt_query(&msg.principal,network,&request),
                                            Action::Authorize=>actor.policy(&msg.principal).map(|_|json!({})),
                                            Action::ConfigurationAccess=>actor.policy(&msg.principal).and_then(|p|{crate::configuration::authorize(&p)?;Ok(json!({}))}),
                                            Action::ValidateConfiguration{candidate,base_fingerprint,base_revision,..}=>actor.review_configuration(&msg.principal,candidate,base_fingerprint,base_revision).await,
                                            Action::ValidateNetworkConfiguration(draft)=>actor.review_network_configuration(&msg.principal,*draft).await,
                                            Action::ValidateLocalProfile(source)=>match actor.policy(&msg.principal).and_then(|p|{p.require("read")?;p.require("profiles.manage")?;Ok(p)}) {
                                                Ok(policy)=>actor.validate_local_profile(&policy,&source).await,
                                                Err(error)=>Err(error),
                                            },
                                            Action::Access=>actor.policy(&msg.principal).map(|p|json!({"principal":msg.principal,"scopes":p.scopes})),
                                            Action::ArtifactAccess{kind,download,id}=>actor.policy(&msg.principal).and_then(|p|{p.require(kind.scope())?;if download {p.require("read")?;}
                                                if kind==crate::artifacts::Kind::BackupExport {
                                                    let op=id.and_then(|id|actor.operations.metadata(&id)).filter(|o|o.status=="succeeded" && o.target.kind()=="network" && p.target(&actor.inventory,&o.target.target())).ok_or_else(||ApiError::new(404,"not_found","backup artifact unavailable in current scope"))?;
                                                    if !p.admin && op.principal_id.as_ref()!=msg.principal {return Err(ApiError::new(404,"not_found","backup artifact unavailable"));}
                                                }
                                                Ok(json!({"administrator":p.admin}))}),
                                            Action::Revoke{principal,request}=>actor.revoke(&msg.principal,&principal,request).await,
                                            Action::Query { collection,id,limit,cursor } => actor.query(&msg.principal,&collection,id,limit,cursor).await,
                                            Action::Submit(request) => actor.submit(&msg.principal,request).await,
                                            Action::Discover(target)=>match actor.saved_inventory(&target).await {
                                                Ok(saved)=>actor.policy(&msg.principal).and_then(|p|if target.kind=="service" && target.id=="daemon" {
                                                    crate::configuration_apply::discovery(&actor.config,actor.configuration_revision,actor.inventory.catalog_revision(),&actor.local_profiles.revision(),actor.configuration_requests.is_some(),&p)
                                                } else {crate::actions::discover(saved.as_ref().unwrap_or(&actor.inventory),&p,&target)}),
                                                Err(error)=>Err(error),
                                            },
                                            #[cfg(feature="mqtt")]
                                            Action::MqttManagement{network,key,payload_hash,request,step}=>actor.mqtt_management(&msg.principal,network,request,key,payload_hash,step).await,
                                            Action::Cancel{operation,request}=>actor.cancel(&msg.principal,operation,request).await,
                                            Action::Changes(after) => actor.changes(&msg.principal,after,&Default::default()),
                                            Action::FilteredChanges{after,filter}=>actor.changes(&msg.principal,after,&filter),
                                            Action::FreezeStreamSnapshot{filter,saved,reply}=>{if !reply.is_closed(){let frozen=match actor.shared_stream_snapshot(&msg.principal,&filter){Ok(Some(shared))=>Ok(shared),Ok(None)=>{let saved=actor.saved_for_snapshot(&msg.principal,&filter,saved).await;saved.and_then(|saved|actor.freeze_stream_snapshot(&msg.principal,&filter,saved))},Err(error)=>Err(error)};let _=reply.send(frozen);}Ok(Value::Null)},
                                            Action::CurrentConfiguration(reply)=>{let _=reply.send(Box::new(actor.config.clone()));Ok(Value::Null)},
                                            Action::ReadOtaVersion(resource)=>actor.read_ota_version(&msg.principal,resource),
                                            Action::BatteryDevices{network,saved,reply}=>{let result=actor.battery_devices(&msg.principal,network.as_deref(),saved).await;if !reply.is_closed(){let _=reply.send(result);}Ok(Value::Null)},
                                            Action::BatteryPage{network,estimates,saved,limit}=>actor.battery_page(&msg.principal,network.as_deref(),estimates,saved,limit).await,
                                        };
                                        #[cfg(feature="mcp")]
                                        {actor.token_scopes=None;}
                                        drop(msg._admission);let _=msg.reply.send(result);
                                    }
                                    Some(event)=events.recv() => { if actor.current_radio_event(&event) && let Err(error)=actor.network_radio_event(event.event).await { tracing::error!(%error,"coordinator event could not be persisted"); }
                if actor.dirty_observations.len()>=READINGS_PENDING {actor.checkpoint().await;} }
                                    _=network_runtime::wait(actor.network_deadline()) => {}
                                    _=network_runtime::wait(actor.topology_retry) => {}
                                    _=network_runtime::wait(actor.backup_deadline()) => {}
                                    _=network_runtime::wait(actor.setup_deadline()) => {}
                                    _=network_runtime::wait(actor.management_deadline()) => {}
                                    _=network_runtime::wait(actor.lumi_deadline()) => {actor.lumi_tick();}
                                    _=network_runtime::wait(actor.measurement_zero_deadline()) => {actor.measurement_zero_tick();}
                                    _=network_runtime::wait(actor.tuya_base_deadline()) => {actor.tuya_base_tick();}
                                    _=network_runtime::wait(actor.availability_deadline()) => {actor.availability_tick();}
                                    _=network_runtime::wait(actor.confirmation_deadline()) => {}
                                    _=network_runtime::wait(actor.ota_schedule_deadline()) => {}
                                    _=network_runtime::wait(actor.saving_deadline().into_iter().chain(actor.load_deadline()).min()) => {}
                                    _=checkpoint.tick() => {actor.availability_tick();actor.measurement_poll_tick();actor.ota_version_reads_tick();actor.tuya_base_schedule();actor.scan_device_setup();crate::support::global().maintain();actor.readings_waited=actor.readings_waited.saturating_add(1);actor.checkpoint().await;}
                                    else => break,
                                }
                actor.drive_networks().await;
                actor.drive_automatic_starts().await;
                actor.drive_topology_outcomes().await;
                actor.drive_backup_refresh().await;
                actor.drive_device_setup().await;
                actor.drive_management().await;
                actor.drive_lumi_writes().await;
                actor.drive_replacements().await;
                actor.drive_ota_schedules().await;
                actor.drive_loads().await;
                actor.drive_saving().await;
                actor.drive_sizing();
                actor.drive_confirmations().await;
                actor
                    .topology_pending
                    .retain(|id, _| actor.operations.get(id).is_some_and(|op| op.active()));
            }
        });
        let app = Self {
            binding: None,
            #[cfg(feature = "mcp")]
            oauth: None,
            stopping,
            stopped,
            tx,
            admission: sizing.admission.semaphore(),
            updates: update_rx,
            followers,
            snapshots: snapshot_quota,
            outbound_bytes,
            artifacts,
            radio_checks,
            memberships,
            ota_identities: ota_identities_rx,
            sizing,
        };
        app.radio_checks.attach(app.clone());
        Ok(app)
    }
    pub fn updates(&self) -> tokio::sync::watch::Receiver<u64> {
        self.updates.clone()
    }
    /// Registers a client that follows the change stream while it holds the guard, so the
    /// replay ring keeps the changes it may resume from.
    pub fn follow(&self) -> Follower {
        self.followers
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Follower(self.followers.clone())
    }
    /// The pools sized from the gateway's load, for the API and connection server.
    pub fn sizing(&self) -> std::sync::Arc<crate::sizing::Sizing> {
        self.sizing.clone()
    }
    /// Changes whenever a network is saved to disk or loaded, which rewrites the
    /// configuration file; read the configuration again with [`App::configuration`].
    pub fn memberships(&self) -> tokio::sync::watch::Receiver<u64> {
        self.memberships.clone()
    }
    /// The image each device's OTA Upgrade client runs, as zeesm learned it in this run: from
    /// the device's own Query Next Image, a firmware check's read of its OTA client attributes,
    /// or a version read a caller asked for ([`Action::ReadOtaVersion`]). Changes whenever one
    /// is learned or changes; at most one entry per registered device.
    pub fn ota_identities(
        &self,
    ) -> tokio::sync::watch::Receiver<BTreeMap<Uuid, crate::ota_index::Identity>> {
        self.ota_identities.clone()
    }
    /// The configuration in effect, with the networks currently loaded.
    pub async fn configuration(&self) -> ApiResult<Config> {
        let (reply, result) = oneshot::channel();
        self.call("admin", Action::CurrentConfiguration(reply))
            .await?;
        result
            .await
            .map(|c| *c)
            .map_err(|_| ApiError::unavailable())
    }
    #[cfg(feature = "mcp")]
    pub(crate) fn with_oauth(
        mut self,
        principal: String,
        fingerprint: [u8; 32],
        expires: i64,
        scopes: Vec<String>,
    ) -> Self {
        self.oauth = Some(OAuth {
            principal,
            fingerprint,
            expires,
            scopes: scopes.into(),
        });
        self
    }
    /// Bind all calls made by this HTTP request or stream to its token generation.
    pub fn with_credential(
        mut self,
        principal: String,
        generation: Option<crate::credentials::Authority>,
    ) -> Self {
        self.binding = generation.map(|generation| (principal, generation));
        self
    }
    pub(crate) async fn freeze_stream_snapshot(
        &self,
        principal: &str,
        filter: crate::stream_filter::Filter,
    ) -> ApiResult<stream_snapshot::Frozen> {
        // Saved networks' records are read and parsed before the actor sees the request.
        let (_slot, saved) = if saving::wants_records(&filter) {
            let (slot, saved) = self
                .prefetch_saved(crate::storage::saved::Fields::Records)
                .await?;
            (Some(slot), Some(saved))
        } else {
            (None, None)
        };
        let (reply, result) = oneshot::channel();
        self.call(
            principal,
            Action::FreezeStreamSnapshot {
                filter,
                saved,
                reply,
            },
        )
        .await?;
        result.await.map_err(|_| ApiError::unavailable())?
    }
    pub async fn snapshot_permit(
        &self,
        principal: &str,
    ) -> ApiResult<tokio::sync::OwnedSemaphorePermit> {
        self.call(principal, Action::Authorize).await?;
        self.snapshots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError::new(429, "resource_limit", "snapshot quota reached"))
    }
    pub async fn call(&self, principal: &str, action: Action) -> ApiResult<Value> {
        #[cfg(feature = "mcp")]
        if self.oauth.as_ref().is_some_and(|oauth| {
            oauth.principal != principal || oauth.expires <= Utc::now().timestamp()
        }) {
            return Err(crate::credentials::unavailable());
        }
        if self
            .binding
            .as_ref()
            .is_some_and(|(name, _)| name != principal)
        {
            return Err(crate::credentials::unavailable());
        }
        if self.stopping.borrow().is_some() {
            return shutdown::unavailable();
        }
        let bytes = u32::try_from(admission::cost(principal, &action)).map_err(|_| {
            ApiError::new(
                429,
                "resource_limit",
                "application request byte budget reached",
            )
        })?;
        let internal = matches!(&action, Action::ConfigurationControl(_));
        let permit = if internal {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                self.admission.clone().acquire_many_owned(bytes),
            )
            .await
            .map_err(|_| ApiError::unavailable())?
            .map_err(|_| ApiError::unavailable())?
        } else {
            self.admission
                .clone()
                .try_acquire_many_owned(bytes)
                .map_err(|_| {
                    ApiError::new(
                        429,
                        "resource_limit",
                        "application request byte budget reached",
                    )
                })?
        };
        let (tx, rx) = oneshot::channel();
        let message = Message {
            credential_generation: self.binding.as_ref().map(|(_, generation)| *generation),
            #[cfg(feature = "mcp")]
            oauth: self.oauth.clone(),
            _admission: permit,
            action,
            principal: principal.into(),
            reply: tx,
        };
        if internal {
            tokio::time::timeout(std::time::Duration::from_secs(5), self.tx.send(message))
                .await
                .map_err(|_| ApiError::unavailable())?
                .map_err(|_| ApiError::unavailable())?;
        } else {
            self.tx
                .try_send(message)
                .map_err(|_| ApiError::new(429, "resource_limit", "application queue full"))?;
        }
        rx.await.map_err(|_| ApiError::unavailable())?
    }
}
impl Actor {
    /// Follow the load with the shared pools: they grow when a network starts or devices
    /// join and shrink when it stops.
    fn drive_sizing(&mut self) {
        let units = self
            .sizing
            .units_for(self.running_networks(), self.inventory.resources.len());
        self.sizing.resize(units);
    }
    fn plan_budget(&self, replace: Uuid, candidate: Option<&Plan>) -> ApiResult<()> {
        self.plan_budget_for(Some(replace), candidate)
    }
    fn plan_budget_for(&self, replace: Option<Uuid>, candidate: Option<&Plan>) -> ApiResult<()> {
        self.plans_within_budget(replace, candidate.as_slice())
    }
    /// The profile working set fits its budget with these plans of new devices added.
    fn plans_fit(&self, candidates: &[&Plan]) -> ApiResult<()> {
        self.plans_within_budget(None, candidates)
    }
    fn plans_within_budget<P: std::borrow::Borrow<Plan>>(
        &self,
        replace: Option<Uuid>,
        candidates: &[P],
    ) -> ApiResult<()> {
        let limit = 16 * 1024 * 1024;
        let mut owned = self.catalog.owned_bytes()
            + 64 * 1024
            + (self.plans.len() + candidates.len().max(1)) * 96;
        let mut seen = std::collections::BTreeSet::new();
        for plan in self
            .plans
            .iter()
            .filter(|(id, _)| Some(**id) != replace)
            .map(|(_, p)| p)
            .chain(candidates.iter().map(std::borrow::Borrow::borrow))
        {
            if seen.insert(plan.allocation_identity()) {
                owned = owned.saturating_add(plan.owned_bytes());
            }
        }
        if owned > limit {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "active profile working set exceeds budget",
            ));
        }
        Ok(())
    }
    fn operation_limit(&self) -> usize {
        50000
    }
    async fn prune_operations(&mut self) -> anyhow::Result<()> {
        self.operations.retire();
        let cutoff = Utc::now() - Duration::hours(1);
        let expired: std::collections::BTreeSet<_> = self
            .operations
            .expired(cutoff.timestamp_millis(), Utc::now().timestamp_millis())
            .into_iter()
            .filter(|id| {
                !self
                    .restores
                    .values()
                    .any(|intent| intent.operation_id == *id)
                    && !self
                        .creations
                        .values()
                        .any(|intent| intent.operation_id == *id)
            })
            .collect();
        if !expired.is_empty() {
            self.store.prune(expired.iter().copied().collect()).await?;
            self.operations.remove(&expired);
        }
        self.operations.release_holds(cutoff.timestamp_millis());
        let targets = self.operations.targets();
        let keep = |id: &Uuid, removed_at: &str| {
            targets.contains(id)
                || DateTime::parse_from_rfc3339(removed_at).map_or(true, |t| t >= cutoff)
        };
        let before = self.inventory.removed_groups.len()
            + self.inventory.bindings.len()
            + self.inventory.scenes.len();
        self.inventory
            .removed_groups
            .retain(|id, g| keep(id, &g.removed_at));
        self.inventory
            .bindings
            .retain(|id, b| b.removed_at.as_ref().is_none_or(|t| keep(id, t)));
        self.inventory
            .scenes
            .retain(|id, s| s.removed_at.as_ref().is_none_or(|t| keep(id, t)));
        if before
            != self.inventory.removed_groups.len()
                + self.inventory.bindings.len()
                + self.inventory.scenes.len()
        {
            self.dirty = true;
        }
        Ok(())
    }
    async fn checkpoint(&mut self) {
        if self.checkpoint_retry.is_some_and(|at| Instant::now() < at) {
            return;
        }
        if let Err(error) = self.prune_operations().await {
            tracing::error!(%error,"operation retention cleanup failed");
        }
        if self.dirty {
            match self.store.inventory(self.inventory.clone()).await {
                Ok(()) => {
                    self.dirty = false;
                    self.dirty_observations.clear();
                    self.readings_waited = 0;
                    self.checkpoint_retry = None;
                }
                Err(error) => {
                    self.checkpoint_retry =
                        Some(Instant::now() + std::time::Duration::from_secs(1));
                    tracing::error!(%error,"state checkpoint failed");
                }
            }
        } else if !self.dirty_observations.is_empty()
            && (self.readings_waited >= READINGS_CHECKPOINTS
                || self.dirty_observations.len() >= READINGS_PENDING)
        {
            let paths = self
                .dirty_observations
                .iter()
                .take(1024)
                .cloned()
                .collect::<Vec<_>>();
            let values = paths
                .iter()
                .filter_map(|path| {
                    self.inventory
                        .state
                        .get(path)
                        .map(|value| (path.clone(), value.clone()))
                })
                .collect::<Vec<_>>();
            let result = if values.is_empty() {
                Ok(())
            } else {
                self.store.observations(values).await
            };
            match result {
                Ok(()) => {
                    for path in paths {
                        self.dirty_observations.remove(&path);
                    }
                    // Readings beyond one batch go with the next checkpoint.
                    if self.dirty_observations.is_empty() {
                        self.readings_waited = 0;
                    }
                    self.checkpoint_retry = None;
                }
                Err(error) => {
                    self.checkpoint_retry =
                        Some(Instant::now() + std::time::Duration::from_secs(1));
                    tracing::error!(%error,"observation checkpoint failed");
                }
            }
        }
        self.flush_battery().await;
    }
    /// Runtime summary assembled on request from state the daemon already holds; only the
    /// principal's networks and their devices are counted.
    /// What an EmberZNet network's NCP did that its ASH links survived since the network
    /// started: ACK and NAK frames with nRdy (receive buffers full) and with the reserved bit
    /// (discarded). Null for other radios and for a network without a running worker.
    fn serial_link(&self, network: Uuid) -> Value {
        #[cfg(feature = "radio-ezsp")]
        if let Some(c) = self.radios.get(&network).and_then(|r| r.serial.as_ref()) {
            return json!({"not_ready": c.not_ready().to_string(), "reserved_control": c.reserved().to_string()});
        }
        #[cfg(not(feature = "radio-ezsp"))]
        let _ = network;
        Value::Null
    }
    fn runtime_summary(&self, policy: &crate::permissions::Policy) -> Value {
        let uptime = self.started.elapsed().as_secs_f64();
        let mut states = BTreeMap::<&str, usize>::new();
        let configured = |id: Uuid| self.config.networks.iter().find(|c| c.id == id);
        // Radios serving visible networks: (radio id, network link, live facts when ready).
        let mut links = Vec::<(Uuid, &Network)>::new();
        let networks: Vec<Value> = self
            .inventory
            .networks
            .values()
            .filter(|n| policy.network(n.id))
            .map(|n| {
                *states.entry(n.state.as_str()).or_default() += 1;
                // Device roles come from the last network map scan, when one exists.
                let mut roles = BTreeMap::<&str, u8>::new();
                if let Some(map) = self.inventory.topology.get(&n.id) {
                    for page in &map.pages {
                        for neighbor in &page.neighbors {
                            roles.entry(neighbor.ieee.as_str()).or_insert(neighbor.device_type);
                        }
                    }
                }
                let (mut total, mut online, mut routers, mut end_devices, mut battery) = (0, 0, 0, 0, 0);
                for r in self.inventory.resources.values().filter(|r| r.network_id == n.id) {
                    total += 1;
                    online += usize::from(r.availability == "online");
                    battery += usize::from(r.components.iter().any(|c| c.capabilities.iter().any(|v| v["id"] == "zeesm.battery")));
                    match r.external_ids.ieee().and_then(|i| roles.get(i)) {
                        Some(1) => routers += 1,
                        Some(2) => end_devices += 1,
                        _ => {}
                    }
                }
                if let Some(id) = n.coordinator_id {
                    links.push((id, n));
                }
                json!({
                    "id": n.id,
                    "name": n.name,
                    "backend": n.backend,
                    "state": n.state,
                    "desired_state": n.desired_state,
                    "channel": n.channel,
                    "pan_id": n.coordinator_identity.as_ref().map(|i| i.pan_id),
                    "extended_pan_id": n.coordinator_identity.as_ref().map(|i| &i.extended_pan_id),
                    "firmware": n.firmware,
                    "firmware_version": n.firmware_version,
                    "diagnostic": n.diagnostic,
                    "reconnect": n.reconnect,
                    "reconnect_status": n.reconnect_status,
                    "on_backup": n.on_backup,
                    "permit_join_until": n.permit_join_until,
                    "coordinator_id": n.coordinator_id,
                    "ready_seconds": (n.state == "ready").then(|| self.ready_since.get(&n.id).map(|t| t.elapsed().as_secs())).flatten(),
                    "devices": total,
                    "devices_online": online,
                    "battery_powered": battery,
                    "roles": if roles.is_empty() { Value::Null } else { json!({"routers": routers, "end_devices": end_devices, "unknown": total - routers - end_devices}) },
                    "logging": crate::logging::network(n.id, self.config.networks.iter().find(|c| c.id == n.id).and_then(|c| c.logging.as_ref())),
                    "serial_link": self.serial_link(n.id),
                })
            })
            .collect();
        // Coordinator devices with their radios; each radio lists the networks it serves.
        // Administrators see every registered device; other principals see only the radios
        // serving their networks.
        let device = |c: &crate::config::CoordinatorConfig| {
            json!({"id":c.id,"name":c.name,"model":c.model,"radios":c.radios.iter().map(|r| json!({
                "id":r.id,"name":r.name,"backend":r.backend,"address":r.transport,"in_use":false,"networks":[]})).collect::<Vec<_>>()})
        };
        // Every registered coordinator and its transport address is gateway-wide
        // configuration: only whole-gateway configuration authority lists them all.
        let admin = crate::configuration::authorize(policy).is_ok();
        let mut coordinators = BTreeMap::<Uuid, Value>::new();
        if admin {
            for c in &self.config.coordinators {
                coordinators.insert(c.id, device(c));
            }
        }
        for (id, n) in links {
            let device_id = match self.config.radio(id) {
                Some(r) => {
                    coordinators.entry(r.coordinator.id).or_insert_with(|| {
                        let mut c = device(r.coordinator);
                        c["radios"]
                            .as_array_mut()
                            .unwrap()
                            .retain(|v| v["id"] == json!(id));
                        c
                    });
                    r.coordinator.id
                }
                None => {
                    // Inline radio settings on the network itself form a one-radio coordinator.
                    let Some(c) = configured(n.id) else { continue };
                    coordinators.entry(id).or_insert_with(|| json!({"id":id,"name":n.coordinator_name.clone().unwrap_or_else(|| format!("{} radio", n.name)),"model":null,"radios":[
                        {"id":id,"name":"","backend":c.backend,"address":c.transport,"in_use":false,"networks":[]}]}));
                    id
                }
            };
            let list = coordinators.get_mut(&device_id).unwrap()["radios"]
                .as_array_mut()
                .unwrap();
            if !list.iter().any(|v| v["id"] == json!(id)) {
                let r = self.config.radio(id).unwrap().radio;
                list.push(json!({"id":r.id,"name":r.name,"backend":r.backend,"address":r.transport,"in_use":false,"networks":[]}));
            }
            let radio = list.iter_mut().find(|v| v["id"] == json!(id)).unwrap();
            radio["networks"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":n.id,"name":n.name,"state":n.state}));
            if n.state == "ready" {
                radio["in_use"] = json!(true);
                radio["firmware"] = json!(n.firmware);
                radio["firmware_version"] = json!(n.firmware_version);
                radio["ieee"] = json!(n.coordinator_identity.as_ref().map(|i| &i.coordinator_ieee));
                radio["transmit_power_dbm"] =
                    json!(n.capabilities.as_ref().and_then(|c| c.transmit_power_dbm));
            }
        }
        let coordinators: Vec<Value> = coordinators
            .into_values()
            .map(|mut c| {
                c["in_use"] = json!(
                    c["radios"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|r| r["in_use"] == true)
                );
                c
            })
            .collect();
        let radio_count: usize = coordinators
            .iter()
            .map(|c| c["radios"].as_array().map_or(0, Vec::len))
            .sum();
        let radios_in_use = coordinators
            .iter()
            .flat_map(|c| c["radios"].as_array().into_iter().flatten())
            .filter(|r| r["in_use"] == true)
            .count();
        let devices: usize = networks
            .iter()
            .map(|n| n["devices"].as_u64().unwrap_or(0) as usize)
            .sum();
        let online: usize = networks
            .iter()
            .map(|n| n["devices_online"].as_u64().unwrap_or(0) as usize)
            .sum();
        let in_use = coordinators.iter().filter(|c| c["in_use"] == true).count();
        json!({
            "app": {
                "name": "zeesm",
                "version": env!("CARGO_PKG_VERSION"),
                "api_version": 1,
                "build": {
                    "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
                    "target": format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS),
                    "source_commit": option_env!("ZEESM_SOURCE_COMMIT"),
                    "built_at": option_env!("ZEESM_BUILD_TIME"),
                    "features": crate::runtime_summary::features(),
                },
                "uptime_seconds": uptime as u64,
            },
            "process": crate::runtime_summary::process(uptime),
            "storage": crate::runtime_summary::storage(&self.config.data_dir),
            "networks": {"configured": networks.len(), "states": states, "items": networks},
            "coordinators": {"configured": coordinators.len(), "in_use": in_use, "radios": radio_count, "radios_in_use": radios_in_use, "items": coordinators},
            "devices": {"total": devices, "online": online, "limit": self.config.device_limit()},
            "connectors": {
                "ui": self.config.ui.enabled,
                "mqtt": self.config.mqtt.enabled,
                "mcp": self.config.mcp.enabled,
                "zha": self.config.zha.enabled,
            },
            "connector_status": crate::connector_settings::status(&self.config),
            "operations": {"active": self.operations.values().filter(|o| matches!(o.status.as_str(), "queued" | "running")).count()},
            "logs": crate::logging::summary(),
        })
    }
    fn policy(&self, principal: &str) -> ApiResult<crate::permissions::Policy> {
        if self.inventory.revoked_principals.contains(principal) {
            return Err(ApiError::new(
                401,
                "unauthenticated",
                "credential unavailable",
            ));
        }
        if let Some(record) = self.inventory.managed_credentials.get(principal) {
            return record.policy();
        }
        #[cfg_attr(not(feature = "mcp"), allow(unused_mut))]
        let mut policy = crate::permissions::Policy::resolve(&self.config, principal)?;
        // An MCP HTTP call holds the scopes its token and the subject's grant share.
        #[cfg(feature = "mcp")]
        if let Some((caller, scopes)) = &self.token_scopes
            && caller == principal
        {
            policy.scopes.retain(|scope| scopes.contains(scope));
        }
        Ok(policy)
    }
    #[cfg(feature = "mqtt")]
    async fn discovery_ledger(
        &mut self,
        principal: &str,
        request: crate::mqtt_discovery::Request,
    ) -> ApiResult<Value> {
        // A removed network's connector may only finish retiring the topics it still owns.
        let configured = |id: Uuid| self.config.networks.iter().any(|n| n.id == id);
        if principal != "mqtt"
            || !self.config.mqtt.enabled
            || !match request.network() {
                Some(id) => {
                    configured(id)
                        || !self.inventory.networks.contains_key(&id)
                            && crate::mqtt_discovery::removal_only(&request)
                }
                None => matches!(request, crate::mqtt_discovery::Request::Networks),
            }
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "internal connector operation",
            ));
        }
        let changed = match &request {
            crate::mqtt_discovery::Request::ConfirmRemovals { discovery, .. } => discovery
                .iter()
                .filter_map(|(topic, _)| crate::mqtt_discovery::component(topic))
                .collect(),
            _ => std::collections::BTreeSet::new(),
        };
        let result = self
            .store
            .discovery(request)
            .await
            .map_err(|_| ApiError::unavailable())?;
        let changed_resources = if self.config.zha.enabled {
            self.inventory
                .resources
                .values()
                .filter(|r| {
                    result["resources"]
                        .as_array()
                        .is_some_and(|ids| ids.iter().any(|id| *id == r.id.to_string()))
                        || result["cleared_unknown_network"] == r.network_id.to_string()
                        || r.components.iter().any(|c| changed.contains(&c.id))
                })
                .cloned()
                .collect::<Vec<_>>()
        } else {
            vec![]
        };
        for r in changed_resources {
            let id = r.id;
            let data = json!(r);
            self.emit(
                "resource.upsert",
                Target {
                    kind: "resource".into(),
                    id: id.to_string(),
                },
                data,
            );
        }
        Ok(result)
    }
    #[cfg(feature = "zha")]
    async fn zha(&mut self, principal: &str, request: crate::zha::Request) -> ApiResult<Value> {
        use crate::zha::Request;
        if !self.config.zha.enabled {
            return Err(ApiError::new(404, "not_found", "ZHA connector disabled"));
        }
        self.policy(principal)?.require("read")?;
        let needs_projection = match &request {
            Request::Changes { .. } => true,
            Request::Query { collection, .. } => collection == "resources",
            _ => false,
        };
        let needs_ownership = matches!(&request, Request::Submit { manage: false, .. });
        let mut owned: crate::mqtt_discovery::Ownership = if needs_ownership {
            serde_json::from_value(
                self.store
                    .discovery(crate::mqtt_discovery::Request::OwnedComponents)
                    .await
                    .map_err(|_| ApiError::unavailable())?,
            )
            .map_err(|_| ApiError::unavailable())?
        } else {
            Default::default()
        };
        owned.unshared_networks = self.config.zha.excluded_networks.iter().copied().collect();
        let mut value = match request {
            Request::Query {
                collection,
                id,
                limit,
                cursor,
            } => {
                if ![
                    "resources",
                    "networks",
                    "groups",
                    "bindings",
                    "scenes",
                    "state",
                    "operations",
                    "info",
                ]
                .contains(&collection.as_str())
                {
                    return Err(ApiError::invalid("unsupported ZHA inventory collection"));
                }
                self.query(principal, &collection, id, limit, cursor)
                    .await?
            }
            Request::Changes { after, filter } => self.changes(principal, after, &filter)?,
            Request::Submit { request, manage } => {
                self.policy(principal)?
                    .operation(&self.inventory, &request)?;
                let permission = crate::actions::definition(&request.action)
                    .ok_or_else(|| ApiError::invalid("unknown action"))?
                    .permission;
                let control = permission == "control" || request.action == "device.read";
                if manage == control {
                    return Err(ApiError::invalid(
                        "action belongs to the other ZHA command/management method",
                    ));
                }
                if control {
                    let r = self
                        .inventory
                        .resources
                        .values()
                        .find(|r| {
                            r.id.to_string() == request.target.id
                                || r.components
                                    .iter()
                                    .any(|c| c.id.to_string() == request.target.id)
                        })
                        .ok_or_else(|| ApiError::invalid("device/component target required"))?;
                    if r.ha_exposure != HaExposure::Zha || crate::zha::blocked(r, &owned) {
                        return Err(ApiError::new(
                            409,
                            "exposure_pending",
                            "device is not exposed through ZHA; check exposure policy and MQTT cleanup",
                        ));
                    }
                }
                return self.submit(principal, request).await;
            }
        };
        if needs_projection {
            let has_resources = value
                .get("resources")
                .and_then(Value::as_array)
                .is_some_and(|v| !v.is_empty())
                || value
                    .get("items")
                    .and_then(Value::as_array)
                    .is_some_and(|v| !v.is_empty())
                || value
                    .get("changes")
                    .and_then(Value::as_array)
                    .is_some_and(|v| v.iter().any(|c| c["kind"] == "resource.upsert"));
            if has_resources {
                owned = serde_json::from_value(
                    self.store
                        .discovery(crate::mqtt_discovery::Request::OwnedComponents)
                        .await
                        .map_err(|_| ApiError::unavailable())?,
                )
                .map_err(|_| ApiError::unavailable())?;
                owned.unshared_networks =
                    self.config.zha.excluded_networks.iter().copied().collect();
            }
            crate::zha::project(&mut value, &owned);
            if value.get("items").is_some()
                && serde_json::to_vec(&value)
                    .map_err(|_| ApiError::unavailable())?
                    .len()
                    > 256 * 1024
            {
                return Err(ApiError::new(
                    413,
                    "resource_limit",
                    "ZHA page exceeds message budget; reduce limit",
                ));
            }
        }
        Ok(value)
    }
    #[cfg(feature = "mqtt")]
    async fn mqtt_command(
        &mut self,
        principal: &str,
        network: Uuid,
        name: &str,
        verb: &str,
        payload: &Value,
        endpoint: Option<u8>,
    ) -> ApiResult<Value> {
        if principal != "mqtt" || !self.config.mqtt.enabled {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "internal connector operation",
            ));
        }
        // Resolve and admit in the owner task. A connector cache may predate a rename. A group
        // takes one operation at a time, so its further operations wait in the connector's
        // chain until the previous one finishes.
        let mut sequential = true;
        let requests = if verb == "set"
            && let Some(requests) = self.mqtt_scene_command(network, name, payload, endpoint)?
        {
            requests
        } else if let Some(requests) =
            crate::mqtt_management::group_command(&self.inventory, network, name, verb, payload)?
        {
            if endpoint.is_some() {
                return Err(ApiError::invalid("groups have no endpoint topics"));
            }
            requests
        } else {
            sequential = false;
            let mut matches = self.inventory.resources.values().filter(|r| {
                r.network_id == network && (r.external_ids.ieee_is(name) || r.name == name)
            });
            let resource = matches
                .next()
                .ok_or_else(|| ApiError::invalid("unknown MQTT device"))?;
            if matches.next().is_some() {
                return Err(ApiError::invalid(
                    "ambiguous MQTT device name; use IEEE address",
                ));
            }
            let value = serde_json::to_value(resource).map_err(|_| ApiError::unavailable())?;
            drop(matches);
            crate::mqtt_model::commands(&value, verb, payload, endpoint.map(u64::from))
                .map_err(ApiError::invalid)?
        };
        if requests.is_empty() {
            return Err(ApiError::invalid("the message names nothing to do"));
        }
        if sequential {
            let mut requests = requests.into_iter();
            let first = requests.next().ok_or_else(ApiError::unavailable)?;
            let receipt = self.submit(principal, first).await?;
            return Ok(json!({"receipts":[receipt],"chain":requests.collect::<Vec<_>>()}));
        }
        // One message's operations are admitted in order; a refusal stops the rest.
        let mut receipts = vec![];
        for request in requests {
            receipts.push(self.submit(principal, request).await?);
        }
        Ok(json!({"receipts":receipts,"chain":[]}))
    }
    async fn revoke(
        &mut self,
        caller: &str,
        principal: &str,
        request: CancellationRequest,
    ) -> ApiResult<Value> {
        let policy = self.policy(caller)?;
        policy.require("configuration.manage")?;
        if !policy.networks.is_empty() || !policy.resources.is_empty() {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "credential administration requires global grants",
            ));
        }
        if principal == "admin"
            || crate::credentials::metadata(&self.config, &self.inventory, principal).is_none()
        {
            return Err(ApiError::new(404, "not_found", "credential not found"));
        }
        let hash = hex::encode(Sha256::digest(
            serde_json::to_vec(
                &json!({"action":"credentials.revoke","principal":principal,"request":request}),
            )
            .unwrap(),
        ));
        if let Some(op) = self.previous_request(caller, request.request_id).await? {
            if !op.matches_hash(&hash) {
                return Err(ApiError::new(
                    409,
                    "idempotency_conflict",
                    "request ID already used",
                ));
            }
            return Ok(op.receipt());
        }
        let remaining = DateTime::parse_from_rfc3339(&request.admit_before)
            .map_err(|_| ApiError::invalid("invalid admission expiry"))?
            .signed_duration_since(Utc::now())
            .num_milliseconds();
        if remaining <= 0 {
            return Err(ApiError::new(410, "request_expired", "admission expired"));
        }
        if remaining > 60000 {
            return Err(ApiError::invalid("admission expiry exceeds 60 seconds"));
        }
        if self.operations.len() >= self.operation_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "operation retention quota reached",
            ));
        }
        let timestamp = now();
        let op = Operation {
            progress: None,
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: Target {
                kind: "principal".into(),
                id: principal.into(),
            },
            action: "credentials.revoke".into(),
            status: "succeeded".into(),
            created_at: timestamp.clone(),
            updated_at: timestamp.clone(),
            deadline: timestamp,
            evidence: vec![json!({"kind":"durable_local_commit"})],
            outcomes: vec![],
            result: Some(json!({"principal":principal,"revoked":true})),
            error: None,
            principal_id: caller.into(),
            request_hash: hash,
        };
        let mut inventory = self.inventory.clone();
        inventory.revoked_principals.insert(principal.into());
        let mut writes = vec![op.clone()];
        let mut groups = vec![];
        let mut bindings = vec![];
        let mut scenes = vec![];
        for queued in self
            .operations
            .values()
            .filter(|o| o.principal_id == principal && o.status == "queued")
        {
            let mut queued = queued.clone();
            queued.status = "cancelled".into();
            queued.updated_at = now();
            queued.error = Some(
                json!({"code":"credential_revoked","message":"permission revoked before transmission"}),
            );
            if let Some(group) =
                crate::groups::interrupted(&mut inventory, queued.operation_id, "cancelled")
            {
                groups.push(group);
            }
            writes.push(queued);
            if let Some(binding) = crate::bindings::interrupted(
                &mut inventory,
                writes.last().unwrap().operation_id,
                "cancelled",
            ) {
                bindings.push(binding);
            }
            if let Some(scene) = crate::scenes::interrupted(
                &mut inventory,
                writes.last().unwrap().operation_id,
                "cancelled",
            ) {
                scenes.push(scene);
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
        Ok(accepted(&op))
    }
    fn cursor(&self) -> Cursor {
        Cursor {
            epoch: self.epoch,
            seq: self.seq.to_string(),
        }
    }
    fn emit(&mut self, kind: &str, target: Target, data: Value) {
        if kind == "operation" && crate::support::global().any() {
            self.record_operation(&target, &data);
        }
        if self.retired_catalog.is_some()
            && kind == "operation"
            && data["status"]
                .as_str()
                .is_some_and(|s| !matches!(s, "queued" | "running"))
            && let Some(id) = data["operation_id"].as_str().and_then(|s| s.parse().ok())
        {
            self.release_catalog_operation(id);
        }

        self.emit_owned(kind, target, data, None);
    }
    fn emit_owned(
        &mut self,
        kind: &str,
        target: Target,
        data: Value,
        owner_resource: Option<Uuid>,
    ) {
        if kind == "event" {
            self.remember_action(&target, &data);
        }
        self.replay.emit(
            self.epoch,
            &mut self.seq,
            kind,
            target,
            data,
            owner_resource,
        );
        self.updates.send_replace(self.seq);
    }
    /// A live subscription starts at the current cursor under the same checks as replay.
    fn stream_cursor(
        &self,
        principal: &str,
        filter: &crate::stream_filter::Filter,
    ) -> ApiResult<Value> {
        let policy = self.policy(principal)?;
        policy.require("read")?;
        filter.validate(&self.inventory, &policy)?;
        Ok(json!({"mode":"live","at":self.cursor()}))
    }
    fn changes(
        &self,
        principal: &str,
        after: Option<Cursor>,
        filter: &crate::stream_filter::Filter,
    ) -> ApiResult<Value> {
        let policy = self.policy(principal)?;
        policy.require("read")?;
        filter.validate(&self.inventory, &policy)?;
        // A reader may come back for what follows this answer.
        self.replay.read();
        let Some(after) = after else {
            let visible_resources = if filter.includes("state") || filter.inventory_kind("resource")
            {
                self.inventory
                    .resources
                    .values()
                    .filter(|r| policy.resource(r) && filter.resource(r))
                    .collect::<Vec<_>>()
            } else {
                vec![]
            };
            let resources = visible_resources
                .iter()
                .filter(|_| filter.inventory_kind("resource"))
                .map(|r| {
                    let mut r = (*r).clone();
                    r.components.retain(|c| filter.component(c.id));
                    r
                })
                .collect::<Vec<_>>();
            let components = visible_resources
                .iter()
                .filter(|_| filter.includes("state"))
                .flat_map(|r| {
                    r.components
                        .iter()
                        .filter(|c| filter.component(c.id))
                        .map(|c| c.id.to_string())
                })
                .collect::<std::collections::BTreeSet<_>>();
            let state = if filter.includes("state") {
                self.inventory
                    .state
                    .iter()
                    .filter(|(path, _)| {
                        path.split_once('/')
                            .is_some_and(|(id, _)| components.contains(id))
                    })
                    .collect::<BTreeMap<_, _>>()
            } else {
                BTreeMap::new()
            };
            return Ok(json!({
                "mode":"snapshot","at":self.cursor(),"resources":resources,
                "state":state,
                "networks":self.inventory.networks.values().filter(|n|filter.includes("network")&&policy.network(n.id)&&filter.network(n.id)).collect::<Vec<_>>(),
                "groups":self.inventory.groups.values().filter(|g|filter.inventory_kind("group")&&policy.group(&self.inventory,g)&&filter.target(&self.inventory,&Target{kind:"group".into(),id:g.id.to_string()})).collect::<Vec<_>>(),
                "bindings":self.inventory.bindings.values().filter(|b|filter.inventory_kind("binding")&&b.status!="removed"&&policy.binding(&self.inventory,b)&&filter.target(&self.inventory,&Target{kind:"binding".into(),id:b.id.to_string()})).collect::<Vec<_>>(),
                "scenes":self.inventory.scenes.values().filter(|s|filter.inventory_kind("scene")&&s.status!="removed"&&policy.scene(&self.inventory,s)&&filter.target(&self.inventory,&Target{kind:"scene".into(),id:s.id.to_string()})).collect::<Vec<_>>()
            }));
        };
        let seq = after
            .seq
            .parse::<u64>()
            .map_err(|_| ApiError::invalid("invalid cursor sequence"))?;
        let oldest_live = self.replay.iter().next().map(|c| c.sequence());
        if after.epoch != self.epoch
            || seq > self.seq
            || oldest_live.map_or(seq < self.seq, |oldest| seq + 1 < oldest)
        {
            return Err(ApiError::new(409, "history_gap", "snapshot required"));
        }
        let mut changes = vec![];
        let mut bytes = 1024;
        let mut at = after;
        let mut more = false;
        for change in self.replay.after(seq) {
            // The target is spelled out only for kinds the filter takes.
            let visible = filter.includes(change.kind())
                && filter.visible_change(
                    &self.inventory,
                    &policy,
                    change.kind(),
                    &change.target().target(),
                    change.owner_resource,
                )
                && (change.kind() != "operation"
                    || policy.admin
                    || change
                        .operation
                        .and_then(|id| self.operations.metadata(&id))
                        .is_some_and(|o| o.principal_id.as_ref() == principal));
            if visible {
                let size = change.text().len();
                if size > 240 * 1024 {
                    return Err(ApiError::new(
                        409,
                        "history_gap",
                        "change exceeds stream budget",
                    ));
                }
                if changes.len() >= 128 || bytes + size > 240 * 1024 {
                    more = true;
                    break;
                }
                bytes += size;
                changes.push(
                    serde_json::from_str::<Value>(change.text())
                        .map_err(|_| ApiError::unavailable())?,
                );
            }
            at = Cursor {
                epoch: self.epoch,
                seq: change.sequence().to_string(),
            };
        }
        if !more {
            at = self.cursor();
        }
        Ok(json!({"mode":"replay","at":at,"changes":changes,"more":more}))
    }
    async fn query(
        &mut self,
        principal: &str,
        collection: &str,
        id: Option<String>,
        limit: usize,
        cursor: Option<String>,
    ) -> ApiResult<Value> {
        let policy = self.policy(principal)?;
        if !(1..=250).contains(&limit) {
            return Err(ApiError::invalid("limit must be between 1 and 250"));
        }
        self.snapshots
            .retain(|_, s| s.created.elapsed().as_secs() < 10);
        policy.require("read")?;
        if collection == "batteries" {
            return self
                .battery_cursor(principal, &policy, id.as_deref(), limit, cursor)
                .await;
        }
        if collection == "topology" {
            return self.topology_page(principal, &policy, id, limit, cursor);
        }
        if collection == "checkup" {
            return self.network_checkup(&policy, id);
        }
        if collection == "traffic" {
            return self.network_traffic(&policy, id);
        }
        if collection == "ota-schedules" {
            return self.ota_schedule_page(&policy, id, limit, cursor);
        }
        if collection == "network_settings" {
            if let Some(network) = id.as_deref().and_then(|v| v.parse::<Uuid>().ok())
                && !self.inventory.networks.contains_key(&network)
                && policy.network(network)
                && self.saved_record(network).await?.is_some()
            {
                return Err(ApiError::new(
                    409,
                    "network_saved",
                    "The network is saved on disk; load it to see or change its settings.",
                ));
            }
            return self.network_settings_view(&policy, id);
        }
        if matches!(collection, "support" | "support-draft" | "support-bundle") {
            return self.support_query(&policy, collection, id, cursor);
        }
        if collection == "local-profiles" {
            return self.local_profiles_query(&policy, id.as_deref()).await;
        }
        match collection {
            "catalogs" => {
                crate::catalog_install::authorize(&policy)?;
                return self
                    .store
                    .catalog(crate::catalog_install::Request::List)
                    .await;
            }
            "info" => {
                return Ok(
                    json!({"name":"zeesm","version":env!("CARGO_PKG_VERSION"),"api_version":1,"build":{"source_commit":option_env!("ZEESM_SOURCE_COMMIT"),"built_at":option_env!("ZEESM_BUILD_TIME"),"profile":if cfg!(debug_assertions){"debug"}else{"release"}},"implementation":"Rust native gateway","epoch":self.epoch,"limits":{"devices":self.config.device_limit(),"radio_queue":128},"backends":crate::backends::available(),"interfaces":["http","websocket"],"hardware_verified":false}),
                );
            }
            "runtime" => {
                policy.require("read")?;
                let saved = self.saved_count().await;
                let mut summary = self.runtime_summary(&policy);
                summary["networks"]["saved"] = json!(saved);
                summary["networks"]["running"] = json!(self.running_networks());
                // The parts cover every network, so only a grant for the whole gateway sees them.
                summary["memory"] = if policy.networks.is_empty() && policy.resources.is_empty() {
                    self.memory_parts(summary["process"]["data_bytes"].as_u64())?
                } else {
                    Value::Null
                };
                return Ok(summary);
            }
            "health" => {
                // Saved networks are counted, not listed: they are stopped and hold nothing.
                let saved = self.saved_count().await;
                return Ok(
                    json!({"process":if self.store.is_healthy(){"ready"}else{"degraded"},"storage":if self.store.is_healthy(){"ready"}else{"unavailable"},"networks":self.inventory.networks.values().filter(|n|policy.network(n.id)).map(|n|json!({"id":n.id,"state":n.state})).collect::<Vec<_>>(),"saved_networks":saved}),
                );
            }
            "configuration" => {
                crate::configuration::authorize(&policy)?;
                let mut view =
                    crate::configuration::view(&self.config, self.configuration_revision)?;
                view["apply_available"] = json!(self.configuration_requests.is_some());
                return Ok(view);
            }
            "configuration.previous" => {
                crate::configuration::authorize(&policy)?;
                let mut record = self
                    .store
                    .previous_configuration()
                    .await
                    .map_err(|_| ApiError::unavailable())?
                    .ok_or_else(|| {
                        ApiError::new(404, "not_found", "No previous configuration is retained.")
                    })?;
                record["apply_available"] = json!(self.configuration_requests.is_some());
                return Ok(record);
            }
            "interviews" => {
                policy.require("diagnostics")?;
                let id = id
                    .ok_or_else(|| ApiError::invalid("resource ID required"))?
                    .parse::<Uuid>()
                    .map_err(|_| ApiError::invalid("invalid ID"))?;
                let resource = self
                    .inventory
                    .resources
                    .get(&id)
                    .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
                if !policy.resource(resource) {
                    return Err(ApiError::new(
                        403,
                        "permission_denied",
                        "resource outside grants",
                    ));
                }
                let descriptor = self
                    .inventory
                    .descriptors
                    .get(&id)
                    .ok_or_else(|| ApiError::new(404, "not_found", "interview unavailable"))?;
                return Ok(
                    json!({"resource_id":id,"profile_id":resource.profile_id,"descriptor":descriptor,"endpoints":descriptor.endpoints(),"assignment":self.inventory.profile_assignments.get(&id),"candidates":self.catalog.candidates_async(&self.local_profiles.catalog,descriptor).await.map_err(|_|ApiError::unavailable())?,"reporting":crate::reporting::options(resource,self.plans.get(&id)),"last_outcome":self.interview_outcomes.get(&id)}),
                );
            }
            "direct-control" => {
                return crate::direct_control::query(&self.inventory, &policy, id.as_deref());
            }
            "replacements" => {
                let id = id
                    .ok_or_else(|| ApiError::invalid("resource ID required"))?
                    .parse::<Uuid>()
                    .map_err(|_| ApiError::invalid("invalid ID"))?;
                return self.replacement_view(&policy, id);
            }
            "state" => {
                let id = id.ok_or_else(|| ApiError::invalid("resource ID required"))?;
                let uuid = id
                    .parse::<Uuid>()
                    .map_err(|_| ApiError::invalid("invalid ID"))?;
                let r = self
                    .inventory
                    .resources
                    .get(&uuid)
                    .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
                if !policy.resource(r) {
                    return Err(ApiError::new(
                        403,
                        "permission_denied",
                        "resource outside grants",
                    ));
                }
                if cursor.is_some() {
                    return self.page(principal, &format!("state/{id}"), None, limit, cursor);
                }
                let prefix = r
                    .components
                    .iter()
                    .map(|c| format!("{}/", c.id))
                    .collect::<Vec<_>>();
                let items = self.collect_page(
                    self.inventory
                        .state
                        .iter()
                        .filter(|(k, _)| prefix.iter().any(|p| k.starts_with(p)))
                        .map(|(k, v)| pages::encode(&json!({"path":k,"observation":v}))),
                )?;
                return self.page(
                    principal,
                    &format!("state/{id}"),
                    Some(items),
                    limit,
                    cursor,
                );
            }
            "signal" => {
                let id = id
                    .ok_or_else(|| ApiError::invalid("resource ID required"))?
                    .parse::<Uuid>()
                    .map_err(|_| ApiError::invalid("invalid ID"))?;
                let resource = self
                    .inventory
                    .resources
                    .get(&id)
                    .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
                if !policy.resource(resource) {
                    return Err(ApiError::new(
                        403,
                        "permission_denied",
                        "resource outside grants",
                    ));
                }
                let backend = self
                    .inventory
                    .networks
                    .get(&resource.network_id)
                    .map_or("unknown", |n| n.backend.as_str());
                let heard = self.heard(id);
                let mut view = crate::device_signal::view(
                    id,
                    backend,
                    heard.map(|h| h.at.elapsed()),
                    heard.map_or_else(radio::Link::default, |h| h.link),
                );
                view["last_rejoin"] = self.last_rejoin(id).map_or(
                    Value::Null,
                    |(ago, kind)| json!({"at":crate::device_signal::heard_at(ago),"kind":kind}),
                );
                view["availability"] = rejoin::availability_view(
                    &self.availability_policy(resource),
                    availability_tracking::passive(resource),
                    resource.availability_settings.is_some(),
                );
                return Ok(view);
            }
            _ => {}
        }
        if let Some(id) = id {
            if collection == "operations" {
                return self.operation_object(principal, &policy, &id).await;
            }
            if collection == "networks"
                && let Ok(network) = id.parse::<Uuid>()
                && network.to_string() == id
                && !self.inventory.networks.contains_key(&network)
                && let Some(record) = self.saved_record(network).await?
                && policy.network(network)
            {
                return Ok(json!(record));
            }
            if collection == "resources"
                && let Ok(device) = id.parse::<Uuid>()
                && device.to_string() == id
                && let Some(resource) = self.saved_resource(device).await?
                && policy.resource(&resource)
            {
                return Ok(json!(resource));
            }
            return self.object(principal, &policy, collection, &id);
        }
        if cursor.is_some() {
            return self.page(principal, collection, None, limit, cursor);
        }
        let items=match collection {
            "networks"=>{let saved=self.saved_records().await?;self.collect_page(self.inventory.networks.values().chain(saved.iter()).filter(|n|policy.network(n.id)).map(pages::encode))?},
            "removed_devices"=>self.collect_page(self.inventory.removed_resources.values().filter(|r|policy.resource(&r.resource)).map(pages::encode))?,
            // Saved networks' records are read from storage for this request only.
            "resources"|"groups"|"bindings"|"scenes"=>{
                let saved=self.saved_parts(crate::storage::saved::Fields::Records).await?;
                let inventories=std::iter::once(&self.inventory).chain(saved.iter().filter(|(id,_)|policy.network(*id)).map(|(_,part)|part)).collect::<Vec<_>>();
                match collection {
                    "resources"=>self.collect_page(inventories.iter().flat_map(|i|i.resources.values()).filter(|r|policy.resource(r)).map(pages::encode))?,
                    "groups"=>self.collect_page(inventories.iter().flat_map(|i|i.groups.values().filter(|g|policy.group(i,g))).map(pages::encode))?,
                    "bindings"=>self.collect_page(inventories.iter().flat_map(|i|i.bindings.values().filter(|b|b.status!="removed"&&policy.binding(i,b))).map(pages::encode))?,
                    _=>self.collect_page(inventories.iter().flat_map(|i|i.scenes.values().filter(|s|s.status!="removed"&&policy.scene(i,s))).map(pages::encode))?,
                }
            }
            "operations"=>self.operation_page(principal,&policy).await?,
            "profiles"=>self.collect_page(self.catalog.summaries().map(|(id,version,_)|pages::encode(&json!({"id":id,"version":version,"support":"physical compatibility unverified","trust":self.catalog_trust.as_str()})))
                .chain(self.local_profiles.installed.iter().filter(|p|p.error.is_none()).map(|p|pages::encode(&json!({"id":p.id,"version":p.version,"support":"physical compatibility unverified","trust":"local"})))))?,
            _=>return Err(ApiError::new(404,"not_found","collection not found")),
        };
        self.page(principal, collection, Some(items), limit, cursor)
    }
    fn collect_page(
        &self,
        items: impl IntoIterator<Item = ApiResult<Box<[u8]>>>,
    ) -> ApiResult<pages::Items> {
        pages::Items::collect(
            items,
            self.outbound_bytes.clone(),
            self.snapshot_quota.clone(),
        )
    }
    fn page(
        &mut self,
        principal: &str,
        collection: &str,
        items: Option<pages::Items>,
        limit: usize,
        cursor: Option<String>,
    ) -> ApiResult<Value> {
        if !(1..=250).contains(&limit) {
            return Err(ApiError::invalid("limit must be between 1 and 250"));
        }
        self.snapshots
            .retain(|_, s| s.created.elapsed().as_secs() < 10);
        let (id, offset) = if let Some(cursor) = cursor {
            let (a, b) = cursor
                .split_once(':')
                .ok_or_else(|| ApiError::invalid("invalid page cursor"))?;
            (
                a.parse::<Uuid>()
                    .map_err(|_| ApiError::invalid("invalid page cursor"))?,
                b.parse::<usize>()
                    .map_err(|_| ApiError::invalid("invalid offset"))?,
            )
        } else {
            let items = items.ok_or_else(ApiError::unavailable)?;
            // A collection that fits one page is answered at once: no snapshot is kept for it
            // and it never counts against the snapshot quota.
            if pages::end(&items.values, 0, limit).is_ok_and(|end| end == items.values.len()) {
                let values = items
                    .values
                    .iter()
                    .map(|bytes| serde_json::from_slice(bytes))
                    .collect::<Result<Vec<Value>, _>>()
                    .map_err(|_| ApiError::unavailable())?;
                let mut result =
                    json!({"next_cursor":null,"snapshot_id":Uuid::new_v4(),"at":self.cursor()});
                result["items"] = Value::Array(values);
                return Ok(result);
            }
            if self.snapshots.len() >= 2 {
                return Err(ApiError::new(
                    429,
                    "resource_limit",
                    "snapshot quota reached; finish pagination or wait ten seconds",
                ));
            }
            let id = Uuid::new_v4();
            self.snapshots.insert(
                id,
                Snapshot {
                    collection: collection.into(),
                    principal: principal.into(),
                    items,
                    at: self.cursor(),
                    created: Instant::now(),
                },
            );
            (id, 0)
        };
        let s = self
            .snapshots
            .get(&id)
            .ok_or_else(|| ApiError::new(410, "snapshot_expired", "snapshot expired"))?;
        if s.collection != collection || s.principal != principal || offset > s.items.values.len() {
            return Err(ApiError::invalid("cursor does not belong to this query"));
        }
        let end = match pages::end(&s.items.values, offset, limit) {
            Ok(end) => end,
            Err(error) => {
                self.snapshots.remove(&id);
                return Err(error);
            }
        };
        let next = if end < s.items.values.len() {
            Some(format!("{id}:{end}"))
        } else {
            None
        };
        let items = s.items.values[offset..end]
            .iter()
            .map(|bytes| serde_json::from_slice(bytes))
            .collect::<Result<Vec<Value>, _>>()
            .map_err(|_| ApiError::unavailable())?;
        let mut result = json!({"next_cursor":next,"snapshot_id":id,"at":s.at});
        result["items"] = Value::Array(items);
        if next.is_none() {
            self.snapshots.remove(&id);
        }
        Ok(result)
    }
    async fn submit(&mut self, principal: &str, mut request: OperationRequest) -> ApiResult<Value> {
        crate::actions::normalize(&mut request);
        let policy = self.policy(principal)?;
        // Reading and merging a saved network's records is real work for the actor: only a
        // principal holding the action's scope and that network's grant causes it.
        if let Some(record) = self.saved_target(&request.target).await? {
            policy.require(
                crate::actions::definition(&request.action)
                    .map_or("network.manage", |d| d.permission),
            )?;
            if !policy.network(record.id) {
                return Err(ApiError::new(
                    403,
                    "permission_denied",
                    "target is outside this principal's grants",
                ));
            }
        }
        // A saved network is checked as it was when it was saved; it loads only if admitted.
        let saved = self.saved_inventory(&request.target).await?;
        let inventory = saved.as_ref().unwrap_or(&self.inventory);
        policy.operation(inventory, &request)?;
        drop(saved);
        self.submit_inner(principal, request).await
    }
    async fn submit_inner(
        &mut self,
        principal: &str,
        mut request: OperationRequest,
    ) -> ApiResult<Value> {
        let policy = self.policy(principal)?;
        // Re-check current grants even for an idempotent retry.
        policy.operation(&self.inventory, &request)?;
        let mut wake_write = None;
        let mut calibration = None;
        let mut sample = None;
        // Credentials (lock PIN codes, install codes) never enter the stored request digest.
        let hash = {
            let concealed = crate::install_code::conceal(&request);
            let digested = crate::zcl_semantic::conceal(concealed.as_ref().unwrap_or(&request));
            hex::encode(Sha256::digest(
                serde_json::to_vec(&digested).map_err(|_| ApiError::invalid("request"))?,
            ))
        };
        if let Some(op) = self.previous_request(principal, request.request_id).await? {
            if !op.matches_hash(&hash) {
                return Err(ApiError::new(
                    409,
                    "idempotency_conflict",
                    "request ID was already used for different content",
                ));
            }
            return Ok(op.receipt());
        }
        self.confirmation_admit(&request)?;
        // A caller that waits for the device's report is told the states its own arguments
        // ask for, before admission rewrites them into the wire's.
        let confirmed_expectations = request
            .confirm_within_ms
            .map(|_| crate::evidence::expectations(&self.inventory, &request));
        let admission = DateTime::parse_from_rfc3339(&request.admit_before)
            .map_err(|_| ApiError::invalid("invalid admission expiry"))?;
        let remaining = admission
            .signed_duration_since(Utc::now())
            .num_milliseconds();
        if remaining <= 0 {
            return Err(ApiError::new(
                410,
                "request_expired",
                "admission expiry has elapsed",
            ));
        }
        if remaining > 60_000
            || request.timeout_ms == 0
            || request.timeout_ms
                > crate::actions::definition(&request.action).map_or(120_000, |d| d.timeout_max_ms)
            || !request.arguments.is_object()
        {
            return Err(ApiError::invalid("invalid deadline or arguments"));
        }
        if self.operations.len() >= self.operation_limit()
            || self.operations.values().filter(|o| o.active()).count() >= 1024
        {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "operation retention or queue quota reached",
            ));
        }
        if !backup_refresh::foreground(&request.action) {
            self.yield_automatic_backup().await?;
        }
        // Like automatic backups, the capture Stop left running yields to any later request
        // on its network (Stop itself is already done); requests on its devices leave it.
        if request.target.kind == "network"
            && request.action != "network.stop"
            && let Ok(network) = request.target.id.parse::<Uuid>()
        {
            self.pause_follow_up(network).await?;
        }
        // A saved network loads before any request on it or its devices; a Start may wait
        // for that.
        if let Some(record) = self.saved_target(&request.target).await? {
            if request.action == "network.start" && request.target.kind == "network" {
                return self
                    .submit_saved_start(principal, request, hash, record)
                    .await;
            }
            self.load_for(principal, &request, record).await?;
        }
        if request.action == saving::LOAD {
            return self.submit_load(principal, request, hash).await;
        }
        if matches!(
            request.action.as_str(),
            "configuration.apply"
                | "configuration.network.set"
                | "configuration.networks.set"
                | "configuration.connectors.set"
                | "catalog.install"
                | "catalog.activate"
                | "catalog.rollback"
                | crate::storage_migration::ACTION
        ) {
            return self.submit_configuration(principal, request, hash).await;
        }
        if matches!(
            request.action.as_str(),
            "profile.local.install" | "profile.local.remove"
        ) {
            crate::actions::validate(&request)?;
            return self.local_profile_change(principal, request, hash).await;
        }
        let target = request
            .target
            .id
            .parse::<Uuid>()
            .map_err(|_| ApiError::invalid("invalid target ID"))?;
        if self
            .backup_network
            .is_some_and(|network| self.target_network(&request.target) == Some(network))
            && !(self
                .configuration_work
                .and_then(|id| self.operations.get(&id))
                .is_some_and(|op| op.action == "network.backup")
                && backup_refresh::foreground(&request.action))
        {
            let scanning = self
                .configuration_work
                .and_then(|id| self.operations.get(&id))
                .is_some_and(|op| op.action == crate::channel_scan::ACTION);
            return Err(ApiError::new(
                409,
                "network_maintenance",
                if scanning {
                    "The selected network's coordinator is scanning channels. Try again shortly."
                } else {
                    "The selected network has a backup in progress."
                },
            ));
        }
        if request.action == "network.remove" {
            return self.submit_removal(principal, request, hash, target).await;
        }
        if request.action == "network.settings.set" {
            return self
                .submit_network_settings(principal, request, hash, target)
                .await;
        }
        if crate::formation::ACTIONS.contains(&request.action.as_str()) {
            return self
                .submit_formation(principal, request, hash, target)
                .await;
        }
        if request.action == crate::network_attach::ACTION {
            return self.submit_attach(principal, request, hash, target).await;
        }
        if self
            .target_network(&request.target)
            .is_some_and(|n| self.creations.contains_key(&n))
        {
            return Err(ApiError::new(
                409,
                "creation_unresolved",
                "Reconcile network creation before changing this network.",
            ));
        }
        if request.action == "network.recover" {
            return self.submit_recovery(principal, request, hash, target).await;
        }
        if matches!(
            request.action.as_str(),
            "network.failover" | "network.move_back"
        ) {
            return self.submit_switch(principal, request, hash, target).await;
        }
        // An unresolved restore holds back what would use or capture the radio's uncertain
        // state. The network's settings stay editable, and a fresh network on its record ends
        // the restore, so the owner is never left without a way on.
        if self.target_network(&request.target).is_some_and(|id| {
            self.restores.contains_key(&id)
                && !(request.action == "network.start" && self.automatic_restore_enabled(id))
                && !matches!(
                    request.action.as_str(),
                    "network.settings.set" | "network.create" | crate::formation::RESET
                )
        }) {
            return Err(ApiError::new(
                409,
                "restore_unresolved",
                "Verify the unresolved coordinator restore before changing this network.",
            ));
        }
        if request.action == "network.backup" {
            return self.submit_snapshot(principal, request, hash, target).await;
        }
        if request.action == crate::channel_scan::ACTION
            && request.target.kind == "network"
            && self
                .inventory
                .networks
                .get(&target)
                .is_some_and(|n| n.state != "ready")
        {
            return self
                .submit_channel_scan(principal, request, hash, target)
                .await;
        }
        if request.action == "device.ota.update" {
            return self.submit_ota(principal, request, hash, target).await;
        }
        if matches!(
            request.action.as_str(),
            "device.ota.schedule" | "device.ota.unschedule"
        ) {
            return self
                .submit_ota_schedule(principal, request, hash, target)
                .await;
        }
        if request.action == "vendor.upload_schedule" {
            crate::actions::validate(&request)?;
            return self
                .submit_schedule_upload(principal, request, hash, target)
                .await;
        }
        if matches!(
            request.action.as_str(),
            "device.ota.check" | "network.ota.check"
        ) {
            return self
                .submit_ota_check(principal, request, hash, target)
                .await;
        }
        if request.action == "network.backup.export" {
            return self.submit_backup(principal, request, hash, target).await;
        }
        if request.action == "backup.restore" {
            return self
                .submit_archive_restore(principal, request, hash, target)
                .await;
        }
        if request.action == crate::coordinator_recovery::IMPORT {
            return self.submit_import(principal, request, hash, target).await;
        }
        if request.action == crate::identity_map::ACTION {
            return self
                .submit_identity_import(principal, request, hash, target)
                .await;
        }
        if network_runtime::action(&request.action) {
            return self.submit_network(principal, request, hash, target).await;
        }
        if request.action == "device.replace" {
            return self
                .submit_replacement(principal, request, hash, target)
                .await;
        }
        if matches!(
            request.action.as_str(),
            "device.forget" | "device.restore_record"
        ) {
            return self
                .local_device_lifecycle(principal, request, hash, target)
                .await;
        }
        if matches!(
            request.action.as_str(),
            "device.settings" | "device.rename" | "device.exposure"
        ) {
            crate::actions::validate(&request)?;
            return self.device_settings(principal, request, hash, target).await;
        }
        if request.action == "device.availability.set" {
            crate::actions::validate(&request)?;
            return self
                .device_availability(principal, request, hash, target)
                .await;
        }
        if request.action == "group.rename" {
            crate::actions::validate(&request)?;
            return self.group_rename(principal, request, hash, target).await;
        }
        if matches!(request.action.as_str(), "profile.assign" | "profile.clear") {
            crate::actions::validate(&request)?;
            return self.assign_profile(principal, request, hash, target).await;
        }
        if matches!(
            request.action.as_str(),
            "device.support.start"
                | "device.support.step"
                | "device.support.stop"
                | "device.support.clear"
        ) {
            crate::actions::validate(&request)?;
            return self.support_action(principal, request, hash, target).await;
        }
        if request.action == "network.permit_join" {
            pairing_admission::seconds(&request.arguments)?;
        }
        crate::actions::validate(&request)?;
        if request.action == crate::reconcile::ACTION {
            return self
                .submit_reconcile(principal, request, hash, target)
                .await;
        }
        let group_intent = crate::groups::prepare(&self.inventory, &request)?;
        let mut binding_intent = crate::bindings::prepare(
            &self.inventory,
            &request,
            crate::bindings::limit(self.config.device_limit()),
        )?;
        if let Some(intent) = binding_intent
            .as_mut()
            .filter(|i| i.action == "binding.set")
        {
            use crate::bindings::Origin;
            intent.binding.origin = Some(
                if self.setup_submission && intent.binding.origin != Some(Origin::User) {
                    Origin::DeviceSetup
                } else {
                    Origin::User
                },
            );
        }
        let scene_intent = crate::scenes::prepare(&self.inventory, &request)?;
        let local_scene = scene_intent.as_ref().and_then(crate::scenes::local_result);
        let mut pairing = None;
        let (network, ieee, endpoint, revision) = if let Some(intent) = &group_intent {
            (
                intent.group.network_id,
                None,
                None,
                intent.expected_revision.clone(),
            )
        } else if let Some(intent) = &binding_intent {
            (
                intent.binding.network_id,
                None,
                None,
                intent.expected_revision.clone(),
            )
        } else if let Some(intent) = &scene_intent {
            (
                intent.scene.network_id,
                None,
                None,
                intent.expected_revision.clone(),
            )
        } else {
            match request.target.kind.as_str() {
                "resource"
                    if matches!(request.action.as_str(), "device.interview" | "device.leave") =>
                {
                    let r = self
                        .inventory
                        .resources
                        .get(&target)
                        .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
                    if self.operations.values().any(|o| {
                        o.active() && o.target == request.target && o.action == "device.interview"
                    }) {
                        return Err(ApiError::new(
                            409,
                            "operation_conflict",
                            "device interview already pending",
                        ));
                    }
                    (
                        r.network_id,
                        r.external_ids.ieee().map(String::from),
                        None,
                        r.revision.clone(),
                    )
                }
                "resource" if request.action == "device.support.discover" => {
                    let r = self
                        .inventory
                        .resources
                        .get(&target)
                        .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
                    if !matches!(r.availability.as_str(), "online" | "offline") {
                        return Err(ApiError::new(
                            503,
                            "device_unavailable",
                            "device is not reachable on a running network",
                        ));
                    }
                    let (arguments, endpoint) = self.discovery_arguments(target)?;
                    request.arguments = arguments;
                    (
                        r.network_id,
                        r.external_ids.ieee().map(String::from),
                        Some(endpoint),
                        r.revision.clone(),
                    )
                }
                "resource" if request.action == "device.refresh" => {
                    let r = self
                        .inventory
                        .resources
                        .get(&target)
                        .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
                    if !matches!(r.availability.as_str(), "online" | "offline") {
                        return Err(ApiError::new(
                            503,
                            "device_unavailable",
                            "device is not reachable on a running network",
                        ));
                    }
                    if !self.inventory.descriptors.contains_key(&target) {
                        return Err(ApiError::new(
                            422,
                            "unsupported_action",
                            "this device has not been interviewed; interview it first",
                        ));
                    }
                    let now = std::time::Instant::now();
                    self.refreshes
                        .retain(|_, at| now.duration_since(*at) < REFRESH_EVERY);
                    if let Some(at) = self.refreshes.get(&target) {
                        return Err(ApiError::new(
                            429,
                            "rate_limited",
                            format!(
                                "This device's values were read {} s ago; read them again in {} s.",
                                now.duration_since(*at).as_secs(),
                                (REFRESH_EVERY - now.duration_since(*at)).as_secs() + 1
                            ),
                        ));
                    }
                    self.refreshes.insert(target, now);
                    (
                        r.network_id,
                        r.external_ids.ieee().map(String::from),
                        None,
                        r.revision.clone(),
                    )
                }
                "resource" if request.action == "device.identify" => {
                    let r = self
                        .inventory
                        .resources
                        .get(&target)
                        .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
                    if !matches!(r.availability.as_str(), "online" | "offline") {
                        return Err(ApiError::new(
                            503,
                            "device_unavailable",
                            "device is not reachable on a running network",
                        ));
                    }
                    // The first endpoint whose interviewed server clusters include Identify.
                    let endpoint = self
                        .inventory
                        .descriptors
                        .get(&target)
                        .and_then(crate::device_signal::identify_endpoint)
                        .ok_or_else(|| {
                            ApiError::new(
                                422,
                                "unsupported_action",
                                "this device has no Identify cluster",
                            )
                        })?;
                    request.arguments =
                        crate::device_signal::identify_arguments(&request.arguments)?;
                    (
                        r.network_id,
                        r.external_ids.ieee().map(String::from),
                        Some(endpoint),
                        r.revision.clone(),
                    )
                }
                "component" => {
                    let (r, c) = self
                        .inventory
                        .resources
                        .values()
                        .find_map(|r| r.components.iter().find(|c| c.id == target).map(|c| (r, c)))
                        .ok_or_else(|| ApiError::new(404, "not_found", "component not found"))?;
                    if !matches!(r.availability.as_str(), "online" | "offline")
                        || !self.plans.contains_key(&r.id)
                    {
                        // An interviewed device gets its plan back when it is heard after a
                        // start, so an unheard one is refused for that, not for its definition.
                        let message = if r.left_at.is_some() {
                            "device left the network; control waits until it joins again"
                        } else if r.interview == crate::model::InterviewStatus::Complete
                            && r.availability == "unavailable"
                        {
                            "device has not been heard since the gateway or its network started; control waits for a frame from it"
                        } else {
                            "device has no current verified definition; interview it before control"
                        };
                        return Err(ApiError::new(503, "device_unavailable", message));
                    }
                    let is_switch = c.capabilities.iter().any(|v| v["id"] == "zeesm.switch");
                    match request.action.as_str() {
                        "switch.set" if is_switch => {
                            if request.arguments.as_object().unwrap().len() != 1
                                || !request.arguments["on"].is_boolean()
                            {
                                return Err(ApiError::invalid(
                                    "switch.set requires only boolean on",
                                ));
                            }
                        }
                        "switch.toggle" if is_switch => {
                            if !request.arguments.as_object().unwrap().is_empty() {
                                return Err(ApiError::invalid("switch.toggle takes no arguments"));
                            }
                        }
                        "level.set" if c.capabilities.iter().any(|v| v["id"] == "zeesm.level") => {}
                        action if crate::zcl_generic::ACTIONS.contains(&action) => {
                            request.arguments =
                                crate::zcl_generic::prepare(c, action, &request.arguments)?;
                        }
                        action
                            if matches!(action, "vendor.set" | "vendor.read")
                                && c.capabilities.iter().any(|v| v["id"] == "zeesm.attributes") =>
                        {
                            let plan = self.plans.get(&r.id).ok_or_else(|| {
                                ApiError::new(
                                    409,
                                    "profile_unresolved",
                                    "device has no interpretation",
                                )
                            })?;
                            request.arguments = plan
                                .profile
                                .prepare_attributes(&c.key, action, &request.arguments)
                                .map_err(|e| ApiError::invalid(e.to_string()))?;
                        }
                        action
                            if crate::tuya::ACTIONS.contains(&action)
                                && c.capabilities.iter().any(|v| v["id"] == "zeesm.datapoints") =>
                        {
                            let plan = self.plans.get(&r.id).ok_or_else(|| {
                                ApiError::new(
                                    409,
                                    "profile_unresolved",
                                    "device has no interpretation",
                                )
                            })?;
                            request.arguments = plan
                                .profile
                                .prepare_datapoints(
                                    &c.key,
                                    action,
                                    &request.arguments,
                                    rand::random(),
                                )
                                .map_err(|e| ApiError::invalid(e.to_string()))?;
                        }
                        action if crate::vendor::ACTIONS.contains(&action) => {
                            let vendor = c
                                .capabilities
                                .iter()
                                .find_map(|v| {
                                    v["id"].as_str().and_then(crate::vendor::by_capability)
                                })
                                .ok_or_else(|| {
                                    ApiError::new(
                                        422,
                                        "unsupported_action",
                                        "component has no manufacturer capability",
                                    )
                                })?;
                            // The cube T1 Pro takes its mode only while awake: remembered so it is
                            // sent again when the cube next reports, unless this write succeeds.
                            if request.action == "vendor.set"
                                && vendor.has(crate::vendor_lumi_reports::WAKE_MODE)
                                && request.arguments.get("operation_mode").is_some()
                            {
                                wake_write = Some((r.id, c.id, request.arguments.clone()));
                            }
                            if request.action == "vendor.calibrate" {
                                calibration = Some(r.id);
                            }
                            // The W600's external temperature is resent when it asks for it.
                            if vendor.has(crate::vendor_lumi_reports::W600)
                                && let Some(v) = request
                                    .arguments
                                    .get("external_temperature_input")
                                    .and_then(Value::as_f64)
                            {
                                sample = Some((r.id, v));
                            }
                            // A setting sharing its attribute keeps the other's observed value.
                            let state = &self.inventory.state;
                            // Other components' values (a light's level) are read when the
                            // vendor component has none of that name.
                            let observed = |property: &str| {
                                // Framed hub messages name the device by its address.
                                if property == "$ieee" {
                                    return r.external_ids.ieee().map(Value::from);
                                }
                                std::iter::once(c)
                                    .chain(r.components.iter())
                                    .find_map(|x| {
                                        state
                                            .get(&format!("{}/{property}", x.id))
                                            .filter(|o| o.quality == "known")
                                    })
                                    .map(|o| o.value.clone())
                            };
                            request.arguments = crate::vendor::prepare_with(
                                &vendor,
                                action,
                                &request.arguments,
                                &observed,
                            )
                            .map_err(|e| ApiError::invalid(e.to_string()))?;
                        }
                        action if crate::tuya::ACTIONS.contains(&action) => {
                            let device = c
                                .capabilities
                                .iter()
                                .find_map(|v| v["id"].as_str().and_then(crate::tuya::by_capability))
                                .ok_or_else(|| {
                                    ApiError::new(
                                        422,
                                        "unsupported_action",
                                        "component has no Tuya datapoint capability",
                                    )
                                })?;
                            // A threshold record keeps its other property's observed value.
                            let state = &self.inventory.state;
                            let observed = |property: &str| {
                                state
                                    .get(&format!("{}/{property}", c.id))
                                    .filter(|o| o.quality == "known")
                                    .map(|o| o.value.clone())
                            };
                            request.arguments = crate::tuya::prepare_with(
                                device,
                                action,
                                &request.arguments,
                                rand::random(),
                                &observed,
                            )
                            .map_err(|e| ApiError::invalid(e.to_string()))?;
                        }
                        action if crate::zcl_semantic::action(action).is_some() => {
                            let (s, a) = crate::zcl_semantic::action(action).unwrap();
                            if !c
                                .capabilities
                                .iter()
                                .any(|v| v["id"].as_str() == Some(&format!("zeesm.{}", s.key)))
                            {
                                return Err(ApiError::new(
                                    422,
                                    "unsupported_action",
                                    "component does not offer this action",
                                ));
                            }
                            // Coverings that report open percentages or move through Analog
                            // Output take adapted arguments or another write.
                            let cover = if s.cluster == crate::cover::WINDOW_COVERING {
                                self.inventory
                                    .descriptors
                                    .get(&r.id)
                                    .map_or(0, |d| crate::cover::kind(&d.manufacturer, &d.model))
                            } else {
                                0
                            };
                            // A standard property the device takes with its own values (Acova's
                            // system modes) is written with them.
                            let redefined = a.arg.name().and_then(|name| {
                                let d = self.inventory.descriptors.get(&r.id)?;
                                crate::vendor::matching(&d.manufacturer, &d.model)?
                                    .redefined(s.cluster, name)
                            });
                            request.arguments = match redefined {
                                Some(attribute) => {
                                    crate::vendor::standard_write(attribute, &request.arguments)
                                        .map_err(|e| ApiError::invalid(e.to_string()))?
                                }
                                None => {
                                    let prepared = crate::zcl_semantic::prepare(
                                        a,
                                        s.cluster,
                                        &crate::cover::argument(cover, action, &request.arguments),
                                    )
                                    .map_err(|e| ApiError::invalid(e.to_string()))?;
                                    let prepared = crate::cover::adapt(
                                        cover,
                                        action,
                                        &request.arguments,
                                        prepared,
                                    )
                                    .map_err(|e| ApiError::invalid(e.to_string()))?;
                                    // Sirens that take the warning info byte reversed.
                                    let model = self
                                        .inventory
                                        .descriptors
                                        .get(&r.id)
                                        .map_or("", |d| d.model.as_str());
                                    crate::zcl_semantic::device_warning(model, action, prepared)
                                        .map_err(|e| ApiError::invalid(e.to_string()))?
                                }
                            };
                        }
                        action if crate::color::required_capability(action).is_some() => {
                            crate::color::validate(c, &request)?;
                        }
                        "reporting.configure" | "reporting.read" => {
                            request.arguments =
                                crate::reporting::prepare(self.plans.get(&r.id), c, &request)?;
                        }
                        "device.read" => {
                            if !c.capabilities.iter().any(|cap| {
                                cap["properties"].as_object().is_some_and(|p| !p.is_empty())
                            }) {
                                return Err(ApiError::new(
                                    422,
                                    "unsupported_action",
                                    "component has no readable properties",
                                ));
                            }
                            if !request.arguments.as_object().unwrap().is_empty() {
                                return Err(ApiError::invalid("device.read takes no arguments"));
                            }
                        }
                        _ => {
                            return Err(ApiError::new(
                                422,
                                "unsupported_action",
                                "action is not supported by this component",
                            ));
                        }
                    }
                    (
                        r.network_id,
                        r.external_ids.ieee().map(String::from),
                        Some(c.endpoint),
                        r.revision.clone(),
                    )
                }
                "network" => {
                    let n = self
                        .inventory
                        .networks
                        .get(&target)
                        .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
                    let mut router = None;
                    match request.action.as_str() {
                        "network.permit_join" => {
                            let admitted = self.admit_pairing(n, &request.arguments)?;
                            router = admitted.router;
                            pairing = Some(admitted.arguments);
                        }
                        "network.channel.set" => {
                            if !request.arguments["channel"]
                                .as_u64()
                                .is_some_and(|c| (11..=26).contains(&c))
                                || request.arguments.as_object().unwrap().len() != 1
                            {
                                return Err(ApiError::invalid("channel must be 11..26"));
                            }
                            if !n
                                .capabilities
                                .as_ref()
                                .is_some_and(|c| c.channel_management)
                            {
                                return Err(ApiError::new(
                                    422,
                                    "unsupported_action",
                                    "this coordinator backend does not implement channel changes",
                                ));
                            }
                        }
                        "network.key.rotate" => {
                            if !n
                                .capabilities
                                .as_ref()
                                .is_some_and(|c| c.network_key_rotation)
                            {
                                return Err(ApiError::new(
                                    422,
                                    "unsupported_action",
                                    "this coordinator backend does not implement network key updates",
                                ));
                            }
                        }
                        crate::channel_scan::ACTION => {
                            crate::channel_scan::duration(&request.arguments)
                                .map_err(ApiError::invalid)?;
                            if !crate::channel_scan::support(&n.backend).running {
                                return Err(ApiError::new(
                                    422,
                                    "scan_unavailable",
                                    "This coordinator's driver cannot measure channel energy while its network runs.",
                                ));
                            }
                        }
                        "network.map.scan" | "diagnostics.scan" => {
                            if !request.arguments.as_object().unwrap().is_empty() {
                                return Err(ApiError::invalid("scan takes no arguments"));
                            }
                        }
                        action if crate::touchlink::ACTIONS.contains(&action) => {
                            // A Hue reset names the network's own extended PAN ID by default.
                            if action == crate::touchlink::HUE_RESET
                                && request.arguments.get("extended_pan_id").is_none()
                            {
                                let identity =
                                    n.coordinator_identity.as_ref().ok_or_else(|| {
                                        ApiError::new(
                                            409,
                                            "identity_required",
                                            "The network's extended PAN ID is not known yet; name extended_pan_id.",
                                        )
                                    })?;
                                request.arguments["extended_pan_id"] =
                                    json!(identity.extended_pan_id);
                            }
                            crate::touchlink::parse(action, &request.arguments)
                                .map_err(ApiError::invalid)?;
                            // A driver without Touchlink; a stopped network is refused below as
                            // unavailable, since its capabilities are not known while it is down.
                            if !crate::touchlink::backend(&n.backend)
                                || (n.state == "ready"
                                    && !n.capabilities.as_ref().is_some_and(|c| c.touchlink))
                            {
                                return Err(ApiError::new(
                                    422,
                                    crate::touchlink::UNAVAILABLE,
                                    "This coordinator's driver or firmware cannot send Touchlink (Inter-PAN) frames.",
                                ));
                            }
                        }
                        _ => {
                            return Err(ApiError::new(
                                422,
                                "unsupported_action",
                                "network action is not implemented",
                            ));
                        }
                    }
                    (n.id, router, None, n.revision.clone())
                }
                _ => return Err(ApiError::invalid("unsupported target kind")),
            }
        };
        if request
            .expected_revision
            .as_ref()
            .is_some_and(|r| r != &revision)
        {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "target revision changed",
            ));
        }
        if local_scene.is_none()
            && self
                .inventory
                .networks
                .get(&network)
                .is_none_or(|n| n.state != "ready")
        {
            return Err(ApiError::new(
                503,
                "network_unavailable",
                "network is not ready",
            ));
        }
        if request.action == crate::channel_scan::ACTION
            && self.operations.values().any(|op| {
                op.active()
                    && op.action == crate::channel_scan::ACTION
                    && op.target.id == network.to_string()
            })
        {
            return Err(ApiError::new(
                409,
                "scan_in_progress",
                "A channel scan is already running for this network.",
            ));
        }
        if crate::touchlink::ACTIONS.contains(&request.action.as_str()) {
            if self.operations.values().any(|op| {
                op.active()
                    && crate::touchlink::ACTIONS.contains(&op.action.as_str())
                    && op.target.id == network.to_string()
            }) {
                return Err(ApiError::new(
                    409,
                    "touchlink_in_progress",
                    "A Touchlink operation is already running for this network.",
                ));
            }
            if let Err(wait) = self
                .touchlink_starts
                .admit(network, std::time::Instant::now())
            {
                return Err(ApiError::new(
                    429,
                    "rate_limited",
                    format!(
                        "Touchlink ran {} times on this network in the last minute; try again in {} s.",
                        crate::touchlink::RATE_LIMIT,
                        wait.as_secs() + 1
                    ),
                ));
            }
        }
        if let Some(arguments) = pairing {
            request.arguments = arguments;
        }
        if request.action == "network.map.scan" {
            if self.operations.values().any(|op| {
                op.active()
                    && op.action == "network.map.scan"
                    && op.target.id == network.to_string()
            }) {
                return Err(ApiError::new(
                    409,
                    "scan_in_progress",
                    "A topology scan is already active for this network.",
                ));
            }
            let identity = self
                .inventory
                .networks
                .get(&network)
                .and_then(|n| n.coordinator_identity.as_ref())
                .ok_or_else(ApiError::unavailable)?;
            request.arguments = json!({"coordinator_ieee":identity.coordinator_ieee,"extended_pan_id":identity.extended_pan_id,
                "max_nodes":self.config.device_limit()+1,"max_edges":4096});
        }
        if let Some(intent) = &group_intent {
            request.arguments = intent.wire_arguments.clone();
        } else if let Some(intent) = &binding_intent {
            request.arguments = intent.wire_arguments.clone();
        } else if let Some(intent) = &scene_intent {
            request.arguments = intent.wire_arguments.clone();
        }
        let reservation = if local_scene.is_some() {
            None
        } else {
            Some(
                self.queue_budgets
                    .reserve(network, ieee.as_deref(), &request)?,
            )
        };
        let radio = self
            .radios
            .get(&network)
            .ok_or_else(ApiError::unavailable)?
            .commands
            .clone();
        let permit = if local_scene.is_some() {
            None
        } else {
            Some(
                radio
                    .try_reserve()
                    .map_err(|_| ApiError::new(429, "resource_limit", "radio queue full"))?,
            )
        };
        let created = now();
        let mut op = Operation {
            progress: if request.action == "device.interview" {
                Some(Progress {
                    stage: "queued".into(),
                    completed: 0,
                    total: 1,
                })
            } else {
                None
            },
            state_expectations: confirmed_expectations
                .unwrap_or_else(|| crate::evidence::expectations(&self.inventory, &request)),
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "queued".into(),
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
        self.confirmation_requested(&request, &op);
        let committing = std::time::Instant::now();
        if let Some(intent) = group_intent {
            let mut inventory = self.inventory.clone();
            inventory
                .groups
                .insert(intent.group.id, intent.group.clone());
            inventory
                .group_intents
                .insert(op.operation_id, intent.clone());
            // Storage hands the committed candidate back; one clone per durable intent.
            self.inventory = self
                .store
                .commit_inventory(vec![op.clone()], inventory)
                .await
                .map_err(|_| ApiError::unavailable())?;
            self.emit(
                "group.upsert",
                Target {
                    kind: "group".into(),
                    id: intent.group.id.to_string(),
                },
                json!(intent.group),
            );
        } else if let Some(intent) = binding_intent {
            let mut inventory = self.inventory.clone();
            inventory
                .bindings
                .insert(intent.binding.id, intent.binding.clone());
            inventory
                .binding_intents
                .insert(op.operation_id, intent.clone());
            // Storage hands the committed candidate back; one clone per durable intent.
            self.inventory = self
                .store
                .commit_inventory(vec![op.clone()], inventory)
                .await
                .map_err(|_| ApiError::unavailable())?;
            self.emit_binding(intent.binding.id);
        } else if let Some(intent) = scene_intent {
            let mut inventory = self.inventory.clone();
            inventory
                .scenes
                .insert(intent.scene.id, intent.scene.clone());
            inventory
                .scene_intents
                .insert(op.operation_id, intent.clone());
            // Storage hands the committed candidate back; one clone per durable intent.
            self.inventory = self
                .store
                .commit_inventory(vec![op.clone()], inventory)
                .await
                .map_err(|_| ApiError::unavailable())?;
            self.emit_scene(intent.scene.id);
        } else {
            self.store
                .operation(op.clone())
                .await
                .map_err(|_| ApiError::unavailable())?;
        }
        let committed = committing.elapsed();
        tracing::debug!(operation = %op.operation_id, action = %op.action, elapsed_ms = committed.as_millis() as u64, "operation admission committed");
        if committed > ADMISSION_COMMIT_WARNING {
            tracing::warn!(operation = %op.operation_id, action = %op.action, elapsed_ms = committed.as_millis() as u64, "slow operation admission commit");
        }
        // A coordinator command's timeout is its transmission budget: it starts when the
        // committed command enters the coordinator queue, so a slow storage commit does not
        // spend it.
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(request.timeout_ms);
        if permit.is_some() {
            op.deadline = (Utc::now() + Duration::milliseconds(request.timeout_ms as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        }
        let result = accepted(&op);
        self.operations.insert(op.operation_id, op.clone());
        self.radio_taken(&op, network);
        if let Some(resource) = calibration {
            self.lumi_calibrate(resource, op.operation_id);
        }
        if let Some((resource, celsius)) = sample {
            self.lumi_sample(resource, celsius);
        }
        if let Some((resource, component, arguments)) = wake_write {
            self.lumi_wake_pending(resource, component, op.operation_id, arguments);
        }
        self.emit("operation", op.target.clone(), json!(op));
        if let Some(local) = local_scene {
            self.radio_event(radio::Event::Completed {
                network,
                id: op.operation_id,
                reports: vec![],
                result: local,
            })
            .await
            .map_err(|_| ApiError::unavailable())?;
        } else if let Some(permit) = permit {
            if request.action == "device.interview" && request.arguments["keep"] == false {
                let operations = &self.operations;
                self.reset_interviews
                    .retain(|id| operations.get(id).is_some_and(|o| o.active()));
                self.reset_interviews.insert(op.operation_id);
            }
            let address = (request.action == "device.interview")
                .then(|| request.target.id.parse::<Uuid>().ok())
                .flatten()
                .and_then(|id| self.interview_addresses.get(&id).copied());
            permit.send(radio::Command {
                _reservation: reservation,
                id: op.operation_id,
                request,
                ieee,
                endpoint,
                address,
                deadline,
            });
        }
        Ok(result)
    }
    async fn device_settings(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        id: Uuid,
    ) -> ApiResult<Value> {
        let mut resource = self
            .inventory
            .resources
            .get(&id)
            .cloned()
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        if request.expected_revision.as_ref() != Some(&resource.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "resource revision changed",
            ));
        }
        if let Some(name) = request.arguments.get("name") {
            let name = name
                .as_str()
                .ok_or_else(|| ApiError::invalid("name must be text"))?
                .trim();
            if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
                return Err(ApiError::invalid(
                    "name must contain visible text without control characters",
                ));
            }
            resource.name = name.into();
            resource.custom_name = true;
        }
        if let Some(exposure) = request.arguments.get("ha_exposure") {
            resource.ha_exposure = serde_json::from_value(exposure.clone())
                .map_err(|_| ApiError::invalid("invalid HA exposure policy"))?;
        }
        resource.revision = (resource.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        let mut inventory = self.inventory.clone();
        inventory.resources.insert(id, resource.clone());
        let created = now();
        let operation = Operation {
            progress: None,
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action,
            status: "succeeded".into(),
            created_at: created.clone(),
            updated_at: created.clone(),
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![
                json!({"kind":"durable_local_commit","at":created,"source":"device_settings"}),
            ],
            outcomes: vec![],
            result: Some(
                json!({"resource_id":id,"name":resource.name,"ha_exposure":resource.ha_exposure,"revision":resource.revision}),
            ),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .commit(vec![operation.clone()], Some(inventory.clone()))
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.inventory = inventory;
        self.operations
            .insert(operation.operation_id, operation.clone());
        self.emit("resource.upsert", request.target.clone(), json!(resource));
        self.emit("operation", request.target, json!(operation));
        Ok(accepted(&operation))
    }
    async fn assign_profile(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        id: Uuid,
    ) -> ApiResult<Value> {
        if request.target.kind != "resource" {
            return Err(ApiError::invalid(
                "profile assignment requires a resource target",
            ));
        }
        let resource = self
            .inventory
            .resources
            .get(&id)
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        let expected = request.expected_revision.as_ref().ok_or_else(|| {
            ApiError::new(
                428,
                "revision_required",
                "profile assignment requires expected_revision",
            )
        })?;
        if expected != &resource.revision {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "resource revision changed",
            ));
        }
        let descriptor =
            self.inventory.descriptors.get(&id).ok_or_else(|| {
                ApiError::new(409, "interview_required", "device interview required")
            })?;
        let assigned = if request.action == "profile.assign" {
            let profile = request.arguments["profile_id"]
                .as_str()
                .filter(|p| !p.is_empty() && p.len() <= 512)
                .ok_or_else(|| ApiError::invalid("profile_id required"))?;
            if request.arguments.as_object().unwrap().len() != 1 {
                return Err(ApiError::invalid("profile.assign takes only profile_id"));
            }
            Some(profile.to_owned())
        } else {
            if !request.arguments.as_object().unwrap().is_empty() {
                return Err(ApiError::invalid("profile.clear takes no arguments"));
            }
            None
        };
        let result = self
            .catalog
            .prepare_device(
                &self.local_profiles.catalog,
                descriptor,
                assigned.as_deref(),
            )
            .await;
        let plan = if assigned.is_some() {
            result.map_err(|e| ApiError::new(422, "profile_incompatible", e.to_string()))?
        } else {
            result.unwrap_or(None)
        };
        self.plan_budget(id, plan.as_ref())?;
        let mut inventory = self.inventory.clone();
        let (changed, state_changes) =
            self.reinterpret(&mut inventory, id, plan.as_ref(), "profile_assignment")?;
        if let Some(profile) = &assigned {
            inventory.profile_assignments.insert(id, profile.clone());
        } else {
            inventory.profile_assignments.remove(&id);
        }
        let created = now();
        let operation = Operation {
            progress: None,
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action,
            status: "succeeded".into(),
            created_at: created.clone(),
            updated_at: created.clone(),
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![
                json!({"kind":"durable_local_commit","at":created,"source":"profile_assignment"}),
            ],
            outcomes: vec![],
            result: Some(
                json!({"profile_id":changed.profile_id,"assignment":assigned,"revision":changed.revision}),
            ),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .commit(vec![operation.clone()], Some(inventory.clone()))
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.inventory = inventory;
        if let Some(plan) = plan {
            self.plans.insert(id, plan);
            self.queue_device_setup(id, false);
        } else {
            self.plans.remove(&id);
        }
        self.operations
            .insert(operation.operation_id, operation.clone());
        self.publish_reinterpretation(&changed, state_changes);
        self.emit("operation", request.target, json!(operation));
        Ok(accepted(&operation))
    }
    #[cfg(feature = "mqtt")]
    async fn bridge_submit(
        &mut self,
        principal: &str,
        key: String,
        payload_hash: String,
        request: OperationRequest,
    ) -> ApiResult<Value> {
        let policy = self.policy(principal)?;
        policy.operation(&self.inventory, &request)?;
        let key = format!("{principal}:{key}");
        if let Some(old) =
            self.inventory.bridge_requests.get(&key).filter(|v| {
                DateTime::parse_from_rfc3339(&v.expires_at).is_ok_and(|at| at > Utc::now())
            })
        {
            if old.payload_hash != payload_hash {
                return Err(ApiError::new(
                    409,
                    "idempotency_conflict",
                    "transaction reused with different content",
                ));
            }
            // The stored copy holds no secrets; `request` is that copy with them restored.
            return self.submit(principal, request).await;
        }
        let now_utc = Utc::now();
        self.inventory
            .bridge_requests
            .retain(|_, v| DateTime::parse_from_rfc3339(&v.expires_at).is_ok_and(|t| t > now_utc));
        if self.inventory.bridge_requests.len() >= 10000 {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "bridge transaction quota reached",
            ));
        }
        self.inventory.bridge_requests.insert(
            key.clone(),
            BridgeRequest {
                payload_hash,
                expires_at: (now_utc
                    + Duration::milliseconds(request.timeout_ms as i64)
                    + Duration::hours(1))
                .to_rfc3339(),
                // An install code never enters durable storage; a retry supplies it again.
                request: crate::install_code::redact(&request),
            },
        );
        if self.store.inventory(self.inventory.clone()).await.is_err() {
            self.inventory.bridge_requests.remove(&key);
            return Err(ApiError::unavailable());
        }
        self.submit(principal, request).await
    }
    async fn cancel(
        &mut self,
        principal: &str,
        id: Uuid,
        request: CancellationRequest,
    ) -> ApiResult<Value> {
        let policy = self.policy(principal)?;
        policy.require("control")?;
        let normalized = json!({"action":"operations.cancel","operation_id":id,"request":request});
        let hash = hex::encode(Sha256::digest(serde_json::to_vec(&normalized).unwrap()));
        if let Some(op) = self.previous_request(principal, request.request_id).await? {
            if !op.matches_hash(&hash) {
                return Err(ApiError::new(
                    409,
                    "idempotency_conflict",
                    "request ID already used",
                ));
            }
            return Ok(op.receipt());
        }
        let expiry = DateTime::parse_from_rfc3339(&request.admit_before)
            .map_err(|_| ApiError::invalid("invalid expiry"))?
            .signed_duration_since(Utc::now())
            .num_milliseconds();
        if expiry <= 0 {
            return Err(ApiError::new(
                410,
                "request_expired",
                "admission expiry has elapsed",
            ));
        }
        if expiry > 60000 {
            return Err(ApiError::invalid("expiry must be within 60 seconds"));
        }
        let original = self.operation_record(principal, &policy, id).await?;
        if !policy.target(&self.inventory, &original.target) {
            return Err(ApiError::new(404, "not_found", "operation not found"));
        }
        if self.operations.len() >= self.operation_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "operation retention quota reached",
            ));
        }
        let cancelled = original.status == "queued";
        // A running transfer stops in its own job, which then reports `cancelled`; a running
        // Touchlink procedure returns the radio to its channel first and then does too.
        let transfer_stopped = !cancelled
            && original.status == "running"
            && (original.action == "device.ota.update" && self.cancel_ota(id).await
                || crate::touchlink::ACTIONS.contains(&original.action.as_str())
                    && crate::touchlink::cancel(id));
        let timestamp = now();
        let op = Operation {
            progress: None,
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: original.target.clone(),
            action: "operations.cancel".into(),
            status: "succeeded".into(),
            created_at: timestamp.clone(),
            updated_at: timestamp.clone(),
            deadline: timestamp,
            evidence: vec![],
            outcomes: vec![],
            result: Some(
                json!({"operation_id":id,"cancelled":cancelled || transfer_stopped,"previous_status":original.status}),
            ),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        // The durable cancellation must precede permission for any queued radio work.
        let mut writes = vec![op.clone()];
        if cancelled {
            let mut original = original;
            original.status = "cancelled".into();
            original.updated_at = now();
            writes.push(original);
        }
        let mut inventory = self.inventory.clone();
        let group = if cancelled {
            crate::groups::interrupted(&mut inventory, id, "cancelled")
        } else {
            None
        };
        let binding = if cancelled {
            crate::bindings::interrupted(&mut inventory, id, "cancelled")
        } else {
            None
        };
        let scene = if cancelled {
            crate::scenes::interrupted(&mut inventory, id, "cancelled")
        } else {
            None
        };
        self.store
            .commit(
                writes.clone(),
                (group.is_some() || binding.is_some() || scene.is_some())
                    .then(|| inventory.clone()),
            )
            .await
            .map_err(|_| ApiError::unavailable())?;
        if group.is_some() || binding.is_some() || scene.is_some() {
            self.inventory = inventory;
        }
        if let Some(id) = group {
            self.emit_group(id);
        }
        if let Some(id) = binding {
            self.emit_binding(id);
        }
        if let Some(id) = scene {
            self.emit_scene(id);
        }
        for update in writes {
            self.operations.insert(update.operation_id, update.clone());
            self.emit("operation", update.target.clone(), json!(update));
        }
        Ok(accepted(&op))
    }
    async fn radio_event(&mut self, event: radio::Event) -> anyhow::Result<()> {
        match event {
            radio::Event::AttachProgress { network, stage } => {
                let progress = stage.progress();
                if let Some(n) = self.inventory.networks.get_mut(&network)
                    && n.diagnostic != Some(CoordinatorDiagnostic::IdentityMismatch)
                    && n.progress.as_ref() != Some(&progress)
                {
                    n.progress = Some(progress);
                    self.emit_network(network);
                }
            }
            radio::Event::InventoryPage {
                network,
                devices,
                reports,
            } => {
                for descriptor in devices {
                    self.discovered(network, descriptor, false, None).await;
                }
                for report in reports {
                    let _ = self.report_inner(network, report, false, radio::Link::default());
                }
                // Online checkpoints the completed paged inventory.
                // Loading its initial readings must not trigger a full rewrite every 500 values.
                self.dirty = true;
            }
            // The link stays up: subscribers learn that presses may be missing, and the
            // network keeps its state.
            radio::Event::InputLost { network } => {
                self.traffic_input_lost(network);
                self.device_event_gap(network, "coordinator_input_lost");
            }
            radio::Event::Overloaded { network } => {
                self.device_event_gap(network, "coordinator_input_lost");
                if let Some(n) = self.inventory.networks.get_mut(&network) {
                    n.state = "degraded".into();
                    n.capabilities = None;
                    n.diagnostic = Some(CoordinatorDiagnostic::InputLost);
                    n.error = Some(CoordinatorDiagnostic::InputLost.message().into());
                    n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
                    let value = json!(n);
                    self.emit(
                        "network",
                        Target {
                            kind: "network".into(),
                            id: network.to_string(),
                        },
                        value,
                    );
                }
                self.availability(network, false);
                self.dirty = true;
            }
            radio::Event::Progress { id, progress } => {
                // A firmware update's stage decides what follows the device's frames and
                // check-ins; its device contact goes out with the progress.
                self.ota_stage(id, &progress.stage);
                if progress.total > 0
                    && progress.total <= 1001
                    && progress.completed <= progress.total
                    && progress.stage.len() <= 64
                    && let Some(op) = self.operations.get_mut(&id).filter(|o| o.active())
                {
                    op.progress = Some(progress);
                    op.updated_at = now();
                    let op = op.clone();
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
            }
            radio::Event::TopologyPage { network, id, page } => {
                self.append_topology(network, id, page)
            }
            radio::Event::Identity {
                network,
                identity,
                permit,
            } => {
                self.topology_sessions.insert(network, Uuid::new_v4());
                // A repeated rejected attach cannot change anything or authorize radio work.
                // Avoid cloning and synchronizing the full inventory on each reconnect attempt.
                if self.inventory.networks.get(&network).is_some_and(|n| {
                    n.diagnostic == Some(CoordinatorDiagnostic::IdentityMismatch)
                        && n.coordinator_identity
                            .as_ref()
                            .is_some_and(|expected| expected != &identity)
                }) {
                    let _ = permit.send(Err(CoordinatorDiagnostic::IdentityMismatch
                        .message()
                        .into()));
                    return Ok(());
                }
                let mut inventory = self.inventory.clone();
                let n = inventory
                    .networks
                    .get_mut(&network)
                    .ok_or_else(|| anyhow::anyhow!("network missing during identity check"))?;
                // A host-stack network holds its own durable record, which moves to another PAN
                // identifier after a PAN identifier conflict: the same coordinator and extended
                // PAN ID under another PAN identifier is still this network.
                let moved_pan = |expected: &crate::model::CoordinatorIdentity| {
                    n.backend == "zhs"
                        && expected.coordinator_ieee == identity.coordinator_ieee
                        && expected.extended_pan_id == identity.extended_pan_id
                };
                let mismatch = n
                    .coordinator_identity
                    .as_ref()
                    .is_some_and(|expected| expected != &identity && !moved_pan(expected));
                if mismatch {
                    n.state = "degraded".into();
                    n.capabilities = None;
                    n.diagnostic = Some(CoordinatorDiagnostic::IdentityMismatch);
                    n.error = Some(CoordinatorDiagnostic::IdentityMismatch.message().into());
                } else {
                    n.coordinator_identity = Some(identity);
                    n.identity_coordinator_id = Some(n.coordinator_id.unwrap_or(n.id));
                    n.state = "recovering".into();
                    n.capabilities = None;
                    n.diagnostic = None;
                    n.error = None;
                }
                n.revision = (n
                    .revision
                    .parse::<u64>()?
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("network revision exhausted"))?)
                .to_string();
                let error = n.error.clone();
                let value = json!(n);
                match self.store.inventory(inventory.clone()).await {
                    Ok(()) => {
                        self.inventory = inventory;
                        self.emit(
                            "network",
                            Target {
                                kind: "network".into(),
                                id: network.to_string(),
                            },
                            value,
                        );
                        let _ = permit.send(error.map_or(Ok(()), Err));
                    }
                    Err(error) => {
                        let _ = permit.send(Err("identity could not be durably recorded".into()));
                        return Err(error);
                    }
                }
            }
            radio::Event::Device {
                network,
                descriptor,
                reports,
                joined,
                started,
            } => {
                let ieee = descriptor.ieee.clone();
                self.discovered(network, descriptor, joined, Some(started))
                    .await;
                if let Some(id) = self.radio_index.get(&(network, ieee.clone())).copied() {
                    self.mark_seen(id, Some(radio::Link::default()));
                }
                self.backup_changed(network);
                for report in reports {
                    let _ = self.report(network, report);
                }
                if joined {
                    self.joined_elsewhere(network, &ieee);
                }
                self.store.inventory(self.inventory.clone()).await?;
                self.dirty = false;
                self.dirty_observations.clear();
                self.checkpoint_retry = None;
                if joined {
                    self.depart_saved_logged(network, &ieee).await;
                }
            }
            radio::Event::InterviewFailed {
                network,
                ieee,
                address,
                joined,
                started,
            } => {
                self.interview_failed(network, ieee.clone(), address, joined, started)
                    .await?;
                if self.joined_elsewhere(network, &ieee) {
                    self.store.inventory(self.inventory.clone()).await?;
                }
                self.depart_saved_logged(network, &ieee).await;
            }
            radio::Event::Left { network, ieee } => {
                if let Some(id) = self.radio_index.get(&(network, ieee)).copied() {
                    self.mark_left(id).await?;
                }
            }
            radio::Event::Rejoined {
                network,
                ieee,
                kind,
            } => self.device_rejoined(network, ieee, kind).await?,
            // A frame the device sent proves it reachable, as any report would.
            radio::Event::Heard {
                network,
                ieee,
                link,
            } => {
                if let Some(id) = self.radio_index.get(&(network, ieee)).copied() {
                    self.mark_seen(id, Some(link));
                }
            }
            radio::Event::Undelivered {
                network,
                ieee,
                cause,
            } => self.traffic_undelivered(network, ieee, cause),
            radio::Event::TimeRequested { network, ieee } => {
                self.traffic_time_requested(network, ieee);
            }
            radio::Event::NetworkChanged { network, pan_id } => {
                // The recorded identity follows the coordinator's new PAN identifier, so the
                // next attach recognizes the same network.
                if let Some(pan_id) = pan_id
                    && self
                        .inventory
                        .networks
                        .get(&network)
                        .and_then(|n| n.coordinator_identity.as_ref())
                        .is_some_and(|identity| identity.pan_id != pan_id)
                {
                    let mut inventory = self.inventory.clone();
                    if let Some(n) = inventory.networks.get_mut(&network)
                        && let Some(identity) = n.coordinator_identity.as_mut()
                    {
                        identity.pan_id = pan_id;
                        n.revision = (n
                            .revision
                            .parse::<u64>()?
                            .checked_add(1)
                            .ok_or_else(|| anyhow::anyhow!("network revision exhausted"))?)
                        .to_string();
                    }
                    self.store.inventory(inventory.clone()).await?;
                    self.inventory = inventory;
                    self.emit(
                        "network",
                        Target {
                            kind: "network".into(),
                            id: network.to_string(),
                        },
                        json!(self.inventory.networks.get(&network)),
                    );
                }
                self.backup_changed(network);
            }
            radio::Event::ClusterCommand {
                network,
                command,
                response,
                link,
            } => {
                // A firmware transfer's block requests are the update the gateway runs, not
                // reports the device could send less often.
                if command.cluster != crate::ota::CLUSTER {
                    self.traffic_command(network, &command.ieee, link);
                }
                if command.cluster == crate::ota::CLUSTER && !command.server_to_client {
                    let id = self
                        .radio_index
                        .get(&(network, command.ieee.clone()))
                        .copied();
                    if let Some(id) = id {
                        self.mark_seen_asking(id, link);
                    }
                    self.ota_command(network, command, response);
                    return Ok(());
                }
                // A check-in was answered by the radio session from the update's fast-poll
                // target; the update records it before the frame is followed by Image Notify.
                if command.cluster == crate::backends::indication::POLL_CONTROL
                    && command.server_to_client
                    && command.command == 0x00
                    && command.manufacturer.is_none()
                {
                    self.ota_check_in(network, &command.ieee, command.endpoint);
                }
                // A recorded device's command is kept with the event it became, if any;
                // manufacturer frames nothing decodes are kept too.
                let recorded = crate::support::global()
                    .any()
                    .then(|| {
                        self.radio_index
                            .get(&(network, command.ieee.clone()))
                            .copied()
                    })
                    .flatten()
                    .map(|id| (id, command.clone()));
                let outcome = self.cluster_command(network, command, link);
                if let Some((id, command)) = recorded {
                    crate::support::global().command(id, &command, outcome.clone().ok().flatten());
                }
                let status = outcome.err().unwrap_or(0);
                if let Some(response) = response {
                    let _ = response.send(crate::device_events::CommandReply::Status(status));
                }
            }
            radio::Event::Ota {
                network,
                id,
                update,
            } => return self.ota_event(network, id, update).await,
            radio::Event::StartInspection {
                network,
                id,
                verdict,
            } => return self.start_inspection_event(network, id, verdict).await,
            radio::Event::CheckpointCaptured {
                network,
                id,
                result,
            } => return self.checkpoint_captured(network, id, result).await,
            radio::Event::Reports {
                network,
                reports,
                link,
            } => {
                self.traffic_reports(network, &reports, link);
                for report in reports {
                    let _ = self.report_inner(network, report, true, link);
                }
            }
            radio::Event::Online {
                network,
                firmware,
                capabilities,
                channel,
                devices,
                reports,
            } => {
                self.ready_since.insert(network, std::time::Instant::now());
                crate::working_set::release_after_network_start();
                if let Some(n) = self.inventory.networks.get_mut(&network) {
                    n.state = "ready".into();
                    n.progress = None;
                    n.set_firmware(Some(firmware));
                    n.capabilities = Some(capabilities);
                    n.diagnostic = None;
                    n.error = None;
                    n.reconnect_status = None;
                    n.revision = (n
                        .revision
                        .parse::<u64>()?
                        .checked_add(1)
                        .ok_or_else(|| anyhow::anyhow!("network revision exhausted"))?)
                    .to_string();
                    if let Some(channel) = channel {
                        n.channel = channel;
                    }
                    let value = json!(n);
                    self.emit(
                        "network",
                        Target {
                            kind: "network".into(),
                            id: network.to_string(),
                        },
                        value,
                    );
                }
                self.availability_network_ready(network);
                self.next_ota_version_read(network);
                for d in devices {
                    self.discovered(network, d, false, None).await;
                }
                // Radios keep known devices without interviewing them again; their stored
                // descriptions give the plans that decode their reports and commands.
                self.rebuild_plans(network).await;
                self.backup_changed(network);
                for report in reports {
                    let _ = self.report(network, report);
                }
                self.store.inventory(self.inventory.clone()).await?;
                self.dirty = false;
                self.dirty_observations.clear();
                self.checkpoint_retry = None;
            }
            radio::Event::Offline {
                network,
                diagnostic,
            } => {
                self.traffic_link_lost(network);
                self.device_event_gap(network, "coordinator_disconnected");
                if let Some(n) = self.inventory.networks.get_mut(&network).filter(|n| {
                    !matches!(
                        n.diagnostic,
                        Some(
                            CoordinatorDiagnostic::IdentityMismatch
                                | CoordinatorDiagnostic::InputLost
                        )
                    ) && (n.state != "disconnected"
                        || n.diagnostic != Some(diagnostic)
                        || n.capabilities.is_some())
                }) {
                    n.state = "disconnected".into();
                    n.capabilities = None;
                    n.diagnostic = Some(diagnostic);
                    n.error = Some(diagnostic.message().into());
                    n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
                    let value = json!(n);
                    self.emit(
                        "network",
                        Target {
                            kind: "network".into(),
                            id: network.to_string(),
                        },
                        value,
                    );
                }
                self.availability(network, false);
                self.dirty = true;
            }
            radio::Event::Started { id, permit } => {
                if self.stopping.borrow().is_some() {
                    let _ = permit.send(false);
                    return Ok(());
                }
                if let Some(queued) = self.operations.get(&id).filter(|op| op.status == "queued") {
                    let permitted = self.policy(&queued.principal_id).and_then(|policy| {
                        if self.configuration_pending.is_some() && !self.independent_configuration()
                        {
                            return Err(ApiError::unavailable());
                        }
                        let scope = crate::actions::definition(&queued.action)
                            .map_or("network.manage", |d| d.permission);
                        policy.require(scope)?;
                        if !policy.admin && !policy.target(&self.inventory, &queued.target) {
                            return Err(crate::credentials::unavailable());
                        }
                        Ok(())
                    });
                    if permitted.is_err() {
                        let mut denied = queued.clone();
                        denied.status = "cancelled".into();
                        denied.updated_at = now();
                        denied.error = Some(
                            json!({"code":"credential_unavailable","message":"current credential authority does not permit transmission"}),
                        );
                        let mut inventory = self.inventory.clone();
                        let group = crate::groups::interrupted(&mut inventory, id, "cancelled");
                        let binding = crate::bindings::interrupted(&mut inventory, id, "cancelled");
                        let scene = crate::scenes::interrupted(&mut inventory, id, "cancelled");
                        self.store
                            .commit(
                                vec![denied.clone()],
                                (group.is_some() || binding.is_some() || scene.is_some())
                                    .then(|| inventory.clone()),
                            )
                            .await?;
                        self.inventory = inventory;
                        self.operations.insert(id, denied.clone());
                        self.emit("operation", denied.target.clone(), json!(denied));
                        if let Some(id) = group {
                            self.emit_group(id);
                        }
                        if let Some(id) = binding {
                            self.emit_binding(id);
                        }
                        if let Some(id) = scene {
                            self.emit_scene(id);
                        }
                        let _ = permit.send(false);
                        return Ok(());
                    }
                }
                if self.ota_radio_owned(id)
                    || self.ota_stop_owned(id)
                    || self.availability_ping(id)
                    || self.ota_check_read(id)
                    || self.ota_version_read(id)
                    || self.measurement_poll_owns(id)
                    || self.tuya_base_owns(id)
                {
                    // Image Notify, Fast Poll Stop, an availability ping, a firmware check's or
                    // a caller's version read, a measurement poll or a Tuya time push or query:
                    // no operation record owns it.
                    let _ = permit.send(true);
                    return Ok(());
                }
                if let Some(op) = self
                    .operations
                    .get_mut(&id)
                    .filter(|op| op.status == "queued")
                {
                    // Like progress, the start is not committed on its own: a restart turns a
                    // queued and a running operation alike into `unknown`, and the transmission
                    // evidence or the outcome that follows is committed with this status.
                    op.status = "running".into();
                    op.updated_at = now();
                    let op = op.clone();
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                    let _ = permit.send(true);
                } else {
                    let _ = permit.send(false);
                }
            }
            radio::Event::Transmitted { id, network } => {
                let source = self
                    .inventory
                    .networks
                    .get(&network)
                    .map(|n| n.backend.as_str())
                    .unwrap_or("unknown");
                if let Some(op) = self.operations.get_mut(&id) {
                    op.evidence
                        .push(json!({"kind":"transmitted","at":now(),"source":source}));
                    op.updated_at = now();
                    let op = op.clone();
                    self.store.operation(op.clone()).await?;
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
            }
            radio::Event::Expired { id } if self.availability_ping(id) => {
                self.availability_ping_failed(id);
            }
            radio::Event::Failed { id, .. } if self.availability_ping(id) => {
                self.availability_ping_failed(id);
            }
            radio::Event::Completed {
                network,
                id,
                reports,
                ..
            } if self.availability_ping(id) => {
                self.availability_ping_done(id);
                for report in reports {
                    let _ = self.report(network, report);
                }
            }
            radio::Event::Expired { id } if self.measurement_poll_owns(id) => {
                self.measurement_poll_done(id, vec![]);
            }
            radio::Event::Failed { id, .. } if self.measurement_poll_owns(id) => {
                self.measurement_poll_done(id, vec![]);
            }
            radio::Event::Completed { id, reports, .. } if self.measurement_poll_owns(id) => {
                self.measurement_poll_done(id, reports);
            }
            radio::Event::Expired { id } | radio::Event::Failed { id, .. }
                if self.tuya_base_owns(id) =>
            {
                self.tuya_base_done(id);
            }
            radio::Event::Completed {
                network,
                id,
                reports,
                ..
            } if self.tuya_base_owns(id) => {
                self.tuya_base_done(id);
                for report in reports {
                    let _ = self.report(network, report);
                }
            }
            radio::Event::Expired { id } if self.ota_check_read(id) => {
                return self.ota_check_answered(None).await;
            }
            radio::Event::Failed { id, .. } if self.ota_check_read(id) => {
                return self.ota_check_answered(None).await;
            }
            radio::Event::Completed {
                network,
                id,
                reports,
                result,
            } if self.ota_check_read(id) => {
                for report in reports {
                    let _ = self.report(network, report);
                }
                return self.ota_check_answered(Some(result)).await;
            }
            radio::Event::Expired { id } | radio::Event::Failed { id, .. }
                if self.ota_version_read(id) =>
            {
                self.ota_version_answered(id, None);
            }
            radio::Event::Completed {
                network,
                id,
                reports,
                result,
            } if self.ota_version_read(id) => {
                for report in reports {
                    let _ = self.report(network, report);
                }
                self.ota_version_answered(id, Some(&result));
            }
            radio::Event::Expired { id } if self.ota_radio_owned(id) => {
                return self.ota_notified(id, None).await;
            }
            // Fast Poll Stop after an update: the device's own timeout bounds a lost one.
            radio::Event::Expired { id }
            | radio::Event::Failed { id, .. }
            | radio::Event::Completed { id, .. }
                if self.ota_stop_owned(id) =>
            {
                self.ota_stop_done(id);
            }
            radio::Event::Expired { id } => {
                if let Some(op) = self.operations.get_mut(&id).filter(|op| {
                    op.status == "queued"
                        || (op.status == "running"
                            && !op.evidence.iter().any(|e| e["kind"] == "transmitted"))
                }) {
                    op.status = "expired".into();
                    op.updated_at = now();
                    op.error = Some(
                        json!({"code":"deadline_elapsed","message":"deadline elapsed before transmission"}),
                    );
                    let op = op.clone();
                    let group = crate::groups::interrupted(&mut self.inventory, id, "expired");
                    let binding = crate::bindings::interrupted(&mut self.inventory, id, "expired");
                    let scene = crate::scenes::interrupted(&mut self.inventory, id, "expired");
                    self.store
                        .commit(
                            vec![op.clone()],
                            (group.is_some() || binding.is_some() || scene.is_some())
                                .then(|| self.inventory.clone()),
                        )
                        .await?;
                    if let Some(group) = group {
                        self.emit_group(group);
                    }
                    if let Some(binding) = binding {
                        self.emit_binding(binding);
                    }
                    if let Some(scene) = scene {
                        self.emit_scene(scene);
                    }
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
            }
            radio::Event::Completed {
                network,
                id,
                reports,
                result,
            } => {
                if self.ota_radio_owned(id) {
                    return self.ota_notified(id, Some(result)).await;
                }
                if self
                    .operations
                    .get(&id)
                    .is_some_and(|o| o.action == "network.map.scan")
                {
                    return self.finish_topology(network, id, result).await;
                }
                if self
                    .operations
                    .get(&id)
                    .is_some_and(|o| o.action == "device.interview")
                {
                    return self.finish_interview(network, id, result).await;
                }
                if self
                    .operations
                    .get(&id)
                    .is_some_and(|o| o.action == crate::reconcile::ACTION)
                {
                    for report in reports {
                        let _ = self.report(network, report);
                    }
                    return self.finish_reconcile(network, id, result).await;
                }
                if let Some(op) = self
                    .operations
                    .get(&id)
                    .filter(|o| o.action == "device.support.discover")
                    && let Ok(resource) = op.target.id.parse::<Uuid>()
                {
                    let clusters = result["clusters"].as_array().cloned().unwrap_or_default();
                    crate::support::global().discovery(resource, clusters);
                }
                let retired_fingerprint = self.retired_fingerprint(id).map(str::to_owned);
                let mut observed = BTreeMap::new();
                for report in reports {
                    let old = retired_fingerprint
                        .as_ref()
                        .and_then(|_| self.retired_observation(id, network, &report));
                    let current = self.report(network, report);
                    if let Some((path, value)) = if retired_fingerprint.is_some() {
                        old
                    } else {
                        current
                    } {
                        observed.insert(path, value);
                    }
                }
                // A verified reporting readback updates the device's reporting record, which
                // is committed with the outcome.
                let reporting = self.reporting_record(id, &result);
                let critical = self.inventory.group_intents.contains_key(&id)
                    || self.inventory.binding_intents.contains_key(&id)
                    || self.inventory.scene_intents.contains_key(&id)
                    || result.get("permit_join_until").is_some()
                    || reporting.is_some();
                // A verified channel move is durable network state, committed with its outcome.
                let moved_channel = self
                    .operations
                    .get(&id)
                    .is_some_and(|o| o.action == "network.channel.set")
                    .then(|| {
                        result["channel"]
                            .as_u64()
                            .filter(|c| result["verified"] == true && (11..=26).contains(c))
                            .map(|c| c as u8)
                    })
                    .flatten();
                let critical = critical || moved_channel.is_some();
                let mut inventory = critical.then(|| self.inventory.clone());
                let group_number = self
                    .inventory
                    .group_intents
                    .get(&id)
                    .map(|i| i.group.zigbee_group_id);
                let group_result = inventory
                    .as_mut()
                    .filter(|i| i.group_intents.contains_key(&id))
                    .map(|i| crate::groups::finish(i, id, &result));
                let mut group_id = None;
                // Records a group removal with `detach` removed, and components whose device
                // lost what the records hold.
                let mut group_detached = (vec![], vec![]);
                let mut drifted: Vec<Uuid> = vec![];
                let binding_result = inventory
                    .as_mut()
                    .filter(|i| i.binding_intents.contains_key(&id))
                    .map(|i| crate::bindings::finish(i, id, &result));
                let mut binding_id = None;
                let scene_result = inventory
                    .as_mut()
                    .filter(|i| i.scene_intents.contains_key(&id))
                    .map(|i| crate::scenes::finish(i, id, &result));
                let mut scene_id = None;
                if let Some(mut op) = self.operations.get(&id).cloned() {
                    op.status = "succeeded".into();
                    op.updated_at = now();
                    op.result = Some(result.clone());
                    // A Touchlink reset nobody answered afterwards and a Hue reset were only
                    // transmitted; their `transmitted` evidence is already recorded.
                    if !crate::touchlink::transmitted_only(&op.action, &result) {
                        op.evidence.push(if result["local"] == true {
                            json!({"kind":"durable_local_commit","at":now(),"source":"host"})
                        } else {
                            json!({"kind":"protocol_response","at":now(),"source":self.inventory.networks.get(&network).map(|n|n.backend.as_str()).unwrap_or("unknown")})
                        });
                    }
                    let source = self
                        .inventory
                        .networks
                        .get(&network)
                        .map_or("unknown", |n| n.backend.as_str())
                        .to_owned();
                    // A caller that asked for confirmation gets the device's reports when the
                    // wait for them ends.
                    let confirming = self.confirmation_wanted(id);
                    if !confirming
                        && let Some(mut evidence) =
                            crate::evidence::observed(&op, &observed, &source)
                    {
                        if let Some(fingerprint) = &retired_fingerprint {
                            evidence["interpretation"] = json!({"scope":"admitted_command","catalog_fingerprint":fingerprint});
                            if let Some(values) = evidence["observations"].as_array_mut() {
                                for value in values {
                                    value
                                        .as_object_mut()
                                        .unwrap()
                                        .remove("observation_revision");
                                }
                            }
                        }
                        op.evidence.push(evidence);
                    }
                    if let Some(outcome) = group_result {
                        match outcome {
                            Ok(finished) => {
                                let (group, complete) = (finished.group, finished.complete);
                                group_id = Some(group);
                                group_detached = (finished.bindings, finished.scenes);
                                drifted.extend(finished.drifted);
                                if let Some(result) = op.result.as_mut() {
                                    result["zigbee_group_id"] = json!(group_number);
                                }
                                op.status = if complete {
                                    "succeeded"
                                } else if result["members"]
                                    .as_array()
                                    .is_some_and(|m| m.iter().any(|v| v["status"] == "unconfirmed"))
                                {
                                    "unknown"
                                } else {
                                    "failed"
                                }
                                .into();
                                op.outcomes =
                                    result["members"].as_array().cloned().unwrap_or_default();
                                if !complete {
                                    op.error = Some(
                                        json!({"code":"partial_completion","message":"not all group members confirmed the operation"}),
                                    );
                                }
                                op.result.as_mut().unwrap()["group_id"] = json!(group);
                            }
                            Err(error) => {
                                op.status = "unknown".into();
                                op.error = Some(
                                    json!({"code":"invalid_coordinator_reply","message":error.message}),
                                );
                                group_id = crate::groups::interrupted(
                                    inventory.as_mut().unwrap(),
                                    id,
                                    "unknown",
                                );
                            }
                        }
                    }
                    if let Some(outcome) = binding_result {
                        match outcome {
                            Ok(finished) => {
                                let (binding, complete) = (finished.binding, finished.complete);
                                binding_id = Some(binding);
                                if finished.drifted
                                    && let Some(b) =
                                        inventory.as_ref().and_then(|i| i.bindings.get(&binding))
                                {
                                    drifted.push(b.source);
                                }
                                op.result.as_mut().unwrap()["binding_id"] = json!(binding);
                                if !complete {
                                    op.status = "failed".into();
                                    op.error = Some(
                                        json!({"code":"unconfirmed","message":"binding readback did not confirm intent"}),
                                    );
                                }
                            }
                            Err(error) => {
                                op.status = "unknown".into();
                                op.error = Some(
                                    json!({"code":"invalid_coordinator_reply","message":error.message}),
                                );
                                binding_id = crate::bindings::interrupted(
                                    inventory.as_mut().unwrap(),
                                    id,
                                    "unknown",
                                );
                            }
                        }
                    }
                    if let Some(outcome) = scene_result {
                        match outcome {
                            Ok(finished) => {
                                let scene = finished.scene;
                                scene_id = Some(scene);
                                op.status = finished.status;
                                drifted.extend(finished.drifted);
                                op.outcomes =
                                    result["members"].as_array().cloned().unwrap_or_default();
                                op.result.as_mut().unwrap()["scene_id"] = json!(scene);
                                if op.status != "succeeded" {
                                    op.error = Some(
                                        json!({"code":"partial_completion","message":"scene has incomplete target outcomes"}),
                                    );
                                }
                            }
                            Err(error) => {
                                op.status = "unknown".into();
                                op.error = Some(
                                    json!({"code":"invalid_coordinator_reply","message":error.message}),
                                );
                                scene_id = crate::scenes::interrupted(
                                    inventory.as_mut().unwrap(),
                                    id,
                                    "unknown",
                                );
                            }
                        }
                    }
                    if result.get("permit_join_until").is_some()
                        && let Some(n) = inventory.as_mut().unwrap().networks.get_mut(&network)
                    {
                        n.record_pairing(&result);
                        n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
                    }
                    if let Some((resource, entries)) = reporting
                        && let Some(candidate) = inventory.as_mut()
                    {
                        if entries.is_empty() {
                            candidate.reportings.remove(&resource);
                        } else {
                            candidate.reportings.insert(resource, entries);
                        }
                    }
                    if let Some(channel) = moved_channel
                        && let Some(n) = inventory.as_mut().unwrap().networks.get_mut(&network)
                    {
                        n.channel = channel;
                        n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
                    }
                    if confirming {
                        self.confirmation_acknowledged(&mut op, &source);
                    }
                    match inventory {
                        Some(candidate) => {
                            self.inventory = self
                                .store
                                .commit_inventory(vec![op.clone()], candidate)
                                .await?;
                        }
                        None => self.store.commit(vec![op.clone()], None).await?,
                    }
                    self.operations.insert(id, op.clone());
                    if op.status == "succeeded" && op.action == "device.leave" {
                        self.backup_changed(network);
                        if result["rejoin"] != true
                            && let Ok(resource) = op.target.id.parse::<Uuid>()
                        {
                            self.mark_left(resource).await?;
                        }
                    }
                    if moved_channel.is_some()
                        || (op.status == "succeeded" && op.action == "network.key.rotate")
                    {
                        // Coordinator checkpoints record the channel and the network key;
                        // refresh them.
                        self.backup_changed(network);
                    }
                    if let Some(group) = group_id {
                        self.emit_group(group);
                    }
                    if let Some(binding) = binding_id {
                        self.emit_binding(binding);
                    }
                    if let Some(scene) = scene_id {
                        self.emit_scene(scene);
                    }
                    for binding in group_detached.0 {
                        self.emit_binding(binding);
                    }
                    for scene in group_detached.1 {
                        self.emit_scene(scene);
                    }
                    self.reconcile_drift(&drifted);
                    if result.get("permit_join_until").is_some() || moved_channel.is_some() {
                        self.emit(
                            "network",
                            Target {
                                kind: "network".into(),
                                id: network.to_string(),
                            },
                            json!(self.inventory.networks.get(&network)),
                        );
                    }
                    self.emit("operation", op.target.clone(), json!(op));
                }
            }
            radio::Event::Failed { id, .. } if self.ota_radio_owned(id) => {
                return self.ota_notified(id, None).await;
            }
            radio::Event::Failed {
                id,
                uncertain,
                message,
                code,
            } => {
                if let Some(op) = self.operations.get_mut(&id) {
                    // A cancelled Touchlink procedure returned the radio to its channel first.
                    op.status = if code == Some(crate::touchlink::CANCELLED) {
                        "cancelled"
                    } else if uncertain {
                        "unknown"
                    } else {
                        "failed"
                    }
                    .into();
                    op.updated_at = now();
                    let code = code.unwrap_or(if uncertain {
                        "delivery_uncertain"
                    } else {
                        "coordinator_error"
                    });
                    op.error = Some(json!({"code":code,"message":message}));
                    let op = op.clone();
                    let group = crate::groups::interrupted(&mut self.inventory, id, &op.status);
                    let binding = crate::bindings::interrupted(&mut self.inventory, id, &op.status);
                    let scene = crate::scenes::interrupted(&mut self.inventory, id, &op.status);
                    self.store
                        .commit(
                            vec![op.clone()],
                            (group.is_some() || binding.is_some() || scene.is_some())
                                .then(|| self.inventory.clone()),
                        )
                        .await?;
                    if let Some(group) = group {
                        self.emit_group(group);
                    }
                    if let Some(binding) = binding {
                        self.emit_binding(binding);
                    }
                    if let Some(scene) = scene {
                        self.emit_scene(scene);
                    }
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
            }
        }
        Ok(())
    }
    /// The reporting record of the device whose `reporting.configure` or `reporting.read`
    /// operation `id` returned this verified readback, when the readback changes it.
    fn reporting_record(
        &self,
        id: Uuid,
        result: &Value,
    ) -> Option<(Uuid, Vec<crate::reporting::Configured>)> {
        let op = self.operations.get(&id)?;
        if !matches!(op.action.as_str(), "reporting.configure" | "reporting.read")
            || result["verified"] != true
        {
            return None;
        }
        let component = op.target.id.parse::<Uuid>().ok()?;
        let resource = self
            .inventory
            .resources
            .values()
            .find(|r| r.components.iter().any(|c| c.id == component))?;
        let owner = resource.components.iter().find(|c| c.id == component)?;
        let at = crate::reporting::locate(
            self.plans.get(&resource.id),
            owner,
            result["property"].as_str()?,
        )?;
        // The backend reports which attribute it read back.
        if result["cluster"].as_u64() != Some(u64::from(at.1))
            || result["attribute"].as_u64() != Some(u64::from(at.2))
        {
            return None;
        }
        let entries = self
            .inventory
            .reportings
            .get(&resource.id)
            .map_or(&[][..], Vec::as_slice);
        crate::reporting::recorded(entries, at, &result["configuration"])
            .map(|entries| (resource.id, entries))
    }
    /// `joined`: the description comes from a join interview, so a device the gateway did not
    /// know joined now. `began`: when the interview that read it began; `None` for a device
    /// the radio lists or a restore describes.
    async fn prepare_discovery(
        &self,
        network: Uuid,
        d: radio::Descriptor,
        joined: bool,
        began: Option<chrono::DateTime<Utc>>,
    ) -> ApiResult<Discovery> {
        if !d.validate() {
            return Err(ApiError::new(
                422,
                "invalid_coordinator_reply",
                "invalid device descriptor",
            ));
        }
        if interview::coordinator(&self.inventory, network, &d.ieee) {
            return Err(ApiError::new(
                422,
                "invalid_coordinator_reply",
                "the network's own coordinator is not one of its devices",
            ));
        }
        if self.inventory.removed_resources.values().any(|r| {
            r.resource.network_id == network
                && r.resource
                    .external_ids
                    .ieee()
                    .is_some_and(|v| v.eq_ignore_ascii_case(&d.ieee))
        }) {
            return Err(ApiError::new(
                409,
                "device_removed",
                "device rediscovery is suppressed until its record is explicitly restored",
            ));
        }
        let existing = self.radio_index.get(&(network, d.ieee.clone())).copied();
        // A device that did not answer its node descriptor request this time keeps the
        // facts an earlier interview read.
        let mut d = d;
        if d.node.is_none() {
            d.node = existing
                .and_then(|id| self.inventory.descriptors.get(&id))
                .and_then(|old| old.node);
        }
        let assigned = existing.and_then(|id| self.inventory.profile_assignments.get(&id));
        let result = self
            .catalog
            .prepare_device(
                &self.local_profiles.catalog,
                &d,
                assigned.map(String::as_str),
            )
            .await;
        let mut plan = result.unwrap_or_else(|error| {
            tracing::warn!(%error, "device profile unresolved");
            None
        });
        if existing.is_none() && self.registered_devices() >= self.config.device_limit() {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "device capacity reached",
            ));
        }
        let id = existing.unwrap_or_else(Uuid::new_v4);
        if let Err(error) = self.plan_budget(id, plan.as_ref()) {
            if existing.is_some() && self.plans.contains_key(&id) {
                return Err(error);
            }
            tracing::warn!(resource=%id,code=%error.code,"device retained unresolved because profile memory is full");
            plan = None;
        }
        let components = profile_components(
            id,
            &d,
            plan.as_ref(),
            self.inventory
                .resources
                .get(&id)
                .map_or(&[], |r| r.components.as_slice()),
        );
        let profile_id = plan
            .as_ref()
            .map_or_else(|| "unresolved".into(), |p| p.profile.id.clone());
        let mut resource = self
            .inventory
            .resources
            .get(&id)
            .cloned()
            .unwrap_or_else(|| Resource {
                id,
                network_id: network,
                revision: "0".into(),
                name: interview::automatic_name(&d),
                ha_exposure: HaExposure::default(),
                external_ids: crate::model::ExternalIds::zigbee(network, &d.ieee),
                components: vec![],
                availability: "online".into(),
                manufacturer: crate::vendor_ikea::manufacturer_name(&d.manufacturer, &d.model)
                    .into(),
                model: d.model.clone(),
                profile_id: "".into(),
                interview: InterviewStatus::Complete,
                custom_name: false,
                left_at: None,
                availability_settings: None,
                joined_at: None,
            });
        // Records using a dropped component are detached when the update is applied.
        let gone = resource
            .components
            .iter()
            .filter(|old| {
                !components
                    .iter()
                    .any(|new| new.id == old.id && new.endpoint == old.endpoint)
            })
            .map(|c| c.id)
            .collect::<std::collections::BTreeSet<_>>();
        let reset_state = existing.is_some()
            && (resource.components != components
                || serde_json::to_value(self.plans.get(&id).map(|p| &p.profile)).ok()
                    != serde_json::to_value(plan.as_ref().map(|p| &p.profile)).ok());
        if reset_state
            && self.operations.values().any(|o| {
                o.active()
                    && o.target.kind == "component"
                    && o.target
                        .id
                        .parse::<Uuid>()
                        .is_ok_and(|id| resource.components.iter().any(|c| c.id == id))
            })
        {
            return Err(ApiError::new(
                409,
                "interview_operation_conflict",
                "an active device operation uses the previous definition; retry the interview after it finishes",
            ));
        }
        // A discovery of a device that left means it joined again, and it is back with its
        // previous name, groups and settings: the radio lists it, or it answered an interview
        // that began after it left. An interview that began before it left, and ended after,
        // was answered before it went.
        let returned = match (&resource.left_at, began) {
            (Some(left), Some(began)) if !interview::began_after(left, began) => None,
            _ => resource.left_at.take(),
        };
        let present = resource.left_at.is_none();
        if (joined && existing.is_none()) || returned.is_some() {
            resource.joined_at = Some(now());
        }
        let name = interview::follow_name(&resource, self.inventory.descriptors.get(&id), &d);
        let interview = d.interview_status();
        let manufacturer = crate::vendor_ikea::manufacturer_name(&d.manufacturer, &d.model);
        let changed = existing.is_none()
            || returned.is_some()
            || (joined && existing.is_none())
            || name.is_some()
            || resource.components != components
            || resource.profile_id != profile_id
            || resource.manufacturer != manufacturer
            || resource.model != d.model
            || resource.interview != interview
            || self.inventory.descriptors.get(&id) != Some(&d)
            || (present && resource.availability != "online");
        if let Some(name) = name {
            resource.name = name;
        }
        resource.interview = interview;
        // A device that is still away stays unavailable.
        if present {
            resource.availability = "online".into();
        }
        resource.components = components;
        resource.profile_id = profile_id;
        resource.manufacturer = manufacturer.into();
        resource.model = d.model.clone();
        if changed {
            resource.revision = (resource.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        }
        Ok(Discovery {
            resource,
            descriptor: d,
            plan,
            changed,
            reset_state,
            gone,
        })
    }
    fn component_dependencies(&self, ids: &std::collections::BTreeSet<Uuid>) -> bool {
        self.inventory.groups.values().any(|g| {
            g.members
                .iter()
                .chain(&g.pending_removals)
                .any(|c| ids.contains(c))
        }) || self
            .inventory
            .bindings
            .values()
            .filter(|b| b.status != "removed")
            .any(|b| {
                ids.contains(&b.source)
                    || b.destination.kind == "component"
                        && b.destination
                            .id
                            .parse::<Uuid>()
                            .is_ok_and(|v| ids.contains(&v))
            })
            || self
                .inventory
                .scenes
                .values()
                .filter(|s| s.status != "removed")
                .any(|s| {
                    s.targets
                        .iter()
                        .chain(&s.pending_removals)
                        .any(|v| ids.contains(&v.component_id))
                })
    }
    fn update_discovery_inventory(inventory: &mut Inventory, update: &Discovery) -> Vec<Value> {
        let mut changes = vec![];
        let id = update.resource.id;
        if update.reset_state
            && let Some(previous) = inventory.resources.get(&id)
        {
            let ids = previous
                .components
                .iter()
                .map(|c| c.id.to_string())
                .collect::<std::collections::BTreeSet<_>>();
            let paths = inventory
                .state
                .keys()
                .filter(|p| p.split_once('/').is_some_and(|(c, _)| ids.contains(c)))
                .cloned()
                .collect::<Vec<_>>();
            for path in paths {
                let previous = inventory.state.remove(&path).unwrap();
                if path.split_once('/').is_some_and(|(c, _)| {
                    update
                        .resource
                        .components
                        .iter()
                        .any(|v| v.id.to_string() == c)
                }) {
                    let observation = Observation {
                        value: Value::Null,
                        quality: "unknown".into(),
                        observed_at: None,
                        source: "device_interview".into(),
                        revision: previous.revision + 1,
                        stale: true,
                    };
                    changes.push(json!({"path":path,"observation":observation}));
                    inventory.state.insert(path, observation);
                }
            }
        }
        inventory.resources.insert(id, update.resource.clone());
        inventory.descriptors.insert(id, update.descriptor.clone());
        changes
    }
    fn emit_discovery(&mut self, update: Discovery, changes: Vec<Value>) {
        let id = update.resource.id;
        self.interview_addresses.remove(&id);
        if let Some(plan) = update.plan {
            self.plans.insert(id, plan);
            self.queue_device_setup(id, true);
        } else {
            self.plans.remove(&id);
        }
        self.radio_index.insert(
            (update.resource.network_id, update.descriptor.ieee.clone()),
            id,
        );
        if update.changed {
            self.emit(
                "resource.upsert",
                Target {
                    kind: "resource".into(),
                    id: id.to_string(),
                },
                json!(update.resource),
            );
        }
        for change in changes {
            let component = change["path"]
                .as_str()
                .unwrap()
                .split_once('/')
                .unwrap()
                .0
                .to_owned();
            self.emit(
                "state",
                Target {
                    kind: "component".into(),
                    id: component,
                },
                json!({"changes":[change]}),
            );
        }
    }
    /// A device the radio described: listed (`began` is `None`), or read by an interview that
    /// began then.
    async fn discovered(
        &mut self,
        network: Uuid,
        d: radio::Descriptor,
        joined: bool,
        began: Option<chrono::DateTime<Utc>>,
    ) {
        let known = self.radio_index.get(&(network, d.ieee.clone())).copied();
        match self.prepare_discovery(network, d, joined, began).await {
            Ok(update) => {
                let removed = self.rebuild(&update, joined).await;
                self.interview_outcome(update.resource.id, Ok(removed));
                let changes = Self::update_discovery_inventory(&mut self.inventory, &update);
                self.emit_discovery(update, changes);
                // A known device that joined again may have been reset: check what the
                // records say it holds.
                if joined && let Some(id) = known {
                    self.queue_reconcile(id, management_work::Reason::Joined, false);
                }
            }
            Err(error) => {
                tracing::warn!(code=%error.code, message=%error.message, "device descriptor not applied");
                if let Some(id) = known {
                    self.interview_outcome(id, Err(&error));
                }
            }
        }
    }
    async fn finish_interview(
        &mut self,
        network: Uuid,
        id: Uuid,
        result: Value,
    ) -> anyhow::Result<()> {
        let Some(mut op) = self.operations.get(&id).filter(|o| o.active()).cloned() else {
            return Ok(());
        };
        let update = serde_json::from_value::<radio::Descriptor>(result["descriptor"].clone())
            .ok()
            .filter(|d| {
                op.target
                    .id
                    .parse::<Uuid>()
                    .ok()
                    .and_then(|id| self.inventory.resources.get(&id))
                    .is_some_and(|r| r.network_id == network && r.external_ids.ieee_is(&d.ieee))
            })
            .ok_or_else(|| {
                ApiError::new(
                    422,
                    "invalid_coordinator_reply",
                    "interview descriptor does not match the requested device",
                )
            });
        let reset = self.reset_interviews.remove(&id);
        // The interview began when it was asked for.
        let began = chrono::DateTime::parse_from_rfc3339(&op.created_at)
            .ok()
            .map(|at| at.with_timezone(&Utc));
        // A device that left and is interviewed on its return may have been reset; one that
        // left while it was interviewed has not returned.
        let returning = op.target.id.parse::<Uuid>().ok().filter(|r| {
            self.inventory
                .resources
                .get(r)
                .and_then(|r| r.left_at.as_deref())
                .is_some_and(|left| began.is_none_or(|began| interview::began_after(left, began)))
        });
        let update = match update {
            Ok(d) if reset => self.prepare_from_scratch(network, d, began).await,
            Ok(d) => self.prepare_discovery(network, d, false, began).await,
            Err(error) => Err(error),
        };
        op.updated_at = now();
        op.evidence.push(json!({"kind":"protocol_response","at":now(),"source":self.inventory.networks.get(&network).map(|n|n.backend.as_str()).unwrap_or("unknown")}));
        match update {
            Ok(update) => {
                let removed = self.rebuild(&update, true).await;
                let mut result = result;
                if !removed.is_empty() {
                    result["removed"] = json!(removed);
                }
                self.interview_outcome(update.resource.id, Ok(removed));
                let mut inventory = self.inventory.clone();
                let changes = Self::update_discovery_inventory(&mut inventory, &update);
                op.status = "succeeded".into();
                op.result = Some(result);
                op.progress = Some(Progress {
                    stage: "complete".into(),
                    completed: 1,
                    total: 1,
                });
                self.store
                    .commit(vec![op.clone()], Some(inventory.clone()))
                    .await?;
                self.inventory = inventory;
                self.backup_changed(network);
                self.emit_discovery(update, changes);
                if let Some(resource) = returning
                    && !reset
                {
                    self.queue_reconcile(resource, management_work::Reason::Joined, false);
                }
            }
            Err(error) => {
                op.status = "failed".into();
                op.result = None;
                op.error = Some(json!({"code":error.code,"message":error.message}));
                op.progress = Some(Progress {
                    stage: "not_applied".into(),
                    completed: 0,
                    total: 1,
                });
                self.store.commit(vec![op.clone()], None).await?;
            }
        }
        self.operations.insert(id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(())
    }
    fn emit_scene(&mut self, id: Uuid) {
        if let Some(scene) = self.inventory.scenes.get(&id) {
            let removed = scene.status == "removed";
            let data = if removed {
                json!({"id":id})
            } else {
                json!(scene)
            };
            self.emit(
                if removed {
                    "scene.removed"
                } else {
                    "scene.upsert"
                },
                Target {
                    kind: "scene".into(),
                    id: id.to_string(),
                },
                data,
            );
        }
    }
    fn emit_binding(&mut self, id: Uuid) {
        if let Some(binding) = self.inventory.bindings.get(&id) {
            let removed = binding.status == "removed";
            let data = if removed {
                json!({"id":id})
            } else {
                json!(binding)
            };
            self.emit(
                if removed {
                    "binding.removed"
                } else {
                    "binding.upsert"
                },
                Target {
                    kind: "binding".into(),
                    id: id.to_string(),
                },
                data,
            );
        }
    }
    fn emit_group(&mut self, id: Uuid) {
        let target = Target {
            kind: "group".into(),
            id: id.to_string(),
        };
        if let Some(group) = self.inventory.groups.get(&id) {
            self.emit("group.upsert", target, json!(group));
        } else {
            self.emit("group.removed", target, json!({"id":id}));
        }
    }
    fn availability(&mut self, network: Uuid, online: bool) {
        self.availability_reset(network);
        let availability = if online { "online" } else { "unavailable" };
        let previous = self.seq;
        for resource in self.inventory.resources.values_mut_where(|r| {
            r.network_id == network
                && (!online || r.left_at.is_none())
                && r.availability != availability
        }) {
            resource.availability = availability.into();
            resource.revision = (resource.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
            self.replay.emit(
                self.epoch,
                &mut self.seq,
                "resource.upsert",
                Target {
                    kind: "resource".into(),
                    id: resource.id.to_string(),
                },
                json!(resource),
                None,
            );
            if !online {
                for component in &resource.components {
                    let prefix = format!("{}/", component.id);
                    for (path, observation) in self
                        .inventory
                        .state
                        .range_mut(prefix.clone()..)
                        .take_while(|(path, _)| path.starts_with(&prefix))
                    {
                        if observation.stale {
                            continue;
                        }
                        observation.stale = true;
                        observation.revision += 1;
                        self.replay.emit(
                            self.epoch,
                            &mut self.seq,
                            "state",
                            Target {
                                kind: "component".into(),
                                id: component.id.to_string(),
                            },
                            json!({"changes":[{"path":path,"observation":observation}]}),
                            None,
                        );
                    }
                }
            }
        }
        if self.seq != previous {
            self.updates.send_replace(self.seq);
        }
    }
    fn report(&mut self, network: Uuid, report: radio::Report) -> Option<(String, Observation)> {
        self.report_inner(network, report, true, radio::Link::default())
    }
    fn cluster_command(
        &mut self,
        network: Uuid,
        command: crate::device_events::ClusterCommand,
        link: radio::Link,
    ) -> Result<Option<String>, u8> {
        // Manufacturer commands are accepted only where a vendor handler decodes them; the
        // matched model's event mapping decides.
        if command.manufacturer.is_some()
            && !(command.cluster == crate::vendor_ikea::SCENES
                && command.manufacturer == Some(crate::vendor_ikea::MANUFACTURER))
            && !crate::vendor_buttons::manufacturer_frame(
                command.cluster,
                command.command,
                command.manufacturer,
            )
        {
            return Err(0x83);
        }
        if !command.valid() {
            return Err(0x81);
        }
        let Some(id) = self
            .radio_index
            .get(&(network, command.ieee.clone()))
            .copied()
        else {
            return Err(0x81);
        };
        self.mark_seen(id, Some(link));
        if let Some((event, parameters)) = crate::device_events::lock_event(&command) {
            let component = self
                .inventory
                .resources
                .get(&id)
                .and_then(|r| {
                    r.components.iter().find(|c| {
                        c.endpoint == command.endpoint
                            && c.capabilities.iter().any(|v| v["id"] == "zeesm.lock")
                    })
                })
                .ok_or(0x81)?
                .id;
            self.emit_owned("event", Target { kind: "component".into(), id: component.to_string() },
                json!({"resource_id":id,"capability":"zeesm.lock","event":event,"parameters":parameters,
                    "source":"zigbee.command","endpoint":command.endpoint,"cluster":command.cluster,
                    "command":command.command,"zcl_sequence":command.sequence}), Some(id));
            return Ok(Some(event.to_string()));
        }
        let (key, primitive, mut parameters) = self.plans.get(&id).ok_or(0x81)?.event(&command)?;
        // Tuya and Hue remotes repeat a press under the same sequence number when they miss
        // its answer; upstream drops the repeat (bounded per device endpoint).
        if crate::vendor_buttons::deduplicated(primitive)
            && self.recent_presses.repeated(
                id,
                command.endpoint,
                command.sequence,
                std::time::Instant::now(),
            )
        {
            return Ok(None);
        }
        // The IKEA motion sensor's On with timed off is occupancy, not a press.
        if primitive == crate::vendor_buttons::IKEA_MOTION_PRIMITIVE {
            let key = key.to_owned();
            self.timed_occupancy(id, &key, &parameters);
            return Ok(Some("occupancy".into()));
        }
        let Some(resource) = self.inventory.resources.get(&id) else {
            return Err(0x81);
        };
        let Some(component) = resource
            .components
            .iter()
            .find(|c| c.key == key && c.endpoint == command.endpoint)
        else {
            return Err(0x81);
        };
        // An IKEA arrow release is named after the hold it ends; a stray release is dropped.
        let component_id = component.id;
        let trailing_on =
            crate::vendor_ikea::sends_on_after_arrow(&resource.manufacturer, &resource.model);
        if let Some(action) = parameters["action"].as_str().map(str::to_owned) {
            if action == "on"
                && trailing_on
                && self
                    .arrow_released
                    .remove(&id)
                    .is_some_and(|at| at.elapsed() < crate::vendor_ikea::TRAILING_ON)
            {
                return Ok(None);
            }
            if action == "arrow_release" {
                let release = self
                    .arrow_holds
                    .remove(&component_id)
                    .and_then(crate::vendor_ikea::release_of)
                    .ok_or(0x81)?;
                parameters["action"] = json!(release);
                if trailing_on {
                    // Bounded by the number of devices.
                    self.arrow_released.insert(id, std::time::Instant::now());
                }
            } else if let Some(hold) = crate::vendor_ikea::ARROW_ACTIONS
                .into_iter()
                .find(|a| *a == action && a.ends_with("_hold"))
            {
                // Bounded by the number of components.
                self.arrow_holds.insert(component_id, hold);
            }
        }
        let target = Target {
            kind: "component".into(),
            id: component_id.to_string(),
        };
        let action = parameters["action"].as_str().map(String::from);
        self.emit_owned("event", target,
            json!({"resource_id":id,"capability":"zeesm.button","event":"action","parameters":parameters,
                "source":"zigbee.command","endpoint":command.endpoint,"cluster":command.cluster,
                "command":command.command,"zcl_sequence":command.sequence}), Some(id));
        Ok(action.or_else(|| Some("action".into())))
    }
    fn device_event_gap(&mut self, network: Uuid, reason: &str) {
        let targets: Vec<_> = self
            .inventory
            .resources
            .values()
            .filter(|r| r.network_id == network && r.availability == "online")
            .flat_map(|r| {
                r.components
                    .iter()
                    .filter(|c| c.capabilities.iter().any(|v| v["id"] == "zeesm.button"))
                    .map(|c| (r.id, c.id))
            })
            .collect();
        for (resource, component) in targets {
            self.emit_owned(
                "event",
                Target {
                    kind: "component".into(),
                    id: component.to_string(),
                },
                json!({"resource_id":resource,"capability":"zeesm.button","event":"gap",
                    "parameters":{"reason":reason},"source":"zigbee.transport"}),
                Some(resource),
            );
        }
    }
    /// `checkpoint` is false for current values a coordinator held, which are not a frame
    /// received now; `link` is the reception of the frame that carried the report.
    fn report_inner(
        &mut self,
        network: Uuid,
        report: radio::Report,
        checkpoint: bool,
        link: radio::Link,
    ) -> Option<(String, Observation)> {
        let id = *self.radio_index.get(&(network, report.ieee.clone()))?;
        self.mark_seen(id, checkpoint.then_some(link));
        if checkpoint {
            self.lumi_position_report(id, &report);
            self.lumi_woke(id);
            if report.cluster == crate::tuya::CLUSTER {
                self.tuya_base_reported(id);
            }
        }
        if crate::vendor::announces_reset(report.cluster, report.attribute, &report.value) {
            self.queue_lumi_write(id, "vendor.keep_settings");
            return None;
        }
        // A W100 asking for its thermostat state gets the gateway's desired state: the
        // setpoint write sends every field.
        if checkpoint
            && report.cluster == crate::vendor::LUMI_CLUSTER
            && let Some((component, vendor)) = self.lumi_vendor(id)
            && crate::vendor::requests_thermostat_state(
                &vendor,
                report.cluster,
                report.attribute,
                &report.value,
            )
        {
            let setpoint = self
                .inventory
                .state
                .get(&format!("{component}/occupied_heating_setpoint"))
                .and_then(|o| o.value.as_f64())
                .unwrap_or(15.0);
            self.lumi_send(
                id,
                component,
                json!({"occupied_heating_setpoint": setpoint}),
            );
            return None;
        }
        if checkpoint
            && report.cluster == crate::vendor::LUMI_CLUSTER
            && let Some((component, vendor)) = self.lumi_vendor(id)
            && crate::vendor::requests_external_temperature(
                &vendor,
                report.cluster,
                report.attribute,
                &report.value,
            )
        {
            self.lumi_sample_requested(id, component);
            return None;
        }
        if report.cluster == crate::vendor::LUMI_CLUSTER
            && self.lumi_vendor(id).is_some_and(|(_, v)| {
                crate::vendor::announces_leave(&v, report.cluster, report.attribute, &report.value)
            })
        {
            self.queue_lumi_write(id, "vendor.prevent_leave");
            return None;
        }
        // Button actions some devices report as attribute values are events, not state. A
        // coordinator's inventory snapshot (`checkpoint` false) carries current values, not
        // presses, so it raises no events.
        if checkpoint
            && let Some((key, endpoint, parameters, (lumi, keeps_state))) = self
                .plans
                .get(&id)
                .and_then(|plan| plan.attribute_event(&report))
                .map(|(key, endpoint, value, primitive)| {
                    let lumi = crate::vendor_buttons::family(primitive).is_none();
                    let keeps_state = crate::vendor_buttons::keeps_state(primitive);
                    (key.to_owned(), endpoint, value, (lumi, keeps_state))
                })
        {
            // Older Aqara wall switches report rocker holds and releases as On/Off values.
            let mut parameters = parameters;
            if report.cluster == crate::vendor_lumi::ON_OFF
                && lumi
                && let Some(action) = parameters["action"].as_str()
            {
                parameters["action"] = json!(self.lumi_press(id, report.endpoint, action)?);
            }
            // The older vibration sensor's vibration also sets its vibration state.
            if report.cluster == crate::vendor_lumi::DOOR_LOCK
                && parameters["action"] == "vibration"
            {
                self.lumi_vibration(id);
            }
            let component = self
                .inventory
                .resources
                .get(&id)?
                .components
                .iter()
                .find(|c| c.key == key && c.endpoint == endpoint)?
                .id;
            let action = parameters["action"].as_str().unwrap_or("action").to_owned();
            crate::support::global().reading(id, &report, vec![action]);
            self.emit_owned(
                "event",
                Target {
                    kind: "component".into(),
                    id: component.to_string(),
                },
                json!({"resource_id":id,"capability":"zeesm.button","event":"action","parameters":parameters,
                    "source":"zigbee.attribute","endpoint":report.endpoint,"cluster":report.cluster,
                    "attribute":report.attribute}),
                Some(id),
            );
            // An Aqara lock's final status also sets its lock states, and a DNCKAT key's press
            // its relay state.
            if !(keeps_state
                || (report.cluster == crate::vendor_lumi::DOOR_LOCK
                    && report.attribute == crate::vendor_lumi::LOCK_STATUS))
            {
                return None;
            }
        }
        // A bitmap attribute (IAS zone status) can carry several properties; a Tuya
        // thermostat's system mode also reads the mode its device last reported.
        let resource = self.inventory.resources.get(&id);
        let state = &self.inventory.state;
        let observed = |component: &str, property: &str| {
            let c = resource?.components.iter().find(|c| c.key == component)?;
            state
                .get(&format!("{}/{property}", c.id))
                .filter(|o| o.quality == "known")
                .map(|o| o.value.clone())
        };
        let decoded = self
            .plans
            .get(&id)
            .map(|plan| plan.decode_all(&report, &observed))
            .unwrap_or_default();
        let decoded: Vec<_> = decoded
            .into_iter()
            .filter_map(|(component, property, value)| {
                let value = self.lumi_reading(id, &report, &component, &property, value)?;
                let (property, value) =
                    self.measurement_reading(id, &report, &component, property, value, checkpoint)?;
                Some((component, property, value))
            })
            .collect();
        // A recorded device's reading is kept with what its plan made of it; values a
        // coordinator held (`checkpoint` false) are not frames.
        if checkpoint && crate::support::global().any() {
            let interpreted = decoded.iter().map(|(_, p, _)| p.clone()).collect();
            crate::support::global().reading(id, &report, interpreted);
        }
        let mut last = None;
        for (component, property, value) in decoded {
            last = self.observe(id, &component, &property, value, checkpoint);
        }
        last
    }
    fn observe(
        &mut self,
        id: Uuid,
        component: &str,
        property: &str,
        value: Value,
        checkpoint: bool,
    ) -> Option<(String, Observation)> {
        self.observe_from(id, component, property, value, checkpoint, "zigbee.report")
    }
    fn observe_from(
        &mut self,
        id: Uuid,
        component: &str,
        property: &str,
        value: Value,
        checkpoint: bool,
        source: &str,
    ) -> Option<(String, Observation)> {
        // Read-only: mutable access would give the whole resources section a new generation,
        // so every report would re-encode every device at the next commit.
        let r = self.inventory.resources.get(&id)?;
        let c = r.components.iter().find(|c| c.key == component)?;
        // Observation revisions are independent of resource metadata revisions.
        // Routine telemetry must not invalidate pending configuration edits.
        let target = Target {
            kind: "component".into(),
            id: c.id.to_string(),
        };
        let path = format!("{}/{property}", c.id);
        let battery = property == "battery" && crate::battery::carries(c);
        let revision = self.inventory.state.get(&path).map_or(0, |o| o.revision) + 1;
        // The first battery reading of each day becomes that day's planner sample.
        let sample = if battery {
            let today = crate::battery::today();
            let level = crate::battery::due(self.inventory.state.get(&path), &value, today);
            level.map(|level| (today, level))
        } else {
            None
        };
        let quality = if value.is_null() { "unknown" } else { "known" };
        let observation = Observation {
            value,
            quality: quality.into(),
            observed_at: Some(crate::model::Stamp::now()),
            source: crate::model::shared(source.to_owned()),
            revision,
            stale: false,
        };
        self.inventory
            .state
            .insert(path.clone(), observation.clone());
        self.confirmation_report(&path);
        self.emit_owned(
            "state",
            target,
            json!({"changes":[{"path":path,"observation":observation}]}),
            Some(id),
        );
        if checkpoint {
            self.dirty_observations.insert(path.clone());
        }
        if let Some((day, level)) = sample {
            self.record_battery(id, day, level);
        }
        Some((path, observation))
    }
}
fn accepted(op: &Operation) -> Value {
    json!({"operation_id":op.operation_id,"status":op.status,"status_url":format!("/api/v1/operations/{}",op.operation_id)})
}
