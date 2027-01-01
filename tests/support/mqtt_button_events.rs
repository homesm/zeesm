#[tokio::test]
async fn mqtt_button_events_keep_repeated_actions_non_retained_under_both_protocols() {
    for protocol in ["3.1.1", "5"] {
        let mut w = World::start_extra(false,0,2,0,false,&["--button-events","1000"]).await;
        let port = port();
        let _broker = Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
        let mut client = BrokerClient::connect(port).await;
        let mut config = zeesm::config::Config::load(&w.config).unwrap();
        config.mqtt.enabled = true; config.mqtt.protocol = protocol.into(); config.mqtt.broker = format!("127.0.0.1:{port}");
        std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
        let base = format!("zeesm/{NETWORK}");
        let topic = format!("{base}/0x00124b0000000001");
        let mut actions = vec![]; let mut exposes = false; let mut gap = false;
        tokio::time::timeout(Wait::from_secs(8), async {
            while actions.len() < 10 || !exposes || !gap {
                let message = client.rx.recv().await.unwrap();
                let Ok(value) = serde_json::from_slice::<Value>(&message.payload) else {continue;};
                if message.topic == format!("{base}/bridge/devices") {
                    exposes = value.as_array().unwrap().iter().find(|r|r["ieee_address"]=="0x00124b0000000001")
                        .is_some_and(|r|r["definition"]["exposes"].as_array().unwrap().iter().any(|e|e["property"] == "action" && e["access"] == 1));
                }
                if message.topic == format!("{base}/bridge/event") && value["type"] == "device_event_gap" { gap = true; assert!(!message.retain); }
                if message.topic == topic && value.get("action").is_some() {
                    assert!(!message.retain); assert_eq!(value["action_endpoint"],1); actions.push(value);
                }
            }
        }).await.expect("MQTT action projection incomplete");
        assert!(actions.windows(2).any(|p|p[0]["action"]=="on" && p[1]["action"]=="on" && p[0]["event_id"] != p[1]["event_id"]));
        w._emulator.0.kill().unwrap();
        client.wait(&format!("{base}/bridge/event"),"type",json!("device_event_gap")).await;
        let mut fresh = BrokerClient::connect(port).await;
        tokio::time::timeout(Wait::from_millis(400),async {
            while let Some(message)=fresh.rx.recv().await {
                if message.topic==topic && let Ok(value)=serde_json::from_slice::<Value>(&message.payload) {
                    assert!(value.get("action").is_none(),"old press was retained: {value}");
                }
            }
        }).await.ok();
    }
}

#[tokio::test]
async fn mqtt_lock_activity_is_published_without_the_reported_pin() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let mut w = World::start_extra(false,0,1,0,false,&["--extra-clusters","0101","--attribute-file",attributes.to_str().unwrap()]).await;
    let port = port();
    let _broker = Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut client = BrokerClient::connect(port).await;
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.mqtt.enabled = true; config.mqtt.broker = format!("127.0.0.1:{port}");
    std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
    let base = format!("zeesm/{NETWORK}");
    let topic = format!("{base}/0x00124b0000000001");
    client.wait(&format!("{base}/bridge/state"),"state",json!("online")).await;
    // Operation event: keypad (0), unlock (2), user 3, PIN "57183946", local time, no data.
    std::fs::write(&attributes, json!([{"endpoint":1,"cluster":0x0101,"command":0x20,"server_to_client":true,
        "payload_hex":"000203000835373138333934360000000000"}]).to_string()).unwrap();
    let event = tokio::time::timeout(Wait::from_secs(8), async {
        loop {
            let message = client.rx.recv().await.unwrap();
            if message.topic == topic && let Ok(value) = serde_json::from_slice::<Value>(&message.payload)
                && value.get("lock_action").is_some() {
                assert!(!message.retain);
                return value;
            }
        }
    }).await.expect("lock activity not published");
    assert_eq!(event["lock_action"], "unlock");
    assert_eq!(event["lock_action_source_name"], "keypad");
    assert_eq!(event["lock_action_user"], 3);
    assert!(!event.to_string().contains("57183946"), "{event}");
}
