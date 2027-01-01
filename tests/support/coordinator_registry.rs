use super::*;
use configuration_apply_tests::{accepted, candidate, outcome};
fn split(config: &zeesm::config::Config) -> Value {
    let mut networks = json!(config.networks);
    let mut radios = vec![];
    for n in networks.as_array_mut().unwrap() {
        let mut c = n.clone();
        c.as_object_mut().unwrap().remove("mode");
        c.as_object_mut().unwrap().remove("autostart");
        c["name"] = json!("Physical radio");
        radios.push(c);
        n["coordinator_id"] = n["id"].clone();
        for key in ["backend", "transport", "serial", "tls", "xbee"] {
            n.as_object_mut().unwrap().remove(key);
        }
    }
    json!({"networks":networks,"coordinators":radios})
}
async fn review(w: &World, settings: &Value, revision: &Value) -> Value {
    let response = w
        .client
        .post(format!("{}/api/v1/configuration/networks/review", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"settings":settings,"base_revision":revision}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    response.json().await.unwrap()
}
async fn save(w: &World, settings: &Value, revision: &Value) -> Value {
    let mut body = request(
        "service",
        "daemon",
        "configuration.networks.set",
        json!({"settings":settings}),
    );
    body["expected_revision"] = revision.clone();
    body["timeout_ms"] = json!(30000);
    let receipt = accepted(w, &body).await;
    outcome(w, receipt["operation_id"].as_str().unwrap()).await
}
async fn stop(w: &World) -> Value {
    let mut body = request("network", NETWORK, "network.stop", json!({}));
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    let receipt = accepted(w, &body).await;
    outcome(w, receipt["operation_id"].as_str().unwrap()).await
}
#[tokio::test]
async fn coordinator_registry_separates_live_network_and_spares_preserving_restart_and_devices() {
    let mut w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let resources = w.get("/api/v1/resources").await["items"].clone();
    let (current, config) = candidate(&w).await;
    let mut settings = split(&config);
    let spare = Uuid::new_v4().to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    settings["coordinators"].as_array_mut().unwrap().push(json!({"id":spare,"name":"Spare radio","backend":"emulator","transport":format!("tcp:{}",listener.local_addr().unwrap())}));
    let report = review(&w, &settings, &current["revision"]).await;
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["restart_required"], false);
    let op = save(&w, &settings, &current["revision"]).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    // The registry is gateway-wide configuration: configuration authority limited to one
    // network sees only the radio serving it and cannot probe another radio.
    let issued: Value = w.client.post(format!("{}/api/v1/credentials", w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":"network-settings","scopes":["read","configuration.manage"],"networks":[NETWORK]}))
        .send().await.unwrap().json().await.unwrap();
    let scoped = issued["token"].as_str().unwrap().to_owned();
    let radios = |summary: Value| -> Vec<Value> {
        summary["coordinators"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|c| c["radios"].as_array().unwrap().clone())
            .map(|r| r["id"].clone())
            .collect()
    };
    let listed = |token: String| {
        let w = &w;
        async move {
            w.client
                .get(format!("{}/api/v1/runtime", w.url))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    assert!(radios(listed(w.token.clone()).await).contains(&json!(spare)));
    let limited = radios(listed(scoped.clone()).await);
    assert_eq!(limited, vec![json!(NETWORK)], "{limited:?}");
    let probe = |token: String| {
        let (w, spare) = (&w, spare.clone());
        async move {
            w.client
                .post(format!("{}/api/v1/radio-checks/{spare}", w.url))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(probe(scoped).await, 403);
    // The administrator reaches the check, which has no firmware to read on an emulator.
    assert_eq!(probe(w.token.clone()).await, 409);
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_name"],
        "Physical radio"
    );
    assert!(
        tokio::time::timeout(Wait::from_millis(200), listener.accept())
            .await
            .is_err(),
        "spare opened a connection"
    );
    assert_eq!(w.get("/api/v1/resources").await["items"], resources);
    w.daemon.take();
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_id"],
        NETWORK
    );
    assert_eq!(
        w.get("/api/v1/configuration").await["configuration"]["coordinators"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let current = w.get("/api/v1/configuration").await;
    settings["coordinators"][0]["transport"] =
        json!(format!("tcp:{}", listener.local_addr().unwrap()));
    settings["coordinators"].as_array_mut().unwrap().pop();
    let report = review(&w, &settings, &current["revision"]).await;
    assert_eq!(report["valid"], false);
}
#[tokio::test]
async fn coordinator_registry_unassigned_network_preserves_identity_and_refuses_unsafe_reassignment()
 {
    let w = World::start(false).await;
    let (current, config) = candidate(&w).await;
    let mut settings = split(&config);
    assert_eq!(
        save(&w, &settings, &current["revision"]).await["status"],
        "succeeded"
    );
    assert_eq!(stop(&w).await["status"], "succeeded");
    let current = w.get("/api/v1/configuration").await;
    let identity =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_identity"].clone();
    settings["networks"][0]["coordinator_id"] = Value::Null;
    settings["networks"][0]["autostart"] = json!(false);
    assert_eq!(
        save(&w, &settings, &current["revision"]).await["status"],
        "succeeded"
    );
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(n["coordinator_id"], Value::Null);
    assert_eq!(n["coordinator_identity"], identity);
    let mut body = request("network", NETWORK, "network.start", json!({}));
    body["expected_revision"] = n["revision"].clone();
    let rejected = w.submit(&body).await;
    assert_eq!(rejected.status(), 409);
    let current = w.get("/api/v1/configuration").await;
    let spare = Uuid::new_v4().to_string();
    settings["coordinators"].as_array_mut().unwrap().push(json!({"id":spare,"name":"Replacement","backend":"emulator","transport":format!("tcp:127.0.0.1:{}",port())}));
    settings["networks"][0]["coordinator_id"] = json!(spare);
    let report = review(&w, &settings, &current["revision"]).await;
    assert_eq!(report["valid"], false);
    assert!(
        report["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["code"] == "migration_required")
    );
    settings["networks"][0]["coordinator_id"] = json!(NETWORK);
    assert_eq!(
        save(&w, &settings, &current["revision"]).await["status"],
        "succeeded"
    );
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    body["expected_revision"] = n["revision"].clone();
    let op = accepted(&w, &body).await;
    assert_eq!(
        outcome(&w, op["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
}
/// Two registered radios reached at one address are combined into one coordinator device
/// while the network on the first radio keeps running, and the device survives a restart.
#[tokio::test]
async fn coordinator_registry_combines_radios_into_one_device_without_stopping_networks() {
    let mut w = World::start(false).await;
    let (current, config) = candidate(&w).await;
    let mut settings = split(&config);
    let spare = Uuid::new_v4().to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    settings["coordinators"].as_array_mut().unwrap().push(json!({"id":spare,"name":"Spare radio","backend":"emulator","transport":format!("tcp:{}",listener.local_addr().unwrap())}));
    assert_eq!(
        save(&w, &settings, &current["revision"]).await["status"],
        "succeeded"
    );
    let current = w.get("/api/v1/configuration").await;
    let flat = current["configuration"]["coordinators"].clone();
    assert!(
        flat[1].get("radios").is_none(),
        "one-radio coordinators stay inline: {flat}"
    );
    let first = settings["coordinators"][0].clone();
    let radio = |c: &Value, name: &str| {
        let mut r = c.clone();
        r.as_object_mut().unwrap().remove("model");
        r["name"] = json!(name);
        r
    };
    let combined = json!([{"id":first["id"],"name":"Ultima","model":"smlight-slzb-ultima3",
        "radios":[radio(&first, "TI CC"), radio(&settings["coordinators"][1], "EFR32")]}]);
    // Radios of one device need distinct names, and a moved radio cannot also stay registered
    // on its former coordinator.
    let mut duplicate = settings.clone();
    duplicate["coordinators"] = combined.clone();
    duplicate["coordinators"][0]["radios"][1]["name"] = json!("TI CC");
    assert_eq!(
        review(&w, &duplicate, &current["revision"]).await["valid"],
        false
    );
    let mut both = settings.clone();
    both["coordinators"] = json!([combined[0], settings["coordinators"][1]]);
    assert_eq!(
        review(&w, &both, &current["revision"]).await["valid"],
        false
    );
    settings["coordinators"] = combined;
    let report = review(&w, &settings, &current["revision"]).await;
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["restart_required"], false);
    let op = save(&w, &settings, &current["revision"]).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["state"], "ready");
    assert_eq!(network["coordinator_id"], NETWORK);
    assert_eq!(network["coordinator_name"], "Ultima · TI CC");
    assert!(
        tokio::time::timeout(Wait::from_millis(200), listener.accept())
            .await
            .is_err(),
        "the unassigned radio opened a connection"
    );
    let runtime = w.get("/api/v1/runtime").await;
    let coordinators = &runtime["coordinators"];
    assert_eq!(coordinators["configured"], 1, "{coordinators}");
    assert_eq!(coordinators["radios"], 2);
    assert_eq!(coordinators["radios_in_use"], 1);
    let radios = coordinators["items"][0]["radios"].as_array().unwrap();
    assert_eq!(radios[0]["name"], "TI CC");
    assert_eq!(radios[0]["in_use"], true);
    assert_eq!(radios[0]["networks"][0]["id"], NETWORK);
    assert_eq!(radios[1]["name"], "EFR32");
    assert_eq!(radios[1]["networks"], json!([]));
    w.daemon.take();
    w.restart().await;
    let saved = w.get("/api/v1/configuration").await["configuration"]["coordinators"].clone();
    assert_eq!(saved.as_array().unwrap().len(), 1);
    assert_eq!(saved[0]["model"], "smlight-slzb-ultima3");
    assert_eq!(saved[0]["radios"][1]["id"], spare.as_str());
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_name"],
        "Ultima · TI CC"
    );
}
