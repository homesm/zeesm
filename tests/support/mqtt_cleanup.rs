fn cleanup_db(w: &World) -> rusqlite::Connection {
    rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap()
}
fn stale_topics(db: &rusqlite::Connection) -> i64 {
    db.query_row("SELECT (SELECT count(*) FROM mqtt_availability WHERE stale=1)+(SELECT count(*) FROM mqtt_discovery WHERE stale=1)",[],|r|r.get(0)).unwrap()
}
async fn cleanup_drained(w: &World) {
    let db=cleanup_db(w);
    // Removal is bounded to eight topics in flight, each awaiting its broker echo and its
    // ledger write: 1,600 topics took 16 to 25 seconds alone on the development VM, so the
    // budget allows for a loaded host rather than racing that rate.
    tokio::time::timeout(Wait::from_secs(90),async {
        while stale_topics(&db)!=0 {tokio::time::sleep(Wait::from_millis(40)).await;}
    }).await.unwrap_or_else(|_|panic!("{} stale topics remain",stale_topics(&db)));
}

// One test per MQTT protocol version, so the two run at the same time.
#[tokio::test]
async fn mqtt_large_cleanup_retries_failed_storage_without_republishing_and_keeps_control_live() {
    large_cleanup("3.1.1").await;
}
#[tokio::test]
async fn mqtt_5_large_cleanup_retries_failed_storage_without_republishing_and_keeps_control_live() {
    large_cleanup("5").await;
}
async fn large_cleanup(protocol: &str) {
        let port=port();
        let _broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
        let mut client=BrokerClient::connect_with_limit(port,4*1024*1024).await;
        let gate=CleanupEchoGate::start(port,protocol=="5").await;
        let mut w=World::start_extra(false,0,200,0,false,&["--workload","twelve-properties"]).await;
        let mut config=zeesm::config::Config::load(&w.config).unwrap();
        config.mqtt.enabled=true;config.mqtt.discovery=true;config.mqtt.protocol=protocol.into();config.mqtt.broker=format!("127.0.0.1:{}",gate.port);
        config.mqtt.base_topics.insert(NETWORK.parse().unwrap(),"cleanup/old".into());
        std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
        // Observe the whole inventory through the broker before changing the configuration:
        // every topic the ledger owns, not only the 200 availability topics, since discovery
        // and availability publications interleave and the last discovery topics can arrive
        // after the last availability topic on a loaded host.
        let mut old=std::collections::BTreeSet::new();
        let owned=|| -> usize {cleanup_db(&w).query_row("SELECT (SELECT count(*) FROM mqtt_availability)+(SELECT count(*) FROM mqtt_discovery)",[],|r|r.get::<_,i64>(0)).unwrap() as usize};
        tokio::time::timeout(Wait::from_secs(30),async {
            loop {
                let p=client.rx.recv().await.unwrap();
                if p.topic.starts_with("homeassistant/") || p.topic.ends_with("/availability") {old.insert(p.topic);}
                if old.iter().filter(|t|t.ends_with("/availability")).count()==200 && old.len()>=owned() {break;}
            }
        }).await.unwrap();
        assert!(old.len()>1000,"fixture must exceed inbound queue capacity by a wide margin");
        client.publish("external/availability",json!({"state":"online"}),true).await;
        let db=cleanup_db(&w);
        gate.drop_echo.store(true,std::sync::atomic::Ordering::SeqCst);
        config.mqtt.discovery=false;config.mqtt.base_topics.insert(NETWORK.parse().unwrap(),"cleanup/new".into());
        std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
        let mut withheld=0;
        tokio::time::timeout(Wait::from_secs(20),async {while withheld<8 {let p=client.rx.recv().await.unwrap();if p.payload.is_empty(){withheld+=1;}}}).await.unwrap();
        tokio::time::timeout(Wait::from_secs(3),async {while gate.dropped.load(std::sync::atomic::Ordering::SeqCst)<8 {tokio::time::sleep(Wait::from_millis(10)).await;}}).await.unwrap();
        db.execute_batch("CREATE TRIGGER fail_availability_cleanup BEFORE DELETE ON mqtt_availability BEGIN SELECT RAISE(FAIL,'injected cleanup failure'); END; CREATE TRIGGER fail_discovery_cleanup BEFORE DELETE ON mqtt_discovery BEGIN SELECT RAISE(FAIL,'injected cleanup failure'); END;").unwrap();
        gate.drop_echo.store(false,std::sync::atomic::Ordering::SeqCst);
        let mut tombstones=std::collections::BTreeMap::<String,usize>::new();
        let until=tokio::time::Instant::now()+Wait::from_secs(12);
        while let Ok(Some(p))=tokio::time::timeout_at(until,client.rx.recv()).await {
            if p.payload.is_empty() {assert!(old.contains(&p.topic));*tombstones.entry(p.topic).or_default()+=1;}
        }
        assert_eq!(tombstones.len(),8,"only bounded cleanup may wait for persistence");
        assert!(tombstones.values().all(|count|*count==1),"storage retry must not repeat broker deletion");
        assert!(tombstones.keys().any(|t|t.starts_with("homeassistant/")));
        assert!(tombstones.keys().any(|t|t.starts_with("cleanup/old/")));
        assert_eq!(stale_topics(&db),old.len() as i64,"failed persistence must retain ownership");
        client.publish("cleanup/new/0x00124b0000000001/set",json!({"state":"ON"}),false).await;
        client.wait("cleanup/new/0x00124b0000000001","state",json!("ON")).await;
        db.execute_batch("DROP TRIGGER fail_availability_cleanup; DROP TRIGGER fail_discovery_cleanup;").unwrap();
        // No model mutation is needed to resume cleanup after storage recovers.
        cleanup_drained(&w).await;
        while let Ok(p)=client.rx.try_recv(){if p.payload.is_empty(){assert!(old.contains(&p.topic));}}
        let mut fresh=BrokerClient::connect_with_limit(port,4*1024*1024).await;
        let until=tokio::time::Instant::now()+Wait::from_secs(1);let mut external=false;let mut current=0;
        while let Ok(Some(p))=tokio::time::timeout_at(until,fresh.rx.recv()).await {
            assert!(!old.contains(&p.topic),"stale retained topic {}",p.topic);
            external|=p.topic=="external/availability";
            current+=usize::from(p.topic.starts_with("cleanup/new/")&&p.topic.ends_with("/availability"));
        }
        assert!(external);assert_eq!(current,200);
}

// Independent wire fixture: lose broker echoes while acknowledging MQTT QoS 1
// transport receipt. This separates delivery to the connector from PUBACK.
struct CleanupEchoGate {
    port: u16,
    drop_echo: std::sync::Arc<std::sync::atomic::AtomicBool>,
    dropped: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for CleanupEchoGate {fn drop(&mut self){self.task.abort();}}
impl CleanupEchoGate {
    async fn start(broker: u16, v5: bool) -> Self {
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        use std::sync::{Arc,atomic::{AtomicBool,AtomicUsize,Ordering}};
        let port=port();let listener=tokio::net::TcpListener::bind(("127.0.0.1",port)).await.unwrap();
        let drop_echo=Arc::new(AtomicBool::new(false));let dropped=Arc::new(AtomicUsize::new(0));
        let enabled=drop_echo.clone();let count=dropped.clone();
        let task=tokio::spawn(async move {
            let mut peers=tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted=listener.accept()=>{
                        let (client,_)=accepted.unwrap();let enabled=enabled.clone();let count=count.clone();
                        peers.spawn(async move {
                            let broker=tokio::net::TcpStream::connect(("127.0.0.1",broker)).await.unwrap();
                            let (mut from_client,mut to_client)=client.into_split();let (mut from_broker,to_broker)=broker.into_split();
                            let to_broker=tokio::sync::Mutex::new(to_broker);
                            let upstream=async {
                                let mut chunk=[0;8192];
                                loop {let size=from_client.read(&mut chunk).await?;if size==0 {return Ok::<(),std::io::Error>(());}to_broker.lock().await.write_all(&chunk[..size]).await?;}
                            };
                            let downstream=async {
                                loop {
                                    let header=from_broker.read_u8().await?;let mut frame=vec![header];let mut length=0;let mut multiplier=1;
                                    loop {let byte=from_broker.read_u8().await?;frame.push(byte);length+=(byte as usize&127)*multiplier;if byte&128==0 {break;}multiplier*=128;assert!(multiplier<=128*128*128);}
                                    assert!(length<=4*1024*1024);let offset=frame.len();frame.resize(offset+length,0);from_broker.read_exact(&mut frame[offset..]).await?;
                                    let body=&frame[offset..];
                                    if header>>4==3 && header&6==2 && length>=4 {
                                        let topic_len=u16::from_be_bytes([body[0],body[1]]) as usize;let id_at=2+topic_len;
                                        assert!(id_at+2<=body.len());let mut payload_at=id_at+2;
                                        if v5 {let mut props=0;let mut scale=1;loop {let byte=body[payload_at];payload_at+=1;props+=(byte as usize&127)*scale;if byte&128==0 {break;}scale*=128;}payload_at+=props;}
                                        if payload_at==body.len() && enabled.load(Ordering::SeqCst) {
                                            count.fetch_add(1,Ordering::SeqCst);
                                            to_broker.lock().await.write_all(&[0x40,2,body[id_at],body[id_at+1]]).await?;
                                            continue;
                                        }
                                    }
                                    to_client.write_all(&frame).await?;
                                }
                                #[allow(unreachable_code)] Ok::<(),std::io::Error>(())
                            };
                            tokio::select!{_=upstream=>{},_=downstream=>{}}
                        });
                    },
                    _=peers.join_next(),if !peers.is_empty()=>{}
                }
            }
        });
        Self{port,drop_echo,dropped,task}
    }
}

#[tokio::test]
async fn mqtt_cleanup_lost_echo_rotation_reconnect_and_daemon_restart_preserve_ownership() {
    use std::sync::atomic::Ordering;
    for protocol in ["3.1.1","5"] {
        let port=port();let start=||Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
        let mut broker=Some(start());let mut client=BrokerClient::connect(port).await;
        let gate=CleanupEchoGate::start(port,protocol=="5").await;
        let mut w=World::start_fixture(false,0,20).await;
        let mut config=zeesm::config::Config::load(&w.config).unwrap();config.mqtt.enabled=true;config.mqtt.protocol=protocol.into();config.mqtt.broker=format!("127.0.0.1:{}",gate.port);
        config.mqtt.base_topics.insert(NETWORK.parse().unwrap(),"echo/old".into());
        std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
        let mut old=std::collections::BTreeSet::new();
        tokio::time::timeout(Wait::from_secs(10),async {while old.len()<20 {let p=client.rx.recv().await.unwrap();if p.topic.ends_with("/availability"){old.insert(p.topic);}}}).await.unwrap();
        gate.drop_echo.store(true,Ordering::SeqCst);
        config.mqtt.base_topics.insert(NETWORK.parse().unwrap(),"echo/new".into());
        std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
        let mut removed=std::collections::BTreeSet::new();
        tokio::time::timeout(Wait::from_secs(20),async {while removed.len()<20 {let p=client.rx.recv().await.unwrap();if p.payload.is_empty(){assert!(old.contains(&p.topic));removed.insert(p.topic);}}}).await.unwrap();
        assert!(gate.dropped.load(Ordering::SeqCst)>=16,"loss fixture must intercept acknowledgement echoes");
        assert_eq!(stale_topics(&cleanup_db(&w)),20,"transport PUBACK is not cleanup evidence");
        client.publish("echo/new/0x00124b0000000001/set",json!({"state":"ON"}),false).await;client.wait("echo/new/0x00124b0000000001","state",json!("ON")).await;
        broker.take();drop(client);broker=Some(start());
        client=BrokerClient::connect(port).await;client.wait("echo/new/bridge/state","state",json!("online")).await;
        assert_eq!(stale_topics(&cleanup_db(&w)),20);
        // Restart once with echoes still lost, then recover without another model change.
        w.restart().await;client.wait("echo/new/bridge/state","state",json!("online")).await;
        gate.drop_echo.store(false,Ordering::SeqCst);cleanup_drained(&w).await;
        assert_eq!(cleanup_db(&w).query_row("SELECT count(*) FROM mqtt_availability",[],|r|r.get::<_,i64>(0)).unwrap(),20);
        drop(broker);
    }
}

#[tokio::test]
async fn mqtt_cleanup_cancels_pending_removal_when_discovery_becomes_desired_again() {
    use std::sync::atomic::Ordering;
    let port=port();let _broker=Process(Command::new("mosquitto").args(["-p",&port.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let gate=CleanupEchoGate::start(port,true).await;let mut client=BrokerClient::connect(port).await;
    let mut w=World::start(false).await;let (resource,component)=w.component().await;
    let mut config=zeesm::config::Config::load(&w.config).unwrap();config.mqtt.enabled=true;config.mqtt.discovery=true;config.mqtt.protocol="5".into();config.mqtt.broker=format!("127.0.0.1:{}",gate.port);
    std::fs::write(&w.config,toml::to_string(&config).unwrap()).unwrap();w.restart().await;
    let topic=format!("homeassistant/switch/zeesm_{component}/config");
    let initial=client.wait(&topic,"state_topic",json!(format!("zeesm/{NETWORK}/0x00124b0000000001"))).await;
    gate.drop_echo.store(true,Ordering::SeqCst);
    assert_eq!(execute(&w,"resource",&resource,"device.settings",json!({"ha_exposure":"none"})).await["status"],"succeeded");
    tokio::time::timeout(Wait::from_secs(5),async {loop {let p=client.rx.recv().await.unwrap();if p.topic==topic&&p.payload.is_empty(){break;}}}).await.unwrap();
    let db=cleanup_db(&w);
    // A failed new plan must pause the previous deletion plan and retry without
    // requiring a later device event to awaken the connector.
    db.execute_batch("CREATE TRIGGER fail_cleanup_plan BEFORE UPDATE ON mqtt_discovery BEGIN SELECT RAISE(FAIL,'injected plan failure'); END;").unwrap();
    assert_eq!(execute(&w,"resource",&resource,"device.settings",json!({"ha_exposure":"mqtt"})).await["status"],"succeeded");
    tokio::time::sleep(Wait::from_secs(2)).await;
    // The switch, the link quality sensor and the firmware update entity of the device.
    assert_eq!(stale_topics(&db),3);
    db.execute_batch("DROP TRIGGER fail_cleanup_plan;").unwrap();
    client.wait(&topic,"unique_id",initial["unique_id"].clone()).await;
    gate.drop_echo.store(false,Ordering::SeqCst);
    let until=tokio::time::Instant::now()+Wait::from_secs(6);
    while let Ok(Some(p))=tokio::time::timeout_at(until,client.rx.recv()).await {assert!(p.topic!=topic||!p.payload.is_empty(),"obsolete cleanup deleted restored discovery");}
    assert_eq!(stale_topics(&db),0);
    let mut fresh=BrokerClient::connect(port).await;fresh.wait(&topic,"unique_id",initial["unique_id"].clone()).await;
}
