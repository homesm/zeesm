//! Set-up conversations: choose the radio from zeesm's search of what is there (network
//! coordinators, USB adapters, the board's own radios, each read for the firmware it runs) or set
//! one up by hand, then make a new network on it, take over the network it holds, or restore a
//! network from a coordinator backup; finish, start afresh or drop a network the set-up began
//! and did not finish; move the network onto another radio; and pair one device by its install
//! code. A radio the search identified is connected to with what answered; what zeesm refuses
//! or a radio fails is said in plain words with the ways on. The conversations that manage a
//! running network (its channel, Touchlink, groups, scenes, bindings, the check-up and the map)
//! are in `manage.rs`.
//!
//! The module runs one network per radio, as many as there are radios. The network set-up adds
//! another network on a radio no network uses; every other conversation acts on one network:
//! the one HomeSM started it for (`setup.start`'s `network`), the only one it applies to, or
//! the one the person chooses first.
//!
//! Each conversation is a task of its own. It asks the module's loop, which owns the Zigbee
//! application, to write the settings and start the application again with them, and to run
//! zeesm's own operations (`network.attach`, `network.create`, `backup.import_coordinator`,
//! `network.remove`, `network.start`), whose outcome, and zeesm's error code where it refuses
//! one, decides the next step.

use super::search::{self, Mark, Place, Row, Search, Used};
use super::{Internal, Listed, NETWORK_NAME, manage, operation_request};
use crate::config::Config;
use crate::radio_sweep;
use homesm_modkit::{Notifier, Reply};
use homesm_protocol::{
    Cell, CellStatus, Choice, Column, RpcError, SetupFlow, SetupStep, Step, Table, code, purpose,
};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

pub const NETWORK_FLOW: &str = "network";
pub const INSTALL_CODE_FLOW: &str = "install_code";
pub const RADIO_FLOW: &str = "radio";
/// HomeSM's set-up purpose of a conversation that finds a network's best channel, which
/// HomeSM's network page starts from its "Find the best channel" button (HomeSM's
/// `purpose::CHANNEL`; the field is a string, so an earlier HomeSM reads it as any purpose it
/// does not know).
const CHANNEL_PURPOSE: &str = "channel";
/// The conversations, in the order HomeSM lists them: the id, the title, and what it is for.
const FLOWS: [(&str, &str, Option<&str>); 11] = [
    (
        NETWORK_FLOW,
        "Set up the Zigbee network",
        Some(purpose::NETWORK),
    ),
    (
        INSTALL_CODE_FLOW,
        "Add a device with an install code",
        Some(purpose::ADD),
    ),
    (
        manage::TOUCHLINK_FLOW,
        "Find devices nearby by Touchlink",
        Some(purpose::ADD),
    ),
    (
        manage::CHANNEL_FLOW,
        "Find the best channel",
        Some(CHANNEL_PURPOSE),
    ),
    (RADIO_FLOW, "Replace the Zigbee radio", None),
    (manage::GROUPS_FLOW, "Zigbee groups", None),
    (manage::SCENES_FLOW, "Scenes stored in the lights", None),
    (manage::BINDINGS_FLOW, "Bind a remote to lights", None),
    (manage::CHECKUP_FLOW, "Check the Zigbee network", None),
    (manage::MAP_FLOW, "Who is connected to whom", None),
    (
        super::reconnect::RECONNECT_FLOW,
        "Reconnect a Zigbee device",
        Some(purpose::RECONNECT),
    ),
];

/// The set-up conversations the module lists in `hello`.
pub fn flows() -> Vec<SetupFlow> {
    FLOWS
        .iter()
        .map(|(id, title, what)| match what {
            Some(what) => SetupFlow::new(*id, *title).purpose(what),
            None => SetupFlow::new(*id, *title),
        })
        .collect()
}

/// The conversations that apply to a network, from its zeesm record: pairing by install code,
/// Touchlink and a channel change only where its radio and driver can do them.
pub fn applying(network: &Value) -> Vec<&'static str> {
    let can = &network["capabilities"];
    FLOWS
        .iter()
        .map(|(id, _, _)| *id)
        .filter(|id| match *id {
            INSTALL_CODE_FLOW => can["install_codes"].is_object(),
            manage::TOUCHLINK_FLOW => can["touchlink"] == true,
            manage::CHANNEL_FLOW => can["channel_management"] == true,
            _ => true,
        })
        .collect()
}
/// The port SLZB and similar network coordinators serve their radio on.
const NETWORK_PORT: u16 = 6638;
/// A set-up conversation left unanswered this long ends.
const IDLE: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// The radio protocols a network can be set up on, by zeesm's driver, with their plain names;
/// those this build has are offered.
const PROTOCOLS: [(&str, &str); 5] = [
    ("znp", "Z-Stack (Texas Instruments radios)"),
    ("ezsp", "EmberZNet (Silicon Labs radios)"),
    ("deconz", "deCONZ (ConBee and RaspBee)"),
    ("xbee", "XBee (Digi XBee 3)"),
    ("espzb", "ESP Zigbee (Espressif radios)"),
];
/// The speeds zeesm opens a serial port at; the usual ones are offered to choose, the others
/// are typed.
const BAUDS: [u32; 10] = [
    9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600, 1000000, 2000000,
];
const SPEEDS: [u32; 4] = [115200, 230400, 460800, 921600];
const OTHER_SPEED: &str = "Another speed";
const FLOW_CONTROL: [(&str, &str); 3] = [
    ("none", "None"),
    ("hardware", "Hardware (RTS/CTS)"),
    ("software", "Software (XON/XOFF)"),
];

/// The settings file the module writes, in its data folder.
pub fn config_path(data: &Path) -> PathBuf {
    data.join("zeesm.toml")
}

/// The settings of a module with no radio yet: zeesm's data in `<data>/zeesm`, no firmware
/// downloads (the firmware folder is the only update source), nothing listening.
fn base_config(data: &Path) -> Result<Config, String> {
    let dir = toml::Value::String(data.join("zeesm").to_string_lossy().into_owned());
    let text = format!(
        "schema_version = 1\ndata_dir = {dir}\n[api]\nlisten = \"127.0.0.1:8787\"\nunix_socket = \"\"\n[ota]\nindex_sources = []\n"
    );
    let mut config = crate::configuration::parse(&text).map_err(|issue| issue.message)?;
    firmware_source(&mut config, data);
    Ok(config)
}

/// The module's firmware folder (`<data>/firmware`) as zeesm's local update source, whose OTA
/// files a check offers; it moves with the data folder. zeesm takes only an absolute path.
fn firmware_source(config: &mut Config, data: &Path) {
    let folder = data.join(super::firmware::FOLDER);
    match folder
        .to_str()
        .filter(|f| crate::ota_local::validate(f).is_ok())
    {
        Some(folder) => config.ota.local_directories = vec![folder.to_owned()],
        None => tracing::warn!(
            folder = %folder.display(),
            "the firmware folder is no update source: zeesm takes an absolute path without '.' or '..'"
        ),
    }
}

/// The settings in the data folder, or those of a module with no radio yet.
pub fn load_config(data: &Path) -> anyhow::Result<Config> {
    let path = config_path(data);
    if !path.exists() {
        return base_config(data).map_err(anyhow::Error::msg);
    }
    let text = std::fs::read_to_string(&path)?;
    let mut config =
        crate::configuration::parse(&text).map_err(|issue| anyhow::anyhow!(issue.message))?;
    // The data folder may have moved with a restore to another machine.
    config.data_dir = data.join("zeesm");
    firmware_source(&mut config, data);
    Ok(config)
}

/// Replaces the settings file whole, as zeesm replaces its configuration source
/// ([`crate::configuration_file::replace`]); the module's first start creates it.
pub fn write_config(data: &Path, text: &str) -> Result<(), String> {
    let path = config_path(data);
    let written = if path.exists() {
        crate::configuration_file::replace(&path, text)
    } else {
        std::fs::write(&path, text).map_err(anyhow::Error::from)
    };
    written.map_err(|e| format!("the settings could not be saved: {e:#}"))
}

/// What zeesm said when it refused an operation, or when one ended without succeeding: its
/// error code, the code of what left an unresolved operation so (`cause`), and its message.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Refusal {
    pub code: Option<String>,
    pub cause: Option<String>,
    pub message: String,
}

impl Refusal {
    /// zeesm's refusal to admit an operation.
    pub(crate) fn refused(code: &str, message: &str) -> Self {
        Self {
            code: Some(code.to_owned()),
            cause: None,
            message: message.to_owned(),
        }
    }
    /// Why an operation's final record did not succeed.
    fn of(record: &Value) -> Self {
        let error = &record["error"];
        let text = |key: &str| error[key].as_str().map(str::to_owned);
        Self {
            code: text("code"),
            cause: text("cause"),
            message: text("message").or_else(|| text("code")).unwrap_or_else(|| {
                match record["status"].as_str() {
                    Some("cancelled") => "It was stopped.".to_owned(),
                    _ => "The radio did not complete the step.".to_owned(),
                }
            }),
        }
    }
    /// Whether zeesm gave this code, or the operation was left unresolved by it.
    fn is(&self, code: &str) -> bool {
        self.code.as_deref() == Some(code) || self.cause.as_deref() == Some(code)
    }
}

impl From<&str> for Refusal {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

impl From<String> for Refusal {
    fn from(message: String) -> Self {
        Self {
            code: None,
            cause: None,
            message,
        }
    }
}

impl From<Refusal> for String {
    fn from(refusal: Refusal) -> Self {
        refusal.message
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// A radio as the set-up connects to it: zeesm's driver, the transport, and a serial port's
/// speed and flow control.
type Radio = (String, String, Option<(u32, &'static str)>);

/// What a conversation needs of the module.
pub struct Context {
    pub data: PathBuf,
    pub notifier: Notifier,
    pub module: mpsc::Sender<Internal>,
}

impl Context {
    pub(super) async fn ask<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<T>) -> Internal,
    ) -> Option<T> {
        let (tx, rx) = oneshot::channel();
        self.module.send(make(tx)).await.ok()?;
        rx.await.ok()
    }
    /// The application, whose radio checks a radio search takes turns with.
    pub(super) async fn app(&self) -> Option<crate::app::App> {
        self.ask(|reply| Internal::App { reply }).await.flatten()
    }
    pub(super) async fn config(&self) -> Option<Config> {
        self.ask(|reply| Internal::Config { reply })
            .await
            .map(|c| *c)
    }
    /// The networks that were set up, as `health` lists them.
    pub(super) async fn networks(&self) -> Option<Vec<Listed>> {
        self.ask(|reply| Internal::Networks { reply }).await
    }
    /// Changes the networks' settings as zeesm's web UI does: one `configuration.networks.set`
    /// at the configuration's current revision, which zeesm applies to the running application
    /// and writes into `zeesm.toml`. `change` edits the networks; coordinators stay as they are.
    async fn set_networks(
        &self,
        change: impl FnOnce(&mut Vec<crate::config::NetworkConfig>) -> Result<(), String>,
    ) -> Result<(), Refusal> {
        let current = self
            .ask(|reply| Internal::Configuration { reply })
            .await
            .unwrap_or_else(|| Err("the module is stopping".into()))?;
        let settings = &current["configuration"];
        let read = |e: serde_json::Error| format!("zeesm's settings could not be read: {e}");
        // A list the settings leave out is empty.
        let list = |key: &str| match &settings[key] {
            Value::Null => json!([]),
            list => list.clone(),
        };
        let mut networks: Vec<crate::config::NetworkConfig> =
            serde_json::from_value(list("networks")).map_err(read)?;
        let coordinators: Vec<crate::config::CoordinatorConfig> =
            serde_json::from_value(list("coordinators")).map_err(read)?;
        change(&mut networks)?;
        let batch = crate::network_configuration::Batch {
            networks,
            coordinators,
            host_stack: None,
        };
        let mut request = operation_request(
            ("service", "daemon".into()),
            "configuration.networks.set",
            json!({"settings": batch}),
            60_000,
        );
        request.expected_revision = current["revision"].as_str().map(str::to_owned);
        let done = self
            .ask(|reply| Internal::Run {
                request: Box::new(request),
                started: None,
                reply,
            })
            .await
            .unwrap_or_else(|| Err("the module is stopping".into()))?;
        if done["status"] != "succeeded" {
            return Err(Refusal::of(&done));
        }
        self.ask(|reply| Internal::Reload { reply })
            .await
            .ok_or_else(|| "the module is stopping".into())
    }
    /// Removes a network from zeesm as its `network.remove` does: its settings and records,
    /// and with them a creation or restore it left unfinished. The radio is not contacted.
    async fn remove(&self, network: Uuid) -> Result<(), Refusal> {
        self.complete(network, "network.remove", json!({}), 60_000)
            .await?;
        self.ask(|reply| Internal::Reload { reply })
            .await
            .ok_or_else(|| "the module is stopping".into())
    }
    pub(super) async fn query(
        &self,
        collection: &'static str,
        id: String,
    ) -> Result<Value, String> {
        self.lookup(collection, id).await.map_err(String::from)
    }
    /// Reads one record, with zeesm's error code when it cannot be read.
    async fn lookup(&self, collection: &'static str, id: String) -> Result<Value, Refusal> {
        self.ask(|reply| Internal::Query {
            collection,
            id,
            reply,
        })
        .await
        .unwrap_or_else(|| Err("the module is stopping".into()))
    }
    /// Runs one operation on the network to its end and gives its final record, whatever its
    /// status.
    pub(super) async fn run_record(
        &self,
        network: Uuid,
        action: &str,
        arguments: Value,
        timeout_ms: u64,
    ) -> Result<Value, Refusal> {
        let record = self.query("networks", network.to_string()).await?;
        let mut request = operation_request(
            ("network", network.to_string()),
            action,
            arguments,
            timeout_ms,
        );
        request.expected_revision = record["revision"].as_str().map(str::to_owned);
        self.ask(|reply| Internal::Run {
            request: Box::new(request),
            started: None,
            reply,
        })
        .await
        .unwrap_or_else(|| Err("the module is stopping".into()))
    }
    /// Runs one operation on the network to its end; zeesm's refusal, or why it did not
    /// succeed.
    async fn complete(
        &self,
        network: Uuid,
        action: &str,
        arguments: Value,
        timeout_ms: u64,
    ) -> Result<Value, Refusal> {
        let done = self
            .run_record(network, action, arguments, timeout_ms)
            .await?;
        if done["status"] == "succeeded" {
            Ok(done)
        } else {
            Err(Refusal::of(&done))
        }
    }
    /// Reads every item of a collection (`topology` of a network ...), at most
    /// [`super::manage::MAX_LIST`].
    pub(super) async fn list(
        &self,
        collection: &'static str,
        id: Option<String>,
    ) -> Result<Vec<Value>, String> {
        self.ask(|reply| Internal::List {
            collection,
            id,
            reply,
        })
        .await
        .unwrap_or_else(|| Err("the module is stopping".into()))
    }
    /// Runs one operation on the network to its end; a failure is its message.
    pub(super) async fn run(
        &self,
        network: Uuid,
        action: &str,
        arguments: Value,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        self.complete(network, action, arguments, timeout_ms)
            .await
            .map_err(String::from)
    }
}

pub(super) type Input = (Map<String, Value>, Reply<SetupStep>);

/// An open conversation.
pub struct Handle {
    flow_id: String,
    /// The conversation's title, as `hello` names it.
    title: &'static str,
    /// The network HomeSM started it for; without one it may act on any.
    network: Option<Uuid>,
    inputs: mpsc::Sender<Input>,
    finished: Arc<AtomicBool>,
    waiting: Arc<AtomicBool>,
    /// When the core last sent it an answer or asked for its step, or it started.
    heard: Arc<Mutex<std::time::Instant>>,
    task: tokio::task::JoinHandle<()>,
}

/// A working conversation the core has not asked about for this long was given up: a new one
/// takes its place.
pub const ABANDONED: std::time::Duration = std::time::Duration::from_secs(120);

impl Handle {
    pub fn flow_id(&self) -> &str {
        &self.flow_id
    }
    pub fn title(&self) -> &'static str {
        self.title
    }
    /// The network HomeSM started it for, if any.
    pub fn network(&self) -> Option<Uuid> {
        self.network
    }
    /// Whether nobody asked about it for [`ABANDONED`].
    pub fn abandoned(&self) -> bool {
        self.heard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
            >= ABANDONED
    }
    pub fn finished(&self) -> bool {
        self.finished.load(Ordering::Relaxed)
    }
    /// The conversation waits for the person's answer, with no work of its own under way: a
    /// new conversation may take its place.
    pub fn waiting(&self) -> bool {
        self.waiting.load(Ordering::Relaxed)
    }
    pub async fn step(&self, input: Map<String, Value>, reply: Reply<SetupStep>) {
        *self.heard.lock().unwrap_or_else(|e| e.into_inner()) = std::time::Instant::now();
        if let Err(mpsc::error::SendError((_, reply))) = self.inputs.send((input, reply)).await {
            let _ = reply.send(Err(RpcError::new(
                code::INVALID_PARAMS,
                "the set-up conversation has ended",
            )));
        }
    }
    pub fn abort(self) {
        self.task.abort();
    }
}

/// Starts conversation `flow`, for `network` when HomeSM started it for one of the module's
/// networks and for `device` when it started it for one device; its first step answers
/// `reply`.
pub fn start(
    flow: &str,
    ctx: Context,
    network: Option<Uuid>,
    device: Option<String>,
    reply: Reply<SetupStep>,
) -> Result<Handle, ()> {
    let Some((flow, title)) = FLOWS
        .iter()
        .find(|(id, _, _)| *id == flow)
        .map(|(id, title, _)| (*id, *title))
    else {
        let _ = reply.send(Err(RpcError::new(
            code::INVALID_PARAMS,
            format!("no set-up conversation {flow}"),
        )));
        return Err(());
    };
    let flow_id = format!("f_{}", homesm_base::ids::random(10));
    let (inputs, rx) = mpsc::channel(2);
    let finished = Arc::new(AtomicBool::new(false));
    let waiting = Arc::new(AtomicBool::new(false));
    let conversation = Conversation {
        ctx,
        flow,
        network,
        device,
        flow_id: flow_id.clone(),
        inputs: rx,
        finished: finished.clone(),
        waiting: waiting.clone(),
        search: None,
    };
    let task = match flow {
        NETWORK_FLOW => tokio::spawn(conversation.network(reply)),
        INSTALL_CODE_FLOW => tokio::spawn(conversation.install_code(reply)),
        RADIO_FLOW => tokio::spawn(conversation.replace(reply)),
        manage::TOUCHLINK_FLOW => tokio::spawn(conversation.touchlink(reply)),
        manage::CHANNEL_FLOW => tokio::spawn(conversation.channel(reply)),
        manage::GROUPS_FLOW => tokio::spawn(conversation.groups(reply)),
        manage::SCENES_FLOW => tokio::spawn(conversation.scenes(reply)),
        manage::BINDINGS_FLOW => tokio::spawn(conversation.bindings(reply)),
        manage::CHECKUP_FLOW => tokio::spawn(conversation.checkup(reply)),
        super::reconnect::RECONNECT_FLOW => tokio::spawn(conversation.reconnect(reply)),
        _ => tokio::spawn(conversation.map(reply)),
    };
    Ok(Handle {
        flow_id,
        title,
        network,
        inputs,
        finished,
        waiting,
        heard: Arc::new(Mutex::new(std::time::Instant::now())),
        task,
    })
}

/// How the radio is reached, and the settings the radio's form starts from: a finding's, or
/// none for a radio set up by hand.
#[derive(Clone, Debug, PartialEq)]
enum Pick {
    Serial {
        port: String,
        backend: Option<&'static str>,
        baud: u32,
        flow: &'static str,
    },
    Network {
        address: String,
        port: u16,
        backend: Option<&'static str>,
    },
}

impl Pick {
    fn serial() -> Self {
        Pick::Serial {
            port: String::new(),
            backend: None,
            baud: 115200,
            flow: "none",
        }
    }
    fn network() -> Self {
        Pick::Network {
            address: String::new(),
            port: NETWORK_PORT,
            backend: None,
        }
    }
    fn of(row: &Row) -> Self {
        let settings = &row.settings;
        match &row.place {
            Place::Serial(port) => Pick::Serial {
                port: port.clone(),
                backend: settings.backend,
                baud: settings.baud,
                flow: settings.flow,
            },
            Place::Network { host, port } => Pick::Network {
                address: host.clone(),
                port: *port,
                backend: settings.backend,
            },
        }
    }
    /// The settings the set-up tried, for the radio's settings form to start from.
    fn tried((backend, transport, serial): &Radio) -> Self {
        let backend = protocol_backend(backend);
        match Place::of(transport) {
            Some(Place::Network { host, port }) => Pick::Network {
                address: host,
                port,
                backend,
            },
            _ => Pick::Serial {
                port: place(transport).to_owned(),
                backend,
                baud: serial.map_or(115_200, |(baud, _)| baud),
                flow: serial.map_or("none", |(_, flow)| flow),
            },
        }
    }
    /// The answers the radio's settings form would give, filled as it is.
    fn answers(&self) -> Map<String, Value> {
        let mut answers = Map::new();
        let mut answer = |key: &str, value: Value| {
            answers.insert(key.to_owned(), value);
        };
        match self {
            Pick::Serial {
                port,
                backend,
                baud,
                flow,
            } => {
                answer("port", json!(port));
                answer("protocol", json!(protocol_label(*backend)));
                if SPEEDS.contains(baud) {
                    answer("speed", json!(baud.to_string()));
                } else {
                    answer("speed", json!(OTHER_SPEED));
                    answer("other_speed", json!(baud));
                }
                answer("flow_control", json!(flow));
            }
            Pick::Network {
                address,
                port,
                backend,
            } => {
                answer("address", json!(address));
                answer("port", json!(port));
                answer("protocol", json!(protocol_label(*backend)));
            }
        }
        answers
    }
}

/// The radio, unless another network of the module uses it.
fn free(used: &[Used], radio: Radio) -> Result<Radio, String> {
    match used
        .iter()
        .find(|u| !u.own && search::same_radio(&u.transport, &radio.1))
    {
        Some(u) => Err(format!(
            "This radio is used by {}: choose another radio.",
            u.network
        )),
        None => Ok(radio),
    }
}

/// The protocols this build can set up a network on.
fn protocols() -> impl Iterator<Item = (&'static str, &'static str)> {
    PROTOCOLS
        .into_iter()
        .filter(|(backend, _)| crate::formation::attach_supported(backend))
}

/// The driver of a protocol, by its name or the driver's own id.
fn protocol_backend(value: &str) -> Option<&'static str> {
    protocols()
        .find(|(backend, name)| *name == value || *backend == value)
        .map(|(backend, _)| backend)
}

fn protocol_label(backend: Option<&str>) -> &'static str {
    protocols()
        .find(|(b, _)| Some(*b) == backend)
        .or_else(|| protocols().next())
        .map_or("", |(_, name)| name)
}

/// The settings form for a radio: a serial port's protocol, speed and flow control, or a
/// network coordinator's address, port and protocol.
fn radio_form(pick: &Pick) -> Value {
    let protocols: Vec<&str> = protocols().map(|(_, name)| name).collect();
    match pick {
        Pick::Serial {
            port,
            backend,
            baud,
            flow,
        } => {
            let flow = FLOW_CONTROL
                .iter()
                .find(|(id, _)| id == flow)
                .map_or(FLOW_CONTROL[0].1, |(_, name)| *name);
            let mut speeds: Vec<String> = SPEEDS.iter().map(u32::to_string).collect();
            speeds.push(OTHER_SPEED.into());
            let (speed, other) = if SPEEDS.contains(baud) {
                (baud.to_string(), None)
            } else {
                (OTHER_SPEED.to_owned(), Some(*baud))
            };
            let typed: Vec<String> = BAUDS
                .iter()
                .filter(|b| !SPEEDS.contains(b))
                .map(u32::to_string)
                .collect();
            let mut other_speed = json!({"type": "integer", "title": "Another speed (baud)", "minimum": 9600, "maximum": 2000000,
                "description": format!("Only with \"{OTHER_SPEED}\": {}.", typed.join(", "))});
            if let Some(other) = other {
                other_speed["default"] = json!(other);
            }
            json!({
                "type": "object",
                "required": ["port", "protocol", "speed", "flow_control"],
                "order": ["port", "protocol", "speed", "other_speed", "flow_control"],
                "properties": {
                    "port": {"type": "string", "title": "Serial port", "minLength": 1, "maxLength": 200, "default": port},
                    "protocol": {"type": "string", "title": "Protocol", "enum": protocols, "default": protocol_label(*backend)},
                    "speed": {"type": "string", "title": "Speed (baud)", "enum": speeds, "default": speed,
                        "description": "Z-Stack radios use 115200; EmberZNet radios 115200 or 460800."},
                    "other_speed": other_speed,
                    "flow_control": {"type": "string", "title": "Flow control", "enum": FLOW_CONTROL.map(|f| f.1), "default": flow,
                        "description": "Software flow control needs EmberZNet or XBee."}
                }
            })
        }
        Pick::Network {
            address,
            port,
            backend,
        } => json!({
            "type": "object",
            "required": ["address", "port", "protocol"],
            "order": ["address", "port", "protocol"],
            "properties": {
                "address": {"type": "string", "title": "Address", "minLength": 2, "maxLength": 100, "default": address,
                    "description": "The coordinator's IP address or host name, such as 192.168.1.40."},
                "port": {"type": "integer", "title": "Port", "minimum": 1, "maximum": 65535, "default": port},
                "protocol": {"type": "string", "title": "Protocol", "enum": protocols, "default": protocol_label(*backend)}
            }
        }),
    }
}

/// The step that lists what the search found, to choose from: each radio with what it is, the
/// firmware that answered with its Zigbee generation, and its verdict as a status. Each choice
/// names the radio's port or address and what answered.
fn radio_step(search: &Search, note: Option<&str>) -> Step {
    let mut table = Table::new(vec![
        Column::new("radio", "Radio"),
        Column::new("what", "What it is"),
        Column::new("firmware", "Firmware"),
        Column::new("found", "Result").key("result"),
    ]);
    let mut choices = vec![];
    let mut sweeps = vec![];
    let mut leaves = vec![];
    for (index, row) in search.rows().iter().enumerate() {
        let status = match row.mark {
            Mark::Good => CellStatus::Ok,
            Mark::Warning => CellStatus::Warning,
            Mark::Failed => CellStatus::Failed,
        };
        let mut cells = vec![
            ("radio", Cell::text(&row.title)),
            ("found", Cell::status(status, Some(row.found.clone()))),
        ];
        if let Some(what) = &row.what {
            cells.push(("what", Cell::text(what)));
        }
        let firmware = match (&row.firmware, &row.zigbee) {
            (Some(firmware), Some(zigbee)) => Some(format!("{firmware}, {zigbee}")),
            (firmware, zigbee) => firmware.clone().or_else(|| zigbee.clone()),
        };
        if let Some(firmware) = firmware {
            cells.push(("firmware", Cell::text(firmware)));
        }
        table.push(cells);
        if row.offered {
            let what = row
                .what
                .as_deref()
                .map(|w| format!(", {w}"))
                .unwrap_or_default();
            choices.push(
                Choice::new(format!("found:{index}"), row.title.clone()).text(format!(
                    "{}{what}: {}",
                    row.place.text(),
                    row.found
                )),
            );
        }
        if row.leavable().is_some() {
            leaves.push(
                Choice::new(format!("leave:{index}"), format!("Leave {} out", row.title)).text(
                    format!(
                        "HomeSM does not ask {} when it searches; you can ask it again from this list.",
                        row.place.text()
                    ),
                ),
            );
        }
        if row.left_out {
            leaves.push(
                Choice::new(
                    format!("include:{index}"),
                    format!("Ask {} again", row.title),
                )
                .text("HomeSM searches again and reads it."),
            );
        }
        if let Some(transport) = &row.sweep {
            sweeps.push(
                Choice::new(
                    format!("sweep:{index}"),
                    format!("Ask {} at every speed", row.title),
                )
                .text(format!(
                    "It did not answer at once: HomeSM asks it each protocol it may run at every speed and flow control, then its text console. This takes up to {} minute(s); you can stop it.",
                    search::sweep_minutes(search, transport)
                )),
            );
        }
    }
    let found = choices.len();
    choices.extend(sweeps);
    choices.extend(leaves);
    choices.push(choice("search", "Search again", None));
    if search.unknown_unread() > 0 {
        choices.push(choice(
            "search_all",
            "Also read the firmware of USB devices of unknown kind",
            Some("A device that is no coordinator, such as a development board, receives the requests too."),
        ));
    }
    choices.push(choice(
        "address",
        "A network coordinator at an address",
        Some("HomeSM reads its information page and its radios' firmware."),
    ));
    choices.push(choice(
        "serial",
        "Set up a serial port by hand",
        Some("Type the port, then choose the protocol and speed."),
    ));
    choices.push(choice(
        "network",
        "Set up a network coordinator by hand",
        Some("An SLZB or other coordinator reached over the network by its address."),
    ));
    let places = match search.report.board {
        Some(board) => format!("network coordinators, USB adapters and the radios of this {board}"),
        None => "network coordinators and USB adapters".into(),
    };
    let mut text = format!(
        "HomeSM searched for {} s: {places}. It read the firmware of {} radio(s) without changing anything, each at the protocol and speed it most likely runs.",
        search.elapsed.as_secs().max(1),
        search.read(),
    );
    if found == 0 {
        text.push_str(" Nothing was found to choose: set the radio up by hand, or search again.");
    }
    if let Some(note) = note {
        text = format!("{note} {text}");
    }
    Step::choice("Choose the Zigbee radio", Some(text), choices).with_table(table)
}

/// What an answer to the radio list asks to look for again.
#[derive(Clone, Debug, PartialEq)]
enum Again {
    /// A new search.
    New,
    /// The firmware of the USB devices of unknown kind the last search found.
    Unknown,
    /// The serial radio at this transport, at every speed and flow control.
    Sweep(String),
}

/// The progress of a radio asked at every speed: step x of y and what it asks now.
fn sweep_progress(title: &str, update: &radio_sweep::Update) -> Option<Step> {
    update
        .readings
        .iter()
        .find_map(|reading| match &reading.state {
            radio_sweep::State::Checking {
                step: Some(step),
                number: Some(number),
                steps: Some(steps),
            } => {
                let flow = match step.flow {
                    "hardware" => ", hardware flow control",
                    "software" => ", software flow control",
                    _ => "",
                };
                let asking = if step.backend.is_empty() {
                    "its text console".to_owned()
                } else {
                    format!(
                        "{} at {} baud{flow}",
                        search::protocol_name(step.backend),
                        step.baud
                    )
                };
                let mut shown = Step::progress(
                    title,
                    Some(format!(
                        "Step {number} of {steps}: {asking}. Answer \"Stop\" to stop."
                    )),
                    (*number as f64 - 1.0) / (*steps).max(1) as f64 * 100.0,
                );
                shown.choices = Some(vec![choice("stop", "Stop", None)]);
                Some(shown)
            }
            _ => None,
        })
}

/// What the conversation is doing to a network.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Purpose {
    /// A network on a radio for the first time, beside the networks there are.
    New,
    /// That network, its radio reached another way (a new port or address).
    Reach(Uuid),
}

/// The step that asks which network a conversation is for.
fn which_step(networks: &[&Listed], text: &str) -> Step {
    let choices = networks
        .iter()
        .map(|n| {
            let channel = n.record["channel"]
                .as_u64()
                .map(|c| format!(", channel {c}"))
                .unwrap_or_default();
            let state = super::network_state(&n.record).1;
            let text = format!(
                "{}{channel}, {} device(s){}",
                n.radio,
                n.devices,
                state.map(|s| format!(". {s}")).unwrap_or_default()
            );
            Choice::new(format!("network:{}", n.id), n.title.clone()).text(Some(text))
        })
        .collect();
    Step::choice("Which Zigbee network?", Some(text.to_owned()), choices)
}

/// The radios of the networks, as the radio search lists them, with the firmware each network
/// runs on its radio: the one of `own` is its own.
fn used_radios(networks: &[Listed], own: Option<Uuid>) -> Vec<Used> {
    networks
        .iter()
        .map(|n| Used {
            transport: n.transport.clone(),
            radio: n.radio.clone(),
            network: format!("the {}", n.title),
            own: Some(n.id) == own,
            firmware: n.record["firmware_version"]
                .as_str()
                .or(n.record["firmware"].as_str())
                .map(str::to_owned),
            zigbee: search::generation(
                n.record["zigbee_version"].as_str(),
                n.record["zigbee4_keys"].as_str(),
            ),
        })
        .collect()
}

/// Whether the network's radio holds no network while its checkpoint could go onto it: a new
/// machine, a replaced radio, or a backup restored. A checkpoint taken while the network ran
/// restores too: the person states that the old radio is off, and zeesm raises its counters by
/// the time since the capture.
fn blank(record: &Value) -> bool {
    let checkpoint = &record["blank_radio"]["checkpoint"];
    checkpoint["available"] == true || checkpoint["reason"] == "checkpoint_stale"
}

/// The port or address a transport names, as people read it.
fn place(transport: &str) -> &str {
    transport.split_once(':').map_or(transport, |(_, p)| p)
}

pub(super) struct Conversation {
    pub(super) ctx: Context,
    /// The conversation's id among the module's conversations (`network`, `channel`, ...).
    flow: &'static str,
    /// The network HomeSM started it for.
    network: Option<Uuid>,
    /// The device HomeSM started it for, by its id within the module.
    pub(super) device: Option<String>,
    flow_id: String,
    pub(super) inputs: mpsc::Receiver<Input>,
    finished: Arc<AtomicBool>,
    /// Set while the conversation waits for an answer.
    waiting: Arc<AtomicBool>,
    /// The last radio search, whose findings the radio's choice step lists.
    search: Option<Search>,
}

impl Drop for Conversation {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Relaxed);
        let _ = self.ctx.module.try_send(Internal::SetupEnded);
    }
}

pub(super) fn choice(id: &str, title: &str, text: Option<&str>) -> Choice {
    Choice::new(id, title).text(text)
}

/// The id a choice step was answered with.
pub(super) fn chosen(input: &Map<String, Value>) -> Option<String> {
    input
        .get("choice")
        .or_else(|| input.get("id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// A progress step whose work has no measure: HomeSM shows it as working, not at 0 %.
pub(super) fn working(title: &str, text: &str) -> Step {
    let mut step = Step::progress(title, Some(text.into()), 0.0);
    step.progress = None;
    step
}

impl Conversation {
    pub(super) fn step(&self, step: Step) -> SetupStep {
        SetupStep::new(self.flow_id.clone(), step)
    }

    /// The next answer, or `None` when nobody answered for half an hour, the module stops, or
    /// the person left the conversation: `{"cancel": true}` ends it at any step, answered with
    /// `done`.
    pub(super) async fn next(&mut self) -> Option<Input> {
        self.waiting.store(true, Ordering::Relaxed);
        let input = tokio::time::timeout(IDLE, self.inputs.recv())
            .await
            .ok()
            .flatten();
        self.waiting.store(false, Ordering::Relaxed);
        let (input, reply) = input?;
        if input.get("cancel").and_then(Value::as_bool) == Some(true) {
            let _ = reply.send(Ok(self.step(Step::done("Stopped", None))));
            return None;
        }
        Some((input, reply))
    }

    /// Answers with `step` and waits for the answer to it.
    pub(super) async fn ask(&mut self, reply: Reply<SetupStep>, step: Step) -> Option<Input> {
        let _ = reply.send(Ok(self.step(step)));
        self.next().await
    }

    /// Runs `work` while `progress` shows (the answer to `reply`, or `setup.updated` without
    /// one), answering every answer that comes meanwhile at once with the progress step as it
    /// is now: the core's poll is never left waiting. The answer
    /// `{"cancel": true}` or the choice `stop` sets `stop`, which ends the work at once. Each of
    /// `updates` may change the progress step (`describe`), which is then sent as
    /// `setup.updated`. `None` when the module stops.
    pub(super) async fn working<T>(
        &mut self,
        reply: Option<Reply<SetupStep>>,
        progress: Step,
        work: impl std::future::Future<Output = T>,
        stop: &watch::Sender<bool>,
        mut updates: Option<mpsc::Receiver<radio_sweep::Update>>,
        describe: impl Fn(&radio_sweep::Update) -> Option<Step>,
    ) -> Option<T> {
        let mut current = progress;
        self.close(reply, current.clone());
        tokio::pin!(work);
        loop {
            tokio::select! {
                done = &mut work => return Some(done),
                update = async {
                    match updates.as_mut() {
                        Some(updates) => updates.recv().await,
                        None => std::future::pending().await,
                    }
                } => match update {
                    Some(update) => {
                        if !*stop.borrow()
                            && let Some(step) = describe(&update)
                        {
                            current = step;
                            self.later(current.clone());
                        }
                    }
                    None => updates = None,
                },
                input = self.inputs.recv() => {
                    let (input, answer) = input?;
                    let stopping = input.get("cancel").and_then(Value::as_bool) == Some(true)
                        || chosen(&input).as_deref() == Some("stop");
                    if stopping && !*stop.borrow() {
                        let _ = stop.send(true);
                        current = working(&current.title, "Stopping; the radios are let go.");
                    }
                    let _ = answer.send(Ok(self.step(current.clone())));
                }
            }
        }
    }

    /// Shows a progress step now; what follows the work is sent as `setup.updated`.
    pub(super) fn progress(&self, reply: Reply<SetupStep>, title: &str, text: &str) {
        let _ = reply.send(Ok(self.step(working(title, text))));
    }

    pub(super) fn later(&self, step: Step) {
        self.ctx.notifier.setup_updated(self.step(step));
    }

    /// The network this conversation acts on: the one HomeSM started it for, the only one it
    /// applies to, or the one the person chooses ("Which Zigbee network?"); with the reply for
    /// the conversation's first step. Without a network it ends, saying so.
    pub(super) async fn network_of(
        &mut self,
        reply: Reply<SetupStep>,
    ) -> Option<(Uuid, Reply<SetupStep>)> {
        let networks = self.ctx.networks().await?;
        if let Some(id) = self.network {
            if networks.iter().any(|n| n.id == id) {
                return Some((id, reply));
            }
            let _ = reply.send(Ok(
                self.step(Step::done("This Zigbee network is no longer set up", None))
            ));
            return None;
        }
        if networks.is_empty() {
            let _ = reply.send(Ok(self.step(Step::done(
                "No Zigbee network is set up yet",
                Some("Start \"Set up the Zigbee network\" first.".into()),
            ))));
            return None;
        }
        // The networks the conversation applies to; where it applies to none, each network's
        // own step says why.
        let applying: Vec<&Listed> = networks
            .iter()
            .filter(|n| applying(&n.record).contains(&self.flow))
            .collect();
        let candidates = if applying.is_empty() {
            networks.iter().collect()
        } else {
            applying
        };
        if let [one] = candidates.as_slice() {
            return Some((one.id, reply));
        }
        let text = format!(
            "This module runs {} Zigbee networks, one on each radio; this works on one of them.",
            networks.len()
        );
        self.which(reply, &candidates, &text).await
    }

    /// Asks which of `networks` the conversation is for, until one of them is chosen.
    async fn which(
        &mut self,
        mut reply: Reply<SetupStep>,
        networks: &[&Listed],
        text: &str,
    ) -> Option<(Uuid, Reply<SetupStep>)> {
        let step = which_step(networks, text);
        loop {
            let (input, next) = self.ask(reply, step.clone()).await?;
            let picked = chosen(&input)
                .and_then(|c| c.strip_prefix("network:")?.parse::<Uuid>().ok())
                .filter(|id| networks.iter().any(|n| n.id == *id));
            if let Some(id) = picked {
                return Some((id, next));
            }
            reply = next;
        }
    }

    // -------------------------------------------------------------- the network

    async fn network(mut self, reply: Reply<SetupStep>) {
        let Some(networks) = self.ctx.networks().await else {
            return;
        };
        // A network the set-up began on a radio and did not finish comes first: zeesm keeps
        // that radio's settings, and reads nothing from it, until it is finished or dropped.
        if self.network.is_none() {
            match self.unfinished().await {
                Ok(Some(unfinished)) => {
                    let used = used_radios(&networks, None);
                    self.set_up(
                        Turn::Unfinished(unfinished, Some(reply)),
                        Purpose::New,
                        &used,
                    )
                    .await;
                    return;
                }
                Ok(None) => {}
                Err(problem) => {
                    let _ = reply.send(Ok(self.step(Step::error(
                        "The Zigbee networks cannot be read now",
                        Some(problem),
                    ))));
                    return;
                }
            }
        }
        // The networks set up already, or the one HomeSM started the conversation for: reach a
        // radio another way, restore a checkpoint onto a blank one, add another network, or
        // leave them.
        let concerned: Vec<&Listed> = networks
            .iter()
            .filter(|n| self.network.is_none_or(|id| id == n.id))
            .collect();
        let mut purpose = Purpose::New;
        let mut reply = reply;
        if !concerned.is_empty() {
            let blanks: Vec<&Listed> = concerned
                .iter()
                .copied()
                .filter(|n| blank(&n.record))
                .collect();
            tracing::debug!(
                networks = concerned.len(),
                blank = blanks.len(),
                "set-up found the networks"
            );
            let lines: Vec<String> = concerned
                .iter()
                .map(|n| {
                    let channel = n.record["channel"].as_u64().unwrap_or_default();
                    let at = place(&n.transport);
                    if blank(&n.record) {
                        format!(
                            "The {} ran on channel {channel}; the radio at {at} is blank.",
                            n.title
                        )
                    } else {
                        format!(
                            "The {} runs on channel {channel}, on the radio at {at}.",
                            n.title
                        )
                    }
                })
                .collect();
            let title = match concerned.as_slice() {
                [one] if blank(&one.record) => "The radio holds no network",
                [_] => "The Zigbee network is set up",
                _ => "The Zigbee networks are set up",
            };
            let mut choices = Vec::new();
            if !blanks.is_empty() {
                choices.push(choice(
                    "restore_checkpoint",
                    "Restore the network onto its radio",
                    Some("From the network's last checkpoint: devices stay paired."),
                ));
            }
            choices.push(choice(
                "add",
                "Add another Zigbee network",
                Some("On another radio: make a new network, take one over, or restore one from a backup. The networks set up already stay as they are."),
            ));
            choices.push(choice(
                "reach",
                "Reach the radio another way",
                Some("The radio moved to another port, or the coordinator has a new address. Devices stay paired."),
            ));
            choices.push(choice("keep", "Leave it as it is", None));
            let _ = reply.send(Ok(self.step(Step::choice(
                title,
                Some(lines.join(" ")),
                choices,
            ))));
            let Some((input, next)) = self.next().await else {
                return;
            };
            match chosen(&input).as_deref() {
                Some("add") => reply = next,
                Some("reach") => {
                    let Some((id, next)) = self
                        .one_of(next, &concerned, "Which network's radio moved?")
                        .await
                    else {
                        return;
                    };
                    purpose = Purpose::Reach(id);
                    reply = next;
                }
                Some("restore_checkpoint") if !blanks.is_empty() => {
                    let Some((id, next)) = self
                        .one_of(
                            next,
                            &blanks,
                            "Which network should go onto its blank radio?",
                        )
                        .await
                    else {
                        return;
                    };
                    self.restore_checkpoint(id, next).await;
                    return;
                }
                _ => {
                    let _ = next.send(Ok(self.step(Step::done("Nothing was changed", None))));
                    return;
                }
            }
        }
        // The radios the networks use are listed, not offered; reaching a network's radio
        // another way, its own stays offered.
        let used = used_radios(
            &networks,
            match purpose {
                Purpose::Reach(id) => Some(id),
                Purpose::New => None,
            },
        );
        self.set_up(Turn::Choose(Some(reply)), purpose, &used).await;
    }

    /// The radio's part of the network set-up, from `turn` to its end: the radio chosen, its
    /// settings asked where the search did not identify them, the connection, and what the
    /// radio runs; what stops it on the way says so with the ways on.
    async fn set_up(&mut self, mut turn: Turn, purpose: Purpose, used: &[Used]) {
        loop {
            turn = match turn {
                Turn::End => return,
                Turn::Choose(reply) => match self.choose(reply, used).await {
                    None => Turn::End,
                    // The reading identified the radio: HomeSM connects with what answered.
                    Some((_, Some(radio), next)) => Turn::Connect(radio, None, Some(next)),
                    Some((pick, None, next)) => Turn::Form(pick, next),
                },
                Turn::Form(pick, reply) => self.radio_settings(pick, reply, used).await,
                Turn::Connect(radio, fresh, reply) => {
                    self.connecting(radio, fresh, reply, purpose).await
                }
                Turn::Unfinished(unfinished, reply) => {
                    self.unfinished_step(unfinished, reply).await
                }
                Turn::Problem(problem, radio, reply) => {
                    self.problem_step(problem, radio, reply).await
                }
            }
        }
    }

    /// The radio's settings form, filled from `pick`.
    async fn radio_settings(&mut self, pick: Pick, reply: Reply<SetupStep>, used: &[Used]) -> Turn {
        let text = match pick {
            Pick::Serial { .. } => {
                "Check the port, the protocol its firmware speaks, its speed and its flow control."
            }
            Pick::Network { .. } => {
                "The coordinator must run in Zigbee coordinator mode, with its radio served on the network."
            }
        };
        let form = Step::form("The radio's settings", Some(text.into()), radio_form(&pick));
        let Some((input, next)) = self.ask(reply, form).await else {
            return Turn::End;
        };
        // Another network's radio takes no second network.
        match Self::radio(&pick, &input)
            .await
            .and_then(|radio| free(used, radio))
        {
            Ok(radio) => Turn::Connect(radio, None, Some(next)),
            Err(message) => {
                let error = Step::error("These settings do not work", Some(message));
                match self.ask(next, error).await {
                    Some((_, back)) => Turn::Choose(Some(back)),
                    None => Turn::End,
                }
            }
        }
    }

    /// Connects to the radio and asks what it should run. `fresh` is the unfinished network
    /// the person chose to start afresh on this radio: on a blank radio, or over the network
    /// that one left on it, the new network is made at once; anything else on the radio is
    /// the person's to decide.
    async fn connecting(
        &mut self,
        radio: Radio,
        fresh: Option<Unfinished>,
        reply: Option<Reply<SetupStep>>,
        purpose: Purpose,
    ) -> Turn {
        self.close(
            reply,
            working("Connecting to the radio", "This takes a few seconds."),
        );
        match self.connect(radio.clone(), purpose).await {
            Ok(Some(found)) => match fresh {
                Some(unfinished) if !found.holds.is_object() || unfinished.left(&found.holds) => {
                    let erase = found.holds.is_object();
                    self.new_network(found, &radio, erase, None).await
                }
                _ => self.plan(found, &radio).await,
            },
            Ok(None) => Turn::End,
            Err(Stop::Unfinished(unfinished)) => Turn::Unfinished(*unfinished, None),
            Err(Stop::Problem(problem)) => Turn::Problem(problem, radio, None),
        }
    }

    /// What stopped the set-up on the radio, with the ways on: the radio's settings (filled
    /// with what was tried), the same again, or another radio.
    async fn problem_step(
        &mut self,
        problem: Problem,
        radio: Radio,
        mut reply: Option<Reply<SetupStep>>,
    ) -> Turn {
        let mut choices = Vec::new();
        if problem.settings {
            choices.push(choice(
                "settings",
                "Change the radio's settings",
                Some("Its protocol, speed and flow control, or its address, as HomeSM tried them."),
            ));
        }
        choices.push(choice(
            "again",
            "Try again",
            Some("With the same settings."),
        ));
        choices.push(choice("other", "Choose another radio", None));
        let step = Step::choice(problem.title.clone(), Some(problem.text.clone()), choices);
        loop {
            let Some((input, next)) = self.show(reply.take(), step.clone()).await else {
                return Turn::End;
            };
            match chosen(&input).as_deref() {
                Some("settings") if problem.settings => {
                    return Turn::Form(Pick::tried(&radio), next);
                }
                Some("again") => return Turn::Connect(radio, None, Some(next)),
                Some("other") => return Turn::Choose(Some(next)),
                _ => reply = Some(next),
            }
        }
    }

    /// A network the set-up began and did not finish, with the ways on: finish it on the same
    /// radio (a creation, as zeesm resumes it), start a fresh network on that radio, or choose
    /// another radio. Both of the last drop the unfinished network first (`network.remove`,
    /// which never contacts the radio), so zeesm holds nothing back.
    async fn unfinished_step(
        &mut self,
        mut unfinished: Unfinished,
        mut reply: Option<Reply<SetupStep>>,
    ) -> Turn {
        loop {
            let Some((input, next)) = self.show(reply.take(), unfinished.step()).await else {
                return Turn::End;
            };
            match chosen(&input).as_deref() {
                Some("resume") if unfinished.creation.is_some() => {
                    self.progress(
                        next,
                        "Making the network",
                        "The radio forms the network again with its channel and keys; this takes up to a minute.",
                    );
                    match self.resume(&unfinished).await {
                        Ok(()) => {
                            let result = self.finish(unfinished.network).await;
                            self.end(result, "The Zigbee network is running");
                            return Turn::End;
                        }
                        // Still unfinished: the same choice, with why this time.
                        Err(refusal) => match self.unfinished_on(unfinished.network).await {
                            Ok(Some(again)) => {
                                unfinished = Unfinished {
                                    reason: unfinished_reason(&refusal),
                                    ..again
                                };
                            }
                            Ok(None) => {
                                let at = place(&unfinished.radio.1).to_owned();
                                return Turn::Problem(
                                    problem(&refusal, &at, "Making the network"),
                                    unfinished.radio,
                                    None,
                                );
                            }
                            Err(message) => {
                                self.later(Step::error(
                                    "The Zigbee networks cannot be read now",
                                    Some(message),
                                ));
                                return Turn::End;
                            }
                        },
                    }
                }
                Some(way @ ("fresh" | "other")) => {
                    self.progress(
                        next,
                        "Dropping the unfinished network",
                        "zeesm forgets what it began; the radio is not contacted.",
                    );
                    if let Err(refusal) = self.ctx.remove(unfinished.network).await {
                        let at = place(&unfinished.radio.1).to_owned();
                        let mut problem = problem(&refusal, &at, "Dropping the unfinished network");
                        problem.settings = false;
                        return Turn::Problem(problem, unfinished.radio, None);
                    }
                    if way == "other" {
                        return Turn::Choose(None);
                    }
                    let radio = unfinished.radio.clone();
                    let fresh = unfinished.creation.is_some().then_some(unfinished);
                    return Turn::Connect(radio, fresh, None);
                }
                _ => reply = Some(next),
            }
        }
    }

    /// Finishes an unfinished creation on its radio: `network.create` with the plan's channel
    /// and identifiers, which zeesm reconciles with the plan it kept (the same key, never a
    /// new one).
    async fn resume(&self, unfinished: &Unfinished) -> Result<(), Refusal> {
        let creation = unfinished
            .creation
            .as_ref()
            .ok_or("This unfinished network is a restore, which is not made again.")?;
        let mut arguments = json!({"channel": creation.channel});
        if let Some(pan_id) = creation.pan_id {
            arguments["pan_id"] = json!(pan_id);
        }
        if let Some(extended) = &creation.extended_pan_id {
            arguments["extended_pan_id"] = json!(extended);
        }
        self.ctx
            .complete(unfinished.network, "network.create", arguments, 120_000)
            .await
            .map(|_| ())
    }

    /// The set-up's own network that was begun and not finished: one in the settings that is
    /// not set up (it does not start with the module and zeesm knows no coordinator of it)
    /// whose creation or restore zeesm left unresolved.
    async fn unfinished(&self) -> Result<Option<Unfinished>, String> {
        let config = self.ctx.config().await.ok_or("the module is stopping")?;
        let listed = self.ctx.networks().await.ok_or("the module is stopping")?;
        for network in config
            .networks
            .iter()
            .filter(|n| !listed.iter().any(|l| l.id == n.id))
        {
            if let Some(unfinished) = self.unfinished_on(network.id).await? {
                return Ok(Some(unfinished));
            }
        }
        Ok(None)
    }

    /// The creation or restore the network's record names as its last management operation,
    /// when zeesm left it unresolved (`unknown`); none otherwise.
    async fn unfinished_on(&self, network: Uuid) -> Result<Option<Unfinished>, String> {
        let config = self.ctx.config().await.ok_or("the module is stopping")?;
        let Some(settings) = config.networks.iter().find(|n| n.id == network) else {
            return Ok(None);
        };
        let record = self.ctx.query("networks", network.to_string()).await?;
        let Some(operation) = record["lifecycle_operation"].as_str() else {
            return Ok(None);
        };
        // zeesm keeps the operation of unfinished work; any other may have left the history.
        match self.ctx.lookup("operations", operation.to_owned()).await {
            Ok(operation) => Ok(Unfinished::of(settings, &operation)),
            Err(refusal) if refusal.is("not_found") => Ok(None),
            Err(refusal) => Err(refusal.message),
        }
    }

    /// What should the radio run: take over the network it holds, make a new one, or restore
    /// one from a backup; or change the radio's settings.
    async fn plan(&mut self, found: Found, radio: &Radio) -> Turn {
        let occupied = found.holds.is_object();
        let text = if occupied {
            format!(
                "The radio runs a Zigbee network on channel {} (PAN ID 0x{:04x}){}.",
                found.holds["channel"].as_u64().unwrap_or_default(),
                found.holds["pan_id"].as_u64().unwrap_or_default(),
                found
                    .firmware
                    .as_deref()
                    .map(|f| format!(", firmware {f}"))
                    .unwrap_or_default()
            )
        } else {
            "The radio holds no network yet.".to_owned()
        };
        let mut choices = Vec::new();
        if occupied {
            choices.push(choice(
                "take_over",
                "Take over this network",
                Some("Its devices stay paired, as far as the radio holds them."),
            ));
        }
        choices.push(choice(
            "new",
            "Make a new network",
            Some(if occupied {
                "The network on the radio is erased; every device must be paired again."
            } else {
                "Then pair the devices."
            }),
        ));
        choices.push(choice(
            "restore",
            "Restore a network from a backup",
            Some("A coordinator backup from Zigbee2MQTT, ZHA or zeesm: devices stay paired."),
        ));
        choices.push(choice(
            "settings",
            "Change the radio's settings",
            Some("Its protocol, speed and flow control, or its address."),
        ));
        let step = Step::choice("What should the radio run?", Some(text), choices);
        let mut reply = None;
        loop {
            let Some((input, next)) = self.show(reply.take(), step.clone()).await else {
                return Turn::End;
            };
            match chosen(&input).as_deref() {
                Some("take_over") if occupied => {
                    self.progress(
                        next,
                        "Taking over the network",
                        "zeesm reads the network from the radio.",
                    );
                    return match self
                        .ctx
                        .complete(found.network, "network.attach", json!({}), 120_000)
                        .await
                    {
                        Ok(_) => {
                            let result = self.finish(found.network).await;
                            self.end(result, "The network was taken over");
                            Turn::End
                        }
                        Err(refusal) => {
                            self.failed(found.network, radio, &refusal, "Taking over the network")
                                .await
                        }
                    };
                }
                Some("new") => return self.new_network(found, radio, occupied, Some(next)).await,
                Some("restore") => return self.restore_from(found, radio, next).await,
                Some("settings") => return Turn::Form(Pick::tried(radio), next),
                _ => reply = Some(next),
            }
        }
    }

    /// Makes a new network on the radio, erasing the network the radio holds where `erase` says
    /// the person chose that. Its channel is chosen without asking: where the radio can measure
    /// while no network runs on it, zeesm's scan of the channels picks the quietest one away
    /// from the module's other networks (`channel_scan::new_network_channel`); otherwise, or
    /// when the scan fails, zeesm's channel for a new network, away from the others and
    /// between the Wi-Fi channels (`channel_scan::free_channel`).
    async fn new_network(
        &mut self,
        found: Found,
        radio: &Radio,
        erase: bool,
        reply: Option<Reply<SetupStep>>,
    ) -> Turn {
        let measures = self
            .offered(found.network, crate::channel_scan::ACTION)
            .await
            .is_some_and(|scan| scan["available"] == true);
        self.close(
            reply,
            working(
                "Making the network",
                if measures {
                    "The radio measures how busy each channel is, then forms the network on a quiet one. This takes up to a minute."
                } else {
                    "The radio forms the network. This takes up to a minute."
                },
            ),
        );
        // The module's other networks, whose channels a new network keeps away from.
        let Some(networks) = self.ctx.networks().await else {
            return Turn::End;
        };
        let taken: Vec<u8> = networks
            .iter()
            .filter(|n| n.id != found.network)
            .filter_map(|n| u8::try_from(n.record["channel"].as_u64()?).ok())
            .filter(|channel| (11..=26).contains(channel))
            .collect();
        let measured = if measures {
            match self
                .ctx
                .run_record(
                    found.network,
                    crate::channel_scan::ACTION,
                    json!({}),
                    30_000,
                )
                .await
            {
                Ok(done) if done["status"] == "succeeded" => {
                    crate::channel_scan::new_network_channel(&done["result"], &taken)
                }
                Ok(done) => {
                    tracing::info!(network = %found.network, error = %Refusal::of(&done).message, "the channels were not measured; the new network takes zeesm's channel");
                    None
                }
                Err(refusal) => {
                    tracing::info!(network = %found.network, error = %refusal.message, "the channels were not measured; the new network takes zeesm's channel");
                    None
                }
            }
        } else {
            None
        };
        let channel = measured.unwrap_or_else(|| crate::channel_scan::free_channel(&taken));
        let arguments = json!({"channel": channel, "erase_existing": erase});
        match self
            .ctx
            .complete(found.network, "network.create", arguments, 120_000)
            .await
        {
            Ok(_) => {
                let result = self.finish(found.network).await;
                let on = if measured.is_some() {
                    format!("It runs on channel {channel}, a quiet one here.")
                } else {
                    format!("It runs on channel {channel}.")
                };
                self.end_with(
                    result,
                    "The Zigbee network is running",
                    format!("{on} Open a pairing window to add devices."),
                );
                Turn::End
            }
            Err(refusal) => {
                self.failed(found.network, radio, &refusal, "Making the network")
                    .await
            }
        }
    }

    /// Restores a network from a pasted coordinator backup, once the person states that the
    /// old coordinator is off for good.
    async fn restore_from(&mut self, found: Found, radio: &Radio, reply: Reply<SetupStep>) -> Turn {
        let form = Step::form(
            "Restore a network",
            Some("Paste the coordinator backup: Zigbee2MQTT's coordinator_backup.json, or an Open Coordinator Backup file.".into()),
            json!({"type":"object","required":["backup","retired"],"properties":{
                "backup":{"type":"string","title":"Coordinator backup","minLength":20,"maxLength":900000},
                "retired":{"type":"boolean","title":"The old coordinator is switched off for good","default":false,
                    "description":"Two coordinators with one network break it."}}}),
        );
        let Some((input, next)) = self.ask(reply, form).await else {
            return Turn::End;
        };
        if input.get("retired").and_then(Value::as_bool) != Some(true) {
            let error = Step::error(
                "Switch the old coordinator off first",
                Some("A network must never run on two coordinators. Switch the old one off for good, then restore.".into()),
            );
            let Some((_, back)) = self.ask(next, error).await else {
                return Turn::End;
            };
            let _ = back.send(Ok(self.step(Step::done("Nothing was changed", None))));
            return Turn::End;
        }
        let backup = input
            .get("backup")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.progress(
            next,
            "Restoring the network",
            "The radio receives the network's keys and devices.",
        );
        match self.restore(found.network, &backup).await {
            Ok(()) => {
                let result = self.finish(found.network).await;
                self.end(result, "The network was restored");
                Turn::End
            }
            Err(refusal) => {
                self.failed(found.network, radio, &refusal, "Restoring the network")
                    .await
            }
        }
    }

    /// After a step on the radio did not succeed: the unfinished network it left, or what
    /// stopped it, in plain words.
    async fn failed(
        &mut self,
        network: Uuid,
        radio: &Radio,
        refusal: &Refusal,
        doing: &str,
    ) -> Turn {
        match self.unfinished_on(network).await {
            Ok(Some(unfinished)) => Turn::Unfinished(unfinished, None),
            Ok(None) => Turn::Problem(
                problem(refusal, place(&radio.1), doing),
                radio.clone(),
                None,
            ),
            Err(message) => {
                self.later(Step::error(
                    "The Zigbee networks cannot be read now",
                    Some(message),
                ));
                Turn::End
            }
        }
    }

    /// One of `networks`: the only one, or the one the person chooses.
    async fn one_of(
        &mut self,
        reply: Reply<SetupStep>,
        networks: &[&Listed],
        text: &str,
    ) -> Option<(Uuid, Reply<SetupStep>)> {
        match networks {
            [one] => Some((one.id, reply)),
            _ => self.which(reply, networks, text).await,
        }
    }

    /// Puts the network's last checkpoint onto its blank radio, once the person states that
    /// the old radio is off for good.
    async fn restore_checkpoint(&mut self, id: Uuid, reply: Reply<SetupStep>) {
        let _ = reply.send(Ok(self.step(Step::form(
            "Restore the network onto this radio",
            Some("A network must never run on two coordinators.".into()),
            json!({"type":"object","required":["retired"],"properties":{
                "retired":{"type":"boolean","title":"The old coordinator is switched off for good","default":false}}}),
        ))));
        let Some((input, next)) = self.next().await else {
            return;
        };
        if input.get("retired").and_then(Value::as_bool) != Some(true) {
            let _ = next.send(Ok(self.step(Step::done(
                "Nothing was changed",
                Some("Switch the old coordinator off for good, then restore.".into()),
            ))));
            return;
        }
        self.progress(
            next,
            "Restoring the network",
            "The radio receives the network's keys and devices.",
        );
        let result = match self.recover(id).await {
            // Restored, the network starts with the module again, also one HomeSM stopped.
            Ok(()) => {
                let autostart = self
                    .ctx
                    .config()
                    .await
                    .and_then(|c| c.networks.iter().find(|n| n.id == id).map(|n| n.autostart));
                if autostart == Some(false) {
                    self.finish(id).await
                } else {
                    self.start(id).await
                }
            }
            Err(e) => Err(e),
        };
        self.end(result, "The network was restored");
    }

    /// Lists the radios a search finds, searching first unless one was made in this
    /// conversation, and waits for a choice; gives the settings the radio's form starts from,
    /// the radio as the set-up connects to it where the search identified it, and the reply for
    /// the next step. `reply` answers with the search's progress step or the list; without one,
    /// they are sent as `setup.updated`.
    async fn choose(
        &mut self,
        mut reply: Option<Reply<SetupStep>>,
        used: &[Used],
    ) -> Option<(Pick, Option<Radio>, Reply<SetupStep>)> {
        let mut search_now = self.search.is_none().then_some(Again::New);
        let mut note: Option<String> = None;
        loop {
            match search_now.take() {
                Some(what) => {
                    let app = self.ctx.app().await?;
                    let (stop_switch, stop) = radio_sweep::Stop::new();
                    match (what, self.search.take()) {
                        (Again::Unknown, Some(mut search)) => {
                            let progress = working(
                                "Reading the USB devices of unknown kind",
                                "HomeSM asks each the two most common protocols at 115,200 baud, within half a minute.",
                            );
                            let work = search::read_unknown(&app, &mut search, Some(&stop));
                            self.working(reply, progress, work, &stop_switch, None, |_| None)
                                .await?;
                            self.search = Some(search);
                        }
                        (Again::Sweep(transport), Some(mut search)) => {
                            let label = search
                                .rows()
                                .into_iter()
                                .find(|r| r.sweep.as_deref() == Some(transport.as_str()))
                                .map_or_else(|| transport.clone(), |r| r.title);
                            let (tx, rx) = mpsc::channel(8);
                            let progress = working(
                                &format!("Asking {label} at every speed"),
                                "HomeSM asks it each protocol it may run at every speed and flow control, then its text console, until it answers.",
                            );
                            let title = progress.title.clone();
                            let checks = app.radio_checks.clone();
                            let work = search::sweep(
                                &checks,
                                &mut search,
                                &transport,
                                Some(&tx),
                                Some(&stop),
                            );
                            self.working(reply, progress, work, &stop_switch, Some(rx), |update| {
                                sweep_progress(&title, update)
                            })
                            .await?;
                            self.search = Some(search);
                        }
                        _ => {
                            let progress = working(
                                "Looking for Zigbee radios",
                                "HomeSM looks for network coordinators, USB adapters and this machine's own radios, and reads the firmware each radio runs without changing anything, at the protocol and speed it most likely runs: within about half a minute.",
                            );
                            let left_out = search::left_out(&self.ctx.data);
                            let work = search::run(&app, used, false, Some(&stop), left_out);
                            let found = self
                                .working(reply, progress, work, &stop_switch, None, |_| None)
                                .await?;
                            self.search = Some(found);
                        }
                    }
                    self.later(radio_step(self.search.as_ref()?, None));
                }
                None => {
                    let search = self.search.as_ref()?;
                    let step = radio_step(search, note.take().as_deref());
                    self.close(reply.take(), step);
                }
            }
            // Answers until one needs the list sent again.
            loop {
                let (input, next) = self.next().await?;
                reply = Some(next);
                match chosen(&input).as_deref() {
                    Some("search") => search_now = Some(Again::New),
                    Some("search_all") => search_now = Some(Again::Unknown),
                    Some(id) if id.starts_with("leave:") || id.starts_with("include:") => {
                        let leave = id.starts_with("leave:");
                        let row = id
                            .split_once(':')
                            .and_then(|(_, i)| i.parse::<usize>().ok())
                            .and_then(|i| self.search.as_ref()?.rows().into_iter().nth(i));
                        let transport = row.as_ref().and_then(|row| {
                            if leave {
                                row.leavable()
                            } else {
                                row.left_out.then(|| row.transport())
                            }
                        });
                        match transport {
                            None => note = Some("That radio is not in the list now.".into()),
                            Some(transport) => {
                                let title = row.map(|r| r.title).unwrap_or_default();
                                // Saving the list syncs it to the disk, off the async threads.
                                let data = self.ctx.data.clone();
                                let saved = tokio::task::spawn_blocking(move || {
                                    search::leave_out(&data, &transport, leave)
                                })
                                .await
                                .unwrap_or_else(|e| {
                                    Err(format!("the list of radios left out was not saved: {e}"))
                                });
                                match saved {
                                    Err(problem) => note = Some(problem),
                                    Ok(left) if leave => {
                                        if let Some(search) = self.search.as_mut() {
                                            search.left_out = left;
                                        }
                                        note = Some(format!(
                                            "{title} is left out: HomeSM does not ask it when it searches."
                                        ));
                                    }
                                    // Asked again, the radio is read in a new search.
                                    Ok(_) => search_now = Some(Again::New),
                                }
                            }
                        }
                    }
                    Some(id) if id.starts_with("sweep:") => {
                        let transport = id
                            .strip_prefix("sweep:")
                            .and_then(|i| i.parse::<usize>().ok())
                            .and_then(|i| self.search.as_ref()?.rows().into_iter().nth(i))
                            .and_then(|row| row.sweep);
                        match transport {
                            Some(transport) => search_now = Some(Again::Sweep(transport)),
                            None => note = Some("That radio is not in the list now.".into()),
                        }
                    }
                    Some("serial") => return Some((Pick::serial(), None, reply.take()?)),
                    Some("network") => return Some((Pick::network(), None, reply.take()?)),
                    Some("address") => match self.look_up(reply.take()?).await? {
                        Ok(()) => continue,
                        Err((back, problem)) => {
                            reply = Some(back);
                            note = Some(problem);
                        }
                    },
                    _ => {
                        if let Some((pick, known)) = self.picked(&input) {
                            // A radio the reading identified is connected to with what
                            // answered. Settings that make no radio here (a host name that is
                            // not found) go to its form, which says why once it is answered.
                            let radio = if known {
                                Self::radio(&pick, &pick.answers()).await.ok()
                            } else {
                                None
                            };
                            return Some((pick, radio, reply.take()?));
                        }
                    }
                }
                break;
            }
        }
    }

    /// Asks for a network coordinator's address and lists what its information page says
    /// first, sent as `setup.updated`; an address that is none gives the reply back with the
    /// problem, for the list to say.
    async fn look_up(
        &mut self,
        reply: Reply<SetupStep>,
    ) -> Option<Result<(), (Reply<SetupStep>, String)>> {
        let _ = reply.send(Ok(self.step(Step::form(
            "A network coordinator at an address",
            Some("HomeSM reads the coordinator's information page, as SLZB and other SMLIGHT coordinators have.".into()),
            json!({"type":"object","required":["address"],"properties":{
                "address":{"type":"string","title":"Address","minLength":2,"maxLength":100,
                    "description":"The coordinator's IP address or host name, such as 192.168.1.40."}}}),
        ))));
        let (input, reply) = self.next().await?;
        let address: String = input
            .get("address")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .chars()
            .take(100)
            .collect();
        if crate::coordinator_discovery::address(&address).is_none() {
            return Some(Err((reply, format!("\"{address}\" is not an address."))));
        }
        self.progress(
            reply,
            "Looking for the coordinator",
            &format!("HomeSM reads the information page at {address}, then its radios' firmware."),
        );
        let app = self.ctx.app().await?;
        let search = self.search.as_mut()?;
        // What was found at the address comes first, in place of what the search found of
        // the same coordinator.
        let note = match search::look_up(&app, search, &address).await {
            Some(name) => format!("At {address}: {name}."),
            None => format!("Nothing at {address} answered as a network coordinator."),
        };
        let step = radio_step(search, Some(&note));
        self.later(step);
        Some(Ok(()))
    }

    /// The row an answer chose, when it is one that is offered, with whether the reading
    /// identified its settings.
    fn picked(&self, input: &Map<String, Value>) -> Option<(Pick, bool)> {
        let id = chosen(input)?;
        let index: usize = id.strip_prefix("found:")?.parse().ok()?;
        let rows = self.search.as_ref()?.rows();
        let row = rows.get(index)?;
        row.offered.then(|| (Pick::of(row), row.known))
    }

    /// The radio settings a details form gives: backend, transport, serial speed and flow
    /// control.
    async fn radio(
        pick: &Pick,
        input: &Map<String, Value>,
    ) -> Result<(String, String, Option<(u32, &'static str)>), String> {
        let text = |name: &str| {
            input
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        let backend = protocol_backend(&text("protocol")).ok_or_else(|| {
            let names: Vec<&str> = protocols().map(|(_, name)| name).collect();
            format!("Choose the protocol: {}.", names.join(", "))
        })?;
        match pick {
            Pick::Serial { .. } => {
                let port = text("port");
                if port.is_empty() {
                    return Err("Name the serial port, such as /dev/ttyUSB0 or COM3.".into());
                }
                let speed = text("speed");
                let baud = if speed == OTHER_SPEED {
                    input.get("other_speed").and_then(Value::as_u64)
                } else {
                    speed.parse::<u64>().ok()
                };
                let baud = baud
                    .and_then(|b| u32::try_from(b).ok())
                    .filter(|b| BAUDS.contains(b))
                    .ok_or_else(|| {
                        format!(
                            "The speed must be one of {} baud.",
                            BAUDS.map(|b| b.to_string()).join(", ")
                        )
                    })?;
                let flow = text("flow_control");
                let flow = FLOW_CONTROL
                    .iter()
                    .find(|(id, name)| *name == flow || *id == flow)
                    .map(|(id, _)| *id)
                    .ok_or("Choose the flow control.")?;
                Ok((backend.into(), format!("serial:{port}"), Some((baud, flow))))
            }
            Pick::Network { .. } => {
                let address = text("address");
                if address.is_empty() {
                    return Err("Name the coordinator's address, such as 192.168.1.40.".into());
                }
                let port = input
                    .get("port")
                    .and_then(Value::as_u64)
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|p| *p > 0)
                    .unwrap_or(NETWORK_PORT);
                // zeesm reaches a coordinator by IP address: a host name is looked up once now.
                let ip = match address.parse::<std::net::IpAddr>() {
                    Ok(ip) => ip,
                    Err(_) => {
                        // Within the 5 s a set-up step has for its answer.
                        let lookup = tokio::net::lookup_host((address.as_str(), port));
                        let not_found = || {
                            format!(
                                "{address} is not an IP address, and no host of that name was found."
                            )
                        };
                        let found = tokio::time::timeout(std::time::Duration::from_secs(3), lookup)
                            .await
                            .map_err(|_| not_found())?
                            .map_err(|_| not_found())?;
                        found
                            .map(|a| a.ip())
                            .find(|ip| ip.is_ipv4())
                            .ok_or_else(|| format!("No IPv4 address was found for {address}."))?
                    }
                };
                Ok((
                    backend.into(),
                    format!("tcp:{}", std::net::SocketAddr::new(ip, port)),
                    None,
                ))
            }
        }
    }

    /// Writes the radio into the settings and starts the application with it. For a new
    /// network it reads, without writing, what the radio holds; for a network reached another
    /// way it starts the network and ends the conversation. The other networks stay in the
    /// settings as they are; the application starts again with them.
    async fn connect(&mut self, radio: Radio, purpose: Purpose) -> Result<Option<Found>, Stop> {
        let at = place(&radio.1).to_owned();
        let trouble = |refusal: Refusal| Stop::Problem(problem(&refusal, &at, READING));
        let networks = self
            .ctx
            .networks()
            .await
            .ok_or_else(|| trouble("the module is stopping".into()))?;
        let id = match purpose {
            Purpose::Reach(id) => {
                // A running network's radio changes only while the network is stopped.
                self.stop(id).await.map_err(|e| trouble(e.into()))?;
                self.ctx
                    .set_networks(|all| {
                        let entry = all
                            .iter_mut()
                            .find(|n| n.id == id)
                            .ok_or("This network is no longer set up.")?;
                        let mut network = network_config(id, radio, true)?;
                        network.name = entry.name.clone();
                        *entry = network;
                        Ok(())
                    })
                    .await
                    .map_err(trouble)?;
                id
            }
            Purpose::New => {
                // A radio an earlier set-up only tried is no network: its entry takes the new
                // radio, so no network is removed.
                let config = self
                    .ctx
                    .config()
                    .await
                    .ok_or_else(|| trouble("the module is stopping".into()))?;
                let tried = config
                    .networks
                    .iter()
                    .find(|n| !n.autostart && !networks.iter().any(|listed| listed.id == n.id))
                    .map(|n| n.id);
                // One that was begun and not finished holds its settings until it is
                // finished or dropped: the person chooses first.
                if let Some(tried) = tried
                    && let Some(unfinished) = self
                        .unfinished_on(tried)
                        .await
                        .map_err(|e| trouble(e.into()))?
                {
                    return Err(Stop::Unfinished(Box::new(unfinished)));
                }
                let id = tried.unwrap_or_else(Uuid::new_v4);
                let network = network_config(id, radio, false).map_err(|e| trouble(e.into()))?;
                self.ctx
                    .set_networks(|all| {
                        match all.iter_mut().find(|n| n.id == id) {
                            Some(entry) => *entry = network,
                            None => all.push(network),
                        }
                        Ok(())
                    })
                    .await
                    .map_err(trouble)?;
                id
            }
        };
        if let Purpose::Reach(_) = purpose {
            let ready = self.start(id).await;
            match ready {
                Ok(()) => self.later(Step::done(
                    "The Zigbee network runs again",
                    Some("HomeSM reaches the radio with the new settings.".into()),
                )),
                Err(message) => self.later(Step::error("The network did not start", Some(message))),
            }
            return Ok(None);
        }
        let refusal = match self
            .ctx
            .run_record(id, "network.attach", json!({"check_only": true}), 60_000)
            .await
        {
            Ok(done) if done["status"] == "succeeded" => {
                return Ok(Some(Found {
                    network: id,
                    holds: done["result"]["network"].clone(),
                    firmware: done["result"]["firmware"].as_str().map(str::to_owned),
                }));
            }
            Ok(done) => Refusal::of(&done),
            Err(refusal) => refusal,
        };
        // A blank coordinator is the usual answer for a new radio.
        if refusal.is("blank_radio") || refusal.is("coordinator_blank") {
            return Ok(Some(Found {
                network: id,
                holds: Value::Null,
                firmware: None,
            }));
        }
        // zeesm reads no radio of a network whose creation or restore is unfinished.
        if refusal.is("creation_unresolved") || refusal.is("restore_unresolved") {
            match self.unfinished_on(id).await {
                Ok(Some(unfinished)) => return Err(Stop::Unfinished(Box::new(unfinished))),
                Ok(None) => {}
                Err(message) => return Err(trouble(message.into())),
            }
        }
        Err(trouble(refusal))
    }

    // -------------------------------------------------------------- another radio

    /// Moves a network onto another radio: the radio is chosen as for a new network, then
    /// the module stops the network (which saves its checkpoint), starts it on the new radio
    /// and, where that radio is blank, puts the checkpoint onto it with every counter raised.
    async fn replace(mut self, reply: Reply<SetupStep>) {
        let Some((id, reply)) = self.network_of(reply).await else {
            return;
        };
        let (Some(config), Some(networks)) = (self.ctx.config().await, self.ctx.networks().await)
        else {
            return;
        };
        let (Some(old), Some(listed)) = (
            config.networks.iter().find(|n| n.id == id).cloned(),
            networks.iter().find(|n| n.id == id),
        ) else {
            let _ = reply.send(Ok(
                self.step(Step::done("This Zigbee network is no longer set up", None))
            ));
            return;
        };
        let title = listed.title.clone();
        let from = place(&old.transport).to_owned();
        let intro = Step::choice(
            "Replace the Zigbee radio",
            Some(format!(
                "The {title} runs on the radio at {from}. HomeSM can move it onto another radio: it stops the network, which saves the network's keys, frame counters and devices, and puts them onto the new radio. Devices stay paired. The old radio must not run the network afterwards."
            )),
            vec![
                choice("choose", "Choose the new radio", None),
                choice("keep", "Leave it as it is", None),
            ],
        );
        let Some((input, reply)) = self.ask(reply, intro).await else {
            return;
        };
        if chosen(&input).as_deref() != Some("choose") {
            let _ = reply.send(Ok(self.step(Step::done("Nothing was changed", None))));
            return;
        }
        let used = used_radios(&networks, Some(id));
        // The radio the network runs on, and another network's, are not the new radio.
        let new_radio = |radio: Radio| {
            if search::same_radio(&radio.1, &old.transport) {
                Err("This is the radio the network runs on now: choose the new radio.".to_owned())
            } else {
                free(&used, radio)
            }
        };
        let mut reply = Some(reply);
        // The radio's settings to ask for, where the search did not identify them.
        let mut asking: Option<Pick> = None;
        loop {
            let (radio, next) = match asking.take() {
                None => {
                    let Some((pick, known, next)) = self.choose(reply.take(), &used).await else {
                        return;
                    };
                    match known.map(new_radio) {
                        Some(Ok(radio)) => (radio, next),
                        Some(Err(message)) => {
                            let error = Step::error("These settings do not work", Some(message));
                            let Some((_, back)) = self.ask(next, error).await else {
                                return;
                            };
                            reply = Some(back);
                            continue;
                        }
                        None => {
                            asking = Some(pick);
                            reply = Some(next);
                            continue;
                        }
                    }
                }
                Some(pick) => {
                    let form = Step::form(
                        "The new radio's settings",
                        Some(
                            "Check the port or address, the protocol its firmware speaks, its speed and its flow control."
                                .into(),
                        ),
                        radio_form(&pick),
                    );
                    let Some(answer) = reply.take() else {
                        return;
                    };
                    let Some((input, next)) = self.ask(answer, form).await else {
                        return;
                    };
                    match Self::radio(&pick, &input).await.and_then(new_radio) {
                        Ok(radio) => (radio, next),
                        Err(message) => {
                            let error = Step::error("These settings do not work", Some(message));
                            let Some((_, back)) = self.ask(next, error).await else {
                                return;
                            };
                            reply = Some(back);
                            continue;
                        }
                    }
                }
            };
            let to = place(&radio.1).to_owned();
            let confirm = Step::choice(
                "Move the network to the new radio?",
                Some(format!(
                    "HomeSM stops the {title} on the radio at {from}, then starts it on the radio at {to}. If that radio holds no network, it receives this network's keys and devices. Switch the old radio off for good, or unplug it, first: a network must never run on two radios."
                )),
                vec![
                    choice("move", "The old radio is off: move the network", None),
                    choice(
                        "settings",
                        "Change the new radio's settings",
                        Some("Its protocol, speed and flow control, or its address."),
                    ),
                    choice("back", "Choose another radio", None),
                ],
            );
            let Some((input, next)) = self.ask(next, confirm).await else {
                return;
            };
            match chosen(&input).as_deref() {
                Some("move") => {}
                Some("settings") => {
                    asking = Some(Pick::tried(&radio));
                    reply = Some(next);
                    continue;
                }
                _ => {
                    reply = Some(next);
                    continue;
                }
            }
            self.progress(
                next,
                "Moving the network",
                "The network stops, then starts on the new radio. This takes up to two minutes.",
            );
            match self.move_to(&old, radio).await {
                Ok(()) => self.later(Step::done(
                    "The network runs on the new radio",
                    Some(
                        "Its devices stay paired; ones that sleep reconnect when they next wake."
                            .into(),
                    ),
                )),
                Err(message) => {
                    // The old radio's settings come back, so that nothing is lost.
                    let back = old.clone();
                    let restored = match self.stop(old.id).await {
                        Ok(()) => self
                            .ctx
                            .set_networks(|all| {
                                match all.iter_mut().find(|n| n.id == back.id) {
                                    Some(network) => *network = back,
                                    None => all.push(back),
                                }
                                Ok(())
                            })
                            .await
                            .map_err(String::from),
                        Err(e) => Err(e),
                    };
                    let text = match restored {
                        Ok(()) => format!(
                            "{message} The network's settings name the old radio again; switch it on to run the network on it."
                        ),
                        Err(e) => {
                            format!("{message} The old radio's settings could not be put back: {e}")
                        }
                    };
                    self.later(Step::error("The network was not moved", Some(text)));
                }
            }
            return;
        }
    }

    /// Starts the network on the new radio, restoring its checkpoint onto a blank one; the
    /// other networks stay as they are.
    async fn move_to(
        &mut self,
        old: &crate::config::NetworkConfig,
        radio: (String, String, Option<(u32, &'static str)>),
    ) -> Result<(), String> {
        let mut network = network_config(old.id, radio, true)?;
        network.name = old.name.clone();
        // Stopping the network saves its checkpoint from the old radio.
        self.stop(old.id).await?;
        self.ctx
            .set_networks(|all| {
                let entry = all
                    .iter_mut()
                    .find(|n| n.id == old.id)
                    .ok_or("This network is no longer set up.")?;
                *entry = network;
                Ok(())
            })
            .await?;
        if self.start(old.id).await.is_ok() {
            // The new radio held this network already.
            return Ok(());
        }
        let record = self.ctx.query("networks", old.id.to_string()).await?;
        if record["diagnostic"] != "blank_radio" || !blank(&record) {
            return Err(record["error"]
                .as_str()
                .unwrap_or("The new radio did not take the network.")
                .to_owned());
        }
        self.recover(old.id).await?;
        self.start(old.id).await
    }

    /// Waits until the network runs, up to two minutes; the module answers when the network's
    /// state changes.
    async fn wait_ready(&self, network: Uuid) -> Result<(), String> {
        let wait = self.ctx.ask(|reply| Internal::WaitReady { network, reply });
        match tokio::time::timeout(std::time::Duration::from_secs(120), wait).await {
            Ok(Some(result)) => result,
            Ok(None) => Err("the module is stopping".into()),
            Err(_) => {
                let record = self
                    .ctx
                    .query("networks", network.to_string())
                    .await
                    .unwrap_or_default();
                Err(record["error"]
                    .as_str()
                    .unwrap_or("The network did not start within two minutes.")
                    .to_owned())
            }
        }
    }

    async fn restore(&self, network: Uuid, backup: &str) -> Result<(), Refusal> {
        if serde_json::from_str::<Value>(backup).is_err() {
            return Err("The backup is not a JSON file.".into());
        }
        let folder = self.ctx.data.join("import");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder)
            .map_err(|e| format!("the backup could not be stored: {e}"))?;
        std::fs::write(folder.join("coordinator_backup.json"), backup)
            .map_err(|e| format!("the backup could not be stored: {e}"))?;
        let path = folder.to_string_lossy().into_owned();
        let result = self
            .ctx
            .complete(
                network,
                "backup.import_coordinator",
                json!({"path": path, "source_retired": true}),
                120_000,
            )
            .await;
        let _ = std::fs::remove_dir_all(&folder);
        result.map(|_| ())
    }

    /// Puts the network's last checkpoint onto the blank radio. What the radio differs in (its
    /// address, its firmware, devices the checkpoint holds incompletely) the person accepted by
    /// restoring onto it; each is named back to zeesm as it asks.
    async fn recover(&self, network: Uuid) -> Result<(), String> {
        // The person stated that the old coordinator is off for good.
        let mut arguments = json!({"source_retired": true});
        for _ in 0..4 {
            let done = self
                .ctx
                .run_record(network, "network.recover", arguments.clone(), 120_000)
                .await?;
            if done["status"] == "succeeded" {
                return Ok(());
            }
            let error = &done["error"];
            let asked = match error["code"].as_str() {
                Some("radio_changed") => error["radio_change"]["radio"]
                    .as_str()
                    .map(|radio| arguments["adopt_radio"] = json!(radio))
                    .is_some(),
                Some("firmware_changed") | Some("radio_type_changed")
                    if error["firmware_change"]["restorable"] != false =>
                {
                    let change = &error["firmware_change"];
                    let (from, to) = (change["from"].clone(), change["to"].clone());
                    arguments["accept_firmware_change"] = json!({"from": from, "to": to});
                    !from.is_null() && !to.is_null()
                }
                Some("checkpoint_incomplete") => {
                    arguments["accept_incomplete_devices"] = error["incomplete_devices"].clone();
                    error["incomplete_devices"].is_array()
                }
                _ => false,
            };
            if !asked {
                return Err(error["message"]
                    .as_str()
                    .unwrap_or("The radio did not take the network.")
                    .to_owned());
            }
        }
        Err("The radio did not take the network.".into())
    }

    /// Starts a stopped network and waits until it runs; one that is starting or running
    /// already is waited for.
    async fn start(&self, network: Uuid) -> Result<(), String> {
        let record = self.ctx.query("networks", network.to_string()).await?;
        if record["state"] == "stopped" {
            self.ctx
                .run(network, "network.start", json!({}), 120_000)
                .await?;
        }
        self.wait_ready(network).await
    }

    /// Stops a network that runs, as zeesm stops it (which saves its checkpoint).
    async fn stop(&self, network: Uuid) -> Result<(), String> {
        let record = self.ctx.query("networks", network.to_string()).await?;
        if record["state"] != "stopped" {
            self.ctx
                .run(network, "network.stop", json!({}), 120_000)
                .await?;
        }
        Ok(())
    }

    /// Starts the network for good: it starts with the module from now on.
    async fn finish(&self, network: Uuid) -> Result<(), String> {
        self.ctx
            .set_networks(|all| {
                all.iter_mut()
                    .find(|n| n.id == network)
                    .ok_or("The network's settings are gone.")?
                    .autostart = true;
                Ok(())
            })
            .await?;
        self.start(network).await
    }

    fn end(&self, result: Result<(), String>, title: &str) {
        self.end_with(
            result,
            title,
            "Open a pairing window to add devices.".into(),
        );
    }

    /// The set-up's end: `title` and `text` once the network runs, or why it does not.
    fn end_with(&self, result: Result<(), String>, title: &str, text: String) {
        match result {
            Ok(()) => self.later(Step::done(title, Some(text))),
            Err(message) => self.later(Step::error(
                "The radio did not complete the set-up",
                Some(message),
            )),
        }
    }

    // -------------------------------------------------------------- install codes

    async fn install_code(mut self, reply: Reply<SetupStep>) {
        let Some((network, reply)) = self.network_of(reply).await else {
            return;
        };
        let _ = reply.send(Ok(self.step(Step::form(
            "Add a device with an install code",
            Some("The code is printed on the device or its box, often as a QR code.".into()),
            json!({"type":"object","required":["code"],"properties":{
                "code":{"type":"string","title":"Install code","minLength":1,"maxLength":200},
                "ieee":{"type":"string","title":"IEEE address","maxLength":32,"description":"Only when the code does not include it."},
                "minutes":{"type":"integer","title":"Pairing window (minutes)","minimum":1,"maximum":10,"default":3}}}),
        ))));
        let Some((input, reply)) = self.next().await else {
            return;
        };
        let mut code =
            json!({"code": input.get("code").and_then(Value::as_str).unwrap_or_default()});
        if let Some(ieee) = input
            .get("ieee")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            code["ieee"] = json!(ieee.trim());
        }
        let minutes = input
            .get("minutes")
            .and_then(Value::as_u64)
            .unwrap_or(3)
            .clamp(1, 10);
        // zeesm opens at most 254 s at once with an install code.
        let seconds = (minutes * 60).min(254);
        match self
            .ctx
            .run(
                network,
                "network.permit_join",
                json!({"seconds": seconds, "install_code": code}),
                20_000,
            )
            .await
        {
            Ok(_) => {
                let _ = reply.send(Ok(self.step(Step::done(
                    "The network is open for that device",
                    Some(format!(
                        "Switch the device on within {} minutes.",
                        seconds.div_ceil(60)
                    )),
                ))));
            }
            Err(message) => {
                let _ = reply.send(Ok(
                    self.step(Step::error("The code was not accepted", Some(message)))
                ));
            }
        }
    }
}

/// A network's settings for the radio a settings form gave: its driver, transport, serial
/// speed and flow control.
fn network_config(
    id: Uuid,
    (backend, transport, serial): (String, String, Option<(u32, &'static str)>),
    autostart: bool,
) -> Result<crate::config::NetworkConfig, String> {
    // XBee frames survive software flow control only in API mode 2, which escapes them.
    let xbee = (backend == "xbee").then(|| crate::config::XBee {
        api_mode: if serial.is_some_and(|(_, flow)| flow == "software") {
            2
        } else {
            1
        },
    });
    let serial = serial.map(|(baud, flow)| crate::config::Serial {
        baud,
        flow_control: flow.into(),
    });
    let network = crate::config::NetworkConfig {
        id,
        name: NETWORK_NAME.into(),
        coordinator_id: None,
        backend,
        transport,
        mode: "attach".into(),
        autostart,
        recovery: Default::default(),
        reconnect: true,
        reconnect_limit_seconds: crate::config::RECONNECT_LIMIT_DEFAULT,
        backup_coordinator_id: None,
        backup_takes_address: false,
        transmit_power_dbm: None,
        logging: None,
        traffic_statistics: false,
        serial,
        tls: None,
        xbee,
    };
    crate::transport::validate(&network).map_err(|e| format!("{e:#}"))?;
    Ok(network)
}

/// Where the network set-up goes next, each with the reply that answers the person's last
/// answer (none where the step follows work, sent as `setup.updated`).
enum Turn {
    /// The radios found, searching first when there is no search yet.
    Choose(Option<Reply<SetupStep>>),
    /// The radio's settings form, filled from `Pick`.
    Form(Pick, Reply<SetupStep>),
    /// Connect with these settings; with the unfinished network the person chose to start
    /// afresh on this radio.
    Connect(Radio, Option<Unfinished>, Option<Reply<SetupStep>>),
    /// The set-up's own network that was begun and not finished.
    Unfinished(Unfinished, Option<Reply<SetupStep>>),
    /// What stopped the set-up on this radio.
    Problem(Problem, Radio, Option<Reply<SetupStep>>),
    End,
}

/// Why connecting to a radio did not give what it holds.
enum Stop {
    /// The set-up's own network on it was begun and not finished.
    Unfinished(Box<Unfinished>),
    Problem(Problem),
}

/// What stopped a step on a radio, in plain words, and whether the radio's settings may be
/// what is wrong.
#[derive(Clone, Debug, PartialEq)]
struct Problem {
    title: String,
    text: String,
    settings: bool,
}

/// What `doing` names while the set-up reads what a radio holds.
const READING: &str = "Reading the radio";

/// What stopped a step on the radio at `at`, in plain words, from zeesm's error code (or the
/// code of what left an operation unresolved), with zeesm's own words at the end.
fn problem(refusal: &Refusal, at: &str, doing: &str) -> Problem {
    let said = super::clip_to(refusal.message.clone(), 300);
    let codes = [refusal.cause.as_deref(), refusal.code.as_deref()];
    let any = |names: &[&str]| codes.iter().flatten().any(|c| names.contains(c));
    let (title, text, settings) = if any(&[
        "coordinator_inspection_failed",
        "connection_failed",
        "operation_expired",
        "interrupted",
    ]) {
        (
            "The radio did not answer".to_owned(),
            format!(
                "Nothing answered as a Zigbee coordinator at {at}. Check that the radio is plugged in or switched on and can be reached, that it runs Zigbee coordinator firmware, and that its protocol, speed and flow control are the ones its firmware uses. zeesm: {said}"
            ),
            true,
        )
    } else if any(&["coordinator_network_unreadable"]) {
        (
            "The radio's network cannot be read".to_owned(),
            format!(
                "The radio at {at} holds a Zigbee network it does not run as its coordinator, as a radio with router firmware or one that joined another network does: there is nothing to take over. Flash coordinator firmware onto it, or choose another radio. zeesm: {said}"
            ),
            false,
        )
    } else if any(&["coordinator_erase_failed"]) {
        (
            "The radio's network was not erased".to_owned(),
            format!(
                "The radio at {at} holds a Zigbee network, and erasing it did not succeed; nothing was made. zeesm: {said}"
            ),
            false,
        )
    } else if any(&[
        "management_busy",
        "configuration_in_progress",
        "operation_conflict",
        "network_transition_conflict",
        "check_busy",
        "identification_running",
        "resource_limit",
    ]) {
        (
            "zeesm is busy".to_owned(),
            format!(
                "zeesm is busy with another change of its networks or radios: try again in a moment. zeesm: {said}"
            ),
            false,
        )
    } else if any(&[
        "revision_conflict",
        "configuration_changed",
        "creation_snapshot_changed",
        "attach_snapshot_changed",
    ]) {
        (
            "The networks changed meanwhile".to_owned(),
            format!(
                "zeesm's networks changed while HomeSM set this radio up: try again. zeesm: {said}"
            ),
            false,
        )
    } else if any(&["creation_unresolved", "restore_unresolved"]) {
        (
            "The radio is held by an unfinished network".to_owned(),
            format!(
                "A network was begun on the radio at {at} and not finished, and zeesm changes nothing on that radio until it is finished or removed. Choose another radio, or start \"Set up the Zigbee network\" again to finish it or drop it. zeesm: {said}"
            ),
            false,
        )
    } else {
        (
            format!("{doing} did not succeed"),
            format!("At {at}: {said}"),
            true,
        )
    };
    Problem {
        title,
        text,
        settings,
    }
}

/// Why a creation or a restore was not finished, in plain words.
fn unfinished_reason(refusal: &Refusal) -> String {
    let codes = [refusal.cause.as_deref(), refusal.code.as_deref()];
    let any = |names: &[&str]| codes.iter().flatten().any(|c| names.contains(c));
    if any(&["interrupted"]) {
        "zeesm stopped before the radio finished it".to_owned()
    } else if any(&["coordinator_inspection_failed", "connection_failed"]) {
        "the radio did not answer".to_owned()
    } else if any(&["creation_target_changed"]) {
        "the radio now answers with another address or firmware than when it began".to_owned()
    } else if any(&["operation_expired"]) {
        "it took longer than its time allows".to_owned()
    } else if any(&["creation_unresolved"]) {
        "the radio did not finish forming it, or did not confirm its keys".to_owned()
    } else if any(&["restore_unresolved"]) {
        "the radio did not confirm the network's keys and devices".to_owned()
    } else {
        super::clip_to(refusal.message.clone(), 300)
    }
}

/// A creation's channel and identifiers, as its operation reports them.
#[derive(Clone, Debug, PartialEq)]
struct Creation {
    channel: u64,
    pan_id: Option<u64>,
    extended_pan_id: Option<String>,
}

/// A network the set-up added and began and did not finish: a creation zeesm keeps to finish
/// (its plan pins the network's settings and blocks any read of its radio), or a restore it
/// could not confirm.
#[derive(Clone, Debug, PartialEq)]
struct Unfinished {
    network: Uuid,
    /// The radio its settings name.
    radio: Radio,
    /// A creation's channel and identifiers; none for a restore, or a creation whose
    /// operation does not report them.
    creation: Option<Creation>,
    restore: bool,
    /// Why it was not finished, in plain words.
    reason: String,
}

impl Unfinished {
    /// The network's unresolved creation or restore, from its settings and the operation its
    /// record names; none when that operation is no creation or restore, or ended.
    fn of(settings: &crate::config::NetworkConfig, operation: &Value) -> Option<Self> {
        if operation["status"] != "unknown" {
            return None;
        }
        let restore = match operation["action"].as_str()? {
            "network.create" | crate::formation::RESET => false,
            crate::coordinator_recovery::IMPORT | "network.recover" => true,
            _ => return None,
        };
        let planned = &operation["result"]["creation"];
        let creation = planned["channel"]
            .as_u64()
            .filter(|_| !restore)
            .map(|channel| Creation {
                channel,
                pan_id: planned["pan_id"].as_u64(),
                extended_pan_id: planned["extended_pan_id"].as_str().map(str::to_owned),
            });
        let serial = match &settings.serial {
            Some(serial) => Some((serial.baud, flow_id(&serial.flow_control)?)),
            None => None,
        };
        Some(Self {
            network: settings.id,
            radio: (settings.backend.clone(), settings.transport.clone(), serial),
            creation,
            restore,
            reason: unfinished_reason(&Refusal::of(operation)),
        })
    }

    /// Whether `holds`, the network a radio holds, is the one this creation began on it.
    fn left(&self, holds: &Value) -> bool {
        self.creation.as_ref().is_some_and(|creation| {
            creation
                .pan_id
                .is_some_and(|pan| holds["pan_id"].as_u64() == Some(pan))
                && creation.extended_pan_id.as_deref().is_some_and(|extended| {
                    holds["extended_pan_id"]
                        .as_str()
                        .is_some_and(|held| held.eq_ignore_ascii_case(extended))
                })
        })
    }

    /// The choice of what to do with it.
    fn step(&self) -> Step {
        let at = place(&self.radio.1);
        let mut choices = Vec::new();
        let (title, text) = if self.restore {
            (
                "The network's restore was not finished",
                format!(
                    "HomeSM began restoring a network onto the radio at {at}, and the restore was not finished: {}. zeesm changes nothing on that radio until the restore is checked or dropped.",
                    self.reason
                ),
            )
        } else {
            let channel = self
                .creation
                .as_ref()
                .map(|c| format!(" on channel {}", c.channel))
                .unwrap_or_default();
            (
                "The new Zigbee network was not finished",
                format!(
                    "HomeSM began a new Zigbee network{channel} on the radio at {at}, and it was not finished: {}. zeesm keeps its channel and keys until it is finished or dropped, and changes nothing else on that radio meanwhile. No device was paired with it yet.",
                    self.reason
                ),
            )
        };
        if let Some(creation) = &self.creation {
            choices.push(Choice::new("resume", "Finish making it").text(format!(
                "The radio forms the same network, on channel {} with the same keys.",
                creation.channel
            )));
        }
        choices.push(choice(
            "fresh",
            if self.restore {
                "Start again on this radio"
            } else {
                "Start a fresh network on this radio"
            },
            Some(if self.restore {
                "HomeSM drops the unfinished restore and reads the radio again: restore the backup again, make a new network or take over what it holds."
            } else {
                "HomeSM drops the unfinished network and makes a new one with new keys; what the unfinished one left on the radio is erased."
            }),
        ));
        choices.push(choice(
            "other",
            "Choose another radio",
            Some("HomeSM drops the unfinished network and leaves the radio as it is."),
        ));
        Step::choice(title, Some(text), choices)
    }
}

/// A flow control's id as the radio's settings hold it.
fn flow_id(flow: &str) -> Option<&'static str> {
    FLOW_CONTROL
        .iter()
        .find(|(id, _)| *id == flow)
        .map(|(id, _)| *id)
}

struct Found {
    network: Uuid,
    /// The network the radio holds (`channel`, `pan_id`, `extended_pan_id`), or null.
    holds: Value,
    firmware: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_module_has_no_radio_and_no_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let config = load_config(dir.path()).unwrap();
        assert!(config.networks.is_empty());
        assert_eq!(config.data_dir, dir.path().join("zeesm"));
        // Nothing is downloaded: the firmware folder is the only update source.
        assert!(config.ota.index_sources.is_empty());
        assert_eq!(
            config.ota.local_directories,
            [dir.path().join("firmware").to_str().unwrap()]
        );
        assert!(!config.mqtt.enabled);
        assert!(!config.ui.enabled);
        let text = toml::to_string(&config).unwrap();
        write_config(dir.path(), &text).unwrap();
        assert!(load_config(dir.path()).unwrap().networks.is_empty());
    }

    #[test]
    fn choices_are_read_from_either_key() {
        let mut input = Map::new();
        input.insert("choice".into(), json!("network"));
        assert_eq!(chosen(&input).as_deref(), Some("network"));
        let mut input = Map::new();
        input.insert("id".into(), json!("new"));
        assert_eq!(chosen(&input).as_deref(), Some("new"));
    }

    #[test]
    fn every_protocol_of_this_build_is_offered_by_its_plain_name() {
        let offered: Vec<&str> = protocols().map(|(backend, _)| backend).collect();
        for (backend, name) in PROTOCOLS {
            let built = crate::formation::attach_supported(backend);
            assert_eq!(offered.contains(&backend), built, "{backend}");
            assert_eq!(protocol_backend(name), built.then_some(backend));
            assert_eq!(protocol_backend(backend), built.then_some(backend));
        }
        assert_eq!(protocol_backend("Texas Instruments"), None);
        assert_eq!(
            protocol_backend("zhs"),
            None,
            "ZigbeeHostStack takes over no network"
        );
    }

    fn row(place: Place, settings: search::Settings) -> Row {
        Row {
            title: "SMHUB radio 2".into(),
            place,
            what: Some("Silicon Labs EFR32MG21".into()),
            mark: Mark::Good,
            found:
                "Zigbee coordinator firmware EmberZNet 7.4.4.0 (EZSP 13) at 460800 baud: EmberZNet"
                    .into(),
            firmware: Some("EmberZNet 7.4.4.0 (EZSP 13)".into()),
            zigbee: Some("Zigbee 3.0".into()),
            offered: true,
            settings,
            known: true,
            sweep: None,
            left_out: false,
        }
    }

    #[cfg(all(feature = "radio-znp", feature = "radio-ezsp"))]
    #[test]
    fn a_reading_fills_the_settings_and_the_person_may_change_them() {
        let ember = row(
            Place::Serial("/dev/ttyS2".into()),
            search::Settings {
                backend: Some("ezsp"),
                baud: 460_800,
                flow: "hardware",
            },
        );
        let form = radio_form(&Pick::of(&ember));
        let fields = &form["properties"];
        assert_eq!(fields["port"]["default"], "/dev/ttyS2");
        assert_eq!(fields["protocol"]["default"], PROTOCOLS[1].1);
        assert_eq!(fields["speed"]["default"], "460800");
        // The flow control the radio answered with.
        assert_eq!(fields["flow_control"]["default"], "Hardware (RTS/CTS)");
        assert_eq!(fields["other_speed"].get("default"), None);
        assert_eq!(
            fields["speed"]["enum"],
            json!(["115200", "230400", "460800", "921600", OTHER_SPEED])
        );
        // A speed outside the usual ones is typed.
        let slow = Pick::Serial {
            port: "/dev/ttyUSB0".into(),
            backend: Some("znp"),
            baud: 57600,
            flow: "none",
        };
        let form = radio_form(&slow);
        assert_eq!(form["properties"]["speed"]["default"], OTHER_SPEED);
        assert_eq!(form["properties"]["other_speed"]["default"], 57600);
        assert_eq!(form["properties"]["flow_control"]["default"], "None");
        // By hand: an empty port and the first protocol.
        let by_hand = radio_form(&Pick::serial());
        assert_eq!(by_hand["properties"]["port"]["default"], "");
        assert_eq!(by_hand["properties"]["protocol"]["default"], PROTOCOLS[0].1);
        // A network coordinator's address, port and protocol.
        let slzb = row(
            Place::Network {
                host: "192.168.1.40".into(),
                port: 7638,
            },
            search::Settings {
                backend: Some("znp"),
                baud: 115_200,
                flow: "none",
            },
        );
        let form = radio_form(&Pick::of(&slzb));
        assert_eq!(form["properties"]["address"]["default"], "192.168.1.40");
        assert_eq!(form["properties"]["port"]["default"], 7638);
        assert_eq!(form["properties"]["protocol"]["default"], PROTOCOLS[0].1);
    }

    /// A radio the reading identified is connected to with what answered, the settings its
    /// form would show; the form filled again from what was tried shows the same.
    #[cfg(all(feature = "radio-znp", feature = "radio-ezsp"))]
    #[tokio::test]
    async fn an_identified_radio_connects_with_what_answered_and_its_form_shows_that() {
        let ember = row(
            Place::Serial("/dev/ttyS2".into()),
            search::Settings {
                backend: Some("ezsp"),
                baud: 460_800,
                flow: "hardware",
            },
        );
        let pick = Pick::of(&ember);
        let radio = Conversation::radio(&pick, &pick.answers()).await.unwrap();
        assert_eq!(
            radio,
            (
                "ezsp".to_owned(),
                "serial:/dev/ttyS2".to_owned(),
                Some((460_800, "hardware"))
            )
        );
        assert_eq!(Pick::tried(&radio), pick);
        // A speed typed as another speed, and no flow control.
        let slow = Pick::Serial {
            port: "COM3".into(),
            backend: Some("znp"),
            baud: 57_600,
            flow: "none",
        };
        let radio = Conversation::radio(&slow, &slow.answers()).await.unwrap();
        assert_eq!(radio.2, Some((57_600, "none")));
        assert_eq!(Pick::tried(&radio), slow);
        // A network coordinator at its address and port.
        let slzb = Pick::Network {
            address: "192.168.1.40".into(),
            port: 7638,
            backend: Some("znp"),
        };
        let radio = Conversation::radio(&slzb, &slzb.answers()).await.unwrap();
        assert_eq!(
            radio,
            ("znp".to_owned(), "tcp:192.168.1.40:7638".to_owned(), None)
        );
        assert_eq!(Pick::tried(&radio), slzb);
        let form = radio_form(&Pick::tried(&radio));
        assert_eq!(form["properties"]["address"]["default"], "192.168.1.40");
        assert_eq!(form["properties"]["port"]["default"], 7638);
    }

    /// zeesm's refusals and radio failures read as what happened, with whether the radio's
    /// settings may help: a radio that does not answer is not an unfinished network, and an
    /// unfinished network is not a radio that does not answer.
    #[test]
    fn refusals_and_radio_failures_say_what_happened() {
        let silent = Refusal::refused(
            "coordinator_inspection_failed",
            "Could not read the coordinator; nothing was changed.",
        );
        let said = problem(&silent, "192.168.1.40:6638", READING);
        assert_eq!(said.title, "The radio did not answer");
        assert_eq!(
            said.text,
            "Nothing answered as a Zigbee coordinator at 192.168.1.40:6638. Check that the radio is plugged in or switched on and can be reached, that it runs Zigbee coordinator firmware, and that its protocol, speed and flow control are the ones its firmware uses. zeesm: Could not read the coordinator; nothing was changed."
        );
        assert!(said.settings);
        for (code, message) in [
            (
                "creation_unresolved",
                "Reconcile network creation before changing this network.",
            ),
            (
                "restore_unresolved",
                "Resolve coordinator restoration before changing its network settings.",
            ),
        ] {
            let held = problem(&Refusal::refused(code, message), "COM4", READING);
            assert_eq!(
                held.title, "The radio is held by an unfinished network",
                "{code}"
            );
            assert!(
                held.text
                    .starts_with("A network was begun on the radio at COM4 and not finished"),
                "{held:?}"
            );
            assert!(!held.text.contains("did not answer"), "{held:?}");
            assert!(!held.settings, "{code}");
        }
        // An operation left unresolved reads as what caused it.
        let unresolved = Refusal::of(&json!({"status":"unknown","error":{
            "code":"creation_unresolved","cause":"coordinator_inspection_failed",
            "message":"Network creation needs reconciliation before starting."}}));
        assert_eq!(
            problem(&unresolved, "COM4", "Making the network").title,
            "The radio did not answer"
        );
        assert_eq!(unfinished_reason(&unresolved), "the radio did not answer");
        let readback = Refusal::of(&json!({"status":"unknown","error":{
            "code":"creation_unresolved","cause":"creation_unresolved","message":"…"}}));
        assert_eq!(
            unfinished_reason(&readback),
            "the radio did not finish forming it, or did not confirm its keys"
        );
        // Anything else names the step, with zeesm's words.
        let other = problem(
            &Refusal::from("the module is stopping"),
            "COM4",
            "Making the network",
        );
        assert_eq!(
            (other.title.as_str(), other.text.as_str()),
            (
                "Making the network did not succeed",
                "At COM4: the module is stopping"
            )
        );
        assert_eq!(
            problem(
                &Refusal::refused("management_busy", "busy"),
                "COM4",
                READING
            )
            .title,
            "zeesm is busy"
        );
    }

    /// A creation zeesm left unresolved is offered to be finished with its channel, started
    /// afresh or left for another radio; a restore cannot be made again.
    #[test]
    fn an_unfinished_network_offers_its_ways_on() {
        let settings: crate::config::NetworkConfig = toml::from_str(
            "id = \"0d5b8f63-5f0c-4b8e-9d0e-3f6b2a1c7e45\"\nname = \"Zigbee\"\nbackend = \"znp\"\ntransport = \"tcp:192.168.1.40:6638\"\nmode = \"attach\"\nautostart = false\n",
        )
        .unwrap();
        let creation = json!({"action":"network.create","status":"unknown",
            "result":{"creation":{"channel":20,"pan_id":4660,"extended_pan_id":"0x00A1B2C3D4E5F607"}},
            "error":{"code":"creation_unresolved","cause":"creation_unresolved","message":"Network creation needs reconciliation before starting."}});
        let unfinished = Unfinished::of(&settings, &creation).unwrap();
        assert_eq!(unfinished.network, settings.id);
        assert_eq!(
            unfinished.radio,
            ("znp".to_owned(), "tcp:192.168.1.40:6638".to_owned(), None)
        );
        assert_eq!(
            unfinished.creation,
            Some(Creation {
                channel: 20,
                pan_id: Some(4660),
                extended_pan_id: Some("0x00A1B2C3D4E5F607".into())
            })
        );
        let step = serde_json::to_value(unfinished.step()).unwrap();
        assert_eq!(step["kind"], "choice");
        assert_eq!(step["title"], "The new Zigbee network was not finished");
        assert_eq!(
            step["text"],
            "HomeSM began a new Zigbee network on channel 20 on the radio at 192.168.1.40:6638, and it was not finished: the radio did not finish forming it, or did not confirm its keys. zeesm keeps its channel and keys until it is finished or dropped, and changes nothing else on that radio meanwhile. No device was paired with it yet."
        );
        let ids: Vec<&str> = step["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["resume", "fresh", "other"]);
        // What the creation left on the radio is its own network, and nothing else is.
        assert!(
            unfinished
                .left(&json!({"pan_id":4660,"extended_pan_id":"0x00a1b2c3d4e5f607","channel":20}))
        );
        assert!(
            !unfinished
                .left(&json!({"pan_id":4661,"extended_pan_id":"0x00a1b2c3d4e5f607","channel":20}))
        );
        assert!(
            !unfinished
                .left(&json!({"pan_id":4660,"extended_pan_id":"0x00a1b2c3d4e5f608","channel":20}))
        );
        // An operation that ended, or one that is no creation or restore, leaves nothing
        // unfinished.
        for (status, action) in [
            ("succeeded", "network.create"),
            ("failed", "network.create"),
            ("unknown", "network.start"),
        ] {
            let operation =
                json!({"action":action,"status":status,"result":creation["result"].clone()});
            assert_eq!(
                Unfinished::of(&settings, &operation),
                None,
                "{status} {action}"
            );
        }
        // A restore is dropped or left, not made again.
        let restore = json!({"action":"backup.import_coordinator","status":"unknown",
            "error":{"code":"restore_unresolved","message":"…"}});
        let unfinished = Unfinished::of(&settings, &restore).unwrap();
        assert!(unfinished.restore && unfinished.creation.is_none());
        let step = serde_json::to_value(unfinished.step()).unwrap();
        assert_eq!(step["title"], "The network's restore was not finished");
        let ids: Vec<&str> = step["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["fresh", "other"]);
    }

    #[cfg(all(feature = "radio-znp", feature = "radio-ezsp"))]
    #[tokio::test]
    async fn the_settings_take_a_chosen_or_typed_speed_and_a_flow_control() {
        let pick = Pick::serial();
        let input = |fields: Value| fields.as_object().unwrap().clone();
        let settings = Conversation::radio(
            &pick,
            &input(json!({"port":"/dev/ttyS2","protocol":PROTOCOLS[1].1,"speed":"460800","flow_control":"Hardware (RTS/CTS)"})),
        )
        .await;
        assert_eq!(
            settings,
            Ok((
                "ezsp".into(),
                "serial:/dev/ttyS2".into(),
                Some((460_800, "hardware"))
            ))
        );
        let typed = Conversation::radio(
            &pick,
            &input(json!({"port":"/dev/ttyUSB0","protocol":"znp","speed":OTHER_SPEED,"other_speed":57600,"flow_control":"none"})),
        )
        .await;
        assert_eq!(
            typed,
            Ok((
                "znp".into(),
                "serial:/dev/ttyUSB0".into(),
                Some((57600, "none"))
            ))
        );
        for wrong in [
            json!({"port":"/dev/ttyUSB0","protocol":"znp","speed":OTHER_SPEED,"other_speed":12345,"flow_control":"None"}),
            json!({"port":"/dev/ttyUSB0","protocol":"znp","speed":"fast","flow_control":"None"}),
            json!({"port":"/dev/ttyUSB0","protocol":"znp","speed":"115200","flow_control":"RTS"}),
            json!({"port":"","protocol":"znp","speed":"115200","flow_control":"None"}),
            json!({"port":"/dev/ttyUSB0","protocol":"Texas Instruments","speed":"115200","flow_control":"None"}),
        ] {
            assert!(
                Conversation::radio(&pick, &input(wrong.clone()))
                    .await
                    .is_err(),
                "{wrong}"
            );
        }
    }

    #[test]
    fn the_list_offers_radios_and_shows_each_reading_in_its_table() {
        use crate::coordinator_discovery::{Found, Report, Scan};
        use crate::radio_check::{Finding, Identification};
        use crate::radio_sweep::{Reading, State, Update};
        let board = |name: &str, path: &str, chip: &str, backend| Found {
            connection: "serial",
            source: "board",
            name: name.into(),
            vendor: Some("SMLIGHT".into()),
            chips: vec![chip.into()],
            backend: Some(backend),
            path: Some(path.into()),
            ..Found::default()
        };
        let read =
            |transport: &str, finding, driver: Option<&str>, firmware: Option<&str>| Reading {
                label: String::new(),
                transport: transport.into(),
                state: State::Read {
                    identification: Box::new(Identification {
                        finding,
                        driver: driver.map(Into::into),
                        detected_driver: None,
                        firmware: firmware.map(Into::into),
                        firmware_version: firmware.and_then(crate::firmware_label::label),
                        zigbee_version: firmware.and_then(crate::firmware_label::zigbee_version),
                        zigbee4_keys: None,
                        ieee: None,
                        chip: None,
                        reason: (finding == Finding::Unreachable)
                            .then(|| "connection_failed".into()),
                        holder: None,
                        checked_at: "2026-11-08T14:03:21Z".into(),
                    }),
                    serial: Some(crate::config::Serial {
                        baud: 115_200,
                        flow_control: "none".into(),
                    }),
                    asked: Some("znp"),
                    swept: None,
                    unknown: false,
                },
            };
        let search = Search {
            report: Report {
                coordinators: vec![
                    board("SMHUB radio 1", "/dev/ttyS1", "TI CC2652P", "znp"),
                    board(
                        "SMHUB radio 2",
                        "/dev/ttyS2",
                        "Silicon Labs EFR32MG21",
                        "ember",
                    ),
                ],
                added: vec![],
                already_added: 0,
                network: Scan::Searched,
                usb: Scan::Searched,
                address: None,
                container: false,
                board: Some("SMHUB"),
            },
            readings: vec![
                Update {
                    key: "/dev/ttyS1".into(),
                    unknown_kind: false,
                    readings: vec![read(
                        "serial:/dev/ttyS1",
                        Finding::ZigbeeCoordinator,
                        Some("znp"),
                        Some("ZNP/1.1/2.7.1/20250321"),
                    )],
                },
                Update {
                    key: "/dev/ttyS2".into(),
                    unknown_kind: false,
                    readings: vec![read("serial:/dev/ttyS2", Finding::Unreachable, None, None)],
                },
            ],
            used: vec![],
            elapsed: std::time::Duration::from_millis(9400),
            swept: vec![],
            left_out: vec![],
        };
        let step = serde_json::to_value(radio_step(&search, None)).unwrap();
        let ids: Vec<&str> = step["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        // Both radios are offered: one that could not be reached may be set up by hand, or left
        // out of the searches.
        assert_eq!(
            ids,
            [
                "found:0", "found:1", "leave:1", "search", "address", "serial", "network"
            ]
        );
        assert_eq!(
            (&step["choices"][2]["title"], &step["choices"][2]["text"]),
            (
                &json!("Leave SMHUB radio 2 out"),
                &json!(
                    "HomeSM does not ask /dev/ttyS2 when it searches; you can ask it again from this list."
                )
            ),
            "{step}"
        );
        assert!(
            step["choices"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("/dev/ttyS1, TI CC2652P: Zigbee coordinator firmware Z-Stack 3.x.0"),
            "{step}"
        );
        // Four columns that help to choose: the port, what answered and when are in each
        // choice's text, the Zigbee generation in the firmware's.
        let columns: Vec<(&str, &str)> = step["table"]["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["id"].as_str().unwrap(), c["title"].as_str().unwrap()))
            .collect();
        assert_eq!(
            columns,
            [
                ("radio", "Radio"),
                ("what", "What it is"),
                ("firmware", "Firmware"),
                ("found", "Result")
            ],
            "{step}"
        );
        assert_eq!(step["table"]["columns"][3]["key"], "result");
        let rows = step["table"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["found"]["status"], "ok");
        assert_eq!(rows[0]["radio"]["text"], "SMHUB radio 1");
        assert_eq!(rows[0]["what"]["text"], "TI CC2652P");
        assert_eq!(
            rows[0]["firmware"]["text"],
            "Z-Stack 3.x.0 build 20250321 (2.7.1), Zigbee 3.0"
        );
        for gone in ["place", "zigbee", "checked"] {
            assert_eq!(rows[0].get(gone), None, "{gone}: {step}");
        }
        assert_eq!(rows[1]["found"]["status"], "failed");
        assert_eq!(rows[1]["found"]["text"], "The port could not be opened");
        assert_eq!(rows[1].get("firmware"), None);
        let text = step["text"].as_str().unwrap();
        assert!(
            text.starts_with("HomeSM searched for 9 s: network coordinators, USB adapters and the radios of this SMHUB. It read the firmware of 2 radio(s)"),
            "{text}"
        );
    }
}
