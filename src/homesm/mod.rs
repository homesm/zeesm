//! The `module` role: zeesm as HomeSM's Zigbee module (feature `homesm-module`).
//!
//! `zeesm module --endpoint <socket or pipe> --data <folder> [--memory-mib n] [--core-uid uid]`
//! runs the Zigbee application in this process and speaks HomeSM's module protocol to the
//! HomeSM core through HomeSM's module kit, which owns the transport, `hello`, snapshots,
//! cursors, subscriptions, gaps and batching. This module calls the application directly, as
//! the MQTT connector does: it follows the application's change stream, translates devices,
//! readings and events into HomeSM's catalogue, and turns the core's requests into zeesm
//! operations. No HTTP API, web UI, MQTT or credentials run in this role, and no names, rooms
//! or rights are kept: the core owns them.
//!
//! The data folder holds `zeesm.toml` (the radio and network this module runs, written by the
//! set-up conversations) and `zeesm/` (zeesm's own data directory: the database with the
//! network's coordinator checkpoints, keys and device interviews).

mod backup;
mod commands;
mod control;
mod firmware;
mod manage;
mod map;
mod reconnect;
pub mod search;
mod setup;
mod translate;
mod updates;

use crate::app::{Action, App, Follower};
use crate::config::Config;
use crate::model::{Cursor, OperationRequest, Target};
use anyhow::{Context, Result};
use homesm_base::{Data, Quality};
use homesm_modkit::{Notifier, Request};
use homesm_protocol::{
    Availability, Health, HealthState, ModuleInfo, Network as NetworkHealth, NetworkState, OpState,
    Operation, OperationKind, Radio, Reading, RpcError, code, connects,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use translate::{Mapped, Press};
use uuid::Uuid;

/// The principal this role acts as inside the application: the module has the whole gateway.
const PRINCIPAL: &str = "admin";
/// A pairing window HomeSM asks for without its length.
const PAIRING_DEFAULT_S: u32 = 180;
/// A device's signal reading is refreshed with its reports at most this often.
const SIGNAL_EVERY: Duration = Duration::from_secs(300);
/// Operations this module follows at once (commands, windows, interviews, set-up steps).
const MAX_PENDING: usize = 256;
/// How long zeesm waits, after the device acknowledged a command, for its report of the new
/// state, unless the command's plan names a longer time.
const REPORT_WAIT_MS: u64 = 3_000;
/// A device's values are read again at most this often.
const REFRESH_EVERY: Duration = Duration::from_secs(60);
/// The module's own name for the networks it runs, in zeesm's settings.
pub(crate) const NETWORK_NAME: &str = "Zigbee";
/// A network's title for people; with several, each adds its radio.
const NETWORK_TITLE: &str = "Zigbee network";
/// The longest network title HomeSM takes.
const TITLE_MAX: usize = 60;

/// Runs the role until the core asks it to shut down or the process is stopped.
pub fn run(args: &[String]) -> Result<()> {
    let args = homesm_modkit::Args::parse(args).map_err(anyhow::Error::msg)?;
    // Nobody signs in to the module: the core is its only client.
    crate::credentials::serve_no_api();
    if let Some(mib) = args.memory_mib
        && !homesm_modkit::limit_memory(mib)
    {
        tracing::info!("this system holds the module to no memory cap");
    }
    std::fs::create_dir_all(&args.data_dir)
        .with_context(|| format!("cannot create the data folder {}", args.data_dir.display()))?;
    // The folder of firmware images a check offers.
    let images = args.data_dir.join(firmware::FOLDER);
    std::fs::create_dir_all(&images)
        .with_context(|| format!("cannot create the firmware folder {}", images.display()))?;
    // The process creates its files privately; the folder of its socket, when it makes one,
    // stays open to the core's group.
    #[cfg(unix)]
    if let Some(dir) = Path::new(&args.endpoint).parent()
        && !dir.as_os_str().is_empty()
        && !dir.exists()
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o770))?;
    }
    let lock = lock(&args.data_dir)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(crate::config::RUNTIME_THREADS)
        .max_blocking_threads(crate::config::RUNTIME_THREADS)
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(args));
    runtime.shutdown_timeout(Duration::from_millis(100));
    drop(lock);
    result
}

/// Runs one piece of zeesm's configuration work without an API: what `zeesm serve` does with
/// it, but a change that would need the program to start again (its API, connectors or
/// catalog) and a move of the data directory are refused.
async fn configure(
    controller: &crate::configuration_apply::Controller,
    app: &App,
    current: &Config,
    work: crate::configuration_apply::Work,
) -> Result<()> {
    use crate::configuration_apply::{Command, Controller, Executed};
    let refuse = |id| {
        let error = json!({"code":"configuration_unavailable",
            "message":"The Zigbee module changes its networks' settings only, without starting again."});
        Controller::command(app, Command::Failed { id, error })
    };
    let id = work.id;
    match controller.execute(app, current, None, work).await? {
        None => {}
        Some(Executed::Migration(_)) => {
            refuse(id).await?;
        }
        Some(Executed::Change(change)) if change.restart => {
            refuse(change.id).await?;
        }
        Some(Executed::Change(change)) if controller.commit(app, &change, current).await? => {
            let change = *change;
            Controller::command(
                app,
                Command::Activate {
                    id: change.id,
                    candidate: Box::new(change.candidate),
                    credentials: change.inputs.credentials,
                },
            )
            .await?;
        }
        // Not committed: the operation says why.
        Some(Executed::Change(_)) => {}
    }
    Ok(())
}

/// Holds the data folder for this process, so that no second zeesm opens it.
fn lock(data: &Path) -> Result<std::fs::File> {
    use fs2::FileExt;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data.join("module.lock"))?;
    file.try_lock_exclusive()
        .context("another zeesm uses this data folder")?;
    Ok(file)
}

/// The makers people look for when they add a Zigbee device, at most HomeSM's 40.
const BRANDS: [&str; 32] = [
    "Aqara",
    "IKEA",
    "Philips Hue",
    "Tuya",
    "Sonoff",
    "Xiaomi",
    "Moes",
    "Lidl",
    "Innr",
    "Ledvance",
    "Osram",
    "Gledopto",
    "Heiman",
    "Schneider Electric",
    "Legrand",
    "Danfoss",
    "Bosch",
    "Sengled",
    "Paulmann",
    "Müller Licht",
    "Zemismart",
    "Third Reality",
    "Develco",
    "Frient",
    "SmartThings",
    "Sinopé",
    "Ubisys",
    "Nous",
    "Namron",
    "Shelly",
    "Salus",
    "Livarno",
];

fn info() -> ModuleInfo {
    ModuleInfo::new("zigbee", "Zigbee", env!("CARGO_PKG_VERSION"))
        .offers(&[
            "setup",
            "pairing",
            "remove",
            "interview",
            "diagnostics",
            "refresh",
            "firmware",
        ])
        .setup(setup::flows())
        .connects(&[connects::ZIGBEE])
        .brands(&BRANDS)
}

async fn serve(args: homesm_modkit::Args) -> Result<()> {
    let (notifier, requests, runner) = homesm_modkit::start(info());
    let module = Module::new(args.data_dir.clone(), notifier)?;
    let (done_tx, done_rx) = oneshot::channel();
    let (stop_tx, stop_rx) = oneshot::channel();
    tokio::spawn(async move {
        module.serve(requests, stop_rx).await;
        let _ = done_tx.send(());
    });
    let signal = stop_signal();
    tokio::pin!(signal);
    // Started by the core, the module ends with it: the core holds the module's standard input
    // open, and the pipe closes when the core stops or dies. Run by a service manager
    // (`--service`), it has no such pipe and runs until it is stopped.
    let pipe = if args.service() {
        None
    } else {
        Some(watch_core_pipe()?)
    };
    let core_gone = async move {
        match pipe {
            Some(closed) => {
                let _ = closed.await;
            }
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(core_gone);
    tokio::select! {
        result = runner.run(&args) => {
            result.context("the module endpoint failed")?;
        }
        _ = &mut signal => {
            // Stopped by the host: the same orderly stop as a shutdown request.
            tracing::info!("stopping");
            let _ = stop_tx.send(());
        }
        _ = &mut core_gone => {
            // The core is gone without asking: the same orderly stop, so that the network
            // saves its checkpoint and the radio and the data folder are free for the next
            // module the core starts.
            tracing::info!("the core's pipe on standard input closed; stopping");
            let _ = stop_tx.send(());
        }
    }
    // The application stops its network and saves its checkpoint first.
    let _ = tokio::time::timeout(crate::app::SHUTDOWN, done_rx).await;
    Ok(())
}

/// Watches standard input on a thread of its own, since a blocking read cannot be cancelled
/// portably: the receiver resolves once the pipe reaches its end or fails (on Windows a closed
/// pipe is an error). Whatever the core writes there is read and ignored.
fn watch_core_pipe() -> Result<oneshot::Receiver<()>> {
    let (closed_tx, closed_rx) = oneshot::channel();
    std::thread::Builder::new()
        .name("core-pipe".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut sink = [0_u8; 64];
            loop {
                match std::io::Read::read(&mut stdin, &mut sink) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        tracing::debug!(%error, "standard input failed");
                        break;
                    }
                }
            }
            let _ = closed_tx.send(());
        })
        .context("cannot watch the core's pipe on standard input")?;
    Ok(closed_rx)
}

async fn stop_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {_ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {}}
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Work a set-up conversation asks of the module's own loop, which owns the application.
pub(crate) enum Internal {
    /// The configuration zeesm runs now, as its API answers `GET /configuration`: the settings
    /// with their revision.
    Configuration {
        reply: oneshot::Sender<Result<Value, String>>,
    },
    /// The networks' settings changed: follow zeesm's configuration.
    Reload { reply: oneshot::Sender<()> },
    /// Submit an operation and answer when it ends, with its final status record; `started`
    /// answers with its id once zeesm admitted it.
    Run {
        request: Box<OperationRequest>,
        started: Option<oneshot::Sender<Uuid>>,
        reply: oneshot::Sender<Result<Value, setup::Refusal>>,
    },
    /// Read one record (`networks`, `operations`, `checkup`) of the application.
    Query {
        collection: &'static str,
        id: String,
        reply: oneshot::Sender<Result<Value, setup::Refusal>>,
    },
    /// Read every item of a collection (`groups`, `bindings`, `scenes`, or `topology` of a
    /// network), at most [`manage::MAX_LIST`].
    List {
        collection: &'static str,
        id: Option<String>,
        reply: oneshot::Sender<Result<Vec<Value>, String>>,
    },
    /// The devices the module reports, as the conversations show and choose them.
    Known {
        reply: oneshot::Sender<Vec<manage::Known>>,
    },
    /// The networks people see, as `health` reports them.
    Networks { reply: oneshot::Sender<Vec<Listed>> },
    /// A network's map HomeSM asked for ended (`map.rs`).
    MapDone { network: Uuid },
    /// The actions zeesm offers on a target, with whether each is available now and why not,
    /// as the API's action discovery answers.
    Discover {
        target: Target,
        reply: oneshot::Sender<Result<Vec<Value>, String>>,
    },
    /// Stop a running operation, where zeesm can.
    Cancel {
        operation: Uuid,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// The configuration the module runs now.
    Config { reply: oneshot::Sender<Box<Config>> },
    /// The application, while it runs.
    App { reply: oneshot::Sender<Option<App>> },
    /// Answer once the network runs, or when it stopped with a blank radio.
    WaitReady {
        network: Uuid,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// A set-up conversation ended.
    SetupEnded,
    /// The device a reconnect conversation brings back, as the module knows it.
    Reconnecting {
        device: String,
        reply: oneshot::Sender<Result<Reconnecting, RpcError>>,
    },
    /// Answer once the device is back on its network, or a device new to the network joined
    /// it.
    Comeback {
        resource: Uuid,
        network: Uuid,
        reply: oneshot::Sender<Back>,
    },
}

/// A device a reconnect conversation brings back.
pub(crate) struct Reconnecting {
    pub resource: Uuid,
    pub network: Uuid,
    /// Its model, as people know it.
    pub model: String,
    /// It answers: nothing needs doing.
    pub online: bool,
    /// It runs on mains power.
    pub mains: bool,
    /// Its network runs.
    pub running: bool,
    /// A pairing window is open on its network.
    pub pairing: bool,
}

/// What a reconnect conversation waited for.
pub(crate) enum Back {
    /// The device is back on its network.
    Same,
    /// Another device joined the network instead: its id.
    New(String),
}

/// A reconnect conversation waiting for its device.
struct Comeback {
    resource: Uuid,
    network: Uuid,
    /// The devices known when it began waiting: any other is new.
    known: HashSet<Uuid>,
    reply: oneshot::Sender<Back>,
}

/// zeesm's record of a device, kept as its JSON text: as a tree of values it repeats every
/// capability's description for each device, several times the text's size. What the module asks
/// often is read once; the rest is parsed when a device is translated again.
struct Record {
    text: Box<str>,
    network: Option<Uuid>,
    revision: Value,
    /// It runs on batteries, as zeesm counts it ([`crate::battery::powering`]).
    battery: bool,
}

impl Record {
    fn new(resource: &Value) -> Self {
        Self {
            text: resource.to_string().into_boxed_str(),
            network: resource["network_id"].as_str().and_then(|n| n.parse().ok()),
            revision: resource["revision"].clone(),
            battery: resource["components"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| {
                    c["capabilities"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(crate::battery::powering)
                }),
        }
    }

    /// The whole record.
    fn value(&self) -> Value {
        serde_json::from_str(&self.text).expect("the text was written from a value")
    }
}

/// What zeesm's interview of a device says, kept until the device's make-up changes.
#[derive(Clone, Debug, Default)]
struct Interviewed {
    /// What it was read for: the device's maker, model and components.
    fingerprint: String,
    /// Its endpoints with their device types and clusters.
    endpoints: Vec<Value>,
    /// The software build its Basic cluster reported.
    firmware: Option<String>,
    /// Its node descriptor's logical type (0 coordinator, 1 router, 2 end device), where read.
    logical_type: Option<u8>,
}

impl Interviewed {
    /// Whether the device serves firmware updates: an OTA Upgrade client cluster (0x0019).
    fn updatable(&self) -> bool {
        self.endpoints.iter().any(|e| {
            e["output_clusters"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c == crate::ota::CLUSTER))
        })
    }
}

/// What the module waits for of a zeesm operation.
enum Pending {
    Command {
        op: String,
        wants: String,
        stateful: bool,
        device: String,
    },
    Interview {
        op: String,
    },
    Diagnostics {
        op: String,
    },
    /// One opening of a pairing window.
    Pairing {
        op: String,
    },
    /// The closing of a window HomeSM cancelled: it is cancelled once zeesm closed it.
    PairingClosed {
        op: String,
    },
    /// A device's values read again (`refresh`).
    Refresh,
    /// A device removal's leave request; the device is forgotten when it ends.
    Leave {
        resource: Uuid,
    },
    Forget,
    Wait(oneshot::Sender<Value>),
    /// A firmware check's or update's operation.
    Firmware(updates::Wait),
    /// A step of a network's stop, start or restart HomeSM asked for.
    Control {
        op: String,
        wait: control::Wait,
    },
}

/// One of the module's networks as people see it: made, taken over or restored (a radio a
/// set-up only tried is not one yet).
#[derive(Clone, Debug)]
pub(crate) struct Listed {
    pub id: Uuid,
    /// Its title, unique among the module's networks.
    pub title: String,
    /// Its radio's title ("SMHUB radio 1 (TI CC2652P)").
    pub radio: String,
    pub transport: String,
    /// zeesm's record of the network.
    pub record: Value,
    /// The devices the module reports on it.
    pub devices: usize,
}

/// Whether a network was set up: its settings start it, or zeesm knows its coordinator. A
/// radio the network set-up wrote while it reads what the radio holds is neither.
pub(crate) fn set_up(config: &crate::config::NetworkConfig, record: &Value) -> bool {
    config.autostart || record["coordinator_identity"].is_object()
}

/// The networks' titles, for their radios' titles in order: "Zigbee network" for the only
/// one; with several each names its radio ("Zigbee network on SMHUB radio 1 (TI CC2652P)"),
/// and titles that would be the same are numbered.
pub(crate) fn titles(radios: &[String]) -> Vec<String> {
    if radios.len() == 1 {
        return vec![NETWORK_TITLE.to_owned()];
    }
    let full: Vec<String> = radios
        .iter()
        .map(|radio| format!("{NETWORK_TITLE} on {radio}"))
        .collect();
    let clipped: Vec<String> = full.iter().map(|t| clip_to(t.clone(), TITLE_MAX)).collect();
    clipped
        .iter()
        .enumerate()
        .map(|(i, title)| {
            if clipped.iter().filter(|t| *t == title).count() == 1 {
                return title.clone();
            }
            let n = clipped[..=i].iter().filter(|t| *t == title).count();
            let suffix = format!(" ({n})");
            format!(
                "{}{suffix}",
                clip_to(full[i].clone(), TITLE_MAX - suffix.len())
            )
        })
        .collect()
}

/// A pairing window HomeSM follows as a long operation, one per network at most. It ends when
/// zeesm's window does: zeesm opens it once for the time asked, and never again by itself.
struct Window {
    op: String,
    network: Uuid,
    seconds: u32,
    /// When zeesm's window ends, from its record, once zeesm opened it.
    until: Option<Instant>,
    /// Devices known when the window opened.
    known: HashSet<Uuid>,
}

struct Module {
    data: PathBuf,
    notifier: Notifier,
    config: Config,
    app: Option<App>,
    app_error: Option<String>,
    _follower: Option<Follower>,
    /// The task running the application's network management work.
    executor: Option<tokio::task::JoinHandle<()>>,
    memberships: Option<watch::Receiver<u64>>,
    updates: Option<watch::Receiver<u64>>,
    /// The image each device's OTA client runs, as zeesm knows it ([`App::ota_identities`]).
    ota_versions: Option<watch::Receiver<BTreeMap<Uuid, crate::ota_index::Identity>>>,
    /// The devices with an OTA client whose version the module took from zeesm or asked it to
    /// read.
    versions_asked: HashSet<Uuid>,
    at: Option<Cursor>,
    snapshot_due: Option<Instant>,
    networks: BTreeMap<Uuid, Value>,
    resources: HashMap<Uuid, Record>,
    /// Interviewed endpoints and firmware per resource, with the fingerprint they were read
    /// for.
    endpoints: HashMap<Uuid, Interviewed>,
    mapped: HashMap<Uuid, Mapped>,
    by_device: HashMap<String, Uuid>,
    by_component: HashMap<Uuid, Uuid>,
    state: HashMap<String, Value>,
    signal_at: HashMap<Uuid, Instant>,
    /// The button part a Level Control move holds, per component.
    held: HashMap<Uuid, String>,
    pending: HashMap<Uuid, Pending>,
    /// Long operations by HomeSM op id.
    long: HashMap<String, Uuid>,
    /// When each device's values were last read again, within a minute.
    refreshed: HashMap<Uuid, Instant>,
    windows: Vec<Window>,
    /// A removed device whose leave request ended, to be forgotten next.
    removal_next: Option<Uuid>,
    /// Set-up steps waiting for a network to run.
    ready_waiters: Vec<(Uuid, oneshot::Sender<Result<(), String>>)>,
    health: Option<Health>,
    /// The radios' names for people, by transport, worked out when the application starts.
    radio_titles: HashMap<String, String>,
    internal_tx: mpsc::Sender<Internal>,
    internal_rx: mpsc::Receiver<Internal>,
    setup: Option<setup::Handle>,
    /// What the module knows of each device's firmware.
    firmware: HashMap<Uuid, firmware::Known>,
    /// HomeSM's firmware check that runs.
    checking: Option<updates::Checking>,
    /// The firmware updates HomeSM started, by HomeSM op.
    installs: HashMap<String, updates::Install>,
    /// Firmware operations that ended, handled after the event that ended them.
    firmware_due: Vec<(Uuid, updates::Wait, Value)>,
    /// Devices whose report changed outside their own record, reported after the event.
    rereport: HashSet<Uuid>,
    /// A reconnect conversation waiting for its device.
    comeback: Option<Comeback>,
    /// The scheduled firmware updates changed: they are saved after the event.
    keep_due: bool,
    /// The updates scheduled before a restart were looked at.
    restored: bool,
    /// The networks HomeSM asked to stop, start or restart, one control per network.
    controls: Vec<control::Control>,
    /// Steps of those controls that ended, handled after the event that ended them.
    control_due: Vec<(String, control::Wait, Value)>,
    /// Why a start or restart HomeSM asked for left a network stopped: it is `failed` until
    /// it runs or HomeSM asks again.
    start_failed: HashMap<Uuid, String>,
    /// The networks whose map HomeSM asked for and is being read: one at a time each.
    maps: HashSet<Uuid>,
}

impl Module {
    fn new(data: PathBuf, notifier: Notifier) -> Result<Self> {
        let config = setup::load_config(&data)?;
        let (internal_tx, internal_rx) = mpsc::channel(16);
        Ok(Self {
            data,
            notifier,
            config,
            app: None,
            app_error: None,
            _follower: None,
            executor: None,
            memberships: None,
            updates: None,
            ota_versions: None,
            versions_asked: HashSet::new(),
            at: None,
            snapshot_due: None,
            networks: BTreeMap::new(),
            resources: HashMap::new(),
            endpoints: HashMap::new(),
            mapped: HashMap::new(),
            by_device: HashMap::new(),
            by_component: HashMap::new(),
            state: HashMap::new(),
            signal_at: HashMap::new(),
            held: HashMap::new(),
            pending: HashMap::new(),
            long: HashMap::new(),
            refreshed: HashMap::new(),
            windows: Vec::new(),
            removal_next: None,
            ready_waiters: Vec::new(),
            health: None,
            radio_titles: HashMap::new(),
            internal_tx,
            internal_rx,
            setup: None,
            firmware: HashMap::new(),
            checking: None,
            installs: HashMap::new(),
            firmware_due: Vec::new(),
            rereport: HashSet::new(),
            comeback: None,
            keep_due: false,
            restored: false,
            controls: Vec::new(),
            control_due: Vec::new(),
            start_failed: HashMap::new(),
            maps: HashSet::new(),
        })
    }

    async fn serve(mut self, mut requests: mpsc::Receiver<Request>, stop: oneshot::Receiver<()>) {
        self.start_app().await;
        crate::working_set::release_after_module_start();
        tokio::pin!(stop);
        loop {
            let window_due = self.windows.iter().filter_map(|w| w.until).min();
            let snapshot_due = self.snapshot_due;
            let control_due = self.controls.iter().filter_map(|c| c.settle_until).min();
            tokio::select! {
                _ = &mut stop => break,
                request = requests.recv() => match request {
                    Some(Request::Shutdown { reason }) => {
                        tracing::info!(?reason, "the core asked the module to shut down");
                        break;
                    }
                    Some(request) => self.request(request).await,
                    None => break,
                },
                Some(work) = self.internal_rx.recv() => self.internal(work).await,
                changed = updated(&mut self.updates) => {
                    if changed {
                        self.pull().await;
                    } else {
                        self.updates = None;
                    }
                }
                changed = updated(&mut self.memberships) => {
                    if changed {
                        self.follow_memberships().await;
                    } else {
                        self.memberships = None;
                    }
                }
                changed = updated(&mut self.ota_versions) => {
                    if changed {
                        self.versions_changed();
                    } else {
                        self.ota_versions = None;
                    }
                }
                _ = sleep_until(window_due) => self.windows_ended(),
                _ = sleep_until(control_due) => self.controls_overdue(),
                _ = sleep_until(snapshot_due) => {
                    self.snapshot_due = None;
                    self.snapshot().await;
                }
            }
            self.settle().await;
        }
        // The kit ends once the request channel is gone; the application then saves.
        drop(requests);
        if let Some(setup) = self.setup.take() {
            setup.abort();
        }
        self.stop_app().await;
    }

    /// What an event left to do: firmware operations and steps of a network's control that
    /// ended, then the devices whose report changed with them.
    async fn settle(&mut self) {
        while !self.firmware_due.is_empty() || !self.control_due.is_empty() {
            for (id, wait, record) in std::mem::take(&mut self.firmware_due) {
                self.firmware_ended(id, wait, &record).await;
            }
            for (op, wait, record) in std::mem::take(&mut self.control_due) {
                self.control_ended(&op, wait, &record).await;
            }
        }
        for id in std::mem::take(&mut self.rereport) {
            self.remap(id, false).await;
        }
        if self.keep_due {
            self.keep().await;
        }
    }

    // ------------------------------------------------------------------ application

    async fn start_app(&mut self) {
        self.notifier.health(Health::starting());
        let system = crate::serial_ports::System::here();
        self.radio_titles = self
            .config
            .networks
            .iter()
            .map(|n| {
                (
                    n.transport.clone(),
                    search::radio_title(&n.transport, &system),
                )
            })
            .collect();
        let source = setup::config_path(&self.data);
        // The application rewrites the settings file only when it saves or loads a stopped
        // network; the module writes it first so that both read the same, and again when its
        // update sources are not the module's (a data folder that moved, or settings written
        // before the firmware folder was one).
        let written = std::fs::read_to_string(&source)
            .ok()
            .and_then(|text| crate::configuration::parse(&text).ok());
        if written.is_none_or(|w| w.ota != self.config.ota) {
            match toml::to_string(&self.config) {
                Ok(text) => {
                    if let Err(error) = setup::write_config(&self.data, &text) {
                        self.app_error = Some(error);
                        self.report_health();
                        return;
                    }
                }
                Err(error) => {
                    self.app_error = Some(error.to_string());
                    self.report_health();
                    return;
                }
            }
        }
        let (mut controller, requests) =
            crate::configuration_apply::Controller::new(source.clone());
        // A stopped network stays in the settings and in memory: the module's networks are the
        // entries of its settings file.
        match App::start_keeping_networks(self.config.clone(), requests, source).await {
            Ok(app) => {
                // zeesm's configuration work runs beside the module's loop as in `zeesm serve`:
                // network management (start, creation, attach, restore, snapshots) and changes
                // of the networks' settings (`configuration.networks.set`), which apply to the
                // running application; this process has no API, so none needs a restart.
                let executor = app.clone();
                self.executor = Some(tokio::spawn(async move {
                    while let Some(work) = controller.next().await {
                        let current = match executor.configuration().await {
                            Ok(current) => current,
                            Err(_) => break,
                        };
                        if let Err(error) = configure(&controller, &executor, &current, work).await
                        {
                            tracing::warn!(error = %format!("{error:#}"), "configuration work failed")
                        }
                    }
                }));
                if let Err(error) = crate::configuration_apply::Controller::command(
                    &app,
                    crate::configuration_apply::Command::FinishRecovery,
                )
                .await
                {
                    tracing::warn!(error = %format!("{error:#}"), "the application's recovery did not finish");
                }
                self._follower = Some(app.follow());
                self.updates = Some(app.updates());
                self.memberships = Some(app.memberships());
                self.ota_versions = Some(app.ota_identities());
                self.app = Some(app);
                self.app_error = None;
                self.at = None;
                self.snapshot().await;
            }
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), "the Zigbee application did not start");
                self.app_error = Some(format!("{error:#}"));
                self.report_health();
            }
        }
    }

    async fn stop_app(&mut self) {
        self._follower = None;
        self.updates = None;
        self.memberships = None;
        self.ota_versions = None;
        if let Some(app) = self.app.take() {
            match tokio::time::timeout(crate::app::SHUTDOWN, app.shutdown()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(error = %format!("{error:#}"), "the Zigbee application stopped with warnings")
                }
                Err(_) => tracing::warn!("the Zigbee application did not stop in time"),
            }
        }
        if let Some(executor) = self.executor.take() {
            executor.abort();
            let _ = executor.await;
        }
    }

    /// The application changed its settings (a network's settings were set, a stopped
    /// network was saved to disk or loaded) and rewrote the settings file: the module follows,
    /// with its radios' titles.
    async fn follow_memberships(&mut self) {
        if let Some(app) = &self.app
            && let Ok(current) = app.configuration().await
        {
            self.config = current;
            let system = crate::serial_ports::System::here();
            for n in &self.config.networks {
                if !self.radio_titles.contains_key(&n.transport) {
                    let title = search::radio_title(&n.transport, &system);
                    self.radio_titles.insert(n.transport.clone(), title);
                }
            }
            self.report_health();
        }
    }

    async fn call(&self, action: Action) -> Result<Value, crate::model::ApiError> {
        match &self.app {
            Some(app) => app.call(PRINCIPAL, action).await,
            None => Err(crate::model::ApiError::unavailable()),
        }
    }

    async fn submit(
        &mut self,
        request: OperationRequest,
        pending: Pending,
    ) -> Result<Uuid, RpcError> {
        self.admit(request, pending).await.map_err(|e| match e {
            NotAdmitted::Refused(e) => refusal(&e),
            NotAdmitted::Module(e) => e,
        })
    }

    /// Submits an operation and follows it; zeesm's refusal comes back as zeesm gave it.
    async fn admit(
        &mut self,
        request: OperationRequest,
        pending: Pending,
    ) -> Result<Uuid, NotAdmitted> {
        if self.pending.len() >= MAX_PENDING {
            return Err(NotAdmitted::Module(RpcError::new(
                code::LIMIT,
                "the module follows 256 operations already",
            )));
        }
        let accepted = self
            .call(Action::Submit(request))
            .await
            .map_err(NotAdmitted::Refused)?;
        let id = accepted["operation_id"]
            .as_str()
            .and_then(|s| s.parse::<Uuid>().ok())
            .ok_or_else(|| {
                NotAdmitted::Module(RpcError::new(
                    code::INTERNAL,
                    "zeesm admitted the operation without an id",
                ))
            })?;
        // An identical retry returns an operation that may have ended already.
        if !["queued", "running"].contains(&accepted["status"].as_str().unwrap_or("queued"))
            && let Ok(record) = self
                .call(Action::Query {
                    collection: "operations".into(),
                    id: Some(id.to_string()),
                    limit: 1,
                    cursor: None,
                })
                .await
        {
            self.pending.insert(id, pending);
            self.operation_ended(id, &record);
            return Ok(id);
        }
        self.pending.insert(id, pending);
        Ok(id)
    }

    // ------------------------------------------------------------------ stream

    /// Reads the whole application state at one cursor and reports it.
    async fn snapshot(&mut self) {
        let Some(app) = self.app.clone() else {
            return;
        };
        let frozen = match app
            .freeze_stream_snapshot(PRINCIPAL, crate::stream_filter::Filter::default())
            .await
        {
            Ok(frozen) => frozen,
            Err(error) => {
                tracing::warn!(error = %error.message, "the application snapshot is not available yet");
                self.snapshot_due = Some(Instant::now() + Duration::from_millis(500));
                return;
            }
        };
        let mut networks = BTreeMap::new();
        let mut resources = HashMap::new();
        let mut state = HashMap::new();
        let mut seen = HashMap::new();
        for page in frozen.shared.pages.iter() {
            let Ok(page) = serde_json::from_slice::<Value>(&page.bytes) else {
                continue;
            };
            for n in page["networks"].as_array().into_iter().flatten() {
                if let Some(id) = n["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) {
                    networks.insert(id, n.clone());
                }
            }
            for r in page["resources"].as_array().into_iter().flatten() {
                if let Some(id) = r["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) {
                    resources.insert(id, Record::new(r));
                }
            }
            for (path, o) in page["state"].as_object().into_iter().flatten() {
                state.insert(path.clone(), o.clone());
            }
            for (id, s) in page["seen"].as_object().into_iter().flatten() {
                if let Ok(id) = id.parse::<Uuid>() {
                    seen.insert(id, s.clone());
                }
            }
        }
        let at = frozen.at.clone();
        drop(frozen);
        self.networks = networks;
        self.state = state;
        let gone: Vec<Uuid> = self
            .resources
            .keys()
            .filter(|id| !resources.contains_key(id))
            .copied()
            .collect();
        self.resources = resources;
        for id in gone {
            self.forget_resource(id);
        }
        let ids: Vec<Uuid> = self.resources.keys().copied().collect();
        for id in ids {
            self.remap(id, true).await;
        }
        self.versions_changed();
        for (id, s) in seen {
            self.signal(id, &s);
        }
        self.at = Some(at);
        // The first snapshot knows the devices whose scheduled updates are followed again.
        if !self.restored {
            self.restored = true;
            self.restore_installs().await;
        }
        self.wake_ready_waiters();
        self.report_health();
    }

    /// Reads the changes since the last cursor and applies them.
    async fn pull(&mut self) {
        for _ in 0..64 {
            let Some(after) = self.at.clone() else {
                self.snapshot().await;
                return;
            };
            let data = match self
                .call(Action::FilteredChanges {
                    after: Some(after),
                    filter: Default::default(),
                })
                .await
            {
                Ok(data) => data,
                Err(error) if error.code == "history_gap" => {
                    self.at = None;
                    self.snapshot().await;
                    return;
                }
                Err(error) => {
                    tracing::warn!(error = %error.message, "reading the application's changes failed");
                    return;
                }
            };
            for change in data["changes"].as_array().into_iter().flatten() {
                self.change(change).await;
            }
            if let Ok(at) = serde_json::from_value::<Cursor>(data["at"].clone()) {
                self.at = Some(at);
            }
            if data["more"] != true {
                return;
            }
        }
    }

    async fn change(&mut self, change: &Value) {
        let data = &change["data"];
        let target = change["target"]["id"]
            .as_str()
            .and_then(|s| s.parse::<Uuid>().ok());
        match change["kind"].as_str().unwrap_or_default() {
            "network" => {
                if let Some(id) = data["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) {
                    let was = self.running(id);
                    self.networks.insert(id, data.clone());
                    self.window_follows(id, data);
                    if was != self.running(id) {
                        self.network_availability(id);
                    }
                    // A network that runs again is no longer one whose start failed.
                    if self.running(id) {
                        self.start_failed.remove(&id);
                    }
                    self.wake_ready_waiters();
                    self.report_health();
                    self.control_check(id);
                }
            }
            "network.removed" => {
                if let Some(id) = target {
                    self.networks.remove(&id);
                    self.start_failed.remove(&id);
                    self.report_health();
                    self.control_check(id);
                }
            }
            "resource.upsert" => {
                if let Some(id) = data["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) {
                    let previous = self.resources.insert(id, Record::new(data));
                    self.remap(id, false).await;
                    // A network's device count changed.
                    if previous.is_none() {
                        self.report_health();
                    }
                }
            }
            "resource.rejoined" => {
                // The device a reconnect conversation waits for joined again.
                if let Some(id) = data["resource_id"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok())
                    && self.comeback.as_ref().is_some_and(|c| c.resource == id)
                {
                    self.came_back(Back::Same).await;
                }
                // A device that stayed on its network came back on the air, as after a power
                // cut: its values are read again, as HomeSM shows them.
                if data["left"] == false
                    && let Some(id) = data["resource_id"]
                        .as_str()
                        .and_then(|s| s.parse::<Uuid>().ok())
                        .filter(|id| self.resources.contains_key(id))
                {
                    self.refresh(id).await;
                }
            }
            "resource.removed" => {
                if let Some(id) = data["id"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .or(target)
                {
                    self.resources.remove(&id);
                    self.forget_resource(id);
                    self.report_health();
                }
            }
            "state" => {
                for c in data["changes"].as_array().into_iter().flatten() {
                    if let Some(path) = c["path"].as_str() {
                        self.observe(path, &c["observation"]).await;
                    }
                }
            }
            "event" => {
                if let Some(component) = target {
                    self.event(component, data);
                }
            }
            "operation" => {
                if let Some(id) = data["operation_id"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok())
                {
                    self.operation_changed(id, data).await;
                }
            }
            _ => {}
        }
    }

    /// Answers the set-up steps whose network now runs, or stopped with a blank radio.
    fn wake_ready_waiters(&mut self) {
        let waiters = std::mem::take(&mut self.ready_waiters);
        for (network, reply) in waiters {
            let record = self.networks.get(&network);
            if self.running(network) {
                let _ = reply.send(Ok(()));
            } else if record
                .is_some_and(|n| n["state"] == "stopped" && n["blank_radio"].is_object())
            {
                let _ = reply.send(Err(
                    "The radio holds no network. Restore the network from a backup or set up a new one.".into(),
                ));
            } else if !reply.is_closed() {
                self.ready_waiters.push((network, reply));
            }
        }
    }

    fn running(&self, network: Uuid) -> bool {
        self.networks
            .get(&network)
            .is_some_and(|n| matches!(n["state"].as_str(), Some("ready" | "degraded")))
    }

    /// How far a network is from reaching its devices, by its state as HomeSM is told it.
    fn reach(&self, network: Uuid) -> translate::Reach {
        match self.networks.get(&network).map(|n| network_state(n).0) {
            Some(NetworkState::Running) => translate::Reach::Running,
            Some(NetworkState::Starting) => translate::Reach::Starting,
            _ => translate::Reach::Down,
        }
    }

    /// Devices of a network that started or stopped are reachable, or not, again.
    fn network_availability(&mut self, network: Uuid) {
        let ids: Vec<Uuid> = self
            .resources
            .iter()
            .filter(|(_, r)| r.network == Some(network))
            .map(|(id, _)| *id)
            .collect();
        let reach = self.reach(network);
        for id in ids {
            let Some(r) = self.resources.get(&id) else {
                continue;
            };
            let availability = translate::availability(&r.value(), reach);
            if let Some(m) = self.mapped.get_mut(&id)
                && m.device.availability != availability
            {
                m.device.availability = availability;
                self.notifier.availability(&m.device.device, availability);
            }
        }
    }

    /// Translates a resource again and reports it when it changed.
    async fn remap(&mut self, id: Uuid, with_readings: bool) {
        let Some(resource) = self.resources.get(&id).map(Record::value) else {
            return;
        };
        // The interview's endpoints are read again only when the device's make-up changed.
        let fingerprint = format!(
            "{}|{}|{}",
            resource["manufacturer"],
            resource["model"],
            resource["components"]
                .as_array()
                .map(|c| c
                    .iter()
                    .map(|c| c["id"].as_str().unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join(","))
                .unwrap_or_default()
        );
        if self
            .endpoints
            .get(&id)
            .is_none_or(|i| i.fingerprint != fingerprint)
        {
            let interviewed = match self
                .call(Action::Query {
                    collection: "interviews".into(),
                    id: Some(id.to_string()),
                    limit: 1,
                    cursor: None,
                })
                .await
            {
                Ok(interview) => Interviewed {
                    fingerprint,
                    endpoints: interview["endpoints"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default(),
                    firmware: interview["descriptor"]["firmware"]
                        .as_str()
                        .map(str::to_owned),
                    logical_type: interview["descriptor"]["node"]["logical_type"]
                        .as_u64()
                        .and_then(|t| u8::try_from(t).ok()),
                },
                Err(_) => Interviewed {
                    fingerprint,
                    ..Interviewed::default()
                },
            };
            self.endpoints.insert(id, interviewed);
        }
        let reach = resource["network_id"]
            .as_str()
            .and_then(|n| n.parse::<Uuid>().ok())
            .map_or(translate::Reach::Down, |n| self.reach(n));
        let availability = translate::availability(&resource, reach);
        let Interviewed {
            endpoints,
            firmware,
            ..
        } = self.endpoints.get(&id).cloned().unwrap_or_default();
        let state = &self.state;
        let lookup = |path: &str| state.get(path);
        let Some(mut mapped) = translate::map(
            &resource,
            &endpoints,
            firmware.as_deref(),
            &lookup,
            availability,
        ) else {
            return;
        };
        // A device that shows an OTA client for the first time carries the version the client
        // runs, or zeesm reads it.
        if self.updatable(id) && self.versions_asked.insert(id) {
            self.first_version(id).await;
        }
        mapped.device.firmware = self.firmware_of(id).map(Box::new);
        let device_id = mapped.device.device.clone();
        // One IEEE address is one device: a record on another network replaces it.
        if let Some(old) = self.by_device.get(&device_id).copied()
            && old != id
        {
            self.mapped.remove(&old);
            self.by_component.retain(|_, r| *r != old);
        }
        let previous = self.mapped.get(&id).map(|m| m.device.clone());
        if previous
            .as_ref()
            .is_some_and(|p| p.availability != availability)
        {
            self.notifier.availability(&device_id, availability);
        }
        // Back after an outage: its values are read again, which it may not report by itself.
        let back = previous
            .as_ref()
            .is_some_and(|p| p.availability == Availability::Offline)
            && availability == Availability::Online;
        if previous.as_ref() != Some(&mapped.device) {
            self.notifier.device(mapped.device.clone());
        }
        self.by_component.retain(|_, r| *r != id);
        for c in resource["components"].as_array().into_iter().flatten() {
            if let Some(cid) = c["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) {
                self.by_component.insert(cid, id);
            }
        }
        self.by_device.insert(device_id.clone(), id);
        let new_device = previous.is_none();
        let network = mapped.network;
        self.mapped.insert(id, mapped);
        // A reconnect conversation waits for this device to answer again, or for a device new
        // to its network.
        if let Some(comeback) = &self.comeback {
            let joined = if comeback.resource == id && availability == Availability::Online {
                Some(Back::Same)
            } else if new_device && comeback.network == network && !comeback.known.contains(&id) {
                Some(Back::New(device_id))
            } else {
                None
            };
            if let Some(joined) = joined {
                self.came_back(joined).await;
            }
        }
        if with_readings || new_device {
            let paths: Vec<String> = self
                .mapped
                .get(&id)
                .map(|m| m.routes.keys().cloned().collect())
                .unwrap_or_default();
            for path in paths {
                if let Some(o) = self.state.get(&path).cloned() {
                    self.readings(&path, &o);
                }
            }
        }
        if back {
            self.refresh(id).await;
        }
    }

    /// HomeSM's `device.refresh`: a device that is awake is read again (its answers arrive as
    /// readings, as reports do); one that sleeps reports when it wakes (1002); nothing is read
    /// while its network does not run (1006). zeesm reads a device at most once every 10 s, so
    /// a read the module asked for just before counts.
    async fn refresh_request(&mut self, device: &str) -> Result<(), RpcError> {
        let resource =
            self.by_device.get(device).copied().ok_or_else(|| {
                RpcError::new(code::UNKNOWN_DEVICE, format!("no device {device}"))
            })?;
        let network = self.mapped.get(&resource).map(|m| m.network);
        if !network.is_some_and(|n| self.running(n)) {
            return Err(RpcError::new(
                code::NOT_READY,
                "the device's Zigbee network is not running",
            ));
        }
        if self.sleeps(resource) {
            return Err(RpcError::new(
                code::UNSUPPORTED_COMMAND,
                "the device sleeps and reports its values when it wakes up",
            ));
        }
        let request = operation_request(
            ("resource", resource.to_string()),
            "device.refresh",
            json!({}),
            30_000,
        );
        self.refreshed.insert(resource, Instant::now());
        // The answers arrive as reports; the operation's end says nothing more.
        match self.call(Action::Submit(request)).await {
            Ok(_) => Ok(()),
            Err(error) if error.code == "rate_limited" => Ok(()),
            Err(error) => Err(refusal(&error)),
        }
    }

    /// Whether a device sleeps: an end device on batteries ([`crate::device_signal::sleepy`]).
    fn sleeps(&self, resource: Uuid) -> bool {
        let logical_type = self.endpoints.get(&resource).and_then(|i| i.logical_type);
        crate::device_signal::sleepy(logical_type, self.on_battery(resource))
    }

    /// Whether a device runs on batteries, as zeesm counts it ([`crate::battery::powering`]).
    fn on_battery(&self, resource: Uuid) -> bool {
        self.resources.get(&resource).is_some_and(|r| r.battery)
    }

    /// The device a reconnect conversation brings back.
    fn reconnecting(&self, device: &str) -> Result<Reconnecting, RpcError> {
        let unknown = || RpcError::new(code::UNKNOWN_DEVICE, format!("no device {device}"));
        let resource = self.by_device.get(device).copied().ok_or_else(unknown)?;
        let mapped = self.mapped.get(&resource).ok_or_else(unknown)?;
        let network = mapped.network;
        let model = mapped
            .device
            .model
            .clone()
            .or_else(|| mapped.device.model_id.clone())
            .unwrap_or_else(|| "the device".to_owned());
        Ok(Reconnecting {
            resource,
            network,
            model,
            online: mapped.device.availability == Availability::Online,
            mains: !self.on_battery(resource),
            running: self.running(network),
            pairing: self.pairing_open(network),
        })
    }

    /// Whether the network is open for joining now: a window HomeSM opened, or one zeesm's
    /// record shows.
    fn pairing_open(&self, network: Uuid) -> bool {
        self.windows.iter().any(|w| w.network == network)
            || self
                .networks
                .get(&network)
                .and_then(|n| n["permit_join_until"].as_str())
                .and_then(homesm_base::time::parse_rfc3339)
                .is_some_and(|until| until > homesm_base::time::now_ms())
    }

    /// The reconnect conversation's device is back, or another one joined: the conversation
    /// hears it, and a device that is back has its values read again.
    async fn came_back(&mut self, joined: Back) {
        let Some(comeback) = self.comeback.take() else {
            return;
        };
        if matches!(joined, Back::Same) {
            self.refresh(comeback.resource).await;
        }
        let _ = comeback.reply.send(joined);
    }

    /// Reads a device's values again (zeesm's `device.refresh`), at most once a minute per
    /// device: after it came back on the air or online, when it may not report them itself.
    async fn refresh(&mut self, id: Uuid) {
        let now = Instant::now();
        self.refreshed
            .retain(|_, at| now.saturating_duration_since(*at) < REFRESH_EVERY);
        if self.refreshed.contains_key(&id) || self.refreshed.len() >= MAX_PENDING {
            return;
        }
        self.refreshed.insert(id, now);
        let request = operation_request(
            ("resource", id.to_string()),
            "device.refresh",
            json!({}),
            30_000,
        );
        if let Err(error) = self.submit(request, Pending::Refresh).await {
            tracing::debug!(resource = %id, error = %error.message, "the device's values were not read again");
        }
    }

    fn forget_resource(&mut self, id: Uuid) {
        self.installs_gone(id);
        self.versions_asked.remove(&id);
        self.endpoints.remove(&id);
        self.signal_at.remove(&id);
        // Its components' observations go with it.
        let components: HashSet<String> = self
            .by_component
            .iter()
            .filter(|(_, r)| **r == id)
            .map(|(c, _)| c.to_string())
            .collect();
        if !components.is_empty() {
            self.state.retain(|path, _| {
                path.split_once('/')
                    .is_none_or(|(c, _)| !components.contains(c))
            });
        }
        self.by_component.retain(|_, r| *r != id);
        if let Some(m) = self.mapped.remove(&id) {
            // A record of the same address elsewhere keeps the device.
            if self.by_device.get(&m.device.device) == Some(&id) {
                self.by_device.remove(&m.device.device);
                self.notifier.removed(&m.device.device);
            }
        }
    }

    async fn observe(&mut self, path: &str, observation: &Value) {
        self.state.insert(path.to_owned(), observation.clone());
        let Some(component) = path
            .split_once('/')
            .and_then(|(c, _)| c.parse::<Uuid>().ok())
        else {
            return;
        };
        let Some(resource) = self.by_component.get(&component).copied() else {
            return;
        };
        // An IAS zone's type decides what its alarm means: the device is translated again.
        if path.ends_with("/zone_type") {
            self.remap(resource, true).await;
            return;
        }
        self.readings(path, observation);
        let fresh = observation["quality"] == "known" && observation["stale"] == false;
        if fresh
            && self
                .signal_at
                .get(&resource)
                .is_none_or(|at| at.elapsed() >= SIGNAL_EVERY)
        {
            self.signal_at.insert(resource, Instant::now());
            if let Ok(signal) = self
                .call(Action::Query {
                    collection: "signal".into(),
                    id: Some(resource.to_string()),
                    limit: 1,
                    cursor: None,
                })
                .await
            {
                let seen = json!({"at": signal["last_heard_at"], "lqi": signal["lqi"], "rssi": signal["rssi"]});
                self.signal(resource, &seen);
            }
        }
    }

    /// The readings one observation feeds.
    fn readings(&self, path: &str, observation: &Value) {
        let Some((component, _)) = path.split_once('/') else {
            return;
        };
        let Some(resource) = component
            .parse::<Uuid>()
            .ok()
            .and_then(|c| self.by_component.get(&c))
        else {
            return;
        };
        let Some(mapped) = self.mapped.get(resource) else {
            return;
        };
        let Some(routes) = mapped.routes.get(path) else {
            return;
        };
        let offline = mapped.device.availability == Availability::Offline;
        let quality = match (
            observation["quality"].as_str(),
            observation["stale"].as_bool(),
        ) {
            _ if offline => Quality::Unavailable,
            (Some("known"), Some(false)) => Quality::Fresh,
            (Some("known"), _) => Quality::Stale,
            (Some("unavailable"), _) => Quality::Unavailable,
            _ => Quality::Unknown,
        };
        let at = observation["observed_at"]
            .as_str()
            .and_then(homesm_base::time::parse_rfc3339)
            .unwrap_or_else(homesm_base::time::now_ms);
        let sibling = |property: &str| {
            self.state
                .get(&format!("{component}/{property}"))
                .filter(|o| o["quality"] == "known")
                .and_then(|o| {
                    o["value"]
                        .as_f64()
                        .or_else(|| o["value"].as_bool().map(f64::from))
                })
        };
        for route in routes {
            let data = if quality == Quality::Fresh || quality == Quality::Stale {
                translate::convert(route.conv, &observation["value"], &sibling)
            } else {
                Data::Null
            };
            // A value that is known but cannot be converted is not a reading.
            if data.is_null() && matches!(quality, Quality::Fresh | Quality::Stale) {
                continue;
            }
            self.notifier.reading(
                Reading::new(
                    mapped.device.device.clone(),
                    route.part.clone(),
                    route.capability,
                    route.value,
                    data,
                )
                .at(at)
                .quality(quality),
            );
        }
    }

    /// Signal readings from what zeesm knows of the last frame heard from a device.
    fn signal(&self, resource: Uuid, seen: &Value) {
        let Some(mapped) = self.mapped.get(&resource) else {
            return;
        };
        let at = seen["at"]
            .as_str()
            .and_then(homesm_base::time::parse_rfc3339)
            .unwrap_or_else(homesm_base::time::now_ms);
        let quality = if mapped.device.availability == Availability::Offline {
            Quality::Unavailable
        } else {
            Quality::Fresh
        };
        let send = |value: &str, data: Option<f64>| {
            if let Some(n) = data.filter(|n| n.is_finite()) {
                self.notifier.reading(
                    Reading::new(
                        mapped.device.device.clone(),
                        mapped.main.clone(),
                        "signal",
                        value,
                        Data::Number(n),
                    )
                    .at(at)
                    .quality(quality),
                );
            }
        };
        send(
            "strength",
            seen["rssi"]
                .as_f64()
                .filter(|r| (-150.0..=20.0).contains(r)),
        );
        send(
            "quality",
            seen["lqi"]
                .as_f64()
                .map(|l| (l / 255.0 * 100.0).round().clamp(0.0, 100.0)),
        );
    }

    /// A zeesm button action as a HomeSM button event.
    fn event(&mut self, component: Uuid, data: &Value) {
        if data["capability"] != "zeesm.button" || data["event"] != "action" {
            return;
        }
        let Some(action) = data["parameters"]["action"].as_str() else {
            return;
        };
        let Some(resource) = self.by_component.get(&component).copied() else {
            return;
        };
        let Some(mapped) = self.mapped.get(&resource) else {
            return;
        };
        let Some((part, press)) = mapped
            .buttons
            .get(&component)
            .and_then(|b| b.actions.get(action))
            .cloned()
        else {
            return;
        };
        let device = mapped.device.device.clone();
        let (part, event, count) = match press {
            Press::Pressed => (part, "pressed", None),
            Press::Multi(n) => (part, "multi_pressed", Some(n)),
            Press::Long => {
                self.held.insert(component, part.clone());
                (part, "long_pressed", None)
            }
            Press::Released => (part, "released", None),
            Press::Stop => (
                self.held.remove(&component).unwrap_or(part),
                "released",
                None,
            ),
        };
        let data =
            count.map(|n| BTreeMap::from([("count".to_owned(), Data::Number(f64::from(n)))]));
        self.notifier.event(&device, &part, "button", event, data);
    }

    // ------------------------------------------------------------------ operations

    async fn operation_changed(&mut self, id: Uuid, record: &Value) {
        if !self.pending.contains_key(&id) {
            // An update zeesm started from a schedule HomeSM made.
            self.adopt(id, record).await;
            if !self.pending.contains_key(&id) {
                return;
            }
        }
        let status = record["status"].as_str().unwrap_or_default();
        if matches!(status, "queued" | "running") {
            // Long operations report their progress.
            match self.pending.get(&id) {
                Some(Pending::Interview { op }) => {
                    let mut update = Operation::new(op, OpState::Running);
                    if let Some(p) = progress(record) {
                        update = update.progress(p);
                    }
                    self.notifier.operation(update);
                }
                Some(Pending::Firmware(updates::Wait::Update { op })) => {
                    let op = op.clone();
                    self.install_progress(&op, record);
                }
                _ => {}
            }
            return;
        }
        self.operation_ended(id, record);
        // A removal forgets the device once its leave request ended.
        if let Some(resource) = self.removal_next.take() {
            self.forget(resource).await;
        }
    }

    fn operation_ended(&mut self, id: Uuid, record: &Value) {
        let Some(pending) = self.pending.remove(&id) else {
            return;
        };
        match pending {
            Pending::Command {
                op,
                wants,
                stateful,
                device,
            } => {
                tracing::debug!(%op, record = %record, "a command ended");
                if let Some(mut outcome) = commands::outcome(&op, record, &wants, stateful) {
                    if outcome.state == OpState::Failed && !self.by_device.contains_key(&device) {
                        outcome = outcome.error("The device is no longer on the network.");
                    }
                    self.notifier.operation(outcome);
                }
            }
            Pending::Interview { op } => {
                self.long.remove(&op);
                let state = record["status"].as_str().unwrap_or_default();
                self.notifier.operation(match state {
                    "succeeded" => Operation::new(&op, OpState::Done).progress(100.0).evidence(
                        "The device answered the interview; its description was read again.",
                    ),
                    "cancelled" => Operation::new(&op, OpState::Cancelled),
                    _ => Operation::new(&op, OpState::Failed)
                        .error(error_text(record, "The interview did not finish.")),
                });
            }
            Pending::Diagnostics { op } => {
                self.long.remove(&op);
                let ok = record["status"] == "succeeded";
                self.notifier.operation(if ok {
                    Operation::new(&op, OpState::Done)
                        .progress(100.0)
                        .evidence(diagnostics_summary(&record["result"]))
                } else {
                    Operation::new(&op, OpState::Failed)
                        .error(error_text(record, "The diagnostics did not finish."))
                });
            }
            Pending::Pairing { op } => {
                if record["status"] == "succeeded" {
                    self.window_opened(&op, record);
                } else if let Some(index) = self.windows.iter().position(|w| w.op == op) {
                    self.windows.remove(index);
                    self.long.remove(&op);
                    self.notifier
                        .operation(Operation::new(&op, OpState::Failed).error(error_text(
                            record,
                            "The coordinator did not open the network for pairing.",
                        )));
                }
            }
            Pending::PairingClosed { op } => {
                self.notifier
                    .operation(Operation::new(&op, OpState::Cancelled).evidence(
                        if record["status"] == "succeeded" {
                            "The pairing window was closed.".to_owned()
                        } else {
                            format!(
                                "The pairing window ends at its time: {}",
                                error_text(record, "zeesm did not close it")
                            )
                        },
                    ));
            }
            Pending::Leave { resource } => {
                self.removal_next = Some(resource);
            }
            Pending::Refresh => {
                if record["status"] != "succeeded" {
                    tracing::debug!(error = %error_text(record, "unknown"), "a device's values were not read again");
                }
            }
            Pending::Forget => {
                if record["status"] != "succeeded" {
                    tracing::warn!(error = %error_text(record, "unknown"), "a removed device could not be forgotten");
                }
            }
            Pending::Wait(reply) => {
                let _ = reply.send(record.clone());
            }
            Pending::Firmware(wait) => self.firmware_due.push((id, wait, record.clone())),
            Pending::Control { op, wait } => self.control_due.push((op, wait, record.clone())),
        }
    }

    async fn forget(&mut self, resource: Uuid) {
        if !self.resources.contains_key(&resource) {
            return;
        }
        let request = self.managed(
            ("resource", resource),
            "device.forget",
            json!({"detach": true}),
            30_000,
        );
        if let Err(error) = self.submit(request, Pending::Forget).await {
            tracing::warn!(error = %error.message, "a removed device could not be forgotten");
        }
    }

    /// The networks people see, in the order of the settings: those set up, with their
    /// titles, radios and devices.
    fn listed(&self) -> Vec<Listed> {
        let networks: Vec<(&crate::config::NetworkConfig, &Value)> = self
            .config
            .networks
            .iter()
            .filter_map(|c| {
                let record = self.networks.get(&c.id)?;
                set_up(c, record).then_some((c, record))
            })
            .collect();
        let radios: Vec<String> = networks
            .iter()
            .map(|(c, _)| match self.radio_titles.get(&c.transport) {
                Some(title) => title.clone(),
                None => search::radio_title(&c.transport, &crate::serial_ports::System::here()),
            })
            .collect();
        let titles = titles(&radios);
        networks
            .into_iter()
            .zip(radios)
            .zip(titles)
            .map(|(((c, record), radio), title)| Listed {
                id: c.id,
                title,
                radio,
                transport: c.transport.clone(),
                record: record.clone(),
                devices: self.mapped.values().filter(|m| m.network == c.id).count(),
            })
            .collect()
    }

    /// The network a request names, by its id in `health`; without one, the only network.
    fn network_for(&self, named: Option<&str>, field: &str) -> Result<Listed, RpcError> {
        let mut listed = self.listed();
        match named {
            Some(id) => listed
                .into_iter()
                .find(|n| n.id.to_string() == id)
                .ok_or_else(|| {
                    RpcError::new(
                        code::INVALID_ARGUMENTS,
                        format!("{field} names no Zigbee network of this module: {id}"),
                    )
                }),
            None if listed.len() == 1 => Ok(listed.remove(0)),
            None if listed.is_empty() => Err(RpcError::new(
                code::NOT_READY,
                "no Zigbee network is set up yet",
            )),
            None => Err(RpcError::new(
                code::INVALID_ARGUMENTS,
                format!(
                    "this module has {} Zigbee networks: {field} names the one",
                    listed.len()
                ),
            )),
        }
    }

    /// The network's title, as `health` names it.
    fn title_of(&self, network: Uuid) -> String {
        self.listed()
            .into_iter()
            .find(|n| n.id == network)
            .map_or_else(|| NETWORK_TITLE.to_owned(), |n| n.title)
    }

    async fn window_open(
        &mut self,
        op: &str,
        network: Uuid,
        seconds: u32,
        install_code: Option<Value>,
    ) -> Result<(), RpcError> {
        if !self.running(network) {
            return Err(RpcError::new(
                code::NOT_READY,
                format!("the {} is not running", self.title_of(network)),
            ));
        }
        let mut arguments = json!({"seconds": seconds});
        if let Some(code) = install_code {
            arguments["install_code"] = code;
        }
        let request = self.managed(
            ("network", network),
            "network.permit_join",
            arguments,
            20_000,
        );
        self.submit(request, Pending::Pairing { op: op.to_owned() })
            .await?;
        Ok(())
    }

    /// zeesm opened a window: HomeSM learns until when, from zeesm's record of it.
    fn window_opened(&mut self, op: &str, record: &Value) {
        let Some(until) = record["result"]["permit_join_until"]
            .as_str()
            .and_then(homesm_base::time::parse_rfc3339)
        else {
            return;
        };
        let Some(window) = self.windows.iter_mut().find(|w| w.op == op) else {
            return;
        };
        window.until = Some(instant_at(until));
        let (network, seconds) = (window.network, window.seconds);
        let title = self.title_of(network);
        self.notifier
            .operation(
                Operation::new(op, OpState::Running)
                    .progress(0.0)
                    .evidence(format!(
                        "The {title} is open for pairing for {seconds} s, until {} UTC.",
                        clock_utc(until)
                    )),
            );
    }

    /// A network's record changed: a window open on it ends early when zeesm's closed (another
    /// client closed it, or the network stopped), and follows a window someone else opened anew.
    fn window_follows(&mut self, network: Uuid, record: &Value) {
        let Some(index) = self
            .windows
            .iter()
            .position(|w| w.network == network && w.until.is_some())
        else {
            return;
        };
        match record["permit_join_until"]
            .as_str()
            .and_then(homesm_base::time::parse_rfc3339)
        {
            Some(until) => self.windows[index].until = Some(instant_at(until)),
            None => {
                let window = self.windows.remove(index);
                self.long.remove(&window.op);
                self.notifier.operation(if self.running(network) {
                    Operation::new(&window.op, OpState::Cancelled)
                        .evidence("The pairing window was closed.")
                } else {
                    Operation::new(&window.op, OpState::Failed)
                        .error("The network stopped; the pairing window closed early.")
                });
            }
        }
    }

    /// The windows whose time is up end, with the devices that joined while they were open.
    fn windows_ended(&mut self) {
        let now = Instant::now();
        let (ended, open): (Vec<Window>, Vec<Window>) = std::mem::take(&mut self.windows)
            .into_iter()
            .partition(|w| w.until.is_some_and(|until| until <= now));
        self.windows = open;
        for window in ended {
            let joined = self
                .resources
                .iter()
                .filter(|(id, r)| !window.known.contains(id) && r.network == Some(window.network))
                .count();
            self.long.remove(&window.op);
            let title = self.title_of(window.network);
            self.notifier.operation(
                Operation::new(&window.op, OpState::Done)
                    .progress(100.0)
                    .evidence(format!(
                        "The {title} was open for pairing for {} s; {joined} new device(s) joined.",
                        window.seconds
                    )),
            );
        }
    }

    async fn window_close(&mut self, op: &str) -> Result<(), RpcError> {
        let Some(index) = self.windows.iter().position(|w| w.op == op) else {
            return Err(RpcError::new(
                code::INVALID_PARAMS,
                format!("no operation {op} is running"),
            ));
        };
        let window = self.windows.remove(index);
        self.long.remove(op);
        let request = self.managed(
            ("network", window.network),
            "network.permit_join",
            json!({"seconds": 0}),
            20_000,
        );
        if let Err(error) = self
            .submit(request, Pending::PairingClosed { op: op.to_owned() })
            .await
        {
            self.notifier
                .operation(Operation::new(op, OpState::Cancelled).evidence(format!(
                    "The pairing window ends at its time: {}",
                    error.message
                )));
        }
        Ok(())
    }

    // ------------------------------------------------------------------ requests

    async fn request(&mut self, request: Request) {
        match request {
            Request::Command { params, reply } => {
                let result = self.command(params).await;
                let _ = reply.send(result);
            }
            Request::OperationStart { params, reply } => {
                let result = self.operation_start(params).await;
                let _ = reply.send(result);
            }
            Request::OperationCancel { op, reply } => {
                let result = if self.windows.iter().any(|w| w.op == op) {
                    self.window_close(&op).await
                } else if self.is_install(&op) {
                    self.install_cancel(&op).await
                } else if self.is_control(&op) {
                    Err(RpcError::new(
                        code::BUSY,
                        "a network's stop, start or restart goes on until it ends",
                    ))
                } else if let Some(id) = self.long.get(&op).copied() {
                    self.cancel(id).await
                } else {
                    Err(RpcError::new(
                        code::INVALID_PARAMS,
                        format!("no operation {op} is running"),
                    ))
                };
                let _ = reply.send(result);
            }
            Request::SetupStart { params, reply } => {
                // A working conversation nobody asked about for two minutes was given up and
                // ends; one the core still follows says which it is.
                if let Some(open) = self
                    .setup
                    .as_ref()
                    .filter(|s| !s.finished() && !s.waiting() && !s.abandoned())
                {
                    let _ = reply.send(Err(RpcError::new(
                        code::BUSY,
                        format!(
                            "the set-up conversation \"{}\" is still working: wait for it, or answer it \"Stop\"",
                            open.title()
                        ),
                    )));
                    return;
                }
                // A conversation for one network acts on that network, which must be one of
                // those `health` lists.
                let network = match params.network_id() {
                    None => None,
                    Some(named) => match self
                        .listed()
                        .into_iter()
                        .find(|n| n.id.to_string() == named)
                    {
                        Some(n) => Some(n.id),
                        None => {
                            let _ = reply.send(Err(RpcError::new(
                                code::INVALID_PARAMS,
                                format!("network names no Zigbee network of this module: {named}"),
                            )));
                            return;
                        }
                    },
                };
                // A conversation left waiting for an answer (its dialog was closed) ends.
                if let Some(open) = self.setup.take() {
                    open.abort();
                }
                let context = setup::Context {
                    data: self.data.clone(),
                    notifier: self.notifier.clone(),
                    module: self.internal_tx.clone(),
                };
                let device = params.device_id().map(str::to_owned);
                if let Ok(handle) = setup::start(&params.flow, context, network, device, reply) {
                    self.setup = Some(handle);
                }
            }
            Request::SetupStep { params, reply } => match &self.setup {
                Some(handle) if handle.flow_id() == params.flow_id && !handle.finished() => {
                    handle.step(params.input, reply).await;
                }
                _ => {
                    let _ = reply.send(Err(RpcError::new(
                        code::INVALID_PARAMS,
                        "no set-up conversation with this id is open",
                    )));
                }
            },
            Request::RefreshDevice { device, reply } => {
                let result = self.refresh_request(&device).await;
                let _ = reply.send(result);
            }
            Request::FirmwareCheck { params, reply } => {
                let result = self.firmware_check(params).await;
                let _ = reply.send(result);
            }
            Request::RemoveDevice { device, reply } => {
                let result = self.remove(&device).await;
                let _ = reply.send(result);
            }
            Request::Backup { folder, reply } => {
                // zeesm's live copy: a fresh coordinator checkpoint of every running network,
                // then the data folder, with the module's settings.
                let app = self.app.clone();
                let (data, zeesm) = (self.data.clone(), self.config.data_dir.clone());
                tokio::spawn(async move {
                    let result =
                        backup::write(app.as_ref(), PRINCIPAL, &data, &folder, &zeesm).await;
                    let _ = reply.send(result);
                });
            }
            Request::Shutdown { .. } => {}
            other => other.refuse(),
        }
    }

    async fn command(&mut self, params: homesm_protocol::CommandParams) -> Result<(), RpcError> {
        let resource = self.by_device.get(&params.device).copied().ok_or_else(|| {
            RpcError::new(code::UNKNOWN_DEVICE, format!("no device {}", params.device))
        })?;
        let mapped = self.mapped.get(&resource).ok_or_else(|| {
            RpcError::new(code::UNKNOWN_DEVICE, format!("no device {}", params.device))
        })?;
        let plan = commands::plan(
            mapped,
            &params.part,
            &params.capability,
            &params.command,
            &params.args,
        )?;
        if !self.running(mapped.network) {
            return Err(RpcError::new(
                code::NOT_READY,
                "the Zigbee network is not running",
            ));
        }
        let device = mapped.device.device.clone();
        let request = OperationRequest {
            request_id: request_id(&params.op),
            admit_before: admit_before(params.deadline_ms),
            target: Target {
                kind: plan.target.0.into(),
                id: plan.target.1.clone(),
            },
            action: plan.action.clone(),
            arguments: plan.arguments.clone(),
            // zeesm sends a device command within at most two minutes.
            timeout_ms: params.deadline_ms.clamp(100, 120_000),
            expected_revision: None,
            // A command that changes a state the device reports is confirmed by its report:
            // zeesm keeps the operation open until it comes or the plan's time is up.
            confirm_within_ms: plan.stateful.then_some(if plan.wait_ms == 0 {
                REPORT_WAIT_MS
            } else {
                plan.wait_ms
            }),
        };
        self.submit(
            request,
            Pending::Command {
                op: params.op.clone(),
                wants: plan.wants,
                stateful: plan.stateful,
                device,
            },
        )
        .await
        .map(|_| ())
    }

    async fn operation_start(
        &mut self,
        params: homesm_protocol::OperationStartParams,
    ) -> Result<(), RpcError> {
        if self.long.contains_key(&params.op)
            || self.windows.iter().any(|w| w.op == params.op)
            || self.is_install(&params.op)
            || self.is_control(&params.op)
        {
            return Err(RpcError::new(
                code::INVALID_PARAMS,
                format!("operation {} is running already", params.op),
            ));
        }
        match params.kind {
            OperationKind::PairingWindow => {
                // zeesm opens a window for as long as Zigbee allows at most; HomeSM's longer
                // windows are refused rather than opened again.
                let seconds = params.duration_s.unwrap_or(PAIRING_DEFAULT_S);
                if seconds == 0 || u64::from(seconds) > crate::model::MAX_PAIRING_SECONDS {
                    return Err(RpcError::new(
                        code::INVALID_PARAMS,
                        format!(
                            "a Zigbee pairing window lasts 1 to {} s: duration_s is {seconds}",
                            crate::model::MAX_PAIRING_SECONDS
                        ),
                    )
                    .with_data(
                        json!({"argument": "duration_s", "max": crate::model::MAX_PAIRING_SECONDS}),
                    ));
                }
                // `options.network` names the network; a module with one pairs on it.
                let listed = self.network_for(params.network_id(), "options.network")?;
                let network = listed.id;
                let options = params.options.unwrap_or_default();
                let install_code = match options.get("install_code") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(code)) => {
                        let mut v = json!({"code": code});
                        if let Some(ieee) = options.get("ieee").and_then(Value::as_str) {
                            v["ieee"] = json!(ieee);
                        }
                        Some(v)
                    }
                    Some(_) => {
                        return Err(RpcError::new(
                            code::INVALID_ARGUMENTS,
                            "install_code must be a string",
                        ));
                    }
                };
                if let Some(index) = self.windows.iter().position(|w| w.network == network) {
                    // A new window on the network replaces the one open on it now.
                    let previous = self.windows.remove(index);
                    self.long.remove(&previous.op);
                    self.notifier.operation(
                        Operation::new(&previous.op, OpState::Cancelled)
                            .evidence("A new pairing window replaced this one."),
                    );
                }
                self.window_open(&params.op, network, seconds, install_code)
                    .await?;
                self.windows.push(Window {
                    op: params.op.clone(),
                    network,
                    seconds,
                    until: None,
                    known: self.resources.keys().copied().collect(),
                });
                Ok(())
            }
            OperationKind::Interview => {
                let device = params.device.ok_or_else(|| {
                    RpcError::new(code::INVALID_PARAMS, "an interview names a device")
                })?;
                let resource = self.by_device.get(&device).copied().ok_or_else(|| {
                    RpcError::new(code::UNKNOWN_DEVICE, format!("no device {device}"))
                })?;
                let request = self.managed(
                    ("resource", resource),
                    "device.interview",
                    json!({"keep": true}),
                    120_000,
                );
                let id = self
                    .submit(
                        request,
                        Pending::Interview {
                            op: params.op.clone(),
                        },
                    )
                    .await?;
                self.long.insert(params.op.clone(), id);
                self.notifier
                    .operation(Operation::new(&params.op, OpState::Running).progress(0.0));
                Ok(())
            }
            OperationKind::Diagnostics => {
                // The device's network, or the one `options.network` names.
                let network = match &params.device {
                    Some(device) => self
                        .by_device
                        .get(device)
                        .and_then(|r| self.mapped.get(r))
                        .map(|m| m.network)
                        .ok_or_else(|| {
                            RpcError::new(code::UNKNOWN_DEVICE, format!("no device {device}"))
                        })?,
                    None => self.network_for(params.network_id(), "options.network")?.id,
                };
                let request =
                    self.managed(("network", network), "diagnostics.scan", json!({}), 60_000);
                let id = self
                    .submit(
                        request,
                        Pending::Diagnostics {
                            op: params.op.clone(),
                        },
                    )
                    .await?;
                self.long.insert(params.op.clone(), id);
                self.notifier
                    .operation(Operation::new(&params.op, OpState::Running).progress(0.0));
                Ok(())
            }
            OperationKind::FirmwareUpdate => self.install(params).await,
            OperationKind::NetworkStop => self.control_start(params, control::Ask::Stop).await,
            OperationKind::NetworkStart => self.control_start(params, control::Ask::Start).await,
            OperationKind::NetworkRestart => {
                self.control_start(params, control::Ask::Restart).await
            }
            OperationKind::NetworkMap => self.map_start(params),
            _ => Err(RpcError::new(
                code::UNSUPPORTED_COMMAND,
                "this module does not offer this kind of operation",
            )),
        }
    }

    async fn cancel(&mut self, operation: Uuid) -> Result<(), RpcError> {
        let request = crate::model::CancellationRequest {
            request_id: Uuid::new_v4(),
            admit_before: admit_before(10_000),
        };
        self.call(Action::Cancel { operation, request })
            .await
            .map(|_| ())
            .map_err(|e| refusal(&e))
    }

    async fn remove(&mut self, device: &str) -> Result<(), RpcError> {
        let resource =
            self.by_device.get(device).copied().ok_or_else(|| {
                RpcError::new(code::UNKNOWN_DEVICE, format!("no device {device}"))
            })?;
        let network = self.mapped.get(&resource).map(|m| m.network);
        if network.is_some_and(|n| self.running(n)) {
            // Ask the device to leave; it is forgotten when the request ends, answered or not.
            let request = self.managed(
                ("resource", resource),
                "device.leave",
                json!({"rejoin": false}),
                10_000,
            );
            if self
                .submit(request, Pending::Leave { resource })
                .await
                .is_ok()
            {
                return Ok(());
            }
        }
        let request = self.managed(
            ("resource", resource),
            "device.forget",
            json!({"detach": true}),
            30_000,
        );
        self.submit(request, Pending::Forget).await.map(|_| ())
    }

    // ------------------------------------------------------------------ set-up work

    async fn internal(&mut self, work: Internal) {
        match work {
            Internal::Configuration { reply } => {
                let result = self
                    .call(Action::Query {
                        collection: "configuration".into(),
                        id: None,
                        limit: 1,
                        cursor: None,
                    })
                    .await
                    .map_err(|e| e.message);
                let _ = reply.send(result);
            }
            Internal::Reload { reply } => {
                self.follow_memberships().await;
                let _ = reply.send(());
            }
            Internal::Run {
                request,
                started,
                reply,
            } => {
                let (tx, rx) = oneshot::channel();
                match self.admit(*request, Pending::Wait(tx)).await {
                    Ok(id) => {
                        if let Some(started) = started {
                            let _ = started.send(id);
                        }
                        tokio::spawn(async move {
                            let result = rx
                                .await
                                .map_err(|_| setup::Refusal::from("the operation was dropped"));
                            let _ = reply.send(result);
                        });
                    }
                    // A refusal, a revision that changed since the conversation read it
                    // included, reaches the conversation as zeesm gave it, with its code.
                    Err(NotAdmitted::Refused(e)) => {
                        tracing::warn!(code = %e.code, error = %e.message, "a set-up operation was refused");
                        let _ = reply.send(Err(setup::Refusal::refused(&e.code, &e.message)));
                    }
                    Err(NotAdmitted::Module(e)) => {
                        tracing::warn!(code = e.code, error = %e.message, "a set-up operation was not submitted");
                        let _ = reply.send(Err(setup::Refusal::from(e.message)));
                    }
                }
            }
            Internal::Query {
                collection,
                id,
                reply,
            } => {
                let result = self
                    .call(Action::Query {
                        collection: collection.into(),
                        id: Some(id),
                        limit: 1,
                        cursor: None,
                    })
                    .await
                    .map_err(|e| {
                        tracing::warn!(collection, code = %e.code, error = %e.message, "a set-up read failed");
                        setup::Refusal::refused(&e.code, &e.message)
                    });
                let _ = reply.send(result);
            }
            Internal::List {
                collection,
                id,
                reply,
            } => {
                let _ = reply.send(self.list(collection, id).await);
            }
            Internal::MapDone { network } => {
                self.maps.remove(&network);
            }
            Internal::Known { reply } => {
                let _ = reply.send(self.known());
            }
            Internal::Networks { reply } => {
                let _ = reply.send(self.listed());
            }
            Internal::Discover { target, reply } => {
                let result = self
                    .call(Action::Discover(target))
                    .await
                    .map(|found| found["items"].as_array().cloned().unwrap_or_default())
                    .map_err(|e| e.message);
                let _ = reply.send(result);
            }
            Internal::Cancel { operation, reply } => {
                let _ = reply.send(self.cancel(operation).await.map_err(|e| e.message));
            }
            Internal::Config { reply } => {
                let _ = reply.send(Box::new(self.config.clone()));
            }
            Internal::App { reply } => {
                let _ = reply.send(self.app.clone());
            }
            Internal::WaitReady { network, reply } => {
                self.ready_waiters.retain(|(_, r)| !r.is_closed());
                if self.ready_waiters.len() >= 4 {
                    let _ = reply.send(Err("too many set-up steps wait for the network".into()));
                } else {
                    self.ready_waiters.push((network, reply));
                    self.wake_ready_waiters();
                }
            }
            Internal::Reconnecting { device, reply } => {
                let _ = reply.send(self.reconnecting(&device));
            }
            Internal::Comeback {
                resource,
                network,
                reply,
            } => {
                self.comeback = Some(Comeback {
                    resource,
                    network,
                    known: self.resources.keys().copied().collect(),
                    reply,
                });
                // It may have answered since the conversation looked.
                if self
                    .mapped
                    .get(&resource)
                    .is_some_and(|m| m.device.availability == Availability::Online)
                {
                    self.came_back(Back::Same).await;
                }
            }
            Internal::SetupEnded => {
                if self.setup.as_ref().is_some_and(|s| s.finished()) {
                    self.setup = None;
                }
                // A reconnect conversation that ended waits no more.
                if self.comeback.as_ref().is_some_and(|c| c.reply.is_closed()) {
                    self.comeback = None;
                }
            }
        }
    }

    /// Every item of a collection, page by page, at most [`manage::MAX_LIST`].
    async fn list(&self, collection: &str, id: Option<String>) -> Result<Vec<Value>, String> {
        let mut items = Vec::new();
        let mut cursor = None;
        loop {
            let page = self
                .call(Action::Query {
                    collection: collection.into(),
                    id: id.clone(),
                    limit: 250,
                    cursor: cursor.take(),
                })
                .await
                .map_err(|e| e.message)?;
            items.extend(page["items"].as_array().into_iter().flatten().cloned());
            match page["next_cursor"].as_str() {
                Some(next) if items.len() < manage::MAX_LIST => cursor = Some(next.to_owned()),
                _ => break,
            }
        }
        items.truncate(manage::MAX_LIST);
        Ok(items)
    }

    /// The devices of the network as the conversations show them: the identifiers people see
    /// (maker, model, the end of the IEEE address), each endpoint's clusters, and the light
    /// values a scene stores now.
    fn known(&self) -> Vec<manage::Known> {
        let mut known: Vec<manage::Known> = self
            .mapped
            .values()
            .filter_map(|m| {
                let resource = self.resources.get(&m.resource)?.value();
                let interviewed = self
                    .endpoints
                    .get(&m.resource)
                    .map(|i| i.endpoints.as_slice())
                    .unwrap_or_default();
                Some(manage::Known::of(m, &resource, interviewed))
            })
            .collect();
        known.sort_by(|a, b| a.label.cmp(&b.label).then(a.device.cmp(&b.device)));
        known
    }

    // ------------------------------------------------------------------ health

    fn report_health(&mut self) {
        let health = self.compute_health();
        if self.health.as_ref() != Some(&health) {
            self.health = Some(health.clone());
            self.notifier.health(health);
        }
    }

    fn compute_health(&self) -> Health {
        if let Some(error) = &self.app_error {
            return Health::new(HealthState::Failing).detail(clip(format!(
                "The Zigbee application did not start: {error}"
            )));
        }
        let listed = self.listed();
        if listed.is_empty() {
            // Until the application has said what its networks are, they are starting; a
            // radio the set-up only tried is no network yet.
            return if self.at.is_none() && !self.config.networks.is_empty() {
                Health::starting()
            } else {
                Health::new(HealthState::Degraded).detail(
                    "No Zigbee radio is set up yet: start the set-up \"Set up the Zigbee network\".",
                )
            };
        }
        let several = listed.len() > 1;
        let networks: Vec<NetworkHealth> = listed.iter().map(|n| self.network_report(n)).collect();
        // A network stopped on request, which does not start with the module, is as it was
        // asked to be: it does not make the module degraded.
        let held: Vec<bool> = listed
            .iter()
            .zip(&networks)
            .map(|(l, n)| n.state == NetworkState::Stopped && self.autostart(l.id) == Some(false))
            .collect();
        let state = if networks
            .iter()
            .zip(&held)
            .all(|(n, held)| n.state == NetworkState::Running || *held)
        {
            if listed.iter().any(|n| n.record["state"] == "degraded") {
                HealthState::Degraded
            } else {
                HealthState::Ok
            }
        } else if networks.iter().any(|n| n.state == NetworkState::Starting) {
            HealthState::Starting
        } else if networks.iter().all(|n| n.state == NetworkState::Failed) {
            HealthState::Failing
        } else {
            HealthState::Degraded
        };
        // With several networks, the module's detail says which network it is about.
        let detail = listed
            .iter()
            .zip(&networks)
            .zip(&held)
            .find_map(|((l, n), held)| {
                let detail = n.detail.clone().filter(|_| !held)?;
                Some(if several {
                    clip(format!("{}: {detail}", l.title))
                } else {
                    detail
                })
            });
        Health::new(state).detail(detail).networks(networks)
    }

    /// One Zigbee network as HomeSM shows it: its title, radio, channel, devices, whether HomeSM
    /// stops, starts and restarts it, and the set-up conversations that apply to it.
    fn network_report(&self, listed: &Listed) -> NetworkHealth {
        let n = &listed.record;
        // A start HomeSM asked for that left the network stopped failed, and says why.
        let (state, detail) = match (network_state(n), self.start_failed.get(&listed.id)) {
            ((NetworkState::Stopped, _), Some(why)) => (NetworkState::Failed, Some(why.clone())),
            (reported, _) => reported,
        };
        let backend = n["backend"].as_str().unwrap_or_default();
        let firmware = n["firmware_version"]
            .as_str()
            .or(n["firmware"].as_str())
            .map(|f| format!("{}, firmware {f}", search::protocol_name(backend)))
            .unwrap_or_else(|| search::protocol_name(backend).to_owned());
        NetworkHealth::new(listed.id.to_string(), state)
            .kind(connects::ZIGBEE, listed.title.clone())
            .detail(detail)
            .radio(
                Radio::new("coordinator", clip_to(listed.radio.clone(), 100), state)
                    .detail(clip_to(firmware, 300)),
            )
            .channel(n["channel"].as_u64().and_then(|c| u32::try_from(c).ok()))
            .devices(u32::try_from(listed.devices).unwrap_or(u32::MAX))
            .pairing(true)
            .backup(true)
            .control(control::controllable(n))
            .map(control::controllable(n))
            .setup(&setup::applying(n))
    }

    /// Reads a network's map for HomeSM, in a task of its own: zeesm's scan takes up to two
    /// minutes. 1006 while the network does not run, 1004 while its map is being read.
    fn map_start(&mut self, params: homesm_protocol::OperationStartParams) -> Result<(), RpcError> {
        let listed = self.controlled(params.network_id())?;
        let network = listed.id;
        if !control::controllable(&listed.record) {
            return Err(RpcError::new(
                code::UNSUPPORTED_COMMAND,
                "zeesm does not know this network's coordinator, so its map cannot be read",
            ));
        }
        if !self.running(network) {
            return Err(RpcError::new(
                code::NOT_READY,
                "the network does not run, so its map cannot be read",
            ));
        }
        if !self.maps.insert(network) {
            return Err(RpcError::new(code::BUSY, "the network's map is being read"));
        }
        let coordinator = listed.record["coordinator_identity"]["coordinator_ieee"]
            .as_str()
            .map(str::to_owned);
        let ctx = setup::Context {
            data: self.data.clone(),
            notifier: self.notifier.clone(),
            module: self.internal_tx.clone(),
        };
        let op = params.op;
        self.notifier.operation(
            Operation::new(&op, OpState::Running)
                .progress(0.0)
                .evidence("The coordinator and every router are asked whom they hear."),
        );
        tokio::spawn(async move {
            let ended = match map::read(&ctx, network, coordinator.as_deref()).await {
                Ok((map, evidence)) => Operation::new(&op, OpState::Done)
                    .evidence(evidence)
                    .map(map),
                Err(why) => Operation::new(&op, OpState::Failed)
                    .error(clip(format!("The map was not read: {why}"))),
            };
            ctx.notifier.operation(ended);
            let _ = ctx.module.send(Internal::MapDone { network }).await;
        });
        Ok(())
    }
}

/// A zeesm network's state as the protocol's, with what a person should know.
fn network_state(n: &Value) -> (NetworkState, Option<String>) {
    let error = n["error"].as_str().map(|e| clip(e.to_owned()));
    match n["state"].as_str().unwrap_or_default() {
        "ready" => (NetworkState::Running, None),
        "degraded" => (
            NetworkState::Running,
            error.or_else(|| Some("The network runs with a fault.".into())),
        ),
        "startup" | "recovering" => (NetworkState::Starting, None),
        "disconnected" => (
            NetworkState::Failed,
            Some(
                error.unwrap_or_else(|| "The radio cannot be reached; zeesm keeps trying.".into()),
            ),
        ),
        "stopped" if n["blank_radio"].is_object() => (
            NetworkState::Stopped,
            Some("The radio holds no network: the set-up \"Set up the Zigbee network\" restores the network onto it.".into()),
        ),
        "stopped" => (
            NetworkState::Stopped,
            error.or_else(|| Some("The network is stopped.".into())),
        ),
        // Its devices are offline already; the radio is let go once it is stopped.
        "stopping" => (
            NetworkState::Stopped,
            Some("The network is stopping.".into()),
        ),
        _ => (NetworkState::Failed, error),
    }
}

fn clip(text: String) -> String {
    clip_to(text, 300)
}

/// A text of at most `max` bytes, cut at a character with "..." when longer.
pub(crate) fn clip_to(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut end = max - 3;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// A zeesm refusal as a protocol error.
/// Why an operation the module submits was not admitted.
enum NotAdmitted {
    /// zeesm refused it.
    Refused(crate::model::ApiError),
    /// The module did not submit it, or zeesm's answer named no operation.
    Module(RpcError),
}

fn refusal(error: &crate::model::ApiError) -> RpcError {
    let code = match (error.status, error.code.as_str()) {
        (_, "request_expired") => code::DEADLINE_PASSED,
        (404, _) => code::UNKNOWN_DEVICE,
        (429, _) => code::LIMIT,
        (503, _) | (409, _) => code::BUSY,
        (422, "unsupported_action") => code::UNSUPPORTED_COMMAND,
        (422, _) | (400, _) => code::INVALID_ARGUMENTS,
        (403, _) | (401, _) => code::NOT_PERMITTED,
        _ => code::INTERNAL,
    };
    RpcError::new(code, error.message.clone())
}

fn error_text(record: &Value, otherwise: &str) -> String {
    let message = record["error"]["message"].as_str().unwrap_or(otherwise);
    clip(message.to_owned())
}

fn progress(record: &Value) -> Option<f64> {
    let p = &record["progress"];
    let total = p["total"].as_f64().filter(|t| *t > 0.0)?;
    Some(
        (p["completed"].as_f64()? / total * 100.0)
            .clamp(0.0, 99.0)
            .round(),
    )
}

fn diagnostics_summary(result: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(firmware) = result["firmware"].as_str() {
        parts.push(format!("coordinator firmware {firmware}"));
    }
    if let Some(channel) = result["channel"].as_u64() {
        parts.push(format!("channel {channel}"));
    }
    if parts.is_empty() {
        "The coordinator answered the diagnostics.".into()
    } else {
        clip(format!("The coordinator answered: {}.", parts.join(", ")))
    }
}

/// zeesm's request id for a HomeSM op: the same op always gives the same id, so a repeated
/// request is the same operation.
fn request_id(op: &str) -> Uuid {
    const NAMESPACE: Uuid = Uuid::from_u128(0x5c1e_9f0a_7b3d_4e21_9a6c_2d8f_0b4e_6a17);
    Uuid::new_v5(&NAMESPACE, op.as_bytes())
}

/// The latest time zeesm may still admit a request: at most 60 s ahead.
fn admit_before(deadline_ms: u64) -> String {
    let ms = deadline_ms.clamp(100, 60_000) as i64;
    (chrono::Utc::now() + chrono::Duration::milliseconds(ms))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl Module {
    /// A management operation on a device or network, at the record's current revision.
    fn managed(
        &self,
        target: (&str, Uuid),
        action: &str,
        arguments: Value,
        timeout_ms: u64,
    ) -> OperationRequest {
        let revision = match target.0 {
            "resource" => self.resources.get(&target.1).map(|r| r.revision.clone()),
            _ => self.networks.get(&target.1).map(|n| n["revision"].clone()),
        };
        let mut request = operation_request(
            (target.0, target.1.to_string()),
            action,
            arguments,
            timeout_ms,
        );
        request.expected_revision = revision.and_then(|r| r.as_str().map(str::to_owned));
        request
    }
}

pub(crate) fn operation_request(
    target: (&str, String),
    action: &str,
    arguments: Value,
    timeout_ms: u64,
) -> OperationRequest {
    OperationRequest {
        request_id: Uuid::new_v4(),
        admit_before: admit_before(30_000),
        target: Target {
            kind: target.0.into(),
            id: target.1,
        },
        action: action.into(),
        arguments,
        timeout_ms,
        expected_revision: None,
        confirm_within_ms: None,
    }
}

async fn updated<T>(updates: &mut Option<watch::Receiver<T>>) -> bool {
    match updates {
        Some(rx) => rx.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}

/// The monotonic instant of a wall-clock time, ms since 1970; now for a time already past.
fn instant_at(at: i64) -> Instant {
    let ahead = at.saturating_sub(homesm_base::time::now_ms()).max(0);
    Instant::now() + Duration::from_millis(ahead.unsigned_abs())
}

/// A time of day in UTC, to the second: `10:03:00`.
fn clock_utc(at: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at)
        .map_or_else(String::new, |t| t.format("%H:%M:%S").to_string())
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_network_is_the_zigbee_network_and_several_are_told_apart_by_their_radios() {
        assert_eq!(
            titles(&["SMHUB radio 1 (TI CC2652P)".into()]),
            ["Zigbee network"]
        );
        assert_eq!(
            titles(&[
                "SMHUB radio 1 (TI CC2652P)".into(),
                "SMHUB radio 2 (Silicon Labs EFR32MG21)".into()
            ]),
            [
                "Zigbee network on SMHUB radio 1 (TI CC2652P)",
                "Zigbee network on SMHUB radio 2 (Silicon Labs EFR32MG21)"
            ]
        );
        // Radios whose titles are the same, or the same where a title is cut at 60
        // characters, are numbered; every title stays within 60.
        let long = "USB radio Sonoff Zigbee 3.0 USB Dongle Plus 0123456789abcdef";
        let titles = titles(&[
            format!("{long}0001"),
            format!("{long}0002"),
            "Radio on /dev/ttyUSB0".into(),
        ]);
        assert_eq!(titles.len(), 3);
        assert!(titles.iter().all(|t| t.len() <= TITLE_MAX), "{titles:?}");
        assert!(
            titles[0].ends_with(" (1)") && titles[1].ends_with(" (2)"),
            "{titles:?}"
        );
        assert_ne!(titles[0], titles[1]);
        assert_eq!(titles[2], "Zigbee network on Radio on /dev/ttyUSB0");
    }

    #[test]
    fn a_record_kept_as_text_is_the_record_and_answers_what_is_asked_often() {
        let network = Uuid::from_u128(7);
        let resource = |capability: Value| {
            json!({
                "id": Uuid::from_u128(9),
                "network_id": network,
                "revision": 18_446_744_073_709_551_615u64,
                "name": "Küche \"Lampe\"\n",
                "components": [{"capabilities": []}, {"capabilities": [capability]}],
                "level": 0.1,
                "cleared": null
            })
        };
        let lamp = resource(json!({"id": "light", "properties": {"on": {"type": "boolean"}}}));
        let record = Record::new(&lamp);
        assert_eq!(record.value(), lamp);
        assert_eq!(record.network, Some(network));
        assert_eq!(record.revision, lamp["revision"]);
        assert!(!record.battery);
        for capability in [
            json!({"id": "power", "properties": {"battery": {"unit": "%"}}}),
            json!({"id": "zeesm.battery"}),
        ] {
            assert!(Record::new(&resource(capability)).battery);
        }
        // A record without a network or components belongs to none and runs on no battery.
        let bare = Record::new(&json!({"id": Uuid::from_u128(9)}));
        assert_eq!((bare.network, bare.battery), (None, false));
        assert!(bare.revision.is_null());
    }

    #[test]
    fn a_network_that_stops_is_stopped_and_one_that_lost_its_radio_failed() {
        assert_eq!(
            network_state(&json!({"state": "stopping"})),
            (
                NetworkState::Stopped,
                Some("The network is stopping.".to_owned())
            )
        );
        assert_eq!(
            network_state(&json!({"state": "stopped"})).0,
            NetworkState::Stopped
        );
        assert_eq!(
            network_state(&json!({"state": "startup"})),
            (NetworkState::Starting, None)
        );
        assert_eq!(
            network_state(&json!({"state": "disconnected"})).0,
            NetworkState::Failed
        );
        assert_eq!(
            network_state(&json!({"state": "ready"})),
            (NetworkState::Running, None)
        );
    }

    #[test]
    fn a_network_is_set_up_once_it_starts_with_the_module_or_its_coordinator_is_known() {
        let config = |autostart: bool| -> crate::config::NetworkConfig {
            toml::from_str(&format!(
                "id = \"0d5b8f63-5f0c-4b8e-9d0e-3f6b2a1c7e45\"\nname = \"Zigbee\"\nbackend = \"ezsp\"\ntransport = \"tcp:127.0.0.1:6638\"\nmode = \"attach\"\nautostart = {autostart}\n"
            ))
            .unwrap()
        };
        let tried = json!({"state": "stopped"});
        let known = json!({"state": "stopped", "coordinator_identity": {"coordinator_ieee": "0x00124b0000000000"}});
        assert!(!set_up(&config(false), &tried));
        assert!(set_up(&config(false), &known));
        assert!(set_up(&config(true), &tried));
    }
}
