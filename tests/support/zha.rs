use super::*;
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
pub(super) struct Peer {
    socket: Socket,
}
impl Peer {
    pub(super) async fn connect(w: &World, token: &str) -> Self {
        let mut req = format!("{}/api/v1/zha/ws", w.url.replace("http://", "ws://"))
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        req.headers_mut()
            .insert("sec-websocket-protocol", "zeesm.zha.v1".parse().unwrap());
        let (socket, response) = connect_async(req).await.unwrap();
        assert_eq!(response.headers()["sec-websocket-protocol"], "zeesm.zha.v1");
        Self { socket }
    }
    pub(super) async fn next(&mut self) -> Value {
        tokio::time::timeout(Wait::from_secs(5), async {
            loop {
                match self.socket.next().await.unwrap().unwrap() {
                    Message::Text(t) => return serde_json::from_str(&t).unwrap(),
                    Message::Ping(p) => self.socket.send(Message::Pong(p)).await.unwrap(),
                    _ => {}
                }
            }
        })
        .await
        .unwrap()
    }
    pub(super) async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = Uuid::new_v4().to_string();
        self.socket
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        loop {
            let r = self.next().await;
            if r["id"] == id {
                return r;
            }
        }
    }
    pub(super) async fn hello(&mut self) {
        assert_eq!(
            self.rpc("zha.hello", json!({"rpc_major":1,"entity_schema":1}))
                .await["result"]["rpc_major"],
            1
        );
    }
}
pub(super) async fn enable(w: &mut World) {
    let c = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(&w.config, format!("{c}\n[zha]\nenabled=true\n")).unwrap();
    w.restart().await;
}

#[tokio::test]
async fn zha_exposure_blocks_legacy_and_retired_component_discovery_ownership() {
    let mut w = World::start(false).await;
    let (id, cid) = w.component().await;
    execute(
        &w,
        "resource",
        &id,
        "device.settings",
        json!({"ha_exposure":"zha"}),
    )
    .await;
    enable(&mut w).await;
    w.daemon.take();
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE mqtt_discovery (network TEXT NOT NULL,topic TEXT NOT NULL,generation TEXT NOT NULL,stale INTEGER NOT NULL,PRIMARY KEY(network,topic))").unwrap();
    let topic = format!("homeassistant/sensor/zeesm_{}/config", Uuid::new_v4());
    db.execute(
        "INSERT INTO mqtt_discovery VALUES(?1,?2,?3,1)",
        rusqlite::params![NETWORK, topic, Uuid::new_v4().to_string()],
    )
    .unwrap();
    for version in 0..2 {
        if version == 1 {
            db.execute_batch("ALTER TABLE mqtt_discovery ADD COLUMN resource_id TEXT")
                .unwrap();
            db.execute("UPDATE mqtt_discovery SET resource_id=?1", [&id])
                .unwrap();
        }
        w.restart().await;
        let mut ws = Peer::connect(&w, &w.token).await;
        ws.hello().await;
        let page = ws.rpc("zha.inventory.page", json!({})).await;
        let r = page["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap();
        assert_eq!(r["zha"]["blocked_reason"], "mqtt_discovery_cleanup_pending");
        assert_eq!(
            ws.rpc(
                "zha.command",
                request("component", &cid, "switch.toggle", json!({}))
            )
            .await["error"]["data"]["code"],
            "exposure_pending"
        );
        drop(ws);
        w.daemon.take();
    }
}

#[tokio::test]
async fn zha_negotiation_projection_commands_and_durable_identity() {
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--standard-capabilities"]).await;
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/zha/ws", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    enable(&mut w).await;
    let mut ws = Peer::connect(&w, &w.token).await;
    assert_eq!(
        ws.rpc("zha.inventory.page", json!({})).await["error"]["data"]["code"],
        "negotiation_required"
    );
    assert_eq!(
        ws.rpc("zha.hello", json!({"rpc_major":2,"entity_schema":1}))
            .await["error"]["data"]["code"],
        "incompatible_version"
    );
    ws.hello().await;
    assert_eq!(
        ws.rpc("inventory.page", json!({})).await["error"]["code"],
        -32601
    );
    let page = ws
        .rpc("zha.inventory.page", json!({"collection":"resources"}))
        .await;
    let r = page["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["components"].as_array().unwrap().len() == 7)
        .unwrap();
    let id = r["id"].as_str().unwrap();
    let cid = r["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "output")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert_eq!(r["zha"]["blocked_reason"], "exposure_not_selected");
    assert_eq!(r["zha"]["entities"].as_array().unwrap().len(), 7);
    let cmd = request("component", cid, "switch.set", json!({"on":true}));
    assert_eq!(
        ws.rpc("zha.command", cmd.clone()).await["error"]["data"]["code"],
        "exposure_pending"
    );
    execute(
        &w,
        "resource",
        id,
        "device.settings",
        json!({"ha_exposure":"zha"}),
    )
    .await;
    let accepted = ws.rpc("zha.command", cmd.clone()).await["result"].clone();
    let operation = accepted["operation_id"].as_str().unwrap();
    assert_eq!(w.complete(operation).await["status"], "succeeded");
    assert_eq!(
        ws.rpc("zha.command", cmd).await["result"]["operation_id"],
        operation
    );
    assert_eq!(
        ws.rpc("zha.operations.get", json!({"operation_id":operation}))
            .await["result"]["status"],
        "succeeded"
    );
    assert_eq!(
        ws.rpc(
            "zha.manage",
            request("component", cid, "switch.toggle", json!({}))
        )
        .await["error"]["data"]["code"],
        "invalid_arguments"
    );
    let join = ws
        .rpc(
            "zha.manage",
            request(
                "network",
                NETWORK,
                "network.permit_join",
                json!({"seconds":0}),
            ),
        )
        .await;
    assert_eq!(
        w.complete(join["result"]["operation_id"].as_str().unwrap())
            .await["status"],
        "succeeded"
    );
    let state = ws.rpc("zha.state.get", json!({"resource_id":id})).await;
    assert!(
        state["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["path"] == format!("{cid}/on") && o["observation"]["value"] == true)
    );
    let entities = r["zha"]["entities"].clone();
    drop(ws);
    w.restart().await;
    let mut ws = Peer::connect(&w, &w.token).await;
    ws.hello().await;
    let page = ws.rpc("zha.inventory.page", json!({"limit":1})).await;
    let mut items = page["result"]["items"].as_array().unwrap().clone();
    let cursor = page["result"]["next_cursor"].clone();
    assert!(cursor.is_string());
    items.extend(
        ws.rpc("zha.inventory.page", json!({"limit":1,"cursor":cursor}))
            .await["result"]["items"]
            .as_array()
            .unwrap()
            .clone(),
    );
    let updated = items.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(updated["zha"]["entities"], entities);
    assert_eq!(updated["zha"]["exposed"], true);
}

#[tokio::test]
async fn zha_scopes_snapshot_stream_replay_and_restart_gap() {
    let mut w = World::start(false).await;
    let (id, cid) = w.component().await;
    let reader = w.grant("ha-reader", &["read"], &[&id]).await;
    execute(
        &w,
        "resource",
        &id,
        "device.settings",
        json!({"ha_exposure":"zha"}),
    )
    .await;
    enable(&mut w).await;
    let mut ws = Peer::connect(&w, &reader).await;
    ws.hello().await;
    let page = ws.rpc("zha.inventory.page", json!({})).await;
    assert_eq!(page["result"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        ws.rpc(
            "zha.command",
            request("component", &cid, "switch.toggle", json!({}))
        )
        .await["error"]["data"]["code"],
        "permission_denied"
    );
    let subscribed = ws
        .rpc("zha.subscribe", json!({"filter":{"resources":[id]}}))
        .await;
    let sid = subscribed["result"]["subscription_id"].clone();
    assert_eq!(subscribed["result"]["mode"], "snapshot");
    let mut resources = vec![];
    let at = loop {
        let m = ws.next().await;
        match m["method"].as_str().unwrap() {
            "zha.snapshot.page" => {
                resources.extend(m["params"]["data"]["resources"].as_array().unwrap().clone())
            }
            "zha.snapshot.end" => {
                break m["params"]["at"].clone();
            }
            "zha.snapshot.begin" => {}
            other => panic!("unexpected method {other}"),
        }
    };
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0]["zha"]["exposed"], true);
    execute(&w, "component", &cid, "switch.set", json!({"on":true})).await;
    loop {
        let m = ws.next().await;
        if m["method"] == "zha.checkpoint" {
            continue;
        }
        assert_eq!(m["method"], "zha.change");
        if m["params"]["change"]["kind"] == "state" {
            assert_eq!(
                m["params"]["change"]["data"]["changes"][0]["observation"]["value"],
                true
            );
            break;
        }
    }
    assert!(
        ws.rpc("zha.unsubscribe", json!({"subscription_id":sid}))
            .await
            .get("result")
            .is_some()
    );
    drop(ws);
    let mut ws = Peer::connect(&w, &reader).await;
    ws.hello().await;
    assert_eq!(
        ws.rpc(
            "zha.subscribe",
            json!({"after":at,"filter":{"resources":[id]}})
        )
        .await["result"]["mode"],
        "replay"
    );
    assert_eq!(ws.next().await["method"], "zha.change");
    drop(ws);
    w.restart().await;
    let mut ws = Peer::connect(&w, &reader).await;
    ws.hello().await;
    assert_eq!(
        ws.rpc(
            "zha.subscribe",
            json!({"after":at,"filter":{"resources":[id]}})
        )
        .await["result"]["mode"],
        "snapshot"
    );
    assert_eq!(ws.next().await["method"], "zha.gap");
    assert_eq!(ws.next().await["method"], "zha.snapshot.begin");
}
