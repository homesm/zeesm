use super::*;

#[tokio::test]
async fn owned_replay_budget_expires_history_before_item_limit_and_resumes_with_explicit_gap() {
    let w = World::start_reporting(false, 0, 2, 1000).await;
    let before = w.get("/api/v1/resources").await["at"].clone();
    let seq = before["seq"].as_str().unwrap().parse::<u64>().unwrap();
    let began = std::time::Instant::now();
    loop {
        tokio::time::sleep(Wait::from_millis(100)).await;
        let at = w.get("/api/v1/resources").await["at"].clone();
        let distance = at["seq"].as_str().unwrap().parse::<u64>().unwrap() - seq;
        if distance >= 4000 {
            assert!(
                distance < 8192,
                "must exercise byte pressure before the item cap"
            );
            break;
        }
        assert!(began.elapsed() < Wait::from_secs(30));
    }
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
    socket.send(Message::Text(json!({"jsonrpc":"2.0","id":"resume","method":"stream.subscribe","params":{"after":before,"filter":{"kinds":["state"]}}}).to_string().into())).await.unwrap();
    let mut methods = vec![];
    while methods.len() < 4 {
        let message = tokio::time::timeout(Wait::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            assert!(value.get("error").is_none(), "{value}");
            if let Some(method) = value["method"].as_str() {
                methods.push(method.to_owned());
            }
            if value["method"] == "stream.snapshot.page" {
                assert_eq!(
                    value["params"]["data"]["state"].as_object().unwrap().len(),
                    2
                );
            }
        }
    }
    assert_eq!(
        methods,
        [
            "stream.gap",
            "stream.snapshot.begin",
            "stream.snapshot.page",
            "stream.snapshot.end"
        ]
    );
    socket.close(None).await.unwrap();
}
