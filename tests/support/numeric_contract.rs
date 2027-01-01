use super::*;

async fn fixture() -> (World, Value) {
    let w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--standard-capabilities", "--color-capabilities", "25"],
    )
    .await;
    let page = w.get("/api/v1/resources").await;
    let resource = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["components"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["key"] == "color_xy")
        })
        .unwrap()
        .clone();
    (w, resource)
}
fn component<'a>(resource: &'a Value, key: &str) -> &'a str {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap()["id"]
        .as_str()
        .unwrap()
}
async fn admitted(w: &World, request: &Value) -> Value {
    let response = w.submit(request).await;
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert_eq!(status, 202, "{body}");
    body
}

#[tokio::test]
async fn numeric_integers_have_stable_retries_and_nested_scene_intent_across_restart() {
    let (mut w, resource) = fixture().await;
    let level = component(&resource, "level");
    let mut body = request(
        "component",
        level,
        "level.set",
        json!({"level":200.0,"transition_ms":100.0}),
    );
    body["timeout_ms"] = json!(2000.0);
    let accepted = admitted(&w, &body).await;
    let id = accepted["operation_id"].as_str().unwrap();
    let done = w.complete(id).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(
        done["state_expectations"][0]["expected_value"].as_u64(),
        Some(200)
    );
    body["arguments"] = json!({"level":200,"transition_ms":100});
    body["timeout_ms"] = json!(2000);
    assert_eq!(admitted(&w, &body).await["operation_id"], id);
    w.restart().await;
    assert_eq!(admitted(&w, &body).await["operation_id"], id);
    let mut changed = body.clone();
    changed["arguments"]["level"] = json!(201.0);
    assert_eq!(w.submit(&changed).await.status(), 409);
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        1
    );

    let mut scene = request(
        "network",
        NETWORK,
        "scene.store",
        json!({"name":"Whole-valued scene","execution":"host",
        "values":[{"component_id":level,"values":{"level":77.0}},
            {"component_id":component(&resource,"color_temperature"),"values":{"color_temperature_mired":500.0}}]}),
    );
    let accepted = admitted(&w, &scene).await;
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let sid = done["result"]["scene_id"].as_str().unwrap();
    let stored = w.get(&format!("/api/v1/scenes/{sid}")).await;
    assert_eq!(stored["targets"][0]["values"]["level"].as_u64(), Some(77));
    assert_eq!(
        stored["targets"][1]["values"]["color_temperature_mired"].as_u64(),
        Some(500)
    );
    scene["arguments"]["values"][0]["values"]["level"] = json!(77);
    scene["arguments"]["values"][1]["values"]["color_temperature_mired"] = json!(500);
    w.restart().await;
    assert_eq!(
        admitted(&w, &scene).await["operation_id"],
        accepted["operation_id"]
    );
    assert_eq!(
        execute(&w, "scene", sid, "scene.recall", json!({})).await["status"],
        "succeeded"
    );

    // Existing number-valued commands keep their original durable representation.
    let hue = request(
        "component",
        component(&resource, "color_hs"),
        "color.hs.set",
        json!({"hue":180.0,"saturation":50.0}),
    );
    let accepted = admitted(&w, &hue).await;
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    w.restart().await;
    assert_eq!(
        admitted(&w, &hue).await["operation_id"],
        accepted["operation_id"]
    );
}

#[tokio::test]
async fn numeric_integer_fields_reject_fractions_wrong_types_and_out_of_range_values() {
    let (w, resource) = fixture().await;
    let level = component(&resource, "level");
    for (field, values) in [
        (
            "level",
            vec![
                json!(1.5),
                json!(-1.0),
                json!(255.0),
                json!("200"),
                json!(true),
                json!(null),
                json!(1e30),
            ],
        ),
        (
            "transition_ms",
            vec![
                json!(0.1),
                json!(-0.1),
                json!(6553401.0),
                json!("100"),
                json!(true),
            ],
        ),
        (
            "timeout_ms",
            vec![
                json!(2000.5),
                json!(-1.0),
                json!(0.0),
                json!(120001.0),
                json!("2000"),
                json!(true),
                json!(1e30),
            ],
        ),
    ] {
        for value in values {
            let mut body = request("component", level, "level.set", json!({"level":200}));
            if field == "timeout_ms" {
                body[field] = value;
            } else {
                body["arguments"][field] = value;
            }
            let response = w.submit(&body).await;
            assert!(
                matches!(response.status().as_u16(), 400 | 422),
                "{body}: {}",
                response.status()
            );
            tokio::time::sleep(Wait::from_millis(60)).await;
        }
    }
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        0
    );
}

#[tokio::test]
async fn numeric_http_and_websocket_execution_share_integer_identity() {
    let (mut w, resource) = fixture().await;
    let mut body = request(
        "component",
        component(&resource, "level"),
        "level.set",
        json!({"level":0.0}),
    );
    body["timeout_ms"] = json!(2000.0);
    body["expected_revision"] = resource["revision"].clone();
    let operation_id = admitted(&w, &body).await["operation_id"].clone();
    assert!(operation_id.is_string(), "{operation_id}");
    body["arguments"]["level"] = json!(0);
    body["timeout_ms"] = json!(2000);
    let mut upgrade = format!("{}/api/v1/ws", w.url.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    upgrade.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    upgrade
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    let (mut socket, _) = connect_async(upgrade).await.unwrap();
    for id in 1..=2 {
        let rpc_id = id.to_string();
        if id == 2 {
            body["arguments"]["level"] = json!(-0.0);
            body["timeout_ms"] = json!(2000.0);
        }
        socket
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":rpc_id,"method":"operations.submit","params":body})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let reply: Value = tokio::time::timeout(Wait::from_secs(5), async {
            loop {
                let frame = socket.next().await.unwrap().unwrap();
                if let Message::Text(text) = frame {
                    let reply: Value = serde_json::from_str(&text).unwrap();
                    if reply["id"].as_str() == Some(rpc_id.as_str()) {
                        break reply;
                    }
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(reply["result"]["operation_id"], operation_id, "{reply}");
    }
    let done = w.complete(operation_id.as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded");
    socket.close(None).await.unwrap();
    w.restart().await;
    assert_eq!(admitted(&w, &body).await["operation_id"], operation_id);
}
