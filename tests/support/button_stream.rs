use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};
pub type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
pub async fn connect(url: &str, token: &str) -> Socket {
    let mut request = (url.replace("http:", "ws:") + "/api/v1/ws")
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
pub async fn next(socket: &mut Socket) -> Value {
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(8), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            Message::Ping(payload) => socket.send(Message::Pong(payload)).await.unwrap(),
            other => panic!("unexpected event stream message {other:?}"),
        }
    }
}
pub async fn subscribe(socket: &mut Socket, params: Value) -> Value {
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":"events","method":"stream.subscribe","params":params})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    loop {
        let message = next(socket).await;
        assert!(message.get("error").is_none(), "{message}");
        if message["method"] == "stream.snapshot.end" {
            return message["params"]["at"].clone();
        }
        if message["id"] == "events" && message["result"]["mode"] == "replay" {
            return Value::Null;
        }
    }
}
pub async fn events(socket: &mut Socket, count: usize) -> Vec<Value> {
    let mut events = vec![];
    while events.len() < count {
        let message = next(socket).await;
        assert_ne!(message["method"], "stream.gap", "{message}");
        if message["method"] == "stream.change" {
            let change = message["params"]["change"].clone();
            assert_eq!(change["kind"], "event");
            events.push(change);
        }
    }
    events
}
