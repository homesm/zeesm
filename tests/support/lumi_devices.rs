use super::button_event_tests::stream as lumi_stream;
use super::*;

#[tokio::test]
async fn lumi_multistate_buttons_become_events_and_analog_input_becomes_power() {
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
            // WS-USC03: one button and power, which upstream takes from any endpoint.
            "--identity",
            "LUMI:lumi.switch.b1naus01",
            "--extra-clusters",
            "0012,000c",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let component = |key: &str| {
        resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == key)
            .unwrap_or_else(|| panic!("no {key} component: {resource}"))
            .clone()
    };
    let button = component("button");
    assert!(
        button["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "zeesm.button")
    );
    let actions = &button["capabilities"][0]["events"]["action"]["properties"]["action"]["enum"];
    assert!(
        actions.as_array().unwrap().contains(&json!("double")),
        "{button}"
    );
    let power = component("power");
    assert!(
        power["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "zeesm.power")
    );
    // The clusters are no longer exposed as generic attributes.
    assert!(!resource["components"].as_array().unwrap().iter().any(|c| {
        c["capabilities"].as_array().unwrap().iter().any(|v| {
            v["id"].as_str().is_some_and(|id| {
                id.starts_with("zeesm.zcl.multistate_input")
                    || id.starts_with("zeesm.zcl.analog_input")
            })
        })
    }));

    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    // The last press and reading come from endpoints the device does not advertise (41 and
    // 21 on these switches).
    for (endpoint, value, power) in [(1, 1, 12.5), (1, 2, 13.0), (41, 0, 13.5)] {
        let meter = if endpoint == 1 { 1 } else { 21 };
        std::fs::write(
            &attributes,
            json!([{"endpoint":endpoint,"cluster":0x0012,"attribute":0x0055,"value":value},{"endpoint":meter,"cluster":0x000c,"attribute":0x0055,"value":power}]).to_string(),
        )
        .unwrap();
        tokio::time::sleep(Wait::from_millis(400)).await;
    }
    let events = lumi_stream::events(&mut socket, 3).await;
    let actions: Vec<_> = events
        .iter()
        .map(|e| e["data"]["parameters"]["action"].clone())
        .collect();
    assert_eq!(actions, [json!("single"), json!("double"), json!("hold")]);
    for event in &events {
        assert_eq!(event["data"]["source"], "zigbee.attribute");
        assert_eq!(event["target"]["id"], button["id"]);
    }
    let id = resource["id"].as_str().unwrap();
    let path = format!("{}/power", power["id"].as_str().unwrap());
    let mut last = Value::Null;
    for _ in 0..40 {
        let state = w
            .get(&format!("/api/v1/resources/{id}/state?limit=200"))
            .await;
        last = state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["path"] == path.as_str())
            .map(|i| i["observation"]["value"].clone())
            .unwrap_or(Value::Null);
        if last == json!(13.5) {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(last, json!(13.5));
    // An action value without a meaning produces no event and no observation.
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0x0012,"attribute":0x0055,"value":42}]).to_string(),
    )
    .unwrap();
    tokio::time::sleep(Wait::from_millis(600)).await;
    let state = w
        .get(&format!("/api/v1/resources/{id}/state?limit=200"))
        .await;
    assert!(!state["items"].as_array().unwrap().iter().any(|i| {
        i["path"]
            .as_str()
            .unwrap()
            .starts_with(button["id"].as_str().unwrap())
    }));

    // A reset announcement on Basic 0xFFF0 is answered with the keep-settings write.
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0,"attribute":0xfff0,"value":{"hex":"aa100541870101"}}])
            .to_string(),
    )
    .unwrap();
    let mut kept = vec![];
    for _ in 0..40 {
        kept = w.get("/api/v1/operations?limit=250").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == "vendor.keep_settings")
            .cloned()
            .collect::<Vec<_>>();
        if kept.iter().any(|o| o["status"] == "succeeded") {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0]["status"], "succeeded", "{kept:?}");
    // The written value is not an announcement, so the device's own reply does not loop.
    tokio::time::sleep(Wait::from_millis(600)).await;
    let count = w.get("/api/v1/operations?limit=250").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["action"] == "vendor.keep_settings")
        .count();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn lumi_model_specific_reports_decode_by_model() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    // Aqara smoke detector JY-GZ-01AQ.
    let w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--identity",
            "LUMI:lumi.sensor_smoke.acn03",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let vendor = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("no vendor component: {resource}"))
        .clone();
    let capability = &vendor["capabilities"][0];
    // Imported settings (heartbeat indicator, linkage alarm, self-test) join the model table.
    assert_eq!(
        capability["id"], "zeesm.vendor.aqara_jy_gz_01aq+lumi.jy_gz_01aq",
        "{capability}"
    );
    assert_eq!(capability["label"], "Aqara JY-GZ-01AQ");
    let properties = capability["properties"].as_object().unwrap();
    for name in ["smoke", "smoke_density", "buzzer_manual_mute", "voltage"] {
        assert!(properties.contains_key(name), "{name}: {capability}");
    }
    // The constant device temperature and other models' entries are not offered.
    for name in ["device_temperature", "gas", "temperature", "energy"] {
        assert!(!properties.contains_key(name), "{name}: {capability}");
    }
    // A heartbeat (tag 1 voltage 3005 mV, tag 3 constant 25 °C, tag 160 smoke) and plain
    // 0xFCC0 attributes (315 density 3, 294 mute on, 9999 unknown).
    let heartbeat = hex::encode([1u8, 0x21, 0xbd, 0x0b, 3, 0x28, 25, 160, 0x20, 1]);
    std::fs::write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0,"attribute":0xff01,"value":{"hex":heartbeat}},
            {"endpoint":1,"cluster":0xfcc0,"attribute":315,"value":3},
            {"endpoint":1,"cluster":0xfcc0,"attribute":294,"value":1},
            {"endpoint":1,"cluster":0xfcc0,"attribute":9999,"value":7}
        ])
        .to_string(),
    )
    .unwrap();
    let id = resource["id"].as_str().unwrap();
    let component = vendor["id"].as_str().unwrap();
    let mut items = vec![];
    for _ in 0..60 {
        items = w
            .get(&format!("/api/v1/resources/{id}/state?limit=200"))
            .await["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["path"].as_str().unwrap().starts_with(component))
            .map(|i| {
                (
                    i["path"]
                        .as_str()
                        .unwrap()
                        .rsplit('/')
                        .next()
                        .unwrap()
                        .to_owned(),
                    i["observation"]["value"].clone(),
                )
            })
            .collect::<Vec<_>>();
        if items.len() >= 5 {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    items.sort_by(|a, b| a.0.cmp(&b.0));
    // 3005 mV is above the model's 2850-3000 mV battery range.
    assert_eq!(
        items,
        [
            ("battery".to_owned(), json!(100.0)),
            ("buzzer_manual_mute".to_owned(), json!(true)),
            ("smoke".to_owned(), json!(true)),
            ("smoke_density".to_owned(), json!(3.0)),
            ("voltage".to_owned(), json!(3005.0)),
        ]
    );
}

async fn lumi_world(identity: &str, attributes: &std::path::Path) -> World {
    std::fs::write(attributes, "[]").unwrap();
    World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--identity",
            identity,
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await
}

#[tokio::test]
async fn lumi_door_sensors_report_contact_instead_of_a_switch() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // MCCGQ11LM.
    let w = lumi_world("LUMI:lumi.sensor_magnet.aq2", &attributes).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let components = resource["components"].as_array().unwrap();
    assert!(
        !components.iter().any(|c| c["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == "zeesm.switch" || v["id"] == "zeesm.button")),
        "{resource}"
    );
    let vendor = components.iter().find(|c| c["key"] == "vendor").unwrap();
    assert_eq!(
        vendor["capabilities"][0]["properties"]["contact"]["type"],
        "boolean"
    );
    let id = resource["id"].as_str().unwrap();
    let path = format!("{}/contact", vendor["id"].as_str().unwrap());
    for (on, closed) in [(false, true), (true, false)] {
        std::fs::write(
            &attributes,
            json!([{"endpoint":1,"cluster":6,"attribute":0,"value":on}]).to_string(),
        )
        .unwrap();
        let mut last = Value::Null;
        for _ in 0..40 {
            last = w
                .get(&format!("/api/v1/resources/{id}/state?limit=200"))
                .await["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["path"] == path.as_str())
                .map(|i| i["observation"]["value"].clone())
                .unwrap_or(Value::Null);
            if last == json!(closed) {
                break;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        assert_eq!(last, json!(closed), "on/off {on}");
    }
}

#[tokio::test]
async fn older_lumi_remotes_turn_on_off_reports_into_presses() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // WXKG11LM: On/Off true is one press, attribute 0x8000 counts presses.
    let w = lumi_world("LUMI:lumi.sensor_switch.aq2", &attributes).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let button = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "button")
        .unwrap_or_else(|| panic!("no button: {resource}"))
        .clone();
    assert!(!resource["components"].as_array().unwrap().iter().any(|c| {
        c["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == "zeesm.switch")
    }));
    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    for entry in [
        json!({"endpoint":1,"cluster":6,"attribute":0,"value":true}),
        json!({"endpoint":1,"cluster":6,"attribute":0x8000,"value":2}),
        json!({"endpoint":1,"cluster":6,"attribute":0,"value":false}),
        json!({"endpoint":1,"cluster":6,"attribute":0x8000,"value":4}),
    ] {
        std::fs::write(&attributes, json!([entry]).to_string()).unwrap();
        tokio::time::sleep(Wait::from_millis(400)).await;
    }
    let events = lumi_stream::events(&mut socket, 3).await;
    let actions: Vec<_> = events
        .iter()
        .map(|e| e["data"]["parameters"]["action"].clone())
        .collect();
    assert_eq!(
        actions,
        [json!("single"), json!("double"), json!("quadruple")]
    );
    for event in &events {
        assert_eq!(event["target"]["id"], button["id"]);
    }
}

async fn lumi_world_with(identity: &str, attributes: &std::path::Path, extra: &[&str]) -> World {
    std::fs::write(attributes, "[]").unwrap();
    let mut arguments = vec![
        "--identity",
        identity,
        "--attribute-file",
        attributes.to_str().unwrap(),
    ];
    arguments.extend(extra);
    World::start_extra(false, 0, 1, 0, false, &arguments).await
}

/// Wait until the observation at `path` has the expected value and return it.
async fn observed(w: &World, resource: &str, path: &str, expected: &Value) -> Value {
    let mut last = Value::Null;
    for _ in 0..80 {
        let state = w
            .get(&format!("/api/v1/resources/{resource}/state?limit=200"))
            .await;
        let item = state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["path"] == path)
            .cloned();
        if let Some(item) = item {
            last = item["observation"].clone();
            if &last["value"] == expected {
                return last;
            }
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("{path}: expected {expected}, last {last}");
}

/// Wait until an operation of this action succeeds and return all operations of it.
/// Automatic setup runs one step at a time, so allow for the steps before it.
async fn succeeded(w: &World, action: &str) -> Vec<Value> {
    let mut all = Value::Null;
    for _ in 0..150 {
        all = w.get("/api/v1/operations?limit=250").await;
        let operations = all["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == action)
            .cloned()
            .collect::<Vec<_>>();
        if operations.iter().any(|o| o["status"] == "succeeded") {
            return operations;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    let seen: Vec<_> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| (o["action"].clone(), o["status"].clone(), o["error"].clone()))
        .collect();
    panic!("{action} never succeeded: {seen:?}");
}

#[tokio::test]
async fn older_lumi_wall_switch_rockers_report_holds_and_presses() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // QBKG03LM: relays on endpoints 2 and 3, rockers on 4 (left), 5 (right) and 6 (both).
    let w = lumi_world_with(
        "LUMI:lumi.ctrl_neutral2",
        &attributes,
        &["--extra-endpoints", "2,3,4,5,6"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let components = resource["components"].as_array().unwrap();
    let has = |c: &Value, id: &str| {
        c["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == id)
    };
    let by_key = |key: &str| {
        components
            .iter()
            .find(|c| c["key"] == key)
            .unwrap_or_else(|| panic!("no {key}: {resource}"))
            .clone()
    };
    for endpoint in [4, 5, 6] {
        assert!(
            !components
                .iter()
                .any(|c| c["endpoint"] == endpoint && has(c, "zeesm.switch")),
            "endpoint {endpoint} is a rocker, not a relay: {resource}"
        );
    }
    assert!(
        components
            .iter()
            .any(|c| c["endpoint"] == 2 && has(c, "zeesm.switch"))
    );
    let left = by_key("button_left");
    let right = by_key("button_right");
    let both = by_key("button_both");
    // The decoupled mode of each rocker is a Basic-cluster setting with the Lumi code.
    let vendor = by_key("vendor");
    let properties = &vendor["capabilities"][0]["properties"];
    assert_eq!(
        properties["operation_mode_left"]["enum"],
        json!(["control_left_relay", "control_right_relay", "decoupled"])
    );
    // Presses before the setting write: the emulator answers a write by reporting every
    // attribute of the device, including 0 (held) on each rocker endpoint.
    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    for (endpoint, value) in [(4, 0), (4, 1), (5, 1), (6, 2)] {
        std::fs::write(
            &attributes,
            json!([{"endpoint":endpoint,"cluster":6,"attribute":0,"value":value}]).to_string(),
        )
        .unwrap();
        tokio::time::sleep(Wait::from_millis(400)).await;
    }
    let events = lumi_stream::events(&mut socket, 4).await;
    let seen: Vec<_> = events
        .iter()
        .map(|e| {
            (
                e["target"]["id"].clone(),
                e["data"]["parameters"]["action"].clone(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (left["id"].clone(), json!("hold")),
            (left["id"].clone(), json!("release")),
            (right["id"].clone(), json!("single")),
            (both["id"].clone(), json!("double")),
        ]
    );
    let set = execute(
        &w,
        "component",
        vendor["id"].as_str().unwrap(),
        "vendor.set",
        json!({"operation_mode_right":"decoupled"}),
    )
    .await;
    assert_eq!(set["status"], "succeeded", "{set}");
}

#[tokio::test]
async fn lumi_cubes_report_gestures_with_sides_and_rotation_angles() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // MFKZQ01LM: gestures on Multistate Input, rotation on Analog Input.
    let w = lumi_world_with(
        "LUMI:lumi.sensor_cube.aqgl01",
        &attributes,
        &["--extra-clusters", "0012,000c"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let components = resource["components"].as_array().unwrap();
    let cube = components
        .iter()
        .find(|c| c["key"] == "cube")
        .unwrap_or_else(|| panic!("no cube: {resource}"))
        .clone();
    // Neither a power reading nor generic inputs.
    assert!(
        !components.iter().any(|c| c["key"] == "power"),
        "{resource}"
    );
    assert!(!components.iter().any(|c| {
        c["capabilities"].as_array().unwrap().iter().any(|v| {
            v["id"]
                .as_str()
                .is_some_and(|id| id.contains("multistate_input") || id.contains("analog_input"))
        })
    }));
    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    // Flip 90 degrees from side 1 to side 3, double tap on side 2, rotate left 45.5 degrees.
    for (cluster, value) in [
        (0x0012, json!(75)),
        (0x0012, json!(514)),
        (0x000c, json!(-45.5)),
    ] {
        std::fs::write(
            &attributes,
            json!([{"endpoint":1,"cluster":cluster,"attribute":0x0055,"value":value}]).to_string(),
        )
        .unwrap();
        tokio::time::sleep(Wait::from_millis(400)).await;
    }
    let events = lumi_stream::events(&mut socket, 3).await;
    let parameters: Vec<_> = events
        .iter()
        .map(|e| e["data"]["parameters"].clone())
        .collect();
    assert_eq!(
        parameters,
        [
            json!({"action":"flip90","side":3,"from_side":1}),
            json!({"action":"tap","side":2}),
            json!({"action":"rotate_left","angle":-45.5}),
        ]
    );
    for event in &events {
        assert_eq!(event["target"]["id"], cube["id"]);
    }
}

#[tokio::test]
async fn lumi_motion_sensors_clear_occupancy_after_their_detection_interval() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // RTCGQ14LM: motion and illuminance in 0xFCC0 0x0112; detection interval in 0xFCC0 105.
    let w = lumi_world_with("LUMI:lumi.motion.ac02", &attributes, &[]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let vendor = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("no vendor: {resource}"))
        .clone();
    let properties = &vendor["capabilities"][0]["properties"];
    assert_eq!(properties["occupancy"]["type"], "boolean");
    assert_eq!(properties["illuminance"]["unit"], "lx");
    let component = vendor["id"].as_str().unwrap();
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfcc0,"attribute":105,"value":1}]).to_string(),
    )
    .unwrap();
    observed(
        &w,
        &id,
        &format!("{component}/detection_interval"),
        &json!(1.0),
    )
    .await;
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfcc0,"attribute":0x0112,"value":65_656}]).to_string(),
    )
    .unwrap();
    let detected = observed(&w, &id, &format!("{component}/occupancy"), &json!(true)).await;
    assert_eq!(detected["source"], "zigbee.report");
    observed(&w, &id, &format!("{component}/illuminance"), &json!(120.0)).await;
    // One-second interval plus the two-second margin.
    let cleared = observed(&w, &id, &format!("{component}/occupancy"), &json!(false)).await;
    assert_eq!(cleared["source"], "zeesm.occupancy_timeout");
}

#[tokio::test]
async fn lumi_switches_get_event_mode_at_setup_and_stay_joined_on_request() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // WS-K05E sets event mode during setup and asks to stay joined through 0xFCC0 0x00FC.
    let mut w = lumi_world_with(
        "LUMI:lumi.switch.agl007",
        &attributes,
        &["--extra-clusters", "fcc0"],
    )
    .await;
    super::device_setup_tests::enable_setup(&mut w).await;
    let configured = succeeded(&w, "vendor.configure").await;
    assert_eq!(configured.len(), 1, "{configured:?}");
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfcc0,"attribute":0x00fc,"value":false}]).to_string(),
    )
    .unwrap();
    let kept = succeeded(&w, "vendor.prevent_leave").await;
    assert_eq!(kept.len(), 1, "{kept:?}");
}

#[tokio::test]
async fn curtain_motors_move_through_analog_output_and_report_their_state() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // ZNJLBL01LM: no Window Covering cluster; position on Analog Output, state and stop on
    // Multistate Output.
    let w = lumi_world_with(
        "LUMI:lumi.curtain.acn002",
        &attributes,
        &["--extra-clusters", "000d,0013"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let components = resource["components"].as_array().unwrap();
    let cover = components
        .iter()
        .find(|c| c["key"] == "cover")
        .unwrap_or_else(|| panic!("no cover: {resource}"))
        .clone();
    let capability = &cover["capabilities"][0];
    assert_eq!(capability["id"], "zeesm.cover", "{capability}");
    assert!(capability["properties"]["motor_state"].is_object());
    assert!(capability["commands"]["cover.tilt.set"].is_null());
    assert!(
        !components.iter().any(
            |c| c["capabilities"].as_array().unwrap().iter().any(|v| v["id"]
                .as_str()
                .is_some_and(|id| id.contains("analog_output")))
        )
    );
    let component = cover["id"].as_str().unwrap();
    let moved = execute(
        &w,
        "component",
        component,
        "cover.position.set",
        json!({"position":40}),
    )
    .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    observed(&w, &id, &format!("{component}/position"), &json!(40)).await;
    let stopped = execute(&w, "component", component, "cover.stop", json!({})).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    observed(
        &w,
        &id,
        &format!("{component}/motor_state"),
        &json!("stopped"),
    )
    .await;
    let opened = execute(&w, "component", component, "cover.open", json!({})).await;
    assert_eq!(opened["status"], "succeeded", "{opened}");
    observed(&w, &id, &format!("{component}/position"), &json!(100)).await;
}

#[tokio::test]
async fn coverings_that_report_open_percentages_are_not_inverted() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // Aqara C200 (coverInverted): lift percentage 30 means 30 % open.
    let w = lumi_world_with(
        "LUMI:lumi.curtain.acn018",
        &attributes,
        &["--extra-clusters", "0102"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let cover = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "cover")
        .unwrap_or_else(|| panic!("no cover: {resource}"))
        .clone();
    let component = cover["id"].as_str().unwrap();
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0x0102,"attribute":8,"value":30}]).to_string(),
    )
    .unwrap();
    observed(&w, &id, &format!("{component}/position"), &json!(30)).await;
    let moved = execute(
        &w,
        "component",
        component,
        "cover.position.set",
        json!({"position":70}),
    )
    .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    observed(&w, &id, &format!("{component}/position"), &json!(70)).await;
}

#[tokio::test]
async fn lumi_vibration_sensors_report_events_and_battery_from_voltage() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // DJT12LM: IAS Zone and Multistate Input on both endpoints, movement on 0xFCC0 from
    // either endpoint (the T1 sends shakes and button presses from endpoint 2).
    let w = lumi_world_with(
        "LUMI:lumi.vibration.agl01",
        &attributes,
        &["--extra-clusters", "0500,0012", "--extra-endpoints", "2"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let components = resource["components"].as_array().unwrap();
    let key = |key: &str| {
        components
            .iter()
            .find(|c| c["key"] == key)
            .unwrap_or_else(|| panic!("no {key}: {resource}"))
            .clone()
    };
    let first = key("vibration");
    let second = key("ep2.vibration");
    // No security-sensor alarms and no buttons for a vibration sensor.
    assert!(!components.iter().any(|c| {
        c["capabilities"].as_array().unwrap().iter().any(|v| {
            v["id"] == "zeesm.ias_zone"
                || v["id"]
                    .as_str()
                    .is_some_and(|id| id.contains("multistate_input"))
        })
    }));
    assert!(!components.iter().any(|c| c["key"] == "button"));
    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    for entry in [
        json!({"endpoint":1,"cluster":0x0500,"attribute":0x002d,"value":1}),
        json!({"endpoint":2,"cluster":0x0012,"attribute":0x0055,"value":1}),
        json!({"endpoint":1,"cluster":0xfcc0,"attribute":0x0118,"value":1}),
        json!({"endpoint":2,"cluster":0xfcc0,"attribute":0x0118,"value":1}),
    ] {
        std::fs::write(&attributes, json!([entry]).to_string()).unwrap();
        tokio::time::sleep(Wait::from_millis(400)).await;
    }
    let events = lumi_stream::events(&mut socket, 4).await;
    let seen: Vec<_> = events
        .iter()
        .map(|e| {
            (
                e["target"]["id"].clone(),
                e["data"]["parameters"]["action"].clone(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (first["id"].clone(), json!("shake")),
            (second["id"].clone(), json!("triple_strike")),
            (first["id"].clone(), json!("movement")),
            (second["id"].clone(), json!("movement")),
        ]
    );
    // Heartbeat tag 1: 2941 mV, 61 % between 2850 and 3000 mV.
    let vendor = key("vendor");
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0,"attribute":0xff01,"value":{"hex":"01217d0b"}}])
            .to_string(),
    )
    .unwrap();
    let component = vendor["id"].as_str().unwrap();
    observed(&w, &id, &format!("{component}/battery"), &json!(61.0)).await;
}

#[tokio::test]
async fn older_lumi_vibration_sensor_reports_actions_state_and_tilt() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // DJT11LM: everything arrives on Door Lock, which is not a lock here.
    let w = lumi_world_with(
        "LUMI:lumi.vibration.aq1",
        &attributes,
        &["--extra-clusters", "0101"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let components = resource["components"].as_array().unwrap();
    assert!(!components.iter().any(|c| {
        c["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == "zeesm.lock")
    }));
    let key = |key: &str| {
        components
            .iter()
            .find(|c| c["key"] == key)
            .unwrap_or_else(|| panic!("no {key}: {resource}"))
            .clone()
    };
    let events_component = key("vibration");
    let vendor = key("vendor");
    let component = vendor["id"].as_str().unwrap();
    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    for entry in [
        json!({"endpoint":1,"cluster":0x0101,"attribute":0x0055,"value":2}),
        json!({"endpoint":1,"cluster":0x0101,"attribute":0x0055,"value":1}),
        json!({"endpoint":1,"cluster":0x0101,"attribute":0x0503,"value":17}),
    ] {
        std::fs::write(&attributes, json!([entry]).to_string()).unwrap();
        tokio::time::sleep(Wait::from_millis(400)).await;
    }
    let events = lumi_stream::events(&mut socket, 2).await;
    let actions: Vec<_> = events
        .iter()
        .map(|e| e["data"]["parameters"]["action"].clone())
        .collect();
    assert_eq!(actions, [json!("tilt"), json!("vibration")]);
    assert_eq!(events[0]["target"]["id"], events_component["id"]);
    observed(&w, &id, &format!("{component}/vibration"), &json!(true)).await;
    observed(&w, &id, &format!("{component}/angle"), &json!(17)).await;
}

#[tokio::test]
async fn aqara_door_locks_report_events_lock_states_and_low_battery() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // S2 lock (ZNMS12LM): byte-string reports on Door Lock, which takes no lock commands here.
    let w = lumi_world_with(
        "LUMI:lumi.lock.acn02",
        &attributes,
        &["--extra-clusters", "0101,0001"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let components = resource["components"].as_array().unwrap();
    assert!(!components.iter().any(|c| {
        c["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == "zeesm.lock")
    }));
    let key = |key: &str| {
        components
            .iter()
            .find(|c| c["key"] == key)
            .unwrap_or_else(|| panic!("no {key}: {resource}"))
            .clone()
    };
    let actions_component = key("lock_action");
    let vendor = key("vendor");
    let component = vendor["id"].as_str().unwrap();
    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    for entry in [
        // Opened by fingerprint by admin user 5, then locked.
        json!({"endpoint":1,"cluster":0x0101,"attribute":0xff10,"value":{"hex":"00000001100005"}}),
        json!({"endpoint":1,"cluster":0x0101,"attribute":0xfff6,"value":{"hex":"aa0102011100"}}),
        json!({"endpoint":1,"cluster":0x0001,"attribute":0x0035,"value":1}),
    ] {
        std::fs::write(&attributes, json!([entry]).to_string()).unwrap();
        tokio::time::sleep(Wait::from_millis(400)).await;
    }
    let events = lumi_stream::events(&mut socket, 2).await;
    let actions: Vec<_> = events
        .iter()
        .map(|e| e["data"]["parameters"]["action"].clone())
        .collect();
    assert_eq!(actions, [json!("finger_open"), json!("locked")]);
    assert_eq!(events[0]["data"]["parameters"]["user"], 5);
    assert_eq!(events[0]["data"]["parameters"]["user_type"], "admin");
    assert_eq!(events[0]["target"]["id"], actions_component["id"]);
    observed(&w, &id, &format!("{component}/state"), &json!("LOCK")).await;
    observed(&w, &id, &format!("{component}/reverse"), &json!("UNLOCK")).await;
    observed(&w, &id, &format!("{component}/battery_low"), &json!(true)).await;
}

#[tokio::test]
async fn fp1_presence_regions_are_set_deleted_and_raise_events() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    let w = lumi_world_with(
        "LUMI:lumi.motion.ac01",
        &attributes,
        &["--extra-clusters", "fcc0"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let components = resource["components"].as_array().unwrap();
    let key = |key: &str| {
        components
            .iter()
            .find(|c| c["key"] == key)
            .unwrap_or_else(|| panic!("no {key}: {resource}"))
            .clone()
    };
    let region_component = key("region");
    let vendor = key("vendor");
    let component = vendor["id"].as_str().unwrap();
    for (action, arguments) in [
        (
            "vendor.region_upsert",
            json!({"region_id":3,"zones":0x0803}),
        ),
        ("vendor.region_delete", json!({"region_id":3})),
    ] {
        let done = execute(&w, "component", component, action, arguments).await;
        assert_eq!(done["status"], "succeeded", "{done}");
    }
    let refused = w
        .submit(&request(
            "component",
            component,
            "vendor.region_upsert",
            json!({"region_id":11,"zones":1}),
        ))
        .await;
    assert!(matches!(refused.status().as_u16(), 400 | 422));
    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfcc0,"attribute":0x0151,"value":{"hex":"0301"}}])
            .to_string(),
    )
    .unwrap();
    let events = lumi_stream::events(&mut socket, 1).await;
    assert_eq!(events[0]["data"]["parameters"]["action"], "enter");
    assert_eq!(events[0]["data"]["parameters"]["region"], 3);
    assert_eq!(events[0]["target"]["id"], region_component["id"]);
}

#[tokio::test]
async fn cube_t1_pro_mode_is_resent_when_the_cube_next_reports_after_a_failed_write() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // Without the Lumi cluster on the emulated cube, the mode write fails like a cube asleep.
    let w = lumi_world_with("LUMI:lumi.remote.cagl02", &attributes, &[]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let component = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("no vendor: {resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let failed = execute(
        &w,
        "component",
        &component,
        "vendor.set",
        json!({"operation_mode":"scene_mode"}),
    )
    .await;
    assert_ne!(failed["status"], "succeeded", "{failed}");
    let writes = |all: &Value| {
        all["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == "vendor.set")
            .count()
    };
    assert_eq!(writes(&w.get("/api/v1/operations?limit=250").await), 1);
    // The cube reports (it is awake): the mode is sent again as its own operation.
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfcc0,"attribute":0x00f7,"value":{"hex":"9b2000"}}])
            .to_string(),
    )
    .unwrap();
    for _ in 0..100 {
        if writes(&w.get("/api/v1/operations?limit=250").await) >= 2 {
            return;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("the failed mode write was not sent again");
}

/// The W600 vendor component of a world with one W600.
async fn w600_component(w: &World) -> String {
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("no vendor: {resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn w600_weekly_schedule_is_uploaded_as_an_ota_data_image() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    let received = simulation.path().join("received.bin");
    // The emulated W600 queries as manufacturer 0x115F, image type 0x1400.
    let w = lumi_world_with(
        "LUMI:lumi.airrtc.aeu005",
        &attributes,
        &[
            "--extra-clusters",
            "fcc0",
            "--ota-manufacturer",
            "4447",
            "--ota-image-type",
            "5120",
            "--ota-received",
            received.to_str().unwrap(),
        ],
    )
    .await;
    let component = w600_component(&w).await;
    let refused = w
        .submit(&request(
            "component",
            &component,
            "vendor.upload_schedule",
            json!({"monday":"08:00/party"}),
        ))
        .await;
    assert!(matches!(refused.status().as_u16(), 400 | 422));
    let done = execute(
        &w,
        "component",
        &component,
        "vendor.upload_schedule",
        json!({"monday":"08:00/home, 19:00/away","sunday":"07:30/sleep"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["records"], 3, "{done}");
    assert_eq!(done["progress"]["stage"], "delivered", "{done}");
    assert_eq!(done["result"]["outcome"], "delivered", "{done}");
    assert!(
        done["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["source"] == "upgrade_end"),
        "{done}"
    );
    let image = std::fs::read(&received).unwrap();
    assert_eq!(&image[20..40], b"ROUTERX-ENCRYPTEDO00");
    assert_eq!(&image[97..102], b"SCH2\x03");
}

#[tokio::test]
async fn w600_external_temperature_is_resent_when_the_w600_asks_for_it() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    let w = lumi_world_with(
        "LUMI:lumi.airrtc.aeu005",
        &attributes,
        &["--extra-clusters", "fcc0"],
    )
    .await;
    let component = w600_component(&w).await;
    let resource = w.get("/api/v1/resources").await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The W600 reports its external source; then a 0x9C heartbeat with an open window.
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfcc0,"attribute":0x0280,"value":1}]).to_string(),
    )
    .unwrap();
    observed(
        &w,
        &resource,
        &format!("{component}/sensor"),
        &json!("external"),
    )
    .await;
    let done = execute(
        &w,
        "component",
        &component,
        "vendor.set",
        json!({"external_temperature_input": 21.5}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let sets = |all: &Value| {
        all["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == "vendor.set")
            .count()
    };
    let before = sets(&w.get("/api/v1/operations?limit=250").await);
    // A request for the temperature channel: header aa 71 0f 84, counter 7 and its sum byte.
    let mut ask = vec![0xaau8, 0x71, 0x0f, 0x84, 0x07, 0x00, 0x06, 0x41, 0x0c];
    ask[5] = 0u8.wrapping_sub(ask[..5].iter().fold(0u8, |s, b| s.wrapping_add(*b)));
    ask.extend([
        0x00, 0x15, 0x8d, 0x00, 0x01, 0x9d, 0x1b, 0x98, 0x00, 0x01, 0x00, 0x55,
    ]);
    std::fs::write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0xfcc0,"attribute":0x0280,"value":1},
            {"endpoint":1,"cluster":0xfcc0,"attribute":0xfff2,"value":{"hex":hex::encode(&ask)}},
            {"endpoint":1,"cluster":0xfcc0,"attribute":0x00f7,"value":{"hex":"9c4108000000000d000000"}}
        ])
        .to_string(),
    )
    .unwrap();
    observed(
        &w,
        &resource,
        &format!("{component}/window_open"),
        &json!(true),
    )
    .await;
    for _ in 0..100 {
        if sets(&w.get("/api/v1/operations?limit=250").await) > before {
            return;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("the external temperature was not sent again");
}

#[tokio::test]
async fn cube_t1_pro_mode_is_written_and_read_from_its_heartbeat() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    let w = lumi_world_with(
        "LUMI:lumi.remote.cagl02",
        &attributes,
        &["--extra-clusters", "fcc0"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let vendor = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("no vendor: {resource}"))
        .clone();
    let component = vendor["id"].as_str().unwrap();
    let done = execute(
        &w,
        "component",
        component,
        "vendor.set",
        json!({"operation_mode":"scene_mode"}),
    )
    .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    // Heartbeat key 155 (0x9b, uint8) carries the mode: 0 action mode.
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfcc0,"attribute":0x00f7,"value":{"hex":"9b2000"}}])
            .to_string(),
    )
    .unwrap();
    observed(
        &w,
        &id,
        &format!("{component}/operation_mode"),
        &json!("action_mode"),
    )
    .await;
}

#[tokio::test]
async fn curtain_calibration_stops_when_the_motor_never_moves() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    let w = lumi_world_with(
        "LUMI:lumi.curtain.acn04",
        &attributes,
        &["--extra-clusters", "0102,fcc0"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let component = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("no vendor: {resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = execute(&w, "component", &component, "vendor.calibrate", json!({})).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    // The first run is requested; the motor never reports moving, so after the 20 s start
    // limit nothing more is sent: no end is marked and no second run is requested.
    succeeded(&w, "cover.position.set").await;
    tokio::time::sleep(Wait::from_secs(26)).await;
    let all = w.get("/api/v1/operations?limit=250").await;
    let count = |action: &str| {
        all["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == action)
            .count()
    };
    assert_eq!(count("cover.position.set"), 1, "{all}");
    assert_eq!(count("vendor.set"), 0, "{all}");
    // A calibrated motor is refused.
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfcc0,"attribute":0x0402,"value":true}]).to_string(),
    )
    .unwrap();
    observed(
        &w,
        resource["id"].as_str().unwrap(),
        &format!("{component}/calibrated"),
        &json!(true),
    )
    .await;
    let refused = w
        .submit(&request(
            "component",
            &component,
            "vendor.calibrate",
            json!({}),
        ))
        .await;
    assert!(matches!(refused.status().as_u16(), 400 | 422));
}

#[tokio::test]
async fn curtain_motors_calibrate_their_limits_automatically() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // C200: reset, run open, mark, run closed, mark; the motor state comes from 0xFCC0 0x0421.
    let w = lumi_world_with(
        "LUMI:lumi.curtain.acn018",
        &attributes,
        &["--extra-clusters", "0102,fcc0"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let vendor = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("no vendor: {resource}"))
        .clone();
    let component = vendor["id"].as_str().unwrap();
    let done = execute(&w, "component", component, "vendor.calibrate", json!({})).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let status = |value: u8| {
        std::fs::write(
            &attributes,
            json!([{"endpoint":1,"cluster":0xfcc0,"attribute":0x0421,"value":value}]).to_string(),
        )
        .unwrap();
    };
    for position in [100, 0] {
        // The run is requested, then the motor opens or closes and stops.
        let mut moved = false;
        for _ in 0..100 {
            let all = w.get("/api/v1/operations?limit=250").await;
            moved = all["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["action"] == "cover.position.set" && o["status"] == "succeeded")
                && (position == 100
                    || all["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|o| o["action"] == "cover.position.set")
                        .count()
                        == 2);
            if moved {
                break;
            }
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        assert!(moved, "run to {position} was not requested");
        status(if position == 100 { 1 } else { 0 });
        tokio::time::sleep(Wait::from_millis(1200)).await;
        status(2);
    }
    let marks = succeeded(&w, "vendor.set").await;
    for _ in 0..100 {
        let all = w.get("/api/v1/operations?limit=250").await;
        if all["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == "vendor.set" && o["status"] == "succeeded")
            .count()
            == 2
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    panic!("both ends were not marked: {marks:?}");
}

#[tokio::test]
async fn lumi_button_holds_follow_press_timing() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // WXKG01LM: press (0) and release (1) arrive separately; 0x8000 counts clicks.
    let w = lumi_world_with("LUMI:lumi.sensor_switch", &attributes, &[]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let components = resource["components"].as_array().unwrap();
    let button = components
        .iter()
        .find(|c| c["key"] == "button")
        .unwrap_or_else(|| panic!("no button: {resource}"))
        .clone();
    assert!(!components.iter().any(|c| {
        c["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == "zeesm.switch")
    }));
    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    let report = |entry: Value| {
        std::fs::write(&attributes, json!([entry]).to_string()).unwrap();
    };
    // A quick press and release, a press held past a second, then a counted double click.
    report(json!({"endpoint":1,"cluster":6,"attribute":0,"value":false}));
    tokio::time::sleep(Wait::from_millis(400)).await;
    report(json!({"endpoint":1,"cluster":6,"attribute":0,"value":true}));
    tokio::time::sleep(Wait::from_millis(400)).await;
    report(json!({"endpoint":1,"cluster":6,"attribute":0,"value":false}));
    tokio::time::sleep(Wait::from_millis(1800)).await;
    report(json!({"endpoint":1,"cluster":6,"attribute":0,"value":true}));
    tokio::time::sleep(Wait::from_millis(400)).await;
    report(json!({"endpoint":1,"cluster":6,"attribute":0x8000,"value":2}));
    let events = lumi_stream::events(&mut socket, 4).await;
    let actions: Vec<_> = events
        .iter()
        .map(|e| e["data"]["parameters"]["action"].clone())
        .collect();
    assert_eq!(
        actions,
        [
            json!("single"),
            json!("hold"),
            json!("release"),
            json!("double")
        ]
    );
    for event in &events {
        assert_eq!(event["target"]["id"], button["id"]);
    }
}

#[tokio::test]
async fn lumi_air_monitor_reports_co2_in_ppm() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // KQJCMB11LM reports ppm on CO2 Measurement instead of the ZCL fraction.
    let w = lumi_world_with(
        "LUMI:lumi.airm.fhac01",
        &attributes,
        &["--extra-clusters", "040d"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let co2 = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == "zeesm.co2")
        })
        .unwrap_or_else(|| panic!("no co2: {resource}"))
        .clone();
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0x040d,"attribute":0,"value":612.7}]).to_string(),
    )
    .unwrap();
    let component = co2["id"].as_str().unwrap();
    observed(&w, &id, &format!("{component}/co2"), &json!(612.0)).await;
}

#[tokio::test]
async fn lumi_p100_reports_static_events_and_its_own_battery_keys() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // DWZTCGQ11LM: static event on 0xFCC0 0x01F3; battery voltage 0x17 and percentage 0x18.
    let w = lumi_world_with(
        "LUMI:lumi.vibration.agl002",
        &attributes,
        &["--extra-clusters", "fcc0"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let components = resource["components"].as_array().unwrap();
    let key = |key: &str| {
        components
            .iter()
            .find(|c| c["key"] == key)
            .unwrap_or_else(|| panic!("no {key}: {resource}"))
            .clone()
    };
    let event = key("static");
    let vendor = key("vendor");
    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0xfcc0,"attribute":0x01f3,"value":1}]).to_string(),
    )
    .unwrap();
    let events = lumi_stream::events(&mut socket, 1).await;
    assert_eq!(events[0]["data"]["parameters"]["action"], "static");
    assert_eq!(events[0]["target"]["id"], event["id"]);
    std::fs::write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0xfcc0,"attribute":0x0017,"value":3010},
            {"endpoint":1,"cluster":0xfcc0,"attribute":0x0018,"value":87}
        ])
        .to_string(),
    )
    .unwrap();
    let component = vendor["id"].as_str().unwrap();
    observed(&w, &id, &format!("{component}/battery"), &json!(87.0)).await;
    observed(&w, &id, &format!("{component}/voltage"), &json!(3010.0)).await;
}

#[tokio::test]
async fn opple_remotes_in_command_mode_raise_color_temperature_events() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // WXCJKG12LM in command mode sends Color Control client commands.
    let w = lumi_world_with(
        "LUMI:lumi.remote.b486opcn01",
        &attributes,
        &["--output-clusters", "0006,0008,0300"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let color = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "color_actions")
        .unwrap_or_else(|| panic!("no color actions: {resource}"))
        .clone();
    let mut socket = lumi_stream::connect(&w.url, &w.token).await;
    lumi_stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    std::fs::write(
        &attributes,
        json!([
            // Step up 16 mireds over 0.5 s within 153-500; move down at 64 mireds/s; stop.
            {"endpoint":1,"cluster":0x0300,"command":0x4c,"payload_hex":"01100005009900f401"},
            {"endpoint":1,"cluster":0x0300,"command":0x4b,"payload_hex":"0340009900f401"},
            {"endpoint":1,"cluster":0x0300,"command":0x47,"payload_hex":""},
            // An unknown step mode is refused.
            {"endpoint":1,"cluster":0x0300,"command":0x4c,"payload_hex":"07100005009900f401"},
        ])
        .to_string(),
    )
    .unwrap();
    let events = lumi_stream::events(&mut socket, 3).await;
    let parameters: Vec<_> = events
        .iter()
        .map(|e| e["data"]["parameters"].clone())
        .collect();
    assert_eq!(
        parameters,
        [
            json!({"action":"color_temperature_step_up","step_size":16,"transition_ms":500,
                "minimum_mired":153,"maximum_mired":500}),
            json!({"action":"color_temperature_move_down","rate":64,"minimum_mired":153,
                "maximum_mired":500}),
            json!({"action":"stop_move_step"}),
        ]
    );
    for event in &events {
        assert_eq!(event["target"]["id"], color["id"]);
    }
}

#[tokio::test]
async fn aqara_choices_radar_zones_and_led_schedules_write_through_their_own_writes() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    // FP300: detection zones as a 24-bit mask after a two-byte prefix, LED-off hours as one
    // uint32 that both ends of the window share.
    let w = lumi_world_with(
        "LUMI:lumi.sensor_occupy.agl8",
        &attributes,
        &["--extra-clusters", "fcc0"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let vendor = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap_or_else(|| panic!("no vendor component: {resource}"))
        .clone();
    let component = vendor["id"].as_str().unwrap();
    let properties = &vendor["capabilities"][0]["properties"];
    assert_eq!(
        properties["detection_range"]["maximum"], 16_777_215,
        "{properties}"
    );
    assert_eq!(properties["schedule_end_time"]["access"], "read_write");
    std::fs::write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0xfcc0,"attribute":0x019a,"value":{"hex":"0003ff0000"}},
            {"endpoint":1,"cluster":0xfcc0,"attribute":0x023e,"value":u32::from_le_bytes([22, 0, 7, 0])}
        ])
        .to_string(),
    )
    .unwrap();
    observed(
        &w,
        &id,
        &format!("{component}/detection_range"),
        &json!(255),
    )
    .await;
    observed(
        &w,
        &id,
        &format!("{component}/schedule_start_time"),
        &json!("22:00"),
    )
    .await;
    observed(
        &w,
        &id,
        &format!("{component}/schedule_end_time"),
        &json!("07:00"),
    )
    .await;
    let set = |value: Value| execute(&w, "component", component, "vendor.set", value);
    assert_eq!(
        set(json!({"detection_range":4095})).await["status"],
        "succeeded"
    );
    observed(
        &w,
        &id,
        &format!("{component}/detection_range"),
        &json!(4095),
    )
    .await;
    // Writing the end keeps the observed start.
    assert_eq!(
        set(json!({"schedule_end_time":"6:30"})).await["status"],
        "succeeded"
    );
    observed(
        &w,
        &id,
        &format!("{component}/schedule_end_time"),
        &json!("06:30"),
    )
    .await;
    observed(
        &w,
        &id,
        &format!("{component}/schedule_start_time"),
        &json!("22:00"),
    )
    .await;
    for invalid in [
        json!({"schedule_start_time":"24:00"}),
        json!({"schedule_start_time":"7"}),
        json!({"detection_range":16_777_216}),
    ] {
        let refused = w
            .submit(&request(
                "component",
                component,
                "vendor.set",
                invalid.clone(),
            ))
            .await;
        assert!(matches!(refused.status().as_u16(), 400 | 422), "{invalid}");
    }

    // JT-BZ-01AQ/A: the buzzer choice writes a command value and then the manual-mute flag,
    // which the device reports back.
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    let w = lumi_world_with(
        "LUMI:lumi.sensor_gas.acn02",
        &attributes,
        &["--extra-clusters", "fcc0"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let vendor = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "vendor")
        .unwrap()
        .clone();
    let component = vendor["id"].as_str().unwrap();
    assert_eq!(
        vendor["capabilities"][0]["properties"]["buzzer"]["access"],
        "write"
    );
    for (choice, muted) in [("mute", true), ("alarm", false)] {
        let done = execute(
            &w,
            "component",
            component,
            "vendor.set",
            json!({"buzzer":choice}),
        )
        .await;
        assert_eq!(done["status"], "succeeded", "{done}");
        observed(
            &w,
            &id,
            &format!("{component}/buzzer_manual_mute"),
            &json!(muted),
        )
        .await;
    }

    // ZNCLDJ12LM: the reported Analog Output position is unreliable, so a report is followed
    // by a read of it.
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    let w = lumi_world_with(
        "LUMI:lumi.curtain.hagl04",
        &attributes,
        &["--extra-clusters", "000d,0013,0102"],
    )
    .await;
    std::fs::write(
        &attributes,
        json!([{"endpoint":1,"cluster":0x000d,"attribute":0x0055,"value":30.0}]).to_string(),
    )
    .unwrap();
    let reads = succeeded(&w, "vendor.read_position").await;
    assert!(reads.len() <= 2, "{reads:?}");
}

#[tokio::test]
async fn sampled_lumi_models_pair_and_decode_their_heartbeat() {
    // Deterministic pseudo-random sample of Aqara/Xiaomi model IDs, reproducible from the seed.
    let models = zeesm::vendor_lumi_reports::zigbee_models().collect::<Vec<_>>();
    let mut seed = 0x1a9a_u64;
    let mut sample = vec![];
    while sample.len() < 4 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let pick = models[(seed >> 33) as usize % models.len()];
        if !sample.contains(&pick) {
            sample.push(pick);
        }
    }
    for model in sample {
        eprintln!("sampled Lumi model {model}");
        let simulation = tempfile::tempdir().unwrap();
        let attributes = simulation.path().join("attributes.json");
        let w = lumi_world_with(
            &format!("LUMI:{model}"),
            &attributes,
            &["--extra-clusters", "0012,000c,fcc0"],
        )
        .await;
        let resource = w.get("/api/v1/resources").await["items"][0].clone();
        assert_ne!(resource["profile_id"], "unresolved", "{model}: {resource}");
        let vendor = resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == "vendor")
            .unwrap_or_else(|| panic!("{model}: no vendor component: {resource}"))
            .clone();
        let id = resource["id"].as_str().unwrap().to_owned();
        let component = vendor["id"].as_str().unwrap();
        // Heartbeat tag 1: 2941 mV.
        std::fs::write(
            &attributes,
            json!([{"endpoint":1,"cluster":0,"attribute":0xff01,"value":{"hex":"01217d0b"}}])
                .to_string(),
        )
        .unwrap();
        observed(&w, &id, &format!("{component}/voltage"), &json!(2941.0)).await;
    }
}
