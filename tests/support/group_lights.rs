use super::*;

/// The ID of a resource's component with this key.
fn component(resource: &Value, key: &str) -> String {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}
/// The current observed value of one component property.
async fn reading(w: &World, resource: &Value, component: &str, property: &str) -> Value {
    let id = resource["id"].as_str().unwrap();
    let state = w.get(&format!("/api/v1/resources/{id}/state")).await;
    let path = format!("{component}/{property}");
    state["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["path"] == path)
        .unwrap()["observation"]["value"]
        .clone()
}
fn matched(op: &Value) -> bool {
    op["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "observed_state" && e["confirmation"] == "matched")
}
async fn discover(w: &World, group: &str) -> Value {
    let path = format!("/api/v1/actions?target_kind=group&target_id={group}");
    w.get(&path).await
}
fn offered(list: &Value, action: &str) -> Option<Value> {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == action)
        .cloned()
}

#[tokio::test]
async fn group_light_controls_follow_member_capabilities_and_free_group_ids() {
    let mut w = World::start_extra(
        false,
        0,
        3,
        0,
        false,
        &["--standard-capabilities", "--color-capabilities", "25"],
    )
    .await;
    let page = w.get("/api/v1/resources").await;
    let device = |ieee: &str| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["external_ids"]["ieee"] == ieee)
            .unwrap()
            .clone()
    };
    // A color light with brightness, and a plain switch.
    let light = device("0x00124b0000000001");
    let plug = device("0x00124b0000000003");
    let light_output = component(&light, "output");
    let plug_output = component(&plug, "output");

    // Without an ID the gateway chooses the lowest free one; an explicit ID still works.
    let lights = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Lights","members":[light_output,plug_output]}),
    )
    .await;
    assert_eq!(lights["status"], "succeeded", "{lights}");
    assert_eq!(lights["result"]["zigbee_group_id"], 1);
    let lights_id = lights["result"]["group_id"].as_str().unwrap().to_owned();
    let plugs = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Plugs","zigbee_group_id":4000,"members":[plug_output]}),
    )
    .await;
    assert_eq!(plugs["status"], "succeeded", "{plugs}");
    assert_eq!(plugs["result"]["zigbee_group_id"], 4000);
    let plugs_id = plugs["result"]["group_id"].as_str().unwrap().to_owned();
    let duplicate = json!({"name":"Duplicate","zigbee_group_id":4000,"members":[]});
    let body = request("network", NETWORK, "group.create", duplicate);
    assert_eq!(w.submit(&body).await.status(), 409);

    // Discovery offers light controls only when a confirmed member supports them.
    let found = discover(&w, &lights_id).await;
    let temperature = offered(&found, "group.color.temperature.set").unwrap();
    let mired = &temperature["arguments"]["properties"]["mired"];
    assert_eq!(mired["minimum"], 153);
    assert_eq!(mired["maximum"], 500);
    assert_eq!(temperature["available"], true);
    for action in ["group.switch.set", "group.level.set"] {
        assert!(offered(&found, action).is_some(), "{action}");
    }
    for action in ["group.color.xy.set", "group.color.hs.set"] {
        assert!(offered(&found, action).is_some(), "{action}");
    }
    assert_eq!(found["controls"]["level"]["members"], 1);
    assert_eq!(found["controls"]["level"]["confirmed_members"], 1);
    assert_eq!(found["controls"]["color_temperature"]["maximum"], 500);
    let plain = discover(&w, &plugs_id).await;
    assert_eq!(plain["controls"], json!({}));
    assert!(offered(&plain, "group.level.set").is_none());
    assert!(offered(&plain, "group.color.xy.set").is_none());
    assert!(offered(&plain, "group.switch.set").is_some());

    // The light receives the command; the switch keeps its membership readback only.
    let level = execute(
        &w,
        "group",
        &lights_id,
        "group.level.set",
        json!({"level":100,"transition_ms":200}),
    )
    .await;
    assert_eq!(level["status"], "succeeded", "{level}");
    assert!(matched(&level), "{level}");
    let outcomes = level["outcomes"].as_array().unwrap();
    assert_eq!(outcomes.len(), 2);
    for outcome in outcomes {
        assert_eq!(outcome["status"], "confirmed", "{outcome}");
        let skipped = outcome["component_id"] == plug_output;
        assert_eq!(outcome.get("control").is_some(), skipped, "{outcome}");
    }
    assert_eq!(level["state_expectations"].as_array().unwrap().len(), 1);
    let lc = component(&light, "level");
    assert_eq!(reading(&w, &light, &lc, "level").await, 100);

    let warm = execute(
        &w,
        "group",
        &lights_id,
        "group.color.temperature.set",
        json!({"mired":300}),
    )
    .await;
    assert_eq!(warm["status"], "succeeded", "{warm}");
    assert!(matched(&warm), "{warm}");
    let ct = component(&light, "color_temperature");
    let value = reading(&w, &light, &ct, "color_temperature_mired").await;
    assert_eq!(value, 300);
    // Outside the range every receiving member supports.
    let hot = request(
        "group",
        &lights_id,
        "group.color.temperature.set",
        json!({"mired":501}),
    );
    assert_eq!(w.submit(&hot).await.status(), 422);

    let xy = execute(
        &w,
        "group",
        &lights_id,
        "group.color.xy.set",
        json!({"x":0.5,"y":0.25}),
    )
    .await;
    assert_eq!(xy["status"], "succeeded", "{xy}");
    assert!(matched(&xy), "{xy}");
    let xc = component(&light, "color_xy");
    assert_eq!(reading(&w, &light, &xc, "color_x").await, 0.5);
    assert_eq!(reading(&w, &light, &xc, "color_y").await, 0.25);
    let hs = execute(
        &w,
        "group",
        &lights_id,
        "group.color.hs.set",
        json!({"hue":180,"saturation":100}),
    )
    .await;
    assert_eq!(hs["status"], "succeeded", "{hs}");
    assert!(matched(&hs), "{hs}");

    // Brightness with an explicit on/off effect switches the light off at level zero.
    let off = execute(
        &w,
        "group",
        &lights_id,
        "group.level.set",
        json!({"level":0,"with_on_off":true}),
    )
    .await;
    assert_eq!(off["status"], "succeeded", "{off}");
    assert_eq!(off["state_expectations"].as_array().unwrap().len(), 2);
    assert_eq!(reading(&w, &light, &light_output, "on").await, false);

    // A group without a member that offers the control refuses it before any radio work.
    let dim = json!({"level":10});
    let dim = request("group", &plugs_id, "group.level.set", dim);
    let response = w.submit(&dim).await;
    assert_eq!(response.status(), 422);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["code"], "unsupported_action");
    let group = w.get(&format!("/api/v1/groups/{lights_id}")).await;
    assert_eq!(group["status"], "confirmed");
    assert_eq!(group["confirmed_members"].as_array().unwrap().len(), 2);

    // Allocated IDs persist; the next free ID skips the ones in use.
    w.restart().await;
    let spare = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Spare","members":[]}),
    )
    .await;
    assert_eq!(spare["status"], "succeeded", "{spare}");
    assert_eq!(spare["result"]["zigbee_group_id"], 2);
    let saved = w.get(&format!("/api/v1/groups/{lights_id}")).await;
    assert_eq!(saved["zigbee_group_id"], 1);
}
