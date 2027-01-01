use super::*;

const OLD: &str = "0x00124b0000000001";
const NEW: &str = "0x00124b0000000003";
const SENSOR: &str = "0x00124b0000000002";

/// The emulated switch, its emulated twin and the temperature sensor.
async fn devices(w: &World) -> (Value, Value, Value) {
    let page = w.get("/api/v1/resources").await;
    let find = |ieee: &str| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["external_ids"]["ieee"] == ieee)
            .cloned()
            .unwrap()
    };
    (find(OLD), find(NEW), find(SENSOR))
}
fn component(resource: &Value) -> String {
    resource["components"][0]["id"].as_str().unwrap().to_owned()
}
fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap().to_owned()
}
/// A replacement request for the current revision of `old`.
async fn replacement(w: &World, old: &str, new: &str) -> Value {
    let args = json!({"resource_id":new});
    let mut body = request("resource", old, "device.replace", args);
    body["timeout_ms"] = json!(120000);
    let path = format!("/api/v1/resources/{old}");
    body["expected_revision"] = w.get(&path).await["revision"].clone();
    body
}
/// Submit a replacement and return its operation ID.
async fn replace(w: &World, body: &Value) -> String {
    let response = w.submit(body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let accepted: Value = response.json().await.unwrap();
    text(&accepted, "operation_id")
}
/// A replacement runs several shared operations; wait for its final outcome.
async fn finished(w: &World, id: &str) -> Value {
    for _ in 0..300 {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            return op;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("replacement did not finish");
}
fn step<'a>(op: &'a Value, item: &str) -> &'a Value {
    op["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["item"] == item)
        .unwrap_or_else(|| panic!("{item} missing from {op}"))
}
/// Execute a shared setup operation and return the ID it names in its result.
async fn created(w: &World, kind: &str, id: &str, action: &str, args: Value, key: &str) -> String {
    let op = execute(w, kind, id, action, args).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    text(&op["result"], key)
}
/// A group, a binding from and a binding to the switch, and host and device scenes.
async fn dependents(w: &World, old: &str, sensor: &str) -> [String; 5] {
    let group = created(
        w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Kitchen","zigbee_group_id":61,"members":[old]}),
        "group_id",
    )
    .await;
    let from = created(
        w,
        "network",
        NETWORK,
        "binding.set",
        json!({"source":old,"cluster":6,"destination":{"kind":"network","id":NETWORK}}),
        "binding_id",
    )
    .await;
    let to = created(
        w,
        "network",
        NETWORK,
        "binding.set",
        json!({"source":sensor,"cluster":1026,"destination":{"kind":"component","id":old}}),
        "binding_id",
    )
    .await;
    let host = created(
        w,
        "network",
        NETWORK,
        "scene.store",
        json!({"name":"Evening","execution":"host","values":[{"component_id":old,"values":{"on":true}}]}),
        "scene_id",
    )
    .await;
    let device = created(
        w,
        "network",
        NETWORK,
        "scene.store",
        json!({"name":"Night","execution":"device","group_id":group,"zigbee_scene_id":3,"values":[{"component_id":old,"values":{"on":false}}]}),
        "scene_id",
    )
    .await;
    [group, from, to, host, device]
}

#[tokio::test]
async fn replacement_moves_name_settings_groups_bindings_and_scenes_to_a_compatible_device() {
    let w = World::start_extra(false, 0, 2, 0, false, &["--twin"]).await;
    let (old, new, sensor) = devices(&w).await;
    let (id, new_id) = (text(&old, "id"), text(&new, "id"));
    let (o, n, s) = (component(&old), component(&new), component(&sensor));
    let replacements = format!("/api/v1/resources/{id}/replacements");
    let settings = json!({"name":"Kitchen light","ha_exposure":"none"});
    let saved = execute(&w, "resource", &id, "device.settings", settings).await;
    assert_eq!(saved["status"], "succeeded", "{saved}");
    let [group, from, to, host, device] = dependents(&w, &o, &s).await;

    // Only the compatible twin is offered; the sensor and the device itself are not.
    let view = w.get(&replacements).await;
    let offered = view["candidates"].as_array().unwrap();
    assert_eq!(offered.len(), 1, "{view}");
    assert_eq!(offered[0]["id"], new_id);
    assert_eq!(offered[0]["same_network"], true);
    assert_eq!(view["records"]["groups"][0]["name"], "Kitchen");
    assert_eq!(view["records"]["bindings"].as_array().unwrap().len(), 2);
    assert_eq!(view["records"]["scenes"].as_array().unwrap().len(), 2);
    assert_eq!(
        view["settings"]["replaced_name"],
        "Kitchen light (replaced)"
    );
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=resource&target_id={id}"
        ))
        .await;
    assert!(
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "device.replace" && a["available"] == true),
        "{actions}"
    );

    // An incompatible device is refused before anything changes.
    let wrong = replacement(&w, &id, &text(&sensor, "id")).await;
    let response = w.submit(&wrong).await;
    assert_eq!(response.status(), 422);
    let refusal: Value = response.json().await.unwrap();
    assert_eq!(refusal["code"], "replacement_incompatible");
    let args = json!({"resource_id":new_id});
    let without_revision = request("resource", &id, "device.replace", args);
    let response = w.submit(&without_revision).await;
    assert_eq!(response.status(), 428);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "revision_required"
    );

    let body = replacement(&w, &id, &new_id).await;
    let op_id = replace(&w, &body).await;
    let op = finished(&w, &op_id).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    for item in [
        "settings".to_owned(),
        format!("group:{group}"),
        format!("binding:{from}"),
        format!("binding:{to}"),
        format!("scene:{host}"),
        format!("scene:{device}"),
        format!("group_cleanup:{group}"),
        format!("binding_cleanup:{from}"),
        format!("binding_cleanup:{to}"),
        "removal".to_owned(),
    ] {
        assert_eq!(step(&op, &item)["status"], "done", "{item}: {op}");
    }
    // An idempotent retry returns the original operation.
    let retry: Value = w.submit(&body).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], op_id);

    let replacement = w.get(&format!("/api/v1/resources/{new_id}")).await;
    assert_eq!(replacement["name"], "Kitchen light");
    assert_eq!(replacement["ha_exposure"], "none");
    let removed = w.get(&format!("/api/v1/removed_devices/{id}")).await;
    assert_eq!(removed["resource"]["name"], "Kitchen light (replaced)");
    assert!(
        !w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == id)
    );
    let kitchen = w.get(&format!("/api/v1/groups/{group}")).await;
    assert_eq!(kitchen["members"], json!([n]));
    assert_eq!(kitchen["confirmed_members"], json!([n]));
    assert!(kitchen["pending_removals"].as_array().unwrap().is_empty());
    let bindings = w.get("/api/v1/bindings").await;
    let items = bindings["items"].as_array().unwrap();
    assert!(!items.iter().any(|b| b["id"] == from || b["id"] == to));
    assert!(items.iter().any(|b| {
        b["source"] == n && b["destination"]["kind"] == "network" && b["status"] == "confirmed"
    }));
    assert!(items.iter().any(|b| {
        b["source"] == s && b["destination"]["id"] == n && b["status"] == "confirmed"
    }));
    let evening = w.get(&format!("/api/v1/scenes/{host}")).await;
    assert_eq!(evening["targets"][0]["component_id"], n);
    let night = w.get(&format!("/api/v1/scenes/{device}")).await;
    assert_eq!(night["targets"][0]["component_id"], n);
    assert!(night["pending_removals"].as_array().unwrap().is_empty());
    // The finished replacement keeps no journal.
    let view = w.get(&replacements).await;
    assert_eq!(view["journal"], Value::Null);
    assert_eq!(view["removed"], true);
}

#[tokio::test]
async fn replacement_leaves_an_unreachable_old_device_binding_orphaned_and_reports_it() {
    let quiet = tempfile::tempdir().unwrap();
    let silent = quiet.path().join("silent");
    let path = silent.to_string_lossy().into_owned();
    let extra = ["--twin", "--silent-file", path.as_str()];
    let w = World::start_extra(false, 0, 2, 0, false, &extra).await;
    let (old, new, sensor) = devices(&w).await;
    let (id, new_id) = (text(&old, "id"), text(&new, "id"));
    let (o, n, s) = (component(&old), component(&new), component(&sensor));
    let [group, from, to, host, device] = dependents(&w, &o, &s).await;
    // The old device stops answering after its records were set up.
    std::fs::write(&silent, OLD).unwrap();

    let body = replacement(&w, &id, &new_id).await;
    let op = finished(&w, &replace(&w, &body).await).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    for item in [
        format!("group:{group}"),
        format!("binding:{from}"),
        format!("binding:{to}"),
        format!("scene:{host}"),
        format!("scene:{device}"),
        format!("binding_cleanup:{to}"),
        "removal".to_owned(),
    ] {
        assert_eq!(step(&op, &item)["status"], "done", "{item}: {op}");
    }
    // Its own copies stay behind, exactly as a removal leaves them.
    let cleanup = step(&op, &format!("binding_cleanup:{from}"));
    assert_eq!(cleanup["status"], "left_for_cleanup", "{op}");
    let cleanup = step(&op, &format!("group_cleanup:{group}"));
    assert_eq!(cleanup["status"], "left_for_cleanup", "{op}");
    assert!(
        op["result"]["cleanup"]["bindings"]
            .as_array()
            .unwrap()
            .contains(&json!(from)),
        "{op}"
    );
    // The old device's copies are recorded as left on it; they block nothing.
    let orphan = w.get(&format!("/api/v1/bindings/{from}")).await;
    assert_eq!(orphan["status"], "left_on_device");
    let kitchen = w.get(&format!("/api/v1/groups/{group}")).await;
    assert_eq!(kitchen["members"], json!([n]));
    assert_eq!(kitchen["pending_removals"], json!([]));
    assert_eq!(kitchen["left_on_devices"], json!([o]));
    let on = execute(&w, "group", &group, "group.switch.set", json!({"on":true})).await;
    assert_eq!(on["status"], "succeeded", "{on}");
    assert_eq!(
        w.get(&format!("/api/v1/removed_devices/{id}")).await["id"],
        id
    );
}

#[tokio::test]
async fn replacement_interrupted_by_a_restart_reports_its_steps_and_a_retry_finishes_it() {
    let mut w = World::start_extra(false, 700, 2, 0, false, &["--twin"]).await;
    let (old, new, sensor) = devices(&w).await;
    let (id, new_id) = (text(&old, "id"), text(&new, "id"));
    let (o, n, s) = (component(&old), component(&new), component(&sensor));
    let replacements = format!("/api/v1/resources/{id}/replacements");
    let [group, ..] = dependents(&w, &o, &s).await;

    let body = replacement(&w, &id, &new_id).await;
    let op_id = replace(&w, &body).await;
    let path = format!("/api/v1/operations/{op_id}");
    let item = format!("group:{group}");
    let mut taken_over = false;
    for _ in 0..200 {
        let op = w.get(&path).await;
        taken_over = op["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["item"] == item.as_str() && o["status"] == "done");
        if taken_over {
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    assert!(
        taken_over,
        "the group step did not finish before the restart"
    );
    // Stop the daemon while the next radio step is in flight.
    w.restart().await;
    let op = w.get(&path).await;
    assert_eq!(op["status"], "unknown", "{op}");
    assert_eq!(op["error"]["code"], "interrupted");
    assert_eq!(step(&op, &item)["status"], "done");
    assert!(
        op["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["status"] == "unknown" && o["reason"] == "interrupted"),
        "{op}"
    );
    // The settings moved and the old device stays until a retry finishes.
    assert_eq!(w.get(&format!("/api/v1/resources/{id}")).await["id"], id);
    let view = w.get(&replacements).await;
    assert_eq!(view["journal"]["replacement_id"], new_id);
    assert_eq!(view["candidates"][0]["id"], new_id);

    let retry = replacement(&w, &id, &new_id).await;
    let op = finished(&w, &replace(&w, &retry).await).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(step(&op, "settings")["reason"], "already_in_place");
    assert_eq!(step(&op, &item)["reason"], "already_in_place");
    assert_eq!(step(&op, "removal")["status"], "done");
    let kitchen = w.get(&format!("/api/v1/groups/{group}")).await;
    assert_eq!(kitchen["members"], json!([n]));
    assert_eq!(
        w.get(&format!("/api/v1/removed_devices/{id}")).await["resource"]["name"],
        "Emulated switch (replaced)"
    );
}

/// Replacing a remote moves the group direct-control setup made for it: the new remote's
/// matching control owns it, and the binding to it was recreated from the new remote.
#[tokio::test]
async fn replacing_a_remote_moves_its_direct_control_group_to_the_new_remote() {
    let w = World::start_extra(false, 0, 3, 0, false, &["--remote", "--twin"]).await;
    let page = w.get("/api/v1/resources").await;
    let find = |ieee: &str| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["external_ids"]["ieee"] == ieee)
            .cloned()
            .unwrap_or_else(|| panic!("no {ieee}: {page}"))
    };
    // The remote, its twin (added after the three emulated devices) and the dimmable light.
    let (old, new) = (find(OLD), find("0x00124b0000000004"));
    assert_ne!(old["profile_id"], "unresolved", "{old}");
    let (old_id, new_id) = (text(&old, "id"), text(&new, "id"));
    let view = w
        .get(&format!("/api/v1/resources/{old_id}/direct-control"))
        .await;
    let control = &view["controls"][0];
    let source = text(control, "component_id");
    let lamp = control["targets"][0]["component_id"].clone();
    let group = created(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Remote: Emulated dimmer remote","members":[lamp],"controller":source}),
        "group_id",
    )
    .await;
    let to_group = json!({"kind":"group","id":group});
    created(
        &w,
        "network",
        NETWORK,
        "binding.set",
        json!({"source":source,"cluster":6,"destination":to_group}),
        "binding_id",
    )
    .await;

    let id = replace(&w, &replacement(&w, &old_id, &new_id).await).await;
    let op = finished(&w, &id).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let view = w
        .get(&format!("/api/v1/resources/{new_id}/direct-control"))
        .await;
    let control = &view["controls"][0];
    let moved = text(control, "component_id");
    assert_ne!(moved, source);
    assert_eq!(
        w.get(&format!("/api/v1/groups/{group}")).await["controller"],
        moved.as_str()
    );
    let links = control["links"].as_array().unwrap();
    assert_eq!(links.len(), 1, "{view}");
    assert_eq!(links[0]["destination"], to_group);
}
