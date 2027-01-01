use super::*;

pub(super) async fn all(w: &World, collection: &str) -> Vec<Value> {
    let mut items = vec![];
    let mut cursor = None::<String>;
    loop {
        let page = w
            .get(&format!(
                "/api/v1/{collection}?limit=250{}",
                cursor
                    .as_ref()
                    .map(|c| format!("&cursor={c}"))
                    .unwrap_or_default()
            ))
            .await;
        assert!(serde_json::to_vec(&page).unwrap().len() <= 256 * 1024);
        items.extend(page["items"].as_array().unwrap().iter().cloned());
        cursor = page["next_cursor"].as_str().map(String::from);
        if cursor.is_none() {
            return items;
        }
        tokio::time::sleep(Wait::from_millis(55)).await;
    }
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
fn reading<'a>(state: &'a Value, id: &str, property: &str) -> &'a Value {
    &state["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["path"] == format!("{id}/{property}"))
        .unwrap()["observation"]["value"]
}
#[tokio::test]
async fn twelve_property_devices_page_within_wire_limits_and_keep_color_state_independent() {
    for count in [250, 1000] {
        eprintln!("checking {count} devices with twelve observed properties each");
        let mut w = World::start_extra(
            false,
            0,
            count,
            200,
            false,
            &["--workload", "twelve-properties"],
        )
        .await;
        let resources = all(&w, "resources").await;
        assert_eq!(resources.len(), count);
        assert_eq!(
            resources
                .iter()
                .map(|r| r["id"].as_str().unwrap())
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            count
        );
        for resource in &resources {
            let properties = resource["components"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|c| c["capabilities"].as_array().unwrap())
                .map(|c| c["properties"].as_object().unwrap().len())
                .sum::<usize>();
            assert_eq!(properties, 12, "{}", resource["profile_id"]);
        }
        let state = snapshot_state(&w).await;
        assert_eq!(state.len(), count * 12);
        assert!(state.values().all(|v| !v["value"].is_null()));
        let first = &resources[0];
        let second = &resources[1];
        let first_xy = component(first, "color_xy");
        let second_xy = component(second, "color_xy");
        let state_path =
            |r: &Value| format!("/api/v1/resources/{}/state", r["id"].as_str().unwrap());
        let before = w.get(&state_path(second)).await;
        let initial_x = reading(&before, second_xy, "color_x").clone();
        assert_eq!(
            execute(
                &w,
                "component",
                first_xy,
                "color.xy.set",
                json!({"x":0.1,"y":0.2})
            )
            .await["status"],
            "succeeded"
        );
        assert_eq!(
            execute(&w, "component", second_xy, "device.read", json!({})).await["status"],
            "succeeded"
        );
        let unchanged = w.get(&state_path(second)).await;
        assert_eq!(reading(&unchanged, second_xy, "color_x"), &initial_x);
        w.restart().await;
        let restored = w.get(&state_path(first)).await;
        assert!((reading(&restored, first_xy, "color_x").as_f64().unwrap() - 0.1).abs() < 0.00002);
        assert_eq!(restored["items"].as_array().unwrap().len(), 12);
        assert_eq!(
            w.get(&format!(
                "/api/v1/resources/{}",
                second["id"].as_str().unwrap()
            ))
            .await["components"],
            second["components"]
        );
    }
}

async fn snapshot_state(w: &World) -> serde_json::Map<String, Value> {
    let mut upgrade = (w.url.replace("http://", "ws://") + "/api/v1/ws")
        .into_client_request()
        .unwrap();
    upgrade.headers_mut().insert(
        "authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    upgrade
        .headers_mut()
        .insert("sec-websocket-protocol", "zeesm.v1".parse().unwrap());
    let (mut socket, _) = connect_async(upgrade).await.unwrap();
    socket.send(Message::Text(json!({"jsonrpc":"2.0","id":"states","method":"stream.subscribe","params":{"filter":{"kinds":["state"]}}}).to_string().into())).await.unwrap();
    let mut result = serde_json::Map::new();
    let mut at = Value::Null;
    loop {
        let message = tokio::time::timeout(Wait::from_secs(10), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match message {
            Message::Ping(bytes) => socket.send(Message::Pong(bytes)).await.unwrap(),
            Message::Text(text) => {
                assert!(text.len() <= 256 * 1024);
                let value: Value = serde_json::from_str(&text).unwrap();
                assert!(value.get("error").is_none(), "{value}");
                match value["method"].as_str() {
                    Some("stream.snapshot.begin") => at = value["params"]["at"].clone(),
                    Some("stream.snapshot.page") => {
                        let page = &value["params"]["data"];
                        assert_eq!(page["at"], at);
                        assert!(page["resources"].as_array().unwrap().is_empty());
                        for (key, value) in page["state"].as_object().unwrap() {
                            assert!(result.insert(key.clone(), value.clone()).is_none());
                        }
                    }
                    Some("stream.snapshot.end") => {
                        assert_eq!(value["params"]["at"], at);
                        socket.close(None).await.unwrap();
                        return result;
                    }
                    Some("stream.change") => panic!("live state interleaved with snapshot"),
                    _ => {}
                }
            }
            Message::Close(_) => panic!("snapshot closed before completion"),
            _ => {}
        }
    }
}
