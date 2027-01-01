//! Daemon/emulator E2E for taking over the network a coordinator holds (`network.attach`) and
//! starting a network over (`network.reset`) on native attach backends. The parent test binary
//! supplies `NETWORK`, `ports` and `TAKEOVER` (emulator, backend, configuration and the
//! emulator arguments of each radio state).
use super::{NETWORK, TAKEOVER, ports};
use serde_json::{Value, json};
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};
use uuid::Uuid;
pub struct Spec {
    pub emulator: &'static str,
    pub backend: &'static str,
    pub config: &'static str,
    /// Emulator arguments of a radio that runs its own network as coordinator.
    pub occupied: &'static [&'static str],
    /// Emulator arguments of a factory-new radio.
    pub blank: &'static [&'static str],
    /// Emulator arguments of a radio that runs another network than `occupied`.
    pub other: &'static [&'static str],
    /// Stop keeps a private coordinator snapshot of the fixture radio, which a reset deletes.
    pub checkpoints: bool,
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct World {
    dir: tempfile::TempDir,
    config: std::path::PathBuf,
    daemon: Option<Process>,
    radio: Option<Process>,
    radio_port: u16,
    client: reqwest::Client,
    url: String,
    token: String,
    /// The daemon has started once; only a first start may move to a fresh API port.
    started: bool,
}
impl World {
    async fn start(args: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let api = ports::allocate();
        let token = hex::encode(rand::random::<[u8; 32]>());
        let token_path = dir.path().join("token");
        std::fs::write(&token_path, &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let config = dir.path().join("zeesm.toml");
        let mut w = Self {
            dir,
            config,
            daemon: None,
            radio: None,
            radio_port: 0,
            client: reqwest::Client::builder()
                .pool_idle_timeout(Duration::from_secs(1))
                .build()
                .unwrap(),
            url: format!("http://127.0.0.1:{api}"),
            token,
            started: false,
        };
        w.start_radio(args).await;
        std::fs::write(&w.config, format!("schema_version=1\ndata_dir={:?}\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Takeover fixture\"\nbackend=\"{}\"\ntransport=\"tcp:127.0.0.1:{}\"\nmode=\"attach\"\nautostart=false\n{}", w.dir.path().join("data").to_string_lossy(), token_path.to_string_lossy(), TAKEOVER.backend, w.radio_port, TAKEOVER.config)).unwrap();
        w.restart("stopped").await;
        w
    }
    /// Start the emulator; a replacement keeps the address the network is configured with.
    async fn start_radio(&mut self, args: &[&str]) {
        self.radio.take();
        let mut command = Command::new(TAKEOVER.emulator);
        command
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        let name = std::path::Path::new(TAKEOVER.emulator)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if self.radio_port == 0 {
            let (child, port) = ports::listen(&mut command, &name).await;
            self.radio_port = port;
            self.radio = Some(Process(child));
            return;
        }
        let ready = self.dir.path().join("radio.ready");
        let _ = std::fs::remove_file(&ready);
        command
            .args(["--listen", &format!("127.0.0.1:{}", self.radio_port)])
            .arg("--ready-file")
            .arg(&ready);
        self.radio = Some(Process(command.spawn().unwrap()));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !ready.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{name} did not listen again within 20 s"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn restart(&mut self, state: &str) {
        self.daemon.take();
        let child = ports::world_daemon(
            &self.config,
            self.dir.path(),
            &mut self.url,
            &mut self.started,
            None,
        )
        .await;
        self.daemon = Some(Process(child));
        self.wait_state(state).await;
    }
    async fn wait_state(&self, state: &str) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let network = self.network().await;
            if network["state"] == state {
                return network;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "network did not reach {state}: {network}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    async fn get(&self, path: &str) -> Value {
        let r = self
            .client
            .get(format!("{}/api/v1/{path}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{path}");
        r.json().await.unwrap()
    }
    async fn network(&self) -> Value {
        self.get(&format!("networks/{NETWORK}")).await
    }
    /// The network's action definitions by name, as discovery lists them.
    async fn action(&self, name: &str) -> Value {
        let actions = self
            .get(&format!("actions?target_kind=network&target_id={NETWORK}"))
            .await;
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == name)
            .unwrap_or_else(|| panic!("{name} is not listed: {actions}"))
            .clone()
    }
    async fn post(&self, action: &str, arguments: Value) -> reqwest::Response {
        let revision = self.network().await["revision"].clone();
        self.client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":"network","id":NETWORK},"action":action,"arguments":arguments,"timeout_ms":60000,"expected_revision":revision}))
            .send()
            .await
            .unwrap()
    }
    /// Submit an action on the network and wait for its outcome.
    async fn execute(&self, action: &str, arguments: Value) -> Value {
        let r = self.post(action, arguments).await;
        assert_eq!(r.status(), 202, "{}", r.text().await.unwrap());
        let receipt: Value = r.json().await.unwrap();
        let id = receipt["operation_id"].as_str().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(70);
        loop {
            let op = self.get(&format!("operations/{id}")).await;
            if !matches!(op["status"].as_str(), Some("queued" | "running")) {
                return op;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{action} did not finish: {op}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    /// The admission refusal of an action: its status and error code.
    async fn refused(&self, action: &str, arguments: Value) -> (u16, Value) {
        let r = self.post(action, arguments).await;
        let status = r.status().as_u16();
        let body: Value = r.json().await.unwrap();
        (status, body["code"].clone())
    }
    /// Private coordinator snapshots the gateway keeps for the network.
    fn checkpoints(&self) -> i64 {
        rusqlite::Connection::open(self.dir.path().join("data/zeesm.sqlite"))
            .unwrap()
            .query_row(
                "SELECT count(*) FROM coordinator_checkpoints WHERE network=?1",
                [NETWORK],
                |r| r.get(0),
            )
            .unwrap()
    }
}
fn evidence(op: &Value) -> Vec<String> {
    op["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn native_attach_takes_over_the_coordinators_network_and_reset_starts_it_over() {
    let w = World::start(TAKEOVER.occupied).await;
    let attach = w.action("network.attach").await;
    assert_eq!(attach["available"], true, "{attach}");
    assert_eq!(attach["dangerous"], false, "{attach}");
    let reset = w.action("network.reset").await;
    assert_eq!(reset["available"], false, "{reset}");
    assert_eq!(reset["unavailable_reason"], "identity_required", "{reset}");
    assert_eq!(reset["dangerous"], true, "{reset}");

    // A check reads the coordinator and changes nothing.
    let checked = w
        .execute("network.attach", json!({"check_only":true}))
        .await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    assert_eq!(checked["result"]["adopted"], false, "{checked}");
    let held = checked["result"]["network"].clone();
    let channel = held["channel"].as_u64().unwrap();
    assert!((11..=26).contains(&channel), "{checked}");
    assert_eq!(evidence(&checked), ["coordinator_identity_readback"]);
    assert!(w.network().await["coordinator_identity"].is_null());

    let attached = w.execute("network.attach", json!({})).await;
    assert_eq!(attached["status"], "succeeded", "{attached}");
    assert_eq!(attached["result"]["adopted"], true, "{attached}");
    assert_eq!(attached["result"]["network"], held, "{attached}");
    assert_eq!(
        evidence(&attached),
        ["coordinator_identity_readback", "durable_local_commit"]
    );
    let network = w.network().await;
    let identity = json!({"coordinator_ieee":attached["result"]["coordinator_ieee"],
        "extended_pan_id":held["extended_pan_id"],"pan_id":held["pan_id"]});
    assert_eq!(network["coordinator_identity"], identity, "{network}");
    assert_eq!(network["channel"], channel);
    assert_eq!(network["firmware"], attached["result"]["firmware"]);
    assert_eq!(
        w.refused("network.attach", json!({})).await,
        (409, json!("network_already_owned"))
    );

    // The driver's own attach finds the identity attach recorded.
    let start = w.execute("network.start", json!({})).await;
    assert_eq!(start["status"], "succeeded", "{start}");
    let ready = w.wait_state("ready").await;
    assert!(ready["diagnostic"].is_null(), "{ready}");
    assert_eq!(ready["coordinator_identity"], identity);
    assert_eq!(
        w.refused("network.reset", json!({})).await,
        (409, json!("network_stop_required"))
    );
    let stop = w.execute("network.stop", json!({})).await;
    assert_eq!(stop["status"], "succeeded", "{stop}");
    w.wait_state("stopped").await;
    let devices = w.get("resources").await["items"].as_array().unwrap().len();
    if TAKEOVER.checkpoints {
        let saved = tokio::time::Instant::now() + Duration::from_secs(30);
        while w.checkpoints() == 0 {
            assert!(
                tokio::time::Instant::now() < saved,
                "Stop kept no coordinator snapshot"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    let reset = w.execute("network.reset", json!({})).await;
    assert_eq!(reset["status"], "succeeded", "{reset}");
    assert_eq!(reset["result"]["radio_erased"], true, "{reset}");
    assert_eq!(reset["result"]["private_snapshots_deleted"], true);
    assert_eq!(reset["result"]["devices_to_pair_again"], devices);
    assert!(evidence(&reset).contains(&"coordinator_formation_readback".to_owned()));
    let fresh = w.network().await;
    let created = &fresh["coordinator_identity"];
    assert_eq!(created["coordinator_ieee"], identity["coordinator_ieee"]);
    assert_ne!(
        created["extended_pan_id"], identity["extended_pan_id"],
        "{fresh}"
    );
    assert_eq!(fresh["channel"], channel, "the reset keeps the channel");
    assert!(fresh["security"].is_null(), "{fresh}");
    assert_eq!(w.checkpoints(), 0);
    for device in w.get("resources").await["items"].as_array().unwrap() {
        assert!(device["left_at"].is_string(), "{device}");
    }
    // The coordinator runs the fresh network.
    let start = w.execute("network.start", json!({})).await;
    assert_eq!(start["status"], "succeeded", "{start}");
    let ready = w.wait_state("ready").await;
    assert_eq!(&ready["coordinator_identity"], created);
}

#[tokio::test]
async fn native_attach_reports_a_blank_coordinator_and_takes_nothing() {
    let w = World::start(TAKEOVER.blank).await;
    let checked = w
        .execute("network.attach", json!({"check_only":true}))
        .await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    assert!(checked["result"]["network"].is_null(), "{checked}");
    assert_eq!(checked["result"]["adopted"], false);
    let attached = w.execute("network.attach", json!({})).await;
    assert_eq!(attached["status"], "failed", "{attached}");
    assert_eq!(attached["error"]["code"], "coordinator_blank");
    assert!(w.network().await["coordinator_identity"].is_null());
    assert_eq!(
        w.refused("network.reset", json!({})).await,
        (409, json!("identity_required"))
    );
}

#[tokio::test]
async fn native_reset_never_erases_another_network() {
    let mut w = World::start(TAKEOVER.occupied).await;
    let attached = w.execute("network.attach", json!({})).await;
    assert_eq!(attached["status"], "succeeded", "{attached}");
    let identity = w.network().await["coordinator_identity"].clone();
    // A radio running another network takes the coordinator's place.
    w.start_radio(TAKEOVER.other).await;
    let reset = w.execute("network.reset", json!({})).await;
    assert_eq!(reset["status"], "failed", "{reset}");
    assert_eq!(reset["error"]["code"], "coordinator_identity_mismatch");
    assert_eq!(w.network().await["coordinator_identity"], identity);
    // The other network is still on the radio: Start finds it rather than a blank radio.
    let start = w.post("network.start", json!({})).await;
    assert_eq!(start.status(), 202, "{}", start.text().await.unwrap());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let network = w.network().await;
        if network["diagnostic"] == "identity_mismatch" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Start did not report the other network: {network}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
