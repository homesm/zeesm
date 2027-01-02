#[tokio::test]
async fn mqtt_four_rich_two_hundred_device_inventories_publish_and_keep_same_ieee_commands_isolated()
 {
    tokio::time::timeout(Wait::from_secs(60), async {
        let (mut w, networks, _emulators) = multiple_network_tests::start_four(0).await;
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
        config.mqtt.broker = format!("127.0.0.1:{broker_port}");
        for (round, protocol) in ["3.1.1", "5"].into_iter().enumerate() {
            config.mqtt.protocol = protocol.into();
            let mut client = BrokerClient::connect_with_limit(broker_port, 4 * 1024 * 1024).await;
            for (index, network) in networks.iter().enumerate() {
                config
                    .mqtt
                    .base_topics
                    .insert(network.parse().unwrap(), format!("large/{index}"));
            }
            std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
            w.restart().await;
            multiple_network_tests::networks_ready(&w, 4).await;
            let mut seen = std::collections::BTreeSet::new();
            let until = tokio::time::Instant::now() + Wait::from_secs(20);
            while seen.len() < 4 {
                let message = tokio::time::timeout_at(until, client.rx.recv())
                    .await
                    .unwrap_or_else(|_| {
                        panic!("complete rich inventories missing; received {seen:?}")
                    })
                    .unwrap();
                for index in 0..4 {
                    if message.topic == format!("large/{index}/bridge/devices") {
                        let data: Value = serde_json::from_slice(&message.payload).unwrap();
                        if data.as_array().unwrap().len() == 200 {
                            assert!(
                                message.payload.len() > 256 * 1024
                                    && message.payload.len() < 4 * 1024 * 1024
                            );
                            seen.insert(index);
                        }
                    }
                }
            }
            for index in 0..4 {
                let topic = format!("large/{index}/0x00124b0000000001");
                let state = if round == 0 { "ON" } else { "OFF" };
                client
                    .publish(&format!("{topic}/set"), json!({"state":state}), false)
                    .await;
                client.wait(&topic, "state", json!(state)).await;
            }
            for network in &networks {
                assert_eq!(
                    execute(&w, "network", network, "diagnostics.scan", json!({})).await["result"]
                        ["actuations"],
                    round + 1
                );
            }
        }
    })
    .await
    .expect("MQTT scale test exceeded its process deadline");
}
