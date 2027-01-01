//! Device scenes and reconciliation over the host stack against the RCP emulator: storing a
//! scene leaves the light as it is, a light that takes no scene values is set and stored
//! with the light change reported, a check ends at the first request a light leaves
//! unanswered, and a light reset to its factory state gets its groups, bindings, scenes and
//! reporting back when it joins again.
use super::management_tests::{joined, lifecycle, light, switch, switched};
use super::*;

const NOT_CHECKED: &str = "not checked: the device did not answer an earlier request";

/// Wait until the emulated device's persisted state satisfies `ready`.
async fn peer_until(w: &World, index: usize, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
    let mut peer = Value::Null;
    for _ in 0..1200 {
        peer = w.peer(index);
        if ready(&peer) {
            return peer;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("emulated device {index} never {what}: {peer}");
}
/// The light in group 31 with scene 3 of that group storing `values`, both confirmed.
async fn group_and_scene(w: &World, output: &str, values: Value) -> (String, Value) {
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
    let stored = w
        .execute(
            "network",
            NETWORK,
            "scene.store",
            json!({"name":"Night","execution":"device","group_id":group,"zigbee_scene_id":3,
                "values":[{"component_id":output,"values":values}]}),
        )
        .await;
    (group, stored)
}
/// The light's scene table as it persists it: group, scene and the extension sets in hex.
fn scenes(peer: &Value) -> Vec<(u64, u64, String)> {
    peer["scenes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            (
                s["group"].as_u64().unwrap(),
                s["scene"].as_u64().unwrap(),
                s["extensions"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}
fn outcome<'a>(op: &'a Value, kind: &str, id: &str) -> &'a Value {
    op["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == kind && o["id"] == id)
        .unwrap_or_else(|| panic!("no {kind} {id}: {op}"))
}

#[tokio::test]
async fn host_stack_stores_a_device_scene_without_changing_the_light() {
    let w = World::start_with("light", &[]).await;
    let devices = joined(&w, 1).await;
    let lamp = light(&devices);
    let output = switch(&lamp);
    switched(&w, &lamp, true).await;
    // A scene that turns the light off is stored while the light stays on.
    let (_, stored) = group_and_scene(&w, &output, json!({"on":false})).await;
    assert_eq!(stored["status"], "succeeded", "{stored}");
    let target = &stored["result"]["members"][0];
    assert_eq!(target["stored_with"], "add_scene", "{stored}");
    assert_eq!(target["light_changed"], false, "{stored}");
    let peer = w.peer(0);
    assert_eq!(peer["on"], true, "{peer}");
    // On/Off extension set: cluster 0x0006, one byte, off.
    assert_eq!(scenes(&peer), [(31, 3, "06000100".to_owned())], "{peer}");
    w.reading(&lamp, "on", json!(true)).await;
    // Recalling it turns the light off.
    let scene = stored["result"]["scene_id"].as_str().unwrap();
    let recalled = w.execute("scene", scene, "scene.recall", json!({})).await;
    assert_eq!(recalled["status"], "succeeded", "{recalled}");
    w.reading(&lamp, "on", json!(false)).await;
    assert_eq!(w.peer(0)["on"], false);
}

#[tokio::test]
async fn host_stack_sets_and_stores_a_scene_on_a_light_that_refuses_add_scene() {
    let w = World::start_with("light", &["--scene-add-unsupported"]).await;
    let devices = joined(&w, 1).await;
    let lamp = light(&devices);
    let output = switch(&lamp);
    switched(&w, &lamp, true).await;
    // The light refuses Add Scene and Enhanced Add Scene: it is set to the scene's values
    // and its state is stored, and the outcome says that the light changed.
    let (_, stored) = group_and_scene(&w, &output, json!({"on":false})).await;
    assert_eq!(stored["status"], "succeeded", "{stored}");
    let target = &stored["result"]["members"][0];
    assert_eq!(target["stored_with"], "store_scene", "{stored}");
    assert_eq!(target["light_changed"], true, "{stored}");
    assert!(
        target["evidence"]
            .as_str()
            .unwrap()
            .contains("refused Add Scene"),
        "{stored}"
    );
    let peer = w.peer(0);
    assert_eq!(peer["on"], false, "{peer}");
    assert_eq!(scenes(&peer), [(31, 3, "06000100".to_owned())], "{peer}");
    w.reading(&lamp, "on", json!(false)).await;
}

#[tokio::test]
async fn host_stack_reconciliation_stops_at_the_first_request_a_light_leaves_unanswered() {
    // After the gateway restarts, the light acknowledges nothing; its link status keeps it
    // reachable on the network.
    let mut w = World::start_with(
        "light",
        &["--link-status-ms", "1000", "--mute-lights-after-reconnect"],
    )
    .await;
    let devices = joined(&w, 1).await;
    let lamp = light(&devices);
    let id = lamp["id"].as_str().unwrap().to_owned();
    let output = switch(&lamp);
    let (group, stored) = group_and_scene(&w, &output, json!({"on":true})).await;
    assert_eq!(stored["status"], "succeeded", "{stored}");
    let scene = stored["result"]["scene_id"].as_str().unwrap().to_owned();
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
    // A check of a light that answers confirms all three records.
    let checked = w
        .execute("resource", &id, "device.reconcile", json!({}))
        .await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    assert_eq!(checked["result"]["checked"], 3, "{checked}");
    w.restart("stopped").await;
    lifecycle(&w, "network.start").await;
    w.wait_state("ready").await;
    // The light leaves the first request unanswered: the check ends there and sends
    // nothing more, so the binding and the scene stay unchecked rather than each waiting out
    // its own retries.
    let unanswered = w
        .execute_within("resource", &id, "device.reconcile", json!({}), 30_000)
        .await;
    assert_eq!(unanswered["status"], "unknown", "{unanswered}");
    assert_eq!(unanswered["error"]["code"], "partial_completion");
    let first = outcome(&unanswered, "group", &group);
    assert_eq!(first["status"], "unknown", "{unanswered}");
    assert_ne!(first["evidence"], NOT_CHECKED, "{unanswered}");
    for (kind, record) in [("binding", &binding), ("scene", &scene)] {
        let entry = outcome(&unanswered, kind, record);
        assert_eq!(entry["status"], "unknown", "{kind}: {unanswered}");
        assert_eq!(entry["evidence"], NOT_CHECKED, "{kind}: {unanswered}");
    }
    // Nothing the light did not answer changes the records.
    for (path, record) in [
        ("groups", &group),
        ("bindings", &binding),
        ("scenes", &scene),
    ] {
        let current = w.get(&format!("{path}/{record}")).await;
        assert_eq!(current["status"], "confirmed", "{path}: {current}");
    }
}

#[tokio::test]
async fn host_stack_puts_back_what_a_reset_light_lost_when_it_joins_again() {
    let mut w = World::start_with("light", &["--cues"]).await;
    // Automatic setup binds the light to the coordinator and configures its reporting.
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config.replace(
            "[device_setup]\nenabled=false",
            "[device_setup]\nenabled=true",
        ),
    )
    .unwrap();
    w.restart("stopped").await;
    let devices = joined(&w, 1).await;
    let lamp = light(&devices);
    let id = lamp["id"].as_str().unwrap().to_owned();
    let output = switch(&lamp);
    let set_up = |peer: &Value| {
        peer["bindings"].as_array().is_some_and(|b| !b.is_empty())
            && peer["reporting"].as_array().is_some_and(|r| !r.is_empty())
    };
    let before = peer_until(&w, 0, "was set up", set_up).await;
    let (group, stored) = group_and_scene(&w, &output, json!({"on":false})).await;
    assert_eq!(stored["status"], "succeeded", "{stored}");
    let scene = stored["result"]["scene_id"].as_str().unwrap().to_owned();
    let held = peer_until(&w, 0, "stored the scene", |p| !scenes(p).is_empty()).await;
    assert_eq!(held["groups"], json!([31]), "{held}");

    // The light is reset to its factory state while pairing is open: it keeps nothing and
    // joins again, and the coordinator gives it its old address back.
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":120}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    std::fs::write(w.directory.path().join("peers/reset"), "").unwrap();
    peer_until(&w, 0, "forgot the network", |p| p["joined"] == false).await;
    // Its join interview sets it up again and its reconciliation puts its group and scene
    // back.
    let after = peer_until(&w, 0, "got its records back", |p| {
        p["groups"] == json!([31]) && !scenes(p).is_empty() && set_up(p)
    })
    .await;
    assert_eq!(after["net"]["short"], before["net"]["short"], "{after}");
    assert_eq!(scenes(&after), scenes(&held), "{after}");
    assert_eq!(after["bindings"], before["bindings"], "{after}");
    assert_eq!(after["reporting"], before["reporting"], "{after}");
    let operations = w.get("operations?limit=250").await;
    let reconciled = operations["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| {
            o["action"] == "device.reconcile"
                && o["target"]["id"] == id.as_str()
                && o["status"] == "succeeded"
        })
        .cloned()
        .unwrap_or_else(|| panic!("no reconciliation of the reset light: {operations}"));
    for (kind, record) in [("group", &group), ("scene", &scene)] {
        assert_eq!(
            outcome(&reconciled, kind, record)["status"],
            "reapplied",
            "{kind}: {reconciled}"
        );
    }
    for (path, record) in [("groups", &group), ("scenes", &scene)] {
        let current = w.get(&format!("{path}/{record}")).await;
        assert_eq!(current["status"], "confirmed", "{path}: {current}");
    }
    // The coordinator saw a join anew, not a rejoin that kept the device's tables.
    let resource = w.get(&format!("resources/{id}/signal")).await;
    assert_eq!(
        resource["last_rejoin"]["kind"], "trust_center_rejoin",
        "{resource}"
    );
}
