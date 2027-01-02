use super::*;

#[tokio::test]
async fn decoded_request_budget_rejects_amplification_before_durable_admission_and_recovers() {
    let w = World::start(false).await;
    let (_, component) = w.component().await;
    let arguments = (0..9000)
        .map(|i| (format!("p{i}"), json!({})))
        .collect::<serde_json::Map<String, Value>>();
    let mut body = request(
        "component",
        &component,
        "switch.toggle",
        Value::Object(arguments),
    );
    assert!(serde_json::to_vec(&body).unwrap().len() < 256 * 1024);
    for _ in 0..3 {
        let response = w.submit(&body).await;
        assert_eq!(response.status(), 429);
        let error: Value = response.json().await.unwrap();
        assert_eq!(error["code"], "resource_limit");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("application request byte budget")
        );
    }
    let mut handshake = format!("{}/api/v1/ws", w.url.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    handshake.headers_mut().insert(
        "authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    handshake
        .headers_mut()
        .insert("sec-websocket-protocol", "zeesm.v1".parse().unwrap());
    let (mut ws, _) = connect_async(handshake).await.unwrap();
    let method = "operations.submit";
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":method,"method":method,"params":body})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let response: Value = tokio::time::timeout(Wait::from_secs(3), async {
        loop {
            match ws.next().await.unwrap().unwrap() {
                Message::Text(text) => break serde_json::from_str(&text).unwrap(),
                Message::Ping(_) | Message::Pong(_) => continue,
                other => panic!("unexpected WebSocket message: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(response["id"], method);
    assert_eq!(response["error"]["data"]["code"], "resource_limit");
    assert!(
        w.get("/api/v1/operations").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        0
    );
    body["arguments"] = json!({});
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded");
    assert_eq!(done["result"]["actuations"], 1);
    assert_eq!(
        w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],
        accepted["operation_id"]
    );
}
