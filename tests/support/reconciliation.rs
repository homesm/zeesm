//! Reconciliation of devices against the records, and the cleanup that follows a device's
//! or a group's removal, on the coordinator emulator.
use super::*;

const SWITCH: &str = "0x00124b0000000001";
const SENSOR: &str = "0x00124b0000000002";
const TWIN: &str = "0x00124b0000000003";

/// The current device with this IEEE address and its first component.
async fn device(w: &World, ieee: &str) -> (String, String) {
    let page = w.get("/api/v1/resources").await;
    let r = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["external_ids"]["ieee"] == ieee)
        .unwrap_or_else(|| panic!("no {ieee}: {page}"));
    (
        r["id"].as_str().unwrap().to_owned(),
        r["components"][0]["id"].as_str().unwrap().to_owned(),
    )
}
/// Execute an operation that must succeed and return the record ID its result names.
async fn created(w: &World, action: &str, args: Value, key: &str) -> String {
    let op = execute(w, "network", NETWORK, action, args).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    op["result"][key].as_str().unwrap().to_owned()
}
/// The reconciliations of one device, newest first.
async fn reconciliations(w: &World, device: &str) -> Vec<Value> {
    let page = w.get("/api/v1/operations?limit=250").await;
    let mut found = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["action"] == "device.reconcile" && o["target"]["id"] == device)
        .cloned()
        .collect::<Vec<_>>();
    found.sort_by(|a, b| b["created_at"].as_str().cmp(&a["created_at"].as_str()));
    found
}
/// Wait for the device's `count`th reconciliation to end.
async fn reconciled(w: &World, device: &str, count: usize) -> Value {
    for _ in 0..100 {
        let found = reconciliations(w, device).await;
        if found.len() >= count
            && !["queued", "running"].contains(&found[0]["status"].as_str().unwrap())
        {
            return found[0].clone();
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("no finished reconciliation of {device}");
}
fn entry<'a>(op: &'a Value, kind: &str, id: &str) -> &'a Value {
    op["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == kind && o["id"] == id)
        .unwrap_or_else(|| panic!("no {kind} {id} in {op}"))
}
/// A group, a binding to the coordinator and a device scene for the switch.
async fn records(w: &World, switch: &str) -> (String, String, String) {
    let group = created(
        w,
        "group.create",
        json!({"name":"Hall","zigbee_group_id":71,"members":[switch]}),
        "group_id",
    )
    .await;
    let binding = created(
        w,
        "binding.set",
        json!({"source":switch,"cluster":6,"destination":{"kind":"network","id":NETWORK}}),
        "binding_id",
    )
    .await;
    let scene = created(
        w,
        "scene.store",
        json!({"name":"Night","execution":"device","group_id":group,"zigbee_scene_id":3,"values":[{"component_id":switch,"values":{"on":false}}]}),
        "scene_id",
    )
    .await;
    (group, binding, scene)
}

#[tokio::test]
async fn reconciliation_puts_back_what_a_reset_device_lost() {
    let files = tempfile::tempdir().unwrap();
    let reset = files.path().join("reset");
    let path = reset.to_string_lossy().into_owned();
    let w = World::start_extra(false, 0, 2, 0, false, &["--reset-file", path.as_str()]).await;
    let (id, switch) = device(&w, SWITCH).await;
    let (sensor, _) = device(&w, SENSOR).await;
    let (group, binding, scene) = records(&w, &switch).await;
    // Only a device that holds such records offers the check.
    let offered = |actions: &Value| {
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "device.reconcile")
    };
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=resource&target_id={id}"
        ))
        .await;
    assert!(offered(&actions), "{actions}");
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=resource&target_id={sensor}"
        ))
        .await;
    assert!(!offered(&actions), "{actions}");
    // A check of a device that holds everything changes nothing.
    let checked = execute(&w, "resource", &id, "device.reconcile", json!({})).await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    assert_eq!(
        checked["result"]["checked"],
        checked["outcomes"].as_array().unwrap().len()
    );
    assert_eq!(checked["result"]["reapplied"], 0);
    for (kind, record) in [("group", &group), ("binding", &binding), ("scene", &scene)] {
        assert_eq!(
            entry(&checked, kind, record)["status"],
            "confirmed",
            "{kind}"
        );
    }

    // The switch is reset: the next group command finds it outside the group.
    std::fs::write(&reset, SWITCH).unwrap();
    let on = execute(&w, "group", &group, "group.switch.set", json!({"on":true})).await;
    assert_eq!(on["status"], "failed", "{on}");
    // The drift starts a reconciliation of the switch on its own.
    let op = reconciled(&w, &id, 2).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    // Everything the reset erased is put back, automatic setup bindings included.
    let outcomes = op["outcomes"].as_array().unwrap();
    assert_eq!(op["result"]["reapplied"], outcomes.len(), "{op}");
    assert!(outcomes.iter().all(|o| o["status"] == "reapplied"), "{op}");
    for (kind, record) in [("group", &group), ("binding", &binding), ("scene", &scene)] {
        assert_eq!(
            entry(&op, kind, record)["status"],
            "reapplied",
            "{kind}: {op}"
        );
    }
    let hall = w.get(&format!("/api/v1/groups/{group}")).await;
    assert_eq!(hall["status"], "confirmed", "{hall}");
    assert_eq!(hall["confirmed_members"], json!([switch]));
    let bound = w.get(&format!("/api/v1/bindings/{binding}")).await;
    assert_eq!(bound["status"], "confirmed", "{bound}");
    let night = w.get(&format!("/api/v1/scenes/{scene}")).await;
    assert_eq!(night["status"], "confirmed", "{night}");
    // The group works again, and the stored scene is the one recalled.
    let on = execute(&w, "group", &group, "group.switch.set", json!({"on":true})).await;
    assert_eq!(on["status"], "succeeded", "{on}");
    let recalled = execute(&w, "scene", &scene, "scene.recall", json!({})).await;
    assert_eq!(recalled["status"], "succeeded", "{recalled}");
}

#[tokio::test]
async fn reconciliation_of_a_silent_device_leaves_the_drift_recorded_until_it_answers() {
    let files = tempfile::tempdir().unwrap();
    let reset = files.path().join("reset");
    let silent = files.path().join("silent");
    let (reset_path, silent_path) = (
        reset.to_string_lossy().into_owned(),
        silent.to_string_lossy().into_owned(),
    );
    let extra = [
        "--reset-file",
        reset_path.as_str(),
        "--silent-file",
        silent_path.as_str(),
    ];
    let w = World::start_extra(false, 0, 2, 0, false, &extra).await;
    let (id, switch) = device(&w, SWITCH).await;
    let (_, _, scene) = records(&w, &switch).await;
    // The switch loses its tables and then stops answering.
    std::fs::write(&reset, SWITCH).unwrap();
    std::fs::write(&silent, SWITCH).unwrap();
    let read = execute(&w, "scene", &scene, "scene.read", json!({})).await;
    assert_eq!(read["status"], "failed", "{read}");
    let op = reconciled(&w, &id, 1).await;
    // Nothing answered: nothing is claimed, and the drift stays recorded.
    assert_eq!(op["status"], "unknown", "{op}");
    assert_eq!(op["error"]["code"], "partial_completion");
    assert_eq!(entry(&op, "scene", &scene)["status"], "unknown");
    let night = w.get(&format!("/api/v1/scenes/{scene}")).await;
    assert_eq!(night["status"], "drifted", "{night}");
    // A second reconciliation is not started on a timer; once the device answers, an
    // administrator's check puts everything back.
    assert_eq!(reconciliations(&w, &id).await.len(), 1);
    std::fs::remove_file(&silent).unwrap();
    let op = execute(&w, "resource", &id, "device.reconcile", json!({})).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(entry(&op, "scene", &scene)["status"], "reapplied", "{op}");
    let night = w.get(&format!("/api/v1/scenes/{scene}")).await;
    assert_eq!(night["status"], "confirmed", "{night}");
}

#[tokio::test]
async fn removing_a_device_that_does_not_answer_keeps_its_copies_recorded_and_blocks_nothing() {
    let files = tempfile::tempdir().unwrap();
    let silent = files.path().join("silent");
    let path = silent.to_string_lossy().into_owned();
    let extra = ["--twin", "--silent-file", path.as_str()];
    let w = World::start_extra(false, 0, 2, 0, false, &extra).await;
    let (id, switch) = device(&w, SWITCH).await;
    let (_, sensor) = device(&w, SENSOR).await;
    let (_, twin) = device(&w, TWIN).await;
    let group = created(
        &w,
        "group.create",
        json!({"name":"Hall","zigbee_group_id":72,"members":[switch,twin]}),
        "group_id",
    )
    .await;
    let to_group = created(
        &w,
        "binding.set",
        json!({"source":switch,"cluster":6,"destination":{"kind":"group","id":group}}),
        "binding_id",
    )
    .await;
    let to_switch = created(
        &w,
        "binding.set",
        json!({"source":sensor,"cluster":1026,"destination":{"kind":"component","id":switch}}),
        "binding_id",
    )
    .await;
    std::fs::write(&silent, SWITCH).unwrap();
    let body = lifecycle_tests::forget_request(&w, &id, true).await;
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    // The switch is asked once; it does not answer, so its copies are recorded as left on it.
    // The sensor answers, so its binding to the removed switch is erased from it.
    let mut hall = Value::Null;
    let mut bindings = Value::Null;
    for _ in 0..100 {
        hall = w.get(&format!("/api/v1/groups/{group}")).await;
        bindings = w.get("/api/v1/bindings").await;
        let status = |id: &str| {
            bindings["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|b| b["id"] == id)
                .map(|b| b["status"].clone())
        };
        if hall["left_on_devices"] == json!([switch])
            && status(&to_group) == Some(json!("left_on_device"))
            && status(&to_switch).is_none()
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(hall["left_on_devices"], json!([switch]), "{hall}");
    assert_eq!(hall["pending_removals"], json!([]));
    assert_eq!(hall["members"], json!([twin]));
    let items = bindings["items"].as_array().unwrap();
    assert!(!items.iter().any(|b| b["id"] == to_switch), "{bindings}");
    assert!(
        items
            .iter()
            .any(|b| b["id"] == to_group && b["status"] == "left_on_device"),
        "{bindings}"
    );
    // Nothing waits for the removed switch: the group works and its removal needs no detach.
    let on = execute(&w, "group", &group, "group.switch.set", json!({"on":true})).await;
    assert_eq!(on["status"], "succeeded", "{on}");
    let removed = execute(&w, "group", &group, "group.remove", json!({})).await;
    assert_eq!(removed["status"], "succeeded", "{removed}");
    // The binding left on the switch ends with the group.
    let bindings = w.get("/api/v1/bindings").await;
    assert!(
        !bindings["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["id"] == to_group),
        "{bindings}"
    );
}

#[tokio::test]
async fn removing_a_group_with_detach_unbinds_its_bindings_and_removes_its_scenes() {
    let w = World::start_extra(false, 0, 2, 0, false, &[]).await;
    let (_, switch) = device(&w, SWITCH).await;
    let (group, _, scene) = records(&w, &switch).await;
    let to_group = created(
        &w,
        "binding.set",
        json!({"source":switch,"cluster":6,"destination":{"kind":"group","id":group}}),
        "binding_id",
    )
    .await;
    let refused = w
        .submit(&request("group", &group, "group.remove", json!({})))
        .await;
    assert_eq!(refused.status(), 409);
    assert_eq!(
        refused.json::<Value>().await.unwrap()["code"],
        "dependent_configuration"
    );
    let removed = execute(&w, "group", &group, "group.remove", json!({"detach":true})).await;
    assert_eq!(removed["status"], "succeeded", "{removed}");
    assert_eq!(removed["result"]["bindings"][0]["binding_id"], to_group);
    assert_eq!(removed["result"]["bindings"][0]["status"], "confirmed");
    let groups = w.get("/api/v1/groups").await;
    assert!(groups["items"].as_array().unwrap().is_empty(), "{groups}");
    let bindings = w.get("/api/v1/bindings").await;
    assert!(
        !bindings["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["id"] == to_group),
        "{bindings}"
    );
    let scenes = w.get("/api/v1/scenes").await;
    assert!(
        !scenes["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == scene),
        "{scenes}"
    );
}
