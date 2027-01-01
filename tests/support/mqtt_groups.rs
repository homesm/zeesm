async fn mqtt_group_world(protocol:&str,multi:bool)->(World,BrokerClient,Process,String) {
    let mut w=World::start_shape(false,0,2,0,multi).await;
    let port=port();let broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut client=BrokerClient::connect(port).await;
    let mut config=zeesm::config::Config::load(&w.config).unwrap();config.mqtt.enabled=true;config.mqtt.protocol=protocol.into();config.mqtt.broker=format!("127.0.0.1:{port}");
    std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
    let base=format!("zeesm/{NETWORK}");
    client.wait(&format!("{base}/0x00124b0000000001/availability"),"state",json!("online")).await;
    (w,client,broker,base)
}
async fn wait_group(client:&mut BrokerClient,base:&str,id:u16,status:&str,members:usize)->Value {
    tokio::time::timeout(Wait::from_secs(8),async {
        loop {
            let p=client.rx.recv().await.unwrap();
            if p.topic!=format!("{base}/bridge/groups") {continue;}
            let values:Value=serde_json::from_slice(&p.payload).unwrap();
            if let Some(group)=values.as_array().unwrap().iter().find(|g|g["id"]==id&&g["zeesm"]["status"]==status&&g["members"].as_array().unwrap().len()==members) {
                assert!(!p.retain);return group.clone();
            }
        }
    }).await.expect("matching MQTT group inventory missing")
}
async fn group_record(w:&World,id:u16)->Value {
    w.get("/api/v1/groups").await["items"].as_array().unwrap().iter().find(|g|g["zigbee_group_id"]==id).unwrap().clone()
}

#[tokio::test]
async fn mqtt_groups_create_members_rename_control_remove_and_retry_survive_restart() {
    for protocol in ["3.1.1","5"] {
        let (mut w,mut client,_broker,base)=mqtt_group_world(protocol,true).await;
        let add=json!({"friendly_name":"Kitchen","id":"21","transaction":"create"});
        assert_eq!(management_call(&mut client,&base,"group/add",add.clone()).await,json!({"status":"ok","data":{"friendly_name":"Kitchen","id":21},"transaction":"create"}));
        let auto=management_call(&mut client,&base,"group/add",json!({"friendly_name":"Spare","transaction":"auto"})).await;
        assert_eq!(auto["status"],"ok");assert_eq!(auto["data"]["id"],1);
        let created=group_record(&w,21).await;let id=created["id"].as_str().unwrap().to_owned();
        for endpoint in [json!("default"),json!("2"),json!(2)] {
            let payload=json!({"device":"0x00124b0000000001","group":"Kitchen","endpoint":endpoint,"skip_disable_reporting":true,"transaction":format!("member-{endpoint}")});
            let response=management_call(&mut client,&base,"group/members/add",payload).await;
            assert_eq!(response["status"],"ok","{response}");
            assert_eq!(response["data"],json!({"device":"0x00124b0000000001","group":"Kitchen","endpoint":endpoint}));
        }
        let members=group_record(&w,21).await;
        assert_eq!(members["members"].as_array().unwrap().len(),2);
        assert_eq!(members["members"],members["confirmed_members"]);
        client.publish(&format!("{base}/Kitchen/set"),json!({"state":"ON"}),false).await;
        client.wait(&format!("{base}/21"),"state",json!("ON")).await;
        let rename=json!({"from":"Kitchen","to":"Living room","homeassistant_rename":false,"transaction":"rename"});
        assert_eq!(management_call(&mut client,&base,"group/rename",rename.clone()).await,json!({"status":"ok","data":{"from":"Kitchen","to":"Living room","homeassistant_rename":false},"transaction":"rename"}));
        let renamed=group_record(&w,21).await;
        assert_eq!(renamed["id"],id);assert_eq!(renamed["members"],members["members"]);
        assert_eq!(renamed["revision"],renamed["observed_revision"]);
        let device=w.get("/api/v1/resources").await["items"].as_array().unwrap().iter().find(|r|r["external_ids"]["ieee"]=="0x00124b0000000001").unwrap().clone();
        let device_rename=json!({"from":"0x00124b0000000001","to":"Ceiling lamp","transaction":"device-rename"});
        assert_eq!(management_call(&mut client,&base,"device/rename",device_rename.clone()).await["status"],"ok");
        assert_eq!(w.get(&format!("/api/v1/resources/{}",device["id"].as_str().unwrap())).await["name"],"Ceiling lamp");
        w.restart().await;
        let inventory=wait_group(&mut client,&base,21,"confirmed",2).await;
        assert_eq!(inventory["friendly_name"],"21");assert_eq!(inventory["description"],"Living room");
        assert_eq!(inventory["members"].as_array().unwrap().iter().map(|m|m["endpoint"].as_u64().unwrap()).collect::<std::collections::BTreeSet<_>>(),[1,2].into());
        for (op,payload) in [("group/add",add.clone()),("group/rename",rename),("device/rename",device_rename)] {assert_eq!(management_call(&mut client,&base,op,payload).await["status"],"ok");}
        assert_eq!(w.get("/api/v1/groups").await["items"].as_array().unwrap().len(),2);
        client.publish(&format!("{base}/21/set"),json!({"state":"OFF"}),false).await;client.wait(&format!("{base}/21"),"state",json!("OFF")).await;
        let removed_member=management_call(&mut client,&base,"group/members/remove",json!({"device":"Ceiling lamp","group":"Living room","endpoint":2,"transaction":"remove-member"})).await;
        assert_eq!(removed_member["status"],"ok");assert_eq!(group_record(&w,21).await["members"].as_array().unwrap().len(),1);
        let remove=json!({"id":"Living room","force":false,"transaction":"remove"});
        let first=management_call(&mut client,&base,"group/remove",remove.clone()).await;
        assert_eq!(first,json!({"status":"ok","data":{"id":"Living room","force":false},"transaction":"remove"}));
        w.restart().await;client.wait(&format!("{base}/bridge/state"),"state",json!("online")).await;
        assert_eq!(management_call(&mut client,&base,"group/remove",remove).await,first);
        assert_eq!(management_call(&mut client,&base,"group/add",add).await["data"]["id"],21,"historical retry must not recreate removed group");
        assert_eq!(w.get("/api/v1/groups").await["items"].as_array().unwrap().len(),1);
    }
}

#[tokio::test]
async fn mqtt_groups_failed_readback_is_not_success_and_observed_inventory_stays_distinct() {
    for protocol in ["3.1.1","5"] {
        let (w,mut client,_broker,base)=mqtt_group_world(protocol,false).await;
        assert_eq!(management_call(&mut client,&base,"group/add",json!({"friendly_name":"Readback","id":"42","transaction":"group"})).await["status"],"ok");
        assert_eq!(management_call(&mut client,&base,"group/members/add",json!({"device":"0x00124b0000000001","group":"42","endpoint":1,"transaction":"switch"})).await["status"],"ok");
        // The independent fixture's temperature endpoint cannot accept group membership.
        client.publish(&format!("{base}/bridge/request/group/members/add"),json!({"device":"0x00124b0000000002","group":"42","endpoint":1,"transaction":"unsupported"}),false).await;
        let inventory=wait_group(&mut client,&base,42,"partial",1).await;
        assert_eq!(inventory["zeesm"]["membership_confirmed"],false);
        client.wait(&format!("{base}/42"),"state",Value::Null).await;
        let response=client.wait(&format!("{base}/bridge/response/group/members/add"),"transaction",json!("unsupported")).await;
        assert_eq!(response["status"],"error");assert!(response["error"].as_str().unwrap().contains("not all group members"));
        let group=group_record(&w,42).await;assert_eq!(group["members"].as_array().unwrap().len(),2);assert_eq!(group["confirmed_members"].as_array().unwrap().len(),1);
        let retry=management_call(&mut client,&base,"group/members/add",json!({"device":"0x00124b0000000002","group":"42","endpoint":1,"transaction":"unsupported"})).await;
        assert_eq!(retry,response);
        assert_eq!(management_call(&mut client,&base,"group/members/remove",json!({"device":"0x00124b0000000002","group":"42","endpoint":1,"transaction":"recover"})).await["status"],"ok");
        client.publish(&format!("{base}/42/set"),json!({"state":"ON"}),false).await;client.wait(&format!("{base}/42"),"state",json!("ON")).await;
    }
}

#[tokio::test]
async fn mqtt_group_and_rename_validation_preserves_permissions_names_and_failed_storage() {
    let (mut w,mut client,_broker,base)=mqtt_group_world("5",false).await;
    let (resource,_)=w.component().await;
    assert_eq!(management_call(&mut client,&base,"group/add",json!({"friendly_name":"Safe","id":"31","transaction":"new"})).await["status"],"ok");
    for (operation,value) in [
        ("group/add",json!({"friendly_name":"Safe","transaction":"duplicate-name"})),
        ("group/add",json!({"friendly_name":"Another","id":"31","transaction":"duplicate-id"})),
        ("group/add",json!({"friendly_name":"Bad","id":32,"transaction":"wrong-id-type"})),
        ("group/add",json!({"friendly_name":"Bad","id":"65535","transaction":"reserved-id"})),
        ("group/add",json!({"friendly_name":"bad/#","transaction":"bad-topic"})),
        ("group/remove",json!({"id":"31","force":true,"transaction":"unsafe"})),
        ("group/rename",json!({"from":"31","to":"New","homeassistant_rename":true,"transaction":"unsupported-ha"})),
        ("group/members/add",json!({"device":"0x00124b0000000001","group":"31","endpoint":241,"transaction":"invalid-endpoint"})),
        ("group/members/add",json!({"device":"0x00124b0000000001","group":"31","endpoint":1,"skip_disable_reporting":false,"transaction":"reporting-change"})),
        ("group/members/add",json!({"device":"unknown","group":"31","endpoint":1,"transaction":"unknown-device"})),
        ("group/members/add",json!({"device":"0x00124b0000000001","group":"31","endpoint":1,"principal":"admin","transaction":"forged-principal"})),
        ("device/rename",json!({"from":"0x00124b0000000001","to":"Safe","transaction":"alias-collision"})),
        ("device/rename",json!({"from":"0x00124b0000000001","to":"é".repeat(65),"transaction":"name-byte-limit"})),
        ("device/rename",json!({"last":true,"to":"New","transaction":"last"})),
        ("device/rename",json!({"from":"0x00124b0000000001","to":"New","ha_exposure":"zha","transaction":"exposure"})),
    ] {assert_eq!(management_call(&mut client,&base,operation,value).await["status"],"error", "{operation}");}
    let group=group_record(&w,31).await;
    let issued=w.client.post(format!("{}/api/v1/credentials",w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":"rename-reader","scopes":["read"]})).send().await.unwrap();
    assert_eq!(issued.status(),200);
    let issued:Value=issued.json().await.unwrap();let reader=issued["token"].as_str().unwrap();
    let mut rename=request("group",group["id"].as_str().unwrap(),"group.rename",json!({"name":"Denied"}));rename["expected_revision"]=group["revision"].clone();
    assert_eq!(w.client.post(format!("{}/api/v1/operations",w.url)).bearer_auth(reader).json(&rename).send().await.unwrap().status(),403);
    let old=w.get(&format!("/api/v1/resources/{resource}")).await;
    let db=cleanup_db(&w);
    db.execute_batch("CREATE TRIGGER reject_mqtt_rename BEFORE UPDATE ON inventory_entries BEGIN SELECT RAISE(FAIL,'injected persistence failure'); END; CREATE TRIGGER reject_mqtt_insert BEFORE INSERT ON inventory_entries BEGIN SELECT RAISE(FAIL,'injected persistence failure'); END;").unwrap();
    assert_eq!(management_call(&mut client,&base,"group/rename",json!({"from":"31","to":"Unsaved"})).await["status"],"error");
    assert_eq!(management_call(&mut client,&base,"device/rename",json!({"from":"0x00124b0000000001","to":"Unsaved device"})).await["status"],"error");
    assert_eq!(group_record(&w,31).await["name"],"Safe");assert_eq!(w.get(&format!("/api/v1/resources/{resource}")).await["name"],old["name"]);
    db.execute_batch("DROP TRIGGER reject_mqtt_rename; DROP TRIGGER reject_mqtt_insert;").unwrap();
    assert_eq!(management_call(&mut client,&base,"group/rename",json!({"from":"31","to":"Saved"})).await["status"],"ok");
    assert_eq!(management_call(&mut client,&base,"device/rename",json!({"from":"0x00124b0000000001","to":"Saved device"})).await["status"],"ok");
    w.restart().await;assert_eq!(group_record(&w,31).await["name"],"Saved");assert_eq!(w.get(&format!("/api/v1/resources/{resource}")).await["name"],"Saved device");
}

#[tokio::test]
async fn mqtt_group_inventory_exceeds_ordinary_packet_size_without_losing_members() {
    let mut w=World::start_extra(false,0,32,0,false,&["--workload","twelve-properties"]).await;
    let resources=w.get("/api/v1/resources").await;
    let members=resources["items"].as_array().unwrap().iter().map(|r|r["components"].as_array().unwrap().iter().find(|c|c["capabilities"].as_array().unwrap().iter().any(|v|v["id"]=="zeesm.switch")).unwrap()["id"].clone()).collect::<Vec<_>>();
    assert_eq!(members.len(),32);
    // All 256 creations first, then each outcome: `submit_settled` waits out the public API's
    // twenty-requests/second admission rate, so no request waits on a fixed sleep.
    let mut created=vec![];
    for id in 1..=256 {
        let response=w.submit_settled(&request("network",NETWORK,"group.create",json!({"name":format!("Group {id}"),"zigbee_group_id":id,"members":members}))).await;
        assert_eq!(response.status(),202);
        created.push(response.json::<Value>().await.unwrap()["operation_id"].as_str().unwrap().to_owned());
    }
    for operation in &created {
        let result=w.complete(operation).await;
        assert_eq!(result["status"],"succeeded","{result}");
    }
    let port=port();let _broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut config=zeesm::config::Config::load(&w.config).unwrap();config.mqtt.enabled=true;config.mqtt.broker=format!("127.0.0.1:{port}");
    for protocol in ["3.1.1","5"] {
        config.mqtt.protocol=protocol.into();let mut client=BrokerClient::connect_with_limit(port,4*1024*1024).await;
        std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
        tokio::time::timeout(Wait::from_secs(20),async {
            loop {
                let p=client.rx.recv().await.unwrap();if p.topic!=format!("zeesm/{NETWORK}/bridge/groups") {continue;}
                assert!(p.payload.len()>256*1024 && p.payload.len()<4*1024*1024);
                let groups:Value=serde_json::from_slice(&p.payload).unwrap();let groups=groups.as_array().unwrap();
                assert_eq!(groups.len(),256);assert!(groups.iter().all(|g|g["members"].as_array().unwrap().len()==32&&g["zeesm"]["membership_confirmed"]==true));
                break;
            }
        }).await.unwrap();
        client.publish(&format!("zeesm/{NETWORK}/256/set"),json!({"state":"ON"}),false).await;
        client.wait(&format!("zeesm/{NETWORK}/256"),"state",json!("ON")).await;
    }
}

#[tokio::test]
async fn mqtt_group_light_set_fields_map_to_shared_group_actions() {
    let mut w=World::start_extra(false,0,3,0,false,&["--standard-capabilities","--color-capabilities","25"]).await;
    let port=port();let _broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut client=BrokerClient::connect(port).await;
    let mut config=zeesm::config::Config::load(&w.config).unwrap();config.mqtt.enabled=true;config.mqtt.broker=format!("127.0.0.1:{port}");
    std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
    let base=format!("zeesm/{NETWORK}");let light=format!("{base}/0x00124b0000000001");
    client.wait(&format!("{light}/availability"),"state",json!("online")).await;
    // Without an ID the shared allocation chooses the lowest free one.
    let add=management_call(&mut client,&base,"group/add",json!({"friendly_name":"Lamps","transaction":"lamps"})).await;
    assert_eq!(add["status"],"ok","{add}");assert_eq!(add["data"]["id"],1);let group=format!("{base}/1");
    for device in ["0x00124b0000000001","0x00124b0000000003"] {
        let added=management_call(&mut client,&base,"group/members/add",json!({"device":device,"group":"Lamps","transaction":device})).await;
        assert_eq!(added["status"],"ok","{added}");
    }
    // The plain switch has no level, so the group brightness follows the light alone.
    client.publish(&format!("{group}/set"),json!({"brightness":120,"transition":0.5}),false).await;
    client.wait(&light,"brightness",json!(120)).await;client.wait(&group,"brightness",json!(120)).await;
    client.publish(&format!("{group}/set"),json!({"state":"ON","brightness":200}),false).await;
    assert_eq!(client.wait(&light,"brightness",json!(200)).await["state"],"ON");
    client.publish(&format!("{group}/set"),json!({"color_temp":300}),false).await;client.wait(&light,"color_temp",json!(300)).await;
    client.publish(&format!("{group}/set"),json!({"color":{"x":0.5,"y":0.25}}),false).await;
    client.wait(&light,"color",json!({"x":0.5,"y":0.25,"hue":0.0,"saturation":50.0,"h":0.0,"s":50.0})).await;
    client.publish(&format!("{group}/set"),json!({"color":{"hue":180,"saturation":100}}),false).await;
    client.wait(&light,"color",json!({"x":0.5,"y":0.25,"hue":180.0,"saturation":100.0,"h":180.0,"s":100.0})).await;
    for invalid in [json!({"brightness":255}),json!({"color_temp":501}),json!({"state":"OFF","brightness":10}),json!({"color":{"x":0.2}}),json!({"brightness":10,"transition":-1}),json!({"transition":1}),json!({"state":"ON","effect":"blink"})] {
        client.publish(&format!("{group}/set"),invalid,false).await;
    }
    client.publish(&format!("{group}/set"),json!({"brightness":50}),false).await;
    client.wait(&light,"brightness",json!(50)).await;client.wait(&group,"brightness",json!(50)).await;
    assert_eq!(execute(&w,"network",NETWORK,"diagnostics.scan",json!({})).await["result"]["actuations"],6);
    // State-only control keeps working; its publication carries the shared brightness.
    client.publish(&format!("{group}/set"),json!({"state":"OFF"}),false).await;
    let state=client.wait(&group,"state",json!("OFF")).await;assert_eq!(state["brightness"],50);
    // Several light properties in one message, as Home Assistant's JSON light sends them: a
    // transition with a plain state switches at once.
    client.publish(&format!("{group}/set"),json!({"state":"ON","transition":1}),false).await;
    client.wait(&group,"state",json!("ON")).await;
    client.publish(&format!("{group}/set"),json!({"brightness":10,"color_temp":300,"color":{"h":360,"s":50}}),false).await;
    // One state message may carry several of the three changes.
    let wanted=json!({"x":0.5,"y":0.25,"hue":360.0,"saturation":50.0,"h":360.0,"s":50.0});
    tokio::time::timeout(Wait::from_secs(8),async{let (mut level,mut color)=(false,false);while !(level&&color){let p=client.rx.recv().await.unwrap();
        if p.topic==light && let Ok(v)=serde_json::from_slice::<Value>(&p.payload) {level|=v["brightness"]==10;color|=v["color"]==wanted;}}}).await.expect("level and colour not published");
    // Off and on are one group command each; the level and both colours one command each.
    assert_eq!(execute(&w,"network",NETWORK,"diagnostics.scan",json!({})).await["result"]["actuations"],11);
}
