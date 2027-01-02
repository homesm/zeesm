use super::*;
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(w: &World, token: &str) -> Socket {
    let mut request = (w.url.replace("http:", "ws:") + "/api/v1/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    request
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    connect_async(request).await.unwrap().0
}
async fn next(socket: &mut Socket) -> Value {
    loop {
        match tokio::time::timeout(Wait::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            Message::Ping(payload) => socket.send(Message::Pong(payload)).await.unwrap(),
            other => panic!("unexpected message {other:?}"),
        }
    }
}
async fn snapshot(socket: &mut Socket, filter: Value) -> Value {
    socket.send(Message::Text(json!({"jsonrpc":"2.0","id":"subscribe","method":"stream.subscribe","params":{"filter":filter}}).to_string().into())).await.unwrap();
    loop {
        let value = next(socket).await;
        assert!(value.get("error").is_none(), "{value}");
        if value["method"] == "stream.snapshot.end" {
            return value["params"]["at"].clone();
        }
    }
}
fn check_change(message: &Value, resource: &Value) -> String {
    let change = &message["params"]["change"];
    assert_eq!(change["kind"], "state");
    assert!(
        resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == change["target"]["id"]),
        "report escaped its selected device/network: {message}"
    );
    assert!(change.get("owner_resource").is_none());
    let update = &change["data"]["changes"][0];
    let path = update["path"].as_str().unwrap();
    assert_eq!(path.split_once('/').unwrap().0, change["target"]["id"]);
    if path.ends_with("/on") {
        assert_eq!(update["observation"]["value"], true);
    }
    path.to_owned()
}
async fn through_barrier(socket: &mut Socket, resource: &Value) -> usize {
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":"barrier","method":"server.info","params":{}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let mut changes = 0;
    loop {
        let message = next(socket).await;
        assert!(message.get("error").is_none(), "{message}");
        if message["id"] == "barrier" {
            return changes;
        }
        if message["method"] == "stream.change" {
            check_change(&message, resource);
            changes += 1;
        }
    }
}
async fn readings(socket: &mut Socket, resource: &Value) {
    let mut seen = std::collections::BTreeSet::new();
    while seen.len() < 12 {
        let message = next(socket).await;
        assert!(message.get("error").is_none(), "{message}");
        if message["method"] == "stream.change" {
            assert!(
                seen.insert(check_change(&message, resource)),
                "duplicate report in one command response"
            );
        }
    }
    assert!(seen.iter().any(|p| p.ends_with("/on")));
}

#[tokio::test]
async fn scoped_live_and_replayed_reports_stay_in_their_network_and_revocation_closes_delivery() {
    tokio::time::timeout(Wait::from_secs(50),async {
        let (mut w, networks, _emulators) = multiple_network_tests::start_four(0).await;
        let resources = mixed_workload_tests::all(&w,"resources").await;
        let selected = networks.iter().map(|network|resources.iter().find(|r|r["network_id"]==*network && r["external_ids"]["ieee"]=="0x00124b0000000001").unwrap()).collect::<Vec<_>>();
        let components = selected.iter().map(|r|r["components"].as_array().unwrap().iter().find(|c|c["capabilities"].as_array().unwrap().iter().any(|cap|cap["commands"].get("switch.set").is_some())).unwrap()["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        let token = w.grant("single-reader",&["read"],&[selected[0]["id"].as_str().unwrap()]).await;
        multiple_network_tests::networks_ready(&w,4).await;
        let mut sockets = vec![];
        let mut cursors = vec![];
        for network in &networks {
            let mut socket = connect(&w,&w.token).await;
            cursors.push(snapshot(&mut socket,json!({"networks":[network],"kinds":["state"]})).await);
            sockets.push(socket);
        }
        let mut reader = connect(&w,&token).await;
        snapshot(&mut reader,json!({"kinds":["state"]})).await;
        for component in &components {
            assert_eq!(execute(&w,"component",component,"switch.set",json!({"on":true})).await["status"],"succeeded");
        }
        for (socket,resource) in sockets.iter_mut().zip(&selected) {
            readings(socket,resource).await;
            assert_eq!(through_barrier(socket,resource).await,0);
        }
        readings(&mut reader,selected[0]).await;
        assert_eq!(through_barrier(&mut reader,selected[0]).await,0);
        // A new connection requests exactly the same history under a network filter.
        let mut replay = connect(&w,&w.token).await;
        replay.send(Message::Text(json!({"jsonrpc":"2.0","id":"replay","method":"stream.subscribe","params":{"after":cursors[2],"filter":{"networks":[networks[2]],"kinds":["state"]}}}).to_string().into())).await.unwrap();
        readings(&mut replay,selected[2]).await;
        assert_eq!(through_barrier(&mut replay,selected[2]).await,0);
        assert_eq!(w.client.post(format!("{}/api/v1/credentials/single-reader/revoke",w.url)).bearer_auth(&w.token).json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).send().await.unwrap().status(),202);
        execute(&w,"component",&components[0],"switch.set",json!({"on":false})).await;
        let ended = tokio::time::timeout(Wait::from_secs(5),async {
            loop {
                match reader.next().await {
                    Some(Ok(Message::Text(text))) => {
                        let message: Value = serde_json::from_str(&text).unwrap();
                        assert_ne!(message["method"],"stream.change","revoked reader received telemetry");
                    }
                    Some(Ok(Message::Ping(payload))) => {let _=reader.send(Message::Pong(payload)).await;}
                    Some(Ok(Message::Close(_)))|None|Some(Err(_)) => break,
                    _ => {}
                }
            }
        }).await;
        assert!(ended.is_ok(),"revoked subscription stayed open");
    }).await.expect("scoped stream E2E exceeded deadline");
}
