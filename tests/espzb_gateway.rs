#![cfg(feature = "radio-espzb")]
use serde_json::{Value, json};
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};
use uuid::Uuid;
#[path = "support/ports.rs"]
mod ports;
const NETWORK: &str = "529332ed-c8a7-4583-a39e-8b8a8c332289";
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct World {
    _directory: tempfile::TempDir,
    _server: Process,
    daemon: Option<Process>,
    config: std::path::PathBuf,
    client: reqwest::Client,
    token: String,
    url: String,
    control: String,
    /// The daemon has started once; only a first start may move to a fresh API port.
    started: bool,
}
impl World {
    async fn start() -> Self {
        Self::with_mode(false, true).await
    }
    async fn with_mode(blank: bool, autostart: bool) -> Self {
        Self::with_options(blank, autostart, false).await
    }
    /// `touchlink` places the simulator's Touchlink light on channel 20 (protocol 1.2
    /// simulators; earlier ones ignore it).
    async fn with_options(blank: bool, autostart: bool, touchlink: bool) -> Self {
        let extras = if touchlink { "touchlink" } else { "plain" };
        Self::with_fixture(blank, autostart, extras, None).await
    }
    /// `extras`: `plain`, `touchlink`, `ota` (the relay is also an OTA Upgrade client that
    /// writes the image it received to `ota_received`), or `reply-flood` (an Identify command
    /// makes the sensor check in and send 100 temperature reports, 20.00 to 20.99 °C, while it
    /// never acknowledges the Check-in Response), or `silent-reboot` (the NCP starts waiting
    /// for a host, and a reboot leaves the host's connection open and dead, as a chip with its
    /// own Ethernet does).
    async fn with_fixture(
        blank: bool,
        autostart: bool,
        extras: &str,
        ota_received: Option<&std::path::Path>,
    ) -> Self {
        assert!(
            std::env::var_os("ESPZB_REFERENCE").is_some(),
            "Set ESPZB_REFERENCE to the pinned external NCP repository"
        );
        let directory = tempfile::tempdir().unwrap();
        let radio = ports::allocate();
        let api = ports::allocate();
        let control = ports::allocate();
        let ready = directory.path().join("ready");
        let state = directory.path().join("ncp");
        std::fs::create_dir(&state).unwrap();
        let server = Process(
            Command::new("node")
                .arg("tests/fixtures/espzb-server.mjs")
                .args([radio.to_string(), control.to_string()])
                .arg(&ready)
                .arg(&state)
                .arg(if blank { "blank" } else { "formed" })
                .arg(extras)
                .args(ota_received)
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        );
        for _ in 0..200 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            ready.exists(),
            "independent ESPZB simulator did not become ready"
        );
        let token = hex::encode(rand::random::<[u8; 32]>());
        let token_file = directory.path().join("token");
        std::fs::write(&token_file, &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let config = directory.path().join("zeesm.toml");
        std::fs::write(&config,format!("data_dir={:?}\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"ESPZB simulator\"\nbackend=\"espzb\"\ntransport=\"tcp:127.0.0.1:{radio}\"\nmode=\"attach\"\nautostart={autostart}\n",directory.path().join("data"),token_file)).unwrap();
        let mut w = Self {
            _directory: directory,
            _server: server,
            daemon: None,
            config,
            client: reqwest::Client::builder()
                // The daemon closes idle keep-alive connections after 5 s; reusing one
                // at that boundary fails the request, so the test client drops them first.
                .pool_idle_timeout(std::time::Duration::from_secs(1))
                .build()
                .unwrap(),
            token,
            url: format!("http://127.0.0.1:{api}"),
            control: format!("http://127.0.0.1:{control}"),
            started: false,
        };
        w.restart().await;
        w
    }
    async fn restart(&mut self) {
        let state = if zeesm::config::Config::load(&self.config).unwrap().networks[0].autostart {
            "ready"
        } else {
            "stopped"
        };
        self.restart_state(state).await;
    }
    async fn restart_state(&mut self, state: &str) {
        self.daemon.take();
        let child = ports::world_daemon(
            &self.config,
            self._directory.path(),
            &mut self.url,
            &mut self.started,
            None,
        )
        .await;
        self.daemon = Some(Process(child));
        self.wait_state(state).await;
    }
    async fn ready(&self) {
        self.wait_state("ready").await;
    }
    async fn wait_state(&self, state: &str) {
        for _ in 0..300 {
            if let Ok(response) = self
                .client
                .get(format!("{}/api/v1/networks/{NETWORK}", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && let Ok(body) = response.json::<Value>().await
                && body["state"] == state
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("ESPZB network not ready");
    }
    async fn get(&self, path: &str) -> Value {
        let r = self
            .client
            .get(format!("{}/api/v1/{path}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        r.json().await.unwrap()
    }
    async fn execute(&self, kind: &str, id: &str, action: &str, arguments: Value) -> Value {
        let mut body = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":kind,"id":id},"action":action,"arguments":arguments,"timeout_ms":10000});
        if kind == "network" {
            body["expected_revision"] =
                self.get(&format!("networks/{id}")).await["revision"].clone();
        }
        if kind == "service" && action == "configuration.network.set" {
            body["expected_revision"] = self.get("configuration").await["revision"].clone();
        }
        let r = self
            .client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 202, "{}", r.text().await.unwrap());
        let receipt: Value = r.json().await.unwrap();
        for _ in 0..300 {
            let op = self
                .get(&format!(
                    "operations/{}",
                    receipt["operation_id"].as_str().unwrap()
                ))
                .await;
            if !matches!(op["status"].as_str(), Some("queued" | "running")) {
                return op;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("ESPZB command timeout");
    }
    async fn ctl(&self, path: &str, value: Value) {
        assert!(
            self.client
                .post(format!("{}{path}", self.control))
                .json(&value)
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
    }
    /// Cue a simulated device to join once the simulator reports it off the network, for at most
    /// ten seconds: a device acknowledges a leave request before it leaves, and the simulator
    /// takes a join cue for a device still on the network as a join and carries out the pending
    /// leave after it. The cue is repeated until the simulator reports the join (`ok`), for at
    /// most ten seconds, as a real device tries again while the network cannot take it.
    async fn join(&self, device: &str) {
        let mut gone = false;
        for _ in 0..200 {
            let state: Value = self
                .client
                .get(format!("{}/state", self.control))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if state["devices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["name"] == device && d["joined"] == false)
            {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(gone, "the simulated {device} never left the network");
        for _ in 0..50 {
            let response = self
                .client
                .post(format!("{}/devices/{device}/join", self.control))
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            assert!(response.status().is_success());
            if response.json::<Value>().await.unwrap()["ok"] == true {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!("the simulator never let {device} join");
    }
    async fn devices(&self) -> Vec<Value> {
        for _ in 0..300 {
            let r = self.get("resources").await;
            if r["items"].as_array().unwrap().len() == 2
                && r["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|d| d["availability"] == "online")
            {
                return r["items"].as_array().unwrap().clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("ESPZB device interview timeout");
    }
}
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_independent_simulator_interview_control_reports_topology_and_reconnect() {
    let mut w = World::start().await;
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60})
        )
        .await["status"],
        "succeeded"
    );
    let devices = w.devices().await;
    let plug = devices
        .iter()
        .find(|r| r["model"] == "BASICZBR3")
        .expect("interviewed relay");
    let component = plug["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cap| cap["id"] == "zeesm.switch")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let op = w
        .execute("component", component, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let scan = w
        .execute("network", NETWORK, "network.map.scan", json!({}))
        .await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    let sensor = devices
        .iter()
        .find(|r| r["model"] == "TH01")
        .expect("interviewed sensor");
    let temperature = sensor["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "temperature")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let binding = w.execute("network", NETWORK, "binding.set", json!({"source":temperature,"cluster":1026,"destination":{"kind":"network","id":NETWORK}})).await;
    // The pinned independent simulator accepts Bind_req, but its generic
    // Mgmt_Bind_rsp always returns an empty table. Keep zeesm's readback gate:
    // the operation must remain unconfirmed even though reports can arrive.
    assert_eq!(binding["status"], "failed", "{binding}");
    assert_eq!(binding["error"]["code"], "unconfirmed", "{binding}");
    assert_eq!(binding["result"]["present"], false, "{binding}");
    w.ctl(
        "/devices/sensor/attribute",
        json!({"cluster":1026,"attr":0,"value":2345}),
    )
    .await;
    let mut reported = false;
    for _ in 0..100 {
        let state = w
            .get(&format!(
                "resources/{}/state",
                sensor["id"].as_str().unwrap()
            ))
            .await;
        reported = state["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["observation"]["value"] == 23.45);
        if reported {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(reported, "temperature report missing");
    for fault in ["dropResponses", "corruptFrames", "corruptIncoming"] {
        w.ctl("/ncp/faults", json!({fault:1})).await;
        let retry = w
            .execute("component", component, "switch.set", json!({"on":false}))
            .await;
        assert_eq!(retry["status"], "succeeded", "{fault}: {retry}");
    }
    w.ctl("/ncp/reboot", json!({"factoryReset":false})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    w.ready().await;
    w.devices().await;
    let op = w
        .execute("component", component, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    w.restart().await;
    assert_eq!(
        w.devices()
            .await
            .iter()
            .map(|d| d["id"].clone())
            .collect::<Vec<_>>(),
        devices.iter().map(|d| d["id"].clone()).collect::<Vec<_>>()
    );
    let op = w
        .execute("component", component, "switch.set", json!({"on":false}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
}

/// A support recording on an APS backend keeps the frames exchanged with the device, with
/// their application profile, and the readings the relay's profile interprets.
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_support_recording_keeps_the_device_frames() {
    let w = World::start().await;
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60})
        )
        .await["status"],
        "succeeded"
    );
    let devices = w.devices().await;
    let plug = devices
        .iter()
        .find(|r| r["model"] == "BASICZBR3")
        .expect("interviewed relay");
    let id = plug["id"].as_str().unwrap();
    let component = plug["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cap| cap["id"] == "zeesm.switch")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let started = w
        .execute("resource", id, "device.support.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let op = w
        .execute("component", component, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let mut recording = Value::Null;
    for _ in 0..100 {
        recording = w.get(&format!("resources/{id}/support")).await;
        let records = recording["records"].as_array().unwrap();
        if records
            .iter()
            .any(|r| r["kind"] == "frame" && r["direction"] == "in" && r["cluster"] == 6)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let frames = recording["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "frame")
        .collect::<Vec<_>>();
    // The On command went out as a cluster-specific frame; the relay answered on On/Off.
    assert!(
        frames.iter().any(|f| f["direction"] == "out"
            && f["cluster"] == 6
            && f["frame_type"] == 1
            && f["command"] == 1
            && f["profile"] == 260),
        "{recording}"
    );
    assert!(
        frames
            .iter()
            .any(|f| f["direction"] == "in" && f["cluster"] == 6 && f["profile"] == 260),
        "{recording}"
    );
    // ZDO payloads carry IEEE addresses and are withheld.
    assert!(
        frames
            .iter()
            .filter(|f| f["profile"] == 0)
            .all(|f| f["redacted"] == true && f["payload_hex"] == ""),
        "{recording}"
    );
    assert!(
        recording["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "operation" && r["action"] == "switch.set"),
        "{recording}"
    );
}
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_network_creation_forms_verifies_restarts_and_pairs() {
    let mut w = World::with_mode(true, false).await;
    let op = w
        .execute(
            "network",
            NETWORK,
            "network.create",
            json!({"channel":20,"pan_id":18542}),
        )
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert!(
        op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "coordinator_formation_readback")
    );
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["state"], "stopped");
    assert_eq!(network["channel"], 20);
    assert_eq!(network["coordinator_identity"]["pan_id"], 18542);
    let identity = network["coordinator_identity"].clone();
    w.restart().await;
    assert_eq!(
        w.get(&format!("networks/{NETWORK}")).await["coordinator_identity"],
        identity
    );
    assert_eq!(
        w.execute("network", NETWORK, "network.start", json!({}))
            .await["status"],
        "succeeded"
    );
    w.ready().await;
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60})
        )
        .await["status"],
        "succeeded"
    );
    w.devices().await;
}
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_network_creation_rejects_an_occupied_coordinator_without_a_plan() {
    let mut w = World::with_mode(false, false).await;
    w.daemon.take();
    let old = rusqlite::Connection::open(w._directory.path().join("data/zeesm.sqlite")).unwrap();
    old.execute_batch(
        "DROP TABLE coordinator_creations; PRAGMA user_version=8; PRAGMA wal_checkpoint(TRUNCATE)",
    )
    .unwrap();
    w.restart().await;
    assert_eq!(
        old.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        16
    );
    let op = w
        .execute("network", NETWORK, "network.create", json!({"channel":20}))
        .await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "coordinator_not_blank");
    let db = rusqlite::Connection::open(w._directory.path().join("data/zeesm.sqlite")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM coordinator_creations", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        w.execute("network", NETWORK, "network.start", json!({}))
            .await["status"],
        "succeeded"
    );
    w.ready().await;
    assert_eq!(w.get(&format!("networks/{NETWORK}")).await["channel"], 15);
}

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_erases_an_occupied_coordinator_when_asked_and_creates() {
    let w = World::with_mode(false, false).await;
    let post = async |path: &str, body: &Value| {
        w.client
            .post(format!("{}/api/v1/{path}", w.url))
            .bearer_auth(&w.token)
            .json(body)
            .send()
            .await
            .unwrap()
    };
    let revision = w.get(&format!("networks/{NETWORK}")).await["revision"].clone();
    let body = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":"network","id":NETWORK},
        "action":"network.create","arguments":{"channel":20,"pan_id":4660,"erase_existing":true},"timeout_ms":15000,"expected_revision":revision});
    let admitted = post("operations", &body).await;
    assert_eq!(admitted.status(), 202, "{}", admitted.text().await.unwrap());
    let receipt: Value = admitted.json().await.unwrap();
    let op = loop {
        let op = w
            .get(&format!(
                "operations/{}",
                receipt["operation_id"].as_str().unwrap()
            ))
            .await;
        if !matches!(op["status"].as_str(), Some("queued" | "running")) {
            break op;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(
        w.execute("network", NETWORK, "network.start", json!({}))
            .await["status"],
        "succeeded"
    );
    w.ready().await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["channel"], 20);
    assert_eq!(network["coordinator_identity"]["pan_id"], 4660);
}

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_attach_takes_over_the_coordinators_network_and_reset_starts_it_over() {
    let w = World::with_mode(false, false).await;
    let checked = w
        .execute(
            "network",
            NETWORK,
            "network.attach",
            json!({"check_only":true}),
        )
        .await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    assert_eq!(checked["result"]["adopted"], false);
    assert!(
        w.get(&format!("networks/{NETWORK}")).await["coordinator_identity"].is_null(),
        "a check takes nothing over"
    );
    let attached = w
        .execute("network", NETWORK, "network.attach", json!({}))
        .await;
    assert_eq!(attached["status"], "succeeded", "{attached}");
    let held = attached["result"]["network"].clone();
    assert_eq!(held, checked["result"]["network"]);
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["coordinator_identity"]["pan_id"], held["pan_id"]);
    assert_eq!(
        network["coordinator_identity"]["extended_pan_id"],
        held["extended_pan_id"]
    );
    assert_eq!(network["channel"], held["channel"]);
    // The driver's own attach finds the identity attach recorded.
    assert_eq!(
        w.execute("network", NETWORK, "network.start", json!({}))
            .await["status"],
        "succeeded"
    );
    w.ready().await;
    assert_eq!(
        w.execute("network", NETWORK, "network.stop", json!({}))
            .await["status"],
        "succeeded"
    );
    w.wait_state("stopped").await;
    let reset = w
        .execute("network", NETWORK, "network.reset", json!({}))
        .await;
    assert_eq!(reset["status"], "succeeded", "{reset}");
    assert_eq!(reset["result"]["radio_erased"], true, "{reset}");
    let fresh = w.get(&format!("networks/{NETWORK}")).await;
    assert_ne!(
        fresh["coordinator_identity"]["extended_pan_id"],
        held["extended_pan_id"]
    );
    assert_eq!(fresh["channel"], held["channel"]);
    assert_eq!(
        w.execute("network", NETWORK, "network.start", json!({}))
            .await["status"],
        "succeeded"
    );
    w.ready().await;
}

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_creation_interruption_retains_plan_and_reconciles_after_restart() {
    let mut w = World::with_mode(true, false).await;
    let n = w.get(&format!("networks/{NETWORK}")).await;
    let request = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":"network","id":NETWORK},"action":"network.create","arguments":{"channel":20},"timeout_ms":10000,"expected_revision":n["revision"]});
    let r = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    let receipt: Value = r.json().await.unwrap();
    let mut forming = false;
    for _ in 0..200 {
        let state: Value = w
            .client
            .get(format!("{}/state", w.control))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let db = rusqlite::Connection::open(w._directory.path().join("data/zeesm.sqlite")).unwrap();
        let saved = db
            .query_row("SELECT count(*) FROM coordinator_creations", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap();
        if saved == 1 && state["ncp"]["state"] == "JOINING" {
            forming = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(forming, "coordinator did not enter formation");
    w.daemon.take();
    let db = rusqlite::Connection::open(w._directory.path().join("data/zeesm.sqlite")).unwrap();
    let digest: String = db
        .query_row(
            "SELECT json_extract(metadata,'$.sha256') FROM coordinator_creations",
            [],
            |r| r.get(0),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1900)).await;
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.networks[0].autostart = true;
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart_state("stopped").await;
    assert_eq!(
        w.get(&format!("networks/{NETWORK}")).await["autostart"],
        true
    );
    let original = w
        .get(&format!(
            "operations/{}",
            receipt["operation_id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(original["status"], "unknown");
    assert_eq!(original["result"]["creation"]["channel"], 20);
    let start = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":"network","id":NETWORK},"action":"network.start","arguments":{},"timeout_ms":10000,"expected_revision":n["revision"]});
    let r = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&start)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    let mismatch = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(mismatch["status"], "unknown");
    assert_eq!(mismatch["error"]["cause"], "creation_plan_changed");
    let resumed = w
        .execute("network", NETWORK, "network.create", json!({"channel":20}))
        .await;
    assert_eq!(resumed["status"], "succeeded", "{resumed}");
    assert_eq!(
        w.get(&format!(
            "operations/{}",
            receipt["operation_id"].as_str().unwrap()
        ))
        .await["status"],
        "succeeded"
    );
    assert_eq!(
        db.query_row(
            "SELECT json_extract(metadata,'$.sha256') FROM coordinator_creations",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        digest
    );
    assert!(
        db.query_row(
            "SELECT json_extract(metadata,'$.completed') FROM coordinator_creations",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap()
    );
    assert_eq!(
        w.execute("network", NETWORK, "network.start", json!({}))
            .await["status"],
        "succeeded"
    );
    w.ready().await;
}
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_creation_storage_failure_prevents_formation_and_tampering_fails_closed() {
    let mut w = World::with_mode(true, false).await;
    let db = rusqlite::Connection::open(w._directory.path().join("data/zeesm.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER reject_creation BEFORE INSERT ON coordinator_creations BEGIN SELECT RAISE(FAIL,'injected persistence failure'); END").unwrap();
    let result = w
        .execute("network", NETWORK, "network.create", json!({"channel":20}))
        .await;
    assert_eq!(result["status"], "failed");
    let state: Value = w
        .client
        .get(format!("{}/state", w.control))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["ncp"]["state"], "OFFLINE");
    assert_eq!(
        db.query_row("SELECT count(*) FROM coordinator_creations", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    db.execute_batch("DROP TRIGGER reject_creation").unwrap();
    assert_eq!(
        w.execute("network", NETWORK, "network.create", json!({"channel":20}))
            .await["status"],
        "succeeded"
    );
    w.daemon.take();
    db.execute(
        "UPDATE coordinator_creations SET body=cast('{}' AS BLOB)",
        [],
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["serve", "--config"])
        .arg(&w.config)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("formation record identity or digest mismatch")
    );
}

#[cfg(feature = "mqtt")]
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_creation_mqtt_uses_shared_receipt_and_duplicate_transaction() {
    use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
    let mut w = World::with_mode(true, false).await;
    let port = ports::allocate();
    let _broker = Process(
        Command::new("mosquitto")
            .args(["-p", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    for attempt in 0..100 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            break;
        }
        assert!(attempt < 99, "broker did not listen");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut options = MqttOptions::new(
        format!("creation-test-{}", Uuid::new_v4()),
        "127.0.0.1",
        port,
    );
    options.set_keep_alive(Duration::from_secs(5));
    let (client, mut events) = AsyncClient::new(options, 8);
    let (sender, mut receive) = tokio::sync::mpsc::channel(8);
    let pump = tokio::spawn(async move {
        while let Ok(event) = events.poll().await {
            if let Event::Incoming(Packet::Publish(p)) = event {
                let _ = sender.send(p).await;
            }
        }
    });
    let base = format!("zeesm/{NETWORK}");
    client
        .subscribe(
            format!("{base}/bridge/response/network/create"),
            QoS::AtLeastOnce,
        )
        .await
        .unwrap();
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.mqtt.enabled = true;
    config.mqtt.broker = format!("127.0.0.1:{port}");
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let payload = json!({"channel":20,"transaction":"form-once"}).to_string();
    let mut responses = vec![];
    for _ in 0..2 {
        client
            .publish(
                format!("{base}/bridge/request/network/create"),
                QoS::AtLeastOnce,
                false,
                payload.clone(),
            )
            .await
            .unwrap();
        let value = tokio::time::timeout(Duration::from_secs(10), receive.recv())
            .await
            .unwrap()
            .unwrap();
        let response: Value = serde_json::from_slice(&value.payload).unwrap();
        assert_eq!(response["status"], "ok", "{response}");
        responses.push(response);
    }
    assert_eq!(responses[0], responses[1]);
    let all = w.get("operations").await;
    let ops = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["action"] == "network.create")
        .collect::<Vec<_>>();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["status"], "succeeded");
    assert_eq!(w.get(&format!("networks/{NETWORK}")).await["channel"], 20);
    pump.abort();
}

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_creation_revocation_during_configuration_prevents_formation() {
    let mut w = World::with_mode(true, false).await;
    let token = hex::encode(rand::random::<[u8; 32]>());
    let path = w._directory.path().join("creator.token");
    std::fs::write(&path, &token).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = std::fs::read_to_string(&w.config).unwrap();
    config.push_str(&format!("\n[[api.credentials]]\nprincipal=\"creator\"\ntoken_file={:?}\nscopes=[\"read\",\"network.manage\"]\n",path.to_string_lossy()));
    std::fs::write(&w.config, config).unwrap();
    w.restart().await;
    w.ctl("/ncp/faults", json!({"responseDelayMs":100})).await;
    let n = w.get(&format!("networks/{NETWORK}")).await;
    let request = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":"network","id":NETWORK},"action":"network.create","arguments":{"channel":20},"timeout_ms":10000,"expected_revision":n["revision"]});
    let r = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&token)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    let receipt: Value = r.json().await.unwrap();
    let db = rusqlite::Connection::open(w._directory.path().join("data/zeesm.sqlite")).unwrap();
    let mut persisted = false;
    for _ in 0..300 {
        if db
            .query_row("SELECT count(*) FROM coordinator_creations", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
            == 1
        {
            persisted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(persisted);
    let r=w.client.post(format!("{}/api/v1/credentials/creator/revoke",w.url)).bearer_auth(&w.token).json(&json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339()})).send().await.unwrap();
    assert_eq!(r.status(), 202);
    let mut status = String::new();
    for _ in 0..200 {
        let o = w
            .get(&format!(
                "operations/{}",
                receipt["operation_id"].as_str().unwrap()
            ))
            .await;
        status = o["status"].as_str().unwrap().into();
        if status == "unknown" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(status, "unknown");
    let state: Value = w
        .client
        .get(format!("{}/state", w.control))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["ncp"]["state"], "OFFLINE");
    w.ctl("/ncp/faults", json!({"responseDelayMs":0})).await;
    assert_eq!(
        w.execute("network", NETWORK, "network.create", json!({"channel":20}))
            .await["status"],
        "succeeded"
    );
}

#[cfg(feature = "mcp")]
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_creation_mcp_discovers_executes_and_retains_the_same_request() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
    async fn rpc(
        input: &mut tokio::process::ChildStdin,
        output: &mut Lines<BufReader<tokio::process::ChildStdout>>,
        message: Value,
    ) -> Value {
        input
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let line = output.next_line().await.unwrap().unwrap();
                let value: Value = serde_json::from_str(&line).unwrap();
                if value["id"] == message["id"] {
                    return value;
                }
            }
        })
        .await
        .unwrap()
    }
    let w = World::with_mode(true, false).await;
    let mut process = tokio::process::Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args([
            "mcp",
            "--stdio",
            "--allow-control",
            "--api",
            &w.url,
            "--token-file",
        ])
        .arg(w._directory.path().join("token"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = process.stdin.take().unwrap();
    let mut output = BufReader::new(process.stdout.take().unwrap()).lines();
    let initialized=rpc(&mut input,&mut output,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"formation-test","version":"1"}}})).await;
    assert!(initialized.get("error").is_none());
    input
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    let found=rpc(&mut input,&mut output,json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"available_actions","arguments":{"target_kind":"network","target_id":NETWORK}}})).await;
    assert!(
        found["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "network.create" && a["available"] == true)
    );
    let n = w.get(&format!("networks/{NETWORK}")).await;
    let request = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":"network","id":NETWORK},"action":"network.create","arguments":{"channel":20},"timeout_ms":10000,"expected_revision":n["revision"]});
    let mut receipts = vec![];
    for id in [3, 4] {
        let r=rpc(&mut input,&mut output,json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"execute","arguments":{"request":request}}})).await;
        assert_ne!(r["result"]["isError"], true, "{r}");
        receipts.push(r["result"]["structuredContent"]["operation_id"].clone());
    }
    assert_eq!(receipts[0], receipts[1]);
    let mut status = String::new();
    for _ in 0..200 {
        let op = w
            .get(&format!("operations/{}", receipts[0].as_str().unwrap()))
            .await;
        status = op["status"].as_str().unwrap().into();
        if !matches!(status.as_str(), "queued" | "running") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(status, "succeeded");
    process.kill().await.unwrap();
    process.wait().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_independent_transmit_power_policy_reads_back_clamps_and_survives_restart() {
    let mut w = World::start().await;
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60})
        )
        .await["status"],
        "succeeded"
    );
    assert_eq!(w.devices().await.len(), 2);
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0})
        )
        .await["status"],
        "succeeded"
    );
    let path = format!("networks/{NETWORK}");
    assert_eq!(w.get(&path).await["capabilities"]["transmit_power_dbm"], 10);
    // Without a requested power the NCP keeps its own: Stop's checkpoint capture reboots it, so
    // that is its default of 10 dBm again.
    for (requested, observed) in [(Some(-12), -12), (Some(30), 20), (None, 10)] {
        assert_eq!(
            w.execute("network", NETWORK, "network.stop", json!({}))
                .await["status"],
            "succeeded"
        );
        let mut config = zeesm::config::Config::load(&w.config).unwrap();
        config.networks[0].transmit_power_dbm = requested;
        let op = w
            .execute(
                "service",
                "daemon",
                "configuration.network.set",
                json!({"network":config.networks[0]}),
            )
            .await;
        assert_eq!(op["status"], "succeeded", "{op}");
        let op = w
            .execute("network", NETWORK, "network.start", json!({}))
            .await;
        assert_eq!(op["status"], "succeeded", "{op}");
        let n = w.get(&path).await;
        assert_eq!(n["transmit_power_dbm"], json!(requested));
        assert_eq!(n["capabilities"]["transmit_power_dbm"], observed);
        w.restart().await;
        assert_eq!(
            w.get(&path).await["capabilities"]["transmit_power_dbm"],
            observed
        );
    }
    assert_eq!(w.devices().await.len(), 2);
}

/// An NCP with its own Ethernet reboots without closing the host's connection. Stop's
/// checkpoint capture and the start inspection of an NCP waiting for a host each confirm their
/// reboot on a new connection.
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_confirms_a_reboot_that_leaves_the_connection_open() {
    let w = World::with_fixture(false, true, "silent-reboot", None).await;
    let boots = || async {
        let state: Value = w
            .client
            .get(format!("{}/state", w.control))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        state["boots"].as_u64().unwrap()
    };
    let started = boots().await;
    let op = w
        .execute("network", NETWORK, "network.stop", json!({}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(boots().await, started + 1, "Stop rebooted the NCP once");
    // The NCP waits for a host: the start inspection starts its stack to read the network, then
    // reboots it before the start.
    let op = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    w.ready().await;
    assert_eq!(
        boots().await,
        started + 2,
        "the inspection rebooted the NCP"
    );
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60})
        )
        .await["status"],
        "succeeded"
    );
    assert_eq!(w.devices().await.len(), 2);
}

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_channel_change_uses_the_ncp_extension_and_reads_the_channel_back() {
    let mut w = World::start().await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(
        network["capabilities"]["channel_management"], true,
        "{network}"
    );
    let channel = network["channel"].as_u64().unwrap();
    let target = if channel == 25 { 20 } else { 25 };
    let body = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":"network","id":NETWORK},"action":"network.channel.set","arguments":{"channel":target},"timeout_ms":15000,"expected_revision":network["revision"]});
    let receipt: Value = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut op = Value::Null;
    for _ in 0..400 {
        op = w
            .get(&format!(
                "operations/{}",
                receipt["operation_id"].as_str().unwrap()
            ))
            .await;
        if !matches!(op["status"].as_str(), Some("queued" | "running")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["channel"], target);
    assert_eq!(
        w.get(&format!("networks/{NETWORK}")).await["channel"],
        target
    );
    w.restart().await;
    assert_eq!(
        w.get(&format!("networks/{NETWORK}")).await["channel"],
        target
    );
}

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_pairs_through_a_chosen_router_with_the_coordinator_closed() {
    let w = World::start().await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["capabilities"]["permit_join_scope"], "network");
    assert_eq!(network["capabilities"]["permit_join_via_router"], true);
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let devices = w.devices().await;
    let plug = devices
        .iter()
        .find(|r| r["model"] == "BASICZBR3")
        .expect("interviewed relay")
        .clone();
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    // The sensor leaves; with only the plug open, it joins again through the plug.
    w.ctl("/devices/sensor/leave", json!({"rejoin":false}))
        .await;
    let through = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60,"via":plug["id"]}),
        )
        .await;
    assert_eq!(through["status"], "succeeded", "{through}");
    assert_eq!(through["result"]["scope"], "router");
    assert_eq!(through["result"]["via"], plug["id"]);
    for _ in 0..200 {
        let state: Value = w
            .client
            .get(format!("{}/state", w.control))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let device = |name: &str| {
            state["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["name"] == name)
                .cloned()
                .unwrap_or_default()
        };
        let (relay, sensor) = (device("plug"), device("sensor"));
        if sensor["joined"] == true && sensor["parent"] == relay["short"] {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the sensor did not join through the chosen router");
}

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_hands_an_install_code_to_the_ncp_before_pairing() {
    let w = World::start().await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    let support = json!({"short_codes":true,"link_keys":false});
    assert_eq!(network["capabilities"]["install_codes"], support);
    let label = "Z:00124B00AABBCCDD$I:83FED3407A939723A5C639B26916D505C3B5";
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60,"install_code":{"code":label}}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let named = json!({"ieee":"0x00124b00aabbccdd"});
    assert_eq!(open["result"]["install_code"], named);
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
}

#[path = "support/espzb_lifecycle.rs"]
mod lifecycle_tests;
#[path = "support/espzb_touchlink.rs"]
mod touchlink_tests;

/// Independently built Zigbee OTA file for the launcher's OTA client (manufacturer 0x1234,
/// image type 0x5678).
fn ota_image(version: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = 0x0BEE_F11Eu32.to_le_bytes().to_vec();
    out.extend(0x0100u16.to_le_bytes());
    out.extend(56u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend(0x1234u16.to_le_bytes());
    out.extend(0x5678u16.to_le_bytes());
    out.extend(version.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend([0u8; 32]);
    out.extend((56 + 6 + payload.len() as u32).to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    out
}

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_ota_reply_path_transfers_the_image_and_confirms_the_version() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let w = World::with_fixture(false, true, "ota", Some(&received)).await;
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60})
        )
        .await["status"],
        "succeeded"
    );
    let devices = w.devices().await;
    let relay = devices
        .iter()
        .find(|r| r["model"] == "BASICZBR3")
        .expect("interviewed relay");
    let id = relay["id"].as_str().unwrap();
    let bytes = ota_image(0x0100_0007, &(0..150u8).collect::<Vec<_>>());
    let staged = w
        .client
        .post(format!("{}/api/v1/artifacts", w.url))
        .bearer_auth(&w.token)
        .header("content-type", "application/octet-stream")
        .header("x-zeesm-artifact-kind", "ota")
        .header("x-zeesm-artifact-length", bytes.len())
        .header(
            "x-zeesm-artifact-sha256",
            hex::encode(Sha256::digest(&bytes)),
        )
        .body(bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(staged.status(), 201);
    let artifact = staged.json::<Value>().await.unwrap()["artifact_id"].clone();
    let body = json!({"request_id":Uuid::new_v4(),
        "admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
        "target":{"kind":"resource","id":id},"action":"device.ota.update",
        "arguments":{"artifact_id":artifact},"timeout_ms":30000,
        "expected_revision":w.get(&format!("resources/{id}")).await["revision"]});
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let operation = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut op = Value::Null;
    for _ in 0..600 {
        op = w.get(&format!("operations/{operation}")).await;
        if !matches!(op["status"].as_str(), Some("queued" | "running")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Image Notify, the relay's query, its block requests and Upgrade End all crossed the
    // ESPZB framing; the relay restarted with the new version.
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["file_version"], 0x0100_0007);
    assert_eq!(op["result"]["previous_file_version"], 0x0100_0000);
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
}

/// `GET /api/v1/logs` with `query`, waiting while the request budget refills.
async fn logs(w: &World, query: &str) -> Value {
    for _ in 0..50 {
        let response = w
            .client
            .get(format!("{}/api/v1/logs{query}", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap();
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        assert_eq!(response.status(), 200, "{query}");
        return response.json().await.unwrap();
    }
    panic!("{query}: the log request budget did not refill");
}
fn log_seq(value: &Value) -> u64 {
    value.as_str().unwrap().parse().unwrap()
}
/// Messages of the warning and error lines logged after line `after`, oldest first.
async fn warnings_after(w: &World, mut after: u64) -> Vec<String> {
    let mut lines = vec![];
    for _ in 0..8 {
        let page = logs(w, &format!("?after={after}&level=warn&limit=250")).await;
        lines.extend(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["message"].as_str().unwrap().to_owned()),
        );
        after = log_seq(&page["next_after"]);
        if page["more"] != true {
            return lines;
        }
    }
    panic!("more warning pages than the log ring holds");
}

/// A sleepy sensor checks in and then sends 100 temperature reports, and it never acknowledges
/// the gateway's Check-in Response: the simulator confirms that reply with APS NO_ACK after the
/// last report. The observer keeps reading while the reply waits, so every report becomes an
/// observation, the failed reply is logged once and the coordinator link stays up.
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_unacknowledged_reply_during_a_report_flood_keeps_the_link_and_every_report() {
    let w = World::with_fixture(false, true, "reply-flood", None).await;
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60})
        )
        .await["status"],
        "succeeded"
    );
    let devices = w.devices().await;
    let plug = devices
        .iter()
        .find(|r| r["model"] == "BASICZBR3")
        .expect("interviewed relay");
    let switch = plug["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cap| cap["id"] == "zeesm.switch")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let sensor = devices
        .iter()
        .find(|r| r["model"] == "TH01")
        .expect("interviewed sensor");
    let id = sensor["id"].as_str().unwrap();
    let ieee = sensor["external_ids"]["ieee"].as_str().unwrap();
    let temperature = sensor["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "temperature")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let path = format!("{temperature}/temperature");
    let observation = |state: Value| {
        state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == path.as_str())
            .map(|v| v["observation"].clone())
            .unwrap_or(Value::Null)
    };
    // The interview reads the simulator's 21.50 °C; from then on only reports change it.
    let mut before = Value::Null;
    for _ in 0..200 {
        before = observation(w.get(&format!("resources/{id}/state")).await);
        if before["value"] == 21.5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(before["value"], 21.5, "{before}");
    // Observation revisions are decimal strings.
    let revision_of =
        |observation: &Value| -> u64 { observation["revision"].as_str().unwrap().parse().unwrap() };
    let revision = revision_of(&before);
    let cursor = log_seq(&logs(&w, "?limit=1").await["next_after"]);
    // Identify starts the sensor's check-in and its 100 reports.
    let identify = w
        .execute("resource", id, "device.identify", json!({}))
        .await;
    assert_eq!(identify["status"], "succeeded", "{identify}");
    // Each report raises the observation revision by exactly one; the last reads 20.99 °C.
    let mut after = Value::Null;
    for _ in 0..600 {
        after = observation(w.get(&format!("resources/{id}/state")).await);
        if revision_of(&after) >= revision + 100 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(revision_of(&after), revision + 100, "{after}");
    assert_eq!(after["value"], 20.99, "{after}");
    // The reply's failure is logged when its delivery attempt ends.
    let failed = |line: &String| {
        line.contains("device reply not delivered")
            && line.split_whitespace().any(|t| t == "failed=1")
            && line.contains(ieee)
    };
    let mut warnings = vec![];
    for _ in 0..100 {
        warnings = warnings_after(&w, cursor).await;
        if warnings.iter().any(failed) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(warnings.iter().any(failed), "{warnings:?}");
    assert_eq!(
        w.get(&format!("networks/{NETWORK}")).await["state"],
        "ready"
    );
    // The link that carried the failed reply still carries commands, and it never ended.
    let op = w
        .execute("component", switch, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let warnings = warnings_after(&w, cursor).await;
    assert!(
        !warnings
            .iter()
            .any(|l| l.contains("connection unavailable")),
        "{warnings:?}"
    );
}

const BACKUP: parameter_backup::Spec = parameter_backup::Spec {
    backend: "espzb",
    radio: parameter_backup::Radio::Espzb,
    ieee: "7cdfa1fffe5a31c0",
    other_ieee: "7cdfa1fffe5a31aa",
};
#[path = "support/parameter_backup.rs"]
mod parameter_backup;
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_stop_checkpoint_restores_a_replaced_coordinator() {
    parameter_backup::stop_checkpoint_restores_a_replaced_coordinator().await;
}
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_radio_with_another_address_takes_the_network_only_when_named() {
    parameter_backup::another_address_takes_the_network_only_when_named().await;
}
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_open_export_imports_onto_a_blank_espzb_radio() {
    parameter_backup::open_export_imports_onto_a_blank_radio_of_the_same_type().await;
}
#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE pinned independent simulator"]
async fn espzb_retry_after_a_failed_readback_starts_above_the_counters_it_used() {
    parameter_backup::failed_readback_retry_starts_above_the_counters_it_used().await;
}
