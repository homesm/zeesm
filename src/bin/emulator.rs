//! Independent coordinator emulator: real TCP boundary, deterministic state and fault injection.
#[path = "fixtures/button.rs"]
mod button_fixture;
#[path = "fixtures/color.rs"]
mod color_fixture;
#[path = "fixtures/ota.rs"]
mod ota_fixture;
#[path = "fixtures/restore.rs"]
mod restore_fixture;
#[path = "fixtures/security.rs"]
mod security_fixture;
use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde_json::{Value, json};
use std::{collections::BTreeMap, net::SocketAddr, sync::Arc};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Mutex,
};
use uuid::Uuid;
use zeesm::install_code::{InstallCode, Secret};
use zeesm::radio::{Descriptor, Reply, Report, Request, read_frame, write_frame};

#[derive(Parser)]
struct Cli {
    /// Persist emulator security state in a private directory; refuse incompatible existing state.
    #[arg(long)]
    security_state: Option<std::path::PathBuf>,
    /// Devices report node descriptors: the first device a Zigbee PRO 2023 (Zigbee 4.0)
    /// stack, the others Zigbee PRO 2017 (Zigbee 3.0).
    #[arg(long)]
    node_descriptors: bool,
    /// Start a new fixture uncommissioned. Existing persisted state takes precedence.
    #[arg(long)]
    blank: bool,
    #[arg(long,default_value="normal",value_parser=["normal","stall","invalid-page","wrong-identity"])]
    backup_mode: String,
    #[arg(long, default_value_t = 0)]
    backup_delay_ms: u64,
    /// Hold each coordinator backup read until this file exists, so a test can act while a
    /// capture is in progress without racing the clock; at most 60 seconds.
    #[arg(long)]
    backup_gate: Option<std::path::PathBuf>,
    /// Hold each `diagnostics.scan` until this file exists, so a test can queue commands behind
    /// a scan in flight without racing the clock; the scan fails after 60 seconds without it.
    #[arg(long)]
    scan_gate: Option<std::path::PathBuf>,
    #[arg(long, default_value_t = 0, value_parser=clap::value_parser!(u64).range(0..=2000))]
    restore_delay_ms: u64,
    /// Neighbor-table behaviour; `missing-last` leaves the last device out of every table,
    /// as a device that joined after the scan would be.
    #[arg(long,default_value="normal",value_parser=["normal","unreachable","partial","invalid-page","stall","missing-last"])]
    topology_mode: String,
    #[arg(long,default_value="basic",value_parser=["basic","twelve-properties"])]
    workload: String,
    #[arg(long,default_value="normal",value_parser=["normal","reports","completion","frame"])]
    inbound_fault: String,
    #[arg(long)]
    color_capabilities: Option<u16>,
    /// The first device answers On/Off StartUpOnOff (0x4003) with this value.
    #[arg(long)]
    start_up_on_off: Option<u8>,
    #[arg(long)]
    stall_toggle_reply: bool,
    #[arg(long, default_value="normal",value_parser=["normal","reject","drop"])]
    leave_response: String,
    /// How an emulated router answers a permit-joining request sent to it.
    #[arg(long, default_value="normal",value_parser=["normal","reject"])]
    router_pairing_response: String,
    /// The emulated coordinator takes no install codes, like an adapter without support.
    #[arg(long)]
    no_install_codes: bool,
    #[arg(long,default_value="normal",value_parser=["normal","wrong-device","invalid","changed"])]
    interview_result_mode: String,
    /// The reports a command's completion carries. `late` sends them in their own frame
    /// 300 ms after the completion, as a device that reports after its acknowledgement.
    #[arg(long,default_value="normal",value_parser=["normal","none","unrelated","mismatch","unknown","invalid","late"])]
    completion_report_mode: String,
    #[arg(long)]
    standard_capabilities: bool,
    #[arg(long)]
    invalid_standard_values: bool,
    /// Write the bound listen address to this file once listening, replacing it atomically,
    /// so a caller can listen on port 0 and learn the port without a selection race.
    #[arg(long)]
    ready_file: Option<std::path::PathBuf>,
    #[arg(long, default_value = "127.0.0.1:9088")]
    listen: SocketAddr,
    #[arg(long, default_value = "fdc49662-98a4-47ed-a3ed-8dbd045c3e2d")]
    network_id: Uuid,
    /// The channel the network starts on; persisted state takes precedence.
    #[arg(long, default_value_t = 15, value_parser = clap::value_parser!(u8).range(11..=26))]
    channel: u8,
    /// The emulated coordinator's IEEE address (16 hexadecimal digits); device n has this
    /// address plus n, so that the emulators of several networks hold devices of their own.
    #[arg(long, default_value = "00124b0000000000", value_parser = parse_ieee)]
    ieee_base: u64,
    #[arg(long)]
    drop_first_toggle_reply: bool,
    #[arg(long, default_value_t = 0)]
    delay_ms: u64,
    #[arg(long, default_value_t = 2)]
    devices: usize,
    #[arg(long, default_value_t = 0)]
    reports_per_second: u32,
    /// Additional standard input clusters on the first device (comma-separated hex IDs),
    /// served by a generic typed attribute store.
    #[arg(long, value_delimiter = ',', value_parser = parse_cluster)]
    extra_clusters: Vec<u16>,
    /// Device simulation: standard attributes the first device lacks (comma-separated
    /// `cluster:attribute` hex pairs). Reads answer them with UNSUPPORTED_ATTRIBUTE (0x86)
    /// and writes are refused with that status.
    #[arg(long, value_delimiter = ',', value_parser = parse_attribute)]
    unsupported_attributes: Vec<(u16, u16)>,
    /// Device simulation: the first device's software build ID.
    #[arg(long)]
    firmware: Option<String>,
    /// Device simulation: the first device's Basic application version, as its interview
    /// reads it.
    #[arg(long)]
    application_version: Option<u8>,
    /// Device simulation: output (client) clusters of the first device, as a remote has.
    #[arg(long, value_delimiter = ',', value_parser = parse_cluster)]
    output_clusters: Vec<u16>,
    /// Measurement control: re-read the report rate from this file once per second.
    #[arg(long)]
    rate_file: Option<std::path::PathBuf>,
    /// Device simulation: the first device is a Tuya TS0601 with this manufacturer name,
    /// serving datapoint writes and queries on cluster 0xEF00.
    #[arg(long)]
    tuya: Option<String>,
    /// Device simulation: the first device reports this "MANUFACTURER:MODEL" identity and
    /// stores manufacturer-specific attribute writes on any cluster without a definition.
    #[arg(long)]
    identity: Option<String>,
    /// Device simulation: when this JSON array of {endpoint, cluster, attribute, value}
    /// changes, store the values on the first device, or on the device an entry's `ieee`
    /// names, and report them. Entries with a `command` (and `payload_hex`, optional
    /// `manufacturer`, `server_to_client` and `sequence`) are sent as device-originated cluster
    /// commands.
    #[arg(long)]
    attribute_file: Option<std::path::PathBuf>,
    #[arg(long)]
    multi_endpoint: bool,
    /// Device simulation: battery levels in half-percent units (0-200, 255 for an unknown
    /// reading) for the first devices, in order; each listed device gains the Power
    /// Configuration cluster and reports its level.
    #[arg(long, value_delimiter = ',')]
    battery_levels: Vec<u8>,
    /// Device simulation: further endpoints of the first device (comma-separated IDs), each
    /// with On/Off and the extra clusters, as a multi-gang switch has.
    #[arg(long, value_delimiter = ',')]
    extra_endpoints: Vec<u8>,
    /// Device simulation: one more device of the first device's kind, with the same model
    /// and clusters and its own IEEE address, as a replacement for it.
    #[arg(long)]
    twin: bool,
    /// Device simulation: devices whose IEEE addresses this file lists, one per line, do
    /// not answer group or binding requests. The file is read for every command.
    #[arg(long)]
    silent_file: Option<std::path::PathBuf>,
    /// Device simulation: every command to a device this file lists fails as undelivered.
    /// Each line holds an IEEE address and a cause (`no_ack`, `channel_busy`, `no_route`,
    /// `no_response`, `expired`, `coordinator_busy` or `other`); the file is read for every
    /// command.
    #[arg(long)]
    undelivered_file: Option<std::path::PathBuf>,
    /// Device simulation: devices whose IEEE addresses this file lists, one per line, lose
    /// their group memberships, bindings and stored scenes, as after a factory reset or a
    /// change by another controller. The file is read before each command and deleted then.
    #[arg(long)]
    reset_file: Option<std::path::PathBuf>,
    /// Coordinator simulation: the coordinator's device inventory also lists the coordinator
    /// itself (its own IEEE address), as a coordinator's address table holds its own entry.
    #[arg(long)]
    coordinator_listed: bool,
    /// Emulate a standard remote and send this many bounded test frames.
    #[arg(long, default_value_t = 0)]
    button_events: u32,
    /// Device simulation: the first device is a battery dimmer remote sending On/Off, Level
    /// Control and Color Control commands, and the third device also dims, so the lights
    /// accept different commands.
    #[arg(long)]
    remote: bool,
    /// Device simulation: the first device sleeps through this many binding requests, which
    /// fail as unanswered, as a battery remote does until a button press wakes it.
    #[arg(long, default_value_t = 0)]
    asleep_binding_requests: u32,
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u64).range(1..=1000))]
    button_interval_ms: u64,
    /// OTA Upgrade client behaviour of the first device.
    #[arg(long, default_value="normal", value_parser=["normal","none","reject","stall","no-apply","page"])]
    ota_mode: String,
    #[arg(long, default_value_t = 0x1234)]
    ota_manufacturer: u16,
    #[arg(long, default_value_t = 0x5678)]
    ota_image_type: u16,
    #[arg(long, default_value_t = 0x0100_0000)]
    ota_version: u32,
    /// Device simulation: the end devices (`--node-descriptors`) are OTA clients that sleep,
    /// with the first device's manufacturer and image type and this file version. Each answers
    /// the read of its OTA client attributes only within 3 s after it sent a frame from
    /// `--attribute-file`, as a sleeping device's parent holds a request only until the device
    /// next polls; otherwise the read goes unanswered.
    #[arg(long)]
    sleepy_ota_version: Option<u32>,
    /// Write the bytes the fixture received, for transfer integrity checks.
    #[arg(long)]
    ota_received: Option<std::path::PathBuf>,
    /// The OTA client's radio link (fixtures/ota.rs): percent of its requests, and of the
    /// replies to them, lost on the way.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=90))]
    ota_loss_percent: u8,
    /// Percent of the blocks following an Image Page's first block that are lost.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=90))]
    ota_page_loss_percent: u8,
    /// Seed of the loss decisions, so that a run repeats.
    #[arg(long, default_value_t = 1)]
    ota_loss_seed: u64,
    /// A sleepy client polls its parent this often and hears replies only then; 0 listens
    /// all the time. Page mode asks for blocks at this spacing.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u64).range(0..=10_000))]
    ota_poll_ms: u64,
    /// The client sleeps this long, once, when it holds half the image; 0 never.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u64).range(0..=3_600_000))]
    ota_sleep_ms: u64,
    /// From this image offset on the client hears nothing; its requests still arrive.
    #[arg(long)]
    ota_deaf_after: Option<u32>,
    /// Tries per request before the client abandons the download.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(1..=20))]
    ota_attempts: u32,
    /// How long each try waits for its reply.
    #[arg(long, default_value_t = 2000, value_parser = clap::value_parser!(u64).range(100..=30_000))]
    ota_timeout_ms: u64,
    /// Write what the client sent and heard (JSON) here.
    #[arg(long)]
    ota_trace: Option<std::path::PathBuf>,
}
struct State {
    transmit_power_dbm: i8,
    restore_delay_ms: u64,
    backup_mode: String,
    backup_delay_ms: u64,
    backup_gate: Option<std::path::PathBuf>,
    scan_gate: Option<std::path::PathBuf>,
    security: security_fixture::Security,
    ownership: restore_fixture::Ownership,
    topology_mode: String,
    inbound_fault: String,
    colors: BTreeMap<(String, u8), color_fixture::Color>,
    color_capabilities: u16,
    stall_toggle_reply: bool,
    permit_join_seconds: u64,
    pairing: Pairing,
    leave_response: String,
    interview_result_mode: String,
    completion_report_mode: String,
    reporting: BTreeMap<(String, u8, u16, u16), Value>,
    levels: BTreeMap<(String, u8), u8>,
    /// Battery Percentage Remaining per device IEEE address.
    batteries: BTreeMap<String, u8>,
    invalid_standard_values: bool,
    network: Uuid,
    security_revision: Uuid,
    switches: BTreeMap<(String, u8), bool>,
    devices: Vec<Descriptor>,
    actuations: u64,
    dropped: bool,
    drop_first: bool,
    delay: u64,
    seen: BTreeMap<Uuid, Value>,
    groups: BTreeMap<u16, Vec<Value>>,
    bindings: BTreeMap<String, Value>,
    scenes: BTreeMap<(u16, u8, String, u8), Value>,
    report_rate: u32,
    rate_file: Option<std::path::PathBuf>,
    attribute_file: Option<std::path::PathBuf>,
    report_sequence: usize,
    button_events: u32,
    button_interval_ms: u64,
    asleep_binding_requests: u32,
    ota_mode: String,
    ota_manufacturer: u16,
    ota_image_type: u16,
    ota_version: Arc<Mutex<u32>>,
    /// The first device's OTA file version at start; its software build changes once another
    /// image is applied.
    ota_start_version: u32,
    /// The file version of the sleeping OTA clients (`--sleepy-ota-version`).
    sleepy_ota_version: Option<u32>,
    /// When each device last sent a frame from `--attribute-file`, by IEEE address.
    woke: BTreeMap<String, tokio::time::Instant>,
    ota_received: Option<std::path::PathBuf>,
    ota_radio: ota_fixture::Radio,
    /// Generic standard-cluster attribute values: (IEEE, endpoint, cluster, attribute).
    generic: BTreeMap<(String, u8, u16, u16), Value>,
    generic_commands: u64,
    /// Tuya time synchronization commands (0x24) the gateway sent unasked.
    tuya_time_pushes: u64,
    /// Identify commands received, and the latest one's device, endpoint and time.
    identify_requests: u64,
    last_identify: Value,
    /// (cluster, attribute) pairs the first device answers as unsupported.
    unsupported_attributes: Vec<(u16, u16)>,
    silent_file: Option<std::path::PathBuf>,
    undelivered_file: Option<std::path::PathBuf>,
    reset_file: Option<std::path::PathBuf>,
    /// The device inventory ends with the coordinator itself (`--coordinator-listed`).
    coordinator_listed: bool,
}
/// The devices the coordinator lists in its inventory: the emulated devices, and with
/// `--coordinator-listed` an entry for the coordinator itself.
fn inventory_listing(s: &State) -> std::borrow::Cow<'_, [Descriptor]> {
    if !s.coordinator_listed {
        return std::borrow::Cow::Borrowed(&s.devices);
    }
    let mut itself = descriptors(1, false, 0).remove(0);
    itself.ieee = s.security.value.identity().coordinator_ieee;
    itself.model = "Emulated coordinator".into();
    itself.clusters = vec![0, 3];
    itself.output_clusters = vec![];
    let mut listing = s.devices.clone();
    listing.push(itself);
    std::borrow::Cow::Owned(listing)
}
/// Permit-joining requests the emulated mesh received: broadcasts to all routers, in order,
/// each router's last unicast duration and the install-code keys given to the trust center.
/// Bounded to the most recent requests.
#[derive(Default)]
struct Pairing {
    broadcasts: std::collections::VecDeque<u64>,
    routers: BTreeMap<String, u64>,
    router_response: String,
    /// The emulated coordinator takes install codes.
    install_codes: bool,
    /// Install-code keys by device IEEE address: the kind, its size in bytes and the first
    /// eight hexadecimal digits of its SHA-256 digest, never the code itself.
    codes: BTreeMap<String, Value>,
}
impl Pairing {
    fn broadcast(&mut self, seconds: u64) {
        if self.broadcasts.len() >= 32 {
            self.broadcasts.pop_front();
        }
        self.broadcasts.push_back(seconds);
        if seconds == 0 {
            self.routers.clear();
        }
    }
    fn unicast(&mut self, router: String, seconds: u64) {
        if self.routers.len() < 64 || self.routers.contains_key(&router) {
            self.routers.insert(router, seconds);
        }
    }
    fn install_code(&mut self, code: &InstallCode) {
        use sha2::{Digest, Sha256};
        let (kind, bytes) = match &code.secret {
            Secret::Code(bytes) => ("code", bytes.as_slice()),
            Secret::Key(key) => ("key", key.as_slice()),
        };
        let fingerprint = hex::encode(&Sha256::digest(bytes)[..4]);
        let ieee = code.ieee_text();
        if self.codes.len() < 64 || self.codes.contains_key(&ieee) {
            let record = json!({"kind":kind,"bytes":bytes.len(),"fingerprint":fingerprint});
            self.codes.insert(ieee, record);
        }
    }
    fn observed(&self) -> Value {
        json!({"broadcasts":self.broadcasts,"routers":self.routers,"install_codes":self.codes})
    }
}
/// IEEE addresses of devices that currently do not answer.
fn silent_devices(s: &State) -> Vec<String> {
    s.silent_file
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| text.lines().map(|l| l.trim().to_owned()).collect())
        .unwrap_or_default()
}
fn silent(devices: &[String], ieee: &str) -> bool {
    devices.iter().any(|v| v == ieee)
}
/// The cause with which commands to a device fail, when the undelivered file lists it.
fn undelivered(s: &State, ieee: &str) -> Result<Option<zeesm::radio::Undelivered>> {
    let Some(path) = &s.undelivered_file else {
        return Ok(None);
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("undelivered file unreadable"),
    };
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(listed), Some(cause)) = (fields.next(), fields.next()) else {
            continue;
        };
        if listed == ieee {
            return serde_json::from_value(json!(cause))
                .map(Some)
                .with_context(|| format!("unknown undelivered cause {cause}"));
        }
    }
    Ok(None)
}
/// Devices the reset file lists forget their group memberships, bindings and stored scenes;
/// the file is consumed.
fn reset_devices(s: &mut State) {
    let Some(path) = s.reset_file.clone() else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    if std::fs::remove_file(&path).is_err() {
        return;
    }
    for ieee in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        for members in s.groups.values_mut() {
            members.retain(|m| m["ieee"] != ieee);
        }
        s.bindings.retain(|_, b| b["source"]["ieee"] != ieee);
        s.scenes.retain(|key, _| key.2 != ieee);
    }
}
/// `device.reconcile` against the emulated tables: each entry is checked and changed only
/// where it differs from the wanted state; a device that does not answer leaves every entry
/// unknown.
/// What an emulated light stores with Store Scene: its own on/off, level and colour now, in
/// the keys `like` names (the colour mode the gateway observed).
fn captured(s: &State, ieee: &str, endpoint: &Value, like: &Value) -> Value {
    let endpoint = endpoint.as_u64().unwrap_or(0) as u8;
    let key = (ieee.to_owned(), endpoint);
    let mut values = like.clone();
    let Some(object) = values.as_object_mut() else {
        return values;
    };
    if object.contains_key("on")
        && let Some(on) = s.switches.get(&key)
    {
        object.insert("on".into(), json!(on));
    }
    if object.contains_key("level")
        && let Some(level) = s.levels.get(&key)
    {
        object.insert("level".into(), json!(level));
    }
    if let Some(color) = s.colors.get(&key) {
        if object.contains_key("color_x") {
            object.insert("color_x".into(), json!(f64::from(color.x) / 65536.0));
            object.insert("color_y".into(), json!(f64::from(color.y) / 65536.0));
        }
        if object.contains_key("color_temperature_mired") {
            object.insert("color_temperature_mired".into(), json!(color.mired));
        }
    }
    values
}

fn reconcile(s: &mut State, ieee: &str, quiet: &[String], plan: &Value) -> Value {
    let answer = |entry: &Value, key: &str, status: &str| json!({key:entry[key],"endpoint":entry["endpoint"],"status":status,"evidence":"emulated table readback"});
    let asleep = silent(quiet, ieee);
    let mut result = json!({"groups":[],"bindings":[],"scenes":[],"truncated":plan["truncated"],"source":"emulator"});
    for entry in plan["groups"].as_array().into_iter().flatten() {
        let status = if asleep {
            "unknown"
        } else {
            let group = entry["zigbee_group_id"].as_u64().unwrap_or(0) as u16;
            let wanted = entry["present"] == true;
            let members = s.groups.entry(group).or_default();
            let held = |members: &Vec<Value>| {
                members
                    .iter()
                    .any(|m| m["ieee"] == ieee && m["endpoint"] == entry["endpoint"])
            };
            if held(members) == wanted {
                "confirmed"
            } else {
                if wanted {
                    members.push(json!({"component_id":entry["component_ids"][0],"ieee":ieee,"endpoint":entry["endpoint"]}));
                } else {
                    members.retain(|m| !(m["ieee"] == ieee && m["endpoint"] == entry["endpoint"]));
                }
                "reapplied"
            }
        };
        result["groups"]
            .as_array_mut()
            .unwrap()
            .push(answer(entry, "group_id", status));
    }
    for entry in plan["bindings"].as_array().into_iter().flatten() {
        let key = entry["binding_id"].as_str().unwrap_or("").to_owned();
        let status = if asleep {
            "unknown"
        } else if s.bindings.contains_key(&key) == (entry["present"] == true) {
            "confirmed"
        } else {
            if entry["present"] == true {
                s.bindings.insert(key, entry.clone());
            } else {
                s.bindings.remove(&key);
            }
            "reapplied"
        };
        result["bindings"]
            .as_array_mut()
            .unwrap()
            .push(answer(entry, "binding_id", status));
    }
    for entry in plan["scenes"].as_array().into_iter().flatten() {
        let key = (
            entry["zigbee_group_id"].as_u64().unwrap_or(0) as u16,
            entry["zigbee_scene_id"].as_u64().unwrap_or(0) as u8,
            ieee.to_owned(),
            entry["endpoint"].as_u64().unwrap_or(0) as u8,
        );
        let in_group = s.groups.get(&key.0).is_some_and(|members| {
            members
                .iter()
                .any(|m| m["ieee"] == ieee && m["endpoint"] == entry["endpoint"])
        });
        let wanted = (entry["present"] == true).then(|| entry["values"].clone());
        let status = if asleep {
            "unknown"
        } else if s.scenes.get(&key) == wanted.as_ref() {
            "confirmed"
        } else if wanted.is_some() && !in_group {
            // A scene is stored only for a group the endpoint belongs to.
            "failed"
        } else {
            match wanted {
                Some(values) => s.scenes.insert(key, values),
                None => s.scenes.remove(&key),
            };
            "reapplied"
        };
        result["scenes"]
            .as_array_mut()
            .unwrap()
            .push(answer(entry, "scene_id", status));
    }
    result
}
/// The attribute a simulated device changes in response to a standard command.
fn command_effect(cluster: u16, command: u8, payload: &[u8]) -> Option<(u16, Value)> {
    Some(match (cluster, command) {
        // Window covering: up/open, down/close, lift and tilt percentages.
        (0x0102, 0) => (8, json!(0)),
        (0x0102, 1) => (8, json!(100)),
        (0x0102, 5) => (8, json!(*payload.first()?)),
        (0x0102, 8) => (9, json!(*payload.first()?)),
        // Door lock: lock and unlock.
        (0x0101, 0) => (0, json!(1)),
        (0x0101, 1) => (0, json!(2)),
        // IAS zone enroll response.
        (0x0500, 0) => (0, json!(1)),
        // On With Timed Off: Tuya switches count the on time down from it.
        (0x0006, 0x42) => (
            0x4001,
            json!(u16::from_le_bytes([*payload.get(1)?, *payload.get(2)?])),
        ),
        _ => return None,
    })
}
/// Plausible last-hop reception for a fixture device: lower device numbers are nearer.
fn fixture_link(ieee: &str) -> zeesm::radio::Link {
    let index = u64::from_str_radix(ieee.trim_start_matches("0x"), 16).unwrap_or(0) % 16;
    zeesm::radio::Link {
        lqi: Some(208 - 8 * index as u8),
        rssi: Some(-48 - 3 * index as i8),
    }
}
/// The Color Control command frame (sequence zero) the daemon encodes for a color action.
fn color_frame(action: &str, arguments: &Value) -> Vec<u8> {
    let mut frame = vec![1, 0];
    match action {
        "color.xy.set" => {
            frame.push(7);
            for key in ["x", "y"] {
                let value = (arguments[key].as_f64().unwrap() * 65536.0).round() as u16;
                frame.extend(value.to_le_bytes());
            }
        }
        "color.hs.set" => {
            let hue = arguments["hue"].as_f64().unwrap() * 254.0 / 360.0;
            let saturation = arguments["saturation"].as_f64().unwrap() * 254.0 / 100.0;
            frame.extend([6, hue.round() as u8, saturation.round() as u8]);
        }
        _ => {
            frame.push(10);
            let mired = arguments["mired"].as_u64().unwrap() as u16;
            frame.extend(mired.to_le_bytes());
        }
    }
    let transition = arguments["transition_ms"].as_u64().unwrap_or(0);
    frame.extend((transition.div_ceil(100) as u16).to_le_bytes());
    frame.extend([0, 0]);
    frame
}
/// Apply a group light command to the confirmed members it was sent to, as their devices
/// would, and return the devices whose state changed.
fn group_lights(
    s: &mut State,
    action: &str,
    arguments: &Value,
    actual: &[Value],
) -> Result<Vec<String>> {
    let mut changed = vec![];
    for member in arguments["members"].as_array().into_iter().flatten() {
        let present = actual
            .iter()
            .any(|v| v["ieee"] == member["ieee"] && v["endpoint"] == member["endpoint"]);
        if !present || member["control"] != true {
            continue;
        }
        let Some(ieee) = member["ieee"].as_str() else {
            continue;
        };
        let endpoint = member["endpoint"].as_u64().unwrap_or(0) as u8;
        let key = (ieee.to_owned(), endpoint);
        if action == "group.level.set" {
            let level = arguments["level"].as_u64().unwrap_or(0).min(254) as u8;
            s.levels.insert(key.clone(), level);
            if arguments["with_on_off"] == true {
                s.switches.insert(key, level != 0);
            }
        } else {
            let frame = color_frame(&action["group.".len()..], arguments);
            let capabilities = s.color_capabilities;
            s.colors
                .get_mut(&key)
                .ok_or_else(|| anyhow::anyhow!("group member has no color control"))?
                .command(&frame, capabilities, "normal")?;
        }
        changed.push(ieee.to_owned());
    }
    Ok(changed)
}
fn parse_cluster(value: &str) -> std::result::Result<u16, String> {
    u16::from_str_radix(value.trim_start_matches("0x"), 16).map_err(|e| e.to_string())
}
fn parse_ieee(value: &str) -> std::result::Result<u64, String> {
    u64::from_str_radix(value.trim_start_matches("0x"), 16).map_err(|e| e.to_string())
}
fn parse_attribute(value: &str) -> std::result::Result<(u16, u16), String> {
    let (cluster, attribute) = value
        .split_once(':')
        .ok_or_else(|| "expected cluster:attribute".to_owned())?;
    Ok((parse_cluster(cluster)?, parse_cluster(attribute)?))
}
/// One encoded attribute write as a report of that attribute decodes it.
fn written_value(attribute: u16, kind: u8, value: &[u8]) -> Option<Value> {
    let mut frame = vec![0x18, 0, 0x0a];
    frame.extend(attribute.to_le_bytes());
    frame.push(kind);
    frame.extend(value);
    let packet = zeesm::backends::zcl::parse(&frame).ok()?;
    zeesm::backends::zcl::attributes(&packet)
        .ok()?
        .into_iter()
        .next()
        .map(|(_, v)| v)
}
/// Default value of a scalar ZCL attribute type for the generic store.
fn generic_default(kind: u16) -> Value {
    match zeesm::zcl_types::json_type(kind) {
        Some("boolean") => json!(false),
        Some("number") => json!(0.0),
        Some("string") => json!(""),
        _ => json!(0),
    }
}
/// Whether the first device lacks this standard attribute (`--unsupported-attributes`).
fn lacks(s: &State, ieee: &str, cluster: u16, attribute: u16) -> bool {
    s.devices[0].ieee == ieee && s.unsupported_attributes.contains(&(cluster, attribute))
}
/// A generic read answered like a Read Attributes Response: stored (or default) values,
/// and UNSUPPORTED_ATTRIBUTE (0x86) for attributes the device lacks.
fn generic_read(s: &mut State, key: (&str, u8, u16), ids: &[Value]) -> Value {
    let (ieee, endpoint, cluster) = key;
    let spec = zeesm::zcl_types::cluster(cluster);
    let mut values = serde_json::Map::new();
    let mut unsupported = vec![];
    let mut statuses = vec![];
    for id in ids {
        let id = id.as_u64().unwrap_or(0) as u16;
        let decoded = match spec.and_then(|c| c.attribute(id)) {
            Some(a) if !lacks(s, ieee, cluster, id) => {
                let entry = s.generic.entry((ieee.to_owned(), endpoint, cluster, id));
                let stored = entry.or_insert_with(|| generic_default(a.kind));
                zeesm::zcl_types::decode(cluster, id, stored)
            }
            _ => None,
        };
        if let Some((name, value)) = decoded {
            values.insert(name.to_owned(), value);
        } else {
            unsupported.push(json!(id));
            statuses.push(json!({"attribute":id,"status":0x86}));
        }
    }
    json!({"source":"emulator","cluster":cluster,"values":values,"unsupported_attributes":unsupported,"attribute_statuses":statuses})
}
/// Support discovery answered from the emulated device: the first defined attributes of a
/// standard cluster (less those the device lacks) and its commands, a manufacturer cluster's
/// stored attributes with types taken from their values, no answer from a cluster the
/// endpoint does not list, and a refusal from the Tuya cluster, as Tuya MCUs refuse
/// discovery. Standard clusters list at most `DISCOVERED` attributes so the whole answer
/// fits one emulator frame.
const DISCOVERED: usize = 12;
fn discovery(s: &State, ieee: &str, arguments: &Value) -> Value {
    let device = s.devices.iter().find(|d| d.ieee == ieee);
    let mut clusters = vec![];
    let (mut attributes_found, mut commands_found, mut unanswered) = (0usize, 0usize, 0usize);
    for target in arguments["targets"].as_array().into_iter().flatten() {
        let endpoint = target["endpoint"].as_u64().unwrap_or(0) as u8;
        let cluster = target["cluster"].as_u64().unwrap_or(0) as u16;
        let listed = device.is_some_and(|d| {
            d.endpoints()
                .iter()
                .any(|e| e.id == endpoint && e.input_clusters.contains(&cluster))
        });
        let mut entry = json!({"endpoint":endpoint,"cluster":cluster,"manufacturer":target["manufacturer"],
            "status":"complete","attributes":[],"commands_received":[],"commands_generated":[],"values":{}});
        if !listed {
            entry["status"] = json!("no_answer");
            unanswered += 1;
        } else if cluster == zeesm::tuya::CLUSTER {
            entry["status"] = json!("unsupported");
        } else if let Some(spec) = zeesm::zcl_types::cluster(cluster) {
            let attributes = spec
                .attributes
                .iter()
                .filter(|a| !lacks(s, ieee, cluster, a.id))
                .take(DISCOVERED)
                .map(|a| json!({"id":a.id,"data_type":a.kind,"access":if a.writable(){"read_write"}else{"read"}}))
                .collect::<Vec<_>>();
            let commands = spec.commands.iter().map(|c| c.id).collect::<Vec<_>>();
            attributes_found += attributes.len();
            commands_found += commands.len();
            entry["attributes"] = json!(attributes);
            entry["commands_received"] = json!(commands);
        } else {
            let mut values = serde_json::Map::new();
            let attributes = s
                .generic
                .iter()
                .filter(|((i, e, c, _), _)| i == ieee && *e == endpoint && *c == cluster)
                .map(|((_, _, _, id), value)| {
                    values.insert(format!("0x{id:04x}"), value.clone());
                    let kind = match value {
                        Value::Bool(_) => 0x10,
                        Value::String(_) => 0x42,
                        v if v.as_u64().is_some_and(|n| n <= 0xff) => 0x20,
                        v if v.as_u64().is_some_and(|n| n <= 0xffff) => 0x21,
                        v if v.as_u64().is_some() => 0x23,
                        v if v.as_i64().is_some() => 0x2b,
                        _ => 0x39,
                    };
                    json!({"id":id,"data_type":kind,"access":"read_write"})
                })
                .collect::<Vec<_>>();
            attributes_found += attributes.len();
            entry["attributes"] = json!(attributes);
            entry["values"] = json!(values);
        }
        clusters.push(entry);
    }
    json!({"source":"emulator","clusters":clusters,
        "summary":{"clusters":clusters.len(),"attributes":attributes_found,"commands":commands_found,"unanswered":unanswered}})
}
/// A generic write; an attribute the device lacks is refused with UNSUPPORTED_ATTRIBUTE,
/// or reported unwritten when the request tolerates refusal (setup writes).
fn generic_write(
    s: &mut State,
    key: (&str, u8, u16),
    arguments: &Value,
) -> std::result::Result<Value, &'static str> {
    let (ieee, endpoint, cluster) = key;
    let id = arguments["attribute"].as_u64().unwrap_or(0) as u16;
    if !lacks(s, ieee, cluster, id) {
        let key = (ieee.to_owned(), endpoint, cluster, id);
        s.generic.insert(key, arguments["value"].clone());
        return Ok(
            json!({"source":"emulator","cluster":cluster,"attribute":id,"written":true,"value":arguments["value"]}),
        );
    }
    if arguments["tolerate_refusal"] == true {
        return Ok(
            json!({"source":"emulator","cluster":cluster,"attribute":id,"written":false,"status":0x86}),
        );
    }
    Err("device refused the write: status 0x86")
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if !cli.listen.ip().is_loopback() {
        bail!("emulator must listen on loopback");
    }
    if !(1..=1000).contains(&cli.devices) {
        bail!("device count must be 1..1000");
    }
    if cli.reports_per_second > 1000 {
        bail!("report rate must be 0..1000/s");
    }
    if cli.button_events > 10000 {
        bail!("button event fixture is bounded to 10000 frames");
    }
    let mut devices = descriptors(cli.devices, cli.node_descriptors, cli.ieee_base);
    if cli.workload == "twelve-properties" {
        if cli.color_capabilities.is_some() || cli.standard_capabilities || cli.multi_endpoint {
            bail!("twelve-properties defines its own capabilities and endpoints");
        }
        for (index, device) in devices.iter_mut().enumerate() {
            device.model = format!("Emulated twelve-property device {}", index + 1);
            device.clusters = vec![0, 1, 4, 5, 6, 8, 768, 1024, 1026, 1029, 1030];
            device.interview_attributes = vec![zeesm::radio::InterviewAttribute {
                endpoint: 1,
                cluster: 768,
                attribute: 0x400a,
                data_type: 0x19,
                value: 9,
            }];
        }
    }
    if let Some(capabilities) = cli.color_capabilities {
        devices[0].clusters.push(0x0300);
        devices[0].interview_attributes = [
            (0x400a, 0x19, capabilities),
            (0x400b, 0x21, 153),
            (0x400c, 0x21, 500),
        ]
        .into_iter()
        .map(
            |(attribute, data_type, value)| zeesm::radio::InterviewAttribute {
                endpoint: 1,
                cluster: 0x0300,
                attribute,
                data_type,
                value: value as u32,
            },
        )
        .collect();
    }
    if let Some(value) = cli.start_up_on_off {
        devices[0]
            .interview_attributes
            .push(zeesm::radio::InterviewAttribute {
                endpoint: 1,
                cluster: 6,
                attribute: zeesm::zcl_semantic::START_UP_ON_OFF,
                data_type: 0x30,
                value: value.into(),
            });
    }
    let start_up = cli.start_up_on_off.map(|value| {
        (
            (
                devices[0].ieee.clone(),
                1,
                6,
                zeesm::zcl_semantic::START_UP_ON_OFF,
            ),
            json!(value),
        )
    });
    if let Some((manufacturer, model)) = cli.identity.as_deref().and_then(|i| i.split_once(':')) {
        devices[0].manufacturer = manufacturer.into();
        devices[0].model = model.into();
    }
    if let Some(manufacturer) = &cli.tuya {
        devices[0].manufacturer = manufacturer.clone();
        devices[0].model = "TS0601".into();
        devices[0].clusters = vec![0, 4, 5, zeesm::tuya::CLUSTER];
    }
    if !cli.extra_clusters.is_empty() {
        devices[0].clusters.extend(&cli.extra_clusters);
        devices[0].clusters.sort_unstable();
        devices[0].clusters.dedup();
    }
    if cli.standard_capabilities {
        devices[0].clusters.extend([1, 8, 1024, 1026, 1029, 1030]);
        devices[0].clusters.sort_unstable();
        devices[0].clusters.dedup();
    }
    if cli.multi_endpoint {
        if !devices[0].clusters.contains(&1026) {
            devices[0].clusters.push(1026);
        }
        devices[0]
            .additional_endpoints
            .push(zeesm::radio::Endpoint {
                id: 2,
                profile_id: Some(0x0104),
                device_id: Some(0x0100),
                device_version: Some(0),
                input_clusters: vec![4, 6],
                output_clusters: vec![],
            });
    }
    for &id in &cli.extra_endpoints {
        if id == 1 || id > 240 || devices[0].additional_endpoints.iter().any(|e| e.id == id) {
            bail!("extra endpoints must be distinct IDs 2..240");
        }
        let mut input_clusters = vec![6];
        input_clusters.extend(&cli.extra_clusters);
        // A cluster lists once, also when the extra clusters include On/Off.
        input_clusters.sort_unstable();
        input_clusters.dedup();
        devices[0]
            .additional_endpoints
            .push(zeesm::radio::Endpoint {
                id,
                profile_id: Some(0x0104),
                device_id: Some(0x0100),
                device_version: Some(0),
                input_clusters,
                output_clusters: vec![],
            });
    }
    if let Some(firmware) = &cli.firmware {
        devices[0].firmware = Some(firmware.clone());
    }
    if !cli.output_clusters.is_empty() {
        devices[0].output_clusters = cli.output_clusters.clone();
    }
    if cli.button_events > 0 {
        devices[0].model = "Emulated standard remote".into();
        devices[0].clusters = vec![0, 1];
        devices[0].output_clusters = vec![6, 8];
        devices[0].additional_endpoints.clear();
        devices[0].interview_attributes.clear();
    }
    if cli.remote {
        devices[0].model = "Emulated dimmer remote".into();
        devices[0].clusters = vec![0, 1];
        devices[0].output_clusters = vec![6, 8, 0x0300, 0x19];
        devices[0].additional_endpoints.clear();
        devices[0].interview_attributes.clear();
        if let Some(light) = devices.get_mut(2) {
            light.clusters.push(8);
        }
    }
    if let Some(version) = cli.application_version {
        devices[0]
            .interview_attributes
            .push(zeesm::radio::InterviewAttribute {
                endpoint: 1,
                cluster: 0,
                attribute: 1,
                data_type: 0x20,
                value: version.into(),
            });
    }
    if cli.twin {
        let mut twin = devices[0].clone();
        twin.ieee = format!("0x{:016x}", cli.ieee_base + devices.len() as u64 + 1);
        devices.push(twin);
    }
    if cli.battery_levels.len() > devices.len() {
        bail!("more battery levels than devices");
    }
    let mut batteries = BTreeMap::new();
    for (device, level) in devices.iter_mut().zip(&cli.battery_levels) {
        if !device.clusters.contains(&1) {
            device.clusters.push(1);
            device.clusters.sort_unstable();
        }
        batteries.insert(device.ieee.clone(), *level);
    }
    let switches = devices
        .iter()
        .flat_map(|d| {
            d.endpoints()
                .into_iter()
                .filter(|e| e.input_clusters.contains(&6))
                .map(|e| ((d.ieee.clone(), e.id), false))
        })
        .collect();
    let colors = devices
        .iter()
        .flat_map(|d| {
            d.endpoints()
                .into_iter()
                .filter(|e| e.input_clusters.contains(&768))
                .map(|e| ((d.ieee.clone(), e.id), color_fixture::Color::default()))
        })
        .collect();
    let security = {
        use zeesm::coordinator_backup::*;
        Backup {
            metadata: Metadata {
                format: "zigpy/open-coordinator-backup".into(),
                version: 1,
                source: "zeesm-emulator@1".into(),
                internal: None,
            },
            stack_specific: Default::default(),
            coordinator_ieee: Hex(cli.ieee_base.to_be_bytes()),
            pan_id: Hex(6754u16.to_be_bytes()),
            extended_pan_id: Hex((cli.network_id.as_u128() as u64).to_be_bytes()),
            channel: cli.channel,
            channel_mask: vec![cli.channel],
            security_level: 5,
            nwk_update_id: 0,
            network_key: NetworkKey {
                key: Key::generate(),
                sequence_number: 0,
                frame_counter: 0,
            },
            devices: devices
                .iter()
                .map(|d| Device {
                    ieee_address: Hex(u64::from_str_radix(&d.ieee[2..], 16).unwrap().to_be_bytes()),
                    nwk_address: None,
                    is_child: true,
                    link_key: Some(LinkKey {
                        key: Key::generate(),
                        rx_counter: 0,
                        tx_counter: 0,
                    }),
                })
                .collect(),
        }
    };
    let security = if cli.blank {
        security_fixture::Security::open_with_mode(
            cli.security_state.as_deref(),
            cli.network_id,
            security,
            true,
        )?
    } else {
        security_fixture::Security::open(cli.security_state.as_deref(), cli.network_id, security)?
    };
    let listener = TcpListener::bind(cli.listen).await?;
    if let Some(path) = &cli.ready_file {
        let temporary = path.with_extension("partial");
        std::fs::write(&temporary, listener.local_addr()?.to_string())?;
        std::fs::rename(&temporary, path)?;
    }
    let state = Arc::new(Mutex::new(State {
        transmit_power_dbm: 0,
        security,
        ownership: Default::default(),
        backup_mode: cli.backup_mode,
        backup_delay_ms: cli.backup_delay_ms,
        backup_gate: cli.backup_gate,
        scan_gate: cli.scan_gate,
        restore_delay_ms: cli.restore_delay_ms,
        inbound_fault: cli.inbound_fault,
        colors,
        color_capabilities: if cli.workload == "twelve-properties" {
            9
        } else {
            cli.color_capabilities.unwrap_or(0)
        },
        stall_toggle_reply: cli.stall_toggle_reply,
        topology_mode: cli.topology_mode,
        permit_join_seconds: 0,
        pairing: Pairing {
            router_response: cli.router_pairing_response.clone(),
            install_codes: !cli.no_install_codes,
            ..Pairing::default()
        },
        leave_response: cli.leave_response,
        interview_result_mode: cli.interview_result_mode,
        reporting: BTreeMap::new(),
        levels: BTreeMap::new(),
        batteries,
        invalid_standard_values: cli.invalid_standard_values,
        network: cli.network_id,
        security_revision: Uuid::new_v4(),
        switches,
        devices,
        actuations: 0,
        dropped: false,
        drop_first: cli.drop_first_toggle_reply,
        delay: cli.delay_ms,
        seen: BTreeMap::new(),
        groups: BTreeMap::new(),
        bindings: BTreeMap::new(),
        scenes: BTreeMap::new(),
        report_rate: cli.reports_per_second,
        rate_file: cli.rate_file.clone(),
        attribute_file: cli.attribute_file.clone(),
        completion_report_mode: cli.completion_report_mode,
        report_sequence: 0,
        button_events: cli.button_events,
        button_interval_ms: cli.button_interval_ms,
        asleep_binding_requests: cli.asleep_binding_requests,
        ota_mode: cli.ota_mode,
        ota_manufacturer: cli.ota_manufacturer,
        ota_image_type: cli.ota_image_type,
        ota_version: Arc::new(Mutex::new(cli.ota_version)),
        ota_start_version: cli.ota_version,
        sleepy_ota_version: cli.sleepy_ota_version,
        woke: BTreeMap::new(),
        ota_received: cli.ota_received,
        ota_radio: ota_fixture::Radio {
            loss_percent: cli.ota_loss_percent,
            page_loss_percent: cli.ota_page_loss_percent,
            seed: cli.ota_loss_seed,
            poll_ms: cli.ota_poll_ms,
            sleep_ms: cli.ota_sleep_ms,
            deaf_after: cli.ota_deaf_after,
            attempts: cli.ota_attempts,
            timeout_ms: cli.ota_timeout_ms,
            trace: cli.ota_trace,
        },
        generic: start_up.into_iter().collect(),
        generic_commands: 0,
        tuya_time_pushes: 0,
        identify_requests: 0,
        last_identify: Value::Null,
        unsupported_attributes: cli.unsupported_attributes,
        silent_file: cli.silent_file,
        undelivered_file: cli.undelivered_file,
        reset_file: cli.reset_file,
        coordinator_listed: cli.coordinator_listed,
    }));
    println!("zeesm emulator ready on {}", listener.local_addr()?);
    loop {
        let (stream, _) = listener.accept().await?;
        let state = state.clone();
        tokio::spawn(async move {
            let _ = serve(stream, state).await;
        });
    }
}
fn descriptors(count: usize, node_descriptors: bool, ieee_base: u64) -> Vec<Descriptor> {
    (1..=count)
        .map(|index| zeesm::radio::Description {
            additional_endpoints: vec![],
            // Switches are routers, temperature sensors end devices.
            node: node_descriptors.then_some(zeesm::radio::NodeDescriptor {
                logical_type: if index % 2 == 1 { 1 } else { 2 },
                manufacturer_code: 0x1234,
                stack_revision: if index == 1 { 23 } else { 22 },
            }),
            profile_id: Some(0x0104),
            device_id: Some(0x0100),
            device_version: Some(0),
            output_clusters: vec![0x19],
            firmware: Some("1.2.3".into()),
            // The Basic date code, as the device's interview read it.
            identity_bytes: std::collections::BTreeMap::from([(6, b"20261001".to_vec())]),
            interview_attributes: vec![],
            ieee: format!("0x{:016x}", ieee_base + index as u64),
            manufacturer: "zeesm emulator".into(),
            model: format!(
                "Emulated {}{}",
                if index % 2 == 1 {
                    "switch"
                } else {
                    "temperature"
                },
                if index <= 2 {
                    String::new()
                } else {
                    format!(" {index}")
                }
            ),
            endpoint: 1,
            clusters: if index == 1 {
                vec![0, 4, 5, 6]
            } else {
                vec![0, if index % 2 == 1 { 6 } else { 1026 }]
            },
        })
        .map(Descriptor::from)
        .collect()
}
fn reports(s: &State, devices: &[Descriptor]) -> Vec<Report> {
    // An attribute the device lacks (`--unsupported-attributes`) is never reported.
    let mut out = standard_reports(s, devices);
    out.retain(|r| !lacks(s, &r.ieee, r.cluster, r.attribute));
    // Dimmers taking Tuya's Move To Level report their level 0-1000 in 0xF000 instead.
    let tuya_levels = devices
        .iter()
        .filter(|d| zeesm::backends::protocol::light(d) == zeesm::vendor::LIGHT_TUYA_LEVEL)
        .map(|d| d.ieee.as_str())
        .collect::<Vec<_>>();
    for r in &mut out {
        if r.cluster == 8 && r.attribute == 0 && tuya_levels.contains(&r.ieee.as_str()) {
            r.attribute = zeesm::vendor::TUYA_LEVEL_ATTRIBUTE;
            r.value = json!(r.value.as_u64().map(|level| (level * 1000 + 127) / 254));
        }
    }
    for d in devices {
        out.extend(
            s.generic
                .iter()
                .filter(|((ieee, ..), _)| *ieee == d.ieee)
                .map(|((ieee, endpoint, cluster, attribute), value)| Report {
                    ieee: ieee.clone(),
                    endpoint: *endpoint,
                    cluster: *cluster,
                    attribute: *attribute,
                    value: value.clone(),
                }),
        );
    }
    out
}
fn standard_reports(s: &State, devices: &[Descriptor]) -> Vec<Report> {
    devices
        .iter()
        .flat_map(|d| {
            d.endpoints().into_iter().flat_map(move |e| {
                e.input_clusters
                    .into_iter()
                    .filter(|c| matches!(c, 1 | 6 | 8 | 768 | 1024 | 1026 | 1029 | 1030))
                    .flat_map(move |cluster| {
                        if cluster == 768 {
                            return [0, 1, 3, 4, 7, 8]
                                .into_iter()
                                .filter_map(|attribute| {
                                    let bytes = s.colors[&(d.ieee.clone(), e.id)].read(
                                        attribute,
                                        s.color_capabilities,
                                        "normal",
                                        s.invalid_standard_values,
                                    );
                                    if bytes[0] != 0 {
                                        return None;
                                    }
                                    let value = if bytes.len() == 4 {
                                        u16::from_le_bytes([bytes[2], bytes[3]])
                                    } else {
                                        u16::from(bytes[2])
                                    };
                                    Some(Report {
                                        ieee: d.ieee.clone(),
                                        endpoint: e.id,
                                        cluster,
                                        attribute,
                                        value: json!(value),
                                    })
                                })
                                .collect::<Vec<_>>();
                        }
                        vec![Report {
                            ieee: d.ieee.clone(),
                            endpoint: e.id,
                            cluster,
                            attribute: if cluster == 1 { 33 } else { 0 },
                            value: if cluster == 6 {
                                json!(
                                    s.switches
                                        .get(&(d.ieee.clone(), e.id))
                                        .copied()
                                        .unwrap_or(false)
                                )
                            } else {
                                match cluster {
                                    1 => json!(if s.invalid_standard_values {
                                        255
                                    } else {
                                        *s.batteries.get(&d.ieee).unwrap_or(&110)
                                    }),
                                    8 => json!(if s.invalid_standard_values {
                                        255
                                    } else {
                                        *s.levels.get(&(d.ieee.clone(), e.id)).unwrap_or(&127)
                                    }),
                                    1024 => json!(if s.invalid_standard_values {
                                        65535
                                    } else {
                                        20001
                                    }),
                                    1026 => json!(if s.invalid_standard_values {
                                        -32768
                                    } else {
                                        2150
                                    }),
                                    1029 => json!(if s.invalid_standard_values {
                                        65535
                                    } else {
                                        4550
                                    }),
                                    1030 => json!(1),
                                    _ => Value::Null,
                                }
                            },
                        }]
                    })
            })
        })
        .collect()
}
struct Publisher(tokio::task::JoinHandle<()>);
impl Drop for Publisher {
    fn drop(&mut self) {
        self.0.abort();
    }
}
async fn serve(stream: TcpStream, state: Arc<Mutex<State>>) -> Result<()> {
    let mut _button_publisher = None::<Publisher>;
    stream.set_nodelay(true)?;
    let (mut reader, writer) = stream.into_split();
    let writer = Arc::new(Mutex::new(writer));
    let mut greeted = false;
    let mut _ordinary = None::<restore_fixture::Ordinary>;
    let mut inspected = false;
    let mut restoring = None::<restore_fixture::Transfer>;
    let mut backup = None::<zeesm::backup_radio::SecretBytes>;
    let mut backup_offset = 0usize;
    let mut publisher = None::<Publisher>;
    let mut _attribute_publisher = None::<Publisher>;
    let mut ota_responses = None::<tokio::sync::mpsc::Sender<(u8, u8, Vec<u8>)>>;
    let mut _ota_client = None::<Publisher>;
    loop {
        let request: Request = if let Some(transfer) = &restoring {
            tokio::time::timeout_at(transfer.deadline, read_frame(&mut reader)).await??
        } else {
            read_frame(&mut reader).await?
        };
        if let Request::ClusterResponse {
            cluster,
            sequence,
            command,
            payload,
            ..
        } = request
        {
            if !greeted || cluster != 0x19 {
                bail!("unexpected cluster response");
            }
            if let Some(tx) = &ota_responses {
                let _ = tx.try_send((sequence, command, payload));
            }
            continue;
        }
        let subscribe = matches!(request, Request::Subscribe);
        // Reports a device sends after it acknowledged (`--completion-report-mode late`).
        let mut late = vec![];
        let mut reply = match request {
            Request::ClusterResponse { .. } => unreachable!("handled before dispatch"),
            Request::Inspect => {
                if greeted || restoring.is_some() {
                    bail!("inspection needs a management session");
                }
                let s = state.lock().await;
                s.security.check()?;
                inspected = true;
                Reply::RadioState {
                    revision: s.security_revision,
                    network_id: s.security.formed.then_some(s.network),
                    coordinator_ieee: s.security.value.identity().coordinator_ieee,
                    identity: s.security.formed.then(|| s.security.value.identity()),
                    firmware: "zeesm-emulator/1".into(),
                    security_restore: true,
                }
            }
            Request::RestoreBegin {
                network_id,
                expected_network,
                expected_revision,
                coordinator_ieee,
                length,
                sha256,
            } => {
                if !inspected || greeted || restoring.is_some() {
                    bail!("restore requires an inspected exclusive management session");
                }
                let s = state.lock().await;
                if expected_revision != s.security_revision
                    || expected_network != s.security.formed.then_some(s.network)
                    || coordinator_ieee != s.security.value.identity().coordinator_ieee
                {
                    bail!("radio state changed before restore");
                }
                restoring = Some(restore_fixture::Transfer::begin(
                    &s.ownership,
                    network_id,
                    length,
                    sha256,
                )?);
                Reply::RestoreStatus {
                    offset: 0,
                    committed: false,
                }
            }
            Request::RestoreChunk { offset, bytes } => {
                let transfer = restoring
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("restore session missing"))?;
                let offset = transfer.append(offset, &bytes)?;
                let delay = state.lock().await.restore_delay_ms;
                if delay > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                }
                Reply::RestoreStatus {
                    offset,
                    committed: false,
                }
            }
            Request::RestoreCommit => {
                let transfer = restoring
                    .take()
                    .ok_or_else(|| anyhow::anyhow!("restore session missing"))?;
                let value = transfer.complete()?;
                let mut s = state.lock().await;
                let expected: std::collections::BTreeSet<_> =
                    s.devices.iter().map(|d| d.ieee.as_str()).collect();
                let actual: std::collections::BTreeSet<_> = value
                    .devices
                    .iter()
                    .map(|d| d.ieee_address.external())
                    .collect();
                if expected != actual.iter().map(String::as_str).collect() {
                    bail!("restore fixture device identities differ");
                }
                s.security.restore(transfer.network, value)?;
                s.network = transfer.network;
                s.security_revision = Uuid::new_v4();
                Reply::RestoreStatus {
                    offset: transfer.len(),
                    committed: true,
                }
            }
            Request::Backup { offset } => {
                if !greeted || publisher.is_some() || offset != backup_offset {
                    bail!("invalid backup session or offset");
                }
                let (mode, delay, gate) = {
                    let s = state.lock().await;
                    (
                        s.backup_mode.clone(),
                        s.backup_delay_ms,
                        s.backup_gate.clone(),
                    )
                };
                if mode == "stall" {
                    tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                }
                if backup.is_none() {
                    if delay > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(delay.min(30000)))
                            .await;
                    }
                    if let Some(gate) = gate {
                        let until =
                            tokio::time::Instant::now() + std::time::Duration::from_secs(60);
                        while !gate.exists() && tokio::time::Instant::now() < until {
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                    }
                    let mut state = state.lock().await;
                    let original = state.security.value.coordinator_ieee;
                    if mode == "wrong-identity" {
                        state.security.value.coordinator_ieee.0[7] ^= 1;
                    }
                    let result = state.security.snapshot();
                    state.security.value.coordinator_ieee = original;
                    backup = Some(result?);
                }
                let bytes = backup.as_ref().unwrap().bytes();
                if offset >= bytes.len() {
                    bail!("backup offset exceeds content");
                }
                let end = (offset + zeesm::backup_radio::CHUNK).min(bytes.len());
                backup_offset = end;
                Reply::Backup {
                    offset: offset + usize::from(mode == "invalid-page"),
                    total: bytes.len(),
                    bytes: bytes[offset..end].to_vec(),
                }
            }
            Request::RadioPower { requested } => {
                if !greeted || publisher.is_some() || backup.is_some() {
                    bail!("transmit-power requires exclusive initialized attach session");
                }
                let mut s = state.lock().await;
                if let Some(value) = requested {
                    s.transmit_power_dbm = value.clamp(-20, 20);
                }
                Reply::RadioPower {
                    applied: s.transmit_power_dbm,
                }
            }
            Request::Subscribe => {
                if !greeted || publisher.is_some() || backup.is_some() {
                    bail!("invalid subscription");
                }
                Reply::Subscribed
            }
            Request::Ping => {
                if !greeted {
                    bail!("handshake required");
                }
                Reply::Pong
            }
            Request::Hello { network_id } => {
                let s = state.lock().await;
                if greeted
                    || inspected
                    || restoring.is_some()
                    || network_id != s.network
                    || !s.security.formed
                {
                    bail!("network absent, mismatched or session already initialized");
                }
                s.security.check()?;
                _ordinary = Some(restore_fixture::Ordinary::acquire(&s.ownership)?);
                greeted = true;
                Reply::Hello {
                    network_id: s.network,
                    firmware: "zeesm-emulator/1".into(),
                    device_count: inventory_listing(&s).len(),
                    security_backup: true,
                    identity: s.security.value.identity(),
                    channel: Some(s.security.value.channel),
                    install_codes: s.pairing.install_codes,
                }
            }
            Request::Inventory { offset, limit } => {
                if !greeted {
                    bail!("handshake required");
                }
                let s = state.lock().await;
                let listing = inventory_listing(&s);
                if limit == 0
                    || limit > 16
                    || offset > listing.len()
                    || limit > listing.len() - offset
                {
                    bail!("invalid inventory page");
                }
                let mut count = limit;
                loop {
                    let devices = listing[offset..offset + count].to_vec();
                    let reply = Reply::Inventory {
                        offset,
                        reports: reports(&s, &devices),
                        devices,
                    };
                    if serde_json::to_vec(&reply)?.len() <= 8192 {
                        break reply;
                    }
                    if count == 1 {
                        bail!("one fixture device exceeds the inventory frame limit");
                    }
                    count -= 1;
                }
            }
            Request::Execute {
                id,
                ieee,
                endpoint,
                action,
                arguments,
            } => {
                if !greeted || backup.is_some() {
                    bail!("command requires an ordinary session");
                }
                {
                    let mut state = state.lock().await;
                    state.security.next_counter()?;
                }
                let delay = state.lock().await.delay;
                if delay > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                }
                let gate = state.lock().await.scan_gate.clone();
                if action == "diagnostics.scan"
                    && let Some(gate) = gate
                {
                    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
                    while !gate.exists() {
                        ensure!(
                            tokio::time::Instant::now() < until,
                            "scan gate was not opened within 60 seconds"
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                }
                if action == "device.ota.page" {
                    // The rest of an Image Page reaches the fixture's client as the radio
                    // would deliver it: block responses under the page's sequence, spaced.
                    let (sequence, spacing, blocks) = zeesm::ota::page_arguments(&arguments)?;
                    for (i, block) in blocks.into_iter().enumerate() {
                        if i > 0 {
                            tokio::time::sleep(spacing).await;
                        }
                        if let Some(tx) = &ota_responses {
                            let _ = tx.try_send((sequence, 0x05, block));
                        }
                    }
                    write_frame(
                        &mut *writer.lock().await,
                        &Reply::Completed {
                            id,
                            reports: vec![],
                            result: json!({"source":"emulator","image_page":"transmitted"}),
                        },
                    )
                    .await?;
                    continue;
                }
                if action == "device.ota.update" {
                    let client = {
                        let s = state.lock().await;
                        (s.ota_mode != "none"
                            && ieee.as_deref() == Some(s.devices[0].ieee.as_str()))
                        .then(|| ota_fixture::Client {
                            ieee: s.devices[0].ieee.clone(),
                            manufacturer: s.ota_manufacturer,
                            image_type: s.ota_image_type,
                            version: s.ota_version.clone(),
                            mode: s.ota_mode.clone(),
                            received: s.ota_received.clone(),
                            radio: s.ota_radio.clone(),
                        })
                    };
                    // Image Notify is unacknowledged; the device answers with its own query.
                    write_frame(
                        &mut *writer.lock().await,
                        &Reply::Completed {
                            id,
                            reports: vec![],
                            result: json!({"source":"emulator","image_notify":"transmitted"}),
                        },
                    )
                    .await?;
                    if let Some(client) = client {
                        let (tx, rx) = tokio::sync::mpsc::channel(8);
                        ota_responses = Some(tx);
                        let writer = writer.clone();
                        _ota_client = Some(Publisher(tokio::spawn(async move {
                            let send = |command: zeesm::device_events::ClusterCommand| {
                                let writer = writer.clone();
                                async move {
                                    write_frame(
                                        &mut *writer.lock().await,
                                        &Reply::ClusterCommand {
                                            link: Some(fixture_link(&command.ieee)),
                                            command,
                                        },
                                    )
                                    .await
                                }
                            };
                            let _ = client.run(send, rx).await;
                        })));
                    }
                    continue;
                }
                if action == "network.map.scan" {
                    let (devices, mode, coordinator) = {
                        let s = state.lock().await;
                        (
                            s.devices.iter().map(|d| d.ieee.clone()).collect::<Vec<_>>(),
                            s.topology_mode.clone(),
                            s.security.value.identity().coordinator_ieee,
                        )
                    };
                    if mode == "unreachable" {
                        write_frame(
                            &mut *writer.lock().await,
                            &Reply::Failed {
                                id,
                                message: "emulated neighbor tables unavailable".into(),
                                cause: None,
                            },
                        )
                        .await?;
                        continue;
                    }
                    let listed = |i: usize| mode != "missing-last" || i + 1 != devices.len();
                    let routers = devices
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| i % 5 == 0 && listed(*i))
                        .map(|(i, _)| i)
                        .collect::<Vec<_>>();
                    let mut sources = vec![(
                        coordinator.clone(),
                        0u16,
                        routers
                            .iter()
                            .map(|i| topology_neighbor(&devices[*i], *i + 1, 1, 1, 1))
                            .collect::<Vec<_>>(),
                    )];
                    for i in routers {
                        let mut neighbors = vec![topology_neighbor(&coordinator, 0, 0, 0, 0)];
                        neighbors.extend(
                            (i + 1..(i + 5).min(devices.len()))
                                .filter(|j| listed(*j))
                                .map(|j| topology_neighbor(&devices[j], j + 1, 2, 1, 2)),
                        );
                        sources.push((devices[i].clone(), (i + 1) as u16, neighbors));
                    }
                    let mut count = 0usize;
                    for (source_index, (source, address, neighbors)) in
                        sources.into_iter().enumerate()
                    {
                        if mode == "partial" && source_index == 1 {
                            let page = zeesm::topology::Page {
                                source_ieee: source,
                                source_address: address,
                                observed_at: zeesm::model::now(),
                                start_index: 0,
                                total: 0,
                                neighbors: vec![],
                                error: Some("unreachable".into()),
                            };
                            write_frame(
                                &mut *writer.lock().await,
                                &Reply::TopologyPage { id, page },
                            )
                            .await?;
                            continue;
                        }
                        let total = neighbors.len() as u8;
                        for (chunk_index, chunk) in neighbors.chunks(16).enumerate() {
                            let mut page = zeesm::topology::Page {
                                source_ieee: source.clone(),
                                source_address: address,
                                observed_at: zeesm::model::now(),
                                start_index: (chunk_index * 16) as u8,
                                total,
                                neighbors: chunk.to_vec(),
                                error: None,
                            };
                            if mode == "invalid-page" {
                                page.source_ieee = "malformed".into()
                            }
                            count += page.neighbors.len();
                            write_frame(
                                &mut *writer.lock().await,
                                &Reply::TopologyPage { id, page },
                            )
                            .await?;
                            if mode == "stall" {
                                std::future::pending::<()>().await
                            }
                        }
                    }
                    write_frame(&mut *writer.lock().await,&Reply::Completed{id,reports:vec![],result:json!({"source":"emulator","topology_scan":true,"links_observed":count,"truncated":false,"coverage":"partial"})}).await?;
                    continue;
                }
                let mut s = state.lock().await;
                if let Some(cause) = ieee
                    .as_deref()
                    .map(|ieee| undelivered(&s, ieee))
                    .transpose()?
                    .flatten()
                {
                    drop(s);
                    write_frame(
                        &mut *writer.lock().await,
                        &Reply::Failed {
                            id,
                            message: "emulated delivery failure".into(),
                            cause: Some(cause),
                        },
                    )
                    .await?;
                    continue;
                }
                reset_devices(&mut s);
                let quiet = silent_devices(&s);
                let mut result = json!({});
                let mut changed: Vec<String> = vec![];
                // A Tuya datapoint write is answered with reports of the written datapoints.
                let mut tuya_written: Option<Vec<u16>> = None;
                let valid_device = ieee.as_ref().is_some_and(|ieee| {
                    s.switches
                        .contains_key(&(ieee.clone(), endpoint.unwrap_or(0)))
                });
                let error = match action.as_str() {
                    "device.leave" => {
                        if !s.devices.iter().any(|d| Some(&d.ieee) == ieee.as_ref()) {
                            Some("device not found")
                        } else if s.leave_response == "reject" {
                            Some("device rejected network leave")
                        } else {
                            s.actuations += 1;
                            if s.leave_response == "drop" {
                                return Ok(());
                            }
                            result = json!({"source":"emulator","leave_requested":true,"device_response":"accepted","departure_observed":false,"local_record_retained":true,"rejoin":arguments["rejoin"]==true});
                            None
                        }
                    }
                    "device.interview" => {
                        if let Some(d) = s.devices.iter().find(|d| Some(&d.ieee) == ieee.as_ref()) {
                            let mut d = d.clone();
                            // After another image is applied the first device reports a
                            // matching software build, as a real device's Basic cluster does.
                            let version = *s.ota_version.lock().await;
                            if d.ieee == s.devices[0].ieee && version != s.ota_start_version {
                                d.firmware = Some(format!(
                                    "{}.{}.{}",
                                    version >> 24,
                                    (version >> 16) & 0xff,
                                    version & 0xffff
                                ));
                            }
                            match s.interview_result_mode.as_str() {
                                "wrong-device" => d.ieee = "0x00124b00ffffffff".into(),
                                "invalid" => {
                                    // A second endpoint with the primary endpoint's number.
                                    let id = d.endpoint;
                                    d.additional_endpoints.push(zeesm::radio::Endpoint {
                                        id,
                                        profile_id: None,
                                        device_id: None,
                                        device_version: None,
                                        input_clusters: vec![6],
                                        output_clusters: vec![],
                                    })
                                }
                                "changed" => {
                                    d.clusters = vec![0, 1026];
                                    d.additional_endpoints.clear();
                                    d.firmware = Some("2.0.0".into());
                                }
                                _ => {}
                            }
                            result = json!({"descriptor":d,"source":"emulator","confirmation":"interview_responses"});
                            None
                        } else {
                            Some("device not found")
                        }
                    }
                    "switch.set" if valid_device => {
                        if let Some(v) = arguments["on"].as_bool() {
                            s.switches
                                .insert((ieee.clone().unwrap(), endpoint.unwrap()), v);
                            s.actuations += 1;
                            changed.push(ieee.clone().unwrap());
                            None
                        } else {
                            Some("on must be boolean")
                        }
                    }
                    "switch.toggle" if valid_device => {
                        let state = s
                            .switches
                            .get_mut(&(ieee.clone().unwrap(), endpoint.unwrap()))
                            .unwrap();
                        *state = !*state;
                        s.actuations += 1;
                        changed.push(ieee.clone().unwrap());
                        if s.drop_first && !s.dropped {
                            s.dropped = true;
                            return Ok(());
                        }
                        None
                    }
                    "level.set" if valid_device => {
                        // The frames a gateway backend sends for it (a dimmer's light changes
                        // them), returned so a test sees what the device received.
                        let light = s
                            .devices
                            .iter()
                            .find(|d| Some(&d.ieee) == ieee.as_ref())
                            .map_or(
                                zeesm::vendor::LIGHT_STANDARD,
                                zeesm::backends::protocol::light,
                            );
                        match zeesm::backends::protocol::level_frames(&arguments, light) {
                            Ok(frames) => {
                                let level = arguments["level"].as_u64().unwrap_or(0) as u8;
                                s.levels
                                    .insert((ieee.clone().unwrap(), endpoint.unwrap()), level);
                                if arguments["with_on_off"] == true {
                                    s.switches.insert(
                                        (ieee.clone().unwrap(), endpoint.unwrap()),
                                        level != 0,
                                    );
                                }
                                s.actuations += 1;
                                changed.push(ieee.clone().unwrap());
                                result = json!({"frames":frames
                                    .iter()
                                    .map(|(cluster, command)| json!({"cluster":cluster,"command_hex":hex::encode(command)}))
                                    .collect::<Vec<_>>()});
                                None
                            }
                            Err(_) => Some("invalid level request"),
                        }
                    }
                    "color.xy.set" | "color.hs.set" | "color.temperature.set" if valid_device => {
                        let frame = color_frame(&action, &arguments);
                        let caps = s.color_capabilities;
                        s.colors
                            .get_mut(&(ieee.clone().unwrap(), endpoint.unwrap()))
                            .ok_or_else(|| anyhow::anyhow!("device has no color control"))?
                            .command(&frame, caps, "normal")?;
                        s.actuations += 1;
                        changed.push(ieee.clone().unwrap());
                        None
                    }
                    "reporting.configure" | "reporting.read" => {
                        let key = (
                            ieee.clone().unwrap_or_default(),
                            endpoint.unwrap_or(0),
                            arguments["cluster"].as_u64().unwrap_or(0) as u16,
                            arguments["attribute"].as_u64().unwrap_or(0) as u16,
                        );
                        if action == "reporting.configure" {
                            let max = arguments["maximum_interval_s"].as_u64().unwrap();
                            let mut config = json!({"data_type":arguments["data_type"],"minimum_interval_s":arguments["minimum_interval_s"],"maximum_interval_s":max,"mode":if max==65535{"disabled"}else if max==0{"change_only"}else{"periodic_and_change"}});
                            if let Some(change) = arguments.get("change_raw") {
                                config["change_raw"] = change.clone();
                            }
                            if arguments["minimum_interval_s"] == 65535 {
                                config["minimum_interval_s"] = json!(10);
                                config["maximum_interval_s"] = json!(600);
                                config["mode"] = json!("periodic_and_change");
                            }
                            s.reporting.insert(key.clone(), config);
                        }
                        if let Some(config) = s.reporting.get(&key) {
                            result = json!({"property":arguments["property"],"cluster":arguments["cluster"],"attribute":arguments["attribute"],"configuration":config,"verified":true,"source":"emulator","binding":"unchanged"});
                            None
                        } else {
                            Some("reporting is not configured")
                        }
                    }
                    "device.support.discover" => {
                        result = discovery(&s, ieee.as_deref().unwrap_or_default(), &arguments);
                        None
                    }
                    // A device's values with its reports: one endpoint's, or with a refresh every
                    // endpoint's.
                    "device.read" | "device.refresh" => {
                        if let Some(ieee) = &ieee {
                            changed.push(ieee.clone());
                        }
                        None
                    }
                    // A read of the OTA client attributes (current file version, manufacturer and
                    // image type) is answered by the first device, and by a sleeping OTA client
                    // that is awake; other devices stay silent.
                    "device.ota.check" => {
                        let awake = s.sleepy_ota_version.filter(|_| {
                            s.devices.iter().any(|d| {
                                Some(d.ieee.as_str()) == ieee.as_deref()
                                    && d.node.as_ref().is_some_and(|n| n.logical_type == 2)
                            }) && ieee
                                .as_deref()
                                .and_then(|i| s.woke.get(i))
                                .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(3))
                        });
                        let version = if s.ota_mode != "none"
                            && ieee.as_deref() == Some(s.devices[0].ieee.as_str())
                        {
                            Some(*s.ota_version.lock().await)
                        } else {
                            awake
                        };
                        match version {
                            Some(version) => {
                                result = json!({"source":"emulator","cluster":0x19,"values":{"current_file_version":version,
                                    "manufacturer_id":s.ota_manufacturer,"image_type_id":s.ota_image_type},"unsupported_attributes":[]});
                                None
                            }
                            None => Some("device did not answer the OTA client attribute read"),
                        }
                    }
                    // Friendly actions arrive encoded as a generic exchange (`op`).
                    a if matches!(
                        arguments["op"].as_str().unwrap_or(a),
                        "zcl.read" | "zcl.write" | "zcl.command"
                    ) =>
                    {
                        let cluster = arguments["cluster"]
                            .as_u64()
                            .or_else(|| arguments["groups"][0]["cluster"].as_u64())
                            .unwrap_or(0) as u16;
                        let arguments = &if arguments.get("groups").is_some() {
                            let mut a = arguments.clone();
                            a["manufacturer"] = arguments["groups"][0]["manufacturer"].clone();
                            a["endpoint"] = arguments["groups"][0]["endpoint"].clone();
                            a
                        } else {
                            arguments.clone()
                        };
                        // Per-endpoint manufacturer settings name their own endpoint.
                        let endpoint = arguments["endpoint"].as_u64().map(|e| e as u8).or(endpoint);
                        let known = ieee.as_ref().is_some_and(|ieee| {
                            s.devices.iter().any(|d| {
                                &d.ieee == ieee
                                    && d.endpoints().iter().any(|e| {
                                        Some(e.id) == endpoint
                                            && e.input_clusters.contains(&cluster)
                                    })
                            })
                        });
                        let spec = zeesm::zcl_types::cluster(cluster);
                        // Tuya datapoint writes (0x00) store typed values; queries (0x03)
                        // re-report everything.
                        // Manufacturer attributes (custom clusters or manufacturer codes): writes
                        // store the raw value; reads report what is stored.
                        let manufacturer = !arguments["manufacturer"].is_null()
                            || (spec.is_none() && cluster != zeesm::tuya::CLUSTER);
                        if known && manufacturer && arguments["op"] != "zcl.command" {
                            let ieee = ieee.clone().unwrap();
                            let endpoint = endpoint.unwrap();
                            if arguments["op"] == "zcl.write" {
                                let attribute = arguments["attribute"].as_u64().unwrap_or(0) as u16;
                                // Multi-step choices name each write's attribute: store what
                                // each one writes, decoded as a report of it would be.
                                let steps = arguments["writes"]
                                    .as_array()
                                    .filter(|w| w.iter().any(|w| !w["attribute"].is_null()));
                                match steps {
                                    Some(writes) => {
                                        for w in writes {
                                            let field = |name: &str, default: u64| {
                                                w[name].as_u64().unwrap_or(default)
                                            };
                                            let target = field("cluster", cluster.into()) as u16;
                                            let id = field("attribute", attribute.into()) as u16;
                                            let kind = field(
                                                "type",
                                                arguments["type"].as_u64().unwrap_or(0),
                                            )
                                                as u8;
                                            if let Some(value) = w["value_hex"]
                                                .as_str()
                                                .and_then(|v| hex::decode(v).ok())
                                                .and_then(|v| written_value(id, kind, &v))
                                            {
                                                s.generic.insert(
                                                    (ieee.clone(), endpoint, target, id),
                                                    value,
                                                );
                                            }
                                        }
                                    }
                                    None => {
                                        s.generic.insert(
                                            (ieee.clone(), endpoint, cluster, attribute),
                                            arguments["value"].clone(),
                                        );
                                    }
                                }
                            }
                            // A write echoes the attribute and value it stored, so a test can
                            // check the raw value of a setting the device never reports.
                            result = json!({"source":"emulator","cluster":cluster,"manufacturer":arguments["manufacturer"],
                                "attribute":arguments["attribute"],"value":arguments["value"]});
                            changed.push(ieee);
                            None
                        } else if known && spec.is_none() && cluster != zeesm::tuya::CLUSTER {
                            // Commands of a custom cluster. Tuya inching records (0xE000
                            // command 0xFB) replace their endpoints' records in 0xD003.
                            let ieee = ieee.clone().unwrap();
                            let endpoint = endpoint.unwrap();
                            let payload = arguments["payload_hex"]
                                .as_str()
                                .and_then(|p| hex::decode(p).ok())
                                .unwrap_or_default();
                            if cluster == 0xe000 && arguments["command"] == 0xfb {
                                let key = (ieee.clone(), endpoint, cluster, 0xd003);
                                let replaced = payload
                                    .chunks(4)
                                    .map(zeesm::vendor::inching_record_endpoint)
                                    .collect::<Vec<_>>();
                                let mut text = s
                                    .generic
                                    .get(&key)
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .as_bytes()
                                    .chunks(4)
                                    .filter(|r| {
                                        !replaced
                                            .contains(&zeesm::vendor::inching_record_endpoint(r))
                                    })
                                    .map(|r| String::from_utf8_lossy(r).into_owned())
                                    .collect::<String>();
                                text.push_str(&String::from_utf8_lossy(&payload));
                                s.generic.insert(key, json!(text));
                            }
                            // NodOn's pilot wire cluster (0xFC00, code 0x128B): setMode (0x00)
                            // sets the mode attribute 0x0000.
                            if cluster == 0xfc00
                                && arguments["command"] == 0
                                && arguments["manufacturer"] == 0x128b
                                && let Some(mode) = payload.first()
                            {
                                s.generic
                                    .insert((ieee.clone(), endpoint, cluster, 0x0000), json!(mode));
                            }
                            s.generic_commands += 1;
                            result = json!({"source":"emulator","cluster":cluster,"command":arguments["command"],"payload_hex":arguments["payload_hex"],"manufacturer":arguments["manufacturer"],"response_command":11});
                            changed.push(ieee);
                            None
                        } else if known && cluster == zeesm::tuya::CLUSTER {
                            let ieee = ieee.clone().unwrap();
                            let endpoint = endpoint.unwrap();
                            let payload = arguments["payload_hex"]
                                .as_str()
                                .and_then(|p| hex::decode(p).ok())
                                .unwrap_or_default();
                            // Data requests (0x00) and send-data requests (0x04).
                            if arguments["command"] == 0 || arguments["command"] == 4 {
                                let mut written = vec![];
                                for (dp, value) in zeesm::tuya::parse(&payload)? {
                                    s.generic.insert(
                                        (ieee.clone(), endpoint, cluster, dp.into()),
                                        value,
                                    );
                                    written.push(dp.into());
                                }
                                tuya_written = Some(written);
                            }
                            // A data query (0x03) reports every datapoint the device holds.
                            if arguments["command"] == 3 {
                                tuya_written = Some(
                                    s.generic
                                        .keys()
                                        .filter(|(i, e, c, _)| {
                                            *i == ieee && *e == endpoint && *c == cluster
                                        })
                                        .map(|(.., dp)| *dp)
                                        .collect(),
                                );
                            }
                            // A time synchronization (0x24) the device did not ask for.
                            if arguments["command"] == 0x24 && payload.len() == 10 {
                                s.tuya_time_pushes += 1;
                                tuya_written = Some(vec![]);
                            }
                            s.generic_commands += 1;
                            result = json!({"source":"emulator","cluster":cluster,"command":arguments["command"],"response_command":11,"time_pushes":s.tuya_time_pushes});
                            changed.push(ieee);
                            None
                        } else {
                            match (known, spec) {
                                (true, Some(_)) => {
                                    let ieee = ieee.clone().unwrap();
                                    let endpoint = endpoint.unwrap();
                                    let mut refusal = None;
                                    let key = (ieee.as_str(), endpoint, cluster);
                                    match arguments["op"].as_str().unwrap_or(action.as_str()) {
                                        "zcl.read" => {
                                            let ids = arguments["attributes"]
                                                .as_array()
                                                .map(Vec::as_slice)
                                                .unwrap_or_default();
                                            result = generic_read(&mut s, key, ids);
                                        }
                                        "zcl.write" => {
                                            match generic_write(&mut s, key, arguments) {
                                                Ok(written) => result = written,
                                                Err(message) => refusal = Some(message),
                                            }
                                        }
                                        _ => {
                                            let payload = arguments["payload_hex"]
                                                .as_str()
                                                .and_then(|p| hex::decode(p).ok())
                                                .unwrap_or_default();
                                            if let Some((attribute, value)) = command_effect(
                                                cluster,
                                                arguments["command"].as_u64().unwrap_or(0) as u8,
                                                &payload,
                                            ) {
                                                s.generic.insert(
                                                    (ieee.clone(), endpoint, cluster, attribute),
                                                    value,
                                                );
                                            }
                                            s.generic_commands += 1;
                                            // Identify: record how long the device was asked
                                            // to identify itself.
                                            if cluster == 0x0003 && arguments["command"] == 0 {
                                                s.identify_requests += 1;
                                                s.last_identify = json!({"ieee":ieee,"endpoint":endpoint,"identify_time":payload.get(..2).map(|t| u16::from_le_bytes([t[0], t[1]]))});
                                            }
                                            // Echo the payload for verification, except a Set PIN Code
                                            // credential: only its user, status and type bytes.
                                            let echoed =
                                                match (cluster, arguments["command"].as_u64()) {
                                                    (0x0101, Some(5)) => json!(hex::encode(
                                                        payload.get(..4).unwrap_or_default()
                                                    )),
                                                    _ => arguments["payload_hex"].clone(),
                                                };
                                            result = json!({"source":"emulator","cluster":cluster,"command":arguments["command"],"payload_hex":echoed,"response_command":11,"commands_received":s.generic_commands});
                                        }
                                    }
                                    if refusal.is_none() {
                                        changed.push(ieee);
                                    }
                                    refusal
                                }
                                _ => Some("cluster absent from endpoint"),
                            }
                        }
                    }
                    "network.permit_join" => {
                        let seconds = arguments["seconds"].as_u64().unwrap_or(0).min(254);
                        let scope = arguments["scope"].as_str().unwrap_or("network");
                        let replace = arguments["replace"] == true;
                        let until = (seconds > 0).then(|| {
                            (chrono::Utc::now() + chrono::Duration::seconds(seconds as i64))
                                .to_rfc3339()
                        });
                        // An opening window may carry one device's install code.
                        let code = arguments.get("install_code").filter(|_| seconds > 0);
                        let code = code.map(InstallCode::from_wire);
                        let error = match (seconds, scope) {
                            _ if matches!(code, Some(None)) => Some("invalid install code"),
                            _ if code.is_some() && !s.pairing.install_codes => {
                                Some("this adapter can't pair with install codes")
                            }
                            (0, _) | (_, "network") => {
                                // The broadcast reaches every router, closing router windows.
                                s.permit_join_seconds = seconds;
                                s.pairing.broadcast(seconds);
                                result = json!({"permit_join_until":until,"scope":"network"});
                                None
                            }
                            (_, "coordinator") => {
                                if replace {
                                    s.pairing.broadcast(0);
                                }
                                s.permit_join_seconds = seconds;
                                result = json!({"permit_join_until":until,"scope":"coordinator"});
                                None
                            }
                            (_, "router") => match ieee.clone() {
                                Some(router) if s.devices.iter().any(|d| d.ieee == router) => {
                                    if replace {
                                        s.pairing.broadcast(0);
                                    }
                                    s.permit_join_seconds = 0;
                                    if s.pairing.router_response == "reject" {
                                        Some("router rejected the permit-joining request")
                                    } else {
                                        s.pairing.unicast(router, seconds);
                                        result = json!({"permit_join_until":until,"scope":"router","via":arguments["via"]});
                                        None
                                    }
                                }
                                _ => Some("router not found"),
                            },
                            _ => Some("unknown pairing scope"),
                        };
                        if error.is_none()
                            && let Some(Some(code)) = &code
                        {
                            s.pairing.install_code(code);
                            result["install_code"] = json!({"ieee":code.ieee_text()});
                        }
                        error
                    }
                    "network.channel.set" => {
                        let channel = arguments["channel"].as_u64().unwrap_or(0) as u8;
                        let previous = s.security.value.channel;
                        let id = if previous == channel {
                            s.security.value.nwk_update_id
                        } else {
                            s.security.change_channel(channel)?
                        };
                        result = json!({"previous_channel":previous,"channel":s.security.value.channel,"nwk_update_id":id,"broadcasts":u8::from(previous != channel),"verified":true,"source":"emulator"});
                        None
                    }
                    "network.channel.scan" => {
                        // Busy around Wi-Fi channels 1, 6 and 11, quiet at the edges and gaps.
                        const ENERGY: [u8; 16] = [
                            140, 150, 135, 120, 30, 170, 185, 175, 160, 45, 95, 110, 100, 80, 25,
                            18,
                        ];
                        let duration = zeesm::channel_scan::duration(&arguments).unwrap_or(3);
                        let readings: Vec<_> = (11u8..)
                            .zip(ENERGY)
                            .map(|(c, e)| (c, zeesm::channel_scan::Reading::Energy(e)))
                            .collect();
                        result = zeesm::channel_scan::report(
                            "emulator",
                            &readings,
                            Some(s.security.value.channel),
                            duration,
                        );
                        None
                    }
                    "diagnostics.scan" => {
                        result = json!({"actuations":s.actuations,"device_count":s.devices.len(),"channel":s.security.value.channel,"group_count":s.groups.len(),"source":"emulator","permit_join_seconds":s.permit_join_seconds,"pairing":s.pairing.observed(),"identify_requests":s.identify_requests,"last_identify":s.last_identify});
                        None
                    }
                    "scene.store" | "scene.read" | "scene.recall" | "scene.remove" => {
                        let group = arguments["zigbee_group_id"]
                            .as_u64()
                            .filter(|v| *v <= 65535);
                        let scene = arguments["zigbee_scene_id"].as_u64().filter(|v| *v <= 255);
                        if let (Some(group), Some(scene), Some(members)) = (
                            group,
                            scene,
                            arguments["members"].as_array().filter(|m| m.len() <= 32),
                        ) {
                            let mut outcomes = vec![];
                            if let Some(removals) = arguments["remove_members"]
                                .as_array()
                                .filter(|m| m.len() + members.len() <= 32)
                            {
                                for member in removals {
                                    let key = (
                                        group as u16,
                                        scene as u8,
                                        member["ieee"].as_str().unwrap_or("").to_owned(),
                                        member["endpoint"].as_u64().unwrap_or(0) as u8,
                                    );
                                    if matches!(action.as_str(), "scene.store" | "scene.remove") {
                                        s.scenes.remove(&key);
                                    }
                                    zeesm::scene_values::outcomes(
                                        &mut outcomes,
                                        member,
                                        if s.scenes.contains_key(&key) {
                                            "failed"
                                        } else {
                                            "confirmed"
                                        },
                                        "removed scene readback",
                                    );
                                }
                            }
                            for member in members {
                                let ieee = member["ieee"].as_str().unwrap_or("");
                                let key = (
                                    group as u16,
                                    scene as u8,
                                    ieee.to_owned(),
                                    member["endpoint"].as_u64().unwrap_or(0) as u8,
                                );
                                let supported =
                                    s.devices.iter().any(|d| {
                                        d.ieee == ieee
                                            && d.endpoints().iter().any(|e| {
                                                json!(e.id) == member["endpoint"]
                                                    && e.input_clusters.contains(&5)
                                            })
                                    }) && s.groups.get(&(group as u16)).is_some_and(|g| {
                                        g.iter().any(|m| {
                                            m["ieee"] == ieee && m["endpoint"] == member["endpoint"]
                                        })
                                    });
                                let status = if !supported
                                    && action == "scene.remove"
                                    && !s.scenes.contains_key(&key)
                                {
                                    "confirmed"
                                } else if !supported {
                                    "failed"
                                } else {
                                    if action == "scene.store" {
                                        // Capture: the light stores what it is now, in the
                                        // keys the gateway observed.
                                        let stored = if arguments["capture"] == true {
                                            captured(
                                                &s,
                                                ieee,
                                                &member["endpoint"],
                                                &member["values"],
                                            )
                                        } else {
                                            member["values"].clone()
                                        };
                                        s.scenes.insert(key.clone(), stored);
                                    }
                                    if action == "scene.remove" {
                                        s.scenes.remove(&key);
                                    }
                                    if action == "scene.recall"
                                        && let Some(values) = s.scenes.get(&key).cloned()
                                    {
                                        let endpoint =
                                            member["endpoint"].as_u64().unwrap_or(0) as u8;
                                        if let Some(on) = values["on"].as_bool() {
                                            s.switches.insert((ieee.to_owned(), endpoint), on);
                                        }
                                        if let Some(level) = values["level"].as_u64() {
                                            s.levels
                                                .insert((ieee.to_owned(), endpoint), level as u8);
                                        }
                                        if let (Some(x), Some(y)) =
                                            (values["color_x"].as_f64(), values["color_y"].as_f64())
                                        {
                                            let color = s
                                                .colors
                                                .get_mut(&(ieee.to_owned(), endpoint))
                                                .ok_or_else(|| {
                                                    anyhow::anyhow!(
                                                        "scene endpoint has no color control"
                                                    )
                                                })?;
                                            color.x = (x * 65536.0).round() as u16;
                                            color.y = (y * 65536.0).round() as u16;
                                            color.mode = 1;
                                        }
                                        // Hue/saturation and color temperature apply as the
                                        // equivalent Color Control command would.
                                        let command = if values.get("hue").is_some() {
                                            Some((
                                                "color.hs.set",
                                                json!({"hue":values["hue"],"saturation":values["saturation"]}),
                                            ))
                                        } else {
                                            values.get("color_temperature_mired").map(|mired| {
                                                ("color.temperature.set", json!({"mired":mired}))
                                            })
                                        };
                                        if let Some((action, arguments)) = command {
                                            let frame = color_frame(action, &arguments);
                                            let capabilities = s.color_capabilities;
                                            s.colors
                                                .get_mut(&(ieee.to_owned(), endpoint))
                                                .ok_or_else(|| {
                                                    anyhow::anyhow!(
                                                        "scene endpoint has no color control"
                                                    )
                                                })?
                                                .command(&frame, capabilities, "normal")?;
                                        }
                                        s.actuations += 1;
                                        changed.push(ieee.to_owned());
                                    }
                                    if (action == "scene.remove" && !s.scenes.contains_key(&key))
                                        || (action == "scene.store" && arguments["capture"] == true)
                                        || (action != "scene.remove"
                                            && s.scenes.get(&key) == Some(&member["values"]))
                                    {
                                        "confirmed"
                                    } else {
                                        "failed"
                                    }
                                };
                                let first = outcomes.len();
                                zeesm::scene_values::outcomes(
                                    &mut outcomes,
                                    member,
                                    status,
                                    if supported {
                                        "device scene response"
                                    } else {
                                        "scene cluster unsupported"
                                    },
                                );
                                // Emulated devices store values as Add Scene does, or capture
                                // their own state, without changing it.
                                if action == "scene.store" {
                                    let capture = arguments["capture"] == true;
                                    let stored = s.scenes.get(&key).cloned();
                                    for outcome in &mut outcomes[first..] {
                                        outcome["stored_with"] =
                                            json!(supported.then_some(if capture {
                                                "store_current_state"
                                            } else {
                                                "add_scene"
                                            }));
                                        outcome["light_changed"] = json!(false);
                                        if capture
                                            && supported
                                            && let Some(stored) = &stored
                                        {
                                            outcome["stored"] = stored.clone();
                                        }
                                    }
                                }
                            }
                            result = json!({"members":outcomes,"execution":"device"});
                            None
                        } else {
                            Some("invalid device scene arguments")
                        }
                    }
                    "device.reconcile" => match ieee.clone() {
                        Some(device) if s.devices.iter().any(|d| d.ieee == device) => {
                            result = reconcile(&mut s, &device, &quiet, &arguments);
                            None
                        }
                        _ => Some("device not found"),
                    },
                    "binding.set" | "binding.read" | "binding.remove" => {
                        let key = arguments["binding_id"].as_str().unwrap_or("").to_owned();
                        let source = arguments["source"]["ieee"].as_str().unwrap_or("");
                        let supported = s.devices.iter().any(|d| {
                            d.ieee == source
                                && d.endpoints().iter().any(|e| {
                                    json!(e.id) == arguments["source"]["endpoint"]
                                        && e.input_clusters
                                            .iter()
                                            .chain(&e.output_clusters)
                                            .any(|c| json!(c) == arguments["cluster"])
                                })
                        });
                        if s.asleep_binding_requests > 0 && s.devices[0].ieee == source {
                            s.asleep_binding_requests -= 1;
                            Some("device did not answer; it must be awake to change bindings")
                        } else if key.is_empty() || !supported {
                            Some("binding source does not support this cluster")
                        } else if silent(&quiet, source) {
                            Some("device did not answer")
                        } else {
                            if action == "binding.set" {
                                s.bindings.insert(key.clone(), arguments.clone());
                            }
                            if action == "binding.remove" {
                                s.bindings.remove(&key);
                            }
                            result = json!({"binding":arguments,"present":s.bindings.contains_key(&key),"verified":true});
                            None
                        }
                    }
                    "group.create"
                    | "group.members.set"
                    | "group.read"
                    | "group.remove"
                    | "group.switch.set"
                    | "group.level.set"
                    | "group.color.xy.set"
                    | "group.color.hs.set"
                    | "group.color.temperature.set" => {
                        let group_id = arguments["zigbee_group_id"]
                            .as_u64()
                            .filter(|g| (1..=0xfff7).contains(g));
                        if let (Some(group_id), Some(members)) = (
                            group_id,
                            arguments["members"].as_array().filter(|m| m.len() <= 32),
                        ) {
                            let group_id = group_id as u16;
                            if matches!(action.as_str(), "group.create" | "group.members.set") {
                                let supported: Vec<Value> = members
                                    .iter()
                                    .filter(|m| {
                                        m["ieee"].as_str().is_some_and(|id| {
                                            s.switches.contains_key(&(
                                                id.to_owned(),
                                                m["endpoint"].as_u64().unwrap_or(0) as u8,
                                            ))
                                        })
                                    })
                                    .cloned()
                                    .collect();
                                // A device that does not answer keeps the membership it had.
                                let previous = s.groups.get(&group_id).cloned().unwrap_or_default();
                                let mut kept = vec![];
                                for member in supported {
                                    if !silent(&quiet, member["ieee"].as_str().unwrap_or("")) {
                                        kept.push(member);
                                    }
                                }
                                for member in previous {
                                    if silent(&quiet, member["ieee"].as_str().unwrap_or("")) {
                                        kept.push(member);
                                    }
                                }
                                s.groups.insert(group_id, kept);
                            }
                            // With `detach` the bindings to the group are unbound in their
                            // sources first.
                            let mut unbound = vec![];
                            if action == "group.remove" {
                                for binding in arguments["unbind"].as_array().into_iter().flatten()
                                {
                                    let source = binding["source"]["ieee"].as_str().unwrap_or("");
                                    let status = if silent(&quiet, source) {
                                        "unknown"
                                    } else {
                                        s.bindings
                                            .remove(binding["binding_id"].as_str().unwrap_or(""));
                                        "confirmed"
                                    };
                                    unbound.push(json!({"binding_id":binding["binding_id"],"status":status,"evidence":"emulated table readback"}));
                                }
                                // A silent member keeps its membership, as a device that does
                                // not answer would.
                                let kept = s
                                    .groups
                                    .get(&group_id)
                                    .cloned()
                                    .unwrap_or_default()
                                    .into_iter()
                                    .filter(|m| silent(&quiet, m["ieee"].as_str().unwrap_or("")))
                                    .collect::<Vec<_>>();
                                if kept.is_empty() {
                                    s.groups.remove(&group_id);
                                } else {
                                    s.groups.insert(group_id, kept);
                                }
                                s.scenes
                                    .retain(|key, _| key.0 != group_id || silent(&quiet, &key.2));
                            }
                            let actual = s.groups.get(&group_id).cloned().unwrap_or_default();
                            let removals = arguments["remove_members"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default();
                            let light = zeesm::groups::light(&action).is_some();
                            let mut outcomes:Vec<_>=members.iter().chain(&removals).map(|m|{
                                let known=actual.iter().any(|v|v["ieee"]==m["ieee"] && v["endpoint"]==m["endpoint"]);
                                let should_exist=action!="group.remove"&&!removals.iter().any(|r|r["component_id"]==m["component_id"]);
                                let mut outcome=json!({"component_id":m["component_id"],"status":if known==should_exist {"confirmed"}else{"failed"}});
                                if light&&m["control"]!=true {outcome["control"]=json!("not_offered");}
                                outcome
                            }).collect();
                            let sent = members.iter().chain(&removals);
                            for (outcome, member) in outcomes.iter_mut().zip(sent) {
                                if silent(&quiet, member["ieee"].as_str().unwrap_or("")) {
                                    outcome["status"] = json!("unconfirmed");
                                }
                            }
                            if light && !actual.is_empty() {
                                let lit = group_lights(&mut s, &action, &arguments, &actual)?;
                                changed.extend(lit);
                                s.actuations += 1;
                            }
                            if action == "group.switch.set" && !actual.is_empty() {
                                for member in &actual {
                                    if let Some(ieee) = member["ieee"].as_str()
                                        && let Some(state) = s.switches.get_mut(&(
                                            ieee.to_owned(),
                                            member["endpoint"].as_u64().unwrap_or(0) as u8,
                                        ))
                                    {
                                        *state = arguments["on"].as_bool().unwrap_or(*state);
                                        changed.push(ieee.to_owned());
                                    }
                                }
                                s.actuations += 1;
                            }
                            result = json!({"members":outcomes,"confirmed_members":actual.iter().map(|m|m["component_id"].clone()).collect::<Vec<_>>()});
                            if action == "group.remove" {
                                result["bindings"] = json!(unbound);
                            }
                            None
                        } else {
                            Some("invalid group request")
                        }
                    }
                    _ => Some("unsupported emulator action"),
                };
                if let Some(message) = error {
                    Reply::Failed {
                        id,
                        message: message.into(),
                        cause: None,
                    }
                } else {
                    result["actuations"] = json!(s.actuations);
                    s.seen.insert(id, result.clone());
                    if s.seen.len() > 1000
                        && let Some(first) = s.seen.keys().next().copied()
                    {
                        s.seen.remove(&first);
                    }
                    let mut completed_reports = reports(
                        &s,
                        &s.devices
                            .iter()
                            .filter(|d| changed.contains(&d.ieee))
                            .cloned()
                            .collect::<Vec<_>>(),
                    );
                    if let Some(written) = &tuya_written {
                        completed_reports.retain(|r| {
                            r.cluster == zeesm::tuya::CLUSTER && written.contains(&r.attribute)
                        });
                    }
                    if matches!(
                        action.as_str(),
                        "switch.set"
                            | "switch.toggle"
                            | "level.set"
                            | "color.xy.set"
                            | "color.hs.set"
                            | "color.temperature.set"
                            | "device.read"
                            | "group.switch.set"
                            | "group.level.set"
                            | "group.color.xy.set"
                            | "group.color.hs.set"
                            | "group.color.temperature.set"
                            | "scene.recall"
                    ) {
                        match s.completion_report_mode.as_str() {
                            "none" => completed_reports.clear(),
                            "late" => late = std::mem::take(&mut completed_reports),
                            "unrelated" => {
                                completed_reports = reports(&s, &s.devices)
                                    .into_iter()
                                    .filter(|r| r.cluster == 1026 && Some(&r.ieee) != ieee.as_ref())
                                    .take(1)
                                    .collect()
                            }
                            "mismatch" => {
                                for report in &mut completed_reports {
                                    if let Some(value) = report.value.as_bool() {
                                        report.value = json!(!value);
                                    } else if report.cluster == 8 {
                                        report.value =
                                            json!((report.value.as_u64().unwrap_or(0) + 1) % 255);
                                    } else if report.cluster == 768 && report.attribute != 8 {
                                        report.value =
                                            json!(if report.value == 250 { 251 } else { 250 });
                                    }
                                }
                            }
                            "unknown" => {
                                for report in &mut completed_reports {
                                    report.value = Value::Null;
                                }
                            }
                            "invalid" => {
                                for report in &mut completed_reports {
                                    report.value = json!("invalid attribute bytes");
                                }
                            }
                            _ => {}
                        }
                    }
                    if s.stall_toggle_reply && action == "switch.toggle" {
                        drop(s);
                        // Retain the connection after actuation without sending a response.
                        // Other connections remain available for independent diagnostic reads.
                        std::future::pending::<()>().await;
                        unreachable!();
                    }
                    if action == "switch.toggle" && s.inbound_fault != "normal" {
                        let mode = std::mem::replace(&mut s.inbound_fault, "normal".into());
                        if mode == "frame" {
                            use tokio::io::AsyncWriteExt;
                            writer.lock().await.write_u32(8193).await?;
                            return Ok(());
                        }
                        let inflated = json!(vec![json!({"x":0}); 500]);
                        if mode == "reports" {
                            Reply::Reports {
                                reports: vec![Report {
                                    ieee: s.devices[0].ieee.clone(),
                                    endpoint: 1,
                                    cluster: 6,
                                    attribute: 0,
                                    value: inflated,
                                }],
                                link: None,
                            }
                        } else {
                            Reply::Completed {
                                id,
                                reports: completed_reports,
                                result: inflated,
                            }
                        }
                    } else {
                        Reply::Completed {
                            id,
                            reports: completed_reports,
                            result,
                        }
                    }
                }
            }
        };
        // Large fan-out commands can produce many ordinary attribute reports.
        // Stream those separately instead of exceeding the same 8 KiB framing
        // contract enforced for every coordinator message. Only reports still
        // in Completed carry that operation's direct completion attribution.
        if let Reply::Completed { reports, .. } = &mut reply
            && reports.len() > 12
        {
            let extra = reports.split_off(12);
            for batch in extra.chunks(12) {
                write_frame(
                    &mut *writer.lock().await,
                    &Reply::Reports {
                        reports: batch.to_vec(),
                        link: None,
                    },
                )
                .await?;
            }
        }
        {
            let mut writer = writer.lock().await;
            let sending = write_frame(&mut *writer, &reply);
            if let Some(transfer) = &restoring {
                tokio::time::timeout_at(transfer.deadline, sending).await??;
            } else {
                sending.await?;
            }
        }
        if !late.is_empty() {
            let writer = writer.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                let reply = Reply::Reports {
                    reports: late,
                    link: None,
                };
                if let Err(error) = write_frame(&mut *writer.lock().await, &reply).await {
                    eprintln!("late reports were not sent: {error}");
                }
            });
        }
        if subscribe {
            let (count, ieee, interval) = {
                let s = state.lock().await;
                (
                    s.button_events,
                    s.devices[0].ieee.clone(),
                    s.button_interval_ms,
                )
            };
            if count > 0 {
                let writer = writer.clone();
                _button_publisher = Some(Publisher(tokio::spawn(async move {
                    for index in 0..count {
                        tokio::time::sleep(std::time::Duration::from_millis(interval)).await;
                        let command = button_fixture::command(index as usize, ieee.clone());
                        if !tokio::time::timeout(std::time::Duration::from_secs(1), async {
                            write_frame(
                                &mut *writer.lock().await,
                                &Reply::ClusterCommand {
                                    link: Some(fixture_link(&command.ieee)),
                                    command,
                                },
                            )
                            .await
                        })
                        .await
                        .is_ok_and(|r| r.is_ok())
                        {
                            break;
                        }
                    }
                })));
            }
            let attribute_file = state.lock().await.attribute_file.clone();
            if let Some(path) = attribute_file {
                let writer = writer.clone();
                let state = state.clone();
                _attribute_publisher = Some(Publisher(tokio::spawn(async move {
                    let mut last = String::new();
                    loop {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        let Ok(text) = std::fs::read_to_string(&path) else {
                            continue;
                        };
                        if text == last {
                            continue;
                        }
                        last = text;
                        let Ok(entries) = serde_json::from_str::<Vec<Value>>(&last) else {
                            continue;
                        };
                        // Entries with a `command` are device-originated cluster commands.
                        let (commands, entries): (Vec<_>, Vec<_>) = entries
                            .into_iter()
                            .partition(|e| e.get("command").is_some());
                        let ieee = state.lock().await.devices[0].ieee.clone();
                        // The device an entry names, else the first.
                        let sender = |e: &Value| {
                            e["ieee"]
                                .as_str()
                                .map_or_else(|| ieee.clone(), str::to_owned)
                        };
                        for (sequence, e) in commands.iter().enumerate() {
                            state
                                .lock()
                                .await
                                .woke
                                .insert(sender(e), tokio::time::Instant::now());
                            let command = zeesm::device_events::ClusterCommand {
                                ieee: sender(e),
                                endpoint: e["endpoint"].as_u64().unwrap_or(1) as u8,
                                cluster: e["cluster"].as_u64().unwrap_or(0) as u16,
                                command: e["command"].as_u64().unwrap_or(0) as u8,
                                // An entry may repeat a sequence number, as a device that
                                // missed its answer does.
                                sequence: e["sequence"]
                                    .as_u64()
                                    .map_or(sequence as u8, |s| s as u8),
                                server_to_client: e["server_to_client"].as_bool().unwrap_or(false),
                                manufacturer: e["manufacturer"].as_u64().map(|m| m as u16),
                                payload: e["payload_hex"]
                                    .as_str()
                                    .and_then(|p| hex::decode(p).ok())
                                    .unwrap_or_default(),
                            };
                            if write_frame(
                                &mut *writer.lock().await,
                                &Reply::ClusterCommand {
                                    link: Some(fixture_link(&command.ieee)),
                                    command,
                                },
                            )
                            .await
                            .is_err()
                            {
                                return;
                            }
                        }
                        // A `silent` entry is the device's current value without a report: only a
                        // read or a Tuya query reveals it.
                        let reports = {
                            let mut s = state.lock().await;
                            entries
                                .iter()
                                .filter_map(|e| {
                                    let key = (
                                        sender(e),
                                        e["endpoint"].as_u64().unwrap_or(1) as u8,
                                        e["cluster"].as_u64().unwrap_or(0) as u16,
                                        e["attribute"].as_u64().unwrap_or(0) as u16,
                                    );
                                    s.generic.insert(key.clone(), e["value"].clone());
                                    if e["silent"] != true {
                                        s.woke.insert(key.0.clone(), tokio::time::Instant::now());
                                    }
                                    (e["silent"] != true).then(|| Report {
                                        ieee: key.0,
                                        endpoint: key.1,
                                        cluster: key.2,
                                        attribute: key.3,
                                        value: e["value"].clone(),
                                    })
                                })
                                .collect::<Vec<_>>()
                        };
                        if reports.is_empty() && !entries.is_empty() {
                            continue;
                        }
                        let link = reports.first().map(|r| fixture_link(&r.ieee));
                        let reply = Reply::Reports { reports, link };
                        if write_frame(&mut *writer.lock().await, &reply)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                })));
            }
            let (rate, rate_file) = {
                let s = state.lock().await;
                (s.report_rate, s.rate_file.clone())
            };
            if rate > 0 || rate_file.is_some() {
                let writer = writer.clone();
                let state = state.clone();
                publisher = Some(Publisher(tokio::spawn(async move {
                    let mut rate = rate;
                    let mut checked = tokio::time::Instant::now();
                    let mut next = tokio::time::Instant::now();
                    loop {
                        if let Some(path) = &rate_file
                            && checked.elapsed() >= std::time::Duration::from_secs(1)
                        {
                            checked = tokio::time::Instant::now();
                            if let Some(value) = std::fs::read_to_string(path)
                                .ok()
                                .and_then(|v| v.trim().parse::<u32>().ok())
                            {
                                if value != rate {
                                    next = tokio::time::Instant::now();
                                }
                                rate = value.min(1000);
                            }
                        }
                        if rate == 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            continue;
                        }
                        next += std::time::Duration::from_secs_f64(1.0 / rate as f64);
                        // Skip missed ticks instead of bursting to catch up.
                        let now = tokio::time::Instant::now();
                        if next < now {
                            next = now;
                        }
                        tokio::time::sleep_until(next).await;
                        let report = {
                            let mut s = state.lock().await;
                            let descriptor = s.devices[s.report_sequence % s.devices.len()].clone();
                            s.report_sequence = s.report_sequence.wrapping_add(1);
                            let mut values = reports(&s, &[descriptor]);
                            let property = (s.report_sequence.wrapping_sub(1) / s.devices.len())
                                % values.len();
                            let mut report = values.swap_remove(property);
                            if report.cluster == 1026 {
                                report.value =
                                    json!(2150 + (s.report_sequence / s.devices.len()) % 10);
                            }
                            report
                        };
                        if !tokio::time::timeout(std::time::Duration::from_secs(1), async {
                            write_frame(
                                &mut *writer.lock().await,
                                &Reply::Reports {
                                    link: Some(fixture_link(&report.ieee)),
                                    reports: vec![report],
                                },
                            )
                            .await
                        })
                        .await
                        .is_ok_and(|r| r.is_ok())
                        {
                            break;
                        }
                    }
                })));
            }
        }
    }
}

fn topology_neighbor(
    ieee: &str,
    address: usize,
    device_type: u8,
    relationship: u8,
    depth: u8,
) -> zeesm::topology::Neighbor {
    zeesm::topology::Neighbor {
        ieee: ieee.into(),
        address: address as u16,
        device_type,
        relationship,
        depth,
        lqi: (220usize.saturating_sub(address % 60)) as u8,
    }
}
