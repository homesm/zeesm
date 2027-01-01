#[tokio::test]
async fn mqtt_keeps_a_saved_networks_topics_and_publishes_it_again_when_it_starts() {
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
    let mut w = World::start(false).await;
    let (_, component) = w.component().await;
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.mqtt.enabled = true;
    config.mqtt.discovery = true;
    config.mqtt.broker = format!("127.0.0.1:{port}");
    config
        .mqtt
        .base_topics
        .insert(NETWORK.parse().unwrap(), "saved/base".into());
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.env.push(("ZEESM_TEST_SAVE_AFTER_SECONDS".into(), "1".into()));
    w.restart().await;
    let discovery = format!("homeassistant/switch/zeesm_{component}/config");
    client
        .wait(&discovery, "state_topic", json!("saved/base/0x00124b0000000001"))
        .await;
    client
        .wait("saved/base/bridge/state", "state", json!("online"))
        .await;
    // Not started with the gateway, then stopped: it is saved after a second idle.
    let view = w.get("/api/v1/configuration").await;
    let mut settings = view["configuration"]["networks"][0].clone();
    settings["autostart"] = json!(false);
    let mut edit = request(
        "service",
        "daemon",
        "configuration.network.set",
        json!({"network":settings}),
    );
    edit["expected_revision"] = view["revision"].clone();
    edit["timeout_ms"] = json!(30000);
    assert_eq!(execute_body(&w, &edit).await["status"], "succeeded");
    let mut stop = request("network", NETWORK, "network.stop", json!({}));
    stop["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    stop["timeout_ms"] = json!(12000);
    assert_eq!(execute_body(&w, &stop).await["status"], "succeeded");
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let owned = || -> i64 {
        db.query_row("SELECT (SELECT count(*) FROM mqtt_availability)+(SELECT count(*) FROM mqtt_discovery)",[],|r|r.get(0)).unwrap()
    };
    let before = owned();
    assert!(before > 0);
    tokio::time::timeout(Wait::from_secs(20), async {
        while w.get(&format!("/api/v1/networks/{NETWORK}")).await["saved"] != true {
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
    })
    .await
    .expect("network saved");
    // The session ends without tombstones: a saved network is stopped, not removed.
    tokio::time::sleep(Wait::from_secs(3)).await;
    let mut tombstones = vec![];
    while let Ok(p) = client.rx.try_recv() {
        if p.payload.is_empty() && p.topic.starts_with("homeassistant/") {
            tombstones.push(p.topic);
        }
    }
    assert_eq!(tombstones, Vec::<String>::new());
    assert_eq!(owned(), before, "the saved network still owns its topics");
    let mut fresh = BrokerClient::connect(port).await;
    fresh
        .wait(&discovery, "state_topic", json!("saved/base/0x00124b0000000001"))
        .await;
    // A restart keeps them too: the saved network is not an orphan to retire.
    drop(db);
    w.launch().await;
    tokio::time::sleep(Wait::from_secs(2)).await;
    let mut late = BrokerClient::connect(port).await;
    late.wait(&discovery, "state_topic", json!("saved/base/0x00124b0000000001"))
        .await;
    // Starting it loads it and a new session publishes it again.
    let mut start = request("network", NETWORK, "network.start", json!({}));
    start["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    start["timeout_ms"] = json!(15000);
    assert_eq!(execute_body(&w, &start).await["status"], "succeeded");
    late.wait("saved/base/bridge/state", "state", json!("online"))
        .await;
}
