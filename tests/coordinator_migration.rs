//! Moving networks between radio types and importing coordinator backups other applications
//! wrote, against the Z-Stack, EmberZNet and RCP emulators. Each radio's state is read back
//! independently of the daemon through the backends' own capture.
#![cfg(all(feature = "radio-znp", feature = "radio-ezsp", feature = "radio-zhs"))]
use chrono::{Duration, Utc};
use reqwest::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    process::{Child, Command, Stdio},
    time::{Duration as Wait, Instant},
};
use tempfile::TempDir;
use uuid::Uuid;
use zeesm::{coordinator_backup::Backup, model::CoordinatorIdentity};

#[path = "support/ports.rs"]
mod ports;

const NETWORK: &str = "4b7e2c9d-1a3f-4e5b-8c6d-7f0a1b2c3d4e";
const FIRST: &str = "5c8f3dae-2b40-4f6c-9d7e-801b2c3d4e5f";
const SECOND: &str = "6d904ebf-3c51-4072-ae8f-912c3d4e5f60";
/// A second network for the exchanges of two networks' radios.
const NETWORK_B: &str = "7ea15fc0-4d62-4183-bf90-a23d4e5f6071";

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
/// One emulated radio: its process, driver and port.
struct Radio {
    _process: Process,
    backend: &'static str,
    port: u16,
}
impl Radio {
    fn config(&self) -> zeesm::config::NetworkConfig {
        serde_json::from_value(json!({"id":NETWORK,"name":"radio","backend":self.backend,"transport":format!("tcp:127.0.0.1:{}",self.port),"mode":"attach"})).unwrap()
    }
}
async fn started(mut command: Command, name: &str, backend: &'static str) -> Radio {
    command.stdout(Stdio::null()).stderr(Stdio::inherit());
    let (child, port) = ports::listen(&mut command, name).await;
    Radio {
        _process: Process(child),
        backend,
        port,
    }
}
/// A Z-Stack 3.x.0 coordinator modelled down to its NV memory: `blank`, or `occupied` by
/// another network.
async fn znp(mode: &str, extra: &[&str]) -> Radio {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-znp-emulator"));
    command.args(["--formation", mode]).args(extra);
    started(command, "zeesm-znp-emulator", "znp").await
}
/// A Z-Stack coordinator running a network with an interviewable device.
async fn znp_running() -> Radio {
    znp_running_with(&[]).await
}
async fn znp_running_with(extra: &[&str]) -> Radio {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-znp-emulator"));
    command.args(extra);
    started(command, "zeesm-znp-emulator", "znp").await
}
/// A radio co-processor whose peers (`devices`, comma-separated kinds) keep their state in
/// `directory/peers`, at another address than the Z-Stack emulator's own device.
async fn rcp_with(directory: &std::path::Path, devices: &str, extra: &[&str]) -> Radio {
    let state = directory.join("peers");
    std::fs::create_dir_all(&state).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-rcp-emulator"));
    command
        .args(["--devices", devices, "--seed", "7"])
        .args(["--hwaddr", "00:12:4b:00:00:00:0c:01"])
        .args(extra)
        .arg("--state-dir")
        .arg(&state);
    started(command, "zeesm-rcp-emulator", "zhs").await
}
async fn ember(extra: &[&str]) -> Radio {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
    command.arg("--fragment").args(extra);
    started(command, "zeesm-ezsp-emulator", "ember").await
}
async fn rcp(directory: &std::path::Path) -> Radio {
    let state = directory.join("peers");
    std::fs::create_dir_all(&state).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-rcp-emulator"));
    command
        .args(["--devices", "light", "--seed", "7", "--state-dir"])
        .arg(&state);
    started(command, "zeesm-rcp-emulator", "zhs").await
}
/// A blank deCONZ radio with the emulator's other address.
#[cfg(feature = "radio-deconz")]
async fn deconz_blank() -> Radio {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-deconz-emulator"));
    command.args(["--blank", "--ieee", "00124b00000000aa"]);
    started(command, "zeesm-deconz-emulator", "deconz").await
}
fn deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + Wait::from_secs(60)
}

/// The device a network waits for before it stops.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Device {
    /// None: the network stops once it is ready.
    None,
    /// The radio's emulated device joins by itself.
    Joins,
    /// The radio's emulated device joins only while the network permits joining (the host
    /// stack's RCP emulator).
    JoinsWhenPermitted,
}

struct World {
    dir: TempDir,
    daemon: Option<Process>,
    config: std::path::PathBuf,
    started: bool,
    client: Client,
    url: String,
    token: String,
}
impl World {
    /// The daemon with two registered radios; the network uses the first.
    async fn start(dir: TempDir, first: &Radio, second: &Radio) -> Self {
        Self::start_networks(dir, first, second, false).await
    }
    /// With `both`, a second network (`NETWORK_B`) uses the second radio.
    async fn start_networks(dir: TempDir, first: &Radio, second: &Radio, both: bool) -> Self {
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
        let radio = |id: &str, name: &str, r: &Radio| {
            format!(
                "[[coordinators]]\nid=\"{id}\"\nname=\"{name}\"\nbackend=\"{}\"\ntransport=\"tcp:127.0.0.1:{}\"\n",
                r.backend, r.port
            )
        };
        std::fs::write(
            &config,
            format!(
                "schema_version=1\ndata_dir={:?}\n[backup]\nautomatic_refresh=false\n[device_setup]\nenabled=false\n[host_stack]\nenabled=true\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n{}{}[[networks]]\nid=\"{NETWORK}\"\nname=\"Moving network\"\ncoordinator_id=\"{FIRST}\"\nmode=\"attach\"\nautostart=false\n{}",
                dir.path().join("data").to_string_lossy(),
                token_path.to_string_lossy(),
                radio(FIRST, "First radio", first),
                radio(SECOND, "Second radio", second),
                if both {
                    format!("[[networks]]\nid=\"{NETWORK_B}\"\nname=\"Other network\"\ncoordinator_id=\"{SECOND}\"\nmode=\"attach\"\nautostart=false\n")
                } else {
                    String::new()
                },
            ),
        )
        .unwrap();
        let mut url = format!("http://127.0.0.1:{api}");
        let mut started = false;
        let daemon = ports::world_daemon(&config, dir.path(), &mut url, &mut started, None).await;
        let w = Self {
            dir,
            daemon: Some(Process(daemon)),
            config,
            started,
            client: Client::builder()
                .pool_idle_timeout(Wait::from_secs(1))
                .build()
                .unwrap(),
            url,
            token,
        };
        w.until("stopped", |n| n["state"] == "stopped").await;
        w
    }
    /// Stops the daemon, changes its configuration file with `edit` and starts it again.
    async fn restart_with(&mut self, edit: impl FnOnce(String) -> String) {
        self.daemon = None;
        let text = std::fs::read_to_string(&self.config).unwrap();
        std::fs::write(&self.config, edit(text)).unwrap();
        self.restart().await;
    }
    /// Stops the daemon and starts it again with the saved settings.
    async fn restart(&mut self) {
        self.restart_env(&[]).await;
    }
    /// [`World::restart`] with environment variables for the daemon, such as debug-build hooks.
    async fn restart_env(&mut self, environment: &[(&str, &str)]) {
        self.daemon = None;
        let daemon = ports::world_daemon_with(
            &self.config,
            self.dir.path(),
            &mut self.url,
            &mut self.started,
            None,
            environment,
        )
        .await;
        self.daemon = Some(Process(daemon));
    }
    async fn get(&self, path: &str) -> Value {
        for _ in 0..100 {
            if let Ok(r) = self
                .client
                .get(format!("{}{path}", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && r.status() == 200
            {
                return r.json().await.unwrap();
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("GET {path} failed");
    }
    async fn network(&self) -> Value {
        self.get(&format!("/api/v1/networks/{NETWORK}")).await
    }
    async fn until(&self, what: &str, check: impl Fn(&Value) -> bool) -> Value {
        let started = Instant::now();
        loop {
            let n = self.network().await;
            if check(&n) {
                return n;
            }
            assert!(
                started.elapsed() < Wait::from_secs(60),
                "{what} not reached: {n}"
            );
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
    }
    /// Submits an operation and waits for its outcome; a refusal at admission is returned
    /// as is.
    async fn run(&self, target: Value, action: &str, arguments: Value, revision: bool) -> Value {
        self.run_within(target, action, arguments, revision, 90000)
            .await
    }
    async fn run_within(
        &self,
        target: Value,
        action: &str,
        arguments: Value,
        revision: bool,
        timeout_ms: u64,
    ) -> Value {
        for _ in 0..100 {
            let mut body = json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),
                "target":target,"action":action,"arguments":arguments,"timeout_ms":timeout_ms});
            if revision {
                let id = target["id"].as_str().unwrap();
                body["expected_revision"] =
                    self.get(&format!("/api/v1/networks/{id}")).await["revision"].clone();
            }
            let response = self
                .client
                .post(format!("{}/api/v1/operations", self.url))
                .bearer_auth(&self.token)
                .json(&body)
                .send()
                .await
                .unwrap();
            let status = response.status().as_u16();
            let value: Value = response.json().await.unwrap_or_default();
            if status == 202 {
                let id = value["operation_id"].as_str().unwrap().to_owned();
                for _ in 0..1200 {
                    let op = self.get(&format!("/api/v1/operations/{id}")).await;
                    if !matches!(op["status"].as_str(), Some("queued" | "running")) {
                        self.conforms("Operation", &op).await;
                        return op;
                    }
                    tokio::time::sleep(Wait::from_millis(100)).await;
                }
                panic!("{action} did not finish");
            }
            if matches!(
                value["code"].as_str(),
                Some("management_busy" | "resource_limit")
            ) {
                tokio::time::sleep(Wait::from_millis(200)).await;
                continue;
            }
            self.conforms("Error", &value).await;
            return value;
        }
        panic!("{action} was not admitted");
    }
    /// Recovery, move and import results and errors follow the schemas the daemon publishes.
    async fn conforms(&self, name: &str, value: &Value) {
        let document = self.get("/api/v1/schema").await;
        let root = json!({"$ref":format!("#/components/schemas/{name}"),"components":document["components"]});
        let validator = jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&root)
            .unwrap();
        let errors = validator
            .iter_errors(value)
            .map(|e| format!("{e} at {}", e.instance_path()))
            .collect::<Vec<_>>();
        assert!(
            errors.is_empty(),
            "{name} does not match its schema: {errors:?}
{value}"
        );
    }
    async fn network_action(&self, action: &str, arguments: Value) -> Value {
        self.action_on(NETWORK, action, arguments).await
    }
    async fn action_on(&self, network: &str, action: &str, arguments: Value) -> Value {
        self.run(
            json!({"kind":"network","id":network}),
            action,
            arguments,
            true,
        )
        .await
    }
    /// Assigns the network to the second radio in the settings.
    async fn move_to_second(&self) {
        self.save(|settings| settings["networks"][0]["coordinator_id"] = json!(SECOND))
            .await;
    }
    /// Saves the network and radio settings after `edit` changed them.
    async fn save(&self, edit: impl FnOnce(&mut Value)) {
        let current = self.get("/api/v1/configuration").await;
        let config: zeesm::config::Config =
            toml::from_str(current["document"].as_str().unwrap()).unwrap();
        let mut settings = json!({"networks":config.networks,"coordinators":config.coordinators});
        edit(&mut settings);
        let mut body = json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),
            "target":{"kind":"service","id":"daemon"},"action":"configuration.networks.set",
            "arguments":{"settings":settings},"timeout_ms":30000});
        body["expected_revision"] = current["revision"].clone();
        let response = self
            .client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let receipt: Value = response.json().await.unwrap();
        assert_eq!(status, 202, "{receipt}");
        let id = receipt["operation_id"].as_str().unwrap().to_owned();
        for _ in 0..300 {
            let op = self.get(&format!("/api/v1/operations/{id}")).await;
            if !matches!(op["status"].as_str(), Some("queued" | "running")) {
                assert_eq!(op["status"], "succeeded", "{op}");
                return;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("settings were not saved");
    }
    /// Uploads a file as a backup import and returns its artifact ID.
    async fn upload(&self, bytes: &[u8]) -> String {
        let response = self
            .client
            .post(format!("{}/api/v1/artifacts", self.url))
            .bearer_auth(&self.token)
            .header("content-type", "application/octet-stream")
            .header("x-zeesm-artifact-kind", "backup_import")
            .header("x-zeesm-artifact-length", bytes.len())
            .header(
                "x-zeesm-artifact-sha256",
                hex::encode(Sha256::digest(bytes)),
            )
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
        response.json::<Value>().await.unwrap()["artifact_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    async fn resources(&self) -> Vec<Value> {
        self.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .clone()
    }
    /// Creates the network on its first radio, starts it until a device joined and stops it,
    /// which saves its checkpoint.
    async fn create_run_and_stop(&self) -> CoordinatorIdentity {
        self.create_run_and_stop_with(Device::None).await
    }
    /// As above; unless `device` is `Device::None`, the network runs until the radio's device
    /// has a record.
    async fn create_run_and_stop_with(&self, device: Device) -> CoordinatorIdentity {
        let created = self
            .network_action("network.create", json!({"channel":20}))
            .await;
        assert_eq!(created["status"], "succeeded", "{created}");
        let started = self.network_action("network.start", json!({})).await;
        assert_eq!(started["status"], "succeeded", "{started}");
        let ready = self.until("ready", |n| n["state"] == "ready").await;
        if device == Device::JoinsWhenPermitted {
            let permitted = self
                .network_action("network.permit_join", json!({"seconds":60}))
                .await;
            assert_eq!(permitted["status"], "succeeded", "{permitted}");
        }
        if device != Device::None {
            let started = Instant::now();
            while self.resources().await.is_empty() {
                assert!(started.elapsed() < Wait::from_secs(60), "no device joined");
                tokio::time::sleep(Wait::from_millis(200)).await;
            }
        }
        let stopped = self.network_action("network.stop", json!({})).await;
        assert_eq!(stopped["status"], "succeeded", "{stopped}");
        assert_eq!(
            stopped["result"]["checkpoint_refresh"], "saved",
            "{stopped}"
        );
        serde_json::from_value(ready["coordinator_identity"].clone()).unwrap()
    }
    /// The network's saved checkpoint, as the store holds it.
    fn checkpoint(&self) -> (Value, Vec<u8>) {
        let db = rusqlite::Connection::open(self.dir.path().join("data/zeesm.sqlite")).unwrap();
        db.query_row(
            "SELECT metadata, body FROM coordinator_checkpoints WHERE slot=0",
            [],
            |r| {
                Ok((
                    serde_json::from_str(&r.get::<_, String>(0)?).unwrap(),
                    r.get(1)?,
                ))
            },
        )
        .unwrap()
    }
}
fn key_of(backup: &Backup, ieee: &zeesm::coordinator_backup::Hex<8>) -> [u8; 16] {
    *backup
        .devices
        .iter()
        .find(|d| d.ieee_address == *ieee)
        .and_then(|d| d.link_key.as_ref())
        .unwrap()
        .key
        .bytes()
}

/// An EmberZNet network moves onto a Z-Stack radio: the move is refused until the request
/// names both firmware identities and the radio, the radio then takes the network's address,
/// keys and devices with counters at the measured bound, and the network starts there.
#[tokio::test]
async fn an_emberznet_network_moves_onto_a_zstack_radio_with_its_address_and_keys() {
    let dir = tempfile::tempdir().unwrap();
    let source = ember(&["--no-network"]).await;
    let destination = znp("blank", &[]).await;
    let w = World::start(dir, &source, &destination).await;
    let identity = w.create_run_and_stop_with(Device::Joins).await;
    let (metadata, body) = w.checkpoint();
    assert_eq!(metadata["restorable"], true, "{metadata}");
    let native = zeesm::backup_native_ember::Native::read(&mut body.as_slice()).unwrap();
    let bound = native.extra.counter_bound.unwrap();
    let devices = w.resources().await;
    w.move_to_second().await;

    // Start finds a radio without a network; the last backup restores after a review.
    let start = w.network_action("network.start", json!({})).await;
    assert_ne!(start["status"], "succeeded", "{start}");
    let n = w
        .until("blank radio", |n| !n["blank_radio"].is_null())
        .await;
    assert_eq!(
        n["blank_radio"]["checkpoint"],
        json!({"available":true,"confirmation":"radio_type_changed"}),
        "{n}"
    );
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    assert_eq!(review["from_driver"], "ember");
    assert_eq!(review["to_driver"], "znp");
    assert_eq!(review["coordinator_ieee"], identity.coordinator_ieee);
    assert_eq!(review["address_written"], true);
    let radio = review["radio"].as_str().unwrap().to_owned();
    assert_ne!(radio, identity.coordinator_ieee);
    // Naming the firmware without the radio is not enough.
    let half = w
        .network_action(
            "network.recover",
            json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]}}),
        )
        .await;
    assert_eq!(half["error"]["code"], "radio_changed", "{half}");
    let moved = w
        .network_action(
            "network.recover",
            json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]},"adopt_radio":radio}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(moved["result"]["address_written"], true, "{moved}");
    assert_eq!(moved["result"]["radio_move"]["to_driver"], "znp", "{moved}");

    // The Z-Stack radio holds the network under the coordinator's address.
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&destination.config(), &identity, deadline())
            .await
            .unwrap();
    assert_eq!(after.identity(), identity);
    assert!(
        after
            .network_key
            .key
            .same(&native.coordinator.network_key.key)
    );
    assert!(after.network_key.frame_counter >= bound.network);
    for device in native
        .coordinator
        .devices
        .iter()
        .filter(|d| d.link_key.is_some())
    {
        assert_eq!(
            key_of(&after, &device.ieee_address),
            key_of(&native.coordinator, &device.ieee_address)
        );
        let written = after
            .devices
            .iter()
            .find(|d| d.ieee_address == device.ieee_address)
            .and_then(|d| d.link_key.as_ref())
            .unwrap();
        assert!(written.tx_counter >= bound.aps);
    }
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
    assert_eq!(ready["coordinator_id"], SECOND);
    // The device records stay the same; the Z-Stack radio's own fixture device may add one.
    assert!(!devices.is_empty());
    let after: Vec<Value> = w.resources().await;
    for device in &devices {
        assert!(
            after.iter().any(|r| r["id"] == device["id"]),
            "{device} kept its record"
        );
    }
}

/// A Z-Stack network moves to the host stack: the host writes its record with the
/// coordinator's address on its radio co-processor, and the network starts there.
#[tokio::test]
async fn a_zstack_network_moves_onto_the_host_stack() {
    let dir = tempfile::tempdir().unwrap();
    let source = znp("blank", &[]).await;
    let destination = rcp(dir.path()).await;
    let w = World::start(dir, &source, &destination).await;
    let identity = w.create_run_and_stop().await;
    let (before, _) =
        zeesm::backends::znp_backup::capture_stopped(&source.config(), &identity, deadline())
            .await
            .unwrap();
    w.move_to_second().await;
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    // The host stack keeps the coordinator address itself.
    assert_eq!(review["address_written"], false, "{review}");
    let moved = w
        .network_action(
            "network.recover",
            json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]}}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    // The host's record is read from the daemon's data directory.
    let after = {
        let path = w.dir.path().join("data");
        let state = path.join("zhs").join(format!("{NETWORK}.json"));
        assert!(state.exists(), "the host holds the network's record");
        let started = w.network_action("network.start", json!({})).await;
        assert_eq!(started["status"], "succeeded", "{started}");
        w.until("ready", |n| n["state"] == "ready").await
    };
    assert_eq!(after["coordinator_identity"], json!(identity), "{after}");
    let stopped = w.network_action("network.stop", json!({})).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    let (metadata, body) = w.checkpoint();
    assert_eq!(metadata["backend"], "zhs");
    let saved: Backup = Backup::read(&mut body.as_slice()).unwrap();
    assert!(saved.network_key.key.same(&before.network_key.key));
    assert!(saved.network_key.frame_counter >= before.network_key.frame_counter + 2_500);
    for device in before
        .devices
        .iter()
        .filter(|d| d.link_key.is_some() && d.nwk_address.is_some())
    {
        assert_eq!(
            key_of(&saved, &device.ieee_address),
            key_of(&before, &device.ieee_address)
        );
    }
}

/// Reviews the move onto the radio the settings now assign and accepts it; the review is
/// returned.
async fn accept_move(w: &World) -> Value {
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    let mut accepted = json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]}});
    if review["address_written"] == true {
        accepted["adopt_radio"] = review["radio"].clone();
    }
    let moved = w.network_action("network.recover", accepted).await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    review
}
async fn start_until_ready(w: &World) {
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.until("ready", |n| n["state"] == "ready").await;
}
async fn stop_with_checkpoint(w: &World) {
    let stopped = w.network_action("network.stop", json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
}

/// EmberZNet records network addresses for its children only, so its checkpoint holds a router
/// by its link key alone. Moved onto the host stack, the router is held with that key, takes
/// the address it is heard from (here its link status) and answers commands without pairing.
#[tokio::test]
async fn a_router_emberznet_holds_without_its_address_works_after_a_move_onto_the_host_stack() {
    let dir = tempfile::tempdir().unwrap();
    let peers = dir.path().join("peers");
    let state = dir
        .path()
        .join("data")
        .join("zhs")
        .join(format!("{NETWORK}.json"));
    let host = rcp_with(
        dir.path(),
        "light",
        &["--link-key-request", "--link-status-ms", "1000"],
    )
    .await;
    let blank_ember = ember(&["--no-network"]).await;
    let w = World::start(dir, &host, &blank_ember).await;
    // The light pairs on the host stack with its own link key and is interviewed.
    let created = w
        .network_action("network.create", json!({"channel":20}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    start_until_ready(&w).await;
    let permitted = w
        .network_action("network.permit_join", json!({"seconds":120}))
        .await;
    assert_eq!(permitted["status"], "succeeded", "{permitted}");
    let switched = |resources: &[Value]| {
        resources.iter().find_map(|r| {
            r["components"].as_array()?.iter().find_map(|c| {
                c["capabilities"]
                    .as_array()?
                    .iter()
                    .any(|v| v["id"] == "zeesm.switch")
                    .then(|| (r.clone(), c["id"].as_str().unwrap().to_owned()))
            })
        })
    };
    let joined = Instant::now();
    let (light, switch) = loop {
        if verified_peers(&peers) == 1
            && let Some(found) = switched(&w.resources().await)
        {
            break found;
        }
        assert!(
            joined.elapsed() < Wait::from_secs(120),
            "the light did not join with its own link key and get interviewed"
        );
        tokio::time::sleep(Wait::from_millis(250)).await;
    };
    let ieee = light["external_ids"]["ieee"].as_str().unwrap().to_owned();
    stop_with_checkpoint(&w).await;

    // On EmberZNet the light is a router, recorded by its link key alone.
    w.move_to_second().await;
    accept_move(&w).await;
    start_until_ready(&w).await;
    stop_with_checkpoint(&w).await;
    let (metadata, body) = w.checkpoint();
    assert_eq!(metadata["backend"], "ember", "{metadata}");
    let saved = zeesm::backup_native_ember::Native::read(&mut body.as_slice())
        .unwrap()
        .coordinator;
    let held = saved
        .devices
        .iter()
        .find(|d| zeesm::backup_native_ember::ieee_text(&d.ieee_address) == ieee)
        .unwrap_or_else(|| {
            let listed: Vec<String> = saved
                .devices
                .iter()
                .map(|d| zeesm::backup_native_ember::ieee_text(&d.ieee_address))
                .collect();
            panic!("the EmberZNet checkpoint lost the light {ieee}: {listed:?}")
        });
    assert!(held.nwk_address.is_none() && held.link_key.is_some());

    // Back on the host stack the review reports it as kept, to be addressed when heard.
    w.save(|settings| settings["networks"][0]["coordinator_id"] = json!(FIRST))
        .await;
    let review = accept_move(&w).await;
    assert_eq!(
        review["left_out"]["addresses_learned"],
        json!([ieee]),
        "{review}"
    );
    let record: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    assert_eq!(record["unaddressed"][0]["ieee"], ieee, "{record}");
    start_until_ready(&w).await;
    let heard = Instant::now();
    loop {
        let current = w
            .get(&format!(
                "/api/v1/resources/{}",
                light["id"].as_str().unwrap()
            ))
            .await;
        if current["availability"] == "online" {
            break;
        }
        assert!(
            heard.elapsed() < Wait::from_secs(60),
            "the light was not heard after the move: {current}"
        );
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    for on in [true, false] {
        let set = w
            .run(
                json!({"kind":"component","id":switch}),
                "switch.set",
                json!({"on":on}),
                false,
            )
            .await;
        assert_eq!(set["status"], "succeeded", "{set}");
    }
    stop_with_checkpoint(&w).await;
    // The host's record now lists it with the address it took and its link key.
    let record: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    assert!(record.get("unaddressed").is_none(), "{record}");
    let device = record["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["ieee"] == ieee)
        .unwrap_or_else(|| panic!("the light is not in the host's record: {record}"));
    assert!(device["short"].as_u64().is_some_and(|s| s > 0) && device["link_key"].is_string());
}

/// A router without a link key of its own is in neither table of an EmberZNet coordinator, so
/// the EmberZNet checkpoint does not name it, as for a router that joined an EmberZNet network
/// using the hashed trust-center key (SLZB-Ultima3, 2026-10-20). Moved onto the host stack,
/// the network's record of it is enough: the host stack holds it without a link key, it takes
/// the address it is heard from and answers commands without pairing.
#[tokio::test]
async fn a_router_the_emberznet_checkpoint_does_not_name_works_after_a_move_onto_the_host_stack() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir
        .path()
        .join("data")
        .join("zhs")
        .join(format!("{NETWORK}.json"));
    let host = rcp_with(dir.path(), "light", &["--link-status-ms", "1000"]).await;
    let blank_ember = ember(&["--no-network"]).await;
    let w = World::start(dir, &host, &blank_ember).await;
    // The light pairs on the host stack with the well-known key and is interviewed.
    let created = w
        .network_action("network.create", json!({"channel":20}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    start_until_ready(&w).await;
    let permitted = w
        .network_action("network.permit_join", json!({"seconds":120}))
        .await;
    assert_eq!(permitted["status"], "succeeded", "{permitted}");
    let joined = Instant::now();
    let (light, switch) = loop {
        let found = w.resources().await.iter().find_map(|r| {
            r["components"].as_array()?.iter().find_map(|c| {
                c["capabilities"]
                    .as_array()?
                    .iter()
                    .any(|v| v["id"] == "zeesm.switch")
                    .then(|| (r.clone(), c["id"].as_str().unwrap().to_owned()))
            })
        });
        if let Some(found) = found {
            break found;
        }
        assert!(
            joined.elapsed() < Wait::from_secs(120),
            "the light did not join and get interviewed"
        );
        tokio::time::sleep(Wait::from_millis(250)).await;
    };
    let ieee = light["external_ids"]["ieee"].as_str().unwrap().to_owned();
    stop_with_checkpoint(&w).await;

    // EmberZNet takes no child from another stack and has no key to keep for it: its
    // checkpoint does not name the light.
    w.move_to_second().await;
    accept_move(&w).await;
    start_until_ready(&w).await;
    stop_with_checkpoint(&w).await;
    let (metadata, body) = w.checkpoint();
    assert_eq!(metadata["backend"], "ember", "{metadata}");
    let saved = zeesm::backup_native_ember::Native::read(&mut body.as_slice())
        .unwrap()
        .coordinator;
    let listed: Vec<String> = saved
        .devices
        .iter()
        .map(|d| zeesm::backup_native_ember::ieee_text(&d.ieee_address))
        .collect();
    assert!(!listed.contains(&ieee), "{listed:?}");

    // Back on the host stack the review reports it as kept from the network's record.
    w.save(|settings| settings["networks"][0]["coordinator_id"] = json!(FIRST))
        .await;
    let review = accept_move(&w).await;
    assert_eq!(
        review["left_out"]["addresses_learned"],
        json!([ieee]),
        "{review}"
    );
    let record: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    let held = &record["unaddressed"][0];
    assert_eq!(held["ieee"], ieee, "{record}");
    assert!(held["link_key"].is_null(), "{record}");
    start_until_ready(&w).await;
    let heard = Instant::now();
    loop {
        let current = w
            .get(&format!(
                "/api/v1/resources/{}",
                light["id"].as_str().unwrap()
            ))
            .await;
        if current["availability"] == "online" {
            break;
        }
        assert!(
            heard.elapsed() < Wait::from_secs(60),
            "the light was not heard after the move: {current}"
        );
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    for on in [true, false] {
        let set = w
            .run(
                json!({"kind":"component","id":switch}),
                "switch.set",
                json!({"on":on}),
                false,
            )
            .await;
        assert_eq!(set["status"], "succeeded", "{set}");
    }
}

/// Zigbee2MQTT's coordinator_backup.json: unpadded PAN identifier and addresses, the time the
/// file was written and a Z-Stack seed.
fn zigbee2mqtt(coordinator: &str, key: &[u8; 16], device_key: &[u8; 16], age: Duration) -> Value {
    json!({
        "metadata": {"format": "zigpy/open-coordinator-backup", "version": 1,
            "source": "zigbee-herdsman@6.1.0",
            "internal": {"date": (Utc::now() - age).to_rfc3339_opts(chrono::SecondsFormat::Millis, true), "znpVersion": 2}},
        "stack_specific": {"zstack": {"tclk_seed": hex::encode(rand::random::<[u8; 16]>())}},
        "coordinator_ieee": coordinator, "pan_id": "a62", "extended_pan_id": "dddddddd00000001",
        "nwk_update_id": 0, "security_level": 5, "channel": 15, "channel_mask": [15],
        "network_key": {"key": hex::encode(key), "sequence_number": 0, "frame_counter": 10_000},
        "devices": [
            {"nwk_address": "1f", "ieee_address": "00158d0001020304", "is_child": true,
             "link_key": {"key": hex::encode(device_key), "rx_counter": 3, "tx_counter": 12_000}},
            {"nwk_address": "8a2b", "ieee_address": "00158d0001020305", "is_child": false}
        ]
    })
}

/// A Zigbee2MQTT backup goes onto a blank Z-Stack radio: a check reports what will happen,
/// the import needs the source to be retired, then the radio takes the coordinator address,
/// key and devices with counters past the backup's bound, and the network starts.
#[tokio::test]
async fn a_zigbee2mqtt_backup_is_written_onto_a_blank_zstack_radio() {
    let dir = tempfile::tempdir().unwrap();
    let radio = znp("blank", &[]).await;
    let spare = znp("occupied", &[]).await;
    let w = World::start(dir, &radio, &spare).await;
    let key: [u8; 16] = rand::random();
    let device_key: [u8; 16] = rand::random();
    let file = zigbee2mqtt("00124b0012345678", &key, &device_key, Duration::minutes(10));
    let artifact = w.upload(&serde_json::to_vec(&file).unwrap()).await;
    let action = "backup.import_coordinator";

    let checked = w
        .network_action(action, json!({"artifact_id":artifact,"check_only":true}))
        .await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    let preflight = &checked["result"]["preflight"];
    assert_eq!(checked["result"]["applied"], false);
    assert_eq!(preflight["importable"], true, "{preflight}");
    assert_eq!(preflight["source_driver"], "znp");
    assert_eq!(preflight["devices"], 2);
    assert_eq!(preflight["devices_with_link_keys"], 1);
    assert_eq!(preflight["radio"]["holds"], "nothing");
    assert_eq!(preflight["address_written"], true);
    // A check writes nothing and changes nothing.
    assert!(w.network().await["coordinator_identity"].is_null());
    assert!(
        zeesm::backends::znp_formation::Session::open(&radio.config(), deadline())
            .await
            .unwrap()
            .blank
    );
    // The check keeps the upload for the import that follows it.
    let blob = w
        .dir
        .path()
        .join("data")
        .join("artifacts")
        .join(format!("{artifact}.blob"));
    assert!(blob.exists(), "{}", blob.display());
    let unconfirmed = w
        .network_action(action, json!({"artifact_id":artifact}))
        .await;
    assert_eq!(
        unconfirmed["code"], "source_retirement_required",
        "{unconfirmed}"
    );

    let imported = w
        .network_action(
            action,
            json!({"artifact_id":artifact,"source_retired":true}),
        )
        .await;
    assert_eq!(imported["status"], "succeeded", "{imported}");
    assert_eq!(imported["result"]["radio_written"], true, "{imported}");
    // The applied upload holds the network key in the clear: it leaves the disk at once.
    assert!(!blob.exists(), "{}", blob.display());
    let identity = CoordinatorIdentity {
        coordinator_ieee: "0x00124b0012345678".into(),
        extended_pan_id: "0xdddddddd00000001".into(),
        pan_id: 0x0a62,
    };
    let n = w.network().await;
    assert_eq!(n["coordinator_identity"], json!(identity), "{n}");
    let devices = w.resources().await;
    assert_eq!(devices.len(), 2);
    assert!(devices.iter().all(|d| d["interview"] == "failed"));
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config(), &identity, deadline())
            .await
            .unwrap();
    assert_eq!(after.network_key.key.bytes(), &key);
    // At least the backup's highest counter, Z-Stack's saving margin and ten minutes of
    // airtime.
    assert!(after.network_key.frame_counter >= 12_000 + 2_500 + 600_000);
    let child = zeesm::coordinator_backup::Hex([0x00, 0x15, 0x8d, 0x00, 0x01, 0x02, 0x03, 0x04]);
    assert_eq!(key_of(&after, &child), device_key);
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity));

    // A second import into a network that has an identity is refused.
    let again = w
        .network_action(
            action,
            json!({"artifact_id":artifact,"source_retired":true}),
        )
        .await;
    assert_ne!(again["status"], "succeeded", "{again}");
}

/// A ZHA download (zigpy's own format) of a network a Z-Stack radio still runs: the radio is
/// read, not written, and the network takes its identity and devices and starts on it.
#[tokio::test]
async fn a_zha_backup_of_the_network_the_radio_runs_is_adopted_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let radio = znp_running().await;
    let other = znp("blank", &[]).await;
    let found = zeesm::backends::znp_restore::inspect(&radio.config(), deadline())
        .await
        .unwrap();
    let identity = found.identity.unwrap();
    let (held, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config(), &identity, deadline())
            .await
            .unwrap();
    let colon = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":")
    };
    let ieee = |hex: &str| colon(&hex::decode(hex.trim_start_matches("0x")).unwrap());
    let mut nwk_addresses = serde_json::Map::new();
    let mut children = vec![];
    let mut key_table = vec![];
    for d in &held.devices {
        let address = colon(&d.ieee_address.0);
        if let Some(n) = d.nwk_address {
            nwk_addresses.insert(address.clone(), json!(hex::encode(n.0).to_uppercase()));
        }
        if d.is_child {
            children.push(json!(address));
        }
        if let Some(k) = &d.link_key {
            key_table.push(json!({"key":colon(k.key.bytes()),"tx_counter":k.tx_counter,"rx_counter":k.rx_counter,"seq":0,"partner_ieee":address}));
        }
    }
    let file = json!({
        "version": 1,
        "backup_time": (Utc::now() - Duration::minutes(2)).to_rfc3339(),
        "network_info": {
            "extended_pan_id": ieee(&identity.extended_pan_id),
            "pan_id": format!("{:04X}", identity.pan_id), "nwk_update_id": held.nwk_update_id,
            "nwk_manager_id": "0000", "channel": held.channel, "channel_mask": held.channel_mask,
            "security_level": held.security_level,
            "network_key": {"key": colon(held.network_key.key.bytes()), "tx_counter": held.network_key.frame_counter,
                "rx_counter": 0, "seq": held.network_key.sequence_number, "partner_ieee": "ff:ff:ff:ff:ff:ff:ff:ff"},
            "tc_link_key": {"key": colon(b"ZigBeeAlliance09"), "tx_counter": 0, "rx_counter": 0, "seq": 0,
                "partner_ieee": ieee(&identity.coordinator_ieee)},
            "key_table": key_table, "children": children, "route_table": {}, "tx_power": null,
            "nwk_addresses": nwk_addresses, "stack_specific": {"zstack": {}},
            "metadata": {"znp": {"version": 20260310}}, "source": "zigpy-znp@0.14.0"
        },
        "node_info": {"nwk": "0000", "ieee": ieee(&identity.coordinator_ieee), "logical_type": "coordinator",
            "model": null, "manufacturer": null, "version": null}
    });
    let w = World::start(dir, &radio, &other).await;
    let artifact = w.upload(&serde_json::to_vec(&file).unwrap()).await;
    let imported = w
        .network_action(
            "backup.import_coordinator",
            json!({"artifact_id":artifact,"source_retired":true}),
        )
        .await;
    assert_eq!(imported["status"], "succeeded", "{imported}");
    assert_eq!(imported["result"]["radio_written"], false, "{imported}");
    assert_eq!(
        imported["result"]["preflight"]["format"],
        "zigpy_network_backup"
    );
    assert_eq!(
        imported["result"]["preflight"]["radio"]["holds"],
        "this_network"
    );
    let (unchanged, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config(), &identity, deadline())
            .await
            .unwrap();
    assert_eq!(
        unchanged.network_key.frame_counter, held.network_key.frame_counter,
        "the radio was only read"
    );
    assert_eq!(w.network().await["coordinator_identity"], json!(identity));
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.until("ready", |n| n["state"] == "ready").await;
    // The imported device record is interviewed once the network runs.
    let started = Instant::now();
    loop {
        let items = w.resources().await;
        if items.iter().any(|r| r["interview"] == "complete") {
            break;
        }
        assert!(started.elapsed() < Wait::from_secs(60), "{items:?}");
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
}

/// Backups whose counters cannot be bounded, and radios that hold another network, are refused
/// before anything is written; the network keeps no identity or devices.
#[tokio::test]
async fn imports_that_cannot_continue_safely_are_refused_before_any_write() {
    let dir = tempfile::tempdir().unwrap();
    let occupied = znp("occupied", &[]).await;
    let blank = ember(&["--no-network"]).await;
    let w = World::start(dir, &occupied, &blank).await;
    let key: [u8; 16] = rand::random();
    let file = zigbee2mqtt(
        "00124b0012345678",
        &key,
        &rand::random(),
        Duration::minutes(1),
    );
    let artifact = w.upload(&serde_json::to_vec(&file).unwrap()).await;
    let refused = w
        .network_action(
            "backup.import_coordinator",
            json!({"artifact_id":artifact,"source_retired":true}),
        )
        .await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(
        refused["error"]["code"], "coordinator_not_blank",
        "{refused}"
    );
    assert_eq!(
        refused["error"]["preflight"]["radio"]["holds"],
        "other_network"
    );
    // An XBee radio's backup holds no current counters.
    let mut xbee = zigbee2mqtt(
        "00124b0012345678",
        &key,
        &rand::random(),
        Duration::minutes(1),
    );
    xbee["metadata"]["source"] = json!("zigpy-xbee@0.21.0");
    xbee["metadata"]["internal"] = json!({"creation_time": Utc::now().to_rfc3339()});
    xbee["stack_specific"] = json!({});
    w.move_to_second().await;
    let artifact = w.upload(&serde_json::to_vec(&xbee).unwrap()).await;
    let checked = w
        .network_action(
            "backup.import_coordinator",
            json!({"artifact_id":artifact,"check_only":true}),
        )
        .await;
    assert_eq!(
        checked["result"]["preflight"]["importable"], false,
        "{checked}"
    );
    assert_eq!(
        checked["result"]["preflight"]["refusal"],
        "backup_counters_unknown"
    );
    let refused = w
        .network_action(
            "backup.import_coordinator",
            json!({"artifact_id":artifact,"source_retired":true}),
        )
        .await;
    assert_eq!(
        refused["error"]["code"], "backup_counters_unknown",
        "{refused}"
    );
    // A file that is not a coordinator backup is refused at admission.
    let artifact = w.upload(b"{\"devices\":[]}").await;
    let invalid = w
        .network_action(
            "backup.import_coordinator",
            json!({"artifact_id":artifact,"source_retired":true}),
        )
        .await;
    assert_eq!(invalid["code"], "backup_invalid", "{invalid}");
    let n = w.network().await;
    assert!(n["coordinator_identity"].is_null(), "{n}");
    assert!(w.resources().await.is_empty());
    // The blank EmberZNet radio was never written.
    let found = zeesm::backends::ezsp_backup::inspect(&blank.config(), deadline())
        .await
        .unwrap();
    assert!(found.2.is_none());
}

/// A Z-Stack network exported as an Open Coordinator Backup file carries its counters at the
/// established bound; another gateway imports the decrypted file onto a blank radio of another
/// Z-Stack build, and the network starts there.
#[tokio::test]
async fn an_open_export_of_a_zstack_network_imports_into_another_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let source = znp("blank", &[]).await;
    let spare = znp("blank", &[]).await;
    let w = World::start(dir, &source, &spare).await;
    let identity = w.create_run_and_stop().await;
    let (captured, _) =
        zeesm::backends::znp_backup::capture_stopped(&source.config(), &identity, deadline())
            .await
            .unwrap();
    let key = zeesm::backup_archive::generate_identity();
    let exported = w
        .network_action(
            "network.backup.export",
            json!({"recipients":[key.to_public().to_string()],"format":"open_coordinator_backup"}),
        )
        .await;
    assert_eq!(exported["status"], "succeeded", "{exported}");
    assert_eq!(exported["result"]["format"], "open_coordinator_backup");
    let artifact = exported["result"]["artifact"]["artifact_id"]
        .as_str()
        .unwrap();
    let encrypted = w
        .client
        .get(format!("{}/api/v1/artifacts/{artifact}", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let mut plain = vec![];
    {
        use std::io::Read;
        age::Decryptor::new(&encrypted[..])
            .unwrap()
            .decrypt(std::iter::once(&key as &dyn age::Identity))
            .unwrap()
            .read_to_end(&mut plain)
            .unwrap();
    }
    let file: Value = serde_json::from_slice(&plain).unwrap();
    assert_eq!(file["metadata"]["format"], "zigpy/open-coordinator-backup");
    assert_eq!(file["metadata"]["internal"]["counters_bounded"], true);
    let imported = zeesm::coordinator_import::Imported::from_bytes(&plain).unwrap();
    assert_eq!(imported.backup.identity(), identity);
    assert!(
        imported
            .backup
            .network_key
            .key
            .same(&captured.network_key.key)
    );
    // The file's counters already include Z-Stack's saving margin.
    assert!(
        imported.backup.network_key.frame_counter >= captured.network_key.frame_counter + 2_500
    );

    // Another gateway with a blank radio of another Z-Stack build takes the network.
    let dir = tempfile::tempdir().unwrap();
    let radio = znp("blank", &["--build", "20210708"]).await;
    let other = znp("blank", &[]).await;
    let v = World::start(dir, &radio, &other).await;
    let upload = v.upload(&plain).await;
    let done = v
        .network_action(
            "backup.import_coordinator",
            json!({"artifact_id":upload,"source_retired":true}),
        )
        .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(
        done["result"]["preflight"]["source"]
            .as_str()
            .unwrap()
            .split('@')
            .next(),
        Some("zeesm")
    );
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config(), &identity, deadline())
            .await
            .unwrap();
    assert!(after.network_key.key.same(&captured.network_key.key));
    assert!(after.network_key.frame_counter >= imported.backup.network_key.frame_counter);
    let started = v.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    v.until("ready", |n| n["state"] == "ready").await;
}

/// A Z-Stack checkpoint restores onto another Z-Stack 3.x.0 build only once the request names
/// both firmware identities; the writer forms the network on the new build's own tables.
#[tokio::test]
async fn a_zstack_checkpoint_restores_onto_another_zstack_build_when_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let source = znp("blank", &[]).await;
    let spare = znp("blank", &[]).await;
    let w = World::start(dir, &source, &spare).await;
    let identity = w.create_run_and_stop().await;
    let (before, _) =
        zeesm::backends::znp_backup::capture_stopped(&source.config(), &identity, deadline())
            .await
            .unwrap();
    // The same radio address with another build, as after a firmware update that erased NV.
    let replacement = znp("blank", &["--build", "20210708"]).await;
    w.save(|settings| {
        for c in settings["coordinators"].as_array_mut().unwrap() {
            if c["id"] == FIRST {
                c["transport"] = json!(format!("tcp:127.0.0.1:{}", replacement.port));
            }
        }
    })
    .await;
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "firmware_changed", "{refused}");
    let change = refused["error"]["firmware_change"].clone();
    assert_eq!(change["restorable"], true, "{change}");
    let restored = w
        .network_action(
            "network.recover",
            json!({"accept_firmware_change":{"from":change["from"],"to":change["to"]}}),
        )
        .await;
    assert_eq!(restored["status"], "succeeded", "{restored}");
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&replacement.config(), &identity, deadline())
            .await
            .unwrap();
    assert!(zeesm::backup_radio::restored_matches(&before, &after));
}

/// A Z-Stack 3.0.x network, whose tables are legacy NV items, is captured at Stop and restored
/// onto a blank Z-Stack 3.0.x radio, then starts there.
#[tokio::test]
async fn a_zstack_3_0_network_restores_onto_a_blank_radio() {
    let dir = tempfile::tempdir().unwrap();
    let source = znp("blank", &["--product", "2"]).await;
    let spare = znp("blank", &[]).await;
    let w = World::start(dir, &source, &spare).await;
    let identity = w.create_run_and_stop().await;
    let (before, _) =
        zeesm::backends::znp_backup::capture_stopped(&source.config(), &identity, deadline())
            .await
            .unwrap();
    assert!(
        before.devices.iter().any(|d| d.link_key.is_some()),
        "a device joined with its seed-derived key"
    );
    let replacement = znp("blank", &["--product", "2"]).await;
    w.save(|settings| {
        for c in settings["coordinators"].as_array_mut().unwrap() {
            if c["id"] == FIRST {
                c["transport"] = json!(format!("tcp:127.0.0.1:{}", replacement.port));
            }
        }
    })
    .await;
    let restored = w.network_action("network.recover", json!({})).await;
    assert_eq!(restored["status"], "succeeded", "{restored}");
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&replacement.config(), &identity, deadline())
            .await
            .unwrap();
    assert!(zeesm::backup_radio::restored_matches(&before, &after));
    assert!(after.network_key.frame_counter >= before.network_key.frame_counter + 2_500);
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity));
}

/// The daemon's own start of a network restores a blank Z-Stack radio over a slow link, where
/// the restore takes longer than an automatic start has to inspect a radio (30 seconds; debug
/// builds give this test 8).
#[tokio::test]
async fn daemon_autostart_restores_a_blank_zstack_radio_over_a_slow_link() {
    let dir = tempfile::tempdir().unwrap();
    let source = znp("blank", &[]).await;
    let spare = znp("blank", &[]).await;
    let mut w = World::start(dir, &source, &spare).await;
    let identity = w.create_run_and_stop().await;
    // Every MT answer of the replacement radio waits 150 ms, like a radio behind a VPN.
    let slow = znp("blank", &["--response-delay-ms", "150"]).await;
    w.save(|settings| {
        settings["networks"][0]["autostart"] = json!(true);
        for c in settings["coordinators"].as_array_mut().unwrap() {
            if c["id"] == FIRST {
                c["transport"] = json!(format!("tcp:127.0.0.1:{}", slow.port));
            }
        }
    })
    .await;
    w.restart_env(&[("ZEESM_TEST_AUTOSTART_WINDOW_SECONDS", "8")])
        .await;
    let started = Instant::now();
    loop {
        let n = w.network().await;
        if n["state"] == "ready" {
            assert_eq!(n["coordinator_identity"], json!(identity));
            break;
        }
        assert!(started.elapsed() < Wait::from_secs(150), "{n}");
        tokio::time::sleep(Wait::from_millis(500)).await;
    }
    let operations = w.get("/api/v1/operations").await;
    let restore = operations["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["action"] == "network.recover" && o["status"] == "succeeded")
        .cloned()
        .unwrap_or_else(|| panic!("{operations}"));
    let took = chrono::DateTime::parse_from_rfc3339(restore["updated_at"].as_str().unwrap())
        .unwrap()
        - chrono::DateTime::parse_from_rfc3339(restore["created_at"].as_str().unwrap()).unwrap();
    assert!(
        took > Duration::seconds(8),
        "the restore outlasted the start's inspection window: {took}"
    );
}

/// A ZHA backup of an EmberZNet network (zigpy's Open Coordinator Backup with its hashed
/// trust-center key) goes onto a blank EmberZNet radio with another address: the radio takes
/// the coordinator address through its rewritable address token.
#[tokio::test]
async fn a_zha_emberznet_backup_is_written_onto_another_emberznet_radio() {
    let dir = tempfile::tempdir().unwrap();
    let radio = ember(&["--no-network"]).await;
    let spare = znp("blank", &[]).await;
    let w = World::start(dir, &radio, &spare).await;
    let key: [u8; 16] = rand::random();
    let device_key: [u8; 16] = rand::random();
    let file = json!({
        "metadata": {"format": "zigpy/open-coordinator-backup", "version": 1, "source": "bellows@0.45.0",
            "internal": {"creation_time": (Utc::now() - Duration::minutes(5)).to_rfc3339(),
                "node": {"ieee": "00124b00aabbccdd", "nwk": "0000", "type": "coordinator"},
                "network": {"tc_link_key": {"key": hex::encode(b"ZigBeeAlliance09"), "frame_counter": 0},
                    "tc_address": "00124b00aabbccdd", "nwk_manager": "0000"},
                "link_key_seqs": {}, "route_table": {}, "tx_power": 8, "ezsp": {"stack_version": 13}}},
        "stack_specific": {"ezsp": {"hashed_tclk": hex::encode(rand::random::<[u8; 16]>())}},
        "coordinator_ieee": "00124b00aabbccdd", "pan_id": "1a62", "extended_pan_id": "dddddddd00000002",
        "nwk_update_id": 0, "security_level": 5, "channel": 20, "channel_mask": [20],
        "network_key": {"key": hex::encode(key), "sequence_number": 0, "frame_counter": 5_000},
        "devices": [
            {"ieee_address": "00158d0001020306", "nwk_address": null, "is_child": false,
             "link_key": {"key": hex::encode(device_key), "rx_counter": 0, "tx_counter": 7}}
        ]
    });
    let artifact = w.upload(&serde_json::to_vec(&file).unwrap()).await;
    let imported = w
        .network_action(
            "backup.import_coordinator",
            json!({"artifact_id":artifact,"source_retired":true}),
        )
        .await;
    assert_eq!(imported["status"], "succeeded", "{imported}");
    assert_eq!(imported["result"]["preflight"]["address_written"], true);
    let identity = CoordinatorIdentity {
        coordinator_ieee: "0x00124b00aabbccdd".into(),
        extended_pan_id: "0xdddddddd00000002".into(),
        pan_id: 0x1a62,
    };
    let (after, _, extra) =
        zeesm::backends::ezsp_backup::capture(&radio.config(), &identity, deadline())
            .await
            .unwrap();
    assert_eq!(after.network_key.key.bytes(), &key);
    assert!(after.network_key.frame_counter >= 5_000 + 300_000);
    assert_eq!(
        key_of(
            &after,
            &zeesm::coordinator_backup::Hex([0x00, 0x15, 0x8d, 0x00, 0x01, 0x02, 0x03, 0x06])
        ),
        device_key
    );
    // The hashed trust-center key came along.
    assert_eq!(extra.security_flags & 0x84, 0x84);
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity));
}

/// A Z-Stack network moves onto a deCONZ radio with another address: the review names what the
/// deCONZ firmware cannot hold (device link keys and children), the radio takes the coordinator
/// address through its MAC address parameter, and the network starts there with its key and
/// counters at the Z-Stack bound.
#[cfg(feature = "radio-deconz")]
#[tokio::test]
async fn a_zstack_network_moves_onto_a_deconz_radio_and_reports_what_it_leaves_out() {
    let dir = tempfile::tempdir().unwrap();
    let source = znp("blank", &[]).await;
    let destination = deconz_blank().await;
    let w = World::start(dir, &source, &destination).await;
    let identity = w.create_run_and_stop_with(Device::Joins).await;
    let (captured, _) =
        zeesm::backends::znp_backup::capture_stopped(&source.config(), &identity, deadline())
            .await
            .unwrap();
    assert!(captured.devices.iter().any(|d| d.link_key.is_some()));
    w.move_to_second().await;
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    assert_eq!(review["to_driver"], "deconz");
    assert_eq!(review["address_written"], true);
    let mut keyed: Vec<String> = captured
        .devices
        .iter()
        .filter(|d| d.link_key.is_some())
        .map(|d| zeesm::backup_native_ember::ieee_text(&d.ieee_address))
        .collect();
    keyed.sort();
    assert_eq!(
        review["left_out"]["link_keys_dropped"],
        json!(keyed),
        "{review}"
    );
    let moved = w
        .network_action(
            "network.recover",
            json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]},"adopt_radio":review["radio"]}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    let after = zeesm::backends::deconz_backup::capture_stopped(
        &destination.config(),
        &identity,
        deadline(),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(after.identity(), identity);
    assert!(after.network_key.key.same(&captured.network_key.key));
    // Z-Stack's saved counter plus its saving margin bounds what the old radio used.
    assert!(
        after.network_key.frame_counter
            >= captured.network_key.frame_counter
                + zeesm::coordinator_import::ZSTACK_COUNTER_MARGIN
    );
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
}

/// The outgoing counters each networking start of an emulated EmberZNet radio used, as its
/// counter log records them: NWK from (inclusive) and to (exclusive), then APS from and to.
fn used_counters(log: &std::path::Path) -> Vec<[u32; 4]> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let values: Vec<u32> = line.split(' ').map(|v| v.parse().unwrap()).collect();
            [values[0], values[1], values[2], values[3]]
        })
        .collect()
}

/// A move onto EmberZNet 8.0 whose write formed the network and then failed its readback has
/// sent frames under the network key. After the radio is erased, the move is reviewed again
/// from the network's snapshot and accepted; the replacing move starts above every counter the
/// failed attempt used, where one written at the snapshot's bound would use them again
/// (SLZB-Ultima3, 2026-10-17).
#[tokio::test]
async fn a_move_reviewed_again_after_a_failed_write_starts_above_the_counters_it_used() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("counters");
    let source = znp("blank", &[]).await;
    let destination = ember(&[
        "--no-network",
        "--protocol-version",
        "14",
        "--restore-mode",
        "no-aps-counter",
        "--traffic",
        "3000",
        "--readback-faults",
        "1",
        "--counter-log",
        log.to_str().unwrap(),
    ])
    .await;
    let w = World::start(dir, &source, &destination).await;
    let identity = w.create_run_and_stop().await;
    let (captured, _) =
        zeesm::backends::znp_backup::capture_stopped(&source.config(), &identity, deadline())
            .await
            .unwrap();
    // The move's bound: Z-Stack's saved counter plus its saving margin.
    let bound =
        captured.network_key.frame_counter + zeesm::coordinator_import::ZSTACK_COUNTER_MARGIN;
    w.move_to_second().await;
    let accept = |review: &Value| {
        json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]},
            "adopt_radio":review["radio"]})
    };
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let failed = w
        .network_action("network.recover", accept(&refused["error"]["radio_move"]))
        .await;
    assert_eq!(failed["status"], "unknown", "{failed}");
    assert_eq!(failed["error"]["code"], "restore_unresolved", "{failed}");
    let first = used_counters(&w.dir.path().join("counters"));
    assert_eq!(first.len(), 2, "{first:?}");
    let network_end = first.iter().map(|u| u[1]).max().unwrap();
    let aps_end = first.iter().map(|u| u[3]).max().unwrap();
    assert!(network_end > bound, "{first:?}");

    // The radio is erased, as a reflash with NVM erase leaves it; the move is reviewed again.
    zeesm::backends::ezsp_backup::formation::erase(&destination.config(), deadline())
        .await
        .unwrap_or_else(|e| panic!("{e:#}"));
    let again = w.network_action("network.recover", json!({})).await;
    assert_eq!(again["status"], "failed", "{again}");
    assert_eq!(again["error"]["code"], "radio_type_changed", "{again}");
    assert_eq!(
        used_counters(&w.dir.path().join("counters")).len(),
        2,
        "the review wrote nothing"
    );
    let moved = w
        .network_action("network.recover", accept(&again["error"]["radio_move"]))
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    let replaced = w
        .get(&format!(
            "/api/v1/operations/{}",
            failed["operation_id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(
        replaced["error"]["code"], "restore_superseded",
        "{replaced}"
    );
    let retry = used_counters(&w.dir.path().join("counters"))[2..].to_vec();
    assert_eq!(retry.len(), 2, "{retry:?}");
    for u in &retry {
        assert!(
            u[0] >= network_end && u[2] >= aps_end,
            "the replacing move used a counter the failed attempt used: {u:?} after {first:?}"
        );
    }
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
}

/// Decrypted open-format exports of networks on each radio type, for the external readers
/// `tools/validate_open_export.py` runs (zigpy and zigbee-herdsman at their pinned commits). The
/// files hold the emulators' test keys; the tool deletes them once the readers ran.
#[tokio::test]
#[ignore = "run by tools/validate_open_export.py with ZEESM_OPEN_EXPORT_DIR"]
async fn open_exports_for_external_readers() {
    let out = std::path::PathBuf::from(
        std::env::var_os("ZEESM_OPEN_EXPORT_DIR").expect("Set ZEESM_OPEN_EXPORT_DIR"),
    );
    std::fs::create_dir_all(&out).unwrap();
    let mut families = vec!["znp", "ember", "zhs"];
    if cfg!(feature = "radio-deconz") {
        families.push("deconz");
    }
    for family in families {
        let dir = tempfile::tempdir().unwrap();
        let radio = match family {
            "znp" => znp("blank", &[]).await,
            "ember" => ember(&["--no-network"]).await,
            "zhs" => rcp(dir.path()).await,
            #[cfg(feature = "radio-deconz")]
            "deconz" => deconz_blank().await,
            other => unreachable!("no fixture for {other}"),
        };
        let spare = znp("blank", &[]).await;
        let w = World::start(dir, &radio, &spare).await;
        // Devices with their own link keys join the networks whose radios hold them.
        let identity = w
            .create_run_and_stop_with(match family {
                "deconz" => Device::None,
                "zhs" => Device::JoinsWhenPermitted,
                _ => Device::Joins,
            })
            .await;
        let key = zeesm::backup_archive::generate_identity();
        let exported = w
            .network_action(
                "network.backup.export",
                json!({"recipients":[key.to_public().to_string()],"format":"open_coordinator_backup"}),
            )
            .await;
        assert_eq!(exported["status"], "succeeded", "{family}: {exported}");
        let artifact = exported["result"]["artifact"]["artifact_id"]
            .as_str()
            .unwrap();
        let encrypted = w
            .client
            .get(format!("{}/api/v1/artifacts/{artifact}", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let mut plain = vec![];
        {
            use std::io::Read;
            age::Decryptor::new(&encrypted[..])
                .unwrap()
                .decrypt(std::iter::once(&key as &dyn age::Identity))
                .unwrap()
                .read_to_end(&mut plain)
                .unwrap();
        }
        // zeesm reads its own file back as the identity it exported.
        let imported = zeesm::coordinator_import::Imported::from_bytes(&plain).unwrap();
        assert_eq!(imported.backup.identity(), identity, "{family}");
        std::fs::write(out.join(format!("{family}.json")), &plain).unwrap();
    }
}

/// Two networks on the two radios of one adapter (EmberZNet and Z-Stack) exchange radios: the
/// settings swap the assignments, and `network.recover` on the first network names the second
/// in `replace_network`, which erases the first network's old copy and the second network's
/// copy before the first is written; the second network then takes the first radio. Each radio
/// takes the other network's coordinator address, keys and counters, and both networks start.
#[tokio::test]
async fn two_networks_exchange_the_radios_of_one_adapter() {
    let dir = tempfile::tempdir().unwrap();
    let ember_radio = ember(&["--no-network"]).await;
    let zstack_radio = znp("blank", &[]).await;
    let w = World::start_networks(dir, &ember_radio, &zstack_radio, true).await;
    let a = w.create_run_and_stop_with(Device::Joins).await;
    let created = w
        .action_on(NETWORK_B, "network.create", json!({"channel":25}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let started = w.action_on(NETWORK_B, "network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = loop {
        let n = w.get(&format!("/api/v1/networks/{NETWORK_B}")).await;
        if n["state"] == "ready" {
            break n;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    };
    let b: CoordinatorIdentity =
        serde_json::from_value(ready["coordinator_identity"].clone()).unwrap();
    let stopped = w.action_on(NETWORK_B, "network.stop", json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let (a_key, _, _) =
        zeesm::backends::ezsp_backup::capture(&ember_radio.config(), &a, deadline())
            .await
            .unwrap();
    let (b_key, _) =
        zeesm::backends::znp_backup::capture_stopped(&zstack_radio.config(), &b, deadline())
            .await
            .unwrap();

    // One settings change swaps the assignments; each radio still holds the other network.
    w.save(|settings| {
        for n in settings["networks"].as_array_mut().unwrap() {
            n["coordinator_id"] = json!(if n["id"] == NETWORK { SECOND } else { FIRST });
        }
    })
    .await;
    let occupied = w.network_action("network.recover", json!({})).await;
    assert_eq!(
        occupied["error"]["code"], "coordinator_not_blank",
        "{occupied}"
    );
    // Named, the second network's copy may go; the move is reviewed first.
    let review = w
        .network_action("network.recover", json!({"replace_network":NETWORK_B}))
        .await;
    assert_eq!(review["error"]["code"], "radio_type_changed", "{review}");
    let movement = review["error"]["radio_move"].clone();
    assert_eq!(movement["to_driver"], "znp", "{review}");
    // Nothing was erased by the review: both radios still hold their networks.
    zeesm::backends::znp_backup::capture_stopped(&zstack_radio.config(), &b, deadline())
        .await
        .unwrap();
    let moved = w
        .network_action(
            "network.recover",
            json!({"replace_network":NETWORK_B,
                "accept_firmware_change":{"from":movement["from"],"to":movement["to"]},
                "adopt_radio":movement["radio"]}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(moved["result"]["replaced_network"], NETWORK_B, "{moved}");
    assert_eq!(moved["result"]["previous_radio"], "erased", "{moved}");
    // The Z-Stack radio holds the first network under its coordinator address; the EmberZNet
    // radio holds nothing until the second network takes it.
    let (on_zstack, _) =
        zeesm::backends::znp_backup::capture_stopped(&zstack_radio.config(), &a, deadline())
            .await
            .unwrap();
    assert!(on_zstack.network_key.key.same(&a_key.network_key.key));
    assert!(on_zstack.network_key.frame_counter > a_key.network_key.frame_counter);
    let emptied = zeesm::backends::ezsp_backup::inspect(&ember_radio.config(), deadline())
        .await
        .unwrap();
    assert!(
        emptied.2.is_none(),
        "the first network's old copy was erased"
    );

    let review = w.action_on(NETWORK_B, "network.recover", json!({})).await;
    assert_eq!(review["error"]["code"], "radio_type_changed", "{review}");
    let movement = review["error"]["radio_move"].clone();
    let moved = w
        .action_on(
            NETWORK_B,
            "network.recover",
            json!({"accept_firmware_change":{"from":movement["from"],"to":movement["to"]},
                "adopt_radio":movement["radio"]}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    let (on_ember, _, _) =
        zeesm::backends::ezsp_backup::capture(&ember_radio.config(), &b, deadline())
            .await
            .unwrap();
    assert_eq!(on_ember.identity(), b);
    assert!(on_ember.network_key.key.same(&b_key.network_key.key));
    for (network, identity) in [(NETWORK, &a), (NETWORK_B, &b)] {
        let started = w.action_on(network, "network.start", json!({})).await;
        assert_eq!(started["status"], "succeeded", "{started}");
        let ready = loop {
            let n = w.get(&format!("/api/v1/networks/{network}")).await;
            if n["state"] == "ready" {
                break n;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        };
        assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
    }
}

/// Zigbee2MQTT's `configuration.yaml` as it writes the file (js-yaml block style), with its
/// network key in `secret.yaml`, device names in `devices.yaml` and group names inline.
fn z2m_configuration(pan: u16, extended: &[u8; 8], channel: u8) -> String {
    let list = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|b| format!("\n    - {b}"))
            .collect::<String>()
    };
    format!(
        "version: 4\nhomeassistant:\n  enabled: true\nmqtt:\n  base_topic: zigbee2mqtt\n  server: mqtt://localhost:1883\n  user: mqtt\n  password: '!secret password'\nserial:\n  port: /dev/ttyUSB0\n  adapter: zstack\nfrontend:\n  enabled: true\n  port: 8080\nadvanced:\n  log_level: info\n  pan_id: {pan}\n  ext_pan_id:{}\n  channel: {channel}\n  network_key: '!secret network_key'\ndevices: devices.yaml\ngroups:\n  '5':\n    friendly_name: Downstairs\n  '1':\n    friendly_name: Living room\n",
        list(extended)
    )
}
fn z2m_secret(key: &[u8; 16]) -> String {
    format!(
        "password: not-a-real-password\nnetwork_key: [{}]\n",
        key.iter().map(u8::to_string).collect::<Vec<_>>().join(", ")
    )
}
/// zigbee-herdsman's `database.db`: one JSON record per line, the coordinator first, an old
/// index line, devices with their interview and reporting, and groups with their members.
fn z2m_database(coordinator: &str, devices: &[Value], groups: &[Value]) -> String {
    let mut lines = vec![
        json!({"id":1,"type":"Coordinator","ieeeAddr":coordinator,"nwkAddr":0,"manufId":0,"epList":[1],
            "endpoints":{"1":{"profId":260,"epId":1,"devId":5,"inClusterList":[],"outClusterList":[],"clusters":{},"binds":[],"configuredReportings":[],"meta":{}}},
            "interviewCompleted":true,"interviewState":"SUCCESSFUL","meta":{}})
        .to_string(),
        r#"{"$$indexCreated":{"fieldName":"id","unique":true,"sparse":false}}"#.to_owned(),
    ];
    for (n, value) in devices.iter().chain(groups).enumerate() {
        let mut value = value.clone();
        value["id"] = json!(n + 2);
        lines.push(value.to_string());
    }
    lines.join("\n")
}
/// The device the Z-Stack emulator runs: a two-channel relay, as Zigbee2MQTT recorded it.
fn z2m_relay() -> Value {
    json!({"type":"Router","ieeeAddr":"0x00124b0000000001","nwkAddr":4660,"manufId":4660,
        "manufName":"zeesm protocol fixture","powerSource":"Mains (single phase)","modelId":"ZNP two-channel relay","epList":[1,2],
        "endpoints":{
            "1":{"profId":260,"epId":1,"devId":256,"inClusterList":[0,4,5,6,1026],"outClusterList":[],
                "clusters":{"genOnOff":{"attributes":{"onOff":0}}},"binds":[{"cluster":6,"type":"endpoint","deviceIeeeAddress":"0x00124b0012345678","endpointID":1}],
                "configuredReportings":[{"cluster":6,"attrId":0,"minRepIntval":0,"maxRepIntval":300,"repChange":0}],"meta":{}},
            "2":{"profId":260,"epId":2,"devId":256,"inClusterList":[4,5,6],"outClusterList":[],"clusters":{},"binds":[],"configuredReportings":[],"meta":{}}},
        "stackVersion":0,"dateCode":"20261001","swBuildId":"1.2.3","zclVersion":3,
        "interviewCompleted":true,"interviewState":"SUCCESSFUL","meta":{"configured":1},"lastSeen":1760000000000_u64})
}
fn z2m_weather(ieee: &str, nwk: u16) -> Value {
    json!({"type":"EndDevice","ieeeAddr":ieee,"nwkAddr":nwk,"manufId":4447,"manufName":"LUMI","powerSource":"Battery","modelId":"lumi.weather","epList":[1],
        "endpoints":{"1":{"profId":260,"epId":1,"devId":24321,"inClusterList":[0,3,65535,1026,1027,1029],"outClusterList":[0,4,65535],
            "clusters":{"msTemperatureMeasurement":{"attributes":{"measuredValue":2150}}},"binds":[],
            "configuredReportings":[{"cluster":1026,"attrId":0,"minRepIntval":10,"maxRepIntval":3600,"repChange":100}],"meta":{}}},
        "appVersion":3,"hwVersion":30,"dateCode":"20191205","swBuildId":"3000-0001","interviewCompleted":true,"interviewState":"SUCCESSFUL","meta":{}})
}
fn z2m_bulb(ieee: &str, nwk: u16) -> Value {
    json!({"type":"Router","ieeeAddr":ieee,"nwkAddr":nwk,"manufId":4476,"manufName":"IKEA of Sweden","powerSource":"Mains (single phase)","modelId":"TRADFRI bulb E27 CWS 806lm","epList":[1,242],
        "endpoints":{"1":{"profId":260,"epId":1,"devId":269,"inClusterList":[0,3,4,5,6,8,768,4096,64636],"outClusterList":[5,25,32,4096],
            "clusters":{"lightingColorCtrl":{"attributes":{"colorCapabilities":31,"colorTempPhysicalMin":250,"colorTempPhysicalMax":454}}},"binds":[],
            "configuredReportings":[{"cluster":6,"attrId":0,"minRepIntval":0,"maxRepIntval":3600,"repChange":0}],"meta":{}},
            "242":{"profId":41440,"epId":242,"devId":97,"inClusterList":[],"outClusterList":[33],"clusters":{},"binds":[],"configuredReportings":[],"meta":{}}},
        "appVersion":1,"dateCode":"20220620","swBuildId":"1.0.012","interviewCompleted":true,"interviewState":"SUCCESSFUL","meta":{}})
}
/// A ZIP archive with stored members, as older Zigbee2MQTT backups were written.
fn z2m_zip(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![];
    let mut directory = vec![];
    for (name, content) in files {
        let offset = out.len() as u32;
        let mut common = vec![];
        common.extend(20u16.to_le_bytes());
        common.extend(0u16.to_le_bytes());
        common.extend(0u16.to_le_bytes());
        common.extend([0, 0, 0x21, 0]);
        common.extend(zeesm::zip_input::crc32(content).to_le_bytes());
        common.extend((content.len() as u32).to_le_bytes());
        common.extend((content.len() as u32).to_le_bytes());
        common.extend((name.len() as u16).to_le_bytes());
        common.extend(0u16.to_le_bytes());
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend(&common);
        out.extend(name.as_bytes());
        out.extend(content);
        directory.extend(0x0201_4b50u32.to_le_bytes());
        directory.extend(20u16.to_le_bytes());
        directory.extend(&common);
        // Comment length, first disk, internal and external attributes.
        directory.extend([0; 10]);
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let start = out.len() as u32;
    out.extend(&directory);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0; 4]);
    out.extend((files.len() as u16).to_le_bytes());
    out.extend((files.len() as u16).to_le_bytes());
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}
async fn z2m_resource(w: &World, ieee: &str) -> Value {
    w.resources()
        .await
        .into_iter()
        .find(|r| r["external_ids"]["ieee"] == ieee)
        .unwrap_or_else(|| panic!("no record of {ieee}"))
}
/// The reporting record the gateway keeps for a device, as stored.
fn z2m_reportings(w: &World, resource: &str) -> Value {
    let db = rusqlite::Connection::open_with_flags(
        w.dir.path().join("data").join("zeesm.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let body: String = db
        .query_row(
            "SELECT body FROM inventory_entries WHERE section='reportings' AND key=?1",
            [resource],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&body).unwrap()
}

/// A Zigbee2MQTT data folder on the gateway, of the network its Z-Stack radio still runs: the
/// radio is only read, and the devices come with their Zigbee2MQTT interviews, names, groups
/// and reporting. The relay the radio holds works at once, without pairing again.
#[tokio::test]
async fn a_zigbee2mqtt_data_folder_is_taken_over_with_its_devices_names_groups_and_reporting() {
    let dir = tempfile::tempdir().unwrap();
    let radio = znp_running().await;
    let other = znp("blank", &[]).await;
    let found = zeesm::backends::znp_restore::inspect(&radio.config(), deadline())
        .await
        .unwrap();
    let identity = found.identity.unwrap();
    let (held, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config(), &identity, deadline())
            .await
            .unwrap();
    // Zigbee2MQTT's own coordinator backup of that radio, written two minutes ago.
    let mut backup = serde_json::to_value(&held).unwrap();
    backup["metadata"] = json!({"format":"zigpy/open-coordinator-backup","version":1,"source":"zigbee-herdsman@6.1.0",
        "internal":{"date":(Utc::now()-Duration::minutes(2)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true),"znpVersion":2}});
    let folder = dir.path().join("zigbee2mqtt-data");
    std::fs::create_dir(&folder).unwrap();
    let extended: [u8; 8] = hex::decode(identity.extended_pan_id.trim_start_matches("0x"))
        .unwrap()
        .try_into()
        .unwrap();
    let failed = json!({"type":"Router","ieeeAddr":"0x00158d00010203aa","nwkAddr":4661,"manufId":4107,
        "endpoints":{},"interviewCompleted":false,"interviewState":"FAILED","meta":{}});
    let group = json!({"type":"Group","groupID":5,"members":[
        {"deviceIeeeAddr":"0x00124b0000000001","endpointID":1},{"deviceIeeeAddr":"0x00158d00010203aa","endpointID":1}],"meta":{}});
    for (name, content) in [
        ("configuration.yaml", z2m_configuration(identity.pan_id, &extended, held.channel)),
        ("secret.yaml", z2m_secret(held.network_key.key.bytes())),
        ("devices.yaml", "'0x00124b0000000001':\n  friendly_name: Hall/switch\n  retain: false\n'0x00158d0001020399':\n  friendly_name: Bedroom climate\n".to_owned()),
        ("database.db", z2m_database(&identity.coordinator_ieee, &[z2m_relay(), z2m_weather("0x00158d0001020399", 0x5a5a), failed], &[group])),
        ("coordinator_backup.json", backup.to_string()),
        ("state.json", "{}".to_owned()),
    ] {
        std::fs::write(folder.join(name), content).unwrap();
    }
    let w = World::start(dir, &radio, &other).await;
    let path = folder.to_string_lossy().into_owned();
    let action = "backup.import_coordinator";
    // A relative path names no folder.
    let relative = w
        .network_action(action, json!({"path":"zigbee2mqtt-data","check_only":true}))
        .await;
    assert_eq!(relative["code"], "invalid_arguments", "{relative}");
    let checked = w
        .network_action(action, json!({"path":path,"check_only":true}))
        .await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    let preflight = &checked["result"]["preflight"];
    assert_eq!(preflight["importable"], true, "{preflight}");
    assert_eq!(preflight["radio"]["holds"], "this_network");
    let summary = &preflight["zigbee2mqtt"];
    assert_eq!(summary["source"], "folder");
    assert_eq!(
        summary["files"],
        json!([
            "configuration.yaml",
            "secret.yaml",
            "devices.yaml",
            "database.db",
            "coordinator_backup.json"
        ])
    );
    // The radio's own tables name a second emulated device the database does not know.
    assert_eq!(
        (
            summary["devices"].clone(),
            summary["described"].clone(),
            summary["named"].clone()
        ),
        (json!(4), json!(2), json!(2)),
        "{summary}"
    );
    assert_eq!(
        (summary["groups"].clone(), summary["group_members"].clone()),
        (json!(1), json!(2))
    );
    assert_eq!(summary["configured_reportings"], 2);
    assert_eq!(summary["base_topic"], "zigbee2mqtt");
    // Home Assistant discovery was on: every device keeps the entities Zigbee2MQTT published.
    assert_eq!(summary["home_assistant_identities"], 4);
    assert_eq!(
        summary["left_out"]["not_described_devices"],
        json!(["0x00158d00010203aa", "0x00124b0000000002"])
    );
    assert_eq!(summary["left_out"]["group_members_waiting"], 1);
    // Nothing of the files' secrets is in the report.
    let text = checked.to_string();
    assert!(
        !text.contains("not-a-real-password")
            && !text.contains(&hex::encode(held.network_key.key.bytes()))
    );
    assert!(w.resources().await.is_empty(), "a check changes nothing");

    let imported = w
        .network_action(action, json!({"path":path,"source_retired":true}))
        .await;
    assert_eq!(imported["status"], "succeeded", "{imported}");
    assert_eq!(imported["result"]["radio_written"], false, "{imported}");
    assert_eq!(
        imported["result"]["records_left_out"],
        json!({"group_members":1,"groups":[]})
    );
    // The folder on the host stays as it was.
    assert!(folder.join("coordinator_backup.json").exists());
    // Each device's Zigbee2MQTT identity is kept with the records, with its provenance.
    {
        let db = rusqlite::Connection::open_with_flags(
            w.dir.path().join("data").join("zeesm.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let network = uuid::Uuid::parse_str(NETWORK).unwrap();
        let mut rows = db
            .prepare("SELECT ieee,source,key,value FROM external_identities WHERE network=?1 ORDER BY ieee")
            .unwrap()
            .query_map([network.as_bytes().as_slice()], |r| {
                Ok(format!(
                    "{} {} {} {}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rows.sort();
        assert_eq!(
            rows,
            [
                "0x00124b0000000001",
                "0x00124b0000000002",
                "0x00158d0001020399",
                "0x00158d00010203aa"
            ]
            .map(|ieee| format!("{ieee} zigbee2mqtt base_topic zigbee2mqtt"))
        );
        let provenance: Value = serde_json::from_str(
            &db.query_row(
                "SELECT body FROM external_identity_imports WHERE network=?1 AND source='zigbee2mqtt'",
                [network.as_bytes().as_slice()],
                |r| r.get::<_, String>(0),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(provenance["input"], "folder");
        assert_eq!(provenance["devices"], 4);
        assert_eq!(provenance["operation_id"], imported["operation_id"]);
    }
    let relay = z2m_resource(&w, "0x00124b0000000001").await;
    assert_eq!(
        (relay["name"].clone(), relay["custom_name"].clone()),
        (json!("Hall/switch"), json!(true))
    );
    assert_eq!(relay["interview"], "complete", "{relay}");
    assert_eq!(
        relay["availability"], "unavailable",
        "unavailable until heard: {relay}"
    );
    let switch = relay["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["endpoint"] == 1
                && c["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["id"] == "zeesm.switch")
        })
        .unwrap_or_else(|| panic!("no switch on endpoint 1: {relay}"))
        .clone();
    let weather = z2m_resource(&w, "0x00158d0001020399").await;
    assert_eq!(
        (weather["name"].clone(), weather["interview"].clone()),
        (json!("Bedroom climate"), json!("complete"))
    );
    let waiting = z2m_resource(&w, "0x00158d00010203aa").await;
    assert_eq!(waiting["interview"], "failed");
    // The interview came from Zigbee2MQTT's database, date code included.
    let relay_id = relay["id"].as_str().unwrap();
    let interview = w
        .get(&format!("/api/v1/resources/{relay_id}/interview"))
        .await;
    assert_eq!(
        interview["descriptor"]["identity_bytes"]["6"],
        json!(b"20261001".to_vec()),
        "{interview}"
    );
    assert_eq!(interview["descriptor"]["firmware"], "1.2.3");
    // Groups keep their number and name; the relay's endpoint is a member, unconfirmed until
    // the device reads back.
    let groups = w.get("/api/v1/groups").await["items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(
        (
            groups[0]["name"].clone(),
            groups[0]["zigbee_group_id"].clone()
        ),
        (json!("Downstairs"), json!(5))
    );
    assert_eq!(groups[0]["members"], json!([switch["id"]]));
    assert_eq!(groups[0]["status"], "unknown");
    // The reporting zigbee-herdsman configured, as the gateway's record.
    assert_eq!(
        z2m_reportings(&w, relay_id),
        json!([{"endpoint":1,"cluster":6,"attribute":0,"minimum_interval_s":0,"maximum_interval_s":300}])
    );
    // The network starts on its radio; once the relay is heard it answers a command, without
    // pairing again or an interview being asked for.
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.until("ready", |n| n["state"] == "ready").await;
    let heard = Instant::now();
    while z2m_resource(&w, "0x00124b0000000001").await["availability"] != "online" {
        assert!(
            heard.elapsed() < Wait::from_secs(60),
            "the relay was not heard"
        );
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    let on = w
        .run(
            json!({"kind":"component","id":switch["id"]}),
            "switch.set",
            json!({"on":true}),
            false,
        )
        .await;
    assert_eq!(on["status"], "succeeded", "{on}");
    let relay = z2m_resource(&w, "0x00124b0000000001").await;
    assert_eq!(
        (relay["name"].clone(), relay["interview"].clone()),
        (json!("Hall/switch"), json!("complete"))
    );
    let asked = w.get("/api/v1/operations").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["action"] == "device.interview")
        .count();
    assert_eq!(asked, 0, "no interview operation was needed");
}

/// The archive Zigbee2MQTT's backup download makes goes onto a blank Z-Stack radio: the radio
/// takes the coordinator address, keys and counters past the bound, and the devices keep their
/// interviews, names and group.
#[tokio::test]
async fn a_zigbee2mqtt_data_archive_is_written_onto_a_blank_radio() {
    let dir = tempfile::tempdir().unwrap();
    let radio = znp("blank", &[]).await;
    let spare = znp("occupied", &[]).await;
    let w = World::start(dir, &radio, &spare).await;
    let key: [u8; 16] = rand::random();
    let device_key: [u8; 16] = rand::random();
    let backup = zigbee2mqtt("00124b0012345678", &key, &device_key, Duration::minutes(10));
    let group = json!({"type":"Group","groupID":1,"members":[{"deviceIeeeAddr":"0x00158d0001020305","endpointID":1}],"meta":{}});
    let files = [
        ("configuration.yaml", z2m_configuration(0x0a62, &[0xdd, 0xdd, 0xdd, 0xdd, 0, 0, 0, 1], 15).into_bytes()),
        ("secret.yaml", z2m_secret(&key).into_bytes()),
        ("devices.yaml", b"'0x00158d0001020304':\n  friendly_name: Kitchen climate\n'0x00158d0001020305':\n  friendly_name: Table lamp\n".to_vec()),
        ("database.db", z2m_database("0x00124b0012345678", &[z2m_weather("0x00158d0001020304", 0x1f), z2m_bulb("0x00158d0001020305", 0x8a2b)], &[group]).into_bytes()),
        ("coordinator_backup.json", serde_json::to_vec(&backup).unwrap()),
        ("log/2026-10-13.10-00-00/log.log", b"ignored".to_vec()),
    ];
    let artifact = w.upload(&z2m_zip(&files)).await;
    let action = "backup.import_coordinator";
    let checked = w
        .network_action(action, json!({"artifact_id":artifact,"check_only":true}))
        .await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    let preflight = &checked["result"]["preflight"];
    assert_eq!(preflight["radio"]["holds"], "nothing");
    assert_eq!(preflight["zigbee2mqtt"]["source"], "archive");
    assert_eq!(preflight["zigbee2mqtt"]["described"], 2);
    let imported = w
        .network_action(
            action,
            json!({"artifact_id":artifact,"source_retired":true}),
        )
        .await;
    assert_eq!(imported["status"], "succeeded", "{imported}");
    assert_eq!(imported["result"]["radio_written"], true, "{imported}");
    assert_eq!(
        imported["result"]["records_left_out"],
        json!({"group_members":0,"groups":[]})
    );
    // The applied upload holds the network key in the clear: it leaves the disk at once.
    let blob = w
        .dir
        .path()
        .join("data")
        .join("artifacts")
        .join(format!("{artifact}.blob"));
    assert!(!blob.exists(), "{}", blob.display());
    let lamp = z2m_resource(&w, "0x00158d0001020305").await;
    assert_eq!(
        (lamp["name"].clone(), lamp["interview"].clone()),
        (json!("Table lamp"), json!("complete"))
    );
    let interview = w
        .get(&format!(
            "/api/v1/resources/{}/interview",
            lamp["id"].as_str().unwrap()
        ))
        .await;
    // The Green Power proxy endpoint stays out; the colour range came along.
    assert!(
        interview["descriptor"]["additional_endpoints"]
            .as_array()
            .is_none_or(|e| e.is_empty()),
        "{interview}"
    );
    assert!(
        interview["descriptor"]["interview_attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["cluster"] == 768 && a["attribute"] == 0x400c && a["value"] == 454),
        "{interview}"
    );
    let groups = w.get("/api/v1/groups").await["items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        (
            groups[0]["name"].clone(),
            groups[0]["members"].as_array().unwrap().len()
        ),
        (json!("Living room"), 1)
    );
    let identity = CoordinatorIdentity {
        coordinator_ieee: "0x00124b0012345678".into(),
        extended_pan_id: "0xdddddddd00000001".into(),
        pan_id: 0x0a62,
    };
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config(), &identity, deadline())
            .await
            .unwrap();
    assert_eq!(after.network_key.key.bytes(), &key);
    assert!(after.network_key.frame_counter >= 12_000 + 2_500 + 600_000);
    let child = zeesm::coordinator_backup::Hex([0x00, 0x15, 0x8d, 0x00, 0x01, 0x02, 0x03, 0x04]);
    assert_eq!(key_of(&after, &child), device_key);
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.until("ready", |n| n["state"] == "ready").await;
}

/// Data directories that cannot be taken over as they are change nothing: files that describe
/// different networks, and a directory without its coordinator backup for a blank radio.
#[tokio::test]
async fn zigbee2mqtt_directories_that_cannot_be_taken_over_are_refused_before_any_write() {
    let dir = tempfile::tempdir().unwrap();
    let radio = znp("blank", &[]).await;
    let spare = znp("occupied", &[]).await;
    let folder = dir.path().join("data-folder");
    std::fs::create_dir(&folder).unwrap();
    let key: [u8; 16] = rand::random();
    let w = World::start(dir, &radio, &spare).await;
    let path = folder.to_string_lossy().into_owned();
    let action = "backup.import_coordinator";
    let write = |name: &str, content: Vec<u8>| std::fs::write(folder.join(name), content).unwrap();
    write(
        "configuration.yaml",
        z2m_configuration(0x0a62, &[0xdd, 0xdd, 0xdd, 0xdd, 0, 0, 0, 1], 15).into_bytes(),
    );
    write("devices.yaml", b"{}\n".to_vec());
    write(
        "database.db",
        z2m_database(
            "0x00124b0012345678",
            &[z2m_weather("0x00158d0001020304", 0x1f)],
            &[],
        )
        .into_bytes(),
    );
    // The configuration's network key differs from the coordinator backup's.
    write("secret.yaml", z2m_secret(&[0x55; 16]).into_bytes());
    write(
        "coordinator_backup.json",
        serde_json::to_vec(&zigbee2mqtt(
            "00124b0012345678",
            &key,
            &[0x21; 16],
            Duration::minutes(5),
        ))
        .unwrap(),
    );
    let mismatch = w
        .network_action(action, json!({"path":path,"check_only":true}))
        .await;
    assert_eq!(mismatch["code"], "configuration_mismatch", "{mismatch}");
    assert!(!mismatch.to_string().contains(&hex::encode([0x55u8; 16])));
    // Without its coordinator backup the network can only be taken over from a radio that
    // runs it; this radio is blank.
    write("secret.yaml", z2m_secret(&key).into_bytes());
    std::fs::remove_file(folder.join("coordinator_backup.json")).unwrap();
    let checked = w
        .network_action(action, json!({"path":path,"check_only":true}))
        .await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    let preflight = &checked["result"]["preflight"];
    assert_eq!(preflight["format"], "zigbee2mqtt_configuration");
    assert_eq!(preflight["importable"], false);
    assert_eq!(preflight["refusal"], "coordinator_backup_missing");
    let refused = w
        .network_action(action, json!({"path":path,"source_retired":true}))
        .await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(
        refused["error"]["code"], "coordinator_backup_missing",
        "{refused}"
    );
    assert!(w.network().await["coordinator_identity"].is_null());
    assert!(w.resources().await.is_empty());
    assert!(
        zeesm::backends::znp_formation::Session::open(&radio.config(), deadline())
            .await
            .unwrap()
            .blank
    );
}

/// The host stack's peers whose unique trust-center link key is verified, from their state.
fn verified_peers(peers: &std::path::Path) -> usize {
    std::fs::read_dir(peers)
        .unwrap()
        .filter_map(|entry| std::fs::read(entry.ok()?.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(|peer| peer["net"]["link_key_verified"] == true)
        .count()
}

/// A host-stack network whose four devices have their own link keys moves onto a Z-Stack radio
/// that holds three APS link keys, as SMLIGHT's Z-Stack 3.x.0 build 20260310 on a CC2674P10 does
/// (SLZB-Ultima3, 2026-10-14). The review reads the radio's tables and names the device that
/// keeps only the network key; the accepted move writes exactly that record. The first attempt
/// loses power after its writes and the radio is then erased, as an MT erase left it on the
/// adapter: holding nothing of the move and answering with its factory address. Recovery then
/// returns a fresh review instead of writing again, and the accepted review replaces the
/// unfinished move, takes the coordinator address again and completes.
#[tokio::test]
async fn a_host_stack_network_moves_onto_a_zstack_radio_whose_tables_hold_fewer_keys() {
    let dir = tempfile::tempdir().unwrap();
    let peers = dir.path().join("peers");
    let marker = dir.path().join("powered-off");
    let source = rcp_with(
        dir.path(),
        "light,light,light,light",
        &["--link-key-request"],
    )
    .await;
    let destination = znp(
        "blank",
        &[
            "--table-sizes",
            "300,300,3,3",
            "--power-off-after-restore",
            marker.to_str().unwrap(),
        ],
    )
    .await;
    let w = World::start(dir, &source, &destination).await;
    let created = w
        .network_action("network.create", json!({"channel":20}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    let identity: CoordinatorIdentity =
        serde_json::from_value(ready["coordinator_identity"].clone()).unwrap();
    let permitted = w
        .network_action("network.permit_join", json!({"seconds":120}))
        .await;
    assert_eq!(permitted["status"], "succeeded", "{permitted}");
    let joined = Instant::now();
    while verified_peers(&peers) < 4 {
        assert!(
            joined.elapsed() < Wait::from_secs(120),
            "four lights did not join with their own link keys"
        );
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    let stopped = w.network_action("network.stop", json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let (metadata, body) = w.checkpoint();
    assert_eq!(metadata["backend"], "zhs");
    let saved = Backup::read(&mut body.as_slice()).unwrap();
    let keyed: Vec<String> = saved
        .devices
        .iter()
        .filter(|d| d.link_key.is_some())
        .map(|d| zeesm::backup_native_ember::ieee_text(&d.ieee_address))
        .collect();
    assert_eq!(keyed.len(), 4, "{keyed:?}");
    w.move_to_second().await;

    // The review reads the radio's tables: one of the four keys does not fit.
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    assert_eq!(
        review["radio_tables"],
        json!({"devices":300,"derived_keys":300,"stored_keys":3}),
        "{review}"
    );
    assert_eq!(review["address_written"], true, "{review}");
    let dropped = review["left_out"]["link_keys_dropped"].clone();
    assert_eq!(dropped.as_array().map(Vec::len), Some(1), "{review}");
    assert!(keyed.contains(&dropped[0].as_str().unwrap().to_owned()));
    let accept = |review: &Value| {
        json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]},
            "adopt_radio":review["radio"]})
    };
    // The first attempt loses power at the reset after its writes.
    let interrupted = w
        .run_within(
            json!({"kind":"network","id":NETWORK}),
            "network.recover",
            accept(&review),
            true,
            20000,
        )
        .await;
    assert_eq!(interrupted["status"], "unknown", "{interrupted}");
    assert!(marker.exists(), "the move did not reach its final reset");
    let first = interrupted["operation_id"].as_str().unwrap().to_owned();
    std::fs::remove_file(&marker).unwrap();
    let mut session =
        zeesm::backends::znp_formation::Session::open(&destination.config(), deadline())
            .await
            .unwrap();
    session.erase().await.unwrap();
    drop(session);

    // Recovery reviews the move again, without writing, from the network's own snapshot.
    let again = w.network_action("network.recover", json!({})).await;
    assert_eq!(again["status"], "failed", "{again}");
    assert_eq!(again["error"]["code"], "radio_type_changed", "{again}");
    let review = again["error"]["radio_move"].clone();
    assert_eq!(review["address_written"], true, "{review}");
    assert_eq!(review["left_out"]["link_keys_dropped"], dropped, "{review}");
    assert!(
        zeesm::backends::znp_formation::Session::open(&destination.config(), deadline())
            .await
            .unwrap()
            .blank,
        "the review wrote nothing"
    );
    let moved = w.network_action("network.recover", accept(&review)).await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(
        moved["result"]["restored_operation_id"], moved["operation_id"],
        "{moved}"
    );
    assert_eq!(
        moved["result"]["radio_move"]["left_out"]["link_keys_dropped"], dropped,
        "{moved}"
    );
    let replaced = w.get(&format!("/api/v1/operations/{first}")).await;
    assert_eq!(replaced["status"], "failed", "{replaced}");
    assert_eq!(
        replaced["error"]["code"], "restore_superseded",
        "{replaced}"
    );
    assert_eq!(replaced["error"]["replaced_by"], moved["operation_id"]);

    // The radio holds exactly the reviewed record under the coordinator's address.
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&destination.config(), &identity, deadline())
            .await
            .unwrap();
    assert_eq!(after.identity(), identity);
    assert_eq!(after.devices.len(), saved.devices.len());
    for device in saved.devices.iter().filter(|d| d.link_key.is_some()) {
        let written = after
            .devices
            .iter()
            .find(|d| d.ieee_address == device.ieee_address)
            .unwrap();
        if dropped[0] == zeesm::backup_native_ember::ieee_text(&device.ieee_address) {
            assert!(written.link_key.is_none(), "the left-out key was written");
        } else {
            assert_eq!(
                key_of(&after, &device.ieee_address),
                key_of(&saved, &device.ieee_address)
            );
        }
    }
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
}

/// A configuration file that gives an established network a radio of another type is checked
/// like the same change in the settings: a radio its snapshot can move onto gives the network
/// record that driver, so the move completes; a radio no restore writer serves keeps the network
/// stopped with migration_required, while the daemon starts, until the settings change.
#[tokio::test]
async fn a_configuration_file_that_changes_a_networks_radio_type_is_checked_like_the_settings() {
    let dir = tempfile::tempdir().unwrap();
    let source = znp("blank", &[]).await;
    let destination = rcp(dir.path()).await;
    let mut w = World::start(dir, &source, &destination).await;
    let identity = w.create_run_and_stop().await;
    w.restart_with(|text| {
        text.replace(
            &format!("coordinator_id=\"{FIRST}\""),
            &format!("coordinator_id=\"{SECOND}\""),
        )
    })
    .await;
    let n = w.until("stopped", |n| n["state"] == "stopped").await;
    assert_eq!(n["backend"], "zhs", "{n}");
    assert!(n["diagnostic"].is_null(), "{n}");
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    let moved = w
        .network_action(
            "network.recover",
            json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]}}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");

    // A radio no restore writer serves.
    let third = Uuid::new_v4();
    w.restart_with(|text| {
        format!(
            "{}\n[[coordinators]]\nid=\"{third}\"\nname=\"Test radio\"\nbackend=\"emulator\"\ntransport=\"tcp:127.0.0.1:9\"\n",
            text.replace(
                &format!("coordinator_id=\"{SECOND}\""),
                &format!("coordinator_id=\"{third}\""),
            )
        )
    })
    .await;
    let n = w
        .until("migration diagnostic", |n| {
            n["diagnostic"] == "migration_required"
        })
        .await;
    assert_eq!(n["state"], "stopped", "{n}");
    assert_eq!(n["backend"], "zhs", "the record keeps its radio type: {n}");
    assert_eq!(n["coordinator_identity"], json!(identity), "{n}");
    let start = w.network_action("network.start", json!({})).await;
    assert_eq!(start["code"], "migration_required", "{start}");
    let recover = w.network_action("network.recover", json!({})).await;
    assert_eq!(recover["code"], "migration_required", "{recover}");
    // The settings give the network its radio back.
    w.save(|settings| settings["networks"][0]["coordinator_id"] = json!(SECOND))
        .await;
    let n = w.network().await;
    assert!(n["diagnostic"].is_null(), "{n}");
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
}

/// The network's settings name the radio it moved away from again: Start must not start that
/// radio's copy and offers the move back instead, refusing in the same way while the radio
/// holds an older copy. Returns the network as Start left it.
async fn offered_the_move_back(w: &World, outdated_copy: bool) -> Value {
    let start = w.network_action("network.start", json!({})).await;
    assert_eq!(start["status"], "failed", "{start}");
    assert_eq!(start["error"]["code"], "blank_radio", "{start}");
    let n = w
        .until("move offered", |n| {
            !n["blank_radio"].is_null()
                && n["state"] == "stopped"
                && n["blank_radio"]["outdated_copy"].as_bool().unwrap_or(false) == outdated_copy
        })
        .await;
    assert_eq!(
        n["blank_radio"]["checkpoint"],
        json!({"available":true,"confirmation":"radio_type_changed"}),
        "{n}"
    );
    if outdated_copy {
        assert_eq!(n["blank_radio"]["outdated_copy"], true, "{n}");
        assert_eq!(
            n["blank_radio"]["create_new"],
            json!({"available":false,"reason":"coordinator_not_blank"}),
            "{n}"
        );
        // Captured, the older copy would become the network's checkpoint.
        let captured = w.network_action("network.backup", json!({})).await;
        assert_eq!(captured["status"], "failed", "{captured}");
        assert_eq!(
            captured["error"]["code"], "radio_copy_outdated",
            "{captured}"
        );
    } else {
        assert!(n["blank_radio"].get("outdated_copy").is_none(), "{n}");
    }
    n
}

/// A host-stack network moves onto a Z-Stack radio, runs there and stops, and its settings then
/// name the host stack again (the sequence of the SLZB-Ultima3 on 2026-10-14). The completed
/// move retired the host's record, so Start finds the radio co-processor without the network and
/// offers the move back. A record that survived a move, as an earlier version left it, is an
/// older copy: Start refuses it, a snapshot does not capture it, and the accepted move erases
/// it and writes the Z-Stack checkpoint, so the host stack continues above every counter the
/// Z-Stack radio may have used.
#[tokio::test]
async fn a_host_stack_record_left_behind_by_a_move_never_starts_the_network_again() {
    let dir = tempfile::tempdir().unwrap();
    let source = rcp(dir.path()).await;
    let destination = znp("blank", &[]).await;
    let w = World::start(dir, &source, &destination).await;
    let identity = w.create_run_and_stop().await;
    let record = w
        .dir
        .path()
        .join("data")
        .join("zhs")
        .join(format!("{NETWORK}.json"));
    let before_move = std::fs::read(&record).unwrap();
    w.move_to_second().await;
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    assert!(review.get("replaces_outdated_copy").is_none(), "{review}");
    let moved = w
        .network_action(
            "network.recover",
            json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]},
                "adopt_radio":review["radio"]}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    // The record is retired right after the move's outcome is recorded.
    let retired = Instant::now();
    while record.exists() && retired.elapsed() < Wait::from_secs(5) {
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    assert!(!record.exists(), "the host-stack record outlived the move");
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.until("ready", |n| n["state"] == "ready").await;
    let stopped = w.network_action("network.stop", json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let (metadata, body) = w.checkpoint();
    assert_eq!(metadata["backend"], "znp", "{metadata}");
    let zstack = Backup::read(&mut body.as_slice()).unwrap();

    // The radio co-processor holds nothing of the network: the move back is offered.
    w.save(|settings| settings["networks"][0]["coordinator_id"] = json!(FIRST))
        .await;
    offered_the_move_back(&w, false).await;
    // A record that survived the move is never started.
    std::fs::write(&record, &before_move).unwrap();
    let n = offered_the_move_back(&w, true).await;
    assert_eq!(n["coordinator_identity"], json!(identity), "{n}");
    assert_eq!(std::fs::read(&record).unwrap(), before_move);
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    assert_eq!(review["from_driver"], "znp", "{review}");
    assert_eq!(review["replaces_outdated_copy"], true, "{review}");
    assert_eq!(
        std::fs::read(&record).unwrap(),
        before_move,
        "the review wrote nothing"
    );
    let moved = w
        .network_action(
            "network.recover",
            json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]}}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(moved["result"]["outdated_copy_erased"], true, "{moved}");
    // The host stack reserves from above Z-Stack's saved counters plus its saving margin.
    let written: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    let reserved = written["counter_reserved"].as_u64().unwrap();
    assert!(
        reserved >= u64::from(zstack.network_key.frame_counter) + 2_500,
        "reservation {reserved} is not above Z-Stack's counters ({})",
        zstack.network_key.frame_counter
    );
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
    assert_eq!(ready["coordinator_id"], FIRST, "{ready}");
}

/// A Z-Stack network moves onto the host stack, runs there and stops, and its settings then
/// name the Z-Stack radio again, which still holds the network as it was before the move. Start
/// leaves that older copy alone and offers the move back; the accepted move erases the copy and
/// writes the host stack's checkpoint, so Z-Stack continues above every counter the host stack
/// reserved, and the network starts there.
#[tokio::test]
async fn a_zstack_radio_a_network_moved_away_from_is_offered_the_move_back_instead_of_starting() {
    let dir = tempfile::tempdir().unwrap();
    let source = znp("blank", &[]).await;
    let destination = rcp(dir.path()).await;
    let w = World::start(dir, &source, &destination).await;
    let identity = w.create_run_and_stop().await;
    let (before, _) =
        zeesm::backends::znp_backup::capture_stopped(&source.config(), &identity, deadline())
            .await
            .unwrap();
    w.move_to_second().await;
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    let moved = w
        .network_action(
            "network.recover",
            json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]}}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.until("ready", |n| n["state"] == "ready").await;
    let stopped = w.network_action("network.stop", json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let (metadata, body) = w.checkpoint();
    assert_eq!(metadata["backend"], "zhs", "{metadata}");
    let host = Backup::read(&mut body.as_slice()).unwrap();
    assert!(host.network_key.frame_counter > before.network_key.frame_counter);

    // The Z-Stack radio still holds the network as it was before the move: never started.
    w.save(|settings| settings["networks"][0]["coordinator_id"] = json!(FIRST))
        .await;
    let n = offered_the_move_back(&w, true).await;
    assert_eq!(n["coordinator_identity"], json!(identity), "{n}");
    let (untouched, _) =
        zeesm::backends::znp_backup::capture_stopped(&source.config(), &identity, deadline())
            .await
            .unwrap();
    assert_eq!(
        untouched.network_key.frame_counter, before.network_key.frame_counter,
        "the older copy was started"
    );
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    assert_eq!(review["from_driver"], "zhs", "{review}");
    assert_eq!(review["replaces_outdated_copy"], true, "{review}");
    assert_eq!(review["address_written"], false, "{review}");
    let moved = w
        .network_action(
            "network.recover",
            json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]}}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(moved["result"]["outdated_copy_erased"], true, "{moved}");
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&source.config(), &identity, deadline())
            .await
            .unwrap();
    assert_eq!(after.identity(), identity);
    assert!(after.network_key.key.same(&host.network_key.key));
    assert!(
        after.network_key.frame_counter > host.network_key.frame_counter,
        "Z-Stack continues at {} below the host stack's reservation {}",
        after.network_key.frame_counter,
        host.network_key.frame_counter
    );
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
    assert_eq!(ready["coordinator_id"], FIRST, "{ready}");
}

/// Starts the network on `radio` with `identity` and stops it, which saves its checkpoint.
async fn run_and_stop(w: &World, identity: &CoordinatorIdentity, radio: &str) {
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
    assert_eq!(ready["coordinator_id"], radio, "{ready}");
    let stopped = w.network_action("network.stop", json!({})).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
}

/// The bench sequence of the SLZB-Ultima3 (2026-10-15): a host-stack network moves onto a Z-Stack
/// radio with another factory address, which takes the network's coordinator address; it moves
/// back to the host stack and then onto the Z-Stack radio again, which now holds an older copy
/// under the network's address. The accepted move erases the copy, which leaves Z-Stack at its
/// factory address with its clear-state startup option pending, takes the coordinator address
/// again and writes the host stack's checkpoint; the network starts on Z-Stack with its
/// coordinator identity.
#[tokio::test]
async fn a_network_moves_again_onto_a_zstack_radio_that_holds_an_older_copy_under_its_address() {
    let dir = tempfile::tempdir().unwrap();
    let source = rcp(dir.path()).await;
    // The bench radio's factory address.
    let destination = znp("blank", &["--ieee", "00124b0012345678"]).await;
    let w = World::start(dir, &source, &destination).await;
    let identity = w.create_run_and_stop().await;
    assert_ne!(identity.coordinator_ieee, "0x00124b0012345678");
    let accepted = |review: &Value| json!({"accept_firmware_change":{"from":review["from"],"to":review["to"]}});

    // Onto the Z-Stack radio, which takes the coordinator address.
    w.move_to_second().await;
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    assert_eq!(review["address_written"], true, "{review}");
    let mut accept = accepted(&review);
    accept["adopt_radio"] = review["radio"].clone();
    let moved = w.network_action("network.recover", accept).await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    run_and_stop(&w, &identity, SECOND).await;

    // Back to the host stack.
    w.save(|settings| settings["networks"][0]["coordinator_id"] = json!(FIRST))
        .await;
    offered_the_move_back(&w, false).await;
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    let moved = w.network_action("network.recover", accepted(&review)).await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    run_and_stop(&w, &identity, FIRST).await;
    let (metadata, body) = w.checkpoint();
    assert_eq!(metadata["backend"], "zhs", "{metadata}");
    let host = Backup::read(&mut body.as_slice()).unwrap();

    // Onto the Z-Stack radio again: it holds an older copy under the network's address.
    w.move_to_second().await;
    offered_the_move_back(&w, true).await;
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(refused["error"]["code"], "radio_type_changed", "{refused}");
    let review = refused["error"]["radio_move"].clone();
    assert_eq!(review["replaces_outdated_copy"], true, "{review}");
    assert_eq!(review["address_written"], false, "{review}");
    let moved = w.network_action("network.recover", accepted(&review)).await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(moved["result"]["outdated_copy_erased"], true, "{moved}");
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&destination.config(), &identity, deadline())
            .await
            .unwrap();
    assert_eq!(after.identity(), identity);
    assert!(after.network_key.key.same(&host.network_key.key));
    assert!(
        after.network_key.frame_counter > host.network_key.frame_counter,
        "Z-Stack continues at {} below the host stack's reservation {}",
        after.network_key.frame_counter,
        host.network_key.frame_counter
    );
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
    assert_eq!(ready["coordinator_id"], SECOND, "{ready}");
}

/// A device taken over from a Zigbee2MQTT folder answers a command as soon as the gateway hears
/// it, while the coordinator session completes its interview, which never answers here: when it
/// announces itself at the start, and, on the next start, when its first frame arrives before
/// its address was found (a sleeping device that misses the address request). The session
/// gives it the description it came with at once.
#[tokio::test]
async fn a_taken_over_device_answers_commands_as_soon_as_it_is_heard() {
    let dir = tempfile::tempdir().unwrap();
    let radio = znp_running_with(&[
        "--drop-endpoint-requests",
        "1000",
        "--announce-once",
        "--address-manager",
        "nwk-only",
        "--silent-address-requests",
        "--wake-report",
    ])
    .await;
    let other = znp("blank", &[]).await;
    let found = zeesm::backends::znp_restore::inspect(&radio.config(), deadline())
        .await
        .unwrap();
    let identity = found.identity.unwrap();
    let (held, _) =
        zeesm::backends::znp_backup::capture_stopped(&radio.config(), &identity, deadline())
            .await
            .unwrap();
    let mut backup = serde_json::to_value(&held).unwrap();
    backup["metadata"] = json!({"format":"zigpy/open-coordinator-backup","version":1,"source":"zigbee-herdsman@6.1.0",
        "internal":{"date":(Utc::now()-Duration::minutes(2)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true),"znpVersion":2}});
    let folder = dir.path().join("zigbee2mqtt-data");
    std::fs::create_dir(&folder).unwrap();
    let extended: [u8; 8] = hex::decode(identity.extended_pan_id.trim_start_matches("0x"))
        .unwrap()
        .try_into()
        .unwrap();
    for (name, content) in [
        (
            "configuration.yaml",
            z2m_configuration(identity.pan_id, &extended, held.channel),
        ),
        ("secret.yaml", z2m_secret(held.network_key.key.bytes())),
        (
            "devices.yaml",
            "'0x00124b0000000001':\n  friendly_name: Hall/switch\n".to_owned(),
        ),
        (
            "database.db",
            z2m_database(&identity.coordinator_ieee, &[z2m_relay()], &[]),
        ),
        ("coordinator_backup.json", backup.to_string()),
    ] {
        std::fs::write(folder.join(name), content).unwrap();
    }
    let path = folder.to_string_lossy().into_owned();
    let w = World::start(dir, &radio, &other).await;
    let imported = w
        .network_action(
            "backup.import_coordinator",
            json!({"path":path,"source_retired":true}),
        )
        .await;
    assert_eq!(imported["status"], "succeeded", "{imported}");
    let relay = z2m_resource(&w, "0x00124b0000000001").await;
    let switch = relay["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["endpoint"] == 1
                && c["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["id"] == "zeesm.switch")
        })
        .unwrap_or_else(|| panic!("no switch on endpoint 1: {relay}"))
        .clone();
    for (round, on) in [("announced", true), ("first frame", false)] {
        let started = w.network_action("network.start", json!({})).await;
        assert_eq!(started["status"], "succeeded", "{round}: {started}");
        w.until("ready", |n| n["state"] == "ready").await;
        let heard = Instant::now();
        while z2m_resource(&w, "0x00124b0000000001").await["availability"] != "online" {
            assert!(
                heard.elapsed() < Wait::from_secs(60),
                "{round}: the relay was not heard"
            );
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        let set = w
            .run(
                json!({"kind":"component","id":switch["id"]}),
                "switch.set",
                json!({"on":on}),
                false,
            )
            .await;
        assert_eq!(set["status"], "succeeded", "{round}: {set}");
        let stopped = w.network_action("network.stop", json!({})).await;
        assert_eq!(stopped["status"], "succeeded", "{round}: {stopped}");
    }
}

/// Points the first radio's settings at `radio`, as when another radio is connected in its place.
async fn connect_first(w: &World, radio: &Radio) {
    w.save(|settings| {
        for c in settings["coordinators"].as_array_mut().unwrap() {
            if c["id"] == FIRST {
                c["transport"] = json!(format!("tcp:127.0.0.1:{}", radio.port));
            }
        }
    })
    .await;
}
/// The network the radio holds, read by the backend's own inspection.
async fn held_by(radio: &Radio) -> CoordinatorIdentity {
    zeesm::backup_radio::inspect(&radio.config(), deadline())
        .await
        .unwrap()
        .identity
        .expect("the radio holds a network")
}
/// Start refuses a radio that holds another Zigbee network and reports it with the choice that
/// overwrites it. Returns the network as Start left it.
async fn reported_the_other_network(w: &World, other: &CoordinatorIdentity) -> Value {
    let start = w.network_action("network.start", json!({})).await;
    assert_eq!(start["status"], "failed", "{start}");
    assert_eq!(
        start["error"]["code"], "coordinator_identity_mismatch",
        "{start}"
    );
    let n = w
        .until("other network reported", |n| {
            !n["blank_radio"].is_null() && n["state"] == "stopped"
        })
        .await;
    assert_eq!(n["diagnostic"], "identity_mismatch", "{n}");
    assert_eq!(n["blank_radio"]["other_network"], json!(other), "{n}");
    for choice in ["archive", "create_new"] {
        assert_eq!(
            n["blank_radio"][choice],
            json!({"available":false,"reason":"coordinator_not_blank"}),
            "{n}"
        );
    }
    n
}

/// Another application formed its own network on the network's radio. Start changes nothing
/// on it and reports what it holds; recovery erases it only when the request names it as the
/// radio reports it, then writes the network's checkpoint, and the network runs on the radio.
#[tokio::test]
async fn a_radio_holding_another_network_is_overwritten_only_when_the_request_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let source = znp("blank", &[]).await;
    let spare = znp("blank", &["--ieee", "00124b00000000aa"]).await;
    let w = World::start(dir, &source, &spare).await;
    let identity = w.create_run_and_stop().await;
    let (before, _) =
        zeesm::backends::znp_backup::capture_stopped(&source.config(), &identity, deadline())
            .await
            .unwrap();
    // The same factory address, so the checkpoint restores without a move.
    let occupied = znp("occupied", &[]).await;
    let other = held_by(&occupied).await;
    assert_ne!(other, identity);
    connect_first(&w, &occupied).await;
    let n = reported_the_other_network(&w, &other).await;
    assert_eq!(
        n["blank_radio"]["checkpoint"],
        json!({"available":true}),
        "{n}"
    );
    assert_eq!(held_by(&occupied).await, other, "Start wrote to the radio");

    // Unnamed, or naming another network than the radio holds, nothing is written.
    let refused = w.network_action("network.recover", json!({})).await;
    assert_eq!(
        refused["error"]["code"], "coordinator_not_blank",
        "{refused}"
    );
    assert_eq!(refused["error"]["radio_holds"], json!(other), "{refused}");
    let mut wrong = json!(other);
    wrong["pan_id"] = json!(other.pan_id ^ 1);
    let refused = w
        .network_action("network.recover", json!({"erase_other_network":wrong}))
        .await;
    assert_eq!(
        refused["error"]["code"], "coordinator_not_blank",
        "{refused}"
    );
    assert_eq!(refused["error"]["radio_holds"], json!(other), "{refused}");
    // A network of this gateway gives up its radio through replace_network instead.
    let refused = w
        .network_action(
            "network.recover",
            json!({"erase_other_network":other,"replace_network":NETWORK_B}),
        )
        .await;
    assert_eq!(refused["code"], "invalid_arguments", "{refused}");
    let incomplete = w
        .network_action(
            "network.recover",
            json!({"erase_other_network":{"coordinator_ieee":other.coordinator_ieee}}),
        )
        .await;
    assert_eq!(incomplete["code"], "invalid_arguments", "{incomplete}");
    assert_eq!(
        held_by(&occupied).await,
        other,
        "a refusal wrote to the radio"
    );

    let restored = w
        .network_action("network.recover", json!({"erase_other_network":other}))
        .await;
    assert_eq!(restored["status"], "succeeded", "{restored}");
    assert_eq!(
        restored["result"]["other_network_erased"],
        json!(other),
        "{restored}"
    );
    assert!(
        restored["result"].get("outdated_copy_erased").is_none(),
        "{restored}"
    );
    let (after, _) =
        zeesm::backends::znp_backup::capture_stopped(&occupied.config(), &identity, deadline())
            .await
            .unwrap();
    assert!(zeesm::backup_radio::restored_matches(&before, &after));
    assert!(after.network_key.frame_counter >= before.network_key.frame_counter + 2_500);
    let n = w.network().await;
    assert!(n["blank_radio"].is_null(), "{n}");
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
}

/// A radio with another address holding another network: the move onto it is reviewed with the
/// network it erases named, nothing written, and the request accepting the review names that
/// network again. The radio takes the network's coordinator address.
#[tokio::test]
async fn a_move_onto_a_radio_holding_another_network_names_the_network_it_erases() {
    let dir = tempfile::tempdir().unwrap();
    let source = znp("blank", &[]).await;
    let spare = znp("blank", &["--ieee", "00124b00000000aa"]).await;
    let w = World::start(dir, &source, &spare).await;
    let identity = w.create_run_and_stop().await;
    let occupied = znp("occupied", &["--ieee", "00124b00000000bb"]).await;
    let other = held_by(&occupied).await;
    connect_first(&w, &occupied).await;
    let n = reported_the_other_network(&w, &other).await;
    assert_eq!(
        n["blank_radio"]["checkpoint"],
        json!({"available":true,"confirmation":"radio_changed"}),
        "{n}"
    );
    let review = w
        .network_action("network.recover", json!({"erase_other_network":other}))
        .await;
    assert_eq!(review["error"]["code"], "radio_changed", "{review}");
    assert_eq!(review["error"]["other_network"], json!(other), "{review}");
    let movement = review["error"]["radio_move"].clone();
    assert_eq!(movement["address_written"], true, "{review}");
    assert_eq!(
        held_by(&occupied).await,
        other,
        "the review wrote to the radio"
    );
    let moved = w
        .network_action(
            "network.recover",
            json!({"erase_other_network":other,"adopt_radio":movement["radio"]}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(
        moved["result"]["other_network_erased"],
        json!(other),
        "{moved}"
    );
    assert_eq!(moved["result"]["address_written"], true, "{moved}");
    let started = w.network_action("network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = w.until("ready", |n| n["state"] == "ready").await;
    assert_eq!(ready["coordinator_identity"], json!(identity), "{ready}");
}

/// The radio holds another network of this gateway: erase_other_network never erases it, so its
/// devices keep their coordinator and replace_network stays the way to take its radio.
#[tokio::test]
async fn erase_other_network_never_erases_a_network_of_this_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let first = znp("blank", &[]).await;
    let second = znp("blank", &["--ieee", "00124b00000000aa"]).await;
    let w = World::start_networks(dir, &first, &second, true).await;
    w.create_run_and_stop().await;
    let created = w
        .action_on(NETWORK_B, "network.create", json!({"channel":25}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let started = w.action_on(NETWORK_B, "network.start", json!({})).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = loop {
        let n = w.get(&format!("/api/v1/networks/{NETWORK_B}")).await;
        if n["state"] == "ready" {
            break n;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    };
    let b: CoordinatorIdentity =
        serde_json::from_value(ready["coordinator_identity"].clone()).unwrap();
    let stopped = w.action_on(NETWORK_B, "network.stop", json!({})).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    w.save(|settings| {
        for n in settings["networks"].as_array_mut().unwrap() {
            n["coordinator_id"] = json!(if n["id"] == NETWORK { SECOND } else { FIRST });
        }
    })
    .await;
    reported_the_other_network(&w, &b).await;
    let refused = w
        .network_action("network.recover", json!({"erase_other_network":b}))
        .await;
    assert_eq!(
        refused["error"]["code"], "coordinator_not_blank",
        "{refused}"
    );
    assert_eq!(refused["error"]["held_by"], NETWORK_B, "{refused}");
    assert_eq!(refused["error"]["radio_holds"], json!(b), "{refused}");
    assert_eq!(held_by(&second).await, b, "the refusal wrote to the radio");
}
