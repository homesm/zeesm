//! Stopped networks move to disk: their settings leave the configuration file and their
//! devices leave memory, yet lists and snapshots still show them, read from storage; any
//! request that needs them loads them back.
use super::*;
use configuration_apply_tests::{accepted, outcome};

/// The daemon saves a stopped network after this many idle seconds (production: 300).
const SAVE_AFTER: &str = "1";

async fn network(w: &World) -> Value {
    w.get(&format!("/api/v1/networks/{NETWORK}")).await
}
/// Save the fixture network's settings with `change` applied, through the settings API.
async fn edit(w: &World, change: impl FnOnce(&mut Value)) -> Value {
    let view = w.get("/api/v1/configuration").await;
    let mut settings = view["configuration"]["networks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == NETWORK)
        .cloned()
        .unwrap();
    change(&mut settings);
    let mut body = request(
        "service",
        "daemon",
        "configuration.network.set",
        json!({"network":settings}),
    );
    body["expected_revision"] = view["revision"].clone();
    body["timeout_ms"] = json!(30000);
    outcome(
        w,
        accepted(w, &body).await["operation_id"].as_str().unwrap(),
    )
    .await
}
async fn lifecycle(w: &World, action: &str) -> Value {
    let mut body = request("network", NETWORK, action, json!({}));
    body["expected_revision"] = network(w).await["revision"].clone();
    body["timeout_ms"] = json!(15000);
    outcome(
        w,
        accepted(w, &body).await["operation_id"].as_str().unwrap(),
    )
    .await
}
async fn until(w: &World, what: &str, check: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..150 {
        let n = network(w).await;
        if check(&n) {
            return n;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("network never became {what}: {}", network(w).await);
}
fn saved_rows(w: &World) -> i64 {
    rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite"))
        .unwrap()
        .query_row("SELECT count(*) FROM saved_networks", [], |r| r.get(0))
        .unwrap()
}
fn file_lists_network(w: &World) -> bool {
    std::fs::read_to_string(&w.config)
        .unwrap()
        .contains(NETWORK)
}
/// The fixture network with devices, set not to start with the gateway, then stopped and
/// saved to disk.
async fn saved_world(devices: usize) -> (World, Vec<Value>) {
    let mut w = World::start_fixture(false, 0, devices).await;
    w.env
        .push(("ZEESM_TEST_SAVE_AFTER_SECONDS".into(), SAVE_AFTER.into()));
    w.restart().await;
    let mut resources = vec![];
    for _ in 0..100 {
        resources = w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .clone();
        if resources.len() == devices {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(resources.len(), devices);
    let edited = edit(&w, |n| n["autostart"] = json!(false)).await;
    assert_eq!(edited["status"], "succeeded", "{edited}");
    let stopped = lifecycle(&w, "network.stop").await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    let saved = until(&w, "saved", |n| n["saved"] == true).await;
    assert_eq!(saved["device_count"], devices, "{saved}");
    (w, resources)
}

#[tokio::test]
async fn a_stopped_network_stays_loaded_while_its_checkpoint_capture_continues() {
    // Each capture takes four seconds, longer than this Stop's window allows.
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-delay-ms", "4000"]).await;
    w.env
        .push(("ZEESM_TEST_SAVE_AFTER_SECONDS".into(), SAVE_AFTER.into()));
    w.restart().await;
    until(&w, "ready", |n| n["state"] == "ready").await;
    let edited = edit(&w, |n| n["autostart"] = json!(false)).await;
    assert_eq!(edited["status"], "succeeded", "{edited}");
    let mut body = request("network", NETWORK, "network.stop", json!({}));
    body["expected_revision"] = network(&w).await["revision"].clone();
    body["timeout_ms"] = json!(1500);
    let stopped = outcome(
        &w,
        accepted(&w, &body).await["operation_id"].as_str().unwrap(),
    )
    .await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "deadline_elapsed",
        "{stopped}"
    );
    let follow = stopped["result"]["checkpoint_follow_up"]
        .as_str()
        .unwrap_or_else(|| panic!("no follow-up: {stopped}"))
        .to_owned();
    // Longer than the save delay: the capture keeps the network in memory.
    tokio::time::sleep(Wait::from_millis(2500)).await;
    let n = network(&w).await;
    assert_ne!(n["saved"], true, "{n}");
    assert_eq!(n["progress"]["stage"], "saving_checkpoint", "{n}");
    assert_eq!(saved_rows(&w), 0);
    // Once the capture is saved, the network moves to disk as usual.
    until(&w, "saved", |n| n["saved"] == true).await;
    let follow = w.get(&format!("/api/v1/operations/{follow}")).await;
    assert_eq!(follow["status"], "succeeded", "{follow}");
    assert_eq!(saved_rows(&w), 1);
}
#[tokio::test]
async fn a_stopped_network_moves_to_disk_and_starts_again_with_its_devices() {
    let (mut w, before) = saved_world(3).await;
    let saved = network(&w).await;
    assert_eq!(saved["state"], "stopped");
    assert_eq!(saved["desired_state"], "stopped");
    // Its devices are still listed, read from storage; its settings left the configuration file.
    let listed_devices = w.get("/api/v1/resources").await["items"].clone();
    assert_eq!(ids(listed_devices.as_array().unwrap()), ids(&before));
    assert!(!file_lists_network(&w));
    assert_eq!(saved_rows(&w), 1);
    let health = w.get("/api/v1/health").await;
    assert_eq!(health["saved_networks"], 1, "{health}");
    assert!(
        health["networks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n["id"] != NETWORK)
    );
    let listed = w.get("/api/v1/networks").await;
    assert!(
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == NETWORK && n["saved"] == true),
        "{listed}"
    );
    // Actions are offered from the saved record without loading it.
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    let offered = |action: &str| {
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == action)
            .cloned()
            .unwrap()
    };
    assert_eq!(offered("network.load")["available"], true, "{actions}");
    assert_eq!(offered("network.start")["available"], true, "{actions}");
    assert_eq!(saved_rows(&w), 1, "discovery does not load a saved network");
    // A restart keeps it on disk, and its devices listed.
    w.launch().await;
    assert_eq!(network(&w).await["saved"], true);
    let listed_devices = w.get("/api/v1/resources").await["items"].clone();
    assert_eq!(ids(listed_devices.as_array().unwrap()), ids(&before));
    assert_eq!(saved_rows(&w), 1);
    // Start loads it and opens the coordinator: the same devices and identities return.
    let started = lifecycle(&w, "network.start").await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let ready = until(&w, "ready", |n| n["state"] == "ready").await;
    assert!(ready.get("saved").is_none(), "{ready}");
    assert!(file_lists_network(&w));
    assert_eq!(saved_rows(&w), 0);
    let after = w.get("/api/v1/resources").await["items"].clone();
    assert_eq!(ids(after.as_array().unwrap()), ids(&before));
}
/// Device and component identities, in a stable order.
fn ids(items: &[Value]) -> Vec<(Value, Vec<Value>)> {
    let mut ids = items
        .iter()
        .map(|r| {
            (
                r["id"].clone(),
                r["components"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c["id"].clone())
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    ids.sort_by_key(|(id, _)| id.to_string());
    ids
}

#[tokio::test]
async fn a_saved_network_counts_toward_the_network_limit() {
    let (w, _) = saved_world(1).await;
    let row: String = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite"))
        .unwrap()
        .query_row(
            "SELECT definition FROM saved_networks WHERE id=?1",
            [NETWORK],
            |r| r.get(0),
        )
        .unwrap();
    let template = serde_json::from_str::<Value>(&row).unwrap()["network"].clone();
    let validate = |count: usize| {
        let mut document: toml::Table =
            std::fs::read_to_string(&w.config).unwrap().parse().unwrap();
        let networks = (0..count)
            .map(|i| {
                let mut n = template.clone();
                n["id"] = json!(Uuid::new_v4());
                n["name"] = json!(format!("Extra {i}"));
                n["transport"] = json!(format!("tcp:127.0.0.1:{}", 20000 + i));
                n.as_object_mut().unwrap().retain(|_, v| !v.is_null());
                toml::Value::try_from(n).unwrap()
            })
            .collect();
        document.insert("networks".into(), toml::Value::Array(networks));
        let body = json!({"document":toml::to_string(&document).unwrap()});
        let (client, url, token) = (w.client.clone(), w.url.clone(), w.token.clone());
        async move {
            client
                .post(format!("{url}/api/v1/configuration/validate"))
                .bearer_auth(token)
                .json(&body)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    // Fifteen more beside the saved one make sixteen; one more than that is refused.
    let fits = validate(zeesm::saved_networks::NETWORK_LIMIT - 1).await;
    assert_eq!(fits["valid"], true, "{fits}");
    let over = validate(zeesm::saved_networks::NETWORK_LIMIT).await;
    assert_eq!(over["valid"], false, "{over}");
    assert!(over.to_string().contains("network_limit"), "{over}");
}

#[tokio::test]
async fn a_network_in_both_the_file_and_storage_loads_with_the_files_settings() {
    let (mut w, before) = saved_world(2).await;
    let row: String = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite"))
        .unwrap()
        .query_row(
            "SELECT definition FROM saved_networks WHERE id=?1",
            [NETWORK],
            |r| r.get(0),
        )
        .unwrap();
    w.daemon.take();
    // As if a provisioning tool (or an interrupted save) put the network back in the file.
    let mut definition = serde_json::from_str::<Value>(&row).unwrap()["network"].clone();
    definition["name"] = json!("Renamed in the file");
    // TOML has no null; absent options are omitted.
    definition
        .as_object_mut()
        .unwrap()
        .retain(|_, v| !v.is_null());
    let mut document: toml::Table = std::fs::read_to_string(&w.config).unwrap().parse().unwrap();
    let networks = document
        .entry("networks")
        .or_insert_with(|| toml::Value::Array(vec![]));
    networks
        .as_array_mut()
        .unwrap()
        .push(toml::Value::try_from(definition).unwrap());
    std::fs::write(&w.config, toml::to_string(&document).unwrap()).unwrap();
    w.launch().await;
    let loaded = network(&w).await;
    assert!(loaded.get("saved").is_none(), "{loaded}");
    assert_eq!(loaded["name"], "Renamed in the file");
    assert_eq!(saved_rows(&w), 0);
    assert_eq!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .len(),
        before.len()
    );
}

#[tokio::test]
async fn saved_networks_keep_their_radio_and_drafts_survive_a_save() {
    let mut w = World::start_fixture(false, 0, 1).await;
    w.env
        .push(("ZEESM_TEST_SAVE_AFTER_SECONDS".into(), SAVE_AFTER.into()));
    w.restart().await;
    let edited = edit(&w, |n| n["autostart"] = json!(false)).await;
    assert_eq!(edited["status"], "succeeded", "{edited}");
    // A draft made before the save still applies afterwards.
    let draft = w.get("/api/v1/configuration").await;
    let stopped = lifecycle(&w, "network.stop").await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    until(&w, "saved", |n| n["saved"] == true).await;
    let current = w.get("/api/v1/configuration").await;
    assert_ne!(current["revision"], draft["revision"]);
    // The saved network keeps its connection: another network cannot take it.
    assert!(!file_lists_network(&w));
    let definition: Value = serde_json::from_str(
        &rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite"))
            .unwrap()
            .query_row(
                "SELECT definition FROM saved_networks WHERE id=?1",
                [NETWORK],
                |r| r.get::<_, String>(0),
            )
            .unwrap(),
    )
    .unwrap();
    let taken = json!({"id":Uuid::new_v4(),"name":"Other","backend":"emulator",
        "transport":definition["network"]["transport"],"mode":"attach","autostart":false});
    let response = w
        .client
        .post(format!("{}/api/v1/configuration/networks/validate", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"network":taken,"base_revision":current["revision"]}))
        .send()
        .await
        .unwrap();
    let review: Value = response.json().await.unwrap();
    assert_eq!(review["valid"], false, "{review}");
    assert!(
        review["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["code"] == "radio_used_by_saved_network"),
        "{review}"
    );
    // The earlier draft, based on the revision before the save, is moved onto the current
    // set of networks instead of failing: its unchanged copy of the saved network loads it.
    let mut settings = draft["configuration"]["networks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == NETWORK)
        .cloned()
        .unwrap();
    settings["name"] = json!("Edited while saved");
    let mut body = request(
        "service",
        "daemon",
        "configuration.network.set",
        json!({"network":settings}),
    );
    body["expected_revision"] = draft["revision"].clone();
    body["timeout_ms"] = json!(30000);
    let applied = outcome(
        &w,
        accepted(&w, &body).await["operation_id"].as_str().unwrap(),
    )
    .await;
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let loaded = network(&w).await;
    assert_eq!(loaded["name"], "Edited while saved");
    assert!(loaded.get("saved").is_none(), "{loaded}");
    assert_eq!(saved_rows(&w), 0);
    // A loaded network that stays stopped goes back to disk after the delay.
    until(&w, "saved again", |n| n["saved"] == true).await;
    assert_eq!(network(&w).await["name"], "Edited while saved");
}

#[tokio::test]
async fn any_number_of_networks_run_at_once() {
    let w = World::start_fixture(false, 0, 1).await;
    // Four more emulated coordinators: five networks run beside each other, more than any
    // earlier resource profile allowed.
    let mut emulators = vec![];
    let mut networks = vec![];
    for n in 2..=5 {
        let radio = port();
        let id = Uuid::new_v4();
        emulators.push(Process(
            Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"))
                .args([
                    "--listen",
                    &format!("127.0.0.1:{radio}"),
                    "--network-id",
                    &id.to_string(),
                    "--devices",
                    "1",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        ));
        let view = w.get("/api/v1/configuration").await;
        let mut body = request(
            "service",
            "daemon",
            "configuration.network.set",
            json!({"network":{"id":id,"name":format!("Network {n}"),"backend":"emulator","transport":format!("tcp:127.0.0.1:{radio}"),"mode":"attach","autostart":false}}),
        );
        body["expected_revision"] = view["revision"].clone();
        body["timeout_ms"] = json!(30000);
        let added = outcome(
            &w,
            accepted(&w, &body).await["operation_id"].as_str().unwrap(),
        )
        .await;
        assert_eq!(added["status"], "succeeded", "{added}");
        networks.push(id);
    }
    for id in &networks {
        let mut body = request("network", &id.to_string(), "network.start", json!({}));
        body["expected_revision"] =
            w.get(&format!("/api/v1/networks/{id}")).await["revision"].clone();
        body["timeout_ms"] = json!(15000);
        let started = outcome(
            &w,
            accepted(&w, &body).await["operation_id"].as_str().unwrap(),
        )
        .await;
        assert_eq!(started["status"], "succeeded", "{started}");
    }
    let runtime = w.get("/api/v1/runtime").await;
    assert_eq!(runtime["networks"]["running"], 5, "{runtime}");
    assert!(
        runtime["networks"].get("running_limit").is_none(),
        "{runtime}"
    );
    // Each of them may also start with the gateway.
    let view = w.get("/api/v1/configuration").await;
    for id in &networks {
        let mut settings = view["configuration"]["networks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == json!(id))
            .cloned()
            .unwrap();
        settings["autostart"] = json!(true);
        let review: Value = w
            .client
            .post(format!("{}/api/v1/configuration/networks/validate", w.url))
            .bearer_auth(&w.token)
            .json(&json!({"network":settings,"base_revision":view["revision"]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(review["valid"], true, "{review}");
    }
}

/// Setup steps cut short by a Stop stay pending while the network is saved and finish after
/// it is loaded and started.
#[tokio::test]
async fn device_setup_waiting_when_a_network_is_saved_finishes_after_it_starts() {
    // Each device command takes 2.5 s, so the setup plan (a binding and reporting for each
    // device, one step at a time per network) is far from done when the network stops.
    let mut w = World::start_fixture(false, 2500, 2).await;
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config.replace(
            "[device_setup]\nenabled=false",
            "[device_setup]\nenabled=true",
        ),
    )
    .unwrap();
    w.env
        .push(("ZEESM_TEST_SAVE_AFTER_SECONDS".into(), SAVE_AFTER.into()));
    w.restart().await;
    let edited = edit(&w, |n| n["autostart"] = json!(false)).await;
    assert_eq!(edited["status"], "succeeded", "{edited}");
    let stopped = lifecycle(&w, "network.stop").await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    let finished = |items: &Value| {
        let items = items.as_array().unwrap();
        let done = |action: &str| {
            items
                .iter()
                .filter(|o| o["action"] == action && o["status"] == "succeeded")
                .count()
        };
        (done("binding.set"), done("reporting.configure"))
    };
    let before = finished(&w.get("/api/v1/operations?limit=250").await["items"]);
    assert!(
        before.0 < 2 || before.1 < 2,
        "setup finished before the stop: {before:?}"
    );
    until(&w, "saved", |n| n["saved"] == true).await;
    // Loaded and started, the network finishes every device's setup.
    let started = lifecycle(&w, "network.start").await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let mut after = before;
    for _ in 0..300 {
        after = finished(&w.get("/api/v1/operations?limit=250").await["items"]);
        if after.0 >= 2 && after.1 >= 2 {
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    assert!(
        after.0 >= 2 && after.1 >= 2,
        "setup did not finish: {after:?}"
    );
    let bindings = w.get("/api/v1/bindings").await["items"].clone();
    let confirmed = bindings
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| {
            b["destination"] == json!({"kind":"network","id":NETWORK}) && b["status"] == "confirmed"
        })
        .count();
    assert!(confirmed >= 2, "{bindings}");
}
