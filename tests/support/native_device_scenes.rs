use super::*;
#[tokio::test]
async fn native_device_scene_combines_endpoint_fields_and_removes_only_retired_values() {
    let mut w = World::start_extra(
        false,
        &["--standard-capabilities", "--color-capabilities", "25"],
    )
    .await;
    let r = w.get("/api/v1/resources").await["items"][0].clone();
    let rid = r["id"].as_str().unwrap();
    let output = component(&r, "output");
    let level = component(&r, "level");
    let xy = component(&r, "color_xy");
    let second = component(&r, "ep2.output");
    let created = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Scene endpoints","zigbee_group_id":111,"members":[output,second]}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let group = created["result"]["group_id"].as_str().unwrap();
    let mut args = json!({"name":"Combined endpoint","execution":"device","group_id":group,"zigbee_scene_id":9,"values":[{"component_id":output,"values":{"on":true}},{"component_id":level,"values":{"level":201}},{"component_id":xy,"values":{"color_x":0.5,"color_y":0.25}},{"component_id":second,"values":{"on":false}}]});
    let stored = w
        .execute("network", NETWORK, "scene.store", args.clone())
        .await;
    assert_eq!(stored["status"], "succeeded", "{stored}");
    assert_eq!(stored["result"]["members"].as_array().unwrap().len(), 4);
    let sid = stored["result"]["scene_id"].as_str().unwrap();
    w.wait_value(rid, output, "on", json!(false)).await;
    w.wait_value(rid, level, "level", json!(127)).await;
    assert_eq!(
        w.execute(
            "group",
            group,
            "group.members.set",
            json!({"members":[output,second]})
        )
        .await["status"],
        "succeeded"
    );
    w.restart().await;
    let recalled = w.execute("scene", sid, "scene.recall", json!({})).await;
    assert_eq!(recalled["status"], "succeeded", "{recalled}");
    assert_eq!(recalled["result"]["members"].as_array().unwrap().len(), 4);
    w.wait_value(rid, output, "on", json!(true)).await;
    w.wait_value(rid, level, "level", json!(201)).await;
    w.wait_value(rid, xy, "color_x", json!(0.5)).await;
    w.wait_value(rid, xy, "color_y", json!(0.25)).await;
    // Removing values on a retained endpoint must replace its scene entry,
    // never remove the just-updated entry through the old component aliases.
    args["values"] = json!([{"component_id":level,"values":{"level":77}},{"component_id":second,"values":{"on":true}}]);
    let updated = w.execute("scene", sid, "scene.store", args.clone()).await;
    assert_eq!(updated["status"], "succeeded", "{updated}");
    assert_eq!(updated["result"]["members"].as_array().unwrap().len(), 4);
    assert!(
        w.get(&format!("/api/v1/scenes/{sid}")).await["pending_removals"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        w.execute("component", output, "switch.set", json!({"on":false}))
            .await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("component", xy, "color.xy.set", json!({"x":0.25,"y":0.5}))
            .await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("scene", sid, "scene.recall", json!({})).await["status"],
        "succeeded"
    );
    w.wait_value(rid, level, "level", json!(77)).await;
    w.wait_value(rid, output, "on", json!(false)).await;
    w.wait_value(rid, xy, "color_x", json!(0.25)).await;
    assert_eq!(
        w.execute("scene", sid, "scene.read", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.execute("scene", sid, "scene.remove", json!({})).await["status"],
        "succeeded"
    );
}

/// A scene stored from how the light is now: the light stores its own state with Store Scene,
/// and the record takes what View Scene reads back; a recall later sets the light back. A group
/// whose lights reported nothing yet is refused.
#[tokio::test]
async fn native_device_scene_stores_the_light_as_it_is_now() {
    let w = World::start_extra(
        false,
        &["--standard-capabilities", "--color-capabilities", "25"],
    )
    .await;
    let r = w.get("/api/v1/resources").await["items"][0].clone();
    let rid = r["id"].as_str().unwrap();
    let output = component(&r, "output");
    let level = component(&r, "level");
    let created = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Now","zigbee_group_id":112,"members":[output]}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let group = created["result"]["group_id"].as_str().unwrap();
    for (component, action, arguments) in [
        (output, "switch.set", json!({"on":true})),
        (level, "level.set", json!({"level":180})),
    ] {
        let done = w.execute("component", component, action, arguments).await;
        assert_eq!(done["status"], "succeeded", "{done}");
    }
    w.wait_value(rid, output, "on", json!(true)).await;
    w.wait_value(rid, level, "level", json!(180)).await;
    let stored = w
        .execute(
            "network",
            NETWORK,
            "scene.store",
            json!({"name":"As it is","execution":"device","group_id":group,"zigbee_scene_id":12,"capture":true}),
        )
        .await;
    assert_eq!(stored["status"], "succeeded", "{stored}");
    assert!(
        stored["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o["stored_with"] == "store_current_state" && o["light_changed"] == false),
        "{stored}"
    );
    let sid = stored["result"]["scene_id"].as_str().unwrap();
    let scene = w.get(&format!("/api/v1/scenes/{sid}")).await;
    let value = |component: &str, key: &str| {
        scene["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["component_id"] == component)
            .map(|t| t["values"][key].clone())
            .unwrap_or_default()
    };
    assert_eq!(value(output, "on"), json!(true), "{scene}");
    assert_eq!(value(level, "level"), json!(180), "{scene}");
    // Changed, then recalled: the light is back as it was stored.
    for (component, action, arguments) in [
        (output, "switch.set", json!({"on":false})),
        (level, "level.set", json!({"level":20})),
    ] {
        assert_eq!(
            w.execute("component", component, action, arguments).await["status"],
            "succeeded"
        );
    }
    let recalled = w.execute("scene", sid, "scene.recall", json!({})).await;
    assert_eq!(recalled["status"], "succeeded", "{recalled}");
    w.wait_value(rid, output, "on", json!(true)).await;
    w.wait_value(rid, level, "level", json!(180)).await;
    // Values and capture together are refused by the schema.
    let both = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request(
            "network",
            NETWORK,
            "scene.store",
            json!({"name":"Both","execution":"device","group_id":group,"zigbee_scene_id":13,"capture":true,
                "values":[{"component_id":output,"values":{"on":true}}]}),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(both.status(), 422);
}

/// Hue/saturation and color temperature travel in the 13-byte Color Control set; a recall
/// is confirmed by the typed hue, saturation or temperature and the color mode it leaves.
#[tokio::test]
async fn native_device_scene_stores_and_recalls_hue_saturation_and_color_temperature() {
    let w = World::start_extra(
        false,
        &["--standard-capabilities", "--color-capabilities", "25"],
    )
    .await;
    let r = w.get("/api/v1/resources").await["items"][0].clone();
    let rid = r["id"].as_str().unwrap();
    let output = component(&r, "output");
    let hs = component(&r, "color_hs");
    let ct = component(&r, "color_temperature");
    let mode = component(&r, "color_mode");
    let created = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Color scenes","zigbee_group_id":113,"members":[output]}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    let group = created["result"]["group_id"].as_str().unwrap();
    let mut args = json!({"name":"Colored","execution":"device","group_id":group,"zigbee_scene_id":4,"values":[{"component_id":output,"values":{"on":true}},{"component_id":hs,"values":{"hue":180,"saturation":50}}]});
    let stored = w
        .execute("network", NETWORK, "scene.store", args.clone())
        .await;
    assert_eq!(stored["status"], "succeeded", "{stored}");
    let sid = stored["result"]["scene_id"].as_str().unwrap();
    // Storing does not actuate: the light keeps the temperature set next.
    let warm = w
        .execute(
            "component",
            ct,
            "color.temperature.set",
            json!({"mired":250}),
        )
        .await;
    assert_eq!(warm["status"], "succeeded", "{warm}");
    w.wait_value(rid, mode, "color_mode", json!("temperature"))
        .await;
    let recalled = w.execute("scene", sid, "scene.recall", json!({})).await;
    assert_eq!(recalled["status"], "succeeded", "{recalled}");
    w.wait_value(rid, hs, "hue", json!(180.0)).await;
    w.wait_value(rid, hs, "saturation", json!(50.0)).await;
    w.wait_value(rid, mode, "color_mode", json!("hs")).await;

    // The same scene changes to a color temperature on the retained endpoint.
    args["values"] = json!([{"component_id":output,"values":{"on":true}},{"component_id":ct,"values":{"color_temperature_mired":370}}]);
    let updated = w.execute("scene", sid, "scene.store", args.clone()).await;
    assert_eq!(updated["status"], "succeeded", "{updated}");
    let scene = w.get(&format!("/api/v1/scenes/{sid}")).await;
    assert!(
        scene["pending_removals"].as_array().unwrap().is_empty(),
        "{scene}"
    );
    let recalled = w.execute("scene", sid, "scene.recall", json!({})).await;
    assert_eq!(recalled["status"], "succeeded", "{recalled}");
    w.wait_value(rid, ct, "color_temperature_mired", json!(370))
        .await;
    w.wait_value(rid, mode, "color_mode", json!("temperature"))
        .await;

    // One endpoint stores one color mode: two are refused before anything is sent.
    args["values"] = json!([{"component_id":hs,"values":{"hue":90,"saturation":20}},{"component_id":ct,"values":{"color_temperature_mired":300}}]);
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request("scene", sid, "scene.store", args))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 422);
    let refusal: Value = response.json().await.unwrap();
    assert!(
        refusal["message"]
            .as_str()
            .unwrap()
            .contains("one color mode"),
        "{refusal}"
    );
    // A temperature outside the interviewed range is refused as well.
    let outside = json!({"name":"Too warm","execution":"device","group_id":group,"zigbee_scene_id":5,"values":[{"component_id":ct,"values":{"color_temperature_mired":600}}]});
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request("network", NETWORK, "scene.store", outside))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 422);
    assert_eq!(
        w.execute("scene", sid, "scene.remove", json!({})).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn native_device_scene_rejects_inconsistent_table_before_actuation() {
    for (fault, status) in [
        ("reject", "failed"),
        ("mismatch", "failed"),
        ("duplicate", "unknown"),
        ("truncated", "unknown"),
        ("recall-mismatch", "succeeded"),
    ] {
        let w = World::start_extra(
            false,
            &[
                "--standard-capabilities",
                "--color-capabilities",
                "25",
                "--scene-response-mode",
                fault,
            ],
        )
        .await;
        let r = w.get("/api/v1/resources").await["items"][0].clone();
        let output = component(&r, "output");
        let g = w
            .execute(
                "network",
                NETWORK,
                "group.create",
                json!({"name":"Fault","zigbee_group_id":112,"members":[output]}),
            )
            .await;
        let stored=w.execute("network",NETWORK,"scene.store",json!({"name":"Fault scene","execution":"device","group_id":g["result"]["group_id"],"zigbee_scene_id":2,"values":[{"component_id":output,"values":{"on":true}},{"component_id":component(&r,"level"),"values":{"level":201}}]})).await;
        assert_eq!(stored["status"], status, "{fault}: {stored}");
        let sid = stored["result"]["scene_id"].as_str().unwrap();
        let recalled = w.execute("scene", sid, "scene.recall", json!({})).await;
        assert_ne!(recalled["status"], "succeeded", "{fault}: {recalled}");
        w.wait_value(r["id"].as_str().unwrap(), output, "on", json!(false))
            .await;
    }
}
