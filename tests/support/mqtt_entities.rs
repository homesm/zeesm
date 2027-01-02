// Home Assistant discovery per entity and the management requests added with it. Payload
// fields follow the documented MQTT discovery schemas (home-assistant.io/integrations/mqtt and
// the light, cover, climate, lock, siren, event, device_trigger and update `.mqtt` pages);
// commands published here are what those templates render.

/// A world with an MQTT connector publishing discovery; `tune` adjusts its settings.
async fn ha_world(
    devices: usize,
    extra: &[&str],
    tune: impl FnOnce(&mut zeesm::config::Config),
) -> (World, BrokerClient, Process, u16) {
    let mut w = World::start_extra(false, 0, devices, 0, false, extra).await;
    let port = port();
    let broker = Process(
        Command::new("mosquitto")
            .args(["-p", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let client = BrokerClient::connect_with_limit(port, 4 * 1024 * 1024).await;
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.mqtt.enabled = true;
    config.mqtt.discovery = true;
    config.mqtt.broker = format!("127.0.0.1:{port}");
    tune(&mut config);
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    (w, client, broker, port)
}
/// The next non-empty JSON message on `topic`.
async fn next_on(client: &mut BrokerClient, topic: &str) -> Value {
    tokio::time::timeout(Wait::from_secs(10), async {
        loop {
            let p = client.rx.recv().await.unwrap();
            if p.topic == topic
                && !p.payload.is_empty()
                && let Ok(value) = serde_json::from_slice::<Value>(&p.payload)
            {
                return value;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("nothing published on {topic}"))
}
/// Every retained message a new subscriber receives, by topic, once all of `topics` are among
/// them: discovery records are published one after another, so a snapshot taken when only some
/// are retained would miss the rest.
async fn retained(port: u16, topics: &[String]) -> std::collections::BTreeMap<String, Value> {
    for _ in 0..20 {
        let mut fresh = BrokerClient::connect_with_limit(port, 4 * 1024 * 1024).await;
        let mut found = std::collections::BTreeMap::new();
        while let Ok(Some(p)) = tokio::time::timeout(Wait::from_millis(400), fresh.rx.recv()).await {
            if p.retain && let Ok(value) = serde_json::from_slice::<Value>(&p.payload) {
                found.insert(p.topic.clone(), value);
            }
        }
        if topics.iter().all(|topic| found.contains_key(topic)) {
            return found;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    panic!("{topics:?} are not all retained");
}
/// The first device's resource and the ID of its component `key`.
async fn first_device(w: &World) -> Value {
    w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["external_ids"]["ieee"] == "0x00124b0000000001")
        .cloned()
        .unwrap()
}
fn component_id(resource: &Value, key: &str) -> String {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap_or_else(|| panic!("no {key}: {resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}
/// Binding records that are not removed.
async fn live_bindings(w: &World) -> usize {
    w.get("/api/v1/bindings").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["status"] != "removed")
        .count()
}
/// The latest operation of `action` once it has finished.
async fn finished(w: &World, action: &str) -> Value {
    for _ in 0..100 {
        let ops = w.get("/api/v1/operations?limit=250").await;
        if let Some(op) = ops["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == action)
            .max_by_key(|o| o["created_at"].as_str().unwrap_or("").to_owned())
            && !["queued", "running"].contains(&op["status"].as_str().unwrap_or(""))
        {
            return op.clone();
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("{action} did not finish");
}

/// A retained discovery record once `ready` holds for it, from a fresh subscription each try:
/// a record published again after a change replaces the earlier retained one.
async fn retained_when(port: u16, topic: &str, ready: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..40 {
        let records = retained(port, &[topic.to_owned()]).await;
        if ready(&records[topic]) {
            return records[topic].clone();
        }
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    panic!("{topic} never held the expected record");
}

/// Identities other installations gave a network's devices: Home Assistant's registries name a
/// device, give its entities ZHA's entity IDs and suggest its area; a Zigbee2MQTT identity keeps
/// the unique IDs, discovery topics and device identifier Zigbee2MQTT published, replacing
/// zeesm's own records of that device.
#[tokio::test]
async fn mqtt_discovery_reuses_imported_zha_and_zigbee2mqtt_identities() {
    let (mut w, _client, _broker, port) = ha_world(2, &[], |_| {}).await;
    let devices = w.get("/api/v1/resources").await["items"].clone();
    let device = |ieee: &str| {
        devices
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["external_ids"]["ieee"] == ieee)
            .cloned()
            .unwrap()
    };
    let (plug, sensor) = (device("0x00124b0000000001"), device("0x00124b0000000002"));
    let plug_switch = plug["components"][0]["id"].as_str().unwrap().to_owned();
    let sensor_temperature = sensor["components"][0]["id"].as_str().unwrap().to_owned();
    let switch_topic = format!("homeassistant/switch/zeesm_{plug_switch}/config");
    let temperature_topic = format!("homeassistant/sensor/zeesm_{sensor_temperature}/config");
    retained(port, &[switch_topic.clone(), temperature_topic.clone()]).await;

    // Home Assistant's .storage folder, as ZHA left it.
    let storage = w.dir.path().join("ha/.storage");
    std::fs::create_dir_all(&storage).unwrap();
    let write = |name: &str, value: Value| {
        std::fs::write(storage.join(name), serde_json::to_vec(&value).unwrap()).unwrap()
    };
    write("core.device_registry", json!({"version":1,"minor_version":10,"key":"core.device_registry","data":{"devices":[
        {"id":"d1","identifiers":[["zha","00:12:4b:00:00:00:00:01"]],"name":"zeesm emulator","name_by_user":"Hall plug","area_id":"hall"},
        {"id":"d2","identifiers":[["zha","00:12:4b:00:00:00:00:02"]],"name":"zeesm emulator","name_by_user":null,"area_id":"attic"},
        {"id":"d3","identifiers":[["zha","00:12:4b:00:00:00:00:09"]],"name":"Gone","name_by_user":"Gone","area_id":null}],"deleted_devices":[]}}));
    write("core.entity_registry", json!({"version":1,"minor_version":23,"key":"core.entity_registry","data":{"entities":[
        {"entity_id":"switch.hall_plug","platform":"zha","unique_id":"00:12:4b:00:00:00:00:01-1-6","device_id":"d1","aliases":["entrance"]},
        {"entity_id":"sensor.attic_temperature","platform":"zha","unique_id":"00:12:4b:00:00:00:00:02-1-1026","device_id":"d2","aliases":[]}],"deleted_entities":[]}}));
    write("core.area_registry", json!({"version":1,"minor_version":9,"key":"core.area_registry","data":{"areas":[
        {"id":"hall","name":"Hall"},{"id":"attic","name":"Attic"}]}}));
    let import = |check_only: bool| {
        json!({"path":w.dir.path().join("ha").to_string_lossy(),"check_only":check_only})
    };
    let run = |arguments: Value| {
        let w = &w;
        async move {
            let mut body = request("network", NETWORK, "backup.import_identities", arguments);
            body["expected_revision"] =
                w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
            let response = w.submit_settled(&body).await;
            assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
            let accepted: Value = response.json().await.unwrap();
            w.complete(accepted["operation_id"].as_str().unwrap()).await
        }
    };
    let checked = run(import(true)).await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    assert_eq!(checked["result"]["applied"], false);
    let report = &checked["result"]["home_assistant"];
    assert_eq!(report["files"], json!(["core.entity_registry","core.device_registry","core.area_registry"]));
    assert_eq!((report["devices"].clone(), report["matched"].clone()), (json!(3), json!(2)));
    assert_eq!((report["names"].clone(), report["areas"].clone(), report["entities"].clone()), (json!(1), json!(2), json!(2)));
    assert_eq!(report["aliases_not_carried"], 1);
    assert_eq!(report["left_out"]["devices_elsewhere_list"], json!(["0x00124b0000000009"]));
    // A check changes nothing.
    assert_eq!(w.get(&format!("/api/v1/resources/{}", plug["id"].as_str().unwrap())).await["name"], plug["name"]);

    let applied = run(import(false)).await;
    assert_eq!(applied["status"], "succeeded", "{applied}");
    assert_eq!(applied["result"]["applied"], true);
    let renamed = w.get(&format!("/api/v1/resources/{}", plug["id"].as_str().unwrap())).await;
    assert_eq!((renamed["name"].clone(), renamed["custom_name"].clone()), (json!("Hall plug"), json!(true)));
    assert_eq!(w.get(&format!("/api/v1/resources/{}", sensor["id"].as_str().unwrap())).await["name"], sensor["name"]);
    let switch = retained_when(port, &switch_topic, |r| r["default_entity_id"] == "switch.hall_plug").await;
    assert_eq!(switch["object_id"], "hall_plug");
    assert_eq!(switch["device"]["suggested_area"], "Hall");
    assert_eq!(switch["device"]["name"], "Hall plug");
    assert_eq!(switch["unique_id"], format!("zeesm_{NETWORK}_{plug_switch}"));
    let temperature = retained_when(port, &temperature_topic, |r| r["default_entity_id"] == "sensor.attic_temperature").await;
    assert_eq!(temperature["device"]["suggested_area"], "Attic");

    // The sensor came from Zigbee2MQTT: its identity is what the data directory import writes.
    w.daemon.take();
    {
        let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
        db.busy_timeout(Wait::from_secs(1)).unwrap();
        db.execute(
            "INSERT INTO external_identities(network,ieee,source,key,value) VALUES(?1,'0x00124b0000000002','zigbee2mqtt','base_topic','zigbee2mqtt')",
            [Uuid::parse_str(NETWORK).unwrap().as_bytes().as_slice()],
        )
        .unwrap();
    }
    w.restart().await;
    let z2m_topic = "homeassistant/sensor/0x00124b0000000002/temperature/config";
    let z2m = retained_when(port, z2m_topic, |r| r["unique_id"].is_string()).await;
    assert_eq!(z2m["unique_id"], "0x00124b0000000002_temperature_zigbee2mqtt");
    assert_eq!(z2m["default_entity_id"], "sensor.attic_temperature");
    assert_eq!(
        z2m["device"]["identifiers"],
        json!(["zigbee2mqtt_0x00124b0000000002", format!("zeesm_{NETWORK}_{}", sensor["id"].as_str().unwrap())])
    );
    // zeesm's own record of the same entity is removed, so Home Assistant keeps one entity.
    for _ in 0..40 {
        let mut fresh = BrokerClient::connect_with_limit(port, 4 * 1024 * 1024).await;
        let mut kept = false;
        while let Ok(Some(p)) = tokio::time::timeout(Wait::from_millis(400), fresh.rx.recv()).await {
            kept |= p.retain && p.topic == temperature_topic && !p.payload.is_empty();
        }
        if !kept {
            return;
        }
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    panic!("{temperature_topic} stayed retained beside Zigbee2MQTT's record");
}

#[tokio::test]
async fn mqtt_home_assistant_entities_follow_the_documented_schemas_and_round_trip() {
    let (mut w, mut client, _broker, port) = ha_world(
        1,
        &["--extra-clusters", "0003,0101,0102,0201,0202,0500,0502"],
        |c| {
            c.mqtt.discovery_prefix = "ha".into();
            c.mqtt.retain_state = true;
        },
    )
    .await;
    let r = first_device(&w).await;
    let (id, ieee) = (r["id"].as_str().unwrap().to_owned(), "0x00124b0000000001");
    let base = format!("zeesm/{NETWORK}");
    let device = format!("{base}/{ieee}");
    let command = format!("{device}/set");
    let lock = component_id(&r, "lock");
    let cover = component_id(&r, "cover");
    let thermostat = component_id(&r, "thermostat");
    let zone = component_id(&r, "ias_zone");
    let siren = component_id(&r, "warning_device");
    let topic = |domain: &str, object: &str| format!("ha/{domain}/zeesm_{object}/config");

    next_on(&mut client, &topic("lock", &format!("{lock}_lock"))).await;
    let bridge = format!("ha/binary_sensor/zeesm_bridge_{NETWORK}_connection_state/config");
    let expected = [
        topic("lock", &format!("{lock}_lock")),
        topic("cover", &format!("{cover}_cover")),
        topic("climate", &format!("{thermostat}_climate")),
        topic("siren", &format!("{siren}_siren")),
        topic("binary_sensor", &format!("{zone}_alarm")),
        topic("binary_sensor", &format!("{zone}_tamper")),
        topic("select", &format!("{lock}_sound_volume")),
        topic("number", &format!("{thermostat}_cooling_setpoint")),
        topic("button", &format!("{zone}_trigger_selftest")),
        topic("button", &format!("{id}_identify")),
        topic("update", &format!("{id}_update")),
        bridge.clone(),
    ];
    let records = retained(port, &expected).await;
    let record = |topic: String| {
        records
            .get(&topic)
            .cloned()
            .unwrap_or_else(|| panic!("{topic} missing from {:?}", records.keys().collect::<Vec<_>>()))
    };
    let entity = record(topic("lock", &format!("{lock}_lock")));
    assert_eq!(entity["unique_id"], format!("zeesm_{NETWORK}_{lock}_lock"));
    assert_eq!(entity["name"], Value::Null);
    assert_eq!(entity["command_topic"], command);
    // The on/off switch owns `state`, so lock and cover literals use `action_state`.
    assert_eq!(entity["payload_lock"], "{\"action_state\":\"LOCK\"}");
    assert_eq!(entity["payload_unlock"], "{\"action_state\":\"UNLOCK\"}");
    assert_eq!(entity["state_topic"], device);
    assert_eq!(entity["value_template"], "{{ value_json.lock_state }}");
    assert_eq!(entity["state_locked"], "locked");
    assert_eq!(entity["state_unlocked"], "unlocked");
    assert_eq!(entity["availability_mode"], "all");
    assert_eq!(entity["device"]["identifiers"], json!([format!("zeesm_{NETWORK}_{id}")]));
    assert_eq!(entity["device"]["via_device"], format!("zeesm_bridge_{NETWORK}"));
    assert_eq!(entity["device"]["sw_version"], "1.2.3");
    assert_eq!(entity["origin"]["name"], "zeesm");

    let entity = record(topic("cover", &format!("{cover}_cover")));
    assert_eq!(entity["payload_open"], "{\"action_state\":\"OPEN\"}");
    assert_eq!(entity["payload_stop"], "{\"action_state\":\"STOP\"}");
    assert_eq!(entity["position_template"], "{{ value_json.position }}");
    assert_eq!(entity["set_position_topic"], command);
    assert_eq!(entity["set_position_template"], "{\"position\": {{ position }}}");
    assert_eq!(entity["tilt_command_template"], "{\"tilt\": {{ tilt_position }}}");

    let climate = record(topic("climate", &format!("{thermostat}_climate")));
    assert_eq!(climate["current_temperature_template"], "{{ value_json.local_temperature }}");
    assert_eq!(climate["temperature_command_template"], "{\"heating_setpoint\": {{ value }}}");
    assert_eq!(climate["mode_command_template"], "{\"system_mode\": {{ value | tojson }}}");
    assert_eq!(climate["modes"], json!(["off", "auto", "cool", "heat", "dry", "fan_only"]));
    // The fan control on the thermostat's endpoint is its fan mode, not a fan entity.
    assert_eq!(climate["fan_mode_command_template"], "{\"fan_mode\": {{ value | tojson }}}");
    assert_eq!(
        climate["fan_modes"],
        json!(["off", "low", "medium", "high", "on", "auto", "smart"])
    );
    assert_eq!((climate["min_temp"].clone(), climate["max_temp"].clone()), (json!(5), json!(35)));

    let entity = record(topic("siren", &format!("{siren}_siren")));
    assert_eq!(
        entity["available_tones"],
        json!(["burglar", "fire", "emergency", "police_panic", "fire_panic", "emergency_panic"])
    );
    assert_eq!(entity["command_off_template"], "{\"warning\": {\"mode\": \"stop\"}}");
    let alarm = record(topic("binary_sensor", &format!("{zone}_alarm")));
    // The zone type is not known until setup reads it.
    assert_eq!(alarm["device_class"], "safety");
    let tamper = record(topic("binary_sensor", &format!("{zone}_tamper")));
    assert_eq!(tamper["device_class"], "tamper");
    let volume = record(topic("select", &format!("{lock}_sound_volume")));
    assert_eq!(volume["entity_category"], "config");
    assert_eq!(volume["command_template"], "{\"sound_volume\": {{ value | tojson }}}");
    let cooling = record(topic("number", &format!("{thermostat}_cooling_setpoint")));
    assert_eq!((cooling["min"].as_f64(), cooling["max"].as_f64()), (Some(5.0), Some(35.0)));
    assert_eq!(cooling["step"].as_f64(), Some(0.01));
    let test = record(topic("button", &format!("{zone}_trigger_selftest")));
    assert_eq!(test["payload_press"], "{\"trigger_selftest\":\"test\"}");
    let identify = record(topic("button", &format!("{id}_identify")));
    assert_eq!(identify["device_class"], "identify");
    let update = record(topic("update", &format!("{id}_update")));
    assert_eq!(update["device_class"], "firmware");
    // Installation needs [mqtt].ota_updates.
    assert!(update.get("command_topic").is_none(), "{update}");
    let connection = record(bridge.clone());
    assert_eq!(connection["state_topic"], format!("{base}/bridge/state"));

    // Commands as Home Assistant renders them reach the device.
    client.publish(&command, json!({"action_state":"LOCK"}), false).await;
    client.wait(&device, "lock_state", json!("locked")).await;
    client.publish(&command, json!({"position": 40}), false).await;
    client.wait(&device, "position", json!(40)).await;
    client.publish(&command, json!({"heating_setpoint": 21.5}), false).await;
    client.wait(&device, "heating_setpoint", json!(21.5)).await;
    client.publish(&command, json!({"system_mode": "heat"}), false).await;
    client.wait(&device, "system_mode", json!("heat")).await;
    client.publish(&command, json!({"sound_volume": "low_volume"}), false).await;
    assert_eq!(finished(&w, "lock.sound_volume.set").await["status"], "succeeded");
    client.publish(&command, json!({"trigger_selftest":"test"}), false).await;
    assert_eq!(finished(&w, "ias_zone.self_test").await["status"], "succeeded");
    client
        .publish(&command, json!({"warning": {"mode": "fire", "duration": 5, "level": "high"}}), false)
        .await;
    let warning = finished(&w, "warning.start").await;
    assert_eq!(warning["result"]["payload_hex"], "2605003200", "{warning}");
    client.publish(&command, json!({"identify":"identify"}), false).await;
    assert_eq!(finished(&w, "device.identify").await["status"], "succeeded");
    let scan = execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await;
    assert_eq!(scan["result"]["identify_requests"], 1, "{scan}");

    // A refused command is announced, not silently dropped.
    client.publish(&command, json!({"lock_state":"locked"}), false).await;
    let refused = client
        .wait(&format!("{base}/bridge/event"), "type", json!("command_refused"))
        .await;
    assert_eq!(refused["data"]["friendly_name"], ieee);
    assert!(refused["data"]["error"].as_str().unwrap().contains("lock_state"), "{refused}");

    // State is retained: a new subscriber gets the device's state at once.
    let mut fresh = BrokerClient::connect_with_limit(port, 4 * 1024 * 1024).await;
    let retained = tokio::time::timeout(Wait::from_secs(5), async {
        loop {
            let p = fresh.rx.recv().await.unwrap();
            if p.topic == device && p.retain {
                break serde_json::from_slice::<Value>(&p.payload).unwrap();
            }
        }
    })
    .await
    .expect("device state is not retained");
    assert_eq!(retained["lock_state"], "locked");
    drop(fresh);

    // Home Assistant's birth message brings discovery and state again.
    while tokio::time::timeout(Wait::from_millis(300), client.rx.recv()).await.is_ok() {}
    client.client.publish("ha/status", QoS::AtLeastOnce, false, "online").await.unwrap();
    next_on(&mut client, &topic("lock", &format!("{lock}_lock"))).await;
    client.wait_within(&device, "lock_state", json!("locked"), 15).await;

    // A new prefix moves every record: the old ones are removed through the ledger.
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.mqtt.discovery_prefix = "ha2".into();
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    let old = topic("lock", &format!("{lock}_lock"));
    let moved = format!("ha2/lock/zeesm_{lock}_lock/config");
    let mut gone = false;
    let mut published = false;
    tokio::time::timeout(Wait::from_secs(15), async {
        while !(gone && published) {
            let p = client.rx.recv().await.unwrap();
            gone |= p.topic == old && p.payload.is_empty();
            published |= p.topic == moved && !p.payload.is_empty();
        }
    })
    .await
    .expect("discovery did not move to the new prefix");
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    for _ in 0..100 {
        let left: i64 = db
            .query_row("SELECT count(*) FROM mqtt_discovery WHERE topic LIKE 'ha/%'", [], |r| r.get(0))
            .unwrap();
        if left == 0 {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM mqtt_discovery WHERE topic LIKE 'ha/%'", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(
        db.query_row("SELECT count(*) FROM mqtt_discovery WHERE topic LIKE 'ha2/%'", [], |r| r.get::<_, i64>(0))
            .unwrap()
            > 10
    );
}

/// Health reports: a retained `bridge/health` at connection and the bridge device's gateway and
/// coordinator sensors; switched off, the report and the sensors are removed again.
#[tokio::test]
async fn mqtt_health_reports_are_retained_and_give_the_bridge_its_sensors() {
    let (mut w, _client, _broker, port) =
        ha_world(3, &[], |c| c.mqtt.health_interval_minutes = 1).await;
    let base = format!("zeesm/{NETWORK}");
    let (health, info) = (format!("{base}/bridge/health"), format!("{base}/bridge/info"));
    let sensor = |role: &str| format!("homeassistant/sensor/zeesm_bridge_{NETWORK}_{role}/config");
    let records = retained(port, &[health.clone(), info.clone(), sensor("memory_used")]).await;
    let report = &records[&health];
    assert_eq!(report["network"]["devices"], 3, "{report}");
    assert!(report["network"]["devices_online"].as_u64().unwrap() <= 3, "{report}");
    let started = report["process"]["started_at"].as_str().unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(started).is_ok(), "{report}");
    assert!(report["process"]["memory_used_mb"].as_f64().unwrap() > 0.0, "{report}");
    assert!(report["storage"]["free_mb"].as_f64().unwrap() > 0.0, "{report}");
    let identity = w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_identity"].clone();
    assert_eq!(records[&info]["coordinator"]["ieee_address"], identity["coordinator_ieee"]);
    assert_eq!(records[&info]["network"]["pan_id"], identity["pan_id"]);
    let sensors = records
        .keys()
        .filter(|topic| topic.starts_with(&format!("homeassistant/sensor/zeesm_bridge_{NETWORK}_")))
        .count();
    assert_eq!(sensors, 12, "the version and eleven health sensors: {:?}", records.keys());
    assert_eq!(records[&sensor("devices")]["state_topic"], health);
    assert_eq!(records[&sensor("coordinator_ieee")]["state_topic"], info);

    // Off: the retained report and the sensors' discovery records go.
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.mqtt.health_interval_minutes = 0;
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    for attempt in 0.. {
        let records = retained(port, std::slice::from_ref(&info)).await;
        if !records.contains_key(&health) && !records.contains_key(&sensor("memory_used")) {
            assert!(records.contains_key(&sensor("version")), "{:?}", records.keys());
            break;
        }
        assert!(attempt < 40, "the health report or its sensors remain: {:?}", records.keys());
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
}

#[tokio::test]
async fn mqtt_button_actions_get_an_event_entity_and_device_triggers() {
    let (w, mut client, _broker, _) = ha_world(2, &["--button-events", "1"], |_| {}).await;
    let r = first_device(&w).await;
    let id = r["id"].as_str().unwrap();
    let device = format!("zeesm/{NETWORK}/0x00124b0000000001");
    let event = next_on(&mut client, &format!("homeassistant/event/zeesm_{id}_action/config")).await;
    assert_eq!(event["state_topic"], device);
    assert_eq!(event["device_class"], "button");
    let types = event["event_types"].as_array().unwrap();
    assert!(types.contains(&json!("on")), "{event}");
    let trigger = next_on(
        &mut client,
        &format!("homeassistant/device_automation/zeesm_{id}_action_on/config"),
    )
    .await;
    assert_eq!(
        trigger,
        json!({"automation_type":"trigger","topic":device,"type":"action","subtype":"on","payload":"on",
            "value_template":"{{ value_json.action }}","device":event["device"],"origin":event["origin"]})
    );
    // Every action name has its trigger.
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    for _ in 0..50 {
        let n: i64 = db
            .query_row("SELECT count(*) FROM mqtt_discovery WHERE topic LIKE '%/device_automation/%'", [], |r| r.get(0))
            .unwrap();
        if n == types.len() as i64 {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM mqtt_discovery WHERE topic LIKE '%/device_automation/%'", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        types.len() as i64
    );
}

#[tokio::test]
async fn mqtt_lumi_reports_project_as_state_and_a_door_sensor() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let (w, mut client, _broker, _) = ha_world(
        1,
        &["--identity", "LUMI:lumi.sensor_magnet.aq2", "--attribute-file", attributes.to_str().unwrap()],
        |_| {},
    )
    .await;
    let r = first_device(&w).await;
    let vendor = component_id(&r, "vendor");
    let device = format!("zeesm/{NETWORK}/0x00124b0000000001");
    let contact = next_on(
        &mut client,
        &format!("homeassistant/binary_sensor/zeesm_{vendor}_contact/config"),
    )
    .await;
    // Zigbee2MQTT's `contact` is true while closed; Home Assistant's door is on while open.
    assert_eq!(contact["device_class"], "door");
    assert_eq!((contact["payload_on"].clone(), contact["payload_off"].clone()), (json!("false"), json!("true")));
    std::fs::write(&attributes, json!([{"endpoint":1,"cluster":6,"attribute":0,"value":false}]).to_string()).unwrap();
    client.wait(&device, "contact", json!(true)).await;
}

#[tokio::test]
async fn mqtt_inching_composite_writes_tuya_records_and_publishes_them() {
    let (w, mut client, _broker, _) = ha_world(
        1,
        &["--identity", "_TZ3000_criiahcg:TS0002", "--extra-clusters", "e000,e001", "--extra-endpoints", "2"],
        |_| {},
    )
    .await;
    let device = format!("zeesm/{NETWORK}/0x00124b0000000001");
    client.wait(&format!("{device}/availability"), "state", json!("online")).await;
    let inching = json!({"inching_control_1":"ENABLE","inching_time_1":5,"inching_control_2":"DISABLE","inching_time_2":7});
    client.publish(&format!("{device}/set"), json!({"inching_control_set":inching}), false).await;
    let op = finished(&w, "vendor.set").await;
    assert_eq!(op["status"], "succeeded", "{op}");
    // One command with both records: "AQAF" (endpoint 1 on, 5 s) and "AgAH" (endpoint 2 off, 7 s).
    assert_eq!(op["result"]["payload_hex"], "4151414641674148", "{op}");
    // The device's records read back as the flat settings and the composite.
    let state = client.wait(&device, "inching_control_set", inching).await;
    assert_eq!((state["inching_control_1"].clone(), state["inching_time_2"].clone()), (json!("ENABLE"), json!(7)));
}

#[tokio::test]
async fn mqtt_device_requests_bind_report_map_configure_and_remove() {
    let (w, mut client, _broker, _) =
        ha_world(3, &[], |c| c.mqtt.destructive_requests = false).await;
    let base = format!("zeesm/{NETWORK}");
    let call = async |client: &mut BrokerClient, operation: &str, payload: Value| {
        management_call(client, &base, operation, payload).await
    };
    let (one, two, three) = ("0x00124b0000000001", "0x00124b0000000002", "0x00124b0000000003");
    client.wait(&format!("{base}/{one}/availability"), "state", json!("online")).await;

    // Options zeesm models: the HA exposure and writable properties.
    let options = call(&mut client, "device/options", json!({"id":two,"options":{"ha_exposure":"none"},"transaction":"o"})).await;
    assert_eq!(
        options,
        json!({"status":"ok","transaction":"o","data":{"id":two,"from":{"ha_exposure":"mqtt"},"to":{"ha_exposure":"none"},"restart_required":false}})
    );
    // A Zigbee2MQTT option zeesm lacks is refused by name; a name it does not know at all
    // is refused when the device has no such writable property.
    let lacking = call(&mut client, "device/options", json!({"id":two,"options":{"retain":true},"transaction":"u"})).await;
    assert_eq!(lacking["status"], "error");
    assert!(lacking["error"].as_str().unwrap().starts_with("options.retain: "), "{lacking}");
    assert!(lacking["error"].as_str().unwrap().contains("no per-device publication settings"), "{lacking}");
    let unknown = call(&mut client, "device/options", json!({"id":two,"options":{"transition":2},"transaction":"u2"})).await;
    assert_eq!(unknown["status"], "error");
    assert!(unknown["error"].as_str().unwrap().contains("unsupported option: transition"), "{unknown}");
    // The device's own availability: Zigbee2MQTT's per-device timeout in minutes.
    let own = call(&mut client, "device/options", json!({"id":two,"options":{"availability":{"timeout":15}},"transaction":"a"})).await;
    assert_eq!(own["status"], "ok", "{own}");
    assert_eq!(own["data"]["from"], json!({"availability":null}), "{own}");
    let record = |items: &Value| items["items"].as_array().unwrap().iter().find(|r| r["external_ids"]["ieee"] == two).unwrap().clone();
    assert_eq!(record(&w.get("/api/v1/resources").await)["availability_settings"], json!({"tracked":true,"timeout_seconds":900}));
    let refused = call(&mut client, "device/options", json!({"id":two,"options":{"availability":{"timeout":0}},"transaction":"a0"})).await;
    assert_eq!(refused["status"], "error", "{refused}");
    let cleared = call(&mut client, "device/options", json!({"id":two,"options":{"availability":null},"transaction":"an"})).await;
    assert_eq!(cleared["status"], "ok", "{cleared}");
    assert_eq!(cleared["data"]["from"], json!({"availability":{"tracked":true,"timeout_seconds":900}}), "{cleared}");
    assert!(record(&w.get("/api/v1/resources").await).get("availability_settings").is_none());

    // Bind and unbind one cluster to the coordinator, then clear the device's bindings.
    let bind = json!({"from":one,"to":"coordinator","clusters":["genOnOff"],"transaction":"b"});
    assert_eq!(
        call(&mut client, "device/bind", bind.clone()).await,
        json!({"status":"ok","transaction":"b","data":{"from":one,"from_endpoint":"default","to":"coordinator","to_endpoint":null,"clusters":["genOnOff"],"failed":[]}})
    );
    assert_eq!(live_bindings(&w).await, 1);
    // `bridge/devices` lists the confirmed binding on the device's endpoint with its clusters.
    let coordinator = w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_identity"]["coordinator_ieee"].clone();
    assert!(coordinator.is_string(), "{coordinator}");
    let endpoint = devices_endpoint(&mut client, &base, one, "1", |e| e["bindings"].as_array().is_some_and(|b| !b.is_empty())).await;
    assert_eq!(
        endpoint["bindings"],
        json!([{"cluster":"genOnOff","target":{"type":"endpoint","ieee_address":coordinator,"endpoint":1}}])
    );
    assert!(endpoint["clusters"]["input"].as_array().unwrap().contains(&json!("genOnOff")), "{endpoint}");
    assert_eq!(endpoint["scenes"], json!([]));
    let mut unbind = bind.clone();
    unbind["transaction"] = json!("ub");
    assert_eq!(call(&mut client, "device/unbind", unbind.clone()).await["data"]["clusters"], json!(["genOnOff"]));
    assert_eq!(live_bindings(&w).await, 0);
    unbind["transaction"] = json!("ub2");
    let none = call(&mut client, "device/unbind", unbind).await;
    assert_eq!(
        none,
        json!({"status":"error","transaction":"ub2","data":{},"error":"no binding of this cluster to the target is recorded"})
    );
    let mut again = bind.clone();
    again["transaction"] = json!("b2");
    call(&mut client, "device/bind", again).await;
    assert_eq!(
        call(&mut client, "device/binds/clear", json!({"target":one,"transaction":"c"})).await,
        json!({"status":"ok","transaction":"c","data":{"target":one}})
    );
    assert_eq!(live_bindings(&w).await, 0);
    // The changes of the last few seconds are published together: no binding is left.
    devices_endpoint(&mut client, &base, one, "1", |e| e["bindings"] == json!([])).await;

    // Reporting through zigbee-herdsman cluster and attribute names.
    let configure = json!({"id":one,"endpoint":1,"cluster":"genOnOff","attribute":"onOff",
        "minimum_report_interval":0,"maximum_report_interval":300,"transaction":"r"});
    let configured = call(&mut client, "device/reporting/configure", configure).await;
    assert_eq!(configured["status"], "ok", "{configured}");
    assert_eq!(configured["data"]["maximum_report_interval"], 300);
    let read = call(&mut client, "device/reporting/read",
        json!({"id":one,"endpoint":1,"cluster":"genOnOff","configs":[{"attribute":"onOff"}],"transaction":"rr"})).await;
    assert_eq!(read["status"], "ok", "{read}");
    assert_eq!(read["data"]["configs"][0]["minimum_report_interval"], 0);
    assert_eq!(read["data"]["configs"][0]["maximum_report_interval"], 300);
    // `bridge/devices` lists the reporting the device's readback confirmed, in Zigbee2MQTT's
    // names; the on/off attribute takes no reportable change. The device's interview read its
    // date code.
    let on_off = |endpoint: &Value| {
        endpoint["configured_reportings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["cluster"] == "genOnOff" && r["attribute"] == "onOff")
            .cloned()
            .collect::<Vec<_>>()
    };
    let device = devices_entry(&mut client, &base, one, |d| {
        on_off(&d["endpoints"]["1"]).iter().any(|r| r["maximum_report_interval"] == 300)
    })
    .await;
    assert_eq!(
        on_off(&device["endpoints"]["1"]),
        vec![json!({"cluster":"genOnOff","attribute":"onOff","minimum_report_interval":0,
            "maximum_report_interval":300,"reportable_change":0})]
    );
    assert_eq!(device["date_code"], "20261001", "{device}");
    // Disabling the reporting takes it out of the record.
    let disable = json!({"id":one,"endpoint":1,"cluster":"genOnOff","attribute":"onOff",
        "minimum_report_interval":0,"maximum_report_interval":65535,"transaction":"rd"});
    let disabled = call(&mut client, "device/reporting/configure", disable).await;
    assert_eq!(disabled["status"], "ok", "{disabled}");
    let endpoint = devices_endpoint(&mut client, &base, one, "1", |e| on_off(e).is_empty()).await;
    assert!(endpoint["configured_reportings"].is_array(), "{endpoint}");

    // The network map comes from the saved neighbor tables.
    let early = call(&mut client, "networkmap", json!({"type":"raw","routes":false,"transaction":"m0"})).await;
    assert_eq!(early["status"], "error");
    assert!(early["error"].as_str().unwrap().contains("network/map/scan"), "{early}");
    assert_eq!(call(&mut client, "network/map/scan", json!({"transaction":"s"})).await["status"], "ok");
    let raw = call(&mut client, "networkmap", json!({"type":"raw","routes":false,"transaction":"m1"})).await;
    assert_eq!(raw["data"]["type"], "raw");
    assert_eq!(raw["data"]["routes"], false);
    let nodes = raw["data"]["value"]["nodes"].as_array().unwrap();
    assert!(nodes.iter().any(|n| n["type"] == "Coordinator"));
    assert!(nodes.iter().any(|n| n["ieeeAddr"] == one));
    assert!(!raw["data"]["value"]["links"].as_array().unwrap().is_empty(), "{raw}");
    let graphviz = call(&mut client, "networkmap", json!({"type":"graphviz","routes":false,"transaction":"m2"})).await;
    assert!(graphviz["data"]["value"].as_str().unwrap().starts_with("digraph G {"));
    let plantuml = call(&mut client, "networkmap", json!({"type":"plantuml","routes":false,"transaction":"m3"})).await;
    assert!(plantuml["data"]["value"].as_str().unwrap().starts_with("@startuml"));
    let check = call(&mut client, "coordinator_check", json!({"transaction":"cc"})).await;
    assert_eq!(check, json!({"status":"ok","transaction":"cc","data":{"missing_routers":[]}}));

    // Configure runs the interview and setup again.
    assert_eq!(
        call(&mut client, "device/configure", json!({"id":one,"transaction":"cf"})).await,
        json!({"status":"ok","transaction":"cf","data":{"id":one}})
    );
    // Contract requests zeesm does not serve answer with their reason.
    for (operation, text) in [
        ("device/ota_update/update/abort", "cancel the update operation"),
        ("device/ota_update/schedule/downgrade", "never an older image"),
        ("group/options", "no options"),
        ("backup", "network/backup"),
        ("options", "options must be an object"),
    ] {
        let reply = call(&mut client, operation, json!({"id":one,"transaction":operation})).await;
        assert_eq!(reply["status"], "error", "{reply}");
        assert!(reply["error"].as_str().unwrap().contains(text), "{operation}: {reply}");
    }

    // Removal is switched off: destructive requests are refused.
    let refused = call(&mut client, "device/remove", json!({"id":three,"transaction":"x"})).await;
    assert_eq!(refused["status"], "error");
    let message = refused["error"].as_str().unwrap();
    assert!(message.contains("are disabled ([mqtt].destructive_requests)"), "{refused}");
    assert!(w.get("/api/v1/resources").await["items"].as_array().unwrap().iter().any(|r| r["external_ids"]["ieee"] == three));
    drop(w);
}

#[tokio::test]
async fn mqtt_device_removal_follows_zigbee2mqtt() {
    let (w, mut client, _broker, _) = ha_world(3, &[], |_| {}).await;
    let base = format!("zeesm/{NETWORK}");
    let (one, three) = ("0x00124b0000000001", "0x00124b0000000003");
    client.wait(&format!("{base}/{three}/availability"), "state", json!("online")).await;
    // Forced: the record is deleted without a leave request.
    assert_eq!(
        management_call(&mut client, &base, "device/remove", json!({"id":three,"force":true,"transaction":"f"})).await,
        json!({"status":"ok","transaction":"f","data":{"id":three,"block":false,"force":true,"keep_config":false,"clear_cache":false}})
    );
    let leave = client.wait(&format!("{base}/bridge/event"), "type", json!("device_leave")).await;
    assert_eq!(leave["data"], json!({"friendly_name":three,"ieee_address":three}));
    let forget = finished(&w, "device.forget").await;
    assert_eq!(forget["status"], "succeeded");
    // Not forced: the device is asked to leave, then its record is deleted.
    let removed = management_call(&mut client, &base, "device/remove", json!({"id":one,"transaction":"n"})).await;
    assert_eq!(removed["status"], "ok", "{removed}");
    assert_eq!(finished(&w, "device.leave").await["status"], "succeeded");
    let left = w.get("/api/v1/resources").await;
    let ieees = left["items"].as_array().unwrap().iter().map(|r| r["external_ids"]["ieee"].clone()).collect::<Vec<_>>();
    assert_eq!(ieees, vec![json!("0x00124b0000000002")]);
    // Their retained availability and discovery are removed through the ledger.
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    for _ in 0..100 {
        let stale: i64 = db
            .query_row("SELECT (SELECT count(*) FROM mqtt_discovery WHERE stale=1)+(SELECT count(*) FROM mqtt_availability WHERE stale=1)", [], |r| r.get(0))
            .unwrap();
        if stale == 0 {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM mqtt_availability", [], |r| r.get::<_, i64>(0)).unwrap(),
        1
    );
}

#[tokio::test]
async fn mqtt_group_scenes_and_membership_requests_follow_zigbee2mqtt() {
    let (w, mut client, _broker, port) = ha_world(3, &[], |_| {}).await;
    let base = format!("zeesm/{NETWORK}");
    let one = "0x00124b0000000001";
    client.wait(&format!("{base}/{one}/availability"), "state", json!("online")).await;
    let add = management_call(&mut client, &base, "group/add", json!({"friendly_name":"Lamps","transaction":"g"})).await;
    let number = add["data"]["id"].as_u64().unwrap();
    let group = format!("{base}/{number}");
    // The first emulated switch has the Scenes cluster.
    for device in [one] {
        let added = management_call(&mut client, &base, "group/members/add", json!({"device":device,"group":"Lamps","transaction":device})).await;
        assert_eq!(added["status"], "ok", "{added}");
    }
    let groups = w.get("/api/v1/groups").await;
    let group_id = groups["items"][0]["id"].as_str().unwrap().to_owned();
    // The group is a switch in Home Assistant: its members have no level.
    let switch = format!("homeassistant/switch/zeesm_{group_id}_switch/config");
    let entity = retained(port, std::slice::from_ref(&switch)).await[&switch].clone();
    assert_eq!(entity["command_topic"], format!("{group}/set"));
    assert_eq!(entity["device"]["model"], "Group");
    client.publish(&format!("{group}/set"), json!({"state":"ON"}), false).await;
    client.wait(&group, "state", json!("ON")).await;
    // Store the members' current state as scene 1, recall, rename and remove it.
    client.publish(&format!("{group}/set"), json!({"scene_store":{"ID":1,"name":"Evening"}}), false).await;
    let stored = finished(&w, "scene.store").await;
    assert_eq!(stored["status"], "succeeded", "{stored}");
    // The member's endpoint lists the stored scene in `bridge/devices`.
    let endpoint = devices_endpoint(&mut client, &base, one, "1", |e| e["scenes"].as_array().is_some_and(|s| !s.is_empty())).await;
    assert_eq!(endpoint["scenes"], json!([{"id":1,"name":"Evening"}]));
    let scene = next_on(&mut client, &format!("homeassistant/scene/zeesm_{group_id}_scene_1/config")).await;
    assert_eq!(scene["name"], "Evening");
    assert_eq!(scene["payload_on"], "{\"scene_recall\":1}");
    client.publish(&format!("{group}/set"), json!({"state":"OFF"}), false).await;
    client.wait(&group, "state", json!("OFF")).await;
    client.publish(&format!("{group}/set"), json!({"scene_recall":1}), false).await;
    client.wait(&group, "state", json!("ON")).await;
    client.publish(&format!("{group}/set"), json!({"scene_rename":{"ID":1,"name":"Night"}}), false).await;
    // The recall above republishes the group's records, so a config still naming the scene
    // "Evening" can arrive first; the renamed record must follow.
    let renamed = client.wait(&format!("homeassistant/scene/zeesm_{group_id}_scene_1/config"), "name", json!("Night")).await;
    assert_eq!(renamed["payload_on"], "{\"scene_recall\":1}");
    client.publish(&format!("{group}/set"), json!({"scene_remove":1}), false).await;
    tokio::time::timeout(Wait::from_secs(10), async {
        loop {
            let p = client.rx.recv().await.unwrap();
            if p.topic == format!("homeassistant/scene/zeesm_{group_id}_scene_1/config") && p.payload.is_empty() {
                break;
            }
        }
    })
    .await
    .expect("the removed scene's entity remained");
    // Devices keep Zigbee scenes only through a group.
    client.publish(&format!("{base}/{one}/set"), json!({"scene_store":1}), false).await;
    let refused = client.wait(&format!("{base}/bridge/event"), "type", json!("command_refused")).await;
    assert!(refused["data"]["error"].as_str().unwrap().contains("per group"), "{refused}");
    // One request removes the device from every group.
    let removed = management_call(&mut client, &base, "group/members/remove_all", json!({"device":one,"transaction":"ra"})).await;
    assert_eq!(removed, json!({"status":"ok","transaction":"ra","data":{"device":one,"endpoint":"default"}}));
    let members = w.get("/api/v1/groups").await["items"][0]["members"].as_array().unwrap().len();
    assert_eq!(members, 0);
}

#[tokio::test]
async fn mqtt_requests_stop_at_their_step_limit_and_resume_when_repeated() {
    let (w, mut client, _broker, _) = ha_world(1, &[], |_| {}).await;
    let base = format!("zeesm/{NETWORK}");
    let one = "0x00124b0000000001";
    client.wait(&format!("{base}/{one}/availability"), "state", json!("online")).await;
    // One more group than a request may run steps.
    for n in 1..=65 {
        let name = format!("G{n}");
        let add = management_call(&mut client, &base, "group/add", json!({"friendly_name":name,"transaction":format!("g{n}")})).await;
        assert_eq!(add["status"], "ok", "{add}");
        let member = management_call(&mut client, &base, "group/members/add", json!({"device":one,"group":name,"transaction":format!("m{n}")})).await;
        assert_eq!(member["status"], "ok", "{member}");
    }
    let memberships = async |w: &World| {
        w.get("/api/v1/groups?limit=250").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["members"].as_array().unwrap().len())
            .sum::<usize>()
    };
    assert_eq!(memberships(&w).await, 65);
    let remove_all = async |client: &mut BrokerClient, transaction: &str| {
        client
            .publish(&format!("{base}/bridge/request/group/members/remove_all"), json!({"device":one,"transaction":transaction}), false)
            .await;
        client
            .wait_within(&format!("{base}/bridge/response/group/members/remove_all"), "transaction", json!(transaction), 60)
            .await
    };
    assert_eq!(
        remove_all(&mut client, "first").await,
        json!({"status":"error","transaction":"first","data":{},"error":"The request needs more than 64 operations; the first 64 ran. Request it again for the rest"})
    );
    assert_eq!(memberships(&w).await, 1);
    assert_eq!(
        remove_all(&mut client, "second").await,
        json!({"status":"ok","transaction":"second","data":{"device":one,"endpoint":"default"}})
    );
    assert_eq!(memberships(&w).await, 0);
}

#[tokio::test]
async fn mqtt_interviews_are_announced_on_bridge_event() {
    let (_w, mut client, _broker, _) = ha_world(2, &[], |_| {}).await;
    let base = format!("zeesm/{NETWORK}");
    let one = "0x00124b0000000001";
    client.wait(&format!("{base}/{one}/availability"), "state", json!("online")).await;
    client.publish(&format!("{base}/bridge/request/device/interview"), json!({"id":one}), false).await;
    let started = client.wait_within(&format!("{base}/bridge/event"), "type", json!("device_interview"), 30).await;
    assert_eq!(started["data"], json!({"friendly_name":one,"ieee_address":one,"status":"started"}));
    let done = client.wait_within(&format!("{base}/bridge/event"), "type", json!("device_interview"), 30).await;
    assert_eq!(done["data"]["status"], "successful", "{done}");
    assert_eq!(done["data"]["supported"], true);
    assert_eq!(done["data"]["definition"]["model"], "Emulated switch");
}

#[tokio::test]
async fn mqtt_firmware_updates_come_from_a_local_directory() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let folder = dir.path().join("firmware");
    std::fs::create_dir(&folder).unwrap();
    let bytes = super::ota_tests::image(0x1234, 0x5678, 0x0100_0005, &[6; 300]);
    std::fs::write(folder.join("switch-5.ota"), &bytes).unwrap();
    let path = folder.to_str().unwrap().to_owned();
    let (w, mut client, _broker, _) =
        ha_world(2, &["--ota-received", received.to_str().unwrap()], |c| {
            c.mqtt.ota_updates = true;
            c.ota.index_sources = vec![];
            c.ota.local_directories = vec![path.clone()];
        })
        .await;
    let base = format!("zeesm/{NETWORK}");
    let one = "0x00124b0000000001";
    client.wait(&format!("{base}/{one}/availability"), "state", json!("online")).await;
    let checked = management_call(&mut client, &base, "device/ota_update/check", json!({"id":one,"transaction":"c"})).await;
    assert_eq!(checked["status"], "ok", "{checked}");
    assert_eq!(checked["data"]["update_available"], true, "{checked}");
    // The source is the file in the gateway's folder.
    let source = checked["data"]["source"].as_str().unwrap();
    assert!(source.starts_with("file:///") && source.ends_with("/switch-5.ota"), "{source}");
    client.publish(&format!("{base}/bridge/request/device/ota_update/update"), json!({"id":one,"transaction":"u"}), false).await;
    let update = finished(&w, "device.ota.update").await;
    assert_eq!(update["status"], "succeeded", "{update}");
    assert_eq!(update["result"]["source"]["url"], source);
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
    // A folder that disappeared is a plain reason, not "no update".
    std::fs::remove_dir_all(&folder).unwrap();
    let missing = management_call(&mut client, &base, "device/ota_update/check", json!({"id":one,"transaction":"m"})).await;
    assert_eq!(missing["status"], "error", "{missing}");
    assert_eq!(missing["error"], "A firmware folder configured on the gateway does not exist.");
}

#[tokio::test]
async fn mqtt_firmware_schedules_follow_zigbee2mqtt_with_a_window() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let (source, files) = super::ota_index_tests::source().await;
    let index = format!("{source}index.json");
    let (w, mut client, _broker, _) =
        ha_world(2, &["--ota-received", received.to_str().unwrap()], |c| {
            c.mqtt.ota_updates = true;
            c.ota.index_sources = vec![index.clone()];
        })
        .await;
    let bytes = super::ota_tests::image(0x1234, 0x5678, 0x0100_0005, &[5; 300]);
    let url = format!("{source}switch-5.ota");
    super::ota_index_tests::publish(&files, "switch-5.ota", bytes.clone());
    super::ota_index_tests::publish(
        &files,
        "index.json",
        serde_json::to_vec(&json!([super::ota_index_tests::entry(0x0100_0005, &bytes, &url)])).unwrap(),
    );
    let base = format!("zeesm/{NETWORK}");
    let one = "0x00124b0000000001";
    client.wait(&format!("{base}/{one}/availability"), "state", json!("online")).await;
    let checked = management_call(&mut client, &base, "device/ota_update/check", json!({"id":one,"transaction":"c"})).await;
    assert_eq!(checked["data"]["update_available"], true, "{checked}");

    // A window tomorrow: the answer names it and the update entity shows the update scheduled.
    let start = (Utc::now() + Duration::days(1)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let end = (Utc::now() + Duration::days(1) + Duration::hours(2)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let reply = management_call(&mut client, &base, "device/ota_update/schedule",
        json!({"id":one,"start":start,"end":end,"transaction":"s"})).await;
    assert_eq!(reply["status"], "ok", "{reply}");
    assert_eq!(reply["data"]["start"], start);
    assert_eq!(reply["data"]["end"], end);
    assert_eq!(reply["data"]["to"]["file_version"], 0x0100_0005);
    client
        .wait(&format!("{base}/{one}"), "update",
            json!({"state":"scheduled","installed_version":0x0100_0000,"latest_version":0x0100_0005}))
        .await;
    let removed = management_call(&mut client, &base, "device/ota_update/unschedule", json!({"id":one,"transaction":"u"})).await;
    assert_eq!(removed, json!({"status":"ok","transaction":"u","data":{"id":one}}));
    client
        .wait(&format!("{base}/{one}"), "update",
            json!({"state":"available","installed_version":0x0100_0000,"latest_version":0x0100_0005}))
        .await;
    assert_eq!(w.get("/api/v1/ota-schedules").await["items"], json!([]));
    assert!(!received.exists(), "nothing was offered");

    // Without a window, as Zigbee2MQTT sends it, the window opens at once for four hours.
    let now = management_call(&mut client, &base, "device/ota_update/schedule", json!({"id":one,"transaction":"n"})).await;
    assert_eq!(now["status"], "ok", "{now}");
    let opened = chrono::DateTime::parse_from_rfc3339(now["data"]["start"].as_str().unwrap()).unwrap();
    let closes = chrono::DateTime::parse_from_rfc3339(now["data"]["end"].as_str().unwrap()).unwrap();
    assert_eq!((closes - opened).num_minutes(), 240);
    let update = finished(&w, "device.ota.update").await;
    assert_eq!(update["status"], "succeeded", "{update}");
    assert_eq!(update["result"]["file_version"], 0x0100_0005);
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
}
