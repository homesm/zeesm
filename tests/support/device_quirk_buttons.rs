//! Device-specific presses and motion (src/vendor_buttons.rs) through the daemon and the
//! coordinator emulator: Tuya scene switches, the IKEA TRADFRI motion sensor, Hue dimmers,
//! IKEA SOMRIG, SONOFF ZBM5, Konke and Third Reality buttons, Tuya TS0726 scenes, SiHAS
//! and easyiot remotes, the Hue wall switch module, Slacky-DIY firmware buttons, DNCKAT keys,
//! remotes that write the scene they select, SONOFF SNZB-01 buttons, the Konke scene switch,
//! the Lidl FB20-002 remote and the BTicino K4003C input.
use super::button_event_tests::stream;
use super::*;

/// A daemon whose first emulated device has this identity and replays `attributes.json`.
async fn device(identity: &str, extra: &[&str]) -> (World, tempfile::TempDir, std::path::PathBuf) {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let file = attributes.to_str().unwrap().to_owned();
    let mut args = vec!["--identity", identity, "--attribute-file", file.as_str()];
    args.extend_from_slice(extra);
    let w = World::start_extra(false, 0, 1, 0, false, &args).await;
    (w, simulation, attributes)
}
/// The observed value at `path` of the resource's state, or null.
async fn observed(w: &World, id: &str, path: &str) -> Value {
    w.get(&format!("/api/v1/resources/{id}/state?limit=200"))
        .await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["path"] == path)
        .map(|i| i["observation"]["value"].clone())
        .unwrap_or(Value::Null)
}
/// Poll the observed value until it equals `expected` (at most eight seconds); the last value.
async fn observed_until(w: &World, id: &str, path: &str, expected: &Value) -> Value {
    let mut last = Value::Null;
    for _ in 0..80 {
        last = observed(w, id, path).await;
        if last == *expected {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    last
}
fn component(resource: &Value, key: &str) -> Value {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap_or_else(|| panic!("no {key} component: {resource}"))
        .clone()
}
fn has_capability(resource: &Value, id: &str) -> bool {
    resource["components"].as_array().unwrap().iter().any(|c| {
        c["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == id)
    })
}
fn actions(component: &Value) -> Vec<Value> {
    component["capabilities"][0]["events"]["action"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap_or_else(|| panic!("no button actions: {component}"))
        .clone()
}
async fn subscribed(w: &World, resource: &Value) -> stream::Socket {
    let mut socket = stream::connect(&w.url, &w.token).await;
    stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    socket
}
/// (component ID, action) of the next `count` events.
async fn presses(socket: &mut stream::Socket, count: usize) -> Vec<(Value, Value)> {
    stream::events(socket, count)
        .await
        .iter()
        .map(|e| {
            (
                e["target"]["id"].clone(),
                e["data"]["parameters"]["action"].clone(),
            )
        })
        .collect()
}
fn write(path: &std::path::Path, entries: Value) {
    std::fs::write(path, entries.to_string()).unwrap();
}

#[tokio::test]
async fn tuya_scene_switch_presses_are_buttons_and_repeats_are_dropped() {
    let (w, _simulation, attributes) = device(
        "_TZ3000_bi6lpsew:TS0043",
        &["--extra-endpoints", "2,3", "--battery-levels", "180"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let buttons = ["button_1", "button_2", "button_3"].map(|key| component(&resource, key));
    assert!(actions(&buttons[0]).contains(&json!("hold")), "{resource}");
    // No relay: the On/Off servers carry presses, not a switch. The battery stays readable.
    assert!(!has_capability(&resource, "zeesm.switch"), "{resource}");
    assert!(has_capability(&resource, "zeesm.battery"), "{resource}");

    let mut socket = subscribed(&w, &resource).await;
    let press = |endpoint: u8, value: &str| json!({"endpoint":endpoint,"cluster":6,"command":0xfd,"payload_hex":value});
    write(
        &attributes,
        json!([press(1, "00"), press(2, "01"), press(3, "02")]),
    );
    assert_eq!(
        presses(&mut socket, 3).await,
        [
            (buttons[0]["id"].clone(), json!("single")),
            (buttons[1]["id"].clone(), json!("double")),
            (buttons[2]["id"].clone(), json!("hold")),
        ]
    );
    // The same press repeated under its sequence number is dropped; a new one is delivered.
    write(
        &attributes,
        json!([{"endpoint":1,"cluster":6,"command":0xfd,"payload_hex":"00","sequence":0}]),
    );
    tokio::time::sleep(Wait::from_millis(600)).await;
    write(
        &attributes,
        json!([{"endpoint":1,"cluster":6,"command":0xfd,"payload_hex":"01","sequence":9}]),
    );
    assert_eq!(
        presses(&mut socket, 1).await,
        [(buttons[0]["id"].clone(), json!("double"))]
    );
}

#[tokio::test]
async fn ikea_motion_sensor_sets_occupancy_until_its_on_time_passes() {
    let (w, _simulation, attributes) = device(
        "IKEA of Sweden:TRADFRI motion sensor",
        &["--output-clusters", "0006"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let occupancy = component(&resource, "occupancy");
    assert_eq!(occupancy["capabilities"][0]["id"], "zeesm.occupancy");
    assert!(!has_capability(&resource, "zeesm.button"), "{resource}");
    let id = resource["id"].as_str().unwrap();
    let path = format!("{}/occupancy", occupancy["id"].as_str().unwrap());
    // On with timed off: control 0, on time 2 s (20 tenths), off wait 0.
    write(
        &attributes,
        json!([{"endpoint":1,"cluster":6,"command":0x42,"payload_hex":"0014000000"}]),
    );
    assert_eq!(
        observed_until(&w, id, &path, &json!(true)).await,
        json!(true)
    );
    assert_eq!(
        observed_until(&w, id, &path, &json!(false)).await,
        json!(false)
    );
    // A frame flagged "accept only when on" while no occupancy runs is ignored.
    write(
        &attributes,
        json!([{"endpoint":1,"cluster":6,"command":0x42,"payload_hex":"0114000000","sequence":4}]),
    );
    tokio::time::sleep(Wait::from_millis(800)).await;
    assert_eq!(observed(&w, id, &path).await, json!(false));
}

#[tokio::test]
async fn hue_dimmer_notifications_are_named_presses() {
    let (w, _simulation, attributes) = device(
        "Signify Netherlands B.V.:RWL021",
        &["--extra-endpoints", "2", "--output-clusters", "0006,0008"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let buttons = component(&resource, "buttons");
    assert_eq!(buttons["endpoint"], 2, "{buttons}");
    assert!(actions(&buttons).contains(&json!("off_hold_release")));
    // Upstream ignores the dimmer's standard On/Off and level commands.
    assert!(
        !resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["key"] == "on_off_actions" || c["key"] == "level_actions"),
        "{resource}"
    );
    let mut socket = subscribed(&w, &resource).await;
    let notification = |payload: &str, manufacturer: u16, sequence: u8| {
        json!({"endpoint":2,"cluster":0xfc00,"command":0,"server_to_client":true,
            "manufacturer":manufacturer,"payload_hex":payload,"sequence":sequence})
    };
    write(
        &attributes,
        json!([
            notification("0100003000000000", 0x100b, 1),
            // A repeat of sequence 1, a foreign manufacturer code and a standard On.
            notification("0100003000000000", 0x100b, 1),
            notification("0400003001000000", 0x117c, 2),
            {"endpoint":1,"cluster":6,"command":1,"payload_hex":"","sequence":3},
            notification("0400003003000000", 0x100b, 4),
        ]),
    );
    assert_eq!(
        presses(&mut socket, 2).await,
        [
            (buttons["id"].clone(), json!("on_press")),
            (buttons["id"].clone(), json!("off_hold_release")),
        ]
    );
}

#[tokio::test]
async fn ikea_somrig_dots_and_sonoff_toggles_are_buttons() {
    let (w, _simulation, attributes) = device(
        "IKEA of Sweden:SOMRIG shortcut button",
        &["--extra-endpoints", "2"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let first = component(&resource, "button_1");
    let second = component(&resource, "button_2");
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0xfc80,"command":1,"manufacturer":0x117c,"payload_hex":"00"},
            {"endpoint":2,"cluster":0xfc80,"command":6,"manufacturer":0x117c,"payload_hex":"00"},
            {"endpoint":2,"cluster":0xfc80,"command":4,"payload_hex":"00"},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 3).await,
        [
            (first["id"].clone(), json!("initial_press")),
            (second["id"].clone(), json!("double_press")),
            (second["id"].clone(), json!("long_release")),
        ]
    );
    drop(socket);
    drop(w);

    // SONOFF ZBM5: Toggle from channel endpoints that list no On/Off client; the relays stay.
    let (w, _simulation, attributes) =
        device("SONOFF:ZBM5-2C-120", &["--extra-endpoints", "2"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let first = component(&resource, "on_off_actions");
    let second = component(&resource, "ep2.on_off_actions");
    assert!(has_capability(&resource, "zeesm.switch"), "{resource}");
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":2,"cluster":6,"command":2,"payload_hex":""},
            {"endpoint":1,"cluster":6,"command":2,"payload_hex":""},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 2).await,
        [
            (second["id"].clone(), json!("toggle")),
            (first["id"].clone(), json!("toggle")),
        ]
    );
}

#[tokio::test]
async fn symfonisk_media_buttons_and_bilresa_double_presses_are_named() {
    // SYMFONISK gen 2: volume and track presses as Level Control commands from endpoint 1,
    // the dots on endpoints 2 and 3, Toggle as a standard command.
    let (w, _simulation, attributes) = device(
        "IKEA of Sweden:SYMFONISK sound remote gen2",
        &["--extra-endpoints", "2,3", "--output-clusters", "0006,0008"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let media = component(&resource, "media");
    assert_eq!(media["endpoint"], 1, "{media}");
    assert!(
        actions(&media).contains(&json!("track_previous")),
        "{media}"
    );
    let dots = component(&resource, "dots_1");
    let toggle = component(&resource, "on_off_actions");
    // Upstream names the level commands; no brightness actions are offered.
    assert!(
        !resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["key"] == "level_actions"),
        "{resource}"
    );
    let mut socket = subscribed(&w, &resource).await;
    let level = |command: u8, payload: &str, sequence: u8| json!({"endpoint":1,"cluster":8,"command":command,"payload_hex":payload,"sequence":sequence});
    write(
        &attributes,
        json!([
            level(5, "00c3", 1),
            // A repeat of sequence 1 is dropped; Stop is no press.
            level(5, "00c3", 1),
            level(1, "01c3", 2),
            level(3, "", 3),
            level(2, "01010000", 4),
            {"endpoint":1,"cluster":6,"command":2,"payload_hex":"","sequence":5},
            {"endpoint":2,"cluster":0xfc80,"command":1,"manufacturer":0x117c,"payload_hex":"00","sequence":6},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 5).await,
        [
            (media["id"].clone(), json!("volume_up")),
            (media["id"].clone(), json!("volume_down_hold")),
            (media["id"].clone(), json!("track_previous")),
            (toggle["id"].clone(), json!("toggle")),
            (dots["id"].clone(), json!("initial_press")),
        ]
    );
    drop(socket);
    drop(w);

    // BILRESA (E2489): double presses as IKEA's Scenes command 0x07 beside standard On/Off.
    let (w, _simulation, attributes) = device(
        "IKEA of Sweden:09B9",
        &["--output-clusters", "0005,0006,0008"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let double = component(&resource, "double_press");
    assert_eq!(actions(&double), [json!("off_double"), json!("on_double")]);
    let on_off = component(&resource, "on_off_actions");
    let mut socket = subscribed(&w, &resource).await;
    let scenes = |value: &str, manufacturer: Option<u16>, sequence: u8| {
        let mut frame =
            json!({"endpoint":1,"cluster":5,"command":7,"payload_hex":value,"sequence":sequence});
        if let Some(code) = manufacturer {
            frame["manufacturer"] = json!(code);
        }
        frame
    };
    write(
        &attributes,
        json!([
            scenes("01010d00", Some(0x117c), 1),
            {"endpoint":1,"cluster":6,"command":1,"payload_hex":"","sequence":2},
            // A foreign manufacturer code is refused; a frame without one is accepted.
            scenes("00010d00", Some(0x100b), 3),
            scenes("00010d00", None, 4),
        ]),
    );
    assert_eq!(
        presses(&mut socket, 3).await,
        [
            (double["id"].clone(), json!("off_double")),
            (on_off["id"].clone(), json!("on")),
            (double["id"].clone(), json!("on_double")),
        ]
    );
}

#[tokio::test]
async fn konke_and_third_reality_attribute_presses_are_events_not_state() {
    let (w, _simulation, attributes) = device("Konke:3AFE170100510001", &[]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let button = component(&resource, "button");
    assert!(!has_capability(&resource, "zeesm.switch"), "{resource}");
    let mut socket = subscribed(&w, &resource).await;
    for value in [0x80, 0x82, 0x01, 0x81] {
        write(
            &attributes,
            json!([{"endpoint":1,"cluster":6,"attribute":0,"value":value}]),
        );
        tokio::time::sleep(Wait::from_millis(400)).await;
    }
    let events = stream::events(&mut socket, 3).await;
    let seen: Vec<_> = events
        .iter()
        .map(|e| e["data"]["parameters"]["action"].clone())
        .collect();
    assert_eq!(seen, [json!("single"), json!("hold"), json!("double")]);
    for event in &events {
        assert_eq!(event["data"]["source"], "zigbee.attribute");
        assert_eq!(event["target"]["id"], button["id"]);
    }
    drop(socket);
    drop(w);

    let (w, _simulation, attributes) =
        device("Third Reality, Inc:3RSB22BZ", &["--extra-clusters", "0012"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let button = component(&resource, "button");
    assert!(
        !resource["components"].as_array().unwrap().iter().any(|c| {
            c["capabilities"].as_array().unwrap().iter().any(|v| {
                v["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("zeesm.zcl.multistate_input"))
            })
        }),
        "{resource}"
    );
    let mut socket = subscribed(&w, &resource).await;
    for value in [1.0, 2.0, 0.0, 255.0] {
        write(
            &attributes,
            json!([{"endpoint":1,"cluster":0x0012,"attribute":0x0055,"value":value}]),
        );
        tokio::time::sleep(Wait::from_millis(400)).await;
    }
    let seen = presses(&mut socket, 4).await;
    assert_eq!(
        seen,
        [
            (button["id"].clone(), json!("single")),
            (button["id"].clone(), json!("double")),
            (button["id"].clone(), json!("hold")),
            (button["id"].clone(), json!("release")),
        ]
    );
}

#[tokio::test]
async fn dnckat_key_reports_are_presses_and_relay_states() {
    // custom_devices_diy.ts DNCKAT_S00X_buttons: a key's On/Off report is a release (on) or a
    // hold (off) named by the key, and still its relay's state.
    let (w, _simulation, attributes) =
        device("DNCKAT:DNCKAT_S002", &["--extra-endpoints", "2"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap().to_owned();
    let keys = ["button_left", "button_right"].map(|key| component(&resource, key));
    // The capability lists its actions in name order.
    assert_eq!(actions(&keys[0]), [json!("hold"), json!("release")]);
    let relay = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["endpoint"] == 2
                && c["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["id"] == "zeesm.switch")
        })
        .cloned()
        .unwrap_or_else(|| panic!("no relay on endpoint 2: {resource}"));
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([{"endpoint":2,"cluster":6,"attribute":0,"value":true}]),
    );
    assert_eq!(
        presses(&mut socket, 1).await,
        [(keys[1]["id"].clone(), json!("release"))]
    );
    let path = format!("{}/on", relay["id"].as_str().unwrap());
    assert_eq!(
        observed_until(&w, &id, &path, &json!(true)).await,
        json!(true)
    );
    write(
        &attributes,
        json!([{"endpoint":1,"cluster":6,"attribute":0,"value":false}]),
    );
    assert_eq!(
        presses(&mut socket, 1).await,
        [(keys[0]["id"].clone(), json!("hold"))]
    );
}

#[tokio::test]
async fn scene_writing_remotes_press_the_scene_they_write() {
    // muller_licht.ts `tint_scene`: the tint remote writes the scene a button selects into
    // Basic 0x4005; the write reaches the gateway as that attribute's value and is the press
    // scene_<n>. Scenes it does not offer are no press.
    let (w, _simulation, attributes) = device("MLI:Remote Control", &[]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let scene = component(&resource, "scene");
    assert_eq!(actions(&scene).len(), 10, "{scene}");
    assert!(actions(&scene).contains(&json!("scene_10")), "{scene}");
    let mut socket = subscribed(&w, &resource).await;
    let press = |value: u64| json!([{"endpoint":1,"cluster":0,"attribute":0x4005,"value":value}]);
    write(&attributes, press(3));
    assert_eq!(
        presses(&mut socket, 1).await,
        [(scene["id"].clone(), json!("scene_3"))]
    );
    // Scene 11 is not offered: the next press seen is scene 10's. The relay report beside it
    // shows when the write of 11 was handled.
    let switch = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "output")
        .unwrap_or_else(|| panic!("no switch: {resource}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut handled = press(11);
    handled
        .as_array_mut()
        .unwrap()
        .push(json!({"endpoint":1,"cluster":6,"attribute":0,"value":true}));
    write(&attributes, handled);
    let id = resource["id"].as_str().unwrap();
    assert_eq!(
        observed_until(&w, id, &format!("{switch}/on"), &json!(true)).await,
        json!(true)
    );
    write(&attributes, press(10));
    assert_eq!(
        presses(&mut socket, 1).await,
        [(scene["id"].clone(), json!("scene_10"))]
    );
}

#[tokio::test]
async fn ts0726_scene_buttons_sit_beside_their_relays() {
    let (w, _simulation, attributes) =
        device("_TZ3002_1s0vfmtv:TS0726", &["--extra-endpoints", "2"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let scenes = ["scene_1", "scene_2"].map(|key| component(&resource, key));
    assert_eq!(actions(&scenes[1]), [json!("scene_2")]);
    // The relays stay switches, and the Tuya settings are the vendor component's.
    assert!(has_capability(&resource, "zeesm.switch"), "{resource}");
    let settings = component(&resource, "vendor");
    assert!(
        settings["capabilities"][0]["properties"]
            .get("switch_mode_l2")
            .is_some(),
        "{settings}"
    );
    let mut socket = subscribed(&w, &resource).await;
    // Any payload and manufacturer code is the endpoint's scene.
    write(
        &attributes,
        json!([
            {"endpoint":2,"cluster":6,"command":0xfd,"payload_hex":"00","manufacturer":0x1002},
            {"endpoint":1,"cluster":6,"command":0xfd,"payload_hex":"02","sequence":7},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 2).await,
        [
            (scenes[1]["id"].clone(), json!("scene_2")),
            (scenes[0]["id"].clone(), json!("scene_1")),
        ]
    );
}

#[tokio::test]
async fn sihas_remote_commands_are_numbered_presses() {
    let (w, _simulation, attributes) = device(
        "ShinaSystem:SBM300ZB2",
        &["--extra-endpoints", "2", "--output-clusters", "0006"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let buttons = ["buttons", "ep2.buttons"].map(|key| component(&resource, key));
    assert_eq!(
        actions(&buttons[1]),
        [json!("2_double"), json!("2_long"), json!("2_single")]
    );
    // The presses replace the endpoints' standard On/Off commands and switches.
    assert!(!has_capability(&resource, "zeesm.switch"), "{resource}");
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":2,"cluster":6,"command":2,"payload_hex":""},
            {"endpoint":1,"cluster":6,"command":0,"payload_hex":"","sequence":5},
            // A manufacturer-specific frame is no press.
            {"endpoint":1,"cluster":6,"command":1,"payload_hex":"","sequence":6,"manufacturer":0x1234},
            {"endpoint":1,"cluster":6,"command":1,"payload_hex":"","sequence":7},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 3).await,
        [
            (buttons[1]["id"].clone(), json!("2_long")),
            (buttons[0]["id"].clone(), json!("1_single")),
            (buttons[0]["id"].clone(), json!("1_double")),
        ]
    );
}

#[tokio::test]
async fn hue_wall_switch_module_notifications_are_named_presses() {
    let (w, _simulation, attributes) = device(
        "Signify Netherlands B.V.:RDM001",
        &["--output-clusters", "0006,0008"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let buttons = component(&resource, "buttons");
    assert!(actions(&buttons).contains(&json!("right_hold_release")));
    let mut socket = subscribed(&w, &resource).await;
    let notification = |payload: &str, sequence: u8| {
        json!({"endpoint":1,"cluster":0xfc00,"command":0,"server_to_client":true,
            "manufacturer":0x100b,"payload_hex":payload,"sequence":sequence})
    };
    write(
        &attributes,
        json!([
            notification("0100003000000000", 1),
            // A repeat under the same sequence number is dropped, as upstream drops it.
            notification("0100003000000000", 1),
            notification("0200003002000000", 2),
        ]),
    );
    assert_eq!(
        presses(&mut socket, 2).await,
        [
            (buttons["id"].clone(), json!("left_press")),
            (buttons["id"].clone(), json!("right_press_release")),
        ]
    );
}

#[tokio::test]
async fn easyiot_remote_commands_are_numbered_presses() {
    let (w, _simulation, attributes) = device(
        "easyiot:ZB-WB02",
        &["--extra-endpoints", "2", "--output-clusters", "0006"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let buttons = ["buttons", "ep2.buttons"].map(|key| component(&resource, key));
    assert_eq!(
        actions(&buttons[0]),
        [json!("1_double"), json!("1_long"), json!("1_single")]
    );
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":2,"cluster":6,"command":2,"payload_hex":""},
            {"endpoint":1,"cluster":6,"command":0,"payload_hex":"","sequence":5},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 2).await,
        [
            (buttons[1]["id"].clone(), json!("2_single")),
            (buttons[0]["id"].clone(), json!("1_long")),
        ]
    );
}

#[tokio::test]
async fn slacky_multistate_values_are_numbered_presses() {
    let (w, _simulation, attributes) = device(
        "Slacky-DIY:TS0042-z-SlD",
        &["--extra-clusters", "0012", "--extra-endpoints", "2"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let buttons = ["button_1", "button_2"].map(|key| component(&resource, key));
    assert!(actions(&buttons[1]).contains(&json!("quintuple")));
    // The presses replace the endpoints' standard Multistate Input readings.
    assert!(
        !resource["components"].as_array().unwrap().iter().any(|c| {
            c["capabilities"].as_array().unwrap().iter().any(|v| {
                v["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("zeesm.zcl.multistate_input"))
            })
        }),
        "{resource}"
    );
    let mut socket = subscribed(&w, &resource).await;
    let value = |endpoint: u8, value: u16| json!({"endpoint":endpoint,"cluster":0x0012,"attribute":0x0055,"value":value});
    // 300 means no press is pending and raises no event.
    write(
        &attributes,
        json!([value(2, 2), value(1, 300), value(1, 5), value(2, 255)]),
    );
    assert_eq!(
        presses(&mut socket, 3).await,
        [
            (buttons[1]["id"].clone(), json!("double")),
            (buttons[0]["id"].clone(), json!("quintuple")),
            (buttons[1]["id"].clone(), json!("release")),
        ]
    );
}

#[tokio::test]
async fn sonoff_konke_lidl_and_bticino_presses_are_named() {
    // SONOFF SNZB-01: Toggle, On and Off are a single, double and long press.
    let (w, _simulation, attributes) = device("eWeLink:WB01", &["--output-clusters", "0006"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let button = component(&resource, "button");
    assert_eq!(
        actions(&button),
        [json!("double"), json!("long"), json!("single")]
    );
    assert!(!has_capability(&resource, "zeesm.switch"), "{resource}");
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":6,"command":2,"payload_hex":""},
            {"endpoint":1,"cluster":6,"command":1,"payload_hex":"","sequence":5},
            // A manufacturer-specific frame is no press.
            {"endpoint":1,"cluster":6,"command":0,"payload_hex":"","sequence":6,"manufacturer":0x1234},
            {"endpoint":1,"cluster":6,"command":0,"payload_hex":"","sequence":7},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 3).await,
        [
            (button["id"].clone(), json!("single")),
            (button["id"].clone(), json!("double")),
            (button["id"].clone(), json!("long")),
        ]
    );
    drop(w);

    // Konke KK-TQ-J01W: scene recalls 241-244 are its four keys; scene 7 is no press.
    let (w, _simulation, attributes) =
        device("Konke:3AFE241000040002", &["--output-clusters", "0005"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let button = component(&resource, "button");
    assert_eq!(
        actions(&button),
        [
            json!("circle"),
            json!("hexagon"),
            json!("square"),
            json!("triangle")
        ]
    );
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":5,"command":5,"payload_hex":"0000f1"},
            {"endpoint":1,"cluster":5,"command":5,"payload_hex":"000007","sequence":5},
            {"endpoint":1,"cluster":5,"command":5,"payload_hex":"0000f4","sequence":6},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 2).await,
        [
            (button["id"].clone(), json!("hexagon")),
            (button["id"].clone(), json!("circle")),
        ]
    );
    drop(w);

    // Lidl FB20-002: Tuya's 0xFD is On and Off stays off.
    let (w, _simulation, attributes) = device(
        "_TYZB01_bngwdjsr:TS1001",
        &["--output-clusters", "0006,0008"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let button = component(&resource, "button");
    assert_eq!(actions(&button), [json!("off"), json!("on")]);
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":6,"command":0xfd,"payload_hex":"00"},
            {"endpoint":1,"cluster":6,"command":0,"payload_hex":"","sequence":5},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 2).await,
        [
            (button["id"].clone(), json!("on")),
            (button["id"].clone(), json!("off")),
        ]
    );
    drop(w);

    // BTicino K4003C: Binary Input present value 1 is off, 0 on; its relay stays a switch.
    let (w, _simulation, attributes) = device(
        "Legrand: Light switch with neutral",
        &["--extra-clusters", "000f"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let button = component(&resource, "button");
    assert_eq!(actions(&button), [json!("off"), json!("on")]);
    assert!(has_capability(&resource, "zeesm.switch"), "{resource}");
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([{"endpoint":1,"cluster":0x000f,"attribute":0x0055,"value":true}]),
    );
    assert_eq!(
        presses(&mut socket, 1).await,
        [(button["id"].clone(), json!("off"))]
    );
    write(
        &attributes,
        json!([{"endpoint":1,"cluster":0x000f,"attribute":0x0055,"value":false}]),
    );
    assert_eq!(
        presses(&mut socket, 1).await,
        [(button["id"].clone(), json!("on"))]
    );
}

/// ORVIBO MixSwitch T20S3Z (orvibo.ts `orvibo_raw_2`): raw frames of cluster 0x0017 name the
/// button at frame offset 3 and the press at 5; a button the switch does not have and a press
/// code upstream does not name are no press.
#[tokio::test]
async fn orvibo_raw_frames_are_named_presses() {
    let (w, _simulation, attributes) = device(
        "ORVIBO:cef8701bb8664a67a83033c071ef05f2",
        &["--output-clusters", "0017"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let buttons = component(&resource, "buttons");
    let offered = actions(&buttons);
    assert_eq!(offered.len(), 9, "{buttons}");
    assert!(offered.contains(&json!("button_3_release")), "{buttons}");
    assert!(!offered.contains(&json!("button_4_click")), "{buttons}");
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0x0017,"command":8,"payload_hex":"010002"},
            {"endpoint":1,"cluster":0x0017,"command":8,"payload_hex":"050000","sequence":5},
            {"endpoint":1,"cluster":0x0017,"command":8,"payload_hex":"010001","sequence":6},
            {"endpoint":1,"cluster":0x0017,"command":8,"payload_hex":"030003","sequence":7},
            {"endpoint":1,"cluster":0x0017,"command":8,"payload_hex":"020000","sequence":8},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 3).await,
        [
            (buttons["id"].clone(), json!("button_1_hold")),
            (buttons["id"].clone(), json!("button_3_release")),
            (buttons["id"].clone(), json!("button_2_click")),
        ]
    );
}

#[tokio::test]
async fn attribute_value_presses_carry_their_upstream_names() {
    // STREDA SN3-1TB5K: Multistate Input values of the rockers on endpoints 4 and 5 and of the
    // doorbell button on 8. Each report waits for the previous press, so an unlisted value
    // shows as the absence of an event before the next press.
    let (w, _simulation, attributes) = device(
        "STREDA:SN3-1TB5K-03/PW",
        &["--extra-endpoints", "4,5,8", "--extra-clusters", "0012"],
    )
    .await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let rockers =
        ["ep4.buttons", "ep5.buttons", "ep8.buttons"].map(|key| component(&resource, key));
    assert_eq!(actions(&rockers[2]).len(), 4);
    let mut socket = subscribed(&w, &resource).await;
    for (endpoint, value, expected) in [
        (4, 1, Some((0, "single_up_button_1"))),
        (5, 14, Some((1, "hold_down_button_2"))),
        (8, 2, Some((2, "double_doorbell_button"))),
        (4, 7, None),
        (4, 13, Some((0, "release_down_button_1"))),
    ] {
        write(
            &attributes,
            json!([{"endpoint":endpoint,"cluster":0x0012,"attribute":0x0055,"value":value}]),
        );
        if let Some((index, action)) = expected {
            assert_eq!(
                presses(&mut socket, 1).await,
                [(rockers[index]["id"].clone(), json!(action))]
            );
        }
    }
    drop(socket);
    drop(w);

    // Sinopé SW2500ZB: its manufacturer cluster's action report, half and press.
    let (w, _simulation, attributes) =
        device("zeesm emulator:SW2500ZB", &["--extra-clusters", "ff01"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let rocker = component(&resource, "rocker");
    let mut socket = subscribed(&w, &resource).await;
    for (value, action) in [(2, "up_single"), (19, "down_hold")] {
        write(
            &attributes,
            json!([{"endpoint":1,"cluster":0xff01,"attribute":0x0054,"value":value}]),
        );
        assert_eq!(
            presses(&mut socket, 1).await,
            [(rocker["id"].clone(), json!(action))]
        );
    }
}

#[tokio::test]
async fn vendor_command_presses_carry_their_upstream_names() {
    // Heiman scene switch: 0xFC80 commands with Heiman's code; another code is no press.
    let (w, _simulation, attributes) =
        device("HEIMAN:SceneSwitch-EM-3.0", &["--output-clusters", "fc80"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let scenes = component(&resource, "scenes");
    // The capability lists the actions in name order.
    assert_eq!(
        actions(&scenes),
        [
            json!("at_home"),
            json!("cinema"),
            json!("go_out"),
            json!("repast"),
            json!("sleep")
        ]
    );
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0xfc80,"command":0xf2,"payload_hex":"","sequence":1,"manufacturer":0x120b},
            {"endpoint":1,"cluster":0xfc80,"command":0xf0,"payload_hex":"","sequence":2,"manufacturer":0x1234},
            {"endpoint":1,"cluster":0xfc80,"command":0xf4,"payload_hex":"","sequence":3,"manufacturer":0x120b},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 2).await,
        [
            (scenes["id"].clone(), json!("sleep")),
            (scenes["id"].clone(), json!("repast")),
        ]
    );
    drop(socket);
    drop(w);

    // Legrand pocket remote: Scenes recalls of groups 0xFFED-0xFFEA are buttons 1-4.
    let (w, _simulation, attributes) =
        device("Legrand: Pocket remote", &["--output-clusters", "0005"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let remote = component(&resource, "scenes");
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":5,"command":5,"payload_hex":"ebff01","sequence":1},
            {"endpoint":1,"cluster":5,"command":5,"payload_hex":"010001","sequence":2},
            {"endpoint":1,"cluster":5,"command":5,"payload_hex":"edff01","sequence":3},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 2).await,
        [
            (remote["id"].clone(), json!("button_3")),
            (remote["id"].clone(), json!("button_1")),
        ]
    );
    drop(socket);
    drop(w);

    // TERNCY: a raw 0xFCCC frame with command 0 counts its clicks in the second payload byte;
    // a motion frame (command 4) is no press.
    let (w, _simulation, attributes) =
        device("TERNCY:TERNCY-LS01", &["--output-clusters", "fccc"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let button = component(&resource, "button");
    let mut socket = subscribed(&w, &resource).await;
    write(
        &attributes,
        json!([
            {"endpoint":1,"cluster":0xfccc,"command":0,"payload_hex":"0802","sequence":1,"manufacturer":0x1228},
            {"endpoint":1,"cluster":0xfccc,"command":4,"payload_hex":"a70007","sequence":2,"manufacturer":0x1228},
            {"endpoint":1,"cluster":0xfccc,"command":0,"payload_hex":"0201","sequence":3,"manufacturer":0x1228},
        ]),
    );
    assert_eq!(
        presses(&mut socket, 2).await,
        [
            (button["id"].clone(), json!("double")),
            (button["id"].clone(), json!("single")),
        ]
    );
}
