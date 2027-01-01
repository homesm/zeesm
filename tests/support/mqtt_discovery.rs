#[tokio::test]
async fn mqtt_device_removal_cleans_retained_availability_across_offline_deletion_and_base_change() {
    for disabled in [false,true] {
        let port=port();let _broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
        let mut client=BrokerClient::connect(port).await;let mut w=World::start(false).await;
        let config=std::fs::read_to_string(&w.config).unwrap();
        let enabled=format!("{config}\n[mqtt]\nenabled=true\ndiscovery=true\nbroker=\"127.0.0.1:{port}\"\n");
        std::fs::write(&w.config,&enabled).unwrap();w.restart().await;
        let (id,cid)=w.component().await;let old=format!("zeesm/{NETWORK}/0x00124b0000000001/availability");let discovery=format!("homeassistant/switch/zeesm_{cid}/config");
        client.wait(&old,"state",json!("online")).await;
        client.publish("external/0x00124b0000000001/availability",json!({"state":"online"}),true).await;
        if disabled {std::fs::write(&w.config,&config).unwrap();w.restart().await;}
        let body=super::lifecycle_tests::forget_request(&w,&id,false).await;let response=w.submit(&body).await;assert_eq!(response.status(),202,"{}",response.text().await.unwrap());
        if disabled {std::fs::write(&w.config,&enabled).unwrap();w.restart().await;}
        let mut stale=std::collections::BTreeSet::from([old.clone(),discovery.clone()]);
        tokio::time::timeout(Wait::from_secs(5),async{while !stale.is_empty(){let p=client.rx.recv().await.unwrap();if p.payload.is_empty(){stale.remove(p.topic.as_str());}}}).await.unwrap();
        let remaining=format!("zeesm/{NETWORK}/0x00124b0000000002/availability");
        let changed=format!("{enabled}\n[mqtt.base_topics]\n\"{NETWORK}\"=\"renamed\"\n");std::fs::write(&w.config,changed).unwrap();w.restart().await;
        client.wait("renamed/0x00124b0000000002/availability","state",json!("online")).await;
        // Wait for the persisted broker-echo acknowledgements before checking a fresh subscription.
        let db=rusqlite::Connection::open_with_flags(w.dir.path().join("data/zeesm.sqlite"),rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let pending=||db.query_row("SELECT (SELECT count(*) FROM mqtt_availability WHERE stale=1)+(SELECT count(*) FROM mqtt_discovery WHERE stale=1)",[],|r|r.get::<_,i64>(0)).unwrap();
        for _ in 0..100 {if pending()==0{break;}tokio::time::sleep(Wait::from_millis(30)).await;}
        assert_eq!(pending(),0,"both availability and discovery cleanup must be persisted");
        assert_eq!(db.query_row("SELECT count(*) FROM mqtt_availability",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        let mut fresh=BrokerClient::connect(port).await;let until=tokio::time::Instant::now()+Wait::from_millis(600);let mut external=false;
        while let Ok(Some(p))=tokio::time::timeout_at(until,fresh.rx.recv()).await {
            // A late live tombstone is successful deletion, not retained content.
            assert!(p.payload.is_empty() || ![old.as_str(),remaining.as_str(),discovery.as_str()].contains(&p.topic.as_str()),"stale topic {} retained={} bytes={}",p.topic,p.retain,p.payload.len());
            external|=p.topic=="external/0x00124b0000000001/availability";
        }
        assert!(external,"cleanup touched an unowned topic");
    }
}

#[tokio::test]
async fn mqtt_discovery_exposure_rename_and_profile_cleanup_survive_connector_restart() {
    let port=port();let _broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut client=BrokerClient::connect(port).await;
    let mut w=World::start_extra(false,0,2,0,false,&["--standard-capabilities"]).await;
    let config=std::fs::read_to_string(&w.config).unwrap();
    let enabled=format!("{config}\n[mqtt]\nenabled=true\ndiscovery=true\nbroker=\"127.0.0.1:{port}\"\n");
    std::fs::write(&w.config,&enabled).unwrap();w.restart().await;
    let r=w.get("/api/v1/resources").await["items"].as_array().unwrap().iter().find(|r|r["components"].as_array().unwrap().len()==7).unwrap().clone();
    let resource=r["id"].as_str().unwrap();
    let component=|key:&str|r["components"].as_array().unwrap().iter().find(|c|c["key"]==key).unwrap()["id"].as_str().unwrap();
    // The endpoint's switch and level are one light; the temperature keeps its sensor.
    let light_topic=format!("homeassistant/light/zeesm_{}_light/config",component("output"));
    let temperature_topic=format!("homeassistant/sensor/zeesm_{}/config",component("temperature"));
    client.client.subscribe(&light_topic,QoS::AtLeastOnce).await.unwrap();
    let original=client.wait(&light_topic,"state_topic",json!(format!("zeesm/{NETWORK}/0x00124b0000000001"))).await;
    assert_eq!(original["name"],Value::Null);
    client.publish("homeassistant/sensor/external/config",json!({"owned_by":"another_gateway"}),true).await;
    assert_eq!(execute(&w,"resource",resource,"device.settings",json!({"name":"Kitchen sensor"})).await["status"],"succeeded");
    // Entity names never repeat the device name: a rename changes the device's name only.
    let renamed=tokio::time::timeout(Wait::from_secs(8),async{loop{let p=client.rx.recv().await.unwrap();
        if p.topic==light_topic && let Ok(v)=serde_json::from_slice::<Value>(&p.payload) && v["device"]["name"]=="Kitchen sensor" {break v;}}}).await.expect("renamed discovery missing");
    assert_eq!(renamed["unique_id"],original["unique_id"]);assert_eq!(renamed["state_topic"],original["state_topic"]);
    assert_eq!(renamed["name"],Value::Null);
    assert_eq!(execute(&w,"resource",resource,"device.settings",json!({"ha_exposure":"zha"})).await["status"],"succeeded");
    let mut removed=std::collections::BTreeSet::from([light_topic.clone(),temperature_topic.clone()]);
    tokio::time::timeout(Wait::from_secs(5),async{while !removed.is_empty(){let p=client.rx.recv().await.unwrap();if p.payload.is_empty(){removed.remove(p.topic.as_str());}}}).await.unwrap();
    // Ordinary MQTT remains usable independently of automatic HA discovery.
    client.publish(&format!("zeesm/{NETWORK}/0x00124b0000000001/set"),json!({"state":"ON"}),false).await;
    client.wait(&format!("zeesm/{NETWORK}/0x00124b0000000001"),"state",json!("ON")).await;
    let other=w.get("/api/v1/resources").await["items"].as_array().unwrap().iter().find(|r|r["id"]!=resource).unwrap()["id"].as_str().unwrap().to_owned();
    assert_eq!(execute(&w,"resource",&other,"device.settings",json!({"name":"Kitchen sensor"})).await["status"],"succeeded");
    // A broker barrier command follows the ambiguous alias. No toggle may be admitted,
    // even if the connector's publication cache has not processed the rename yet.
    client.publish(&format!("zeesm/{NETWORK}/Kitchen sensor/set"),json!({"state":"TOGGLE"}),false).await;
    client.publish(&format!("zeesm/{NETWORK}/0x00124b0000000001/set"),json!({"state":"OFF"}),false).await;
    client.wait(&format!("zeesm/{NETWORK}/0x00124b0000000001"),"state",json!("OFF")).await;
    assert!(!w.get("/api/v1/operations").await["items"].as_array().unwrap().iter().any(|op|op["action"]=="switch.toggle"));
    assert_eq!(execute(&w,"resource",&other,"device.settings",json!({"name":"Room temperature"})).await["status"],"succeeded");
    client.publish(&format!("zeesm/{NETWORK}/Kitchen sensor/set"),json!({"state":"ON"}),false).await;
    client.wait(&format!("zeesm/{NETWORK}/0x00124b0000000001"),"state",json!("ON")).await;
    assert_eq!(execute(&w,"resource",resource,"device.settings",json!({"ha_exposure":"mqtt"})).await["status"],"succeeded");
    client.wait(&light_topic,"unique_id",original["unique_id"].clone()).await;
    client.client.subscribe(&temperature_topic,QoS::AtLeastOnce).await.unwrap();client.wait(&temperature_topic,"device_class",json!("temperature")).await;
    // Change the profile while the connector is disabled. Cleanup must use its durable ledger.
    std::fs::write(&w.config,enabled.replace("enabled=true","enabled=false")).unwrap();w.restart().await;
    assert_eq!(execute(&w,"resource",resource,"profile.assign",json!({"profile_id":"standard.on_off"})).await["status"],"succeeded");
    std::fs::write(&w.config,&enabled).unwrap();w.restart().await;
    // The on/off profile makes the device a plain switch: the light retires and the switch
    // returns under the identifier it had before entities were planned per function.
    tokio::time::timeout(Wait::from_secs(5),async{loop{let p=client.rx.recv().await.unwrap();if p.topic==light_topic && p.payload.is_empty(){break;}}}).await.unwrap();
    let db=rusqlite::Connection::open_with_flags(w.dir.path().join("data/zeesm.sqlite"),rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    for _ in 0..50 {
        let count:i64=db.query_row("SELECT count(*) FROM mqtt_discovery WHERE stale=1",[],|r|r.get(0)).unwrap();
        if count==0 {break;}tokio::time::sleep(Wait::from_millis(50)).await;
    }
    // Each device: its function, its link quality sensor and its firmware update entity; and
    // the bridge's connection, version, pairing, restart and log level entities.
    assert_eq!(db.query_row("SELECT count(*) FROM mqtt_discovery",[],|r|r.get::<_,i64>(0)).unwrap(),11);
    let switch_topic=format!("homeassistant/switch/zeesm_{}/config",component("output"));
    assert_eq!(db.query_row("SELECT count(*) FROM mqtt_discovery WHERE topic=?1",[&switch_topic],|r|r.get::<_,i64>(0)).unwrap(),1);
    let mut fresh=BrokerClient::connect(port).await;
    let until=tokio::time::Instant::now()+Wait::from_millis(700);let mut external=false;
    while let Ok(Some(p))=tokio::time::timeout_at(until,fresh.rx.recv()).await {
        assert_ne!(p.topic,light_topic,"old discovery survived broker cleanup");
        if p.topic=="homeassistant/sensor/external/config" {external=true;}
    }
    assert!(external,"cleanup removed another gateway's discovery");
}

#[cfg(feature="zha")]
#[tokio::test]
async fn zha_exposure_waits_for_durable_mqtt_cleanup_across_restarts() {
    let port=port();let _broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut client=BrokerClient::connect(port).await;let mut w=World::start(false).await;
    let (id,cid)=w.component().await;let config=std::fs::read_to_string(&w.config).unwrap();
    let enabled=format!("{config}\n[mqtt]\nenabled=true\ndiscovery=true\nbroker=\"127.0.0.1:{port}\"\n[zha]\nenabled=true\n");
    std::fs::write(&w.config,&enabled).unwrap();w.restart().await;
    let topic=format!("homeassistant/switch/zeesm_{cid}/config");client.client.subscribe(&topic,QoS::AtLeastOnce).await.unwrap();
    client.wait(&topic,"state_topic",json!(format!("zeesm/{NETWORK}/0x00124b0000000001"))).await;
    std::fs::write(&w.config,enabled.replacen("[mqtt]\nenabled=true","[mqtt]\nenabled=false",1)).unwrap();w.restart().await;
    execute(&w,"resource",&id,"device.settings",json!({"ha_exposure":"zha"})).await;
    for _ in 0..2 {
        let mut ws=super::zha_tests::Peer::connect(&w,&w.token).await;ws.hello().await;
        let page=ws.rpc("zha.inventory.page",json!({})).await;
        let r=page["result"]["items"].as_array().unwrap().iter().find(|r|r["id"]==id).unwrap();
        assert_eq!(r["zha"]["blocked_reason"],"mqtt_discovery_cleanup_pending");assert_eq!(r["zha"]["exposed"],false);
        assert_eq!(ws.rpc("zha.command",request("component",&cid,"switch.toggle",json!({}))).await["error"]["data"]["code"],"exposure_pending");
        drop(ws);w.restart().await;
    }
    std::fs::write(&w.config,enabled).unwrap();w.restart().await;
    let mut ws=super::zha_tests::Peer::connect(&w,&w.token).await;ws.hello().await;
    let sub=ws.rpc("zha.subscribe",json!({})).await;assert_eq!(sub["result"]["mode"],"snapshot");
    let mut exposed=false;
    for _ in 0..50 {
        let m=ws.next().await;
        if m["method"]=="zha.snapshot.page" {exposed|=m["params"]["data"]["resources"].as_array().unwrap().iter().any(|r|r["id"]==id&&r["zha"]["exposed"]==true);}
        if m["method"]=="zha.change" && m["params"]["change"]["kind"]=="resource.upsert" && m["params"]["change"]["data"]["id"]==id {exposed=m["params"]["change"]["data"]["zha"]["exposed"]==true;}
        if exposed {break;}
    }
    assert!(exposed,"cleanup failed to enable ZHA exposure");
    let op=ws.rpc("zha.command",request("component",&cid,"switch.set",json!({"on":true}))).await;
    assert_eq!(w.complete(op["result"]["operation_id"].as_str().unwrap()).await["status"],"succeeded");
    let mut fresh=BrokerClient::connect(port).await;let until=tokio::time::Instant::now()+Wait::from_millis(500);
    while let Ok(Some(p))=tokio::time::timeout_at(until,fresh.rx.recv()).await{assert_ne!(p.topic,topic,"MQTT retained discovery still exposes the ZHA device");}
}
