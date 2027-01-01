async fn management_world(protocol:&str,delay:u64)->(World,BrokerClient,Process,String) {
    let mut w=World::start_options(false,delay).await;
    let port=port();
    let broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut client=BrokerClient::connect(port).await;
    let mut config=zeesm::config::Config::load(&w.config).unwrap();
    config.mqtt.enabled=true;config.mqtt.broker=format!("127.0.0.1:{port}");config.mqtt.protocol=protocol.into();
    std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
    let base=format!("zeesm/{NETWORK}");
    client.wait(&format!("{base}/0x00124b0000000001/availability"),"state",json!("online")).await;
    (w,client,broker,base)
}
async fn management_call(client:&mut BrokerClient,base:&str,operation:&str,payload:Value)->Value {
    let transaction=payload.get("transaction").cloned().unwrap_or(Value::Null);
    client.publish(&format!("{base}/bridge/request/{operation}"),payload,false).await;
    // An interview is answered when it finishes, and it can queue behind the start-up
    // interviews and setup of every network; other operations answer at once.
    let seconds=if operation=="device/interview" {30} else {8};
    client.wait_within(&format!("{base}/bridge/response/{operation}"),"transaction",transaction,seconds).await
}

#[tokio::test]
async fn mqtt_management_pairing_health_and_invalid_requests_use_z2m_response_shapes() {
    for protocol in ["3.1.1","5"] {
        let (w,mut client,_broker,base)=management_world(protocol,0).await;
        let health=management_call(&mut client,&base,"health_check",json!({"transaction":"health"})).await;
        assert_eq!(health,json!({"data":{"healthy":true},"status":"ok","transaction":"health"}));
        client.client.publish(format!("{base}/bridge/request/health_check"),QoS::AtLeastOnce,false,Vec::<u8>::new()).await.unwrap();
        let health=client.wait(&format!("{base}/bridge/response/health_check"),"status",json!("ok")).await;
        assert_eq!(health,json!({"data":{"healthy":true},"status":"ok"}));
        let runtime=management_call(&mut client,&base,"runtime",json!({"transaction":"rt"})).await;
        assert_eq!(runtime["status"],"ok","{runtime}");
        assert_eq!(runtime["data"]["app"]["name"],"zeesm");
        assert_eq!(runtime["data"]["networks"]["configured"],1);
        assert_eq!(runtime["data"]["connectors"]["mqtt"],true);
        let refused=management_call(&mut client,&base,"runtime",json!({"transaction":"args","x":1})).await;
        assert_eq!(refused["status"],"error","{refused}");
        for value in [json!({"time":254,"transaction":42}),json!({"time":1,"device":"coordinator","transaction":"coordinator"}),json!("0"),json!(0)] {
            let response=management_call(&mut client,&base,"permit_join",value.clone()).await;
            assert_eq!(response["status"],"ok","{response}");
            assert_eq!(response["data"]["time"],value.get("time").cloned().unwrap_or(json!(0)));
            assert_eq!(response["data"]["device"],value["device"]);
            assert!(response.get("error").is_none());
            assert!(response["data"].get("permit_join_until").is_none());
        }
        let before=w.get("/api/v1/operations").await["items"].as_array().unwrap().len();
        for (operation,payload) in [
            ("permit_join",json!({"time":255,"transaction":"limit"})),
            ("permit_join",json!({"time":-1,"transaction":"negative"})),
            ("permit_join",json!({"time":1.5,"transaction":"fraction"})),
            ("permit_join",json!({"time":60,"device":"arbitrary router","transaction":"router"})),
            ("permit_join",json!({"time":60,"unexpected":true,"transaction":"extra"})),
            ("health_check",json!({"unexpected":true,"transaction":"health-extra"})),
            ("networkmap",json!({"type":"raw","routes":true,"transaction":"map"})),
            ("device/interview",json!({"id":"unknown","transaction":"unknown"})),
            ("device/interview",json!({"id":"0x00124b0000000001","extra":true,"transaction":"interview-extra"})),
            ("backup",json!({"transaction":"administration"})),
        ] {
            let response=management_call(&mut client,&base,operation,payload).await;
            assert_eq!(response["status"],"error","{response}");assert!(response["error"].is_string());
        }
        assert_eq!(w.get("/api/v1/operations").await["items"].as_array().unwrap().len(),before);
        for transaction in [json!({"nested":"not allowed"}),json!("x".repeat(129)),json!(1.5),json!(null)] {
            client.publish(&format!("{base}/bridge/request/permit_join"),json!({"time":60,"transaction":transaction}),false).await;
            let response=client.wait(&format!("{base}/bridge/response/permit_join"),"status",json!("error")).await;
            assert!(response.get("transaction").is_none());
        }
        let outcome=execute(&w,"network",NETWORK,"diagnostics.scan",json!({})).await;
        assert_eq!(outcome["result"]["permit_join_seconds"],0);
        assert_eq!(outcome["result"]["actuations"],0);
    }
}

#[tokio::test]
async fn mqtt_management_interview_retries_keep_the_original_target_after_rename_and_restart() {
    for protocol in ["3.1.1","5"] {
        let (mut w,mut client,_broker,base)=management_world(protocol,0).await;
        let (resource,_)=w.component().await;
        let mut metadata=w.get(&format!("/api/v1/resources/{resource}")).await;
        let name=metadata["name"].clone();
        let payload=json!({"id":name,"transaction":"interview-stable"});
        let first=management_call(&mut client,&base,"device/interview",payload.clone()).await;
        assert_eq!(first,json!({"data":{"id":name},"status":"ok","transaction":"interview-stable"}));
        metadata=w.get(&format!("/api/v1/resources/{resource}")).await;
        let mut rename=request("resource",&resource,"device.settings",json!({"name":"Renamed from HTTP"}));
        rename["expected_revision"]=metadata["revision"].clone();
        let receipt:Value=w.submit(&rename).await.json().await.unwrap();
        assert_eq!(w.complete(receipt["operation_id"].as_str().unwrap()).await["status"],"succeeded");
        for restart in [false,true] {
            if restart {w.restart().await;client.wait(&format!("{base}/bridge/state"),"state",json!("online")).await;}
            assert_eq!(management_call(&mut client,&base,"device/interview",payload.clone()).await,first);
        }
        let conflict=management_call(&mut client,&base,"device/interview",json!({"id":"unknown","transaction":"interview-stable"})).await;
        assert_eq!(conflict["status"],"error");
        assert!(conflict["error"].as_str().unwrap().contains("transaction reused"));
        let page=w.get("/api/v1/operations").await;
        assert_eq!(page["items"].as_array().unwrap().iter().filter(|op|op["action"]=="device.interview").count(),1);
        let current=management_call(&mut client,&base,"device/interview",json!({"id":"0x00124b0000000001","transaction":43})).await;
        assert_eq!(current,json!({"data":{"id":"0x00124b0000000001"},"status":"ok","transaction":43}));
        let page=w.get("/api/v1/operations").await;
        assert_eq!(page["items"].as_array().unwrap().iter().filter(|op|op["action"]=="device.interview").count(),2);
    }
}

#[tokio::test]
async fn mqtt_management_reports_failed_interviews_as_errors_without_internal_results() {
    let (mut w,mut client,_broker,base)=management_world("5",0).await;
    let (resource,_)=w.component().await;
    w._emulator.0.kill().unwrap();w._emulator.0.wait().unwrap();
    for _ in 0..100 {if w.get("/api/v1/health").await["networks"][0]["state"]!="ready" {break;}tokio::time::sleep(Wait::from_millis(30)).await;}
    let response=management_call(&mut client,&base,"device/interview",json!({"id":"0x00124b0000000001","transaction":"offline"})).await;
    assert_eq!(response["status"],"error","{response}");assert!(response["error"].is_string());
    assert!(response["data"].get("operation_id").is_none());
    assert_eq!(w.get(&format!("/api/v1/resources/{resource}")).await["id"],resource);
}

#[tokio::test]
async fn mqtt_management_reuses_a_transaction_only_after_its_durable_retention_expires() {
    let (mut w,mut client,_broker,base)=management_world("5",0).await;
    let payload=json!({"time":1,"transaction":"retention"});
    assert_eq!(management_call(&mut client,&base,"permit_join",payload).await["status"],"ok");
    w.daemon.take();
    let conn=rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let saved:Vec<(String,String)>=conn.prepare("SELECT key,body FROM inventory_entries WHERE section='bridge_requests'").unwrap().query_map([],|r|Ok((r.get(0)?,r.get(1)?))).unwrap().collect::<Result<_,_>>().unwrap();
    assert_eq!(saved.len(),1);
    for (key,body) in saved {
        let mut value:Value=serde_json::from_str(&body).unwrap();value["expires_at"]=json!((Utc::now()-Duration::seconds(1)).to_rfc3339());
        conn.execute("UPDATE inventory_entries SET body=?1 WHERE section='bridge_requests' AND key=?2",[value.to_string(),key]).unwrap();
    }
    drop(conn);
    w.restart().await;client.wait(&format!("{base}/bridge/state"),"state",json!("online")).await;
    let response=management_call(&mut client,&base,"permit_join",json!({"time":0,"transaction":"retention"})).await;
    assert_eq!(response,json!({"status":"ok","data":{"time":0},"transaction":"retention"}));
    let page=w.get("/api/v1/operations").await;
    assert_eq!(page["items"].as_array().unwrap().iter().filter(|op|op["action"]=="network.permit_join").count(),2);
}

#[tokio::test]
async fn mqtt_management_same_ieee_and_transaction_are_isolated_across_four_networks() {
    let (mut w,networks,_emulators)=multiple_network_tests::start_four(0).await;
    let port=port();
    let _broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut client=BrokerClient::connect_with_limit(port,4*1024*1024).await;
    let mut config=zeesm::config::Config::load(&w.config).unwrap();
    config.mqtt.enabled=true;config.mqtt.broker=format!("127.0.0.1:{port}");
    let resources=mixed_workload_tests::all(&w,"resources").await;
    for protocol in ["3.1.1","5"] {
        config.mqtt.protocol=protocol.into();
        for (i,network) in networks.iter().enumerate(){config.mqtt.base_topics.insert(network.parse().unwrap(),format!("management/{protocol}/{i}"));}
        std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
        multiple_network_tests::networks_ready(&w,4).await;
        let mut online=std::collections::BTreeSet::new();
        tokio::time::timeout(Wait::from_secs(20),async {
            while online.len()<4 {
                let message=client.rx.recv().await.unwrap();
                for i in 0..4 {
                    if message.topic==format!("management/{protocol}/{i}/bridge/state") && serde_json::from_slice::<Value>(&message.payload).unwrap()["state"]=="online" {online.insert(i);}
                }
            }
        }).await.unwrap();
        for (i,network) in networks.iter().enumerate() {
            let base=format!("management/{protocol}/{i}");
            let response=management_call(&mut client,&base,"device/interview",json!({"id":"0x00124b0000000001","transaction":"same"})).await;
            assert_eq!(response["status"],"ok","{response}");
            let id=&resources.iter().find(|r|r["network_id"]==*network&&r["external_ids"]["ieee"]=="0x00124b0000000001").unwrap()["id"];
            let operations=w.get("/api/v1/operations").await;
            assert_eq!(operations["items"].as_array().unwrap().iter().filter(|op|op["action"]=="device.interview"&&op["target"]["id"]==*id).count(),if protocol=="5" {2}else{1});
            let number=if protocol=="5" {64}else{63};
            let response=management_call(&mut client,&base,"group/add",json!({"friendly_name":format!("Network {protocol}"),"id":number.to_string(),"transaction":"group-same"})).await;
            assert_eq!(response["status"],"ok","{response}");
            assert_eq!(management_call(&mut client,&base,"group/members/add",json!({"device":"0x00124b0000000001","group":number.to_string(),"endpoint":1,"transaction":"member-same"})).await["status"],"ok");
            let group=w.get("/api/v1/groups").await["items"].as_array().unwrap().iter().find(|g|g["network_id"]==*network&&g["zigbee_group_id"]==number).unwrap().clone();
            let component=group["members"][0].as_str().unwrap();
            assert!(resources.iter().find(|r|r["id"]==*id).unwrap()["components"].as_array().unwrap().iter().any(|c|c["id"]==component));
        }
        cleanup_drained(&w).await;
        assert_eq!(cleanup_db(&w).query_row("SELECT count(*) FROM mqtt_availability",[],|r|r.get::<_,i64>(0)).unwrap(),800);
    }
}

#[tokio::test]
async fn mqtt_network_settings_read_and_change_this_networks_own_options() {
    let (w,mut client,_broker,base)=management_world("5",0).await;
    // The view: options with how they apply; no connection details for the MQTT principal.
    let view=management_call(&mut client,&base,"network/settings",json!({"transaction":"view"})).await;
    assert_eq!(view["status"],"ok","{view}");
    let options=&view["data"]["options"];
    assert_eq!(options["autostart"],json!({"value":true,"default":true,"applies":"live","changed_with":"network.settings.set"}));
    assert_eq!(options["transmit_power_dbm"]["applies"],"network_stopped");
    assert_eq!(options["channel"]["changed_with"],"network.channel.set");
    assert_eq!(options["connection"]["value"],Value::Null,"{view}");
    assert!(!view.to_string().contains("tcp:127.0.0.1"),"{view}");
    // Live settings change on a running network; the configuration follows.
    let set=management_call(&mut client,&base,"network/settings/set",json!({"transaction":"set","reconnect_limit_seconds":0,
        "logging":{"level":"debug","expires_at":(chrono::Utc::now()+chrono::Duration::hours(1)).to_rfc3339()}})).await;
    assert_eq!(set["status"],"ok","{set}");
    let network=w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["reconnect_limit_seconds"],0,"{network}");
    assert_eq!(network["state"],"ready","{network}");
    let view=management_call(&mut client,&base,"network/settings",json!({"transaction":"view2"})).await;
    assert_eq!(view["data"]["options"]["logging"]["value"]["level"],"debug","{view}");
    // Transmit power needs the network stopped; connection settings are not this request's.
    let power=management_call(&mut client,&base,"network/settings/set",json!({"transaction":"power","transmit_power_dbm":3})).await;
    assert_eq!(power["status"],"error","{power}");
    let transport=management_call(&mut client,&base,"network/settings/set",json!({"transaction":"transport","transport":"tcp:127.0.0.1:1"})).await;
    assert_eq!(transport["status"],"error","{transport}");
    let empty=management_call(&mut client,&base,"network/settings/set",json!({"transaction":"empty"})).await;
    assert_eq!(empty["status"],"error","{empty}");
    // The recovery policy lets Start restore by itself: without the MQTT recovery opt-in the
    // connector cannot change it, and the network keeps its policy.
    let recovery=management_call(&mut client,&base,"network/settings/set",json!({"transaction":"recovery","recovery":"manual"})).await;
    assert_eq!(recovery["status"],"error","{recovery}");
    assert_eq!(management_call(&mut client,&base,"network/settings",json!({"transaction":"view3"})).await["data"]["options"]["recovery"]["value"],"restore_blank");
}
#[tokio::test]
async fn mqtt_network_runtime_extensions_preserve_transactions_while_radio_stopped() {
    for protocol in ["3.1.1","5"] {
        let (w,mut client,_broker,base)=management_world(protocol,0).await;
        for (action,state) in [("network/stop","stopped"),("network/start","ready"),("network/restart","ready")] {
            let reply=management_call(&mut client,&base,action,json!({"transaction":action})).await;
            assert_eq!(reply["status"],"ok","{reply}");
            assert_eq!(reply["data"]["state"],state);
            if action!="network/start" {assert_eq!(reply["data"]["checkpoint_refresh"],"saved","{reply}");}
            assert_eq!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],state);
            if action=="network/stop" {
                use super::configuration_apply_tests::{candidate,accepted,outcome};
                let (current,mut config)=candidate(&w).await;config.networks[0].transmit_power_dbm=Some(-9);
                let body=super::network_configuration_tests::edit(&config.networks[0],&current["revision"]);
                let receipt=accepted(&w,&body).await;
                assert_eq!(outcome(&w,receipt["operation_id"].as_str().unwrap()).await["status"],"succeeded");
            } else {
                assert_eq!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["capabilities"]["transmit_power_dbm"],-9);
            }

            let repeated=management_call(&mut client,&base,action,json!({"transaction":action})).await;
            assert_eq!(repeated,reply);
        }
    }
}

#[tokio::test]
async fn mqtt_topology_extension_uses_shared_scan_and_durable_retry_identity() {
    for protocol in ["3.1.1","5"] {
        let (w,mut client,_broker,base)=management_world(protocol,0).await;
        let body=json!({"transaction":"map-fixture"});
        let reply=management_call(&mut client,&base,"network/map/scan",body.clone()).await;
        assert_eq!(reply["status"],"ok","{reply}");
        let map=w.get(&format!("/api/v1/networks/{NETWORK}/topology")).await;
        assert_eq!(reply["data"]["completed_at"],map["items"][0]["completed_at"]);
        let repeated=management_call(&mut client,&base,"network/map/scan",body).await;
        assert_eq!(repeated,reply);
    }
}

#[tokio::test]
async fn mqtt_backup_export_requires_opt_in_and_uses_only_configured_recipients() {
    use super::backup_export_tests::stop;
    for protocol in ["3.1.1","5"] {
        let (mut w,mut client,_broker,base)=management_world(protocol,0).await;stop(&w).await;
        let denied=management_call(&mut client,&base,"network/backup/export",json!({"transaction":"denied"})).await;assert_eq!(denied["status"],"error","{denied}");
        let key=zeesm::backup_archive::generate_identity();let mut config=zeesm::config::Config::load(&w.config).unwrap();config.backup.recipients=vec![key.to_public().to_string()];config.backup.mqtt_exports=true;
        std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;stop(&w).await;
        let denied=management_call(&mut client,&base,"network/backup/export",json!({"transaction":"recipient-injection","recipients":[zeesm::backup_archive::generate_identity().to_public().to_string()]})).await;assert_eq!(denied["status"],"error");
        let payload=json!({"transaction":"export"});let r=management_call(&mut client,&base,"network/backup/export",payload.clone()).await;assert_eq!(r["status"],"ok","{r}");
        let id=r["data"]["artifact"]["artifact_id"].as_str().unwrap();
        let response=w.client.get(format!("{}/api/v1/artifacts/{id}",w.url)).bearer_auth(&w.token).send().await.unwrap();assert_eq!(response.status(),200);let bytes=response.bytes().await.unwrap();
        assert!(zeesm::backup_archive::read(bytes.as_ref(),&key,|_,r|{std::io::copy(r,&mut std::io::sink())?;Ok(())}).is_ok());
        assert_eq!(management_call(&mut client,&base,"network/backup/export",payload).await,r);
    }
}

#[tokio::test]
async fn mqtt_coordinator_recovery_requires_separate_opt_in_and_preserves_retries() {
    use super::coordinator_recovery_tests::{export, replace_radio};
    for protocol in ["3.1.1", "5"] {
        let (mut w, mut client, _broker, base) = management_world(protocol, 0).await;
        let mut config = zeesm::config::Config::load(&w.config).unwrap();
        config.backup.mqtt_exports = true; config.backup.recipients = vec![zeesm::backup_archive::generate_identity().to_public().to_string()];
        std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap(); w.restart().await; backup_export_tests::stop(&w).await;
        let denied = management_call(&mut client, &base, "network/recover", json!({"transaction":"export-only"})).await;
        assert_eq!(denied["status"], "error", "{denied}");
        config.backup.mqtt_exports = false; config.backup.mqtt_recovery = true;
        std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap(); w.restart().await; export(&w, NETWORK).await;
        let denied = management_call(&mut client, &base, "network/backup/export", json!({"transaction":"recovery-only"})).await;
        assert_eq!(denied["status"], "error", "{denied}");
        replace_radio(&mut w, "normal", 0).await;
        let body = json!({"transaction":"recover"});
        let result = management_call(&mut client, &base, "network/recover", body.clone()).await;
        assert_eq!(result["status"], "ok", "{result}"); assert_eq!(result["data"]["security_state_verified"], true);
        assert_eq!(management_call(&mut client, &base, "network/recover", body).await, result);
        assert_eq!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"], "stopped");
    }
}

#[tokio::test]
async fn mqtt_automatic_recovery_start_uses_the_network_policy_without_export_authority() {
    use super::coordinator_recovery_tests::{export,replace_radio};
    for protocol in ["3.1.1","5"] {
        let (mut w,mut client,_broker,base)=management_world(protocol,0).await;
        export(&w,NETWORK).await; replace_radio(&mut w,"normal",0).await;
        let request=json!({"transaction":"automatic-recovery-start"});
        let result=management_call(&mut client,&base,"network/start",request.clone()).await;
        assert_eq!(result["status"],"ok","{result}");
        assert_eq!(management_call(&mut client,&base,"network/start",request).await,result);
        assert_eq!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],"ready");
        let denied=management_call(&mut client,&base,"network/backup/export",json!({"transaction":"no-export-authority"})).await;
        assert_eq!(denied["status"],"error");
    }
}

#[tokio::test]
async fn mqtt_coordinator_snapshot_has_separate_opt_in_and_no_encryption_requirement(){
    for protocol in ["3.1.1","5"] {
        let (mut w,mut client,_broker,base)=management_world(protocol,0).await;
        assert_eq!(management_call(&mut client,&base,"network/backup",json!({"transaction":"denied"})).await["status"],"error");
        let mut config=zeesm::config::Config::load(&w.config).unwrap();config.backup.mqtt_snapshots=true;
        assert!(config.backup.recipients.is_empty());std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
        let payload=json!({"transaction":"snapshot"});let result=management_call(&mut client,&base,"network/backup",payload.clone()).await;
        assert_eq!(result["status"],"ok","{result}");assert_eq!(result["data"]["retained"],true);assert_eq!(result["data"]["restorable"],false);
        assert_eq!(management_call(&mut client,&base,"network/backup",payload).await,result);
        assert_eq!(management_call(&mut client,&base,"network/backup/export",json!({"transaction":"no-export"})).await["status"],"error");
        assert_eq!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],"ready");
    }
}

#[tokio::test]
async fn mqtt_permit_join_device_selects_the_whole_network_the_coordinator_or_one_router(){
    for protocol in ["3.1.1","5"] {
        let (w,mut client,_broker,base)=management_world(protocol,0).await;
        let resources=w.get("/api/v1/resources").await;
        let router=resources["items"].as_array().unwrap().iter().find(|r|r["external_ids"]["ieee"]=="0x00124b0000000001").unwrap().clone();
        let path=format!("/api/v1/networks/{NETWORK}");
        // Without a device the whole network opens.
        let response=management_call(&mut client,&base,"permit_join",json!({"time":60,"transaction":"whole"})).await;
        assert_eq!(response,json!({"data":{"time":60},"status":"ok","transaction":"whole"}));
        let n=w.get(&path).await;assert_eq!(n["permit_join_scope"],"network");assert!(n["permit_join_via"].is_null());
        // "coordinator" keeps the coordinator-only window; a friendly name or IEEE address names a router.
        for (device,scope,transaction) in [(json!("coordinator"),"coordinator","only"),(json!("0x00124b0000000001"),"router","by-ieee"),(router["name"].clone(),"router","by-name")] {
            let response=management_call(&mut client,&base,"permit_join",json!({"time":30,"device":device,"transaction":transaction})).await;
            assert_eq!(response["status"],"ok","{response}");
            assert_eq!(response["data"],json!({"time":30,"device":device}));
            let n=w.get(&path).await;assert_eq!(n["permit_join_scope"],scope,"{n}");
            assert_eq!(n["permit_join_via"],if scope=="router"{router["id"].clone()}else{Value::Null});
        }
        let outcome=execute(&w,"network",NETWORK,"diagnostics.scan",json!({})).await;
        assert_eq!(outcome["result"]["pairing"]["routers"]["0x00124b0000000001"],30);
        assert_eq!(outcome["result"]["permit_join_seconds"],0);
        // An empty or non-text device is refused before admission.
        let before=w.get("/api/v1/operations").await["items"].as_array().unwrap().len();
        for (device,transaction) in [(json!(""),"empty"),(json!(1),"number")] {
            let response=management_call(&mut client,&base,"permit_join",json!({"time":30,"device":device,"transaction":transaction})).await;
            assert_eq!(response["status"],"error","{response}");
        }
        assert_eq!(w.get("/api/v1/operations").await["items"].as_array().unwrap().len(),before);
        let response=management_call(&mut client,&base,"permit_join",json!({"time":0,"transaction":"close"})).await;
        assert_eq!(response["status"],"ok","{response}");
        let n=w.get(&path).await;assert!(n["permit_join_until"].is_null()&&n["permit_join_scope"].is_null()&&n["permit_join_via"].is_null());
    }
}

/// Whether any file below `dir` contains the published install-code example in either case.
fn install_code_stored(dir:&std::path::Path)->bool {
    std::fs::read_dir(dir).unwrap().flatten().any(|entry|{
        let path=entry.path();
        if path.is_dir(){return install_code_stored(&path);}
        std::fs::read(&path).is_ok_and(|bytes|[&b"83FED3407A939723"[..],&b"83fed3407a939723"[..]].iter().any(|needle|bytes.windows(needle.len()).any(|w|w==*needle)))
    })
}

#[tokio::test]
async fn mqtt_install_code_add_opens_pairing_for_that_device_without_echoing_the_code(){
    let code="83FED3407A939723A5C639B26916D505C3B5";
    let value=format!("Z:00124B00AABBCCDD$I:{code}");
    for protocol in ["3.1.1","5"] {
        let (w,mut client,_broker,base)=management_world(protocol,0).await;
        // The Z2M value names the device; the whole network opens for the longest window and
        // the reply names only the device.
        let response=management_call(&mut client,&base,"install_code/add",json!({"value":value,"transaction":"code"})).await;
        assert_eq!(response,json!({"data":{"ieee":"0x00124b00aabbccdd"},"status":"ok","transaction":"code"}));
        let n=w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        assert_eq!(n["permit_join_scope"],"network");assert!(n["permit_join_until"].is_string());
        let outcome=execute(&w,"network",NETWORK,"diagnostics.scan",json!({})).await;
        assert_eq!(outcome["result"]["pairing"]["install_codes"]["0x00124b00aabbccdd"]["bytes"],18);
        // A retried transaction resolves the same operation; the stored copy keeps only the address.
        let retry=management_call(&mut client,&base,"install_code/add",json!({"value":value,"transaction":"code"})).await;
        assert_eq!(retry,response);
        assert!(!install_code_stored(&w.dir.path().join("data")));
        // The scalar form is accepted; a wrong CRC is refused without repeating the code.
        let scalar=management_call(&mut client,&base,"install_code/add",json!(value)).await;
        assert_eq!(scalar["status"],"ok","{scalar}");
        let bad=format!("Z:00124B00AABBCCDD$I:{}4",&code[..35]);
        let refused=management_call(&mut client,&base,"install_code/add",json!({"value":bad,"transaction":"bad"})).await;
        assert_eq!(refused["status"],"error","{refused}");
        assert!(refused["error"].as_str().unwrap().contains("check characters"),"{refused}");
        assert!(!refused.to_string().contains("83FED340"));
        assert!(!install_code_stored(&w.dir.path().join("data")));
        let response=management_call(&mut client,&base,"permit_join",json!({"time":0,"transaction":"close"})).await;
        assert_eq!(response["status"],"ok","{response}");
    }
}

#[tokio::test]
async fn mqtt_bridge_logging_publishes_the_networks_new_log_lines() {
    let (w,mut client,_broker,base)=management_world("5",0).await;
    // Debug lines for this network, set through configuration with the required expiry.
    let (current,mut config)=crate::configuration_apply_tests::candidate(&w).await;
    config.networks[0].logging=Some(zeesm::logging::Settings{level:"debug".into(),expires_at:Some((Utc::now()+Duration::hours(1)).to_rfc3339())});
    let receipt=crate::configuration_apply_tests::accepted(&w,&crate::network_configuration_tests::edit(&config.networks[0],&current["revision"])).await;
    let applied=crate::configuration_apply_tests::outcome(&w,receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(applied["status"],"succeeded","{applied}");
    let (_,component)=w.component().await;
    let op=execute(&w,"component",&component,"switch.set",json!({"on":true})).await;
    let id=op["operation_id"].as_str().unwrap().to_owned();
    let topic=format!("{base}/bridge/logging");
    let line=tokio::time::timeout(Wait::from_secs(8),async{
        loop {
            let p=client.rx.recv().await.unwrap();
            if p.topic!=topic {continue;}
            assert!(!p.retain,"log lines are not retained");
            let body:Value=serde_json::from_slice(&p.payload).unwrap();
            if body["message"].as_str().is_some_and(|m|m.contains("coordinator command dequeued")&&m.contains(&id)) {
                return body;
            }
        }
    }).await.unwrap_or_else(|_|panic!("the network's debug line for {id} was not published on {topic}"));
    assert_eq!(line["level"],"debug","{line}");
    assert_eq!(line["namespace"],"zeesm::radio::queue","{line}");
    assert!(line["message"].as_str().unwrap().contains("switch.set"),"{line}");
    assert_eq!(line.as_object().unwrap().len(),3,"Zigbee2MQTT's level, message and namespace only: {line}");
}

#[tokio::test]
async fn mqtt_options_restart_and_bridge_info_follow_the_networks_own_settings() {
    for protocol in ["3.1.1","5"] {
        let (w,mut client,_broker,base)=management_world(protocol,0).await;
        let settings=|| async {w.get(&format!("/api/v1/networks/{NETWORK}/settings")).await["options"]["logging"]["value"].clone()};
        // The reply and `bridge/info` with the new level, in whichever order they come.
        async fn options(client:&mut BrokerClient,base:&str,level:&str)->(Value,Value) {
            let info=format!("{base}/bridge/info");
            client.publish(&format!("{base}/bridge/request/options"),json!({"options":{"advanced":{"log_level":level}},"transaction":level}),false).await;
            let mut seen=client.collect_until(&format!("{base}/bridge/response/options"),"transaction",json!(level),10).await;
            let reply=bodies(&seen,&format!("{base}/bridge/response/options")).pop().unwrap();
            if !bodies(&seen,&info).iter().any(|i|i["log_level"]==level) {
                seen.extend(client.collect_until(&info,"log_level",json!(level),10).await);
            }
            let published=bodies(&seen,&info).into_iter().rfind(|i|i["log_level"]==level).unwrap();
            (reply,published)
        }
        // Zigbee2MQTT's debug level is this network's debug logging for an hour.
        let (reply,info)=options(&mut client,&base,"debug").await;
        assert_eq!(reply,json!({"data":{"restart_required":false},"status":"ok","transaction":"debug"}));
        let logging=settings().await;
        assert_eq!(logging["level"],"debug","{logging}");
        let expires=chrono::DateTime::parse_from_rfc3339(logging["expires_at"].as_str().unwrap()).unwrap();
        let minutes=(expires.with_timezone(&Utc)-Utc::now()).num_minutes();
        assert!((59..=60).contains(&minutes),"{logging}");
        assert_eq!(info["config"]["advanced"]["log_level"],"debug","{info}");
        assert_eq!(info["mqtt"]["version"],if protocol=="5"{5}else{4},"{info}");
        assert_eq!(info["restart_required"],false);
        assert!(info["supported_operations"].as_array().unwrap().contains(&json!("restart")));
        // `warning` is zeesm's `warn`.
        let (reply,info)=options(&mut client,&base,"warning").await;
        assert_eq!(reply["status"],"ok","{reply}");
        assert_eq!(settings().await,json!({"level":"warn"}));
        assert_eq!(info["config"]["advanced"]["log_level"],"warning","{info}");
        // A request with a setting zeesm does not change over MQTT changes nothing.
        let before=w.get("/api/v1/operations").await["items"].as_array().unwrap().len();
        for (options,path) in [
            (json!({"advanced":{"log_level":"info","channel":15}}),"options.advanced.channel"),
            (json!({"homeassistant":{"enabled":false}}),"options.homeassistant"),
            (json!({"serial":{"port":"/dev/ttyACM1"}}),"options.serial"),
        ] {
            let reply=management_call(&mut client,&base,"options",json!({"options":options,"transaction":path})).await;
            assert_eq!(reply["status"],"error","{reply}");
            assert!(reply["error"].as_str().unwrap().starts_with(&format!("{path}: ")),"{reply}");
        }
        assert_eq!(w.get("/api/v1/operations").await["items"].as_array().unwrap().len(),before);
        assert_eq!(settings().await,json!({"level":"warn"}));
        // Device options zeesm does not have are refused before any applies.
        let (resource,_)=w.component().await;
        let reply=management_call(&mut client,&base,"device/options",json!({"id":"0x00124b0000000001","options":{"ha_exposure":"none","qos":1},"transaction":"qos"})).await;
        assert_eq!(reply["status"],"error","{reply}");
        assert!(reply["error"].as_str().unwrap().starts_with("options.qos: "),"{reply}");
        assert_eq!(w.get(&format!("/api/v1/resources/{resource}")).await["ha_exposure"],"mqtt");
        // The connector's own lines name their network: a refused command's warning reaches
        // that network's bridge/logging.
        client.publish(&format!("{base}/0x00124b0000000001/set"),json!({"state":"BOGUS"}),false).await;
        let line=tokio::time::timeout(Wait::from_secs(8),async{
            loop {
                let p=client.rx.recv().await.unwrap();
                if p.topic!=format!("{base}/bridge/logging") {continue;}
                let body:Value=serde_json::from_slice(&p.payload).unwrap();
                if body["message"].as_str().is_some_and(|m|m.contains("MQTT device command refused")) {return body;}
            }
        }).await.expect("the refused command's warning is published on bridge/logging");
        assert_eq!(line["level"],"warning","{line}");
        assert_eq!(line["namespace"],"zeesm::mqtt","{line}");
        // `restart` restarts this network's coordinator session; the empty payload is accepted.
        let reply=management_call(&mut client,&base,"restart",json!({"transaction":"restart"})).await;
        assert_eq!(reply,json!({"data":{},"status":"ok","transaction":"restart"}));
        assert_eq!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],"ready");
        client.client.publish(format!("{base}/bridge/request/restart"),QoS::AtLeastOnce,false,Vec::<u8>::new()).await.unwrap();
        let reply=client.wait_within(&format!("{base}/bridge/response/restart"),"status",json!("ok"),15).await;
        assert_eq!(reply,json!({"data":{},"status":"ok"}));
        let restarts=w.get("/api/v1/operations").await["items"].as_array().unwrap().iter().filter(|o|o["action"]=="network.restart").count();
        assert_eq!(restarts,2);
        assert_eq!(management_call(&mut client,&base,"restart",json!({"transaction":"bad","force":true})).await["status"],"error");
    }
}
