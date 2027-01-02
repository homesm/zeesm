#![cfg(feature = "radio-ezsp")]
use chrono::{Duration, Utc};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration as Wait,
};
use tempfile::TempDir;
use uuid::Uuid;

const NETWORK: &str = "ed977a34-3374-4351-a328-53d363f0a376";
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct World {
    _dir: TempDir,
    config: PathBuf,
    daemon: Option<Process>,
    _radio: Process,
    client: Client,
    url: String,
    token: String,
    /// The daemon has started once; only a first start may move to a fresh API port.
    started: bool,
}
#[path = "support/ports.rs"]
mod ports;
fn port() -> u16 {
    ports::allocate()
}
impl World {
    async fn start(fault: bool) -> Self {
        Self::start_extra(fault, &[]).await
    }
    async fn start_extra(fault: bool, extra: &[&str]) -> Self {
        Self::start_backend(fault, extra, "ezsp").await
    }
    async fn start_backend(fault: bool, extra: &[&str], backend: &str) -> Self {
        let mut w = Self::prepared(fault, extra, backend).await;
        w.restart().await;
        w
    }
    /// A world whose daemon is not started yet.
    async fn prepared(fault: bool, extra: &[&str], backend: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let api = port();
        let token = hex::encode(rand::random::<[u8; 32]>());
        let token_path = dir.path().join("token");
        std::fs::write(&token_path, &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let config = dir.path().join("zeesm.toml");
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"));
        command
            .args(["--fragment"])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if fault {
            command.arg("--drop-first-toggle-reply");
        }
        command.args(extra);
        let (radio_child, radio) = ports::listen(&mut command, "zeesm-ezsp-emulator").await;
        std::fs::write(&config, format!("schema_version=1\ndata_dir={:?}\n[backup]\nautomatic_refresh=false\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Native EZSP fixture\"\nbackend=\"{backend}\"\ntransport=\"tcp:127.0.0.1:{radio}\"\nmode=\"attach\"\n", dir.path().join("data").to_string_lossy(), token_path.to_string_lossy())).unwrap();
        Self {
            _dir: dir,
            config,
            daemon: None,
            _radio: Process(radio_child),
            client: Client::builder()
                // The daemon closes idle keep-alive connections after 5 s; reusing one
                // at that boundary fails the request, so the test client drops them first.
                .pool_idle_timeout(std::time::Duration::from_secs(1))
                .build()
                .unwrap(),
            url: format!("http://127.0.0.1:{api}"),
            token,
            started: false,
        }
    }
    async fn spawn_daemon(&mut self) {
        self.daemon.take();
        let child = ports::world_daemon(
            &self.config,
            self._dir.path(),
            &mut self.url,
            &mut self.started,
            None,
        )
        .await;
        self.daemon = Some(Process(child));
    }
    /// A restart that waits until the first device's interview is complete: for a device
    /// other than the fixture relay (`--device-identity`), whose own settings the fixture does
    /// not report.
    async fn restart_interviewed(&mut self) {
        self.spawn_daemon().await;
        for _ in 0..200 {
            if let Ok(r) = self
                .client
                .get(format!("{}/api/v1/resources", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && let Ok(v) = r.json::<Value>().await
                && v["items"][0]["interview"] == "complete"
            {
                return;
            }
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        panic!("the device's interview did not complete");
    }
    async fn restart(&mut self) {
        self.spawn_daemon().await;
        for _ in 0..200 {
            if let Ok(r) = self
                .client
                .get(format!("{}/api/v1/resources", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && let Ok(v) = r.json::<Value>().await
                // The fixture relay; a commissioned Green Power switch may be listed too.
                && let Some(relay) = v["items"].as_array().and_then(|items| {
                    items.iter().find(|r| {
                        r["components"]
                            .as_array()
                            .is_some_and(|c| c.len() >= 3)
                    })
                })
            {
                let state = self
                    .get(&format!(
                        "/api/v1/resources/{}/state",
                        relay["id"].as_str().unwrap()
                    ))
                    .await;
                if state["items"].as_array().is_some_and(|s| {
                    s.len()
                        == relay["components"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .flat_map(|c| c["capabilities"].as_array().unwrap())
                            .map(|cap| cap["properties"].as_object().unwrap().len())
                            .sum::<usize>()
                        && s.iter().all(|x| x["observation"]["stale"] == false)
                }) {
                    return;
                }
            }
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        panic!("native EZSP discovery did not finish");
    }
    async fn get(&self, path: &str) -> Value {
        let response = self
            .client
            .get(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{path}");
        response.json().await.unwrap()
    }
    async fn submit(&self, request: &Value) -> Value {
        let response = self
            .client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
        response.json().await.unwrap()
    }
    async fn complete(&self, id: &str) -> Value {
        for _ in 0..250 {
            let operation = self.get(&format!("/api/v1/operations/{id}")).await;
            if !["queued", "running"].contains(&operation["status"].as_str().unwrap()) {
                return operation;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("native EZSP command did not finish");
    }
    async fn execute(&self, kind: &str, id: &str, action: &str, arguments: Value) -> Value {
        let accepted = self.submit(&request(kind, id, action, arguments)).await;
        self.complete(accepted["operation_id"].as_str().unwrap())
            .await
    }
    async fn wait_value(&self, resource: &str, component: &str, property: &str, expected: Value) {
        let path = format!("{component}/{property}");
        for _ in 0..200 {
            let state = self
                .get(&format!("/api/v1/resources/{resource}/state"))
                .await;
            if state["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["path"] == path && v["observation"]["value"] == expected)
            {
                return;
            }
            tokio::time::sleep(Wait::from_millis(25)).await;
        }
        panic!("expected observed state was not received");
    }
}
fn request(kind: &str, id: &str, action: &str, arguments: Value) -> Value {
    json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339_opts(chrono::SecondsFormat::Millis,true),"target":{"kind":kind,"id":id},"action":action,"arguments":arguments,"timeout_ms":3000})
}
fn component<'a>(resource: &'a Value, key: &str) -> &'a str {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap()["id"]
        .as_str()
        .unwrap()
}

#[tokio::test]
async fn native_ezsp_discovers_controls_and_recovers_two_endpoint_device() {
    let mut w = World::start(false).await;
    let resources = w.get("/api/v1/resources").await;
    let resource = &resources["items"][0];
    assert_eq!(resource["manufacturer"], "zeesm protocol fixture");
    assert_eq!(resource["model"], "EZSP two-channel relay");
    assert_eq!(resource["profile_id"], "standard.composite");
    let id = resource["id"].as_str().unwrap();
    let interview = w.get(&format!("/api/v1/resources/{id}/interview")).await;
    assert_eq!(interview["descriptor"]["firmware"], "1.2.3");
    assert_eq!(
        interview["descriptor"]["identity_bytes"]["4"],
        json!(b"zeesm protocol fixture".to_vec())
    );
    assert_eq!(interview["endpoints"][0]["profile_id"], 260);
    assert_eq!(interview["endpoints"][0]["device_id"], 256);
    assert_eq!(interview["endpoints"][1]["id"], 2);
    let first = component(resource, "output");
    let second = component(resource, "ep2.output");
    let temperature = component(resource, "temperature");
    w.wait_value(id, temperature, "temperature", json!(21.5))
        .await;
    // The NCP reports last-hop LQI and RSSI with each incoming message.
    let signal = w.get(&format!("/api/v1/resources/{id}/signal")).await;
    assert!(signal["last_heard_at"].is_string(), "{signal}");
    assert_eq!(signal["lqi"], 200, "{signal}");
    assert_eq!(signal["rssi"], -40, "{signal}");
    assert_eq!(
        signal["reported_by_backend"],
        json!({"lqi":true,"rssi":true}),
        "{signal}"
    );
    let operation = w
        .execute("component", second, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(operation["status"], "succeeded", "{operation}");
    assert!(
        operation["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "protocol_response" && e["source"] == "ezsp")
    );
    w.wait_value(id, second, "on", json!(true)).await;
    w.wait_value(id, first, "on", json!(false)).await;
    assert_eq!(
        w.execute("component", first, "device.read", json!({}))
            .await["status"],
        "succeeded"
    );
    let scan = w
        .execute("network", NETWORK, "diagnostics.scan", json!({}))
        .await;
    assert_eq!(scan["status"], "succeeded");
    assert_eq!(scan["result"]["channel"], 15);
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
    w.restart().await;
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(after["components"], resource["components"]);
    w.wait_value(id, second, "on", json!(true)).await;
}

#[tokio::test]
async fn native_ezsp_lost_toggle_reply_is_unknown_and_never_replayed() {
    let w = World::start_extra(true, &["--announce-once"]).await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let id = r["id"].as_str().unwrap();
    let first = component(r, "output");
    let command = request("component", first, "switch.toggle", json!({}));
    let accepted = w.submit(&command).await;
    let operation = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(operation["status"], "unknown", "{operation}");
    w.wait_value(id, first, "on", json!(true)).await;
    let retried = w.submit(&command).await;
    assert_eq!(retried["operation_id"], accepted["operation_id"]);
    let read = w
        .execute("component", first, "device.read", json!({}))
        .await;
    assert_eq!(read["status"], "succeeded", "{read}");
    w.wait_value(id, first, "on", json!(true)).await;
}

#[tokio::test]
async fn native_ezsp_all_documented_versions_interview_deliver_and_recover() {
    for version in [13, 14, 16, 17, 18, 19] {
        let mut w = World::start_extra(
            false,
            &[
                "--protocol-version",
                &version.to_string(),
                "--announce-once",
            ],
        )
        .await;
        let resources = w.get("/api/v1/resources").await;
        let resource = &resources["items"][0];
        let id = resource["id"].as_str().unwrap();
        let output = component(resource, "ep2.output");
        let operation = w
            .execute("component", output, "switch.toggle", json!({}))
            .await;
        assert_eq!(
            operation["status"], "succeeded",
            "EZSP {version}: {operation}"
        );
        w.wait_value(id, output, "on", json!(true)).await;
        // Version 13 and later versions place last-hop LQI and RSSI differently.
        let signal = w.get(&format!("/api/v1/resources/{id}/signal")).await;
        assert_eq!(signal["lqi"], 200, "EZSP {version}: {signal}");
        assert_eq!(signal["rssi"], -40, "EZSP {version}: {signal}");
        w.restart().await;
        w.wait_value(id, output, "on", json!(true)).await;
        assert_eq!(
            w.execute("component", output, "device.read", json!({}))
                .await["status"],
            "succeeded"
        );
    }
}

#[tokio::test]
async fn native_ezsp_group_changes_require_device_cleanup_and_readback() {
    let mut w = World::start_extra(false, &["--reject-first-group-removal"]).await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let id = r["id"].as_str().unwrap();
    let first = component(r, "output");
    let second = component(r, "ep2.output");
    let created = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Both","zigbee_group_id":87,"members":[first,second]}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let group = created["result"]["group_id"].as_str().unwrap();
    assert_eq!(
        w.execute("group", group, "group.switch.set", json!({"on":true}))
            .await["status"],
        "succeeded"
    );
    w.wait_value(id, first, "on", json!(true)).await;
    w.wait_value(id, second, "on", json!(true)).await;
    let changed = w
        .execute(
            "group",
            group,
            "group.members.set",
            json!({"members":[first]}),
        )
        .await;
    assert_eq!(changed["status"], "failed", "{changed}");
    let before = w.get(&format!("/api/v1/groups/{group}")).await;
    assert_eq!(before["pending_removals"], json!([second]));
    let rejected = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request(
            "group",
            group,
            "group.switch.set",
            json!({"on":false}),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), 409);
    w.restart().await;
    // The pending removal survives the restart, and reconciliation retries it by itself once
    // the network is ready: the device accepts it this time.
    let mut cleared = Value::Null;
    for _ in 0..150 {
        let current = w.get(&format!("/api/v1/groups/{group}")).await;
        if current["pending_removals"] == json!([]) && current["status"] == "confirmed" {
            cleared = current;
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(cleared["confirmed_members"], json!([first]), "{cleared}");
    let operations = w.get("/api/v1/operations?limit=250").await;
    let reconciled = operations["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["action"] == "device.reconcile")
        .cloned()
        .unwrap_or_else(|| panic!("no reconciliation: {operations}"));
    assert_eq!(reconciled["status"], "succeeded", "{reconciled}");
    let removal = reconciled["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == "group" && o["present"] == false)
        .cloned()
        .unwrap_or_else(|| panic!("no group removal: {reconciled}"));
    assert_eq!(removal["status"], "reapplied", "{reconciled}");
    let reconciled = w
        .execute(
            "group",
            group,
            "group.members.set",
            json!({"members":[first]}),
        )
        .await;
    assert_eq!(reconciled["status"], "succeeded", "{reconciled}");
    let after = w.get(&format!("/api/v1/groups/{group}")).await;
    assert_eq!(after["pending_removals"], json!([]));
    assert_eq!(after["confirmed_members"], json!([first]));
    assert_eq!(
        w.execute("group", group, "group.switch.set", json!({"on":false}))
            .await["status"],
        "succeeded"
    );
    w.wait_value(id, first, "on", json!(false)).await;
    w.wait_value(id, second, "on", json!(true)).await;
    assert_eq!(
        w.execute("group", group, "group.remove", json!({})).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn native_ezsp_refuses_changed_network_identity_without_resetting_inventory() {
    let mut w = World::start(false).await;
    let before = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(before["coordinator_identity"]["pan_id"], 6754);
    let resources = w.get("/api/v1/resources").await;
    let first = component(&resources["items"][0], "output");
    let config = zeesm::config::Config::load(&w.config).unwrap();
    let address = config.networks[0].transport.strip_prefix("tcp:").unwrap();
    w._radio.0.kill().unwrap();
    let _ = w._radio.0.wait();
    w._radio.0.wait().unwrap();
    w._radio = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"))
            .args(["--listen", address, "--pan-id", "6755"])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut mismatch = false;
    for _ in 0..50 {
        let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        if network["state"] == "degraded" {
            assert_eq!(
                network["coordinator_identity"],
                before["coordinator_identity"]
            );
            assert!(
                network["error"]
                    .as_str()
                    .unwrap()
                    .contains("identity mismatch")
            );
            mismatch = true;
            break;
        }
        tokio::time::sleep(Wait::from_millis(150)).await;
    }
    assert!(mismatch, "different PAN must not become ready");
    let rejected = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request(
            "component",
            first,
            "switch.set",
            json!({"on":true}),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), 503);
    let unchanged = w.get("/api/v1/resources").await;
    assert_eq!(unchanged["items"][0]["id"], resources["items"][0]["id"]);
    assert_eq!(unchanged["items"][0]["availability"], "unavailable");
    w._radio.0.kill().unwrap();
    let _ = w._radio.0.wait();
    w._radio.0.wait().unwrap();
    w._radio = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"))
            .args(["--listen", address])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut recovered = false;
    for _ in 0..50 {
        let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        if network["state"] == "ready" {
            assert!(network["error"].is_null());
            recovered = true;
            break;
        }
        tokio::time::sleep(Wait::from_millis(150)).await;
    }
    assert!(recovered);
    w.wait_value(
        resources["items"][0]["id"].as_str().unwrap(),
        first,
        "on",
        json!(false),
    )
    .await;
}

#[tokio::test]
async fn native_ezsp_bindings_use_paginated_readback_and_survive_restart() {
    let mut w = World::start(false).await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let first = component(r, "output");
    let second = component(r, "ep2.output");
    let group = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Binding destination","zigbee_group_id":89,"members":[second]}),
        )
        .await;
    assert_eq!(group["status"], "succeeded");
    let group = group["result"]["group_id"].as_str().unwrap();
    let device = w
        .execute(
            "network",
            NETWORK,
            "binding.set",
            json!({"source":first,"cluster":6,"destination":{"kind":"component","id":second}}),
        )
        .await;
    assert_eq!(device["status"], "succeeded", "{device}");
    let device = device["result"]["binding_id"].as_str().unwrap();
    let multicast = w
        .execute(
            "network",
            NETWORK,
            "binding.set",
            json!({"source":first,"cluster":6,"destination":{"kind":"group","id":group}}),
        )
        .await;
    assert_eq!(multicast["status"], "succeeded", "{multicast}");
    let multicast = multicast["result"]["binding_id"].as_str().unwrap();
    assert_eq!(
        w.execute("binding", device, "binding.read", json!({}))
            .await["status"],
        "succeeded"
    );
    w.restart().await;
    assert_eq!(
        w.execute("binding", multicast, "binding.read", json!({}))
            .await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("binding", device, "binding.remove", json!({}))
            .await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("binding", multicast, "binding.remove", json!({}))
            .await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("group", group, "group.remove", json!({})).await["status"],
        "succeeded"
    );
    let unsupported = w
        .execute(
            "network",
            NETWORK,
            "binding.set",
            json!({"source":first,"cluster":0xef00,"destination":{"kind":"component","id":second}}),
        )
        .await;
    assert_eq!(unsupported["status"], "failed", "{unsupported}");
}

#[tokio::test]
async fn native_ezsp_device_and_host_scenes_store_read_recall_and_cleanup() {
    let mut w = World::start(false).await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let resource = r["id"].as_str().unwrap();
    let first = component(r, "output");
    let second = component(r, "ep2.output");
    let group = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Scene lights","zigbee_group_id":90,"members":[first,second]}),
        )
        .await;
    assert_eq!(group["status"], "succeeded");
    let group = group["result"]["group_id"].as_str().unwrap();
    let scene_args = json!({"name":"Evening","execution":"device","group_id":group,"zigbee_scene_id":3,"values":[{"component_id":first,"values":{"on":true}},{"component_id":second,"values":{"on":false}}]});
    let stored = w
        .execute("network", NETWORK, "scene.store", scene_args.clone())
        .await;
    assert_eq!(stored["status"], "succeeded", "{stored}");
    let scene = stored["result"]["scene_id"].as_str().unwrap();
    assert_eq!(
        w.execute("scene", scene, "scene.read", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("scene", scene, "scene.recall", json!({})).await["status"],
        "succeeded"
    );
    w.wait_value(resource, first, "on", json!(true)).await;
    w.wait_value(resource, second, "on", json!(false)).await;
    w.restart().await;
    assert_eq!(
        w.execute("scene", scene, "scene.read", json!({})).await["status"],
        "succeeded"
    );
    let mut changed = scene_args;
    changed["values"] = json!([{"component_id":first,"values":{"on":false}}]);
    let updated = w.execute("scene", scene, "scene.store", changed).await;
    assert_eq!(updated["status"], "succeeded", "{updated}");
    assert_eq!(updated["outcomes"].as_array().unwrap().len(), 2);
    assert_eq!(
        w.execute("scene", scene, "scene.recall", json!({})).await["status"],
        "succeeded"
    );
    w.wait_value(resource, first, "on", json!(false)).await;
    assert_eq!(
        w.execute("scene", scene, "scene.remove", json!({})).await["status"],
        "succeeded"
    );
    let host=w.execute("network",NETWORK,"scene.store",json!({"name":"Host lights","execution":"host","values":[{"component_id":second,"values":{"on":true}}]})).await;
    assert_eq!(host["status"], "succeeded");
    let host = host["result"]["scene_id"].as_str().unwrap();
    let recalled = w.execute("scene", host, "scene.recall", json!({})).await;
    assert_eq!(recalled["status"], "succeeded", "{recalled}");
    w.wait_value(resource, second, "on", json!(true)).await;
    assert_eq!(
        w.execute("scene", host, "scene.remove", json!({})).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn native_ezsp_standard_sensors_and_level_control_use_typed_profiles() {
    let mut w = World::start_extra(false, &["--standard-capabilities"]).await;
    let data = w.get("/api/v1/resources").await;
    let resource = &data["items"][0];
    let id = resource["id"].as_str().unwrap();
    assert_eq!(resource["components"].as_array().unwrap().len(), 8);
    for (property, value) in [
        ("humidity", json!(45.5)),
        ("battery", json!(55.0)),
        ("illuminance", json!(100.0)),
        ("occupancy", json!(true)),
        ("level", json!(127)),
    ] {
        w.wait_value(id, component(resource, property), property, value)
            .await;
    }
    let level = component(resource, "level");
    assert_eq!(
        w.execute(
            "component",
            level,
            "level.set",
            json!({"level":200,"transition_ms":250,"with_on_off":true})
        )
        .await["status"],
        "succeeded"
    );
    w.wait_value(id, level, "level", json!(200)).await;
    w.wait_value(id, component(resource, "output"), "on", json!(true))
        .await;
    assert_eq!(
        w.execute(
            "component",
            level,
            "level.set",
            json!({"level":0,"with_on_off":false})
        )
        .await["status"],
        "succeeded"
    );
    w.wait_value(id, level, "level", json!(0)).await;
    w.wait_value(id, component(resource, "output"), "on", json!(true))
        .await;
    assert_eq!(
        w.execute("component", level, "device.read", json!({}))
            .await["status"],
        "succeeded"
    );
    w.restart().await;
    w.wait_value(id, level, "level", json!(0)).await;
}
#[tokio::test]
async fn native_ezsp_invalid_sensor_values_are_unknown_observations() {
    let w = World::start_extra(
        false,
        &["--standard-capabilities", "--invalid-standard-values"],
    )
    .await;
    let data = w.get("/api/v1/resources").await;
    let resource = &data["items"][0];
    let id = resource["id"].as_str().unwrap();
    let state = w.get(&format!("/api/v1/resources/{id}/state")).await;
    for property in ["humidity", "battery", "illuminance", "level", "temperature"] {
        let path = format!("{}/{property}", component(resource, property));
        let observation = &state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == path)
            .unwrap()["observation"];
        assert!(observation["value"].is_null(), "{observation}");
        assert_eq!(observation["quality"], "unknown");
    }
}

include!("support/reporting.rs");

include!("support/interview.rs");
include!("support/leave.rs");
include!("support/native_shutdown.rs");

#[path = "support/native_features.rs"]
mod native_feature_tests;

#[path = "support/native_color.rs"]
mod native_color_tests;

#[path = "support/native_host_scenes.rs"]
mod host_scene_tests;

#[path = "support/native_device_scenes.rs"]
mod device_scene_tests;

#[path = "support/native_button_events.rs"]
mod button_event_tests;

#[path = "support/green_power.rs"]
mod green_power_tests;
/// Green Power broadcast failures the EZSP emulator models.
const GREEN_POWER_FAILURES: &[&str] = &["refuse"];
use button_event_tests::stream as gp_stream;

/// Emulator arguments that let the coordinator pair through a single router.
const ROUTER_PAIRING: &[&str] = &[];
/// How the coordinator takes install codes: the pairing-audit line for the published example
/// and whether 6-, 8- and 12-byte codes are accepted; `None` without support.
const INSTALL_CODES: Option<(&str, bool)> = Some(("install code 00124b00aabbccdd derived", true));
#[path = "support/native_pairing.rs"]
mod native_pairing_tests;

#[path = "support/native_network_lifecycle.rs"]
mod network_lifecycle_tests;

#[path = "support/native_topology.rs"]
mod native_topology;

#[tokio::test]
async fn ember_driver_name_uses_modern_ezsp_and_shared_device_commands() {
    let w = World::start_backend(false, &["--protocol-version", "19"], "ember").await;
    let resources = w.get("/api/v1/resources").await;
    let resource = &resources["items"][0];
    let component = resource["components"][0]["id"].as_str().unwrap();
    let op = w
        .execute("component", component, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["backend"], "ember");
    // The newest EZSP version zeesm negotiates still runs as Zigbee 3.0: no 4.0 feature is used.
    assert_eq!(network["zigbee_version"], "3.0");
}

#[path = "support/ezsp_backup.rs"]
mod backup_tests;

async fn power_control(w: &World, action: &str) -> Value {
    let mut body = request("network", NETWORK, action, json!({}));
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    let receipt = w.submit(&body).await;
    w.complete(receipt["operation_id"].as_str().unwrap()).await
}
async fn power_save(w: &World, value: i8) {
    let current = w.get("/api/v1/configuration").await;
    let mut config: zeesm::config::Config =
        toml::from_str(current["document"].as_str().unwrap()).unwrap();
    config.networks[0].transmit_power_dbm = Some(value);
    let mut body = request(
        "service",
        "daemon",
        "configuration.network.set",
        json!({"network":config.networks[0]}),
    );
    body["expected_revision"] = current["revision"].clone();
    let receipt = w.submit(&body).await;
    let op = w.complete(receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
}
#[tokio::test]
async fn native_ember_transmit_power_versions_read_back_signed_and_firmware_limited_values() {
    for version in ["13", "14", "16", "17", "18", "19"] {
        let w = World::start_backend(false, &["--protocol-version", version], "ember").await;
        let path = format!("/api/v1/networks/{NETWORK}");
        assert_eq!(w.get(&path).await["capabilities"]["transmit_power_dbm"], 5);
        for (requested, observed) in [(-12, -12), (30, 20)] {
            assert_eq!(
                power_control(&w, "network.stop").await["status"],
                "succeeded"
            );
            power_save(&w, requested).await;
            let op = power_control(&w, "network.start").await;
            assert_eq!(op["status"], "succeeded", "version {version}: {op}");
            let n = w.get(&path).await;
            assert_eq!(n["transmit_power_dbm"], requested);
            assert_eq!(n["capabilities"]["transmit_power_dbm"], observed);
            assert_eq!(n["channel"], 15);
        }
    }
}
#[tokio::test]
async fn native_ember_transmit_power_failure_never_reports_ready_or_an_observed_value() {
    for mode in ["reject", "changed-network", "truncated"] {
        let w = World::start_extra(false, &["--power-mode", mode]).await;
        assert_eq!(
            power_control(&w, "network.stop").await["status"],
            "succeeded"
        );
        power_save(&w, 12).await;
        let op = power_control(&w, "network.start").await;
        assert_eq!(op["status"], "failed", "{mode}: {op}");
        assert_eq!(
            op["error"]["code"], "network_settings_failed",
            "{mode}: {op}"
        );
        let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        assert_ne!(n["state"], "ready", "{mode}: {n}");
        assert!(n["capabilities"].is_null(), "{mode}: stale power evidence");
    }
}

#[path = "support/ezsp_snapshot.rs"]
mod snapshot_tests;

#[path = "support/ezsp_recovery.rs"]
mod recovery_tests;

#[path = "support/ezsp_ota.rs"]
mod ota_tests;

/// A native EmberZNet world whose fixture device is the sleepy OTA client.
async fn sleepy_world(extra: &[&str]) -> World {
    World::start_backend(false, extra, "ember").await
}
#[path = "support/sleepy_ota.rs"]
mod sleepy_ota_tests;

#[path = "support/ezsp_channel.rs"]
mod channel_tests;

#[tokio::test]
async fn native_ezsp_admits_a_sleeping_device_on_its_first_frame_after_restart() {
    // After a restart the NCP no longer knows the sleeping device's address and the device
    // does not announce again; it is admitted from the identity in its first report.
    let mut w = World::start_extra(false, &["--announce-once", "--sleeping-device"]).await;
    w.restart().await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let first = component(r, "output");
    for _ in 0..20 {
        if w.execute("component", first, "switch.set", json!({"on":true}))
            .await["status"]
            == "succeeded"
        {
            w.wait_value(r["id"].as_str().unwrap(), first, "on", json!(true))
                .await;
            return;
        }
        tokio::time::sleep(Wait::from_millis(500)).await;
    }
    panic!("the sleeping device was not admitted after the restart");
}
#[tokio::test]
async fn native_ezsp_reaches_a_router_its_tables_lost_by_a_broadcast_address_request() {
    // After a restart the NCP no longer knows the router's address and the router neither
    // announces nor sends anything: it is found by its answer to a broadcast request.
    let mut w = World::start_extra(false, &["--announce-once", "--unknown-router"]).await;
    w.restart().await;
    let resources = w.get("/api/v1/resources").await;
    let r = &resources["items"][0];
    let first = component(r, "output");
    for _ in 0..20 {
        if w.execute("component", first, "switch.set", json!({"on":true}))
            .await["status"]
            == "succeeded"
        {
            w.wait_value(r["id"].as_str().unwrap(), first, "on", json!(true))
                .await;
            return;
        }
        tokio::time::sleep(Wait::from_millis(500)).await;
    }
    panic!("the router was not reached after the restart");
}
#[path = "support/ezsp_channel_scan.rs"]
mod channel_scan_tests;
#[path = "support/native_rejoin.rs"]
mod rejoin_tests;

#[tokio::test]
async fn native_ezsp_trust_center_accepts_joins_only_while_a_window_is_open() {
    let temp = tempfile::tempdir().unwrap();
    let audit = temp.path().join("trust-center-audit");
    let w = World::start_extra(false, &["--trust-center-audit", audit.to_str().unwrap()]).await;
    let tail = |count: usize| {
        let lines = std::fs::read_to_string(&audit).unwrap_or_default();
        let lines = lines.lines().map(String::from).collect::<Vec<_>>();
        lines[lines.len().saturating_sub(count)..].to_vec()
    };
    // Attach lets Zigbee 3.0 joiners get their trust-center link key, refuses application
    // key requests, leaves the trust center admitting only rejoins and sets the stack, table
    // and end-device configuration.
    assert_eq!(
        tail(11),
        [
            "key requests 51",
            "application key requests 60",
            "policy 02",
            "config 0c=2",
            "config 0d=5",
            "config 05=16",
            "config 19=2",
            "config 11=32",
            "config 12=7680",
            "config 13=8",
            "config 36=300",
        ]
    );
    let resources = w.get("/api/v1/resources").await;
    let router = resources["items"][0]["id"].as_str().unwrap();
    let through = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60,"via":router}),
        )
        .await;
    assert_eq!(through["status"], "succeeded", "{through}");
    // The joining key and the open policy precede the router's window.
    assert_eq!(tail(2), ["transient key", "policy 03"]);
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    assert_eq!(tail(2), ["policy 02", "transient keys cleared"]);
}

#[path = "support/zigbee4_trust_center.rs"]
mod zigbee4_trust_center_tests;

const TOUCHLINK: touchlink_tests::Spec = touchlink_tests::Spec {
    restored: "channel 15",
    unavailable: None,
    receive: Some(("filter 0x0026", "filter none")),
};
#[cfg(feature = "mqtt")]
#[path = "support/ezsp_touchlink_mqtt.rs"]
mod touchlink_mqtt_tests;
#[path = "support/native_touchlink.rs"]
mod touchlink_tests;

const TAKEOVER: takeover_tests::Spec = takeover_tests::Spec {
    emulator: env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"),
    backend: "ember",
    config: "",
    occupied: &[],
    blank: &["--no-network"],
    other: &["--pan-id", "4242"],
    checkpoints: true,
};
/// The delivery status the coordinator reports for the unacknowledged reply of the report flood:
/// none seen. The 100 reports overrun EZSP's 64-frame channel before messageSentHandler, so the
/// reply's wait ends on the lag, an unknown outcome, and nothing is logged for it.
const FLOOD_DELIVERY_STATUS: Option<&str> = None;
#[path = "support/native_reply_flood.rs"]
mod reply_flood_tests;
#[path = "support/native_takeover.rs"]
mod takeover_tests;

/// lookupEui64ByNodeId fails for the device, as it does for a device several hops away that
/// no NCP table holds: the interview and commands still reach it at the address the gateway
/// holds.
#[tokio::test]
async fn native_ezsp_sends_to_a_device_the_ncp_tables_do_not_hold() {
    let w = World::start_extra(false, &["--address-lookup", "not-found"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap();
    let first = component(&resource, "output");
    let op = w
        .execute("component", first, "switch.set", json!({"on": true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    w.wait_value(id, first, "on", json!(true)).await;
}

/// While the NCP itself confirmed the device's address within the last minute (its
/// announcement, the sender EUI64 of its frames from EZSP 14 on, a lookup answer), unicasts go
/// out without the lookupEui64ByNodeId round trip: five commands, no lookup.
#[tokio::test]
async fn native_ezsp_skips_the_address_lookup_while_the_ncp_confirmed_the_mapping() {
    for version in ["19", "13"] {
        let dir = tempfile::tempdir().unwrap();
        let audit = dir.path().join("lookups");
        let path = audit.to_str().unwrap();
        let w = World::start_extra(
            false,
            &["--protocol-version", version, "--lookup-audit", path],
        )
        .await;
        let lookups = || {
            std::fs::read_to_string(&audit)
                .unwrap_or_default()
                .lines()
                .count()
        };
        let before = lookups();
        let resource = w.get("/api/v1/resources").await["items"][0].clone();
        let id = resource["id"].as_str().unwrap();
        let first = component(&resource, "output");
        for on in [true, false, true, false, true] {
            let op = w
                .execute("component", first, "switch.set", json!({"on": on}))
                .await;
            assert_eq!(op["status"], "succeeded", "EZSP {version}: {op}");
        }
        w.wait_value(id, first, "on", json!(true)).await;
        assert_eq!(lookups(), before, "EZSP {version}: lookups were sent");
    }
}

/// An NCP whose every ACK carries nRdy and that once sends an ACK with the reserved bit set:
/// the link stays up, both are counted, and the counts appear in the runtime summary and the
/// coordinator's diagnostic scan.
#[tokio::test]
async fn native_ezsp_counts_not_ready_and_reserved_control_frames_and_keeps_the_link() {
    let w = World::start_extra(false, &["--not-ready-acks", "--reserved-control-once"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let first = component(&resource, "output");
    let op = w
        .execute("component", first, "switch.set", json!({"on": true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let runtime = w.get("/api/v1/runtime").await;
    let network = &runtime["networks"]["items"][0];
    assert_eq!(network["state"], "ready", "{network}");
    let serial = &network["serial_link"];
    assert_eq!(serial["reserved_control"], "1", "{serial}");
    let not_ready: u64 = serial["not_ready"].as_str().unwrap().parse().unwrap();
    assert!(not_ready >= 10, "{serial}");
    let scan = w
        .execute("network", NETWORK, "diagnostics.scan", json!({}))
        .await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    assert_eq!(scan["result"]["serial_link"]["reserved_control"], 1);
    assert!(
        scan["result"]["serial_link"]["not_ready"].as_u64().unwrap() > not_ready,
        "{scan}"
    );
    let lines = reply_flood_tests::warnings(&w).await;
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("connection unavailable") || line.contains("ASH link failed")),
        "{lines:?}"
    );
}

/// Once another device holds the address (the NCP reports a frame from it with that device's
/// EUI64, which clears the earlier device's confirmation, and maps the address to it), a
/// unicast to the earlier device is checked with the NCP again and refused before anything
/// is sent: the address was taken over.
#[tokio::test]
async fn native_ezsp_refuses_a_unicast_to_an_address_the_ncp_gives_another_device() {
    let w = World::start_extra(false, &["--address-lookup", "taken-over"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let first = component(&resource, "output");
    let second = component(&resource, "ep2.output");
    // The first command to endpoint 2 still reaches the device; then its address moves.
    let op = w
        .execute("component", second, "switch.set", json!({"on": true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let refused = w
        .execute("component", first, "switch.set", json!({"on": true}))
        .await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("address changed"),
        "{refused}"
    );
}

/// A response with the overflow bit says the NCP dropped input for lack of buffers: the link
/// stays up, the loss is counted and logged, and subscribers get a lost-input gap.
#[tokio::test]
async fn native_ezsp_overflowed_response_reports_lost_input_and_keeps_the_link() {
    let w = World::start_extra(false, &["--button-events", "--overflow-once"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let second = component(&resource, "ep2.output");
    let mut socket = gp_stream::connect(&w.url, &w.token).await;
    gp_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    // The response to this command carries the overflow bit.
    let op = w
        .execute("component", second, "switch.set", json!({"on": true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let mut gap = Value::Null;
    for _ in 0..20 {
        let event = gp_stream::events(&mut socket, 1).await.remove(0);
        if event["data"]["event"] == "gap" {
            gap = event;
            break;
        }
    }
    assert_eq!(
        gap["data"]["parameters"]["reason"], "coordinator_input_lost",
        "{gap}"
    );
    let lines = reply_flood_tests::warnings(&w).await;
    assert!(
        lines
            .iter()
            .any(|line| line.contains("EZSP NCP dropped input")
                && line.split(' ').any(|field| field == "overflows=1")),
        "{lines:?}"
    );
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["state"], "ready", "{network}");
    let off = w
        .execute("component", second, "switch.set", json!({"on": false}))
        .await;
    assert_eq!(off["status"], "succeeded", "{off}");
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("connection unavailable")),
        "{lines:?}"
    );
}
