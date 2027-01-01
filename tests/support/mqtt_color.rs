#[tokio::test]
async fn mqtt_color_uses_shared_capabilities_units_limits_and_rejects_invalid_commands() {
    let port=port();let _broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut client=BrokerClient::connect(port).await;
    let mut w=World::start_extra(false,0,2,0,false,&["--color-capabilities","25"]).await;
    let config=std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(&w.config,format!("{config}\n[mqtt]\nenabled=true\nbroker=\"127.0.0.1:{port}\"\n")).unwrap();w.restart().await;
    let base=format!("zeesm/{NETWORK}");let device=format!("{base}/0x00124b0000000001");
    let devices=tokio::time::timeout(Wait::from_secs(8),async {loop {let p=client.rx.recv().await.unwrap();if p.topic==format!("{base}/bridge/devices") {break serde_json::from_slice::<Value>(&p.payload).unwrap();}}}).await.unwrap();
    let exposes=&devices.as_array().unwrap().iter().find(|d|d["ieee_address"]=="0x00124b0000000001").unwrap()["definition"]["exposes"];
    let ct=exposes.as_array().unwrap().iter().find(|e|e["name"]=="color_temp").unwrap();assert_eq!(ct["value_min"],153);assert_eq!(ct["value_max"],500);assert_eq!(ct["access"],7);
    assert!(exposes.as_array().unwrap().iter().any(|e|e["name"]=="color_xy"&&e["features"].as_array().unwrap().len()==2));
    let initial=client.wait(&device,"color_temp",json!(250)).await;assert_eq!(initial["color_mode"],"xy");assert!(initial["color"]["hue"].is_number());
    for (payload,key,value) in [
        (json!({"color":{"x":0.5,"y":0.25},"transition":0.123}),"color",json!({"x":0.5,"y":0.25,"hue":0.0,"saturation":50.0,"h":0.0,"s":50.0})),
        (json!({"color":{"hue":180,"saturation":100}}),"color",json!({"x":0.5,"y":0.25,"hue":180.0,"saturation":100.0,"h":180.0,"s":100.0})),
        (json!({"color_temp":500.0}),"color_temp",json!(500))
    ] {client.publish(&format!("{device}/set"),payload,false).await;let state=client.wait(&device,key,value).await;assert_eq!(state["state"],"OFF");}
    for invalid in [json!({"color_temp":152}),json!({"color_temp":501}),json!({"color_temp":200.5}),json!({"color":{"x":1,"y":0.3}}),json!({"color":{"hue":361,"saturation":50}}),json!({"color":{"hue":100,"saturation":101}}),json!({"color":{"x":0.2,"y":0.2,"hue":20}}),json!({"color":{"x":0.2}}),json!({"color_temp":300,"transition":6553.5}),json!({"color_temp_2":300})] {
        client.publish(&format!("{device}/set"),invalid,false).await;
    }
    client.publish(&format!("{device}/get"),json!({"color_temp":""}),false).await;
    assert_eq!(client.wait(&device,"color_temp",json!(500)).await["state"],"OFF");
    assert_eq!(execute(&w,"network",NETWORK,"diagnostics.scan",json!({})).await["result"]["actuations"],3);
    let r=w.get("/api/v1/resources").await["items"].as_array().unwrap().iter().find(|r|r["external_ids"]["ieee"]=="0x00124b0000000001").unwrap().clone();
    for (id,action) in [("zeesm.color_xy","color.xy.set"),("zeesm.color_hs","color.hs.set"),("zeesm.color_temperature","color.temperature.set")] {
        let c=r["components"].as_array().unwrap().iter().find(|c|c["capabilities"].as_array().unwrap().iter().any(|cap|cap["id"]==id)).unwrap();
        let ops=w.get("/api/v1/operations").await;
        let op=ops["items"].as_array().unwrap().iter().find(|o|o["action"]==action).unwrap();assert_eq!(op["target"]["id"],c["id"]);assert_eq!(op["status"],"succeeded");
        assert!(op["evidence"].as_array().unwrap().iter().any(|e|e["kind"]=="observed_state"&&e["confirmation"]=="matched"),"{op}");
    }
}

#[tokio::test]
async fn mqtt_color_invalid_readings_are_null_and_modes_are_not_guessed() {
    let port=port();let _broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut client=BrokerClient::connect(port).await;
    let mut w=World::start_extra(false,0,2,0,false,&["--color-capabilities","16","--invalid-standard-values"]).await;
    let config=std::fs::read_to_string(&w.config).unwrap();std::fs::write(&w.config,format!("{config}\n[mqtt]\nenabled=true\nbroker=\"127.0.0.1:{port}\"\n")).unwrap();w.restart().await;
    let device=format!("zeesm/{NETWORK}/0x00124b0000000001");let state=client.wait(&device,"state",json!("OFF")).await;
    assert_eq!(state.get("color_temp"),Some(&Value::Null));assert_eq!(state.get("color_mode"),Some(&Value::Null));assert!(state.get("color").is_none());
    client.publish(&format!("{device}/set"),json!({"color":{"x":0.5,"y":0.5}}),false).await;
    client.publish(&format!("{device}/get"),json!({"color_temp":""}),false).await;client.wait(&device,"state",json!("OFF")).await;
    assert_eq!(execute(&w,"network",NETWORK,"diagnostics.scan",json!({})).await["result"]["actuations"],0);
}
