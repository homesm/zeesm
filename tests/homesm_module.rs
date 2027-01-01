//! `zeesm module` against emulated coordinators, with this test acting as the HomeSM core over
//! HomeSM's module protocol: hello, snapshots, subscribe, a command and its outcome, refusals,
//! button events, a pairing window, a backup, a removal, the set-up conversations and shutdown.
#![cfg(feature = "homesm-module")]

#[path = "support/ports.rs"]
mod ports;

use futures_util::{SinkExt, StreamExt};
use homesm_protocol::transport::{ClientStream, connect, endpoint_for, ws_client};
use homesm_protocol::{Incoming, RpcError, rpc};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

const NETWORK: &str = "0d5b8f63-5f0c-4b8e-9d0e-3f6b2a1c7e45";

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The test's side of the protocol: what the HomeSM core does.
struct Core {
    ws: WebSocketStream<ClientStream>,
    next: u64,
    /// Notifications that arrived while a response was awaited.
    inbox: VecDeque<(String, Value)>,
}

impl Core {
    async fn connect(endpoint: &str) -> Self {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Ok(stream) = connect(endpoint).await
                && let Ok(ws) = ws_client(stream).await
            {
                return Self {
                    ws,
                    next: 1,
                    inbox: VecDeque::new(),
                };
            }
            assert!(
                Instant::now() < deadline,
                "the module did not listen on {endpoint}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn read(&mut self, until: Instant) -> Option<Incoming> {
        loop {
            let message = tokio::time::timeout_at(until, self.ws.next())
                .await
                .ok()??
                .ok()?;
            if let Message::Text(text) = message {
                return Some(
                    Incoming::parse(text.as_str()).expect("the module sent valid JSON-RPC"),
                );
            }
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        let id = self.next;
        self.next += 1;
        self.ws
            .send(Message::text(rpc::request(id, method, &params)))
            .await
            .expect("send");
        let until = Instant::now() + Duration::from_secs(70);
        loop {
            match self.read(until).await {
                Some(Incoming::Response { id: got, result }) if got == id => return Ok(result),
                Some(Incoming::Error {
                    id: Some(got),
                    error,
                }) if got == id => return Err(error),
                Some(Incoming::Notification { method, params }) => {
                    self.inbox.push_back((method, params))
                }
                Some(other) => panic!("unexpected message while waiting for {method}: {other:?}"),
                None => panic!("no answer to {method}"),
            }
        }
    }

    /// The first notification `method` whose params `matches`, within `seconds`.
    async fn wait(
        &mut self,
        method: &str,
        seconds: u64,
        matches: impl Fn(&Value) -> bool,
    ) -> Value {
        if let Some(i) = self
            .inbox
            .iter()
            .position(|(m, p)| m == method && matches(p))
        {
            return self.inbox.remove(i).map(|(_, p)| p).unwrap_or_default();
        }
        let until = Instant::now() + Duration::from_secs(seconds);
        loop {
            match self.read(until).await {
                Some(Incoming::Notification { method: m, params }) => {
                    if m == method && matches(&params) {
                        return params;
                    }
                    self.inbox.push_back((m, params));
                    // Keep the inbox bounded: old notifications nobody waits for go.
                    while self.inbox.len() > 4096 {
                        self.inbox.pop_front();
                    }
                }
                Some(other) => panic!("unexpected message while waiting for {method}: {other:?}"),
                None => panic!("no {method} notification arrived within {seconds} s"),
            }
        }
    }

    async fn hello(&mut self) -> Value {
        self.request(
            "hello",
            json!({"core_version":"0.1.0","protocols":[1],"catalogue":"2026.11.0"}),
        )
        .await
        .expect("hello")
    }
}

fn module(data: &Path, endpoint: &str) -> Process {
    Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["module", "--endpoint", endpoint, "--data"])
            .arg(data)
            // As the core does: the module's standard input stays open while it runs.
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("zeesm module starts"),
    )
}

/// Devices in an inventory snapshot or change, by model.
fn device<'a>(devices: &'a Value, model: &str) -> &'a Value {
    devices
        .as_array()
        .and_then(|d| d.iter().find(|d| d["model_id"] == model))
        .unwrap_or_else(|| panic!("no {model} in {devices}"))
}

fn part<'a>(device: &'a Value, name: &str) -> &'a Value {
    device["parts"]
        .as_array()
        .and_then(|p| p.iter().find(|p| p["part"] == name))
        .unwrap_or_else(|| panic!("no part {name} in {device}"))
}

fn capabilities(part: &Value) -> Vec<String> {
    part["capabilities"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter_map(|c| c["capability"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn the_module_serves_an_emulated_network_to_the_core() {
    let dir = tempfile::tempdir().unwrap();
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
    emulator
        .args([
            "--network-id",
            NETWORK,
            "--devices",
            "3",
            "--button-events",
            "2000",
            "--button-interval-ms",
            "250",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-emulator").await;
    let _radio = Process(radio);
    // A provisioned module: its settings name the emulated coordinator.
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("zeesm.toml"),
        format!(
            "schema_version = 1\ndata_dir = {:?}\n[api]\nlisten = \"127.0.0.1:8787\"\nunix_socket = \"\"\n[ota]\nindex_sources = []\n[[networks]]\nid = \"{NETWORK}\"\nname = \"Zigbee\"\nbackend = \"emulator\"\ntransport = \"tcp:127.0.0.1:{port}\"\nmode = \"attach\"\n",
            data.join("zeesm").to_string_lossy()
        ),
    )
    .unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let mut process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;

    // hello names the module, its offers and set-up conversations.
    let hello = core.hello().await;
    assert_eq!(hello["protocol"], 1);
    assert_eq!(hello["module"]["id"], "zigbee");
    assert_eq!(hello["module"]["name"], "Zigbee");
    let flows: Vec<&str> = hello["module"]["setup"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["id"].as_str())
        .collect();
    assert_eq!(
        flows,
        [
            "network",
            "install_code",
            "touchlink",
            "channel",
            "radio",
            "groups",
            "scenes",
            "bindings",
            "checkup",
            "map",
            "reconnect"
        ]
    );
    // What each is for: setting up the network, adding devices, finding the best channel,
    // bringing a device back, or none (changing a running network, listed under it).
    let purposes: Vec<Value> = hello["module"]["setup"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["purpose"].clone())
        .collect();
    assert_eq!(
        Value::Array(purposes),
        json!([
            "network",
            "add",
            "add",
            "channel",
            null,
            null,
            null,
            null,
            null,
            null,
            "reconnect"
        ])
    );
    assert_eq!(
        hello["module"]["setup"][3]["title"],
        "Find the best channel"
    );
    // It reads devices again on request and updates their firmware.
    let offers = hello["module"]["offers"].as_array().unwrap();
    for offer in ["refresh", "firmware"] {
        assert!(offers.contains(&json!(offer)), "{hello}");
    }
    // A module of Zigbee devices, found by the makers people look for.
    assert_eq!(hello["module"]["connects"], json!(["zigbee"]));
    let brands = hello["module"]["brands"].as_array().unwrap();
    assert!(
        brands.len() <= 40 && brands.contains(&json!("Aqara")) && brands.contains(&json!("IKEA"))
    );
    let refused = core
        .request(
            "hello",
            json!({"core_version":"9","protocols":[7],"catalogue":"x"}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, 1006);

    // The core subscribes and sees the network start and the devices arrive.
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    // The network as HomeSM shows it: a Zigbee network with its radio, channel, devices and
    // the conversations that apply to it.
    let deadline = Instant::now() + Duration::from_secs(60);
    let network = loop {
        let health = core.request("health", json!({})).await.unwrap();
        let network = health["networks"][0].clone();
        if network["devices"] == 3 {
            break network;
        }
        assert!(Instant::now() < deadline, "{health}");
        core.wait("health.changed", 10, |_| true).await;
    };
    assert_eq!(network["id"], NETWORK);
    assert_eq!(network["type"], "zigbee");
    assert_eq!(network["title"], "Zigbee network");
    assert_eq!(network["state"], "running");
    assert_eq!(network["channel"], 15);
    assert_eq!(
        (&network["pairing"], &network["backup"]),
        (&json!(true), &json!(true))
    );
    let radio = &network["radios"][0];
    assert_eq!(radio["id"], "coordinator");
    assert!(
        radio["title"]
            .as_str()
            .unwrap()
            .starts_with("Network coordinator 127.0.0.1:"),
        "{network}"
    );
    assert_eq!(radio["state"], "running");
    assert!(
        radio["detail"].as_str().unwrap().starts_with("Zigbee"),
        "{network}"
    );
    // The emulator's driver changes channel and takes install codes, but has no Touchlink.
    assert_eq!(
        network["setup"],
        json!([
            "network",
            "install_code",
            "channel",
            "radio",
            "groups",
            "scenes",
            "bindings",
            "checkup",
            "map",
            "reconnect"
        ]),
        "{network}"
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    let inventory = loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        let devices = snapshot["devices"].as_array().cloned().unwrap_or_default();
        if devices.len() == 3 && devices.iter().all(|d| d["availability"] == "online") {
            break snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "the emulated devices did not come online: {snapshot}"
        );
        core.wait("inventory.changed", 10, |_| true).await;
    };
    let devices = &inventory["devices"];
    let switch = device(devices, "Emulated switch 3");
    assert_eq!(
        switch["kind"], "light",
        "a device that says it is a light, and switches: {switch}"
    );
    assert_eq!(
        switch["network"], NETWORK,
        "each device names the network it is on"
    );
    assert_eq!(switch["identifiers"][0]["scheme"], "zigbee_ieee");
    assert_eq!(switch["identifiers"][0]["value"], "00:12:4b:00:00:00:00:03");
    assert_eq!(switch["device"], "0x00124b0000000003");
    assert_eq!(switch["maker"], "zeesm emulator");
    assert_eq!(capabilities(part(switch, "main")), ["onoff", "signal"]);
    let sensor = device(devices, "Emulated temperature");
    // It says it is a light, but has no on/off: no kind.
    assert!(sensor.get("kind").is_none(), "{sensor}");
    assert_eq!(
        capabilities(part(sensor, "main")),
        ["temperature_measurement", "signal"]
    );
    let remote = device(devices, "Emulated standard remote");
    for button in ["on", "up", "down"] {
        assert_eq!(capabilities(part(remote, button)), ["button"], "{remote}");
    }
    assert_eq!(
        part(remote, "up")["capabilities"][0]["features"],
        json!(["long_press"])
    );
    for d in devices.as_array().unwrap() {
        for p in d["parts"].as_array().unwrap() {
            let name = p["part"].as_str().unwrap();
            assert!(
                name.len() <= 32
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            );
        }
    }

    // The values snapshot holds the switch's state and the temperature, in the catalogue's units.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let values = core.request("values.snapshot", json!({})).await.unwrap();
        let readings = values["readings"].as_array().cloned().unwrap_or_default();
        let has = |d: &str, c: &str| {
            readings
                .iter()
                .any(|r| r["device"] == d && r["capability"] == c && r["data"] != Value::Null)
        };
        if has("0x00124b0000000003", "onoff")
            && has("0x00124b0000000002", "temperature_measurement")
        {
            let t = readings
                .iter()
                .find(|r| r["capability"] == "temperature_measurement")
                .unwrap();
            assert_eq!(t["value"], "temperature");
            assert!(t["data"].is_number());
            assert!(
                ["fresh", "stale"].contains(&t["quality"].as_str().unwrap()),
                "{t}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "no readings: {values}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // A command and its outcome, with plain-word evidence; the new state follows as a reading.
    let accepted = core
        .request(
            "command",
            json!({"op":"op_on_1","device":"0x00124b0000000003","part":"main","capability":"onoff","command":"turn_on",
                "deadline_ms":10000,"cause":{"by":"person","id":"p_test"}}),
        )
        .await
        .unwrap();
    assert_eq!(accepted, json!({"op":"op_on_1","accepted":true}));
    let outcome = core
        .wait("operation.updated", 20, |o| {
            o["op"] == "op_on_1"
                && !["queued", "running"].contains(&o["state"].as_str().unwrap_or(""))
        })
        .await;
    // The emulated switch reports its new state: the command is confirmed by it.
    assert_eq!(outcome["state"], "confirmed", "{outcome}");
    assert_eq!(
        outcome["evidence"], "The device reported on after the command.",
        "{outcome}"
    );
    core.wait("values.changed", 20, |v| {
        v["readings"].as_array().is_some_and(|r| {
            r.iter().any(|r| {
                r["device"] == "0x00124b0000000003"
                    && r["capability"] == "onoff"
                    && r["data"] == true
            })
        })
    })
    .await;

    // Commands the device does not have, or wrong arguments, are refused at once.
    let e = core
        .request(
            "command",
            json!({"op":"op_bad_1","device":"0x00124b0000000003","part":"main","capability":"level",
            "command":"set_level","args":{"level":50},"deadline_ms":5000,"cause":{"by":"person"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, 1002, "{e:?}");
    let e = core
        .request(
            "command",
            json!({"op":"op_bad_2","device":"0x00124b0000000003","part":"main","capability":"onoff",
            "command":"turn_on","args":{"speed":1},"deadline_ms":5000,"cause":{"by":"person"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, 1003, "{e:?}");
    let e = core
        .request(
            "command",
            json!({"op":"op_bad_3","device":"0x00124b00000000ff","part":"main","capability":"onoff",
            "command":"turn_on","deadline_ms":5000,"cause":{"by":"person"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, 1001, "{e:?}");

    // The remote's presses are events of its button parts.
    let pressed = core
        .wait("events", 30, |e| {
            e["events"].as_array().is_some_and(|e| {
                e.iter()
                    .any(|e| e["device"] == "0x00124b0000000001" && e["capability"] == "button")
            })
        })
        .await;
    let event = pressed["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["device"] == "0x00124b0000000001")
        .unwrap();
    assert!(
        ["on", "up", "down"].contains(&event["part"].as_str().unwrap()),
        "{event}"
    );
    assert!(
        ["pressed", "long_pressed", "released"].contains(&event["event"].as_str().unwrap()),
        "{event}"
    );
    core.wait("events", 30, |e| {
        e["events"].as_array().is_some_and(|e| {
            e.iter()
                .any(|e| e["part"] == "up" && e["event"] == "long_pressed")
        })
    })
    .await;
    core.wait("events", 30, |e| {
        e["events"].as_array().is_some_and(|e| {
            e.iter()
                .any(|e| e["part"] == "up" && e["event"] == "released")
        })
    })
    .await;

    // A pairing window longer than Zigbee's 254 s is refused, naming the limit; one within it
    // opens once, says until when, and is cancelled.
    let refused = core
        .request(
            "operation.start",
            json!({"op":"op_pair_0","kind":"pairing_window","duration_s":600}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, -32602, "{refused:?}");
    assert!(refused.message.contains("1 to 254 s"), "{refused:?}");
    let accepted = core
        .request(
            "operation.start",
            json!({"op":"op_pair_1","kind":"pairing_window","duration_s":254}),
        )
        .await
        .unwrap();
    assert_eq!(accepted["accepted"], true);
    let open = core
        .wait("operation.updated", 10, |o| {
            o["op"] == "op_pair_1" && o["state"] == "running"
        })
        .await;
    let evidence = open["evidence"].as_str().unwrap_or_default();
    assert!(
        evidence.starts_with("The Zigbee network is open for pairing for 254 s, until ")
            && evidence.ends_with(" UTC."),
        "{open}"
    );
    core.request("operation.cancel", json!({"op":"op_pair_1"}))
        .await
        .unwrap();
    core.wait("operation.updated", 10, |o| {
        o["op"] == "op_pair_1" && o["state"] == "cancelled"
    })
    .await;
    // A firmware update names the version it installs.
    let e = core
        .request(
            "operation.start",
            json!({"op":"op_pair_2","kind":"firmware_update","device":"0x00124b0000000003"}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, 1003, "{e:?}");

    // An interview of one device.
    core.request(
        "operation.start",
        json!({"op":"op_iv_1","kind":"interview","device":"0x00124b0000000003"}),
    )
    .await
    .unwrap();
    let iv = core
        .wait("operation.updated", 60, |o| {
            o["op"] == "op_iv_1"
                && !["queued", "running"].contains(&o["state"].as_str().unwrap_or(""))
        })
        .await;
    assert_eq!(iv["state"], "done", "{iv}");

    // A backup is a consistent copy of the data folder, listed with sizes and hashes.
    let folder = dir.path().join("backup");
    let backup = core
        .request("backup", json!({"folder": folder}))
        .await
        .unwrap();
    let files: Vec<&str> = backup["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    assert!(files.contains(&"zeesm.toml"), "{backup}");
    assert!(files.contains(&"zeesm/zeesm.sqlite"), "{backup}");
    assert!(
        !files
            .iter()
            .any(|f| f.ends_with("-wal") || f.ends_with(".lock")),
        "{backup}"
    );
    for f in backup["files"].as_array().unwrap() {
        let bytes = std::fs::read(folder.join(f["path"].as_str().unwrap())).unwrap();
        assert_eq!(f["bytes"], bytes.len());
    }

    // A reconnecting core resumes from its cursor without a gap.
    let cursor = core.request("inventory.snapshot", json!({})).await.unwrap()["cursor"].clone();
    drop(core);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({"from": cursor}))
        .await
        .unwrap();
    core.wait("health.changed", 10, |h| h["state"] == "ok")
        .await;
    assert!(
        !core.inbox.iter().any(|(m, _)| m == "gap"),
        "{:?}",
        core.inbox
    );

    // Removing a device: it leaves the network and the inventory.
    core.request("device.remove", json!({"device":"0x00124b0000000002"}))
        .await
        .unwrap();
    core.wait("inventory.changed", 30, |c| {
        c["removed"]
            .as_array()
            .is_some_and(|r| r.iter().any(|d| d == "0x00124b0000000002"))
    })
    .await;
    let e = core
        .request("device.remove", json!({"device":"0x00124b0000000002"}))
        .await
        .unwrap_err();
    assert_eq!(e.code, 1001);

    // Shutdown: the module saves and exits.
    core.request("shutdown", json!({"reason":"stop"}))
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = process.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the module did not exit after shutdown"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(status.success(), "{status}");
}

/// Runs the network set-up conversation against an emulated coordinator: the radio by its
/// network address, then `plan` (`new` or `take_over`) among the `offered` choices; a new
/// network ends saying `made`, the channel it took.
async fn set_up(
    emulator: &str,
    args: &[&str],
    radio: usize,
    offered: &[&str],
    plan: &str,
    made: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(emulator);
    command
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio_process, port) = ports::listen(&mut command, "emulator").await;
    let _radio = Process(radio_process);
    let data = dir.path().join("data");
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let _process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    // A new module has no radio: it says so.
    let health = core.request("health", json!({})).await.unwrap();
    assert_eq!(health["state"], "degraded", "{health}");
    core.request("subscribe", json!({})).await.unwrap();

    let first = core
        .request("setup.start", json!({"flow":"network"}))
        .await
        .unwrap();
    let flow = first["flow_id"].as_str().unwrap().to_owned();
    // Choosing the radio starts with a search, then lists what it found.
    assert_eq!(first["step"]["kind"], "progress", "{first}");
    let listed = core
        .wait("setup.updated", 60, |s| s["flow_id"] == flow.as_str())
        .await;
    assert_eq!(listed["step"]["kind"], "choice", "{listed}");
    assert!(
        listed["step"]["choices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "network")
    );
    assert_eq!(
        listed["step"]["table"]["columns"][3]["key"], "result",
        "{listed}"
    );
    let form = core
        .request(
            "setup.step",
            json!({"flow_id":flow,"input":{"choice":"network"}}),
        )
        .await
        .unwrap();
    assert_eq!(form["step"]["kind"], "form", "{form}");
    let radios = form["step"]["form"]["properties"]["protocol"]["enum"].clone();
    // A host name that does not resolve is refused, with a way back.
    let refused = core
        .request(
            "setup.step",
            json!({"flow_id":flow,"input":{"address":"no-such-host.invalid","port":port,"protocol":radios[radio]}}),
        )
        .await
        .unwrap();
    assert_eq!(refused["step"]["kind"], "error", "{refused}");
    let again = core
        .request("setup.step", json!({"flow_id":flow,"input":{}}))
        .await
        .unwrap();
    assert_eq!(again["step"]["kind"], "choice", "{again}");
    core.request(
        "setup.step",
        json!({"flow_id":flow,"input":{"choice":"network"}}),
    )
    .await
    .unwrap();
    let progress = core
        .request(
            "setup.step",
            json!({"flow_id":flow,"input":{"address":"127.0.0.1","port":port,"protocol":radios[radio]}}),
        )
        .await
        .unwrap();
    assert_eq!(progress["step"]["kind"], "progress", "{progress}");
    let choices = core
        .wait("setup.updated", 90, |s| s["flow_id"] == flow.as_str())
        .await;
    assert_eq!(choices["step"]["kind"], "choice", "{choices}");
    let ids: Vec<&str> = choices["step"]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert_eq!(ids, offered, "{choices}");
    let next = core
        .request(
            "setup.step",
            json!({"flow_id":flow,"input":{"choice":plan}}),
        )
        .await
        .unwrap();
    if plan == "restore" {
        assert!(
            next["step"]["form"]["properties"]["backup"].is_object(),
            "{next}"
        );
        let progress = core
            .request(
                "setup.step",
                json!({"flow_id":flow,"input":{"backup":zigbee2mqtt_backup().to_string(),"retired":true}}),
            )
            .await
            .unwrap();
        assert_eq!(progress["step"]["kind"], "progress", "{progress}");
    } else {
        assert_eq!(next["step"]["kind"], "progress", "{next}");
    }
    let done = core
        .wait("setup.updated", 120, |s| s["flow_id"] == flow.as_str())
        .await;
    assert_eq!(done["step"]["kind"], "done", "{done}");
    if plan == "new" {
        // No question of the channel: the network takes it by itself and says which.
        assert_eq!(done["step"]["text"], made, "{done}");
    }
    core.wait("health.changed", 30, |h| h["state"] == "ok")
        .await;
    // The network starts with the module from now on.
    let settings = std::fs::read_to_string(data.join("zeesm.toml")).unwrap();
    assert!(!settings.contains("autostart = false"), "{settings}");
    // Pairing opens on the running network, and a second set-up shows the network.
    core.request(
        "operation.start",
        json!({"op":"op_pair_9","kind":"pairing_window","duration_s":30}),
    )
    .await
    .unwrap();
    core.wait("operation.updated", 10, |o| {
        o["op"] == "op_pair_9" && o["state"] == "running"
    })
    .await;
    let second = core
        .request("setup.start", json!({"flow":"network"}))
        .await
        .unwrap();
    let ids: Vec<&str> = second["step"]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert_eq!(ids, ["add", "reach", "keep"], "{second}");
    let kept = core
        .request(
            "setup.step",
            json!({"flow_id":second["flow_id"],"input":{"choice":"keep"}}),
        )
        .await
        .unwrap();
    assert_eq!(kept["step"]["kind"], "done");
}

#[cfg(feature = "radio-znp")]
#[tokio::test]
async fn the_set_up_makes_a_new_network_on_a_blank_z_stack_coordinator() {
    set_up(
        env!("CARGO_BIN_EXE_zeesm-znp-emulator"),
        &["--formation", "blank"],
        0,
        &["new", "restore", "settings"],
        "new",
        // Z-Stack measures only while its network runs: zeesm's channel for a first network.
        "It runs on channel 20. Open a pairing window to add devices.",
    )
    .await;
}

#[cfg(feature = "radio-znp")]
#[tokio::test]
async fn the_set_up_takes_over_the_network_a_z_stack_coordinator_holds() {
    set_up(
        env!("CARGO_BIN_EXE_zeesm-znp-emulator"),
        &["--formation", "occupied"],
        0,
        &["take_over", "new", "restore", "settings"],
        "take_over",
        "",
    )
    .await;
}

#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn the_set_up_makes_a_new_network_on_a_blank_ember_coordinator() {
    set_up(
        env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"),
        &["--no-network"],
        1,
        &["new", "restore", "settings"],
        "new",
        // The emulated NCP measures channel 25 among the quietest, between the Wi-Fi channels.
        "It runs on channel 25, a quiet one here. Open a pairing window to add devices.",
    )
    .await;
}

/// A radio whose measurement fails makes its new network on zeesm's channel, without a word of
/// the measurement.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn the_set_up_makes_a_new_network_on_zeesms_channel_when_the_radio_does_not_measure() {
    set_up(
        env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"),
        &["--no-network", "--scan-mode", "reject"],
        1,
        &["new", "restore", "settings"],
        "new",
        "It runs on channel 20. Open a pairing window to add devices.",
    )
    .await;
}

#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn the_set_up_takes_over_the_network_an_ember_coordinator_holds() {
    set_up(
        env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"),
        &[],
        1,
        &["take_over", "new", "restore", "settings"],
        "take_over",
        "",
    )
    .await;
}

/// The settings of a module whose radio is the generic emulator on `port`.
fn emulated(port: u16, data: &Path) -> String {
    format!(
        "schema_version = 1\ndata_dir = {:?}\n[api]\nlisten = \"127.0.0.1:8787\"\nunix_socket = \"\"\n[ota]\nindex_sources = []\n[[networks]]\nid = \"{NETWORK}\"\nname = \"Zigbee\"\nbackend = \"emulator\"\ntransport = \"tcp:127.0.0.1:{port}\"\nmode = \"attach\"\n",
        data.join("zeesm").to_string_lossy()
    )
}

/// A backup of a running module restored into another data folder, with a blank radio of the
/// same type: the person restores the network onto it, and the devices are back and answer.
#[tokio::test]
async fn a_backup_of_a_running_module_restores_onto_a_blank_radio() {
    let dir = tempfile::tempdir().unwrap();
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
    emulator
        .args([
            "--network-id",
            NETWORK,
            "--devices",
            "2",
            "--security-state",
        ])
        .arg(private(dir.path(), "radio-1"))
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-emulator").await;
    let radio = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), emulated(port, &data)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let mut process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        if snapshot["devices"]
            .as_array()
            .is_some_and(|d| d.len() == 2 && d.iter().all(|d| d["availability"] == "online"))
        {
            break;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    }
    let folder = dir.path().join("backup");
    core.request("backup", json!({"folder": folder}))
        .await
        .unwrap();
    core.request("shutdown", json!({})).await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while process.0.try_wait().unwrap().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the module did not exit"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(radio);

    // Another machine: a blank radio of the same type, where the old one was.
    let second_state = private(dir.path(), "radio-2");
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
    emulator
        .args([
            "--network-id",
            NETWORK,
            "--devices",
            "2",
            "--blank",
            "--security-state",
        ])
        .arg(&second_state)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-emulator").await;
    let _radio = Process(radio);
    let restored = dir.path().join("restored");
    // The backup was taken while the network ran: its checkpoint is a live capture, which
    // restores once the person states that the old radio is off, with its counters raised by
    // the time since the capture.
    copy_folder(&folder, &restored);
    // The radio's port on the new machine; the restored settings name the old one.
    std::fs::write(restored.join("zeesm.toml"), emulated(port, &restored)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run-2"), "zigbee");
    let _process = module(&restored, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    // The radio is blank and the checkpoint is a live capture: zeesm does not restore it by
    // itself. The health says the set-up restores it.
    let deadline = Instant::now() + Duration::from_secs(60);
    let health = loop {
        let health = core.request("health", json!({})).await.unwrap();
        if health["networks"][0]["state"] == "stopped" {
            break health;
        }
        assert_ne!(
            health["state"], "ok",
            "a live capture never restores by itself"
        );
        assert!(Instant::now() < deadline, "{health}");
        core.wait("health.changed", 30, |_| true).await;
    };
    assert!(
        health["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("restores"),
        "{health}"
    );
    let first = core
        .request("setup.start", json!({"flow":"network"}))
        .await
        .unwrap();
    let flow = first["flow_id"].clone();
    let ids: Vec<&str> = first["step"]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        ["restore_checkpoint", "add", "reach", "keep"],
        "{first}"
    );
    let form = core
        .request(
            "setup.step",
            json!({"flow_id":flow,"input":{"choice":"restore_checkpoint"}}),
        )
        .await
        .unwrap();
    assert_eq!(form["step"]["kind"], "form", "{form}");
    let progress = core
        .request(
            "setup.step",
            json!({"flow_id":flow,"input":{"retired":true}}),
        )
        .await
        .unwrap();
    assert_eq!(progress["step"]["kind"], "progress", "{progress}");
    let done = core
        .wait("setup.updated", 120, |s| s["flow_id"] == flow)
        .await;
    assert_eq!(done["step"]["kind"], "done", "{done}");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        if snapshot["devices"]
            .as_array()
            .is_some_and(|d| d.len() == 2 && d.iter().all(|d| d["availability"] == "online"))
        {
            break;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    }
    // The new radio continues above every counter the old one can have used since the backup:
    // at least the reading window and the queued frames above the counters it recorded.
    let state: Value = serde_json::from_slice(&std::fs::read(&second_state).unwrap()).unwrap();
    let counter = state["security"]["network_key"]["frame_counter"]
        .as_u64()
        .unwrap();
    assert!(counter >= 60_000 + 1_024, "{counter}");
    // The restored network's devices answer: a command is confirmed by the device's report.
    core.request(
        "command",
        json!({"op":"op_restored_on","device":"0x00124b0000000001","part":"main","capability":"onoff",
            "command":"turn_on","deadline_ms":10000,"cause":{"by":"person","id":"p_1"}}),
    )
    .await
    .unwrap();
    let outcome = core
        .wait("operation.updated", 20, |o| {
            o["op"] == "op_restored_on"
                && !["queued", "running"].contains(&o["state"].as_str().unwrap_or(""))
        })
        .await;
    assert_eq!(outcome["state"], "confirmed", "{outcome}");
}

fn copy_folder(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A file path in a private folder of its own, as the emulator's security state needs.
fn private(dir: &Path, name: &str) -> std::path::PathBuf {
    let folder = dir.join(format!("{name}-state"));
    std::fs::create_dir_all(&folder).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    folder.join(name)
}

/// A Z-Stack network with a two-channel relay: one part per endpoint, `main` and `ep2`.
#[cfg(feature = "radio-znp")]
#[tokio::test]
async fn a_z_stack_relay_has_a_part_per_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-znp-emulator"));
    emulator
        .args(["--standard-capabilities"])
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-znp-emulator").await;
    let _radio = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("zeesm.toml"),
        format!(
            "schema_version = 1\ndata_dir = {:?}\n[api]\nlisten = \"127.0.0.1:8787\"\nunix_socket = \"\"\n[ota]\nindex_sources = []\n[[networks]]\nid = \"{NETWORK}\"\nname = \"Zigbee\"\nbackend = \"znp\"\ntransport = \"tcp:127.0.0.1:{port}\"\nmode = \"attach\"\n",
            data.join("zeesm").to_string_lossy()
        ),
    )
    .unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let _process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let relay = loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        if let Some(d) = snapshot["devices"].as_array().and_then(|d| {
            d.iter()
                .find(|d| d["parts"].as_array().is_some_and(|p| p.len() >= 2))
        }) {
            break d.clone();
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    };

    assert!(
        capabilities(part(&relay, "main")).contains(&"onoff".to_owned()),
        "{relay}"
    );
    assert!(
        capabilities(part(&relay, "ep2")).contains(&"onoff".to_owned()),
        "{relay}"
    );
    // A command to the second channel.
    let id = relay["device"].as_str().unwrap();
    core.request(
        "command",
        json!({"op":"op_ep2_on","device":id,"part":"ep2","capability":"onoff","command":"turn_on",
            "deadline_ms":10000,"cause":{"by":"rule","id":"r_1"}}),
    )
    .await
    .unwrap();
    let outcome = core
        .wait("operation.updated", 20, |o| {
            o["op"] == "op_ep2_on"
                && !["queued", "running"].contains(&o["state"].as_str().unwrap_or(""))
        })
        .await;

    // The emulated relay reports its new state before it acknowledges; zeesm ends the command
    // at the acknowledgement, and the report confirms it.
    assert_eq!(outcome["state"], "confirmed", "{outcome}");
    assert_eq!(
        outcome["evidence"],
        "The device reported on after the command."
    );
}

/// Stopped by the host with SIGTERM, the module stops its network in order and exits.
#[cfg(unix)]
#[tokio::test]
async fn a_terminated_module_stops_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
    emulator
        .args(["--network-id", NETWORK, "--devices", "1"])
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-emulator").await;
    let _radio = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), emulated(port, &data)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let mut process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let pid = i32::try_from(process.0.id()).unwrap();
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = process.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the module did not exit"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(status.success(), "{status}");
}

/// When the core that started it is gone (its pipe on the module's standard input closes, as
/// when the core is killed), the module stops its network in order and exits, leaving the radio
/// and the data folder to the next one: a module started on the same folder afterwards runs.
#[tokio::test]
async fn a_module_whose_core_is_gone_stops_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
    emulator
        .args(["--network-id", NETWORK, "--devices", "1"])
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-emulator").await;
    let _radio = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), emulated(port, &data)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let mut process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    // The core goes without a shutdown request: only its end of the pipe closes.
    drop(
        process
            .0
            .stdin
            .take()
            .expect("the module's standard input is a pipe"),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = process.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the module did not exit when its standard input closed"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(status.success(), "{status}");
    drop(core);
    // The data folder is free again: the next module the core starts takes it and runs.
    let _next = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
}

/// A Zigbee2MQTT coordinator backup written ten minutes ago.
fn zigbee2mqtt_backup() -> Value {
    let key: [u8; 16] = rand::random();
    let device_key: [u8; 16] = rand::random();
    let date = (chrono::Utc::now() - chrono::Duration::minutes(10))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    json!({
        "metadata": {"format": "zigpy/open-coordinator-backup", "version": 1,
            "source": "zigbee-herdsman@6.1.0", "internal": {"date": date, "znpVersion": 2}},
        "stack_specific": {"zstack": {"tclk_seed": hex::encode(rand::random::<[u8; 16]>())}},
        "coordinator_ieee": "00124b0012345678", "pan_id": "a62", "extended_pan_id": "dddddddd00000001",
        "nwk_update_id": 0, "security_level": 5, "channel": 15, "channel_mask": [15],
        "network_key": {"key": hex::encode(key), "sequence_number": 0, "frame_counter": 10_000},
        "devices": [
            {"nwk_address": "1f", "ieee_address": "00158d0001020304", "is_child": true,
             "link_key": {"key": hex::encode(device_key), "rx_counter": 3, "tx_counter": 12_000}}
        ]
    })
}

#[cfg(feature = "radio-znp")]
#[tokio::test]
async fn the_set_up_restores_a_zigbee2mqtt_backup_onto_a_blank_z_stack_coordinator() {
    set_up(
        env!("CARGO_BIN_EXE_zeesm-znp-emulator"),
        &["--formation", "blank"],
        0,
        &["new", "restore", "settings"],
        "restore",
        "",
    )
    .await;
}

/// The settings of a module whose radio is a native coordinator emulator on `port`.
fn native(backend: &str, port: u16, data: &Path) -> String {
    format!(
        "schema_version = 1\ndata_dir = {:?}\n[api]\nlisten = \"127.0.0.1:8787\"\nunix_socket = \"\"\n[ota]\nindex_sources = []\n[[networks]]\nid = \"{NETWORK}\"\nname = \"Zigbee\"\nbackend = \"{backend}\"\ntransport = \"tcp:127.0.0.1:{port}\"\nmode = \"attach\"\n",
        data.join("zeesm").to_string_lossy()
    )
}

/// An EmberZNet network backed up while it runs (a live capture of the NCP, whose counters
/// keep moving) restores onto a blank EmberZNet radio through the set-up, its measured bound
/// raised by the time since the capture.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn a_backup_of_a_running_ember_network_restores_onto_a_blank_radio() {
    let dir = tempfile::tempdir().unwrap();
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    emulator.stdout(Stdio::null()).stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-ezsp-emulator").await;
    let radio = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), native("ezsp", port, &data)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let mut process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let before = core.request("inventory.snapshot", json!({})).await.unwrap()["devices"]
        .as_array()
        .map(Vec::len);
    let folder = dir.path().join("backup");
    core.request("backup", json!({"folder": folder}))
        .await
        .unwrap();
    core.request("shutdown", json!({})).await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while process.0.try_wait().unwrap().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the module did not exit"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(radio);

    let audit = dir.path().join("restore-audit");
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    emulator
        .args(["--no-network", "--restore-audit"])
        .arg(&audit)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-ezsp-emulator").await;
    let _radio = Process(radio);
    let restored = dir.path().join("restored");
    copy_folder(&folder, &restored);
    std::fs::write(restored.join("zeesm.toml"), native("ezsp", port, &restored)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run-2"), "zigbee");
    let _process = module(&restored, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| {
        h["networks"][0]["state"] == "stopped"
    })
    .await;
    let first = core
        .request("setup.start", json!({"flow":"network"}))
        .await
        .unwrap();
    let flow = first["flow_id"].clone();
    assert_eq!(
        first["step"]["choices"][0]["id"], "restore_checkpoint",
        "{first}"
    );
    core.request(
        "setup.step",
        json!({"flow_id":flow,"input":{"choice":"restore_checkpoint"}}),
    )
    .await
    .unwrap();
    core.request(
        "setup.step",
        json!({"flow_id":flow,"input":{"retired":true}}),
    )
    .await
    .unwrap();
    let done = core
        .wait("setup.updated", 120, |s| s["flow_id"] == flow)
        .await;
    assert_eq!(done["step"]["kind"], "done", "{done}");
    // The radio received the network's security state.
    assert!(
        !std::fs::read_to_string(&audit)
            .unwrap_or_default()
            .is_empty(),
        "no security write reached the radio"
    );
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let after = core.request("inventory.snapshot", json!({})).await.unwrap()["devices"]
        .as_array()
        .map(Vec::len);
    assert_eq!(after, before);
}

/// Memory of the module serving a core: `ZEESM_MODULE` names the program to measure (a release
/// build), `ZEESM_DEVICES` the emulated devices of each network and `ZEESM_NETWORKS` the
/// networks (1 or 2), each on an emulated coordinator of its own. The core takes both
/// snapshots, subscribes, sends a command and asks for a backup; the module's data segment and
/// resident memory are then printed. Run with `--ignored` on Linux.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore]
async fn memory_with_a_core_connected() {
    const SECOND_NETWORK: &str = "6a1d2c3b-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    let program =
        std::env::var("ZEESM_MODULE").unwrap_or_else(|_| env!("CARGO_BIN_EXE_zeesm").into());
    let per_network: usize = std::env::var("ZEESM_DEVICES")
        .ok()
        .and_then(|d| d.parse().ok())
        .unwrap_or(200);
    let networks: usize = std::env::var("ZEESM_NETWORKS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    assert!((1..=2).contains(&networks), "ZEESM_NETWORKS is 1 or 2");
    let devices = per_network * networks;
    let dir = tempfile::tempdir().unwrap();
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
    emulator
        .args([
            "--network-id",
            NETWORK,
            "--devices",
            &per_network.to_string(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-emulator").await;
    let _radio = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut settings = emulated(port, &data);
    let mut _second = None;
    if networks == 2 {
        // The second network's devices have addresses of their own.
        let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
        emulator
            .args([
                "--network-id",
                SECOND_NETWORK,
                "--ieee-base",
                "00124b0000100000",
            ])
            .args(["--devices", &per_network.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (radio, port) = ports::listen(&mut emulator, "zeesm-emulator").await;
        _second = Some(Process(radio));
        settings.push_str(&format!(
            "[[networks]]\nid = \"{SECOND_NETWORK}\"\nname = \"Zigbee\"\nbackend = \"emulator\"\ntransport = \"tcp:127.0.0.1:{port}\"\nmode = \"attach\"\n"
        ));
    }
    std::fs::write(data.join("zeesm.toml"), settings).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let process = Process(
        Command::new(&program)
            .args(["module", "--endpoint", &endpoint, "--data"])
            .arg(&data)
            .args(["--memory-mib", "48"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let started = Instant::now();
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 120, |h| h["state"] == "ok")
        .await;
    loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        let online = snapshot["devices"].as_array().map_or(0, |d| {
            d.iter().filter(|d| d["availability"] == "online").count()
        });
        if online == devices {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(300),
            "{online} of {devices} online"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let ready = started.elapsed();
    let values = core.request("values.snapshot", json!({})).await.unwrap();
    let readings = values["readings"].as_array().map_or(0, Vec::len);
    core.request(
        "command",
        json!({"op":"op_mem_1","device":"0x00124b0000000001","part":"main","capability":"onoff",
            "command":"turn_on","deadline_ms":10000,"cause":{"by":"person"}}),
    )
    .await
    .unwrap();
    let folder = dir.path().join("backup");
    core.request("backup", json!({"folder": folder}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(5)).await;
    let status = std::fs::read_to_string(format!("/proc/{}/status", process.0.id())).unwrap();
    let field = |name: &str| {
        status
            .lines()
            .find(|l| l.starts_with(name))
            .map(|l| l.split_whitespace().nth(1).unwrap_or("?").to_owned())
            .unwrap_or_default()
    };
    eprintln!(
        "MEMORY networks={networks} devices={devices} readings={readings} ready_s={:.1} VmData_kB={} VmHWM_kB={} RssAnon_kB={} RssFile_kB={} Threads={}",
        ready.as_secs_f64(),
        field("VmData:"),
        field("VmHWM:"),
        field("RssAnon:"),
        field("RssFile:"),
        field("Threads:")
    );
}

/// A module serving the generic emulator started with `args`, subscribed, once its `devices`
/// are online; returns the inventory.
async fn serving(dir: &Path, args: &[&str], devices: usize) -> (Process, Process, Core, Value) {
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
    emulator
        .args(["--network-id", NETWORK])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-emulator").await;
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), emulated(port, &data)).unwrap();
    let endpoint = endpoint_for(&dir.join("run"), "zigbee");
    let process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let deadline = Instant::now() + Duration::from_secs(60);
    let inventory = loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        if snapshot["devices"]
            .as_array()
            .is_some_and(|d| d.len() == devices && d.iter().all(|d| d["availability"] == "online"))
        {
            break snapshot;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    };
    (Process(radio), process, core, inventory)
}

#[tokio::test]
async fn coverings_thermostats_locks_fans_sirens_and_air_sensors_map_to_the_catalogue() {
    let dir = tempfile::tempdir().unwrap();
    let (_radio, _process, mut core, inventory) = serving(
        dir.path(),
        &[
            "--devices",
            "1",
            "--extra-clusters",
            "0102,0201,0101,0202,0403,040d,042a,0502",
        ],
        1,
    )
    .await;
    let device = &inventory["devices"][0];
    let main = part(device, "main");
    assert_eq!(
        capabilities(main),
        [
            "onoff",
            "window_covering",
            "thermostat",
            "lock",
            "fan",
            "siren",
            "temperature_measurement",
            "pressure_measurement",
            "co2_measurement",
            "pm25_measurement",
            "signal"
        ],
        "{device}"
    );
    let cap = |name: &str| {
        main["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["capability"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(
        cap("window_covering")["features"],
        json!(["position", "tilt"])
    );
    assert_eq!(
        cap("thermostat")["limits"]["setpoint"],
        json!({"min":5.0,"max":35.0})
    );
    assert_eq!(
        cap("fan")["limits"]["mode"]["options"],
        json!(["off", "low", "medium", "high", "on", "auto", "smart"])
    );
    let id = "0x00124b0000000001";
    let mut n = 0;
    let mut command = async |capability: &str, command: &str, args: Value| {
        n += 1;
        let op = format!("op_new_{n}");
        core.request(
            "command",
            json!({"op":op,"device":id,"part":"main","capability":capability,"command":command,
                "args":args,"deadline_ms":20000,"cause":{"by":"person","id":"p_1"}}),
        )
        .await
        .unwrap_or_else(|e| panic!("{capability} {command}: {e:?}"));
        core.wait("operation.updated", 150, |o| {
            o["op"] == op.as_str()
                && !["queued", "running"].contains(&o["state"].as_str().unwrap_or(""))
        })
        .await
    };
    // Each command is confirmed by the attribute the device reports afterwards.
    for (capability, cmd, args, evidence) in [
        (
            "window_covering",
            "set_position",
            json!({"position":40}),
            "position 40 % open",
        ),
        ("window_covering", "close", json!({}), "it is closed"),
        (
            "window_covering",
            "set_tilt",
            json!({"tilt":25}),
            "tilt 25 % open",
        ),
        ("lock", "lock", json!({}), "it is locked"),
        ("lock", "unlock", json!({}), "it is unlocked"),
        (
            "thermostat",
            "set_setpoint",
            json!({"setpoint":21.5}),
            "21.5 °C",
        ),
        (
            "thermostat",
            "set_mode",
            json!({"mode":"heat"}),
            "mode heat",
        ),
        ("fan", "set_speed", json!({"speed":50}), "speed medium"),
    ] {
        let outcome = command(capability, cmd, args).await;
        assert_eq!(
            outcome["state"], "confirmed",
            "{capability} {cmd}: {outcome}"
        );
        assert_eq!(
            outcome["evidence"],
            format!("The device reported {evidence} after the command."),
            "{outcome}"
        );
    }
    // A warning device reports nothing: its acknowledgement confirms.
    let outcome = command("siren", "start", json!({"duration":"PT30S"})).await;
    assert_eq!(outcome["state"], "confirmed", "{outcome}");
    assert_eq!(outcome["evidence"], "The device acknowledged the command.");
    // Readings in the catalogue's words and units.
    let values = core.request("values.snapshot", json!({})).await.unwrap();
    let reading = |capability: &str, value: &str| {
        values["readings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["capability"] == capability && r["value"] == value)
            .map(|r| r["data"].clone())
    };
    assert_eq!(reading("window_covering", "position"), Some(json!(0.0)));
    assert_eq!(reading("window_covering", "tilt"), Some(json!(25.0)));
    assert_eq!(reading("lock", "state"), Some(json!("unlocked")));
    assert_eq!(reading("thermostat", "setpoint"), Some(json!(21.5)));
    assert_eq!(reading("thermostat", "mode"), Some(json!("heat")));
    assert_eq!(reading("fan", "speed"), Some(json!(67.0)));
    assert_eq!(reading("fan", "mode"), Some(json!("medium")));
    // Out of range or unknown: refused before anything is sent.
    let refused = core
        .request(
            "command",
            json!({"op":"op_bad_t","device":id,"part":"main","capability":"thermostat","command":"set_setpoint",
                "args":{"setpoint":40},"deadline_ms":5000,"cause":{"by":"person"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, 1003);
    let refused = core
        .request(
            "command",
            json!({"op":"op_bad_f","device":id,"part":"main","capability":"fan","command":"set_mode",
                "args":{"mode":"turbo"},"deadline_ms":5000,"cause":{"by":"person"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, 1003);
}

// ---------------------------------------------------------------- the set-up conversations

/// Starts conversation `flow`; gives its id and its first step, or the step that follows its
/// first progress step.
async fn converse(core: &mut Core, flow: &str) -> (Value, Value) {
    let first = core
        .request("setup.start", json!({"flow": flow}))
        .await
        .unwrap();
    let id = first["flow_id"].clone();
    let step = settled(core, &id, first).await;
    (id, step)
}

/// Answers the step of conversation `flow` with `input`; gives the next step, or the step the
/// module sends when the work of a progress step ends.
async fn answer(core: &mut Core, flow: &Value, input: Value) -> Value {
    let step = core
        .request("setup.step", json!({"flow_id": flow, "input": input}))
        .await
        .unwrap();
    settled(core, flow, step).await
}

async fn settled(core: &mut Core, flow: &Value, step: Value) -> Value {
    if step["step"]["kind"] == "progress" {
        core.wait("setup.updated", 120, |s| s["flow_id"] == *flow)
            .await
    } else {
        step
    }
}

fn choices(step: &Value) -> Vec<String> {
    step["step"]["choices"]
        .as_array()
        .unwrap_or_else(|| panic!("no choices in {step}"))
        .iter()
        .filter_map(|c| c["id"].as_str().map(str::to_owned))
        .collect()
}

fn rows(step: &Value) -> Vec<Value> {
    step["step"]["table"]["rows"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn text(step: &Value) -> &str {
    step["step"]["text"].as_str().unwrap_or_default()
}

/// The conversations against the generic emulator: a group made, renamed and removed, a scene
/// stored in its light, recalled and removed, a binding from a switch that sends On/Off to
/// another switch, the check-up after reading the map, the map, and a channel change after an
/// energy scan. The first emulated device serves Groups and Scenes and sends On/Off and Level
/// commands; the third switches.
#[tokio::test]
async fn the_conversations_manage_groups_scenes_bindings_the_map_and_the_channel() {
    let dir = tempfile::tempdir().unwrap();
    // The network runs on channel 22, which the emulator measures busy.
    let (_radio, _process, mut core, _) = serving(
        dir.path(),
        &[
            "--devices",
            "3",
            "--output-clusters",
            "0006,0008",
            "--channel",
            "22",
        ],
        3,
    )
    .await;

    // Groups: none yet; one is made with the first switch.
    let (flow, list) = converse(&mut core, "groups").await;
    assert_eq!(choices(&list), ["create"], "{list}");
    let form = answer(&mut core, &flow, json!({"choice": "create"})).await;
    assert_eq!(form["step"]["kind"], "form", "{form}");
    let fields = &form["step"]["form"]["properties"];
    assert_eq!(fields["label"]["default"], "Group 1");
    // Only the switch that serves the Groups cluster is offered, by maker, model and address.
    assert_eq!(
        fields["e0"]["title"], "zeesm emulator Emulated switch · 00:00:01",
        "{form}"
    );
    assert!(fields.get("e1").is_none(), "{form}");
    let confirm = answer(
        &mut core,
        &flow,
        json!({"label": "Living room", "e0": true}),
    )
    .await;
    assert_eq!(choices(&confirm), ["make", "back"], "{confirm}");
    assert!(text(&confirm).contains("adds its 1 member(s)"), "{confirm}");
    let list = answer(&mut core, &flow, json!({"choice": "make"})).await;
    assert!(
        text(&list).starts_with("The group \"Living room\" was made."),
        "{list}"
    );
    let group = choices(&list)
        .into_iter()
        .find(|c| c.starts_with("group:"))
        .unwrap_or_else(|| panic!("{list}"));
    assert_eq!(rows(&list)[0]["group"]["text"], "Living room");
    assert_eq!(rows(&list)[0]["members"]["number"], 1.0);
    // Its label changes; HomeSM's names are not touched.
    let menu = answer(&mut core, &flow, json!({"choice": group})).await;
    assert_eq!(
        choices(&menu),
        ["add", "drop", "rename", "remove", "back"],
        "{menu}"
    );
    answer(&mut core, &flow, json!({"choice": "rename"})).await;
    let list = answer(&mut core, &flow, json!({"label": "Lounge"})).await;
    assert_eq!(rows(&list)[0]["group"]["text"], "Lounge", "{list}");

    // A scene stored in the group's light, recalled and removed.
    let (flow, pick) = converse(&mut core, "scenes").await;
    assert_eq!(choices(&pick), std::slice::from_ref(&group), "{pick}");
    let scenes = answer(&mut core, &flow, json!({"choice": group})).await;
    assert_eq!(choices(&scenes), ["store", "back"], "{scenes}");
    let form = answer(&mut core, &flow, json!({"choice": "store"})).await;
    assert_eq!(
        form["step"]["form"]["properties"]["number"]["default"], 1,
        "{form}"
    );
    let confirm = answer(&mut core, &flow, json!({"label": "Evening", "number": 7})).await;
    assert_eq!(choices(&confirm), ["store", "back"], "{confirm}");
    let pick = answer(&mut core, &flow, json!({"choice": "store"})).await;
    assert!(
        text(&pick).starts_with("\"Evening\" was stored in the lights."),
        "{pick}"
    );
    let scenes = answer(&mut core, &flow, json!({"choice": group})).await;
    assert_eq!(rows(&scenes)[0]["number"]["number"], 7.0, "{scenes}");
    let scene = choices(&scenes)
        .into_iter()
        .find(|c| c.starts_with("scene:"))
        .unwrap_or_else(|| panic!("{scenes}"));
    answer(&mut core, &flow, json!({"choice": scene})).await;
    let pick = answer(&mut core, &flow, json!({"choice": "recall"})).await;
    assert!(
        text(&pick).starts_with("\"Evening\" was recalled."),
        "{pick}"
    );
    answer(&mut core, &flow, json!({"choice": group})).await;
    answer(&mut core, &flow, json!({"choice": scene})).await;
    let confirm = answer(&mut core, &flow, json!({"choice": "remove"})).await;
    assert_eq!(choices(&confirm), ["remove", "back"], "{confirm}");
    let pick = answer(&mut core, &flow, json!({"choice": "remove"})).await;
    assert!(
        text(&pick).starts_with("\"Evening\" was removed."),
        "{pick}"
    );

    // A binding from the first switch, which sends On/Off and Level, to the third, which takes
    // On/Off only: only On/Off is asked. The targets are zeesm's direct control's: the group
    // "Lounge" holds the first switch itself, a light it cannot reach, so it is not offered.
    let (flow, list) = converse(&mut core, "bindings").await;
    assert_eq!(choices(&list), ["bind"], "{list}");
    let sources = answer(&mut core, &flow, json!({"choice": "bind"})).await;
    assert_eq!(choices(&sources), ["from:0", "back"], "{sources}");
    let targets = answer(&mut core, &flow, json!({"choice": "from:0"})).await;
    let titles: Vec<&str> = targets["step"]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["title"].as_str())
        .collect();
    assert_eq!(
        titles,
        ["zeesm emulator Emulated switch 3 · 00:00:03", "Back"],
        "{targets}"
    );
    let form = answer(&mut core, &flow, json!({"choice": "to:0"})).await;
    let fields: Vec<&String> = form["step"]["form"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(fields, ["onoff"], "{form}");
    let confirm = answer(&mut core, &flow, json!({"onoff": true})).await;
    assert_eq!(choices(&confirm), ["bind", "back"], "{confirm}");
    let list = answer(&mut core, &flow, json!({"choice": "bind"})).await;
    assert!(
        text(&list).starts_with("zeesm emulator Emulated switch · 00:00:01 is bound to"),
        "{list}"
    );
    let bound = rows(&list);
    assert_eq!(bound.len(), 1, "{list}");
    assert_eq!(bound[0]["sends"]["text"], "On and off");
    assert_eq!(
        bound[0]["to"]["text"],
        "zeesm emulator Emulated switch 3 · 00:00:03"
    );
    let binding = choices(&list)
        .into_iter()
        .find(|c| c.starts_with("binding:"))
        .unwrap_or_else(|| panic!("{list}"));
    answer(&mut core, &flow, json!({"choice": binding})).await;
    let list = answer(&mut core, &flow, json!({"choice": "remove"})).await;
    assert!(
        text(&list).starts_with("The binding was removed."),
        "{list}"
    );
    assert!(rows(&list).is_empty(), "{list}");

    // The group is removed.
    let (flow, _) = converse(&mut core, "groups").await;
    answer(&mut core, &flow, json!({"choice": group})).await;
    let confirm = answer(&mut core, &flow, json!({"choice": "remove"})).await;
    assert_eq!(choices(&confirm), ["remove", "back"], "{confirm}");
    let list = answer(&mut core, &flow, json!({"choice": "remove"})).await;
    assert_eq!(choices(&list), ["create"], "{list}");

    // The check-up: no map was read, so it offers to read one, then checks again.
    let (flow, checkup) = converse(&mut core, "checkup").await;
    assert_eq!(choices(&checkup), ["map", "again", "done"], "{checkup}");
    let checkup = answer(&mut core, &flow, json!({"choice": "map"})).await;
    assert_eq!(choices(&checkup), ["again", "done"], "{checkup}");
    assert!(
        text(&checkup).starts_with("3 device(s) checked"),
        "{checkup}"
    );
    let done = answer(&mut core, &flow, json!({"choice": "done"})).await;
    assert_eq!(done["step"]["kind"], "done");

    // The map, read again now: each device and who hears it. The emulated first switch is the
    // coordinator's child, and the parent of the others.
    let (flow, intro) = converse(&mut core, "map").await;
    assert_eq!(choices(&intro), ["scan", "show"], "{intro}");
    let map = answer(&mut core, &flow, json!({"choice": "scan"})).await;
    assert_eq!(map["step"]["kind"], "done", "{map}");
    let links: Vec<(String, String, String)> = rows(&map)
        .iter()
        .map(|r| {
            let cell = |c: &str| r[c]["text"].as_str().unwrap_or_default().to_owned();
            (cell("device"), cell("relation"), cell("to"))
        })
        .collect();
    let first = "zeesm emulator Emulated switch · 00:00:01".to_owned();
    let third = "zeesm emulator Emulated switch 3 · 00:00:03".to_owned();
    for link in [
        (
            first.clone(),
            "Child".to_owned(),
            "The coordinator".to_owned(),
        ),
        (
            "The coordinator".to_owned(),
            "Parent".to_owned(),
            first.clone(),
        ),
        (third, "Child".to_owned(), first),
    ] {
        assert!(links.contains(&link), "{link:?} in {map}");
    }
    assert!(
        text(&map).contains("2 router(s) answered with 4 link(s)"),
        "{map}"
    );

    // The same map for HomeSM's Plan page: `network_map` on the network ends done with its
    // links, the coordinator as the network's radio and the switches by their IEEE addresses.
    let health = core.request("health", json!({})).await.unwrap();
    assert_eq!(health["networks"][0]["map"], true, "{health}");
    let network = health["networks"][0]["id"].as_str().unwrap().to_owned();
    let options = json!({"network": network});
    core.request(
        "operation.start",
        json!({"op": "op_map", "kind": "network_map", "options": options}),
    )
    .await
    .unwrap();
    let busy = core
        .request(
            "operation.start",
            json!({"op": "op_map_2", "kind": "network_map", "options": options}),
        )
        .await
        .unwrap_err();
    assert_eq!(busy.code, 1004, "one map of a network at a time: {busy:?}");
    let done = core
        .wait("operation.updated", 120, |o| {
            o["op"] == "op_map" && o["state"] != "running"
        })
        .await;
    assert_eq!(done["state"], "done", "{done}");
    let links = done["map"]["links"].as_array().unwrap();
    assert_eq!(links.len(), 4, "{done}");
    assert!(
        links.iter().any(|l| l["from"]["radio"] == "coordinator"
            && l["relation"] == "child"
            && l["to"]["device"]
                .as_str()
                .is_some_and(|d| d.starts_with("0x"))),
        "{done}"
    );
    assert!(
        links
            .iter()
            .any(|l| l["from"]["device"].is_string() && l["to"]["radio"] == "coordinator"),
        "{done}"
    );
    assert!(done["map"]["read_at"].as_i64().is_some(), "{done}");

    // The best channel: measured at once, then one sentence and one decision, without a table
    // or figures. zeesm advises channel 25 over busy channel 22.
    let started = core
        .request("setup.start", json!({"flow": "channel"}))
        .await
        .unwrap();
    assert_eq!(
        (
            &started["step"]["kind"],
            &started["step"]["title"],
            &started["step"]["text"]
        ),
        (
            &json!("progress"),
            &json!("Finding the best channel"),
            &json!("Measuring how busy each channel is. This takes a few seconds.")
        ),
        "{started}"
    );
    let flow = started["flow_id"].clone();
    let offer = settled(&mut core, &flow, started).await;
    assert_eq!(
        offer["step"]["title"], "Channel 25 is quieter than channel 22",
        "{offer}"
    );
    assert_eq!(
        text(&offer),
        "Moving takes about a minute, and your devices follow by themselves."
    );
    assert_eq!(choices(&offer), ["move", "keep"], "{offer}");
    assert_eq!(offer["step"]["choices"][0]["title"], "Move to channel 25");
    assert_eq!(offer["step"]["choices"][1]["title"], "Not now");
    assert!(offer["step"].get("table").is_none(), "{offer}");
    let kept = answer(&mut core, &flow, json!({"choice": "keep"})).await;
    assert_eq!(
        (&kept["step"]["kind"], &kept["step"]["title"]),
        (&json!("done"), &json!("The network stays on channel 22")),
        "{kept}"
    );
    let (flow, offer) = converse(&mut core, "channel").await;
    assert_eq!(choices(&offer), ["move", "keep"], "{offer}");
    let done = answer(&mut core, &flow, json!({"choice": "move"})).await;
    assert_eq!(
        (
            &done["step"]["kind"],
            &done["step"]["title"],
            &done["step"]["text"]
        ),
        (
            &json!("done"),
            &json!("Your network now runs on channel 25"),
            &json!("Devices that sleep follow when they next wake.")
        ),
        "{done}"
    );
    core.wait("health.changed", 30, |h| h["networks"][0]["channel"] == 25)
        .await;
    // On channel 25 nothing is to change.
    let (_, good) = converse(&mut core, "channel").await;
    assert_eq!(
        (
            &good["step"]["kind"],
            &good["step"]["title"],
            &good["step"]["text"]
        ),
        (
            &json!("done"),
            &json!("Channel 25 is a good channel"),
            &json!("Nothing to change.")
        ),
        "{good}"
    );
}

/// A measurement the radio refuses (the emulated EmberZNet coordinator rejects energy scans)
/// ends in plain words with the way back, which measures again.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn a_channel_measurement_that_fails_says_so_and_goes_back_to_measure_again() {
    let dir = tempfile::tempdir().unwrap();
    let (_radio, port) = ember(&["--scan-mode", "reject"]).await;
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), native("ezsp", port, &data)).unwrap();
    let (_process, mut core) = started(dir.path(), &data).await;
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let (flow, failed) = converse(&mut core, "channel").await;
    assert_eq!(
        (
            &failed["step"]["kind"],
            &failed["step"]["title"],
            &failed["step"]["text"]
        ),
        (
            &json!("error"),
            &json!("The channels could not be measured"),
            &json!("Nothing was changed. Go back to try again.")
        ),
        "{failed}"
    );
    let measuring = core
        .request("setup.step", json!({"flow_id": flow, "input": {}}))
        .await
        .unwrap();
    assert_eq!(
        (&measuring["step"]["kind"], &measuring["step"]["title"]),
        (&json!("progress"), &json!("Finding the best channel")),
        "{measuring}"
    );
    let again = settled(&mut core, &flow, measuring).await;
    assert_eq!(again["step"]["kind"], "error", "{again}");
    let stopped = core
        .request(
            "setup.step",
            json!({"flow_id": flow, "input": {"cancel": true}}),
        )
        .await
        .unwrap();
    assert_eq!(stopped["step"]["kind"], "done", "{stopped}");
}

/// Touchlink against the emulated EmberZNet coordinator's Touchlink light: a search stopped
/// by the person, a search that finds the light, which blinks, then is reset and added.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn touchlink_finds_a_light_makes_it_blink_and_adds_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    emulator.stdout(Stdio::null()).stderr(Stdio::inherit());
    // Its Touchlink light waits on channel 20.
    emulator.args(["--touchlink-target", "20"]);
    let (radio, port) = ports::listen(&mut emulator, "zeesm-ezsp-emulator").await;
    let _radio = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), native("ezsp", port, &data)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let _process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    let health = core
        .wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    assert!(
        health["networks"][0]["setup"]
            .as_array()
            .unwrap()
            .contains(&json!("touchlink")),
        "{health}"
    );

    let (flow, intro) = converse(&mut core, "touchlink").await;
    assert_eq!(choices(&intro), ["scan", "address"], "{intro}");
    // A search the person stops.
    let progress = core
        .request(
            "setup.step",
            json!({"flow_id": flow, "input": {"choice": "scan"}}),
        )
        .await
        .unwrap();
    assert_eq!(progress["step"]["kind"], "progress", "{progress}");
    let stopping = core
        .request(
            "setup.step",
            json!({"flow_id": flow, "input": {"cancel": true}}),
        )
        .await
        .unwrap();
    assert_eq!(stopping["step"]["kind"], "progress", "{stopping}");
    let stopped = core
        .wait("setup.updated", 60, |s| s["flow_id"] == flow)
        .await;
    assert_eq!(stopped["step"]["kind"], "error", "{stopped}");
    assert_eq!(stopped["step"]["text"], "It was stopped.");
    // Back, and a search to its end.
    let intro = answer(&mut core, &flow, json!({})).await;
    assert_eq!(choices(&intro), ["scan", "address"], "{intro}");
    let found = answer(&mut core, &flow, json!({"choice": "scan"})).await;
    assert_eq!(
        choices(&found),
        ["0x0017880100abcdef", "scan", "address"],
        "{found}"
    );
    assert_eq!(rows(&found)[0]["device"]["text"], "Light ab:cd:ef");
    let menu = answer(&mut core, &flow, json!({"choice": "0x0017880100abcdef"})).await;
    assert_eq!(
        choices(&menu),
        ["identify", "add", "reset", "back"],
        "{menu}"
    );
    let menu = answer(&mut core, &flow, json!({"choice": "identify"})).await;
    assert!(
        text(&menu).starts_with("It blinks for ten seconds."),
        "{menu}"
    );
    let confirm = answer(&mut core, &flow, json!({"choice": "add"})).await;
    assert_eq!(choices(&confirm), ["add", "back"], "{confirm}");
    let done = answer(&mut core, &flow, json!({"choice": "add"})).await;
    assert_eq!(done["step"]["kind"], "done", "{done}");
    assert_eq!(
        done["step"]["title"],
        "The network is open for three minutes"
    );
}

/// The network moves from one emulated EmberZNet coordinator to a blank one: its checkpoint,
/// saved when the network stopped on the first radio, goes onto the second, and the same
/// devices come back on it.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn the_network_moves_to_a_blank_radio() {
    let dir = tempfile::tempdir().unwrap();
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    emulator.stdout(Stdio::null()).stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-ezsp-emulator").await;
    let _old = Process(radio);
    let audit = dir.path().join("restore-audit");
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    emulator
        .args(["--no-network", "--restore-audit"])
        .arg(&audit)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, new_port) = ports::listen(&mut emulator, "zeesm-ezsp-emulator").await;
    let _new = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), native("ezsp", port, &data)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let _process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    // The emulated network's device, before the move.
    let deadline = Instant::now() + Duration::from_secs(60);
    let before = loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        let devices = snapshot["devices"].as_array().map_or(0, Vec::len);
        if devices > 0 {
            break devices;
        }
        assert!(Instant::now() < deadline, "no device: {snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    };

    let (flow, intro) = converse(&mut core, "radio").await;
    assert_eq!(choices(&intro), ["choose", "keep"], "{intro}");
    let listed = answer(&mut core, &flow, json!({"choice": "choose"})).await;
    assert_eq!(
        listed["step"]["title"], "Choose the Zigbee radio",
        "{listed}"
    );
    let form = answer(&mut core, &flow, json!({"choice": "network"})).await;
    let radios = form["step"]["form"]["properties"]["protocol"]["enum"].clone();
    // The radio the network runs on is not a new one.
    let same = answer(
        &mut core,
        &flow,
        json!({"address": "127.0.0.1", "port": port, "protocol": radios[1]}),
    )
    .await;
    assert_eq!(same["step"]["kind"], "error", "{same}");
    answer(&mut core, &flow, json!({})).await;
    answer(&mut core, &flow, json!({"choice": "network"})).await;
    let confirm = answer(
        &mut core,
        &flow,
        json!({"address": "127.0.0.1", "port": new_port, "protocol": radios[1]}),
    )
    .await;
    assert_eq!(choices(&confirm), ["move", "settings", "back"], "{confirm}");
    let done = answer(&mut core, &flow, json!({"choice": "move"})).await;
    assert_eq!(done["step"]["kind"], "done", "{done}");
    assert_eq!(done["step"]["title"], "The network runs on the new radio");
    // The new radio received the network's security state, and runs it.
    assert!(
        !std::fs::read_to_string(&audit)
            .unwrap_or_default()
            .is_empty(),
        "no security write reached the new radio"
    );
    let settings = std::fs::read_to_string(data.join("zeesm.toml")).unwrap();
    assert!(
        settings.contains(&format!("tcp:127.0.0.1:{new_port}")),
        "{settings}"
    );
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let after = core.request("inventory.snapshot", json!({})).await.unwrap()["devices"]
        .as_array()
        .map_or(0, Vec::len);
    assert_eq!(after, before);
}

/// The first emulated device of the generic emulator as an IKEA TRETAKT smart plug: its Zigbee
/// identity, with the Identify cluster.
const TRETAKT: [&str; 4] = [
    "--identity",
    "IKEA of Sweden:TRETAKT Smart plug",
    "--extra-clusters",
    "0003",
];

/// A device in the notifications' `updated` devices, when one of them is `device` and `matches`.
fn updated<'a>(
    change: &'a Value,
    device: &str,
    matches: impl Fn(&Value) -> bool,
) -> Option<&'a Value> {
    change["updated"]
        .as_array()?
        .iter()
        .find(|d| d["device"] == device && matches(d))
}

/// The module's networks in `health`, by id.
async fn networks(core: &mut Core) -> Vec<Value> {
    core.request("health", json!({})).await.unwrap()["networks"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Two networks, one on each radio: the generic emulator (with an IKEA TRETAKT plug) set up
/// by hand, and a blank emulated EmberZNet coordinator added through "Add another Zigbee
/// network", where the first network's radio is listed but not offered. Each network has its
/// own title, devices and channel; pairing windows open on the network `options.network`
/// names, and a conversation acts on the network it was started for, or asks which.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn two_networks_each_with_its_devices_pairing_and_conversations() {
    let dir = tempfile::tempdir().unwrap();
    // The first network's devices have addresses of their own: 00:12:4b:00:00:01:00:01 on.
    // It runs on channel 22, which the emulator measures busy.
    let mut first = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
    first
        .args(["--network-id", NETWORK, "--ieee-base", "00124b0000010000"])
        .args(["--devices", "2", "--no-install-codes", "--channel", "22"])
        .args(TRETAKT)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut first, "zeesm-emulator").await;
    let _first = Process(radio);
    let audit = dir.path().join("pairing-audit");
    let mut second = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    second
        .arg("--pairing-audit")
        .arg(&audit)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, second_port) = ports::listen(&mut second, "zeesm-ezsp-emulator").await;
    let _second = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), emulated(port, &data)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let _process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let deadline = Instant::now() + Duration::from_secs(60);
    let inventory = loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        if snapshot["devices"]
            .as_array()
            .is_some_and(|d| d.len() == 2 && d.iter().all(|d| d["availability"] == "online"))
        {
            break snapshot;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    };

    // The TRETAKT plug is named by its product, as IKEA sells it, not by the catalogue code
    // E22x4; its model identifier is the one it reports.
    let plug = device(&inventory["devices"], "TRETAKT Smart plug");
    assert_eq!(plug["device"], "0x00124b0000010001", "{plug}");
    assert_eq!(plug["maker"], "IKEA", "{plug}");
    assert_eq!(plug["model"], "TRETAKT smart plug", "{plug}");
    assert_eq!(plug["suggested_name"], "TRETAKT smart plug", "{plug}");
    assert!(!plug.to_string().contains("E22x4"), "{plug}");
    assert!(
        capabilities(part(plug, "main")).contains(&"identify".to_owned()),
        "{plug}"
    );
    // HomeSM's identify reaches the plug through its Identify cluster, which acknowledges it.
    core.request(
        "command",
        json!({"op":"op_identify_1","device":"0x00124b0000010001","part":"main","capability":"identify",
            "command":"identify","args":{"duration":"PT5S"},"deadline_ms":10000,"cause":{"by":"person"}}),
    )
    .await
    .unwrap();
    let identified = core
        .wait("operation.updated", 20, |o| {
            o["op"] == "op_identify_1"
                && !["queued", "running"].contains(&o["state"].as_str().unwrap_or(""))
        })
        .await;
    assert_eq!(identified["state"], "confirmed", "{identified}");
    assert_eq!(
        identified["evidence"], "The device acknowledged the command.",
        "{identified}"
    );

    // With one network, the set-up offers another.
    let (flow, intro) = converse(&mut core, "network").await;
    assert_eq!(intro["step"]["title"], "The Zigbee network is set up");
    assert_eq!(choices(&intro), ["add", "reach", "keep"], "{intro}");
    let listed = answer(&mut core, &flow, json!({"choice": "add"})).await;
    assert_eq!(
        listed["step"]["title"], "Choose the Zigbee radio",
        "{listed}"
    );
    // The first network's radio is listed, but not offered.
    let radio = format!("Network coordinator 127.0.0.1:{port}");
    let found = rows(&listed);
    let index = found
        .iter()
        .position(|r| r["radio"]["text"] == radio.as_str())
        .unwrap_or_else(|| panic!("{radio} is not listed: {listed}"));
    assert_eq!(
        found[index]["found"]["text"], "Used by the Zigbee network: not offered",
        "{listed}"
    );
    assert!(
        !choices(&listed).contains(&format!("found:{index}")),
        "{listed}"
    );
    // Nor is it taken by hand.
    let form = answer(&mut core, &flow, json!({"choice": "network"})).await;
    let protocols = form["step"]["form"]["properties"]["protocol"]["enum"].clone();
    let refused = answer(
        &mut core,
        &flow,
        json!({"address": "127.0.0.1", "port": port, "protocol": protocols[1]}),
    )
    .await;
    assert_eq!(refused["step"]["kind"], "error", "{refused}");
    assert!(
        text(&refused).starts_with("This radio is used by the Zigbee network"),
        "{refused}"
    );
    answer(&mut core, &flow, json!({})).await;
    answer(&mut core, &flow, json!({"choice": "network"})).await;
    let plan = answer(
        &mut core,
        &flow,
        json!({"address": "127.0.0.1", "port": second_port, "protocol": protocols[1]}),
    )
    .await;
    assert_eq!(
        choices(&plan),
        ["take_over", "new", "restore", "settings"],
        "{plan}"
    );
    let done = answer(&mut core, &flow, json!({"choice": "take_over"})).await;
    assert_eq!(done["step"]["kind"], "done", "{done}");

    // Both networks run, each with its own title, radio, channel and devices.
    let deadline = Instant::now() + Duration::from_secs(60);
    let (a, b) = loop {
        let listed = networks(&mut core).await;
        if listed.len() == 2 && listed.iter().all(|n| n["state"] == "running") {
            let other = listed.iter().find(|n| n["id"] != NETWORK).unwrap().clone();
            let first = listed.iter().find(|n| n["id"] == NETWORK).unwrap().clone();
            if first["devices"] == 2 {
                break (first, other);
            }
        }
        assert!(Instant::now() < deadline, "{listed:?}");
        core.wait("health.changed", 10, |_| true).await;
    };
    let b_id = b["id"].as_str().unwrap().to_owned();
    assert_eq!(
        a["title"],
        format!("Zigbee network on Network coordinator 127.0.0.1:{port}")
    );
    assert_eq!(
        b["title"],
        format!("Zigbee network on Network coordinator 127.0.0.1:{second_port}")
    );
    assert_eq!((&a["channel"], &b["channel"]), (&json!(22), &json!(15)));
    assert_eq!((&a["pairing"], &b["pairing"]), (&json!(true), &json!(true)));
    assert!(
        !a["setup"]
            .as_array()
            .unwrap()
            .contains(&json!("install_code")),
        "{a}"
    );
    let settings = std::fs::read_to_string(data.join("zeesm.toml")).unwrap();
    assert!(
        settings.contains(NETWORK) && settings.contains(&b_id),
        "{settings}"
    );
    // The plug names the first network.
    let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
    let plug = device(&snapshot["devices"], "TRETAKT Smart plug");
    assert_eq!(plug["network"], NETWORK, "{plug}");

    // A pairing window names its network now; a network the module does not have is refused.
    let refused = core
        .request(
            "operation.start",
            json!({"op":"op_pair_any","kind":"pairing_window","duration_s":30}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, 1003, "{refused:?}");
    let refused = core
        .request(
            "operation.start",
            json!({"op":"op_pair_none","kind":"pairing_window","duration_s":30,
                "options":{"network":"8b0e0c39-1f0a-4f55-8d43-7a3e2c1d9b10"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, 1003, "{refused:?}");
    let broadcasts = || {
        std::fs::read_to_string(&audit)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("broadcast"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let before = broadcasts();
    core.request(
        "operation.start",
        json!({"op":"op_pair_b","kind":"pairing_window","duration_s":30,"options":{"network":b_id}}),
    )
    .await
    .unwrap();
    let open = core
        .wait("operation.updated", 10, |o| {
            o["op"] == "op_pair_b" && o["state"] == "running"
        })
        .await;
    assert!(
        open["evidence"].as_str().is_some_and(|e| e.starts_with(&format!(
            "The Zigbee network on Network coordinator 127.0.0.1:{second_port} is open for pairing for 30 s, until "
        ))),
        "{open}"
    );
    // The second network's radio received the window.
    let deadline = Instant::now() + Duration::from_secs(10);
    while broadcasts().len() == before.len() {
        assert!(
            Instant::now() < deadline,
            "no broadcast reached the second radio"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        broadcasts().last().map(String::as_str),
        Some("broadcast 30")
    );
    // A window on the first network opens beside it; the second radio hears nothing of it.
    let heard = broadcasts().len();
    core.request(
        "operation.start",
        json!({"op":"op_pair_a","kind":"pairing_window","duration_s":30,"options":{"network":NETWORK}}),
    )
    .await
    .unwrap();
    let open = core
        .wait("operation.updated", 10, |o| {
            o["op"] == "op_pair_a" && o["state"] == "running"
        })
        .await;
    assert!(
        open["evidence"].as_str().is_some_and(|e| e.starts_with(&format!(
            "The Zigbee network on Network coordinator 127.0.0.1:{port} is open for pairing for 30 s, until "
        ))),
        "{open}"
    );
    // An install code goes to the network it names: the first radio takes none.
    core.request("operation.cancel", json!({"op":"op_pair_a"}))
        .await
        .unwrap();
    core.wait("operation.updated", 10, |o| {
        o["op"] == "op_pair_a" && o["state"] == "cancelled"
    })
    .await;
    assert_eq!(broadcasts().len(), heard, "{:?}", broadcasts());
    assert!(
        !core.inbox.iter().any(|(m, o)| m == "operation.updated"
            && o["op"] == "op_pair_b"
            && o["state"] == "cancelled"),
        "the second network's window stays open"
    );
    let coded = core
        .request(
            "operation.start",
            json!({"op":"op_pair_code","kind":"pairing_window","duration_s":30,
                "options":{"network":NETWORK,"install_code":"83FED3407A939723A5C639B26916D505C3B5","ieee":"00124b00aabbccdd"}}),
        )
        .await;
    let failed = match coded {
        Err(e) => e.message,
        Ok(_) => core
            .wait("operation.updated", 20, |o| {
                o["op"] == "op_pair_code" && o["state"] == "failed"
            })
            .await["error"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    };
    assert!(failed.contains("install code"), "{failed}");
    core.request("operation.cancel", json!({"op":"op_pair_b"}))
        .await
        .unwrap();
    core.wait("operation.updated", 10, |o| {
        o["op"] == "op_pair_b" && o["state"] == "cancelled"
    })
    .await;

    // A conversation started for the second network measures its radio: its quiet channel
    // stays (on the first network it would offer to leave busy channel 22).
    let started = core
        .request("setup.start", json!({"flow":"channel","network":b_id}))
        .await
        .unwrap();
    let flow = started["flow_id"].clone();
    let good = settled(&mut core, &flow, started).await;
    assert_eq!(
        (&good["step"]["kind"], &good["step"]["title"]),
        (&json!("done"), &json!("Channel 15 is a good channel")),
        "{good}"
    );
    let listed = networks(&mut core).await;
    let channel = |id: &str| {
        listed
            .iter()
            .find(|n| n["id"] == id)
            .map(|n| n["channel"].clone())
    };
    assert_eq!(
        (channel(NETWORK), channel(&b_id)),
        (Some(json!(22)), Some(json!(15))),
        "{listed:?}"
    );
    // Started without one, it asks which network first.
    let (flow, which) = converse(&mut core, "checkup").await;
    assert_eq!(which["step"]["title"], "Which Zigbee network?", "{which}");
    let mut offered = choices(&which);
    offered.sort();
    let mut expected = vec![format!("network:{NETWORK}"), format!("network:{b_id}")];
    expected.sort();
    assert_eq!(offered, expected, "{which}");
    let checkup = answer(
        &mut core,
        &flow,
        json!({"choice": format!("network:{NETWORK}")}),
    )
    .await;
    assert!(
        text(&checkup).starts_with("2 device(s) checked"),
        "{checkup}"
    );
    // A network the module does not have is refused.
    let refused = core
        .request(
            "setup.start",
            json!({"flow":"groups","network":"8b0e0c39-1f0a-4f55-8d43-7a3e2c1d9b10"}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, -32602, "{refused:?}");

    // The backup holds both networks.
    let folder = dir.path().join("backup");
    core.request("backup", json!({"folder": folder}))
        .await
        .unwrap();
    let copied = std::fs::read_to_string(folder.join("zeesm.toml")).unwrap();
    assert!(
        copied.contains(NETWORK) && copied.contains(&b_id),
        "{copied}"
    );
}

/// A device that leaves its network by itself, then announces itself again: HomeSM learns when
/// it left (and that it is offline), then when it joined again, while the module runs.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn a_device_that_leaves_and_joins_again_says_when() {
    let dir = tempfile::tempdir().unwrap();
    let leave = dir.path().join("leave");
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    emulator
        .arg("--return-after-leave")
        .arg("--leave-file")
        .arg(&leave)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-ezsp-emulator").await;
    let _radio = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), native("ezsp", port, &data)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let _process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let id = "0x00124b0000000001";
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        let online = snapshot["devices"].as_array().is_some_and(|d| {
            d.iter()
                .any(|d| d["device"] == id && d["availability"] == "online")
        });
        if online {
            let device = snapshot["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["device"] == id)
                .unwrap();
            assert!(device.get("left_at").is_none(), "{device}");
            break;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    }
    let before = homesm_base::time::now_ms();
    std::fs::write(&leave, b"").unwrap();
    // It left: when, and offline.
    let change = core
        .wait("inventory.changed", 30, |c| {
            updated(c, id, |d| d["left_at"].is_i64()).is_some()
        })
        .await;
    let left = updated(&change, id, |_| true).unwrap();
    assert_eq!(left["availability"], "offline", "{left}");
    let left_at = left["left_at"].as_i64().unwrap();
    assert!(left_at >= before - 1000, "{left}");
    // It announced itself again: when it joined, and no longer when it left.
    let change = core
        .wait("inventory.changed", 30, |c| {
            updated(c, id, |d| {
                d["joined_at"].as_i64().is_some_and(|j| j >= left_at) && d.get("left_at").is_none()
            })
            .is_some()
        })
        .await;
    let back = updated(&change, id, |_| true).unwrap();
    assert!(back["joined_at"].as_i64().unwrap() >= left_at, "{back}");
    // Its join interview brings it back online.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        let device = snapshot["devices"]
            .as_array()
            .and_then(|d| d.iter().find(|d| d["device"] == id).cloned())
            .unwrap_or_default();
        if device["availability"] == "online" {
            assert!(device.get("left_at").is_none(), "{device}");
            assert!(device["joined_at"].as_i64().unwrap() >= left_at, "{device}");
            break;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    }
}

/// HomeSM's `device.refresh`: a device that is awake is read again, a sleepy end device on
/// batteries is not (1002), and a device the module does not know is 1001. A second read just
/// after the first, which zeesm refuses within its ten seconds, is answered as asked.
#[tokio::test]
async fn a_device_that_is_awake_is_read_again_on_request_and_a_sleepy_one_is_not() {
    let dir = tempfile::tempdir().unwrap();
    // The switch is a router, the temperature sensor an end device; both on batteries.
    let (_radio, _process, mut core, inventory) = serving(
        dir.path(),
        &[
            "--devices",
            "2",
            "--node-descriptors",
            "--battery-levels",
            "80,60",
        ],
        2,
    )
    .await;
    let switch = device(&inventory["devices"], "Emulated switch")["device"]
        .as_str()
        .unwrap()
        .to_owned();
    let sensor = device(&inventory["devices"], "Emulated temperature")["device"]
        .as_str()
        .unwrap()
        .to_owned();
    for _ in 0..2 {
        let read = core
            .request("device.refresh", json!({"device": switch}))
            .await
            .unwrap();
        assert_eq!(read, json!({}));
    }
    let asleep = core
        .request("device.refresh", json!({"device": sensor}))
        .await
        .unwrap_err();
    assert_eq!(asleep.code, 1002, "{asleep:?}");
    let unknown = core
        .request("device.refresh", json!({"device": "0x00124b00000000ff"}))
        .await
        .unwrap_err();
    assert_eq!(unknown.code, 1001, "{unknown:?}");
}

/// The version a device's OTA client runs is read at start for a device that stays awake; one
/// that sleeps misses that moment and is read when it is next heard, right after its report,
/// while it is awake.
#[tokio::test]
async fn a_sleepy_device_reports_its_firmware_version_once_it_is_heard() {
    let dir = tempfile::tempdir().unwrap();
    let reports = dir.path().join("reports.json");
    let (_radio, _process, mut core, inventory) = serving(
        dir.path(),
        &[
            "--devices",
            "2",
            "--node-descriptors",
            "--battery-levels",
            "80,60",
            "--sleepy-ota-version",
            "16777218",
            "--attribute-file",
            reports.to_str().unwrap(),
        ],
        2,
    )
    .await;
    let sensor = device(&inventory["devices"], "Emulated temperature")["device"]
        .as_str()
        .unwrap()
        .to_owned();
    // The switch, a router, is read at start; the sensor, an end device on batteries, sleeps
    // and nothing is known of its firmware yet.
    let deadline = Instant::now() + Duration::from_secs(30);
    let snapshot = loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        if device(&snapshot["devices"], "Emulated switch")["firmware"]
            .get("installed")
            .is_some()
        {
            break snapshot;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    };
    assert_eq!(
        device(&snapshot["devices"], "Emulated switch")["firmware"],
        json!({"installed": "0x01000000"})
    );
    assert_eq!(
        device(&snapshot["devices"], "Emulated temperature")["firmware"],
        json!({}),
        "{snapshot}"
    );
    // It reports its temperature: zeesm hears it and reads its version while it is awake.
    std::fs::write(
        &reports,
        json!([{"ieee": sensor, "endpoint": 1, "cluster": 0x0402, "attribute": 0, "value": 2150}])
            .to_string(),
    )
    .unwrap();
    let changed = core
        .wait("inventory.changed", 30, |c| {
            updated(c, &sensor, |d| d["firmware"]["installed"].is_string()).is_some()
        })
        .await;
    assert_eq!(
        updated(&changed, &sensor, |_| true).unwrap()["firmware"],
        json!({"installed": "0x01000002"})
    );
}

/// An OTA file in the module's firmware folder is found by `firmware.check`, reported as the
/// device's `firmware.update`, and installed by the `firmware_update` operation of its version:
/// the device is looked up for the check that names the image, zeesm schedules and sends it,
/// and the device then runs it. A version not offered is 1003.
#[tokio::test]
async fn an_image_in_the_firmware_folder_is_found_and_installed() {
    let dir = tempfile::tempdir().unwrap();
    let (_radio, _process, mut core, inventory) = serving(dir.path(), &["--devices", "1"], 1).await;
    let id = inventory["devices"][0]["device"]
        .as_str()
        .unwrap()
        .to_owned();
    // It takes updates. Before any check it reports the version its OTA client runs, which
    // zeesm read once as the module asked; nothing else is known of its updates yet.
    let deadline = Instant::now() + Duration::from_secs(30);
    let firmware = loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        let firmware = snapshot["devices"][0]["firmware"].clone();
        if firmware.get("installed").is_some() {
            break firmware;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    };
    assert_eq!(firmware, json!({"installed": "0x01000000"}));
    // Looked up with an empty firmware folder: no update, and the version it runs stays.
    core.request("firmware.check", json!({"op": "op_fc_0"}))
        .await
        .unwrap();
    let checked = core
        .wait("operation.updated", 60, |o| {
            o["op"] == "op_fc_0" && o["state"] != "running"
        })
        .await;
    assert_eq!(
        (&checked["state"], &checked["evidence"]),
        (
            &json!("done"),
            &json!("1 device looked up; 0 updates found.")
        ),
        "{checked}"
    );
    let current = core
        .wait("inventory.changed", 30, |c| {
            updated(c, &id, |d| d["firmware"]["checked_at"].is_i64()).is_some()
        })
        .await;
    let firmware = &updated(&current, &id, |_| true).unwrap()["firmware"];
    assert_eq!(firmware["installed"], "0x01000000", "{firmware}");
    assert!(firmware.get("update").is_none(), "{firmware}");
    assert!(firmware["checked_at"].is_i64(), "{firmware}");
    let payload: Vec<u8> = (0..700u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(
        dir.path().join("data/firmware/switch-5.ota"),
        ota_image(0x1234, 0x5678, 0x0100_0005, &payload),
    )
    .unwrap();

    core.request("firmware.check", json!({"op": "op_fc_1"}))
        .await
        .unwrap();
    let found = core
        .wait("inventory.changed", 60, |c| {
            updated(c, &id, |d| d["firmware"]["update"].is_object()).is_some()
        })
        .await;
    let firmware = &updated(&found, &id, |_| true).unwrap()["firmware"];
    assert_eq!(firmware["installed"], "0x01000000", "{firmware}");
    assert_eq!(firmware["update"]["version"], "0x01000005", "{firmware}");
    assert!(firmware["checked_at"].is_i64(), "{firmware}");
    // On mains power, it must stay powered while it updates.
    assert_eq!(firmware["update"]["keep_powered"], true, "{firmware}");
    let checked = core
        .wait("operation.updated", 60, |o| {
            o["op"] == "op_fc_1" && o["state"] != "running"
        })
        .await;
    assert_eq!(
        (&checked["state"], &checked["evidence"]),
        (
            &json!("done"),
            &json!("1 device looked up; 1 update found.")
        ),
        "{checked}"
    );

    let other = core
        .request(
            "operation.start",
            json!({"op":"op_fw_0","kind":"firmware_update","device":id,
                "options":{"version":"0x01000009"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(other.code, 1003, "{other:?}");
    // An update stopped at once ends cancelled.
    core.request(
        "operation.start",
        json!({"op":"op_fw_c","kind":"firmware_update","device":id,
            "options":{"version":"0x01000005"}}),
    )
    .await
    .unwrap();
    core.request("operation.cancel", json!({"op":"op_fw_c"}))
        .await
        .unwrap();
    let stopped = core
        .wait("operation.updated", 60, |o| {
            o["op"] == "op_fw_c" && !["queued", "running"].contains(&o["state"].as_str().unwrap())
        })
        .await;
    assert_eq!(stopped["state"], "cancelled", "{stopped}");
    core.request(
        "operation.start",
        json!({"op":"op_fw_1","kind":"firmware_update","device":id,
            "options":{"version":"0x01000005"}}),
    )
    .await
    .unwrap();
    let running = core
        .wait("inventory.changed", 30, |c| {
            updated(c, &id, |d| d["firmware"]["updating"]["op"] == "op_fw_1").is_some()
        })
        .await;
    assert_eq!(
        updated(&running, &id, |_| true).unwrap()["firmware"]["updating"],
        json!({"op":"op_fw_1","version":"0x01000005"})
    );
    let again = core
        .request(
            "operation.start",
            json!({"op":"op_fw_2","kind":"firmware_update","device":id,
                "options":{"version":"0x01000005"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(again.code, 1004, "{again:?}");
    let done = core
        .wait("operation.updated", 120, |o| {
            o["op"] == "op_fw_1" && !["queued", "running"].contains(&o["state"].as_str().unwrap())
        })
        .await;
    assert_eq!(
        (&done["state"], &done["evidence"]),
        (
            &json!("done"),
            &json!("The device runs firmware 0x01000005 now.")
        ),
        "{done}"
    );
    // The device runs it, and nothing more is offered.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        let firmware = &snapshot["devices"][0]["firmware"];
        if firmware["installed"] == "0x01000005" && firmware.get("updating").is_none() {
            assert!(firmware.get("update").is_none(), "{firmware}");
            break;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    }
    // A check of the device alone finds nothing newer.
    core.request("firmware.check", json!({"op": "op_fc_2", "device": id}))
        .await
        .unwrap();
    let checked = core
        .wait("operation.updated", 60, |o| {
            o["op"] == "op_fc_2" && o["state"] != "running"
        })
        .await;
    assert_eq!(
        (&checked["state"], &checked["evidence"]),
        (
            &json!("done"),
            &json!("1 device looked up; 0 updates found.")
        ),
        "{checked}"
    );
}

/// Independently built Zigbee OTA file: 56-byte header plus one upgrade-image element.
fn ota_image(manufacturer: u16, kind: u16, version: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = 0x0BEE_F11Eu32.to_le_bytes().to_vec();
    out.extend(0x0100u16.to_le_bytes());
    out.extend(56u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend(manufacturer.to_le_bytes());
    out.extend(kind.to_le_bytes());
    out.extend(version.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    let mut name = [0u8; 32];
    name[..7].copy_from_slice(b"fixture");
    out.extend(name);
    out.extend((56 + 6 + payload.len() as u32).to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    out
}

/// The reconnect conversation: a device that answers ends it at once; one that left is waited
/// for with the network open for it, and when it joins again it is the same device, named in
/// the `done` step. While a pairing window is open on the network it is 1004.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn a_device_that_left_is_reconnected_as_itself() {
    let dir = tempfile::tempdir().unwrap();
    let leave = dir.path().join("leave");
    let mut emulator = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    emulator
        .arg("--return-when-permitted")
        .arg("--leave-file")
        .arg(&leave)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (radio, port) = ports::listen(&mut emulator, "zeesm-ezsp-emulator").await;
    let _radio = Process(radio);
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), native("ezsp", port, &data)).unwrap();
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let _process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let id = "0x00124b0000000001";
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        if snapshot["devices"].as_array().is_some_and(|d| {
            d.iter()
                .any(|d| d["device"] == id && d["availability"] == "online")
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 10, |_| true).await;
    }
    // Without a device it says so; a device that answers needs nothing.
    let alone = core
        .request("setup.start", json!({"flow":"reconnect"}))
        .await
        .unwrap();
    assert_eq!(alone["step"]["kind"], "error", "{alone}");
    let answers = core
        .request("setup.start", json!({"flow":"reconnect","device":id}))
        .await
        .unwrap();
    assert_eq!(
        (&answers["step"]["kind"], &answers["step"]["device"]),
        (&json!("done"), &json!(id)),
        "{answers}"
    );
    let unknown = core
        .request(
            "setup.start",
            json!({"flow":"reconnect","device":"0x00124b00000000ff"}),
        )
        .await
        .unwrap_err();
    assert_eq!(unknown.code, 1001, "{unknown:?}");

    // A pairing window opens, then the device leaves: while the window is open, the network is
    // not opened for it as well.
    core.request(
        "operation.start",
        json!({"op":"op_pair_r","kind":"pairing_window","duration_s":60}),
    )
    .await
    .unwrap();
    core.wait("operation.updated", 20, |o| {
        o["op"] == "op_pair_r" && o["state"] == "running"
    })
    .await;
    std::fs::write(&leave, b"").unwrap();
    core.wait("inventory.changed", 30, |c| {
        updated(c, id, |d| {
            d["availability"] == "offline" && d["left_at"].is_i64()
        })
        .is_some()
    })
    .await;
    let busy = core
        .request("setup.start", json!({"flow":"reconnect","device":id}))
        .await
        .unwrap_err();
    assert_eq!(busy.code, 1004, "{busy:?}");
    core.request("operation.cancel", json!({"op":"op_pair_r"}))
        .await
        .unwrap();
    core.wait("operation.updated", 20, |o| {
        o["op"] == "op_pair_r" && o["state"] == "cancelled"
    })
    .await;
    // The network opens for it, and it joins again as itself.
    let waiting = core
        .request("setup.start", json!({"flow":"reconnect","device":id}))
        .await
        .unwrap();
    let flow = waiting["flow_id"].as_str().unwrap().to_owned();
    assert_eq!(waiting["step"]["kind"], "progress", "{waiting}");
    assert!(
        waiting["step"]["title"]
            .as_str()
            .unwrap()
            .starts_with("Waiting for “"),
        "{waiting}"
    );
    assert!(
        waiting["step"]["text"]
            .as_str()
            .unwrap()
            .contains("The Zigbee network stays open for it for 4 minutes."),
        "{waiting}"
    );
    let back = core
        .wait("setup.updated", 60, |s| {
            s["flow_id"] == flow.as_str() && s["step"]["kind"] == "done"
        })
        .await;
    assert_eq!(back["step"]["device"], id, "{back}");
    assert!(
        back["step"]["title"].as_str().unwrap().ends_with("is back"),
        "{back}"
    );
    let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
    let device = snapshot["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["device"] == id)
        .unwrap();
    assert_eq!(device["availability"], "online", "{device}");
    assert!(device.get("left_at").is_none(), "{device}");
}

/// While the radio search works, the core's poll of the conversation gets the progress step at
/// once instead of waiting for the search; another conversation is refused, naming the one that
/// works; and "Stop" ends the search, which then lists what it read.
#[tokio::test]
async fn a_radio_search_answers_at_once_while_it_works_and_stops_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let endpoint = endpoint_for(&dir.path().join("run"), "zigbee");
    let _process = module(&data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    let first = core
        .request("setup.start", json!({"flow":"network"}))
        .await
        .unwrap();
    let flow = first["flow_id"].as_str().unwrap().to_owned();
    assert_eq!(first["step"]["kind"], "progress", "{first}");
    // The search listens for network coordinators for 1.2 s at least: the poll comes meanwhile.
    let asked = Instant::now();
    let polled = core
        .request("setup.step", json!({"flow_id":flow,"input":{}}))
        .await
        .unwrap();
    assert!(
        asked.elapsed() < Duration::from_millis(500),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(
        (&polled["step"]["kind"], &polled["step"]["title"]),
        (&json!("progress"), &json!("Looking for Zigbee radios")),
        "{polled}"
    );
    let busy = core
        .request("setup.start", json!({"flow":"checkup"}))
        .await
        .unwrap_err();
    assert_eq!(busy.code, 1004, "{busy:?}");
    assert!(
        busy.message.contains("\"Set up the Zigbee network\""),
        "{busy:?}"
    );
    let stopping = core
        .request(
            "setup.step",
            json!({"flow_id":flow,"input":{"cancel":true}}),
        )
        .await
        .unwrap();
    assert_eq!(stopping["step"]["kind"], "progress", "{stopping}");
    let listed = core
        .wait("setup.updated", 30, |s| {
            s["flow_id"] == flow.as_str() && s["step"]["kind"] == "choice"
        })
        .await;
    assert_eq!(
        listed["step"]["title"], "Choose the Zigbee radio",
        "{listed}"
    );
    // Waiting for the person's choice, it gives way to a new conversation.
    let other = core
        .request("setup.start", json!({"flow":"checkup"}))
        .await
        .unwrap();
    assert_eq!(other["step"]["kind"], "done", "{other}");
    // A person who leaves the radio's list ends the conversation.
    let again = core
        .request("setup.start", json!({"flow":"network"}))
        .await
        .unwrap();
    let flow = again["flow_id"].as_str().unwrap().to_owned();
    core.wait("setup.updated", 30, |s| {
        s["flow_id"] == flow.as_str() && s["step"]["kind"] == "choice"
    })
    .await;
    let left = core
        .request(
            "setup.step",
            json!({"flow_id":flow,"input":{"cancel":true}}),
        )
        .await
        .unwrap();
    assert_eq!(
        (&left["step"]["kind"], &left["step"]["title"]),
        (&json!("done"), &json!("Stopped")),
        "{left}"
    );
    let gone = core
        .request("setup.step", json!({"flow_id":flow,"input":{}}))
        .await
        .unwrap_err();
    assert_eq!(gone.code, -32602, "{gone:?}");
}

/// An emulated EmberZNet coordinator started with `args`, and its port.
async fn ember(args: &[&str]) -> (Process, u16) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    command
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (child, port) = ports::listen(&mut command, "zeesm-ezsp-emulator").await;
    (Process(child), port)
}

/// The module on the data folder `data`, started as the core starts it, with hello and a
/// subscription.
async fn started(dir: &Path, data: &Path) -> (Process, Core) {
    let endpoint = endpoint_for(&dir.join("run"), "zigbee");
    let process = module(data, &endpoint);
    let mut core = Core::connect(&endpoint).await;
    core.hello().await;
    core.request("subscribe", json!({})).await.unwrap();
    (process, core)
}

/// Answers the step of conversation `flow` with `input`; gives the next step that is not
/// progress, as the person sees it once the work behind it ends.
async fn concluded(core: &mut Core, flow: &Value, input: Value) -> Value {
    let step = core
        .request("setup.step", json!({"flow_id": flow, "input": input}))
        .await
        .unwrap();
    if step["step"]["kind"] != "progress" {
        return step;
    }
    core.wait("setup.updated", 120, |s| {
        s["flow_id"] == *flow && s["step"]["kind"] != "progress"
    })
    .await
}

/// The network set-up on the emulated EmberZNet coordinator at `port`, set up by hand, up to a
/// new network, on channel 25 the radio measured: gives the conversation and the step that
/// follows the creation.
async fn new_network_on(core: &mut Core, port: u16) -> (Value, Value) {
    let (flow, listed) = converse(core, "network").await;
    assert_eq!(
        listed["step"]["title"], "Choose the Zigbee radio",
        "{listed}"
    );
    let form = answer(core, &flow, json!({"choice": "network"})).await;
    assert_eq!(form["step"]["title"], "The radio's settings", "{form}");
    let protocols = form["step"]["form"]["properties"]["protocol"]["enum"].clone();
    let plan = concluded(
        core,
        &flow,
        json!({"address": "127.0.0.1", "port": port, "protocol": protocols[1]}),
    )
    .await;
    assert_eq!(choices(&plan), ["new", "restore", "settings"], "{plan}");
    // No question of the channel: the radio measures, and the network takes channel 25.
    let after = concluded(core, &flow, json!({"choice": "new"})).await;
    (flow, after)
}

/// The step that says a new network was begun on the radio at `port` and not finished.
fn assert_unfinished(step: &Value, port: u16) {
    assert_eq!(step["step"]["kind"], "choice", "{step}");
    assert_eq!(
        step["step"]["title"], "The new Zigbee network was not finished",
        "{step}"
    );
    assert_eq!(choices(step), ["resume", "fresh", "other"], "{step}");
    let begun = format!(
        "HomeSM began a new Zigbee network on channel 25 on the radio at 127.0.0.1:{port}, and it was not finished: "
    );
    assert!(text(step).starts_with(&begun), "{step}");
    assert!(
        !text(step).contains("did not answer as a Zigbee coordinator"),
        "{step}"
    );
}

/// A creation the radio did not complete (the emulated NCP takes no connection, once, right
/// after it formed the network, so its readback cannot run) is offered to be finished; the
/// module stops and starts again, zeesm keeps the creation, the set-up offers it again, and
/// finishing it on the same radio, with its channel and keys, ends with a running network.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn an_unfinished_creation_is_finished_after_the_module_starts_again() {
    let dir = tempfile::tempdir().unwrap();
    let (_radio, port) = ember(&["--no-network", "--restore-mode", "lost-readback"]).await;
    let data = dir.path().join("data");
    let (process, mut core) = started(dir.path(), &data).await;
    let (_, unfinished) = new_network_on(&mut core, port).await;
    assert_unfinished(&unfinished, port);
    let settings = std::fs::read_to_string(data.join("zeesm.toml")).unwrap();
    assert!(settings.contains("autostart = false"), "{settings}");

    drop(core);
    drop(process);
    let (_process, mut core) = started(dir.path(), &data).await;
    let (flow, again) = converse(&mut core, "network").await;
    assert_unfinished(&again, port);
    let done = concluded(&mut core, &flow, json!({"choice": "resume"})).await;
    assert_eq!(done["step"]["kind"], "done", "{done}");
    assert_eq!(done["step"]["title"], "The Zigbee network is running");
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let listed = networks(&mut core).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["channel"], 25, "{listed:?}");
    let settings = std::fs::read_to_string(data.join("zeesm.toml")).unwrap();
    assert!(!settings.contains("autostart = false"), "{settings}");
    // Nothing is left unfinished: the set-up shows the network.
    let (flow, set_up) = converse(&mut core, "network").await;
    assert_eq!(choices(&set_up), ["add", "reach", "keep"], "{set_up}");
    answer(&mut core, &flow, json!({"choice": "keep"})).await;
}

/// A creation whose readback finds another network key than its plan's (the emulated NCP's
/// first formation reads its key back wrong) is not finished, and finishing it again meets the
/// same key: the set-up says so again. A fresh network on the same radio drops the unfinished
/// one, erases what it left on the radio and makes a new one, which runs.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn an_unfinished_creation_that_fails_again_starts_afresh_on_its_radio() {
    let dir = tempfile::tempdir().unwrap();
    let (_radio, port) = ember(&["--no-network", "--readback-faults", "1"]).await;
    let data = dir.path().join("data");
    let (_process, mut core) = started(dir.path(), &data).await;
    let (flow, unfinished) = new_network_on(&mut core, port).await;
    assert_unfinished(&unfinished, port);
    assert!(
        text(&unfinished)
            .contains("the radio did not finish forming it, or did not confirm its keys"),
        "{unfinished}"
    );
    let again = concluded(&mut core, &flow, json!({"choice": "resume"})).await;
    assert_unfinished(&again, port);
    // Started afresh, the network the creation left is erased and a new one made at once,
    // on the channel the radio measured.
    let done = concluded(&mut core, &flow, json!({"choice": "fresh"})).await;
    assert_eq!(done["step"]["kind"], "done", "{done}");
    assert_eq!(done["step"]["title"], "The Zigbee network is running");
    assert_eq!(
        text(&done),
        "It runs on channel 25, a quiet one here. Open a pairing window to add devices."
    );
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let listed = networks(&mut core).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["channel"], 25, "{listed:?}");
}

/// A creation that was not finished is dropped when the person chooses another radio: the new
/// network is made on the second radio, and the settings name that radio alone.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn an_unfinished_creation_is_dropped_for_another_radio() {
    let dir = tempfile::tempdir().unwrap();
    let (_first, port) = ember(&["--no-network", "--readback-faults", "1"]).await;
    let (_second, other) = ember(&["--no-network"]).await;
    let data = dir.path().join("data");
    let (_process, mut core) = started(dir.path(), &data).await;
    let (flow, unfinished) = new_network_on(&mut core, port).await;
    assert_unfinished(&unfinished, port);
    let listed = concluded(&mut core, &flow, json!({"choice": "other"})).await;
    assert_eq!(
        listed["step"]["title"], "Choose the Zigbee radio",
        "{listed}"
    );
    let form = answer(&mut core, &flow, json!({"choice": "network"})).await;
    let protocols = form["step"]["form"]["properties"]["protocol"]["enum"].clone();
    let plan = concluded(
        &mut core,
        &flow,
        json!({"address": "127.0.0.1", "port": other, "protocol": protocols[1]}),
    )
    .await;
    assert_eq!(choices(&plan), ["new", "restore", "settings"], "{plan}");
    let done = concluded(&mut core, &flow, json!({"choice": "new"})).await;
    assert_eq!(done["step"]["kind"], "done", "{done}");
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let settings = std::fs::read_to_string(data.join("zeesm.toml")).unwrap();
    assert!(
        settings.contains(&format!("tcp:127.0.0.1:{other}")),
        "{settings}"
    );
    assert!(
        !settings.contains(&format!("tcp:127.0.0.1:{port}")),
        "{settings}"
    );
    assert_eq!(networks(&mut core).await.len(), 1);
}

/// A SMLIGHT information page at `address` naming one EFR32 coordinator radio, as an SLZB
/// adapter serves it; the radio is served on the network coordinators' port at that address.
async fn information_page(address: &str) -> (tokio::task::JoinHandle<()>, u16) {
    let listener = tokio::net::TcpListener::bind((address, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let serving = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).await;
            let body = r#"{"Info":{"model":"Test hub","hostname":"test-hub","radios":[{"chip_index":0,"zb_hw":"EFR32MG21","zb_type":0,"zb_version":20240710}]}}"#;
            let response = if request.starts_with(b"GET /ha_info ") {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_owned()
            };
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (serving, port)
}

/// A network coordinator the module found and whose firmware it read (an emulated EmberZNet
/// coordinator behind a SMLIGHT information page) is connected to at once with what answered,
/// without the radio's settings; those settings are offered where the person confirms what
/// the radio runs, filled with what answered. A radio that does not answer (nothing listens
/// at its port) says so, and changing its settings, filled with what was tried, reaches the
/// coordinator, whose network is taken over.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn a_radio_the_search_identified_is_connected_to_without_asking_its_settings() {
    // An address of its own on the loopback network, so that the coordinators' port is free.
    let host = "127.0.0.37";
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    command.stdout(Stdio::null()).stderr(Stdio::inherit());
    let _radio = Process(
        ports::listen_at(&mut command, "zeesm-ezsp-emulator", &format!("{host}:6638")).await,
    );
    let (_page, page) = information_page(host).await;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let (_process, mut core) = started(dir.path(), &data).await;
    let (flow, _) = converse(&mut core, "network").await;
    let asked = answer(&mut core, &flow, json!({"choice": "address"})).await;
    assert_eq!(asked["step"]["kind"], "form", "{asked}");
    let listed = concluded(
        &mut core,
        &flow,
        json!({"address": format!("{host}:{page}")}),
    )
    .await;
    let found = rows(&listed);
    let index = found
        .iter()
        .position(|r| r["radio"]["text"] == "Test hub")
        .unwrap_or_else(|| panic!("the coordinator is not listed: {listed}"));
    assert_eq!(found[index]["found"]["status"], "ok", "{listed}");
    let connecting = core
        .request(
            "setup.step",
            json!({"flow_id": flow, "input": {"choice": format!("found:{index}")}}),
        )
        .await
        .unwrap();
    assert_eq!(
        (&connecting["step"]["kind"], &connecting["step"]["title"]),
        (&json!("progress"), &json!("Connecting to the radio")),
        "{connecting}"
    );
    let plan = core
        .wait("setup.updated", 120, |s| {
            s["flow_id"] == flow && s["step"]["kind"] != "progress"
        })
        .await;
    assert_eq!(
        choices(&plan),
        ["take_over", "new", "restore", "settings"],
        "{plan}"
    );
    let form = answer(&mut core, &flow, json!({"choice": "settings"})).await;
    assert_eq!(form["step"]["title"], "The radio's settings", "{form}");
    let fields = &form["step"]["form"]["properties"];
    assert_eq!(fields["address"]["default"], host, "{form}");
    assert_eq!(fields["port"]["default"], 6638, "{form}");
    assert_eq!(fields["protocol"]["default"], fields["protocol"]["enum"][1]);
    let protocol = fields["protocol"]["enum"][1].clone();

    // Nothing listens at that port.
    let closed = ports::allocate();
    let silent = concluded(
        &mut core,
        &flow,
        json!({"address": "127.0.0.1", "port": closed, "protocol": protocol}),
    )
    .await;
    assert_eq!(silent["step"]["kind"], "choice", "{silent}");
    assert_eq!(
        silent["step"]["title"], "The radio did not answer",
        "{silent}"
    );
    assert!(
        text(&silent).starts_with(&format!(
            "Nothing answered as a Zigbee coordinator at 127.0.0.1:{closed}. Check that the radio is plugged in or switched on"
        )),
        "{silent}"
    );
    assert_eq!(choices(&silent), ["settings", "again", "other"], "{silent}");
    let form = answer(&mut core, &flow, json!({"choice": "settings"})).await;
    let fields = &form["step"]["form"]["properties"];
    assert_eq!(fields["address"]["default"], "127.0.0.1", "{form}");
    assert_eq!(fields["port"]["default"], closed, "{form}");
    let plan = concluded(
        &mut core,
        &flow,
        json!({"address": host, "port": 6638, "protocol": protocol}),
    )
    .await;
    assert_eq!(
        choices(&plan),
        ["take_over", "new", "restore", "settings"],
        "{plan}"
    );
    let done = concluded(&mut core, &flow, json!({"choice": "take_over"})).await;
    assert_eq!(done["step"]["kind"], "done", "{done}");
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    let settings = std::fs::read_to_string(data.join("zeesm.toml")).unwrap();
    assert!(settings.contains(&format!("tcp:{host}:6638")), "{settings}");
}

/// The network as `health` reports it, once the module reports its networks.
async fn network_reported(core: &mut Core) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(network) = networks(core).await.into_iter().next() {
            return network;
        }
        assert!(Instant::now() < deadline, "the module reported no network");
        core.wait("health.changed", 30, |_| true).await;
    }
}

/// The end of operation `op`.
async fn ended(core: &mut Core, op: &str) -> Value {
    core.wait("operation.updated", 60, |o| {
        o["op"] == op && !["queued", "running"].contains(&o["state"].as_str().unwrap_or(""))
    })
    .await
}

/// `operation.start` of a network's control.
fn control(op: &str, kind: &str, network: &str) -> Value {
    json!({"op": op, "kind": kind, "options": {"network": network}, "cause": {"by": "person", "id": "p_test"}})
}

/// The inventory once every device's availability is `availability`.
async fn devices_are(core: &mut Core, availability: &str, devices: usize) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let snapshot = core.request("inventory.snapshot", json!({})).await.unwrap();
        if snapshot["devices"].as_array().is_some_and(|d| {
            d.len() == devices && d.iter().all(|d| d["availability"] == availability)
        }) {
            return snapshot;
        }
        assert!(Instant::now() < deadline, "{snapshot}");
        core.wait("inventory.changed", 30, |_| true).await;
    }
}

/// HomeSM stops, starts and restarts a network: a stopped network's devices are offline with
/// their values unavailable, its commands and a pairing window on it are 1006, and it stays
/// stopped when the module starts again, until HomeSM starts it. A network already as asked
/// ends at once; a restart of a stopped network starts it. A control for a network the module
/// does not have is 1001, and one while another works on the network 1004.
#[tokio::test]
async fn a_network_is_stopped_started_and_restarted_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let (_radio, process, mut core, inventory) = serving(dir.path(), &["--devices", "2"], 2).await;
    let switch = device(&inventory["devices"], "Emulated switch")["device"]
        .as_str()
        .unwrap()
        .to_owned();
    let network = network_reported(&mut core).await;
    assert_eq!(network["control"], true, "{network}");
    assert_eq!(network["state"], "running", "{network}");

    let unknown = core
        .request(
            "operation.start",
            control(
                "op_ctl_0",
                "network_stop",
                "6c1f0d2e-1b9a-4c3e-8f2d-5a7b9c0d1e2f",
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(unknown.code, 1001, "{unknown:?}");

    // While a set-up conversation works (here "Add another Zigbee network" looks for radios,
    // which listens for network coordinators for 1.2 s at least), the network is not stopped:
    // 1004, naming the conversation.
    let (flow, set_up) = converse(&mut core, "network").await;
    assert_eq!(choices(&set_up), ["add", "reach", "keep"], "{set_up}");
    let searching = core
        .request(
            "setup.step",
            json!({"flow_id": flow, "input": {"choice": "add"}}),
        )
        .await
        .unwrap();
    assert_eq!(searching["step"]["kind"], "progress", "{searching}");
    let busy = core
        .request(
            "operation.start",
            control("op_stop_0", "network_stop", NETWORK),
        )
        .await
        .unwrap_err();
    assert_eq!(busy.code, 1004, "{busy:?}");
    assert!(
        busy.message.contains("\"Set up the Zigbee network\""),
        "{busy:?}"
    );
    // The search stopped and the conversation left, the network is stopped.
    core.request(
        "setup.step",
        json!({"flow_id": flow, "input": {"cancel": true}}),
    )
    .await
    .unwrap();
    core.wait("setup.updated", 30, |s| {
        s["flow_id"] == flow && s["step"]["kind"] == "choice"
    })
    .await;
    let left = answer(&mut core, &flow, json!({"cancel": true})).await;
    assert_eq!(left["step"]["kind"], "done", "{left}");
    let accepted = core
        .request(
            "operation.start",
            control("op_stop_1", "network_stop", NETWORK),
        )
        .await
        .unwrap();
    assert_eq!(accepted, json!({"op": "op_stop_1", "accepted": true}));
    let stopped = ended(&mut core, "op_stop_1").await;
    assert_eq!(stopped["state"], "done", "{stopped}");
    assert_eq!(
        stopped["evidence"],
        "The Zigbee network is stopped and stays stopped until it is started; its radio is free."
    );
    let network = network_reported(&mut core).await;
    assert_eq!(network["state"], "stopped", "{network}");
    assert_eq!(network["radios"][0]["state"], "stopped", "{network}");
    assert_eq!(network["control"], true, "{network}");
    // Stopped on request, it does not make the module degraded.
    let health = core.request("health", json!({})).await.unwrap();
    assert_eq!(health["state"], "ok", "{health}");

    // Its devices are offline, their values unavailable; commands and pairing are 1006.
    devices_are(&mut core, "offline", 2).await;
    let values = core.request("values.snapshot", json!({})).await.unwrap();
    let readings = values["readings"].as_array().unwrap();
    assert!(!readings.is_empty(), "{values}");
    assert!(
        readings.iter().all(|r| r["quality"] == "unavailable"),
        "{values}"
    );
    let refused = core
        .request(
            "command",
            json!({"op":"op_on_0","device":switch,"part":"main","capability":"onoff","command":"turn_on",
                "deadline_ms":10000,"cause":{"by":"person","id":"p_test"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, 1006, "{refused:?}");
    let refused = core
        .request(
            "operation.start",
            json!({"op":"op_pair_0","kind":"pairing_window","duration_s":60,"options":{"network":NETWORK}}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, 1006, "{refused:?}");

    // Stopped already: done at once.
    core.request(
        "operation.start",
        control("op_stop_2", "network_stop", NETWORK),
    )
    .await
    .unwrap();
    let again = ended(&mut core, "op_stop_2").await;
    assert_eq!(again["state"], "done", "{again}");
    assert_eq!(again["evidence"], "The Zigbee network was stopped already.");

    // The module stops without a word, as at a power cut, and starts again: the network is
    // stopped from the first report on, and its devices offline.
    drop(core);
    drop(process);
    let data = dir.path().join("data");
    let (process, mut core) = started(dir.path(), &data).await;
    let network = network_reported(&mut core).await;
    assert_eq!(network["state"], "stopped", "{network}");
    devices_are(&mut core, "offline", 2).await;
    let values = core.request("values.snapshot", json!({})).await.unwrap();
    let readings = values["readings"].as_array().unwrap();
    assert!(
        !readings.is_empty() && readings.iter().all(|r| r["quality"] == "unavailable"),
        "{values}"
    );

    // Started, the network runs with its devices, which take commands again.
    core.request(
        "operation.start",
        control("op_start_1", "network_start", NETWORK),
    )
    .await
    .unwrap();
    let running = ended(&mut core, "op_start_1").await;
    assert_eq!(running["state"], "done", "{running}");
    assert_eq!(running["evidence"], "The Zigbee network is running.");
    assert_eq!(network_reported(&mut core).await["state"], "running");
    devices_are(&mut core, "online", 2).await;
    core.request(
        "command",
        json!({"op":"op_on_1","device":switch,"part":"main","capability":"onoff","command":"turn_on",
            "deadline_ms":10000,"cause":{"by":"person","id":"p_test"}}),
    )
    .await
    .unwrap();
    let outcome = ended(&mut core, "op_on_1").await;
    assert_eq!(outcome["state"], "confirmed", "{outcome}");
    // Running already: done at once.
    core.request(
        "operation.start",
        control("op_start_2", "network_start", NETWORK),
    )
    .await
    .unwrap();
    let again = ended(&mut core, "op_start_2").await;
    assert_eq!(again["evidence"], "The Zigbee network runs already.");

    // A restart stops and starts it; a restart of a stopped network starts it.
    core.request(
        "operation.start",
        control("op_restart_1", "network_restart", NETWORK),
    )
    .await
    .unwrap();
    let restarted = ended(&mut core, "op_restart_1").await;
    assert_eq!(restarted["state"], "done", "{restarted}");
    assert_eq!(network_reported(&mut core).await["state"], "running");
    core.request(
        "operation.start",
        control("op_stop_3", "network_stop", NETWORK),
    )
    .await
    .unwrap();
    assert_eq!(ended(&mut core, "op_stop_3").await["state"], "done");
    core.request(
        "operation.start",
        control("op_restart_2", "network_restart", NETWORK),
    )
    .await
    .unwrap();
    let restarted = ended(&mut core, "op_restart_2").await;
    assert_eq!(restarted["state"], "done", "{restarted}");
    assert_eq!(restarted["evidence"], "The Zigbee network is running.");
    devices_are(&mut core, "online", 2).await;

    // Started again, it starts with the module once more.
    drop(core);
    drop(process);
    let (_process, mut core) = started(dir.path(), &data).await;
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    assert_eq!(network_reported(&mut core).await["state"], "running");
}

/// A network zeesm never ran (its radio has not answered since it was set up) has no control:
/// HomeSM's stop is 1002.
#[tokio::test]
async fn a_network_zeesm_never_ran_is_not_stopped_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    // Nothing listens at the radio's port.
    std::fs::write(data.join("zeesm.toml"), emulated(ports::allocate(), &data)).unwrap();
    let (_process, mut core) = started(dir.path(), &data).await;
    let network = network_reported(&mut core).await;
    assert!(network.get("control").is_none(), "{network}");
    let refused = core
        .request(
            "operation.start",
            control("op_stop_1", "network_stop", NETWORK),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, 1002, "{refused:?}");
}

/// A start whose radio does not answer (the emulated EmberZNet coordinator is gone while the
/// network was stopped) fails in plain words, and the network is `failed` with them.
#[cfg(feature = "radio-ezsp")]
#[tokio::test]
async fn a_start_whose_radio_does_not_answer_fails_with_the_network() {
    let dir = tempfile::tempdir().unwrap();
    let (radio, port) = ember(&[]).await;
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("zeesm.toml"), native("ezsp", port, &data)).unwrap();
    let (_process, mut core) = started(dir.path(), &data).await;
    core.wait("health.changed", 60, |h| h["state"] == "ok")
        .await;
    core.request(
        "operation.start",
        control("op_stop_1", "network_stop", NETWORK),
    )
    .await
    .unwrap();
    assert_eq!(ended(&mut core, "op_stop_1").await["state"], "done");
    drop(radio);
    core.request(
        "operation.start",
        control("op_start_1", "network_start", NETWORK),
    )
    .await
    .unwrap();
    let failed = ended(&mut core, "op_start_1").await;
    assert_eq!(failed["state"], "failed", "{failed}");
    let error = failed["error"].as_str().unwrap_or_default().to_owned();
    assert!(
        error.starts_with("The radio did not answer, so the Zigbee network did not start"),
        "{failed}"
    );
    // The module reports the network after the operation's end.
    core.wait("health.changed", 30, |h| {
        h["networks"][0]["detail"] == error
    })
    .await;
    let network = network_reported(&mut core).await;
    assert_eq!(
        (&network["state"], &network["detail"]),
        (&json!("failed"), &json!(error)),
        "{network}"
    );
    let health = core.request("health", json!({})).await.unwrap();
    assert_eq!(health["state"], "failing", "{health}");
}
