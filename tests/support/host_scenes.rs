use super::*;
#[tokio::test]
async fn host_scene_color_quantization_evidence_idempotence_and_saved_intent() {
    let mut w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--standard-capabilities", "--color-capabilities", "25"],
    )
    .await;
    let page = w.get("/api/v1/resources").await;
    let r = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["components"].as_array().unwrap().len() > 2)
        .unwrap();
    let component = |key: &str| {
        r["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == key)
            .unwrap()["id"]
            .as_str()
            .unwrap()
    };
    for (key, values) in [
        ("level", json!({"level":223})),
        ("color_xy", json!({"color_x":0.1234,"color_y":0.3456})),
        ("color_hs", json!({"hue":147.1,"saturation":37.2})),
        ("color_temperature", json!({"color_temperature_mired":153})),
    ] {
        let args = json!({"name":key,"execution":"host","values":[{"component_id":component(key),"values":values}]});
        let stored = execute(&w, "network", NETWORK, "scene.store", args).await;
        assert_eq!(stored["status"], "succeeded", "{stored}");
        let sid = stored["result"]["scene_id"].as_str().unwrap();
        w.restart().await;
        let req = request("scene", sid, "scene.recall", json!({}));
        let accepted: Value = w.submit(&req).await.json().await.unwrap();
        let id = accepted["operation_id"].as_str().unwrap();
        let recalled = w.complete(id).await;
        assert_eq!(recalled["status"], "succeeded", "{recalled}");
        assert!(
            recalled["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kind"] == "observed_state" && e["confirmation"] == "matched"),
            "{recalled}"
        );
        let retry: Value = w.submit(&req).await.json().await.unwrap();
        assert_eq!(retry["operation_id"], id);
        let scene = w.get(&format!("/api/v1/scenes/{sid}")).await;
        assert_eq!(scene["targets"][0]["values"], values);
    }
}
