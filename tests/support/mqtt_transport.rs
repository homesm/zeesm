#[tokio::test]
async fn mqtt_password_authentication_accepts_short_private_secrets_and_rejects_wrong_credentials() {
    let mut w=World::start(false).await;let port=port();let db=w.dir.path().join("passwords");let secret=w.dir.path().join("mqtt-secret");
    let password=Uuid::new_v4().simple().to_string();
    assert!(Command::new("mosquitto_passwd").args(["-b","-c"]).arg(&db).arg("gateway").arg(&password).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success());
    let brokerconfig=w.dir.path().join("password-broker.conf");let plain=super::port();
    std::fs::write(&brokerconfig,format!("user root\nper_listener_settings true\nlistener {plain} 127.0.0.1\nallow_anonymous true\nlistener {port} 127.0.0.1\nallow_anonymous false\npassword_file {}\n",db.display())).unwrap();
    let _broker=Process(Command::new("mosquitto").arg("-c").arg(&brokerconfig).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut config=zeesm::config::Config::load(&w.config).unwrap();config.mqtt.enabled=true;config.mqtt.broker=format!("127.0.0.1:{port}");config.mqtt.username=Some("gateway".into());config.mqtt.password_file=Some(secret.clone());
    for protocol in ["3.1.1","5"] {
        for valid in [false,true] {
            config.mqtt.protocol=protocol.into();let base=format!("password/{protocol}/{valid}");config.mqtt.base_topics.insert(NETWORK.parse().unwrap(),base.clone());
            std::fs::write(&secret,if valid{format!("{password}\n")}else{"wrong\n".into()}).unwrap();
            #[cfg(unix)] {use std::os::unix::fs::PermissionsExt;std::fs::set_permissions(&secret,std::fs::Permissions::from_mode(0o600)).unwrap();}
            let mut client=BrokerClient::connect(plain).await;std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
            if valid {client.wait(&format!("{base}/0x00124b0000000001/availability"),"state",json!("online")).await;}
            else {let until=tokio::time::Instant::now()+Wait::from_secs(2);while let Ok(Some(p))=tokio::time::timeout_at(until,client.rx.recv()).await {assert!(!p.topic.starts_with(&format!("{base}/")));}}
        }
    }
}

#[tokio::test]
async fn mqtt5_rejects_live_retained_commands_and_recovers_cleanly_after_broker_restart() {
    let port=port();let start=||Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut broker=Some(start());let mut client=BrokerClient::connect(port).await;let mut w=World::start(false).await;
    let original=std::fs::read_to_string(&w.config).unwrap();std::fs::write(&w.config,format!("{original}\n[mqtt]\nenabled=true\nprotocol=\"5\"\ndiscovery=true\nbroker=\"127.0.0.1:{port}\"\n")).unwrap();w.restart().await;
    let base=format!("zeesm/{NETWORK}");let device=format!("{base}/0x00124b0000000001");
    client.wait(&format!("{device}/availability"),"state",json!("online")).await;
    // A live MQTT 3 publisher retains this command. MQTT 5 Retain As Published must preserve the flag at the gateway.
    client.publish(&format!("{device}/set"),json!({"state":"TOGGLE"}),true).await;
    client.publish(&format!("{base}/bridge/request/health_check"),json!({"transaction":"barrier"}),false).await;
    client.wait(&format!("{base}/bridge/response/health_check"),"transaction",json!("barrier")).await;
    assert!(!w.get("/api/v1/operations").await["items"].as_array().unwrap().iter().any(|o|o["action"]=="switch.toggle"));
    client.publish(&format!("{device}/set"),json!({"state":"ON"}),false).await;client.wait(&device,"state",json!("ON")).await;
    broker.take();drop(client);
    let (_,cid)=w.component().await;assert_eq!(execute(&w,"component",&cid,"switch.set",json!({"on":false})).await["status"],"succeeded");
    broker=Some(start());client=BrokerClient::connect(port).await;client.wait(&device,"state",json!("OFF")).await;
    client.publish(&format!("{device}/set"),json!({"state":"ON"}),false).await;client.wait(&device,"state",json!("ON")).await;
    drop(broker);
}

fn mqtt_certificates(dir:&std::path::Path,prefix:&str)->(std::path::PathBuf,zeesm::config::Tls) {
    let ca=dir.join(format!("{prefix}-ca.pem"));let cakey=dir.join(format!("{prefix}-ca.key"));let key=dir.join(format!("{prefix}.key"));let csr=dir.join(format!("{prefix}.csr"));let cert=dir.join(format!("{prefix}.pem"));let ext=dir.join(format!("{prefix}.ext"));
    std::fs::write(&ext,"subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth,clientAuth\n").unwrap();
    for args in [vec!["req","-x509","-newkey","rsa:2048","-nodes","-sha256","-days","1","-subj","/CN=Test MQTT CA","-addext","basicConstraints=critical,CA:TRUE","-keyout",cakey.to_str().unwrap(),"-out",ca.to_str().unwrap()],vec!["req","-new","-newkey","rsa:2048","-nodes","-subj","/CN=localhost","-keyout",key.to_str().unwrap(),"-out",csr.to_str().unwrap()],vec!["x509","-req","-in",csr.to_str().unwrap(),"-CA",ca.to_str().unwrap(),"-CAkey",cakey.to_str().unwrap(),"-CAcreateserial","-days","1","-sha256","-extfile",ext.to_str().unwrap(),"-out",cert.to_str().unwrap()]] {
        assert!(Command::new("openssl").args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success());
    }
    #[cfg(unix)] {use std::os::unix::fs::PermissionsExt;std::fs::set_permissions(&key,std::fs::Permissions::from_mode(0o600)).unwrap();}
    (ca,zeesm::config::Tls{certificate_file:cert,private_key_file:key})
}

#[tokio::test]
async fn mqtt_tls_checks_ca_hostname_and_client_identity_with_both_protocols() {
    let mut w=World::start(false).await;let (ca,identity)=mqtt_certificates(w.dir.path(),"trusted");let (wrongca,_)=mqtt_certificates(w.dir.path(),"untrusted");
    let plain=port();let secure=port();let brokerconfig=w.dir.path().join("mosquitto.conf");
    std::fs::write(&brokerconfig,format!("user root\nper_listener_settings true\nlistener {plain} 127.0.0.1\nallow_anonymous true\nlistener {secure} 127.0.0.1\nallow_anonymous true\nrequire_certificate true\ncafile {}\ncertfile {}\nkeyfile {}\n",ca.display(),identity.certificate_file.display(),identity.private_key_file.display())).unwrap();
    let _broker=Process(Command::new("mosquitto").arg("-c").arg(&brokerconfig).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut config=zeesm::config::Config::load(&w.config).unwrap();config.mqtt.enabled=true;
    for protocol in ["3.1.1","5"] {
        for mode in ["wrong-ca","wrong-name","no-client","valid"] {
            let base=format!("tls/{protocol}/{mode}");config.mqtt.base_topics.insert(NETWORK.parse().unwrap(),base.clone());config.mqtt.protocol=protocol.into();config.mqtt.broker=format!("{}:{secure}",if mode=="wrong-name" {"127.0.0.1"}else{"localhost"});
            config.mqtt.tls=Some(zeesm::config::BrokerTls{ca_file:if mode=="wrong-ca"{wrongca.clone()}else{ca.clone()},client_identity:(mode!="no-client").then_some(identity.clone())});
            let mut client=BrokerClient::connect(plain).await;std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
            if mode=="valid" {
                let device=format!("{base}/0x00124b0000000001");client.wait(&format!("{device}/availability"),"state",json!("online")).await;
                client.publish(&format!("{device}/set"),json!({"state":"ON"}),false).await;client.wait(&device,"state",json!("ON")).await;
            }else{
                let until=tokio::time::Instant::now()+Wait::from_secs(2);while let Ok(Some(p))=tokio::time::timeout_at(until,client.rx.recv()).await{assert!(!p.topic.starts_with(&format!("{base}/")),"unauthenticated broker connection published data");}
                let (_,cid)=w.component().await;assert_eq!(execute(&w,"component",&cid,"switch.set",json!({"on":false})).await["status"],"succeeded");
            }
        }
    }
}
