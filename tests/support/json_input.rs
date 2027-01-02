use super::*;
pub(super) fn nested(count: usize) -> Value {
    (0..count).fold(json!(0), |value, _| json!([value]))
}
#[tokio::test]
async fn http_and_websocket_reject_excessive_json_nesting_before_dispatch_and_recover() {
    let w = World::start(false).await;
    let (_, component) = w.component().await;
    let mut body = request(
        "component",
        &component,
        "switch.set",
        json!({"on":true,"extra":nested(31)}),
    );
    let denied = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        denied.status(),
        401,
        "authentication precedes JSON inspection"
    );
    let rejected = w.submit(&body).await;
    assert_eq!(rejected.status(), 400);
    let error: Value = rejected.json().await.unwrap();
    assert_eq!(error["code"], "invalid_request");
    assert_eq!(error["message"], "JSON nesting exceeds 32");
    // Exactly 32 levels reaches the shared operation schema, which rejects the extra argument.
    body["arguments"]["extra"] = nested(30);
    let bounded = w.submit(&body).await;
    assert_eq!(bounded.status(), 422);
    assert_eq!(
        bounded.json::<Value>().await.unwrap()["code"],
        "invalid_arguments"
    );
    assert!(
        w.get("/api/v1/operations").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let huge = " ".repeat(256 * 1024 + 1);
    let rejected = w
        .client
        .post(format!("{}/api/v1/session", w.url))
        .bearer_auth(&w.token)
        .body(huge)
        .send()
        .await
        .unwrap();
    assert_eq!(
        rejected.status(),
        413,
        "even handlers without JSON arguments enforce the body budget"
    );
    // Chunk boundaries and absent Content-Length must not bypass the limit.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(w.url.trim_start_matches("http://"))
        .await
        .unwrap();
    let data = serde_json::to_vec(&nested(33)).unwrap();
    let mut request = format!("POST /api/v1/session HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",w.token).into_bytes();
    for chunk in data.chunks(3) {
        request.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        request.extend_from_slice(chunk);
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"0\r\n\r\n");
    stream.write_all(&request).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Wait::from_secs(5), stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    assert!(response.contains("JSON nesting exceeds 32"));
    let mut handshake = (w.url.replace("http:", "ws:") + "/api/v1/ws")
        .into_client_request()
        .unwrap();
    handshake.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    handshake
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    let (mut socket, _) = connect_async(handshake).await.unwrap();
    for (levels, accepted) in [(31, false), (30, true)] {
        socket.send(Message::Text(json!({"jsonrpc":"2.0","id":"depth","method":"server.info","params":{"test":nested(levels)}}).to_string().into())).await.unwrap();
        loop {
            match tokio::time::timeout(Wait::from_secs(5), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
            {
                Message::Ping(payload) => socket.send(Message::Pong(payload)).await.unwrap(),
                Message::Text(text) => {
                    let message: Value = serde_json::from_str(&text).unwrap();
                    if accepted {
                        assert!(message.get("result").is_some(), "{message}");
                    } else {
                        assert_eq!(message["error"]["message"], "JSON nesting exceeds 32");
                        assert!(message["id"].is_null());
                    }
                    break;
                }
                other => panic!("unexpected {other:?}"),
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
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        1
    );
}
