//! Host-stack protocol behavior against the RCP emulator: network key updates (also across a
//! restart), APS fragmentation both ways, end-device timeouts, address and PAN identifier
//! conflicts, route discovery, broadcast relaying and two host-stack networks at once.
use super::management_tests::{joined, light, switched};
use super::*;

/// Wait until `check` holds for the host stack's state file.
async fn state_until(w: &World, what: &str, check: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..1200 {
        if let Ok(bytes) = std::fs::read(w.state_path())
            && let Ok(state) = serde_json::from_slice::<Value>(&bytes)
            && check(&state)
        {
            return state;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("host stack state never showed {what}: {}", w.state());
}
/// Wait until `check` holds for emulated device `index`'s persisted state.
async fn peer_until(w: &World, index: usize, what: &str, check: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..1200 {
        let path = w.directory.path().join(format!("peers/peer-{index}.json"));
        if let Ok(bytes) = std::fs::read(path)
            && let Ok(peer) = serde_json::from_slice::<Value>(&bytes)
            && check(&peer)
        {
            return peer;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "emulated device {index} never showed {what}: {}",
        w.peer(index)
    );
}
/// The state file's record of the device with this IEEE address.
fn device_record(state: &Value, ieee: &str) -> Value {
    state["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["ieee"] == ieee)
        .cloned()
        .unwrap_or_else(|| panic!("{ieee} not in the host stack state: {state}"))
}
/// The emulated device whose persisted IEEE address (hex without prefix) is `ieee`.
fn peer_index(w: &World, ieee: &str, count: usize) -> usize {
    let plain = ieee.trim_start_matches("0x");
    (0..count)
        .find(|i| w.peer(*i)["ieee"] == plain)
        .unwrap_or_else(|| panic!("no emulated device {ieee}"))
}
fn sensor(devices: &[Value]) -> Value {
    devices
        .iter()
        .find(|d| d["model"] == "RCP sensor")
        .expect("sensor interviewed")
        .clone()
}
/// Start the emulator's scripted event `name` (it plays once every device joined).
fn cue(w: &World, name: &str) {
    std::fs::write(w.directory.path().join("peers").join(name), b"").unwrap();
}
/// Daemon log lines whose message contains `text`.
async fn logged(w: &World, text: &str) -> Vec<Value> {
    let mut found = vec![];
    let mut after = "0".to_owned();
    for _ in 0..16 {
        let page = w.get(&format!("logs?after={after}&limit=250")).await;
        found.extend(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|i| i["message"].as_str().is_some_and(|m| m.contains(text)))
                .cloned(),
        );
        if page["more"] != true {
            return found;
        }
        after = page["next_after"].as_str().unwrap().to_owned();
    }
    found
}

#[tokio::test]
async fn host_stack_rotates_its_network_key_and_its_devices_continue_on_the_new_key() {
    let w = World::start("light,sensor").await;
    let devices = joined(&w, 2).await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(
        network["capabilities"]["network_key_rotation"], true,
        "{network}"
    );
    let actions = w
        .get(&format!("actions?target_kind=network&target_id={NETWORK}"))
        .await;
    assert!(
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "network.key.rotate"),
        "{actions}"
    );
    let before = w.state();
    assert_eq!(before["key_sequence"], 0);
    let op = w
        .execute_within("network", NETWORK, "network.key.rotate", json!({}), 60_000)
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let rotated = chrono::Utc::now();
    let result = &op["result"];
    assert_eq!(result["key_sequence"], 1, "{op}");
    assert_eq!(result["previous_key_sequence"], 0);
    assert_eq!(result["devices"], 2);
    assert_eq!(result["distribution"], "unicast");
    assert_eq!(result["switch_broadcasts"], 3);
    assert_eq!(result["source"], "zhs");
    // The new key is durable network state and never part of the operation record.
    let state = w.state();
    let key = state["network_key"].as_str().unwrap().to_owned();
    assert_ne!(state["network_key"], before["network_key"]);
    assert_eq!(state["key_sequence"], 1);
    assert!(state.get("key_update").is_none(), "{state}");
    let operations = w.get("operations").await.to_string().to_lowercase();
    assert!(!operations.contains(&key));
    // Both devices hold the new key as their active one: the light heard the Switch-Key
    // broadcast, the sleeping sensor fetched its copy when it polled.
    for index in [0, 1] {
        let peer = peer_until(&w, index, "the new key", |p| p["net"]["key_seq"] == 1).await;
        assert_eq!(peer["net"]["nwk_key"], key.as_str(), "{peer}");
    }
    // They keep working: the light is switched and the sensor reports, now counting its
    // frames from zero under the new key.
    switched(&w, &light(&devices), true).await;
    w.reported_after(&sensor(&devices), "temperature", rotated)
        .await;
    // Another update waits until both devices were heard under the new key.
    state_until(&w, "the previous key dropped", |s| {
        s.get("previous_key").is_none()
    })
    .await;
    let again = w
        .execute_within(
            "network",
            NETWORK,
            "network.key.rotate",
            json!({"broadcast":true}),
            60_000,
        )
        .await;
    assert_eq!(again["status"], "succeeded", "{again}");
    assert_eq!(again["result"]["key_sequence"], 2);
    assert_eq!(again["result"]["distribution"], "broadcast");
    for index in [0, 1] {
        peer_until(&w, index, "the broadcast key", |p| p["net"]["key_seq"] == 2).await;
    }
    switched(&w, &light(&devices), false).await;
}

#[tokio::test]
async fn host_stack_completes_a_network_key_update_interrupted_by_a_crash() {
    let mut w = World::start("light,sensor").await;
    let devices = joined(&w, 2).await;
    let before = w.state()["network_key"].clone();
    // The update is recorded before the key leaves the host; the daemon then dies.
    w.admit("network", NETWORK, "network.key.rotate", json!({}), 60_000)
        .await;
    let recorded = state_until(&w, "the recorded update", |s| s.get("key_update").is_some()).await;
    assert_eq!(recorded["key_update"]["sequence"], 1);
    assert_eq!(recorded["key_update"]["switching"], false);
    assert_eq!(recorded["running"], true);
    w.daemon.take();
    // A restart finds the update and completes it once the network runs again.
    w.restart("stopped").await;
    management_tests::lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
    let state = state_until(&w, "the completed update", |s| {
        s["key_sequence"] == 1 && s.get("key_update").is_none()
    })
    .await;
    assert_ne!(state["network_key"], before);
    assert_eq!(
        state["network_key"], recorded["key_update"]["key"],
        "the key recorded before the crash"
    );
    let resumed = chrono::Utc::now();
    for index in [0, 1] {
        let peer = peer_until(&w, index, "the new key", |p| p["net"]["key_seq"] == 1).await;
        assert_eq!(peer["net"]["nwk_key"], state["network_key"]);
    }
    w.devices(2).await;
    switched(&w, &light(&devices), true).await;
    w.reported_after(&sensor(&devices), "temperature", resumed)
        .await;
    // The crash left the state marked as written by a running engine; the restart says so.
    assert!(
        !logged(&w, "stopped without writing its state")
            .await
            .is_empty(),
        "the abrupt stop is reported"
    );
}

#[tokio::test]
async fn host_stack_sends_and_receives_fragmented_aps_frames() {
    let w = World::start_with("light", &["--analog-value"]).await;
    let devices = joined(&w, 1).await;
    let light = light(&devices);
    let component = light["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"].as_array().unwrap().iter().any(|v| {
                v["id"]
                    .as_str()
                    .is_some_and(|id| id.contains("analog_value"))
            })
        })
        .unwrap_or_else(|| panic!("no Analog Value component: {light}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // 200 characters: the Write Attributes request (207 bytes) and the Read Attributes
    // response (208 bytes) each take three fragments.
    let text: String = (0..200)
        .map(|i| char::from(b'a' + (i % 26) as u8))
        .collect();
    let written = w
        .execute_within(
            "component",
            &component,
            "zcl.write",
            json!({"attribute":"description","value":text}),
            30_000,
        )
        .await;
    assert_eq!(written["status"], "succeeded", "{written}");
    assert_eq!(w.peer(0)["description"], text.as_str());
    let read = w
        .execute_within(
            "component",
            &component,
            "zcl.read",
            json!({"attributes":["description"]}),
            30_000,
        )
        .await;
    assert_eq!(read["status"], "succeeded", "{read}");
    assert!(read["result"].to_string().contains(&text), "{read}");
    // Ordinary frames still go in one.
    switched(&w, &light, true).await;
}

#[tokio::test]
async fn host_stack_ages_out_a_silent_child_and_takes_it_back_when_it_rejoins() {
    // The sensor asks for a 10-second timeout; at its cue it goes silent for 20 seconds.
    let w = World::start_with(
        "sensor",
        &[
            "--timeout-request",
            "0",
            "--cues",
            "--sensor-outage-ms",
            "20000",
        ],
    )
    .await;
    let devices = joined(&w, 1).await;
    let ieee = devices[0]["external_ids"]["ieee"]
        .as_str()
        .unwrap()
        .to_owned();
    let state = state_until(&w, "the negotiated timeout", |s| {
        device_record(s, &ieee)["timeout"] == 0
    })
    .await;
    assert_eq!(device_record(&state, &ieee)["child"], true);
    cue(&w, "sensor-outage");
    // Silent for its whole timeout, it is no longer the coordinator's child.
    let state = state_until(&w, "the aged-out child", |s| {
        device_record(s, &ieee)["child"] == false
    })
    .await;
    assert!(device_record(&state, &ieee).get("timeout").is_none());
    assert!(
        !logged(&w, "no longer the coordinator's child")
            .await
            .is_empty(),
        "aging is reported"
    );
    // When it polls again it is told to rejoin, rejoins, asks for its timeout again and
    // reports.
    state_until(&w, "the rejoined child", |s| {
        let record = device_record(s, &ieee);
        record["child"] == true && record["timeout"] == 0
    })
    .await;
    w.reported_after(&devices[0], "temperature", chrono::Utc::now())
        .await;
}

#[tokio::test]
async fn host_stack_resolves_an_address_conflict_between_a_router_and_its_sleeping_child() {
    let w = World::start_with("light,sensor", &["--cues"]).await;
    let devices = joined(&w, 2).await;
    let light_device = light(&devices);
    let sensor_device = sensor(&devices);
    let light_ieee = light_device["external_ids"]["ieee"]
        .as_str()
        .unwrap()
        .to_owned();
    let sensor_ieee = sensor_device["external_ids"]["ieee"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = w.state();
    let taken = device_record(&before, &sensor_ieee)["short"].clone();
    let light_before = device_record(&before, &light_ieee)["short"].clone();
    let light_index = peer_index(&w, &light_ieee, 2);
    let sensor_index = peer_index(&w, &sensor_ieee, 2);
    // Once both were interviewed, the light takes the sensor's address.
    cue(&w, "address-conflict");
    // The coordinator announces the conflict: the light picks another address, the sensor
    // gets one from its parent at its next poll; both announce theirs. The state written when
    // the sensor gets its new address still holds the light's old one, before the light's
    // announcements are recorded, so the light's address must differ from both.
    let state = state_until(&w, "both devices readdressed", |s| {
        let light = device_record(s, &light_ieee)["short"].clone();
        let sensor = device_record(s, &sensor_ieee)["short"].clone();
        light != taken && light != light_before && sensor != taken && light != sensor
    })
    .await;
    let light_short = device_record(&state, &light_ieee)["short"].clone();
    let sensor_short = device_record(&state, &sensor_ieee)["short"].clone();
    peer_until(&w, light_index, "the light's new address", |p| {
        p["net"]["short"] == light_short
    })
    .await;
    peer_until(&w, sensor_index, "the sensor's new address", |p| {
        p["net"]["short"] == sensor_short
    })
    .await;
    assert!(
        !logged(&w, "two devices used one network address")
            .await
            .is_empty(),
        "the conflict is reported"
    );
    let resolved = chrono::Utc::now();
    switched(&w, &light_device, true).await;
    w.reported_after(&sensor_device, "temperature", resolved)
        .await;
}

#[tokio::test]
async fn host_stack_moves_to_another_pan_identifier_when_another_network_uses_its_own() {
    let mut w = World::start_with("light,sensor", &["--cues"]).await;
    let devices = joined(&w, 2).await;
    // Once both were interviewed, a beacon of another network with PAN ID 4242 is heard.
    cue(&w, "foreign-pan");
    let state = state_until(&w, "a new PAN identifier", |s| {
        s["pan_id"] != 4242 && s.get("pan_change").is_none()
    })
    .await;
    let pan = state["pan_id"].clone();
    assert_eq!(state["update_id"], 1);
    let moved = chrono::Utc::now();
    // The devices followed: the light heard the network update, the sleeping sensor fetched
    // its copy at its poll.
    for index in [0, 1] {
        peer_until(&w, index, "the new PAN identifier", |p| {
            p["net"]["pan"] == pan
        })
        .await;
    }
    // The gateway's record of the network follows, so a restart recognizes it.
    for _ in 0..200 {
        if w.get(&format!("networks/{NETWORK}")).await["coordinator_identity"]["pan_id"] == pan {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        w.get(&format!("networks/{NETWORK}")).await["coordinator_identity"]["pan_id"],
        pan
    );
    switched(&w, &light(&devices), true).await;
    w.reported_after(&sensor(&devices), "temperature", moved)
        .await;
    w.restart("stopped").await;
    management_tests::lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
    w.devices(2).await;
    switched(&w, &light(&devices), false).await;
    assert_eq!(w.state()["pan_id"], pan);
}

#[tokio::test]
async fn host_stack_discovers_a_route_to_a_device_beyond_range_after_a_restart() {
    let mut w = World::start("light,remote").await;
    for (action, arguments) in [
        ("network.create", json!({"channel":15})),
        ("network.start", json!({})),
    ] {
        let op = w.execute("network", NETWORK, action, arguments).await;
        assert_eq!(op["status"], "succeeded", "{action}: {op}");
    }
    w.wait_state("ready").await;
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let light = w.devices(1).await[0].clone();
    let through = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60,"via":light["id"]}),
        )
        .await;
    assert_eq!(through["status"], "succeeded", "{through}");
    let devices = w.devices(2).await;
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    let remote = devices
        .iter()
        .find(|d| d["model"] == "RCP remote light")
        .unwrap()
        .clone();
    let remote_index = peer_index(&w, remote["external_ids"]["ieee"].as_str().unwrap(), 2);
    assert_eq!(w.peer(remote_index)["route_replies"], 0);
    // After a restart the coordinator knows no way to the remote light: it discovers one,
    // the light passes the route request on and the remote light answers through it.
    w.restart("stopped").await;
    management_tests::lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
    w.devices(2).await;
    switched(&w, &remote, true).await;
    let peer = peer_until(&w, remote_index, "an answered route request", |p| {
        p["route_replies"].as_u64().is_some_and(|n| n >= 1)
    })
    .await;
    let light_index = peer_index(&w, light["external_ids"]["ieee"].as_str().unwrap(), 2);
    assert_eq!(
        peer["net"]["parent"],
        w.peer(light_index)["net"]["short"],
        "the remote light is still the light's child"
    );
    switched(&w, &remote, false).await;
}

#[tokio::test]
async fn host_stack_relays_a_routers_broadcast_to_routers_that_only_hear_the_coordinator() {
    // Devices in the coordinator's range do not hear each other: one light hears the other's
    // announcement only when the coordinator relays it.
    let w = World::start_with("light,light", &["--cues"]).await;
    let devices = joined(&w, 2).await;
    // The emulator's first light announces itself again at its cue, as after a power cycle.
    let first_ieee = w.peer(0)["ieee"].as_str().unwrap().to_owned();
    let first = devices
        .iter()
        .find(|d| {
            d["external_ids"]["ieee"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x")
                == first_ieee
        })
        .expect("the first light joined")
        .clone();
    let before = w.peer(1)["announcements_heard"].as_u64().unwrap();
    cue(&w, "announce");
    let peer = peer_until(&w, 1, "the relayed announcement", |p| {
        p["announcements_heard"].as_u64().unwrap() > before
    })
    .await;
    // Heard once: the coordinator relays it once, and a repetition of that relay is the same
    // frame, which the light drops.
    assert_eq!(peer["announcements_heard"], before + 1, "{peer}");
    assert_eq!(
        peer["announcements"].as_array().unwrap().last().unwrap(),
        &json!(first_ieee),
        "{peer}"
    );
    switched(&w, &first, true).await;
}

/// A second RCP emulator for another network on the same daemon.
struct Radio {
    _process: Process,
    port: u16,
}
async fn second_radio(w: &World, devices: &str) -> Radio {
    let state = w.directory.path().join("peers-b");
    std::fs::create_dir_all(&state).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-rcp-emulator"));
    command
        .args([
            "--devices",
            devices,
            "--seed",
            "11",
            "--hwaddr",
            "00:12:4b:00:00:00:00:02",
            "--report-interval-ms",
            "1000",
            "--state-dir",
        ])
        .arg(&state)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (child, port) = ports::listen(&mut command, "zeesm-rcp-emulator").await;
    Radio {
        _process: Process(child),
        port,
    }
}

#[tokio::test]
async fn two_host_stack_networks_run_side_by_side_on_their_own_radios() {
    const SECOND: &str = "0c9b2f3e-6a51-4d7c-8e2a-5f1d3b7a9c40";
    let mut w = World::start("light").await;
    let radio = second_radio(&w, "light,sensor").await;
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!(
            "{config}[[networks]]\nid=\"{SECOND}\"\nname=\"Second host stack\"\nbackend=\"zhs\"\ntransport=\"tcp:127.0.0.1:{}\"\nmode=\"attach\"\nautostart=false\n",
            radio.port
        ),
    )
    .unwrap();
    w.restart("stopped").await;
    for (network, channel, pan) in [(NETWORK, 15, 4242), (SECOND, 20, 4343)] {
        for (action, arguments) in [
            ("network.create", json!({"channel":channel,"pan_id":pan})),
            ("network.start", json!({})),
            ("network.permit_join", json!({"seconds":120})),
        ] {
            let op = w.execute("network", network, action, arguments).await;
            assert_eq!(op["status"], "succeeded", "{network} {action}: {op}");
        }
    }
    let devices = w.devices(3).await;
    let network_of = |d: &Value| d["network_id"].as_str().unwrap().to_owned();
    let first = devices
        .iter()
        .find(|d| network_of(d) == NETWORK)
        .expect("a device on the first network")
        .clone();
    let second: Vec<Value> = devices
        .iter()
        .filter(|d| network_of(d) == SECOND)
        .cloned()
        .collect();
    assert_eq!(second.len(), 2);
    // Each network has its own private state: identity, key and devices.
    let state_of = |id: &str| -> Value {
        serde_json::from_slice(
            &std::fs::read(w.directory.path().join(format!("data/zhs/{id}.json"))).unwrap(),
        )
        .unwrap()
    };
    let (a, b) = (state_of(NETWORK), state_of(SECOND));
    assert_eq!(
        (a["pan_id"].clone(), b["pan_id"].clone()),
        (json!(4242), json!(4343))
    );
    assert_eq!(
        (a["channel"].clone(), b["channel"].clone()),
        (json!(15), json!(20))
    );
    assert_ne!(a["network_key"], b["network_key"]);
    assert_ne!(a["ieee"], b["ieee"]);
    assert_eq!(a["devices"].as_array().unwrap().len(), 1);
    assert_eq!(b["devices"].as_array().unwrap().len(), 2);
    // Both are controlled at once.
    let second_light = light(&second);
    tokio::join!(
        switched(&w, &first, true),
        switched(&w, &second_light, true)
    );
    // Losing the first radio takes only the first network down.
    let lost = chrono::Utc::now();
    w.radio.take();
    for _ in 0..400 {
        if w.get(&format!("networks/{NETWORK}")).await["state"] != "ready" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_ne!(
        w.get(&format!("networks/{NETWORK}")).await["state"],
        "ready"
    );
    assert_eq!(w.get(&format!("networks/{SECOND}")).await["state"], "ready");
    switched(&w, &second_light, false).await;
    w.reported_after(&sensor(&second), "temperature", lost)
        .await;
}
