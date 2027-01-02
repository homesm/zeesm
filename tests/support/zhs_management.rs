//! Host-stack network management against the RCP emulator: channel change, energy scan,
//! coordinator checkpoints, snapshots, export, restore, moving to another radio
//! co-processor, removal and incoming frame-counter freshness.
use super::*;

/// The component of `device` that switches it.
pub(super) fn switch(device: &Value) -> String {
    device["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == "zeesm.switch")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}
/// Create the network on channel 15, start it and let `count` devices join.
pub(super) async fn joined(w: &World, count: usize) -> Vec<Value> {
    for (action, arguments) in [
        ("network.create", json!({"channel":15,"pan_id":4242})),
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
            json!({"seconds":120}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let devices = w.devices(count).await;
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");
    devices
}
pub(super) fn light(devices: &[Value]) -> Value {
    devices
        .iter()
        .find(|d| d["model"] == "RCP light")
        .expect("light interviewed")
        .clone()
}
pub(super) async fn switched(w: &World, device: &Value, on: bool) {
    let op = w
        .execute("component", &switch(device), "switch.set", json!({"on":on}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    w.reading(device, "on", json!(on)).await;
}
pub(super) async fn lifecycle(w: &World, action: &str) -> Value {
    let op = w.execute("network", NETWORK, action, json!({})).await;
    assert_eq!(op["status"], "succeeded", "{action}: {op}");
    op
}
/// The private checkpoint the gateway keeps for the network: its metadata and its record.
fn checkpoint(w: &World) -> (Value, Value) {
    let db = rusqlite::Connection::open(w.directory.path().join("data/zeesm.sqlite")).unwrap();
    let (metadata, body): (String, Vec<u8>) = db
        .query_row(
            "SELECT metadata, body FROM coordinator_checkpoints WHERE network=?1 AND slot=0",
            [NETWORK],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    (
        serde_json::from_str(&metadata).unwrap(),
        serde_json::from_slice(&body).unwrap(),
    )
}
/// Wait until `field` of an emulated device's persisted state is set.
pub(super) async fn peer_field(w: &World, index: usize, field: &str) -> Value {
    for _ in 0..600 {
        let value = w.peer(index)[field].clone();
        if !value.is_null() {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "emulated device {index} never recorded {field}: {}",
        w.peer(index)
    );
}

/// Reconciliation over the host stack: the light's group membership and its binding to the
/// coordinator are read on the wire and found in place, so nothing is changed.
#[tokio::test]
async fn host_stack_reconciles_a_light_against_its_group_and_binding() {
    let w = World::start_with("light", &[]).await;
    let devices = joined(&w, 1).await;
    let lamp = light(&devices);
    let id = lamp["id"].as_str().unwrap().to_owned();
    let output = switch(&lamp);
    let created = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Hall","zigbee_group_id":31,"members":[output]}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let group = created["result"]["group_id"].as_str().unwrap().to_owned();
    // The light's own persisted state holds the membership.
    let mut groups = Value::Null;
    for _ in 0..200 {
        groups = w.peer(0)["groups"].clone();
        if groups == json!([31]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(groups, json!([31]));
    let bound = w
        .execute(
            "network",
            NETWORK,
            "binding.set",
            json!({"source":output,"cluster":6,"destination":{"kind":"network","id":NETWORK}}),
        )
        .await;
    assert_eq!(bound["status"], "succeeded", "{bound}");
    let binding = bound["result"]["binding_id"].as_str().unwrap().to_owned();
    let checked = w
        .execute("resource", &id, "device.reconcile", json!({}))
        .await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    assert_eq!(checked["result"]["reapplied"], 0, "{checked}");
    assert_eq!(checked["result"]["source"], "zhs", "{checked}");
    for (kind, record) in [("group", &group), ("binding", &binding)] {
        let outcome = checked["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["kind"] == kind && o["id"] == record.as_str())
            .unwrap_or_else(|| panic!("no {kind}: {checked}"));
        assert_eq!(outcome["status"], "confirmed", "{kind}: {checked}");
    }
    // Saving the same members again reads the confirmed member back without adding it.
    let saved = w
        .execute(
            "group",
            &group,
            "group.members.set",
            json!({"members":[output]}),
        )
        .await;
    assert_eq!(saved["status"], "succeeded", "{saved}");
    assert_eq!(w.peer(0)["groups"], json!([31]));
}

#[tokio::test]
async fn host_stack_counts_a_routers_link_status_as_heard_after_a_restart() {
    // After the gateway restarts, the light answers nothing, as a router without readable
    // values or a busy application does; only its link status, every second here, reaches
    // the coordinator, and that alone shows it reachable.
    let mut w = World::start_with(
        "light",
        &["--link-status-ms", "1000", "--mute-lights-after-reconnect"],
    )
    .await;
    let devices = joined(&w, 1).await;
    let id = light(&devices)["id"].as_str().unwrap().to_owned();
    let restarted = chrono::Utc::now();
    w.restart("stopped").await;
    assert_eq!(
        w.get(&format!("resources/{id}")).await["availability"],
        "unavailable"
    );
    // Its interview survives the restart; the refusal names what is missing: a frame from it.
    let refused = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),"target":{"kind":"component","id":switch(&light(&devices))},"action":"switch.set","arguments":{"on":true},"timeout_ms":15000}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 503);
    let refused: Value = refused.json().await.unwrap();
    assert_eq!(refused["code"], "device_unavailable", "{refused}");
    assert_eq!(
        refused["message"],
        "device has not been heard since the gateway or its network started; control waits for a frame from it"
    );
    lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
    let mut resource = Value::Null;
    for _ in 0..400 {
        resource = w.get(&format!("resources/{id}")).await;
        if resource["availability"] == "online" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(resource["availability"], "online", "{resource}");
    let signal = w.get(&format!("resources/{id}/signal")).await;
    let heard = signal["last_heard_at"]
        .as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .expect("last heard time");
    assert!(heard > restarted, "{signal}");
    assert_eq!(signal["lqi"], 200, "{signal}");
    // What made it reachable is not an answer: the light still acknowledges nothing, so a
    // command's delivery stays unconfirmed.
    let unanswered = w
        .execute(
            "component",
            &switch(&light(&devices)),
            "switch.set",
            json!({"on":false}),
        )
        .await;
    assert_eq!(unanswered["status"], "unknown", "{unanswered}");
}

#[tokio::test]
async fn host_stack_moves_its_network_to_another_channel_and_the_devices_follow() {
    let mut w = World::start("light,sensor").await;
    let devices = joined(&w, 2).await;
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(
        network["capabilities"]["channel_management"], true,
        "{network}"
    );
    let light = light(&devices);
    let sensor = devices
        .iter()
        .find(|d| d["model"] != "RCP light")
        .unwrap()
        .clone();
    let op = w
        .execute_current(
            "network",
            NETWORK,
            "network.channel.set",
            json!({"channel":20}),
        )
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    // The coordinator now hears only channel 20.
    let moved = chrono::Utc::now();
    let result = &op["result"];
    assert_eq!(result["previous_channel"], 15, "{op}");
    assert_eq!(result["channel"], 20);
    assert_eq!(result["nwk_update_id"], 1);
    assert_eq!(result["broadcasts"], 5);
    assert_eq!(result["verified"], true);
    assert_eq!(result["source"], "zhs");
    // The move is durable network state: channel and update ID, no intent left behind.
    let state = w.state();
    assert_eq!(state["channel"], 20, "{state}");
    assert_eq!(state["update_id"], 1);
    assert!(state.get("channel_change").is_none(), "{state}");
    assert_eq!(w.get(&format!("networks/{NETWORK}")).await["channel"], 20);
    // Both devices moved: the light heard a broadcast, the sleeping sensor fetched the copy
    // its parent held for it when it polled.
    assert_eq!(w.peer(0)["net"]["channel"], 20, "{}", w.peer(0));
    assert_eq!(w.peer(1)["net"]["channel"], 20, "{}", w.peer(1));
    switched(&w, &light, true).await;
    w.reported_after(&sensor, "temperature", moved).await;

    // A restart keeps the new channel.
    w.restart("stopped").await;
    lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
    w.devices(2).await;
    switched(&w, &light, false).await;
    assert_eq!(w.state()["channel"], 20);
    assert_eq!(w.get(&format!("networks/{NETWORK}")).await["channel"], 20);
}

#[tokio::test]
async fn host_stack_measures_channel_energy_with_its_network_stopped_and_running() {
    // Channel 20 is quiet; the others carry traffic.
    let energy = "11:-40,12:-50,13:-50,14:-50,15:-55,16:-50,17:-50,18:-50,19:-50,20:-93,21:-50,22:-50,23:-50,24:-50,25:-60,26:-45";
    let w = World::start_with("light", &["--energy-dbm", energy]).await;
    let created = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let check = |scan: &Value, current: Value| {
        assert_eq!(scan["status"], "succeeded", "{scan}");
        let result = &scan["result"];
        assert_eq!(result["source"], "zhs", "{result}");
        assert_eq!(result["duration"], 1);
        assert_eq!(result["current_channel"], current);
        let channels = result["channels"].as_array().unwrap();
        assert_eq!(channels.len(), 16, "{result}");
        assert_eq!(channels[9]["channel"], 20);
        assert_eq!(channels[9]["rssi_dbm"], -93);
        assert_eq!(channels[9]["level"], "quiet");
        assert_eq!(channels[0]["rssi_dbm"], -40);
        assert_eq!(channels[0]["level"], "busy");
        assert_eq!(result["recommended_channel"], 20, "{result}");
    };
    // Stopped: an exclusive connection to the radio; the host's network is not touched.
    let before = std::fs::read(w.state_path()).unwrap();
    let scan = w
        .execute(
            "network",
            NETWORK,
            "network.channel.scan",
            json!({"duration":1}),
        )
        .await;
    check(&scan, Value::Null);
    assert_eq!(std::fs::read(w.state_path()).unwrap(), before);

    // Running: the radio leaves the network's channel for the scan and comes back.
    lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":120}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    let light = w.devices(1).await[0].clone();
    let scan = w
        .execute(
            "network",
            NETWORK,
            "network.channel.scan",
            json!({"duration":1}),
        )
        .await;
    check(&scan, json!(15));
    switched(&w, &light, true).await;
    assert_eq!(w.state()["channel"], 15, "a scan never changes the channel");
}

#[tokio::test]
async fn host_stack_checkpoints_exports_and_restores_onto_another_radio_only_when_moved() {
    let mut w = World::start("light,sensor").await;
    let devices = joined(&w, 2).await;
    let light = light(&devices);
    switched(&w, &light, true).await;
    // A live snapshot is kept but never authorizes a restore.
    let live = lifecycle(&w, "network.backup").await;
    assert_eq!(live["result"]["source_state"], "ready", "{live}");
    assert_eq!(live["result"]["restorable"], false);
    let (metadata, record) = checkpoint(&w);
    assert_eq!(metadata["backend"], "zhs");
    assert_eq!(metadata["restorable"], false);
    assert!(record["stack_specific"]["zhs"].is_object(), "{metadata}");

    // Restart and Stop capture the stopped network: its reservation bounds every counter it
    // used, so the checkpoint restores as it is.
    let restarted = lifecycle(&w, "network.restart").await;
    assert_eq!(
        restarted["result"]["checkpoint_refresh"], "saved",
        "{restarted}"
    );
    w.wait_state("ready").await;
    let restarted_policy =
        w.get(&format!("networks/{NETWORK}")).await["capabilities"]["trust_center"].clone();
    let stopped = lifecycle(&w, "network.stop").await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    let before = w.state();
    let (metadata, record) = checkpoint(&w);
    assert_eq!(metadata["restorable"], true, "{metadata}");
    assert_eq!(
        record["network_key"]["frame_counter"], before["counter_reserved"],
        "the checkpoint carries the reservation"
    );
    // The network shows the checkpoint's counters and key sequence, never the key.
    let network = w.get(&format!("networks/{NETWORK}")).await;
    let own_keys = record["devices"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d.get("link_key").is_some())
        .count();
    assert_eq!(
        network["security"],
        json!({"captured_at":metadata["captured_at"],"network_key_sequence":before["key_sequence"],
            "nwk_frame_counter":before["counter_reserved"],"aps_frame_counter":null,
            "hashed_trust_center_link_key":null,"device_link_keys":own_keys}),
        "{network}"
    );
    // The attached session reported the trust-center policy of the default settings.
    assert_eq!(
        restarted_policy,
        json!({"install_codes_required":false,"trust_center_rejoins":"own_link_key_or_pairing_window"}),
        "{restarted_policy}"
    );
    assert!(
        !network
            .to_string()
            .contains(before["network_key"].as_str().unwrap())
    );
    assert_eq!(record["network_key"]["key"], before["network_key"]);
    assert_eq!(
        record["stack_specific"]["zhs"]["aps_next"],
        before["aps_next"]
    );
    assert_eq!(
        record["stack_specific"]["zhs"]["devices"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // The encrypted export carries the host-stack record and claims complete security.
    let key = zeesm::backup_archive::generate_identity();
    let export = w
        .execute(
            "network",
            NETWORK,
            "network.backup.export",
            json!({"recipients":[key.to_public().to_string()]}),
        )
        .await;
    assert_eq!(export["status"], "succeeded", "{export}");
    assert_eq!(export["result"]["security_state_complete"], true);
    let data = w
        .client
        .get(format!(
            "{}/api/v1/artifacts/{}",
            w.url,
            export["operation_id"].as_str().unwrap()
        ))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let bundle = zeesm::backup_bundle::read(data.as_ref(), &key).unwrap();
    assert_eq!(bundle.manifest().source_backend, "zhs");
    assert!(bundle.manifest().security_state_complete);
    let archived = bundle.coordinator().stack_specific.zhs.as_ref().unwrap();
    assert_eq!(archived.devices.len(), 2);

    // The host's state is lost and another radio co-processor is attached: the network can
    // come back from its checkpoint only when the request accepts the move (adopt_radio).
    std::fs::remove_file(w.state_path()).unwrap();
    w.start_radio_with("light,sensor", &["--hwaddr", "00:12:4b:00:00:00:00:02"])
        .await;
    let start = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(start["status"], "failed", "{start}");
    assert_eq!(start["error"]["code"], "blank_radio", "{start}");
    let choice = &start["error"]["details"]["checkpoint"];
    assert_eq!(choice["available"], true, "{start}");
    assert_eq!(choice["confirmation"], "radio_changed", "{start}");
    assert!(!w.state_path().exists(), "nothing restored by itself");
    let refused = w
        .execute("network", NETWORK, "network.recover", json!({}))
        .await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(refused["error"]["code"], "radio_changed");
    assert_eq!(
        refused["error"]["radio_change"],
        json!({"coordinator_ieee":"0x00124b0000000001","radio":"0x00124b0000000002"})
    );
    assert!(!w.state_path().exists());
    let adopt = json!({"adopt_radio":"0x00124b0000000002"});
    let recovered = w
        .execute_current("network", NETWORK, "network.recover", adopt)
        .await;
    assert_eq!(recovered["status"], "succeeded", "{recovered}");
    assert_eq!(recovered["result"]["security_state_verified"], true);
    // The restored record keeps the coordinator address, keys, devices, counters and
    // freshness, and names the radio it moved to.
    let restored = w.state();
    for field in [
        "ieee",
        "network_key",
        "counter_reserved",
        "aps_next",
        "devices",
        "incoming",
        "channel",
        "pan_id",
        "extended_pan_id",
    ] {
        assert_eq!(restored[field], before[field], "{field}");
    }
    assert_eq!(restored["radio"], "0x00124b0000000002");
    let (metadata, _) = checkpoint(&w);
    assert_eq!(
        metadata["restorable"], true,
        "the restored record is stopped"
    );

    // The devices accept the restored coordinator's frames: none reuses a counter they saw.
    lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
    w.devices(2).await;
    switched(&w, &light, false).await;
    assert!(
        w.state()["counter_reserved"].as_u64().unwrap()
            > before["counter_reserved"].as_u64().unwrap()
    );
    assert_eq!(
        w.get(&format!("networks/{NETWORK}")).await["coordinator_identity"]["coordinator_ieee"],
        "0x00124b0000000001"
    );
}

#[tokio::test]
async fn host_stack_moves_a_held_network_to_a_replaced_radio_and_removal_deletes_its_keys() {
    let mut w = World::start("light").await;
    let devices = joined(&w, 1).await;
    let light = light(&devices);
    lifecycle(&w, "network.stop").await;
    let before = w.state();
    // The radio co-processor is replaced; the host still holds the network.
    w.start_radio_with("light", &["--hwaddr", "00:12:4b:00:00:00:00:03"])
        .await;
    let start = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(start["status"], "failed", "{start}");
    assert_eq!(start["error"]["code"], "radio_changed", "{start}");
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["diagnostic"], "identity_mismatch", "{network}");
    assert_eq!(network["state"], "stopped");
    assert_eq!(w.state(), before, "a refused start changes nothing");
    let moved = w
        .execute_current(
            "network",
            NETWORK,
            "network.recover",
            json!({"adopt_radio":"0x00124b0000000003"}),
        )
        .await;
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(moved["result"]["radio_adopted"], "0x00124b0000000003");
    let after = w.state();
    assert_eq!(after["radio"], "0x00124b0000000003");
    for field in [
        "ieee",
        "network_key",
        "counter_reserved",
        "aps_next",
        "devices",
    ] {
        assert_eq!(after[field], before[field], "{field}");
    }
    assert!(w.get(&format!("networks/{NETWORK}")).await["diagnostic"].is_null());
    lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
    w.devices(1).await;
    switched(&w, &light, true).await;
    // Moving to the radio it already runs on is refused.
    lifecycle(&w, "network.stop").await;
    let again = w
        .execute_current(
            "network",
            NETWORK,
            "network.recover",
            json!({"adopt_radio":"0x00124b0000000003"}),
        )
        .await;
    assert_eq!(again["status"], "failed", "{again}");
    assert_eq!(again["error"]["code"], "coordinator_not_blank");
    // Its own radio, whose address is the coordinator address, takes it back without a move:
    // the start neither waits on reconnection nor asks to adopt it.
    w.start_radio("light").await;
    let back = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(back["status"], "succeeded", "{back}");
    w.wait_state("ready").await;
    w.devices(1).await;
    switched(&w, &light, false).await;
    assert_eq!(w.state()["network_key"], before["network_key"]);
    lifecycle(&w, "network.stop").await;

    // Removing the network deletes the host's record with its keys.
    assert!(w.state_path().exists());
    let removed = w
        .execute_current("network", NETWORK, "network.remove", json!({}))
        .await;
    assert_eq!(removed["status"], "succeeded", "{removed}");
    for _ in 0..200 {
        if !w.state_path().exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the host stack's network state remained after removal");
}

/// A network the host stack holds no record of has nothing on its radio co-processor: Start
/// and startup report a blank radio that offers creation at once instead of retrying, and the
/// network is created directly, also after a Stop.
#[tokio::test]
async fn host_stack_network_without_state_reports_a_blank_radio_that_offers_creation() {
    let mut w = World::start("light").await;
    let start = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(start["status"], "failed", "{start}");
    assert_eq!(start["error"]["code"], "blank_radio", "{start}");
    let choices = &start["error"]["details"];
    assert_eq!(choices["create_new"]["available"], true, "{start}");
    assert_eq!(choices["archive"]["available"], true, "{start}");
    assert_eq!(choices["checkpoint"]["available"], false, "{start}");
    assert_eq!(choices["checkpoint"]["reason"], "checkpoint_missing");
    assert_eq!(choices["devices"], 0);
    let n = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(n["state"], "stopped", "{n}");
    assert_eq!(n["desired_state"], "stopped", "{n}");
    assert_eq!(n["diagnostic"], "blank_radio", "{n}");
    assert_eq!(n["blank_radio"], *choices, "{n}");
    assert!(n["reconnect_status"].is_null(), "{n}");
    assert!(!w.state_path().exists(), "nothing was written");
    let stopped = w
        .execute("network", NETWORK, "network.stop", json!({}))
        .await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    // A network that starts with the gateway reports the same at startup and stays stopped.
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config.replace("autostart=false", "autostart=true"),
    )
    .unwrap();
    w.restart("stopped").await;
    let mut n = Value::Null;
    for _ in 0..200 {
        n = w.get(&format!("networks/{NETWORK}")).await;
        if n["diagnostic"] == "blank_radio" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(n["diagnostic"], "blank_radio", "{n}");
    assert_eq!(n["state"], "stopped", "{n}");
    assert_eq!(n["blank_radio"]["create_new"]["available"], true, "{n}");
    // Creation needs no Stop first.
    let created = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let n = w.get(&format!("networks/{NETWORK}")).await;
    assert!(n["blank_radio"].is_null(), "{n}");
    assert!(n["diagnostic"].is_null(), "{n}");
    lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
}

#[tokio::test]
async fn host_stack_never_treats_unreadable_state_as_a_blank_radio() {
    let w = World::start("light").await;
    let created = w
        .execute("network", NETWORK, "network.create", json!({"channel":15}))
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&w.state_path()), 0o600);
        assert_eq!(mode(w.state_path().parent().unwrap()), 0o700);
    }
    let garbage = b"{\"version\":1,\"ieee\":";
    std::fs::write(w.state_path(), garbage).unwrap();
    let start = w
        .execute("network", NETWORK, "network.start", json!({}))
        .await;
    assert_eq!(start["status"], "failed", "{start}");
    assert_eq!(
        start["error"]["code"], "coordinator_inspection_failed",
        "{start}"
    );
    let recover = w
        .execute("network", NETWORK, "network.recover", json!({}))
        .await;
    assert_eq!(recover["status"], "failed", "{recover}");
    assert_eq!(recover["error"]["code"], "coordinator_inspection_failed");
    // The answers stay generic; the network's log says why each inspection failed.
    let logs = w.get(&format!("logs?limit=250&network={NETWORK}")).await;
    let warned = |text: &str| {
        logs["items"].as_array().unwrap().iter().any(|line| {
            line["level"] == "warn"
                && line["message"]
                    .as_str()
                    .is_some_and(|m| m.contains(text) && m.contains("error="))
        })
    };
    assert!(
        warned("coordinator inspection before the start failed"),
        "{logs}"
    );
    assert!(warned("coordinator inspection failed"), "{logs}");
    let snapshot = w
        .execute("network", NETWORK, "network.backup", json!({}))
        .await;
    assert_eq!(snapshot["status"], "failed", "{snapshot}");
    assert_eq!(
        std::fs::read(w.state_path()).unwrap(),
        garbage,
        "nothing rewrote it"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn host_stack_rejects_a_frame_replayed_after_an_orderly_restart() {
    // The light asks the coordinator for its address once and repeats that frame unchanged
    // after the host reconnects.
    let mut w = World::start_with("light", &["--replay-after-reconnect"]).await;
    let devices = joined(&w, 1).await;
    let light = light(&devices);
    assert_eq!(peer_field(&w, 0, "probe").await, "answered");
    // An orderly shutdown writes the frame counters heard since the last write.
    w.shutdown().await;
    let ieee = light["external_ids"]["ieee"].as_str().unwrap();
    let counter = w.state()["incoming"][ieee].clone();
    assert!(counter.is_u64(), "{}", w.state());
    let (metadata, record) = checkpoint(&w);
    assert_eq!(
        metadata["restorable"], true,
        "shutdown saves a stopped checkpoint"
    );
    assert!(
        record["stack_specific"]["zhs"]["devices"][0]["incoming_counter"].is_u64(),
        "{record}"
    );
    w.restart("stopped").await;
    lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
    // The repeated frame carries a counter the coordinator already saw: it is ignored.
    assert_eq!(
        peer_field(&w, 0, "replay").await,
        "rejected",
        "{}",
        w.peer(0)
    );
    switched(&w, &light, true).await;
}
