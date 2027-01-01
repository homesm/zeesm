#[tokio::test]
async fn mqtt_json_nesting_is_bounded_before_management_dispatch_under_both_protocols() {
    for protocol in ["3.1.1", "5"] {
        let mut w = World::start(false).await;
        let broker_port = port();
        let _broker = Process(
            Command::new("mosquitto")
                .args(["-p", &broker_port.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut config = zeesm::config::Config::load(&w.config).unwrap();
        config.mqtt.enabled = true;
        config.mqtt.discovery = false;
        config.mqtt.protocol = protocol.into();
        config.mqtt.broker = format!("127.0.0.1:{broker_port}");
        config
            .mqtt
            .base_topics
            .insert(NETWORK.parse().unwrap(), "depth".into());
        std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
        let mut client = BrokerClient::connect(broker_port).await;
        w.restart().await;
        client
            .wait("depth/bridge/state", "state", json!("online"))
            .await;
        client
            .publish(
                "depth/bridge/request/permit_join",
                json!({"time":60,"transaction":json_input_tests::nested(32)}),
                false,
            )
            .await;
        client
            .publish(
                "depth/bridge/request/health_check",
                json!({"transaction":"after-rejection"}),
                false,
            )
            .await;
        tokio::time::timeout(Wait::from_secs(8),async {
            loop {
                let message=client.rx.recv().await.unwrap();
                assert_ne!(message.topic,"depth/bridge/response/permit_join","excessive depth reached decoded management dispatch");
                if message.topic=="depth/bridge/response/health_check" {
                    let value:Value=serde_json::from_slice(&message.payload).unwrap();
                    if value["transaction"]=="after-rejection" {assert_eq!(value["status"],"ok");break;}
                }
            }
        }).await.unwrap();
        assert!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["permit_join_until"].is_null());
        let transaction = json_input_tests::nested(31);
        client
            .publish(
                "depth/bridge/request/health_check",
                json!({"transaction":transaction}),
                false,
            )
            .await;
        let response = client
            .wait(
                "depth/bridge/response/health_check",
                "status",
                json!("error"),
            )
            .await;
        // Depth 32 reaches typed validation; structured transactions themselves
        // are invalid and must not be retained or echoed in a pending response.
        assert!(response["error"].as_str().unwrap().contains("transaction must"));
        assert!(response.get("transaction").is_none());
    }
}
