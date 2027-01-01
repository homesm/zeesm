//! ZigbeeHostStack (zhs) daemon E2E against the Spinel RCP emulator, whose virtual devices
//! implement MAC/NWK/APS/ZDO/ZCL and Zigbee security independently of the host stack.
#![cfg(feature = "radio-zhs")]
use serde_json::{Value, json};
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};
use uuid::Uuid;
#[path = "support/button_stream.rs"]
mod gp_stream;
#[path = "support/zhs_green_power_proxy.rs"]
mod green_power_proxy_tests;
#[path = "support/zhs_green_power.rs"]
mod green_power_tests;
#[path = "support/zhs_management.rs"]
mod management_tests;
#[path = "support/ports.rs"]
mod ports;
#[path = "support/zhs_protocols.rs"]
mod protocol_tests;
#[path = "support/zhs_reconciliation.rs"]
mod reconciliation_tests;
#[path = "support/zhs_sleepy_ota.rs"]
mod sleepy_ota_tests;
#[path = "support/zhs_touchlink.rs"]
mod touchlink_tests;
#[path = "support/zhs_zigbee_direct.rs"]
mod zigbee_direct_tests;
const NETWORK: &str = "7a3c51a6-5fa4-4f5c-9d0b-2e71f0b0c1d4";
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct World {
    directory: tempfile::TempDir,
    radio: Option<Process>,
    radio_port: u16,
    daemon: Option<Process>,
    config: std::path::PathBuf,
    client: reqwest::Client,
    token: String,
    url: String,
    /// The daemon has started once; only a first start may move to a fresh API port.
    started: bool,
}
impl World {
    async fn start(devices: &str) -> Self {
        Self::start_with(devices, &[]).await
    }
    /// Start with further RCP emulator arguments.
    async fn start_with(devices: &str, extra: &[&str]) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let api = ports::allocate();
        let token = hex::encode(rand::random::<[u8; 32]>());
        let token_file = directory.path().join("token");
        std::fs::write(&token_file, &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let config = directory.path().join("zeesm.toml");
        let mut w = Self {
            directory,
            radio: None,
            // Chosen by the emulator's first start.
            radio_port: 0,
            daemon: None,
            config,
            client: reqwest::Client::builder()
                .pool_idle_timeout(Duration::from_secs(1))
                .build()
                .unwrap(),
            token,
            url: format!("http://127.0.0.1:{api}"),
            started: false,
        };
        w.start_radio_with(devices, extra).await;
        let radio_port = w.radio_port;
        std::fs::write(&w.config, format!("data_dir={:?}\n[device_setup]\nenabled=false\n[host_stack]\nenabled=true\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Host stack\"\nbackend=\"zhs\"\ntransport=\"tcp:127.0.0.1:{radio_port}\"\nmode=\"attach\"\nautostart=false\n", w.directory.path().join("data"), token_file)).unwrap();
        w.restart("stopped").await;
        w
    }
    async fn start_radio(&mut self, devices: &str) {
        self.start_radio_with(devices, &[]).await;
    }
    async fn start_radio_with(&mut self, devices: &str, extra: &[&str]) {
        self.radio.take();
        let state = self.directory.path().join("peers");
        std::fs::create_dir_all(&state).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-rcp-emulator"));
        command
            .args([
                "--devices",
                devices,
                "--seed",
                "7",
                "--report-interval-ms",
                "1000",
                "--state-dir",
            ])
            .arg(&state)
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        // The first start listens on a port it reports; a restart keeps the network's port.
        if self.radio_port == 0 {
            let (child, port) = ports::listen(&mut command, "zeesm-rcp-emulator").await;
            self.radio_port = port;
            self.radio = Some(Process(child));
            return;
        }
        command.args(["--listen", &format!("127.0.0.1:{}", self.radio_port)]);
        self.radio = Some(Process(command.spawn().unwrap()));
        for _ in 0..200 {
            if tokio::net::TcpStream::connect(("127.0.0.1", self.radio_port))
                .await
                .is_ok()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("RCP emulator did not start");
    }
    async fn restart(&mut self, state: &str) {
        self.daemon.take();
        let child = ports::world_daemon(
            &self.config,
            self.directory.path(),
            &mut self.url,
            &mut self.started,
            None,
        )
        .await;
        self.daemon = Some(Process(child));
        self.wait_state(state).await;
    }
    async fn wait_state(&self, state: &str) {
        for _ in 0..400 {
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
        panic!("host-stack network did not reach {state}");
    }
    /// A read, waiting while the daemon's request budget refills (429), as polling tests
    /// under parallel load exhaust it; any other status fails the test.
    async fn get(&self, path: &str) -> Value {
        for _ in 0..100 {
            let r = self
                .client
                .get(format!("{}/api/v1/{path}", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                .unwrap();
            if r.status() == 429 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            assert_eq!(r.status(), 200, "{path}");
            return r.json().await.unwrap();
        }
        panic!("{path}: the request budget did not refill");
    }
    async fn execute(&self, kind: &str, id: &str, action: &str, arguments: Value) -> Value {
        for _ in 0..50 {
            let mut body = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":kind,"id":id},"action":action,"arguments":arguments,"timeout_ms":15000});
            if kind == "network" {
                body["expected_revision"] =
                    self.get(&format!("networks/{id}")).await["revision"].clone();
            }
            let r = self
                .client
                .post(format!("{}/api/v1/operations", self.url))
                .bearer_auth(&self.token)
                .json(&body)
                .send()
                .await
                .unwrap();
            if r.status() == 409 || r.status() == 429 {
                eprintln!(
                    "{action} not admitted yet: {}",
                    r.text().await.unwrap_or_default()
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            let status = r.status();
            assert_eq!(
                status,
                202,
                "{action}: {status} {}",
                r.text().await.unwrap()
            );
            let receipt: Value = r.json().await.unwrap();
            for _ in 0..400 {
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
            panic!("host-stack command timeout");
        }
        panic!("command was not admitted");
    }
    /// Posts an operation request, waiting while the daemon's request budget refills (429);
    /// each attempt is a new request with its own ID and admission deadline.
    async fn send_operation(&self, mut body: Value) -> reqwest::Response {
        for _ in 0..100 {
            body["request_id"] = json!(Uuid::new_v4());
            body["admit_before"] =
                json!((chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc3339());
            let r = self
                .client
                .post(format!("{}/api/v1/operations", self.url))
                .bearer_auth(&self.token)
                .json(&body)
                .send()
                .await
                .unwrap();
            if r.status() != 429 {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the request budget did not refill");
    }
    /// Admit an operation without waiting for it; its operation ID.
    async fn submit(
        &self,
        kind: &str,
        id: &str,
        action: &str,
        arguments: Value,
        timeout_ms: u64,
    ) -> String {
        let body = json!({"target":{"kind":kind,"id":id},"action":action,"arguments":arguments,"timeout_ms":timeout_ms});
        let r = self.send_operation(body).await;
        assert_eq!(r.status(), 202, "{action}");
        r.json::<Value>().await.unwrap()["operation_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    async fn finished(&self, operation: &str) -> Value {
        for _ in 0..600 {
            let op = self.get(&format!("operations/{operation}")).await;
            if !matches!(op["status"].as_str(), Some("queued" | "running")) {
                return op;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("operation {operation} did not end");
    }
    /// Run an action at its target's current revision, and wait for its end.
    async fn execute_current(&self, kind: &str, id: &str, action: &str, arguments: Value) -> Value {
        let mut body = json!({"target":{"kind":kind,"id":id},"action":action,"arguments":arguments,"timeout_ms":15000});
        body["expected_revision"] = self.get(&format!("{kind}s/{id}")).await["revision"].clone();
        let r = self.send_operation(body).await;
        let status = r.status();
        let receipt: Value = r.json().await.unwrap_or(Value::Null);
        assert_eq!(status, 202, "{action}: {receipt}");
        loop {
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
    }
    /// Admit an operation on a network or another target with an operation deadline of
    /// `timeout_ms`, waiting while another operation holds it; its operation ID.
    async fn admit(
        &self,
        kind: &str,
        id: &str,
        action: &str,
        arguments: Value,
        timeout_ms: u64,
    ) -> String {
        for _ in 0..50 {
            let mut body = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":kind,"id":id},"action":action,"arguments":arguments,"timeout_ms":timeout_ms});
            if kind == "network" {
                body["expected_revision"] =
                    self.get(&format!("networks/{id}")).await["revision"].clone();
            }
            let r = self
                .client
                .post(format!("{}/api/v1/operations", self.url))
                .bearer_auth(&self.token)
                .json(&body)
                .send()
                .await
                .unwrap();
            if r.status() == 409 || r.status() == 429 {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            let status = r.status();
            let text = r.text().await.unwrap();
            assert_eq!(status, 202, "{action}: {status} {text}");
            let receipt: Value = serde_json::from_str(&text).unwrap();
            return receipt["operation_id"].as_str().unwrap().to_owned();
        }
        panic!("{action} was not admitted");
    }
    /// Run an operation with an operation deadline of `timeout_ms` and wait for its end.
    async fn execute_within(
        &self,
        kind: &str,
        id: &str,
        action: &str,
        arguments: Value,
        timeout_ms: u64,
    ) -> Value {
        let operation = self.admit(kind, id, action, arguments, timeout_ms).await;
        self.finished(&operation).await
    }
    async fn devices(&self, count: usize) -> Vec<Value> {
        for _ in 0..1200 {
            let r = self.get("resources").await;
            let items = r["items"].as_array().unwrap();
            if items.len() == count
                && items.iter().all(|d| {
                    d["availability"] == "online" && !d["components"].as_array().unwrap().is_empty()
                })
            {
                return items.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "host-stack devices were not joined and interviewed: {}",
            self.get("resources").await
        );
    }
    fn state(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.state_path()).unwrap()).unwrap()
    }
    fn state_path(&self) -> std::path::PathBuf {
        self.directory
            .path()
            .join(format!("data/zhs/{NETWORK}.json"))
    }
    /// An emulated device's persisted state, by its position in `--devices`.
    fn peer(&self, index: usize) -> Value {
        let path = self
            .directory
            .path()
            .join(format!("peers/peer-{index}.json"));
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }
    /// Stop the daemon in order (SIGTERM), as a service manager does, and wait for it.
    #[cfg(unix)]
    async fn shutdown(&mut self) {
        let mut process = self.daemon.take().expect("daemon running");
        // SAFETY: signals a child process this test started and still owns.
        assert_eq!(
            unsafe { libc::kill(process.0.id() as i32, libc::SIGTERM) },
            0
        );
        for _ in 0..400 {
            if let Some(status) = process.0.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the daemon did not shut down");
    }
    /// Wait until the observed `property` of `resource` has the `expected` value.
    /// Wait for a reading of `property` observed after `since`.
    async fn reported_after(
        &self,
        resource: &Value,
        property: &str,
        since: chrono::DateTime<chrono::Utc>,
    ) {
        let id = resource["id"].as_str().unwrap();
        let suffix = format!("/{property}");
        for _ in 0..800 {
            let state = self.get(&format!("resources/{id}/state")).await;
            if state["items"].as_array().unwrap().iter().any(|i| {
                i["path"].as_str().is_some_and(|p| p.ends_with(&suffix))
                    && i["observation"]["observed_at"]
                        .as_str()
                        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                        .is_some_and(|t| t > since)
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "no {property} reading for {id} after {since}: {}",
            self.get(&format!("resources/{id}/state")).await
        );
    }
    async fn reading(&self, resource: &Value, property: &str, expected: Value) {
        let id = resource["id"].as_str().unwrap();
        let suffix = format!("/{property}");
        for _ in 0..400 {
            let state = self.get(&format!("resources/{id}/state")).await;
            if state["items"].as_array().unwrap().iter().any(|i| {
                i["path"].as_str().is_some_and(|p| p.ends_with(&suffix))
                    && i["observation"]["quality"] == "known"
                    && i["observation"]["value"] == expected
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "no {property}={expected} reading for {id}: {}",
            self.get(&format!("resources/{id}/state")).await
        );
    }
}

#[tokio::test]
async fn host_stack_creates_a_network_joins_devices_controls_them_and_survives_restarts() {
    // The sleepy sensor ignores requests after the daemon restarts, as a sleeping device does.
    let mut w = World::start_with("light,sensor", &["--quiet-after-reconnect"]).await;
    let op = w
        .execute(
            "network",
            NETWORK,
            "network.create",
            json!({"channel":15,"pan_id":4242}),
        )
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let state = w.state();
    assert_eq!(state["channel"], 15);
    assert_eq!(state["pan_id"], 4242);
    assert_eq!(state["ieee"], "0x00124b0000000001");
    // A second creation never replaces the stored network.
    let revision = w.get(&format!("networks/{NETWORK}")).await["revision"].clone();
    let again = w.client.post(format!("{}/api/v1/operations", w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":"network","id":NETWORK},"action":"network.create","arguments":{"channel":20},"timeout_ms":15000,"expected_revision":revision}))
        .send().await.unwrap();
    assert_eq!(again.status(), 409);
    assert_eq!(
        again.json::<Value>().await.unwrap()["code"],
        "network_already_owned"
    );
    assert_eq!(w.state()["network_key"], state["network_key"]);

    assert_eq!(
        w.execute("network", NETWORK, "network.start", json!({}))
            .await["status"],
        "succeeded"
    );
    w.wait_state("ready").await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["coordinator_identity"]["pan_id"], 4242);
    assert!(
        network["firmware"].as_str().unwrap().starts_with("zhs/"),
        "{network}"
    );
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":120})
        )
        .await["status"],
        "succeeded"
    );
    let devices = w.devices(2).await;
    let light = devices
        .iter()
        .find(|d| d["model"] == "RCP light")
        .expect("light interviewed")
        .clone();
    let sensor = devices
        .iter()
        .find(|d| d["model"] != "RCP light")
        .expect("sensor interviewed")
        .clone();

    // Control the router and observe the state it reports back.
    let output = light["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == "zeesm.switch")
        })
        .unwrap()
        .clone();
    let on = w
        .execute(
            "component",
            output["id"].as_str().unwrap(),
            "switch.set",
            json!({"on":true}),
        )
        .await;
    assert_eq!(on["status"], "succeeded", "{on}");
    w.reading(&light, "on", json!(true)).await;
    let off = w
        .execute(
            "component",
            output["id"].as_str().unwrap(),
            "switch.set",
            json!({"on":false}),
        )
        .await;
    assert_eq!(off["status"], "succeeded", "{off}");
    w.reading(&light, "on", json!(false)).await;
    // The radio co-processor's last-hop LQI arrives with the report; RSSI stays unknown.
    let light_id = light["id"].as_str().unwrap();
    let signal = w.get(&format!("resources/{light_id}/signal")).await;
    assert_eq!(signal["lqi"], 200, "{signal}");
    assert_eq!(signal["rssi"], Value::Null, "{signal}");
    // The sleepy sensor's periodic report arrives through its parent poll cycle.
    w.reading(&sensor, "temperature", json!(21.5)).await;

    let joined = w.state();
    assert_eq!(joined["devices"].as_array().unwrap().len(), 2);
    let reserved = joined["counter_reserved"].as_u64().unwrap();
    assert!(reserved >= 4096);

    // Restarting the daemon keeps the network, its devices and fresh security counters.
    let restarted = chrono::Utc::now();
    w.restart("stopped").await;
    let started = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.wait_state("ready").await;
    let after = w.state();
    assert!(
        after["counter_reserved"].as_u64().unwrap() > reserved,
        "restart reserves a new counter block"
    );
    // Devices would drop frames whose APS counters they saw just before the restart.
    assert_ne!(
        after["aps_next"], joined["aps_next"],
        "restart reserves new APS counters"
    );
    assert_eq!(after["devices"], joined["devices"]);
    w.devices(2).await;
    // Known devices keep their description: the sensor, which no longer answers requests,
    // is not interviewed again, and its reports still arrive after an interview would have
    // given up (about 10 s) and dropped it.
    w.reported_after(
        &sensor,
        "temperature",
        restarted + chrono::Duration::seconds(15),
    )
    .await;
    let on = w
        .execute(
            "component",
            output["id"].as_str().unwrap(),
            "switch.set",
            json!({"on":true}),
        )
        .await;
    assert_eq!(on["status"], "succeeded", "{on}");
    w.reading(&light, "on", json!(true)).await;

    // Restarting the radio co-processor reconnects without reforming the network; both
    // devices keep their stored description, and the light, a router, answers the reads of
    // its values sent at attach.
    w.start_radio("light,sensor").await;
    w.wait_state("ready").await;
    w.devices(2).await;
    let toggle = w
        .execute(
            "component",
            output["id"].as_str().unwrap(),
            "switch.set",
            json!({"on":false}),
        )
        .await;
    assert_eq!(toggle["status"], "succeeded", "{toggle}");
    assert_eq!(w.state()["network_key"], state["network_key"]);
}

#[tokio::test]
async fn host_stack_controls_a_device_while_another_does_not_answer() {
    // Once the daemon restarts, the sleepy sensor drops every request without an APS
    // acknowledgement, as a device out of reach does.
    let mut w = World::start_with("light,sensor", &["--silent-after-reconnect"]).await;
    for (action, arguments) in [
        ("network.create", json!({"channel":15,"pan_id":4242})),
        ("network.start", json!({})),
    ] {
        let op = w.execute("network", NETWORK, action, arguments).await;
        assert_eq!(op["status"], "succeeded", "{action}: {op}");
    }
    w.wait_state("ready").await;
    let op = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":120}),
        )
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let devices = w.devices(2).await;
    let light = devices
        .iter()
        .find(|d| d["model"] == "RCP light")
        .expect("light interviewed")
        .clone();
    let sensor = devices
        .iter()
        .find(|d| d["model"] != "RCP light")
        .expect("sensor interviewed")
        .clone();
    let switch = light["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == "zeesm.switch")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let readable = sensor["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["properties"].as_object().is_some_and(|p| !p.is_empty()))
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    w.restart("stopped").await;
    let op = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    w.wait_state("ready").await;
    w.devices(2).await;

    // The read waits for the sensor until its deadline; the light's command runs beside it
    // instead of behind it.
    let read = w
        .submit("component", &readable, "device.read", json!({}), 8000)
        .await;
    let started = std::time::Instant::now();
    let on = w
        .execute("component", &switch, "switch.set", json!({"on":true}))
        .await;
    let elapsed = started.elapsed();
    assert_eq!(on["status"], "succeeded", "{on}");
    let pending = w.get(&format!("operations/{read}")).await;
    assert_eq!(pending["status"], "running", "{pending}");
    assert!(
        elapsed < Duration::from_secs(4),
        "the light waited {elapsed:?}"
    );
    w.reading(&light, "on", json!(true)).await;
    let read = w.finished(&read).await;
    assert!(
        matches!(read["status"].as_str(), Some("failed" | "unknown")),
        "{read}"
    );
}

#[tokio::test]
async fn host_stack_refuses_to_start_without_a_created_network_and_rejects_another_radio() {
    let w = World::start("light").await;
    let start = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(start["status"], "failed", "{start}");
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_ne!(network["state"], "ready", "{network}");
    assert!(
        !w.directory
            .path()
            .join(format!("data/zhs/{NETWORK}.json"))
            .exists(),
        "no network is formed implicitly"
    );
    if network["state"] != "stopped" {
        w.execute("network", NETWORK, "network.stop", json!({}))
            .await;
        w.wait_state("stopped").await;
    }
    let created = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    // Another radio co-processor address is not accepted as this network's Trust Center.
    let mut state = w.state();
    state["ieee"] = json!("0x00124b00000000ff");
    std::fs::write(
        w.directory.path().join(format!("data/zhs/{NETWORK}.json")),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    let start = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(start["status"], "failed", "{start}");
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_ne!(network["state"], "ready", "{network}");
    assert_eq!(network["diagnostic"], "identity_mismatch", "{network}");
}

#[tokio::test]
async fn host_stack_erases_another_network_only_when_asked() {
    let w = World::start("light").await;
    let path = w.directory.path().join(format!("data/zhs/{NETWORK}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let foreign = json!({"version":1,"ieee":"0x00124b0000000001","channel":11,"pan_id":4369,
        "extended_pan_id":"0xdd0df0adde5eee0e","network_key":"0f0e0d0c0b0a09080706050403020100",
        "key_sequence":0,"tc_link_key":hex::encode(b"ZigBeeAlliance09"),"update_id":0,
        "counter_reserved":8192,"devices":[]});
    std::fs::write(&path, serde_json::to_vec(&foreign).unwrap()).unwrap();
    let refused = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(refused["error"]["code"], "coordinator_not_blank");
    assert_eq!(w.state(), foreign);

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
    let body = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
        "target":{"kind":"network","id":NETWORK},"action":"network.create",
        "arguments":{"channel":15,"erase_existing":true},"timeout_ms":15000,"expected_revision":revision});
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
    let state = w.state();
    assert_eq!(state["channel"], 15);
    assert_ne!(state["network_key"], foreign["network_key"]);
    assert_ne!(state["extended_pan_id"], foreign["extended_pan_id"]);
    assert_eq!(
        w.execute("network", NETWORK, "network.start", json!({}))
            .await["status"],
        "succeeded"
    );
    w.wait_state("ready").await;
}

#[tokio::test]
async fn host_stack_reset_starts_over_and_never_erases_another_network() {
    let w = World::start("light").await;
    let refused = async |action: &str| {
        let revision = w.get(&format!("networks/{NETWORK}")).await["revision"].clone();
        let r = w
            .client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&w.token)
            .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
                "target":{"kind":"network","id":NETWORK},"action":action,"arguments":{},"timeout_ms":15000,"expected_revision":revision}))
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        (status, r.json::<Value>().await.unwrap()["code"].clone())
    };
    let checkpoints = || -> i64 {
        // The gateway's private coordinator snapshots of this network.
        rusqlite::Connection::open(w.directory.path().join("data/zeesm.sqlite"))
            .unwrap()
            .query_row(
                "SELECT count(*) FROM coordinator_checkpoints WHERE network=?1",
                [NETWORK],
                |r| r.get(0),
            )
            .unwrap()
    };
    // The host keeps its networks on the gateway: its radio co-processor holds none to take over.
    let actions = w
        .get(&format!("actions?target_kind=network&target_id={NETWORK}"))
        .await;
    let attach = actions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "network.attach")
        .unwrap()
        .clone();
    assert_eq!(attach["available"], false, "{attach}");
    assert_eq!(attach["unavailable_reason"], "attach_unavailable");
    assert_eq!(
        refused("network.attach").await,
        (422, json!("attach_unavailable"))
    );
    assert_eq!(
        refused("network.reset").await,
        (409, json!("identity_required"))
    );
    let created = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let started = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.wait_state("ready").await;
    let pairing = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(pairing["status"], "succeeded", "{pairing}");
    w.devices(1).await;
    let stopped = w
        .execute("network", NETWORK, "network.stop", json!({}))
        .await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    w.wait_state("stopped").await;
    let saved = tokio::time::Instant::now() + Duration::from_secs(30);
    while checkpoints() == 0 {
        assert!(
            tokio::time::Instant::now() < saved,
            "Stop kept no coordinator snapshot"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let before = w.state();

    let reset = w
        .execute("network", NETWORK, "network.reset", json!({}))
        .await;
    assert_eq!(reset["status"], "succeeded", "{reset}");
    assert_eq!(reset["result"]["radio_erased"], true, "{reset}");
    assert_eq!(reset["result"]["private_snapshots_deleted"], true);
    assert_eq!(reset["result"]["devices_to_pair_again"], 1);
    let after = w.state();
    assert_eq!(after["channel"], 15, "the reset keeps the channel");
    assert_ne!(after["extended_pan_id"], before["extended_pan_id"]);
    assert_ne!(after["network_key"], before["network_key"]);
    assert_eq!(after["devices"], json!([]));
    assert_eq!(checkpoints(), 0);
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(
        network["coordinator_identity"]["extended_pan_id"],
        after["extended_pan_id"]
    );

    // The host's record now names another network than the gateway's: it is never erased.
    let mut foreign = after.clone();
    foreign["extended_pan_id"] = json!("0xdd0df0adde5eee0e");
    std::fs::write(w.state_path(), serde_json::to_vec(&foreign).unwrap()).unwrap();
    let refused = w
        .execute("network", NETWORK, "network.reset", json!({}))
        .await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(refused["error"]["code"], "coordinator_identity_mismatch");
    assert_eq!(w.state(), foreign);
}

#[tokio::test]
async fn host_stack_pairs_a_device_beyond_range_through_a_chosen_router() {
    // The remote light hears only the light, never the coordinator.
    let w = World::start("light,remote").await;
    let op = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let started = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.wait_state("ready").await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["capabilities"]["permit_join_scope"], "network");
    assert_eq!(network["capabilities"]["permit_join_via_router"], true);

    // The light joins the coordinator directly; it joined after the window's broadcast, so
    // its own window stays closed and the remote light cannot join yet.
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    assert_eq!(open["result"]["scope"], "network");
    let light = w.devices(1).await[0].clone();
    assert_eq!(light["model"], "RCP light");
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(
        w.get("resources").await["items"].as_array().unwrap().len(),
        1
    );

    // Through the light: the Trust Center accepts the device the light reports and sends its
    // network key through the light, which also relays everything that follows.
    let through = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60,"via":light["id"]}),
        )
        .await;
    assert_eq!(through["status"], "succeeded", "{through}");
    assert_eq!(through["result"]["scope"], "router");
    assert_eq!(through["result"]["via"], light["id"]);
    let devices = w.devices(2).await;
    let remote = devices
        .iter()
        .find(|d| d["model"] == "RCP remote light")
        .expect("remote light interviewed through the light")
        .clone();
    let output = remote["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == "zeesm.switch")
        })
        .unwrap()
        .clone();
    let on = w
        .execute(
            "component",
            output["id"].as_str().unwrap(),
            "switch.set",
            json!({"on":true}),
        )
        .await;
    assert_eq!(on["status"], "succeeded", "{on}");
    w.reading(&remote, "on", json!(true)).await;
    assert_eq!(w.state()["devices"].as_array().unwrap().len(), 2);

    // The map reads the coordinator's own neighbor table, then the light's: the light is the
    // coordinator's child, and the remote light, heard only through the light, is not listed.
    let scan = w
        .execute("network", NETWORK, "network.map.scan", json!({}))
        .await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    let map = w.get(&format!("networks/{NETWORK}/topology")).await;
    let pages: Vec<&Value> = map["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["kind"] == "neighbors")
        .map(|v| &v["observation"])
        .collect();
    let coordinator = pages
        .iter()
        .find(|p| p["source_address"] == 0)
        .expect("coordinator page");
    assert!(coordinator["error"].is_null(), "{coordinator}");
    let neighbors = coordinator["neighbors"].as_array().unwrap();
    assert_eq!(neighbors.len(), 1, "{coordinator}");
    assert_eq!(neighbors[0]["ieee"], light["external_ids"]["ieee"]);
    assert_eq!(neighbors[0]["device_type"], 1);
    assert_eq!(neighbors[0]["relationship"], 1);
    assert!(neighbors[0]["lqi"].as_u64().unwrap() > 0, "{coordinator}");
    assert!(
        pages
            .iter()
            .any(|p| p["source_ieee"] == light["external_ids"]["ieee"]),
        "the scan continues to the light: {pages:?}"
    );

    // The remote light joined after the first many-to-one route request, so the next one
    // follows within 10 s; the remote light answers with a route record through the light,
    // and later commands carry that source route, which the light checks names it.
    tokio::time::sleep(Duration::from_secs(12)).await;
    for on in [false, true, false] {
        let switched = w
            .execute(
                "component",
                output["id"].as_str().unwrap(),
                "switch.set",
                json!({"on":on}),
            )
            .await;
        assert_eq!(switched["status"], "succeeded", "{switched}");
        w.reading(&remote, "on", json!(on)).await;
    }
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    assert!(w.get(&format!("networks/{NETWORK}")).await["permit_join_via"].is_null());
}

/// The IEEE addresses of the inventory's devices, sorted.
async fn inventory_addresses(w: &World) -> Vec<String> {
    let mut addresses: Vec<String> = w.get("resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["external_ids"]["ieee"].as_str().unwrap().to_owned())
        .collect();
    addresses.sort();
    addresses
}

#[tokio::test]
async fn host_stack_map_scan_never_records_the_coordinator_as_a_device() {
    // The light, a router, lists the coordinator (address 0) as its parent in its neighbor
    // table, and the coordinator answers its own neighbor table itself.
    let mut w = World::start("light").await;
    let op = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let started = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.wait_state("ready").await;
    let coordinator =
        w.get(&format!("networks/{NETWORK}")).await["coordinator_identity"]["coordinator_ieee"]
            .as_str()
            .unwrap()
            .to_owned();
    assert_eq!(coordinator, w.state()["ieee"]);
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let light = w.devices(1).await[0].clone();
    let light_ieee = light["external_ids"]["ieee"].as_str().unwrap().to_owned();
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");

    let scan = w
        .execute("network", NETWORK, "network.map.scan", json!({}))
        .await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    // The coordinator's link to the light and the light's to the coordinator.
    assert_eq!(scan["result"]["links_observed"], 2, "{scan}");
    assert_eq!(scan["result"]["failed_pages"], 0, "{scan}");
    let map = w.get(&format!("networks/{NETWORK}/topology")).await;
    let pages: Vec<&Value> = map["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["kind"] == "neighbors")
        .map(|v| &v["observation"])
        .collect();
    // The coordinator's own page: its address, its IEEE address and the light as its child.
    let own = pages
        .iter()
        .find(|p| p["source_address"] == 0)
        .expect("coordinator page");
    assert_eq!(own["source_ieee"], coordinator, "{own}");
    assert!(own["error"].is_null(), "{own}");
    let neighbors = own["neighbors"].as_array().unwrap();
    assert_eq!(neighbors.len(), 1, "{own}");
    assert_eq!(neighbors[0]["ieee"], light_ieee);
    assert_eq!(neighbors[0]["device_type"], 1);
    assert_eq!(neighbors[0]["relationship"], 1);
    // The light's page names the coordinator as its parent.
    let router = pages
        .iter()
        .find(|p| p["source_ieee"] == light_ieee)
        .expect("light page");
    assert!(router["error"].is_null(), "{router}");
    let parent = &router["neighbors"].as_array().unwrap()[..];
    assert_eq!(parent.len(), 1, "{router}");
    assert_eq!(parent[0]["ieee"], coordinator);
    assert_eq!(parent[0]["address"], 0);
    assert_eq!(parent[0]["device_type"], 0);
    assert_eq!(parent[0]["relationship"], 0);

    // A device learned from the coordinator's own answer would be interviewed and recorded
    // within moments of the scan; the inventory keeps exactly the paired light meanwhile.
    let watched = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < watched {
        assert_eq!(
            inventory_addresses(&w).await,
            vec![light_ieee.clone()],
            "the coordinator {coordinator} is not a device: {}",
            w.get("resources").await
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // A record of the coordinator that an earlier build left in the inventory is dropped
    // when the gateway starts, and stays dropped.
    w.daemon.take();
    let stray = Uuid::new_v4();
    let db = rusqlite::Connection::open(w.directory.path().join("data/zeesm.sqlite")).unwrap();
    db.execute(
        "INSERT INTO inventory_entries(section,key,body) VALUES('resources',?1,?2)",
        rusqlite::params![
            stray.to_string(),
            json!({"id":stray,"network_id":NETWORK,"revision":"1",
                "name":"Unidentified Zigbee device","interview":"failed",
                "external_ids":{"protocol":"zigbee","scope":NETWORK,"ieee":coordinator},
                "components":[],"availability":"online","manufacturer":"Unknown",
                "model":"Unidentified Zigbee device","profile_id":"unresolved"})
            .to_string()
        ],
    )
    .unwrap();
    drop(db);
    w.restart("stopped").await;
    assert_eq!(inventory_addresses(&w).await, vec![light_ieee.clone()]);
    let db = rusqlite::Connection::open(w.directory.path().join("data/zeesm.sqlite")).unwrap();
    let kept: i64 = db
        .query_row(
            "SELECT count(*) FROM inventory_entries WHERE section='resources' AND key=?1",
            [stray.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 0, "the dropped record is removed from storage");
}

#[tokio::test]
async fn host_stack_admits_a_device_that_holds_an_install_code_only_with_that_code() {
    // The light knows only the key derived from its install code, not the default one.
    let code = "83FED3407A939723A5C639B26916D505C3B5";
    let device = format!("00:12:4b:00:aa:bb:cc:dd:{code}");
    let w = World::start_with("light", &["--install-code", &device]).await;
    let op = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let started = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.wait_state("ready").await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    let support = json!({"short_codes":true,"link_keys":true});
    assert_eq!(network["capabilities"]["install_codes"], support);

    // An ordinary window: the light cannot read the network key it is sent.
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    tokio::time::sleep(Duration::from_secs(4)).await;
    let resources = w.get("resources").await;
    assert!(resources["items"].as_array().unwrap().is_empty());

    // With its code the trust center sends the key under the derived link key; the light
    // joins on its next attempt and is interviewed.
    let label = format!("Z:00124B00AABBCCDD$I:{code}");
    let paired = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60,"install_code":{"code":label}}),
        )
        .await;
    assert_eq!(paired["status"], "succeeded", "{paired}");
    let named = json!({"ieee":"0x00124b00aabbccdd"});
    assert_eq!(paired["result"]["install_code"], named);
    let light = w.devices(1).await[0].clone();
    assert_eq!(light["external_ids"]["ieee"], "0x00124b00aabbccdd");
    assert_eq!(light["model"], "RCP light");
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    // Neither the operation records nor the network state keep the code.
    let operations = w.get("operations").await.to_string().to_lowercase();
    assert!(!operations.contains(&code.to_lowercase()));
    let state = w.state().to_string().to_lowercase();
    assert!(!state.contains(&code.to_lowercase()));
}

#[tokio::test]
async fn host_stack_lets_a_device_leave_and_rejoin_while_pairing_is_closed() {
    // The sleepy sensor keeps the network key: told to leave and rejoin, it asks the
    // coordinator to rejoin with NWK security and keeps reporting while pairing is closed.
    let w = World::start("light,sensor").await;
    let op = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let started = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.wait_state("ready").await;
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let devices = w.devices(2).await;
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    let sensor = devices
        .iter()
        .find(|d| d["model"] == "RCP sensor")
        .unwrap()
        .clone();
    let id = sensor["id"].as_str().unwrap();
    let ieee = sensor["external_ids"]["ieee"].as_str().unwrap().to_owned();
    let short = |w: &World| {
        w.state()["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["ieee"] == ieee.as_str())
            .map(|d| (d["short"].clone(), d["child"].clone()))
    };
    let before = short(&w).expect("sensor in the host stack state");

    let asked = chrono::Utc::now();
    let leave = w
        .execute_current("resource", id, "device.leave", json!({"rejoin":true}))
        .await;
    assert_eq!(leave["status"], "succeeded", "{leave}");
    let left_at = chrono::Utc::now();
    // A sensor whose rejoin failed would leave for good after 10 s and could not join again.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let mut heard = None;
    for _ in 0..100 {
        let signal = w.get(&format!("resources/{id}/signal")).await;
        if let Some(at) = signal["last_heard_at"]
            .as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            && at > left_at + chrono::Duration::seconds(11)
        {
            heard = Some(at);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(heard.is_some(), "the sensor reports again after rejoining");
    assert_eq!(
        short(&w),
        Some(before),
        "same address, still the coordinator's child"
    );
    // The rejoin is recorded as secured; the announcement that followed belongs to it.
    let signal = w.get(&format!("resources/{id}/signal")).await;
    assert_eq!(signal["last_rejoin"]["kind"], "secured_rejoin", "{signal}");
    let at = chrono::DateTime::parse_from_rfc3339(signal["last_rejoin"]["at"].as_str().unwrap())
        .unwrap();
    assert!(at > asked, "{signal}");
    let resources = w.get("resources").await;
    let item = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap()
        .clone();
    assert_eq!(item["availability"], "online", "{item}");
}

/// Independently built Zigbee OTA file for the RCP emulator's OTA client (manufacturer
/// 0x1234, image type 0x5678).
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
async fn host_stack_ota_reply_path_transfers_the_image_and_confirms_the_version() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let w = World::start_with(
        "light",
        &["--ota-client", "--ota-received", received.to_str().unwrap()],
    )
    .await;
    let op = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let started = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.wait_state("ready").await;
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let light = w.devices(1).await[0].clone();
    let id = light["id"].as_str().unwrap().to_owned();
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
    // Image Notify, the light's query, its block requests under its own sequence numbers and
    // Upgrade End all travel through the host stack's own frames.
    let op = w
        .execute_current(
            "resource",
            &id,
            "device.ota.update",
            json!({"artifact_id":artifact}),
        )
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["file_version"], 0x0100_0007);
    assert_eq!(op["result"]["previous_file_version"], 0x0100_0000);
    assert_eq!(op["result"]["confirmation"], "device_query");
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
}

#[tokio::test]
async fn host_stack_ota_reaches_a_sleepy_end_device_that_sleeps_through_its_parent_queue() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    // The OTA client is a sleepy sensor that polls every 500 ms, so the host stack holds every
    // answer in its indirect queue until the sensor's next poll. Mid-transfer the sensor
    // sleeps for 9 s, longer than the 7.68 s the queue keeps a frame: the answer waiting for
    // it expires, and it asks again when it wakes.
    let w = World::start_with(
        "sensor",
        &[
            "--ota-client",
            "--ota-received",
            received.to_str().unwrap(),
            "--cues",
            "--sensor-outage-ms",
            "9000",
        ],
    )
    .await;
    let op = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let started = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(started["status"], "succeeded", "{started}");
    w.wait_state("ready").await;
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let sensor = w.devices(1).await[0].clone();
    let id = sensor["id"].as_str().unwrap().to_owned();
    let bytes = ota_image(
        0x0100_0007,
        &(0..400u32).map(|i| (i % 251) as u8).collect::<Vec<_>>(),
    );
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
    let mut body = json!({"request_id":Uuid::new_v4(),
        "admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
        "target":{"kind":"resource","id":id},"action":"device.ota.update",
        "arguments":{"artifact_id":artifact},"timeout_ms":120_000});
    body["expected_revision"] = w.get(&format!("resources/{id}")).await["revision"].clone();
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let operation = response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Once a fifth of the image is through, the sensor goes to sleep.
    let mut transferring = false;
    for _ in 0..600 {
        let op = w.get(&format!("operations/{operation}")).await;
        if op["progress"]["stage"] == "transferring"
            && op["progress"]["completed"].as_u64().unwrap() >= 200
        {
            transferring = true;
            break;
        }
        assert_eq!(op["status"], "running", "{op}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(transferring, "the transfer did not get under way");
    std::fs::write(w.directory.path().join("peers").join("sensor-outage"), b"").unwrap();
    let mut op = Value::Null;
    for _ in 0..1200 {
        op = w.get(&format!("operations/{operation}")).await;
        if op["status"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["file_version"], 0x0100_0007);
    assert_eq!(op["result"]["confirmation"], "device_query");
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
    // The block whose answer expired while the sensor slept was asked for and sent again.
    let transfer = &op["result"]["transfer"];
    assert!(
        transfer["repeated_blocks"].as_u64().unwrap() >= 1,
        "{transfer}"
    );
    assert_eq!(transfer["sent_bytes"], bytes.len());
}

/// The temperature observation of `resource`.
async fn temperature_observation(w: &World, resource: &Value) -> Value {
    let id = resource["id"].as_str().unwrap();
    let state = w.get(&format!("resources/{id}/state")).await;
    state["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| {
            i["path"]
                .as_str()
                .is_some_and(|p| p.ends_with("/temperature"))
        })
        .map(|i| i["observation"].clone())
        .unwrap_or_else(|| panic!("no temperature observation for {id}: {state}"))
}
/// An observation's revision, which the API serves as a decimal string.
fn observation_revision(observation: &Value) -> u64 {
    observation["revision"]
        .as_str()
        .and_then(|r| r.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("observation without a revision: {observation}"))
}
/// One page of `GET /api/v1/logs?{query}`, waiting while the request budget refills.
async fn log_page(w: &World, query: &str) -> Value {
    for _ in 0..50 {
        let response = w
            .client
            .get(format!("{}/api/v1/logs?{query}", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap();
        if response.status() == 429 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        assert_eq!(response.status(), 200, "logs?{query}");
        return response.json().await.unwrap();
    }
    panic!("logs?{query}: the request budget did not refill");
}
/// Every retained warning and error line of the daemon log, oldest first.
async fn warning_lines(w: &World) -> Vec<Value> {
    let (mut lines, mut after) = (vec![], "0".to_owned());
    for _ in 0..16 {
        let page = log_page(w, &format!("level=warn&limit=250&after={after}")).await;
        let items = page["items"].as_array().unwrap();
        lines.extend(items.iter().cloned());
        if page["more"] != true {
            return lines;
        }
        after = page["next_after"].as_str().unwrap().to_owned();
    }
    panic!("more warning pages than the log ring holds");
}

/// A sleepy device checks in and at once sends 100 temperature reports, but it never
/// acknowledges the coordinator's Check-in Response, neither at the MAC nor at the APS layer.
/// The host stack keeps reading frames while that reply waits for the device: every report
/// becomes exactly one observation, the reply's failed delivery is logged as a warning, and
/// the network and its radio link stay up and keep carrying commands.
#[tokio::test]
async fn host_stack_unacknowledged_reply_during_a_report_flood_keeps_the_link_and_every_report() {
    // The emulated sensor sends no periodic reports: the flood's are its only ones.
    let w = World::start_with("light,sensor", &["--cues", "--reply-flood"]).await;
    let devices = management_tests::joined(&w, 2).await;
    let light = management_tests::light(&devices);
    let sensor = devices
        .iter()
        .find(|d| d["model"] == "RCP sensor")
        .expect("sensor interviewed")
        .clone();
    let ieee = sensor["external_ids"]["ieee"].as_str().unwrap().to_owned();
    // Its one temperature before the flood is the 21.50 °C the gateway read at attach.
    w.reading(&sensor, "temperature", json!(21.5)).await;
    let before = observation_revision(&temperature_observation(&w, &sensor).await);
    std::fs::write(w.directory.path().join("peers").join("reply-flood"), b"").unwrap();
    // Each report, 20.00 to 20.99 °C, raises the revision by exactly one; nothing else does.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let flooded = loop {
        let observation = temperature_observation(&w, &sensor).await;
        let seen = observation_revision(&observation);
        assert!(
            seen <= before + 100,
            "more temperature observations than reports since revision {before}: {observation}"
        );
        if seen == before + 100 {
            break observation;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} of 100 reports observed: {observation}",
            seen.saturating_sub(before)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(flooded["value"], json!(20.99), "{flooded}");
    assert_eq!(flooded["quality"], "known", "{flooded}");
    // The Check-in Response fails once its delivery attempt ends, about 5 s after the
    // check-in: the session's first failed reply, to the sensor, logged as a warning.
    let failed = |line: &Value| {
        let message = line["message"].as_str().unwrap();
        line["level"] == "warn"
            && message.contains("device reply not delivered")
            && message.split_whitespace().any(|t| t == "failed=1")
            && message.contains(ieee.as_str())
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let lines = warning_lines(&w).await;
        if lines.iter().any(&failed) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no failed reply logged: {lines:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["state"], "ready", "{network}");
    // The failure took nothing from the reports: no observation was added or marked stale.
    let kept = temperature_observation(&w, &sensor).await;
    assert_eq!(observation_revision(&kept), before + 100, "{kept}");
    assert_eq!(kept["stale"], false, "{kept}");
    // The link that carried the failed reply still carries commands, and it never ended.
    management_tests::switched(&w, &light, true).await;
    let lines = warning_lines(&w).await;
    let ended = |line: &Value| line["message"].to_string().contains("radio unavailable");
    assert!(!lines.iter().any(ended), "{lines:?}");
}
