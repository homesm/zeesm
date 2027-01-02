//! Read-only check that a configured radio runs Zigbee coordinator firmware for its driver.
//!
//! A check opens the radio's connection, asks the selected driver's firmware for its version and
//! IEEE address, and, when that firmware does not answer, asks the other compiled drivers and
//! the Spinel protocol used by OpenThread radios. Nothing is written to the radio: the probes
//! only read versions and addresses. Ember/EZSP firmware is reached through the ASH link reset
//! that starts every EZSP connection; it restarts the NCP firmware and changes no stored setting.
//!
//! Checks run when a radio is added or its connection changes, and on request. One check runs at
//! a time; the queue holds at most one entry per configured radio. Results are diagnostics kept
//! in a small private file, one per configured radio; replies from the radio are untrusted and
//! only bounded, printable text is retained.

use crate::{
    app::{Action, App},
    config::{NetworkConfig, RadioConfig},
    model::{ApiError, ApiResult},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

/// Drivers whose check has been run against real coordinator hardware: TI Z-Stack (a CC2674P10
/// with Z-Stack 3.x.0), Silicon Labs Ember (an EFR32MG24 with EmberZNet 8.0.2 and 9.1.1) and
/// ZigbeeHostStack (an EFR32MG24 with OpenThread RCP 3.1.1, 2026-10-21, and a CC2674P10 with TI's
/// OpenThread RCP 1.4.0, 2026-10-22), all on an SLZB-Ultima3. Others are verified only against emulators and are reported as untested on
/// hardware.
const HARDWARE_TESTED: &[&str] = &["znp", "ember", "ezsp", "zhs"];
/// Time for the selected driver's firmware to answer; Ember needs its link reset first.
const SELECTED: Duration = Duration::from_secs(8);
/// Time for each other protocol when the selected driver's firmware did not answer; EZSP keeps
/// `SELECTED`.
const OTHER: Duration = Duration::from_secs(3);
/// Time for one step of the coordinator form's sweep, which asks one protocol at one speed and
/// flow control: an answering radio replies within milliseconds, and the sweep has many steps.
/// EZSP waits one ASH reset (UG101 T_RSTACK_MAX, 3.2 s) and Spinel its version and optional facts.
const STEP: Duration = Duration::from_secs(2);
const EZSP_STEP: Duration = Duration::from_secs(4);
const SPINEL_STEP: Duration = Duration::from_secs(3);
/// Time for the text console: the CR LF's answer, then the ROM bootloader's.
const CONSOLE_TEXT: Duration = Duration::from_millis(1500);
const CONSOLE_SYNC: Duration = Duration::from_millis(500);
/// A console's answer ends this long after its last byte.
const CONSOLE_QUIET: Duration = Duration::from_millis(300);
/// Bytes of a console's answer that are read.
const CONSOLE_BYTES: usize = 1024;
/// How long a check waits for a starting network to finish with the radio.
const STARTING: Duration = Duration::from_secs(60);
/// How long an identification waits for a running check before it reports the checks busy.
const IDENTIFY_WAIT: Duration = Duration::from_secs(30);
/// Identifications that run at once, each on its own connection: a search can find several
/// radios, and each unanswered protocol waits its full time.
const IDENTIFICATIONS: usize = 4;
const FILE_BYTES: usize = 64 * 1024;
const TEXT: usize = 128;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Finding {
    /// The selected driver's firmware answered as a Zigbee coordinator.
    ZigbeeCoordinator,
    /// The selected driver's firmware answered with a version zeesm cannot run.
    UnsupportedFirmware,
    /// Zigbee coordinator firmware for another driver answered.
    OtherDriver,
    /// An OpenThread (Spinel) radio answered.
    ThreadRadio,
    /// The connection opened but no known firmware answered.
    NoAnswer,
    /// The connection could not be opened.
    Unreachable,
    /// A network of this gateway was starting on the radio for the whole wait.
    InUse,
    /// A bootloader answered on the text console: no application firmware runs.
    Bootloader,
    /// Text answered on the console, as firmware with a command line prints.
    TextConsole,
}
/// What an identification asks a radio.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    /// The selected driver first, then a Thread radio, then every other driver.
    #[default]
    All,
    /// Only the selected driver, at the configured serial settings.
    Driver,
    /// Only the text console of a serial radio.
    Console,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Read from the radio by this check.
    Probe,
    /// Taken from the network running on the radio; its driver verified the firmware on start.
    RunningNetwork,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub radio_id: Uuid,
    pub checked_at: String,
    /// The driver selected when the check ran.
    pub driver: String,
    /// Digest of the connection settings the check used.
    pub connection: String,
    pub finding: Finding,
    pub source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_driver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ieee: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    /// Why the connection failed: `in_use_elsewhere` or `connection_failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
}
impl Check {
    pub fn verified(&self) -> bool {
        self.finding == Finding::ZigbeeCoordinator
    }
    fn valid(&self) -> bool {
        let text = |v: &Option<String>| v.as_ref().is_none_or(|v| bounded(v) == *v);
        self.driver.len() <= 16
            && self.connection.len() == 16
            && self.checked_at.len() <= 64
            && chrono::DateTime::parse_from_rfc3339(&self.checked_at).is_ok()
            && [
                &self.detected_driver,
                &self.firmware,
                &self.ieee,
                &self.chip,
                &self.reason,
                &self.network,
            ]
            .into_iter()
            .all(text)
    }
    /// API view: whether it describes the current settings and the driver's hardware status.
    pub fn view(&self, current: &str) -> serde_json::Value {
        let mut value = serde_json::json!(self);
        value["verified"] = self.verified().into();
        value["current"] = (self.connection == current).into();
        value["firmware_version"] = self
            .firmware
            .as_deref()
            .and_then(crate::firmware_label::label)
            .into();
        value["hardware_tested"] = HARDWARE_TESTED.contains(&self.driver.as_str()).into();
        value
    }
}
/// Printable text of at most `TEXT` characters.
fn bounded(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(TEXT)
        .collect::<String>()
        .trim()
        .to_owned()
}
/// Digest of the settings that decide which radio and firmware a check reaches.
pub fn connection(radio: &RadioConfig) -> String {
    let settings = serde_json::json!([
        radio.backend,
        radio.transport,
        radio.serial.as_ref().map(|s| (s.baud, &s.flow_control)),
        radio.tls.as_ref().map(|t| &t.server_name),
        radio.xbee.as_ref().map(|x| x.api_mode),
    ]);
    hex::encode(&Sha256::digest(settings.to_string().as_bytes())[..8])
}
pub fn checkable(backend: &str) -> bool {
    backend != "emulator"
}
/// What the gateway knows of a radio when a check starts, prepared by the application actor.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Target {
    pub radio_id: Uuid,
    pub config: NetworkConfig,
    pub connection: String,
    /// The network of this gateway assigned to the radio, when one holds its connection.
    pub network: Option<Use>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Use {
    pub name: String,
    pub ready: bool,
    pub firmware: Option<String>,
    pub ieee: Option<String>,
}
impl Target {
    pub fn new(radio: &RadioConfig, network: Option<Use>) -> Self {
        Self {
            radio_id: radio.id,
            connection: connection(radio),
            config: NetworkConfig {
                id: radio.id,
                name: String::new(),
                coordinator_id: None,
                backend: radio.backend.clone(),
                transport: radio.transport.clone(),
                mode: "attach".into(),
                autostart: false,
                recovery: Default::default(),
                reconnect: false,
                reconnect_limit_seconds: crate::config::RECONNECT_LIMIT_DEFAULT,
                backup_coordinator_id: None,
                backup_takes_address: false,
                transmit_power_dbm: None,
                logging: None,
                traffic_statistics: false,
                serial: radio.serial.clone(),
                tls: radio.tls.clone(),
                xbee: radio.xbee.clone(),
            },
            network,
        }
    }
}

#[derive(Default)]
struct State {
    results: BTreeMap<Uuid, Check>,
    queue: VecDeque<Uuid>,
    running: Option<Uuid>,
    worker: bool,
    /// Increases with every change to `results`; a save never replaces a newer one.
    generation: u64,
    /// Connections being identified now.
    identifying: BTreeSet<String>,
}
/// Saved results, the bounded queue and the single running check.
pub struct Service {
    path: PathBuf,
    state: Mutex<State>,
    /// A check of a configured radio runs alone; identifications of radios that are not
    /// configured share it, at most `IDENTIFICATIONS` at once and one per connection.
    exclusive: tokio::sync::RwLock<()>,
    identifications: tokio::sync::Semaphore,
    /// Generation of the last saved file; held while writing.
    saved: Arc<Mutex<u64>>,
    app: OnceLock<App>,
}
impl Service {
    /// Loads saved results; an unreadable file is ignored because results are diagnostics that
    /// the next check replaces.
    pub fn open(data_dir: &std::path::Path) -> Arc<Self> {
        let path = data_dir.join("radio-checks.json");
        let results = match load(&path) {
            Ok(results) => results,
            Err(error) => {
                tracing::warn!(%error, "saved radio checks ignored");
                BTreeMap::new()
            }
        };
        Arc::new(Self {
            path,
            state: Mutex::new(State {
                results,
                ..State::default()
            }),
            exclusive: tokio::sync::RwLock::new(()),
            identifications: tokio::sync::Semaphore::new(IDENTIFICATIONS),
            saved: Arc::new(Mutex::new(0)),
            app: OnceLock::new(),
        })
    }
    pub fn attach(&self, app: App) {
        let _ = self.app.set(app);
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Results and queue state for the configured radios, keyed by radio id.
    pub fn view(&self, radios: &[(Uuid, String)]) -> serde_json::Value {
        let state = self.state();
        let items: Vec<_> = radios
            .iter()
            .map(|(id, current)| item(&state, *id, current))
            .collect();
        serde_json::json!({ "items": items })
    }
    /// One radio's result and queue state, as listed and as sent on the event stream.
    pub fn item(&self, id: Uuid, current: &str) -> serde_json::Value {
        item(&self.state(), id, current)
    }
    async fn publish(&self, app: &App, id: Uuid, current: &str) {
        let value = self.item(id, current);
        let _ = app
            .call("admin", Action::RadioCheckChanged(id, value))
            .await;
    }
    /// After a configuration change: forget removed radios and queue added or changed ones.
    pub fn configured(self: &Arc<Self>, radios: &[Uuid], changed: Vec<Uuid>) {
        let spawn = {
            let mut state = self.state();
            let before = state.results.len();
            state.results.retain(|id, _| radios.contains(id));
            state.queue.retain(|id| radios.contains(id));
            if state.results.len() != before {
                // Pruning is not awaited: it runs inside a configuration change.
                let _ = self.save_soon(&mut state);
            }
            for id in changed {
                if radios.contains(&id) && !state.queue.contains(&id) {
                    state.queue.push_back(id);
                }
            }
            let spawn = !state.worker && !state.queue.is_empty();
            state.worker |= spawn;
            spawn
        };
        if spawn {
            let service = self.clone();
            tokio::spawn(async move { service.drain().await });
        }
    }
    async fn drain(self: Arc<Self>) {
        loop {
            let next = {
                let mut state = self.state();
                let next = state.queue.pop_front();
                state.worker = next.is_some();
                next
            };
            let Some(id) = next else { return };
            let Some(app) = self.app.get() else {
                self.state().worker = false;
                return;
            };
            if let Err(error) = self.check(app, "admin", id).await {
                tracing::debug!(radio=%id, status=error.status, "queued radio check skipped");
            }
        }
    }
    /// Run a check now on behalf of `principal`, waiting for a running one to finish.
    pub async fn check(
        &self,
        app: &App,
        principal: &str,
        id: Uuid,
    ) -> ApiResult<serde_json::Value> {
        let deadline = Instant::now() + STARTING + Duration::from_secs(60);
        let target = self.target(app, principal, id).await?;
        let _turn = timeout_at(deadline, self.exclusive.write())
            .await
            .map_err(|_| ApiError::new(503, "check_busy", "Another radio check is running."))?;
        let current = target.connection.clone();
        self.state().running = Some(id);
        self.publish(app, id, &current).await;
        let check = self.run(app, principal, target).await;
        self.state().running = None;
        let check = match check {
            Ok(check) => check,
            Err(error) => {
                self.publish(app, id, &current).await;
                return Err(error);
            }
        };
        let view = check.view(&check.connection);
        // Keep the result only while the radio is still configured.
        if self.target(app, principal, id).await.is_ok() {
            let saved = {
                let mut state = self.state();
                state.results.insert(id, check);
                self.save_soon(&mut state)
            };
            if let Some(saved) = saved {
                let _ = saved.await;
            }
            self.publish(app, id, &current).await;
        }
        Ok(view)
    }
    /// One-off identification of a radio that is not configured, so a coordinator form can choose
    /// its driver: the same read-only probes as a check, taking turns with checks, with nothing
    /// saved. With `Ask::All`, `config.backend` is the driver asked first, or empty to ask each in
    /// turn; `Ask::Driver` asks that driver alone and `Ask::Console` the text console, each for a
    /// short time, as steps of the form's sweep over speeds and flow controls. Radios found
    /// together are identified in parallel, each connection once at a time.
    pub async fn identify(&self, config: NetworkConfig, ask: Ask) -> ApiResult<Identification> {
        let connection = config.transport.clone();
        if !self.state().identifying.insert(connection.clone()) {
            return Err(ApiError::new(
                409,
                "identification_running",
                "This radio is being identified already.",
            ));
        }
        let _identifying = Identifying(self, connection);
        let busy = || ApiError::new(503, "check_busy", "Another radio check is running.");
        let deadline = Instant::now() + IDENTIFY_WAIT;
        let _slot = timeout_at(deadline, self.identifications.acquire())
            .await
            .map_err(|_| busy())?
            .map_err(|_| ApiError::unavailable())?;
        let _turn = timeout_at(deadline, self.exclusive.read())
            .await
            .map_err(|_| busy())?;
        let mut check = Check {
            radio_id: Uuid::nil(),
            checked_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            driver: config.backend.clone(),
            connection: String::new(),
            finding: Finding::NoAnswer,
            source: Source::Probe,
            detected_driver: None,
            firmware: None,
            ieee: None,
            chip: None,
            reason: None,
            network: None,
        };
        match ask {
            Ask::All => probe(&config, &mut check).await,
            Ask::Driver => {
                answered(&mut check, selected(&config, step(&config.backend)).await);
            }
            Ask::Console => console(&config, &mut check).await,
        }
        Ok(Identification::of(&check))
    }
    async fn target(&self, app: &App, principal: &str, id: Uuid) -> ApiResult<Target> {
        let value = app.call(principal, Action::RadioCheckTarget(id)).await?;
        serde_json::from_value(value).map_err(|_| ApiError::unavailable())
    }
    async fn run(&self, app: &App, principal: &str, mut target: Target) -> ApiResult<Check> {
        // A starting network holds the radio's connection; wait a bounded time for it to finish.
        let until = Instant::now() + STARTING;
        while target.network.as_ref().is_some_and(|n| !n.ready) && Instant::now() < until {
            tokio::time::sleep(Duration::from_secs(2)).await;
            target = self.target(app, principal, target.radio_id).await?;
        }
        let mut check = Check {
            radio_id: target.radio_id,
            checked_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            driver: target.config.backend.clone(),
            connection: target.connection.clone(),
            finding: Finding::NoAnswer,
            source: Source::Probe,
            detected_driver: None,
            firmware: None,
            ieee: None,
            chip: None,
            reason: None,
            network: None,
        };
        if let Some(network) = target.network {
            check.network = Some(bounded(&network.name));
            if network.ready {
                check.finding = Finding::ZigbeeCoordinator;
                check.source = Source::RunningNetwork;
                check.firmware = network.firmware.as_deref().map(bounded);
                check.ieee = network.ieee.as_deref().map(bounded);
            } else {
                check.finding = Finding::InUse;
            }
            return Ok(check);
        }
        probe(&target.config, &mut check).await;
        Ok(check)
    }
    /// Writes the results off the async threads; a check awaits the write before it answers.
    fn save_soon(&self, state: &mut State) -> Option<tokio::task::JoinHandle<()>> {
        let Ok(text) = serde_json::to_vec(&state.results.values().collect::<Vec<_>>()) else {
            return None;
        };
        state.generation += 1;
        let (generation, path, saved) = (state.generation, self.path.clone(), self.saved.clone());
        Some(tokio::task::spawn_blocking(move || {
            let mut saved = saved.lock().unwrap_or_else(|e| e.into_inner());
            if *saved > generation {
                return;
            }
            match save(&path, &text) {
                Ok(()) => *saved = generation,
                Err(error) => tracing::warn!(%error, "radio checks were not saved"),
            }
        }))
    }
}
/// Removes a connection from the identifications running when its identification ends,
/// also when the request is dropped.
struct Identifying<'a>(&'a Service, String);
impl Drop for Identifying<'_> {
    fn drop(&mut self) {
        self.0.state().identifying.remove(&self.1);
    }
}
/// What an identification read of a radio that is not configured, and the driver it suggests.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Identification {
    pub finding: Finding,
    /// The driver of the coordinator firmware that answered (`ember` for EZSP found without
    /// asking it first), or ZigbeeHostStack for an OpenThread radio, where this build has it:
    /// a network can run on the radio with it.
    pub driver: Option<String>,
    pub detected_driver: Option<String>,
    pub firmware: Option<String>,
    /// The firmware's readable name and version ([`crate::firmware_label::label`]).
    pub firmware_version: Option<String>,
    /// The Zigbee generation a network on this firmware runs as (`3.0`, `pre-3.0`), and who
    /// runs the Zigbee 4.0 key exchange (`radio_firmware`, `host_stack`), where the firmware's
    /// identity establishes them.
    pub zigbee_version: Option<&'static str>,
    pub zigbee4_keys: Option<&'static str>,
    pub ieee: Option<String>,
    pub chip: Option<String>,
    /// Why the connection failed: `in_use_elsewhere` or `connection_failed`.
    pub reason: Option<String>,
    /// The program seen holding the radio's serial port, which was therefore not opened.
    pub holder: Option<String>,
    /// When the radio was read (RFC 3339).
    pub checked_at: String,
}
impl Identification {
    fn of(check: &Check) -> Self {
        let driver = match check.finding {
            Finding::ZigbeeCoordinator => Some(check.driver.as_str()),
            // `ember` is the name the coordinator form offers for the Silicon Labs driver.
            Finding::OtherDriver => check
                .detected_driver
                .as_deref()
                .map(|d| if d == "ezsp" { "ember" } else { d }),
            Finding::ThreadRadio => Some("zhs"),
            _ => None,
        }
        .filter(|d| crate::network_configuration::compiled(d) && *d != "emulator");
        // ZigbeeHostStack runs the network itself on an OpenThread radio: its identity names
        // the host stack and the radio's firmware.
        let identity = match (driver, &check.firmware) {
            (Some("zhs"), Some(firmware)) => Some(format!("zhs/{firmware}")),
            (_, firmware) => firmware.clone(),
        };
        Self {
            finding: check.finding,
            driver: driver.map(str::to_owned),
            detected_driver: check.detected_driver.clone(),
            firmware: check.firmware.clone(),
            firmware_version: check
                .firmware
                .as_deref()
                .and_then(crate::firmware_label::label),
            zigbee_version: identity
                .as_deref()
                .and_then(crate::firmware_label::zigbee_version),
            zigbee4_keys: identity
                .as_deref()
                .and_then(crate::firmware_label::zigbee4_keys),
            ieee: check.ieee.clone(),
            chip: check.chip.clone(),
            reason: check.reason.clone(),
            holder: None,
            checked_at: check.checked_at.clone(),
        }
    }
    /// A radio that did not answer within the time its reading had.
    pub fn silent() -> Self {
        Self {
            finding: Finding::NoAnswer,
            driver: None,
            detected_driver: None,
            firmware: None,
            firmware_version: None,
            zigbee_version: None,
            zigbee4_keys: None,
            ieee: None,
            chip: None,
            reason: None,
            holder: None,
            checked_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }
    }
    /// A radio whose serial port another program holds: it was not opened.
    pub fn held(program: &str) -> Self {
        Self {
            finding: Finding::Unreachable,
            driver: None,
            detected_driver: None,
            firmware: None,
            firmware_version: None,
            zigbee_version: None,
            zigbee4_keys: None,
            ieee: None,
            chip: None,
            reason: Some("in_use_elsewhere".into()),
            holder: Some(bounded(program)),
            checked_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }
    }
}
fn item(state: &State, id: Uuid, current: &str) -> serde_json::Value {
    serde_json::json!({
        "radio_id": id,
        "checking": state.running == Some(id) || state.queue.contains(&id),
        "check": state.results.get(&id).map(|c| c.view(current)),
    })
}
fn load(path: &std::path::Path) -> Result<BTreeMap<Uuid, Check>> {
    let mut results = BTreeMap::new();
    if !path.try_exists()? {
        return Ok(results);
    }
    let bytes = crate::file_input::read(path, FILE_BYTES, true)?;
    let checks: Vec<Check> =
        serde_json::from_slice(&bytes).context("invalid saved radio checks")?;
    anyhow::ensure!(
        checks.len() <= crate::config::REGISTRY_RADIOS && checks.iter().all(Check::valid),
        "saved radio checks exceed their bounds"
    );
    for check in checks {
        results.insert(check.radio_id, check);
    }
    Ok(results)
}
fn save(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let partial = path.with_extension("json.partial");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&partial)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&partial, path)?;
    Ok(())
}

/// Firmware facts read from a radio.
#[derive(Default)]
struct Identity {
    firmware: String,
    ieee: Option<String>,
    chip: Option<String>,
}
enum Answer {
    /// Coordinator firmware this driver runs.
    Coordinator(Identity),
    /// This driver's protocol answered with a version or role it cannot run.
    Unsupported(Identity),
}
type Reply<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Answer>> + Send + 'a>>;
type Probe = for<'a> fn(crate::transport::Stream, &'a NetworkConfig) -> Reply<'a>;
/// Deadline for one request; the probe as a whole is bounded by its caller.
#[cfg(any(
    feature = "radio-znp",
    feature = "radio-ezsp",
    feature = "radio-deconz",
    feature = "radio-xbee",
    feature = "radio-espzb"
))]
fn reply_deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

/// Closes a probe's link when the probe ends, also when its time runs out and the probe is
/// dropped: a link task left running holds the radio's connection and its lease, and the next
/// probe of the same radio would find it in use.
#[cfg(any(
    feature = "radio-znp",
    feature = "radio-ezsp",
    feature = "radio-deconz",
    feature = "radio-xbee",
    feature = "radio-espzb"
))]
struct Closing<F: Fn()>(F);
#[cfg(any(
    feature = "radio-znp",
    feature = "radio-ezsp",
    feature = "radio-deconz",
    feature = "radio-xbee",
    feature = "radio-espzb"
))]
impl<F: Fn()> Drop for Closing<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

/// Drivers this build can talk to, with their read-only identification.
// Each entry depends on its own feature, so the list is built by conditional pushes.
#[allow(clippy::vec_init_then_push)]
fn drivers() -> Vec<(&'static str, Probe)> {
    #[cfg(feature = "radio-znp")]
    fn znp_probe(s: crate::transport::Stream, _: &NetworkConfig) -> Reply<'_> {
        Box::pin(znp(s))
    }
    #[cfg(feature = "radio-deconz")]
    fn deconz_probe(s: crate::transport::Stream, _: &NetworkConfig) -> Reply<'_> {
        Box::pin(deconz(s))
    }
    #[cfg(feature = "radio-espzb")]
    fn espzb_probe(s: crate::transport::Stream, _: &NetworkConfig) -> Reply<'_> {
        Box::pin(espzb(s))
    }
    #[cfg(feature = "radio-xbee")]
    fn xbee_probe(s: crate::transport::Stream, c: &NetworkConfig) -> Reply<'_> {
        Box::pin(xbee(s, c))
    }
    #[cfg(feature = "radio-ezsp")]
    fn ezsp_probe(s: crate::transport::Stream, _: &NetworkConfig) -> Reply<'_> {
        Box::pin(ezsp(s))
    }
    #[allow(unused_mut)]
    let mut list: Vec<(&'static str, Probe)> = vec![];
    #[cfg(feature = "radio-znp")]
    list.push(("znp", znp_probe));
    #[cfg(feature = "radio-deconz")]
    list.push(("deconz", deconz_probe));
    #[cfg(feature = "radio-espzb")]
    list.push(("espzb", espzb_probe));
    #[cfg(feature = "radio-xbee")]
    list.push(("xbee", xbee_probe));
    // Last: the EZSP link starts with an ASH reset, so the passive reads of the other protocols
    // run before it.
    #[cfg(feature = "radio-ezsp")]
    list.push(("ezsp", ezsp_probe));
    list
}
fn family(backend: &str) -> &str {
    if backend == "ember" { "ezsp" } else { backend }
}
/// Why a connection failed: another program holds it (zeesm's lease of this account; a serial
/// port another program opened exclusively, which the kernel refuses with EBUSY and Windows
/// with access denied), or anything else.
fn connect_reason(error: &anyhow::Error) -> &'static str {
    let text = format!("{error:#}");
    if text.contains("already owned")
        || text.contains("Device or resource busy")
        || (cfg!(windows) && text.contains("Access is denied"))
    {
        "in_use_elsewhere"
    } else {
        "connection_failed"
    }
}
fn record(check: &mut Check, identity: Identity) {
    check.firmware = Some(bounded(&identity.firmware)).filter(|f| !f.is_empty());
    check.ieee = identity.ieee;
    check.chip = identity.chip.as_deref().map(bounded);
}
/// Time for one sweep step of the backend's protocol.
fn step(backend: &str) -> Duration {
    match family(backend) {
        "ezsp" => EZSP_STEP,
        "zhs" => SPINEL_STEP,
        _ => STEP,
    }
}
/// How long one identification of a sweep's step waits for an answer at most: a driver's step,
/// or the console's text and bootloader questions.
pub fn step_limit(ask: Ask, backend: &str) -> Duration {
    match ask {
        Ask::Console => CONSOLE_TEXT + CONSOLE_SYNC + CONSOLE_QUIET,
        _ => step(backend),
    }
}
/// Asks the selected driver's firmware alone; ZigbeeHostStack runs on a Spinel radio
/// co-processor. A backend this build cannot ask gets no answer.
async fn selected(config: &NetworkConfig, limit: Duration) -> Result<Answer, Reach> {
    let selected = family(&config.backend);
    if selected == "zhs" {
        spinel_probe(config, limit, true).await
    } else if let Some((_, probe)) = drivers().into_iter().find(|(name, _)| *name == selected) {
        attempt(config, probe, limit).await
    } else {
        Err(Reach::Silent)
    }
}
/// Records the selected driver's answer; false when the radio gave none.
fn answered(check: &mut Check, answer: Result<Answer, Reach>) -> bool {
    match answer {
        Err(Reach::Closed(reason)) => {
            check.finding = Finding::Unreachable;
            check.reason = Some(reason.into());
        }
        Ok(Answer::Coordinator(identity)) => {
            check.finding = Finding::ZigbeeCoordinator;
            record(check, identity);
        }
        Ok(Answer::Unsupported(identity)) => {
            check.finding = Finding::UnsupportedFirmware;
            record(check, identity);
        }
        Err(Reach::Silent) => return false,
    }
    true
}
async fn probe(config: &NetworkConfig, check: &mut Check) {
    let selected = family(&config.backend);
    let asked = selected == "zhs" || drivers().iter().any(|(name, _)| *name == selected);
    if answered(check, self::selected(config, SELECTED).await) {
        return;
    }
    // Software flow control takes XON and XOFF out of the stream, which only some protocols'
    // frames survive (`transport::escapes_flow_control`); XBee is then asked in API mode 2.
    let software = config
        .serial
        .as_ref()
        .is_some_and(|s| s.flow_control == "software");
    if selected != "zhs" {
        match spinel_probe(config, OTHER, false).await {
            Ok(Answer::Coordinator(identity)) => {
                check.finding = Finding::ThreadRadio;
                return record(check, identity);
            }
            // Without a driver asked first, this is the first connection to the radio.
            Err(Reach::Closed(reason)) if !asked => {
                check.finding = Finding::Unreachable;
                check.reason = Some(reason.into());
                return;
            }
            _ => {}
        }
    }
    for (name, probe) in drivers() {
        if name == selected {
            continue;
        }
        if software && !matches!(name, "ezsp" | "xbee") {
            continue;
        }
        let mut other = config.clone();
        if name == "xbee" && software {
            other.xbee = Some(crate::config::XBee { api_mode: 2 });
        } else if name == "xbee" && other.xbee.is_none() {
            other.xbee = Some(crate::config::XBee { api_mode: 1 });
        }
        // The EZSP probe resets the NCP and closes its ASH link before it answers, which takes
        // longer than the passive reads, so it keeps the selected driver's time.
        let limit = if name == "ezsp" { SELECTED } else { OTHER };
        if let Ok(Answer::Coordinator(identity) | Answer::Unsupported(identity)) =
            attempt(&other, probe, limit).await
        {
            check.finding = Finding::OtherDriver;
            check.detected_driver = Some(name.into());
            return record(check, identity);
        }
    }
}
enum Reach {
    /// The connection could not be opened.
    Closed(&'static str),
    /// The connection opened but this protocol got no usable answer.
    Silent,
}
async fn attempt(config: &NetworkConfig, probe: Probe, limit: Duration) -> Result<Answer, Reach> {
    let deadline = Instant::now() + limit;
    let stream = timeout_at(deadline, crate::transport::connect(config))
        .await
        .map_err(|_| Reach::Closed("connection_failed"))?
        .map_err(|error| Reach::Closed(connect_reason(&error)))?;
    match timeout_at(deadline, probe(stream, config)).await {
        Ok(Ok(answer)) => Ok(answer),
        _ => Err(Reach::Silent),
    }
}

/// Asks a radio's text console, as a step of the coordinator form's sweep. CR LF, as an Enter key,
/// makes the Silicon Labs Gecko bootloader print its menu and firmware with a command line, such
/// as router firmware, print its prompt. A radio that stays silent then gets two 0x55 bytes, which
/// the Texas Instruments ROM bootloader answers with ACK (0x00 0xCC). Nothing else is sent, so no
/// menu entry is chosen.
async fn console(config: &NetworkConfig, check: &mut Check) {
    let deadline = Instant::now() + CONSOLE_TEXT + CONSOLE_SYNC + STEP;
    let mut stream = match timeout_at(deadline, crate::transport::connect(config)).await {
        Err(_) => return answered_closed(check, "connection_failed"),
        Ok(Err(error)) => return answered_closed(check, connect_reason(&error)),
        Ok(Ok(stream)) => stream,
    };
    let answer = async {
        use tokio::io::AsyncWriteExt;
        stream.write_all(b"\r\n").await?;
        let text = listen(&mut stream, CONSOLE_TEXT).await?;
        if let Some(text) = console_text(&text) {
            return anyhow::Ok(Some((
                text.to_ascii_lowercase().contains("bootloader"),
                text,
            )));
        }
        stream.write_all(&[0x55, 0x55]).await?;
        let sync = listen(&mut stream, CONSOLE_SYNC).await?;
        Ok(sync
            .windows(2)
            .any(|w| w == [0x00, 0xcc])
            .then(|| (true, "Texas Instruments ROM bootloader".to_owned())))
    };
    if let Ok(Ok(Some((bootloader, text)))) = timeout_at(deadline, answer).await {
        check.finding = if bootloader {
            Finding::Bootloader
        } else {
            Finding::TextConsole
        };
        check.firmware = Some(text);
    }
}
fn answered_closed(check: &mut Check, reason: &'static str) {
    answered(check, Err(Reach::Closed(reason)));
}
/// What the radio sends until `CONSOLE_QUIET` passes after a byte, or `limit` without any; at most
/// `CONSOLE_BYTES`.
async fn listen(stream: &mut crate::transport::Stream, limit: Duration) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let until = Instant::now() + limit;
    let mut seen = Vec::new();
    let mut buffer = [0u8; 256];
    loop {
        let wait = if seen.is_empty() {
            until
        } else {
            (Instant::now() + CONSOLE_QUIET).min(until)
        };
        match timeout_at(wait, stream.read(&mut buffer)).await {
            Err(_) | Ok(Ok(0)) => return Ok(seen),
            Ok(Ok(n)) => {
                seen.extend_from_slice(&buffer[..n]);
                if seen.len() >= CONSOLE_BYTES {
                    seen.truncate(CONSOLE_BYTES);
                    return Ok(seen);
                }
            }
            Ok(Err(error)) => return Err(error.into()),
        }
    }
}
/// The non-empty lines a console printed, joined and bounded, or None when its answer is not
/// text: at most a tenth of it may be other than printable ASCII, as at a wrong speed most is.
fn console_text(bytes: &[u8]) -> Option<String> {
    let printable = bytes
        .iter()
        .filter(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .count();
    if printable * 10 < bytes.len() * 9 {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    let lines = text
        .lines()
        .map(str::trim)
        .filter(|line| line.chars().any(|c| c.is_ascii_alphanumeric()))
        .collect::<Vec<_>>();
    (!lines.is_empty()).then(|| bounded(&lines.join(" / ")))
}

#[cfg(feature = "radio-znp")]
async fn znp(stream: crate::transport::Stream) -> Result<Answer> {
    use crate::backends::{znp_link::Link, znp_wire as wire};
    let link = Link::open(stream);
    let _closing = Closing(|| link.close());
    let deadline = reply_deadline();
    let result: Result<Answer> = async {
        let ping = link.request(wire::SYS, 1, vec![], deadline).await?;
        let version = link.request(wire::SYS, 2, vec![], deadline).await?.payload;
        anyhow::ensure!(version.len() >= 5, "invalid ZNP version");
        let address = link.request(wire::SYS, 4, vec![], deadline).await?.payload;
        let identity = Identity {
            firmware: crate::backends::znp::firmware_identity(&version),
            ieee: wire::ieee(&address).ok(),
            chip: None,
        };
        // Coordinator firmware serves the AF and ZDO subsystems.
        Ok(
            if ping.payload.len() == 2 && wire::u16_at(&ping.payload, 0)? & 0x18 == 0x18 {
                Answer::Coordinator(identity)
            } else {
                Answer::Unsupported(identity)
            },
        )
    }
    .await;
    result
}

#[cfg(feature = "radio-ezsp")]
async fn ezsp(stream: crate::transport::Stream) -> Result<Answer> {
    use crate::backends::ezsp_link::{Link, UnsupportedVersion};
    let deadline = reply_deadline();
    let link = match Link::open(stream).await {
        Ok(link) => link,
        Err(error) => {
            return match error.downcast_ref::<UnsupportedVersion>() {
                Some(v) => Ok(Answer::Unsupported(Identity {
                    firmware: format!("EZSP/{}/{:04x}", v.protocol, v.stack_version),
                    ..Identity::default()
                })),
                None => Err(error),
            };
        }
    };
    let _closing = Closing(|| link.close());
    let address = link.request(0x26, vec![], deadline).await;
    let _ = link.close_wait(deadline).await;
    let ieee = address.ok().and_then(|a| {
        let bytes = <[u8; 8]>::try_from(a.as_slice()).ok()?;
        Some(format!("0x{:016x}", u64::from_le_bytes(bytes)))
    });
    Ok(Answer::Coordinator(Identity {
        firmware: format!("EZSP/{}/{:04x}", link.version, link.stack_version),
        ieee,
        chip: None,
    }))
}

#[cfg(feature = "radio-deconz")]
async fn deconz(stream: crate::transport::Stream) -> Result<Answer> {
    use crate::backends::{deconz_link::Link, deconz_wire::Frame};
    let link = Link::open(stream);
    let _closing = Closing(|| link.close());
    let deadline = reply_deadline();
    let result: Result<Answer> = async {
        let firmware = link
            .request(
                Frame {
                    command: 0x0d,
                    sequence: 0,
                    status: 0,
                    payload: vec![0; 4],
                },
                deadline,
            )
            .await?;
        anyhow::ensure!(
            firmware.status == 0 && firmware.payload.len() == 4,
            "invalid deCONZ firmware response"
        );
        let firmware = u32::from_le_bytes(firmware.payload.try_into().unwrap());
        let protocol = link.parameter(0x22, &[], deadline).await?;
        let address = link.parameter(0x01, &[], deadline).await.ok();
        let chip = match (firmware >> 8) & 0xff {
            0x05 => Some("ConBee/RaspBee"),
            0x07 => Some("ConBee II/RaspBee II"),
            0x09 => Some("ConBee III"),
            _ => None,
        };
        let identity = Identity {
            firmware: format!("deCONZ/{firmware:08x}"),
            ieee: address
                .and_then(|a| <[u8; 8]>::try_from(a.as_slice()).ok())
                .map(|a| format!("0x{:016x}", u64::from_le_bytes(a))),
            chip: chip.map(Into::into),
        };
        // Older protocols lack the paired IEEE/network addresses the driver needs.
        Ok(
            if protocol.len() == 2 && u16::from_le_bytes([protocol[0], protocol[1]]) >= 0x010b {
                Answer::Coordinator(identity)
            } else {
                Answer::Unsupported(identity)
            },
        )
    }
    .await;
    result
}

#[cfg(feature = "radio-xbee")]
async fn xbee(stream: crate::transport::Stream, config: &NetworkConfig) -> Result<Answer> {
    let mode = config.xbee.as_ref().map_or(1, |x| x.api_mode);
    let link = crate::backends::xbee_link::Link::open_management(stream, mode == 2);
    let _closing = Closing(|| link.close());
    let deadline = reply_deadline();
    let result: Result<Answer> = async {
        let version = link.at(*b"VR", &[], deadline).await?;
        anyhow::ensure!(version.len() == 2, "invalid XBee version");
        let high = link.at(*b"SH", &[], deadline).await.ok();
        let low = link.at(*b"SL", &[], deadline).await.ok();
        let hardware = link.at(*b"HV", &[], deadline).await.ok();
        let ieee = match (high, low) {
            (Some(h), Some(l)) if h.len() == 4 && l.len() == 4 => Some(format!(
                "0x{}",
                hex::encode([h.as_slice(), l.as_slice()].concat())
            )),
            _ => None,
        };
        Ok(Answer::Coordinator(Identity {
            firmware: format!("XBee/{:02x}{:02x}", version[0], version[1]),
            ieee,
            chip: hardware
                .filter(|h| h.len() == 2)
                .map(|h| format!("XBee hardware {:02x}{:02x}", h[0], h[1])),
        }))
    }
    .await;
    result
}

#[cfg(feature = "radio-espzb")]
async fn espzb(stream: crate::transport::Stream) -> Result<Answer> {
    let link = crate::backends::espzb_link::Link::open(stream).await?;
    let _closing = Closing(|| link.close());
    let deadline = reply_deadline();
    let address = link.successful(0x1f, vec![], deadline).await.ok();
    let info = &link.info;
    Ok(Answer::Coordinator(Identity {
        firmware: format!(
            "espzb/{}.{}/{}.{}.{}",
            info.major, info.minor, info.firmware[0], info.firmware[1], info.firmware[2]
        ),
        ieee: address
            .and_then(|a| <[u8; 8]>::try_from(a.as_slice()).ok())
            .map(|a| format!("0x{:016x}", u64::from_le_bytes(a))),
        chip: None,
    }))
}

/// Ask a Spinel radio (OpenThread RCP/NCP, or a ZigbeeHostStack radio co-processor) for its
/// protocol version, firmware name and hardware address. `coprocessor` requires protocol 4,
/// which the ZigbeeHostStack driver runs; otherwise any Spinel answer is a Thread radio.
async fn spinel_probe(
    config: &NetworkConfig,
    limit: Duration,
    coprocessor: bool,
) -> Result<Answer, Reach> {
    let deadline = Instant::now() + limit;
    let stream = timeout_at(deadline, crate::transport::connect(config))
        .await
        .map_err(|_| Reach::Closed("connection_failed"))?
        .map_err(|error| Reach::Closed(connect_reason(&error)))?;
    let answer = timeout_at(deadline, async {
        let mut session = spinel::Session::new(stream);
        let version = session.get(1, spinel::PROTOCOL_VERSION).await?;
        let (major, rest) = spinel::uint(&version).context("invalid Spinel version")?;
        let minor = spinel::uint(rest).map_or(0, |(minor, _)| minor);
        // Optional facts: a radio that answered its version is a Spinel radio either way.
        let optional = Duration::from_millis(1500);
        let name = tokio::time::timeout(optional, session.get(2, spinel::NCP_VERSION))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let address = tokio::time::timeout(optional, session.get(3, spinel::HWADDR))
            .await
            .ok()
            .and_then(Result::ok);
        let name = String::from_utf8_lossy(name.split(|b| *b == 0).next().unwrap_or_default())
            .into_owned();
        let identity = Identity {
            firmware: if name.trim().is_empty() {
                format!("Spinel {major}.{minor}")
            } else {
                name
            },
            ieee: address
                .and_then(|a| <[u8; 8]>::try_from(a.get(..8)?).ok())
                .map(|a| format!("0x{}", hex::encode(a))),
            chip: None,
        };
        anyhow::Ok(if !coprocessor || major == 4 {
            Answer::Coordinator(identity)
        } else {
            Answer::Unsupported(identity)
        })
    })
    .await;
    match answer {
        Ok(Ok(answer)) => Ok(answer),
        _ => Err(Reach::Silent),
    }
}

/// Minimal Spinel client: HDLC-lite framing and property reads, nothing else.
pub(crate) mod spinel {
    use anyhow::{Result, bail};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    pub const PROTOCOL_VERSION: u32 = 1;
    pub const NCP_VERSION: u32 = 2;
    pub const HWADDR: u32 = 8;
    const GET: u32 = 2;
    const IS: u32 = 6;
    const FLAG: u8 = 0x7e;
    const ESCAPE: u8 = 0x7d;
    /// Frames longer than this are not property answers this probe asks for.
    const FRAME: usize = 512;

    pub fn fcs(data: &[u8]) -> u16 {
        let mut crc = 0xffffu16;
        for byte in data {
            crc ^= u16::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0x8408
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    pub fn packed(mut value: u32, out: &mut Vec<u8>) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }
    /// Packed unsigned integer and the bytes after it.
    pub fn uint(data: &[u8]) -> Option<(u32, &[u8])> {
        let mut value = 0u32;
        for (i, byte) in data.iter().enumerate().take(4) {
            value |= u32::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                return Some((value, &data[i + 1..]));
            }
        }
        None
    }
    /// One HDLC-lite frame carrying `payload`.
    pub fn frame(payload: &[u8]) -> Vec<u8> {
        let mut body = payload.to_vec();
        body.extend(fcs(payload).to_le_bytes());
        let mut out = vec![FLAG];
        for byte in body {
            if matches!(byte, FLAG | ESCAPE | 0x11 | 0x13 | 0xf8) {
                out.extend([ESCAPE, byte ^ 0x20]);
            } else {
                out.push(byte);
            }
        }
        out.push(FLAG);
        out
    }
    pub fn get(tid: u8, property: u32) -> Vec<u8> {
        let mut payload = vec![0x80 | (tid & 0x0f)];
        packed(GET, &mut payload);
        packed(property, &mut payload);
        frame(&payload)
    }
    /// Collects bytes into frames whose checksum matches.
    #[derive(Default)]
    pub struct Decoder {
        buffer: Vec<u8>,
        escaped: bool,
        overflow: bool,
    }
    impl Decoder {
        pub fn push(&mut self, byte: u8) -> Option<Vec<u8>> {
            match byte {
                FLAG => {
                    let frame = std::mem::take(&mut self.buffer);
                    let complete = !self.overflow && !self.escaped && frame.len() >= 3;
                    self.escaped = false;
                    self.overflow = false;
                    if !complete {
                        return None;
                    }
                    let (payload, check) = frame.split_at(frame.len() - 2);
                    (fcs(payload).to_le_bytes() == check).then(|| payload.to_vec())
                }
                ESCAPE => {
                    self.escaped = true;
                    None
                }
                _ if self.buffer.len() >= FRAME => {
                    self.overflow = true;
                    None
                }
                _ => {
                    self.buffer
                        .push(if self.escaped { byte ^ 0x20 } else { byte });
                    self.escaped = false;
                    None
                }
            }
        }
    }
    pub struct Session<S> {
        stream: S,
        decoder: Decoder,
    }
    impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> Session<S> {
        pub fn new(stream: S) -> Self {
            Self {
                stream,
                decoder: Decoder::default(),
            }
        }
        /// The value of `property`; unrelated frames, such as a reset notice, are skipped.
        pub async fn get(&mut self, tid: u8, property: u32) -> Result<Vec<u8>> {
            self.stream.write_all(&get(tid, property)).await?;
            self.stream.flush().await?;
            let mut input = [0u8; 256];
            loop {
                let read = self.stream.read(&mut input).await?;
                if read == 0 {
                    bail!("Spinel connection closed");
                }
                for byte in &input[..read] {
                    let Some(frame) = self.decoder.push(*byte) else {
                        continue;
                    };
                    if frame[0] & 0xc0 != 0x80 || frame[0] & 0x0f != tid & 0x0f {
                        continue;
                    }
                    if let Some((IS, rest)) = uint(&frame[1..])
                        && let Some((answered, value)) = uint(rest)
                        && answered == property
                    {
                        return Ok(value.to_vec());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::spinel::*;
    #[test]
    fn spinel_frames_round_trip_with_escapes_and_checksum() {
        let mut decoder = Decoder::default();
        let payload = [0x81, 6, 2, 0x7e, 0x7d, b'O', b'T', 0];
        let mut frames = vec![];
        for byte in frame(&payload) {
            frames.extend(decoder.push(byte));
        }
        assert_eq!(frames, vec![payload.to_vec()]);
        let mut corrupted = frame(&payload);
        corrupted[3] ^= 1;
        assert!(corrupted.into_iter().all(|b| decoder.push(b).is_none()));
    }
    #[test]
    fn packed_integers_use_seven_bit_groups() {
        let mut out = vec![];
        packed(0x1303, &mut out);
        assert_eq!(out, [0x83, 0x26]);
        assert_eq!(uint(&out), Some((0x1303, &[][..])));
        assert_eq!(uint(&[0x80, 0x80, 0x80, 0x80]), None);
        let mut decoder = Decoder::default();
        let request: Vec<_> = get(1, 0x1303)
            .into_iter()
            .filter_map(|b| decoder.push(b))
            .collect();
        assert_eq!(request, vec![vec![0x81, 2, 0x83, 0x26]]);
    }
    #[test]
    fn saved_checks_reject_control_text_and_bad_dates() {
        let mut check = super::Check {
            radio_id: uuid::Uuid::nil(),
            checked_at: "2026-10-05T19:00:00Z".into(),
            driver: "znp".into(),
            connection: "0123456789abcdef".into(),
            finding: super::Finding::ThreadRadio,
            source: super::Source::Probe,
            detected_driver: None,
            firmware: Some("SL-OPENTHREAD/2.4".into()),
            ieee: None,
            chip: None,
            reason: None,
            network: None,
        };
        assert!(check.valid());
        check.firmware = Some("bad\u{7}".into());
        assert!(!check.valid());
        check.firmware = None;
        check.checked_at = "yesterday".into();
        assert!(!check.valid());
    }
}

#[cfg(all(test, feature = "radio-znp"))]
mod identify_tests {
    use super::*;

    /// A listener whose connections are never answered, so an identification keeps waiting.
    async fn silent() -> (tokio::net::TcpListener, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let transport = format!("tcp:{}", listener.local_addr().unwrap());
        (listener, transport)
    }
    fn config(transport: &str) -> NetworkConfig {
        let radio = RadioConfig {
            id: Uuid::nil(),
            name: String::new(),
            backend: "znp".into(),
            transport: transport.into(),
            serial: None,
            tls: None,
            xbee: None,
        };
        Target::new(&radio, None).config
    }

    #[tokio::test]
    async fn identifications_run_in_parallel_but_once_per_connection() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::open(dir.path());
        let (first, a) = silent().await;
        let (second, b) = silent().await;
        let start = |transport: &str| {
            let (service, config) = (service.clone(), config(transport));
            tokio::spawn(async move { service.identify(config, Ask::All).await })
        };
        let (running, other) = (start(&a), start(&b));
        // Each probe of an unanswered Z-Stack waits 8 s, so both connections opening within two
        // seconds shows that the two identifications run at once.
        let opened = Duration::from_secs(2);
        let _held = (
            tokio::time::timeout(opened, first.accept())
                .await
                .expect("first radio asked"),
            tokio::time::timeout(opened, second.accept())
                .await
                .expect("second radio asked"),
        );
        let again = service.identify(config(&a), Ask::All).await.unwrap_err();
        assert_eq!(again.status, 409);
        assert_eq!(again.code, "identification_running");
        // An identification that ends, also by being dropped, frees its connection.
        running.abort();
        other.abort();
        let freed = tokio::time::Instant::now() + Duration::from_secs(2);
        while !service.state().identifying.is_empty() {
            assert!(
                tokio::time::Instant::now() < freed,
                "identifications were not released"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A radio whose console answers what it receives with `reply`, once per question.
    async fn console_radio(replies: Vec<(&'static [u8], &'static [u8])>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let transport = format!("tcp:{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            for (question, reply) in replies {
                while !received.ends_with(question) {
                    let mut byte = [0u8];
                    if stream.read(&mut byte).await.unwrap() == 0 {
                        return;
                    }
                    received.push(byte[0]);
                }
                stream.write_all(reply).await.unwrap();
            }
            // Held open and silent, as the radio stays.
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest).await;
        });
        transport
    }
    async fn ask_console(transport: &str) -> serde_json::Value {
        let dir = tempfile::tempdir().unwrap();
        let found = Service::open(dir.path())
            .identify(config(transport), Ask::Console)
            .await
            .unwrap();
        serde_json::to_value(found).unwrap()
    }

    /// Enter shows the Gecko bootloader's menu, a router's prompt is text, and the TI ROM
    /// bootloader answers its sync bytes with ACK; nothing that answers stays no answer.
    #[tokio::test]
    async fn the_console_tells_a_bootloader_from_a_command_line() {
        let gecko = ask_console(
            &console_radio(vec![(
                b"\r\n",
                b"\r\nGecko Bootloader v2.4.2\r\n1. upload gbl\r\n2. run\r\n3. ebl info\r\nBL > ",
            )])
            .await,
        )
        .await;
        assert_eq!(gecko["finding"], "bootloader");
        assert_eq!(
            gecko["firmware"],
            "Gecko Bootloader v2.4.2 / 1. upload gbl / 2. run / 3. ebl info / BL >"
        );
        assert_eq!(gecko["driver"], serde_json::Value::Null);
        let router = ask_console(&console_radio(vec![(b"\r\n", b"\r\nZ3RouterSoc>")]).await).await;
        assert_eq!(router["finding"], "text_console");
        assert_eq!(router["firmware"], "Z3RouterSoc>");
        let rom =
            ask_console(&console_radio(vec![(b"\r\n", b""), (&[0x55, 0x55], &[0x00, 0xcc])]).await)
                .await;
        assert_eq!(rom["finding"], "bootloader");
        assert_eq!(rom["firmware"], "Texas Instruments ROM bootloader");
        // A radio at another speed sends bytes that are no text, and an echo of the Enter key
        // alone is no answer either.
        let noise = ask_console(
            &console_radio(vec![(
                b"\r\n",
                &[0xf8, 0x80, 0x00, 0xfe, 0x7f, 0x9c, 0x1a, 0xe0],
            )])
            .await,
        )
        .await;
        assert_eq!(noise["finding"], "no_answer");
        let echo = ask_console(&console_radio(vec![(b"\r\n", b"\r\n")]).await).await;
        assert_eq!(echo["finding"], "no_answer");
    }

    /// A sweep step asks the named driver alone and gives up within its short time.
    #[tokio::test]
    async fn a_driver_step_gives_up_within_its_time() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::open(dir.path());
        let (_listener, transport) = silent().await;
        let began = tokio::time::Instant::now();
        let found = service
            .identify(config(&transport), Ask::Driver)
            .await
            .unwrap();
        assert_eq!(found.finding, Finding::NoAnswer);
        let took = began.elapsed();
        assert!(
            took >= STEP && took < STEP + Duration::from_secs(1),
            "{took:?}"
        );
    }
}
