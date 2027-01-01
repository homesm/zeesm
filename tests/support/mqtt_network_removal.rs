#[tokio::test]
async fn mqtt_network_removal_retires_every_retained_topic_without_a_last_will() {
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
    config.mqtt.protocol = "5".into();
    config.mqtt.broker = format!("127.0.0.1:{port}");
    config
        .mqtt
        .base_topics
        .insert(NETWORK.parse().unwrap(), "removal/base".into());
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    client
        .wait(
            &format!("homeassistant/switch/zeesm_{component}/config"),
            "state_topic",
            json!("removal/base/0x00124b0000000001"),
        )
        .await;
    client
        .wait("removal/base/bridge/state", "state", json!("online"))
        .await;
    let mut stop = request("network", NETWORK, "network.stop", json!({}));
    stop["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    stop["timeout_ms"] = json!(12000);
    assert_eq!(
        execute_body(&w, &stop).await["status"],
        "succeeded"
    );
    tokio::time::sleep(Wait::from_secs(1)).await;
    while client.rx.try_recv().is_ok() {}
    let mut body = request("network", NETWORK, "network.remove", json!({}));
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    body["timeout_ms"] = json!(30000);
    assert_eq!(execute_body(&w, &body).await["status"], "succeeded");
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let owned = || -> i64 {
        db.query_row("SELECT (SELECT count(*) FROM mqtt_availability)+(SELECT count(*) FROM mqtt_discovery)",[],|r|r.get(0)).unwrap()
    };
    tokio::time::timeout(Wait::from_secs(30), async {
        while owned() != 0 {
            tokio::time::sleep(Wait::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} owned topics remain", owned()));
    // The bridge availability is cleared last; the clean disconnect suppresses the will.
    let mut published = vec![];
    tokio::time::timeout(Wait::from_secs(10), async {
        loop {
            let p = client.rx.recv().await.unwrap();
            if p.topic == "removal/base/bridge/state" && p.payload.is_empty() {
                break;
            }
            if !p.payload.is_empty() {
                published.push(p.topic);
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(published, Vec::<String>::new(), "only tombstones after removal");
    tokio::time::sleep(Wait::from_secs(1)).await;
    let retained = |client: &mut BrokerClient| {
        let mut topics = vec![];
        while let Ok(p) = client.rx.try_recv() {
            if !p.payload.is_empty()
                && (p.topic.starts_with("removal/") || p.topic.starts_with("homeassistant/"))
            {
                topics.push(p.topic);
            }
        }
        topics
    };
    assert_eq!(retained(&mut client), Vec::<String>::new(), "no publication after removal");
    let mut fresh = BrokerClient::connect(port).await;
    tokio::time::sleep(Wait::from_secs(1)).await;
    assert_eq!(retained(&mut fresh), Vec::<String>::new(), "retained topics remain");
    // A restart neither republishes nor starts another cleanup connector.
    drop(db);
    w.launch().await;
    tokio::time::sleep(Wait::from_secs(2)).await;
    assert_eq!(retained(&mut fresh), Vec::<String>::new());
}
async fn execute_body(w: &World, body: &Value) -> Value {
    let response = w.submit_settled(body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let accepted: Value = response.json().await.unwrap();
    let id = accepted["operation_id"].as_str().unwrap().to_owned();
    for _ in 0..200 {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            return op;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    panic!("operation did not complete");
}
