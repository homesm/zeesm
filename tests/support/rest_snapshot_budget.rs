use super::*;

#[tokio::test]
async fn rest_snapshot_reservations_share_stream_admission_and_leave_control_available() {
    let w = World::start(false).await;
    let (_, component) = w.component().await;
    let first = w.get("/api/v1/resources?limit=1").await;
    let second = w.get("/api/v1/profiles?limit=1").await;
    assert!(first["next_cursor"].is_string() && second["next_cursor"].is_string());
    let blocked = w
        .client
        .get(format!("{}/api/v1/resources", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        blocked.json::<Value>().await.unwrap()["code"],
        "resource_limit"
    );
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
    let mut socket = connect_async(request).await.unwrap().0;
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":"held","method":"stream.subscribe","params":{}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    loop {
        let message = tokio::time::timeout(Wait::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            let reply: Value = serde_json::from_str(&text).unwrap();
            if reply["id"] == "held" {
                assert_eq!(reply["error"]["data"]["code"], "resource_limit", "{reply}");
                break;
            }
        }
    }
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    let last = w
        .get(&format!(
            "/api/v1/resources?cursor={}",
            first["next_cursor"].as_str().unwrap()
        ))
        .await;
    assert!(last["next_cursor"].is_null());
    assert_eq!(last["snapshot_id"], first["snapshot_id"]);
    assert_eq!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let done = w
        .get(&format!(
            "/api/v1/profiles?cursor={}",
            second["next_cursor"].as_str().unwrap()
        ))
        .await;
    assert!(done["next_cursor"].is_null());
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":"available","method":"stream.subscribe","params":{}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    loop {
        let message = tokio::time::timeout(Wait::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            let reply: Value = serde_json::from_str(&text).unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            if reply["method"] == "stream.snapshot.end" {
                break;
            }
        }
    }
    drop(socket);
    // An abandoned REST cursor expires and releases its slot and byte ownership.
    let abandoned = w.get("/api/v1/resources?limit=1").await;
    tokio::time::sleep(Wait::from_secs(11)).await;
    let expired = w
        .client
        .get(format!(
            "{}/api/v1/resources?cursor={}",
            w.url,
            abandoned["next_cursor"].as_str().unwrap()
        ))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(expired.status(), StatusCode::GONE);
    assert_eq!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
