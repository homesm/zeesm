use super::*;

async fn connect(
    w: &World,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let mut request = (w.url.replace("http://", "ws://") + "/api/v1/ws")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    request
        .headers_mut()
        .insert("sec-websocket-protocol", "zeesm.v1".parse().unwrap());
    connect_async(request).await.unwrap().0
}

#[tokio::test]
async fn frozen_websocket_snapshot_keeps_one_cursor_across_mutation_and_releases_abandoned_delivery()
 {
    let w = World::start_extra(
        false,
        0,
        1000,
        200,
        false,
        &["--workload", "twelve-properties"],
    )
    .await;
    let resources = mixed_workload_tests::all(&w, "resources").await;
    let selected = resources[0]["id"].as_str().unwrap();
    let original = resources[0]["name"].clone();
    let mut socket = connect(&w).await;
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":"frozen","method":"stream.subscribe","params":{}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let mut cursor = Value::Null;
    let mut count = 0;
    let mut state_count = 0;
    let mut pages = 0;
    let mut found = false;
    loop {
        let message = tokio::time::timeout(Wait::from_secs(10), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match message {
            Message::Ping(value) => socket.send(Message::Pong(value)).await.unwrap(),
            Message::Text(text) => {
                assert!(text.len() <= 256 * 1024);
                let value: Value = serde_json::from_str(&text).unwrap();
                assert!(value.get("error").is_none(), "{value}");
                match value["method"].as_str() {
                    Some("stream.snapshot.begin") => {
                        cursor = value["params"]["at"].clone();
                        assert_eq!(
                            execute(
                                &w,
                                "resource",
                                selected,
                                "device.settings",
                                json!({"name":"Renamed during snapshot"})
                            )
                            .await["status"],
                            "succeeded"
                        );
                        assert_eq!(
                            w.get(&format!("/api/v1/resources/{selected}")).await["name"],
                            "Renamed during snapshot"
                        );
                    }
                    Some("stream.snapshot.page") => {
                        pages += 1;
                        let data = &value["params"]["data"];
                        assert_eq!(data["at"], cursor);
                        count += data["resources"].as_array().unwrap().len();
                        state_count += data["state"].as_object().unwrap().len();
                        for resource in data["resources"].as_array().unwrap() {
                            if resource["id"] == selected {
                                assert_eq!(resource["name"], original);
                                found = true;
                            }
                        }
                    }
                    Some("stream.snapshot.end") => {
                        assert_eq!(value["params"]["at"], cursor);
                        break;
                    }
                    Some("stream.change") => panic!("change interleaved into frozen snapshot"),
                    Some("stream.gap") => panic!("snapshot failed to deliver"),
                    _ => {}
                }
            }
            Message::Close(_) => panic!("snapshot disconnected"),
            _ => {}
        }
    }
    assert!(found && pages > 1);
    assert_eq!((count, state_count), (1000, 12000));
    drop(socket);
    // Close after the subscription receipt without consuming its page stream.
    // A following subscriber must be able to obtain a fresh snapshot slot.
    for pass in 0..3 {
        let mut socket = connect(&w).await;
        socket
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":"abandon","method":"stream.subscribe","params":{}})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        loop {
            let message = tokio::time::timeout(Wait::from_secs(10), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let Message::Text(text) = message {
                let value: Value = serde_json::from_str(&text).unwrap();
                assert!(value.get("error").is_none(), "pass {pass}: {value}");
                if value["id"] == "abandon" {
                    assert_eq!(value["result"]["mode"], "snapshot");
                    break;
                }
            }
        }
        drop(socket);
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    assert_eq!(w.get("/api/v1/health").await["process"], "ready");
}

#[tokio::test]
async fn websocket_snapshot_kinds_exclude_unrequested_collections_and_state() {
    let w = World::start(false).await;
    let (resource, component) = w.component().await;
    let resources = w.get("/api/v1/resources").await;
    let destination = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] != resource)
        .unwrap()["components"][0]["id"]
        .clone();
    let binding = execute(
        &w,
        "network",
        NETWORK,
        "binding.set",
        json!({"source":component,"cluster":6,"destination":{"kind":"component","id":destination}}),
    )
    .await;
    assert_eq!(binding["status"], "succeeded");
    let group = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"View group","zigbee_group_id":91,"members":[component]}),
    )
    .await;
    assert_eq!(group["status"], "succeeded");
    let scene = execute(&w,"network",NETWORK,"scene.store",json!({"name":"View scene","execution":"host","values":[{"component_id":component,"values":{"on":true}}]})).await;
    assert_eq!(scene["status"], "succeeded");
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
    let (mut ws, _) = connect_async(upgrade).await.unwrap();
    for (kinds, expected) in [
        (
            json!(["resource.upsert", "resource.removed"]),
            [2, 0, 0, 0, 0, 0],
        ),
        (json!(["network"]), [0, 1, 0, 0, 0, 0]),
        (json!(["state"]), [0, 0, 0, 0, 0, 2]),
        (json!(["group.upsert"]), [0, 0, 1, 0, 0, 0]),
        (json!(["binding.upsert"]), [0, 0, 0, 1, 0, 0]),
        (json!(["scene.removed"]), [0, 0, 0, 0, 1, 0]),
        (json!(["operation", "event"]), [0, 0, 0, 0, 0, 0]),
        (json!([]), [2, 1, 1, 1, 1, 2]),
    ] {
        ws.send(Message::Text(json!({"jsonrpc":"2.0","id":"view","method":"stream.subscribe","params":{"filter":{"kinds":kinds}}}).to_string().into())).await.unwrap();
        let mut sid = Value::Null;
        let mut counts = [0; 6];
        loop {
            let Message::Text(text) = tokio::time::timeout(Wait::from_secs(5), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
            else {
                continue;
            };
            let message: Value = serde_json::from_str(&text).unwrap();
            assert!(message.get("error").is_none(), "{message}");
            if message["id"] == "view" {
                sid = message["result"]["subscription_id"].clone();
            }
            if message["method"] == "stream.snapshot.page" {
                let page = &message["params"]["data"];
                for (index, key) in ["resources", "networks", "groups", "bindings", "scenes"]
                    .into_iter()
                    .enumerate()
                {
                    counts[index] += page[key].as_array().unwrap().len();
                }
                counts[5] += page["state"].as_object().unwrap().len();
            }
            if message["method"] == "stream.snapshot.end" {
                break;
            }
        }
        assert_eq!(counts, expected, "kinds={kinds}, resource={resource}");
        assert!(sid.is_string());
        ws.send(Message::Text(json!({"jsonrpc":"2.0","id":"off","method":"stream.unsubscribe","params":{"subscription_id":sid}}).to_string().into())).await.unwrap();
        tokio::time::sleep(Wait::from_millis(75)).await;
    }
}
