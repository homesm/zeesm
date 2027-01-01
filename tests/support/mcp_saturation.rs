//! MCP stdio and HTTP under load at the same time as REST, WebSocket and MQTT: every refusal
//! is a documented overload answer, nothing hangs, a steady API client keeps being served,
//! and each connector controls the device again once the load stops.
use super::*;
use crate::mcp_tests::Mcp;
use std::collections::BTreeMap;

/// What each connector answered: `connector status code` with a count.
type Seen = Arc<Mutex<BTreeMap<String, usize>>>;
fn record(seen: &Seen, connector: &str, status: u64, code: &str) {
    *seen
        .lock()
        .unwrap()
        .entry(format!("{connector} {status} {code}"))
        .or_default() += 1;
}
/// The overload answers the connector contracts document; anything else fails the test.
fn documented(key: &str) -> bool {
    let mut parts = key.split(' ');
    let (connector, status, code) = (parts.next(), parts.next(), parts.next());
    matches!(
        (status, code),
        (Some("200" | "202"), Some("ok"))
            | (Some("429"), Some("rate_limit" | "resource_limit"))
            | (Some("503"), Some("unavailable"))
    ) || (
        // Requests that arrive while the connector fetches its signing keys.
        connector.is_some_and(|c| c.starts_with("mcp-http"))
            && status == Some("503")
            && code == Some("authorization_unavailable")
    )
}
async fn timed<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Wait::from_secs(20), future)
        .await
        .expect("a request under load did not complete within 20 s")
}
fn toggle(component: &str) -> Value {
    request("component", component, "switch.toggle", json!({}))
}
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
async fn try_socket(
    w: &World,
    token: &str,
) -> Result<Socket, Box<tokio_tungstenite::tungstenite::Error>> {
    let mut handshake = format!("{}/api/v1/ws", w.url.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    handshake
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    handshake
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    connect_async(handshake)
        .await
        .map(|(socket, _)| socket)
        .map_err(Box::new)
}
async fn socket(w: &World, token: &str) -> Socket {
    try_socket(w, token).await.unwrap()
}
/// One WebSocket request; notifications before its answer are skipped.
async fn ws_call(ws: &mut Socket, id: &str, method: &str, params: Value) -> Value {
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    loop {
        let message = ws.next().await.unwrap().unwrap();
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["id"] == id {
                return value;
            }
        }
    }
}
async fn mcp_http(w: &World, token: &str, name: &str, arguments: Value) -> (u64, String) {
    let response = w
        .client
        .post(format!("{}/mcp", w.url))
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", name)
        .json(&message(
            "2026-07-28",
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        ))
        .send()
        .await
        .unwrap();
    let status = u64::from(response.status().as_u16());
    let body: Value = response.json().await.unwrap();
    if status != 200 {
        return (status, body["code"].as_str().unwrap_or("none").to_owned());
    }
    let result = &body["result"];
    if result["isError"] == true {
        let error = &result["structuredContent"];
        return (
            error["status"].as_u64().unwrap(),
            error["error"]["code"].as_str().unwrap().to_owned(),
        );
    }
    (200, "ok".to_owned())
}

#[cfg(feature = "mqtt")]
#[tokio::test]
async fn mcp_and_every_connector_under_load_answer_within_documented_bounds_and_recover() {
    use super::super::configuration_apply_tests::*;
    use rumqttc::{AsyncClient, MqttOptions, QoS};
    let broker_port = port();
    let _broker = Process(
        Command::new("mosquitto")
            .args(["-p", &broker_port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Mosquitto required; use Dockerfile.test"),
    );
    let mut w = World::start_fixture(false, 0, 20).await;
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!("{config}\n[mqtt]\nenabled=true\nbroker=\"127.0.0.1:{broker_port}\"\n"),
    )
    .unwrap();
    let control: &[&str] = &["read", "control"];
    credentials(
        &mut w,
        &[
            ("rest", control),
            ("socket", control),
            ("steady", control),
            ("helper", control),
        ],
    )
    .await;
    let issuer = Issuer::start().await;
    let (current, mut config) = candidate(&w).await;
    let principal = |subject: &str, scopes: &[&str]| zeesm::config::McpPrincipal {
        subject: subject.into(),
        scopes: scopes.iter().map(|s| (*s).into()).collect(),
        networks: vec![],
        resources: vec![],
    };
    config.mcp = zeesm::config::Mcp {
        enabled: true,
        resource: format!("{}/mcp", w.url),
        issuer: issuer.url.clone(),
        jwks_url: format!("{}/keys", issuer.url),
        jwks_ca_file: None,
        principals: vec![
            principal("integration-client", control),
            principal("steady-client", &["read"]),
        ],
        excluded_networks: vec![],
    };
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let flood = issuer.token(&w, "read control");
    let mut steady_claims = issuer.claims(&w, "read");
    steady_claims["sub"] = json!("steady-client");
    let steady_mcp = signed(
        &issuer.key,
        json!({"alg":"EdDSA","kid":"one","typ":"at+jwt"}),
        steady_claims,
    );
    let (resource, component) = w.component().await;
    let w = Arc::new(w);
    let seen: Seen = Default::default();
    let steady: Seen = Default::default();
    let deadline = tokio::time::Instant::now() + Wait::from_secs(8);
    let mut load = tokio::task::JoinSet::new();
    // REST: four clients alternate inventory pages and toggles as fast as answers return.
    for client in 0..4 {
        let (w, seen, token, component) = (
            w.clone(),
            seen.clone(),
            credential(&w, "rest"),
            component.clone(),
        );
        load.spawn(async move {
            let mut n = client;
            while tokio::time::Instant::now() < deadline {
                n += 1;
                let request = if n % 2 == 0 {
                    w.client
                        .get(format!("{}/api/v1/resources?limit=20", w.url))
                        .bearer_auth(&token)
                } else {
                    w.client
                        .post(format!("{}/api/v1/operations", w.url))
                        .bearer_auth(&token)
                        .json(&toggle(&component))
                };
                let response = timed(request.send()).await.unwrap();
                let status = u64::from(response.status().as_u16());
                let body: Value = timed(response.json()).await.unwrap();
                let code = if status < 300 {
                    "ok"
                } else {
                    body["code"].as_str().unwrap_or("none")
                };
                record(&seen, "rest", status, code);
            }
        });
    }
    // MCP HTTP: four sessions of one subject list devices and toggle.
    for client in 0..4 {
        let (w, seen, token, component) =
            (w.clone(), seen.clone(), flood.clone(), component.clone());
        load.spawn(async move {
            let mut n = client;
            while tokio::time::Instant::now() < deadline {
                n += 1;
                let (status, code) = if n % 2 == 0 {
                    timed(mcp_http(&w, &token, "list_devices", json!({"limit":20}))).await
                } else {
                    timed(mcp_http(
                        &w,
                        &token,
                        "execute",
                        json!({"request":toggle(&component)}),
                    ))
                    .await
                };
                record(&seen, "mcp-http", status, &code);
            }
        });
    }
    // MCP stdio: one helper within its 20-frame input rate, reading state and toggling.
    {
        let (w, seen, component, resource) =
            (w.clone(), seen.clone(), component.clone(), resource.clone());
        load.spawn(async move {
            let path = w.dir.path().join("helper.token");
            let mut helper = Mcp::start_token(&w, &path, "2026-07-28").await;
            let mut id = 10;
            while tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Wait::from_millis(70)).await;
                id += 1;
                let (name, arguments) = if id % 2 == 0 {
                    ("read_state", json!({"resource_id":resource}))
                } else {
                    ("execute", json!({"request":toggle(&component)}))
                };
                let reply = timed(helper.rpc(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}}))).await;
                let result = &reply["result"];
                if result["isError"] == true {
                    let error = &result["structuredContent"];
                    record(
                        &seen,
                        "mcp-stdio",
                        error["status"].as_u64().unwrap(),
                        error["error"]["code"].as_str().unwrap(),
                    );
                } else {
                    assert!(result["structuredContent"].is_object(), "{reply}");
                    record(&seen, "mcp-stdio", 200, "ok");
                }
            }
        });
    }
    // WebSocket: one connection with a state subscription, sending state requests in bursts
    // of 50 before reading their answers.
    {
        let (w, seen, token, resource) = (
            w.clone(),
            seen.clone(),
            credential(&w, "socket"),
            resource.clone(),
        );
        load.spawn(async move {
            let mut ws = socket(&w, &token).await;
            let subscribed = timed(ws_call(&mut ws, "s", "stream.subscribe", json!({"filter":{"resources":[resource],"kinds":["state"]}}))).await;
            assert!(subscribed["result"]["subscription_id"].is_string(), "{subscribed}");
            let mut n = 0;
            while tokio::time::Instant::now() < deadline {
                let mut waiting = std::collections::BTreeSet::new();
                for _ in 0..50 {
                    n += 1;
                    let id = format!("r{n}");
                    let request = json!({"jsonrpc":"2.0","id":id,"method":"state.get","params":{"resource_id":resource}});
                    ws.send(Message::Text(request.to_string().into())).await.unwrap();
                    waiting.insert(id);
                }
                let mut replies = vec![];
                while !waiting.is_empty() {
                    let message = timed(ws.next()).await.unwrap().unwrap();
                    if let Message::Text(text) = message {
                        let value: Value = serde_json::from_str(&text).unwrap();
                        if value["id"].as_str().is_some_and(|id| waiting.remove(id)) {
                            replies.push(value);
                        }
                    }
                }
                for reply in replies {
                if reply["error"].is_object() {
                    assert_eq!(reply["error"]["code"], -32000, "{reply}");
                    let data = &reply["error"]["data"];
                    let status = match data["code"].as_str() {
                        Some("rate_limit" | "resource_limit") => 429,
                        Some("unavailable") => 503,
                        _ => 0,
                    };
                    record(&seen, "websocket", status, data["code"].as_str().unwrap_or("none"));
                } else {
                    record(&seen, "websocket", 200, "ok");
                }
                }
            }
        });
    }
    // MQTT: toggles published at about 50 a second.
    let mut options = MqttOptions::new(
        format!("zeesm-load-{}", Uuid::new_v4()),
        "127.0.0.1",
        broker_port,
    );
    options.set_keep_alive(Wait::from_secs(10));
    let (broker, mut events) = AsyncClient::new(options, 64);
    let polling = tokio::spawn(async move { while events.poll().await.is_ok() {} });
    let ieee = w.get(&format!("/api/v1/resources/{resource}")).await["external_ids"]["ieee"]
        .as_str()
        .unwrap()
        .to_owned();
    let topic = format!("zeesm/{NETWORK}/{ieee}/set");
    {
        let (broker, topic) = (broker.clone(), topic.clone());
        load.spawn(async move {
            while tokio::time::Instant::now() < deadline {
                broker
                    .publish(&topic, QoS::AtMostOnce, false, r#"{"state":"TOGGLE"}"#)
                    .await
                    .unwrap();
                tokio::time::sleep(Wait::from_millis(20)).await;
            }
        });
    }
    // Steady clients: an API credential and a second MCP subject, four requests a second.
    {
        let (w, steady, token) = (w.clone(), steady.clone(), credential(&w, "steady"));
        load.spawn(async move {
            while tokio::time::Instant::now() < deadline {
                let started = tokio::time::Instant::now();
                let response = timed(
                    w.client
                        .get(format!("{}/api/v1/health", w.url))
                        .bearer_auth(&token)
                        .send(),
                )
                .await
                .unwrap();
                let status = u64::from(response.status().as_u16());
                let body: Value = timed(response.json()).await.unwrap();
                record(
                    &steady,
                    "rest",
                    status,
                    body["code"].as_str().unwrap_or("ok"),
                );
                tokio::time::sleep_until(started + Wait::from_millis(250)).await;
            }
        });
    }
    {
        let (w, seen, token) = (w.clone(), seen.clone(), steady_mcp.clone());
        load.spawn(async move {
            while tokio::time::Instant::now() < deadline {
                let started = tokio::time::Instant::now();
                let (status, code) = timed(mcp_http(&w, &token, "list_networks", json!({}))).await;
                record(&seen, "mcp-http-steady", status, &code);
                tokio::time::sleep_until(started + Wait::from_millis(250)).await;
            }
        });
    }
    while let Some(task) = load.join_next().await {
        task.unwrap();
    }
    let seen = seen.lock().unwrap().clone();
    let steady = steady.lock().unwrap().clone();
    eprintln!("answers under load: {seen:?}; steady API: {steady:?}");
    for key in seen.keys() {
        assert!(
            documented(key),
            "undocumented answer under load: {key} in {seen:?}"
        );
    }
    // The load reached the documented bounds of the request-rate limits it shares.
    for connector in ["rest", "mcp-http", "websocket"] {
        assert!(
            seen.keys()
                .any(|k| k.starts_with(&format!("{connector} 429"))),
            "{connector} load stayed below its bounds: {seen:?}"
        );
        assert!(
            seen.contains_key(&format!("{connector} 200 ok"))
                || seen.contains_key(&format!("{connector} 202 ok")),
            "{connector} was starved: {seen:?}"
        );
    }
    assert!(seen.contains_key("mcp-stdio 200 ok"), "{seen:?}");
    // A client within its own budget is served throughout: every request succeeds, at least
    // one for each second of load.
    assert_eq!(
        steady.keys().collect::<Vec<_>>(),
        vec!["rest 200 ok"],
        "{steady:?}"
    );
    assert!(steady["rest 200 ok"] >= 8, "{steady:?}");

    // Once the load stops, queued work drains and every connector controls the device again.
    let drained = tokio::time::Instant::now() + Wait::from_secs(60);
    loop {
        let runtime = w.get("/api/v1/runtime").await;
        if runtime["operations"]["active"] == 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < drained,
            "work queued under load did not drain: {}",
            runtime["operations"]
        );
        tokio::time::sleep(Wait::from_millis(500)).await;
    }
    let observed = |w: Arc<World>, resource: String| async move {
        w.get(&format!("/api/v1/resources/{resource}/state")).await["items"][0]["observation"]
            ["value"]
            .clone()
    };
    let set = |on: bool| request("component", &component, "switch.set", json!({"on":on}));
    let done = w
        .complete(
            w.submit_settled(&set(false))
                .await
                .json::<Value>()
                .await
                .unwrap()["operation_id"]
                .as_str()
                .unwrap(),
        )
        .await;
    assert_eq!(done["status"], "succeeded", "REST after load: {done}");
    let receipt = tool(
        &w,
        &flood,
        "2026-07-28",
        "execute",
        json!({"request":set(true)}),
    )
    .await;
    let id = receipt["result"]["structuredContent"]["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("MCP HTTP after load: {receipt}"));
    assert_eq!(w.complete(id).await["status"], "succeeded");
    assert_eq!(observed(w.clone(), resource.clone()).await, true);
    let mut helper = Mcp::start_token(&w, &w.dir.path().join("helper.token"), "2026-07-28").await;
    let reply = helper.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"execute","arguments":{"request":set(false)}}})).await;
    let id = reply["result"]["structuredContent"]["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("MCP stdio after load: {reply}"));
    assert_eq!(w.complete(id).await["status"], "succeeded");
    assert_eq!(observed(w.clone(), resource.clone()).await, false);
    // The load spent this WebSocket principal's request budget, which refills completely within
    // two seconds (40 requests at 20 a second, src/limits.rs). Like the REST client above, the
    // client takes "retry later" (HTTP 429 at the upgrade, rate_limit for a call) as an answer to
    // retry within that time; a refusal after it fails the test.
    let refilled = tokio::time::Instant::now() + Wait::from_secs(2);
    let token = credential(&w, "socket");
    let mut ws = loop {
        match try_socket(&w, &token).await.map_err(|error| *error) {
            Ok(ws) => break ws,
            Err(tokio_tungstenite::tungstenite::Error::Http(response))
                if response.status() == 429 && tokio::time::Instant::now() < refilled =>
            {
                tokio::time::sleep(Wait::from_millis(100)).await;
            }
            Err(error) => panic!("WebSocket upgrade after load: {error}"),
        }
    };
    let reply = loop {
        let reply = ws_call(&mut ws, "after", "operations.submit", set(true)).await;
        if reply["error"]["data"]["code"] != "rate_limit" || tokio::time::Instant::now() >= refilled
        {
            break reply;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    };
    let id = reply["result"]["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("WebSocket after load: {reply}"));
    assert_eq!(w.complete(id).await["status"], "succeeded");
    broker
        .publish(&topic, QoS::AtLeastOnce, false, r#"{"state":"OFF"}"#)
        .await
        .unwrap();
    let mqtt = tokio::time::Instant::now() + Wait::from_secs(10);
    while observed(w.clone(), resource.clone()).await != false {
        assert!(
            tokio::time::Instant::now() < mqtt,
            "MQTT after load did not switch off"
        );
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    polling.abort();
}
