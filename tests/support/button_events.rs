use super::*;
#[path = "button_stream.rs"]
pub(super) mod stream;

#[test]
fn button_event_level_wire_contract_covers_variants_and_rejects_partial_options() {
    use zeesm::device_events::{ClusterCommand, Mapping, decode};
    let mut profile: zeesm::profiles::Profile =
        toml::from_str(include_str!("../../profiles/standard-level-commands.toml")).unwrap();
    profile.validate().unwrap();
    let mapping: Mapping = profile.events[0].clone();
    let mut command = ClusterCommand {
        ieee: "0x00124b0000000001".into(),
        endpoint: 1,
        cluster: 8,
        command: 0,
        sequence: 255,
        server_to_client: false,
        manufacturer: None,
        payload: vec![],
    };
    for (id, payload, expected) in [
        (
            0,
            vec![128, 5, 0],
            json!({"action":"brightness_move_to_level","level":128,"transition_ms":500,"with_on_off":false}),
        ),
        (
            1,
            vec![1, 255],
            json!({"action":"brightness_move_down","rate":255,"with_on_off":false}),
        ),
        (
            2,
            vec![0, 20, 0xff, 0xff],
            json!({"action":"brightness_step_up","step_size":20,"default_transition":true,"with_on_off":false}),
        ),
        (
            3,
            vec![],
            json!({"action":"brightness_stop","with_on_off":false}),
        ),
        (
            4,
            vec![255, 0, 0],
            json!({"action":"brightness_move_to_level","level":255,"transition_ms":0,"with_on_off":true}),
        ),
        (
            5,
            vec![0, 30],
            json!({"action":"brightness_move_up","rate":30,"with_on_off":true}),
        ),
        (
            6,
            vec![1, 10, 0xfe, 0xff],
            json!({"action":"brightness_step_down","step_size":10,"transition_ms":6553400,"with_on_off":true}),
        ),
        (
            7,
            vec![],
            json!({"action":"brightness_stop","with_on_off":true}),
        ),
    ] {
        command.command = id;
        command.payload = payload;
        assert_eq!(decode(&mapping, &command), Ok(expected.clone()));
        command.payload.push(1);
        assert_eq!(
            decode(&mapping, &command),
            Err(0x80),
            "partial options must not become an action"
        );
        command.payload.push(0);
        let mut options = expected;
        options["options_mask"] = json!(1);
        options["options_override"] = json!(0);
        assert_eq!(decode(&mapping, &command), Ok(options));
        command.payload.push(0);
        assert_eq!(
            decode(&mapping, &command),
            Err(0x80),
            "trailing bytes must not become an action"
        );
    }
    profile.events.clear();
    assert!(profile.validate().is_err());
    profile.events = vec![mapping.clone(), mapping];
    assert!(profile.validate().is_err());
}

#[tokio::test]
async fn button_events_are_distinct_scoped_replayable_and_signal_transport_loss() {
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--button-events", "1000"]).await;
    let resources = w.get("/api/v1/resources").await;
    let remote = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["model"] == "Emulated standard remote")
        .unwrap()
        .clone();
    let other = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] != remote["id"])
        .unwrap();
    let token = w
        .grant("other-reader", &["read"], &[other["id"].as_str().unwrap()])
        .await;
    let button = remote["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cap| cap["id"] == "zeesm.button")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=component&target_id={button}"
        ))
        .await;
    assert!(!actions["items"].as_array().unwrap().iter().any(|a| {
        ["device.read", "reporting.read", "reporting.configure"]
            .contains(&a["action"].as_str().unwrap())
    }));
    let denied = w
        .submit(&request("component", button, "device.read", json!({})))
        .await;
    assert_eq!(denied.status(), 422);
    let mut socket = stream::connect(&w.url, &w.token).await;
    let filter = json!({"kinds":["event"],"resources":[remote["id"]]});
    let at = stream::subscribe(&mut socket, json!({"filter":filter})).await;
    let mut scoped = stream::connect(&w.url, &token).await;
    stream::subscribe(&mut scoped, json!({"filter":{"kinds":["event"]}})).await;
    let events = stream::events(&mut socket, 15).await;
    assert!(
        events
            .windows(2)
            .any(|pair| pair[0]["data"]["parameters"]["action"] == "on"
                && pair[1]["data"]["parameters"]["action"] == "on")
    );
    let mut cursors = std::collections::BTreeSet::new();
    for event in &events {
        assert!(cursors.insert(event["cursor"].to_string()));
        assert_eq!(event["data"]["resource_id"], remote["id"]);
        assert_eq!(event["data"]["endpoint"], 1);
        assert_eq!(event["data"]["zcl_sequence"], 42);
        assert!(
            [
                "on",
                "brightness_move_up",
                "brightness_stop",
                "brightness_step_down"
            ]
            .contains(&event["data"]["parameters"]["action"].as_str().unwrap())
        );
    }
    let mut replay = stream::connect(&w.url, &w.token).await;
    stream::subscribe(&mut replay, json!({"after":at,"filter":filter})).await;
    assert_eq!(stream::events(&mut replay, events.len()).await, events);
    w._emulator.0.kill().unwrap();
    let gap = loop {
        let event = stream::events(&mut socket, 1).await.remove(0);
        if event["data"]["event"] == "gap" {
            break event;
        }
    };
    assert_eq!(
        gap["data"]["parameters"]["reason"],
        "coordinator_disconnected"
    );
    assert!(
        tokio::time::timeout(Wait::from_millis(250), stream::next(&mut scoped))
            .await
            .is_err(),
        "scoped reader received another device's actions or loss event"
    );
    // Events never become observed values in a fresh snapshot.
    let mut snapshot = stream::connect(&w.url, &w.token).await;
    snapshot.send(Message::Text(json!({"jsonrpc":"2.0","id":"state","method":"state.get","params":{"resource_id":remote["id"]}}).to_string().into())).await.unwrap();
    let state = stream::next(&mut snapshot).await;
    assert!(state.get("error").is_none(), "{state}");
    assert!(!state.to_string().contains("brightness_move_up"));
    assert!(!state.to_string().contains("zigbee.command"));
}

#[tokio::test]
async fn ikea_remote_arrows_and_level_buttons_use_ikea_names() {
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
            "--identity",
            "IKEA of Sweden:TRADFRI remote control",
            "--output-clusters",
            "0006,0008",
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
            .unwrap_or_else(|| panic!("no {key}: {resource}"))
            .clone()
    };
    let arrows = component("arrows");
    let level = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"][0]["events"]["action"]["properties"]["action"]["enum"]
                .as_array()
                .is_some_and(|a| a.contains(&json!("brightness_up_click")))
        })
        .unwrap_or_else(|| panic!("no IKEA level names: {resource}"))
        .clone();
    let mut socket = stream::connect(&w.url, &w.token).await;
    stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    // Arrows are manufacturer-specific Scenes commands (IKEA 0x117C): left click, right hold,
    // release after 1.2 s, a stray release, center-hold noise (value 2); then the up button's
    // step-with-on/off and a non-IKEA manufacturer command that must be refused.
    let frame = |command: u8, payload: &str, manufacturer: Option<u16>| json!({"endpoint":1,"cluster":5,"command":command,"payload_hex":payload,"manufacturer":manufacturer});
    std::fs::write(
        &attributes,
        json!([
            frame(7, "01010d00", Some(0x117c)),
            frame(8, "000d", Some(0x117c)),
            frame(9, "b004", Some(0x117c)),
            frame(9, "b004", Some(0x117c)),
            frame(7, "02000000", Some(0x117c)),
            {"endpoint":1,"cluster":8,"command":6,"payload_hex":"002b0500"},
            frame(7, "01010d00", Some(0x1234)),
        ])
        .to_string(),
    )
    .unwrap();
    let events = stream::events(&mut socket, 4).await;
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
            (arrows["id"].clone(), json!("arrow_left_click")),
            (arrows["id"].clone(), json!("arrow_right_hold")),
            (arrows["id"].clone(), json!("arrow_right_release")),
            (level["id"].clone(), json!("brightness_up_click")),
        ]
    );
    assert_eq!(events[2]["data"]["parameters"]["duration_ms"], 1200);
}

#[tokio::test]
async fn styrbar_binds_arrows_and_drops_the_on_that_follows_a_release() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let mut w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &[
            "--identity",
            "IKEA of Sweden:Remote Control N2",
            "--firmware",
            "2.4.11",
            "--output-clusters",
            "0005,0006,0008",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    super::device_setup_tests::enable_setup(&mut w).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let arrows = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "arrows")
        .unwrap_or_else(|| panic!("no arrows: {resource}"))
        .clone();
    // Automatic setup binds the arrow Scenes client to the coordinator.
    let mut bound = false;
    for _ in 0..60 {
        bound = w.get("/api/v1/operations?limit=250").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["action"] == "binding.set" && o["status"] == "succeeded");
        if bound
            && w.get("/api/v1/bindings").await["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["source"] == arrows["id"] && b["cluster"] == 5)
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    assert!(bound, "arrow binding not configured");
    let mut socket = stream::connect(&w.url, &w.token).await;
    stream::subscribe(
        &mut socket,
        json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
    )
    .await;
    let write = |entries: Value| std::fs::write(&attributes, entries.to_string()).unwrap();
    // Hold left, release, then the STYRBAR's trailing On right away: no On event.
    write(json!([
        {"endpoint":1,"cluster":5,"command":8,"payload_hex":"010d","manufacturer":0x117c},
        {"endpoint":1,"cluster":5,"command":9,"payload_hex":"6400","manufacturer":0x117c},
        {"endpoint":1,"cluster":6,"command":1,"payload_hex":""}
    ]));
    tokio::time::sleep(Wait::from_millis(1000)).await;
    // A real On press later is delivered.
    write(json!([{"endpoint":1,"cluster":6,"command":1,"payload_hex":"","sequence":9}]));
    let events = stream::events(&mut socket, 3).await;
    let actions: Vec<_> = events
        .iter()
        .map(|e| e["data"]["parameters"]["action"].clone())
        .collect();
    assert_eq!(
        actions,
        [
            json!("arrow_left_hold"),
            json!("arrow_left_release"),
            json!("on")
        ]
    );
}
