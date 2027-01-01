#![cfg(feature = "radio-deconz")]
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-deconz-emulator"));
        command
            .args(["--fragment"])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if fault {
            command.arg("--drop-first-toggle-reply");
        }
        command.args(extra);
        let (radio_child, radio) = ports::listen(&mut command, "zeesm-deconz-emulator").await;
        std::fs::write(&config, format!("schema_version=1\ndata_dir={:?}\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Native deCONZ fixture\"\nbackend=\"deconz\"\ntransport=\"tcp:127.0.0.1:{radio}\"\nmode=\"attach\"\n", dir.path().join("data").to_string_lossy(), token_path.to_string_lossy())).unwrap();
        let mut w = Self {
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
        };
        w.restart().await;
        w
    }
    async fn restart(&mut self) {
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
        for _ in 0..200 {
            if let Ok(r) = self
                .client
                .get(format!("{}/api/v1/resources", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && let Ok(v) = r.json::<Value>().await
                && v["items"][0]["components"]
                    .as_array()
                    .is_some_and(|c| c.len() >= 3)
            {
                let state = self
                    .get(&format!(
                        "/api/v1/resources/{}/state",
                        v["items"][0]["id"].as_str().unwrap()
                    ))
                    .await;
                if state["items"].as_array().is_some_and(|s| {
                    s.len()
                        == v["items"][0]["components"]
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
        panic!("native deCONZ discovery did not finish");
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
        panic!("native deCONZ command did not finish");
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
async fn native_deconz_discovers_controls_and_recovers_two_endpoint_device() {
    let mut w = World::start(false).await;
    let resources = w.get("/api/v1/resources").await;
    let resource = &resources["items"][0];
    assert_eq!(resource["manufacturer"], "zeesm protocol fixture");
    assert_eq!(resource["model"], "deCONZ two-channel relay");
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
    // The data indication trailer carries last-hop LQI and RSSI.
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
            .any(|e| e["kind"] == "protocol_response" && e["source"] == "deconz")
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
async fn native_deconz_lost_toggle_reply_is_unknown_and_never_replayed() {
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
async fn native_deconz_group_changes_require_device_cleanup_and_readback() {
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
    // Each member device has its own reconciliation, in no fixed order; the removed member's
    // holds the group removal.
    let removed = |o: &&Value| o["kind"] == "group" && o["present"] == false;
    let operations = w.get("/api/v1/operations?limit=250").await;
    let reconciled = operations["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["action"] == "device.reconcile")
        .find(|o| {
            o["outcomes"]
                .as_array()
                .is_some_and(|outcomes| outcomes.iter().any(|x| removed(&x)))
        })
        .cloned()
        .unwrap_or_else(|| panic!("no reconciliation removed the group: {operations}"));
    assert_eq!(reconciled["status"], "succeeded", "{reconciled}");
    let removal = reconciled["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(removed)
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
async fn native_deconz_refuses_changed_network_identity_without_resetting_inventory() {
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
        Command::new(env!("CARGO_BIN_EXE_zeesm-deconz-emulator"))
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
        Command::new(env!("CARGO_BIN_EXE_zeesm-deconz-emulator"))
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
async fn native_deconz_bindings_use_paginated_readback_and_survive_restart() {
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
async fn native_deconz_device_and_host_scenes_store_read_recall_and_cleanup() {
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
async fn native_deconz_standard_sensors_and_level_control_use_typed_profiles() {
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
async fn native_deconz_invalid_sensor_values_are_unknown_observations() {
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

/// Emulator arguments that let the coordinator pair through a single router.
const ROUTER_PAIRING: &[&str] = &[];
/// How the coordinator takes install codes: the pairing-audit line for the published example
/// and whether 6-, 8- and 12-byte codes are accepted; `None` without support.
const INSTALL_CODES: Option<(&str, bool)> = None;
#[path = "support/native_pairing.rs"]
mod native_pairing_tests;

#[path = "support/native_network_lifecycle.rs"]
mod network_lifecycle_tests;

#[path = "support/native_ota.rs"]
mod native_ota;
#[path = "support/native_topology.rs"]
mod native_topology;

#[path = "support/deconz_channel.rs"]
mod channel_tests;

const CREATION: network_creation_tests::Spec = network_creation_tests::Spec {
    emulator: env!("CARGO_BIN_EXE_zeesm-deconz-emulator"),
    backend: "deconz",
    config: "",
    key_readback: true,
};
#[path = "support/native_creation.rs"]
mod network_creation_tests;

#[path = "support/native_no_touchlink.rs"]
mod no_touchlink_tests;

const BACKUP: parameter_backup::Spec = parameter_backup::Spec {
    backend: "deconz",
    radio: parameter_backup::Radio::Deconz(env!("CARGO_BIN_EXE_zeesm-deconz-emulator")),
    ieee: "00124b000000c0db",
    other_ieee: "00124b00000000aa",
};
#[path = "support/parameter_backup.rs"]
mod parameter_backup;
#[tokio::test]
async fn deconz_stop_checkpoint_restores_a_replaced_coordinator() {
    parameter_backup::stop_checkpoint_restores_a_replaced_coordinator().await;
}
#[tokio::test]
async fn deconz_radio_with_another_address_takes_the_network_only_when_named() {
    parameter_backup::another_address_takes_the_network_only_when_named().await;
}
#[tokio::test]
async fn deconz_open_export_imports_onto_a_blank_deconz_radio() {
    parameter_backup::open_export_imports_onto_a_blank_radio_of_the_same_type().await;
}
#[tokio::test]
async fn deconz_firmware_without_frame_counter_neither_backs_up_nor_restores() {
    parameter_backup::firmware_without_frame_counter_neither_backs_up_nor_restores().await;
}
#[tokio::test]
async fn deconz_retry_after_a_failed_readback_starts_above_the_counters_it_used() {
    parameter_backup::failed_readback_retry_starts_above_the_counters_it_used().await;
}

const TAKEOVER: takeover_tests::Spec = takeover_tests::Spec {
    emulator: env!("CARGO_BIN_EXE_zeesm-deconz-emulator"),
    backend: "deconz",
    config: "",
    occupied: &[],
    blank: &["--blank"],
    other: &["--pan-id", "4242"],
    checkpoints: true,
};
/// The delivery status the coordinator reports for the unacknowledged reply of the report flood.
/// The APS confirmation reports the device's missing acknowledgement.
const FLOOD_DELIVERY_STATUS: Option<&str> = Some("MAC_NO_ACK (0xe9)");
#[path = "support/native_reply_flood.rs"]
mod reply_flood_tests;
#[path = "support/native_takeover.rs"]
mod takeover_tests;
