use super::*;
use configuration_apply_tests::{accepted, candidate, outcome};
pub(super) fn edit(network: &zeesm::config::NetworkConfig, revision: &Value) -> Value {
    let mut body = request(
        "service",
        "daemon",
        "configuration.network.set",
        json!({"network":network}),
    );
    body["expected_revision"] = revision.clone();
    body["timeout_ms"] = json!(30000);
    body
}
async fn validate(w: &World, network: Value, revision: &Value) -> reqwest::Response {
    w.client
        .post(format!("{}/api/v1/configuration/networks/validate", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"network":network,"base_revision":revision}))
        .send()
        .await
        .unwrap()
}
async fn control(w: &World, id: &str, action: &str) -> Value {
    let mut body = request("network", id, action, json!({}));
    body["expected_revision"] = w.get(&format!("/api/v1/networks/{id}")).await["revision"].clone();
    body["timeout_ms"] = json!(12000);
    let receipt = accepted(w, &body).await;
    outcome(w, receipt["operation_id"].as_str().unwrap()).await
}
#[tokio::test]
async fn coordinator_settings_preserve_browser_websocket_authority_and_durable_retry() {
    let mut w = World::start_options(false, 500).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let session = w
        .client
        .post(format!("{}/api/v1/session", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    let cookie = session.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let mut handshake = format!("{}/api/v1/ws", w.url.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    handshake.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    handshake
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    let (mut ws, _) = connect_async(handshake).await.unwrap();
    let (current, mut config) = candidate(&w).await;
    config.networks[0].name = "Settings from WebSocket".into();
    config.networks[0].autostart = false;
    let (_, component) = w.component().await;
    let control = accepted(
        &w,
        &request("component", &component, "switch.set", json!({"on":true})),
    )
    .await;
    let body = edit(&config.networks[0], &current["revision"]);
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":"edit","method":"operations.submit","params":body})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let receipt = loop {
        let message = tokio::time::timeout(Wait::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["id"] == "edit" {
                assert!(value.get("error").is_none(), "{value}");
                break value["result"].clone();
            }
        }
    };
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(
        outcome(&w, control["operation_id"].as_str().unwrap()).await["status"],
        "succeeded",
        "coordinator save interrupted accepted work"
    );

    assert_eq!(
        accepted(&w, &body).await["operation_id"],
        receipt["operation_id"]
    );
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready"
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/session", w.url))
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    // Same socket remains usable, with no reconnect or reauthentication.
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":"after","method":"inventory.page","params":{}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    loop {
        let message = tokio::time::timeout(Wait::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["id"] == "after" {
                assert!(value.get("error").is_none(), "{value}");
                break;
            }
        }
    }
    let mut stale = body.clone();
    stale["request_id"] = json!(Uuid::new_v4());
    assert_eq!(w.submit(&stale).await.status(), 409);
    assert_eq!(
        validate(&w, json!(config.networks[0]), &current["revision"])
            .await
            .status(),
        409
    );
    assert_eq!(
        zeesm::config::Config::load(&w.config).unwrap().networks[0].name,
        "Settings from WebSocket"
    );
    // Restore autostart through the same action, then verify restart recovery.
    let current = w.get("/api/v1/configuration").await;
    config.networks[0].autostart = true;
    let retry = edit(&config.networks[0], &current["revision"]);
    let receipt = accepted(&w, &retry).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    w.restart().await;
    assert_eq!(
        accepted(&w, &retry).await["operation_id"],
        receipt["operation_id"]
    );
}
#[tokio::test]
async fn coordinator_settings_add_stopped_and_running_networks_without_disturbing_neighbors() {
    let w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let mut emulators = vec![];
    for autostart in [false, true] {
        let (current, config) = candidate(&w).await;
        let mut network = config.networks[0].clone();
        network.id = Uuid::new_v4();
        network.name = format!("Added {autostart}");
        network.autostart = autostart;
        let address = format!("127.0.0.1:{}", port());
        network.transport = format!("tcp:{address}");
        emulators.push(Process(
            Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"))
                .args([
                    "--listen",
                    &address,
                    "--network-id",
                    &network.id.to_string(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        ));
        let review = validate(&w, json!(network), &current["revision"])
            .await
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(review["valid"], true, "{review}");
        assert_eq!(review["restart_required"], false);
        let receipt = accepted(&w, &edit(&network, &current["revision"])).await;
        assert_eq!(
            outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
            "succeeded"
        );
        if !autostart {
            assert_eq!(
                w.get(&format!("/api/v1/networks/{}", network.id)).await["state"],
                "stopped"
            );
            assert_eq!(
                control(&w, &network.id.to_string(), "network.start").await["status"],
                "succeeded"
            );
        }
        multiple_network_tests::networks_ready(&w, if autostart { 3 } else { 2 }).await;
        assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
        assert_eq!(
            execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["status"],
            "succeeded"
        );
    }
}
#[tokio::test]
async fn coordinator_settings_require_stop_validate_options_and_guard_owned_identity() {
    let w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let (current, config) = candidate(&w).await;
    let original = std::fs::read(&w.config).unwrap();
    let mut network = config.networks[0].clone();
    let address = format!("127.0.0.1:{}", port());
    network.transport = format!("tcp:{address}");
    let socket = tokio::net::TcpListener::bind(&address).await.unwrap();
    let result = validate(&w, json!(network), &current["revision"])
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["valid"], false);
    assert!(
        result["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["code"] == "network_stop_required")
    );
    let receipt = accepted(&w, &edit(&network, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "failed"
    );
    assert_eq!(std::fs::read(&w.config).unwrap(), original);
    assert!(
        tokio::time::timeout(Wait::from_millis(60), socket.accept())
            .await
            .is_err()
    );
    drop(socket);
    assert_eq!(
        control(&w, NETWORK, "network.stop").await["status"],
        "succeeded"
    );
    for bad in [
        {
            let mut n = json!(network);
            n["serial"] = json!({"baud":115200,"flow_control":"none"});
            n
        },
        {
            let mut n = json!(network);
            n["transport"] = json!("tcp:127.0.0.1:0");
            n
        },
        {
            let mut n = json!(network);
            n["backend"] = json!("znp");
            n
        },
    ] {
        let result = validate(&w, bad, &current["revision"])
            .await
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(result["valid"], false, "{result}");
    }
    let emu = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"))
            .args(["--listen", &address, "--network-id", NETWORK])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let review = validate(&w, json!(network), &current["revision"])
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(review["valid"], true, "{review}");
    let receipt = accepted(&w, &edit(&network, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "stopped"
    );
    assert_eq!(
        control(&w, NETWORK, "network.start").await["status"],
        "succeeded"
    );
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    drop(emu);
}
#[tokio::test]
async fn coordinator_settings_reject_scoped_permissions_and_capacity_overflow() {
    let mut w = World::start(false).await;
    let token = w.grant("reader", &["read"], &[]).await;
    let (resource, _) = w.component().await;
    let scoped = w
        .grant(
            "scoped-editor",
            &["read", "configuration.manage"],
            &[&resource],
        )
        .await;
    let (current, config) = candidate(&w).await;
    for token in [token, scoped] {
        assert_eq!(
            w.client
                .post(format!("{}/api/v1/configuration/networks/validate", w.url))
                .bearer_auth(&token)
                .json(&json!({"network":config.networks[0],"base_revision":current["revision"]}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            w.client
                .post(format!("{}/api/v1/operations", w.url))
                .bearer_auth(&token)
                .json(&edit(&config.networks[0], &current["revision"]))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    // A second network may start with the gateway beside the first: running networks are not
    // limited. Networks a gateway holds are: one more than 16 is refused.
    let mut network = config.networks[0].clone();
    network.id = Uuid::new_v4();
    network.transport = format!("tcp:127.0.0.1:{}", port());
    network.autostart = true;
    let review = validate(&w, json!(network), &current["revision"])
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(review["valid"], true, "{review}");
    let mut crowded = config.clone();
    for _ in 0..zeesm::saved_networks::NETWORK_LIMIT {
        let mut extra = config.networks[0].clone();
        extra.id = Uuid::new_v4();
        extra.transport = format!("tcp:127.0.0.1:{}", port());
        extra.autostart = false;
        crowded.networks.push(extra);
    }
    let checked: Value = w
        .client
        .post(format!("{}/api/v1/configuration/validate", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"document":toml::to_string(&crowded).unwrap()}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(checked["valid"], false, "{checked}");
    assert_eq!(
        w.get("/api/v1/configuration").await["revision"],
        current["revision"]
    );
}
#[tokio::test]
async fn coordinator_settings_failed_storage_commit_keeps_previous_configuration_and_radio() {
    let w = World::start(false).await;
    let (current, mut config) = candidate(&w).await;
    let source = std::fs::read(&w.config).unwrap();
    let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_configuration BEFORE UPDATE ON configuration BEGIN SELECT RAISE(FAIL,'fixture'); END;").unwrap();
    config.networks[0].name = "Rejected".into();
    let receipt = accepted(&w, &edit(&config.networks[0], &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "failed"
    );
    assert_eq!(std::fs::read(&w.config).unwrap(), source);
    assert_eq!(
        w.get("/api/v1/configuration").await["revision"],
        current["revision"]
    );
    conn.execute_batch("DROP TRIGGER reject_configuration")
        .unwrap();
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn coordinator_settings_recovers_committed_intent_after_process_loss() {
    let mut w = World::start(false).await;
    let original = std::fs::read(&w.config).unwrap();
    let (current, mut config) = candidate(&w).await;
    config.networks[0].name = "Recovered typed settings".into();
    let body = edit(&config.networks[0], &current["revision"]);
    let receipt = accepted(&w, &body).await;
    let id = receipt["operation_id"].as_str().unwrap();
    let mut op = outcome(&w, id).await;
    assert_eq!(op["status"], "succeeded");
    w.daemon.take();
    op["status"] = json!("running");
    op["evidence"] = json!([]);
    op["result"]["file_reconciled"] = json!(false);
    let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    conn.execute(
        "UPDATE operations SET body=?1 WHERE id=?2",
        rusqlite::params![op.to_string(), id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO configuration_activation VALUES(1,?1,?2,'committed')",
        rusqlite::params![
            id,
            std::fs::canonicalize(&w.config).unwrap().to_str().unwrap()
        ],
    )
    .unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(conn);
    std::fs::write(&w.config, original).unwrap();
    w.restart().await;
    assert_eq!(outcome(&w, id).await["status"], "succeeded");
    assert_eq!(
        zeesm::config::Config::load(&w.config).unwrap().networks[0].name,
        "Recovered typed settings"
    );
    assert_eq!(
        accepted(&w, &body).await["operation_id"],
        receipt["operation_id"]
    );
}

#[tokio::test]
async fn transmit_power_is_stopped_only_persisted_and_separates_request_from_readback() {
    let mut w = World::start(false).await;
    let path = format!("/api/v1/networks/{NETWORK}");
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let initial = w.get(&path).await;
    assert_eq!(initial["capabilities"]["transmit_power_management"], true);
    assert_eq!(initial["capabilities"]["transmit_power_dbm"], 0);
    let (current, mut config) = candidate(&w).await;
    config.networks[0].transmit_power_dbm = Some(30);
    let review = validate(&w, json!(config.networks[0]), &current["revision"])
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(review["valid"], false, "{review}");
    let receipt = accepted(&w, &edit(&config.networks[0], &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "failed"
    );
    assert_eq!(w.get(&path).await["capabilities"]["transmit_power_dbm"], 0);
    assert_eq!(
        control(&w, NETWORK, "network.stop").await["status"],
        "succeeded"
    );
    let body = edit(&config.networks[0], &current["revision"]);
    let receipt = accepted(&w, &body).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(
        accepted(&w, &body).await["operation_id"],
        receipt["operation_id"]
    );
    let stopped = w.get(&path).await;
    assert_eq!(stopped["transmit_power_dbm"], 30);
    assert!(stopped["capabilities"].is_null());
    assert_eq!(
        control(&w, NETWORK, "network.start").await["status"],
        "succeeded"
    );
    assert_eq!(w.get(&path).await["capabilities"]["transmit_power_dbm"], 20);
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    let identities = w.component().await;
    assert_eq!(
        zeesm::config::Config::load(&w.config).unwrap().networks[0].transmit_power_dbm,
        Some(30)
    );
    w.restart().await;
    assert_eq!(w.component().await, identities);
    assert_eq!(w.get(&path).await["transmit_power_dbm"], 30);
    assert_eq!(w.get(&path).await["capabilities"]["transmit_power_dbm"], 20);
    assert_eq!(
        control(&w, NETWORK, "network.stop").await["status"],
        "succeeded"
    );
    let (current, mut config) = candidate(&w).await;
    config.networks[0].transmit_power_dbm = None;
    let receipt = accepted(&w, &edit(&config.networks[0], &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(
        control(&w, NETWORK, "network.start").await["status"],
        "succeeded"
    );
    let ready = w.get(&path).await;
    assert!(ready["transmit_power_dbm"].is_null());
    assert_eq!(
        ready["capabilities"]["transmit_power_dbm"], 20,
        "clearing policy must not reset firmware"
    );
    let receipt = accepted(
        &w,
        &request("component", &identities.1, "switch.set", json!({"on":true})),
    )
    .await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn transmit_power_rejects_unsupported_drivers_and_invalid_numbers_without_changing_config() {
    let w = World::start(false).await;
    let (current, config) = candidate(&w).await;
    let before = std::fs::read(&w.config).unwrap();
    for value in [
        json!(-129),
        json!(128),
        json!(1.5),
        json!("10"),
        json!(true),
    ] {
        let mut body = edit(&config.networks[0], &current["revision"]);
        body["arguments"]["network"]["transmit_power_dbm"] = value;
        assert_eq!(w.submit(&body).await.status(), 422);
    }
    for driver in ["znp", "deconz", "xbee"] {
        let mut config = config.clone();
        config.networks[0].backend = driver.into();
        config.networks[0].transmit_power_dbm = Some(5);
        let err = config.validate();
        assert!(
            err.is_err(),
            "unsupported {driver} silently accepted power policy"
        );
    }
    assert_eq!(std::fs::read(&w.config).unwrap(), before);
    assert_eq!(
        w.get("/api/v1/configuration").await["revision"],
        current["revision"]
    );
}

/// A credential for one network with `read` and `network.manage` only.
async fn network_operator(w: &mut World) -> String {
    let token = hex::encode(rand::random::<[u8; 32]>());
    let path = w.dir.path().join("operator.token");
    std::fs::write(&path, &token).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = std::fs::read_to_string(&w.config).unwrap();
    config.push_str(&format!(
        "\n[[api.credentials]]\nprincipal=\"operator\"\ntoken_file={:?}\nscopes=[\"read\",\"network.manage\"]\nnetworks=[\"{NETWORK}\"]\n",
        path.to_string_lossy()
    ));
    std::fs::write(&w.config, config).unwrap();
    w.restart().await;
    token
}
async fn settings_change(w: &World, token: &str, arguments: Value) -> reqwest::Response {
    let mut body = request("network", NETWORK, "network.settings.set", arguments);
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    body["timeout_ms"] = json!(30000);
    w.client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
}
#[tokio::test]
async fn network_settings_show_each_option_and_change_with_network_authority() {
    let mut w = World::start(false).await;
    let operator = network_operator(&mut w).await;
    let view = |token: String| {
        let w = &w;
        async move {
            w.client
                .get(format!("{}/api/v1/networks/{NETWORK}/settings", w.url))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    // The administrator sees the connection; the network operator sees the options only.
    let full = view(w.token.clone()).await;
    assert!(
        full["options"]["connection"]["value"]["transport"]
            .as_str()
            .unwrap()
            .starts_with("tcp:127.0.0.1:"),
        "{full}"
    );
    assert_eq!(
        full["options"]["transmit_power_dbm"]["available"], true,
        "{full}"
    );
    let limited = view(operator.clone()).await;
    assert_eq!(
        limited["options"]["connection"]["value"],
        Value::Null,
        "{limited}"
    );
    assert_eq!(
        limited["options"]["reconnect_limit_seconds"]["maximum"],
        86400
    );
    assert_eq!(limited["state"], "ready");
    // Live settings change with network authority; the network keeps running.
    let response = settings_change(
        &w,
        &operator,
        json!({"autostart":false,"reconnect_limit_seconds":0,"name":"Living room"}),
    )
    .await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let receipt: Value = response.json().await.unwrap();
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(
        (
            network["autostart"].clone(),
            network["reconnect_limit_seconds"].clone(),
            network["name"].clone(),
            network["state"].clone()
        ),
        (json!(false), json!(0), json!("Living room"), json!("ready")),
        "{network}"
    );
    let saved = std::fs::read_to_string(&w.config).unwrap();
    assert!(
        saved.contains("autostart = false") && saved.contains("reconnect_limit_seconds = 0"),
        "{saved}"
    );
    // The recovery policy lets Start restore a checkpoint by itself: changing it is backup
    // authority, which this operator lacks; the administrator may.
    assert_eq!(
        settings_change(&w, &operator, json!({"recovery":"manual"}))
            .await
            .status(),
        403
    );
    let manual = settings_change(&w, &w.token, json!({"recovery":"manual"})).await;
    assert_eq!(manual.status(), 202, "{}", manual.text().await.unwrap());
    let receipt: Value = manual.json().await.unwrap();
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    // The whole-entry configuration edit stays with configuration authority.
    let (current, config) = candidate(&w).await;
    let refused = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&operator)
        .json(&edit(&config.networks[0], &current["revision"]))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    // Settings that name endpoints, unknown names and stale revisions are refused at admission.
    assert_eq!(
        settings_change(&w, &operator, json!({"transport":"tcp:127.0.0.1:1"}))
            .await
            .status(),
        422
    );
    assert_eq!(
        settings_change(&w, &operator, json!({})).await.status(),
        422
    );
    let mut stale = request(
        "network",
        NETWORK,
        "network.settings.set",
        json!({"autostart":true}),
    );
    stale["expected_revision"] = json!("999999");
    let stale = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&operator)
        .json(&stale)
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), 409);
    // Transmit power waits for a stopped network.
    let running = settings_change(&w, &operator, json!({"transmit_power_dbm":-9})).await;
    assert_eq!(running.status(), 409);
    let running: Value = running.json().await.unwrap();
    assert_eq!(running["code"], "network_stop_required", "{running}");
    assert_eq!(
        control(&w, NETWORK, "network.stop").await["status"],
        "succeeded"
    );
    let response = settings_change(&w, &operator, json!({"transmit_power_dbm":-9})).await;
    let receipt: Value = response.json().await.unwrap();
    let stopped = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    assert_eq!(
        control(&w, NETWORK, "network.start").await["status"],
        "succeeded"
    );
    let started = view(operator.clone()).await;
    assert_eq!(
        started["options"]["transmit_power_dbm"]["value"], -9,
        "{started}"
    );
    assert_eq!(
        started["options"]["transmit_power_dbm"]["observed"], -9,
        "{started}"
    );
}
