async fn wait_rich_inventory(
    client: &mut BrokerClient,
    topic: &str,
    renamed: Option<&str>,
) -> Value {
    tokio::time::timeout(Wait::from_secs(15), async {
        loop {
            let publication = client.rx.recv().await.unwrap();
            if publication.topic != topic {
                continue;
            }
            let value: Value = serde_json::from_slice(&publication.payload).unwrap();
            let devices = value.as_array().unwrap();
            if devices.len() == 250
                && renamed.is_none_or(|name| {
                    devices
                        .iter()
                        .any(|d| d["definition"]["description"] == name)
                })
            {
                assert!(publication.payload.len() > 256 * 1024);
                return value;
            }
        }
    })
    .await
    .expect("complete MQTT inventory must recover after snapshot pressure")
}

#[tokio::test]
async fn mqtt_and_rest_snapshots_coexist_and_recover_with_control_and_frozen_consistency() {
    tokio::time::timeout(Wait::from_secs(65), async {
        let mut w = World::start_extra(false, 0, 250, 50, false, &["--workload", "twelve-properties"]).await;
        let broker_port = port();
        let _broker = Process(Command::new("mosquitto")
            .args(["-p", &broker_port.to_string()])
            .stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
        let mut config = zeesm::config::Config::load(&w.config).unwrap();
        config.mqtt.enabled = true;
        config.mqtt.broker = format!("127.0.0.1:{broker_port}");
        let topic = format!("zeesm/{NETWORK}/bridge/devices");
        for protocol in ["3.1.1", "5"] {
            config.mqtt.protocol = protocol.into();
            let mut client = BrokerClient::connect_with_limit(broker_port, 4 * 1024 * 1024).await;
            std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
            w.restart().await;
            wait_rich_inventory(&mut client, &topic, None).await;
            // Freeze the full REST collection while serving only its first item.
            let first = tokio::time::timeout(Wait::from_secs(5), async {
                loop {
                    let response = w.client.get(format!("{}/api/v1/resources?limit=1", w.url))
                        .bearer_auth(&w.token).send().await.unwrap();
                    if response.status() == StatusCode::TOO_MANY_REQUESTS {
                        assert_eq!(response.json::<Value>().await.unwrap()["code"], "resource_limit");
                        tokio::time::sleep(Wait::from_millis(100)).await;
                        continue;
                    }
                    assert_eq!(response.status(), StatusCode::OK);
                    break response.json::<Value>().await.unwrap();
                }
            }).await.expect("initial MQTT inventory must release snapshot ownership");
            let frozen = first["snapshot_id"].clone();
            let selected = first["items"][0]["id"].as_str().unwrap();
            let component = first["items"][0]["components"].as_array().unwrap().iter()
                .find(|c| c["capabilities"].as_array().unwrap().iter().any(|c| c["id"] == "zeesm.switch"))
                .unwrap()["id"].as_str().unwrap();
            let label = format!("Snapshot pressure {protocol}");
            assert_eq!(execute(&w, "resource", selected, "device.settings", json!({"name":label})).await["status"], "succeeded");
            assert_eq!(execute(&w, "component", component, "switch.set", json!({"on":true})).await["status"], "succeeded");
            let mut cursor = first["next_cursor"].as_str().map(String::from);
            assert!(cursor.is_some());
            let mut count = 1;
            while let Some(next) = cursor {
                let page = w.get(&format!("/api/v1/resources?limit=250&cursor={next}")).await;
                assert_eq!(page["snapshot_id"], frozen);
                assert_eq!(page["at"], first["at"]);
                assert!(page["items"].as_array().unwrap().iter().all(|r| r["name"] != label));
                count += page["items"].as_array().unwrap().len();
                cursor = page["next_cursor"].as_str().map(String::from);
                tokio::time::sleep(Wait::from_millis(60)).await;
            }
            assert_eq!(count, 250);
            wait_rich_inventory(&mut client, &topic, Some(&label)).await;
            assert_eq!(w.get(&format!("/api/v1/resources/{selected}")).await["name"], label);
            assert_eq!(mixed_workload_tests::all(&w, "resources").await.len(), 250);
        }
    }).await.expect("MQTT/REST snapshot recovery exceeded its deadline");
}
