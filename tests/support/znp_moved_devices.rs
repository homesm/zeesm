// A device moved between two Z-Stack networks: both emulated coordinators hold a device with
// the same IEEE address, which announces itself (joins) whenever its coordinator connects.

/// Network actions on `id` with its current revision; returns the finished operation.
async fn network_action(w: &World, id: &str, action: &str) -> Value {
    let mut body = request("network", id, action, json!({}));
    body["expected_revision"] = w.get(&format!("/api/v1/networks/{id}")).await["revision"].clone();
    body["timeout_ms"] = json!(15000);
    let accepted = w.submit(&body).await;
    w.complete(accepted["operation_id"].as_str().unwrap()).await
}
/// Save a network's settings with `change` applied, through the settings API.
async fn network_settings(w: &World, network: Value) -> Value {
    let view = w.get("/api/v1/configuration").await;
    let mut body = request(
        "service",
        "daemon",
        "configuration.network.set",
        json!({"network": network}),
    );
    body["expected_revision"] = view["revision"].clone();
    body["timeout_ms"] = json!(30000);
    let accepted = w.submit(&body).await;
    w.complete(accepted["operation_id"].as_str().unwrap()).await
}
/// A second Z-Stack coordinator, Garden, set not to start with the gateway, whose emulated
/// device has the fixture device's IEEE address.
async fn add_garden(w: &World) -> (Process, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-znp-emulator"));
    command
        .args(["--fragment", "--pan-id", "6755"])
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (child, radio) = ports::listen(&mut command, "zeesm-znp-emulator").await;
    let garden = Uuid::new_v4().to_string();
    let added = network_settings(
        w,
        json!({"id":garden,"name":"Garden","backend":"znp","transport":format!("tcp:127.0.0.1:{radio}"),"mode":"attach","autostart":false}),
    )
    .await;
    assert_eq!(added["status"], "succeeded", "{added}");
    (Process(child), garden)
}
/// The device record on `network`, once it is listed.
async fn record_on(w: &World, network: &str) -> Value {
    for _ in 0..300 {
        if let Some(found) = w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["network_id"] == network && r["interview"] == "complete")
        {
            return found.clone();
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("no device joined {network}");
}
async fn until_network(w: &World, id: &str, what: &str, check: impl Fn(&Value) -> bool) {
    for _ in 0..300 {
        if check(&w.get(&format!("/api/v1/networks/{id}")).await) {
            return;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!(
        "network never became {what}: {}",
        w.get(&format!("/api/v1/networks/{id}")).await
    );
}

#[tokio::test]
async fn a_device_that_joins_another_network_leaves_a_stopped_one_and_comes_back_to_it() {
    let w = World::start(false).await;
    let kitchen = w.get("/api/v1/resources").await["items"][0].clone();
    let id = kitchen["id"].as_str().unwrap().to_owned();
    assert_eq!(
        changed(&w, &id, "device.rename", json!({"name": "Kitchen sensor"})).await["status"],
        "succeeded"
    );
    let (_garden_radio, garden) = add_garden(&w).await;
    // Kitchen stops; the device then pairs with Garden.
    let stopped = network_action(&w, NETWORK, "network.stop").await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    let started = network_action(&w, &garden, "network.start").await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let joined = record_on(&w, &garden).await;
    assert_ne!(joined["id"], kitchen["id"]);
    assert_eq!(joined["external_ids"]["ieee"], kitchen["external_ids"]["ieee"]);
    // Its Kitchen record has left, keeping its name.
    let left = w.get(&format!("/api/v1/resources/{id}")).await;
    assert!(left["left_at"].is_string(), "{left}");
    assert_eq!(left["availability"], "unavailable", "{left}");
    assert_eq!(left["name"], "Kitchen sensor");
    // Kitchen starts while Garden runs: the device announces on Kitchen and is back there
    // with its name. Garden, running, keeps its own record.
    let started = network_action(&w, NETWORK, "network.start").await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let mut back = Value::Null;
    for _ in 0..200 {
        back = w.get(&format!("/api/v1/resources/{id}")).await;
        if back["left_at"].is_null() {
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    assert!(back["left_at"].is_null(), "{back}");
    assert_eq!(back["name"], "Kitchen sensor");
    let kept = w
        .get(&format!("/api/v1/resources/{}", joined["id"].as_str().unwrap()))
        .await;
    assert!(kept["left_at"].is_null(), "{kept}");
}

#[tokio::test]
async fn a_saved_network_records_a_device_that_joined_elsewhere_and_deletes_it_on_request() {
    let mut w = World::start(false).await;
    let kitchen = w.get("/api/v1/resources").await["items"][0].clone();
    let id = kitchen["id"].as_str().unwrap().to_owned();
    assert_eq!(
        changed(&w, &id, "device.rename", json!({"name": "Kitchen sensor"})).await["status"],
        "succeeded"
    );
    // Stopped networks that do not start with the gateway are saved after one idle second.
    w.daemon.take();
    let child = ports::world_daemon_with(
        &w.config,
        w._dir.path(),
        &mut w.url,
        &mut w.started,
        None,
        &[("ZEESM_TEST_SAVE_AFTER_SECONDS", "1")],
    )
    .await;
    w.daemon = Some(Process(child));
    until_network(&w, NETWORK, "ready", |n| n["state"] == "ready").await;
    let view = w.get("/api/v1/configuration").await;
    let mut settings = view["configuration"]["networks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == NETWORK)
        .cloned()
        .unwrap();
    settings["autostart"] = json!(false);
    let edited = network_settings(&w, settings).await;
    assert_eq!(edited["status"], "succeeded", "{edited}");
    let (_garden_radio, garden) = add_garden(&w).await;
    let stopped = network_action(&w, NETWORK, "network.stop").await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    until_network(&w, NETWORK, "saved", |n| n["saved"] == true).await;
    // The device pairs with Garden: Kitchen's stored record has left, and Kitchen stays on disk.
    let started = network_action(&w, &garden, "network.start").await;
    assert_eq!(started["status"], "succeeded", "{started}");
    record_on(&w, &garden).await;
    let mut left = Value::Null;
    for _ in 0..100 {
        left = w.get(&format!("/api/v1/resources/{id}")).await;
        if left["left_at"].is_string() {
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    assert!(left["left_at"].is_string(), "{left}");
    assert_eq!(left["availability"], "unavailable", "{left}");
    assert_eq!(left["name"], "Kitchen sensor");
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["saved"],
        true
    );
    // Deleting the record while Kitchen is on disk loads Kitchen and deletes it.
    let mut forget = request("resource", &id, "device.forget", json!({"detach": false}));
    forget["expected_revision"] = left["revision"].clone();
    let deleted = run(&w, forget).await;
    assert_eq!(deleted["status"], "succeeded", "{deleted}");
    assert_eq!(deleted["result"]["local_record_removed"], true, "{deleted}");
    let gone = w
        .client
        .get(format!("{}/api/v1/resources/{id}", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404);
}
