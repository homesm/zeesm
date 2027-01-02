async fn connector_review(w: &World, settings: &Value, revision: &Value) -> reqwest::Response {
    w.client
        .post(format!("{}/api/v1/configuration/connectors/review", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"settings":settings,"base_revision":revision}))
        .send()
        .await
        .unwrap()
}
async fn connector_save(w: &World, settings: &Value, revision: &Value) -> Value {
    let mut body = request(
        "service",
        "daemon",
        "configuration.connectors.set",
        json!({"settings":settings}),
    );
    body["expected_revision"] = revision.clone();
    body["timeout_ms"] = json!(30000);
    let receipt = configuration_apply_tests::accepted(w, &body).await;
    configuration_apply_tests::outcome(w, receipt["operation_id"].as_str().unwrap()).await
}
async fn connector_status(w: &World, name: &str, state: &str) -> Value {
    tokio::time::timeout(Wait::from_secs(10), async {
        loop {
            let status = w.get("/api/v1/runtime").await["connector_status"].clone();
            if status[name]["state"] == state {
                break status;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{name} never reached {state}"))
}

#[tokio::test]
async fn connector_settings_switch_mqtt_live_report_status_and_survive_restart() {
    let port = port();
    let _broker = Process(
        Command::new("mosquitto")
            .args(["-p", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let status = w.get("/api/v1/runtime").await["connector_status"].clone();
    assert_eq!(status["api"]["state"], "live", "{status}");
    assert_eq!(status["mqtt"]["state"], "off", "{status}");
    assert_eq!(status["mqtt"]["sessions"], 0, "{status}");
    assert_eq!(status["mcp"]["state"], "off", "{status}");
    let zha_off = if cfg!(feature = "zha") { "off" } else { "not_included" };
    assert_eq!(status["zha"]["state"], zha_off, "{status}");

    let (current, config) = configuration_apply_tests::candidate(&w).await;
    let revision = current["revision"].clone();
    let base = json!({"mqtt":config.mqtt,"mcp":config.mcp,"zha":config.zha});
    // The web UI switch is not part of the connector settings, so a browser cannot lock itself out.
    let mut with_ui = base.clone();
    with_ui["ui"] = json!({"enabled":false});
    assert!(connector_review(&w, &with_ui, &revision).await.status().is_client_error());
    // MCP without an identity provider and users is rejected before anything changes.
    let mut mcp = base.clone();
    mcp["mcp"]["enabled"] = json!(true);
    let report: Value = connector_review(&w, &mcp, &revision).await.json().await.unwrap();
    assert_eq!(report["valid"], false, "{report}");
    if !cfg!(feature = "zha") {
        let mut zha = base.clone();
        zha["zha"]["enabled"] = json!(true);
        let report: Value = connector_review(&w, &zha, &revision).await.json().await.unwrap();
        assert_eq!(report["valid"], false, "{report}");
    }
    // A principal without configuration authority can neither review nor save.
    let issued = w.client.post(format!("{}/api/v1/credentials", w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":"connector-reader","scopes":["read","control"]}))
        .send().await.unwrap().json::<Value>().await.unwrap();
    let reader = issued["token"].as_str().unwrap();
    let denied = w
        .client
        .post(format!("{}/api/v1/configuration/connectors/review", w.url))
        .bearer_auth(reader)
        .json(&json!({"settings":base,"base_revision":revision}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);

    let mut on = base.clone();
    on["mqtt"]["enabled"] = json!(true);
    on["mqtt"]["broker"] = json!(format!("127.0.0.1:{port}"));
    let report: Value = connector_review(&w, &on, &revision).await.json().await.unwrap();
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["restart_required"], false, "{report}");
    assert_eq!(report["changes"], json!([{"path":"mqtt","activation":"live"}]));
    let op = connector_save(&w, &on, &revision).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let status = connector_status(&w, "mqtt", "live").await;
    assert_eq!(status["mqtt"]["sessions"], 1, "{status}");
    assert_eq!(status["mqtt"]["connected"], 1, "{status}");
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch, "MQTT switched on without a restart");
    assert!(std::fs::read_to_string(&w.config).unwrap().contains(&format!("127.0.0.1:{port}")));

    // Switching off again stops the broker session at once and is kept across a restart.
    let (current, config) = configuration_apply_tests::candidate(&w).await;
    let mut off = json!({"mqtt":config.mqtt,"mcp":config.mcp,"zha":config.zha});
    off["mqtt"]["enabled"] = json!(false);
    let op = connector_save(&w, &off, &current["revision"]).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let status = connector_status(&w, "mqtt", "off").await;
    assert_eq!(status["mqtt"]["sessions"], 0, "{status}");
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    w.restart().await;
    let status = w.get("/api/v1/runtime").await["connector_status"].clone();
    assert_eq!(status["mqtt"]["state"], "off", "{status}");
    let (_, config) = configuration_apply_tests::candidate(&w).await;
    assert_eq!(config.mqtt.broker, format!("127.0.0.1:{port}"), "settings kept while off");
}

#[tokio::test]
async fn connector_sharing_excludes_a_network_from_mqtt_and_moves_its_topic_prefix() {
    let port = port();
    let _broker = Process(
        Command::new("mosquitto")
            .args(["-p", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut client = BrokerClient::connect(port).await;
    let w = World::start(false).await;
    let (current, config) = configuration_apply_tests::candidate(&w).await;
    let mut settings = json!({"mqtt":config.mqtt,"mcp":config.mcp,"zha":config.zha});
    settings["mqtt"]["enabled"] = json!(true);
    settings["mqtt"]["broker"] = json!(format!("127.0.0.1:{port}"));
    settings["mqtt"]["excluded_networks"] = json!([NETWORK]);
    let op = connector_save(&w, &settings, &current["revision"]).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let status = connector_status(&w, "mqtt", "idle").await;
    assert_eq!(status["mqtt"]["sessions"], 0, "{status}");
    // The MQTT principal loses the unshared network too, so broker requests cannot reach it.
    assert!(
        tokio::time::timeout(Wait::from_millis(800), async {
            loop {
                let p = client.rx.recv().await.unwrap();
                if p.topic.starts_with("zeesm/") {
                    break p.topic;
                }
            }
        })
        .await
        .is_err(),
        "an unshared network published"
    );

    let (current, config) = configuration_apply_tests::candidate(&w).await;
    assert_eq!(config.mqtt.excluded_networks, vec![NETWORK.parse::<Uuid>().unwrap()]);
    let mut settings = json!({"mqtt":config.mqtt,"mcp":config.mcp,"zha":config.zha});
    settings["mqtt"]["excluded_networks"] = json!([]);
    settings["mqtt"]["base_topics"] = [(NETWORK.to_string(), json!("home/zigbee"))]
        .into_iter()
        .collect::<serde_json::Map<_, _>>()
        .into();
    // Duplicate exclusions are rejected; unknown networks are ignored.
    let mut duplicate = settings.clone();
    duplicate["mcp"]["excluded_networks"] = json!([NETWORK, NETWORK]);
    let report: Value = connector_review(&w, &duplicate, &current["revision"]).await.json().await.unwrap();
    assert_eq!(report["valid"], false, "{report}");
    settings["zha"]["excluded_networks"] = json!([Uuid::new_v4()]);
    let op = connector_save(&w, &settings, &current["revision"]).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    tokio::time::timeout(Wait::from_secs(8), async {
        loop {
            let p = client.rx.recv().await.unwrap();
            if p.topic == "home/zigbee/bridge/state" {
                break;
            }
        }
    })
    .await
    .expect("shared network published under its new prefix");
    let status = connector_status(&w, "mqtt", "live").await;
    assert_eq!(status["mqtt"]["sessions"], 1, "{status}");
}
