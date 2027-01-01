use super::button_event_tests::stream as lock_stream;
use super::*;

fn component<'a>(resource: &'a Value, key: &str) -> &'a str {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap_or_else(|| panic!("missing component {key}: {resource}"))["id"]
        .as_str()
        .unwrap()
}

/// Poll the resource state until `component/property` satisfies `accept`.
async fn observed(
    w: &World,
    resource: &str,
    component: &str,
    property: &str,
    accept: impl Fn(&Value) -> bool,
) -> Value {
    let path = format!("{component}/{property}");
    let mut last = Value::Null;
    for _ in 0..100 {
        let state = w
            .get(&format!("/api/v1/resources/{resource}/state?limit=200"))
            .await;
        last = state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["path"] == path.as_str())
            .map(|i| i["observation"]["value"].clone())
            .unwrap_or(Value::Null);
        if accept(&last) {
            return last;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("{path} never reached the expected value; last {last}");
}

#[tokio::test]
async fn friendly_standard_capabilities_decode_control_and_enroll_a_device_sample() {
    // A sample across families: IAS contact sensor, door lock, cover, thermostat and CO2.
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let mut w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &[
            "--extra-clusters",
            "0500,0101,0102,0201,040d",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resources = w.get("/api/v1/resources").await;
    let device = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["components"].as_array().unwrap().len() > 3)
        .cloned()
        .unwrap();
    let id = device["id"].as_str().unwrap().to_owned();
    let zone = component(&device, "ias_zone").to_owned();
    let lock = component(&device, "lock").to_owned();
    let cover = component(&device, "cover").to_owned();
    let thermostat = component(&device, "thermostat").to_owned();
    let co2 = component(&device, "co2").to_owned();
    // Each friendly component keeps generic access to the rest of its cluster.
    let capabilities = |key: &str| {
        device["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == key)
            .unwrap()["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        capabilities("cover"),
        ["zeesm.cover", "zeesm.zcl.closures_window_covering"]
    );
    assert_eq!(
        capabilities("ias_zone"),
        ["zeesm.ias_zone", "zeesm.zcl.ss_ias_zone"]
    );
    let offered = |actions: Value| {
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["action"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let cover_actions = offered(
        w.get(&format!(
            "/api/v1/actions?target_kind=component&target_id={cover}"
        ))
        .await,
    );
    for action in [
        "cover.open",
        "cover.close",
        "cover.stop",
        "cover.position.set",
        "zcl.read",
    ] {
        assert!(
            cover_actions.iter().any(|a| a == action),
            "{action}: {cover_actions:?}"
        );
    }
    assert!(!cover_actions.iter().any(|a| a == "lock.lock"));

    // Automatic setup enrolls the zone: CIE address write, enroll response, initial read.
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config.replace(
            "[device_setup]\nenabled=false",
            "[device_setup]\nenabled=true",
        ),
    )
    .unwrap();
    w.restart().await;
    let enrolled = observed(&w, &id, &zone, "enrolled", |v| v == "enrolled").await;
    assert_eq!(enrolled, "enrolled");
    // The final read step may still be running when enrollment is observed.
    let mut setup = vec![];
    for _ in 0..100 {
        let operations = w.get("/api/v1/operations?limit=250").await;
        setup = operations["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["target"]["id"] == zone.as_str())
            .map(|o| {
                (
                    o["action"].as_str().unwrap().to_owned(),
                    o["status"].clone(),
                )
            })
            .collect::<Vec<_>>();
        if ["zcl.write", "zcl.command", "zcl.read"]
            .iter()
            .all(|action| setup.iter().any(|(a, s)| a == action && s == "succeeded"))
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    for action in ["zcl.write", "zcl.command", "zcl.read"] {
        assert!(
            setup.iter().any(|(a, s)| a == action && s == "succeeded"),
            "{action}: {setup:?}"
        );
    }

    // Device reports: contact zone type, alarm and tamper bits, a CO2 fraction.
    std::fs::write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0x0500,"attribute":1,"value":0x15},
            {"endpoint":1,"cluster":0x0500,"attribute":2,"value":0b101},
            {"endpoint":1,"cluster":0x040d,"attribute":0,"value":0.000412}
        ])
        .to_string(),
    )
    .unwrap();
    observed(&w, &id, &zone, "zone_type", |v| v == "contact").await;
    observed(&w, &id, &zone, "alarm", |v| v == true).await;
    observed(&w, &id, &zone, "tamper", |v| v == true).await;
    observed(&w, &id, &zone, "battery_low", |v| v == false).await;
    observed(&w, &id, &co2, "co2", |v| {
        v.as_f64().is_some_and(|ppm| (ppm - 412.0).abs() < 0.01)
    })
    .await;

    // Friendly commands: open percentage, lock, setpoint and mode.
    for (target, action, arguments) in [
        (&cover, "cover.position.set", json!({"position":70})),
        (&lock, "lock.lock", json!({})),
        (
            &thermostat,
            "thermostat.heating_setpoint.set",
            json!({"heating_setpoint":21.5}),
        ),
        (
            &thermostat,
            "thermostat.mode.set",
            json!({"system_mode":"heat"}),
        ),
    ] {
        let done = execute(&w, "component", target, action, arguments).await;
        assert_eq!(done["status"], "succeeded", "{action}: {done}");
    }
    observed(&w, &id, &cover, "position", |v| v == 70).await;
    observed(&w, &id, &lock, "lock_state", |v| v == "locked").await;
    observed(&w, &id, &thermostat, "heating_setpoint", |v| v == 21.5).await;
    observed(&w, &id, &thermostat, "system_mode", |v| v == "heat").await;

    // Admission refuses values outside the contract and actions of other capabilities.
    for (target, action, arguments) in [
        (
            &thermostat,
            "thermostat.mode.set",
            json!({"system_mode":"boost"}),
        ),
        (
            &thermostat,
            "thermostat.heating_setpoint.set",
            json!({"heating_setpoint":60}),
        ),
        (&cover, "lock.unlock", json!({})),
    ] {
        let refused = w
            .submit(&request("component", target, action, arguments))
            .await;
        assert!(
            matches!(refused.status().as_u16(), 400 | 422),
            "{action}: {}",
            refused.status()
        );
    }
}

#[tokio::test]
async fn sirens_start_squawk_and_stop_with_packed_warning_fields() {
    let w = World::start_extra(false, 0, 1, 0, false, &["--extra-clusters", "0502"]).await;
    let device = w.get("/api/v1/resources").await["items"][0].clone();
    let siren = component(&device, "warning_device").to_owned();
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=component&target_id={siren}"
        ))
        .await;
    let start = actions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "warning.start")
        .unwrap()
        .clone();
    assert_eq!(
        start["arguments"]["properties"]["mode"]["enum"][2], "fire",
        "{start}"
    );
    // Fire (2) with strobe and high level: 0x26; 5 s; duty 40; strobe level medium.
    // Defaults: emergency (3), strobe, medium: 0x35; 10 s; duty 50; strobe level low.
    // Squawk disarmed (1) without strobe at low level: 0x10. Stop: all zero.
    for (action, arguments, payload) in [
        (
            "warning.start",
            json!({"mode":"fire","level":"high","duration":5,"strobe_duty_cycle":40,"strobe_level":"medium"}),
            "2605002801",
        ),
        ("warning.start", json!({}), "350a003200"),
        (
            "warning.squawk",
            json!({"mode":"system_is_disarmed","strobe":false}),
            "10",
        ),
        ("warning.stop", json!({}), "0000000000"),
    ] {
        let done = execute(&w, "component", &siren, action, arguments).await;
        assert_eq!(done["status"], "succeeded", "{action}: {done}");
        assert_eq!(done["result"]["payload_hex"], payload, "{action}: {done}");
    }
    for arguments in [
        json!({"mode":"party"}),
        json!({"duration":-1}),
        json!({"volume":3}),
    ] {
        let refused = w
            .submit(&request("component", &siren, "warning.start", arguments))
            .await;
        assert!(matches!(refused.status().as_u16(), 400 | 422));
    }
}

fn files_containing(dir: &std::path::Path, needles: &[&[u8]]) -> Vec<String> {
    let mut found = vec![];
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_containing(&path, needles));
        } else if let Ok(bytes) = std::fs::read(&path)
            && needles
                .iter()
                .any(|n| bytes.windows(n.len()).any(|w| w == *n))
        {
            found.push(path.display().to_string());
        }
    }
    found
}

#[tokio::test]
async fn a_switch_offers_its_power_on_behavior_only_where_the_device_answers_it() {
    // The device answered StartUpOnOff with "previous" (0xff) at interview.
    let w = World::start_extra(false, 0, 1, 0, false, &["--start-up-on-off", "255"]).await;
    let device = w.get("/api/v1/resources").await["items"][0].clone();
    let id = device["id"].as_str().unwrap().to_owned();
    let output = component(&device, "output").to_owned();
    let capabilities = device["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "output")
        .unwrap()["capabilities"]
        .clone();
    assert_eq!(capabilities[0]["id"], "zeesm.switch", "{capabilities}");
    let power_on = &capabilities[1];
    assert_eq!(power_on["id"], "zeesm.power_on", "{capabilities}");
    assert_eq!(
        power_on["properties"]["power_on_behavior"]["enum"],
        json!(["off", "on", "toggle", "previous"])
    );
    for (value, raw) in [("off", 0), ("previous", 255), ("toggle", 2)] {
        let done = execute(
            &w,
            "component",
            &output,
            "switch.power_on.set",
            json!({"power_on_behavior":value}),
        )
        .await;
        assert_eq!(done["status"], "succeeded", "{value}: {done}");
        assert_eq!(done["result"]["value"], raw, "{value}: {done}");
        observed(&w, &id, &output, "power_on_behavior", |v| v == value).await;
    }
    for arguments in [
        json!({"power_on_behavior":"sometimes"}),
        json!({"power_on_behavior":0}),
        json!({}),
        json!({"power_on_behavior":"off","level":1}),
    ] {
        let refused = w
            .submit(&request(
                "component",
                &output,
                "switch.power_on.set",
                arguments,
            ))
            .await;
        assert_eq!(refused.status(), 422);
    }
    // Switching keeps working beside the setting.
    let done = execute(&w, "component", &output, "switch.set", json!({"on":true})).await;
    assert_eq!(done["status"], "succeeded", "{done}");

    // A device that did not answer StartUpOnOff has no such setting.
    let plain = World::start_extra(false, 0, 1, 0, false, &[]).await;
    let device = plain.get("/api/v1/resources").await["items"][0].clone();
    let output = component(&device, "output").to_owned();
    assert!(!device.to_string().contains("zeesm.power_on"), "{device}");
    let refused = plain
        .submit(&request(
            "component",
            &output,
            "switch.power_on.set",
            json!({"power_on_behavior":"off"}),
        ))
        .await;
    assert_eq!(refused.status(), 422);
}

#[tokio::test]
async fn lock_pin_codes_are_sent_but_never_stored_and_lock_settings_round_trip() {
    let w = World::start_extra(false, 0, 1, 0, false, &["--extra-clusters", "0101"]).await;
    let device = w.get("/api/v1/resources").await["items"][0].clone();
    let id = device["id"].as_str().unwrap().to_owned();
    let lock = component(&device, "lock").to_owned();
    let capability = device["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "lock")
        .unwrap()["capabilities"][0]
        .clone();
    let set = &capability["commands"]["lock.pin_code.set"];
    assert_eq!(set["composite"], true, "{capability}");
    assert_eq!(set["arguments"]["required"], json!(["user", "pin_code"]));
    assert_eq!(
        set["arguments"]["properties"]["pin_code"]["writeOnly"],
        true
    );

    // User 3, enabled, unrestricted; the emulator echoes only the non-secret bytes.
    let body = request(
        "component",
        &lock,
        "lock.pin_code.set",
        json!({"user":3,"pin_code":"57183946"}),
    );
    let first = w.submit_settled(&body).await;
    assert_eq!(first.status(), 202);
    let accepted: Value = first.json().await.unwrap();
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["payload_hex"], "03000100", "{done}");
    // A retry is recognized; the same request ID with another PIN is a conflict.
    let retry: Value = w.submit(&body).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], accepted["operation_id"]);
    let mut changed = body.clone();
    changed["arguments"]["pin_code"] = json!("73920468");
    assert_eq!(w.submit(&changed).await.status(), 409);
    for arguments in [
        json!({"user":3,"pin_code":"12a4"}),
        json!({"user":3,"pin_code":"12"}),
        json!({"user":3,"pin_code":1234}),
        json!({"user":3}),
        json!({"pin_code":"1234"}),
    ] {
        let refused = w
            .submit(&request("component", &lock, "lock.pin_code.set", arguments))
            .await;
        assert!(matches!(refused.status().as_u16(), 400 | 422));
    }
    for (action, arguments, payload) in [
        (
            "lock.pin_code.set",
            json!({"user":4,"pin_code":"60294815","user_enabled":false,"user_type":"master_user"}),
            "04000303",
        ),
        ("lock.pin_code.clear", json!({"user":3}), "0300"),
    ] {
        let done = execute(&w, "component", &lock, action, arguments).await;
        assert_eq!(done["status"], "succeeded", "{action}: {done}");
        assert_eq!(done["result"]["payload_hex"], payload, "{action}: {done}");
    }
    for (action, arguments) in [
        ("lock.auto_relock_time.set", json!({"auto_relock_time":30})),
        (
            "lock.sound_volume.set",
            json!({"sound_volume":"low_volume"}),
        ),
    ] {
        let done = execute(&w, "component", &lock, action, arguments).await;
        assert_eq!(done["status"], "succeeded", "{action}: {done}");
    }
    observed(&w, &id, &lock, "auto_relock_time", |v| v == 30.0).await;
    observed(&w, &id, &lock, "sound_volume", |v| v == "low_volume").await;

    // Neither PIN appears in operation history or anywhere in the daemon's files.
    let history = w.get("/api/v1/operations?limit=250").await.to_string();
    for pin in ["57183946", "60294815", "73920468"] {
        assert!(!history.contains(pin), "{pin} in operation history");
    }
    let stored = files_containing(
        w.dir.path(),
        &[
            b"57183946",
            b"60294815",
            b"3537313833393436",
            b"3630323934383135",
        ],
    );
    assert!(stored.is_empty(), "PIN found in {stored:?}");
}

#[tokio::test]
async fn lock_notifications_become_activity_events_without_the_pin() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--extra-clusters",
            "0101",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let device = w.get("/api/v1/resources").await["items"][0].clone();
    let lock = component(&device, "lock").to_owned();
    let capability = device["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "lock")
        .unwrap()["capabilities"][0]
        .clone();
    assert!(
        capability["events"]["lock_action"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("manual_unlock"))
    );
    let mut socket = lock_stream::connect(&w.url, &w.token).await;
    lock_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[device["id"]]}}),
    )
    .await;
    // Operation: keypad unlock by user 3 with PIN "57183946"; manual lock (no user);
    // programming: PIN added for user 4 over RF; an unknown command is not an event.
    std::fs::write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0x0101,"command":0x20,"server_to_client":true,
                "payload_hex":"000203000835373138333934360000000000"},
            {"endpoint":1,"cluster":0x0101,"command":0x20,"server_to_client":true,
                "payload_hex":"020d0000000000000000"},
            {"endpoint":1,"cluster":0x0101,"command":0x21,"server_to_client":true,
                "payload_hex":"01020400083630323934383135000100000000000000"},
            {"endpoint":1,"cluster":0x0101,"command":0x30,"server_to_client":true,"payload_hex":"00"}
        ])
        .to_string(),
    )
    .unwrap();
    let events = lock_stream::events(&mut socket, 3).await;
    let seen: Vec<_> = events
        .iter()
        .map(|e| (e["data"]["event"].clone(), e["data"]["parameters"].clone()))
        .collect();
    assert_eq!(
        seen,
        [
            (
                json!("lock_action"),
                json!({"action":"unlock","source":"keypad","user":3})
            ),
            (
                json!("lock_action"),
                json!({"action":"manual_lock","source":"manual","user":0})
            ),
            (
                json!("programming"),
                json!({"action":"pin_code_added","source":"rf","user":4})
            ),
        ]
    );
    for event in &events {
        assert_eq!(event["target"]["id"], lock.as_str());
        assert_eq!(event["data"]["capability"], "zeesm.lock");
    }
    tokio::time::sleep(Wait::from_millis(300)).await;
    let stored = files_containing(
        w.dir.path(),
        &[
            b"57183946",
            b"60294815",
            b"3537313833393436",
            b"3630323934383135",
        ],
    );
    assert!(stored.is_empty(), "PIN found in {stored:?}");
}
