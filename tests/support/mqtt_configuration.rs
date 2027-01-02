#[tokio::test]
async fn configuration_apply_mqtt_activation_and_shutdown_leave_the_radio_running() {
    use super::configuration_apply_tests::{candidate,application,accepted,outcome};
    let broker_port=port();
    let _broker=Process(Command::new("mosquitto").args(["-p",&broker_port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut client=BrokerClient::connect(broker_port).await;
    let w=World::start(false).await;
    let epoch=w.get("/api/v1/info").await["epoch"].clone();
    let base=format!("zeesm/{NETWORK}");let topic=format!("{base}/0x00124b0000000001");
    let (current,mut config)=candidate(&w).await;config.mqtt.enabled=true;config.mqtt.broker=format!("127.0.0.1:{broker_port}");
    let receipt=accepted(&w,&application(&config,&current["revision"])).await;
    assert_eq!(outcome(&w,receipt["operation_id"].as_str().unwrap()).await["status"],"succeeded");
    client.wait(&topic,"state",json!("OFF")).await;
    client.publish(&format!("{topic}/set"),json!({"state":"ON"}),false).await;
    client.wait(&topic,"state",json!("ON")).await;
    let (current,mut config)=candidate(&w).await;config.mqtt.enabled=false;
    let receipt=accepted(&w,&application(&config,&current["revision"])).await;
    assert_eq!(outcome(&w,receipt["operation_id"].as_str().unwrap()).await["status"],"succeeded");
    client.publish(&format!("{topic}/set"),json!({"state":"OFF"}),false).await;
    tokio::time::sleep(Wait::from_millis(150)).await;
    assert_eq!(w.get("/api/v1/info").await["epoch"],epoch);
    let scan=execute(&w,"network",NETWORK,"diagnostics.scan",json!({})).await;
    assert_eq!(scan["result"]["actuations"],1,"disabled MQTT still executed a command");
    let (_,component)=w.component().await;
    assert_eq!(execute(&w,"component",&component,"switch.set",json!({"on":false})).await["status"],"succeeded");
}

#[tokio::test]
async fn coordinator_settings_mqtt_preserves_existing_connection_and_adds_only_new_network() {
    use super::configuration_apply_tests::{candidate,accepted,outcome};
    for protocol in ["3.1.1","5"] {
        let mut w=World::start(false).await;
        let log=w.dir.path().join("broker.log");
        let file=std::fs::File::create(&log).unwrap();
        let broker_port=port();
        let _broker=Process(Command::new("mosquitto").args(["-v","-p",&broker_port.to_string()]).stdout(Stdio::null()).stderr(Stdio::from(file)).spawn().unwrap());
        let mut client=BrokerClient::connect(broker_port).await;
        w.daemon.take();
        let mut config=zeesm::config::Config::load(&w.config).unwrap();
        config.mqtt.enabled=true;config.mqtt.protocol=protocol.into();config.mqtt.broker=format!("127.0.0.1:{broker_port}");
        std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
        let topic=format!("zeesm/{NETWORK}/0x00124b0000000001");
        client.wait(&topic,"state",json!("OFF")).await;
        let connection=format!("as zeesm-{NETWORK} ");
        assert_eq!(std::fs::read_to_string(&log).unwrap().matches(&connection).count(),1);
        let (current,mut config)=candidate(&w).await;
        config.networks[0].name="MQTT preserved".into();
        let body=super::network_configuration_tests::edit(&config.networks[0],&current["revision"]);
        let receipt=accepted(&w,&body).await;
        assert_eq!(outcome(&w,receipt["operation_id"].as_str().unwrap()).await["status"],"succeeded");
        let (current,config)=candidate(&w).await;let mut network=config.networks[0].clone();
        network.id=Uuid::new_v4();network.name="New MQTT network".into();let address=format!("127.0.0.1:{}",port());network.transport=format!("tcp:{address}");
        let _emulator=Process(Command::new(env!("CARGO_BIN_EXE_zeesm-emulator")).args(["--listen",&address,"--network-id",&network.id.to_string()]).stdout(Stdio::null()).stderr(Stdio::inherit()).spawn().unwrap());
        let receipt=accepted(&w,&super::network_configuration_tests::edit(&network,&current["revision"])).await;
        assert_eq!(outcome(&w,receipt["operation_id"].as_str().unwrap()).await["status"],"succeeded");
        client.wait(&format!("zeesm/{}/0x00124b0000000001",network.id),"state",json!("OFF")).await;
        client.publish(&format!("{topic}/set"),json!({"state":"ON"}),false).await;
        client.wait(&topic,"state",json!("ON")).await;
        assert_eq!(std::fs::read_to_string(&log).unwrap().matches(&connection).count(),1,"coordinator edit reconnected another MQTT consumer");
    }
}
