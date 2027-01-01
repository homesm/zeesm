use super::*;
#[tokio::test]
async fn native_host_scene_typed_values_readback_restart_and_mode_conflicts() {
    let mut w = World::start_extra(
        false,
        &["--standard-capabilities", "--color-capabilities", "25"],
    )
    .await;
    let r = w.get("/api/v1/resources").await["items"][0].clone();
    let rid = r["id"].as_str().unwrap();
    for (key, values, property, expected) in [
        ("level", json!({"level":201}), "level", json!(201)),
        (
            "color_xy",
            json!({"color_x":0.5,"color_y":0.25}),
            "color_x",
            json!(0.5),
        ),
        (
            "color_hs",
            json!({"hue":180,"saturation":50}),
            "hue",
            json!(180.0),
        ),
        (
            "color_temperature",
            json!({"color_temperature_mired":500}),
            "color_temperature_mired",
            json!(500),
        ),
    ] {
        let c = component(&r, key);
        let args = json!({"name":format!("Typed {key}"),"execution":"host","values":[{"component_id":component(&r,"output"),"values":{"on":true}},{"component_id":c,"values":values}]});
        let stored = w
            .execute("network", NETWORK, "scene.store", args.clone())
            .await;
        assert_eq!(stored["status"], "succeeded", "{stored}");
        let sid = stored["result"]["scene_id"].as_str().unwrap();
        w.restart().await;
        let recalled = w.execute("scene", sid, "scene.recall", json!({})).await;
        assert_eq!(recalled["status"], "succeeded", "{recalled}");
        assert_eq!(recalled["result"]["members"].as_array().unwrap().len(), 2);
        w.wait_value(rid, c, property, expected).await;
        assert!(
            recalled["state_expectations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["path"] == format!("{c}/{property}"))
        );
        assert_eq!(
            w.execute("scene", sid, "scene.remove", json!({})).await["status"],
            "succeeded"
        );
    }
    for targets in [
        json!([{"component_id":component(&r,"color_xy"),"values":{"color_x":0.1,"color_y":0.2}},{"component_id":component(&r,"color_hs"),"values":{"hue":90,"saturation":80}}]),
        json!([{"component_id":component(&r,"color_temperature"),"values":{"color_temperature_mired":501}}]),
        json!([{"component_id":component(&r,"output"),"values":{"level":100}}]),
        json!([{"component_id":component(&r,"color_xy"),"values":{"color_x":1.0,"color_y":0.2}}]),
    ] {
        let reply = w
            .client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&w.token)
            .json(&request(
                "network",
                NETWORK,
                "scene.store",
                json!({"name":"Invalid","execution":"host","values":targets}),
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 422, "{}", reply.text().await.unwrap());
    }
}

#[tokio::test]
async fn native_host_scene_mismatch_and_rejection_preserve_per_target_outcomes() {
    for (mode, status) in [("mismatch", "unknown"), ("reject", "failed")] {
        let w = World::start_extra(
            false,
            &["--color-capabilities", "25", "--color-command-mode", mode],
        )
        .await;
        let r = w.get("/api/v1/resources").await["items"][0].clone();
        let stored=w.execute("network",NETWORK,"scene.store",json!({"name":"Partial","execution":"host","values":[{"component_id":component(&r,"color_xy"),"values":{"color_x":0.5,"color_y":0.25}},{"component_id":component(&r,"ep2.output"),"values":{"on":true}}]})).await;
        let recalled = w
            .execute(
                "scene",
                stored["result"]["scene_id"].as_str().unwrap(),
                "scene.recall",
                json!({}),
            )
            .await;
        assert_eq!(recalled["status"], status, "{recalled}");
        let outcomes = recalled["result"]["members"].as_array().unwrap();
        assert!(
            outcomes
                .iter()
                .any(|o| o["component_id"] == component(&r, "color_xy") && o["status"] == status)
        );
        assert!(outcomes.iter().any(
            |o| o["component_id"] == component(&r, "ep2.output") && o["status"] == "confirmed"
        ));
    }
}
