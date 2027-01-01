//! Daemon/emulator E2E for explicit network creation on native attach backends. The parent
//! test binary supplies `NETWORK`, `ports`, and `CREATION` (emulator, backend, extra config).
use super::{CREATION, NETWORK, ports};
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
    /// Firmware readback confirms the network key; otherwise only its write is acknowledged.
    pub key_readback: bool,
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
    _radio: Process,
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
        let mut command = Command::new(CREATION.emulator);
        command
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        let name = std::path::Path::new(CREATION.emulator)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let (radio_child, radio) = ports::listen(&mut command, &name).await;
        let radio_process = Process(radio_child);
        std::fs::write(&config, format!("schema_version=1\ndata_dir={:?}\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Creation fixture\"\nbackend=\"{}\"\ntransport=\"tcp:127.0.0.1:{radio}\"\nmode=\"attach\"\nautostart=false\n{}", dir.path().join("data").to_string_lossy(), token_path.to_string_lossy(), CREATION.backend, CREATION.config)).unwrap();
        let mut w = Self {
            dir,
            config,
            daemon: None,
            _radio: radio_process,
            client: reqwest::Client::builder()
                .pool_idle_timeout(Duration::from_secs(1))
                .build()
                .unwrap(),
            url: format!("http://127.0.0.1:{api}"),
            token,
            started: false,
        };
        w.restart("stopped").await;
        w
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
    async fn wait_state(&self, state: &str) {
        for _ in 0..300 {
            if let Ok(r) = self
                .client
                .get(format!("{}/api/v1/networks/{NETWORK}", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && let Ok(body) = r.json::<Value>().await
                && body["state"] == state
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("network did not reach {state}");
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
    fn request(&self, action: &str, arguments: Value, revision: &Value) -> Value {
        json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":"network","id":NETWORK},"action":action,"arguments":arguments,"timeout_ms":20000,"expected_revision":revision})
    }
    async fn post(&self, body: &Value) -> reqwest::Response {
        self.client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(body)
            .send()
            .await
            .unwrap()
    }
    async fn execute(&self, action: &str, arguments: Value) -> Value {
        let revision = self.get(&format!("networks/{NETWORK}")).await["revision"].clone();
        let r = self.post(&self.request(action, arguments, &revision)).await;
        assert_eq!(r.status(), 202, "{}", r.text().await.unwrap());
        let receipt: Value = r.json().await.unwrap();
        for _ in 0..500 {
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
        panic!("{action} did not finish");
    }
    fn creations(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.dir.path().join("data/zeesm.sqlite")).unwrap()
    }
    async fn devices(&self) -> Vec<Value> {
        for _ in 0..300 {
            let r = self.get("resources").await;
            let items = r["items"].as_array().unwrap();
            if !items.is_empty() && items.iter().all(|d| d["availability"] == "online") {
                return items.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("device interview after creation did not finish");
    }
}
fn readback(op: &Value) -> bool {
    op["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "coordinator_formation_readback")
}

#[tokio::test]
async fn native_network_creation_forms_verifies_restarts_and_pairs() {
    let mut w = World::start(&["--blank"]).await;
    let actions = w
        .get(&format!("actions?target_kind=network&target_id={NETWORK}"))
        .await;
    assert!(
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "network.create" && a["available"] == true),
        "{actions}"
    );
    let op = w
        .execute(
            "network.create",
            json!({"channel":20,"pan_id":18542,"extended_pan_id":"0x00a1b2c3d4e5f607"}),
        )
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert!(readback(&op), "{op}");
    assert_eq!(
        op["result"]["security_state_verified"], CREATION.key_readback,
        "{op}"
    );
    let text = op.to_string();
    assert!(!text.contains("network_key") && !text.contains("sha256"));
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["state"], "stopped");
    assert_eq!(network["channel"], 20);
    assert_eq!(network["coordinator_identity"]["pan_id"], 18542);
    assert_eq!(
        network["coordinator_identity"]["extended_pan_id"],
        "0x00a1b2c3d4e5f607"
    );
    let identity = network["coordinator_identity"].clone();
    w.restart("stopped").await;
    assert_eq!(
        w.get(&format!("networks/{NETWORK}")).await["coordinator_identity"],
        identity
    );
    let start = w.execute("network.start", json!({})).await;
    assert_eq!(start["status"], "succeeded", "{start}");
    w.wait_state("ready").await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["channel"], 20);
    assert_eq!(network["capabilities"]["network_create"], true, "{network}");
    let join = w
        .execute("network.permit_join", json!({"seconds":60}))
        .await;
    assert_eq!(join["status"], "succeeded", "{join}");
    w.devices().await;
}

#[tokio::test]
async fn native_network_creation_rejects_an_occupied_coordinator() {
    let w = World::start(&[]).await;
    let op = w.execute("network.create", json!({"channel":20})).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "coordinator_not_blank");
    assert_eq!(
        w.creations()
            .query_row("SELECT count(*) FROM coordinator_creations", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let start = w.execute("network.start", json!({})).await;
    assert_eq!(start["status"], "succeeded", "{start}");
    w.wait_state("ready").await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["channel"], 15);
    assert_eq!(network["coordinator_identity"]["pan_id"], 6754);
}

#[tokio::test]
async fn native_interrupted_creation_retains_plan_and_resumes() {
    let mut w = World::start(&["--blank", "--fail-first-connect"]).await;
    let first = w.execute("network.create", json!({"channel":20})).await;
    assert_eq!(first["status"], "unknown", "{first}");
    assert_eq!(first["error"]["code"], "creation_unresolved", "{first}");
    let creation = first["result"]["creation"].clone();
    assert_eq!(creation["channel"], 20);
    let digest: String = w
        .creations()
        .query_row(
            "SELECT json_extract(metadata,'$.sha256') FROM coordinator_creations",
            [],
            |r| r.get(0),
        )
        .unwrap();
    w.restart("stopped").await;
    let revision = w.get(&format!("networks/{NETWORK}")).await["revision"].clone();
    let refused = w
        .post(&w.request("network.start", json!({}), &revision))
        .await;
    assert_eq!(refused.status(), 409);
    let mismatch = w.execute("network.create", json!({"channel":15})).await;
    assert_eq!(mismatch["status"], "unknown", "{mismatch}");
    assert_eq!(mismatch["error"]["cause"], "creation_plan_changed");
    let resumed = w.execute("network.create", json!({"channel":20})).await;
    assert_eq!(resumed["status"], "succeeded", "{resumed}");
    assert_eq!(
        resumed["result"]["created_operation_id"],
        first["operation_id"]
    );
    let original = w
        .get(&format!(
            "operations/{}",
            first["operation_id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(original["status"], "succeeded", "{original}");
    let db = w.creations();
    assert_eq!(
        db.query_row(
            "SELECT json_extract(metadata,'$.sha256') FROM coordinator_creations",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        digest
    );
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(
        network["coordinator_identity"]["pan_id"],
        creation["pan_id"]
    );
    assert_eq!(
        network["coordinator_identity"]["extended_pan_id"],
        creation["extended_pan_id"]
    );
    let start = w.execute("network.start", json!({})).await;
    assert_eq!(start["status"], "succeeded", "{start}");
    w.wait_state("ready").await;
}

#[tokio::test]
async fn native_network_creation_erases_an_occupied_coordinator_when_asked() {
    let w = World::start(&[]).await;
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
    let body = w.request(
        "network.create",
        json!({"channel":20,"pan_id":4660,"erase_existing":true}),
        &revision,
    );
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
    assert!(readback(&op), "{op}");
    let start = w.execute("network.start", json!({})).await;
    assert_eq!(start["status"], "succeeded", "{start}");
    w.wait_state("ready").await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["channel"], 20);
    assert_eq!(network["coordinator_identity"]["pan_id"], 4660);
}
