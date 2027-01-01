//! Dangerous actions run on their own scope, action discovery marks them, and opening a schema
//! 12 database removes what the confirmation workflow stored.
use super::*;
use sha2::{Digest, Sha256};

async fn rpc_reply(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    tokio::time::timeout(Wait::from_secs(5), async {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Ping(data) => socket.send(Message::Pong(data)).await.unwrap(),
                Message::Close(close) => panic!("WebSocket closed: {close:?}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap()
}
async fn post(w: &World, path: &str, token: &str, body: &Value) -> (u16, Value) {
    let response = w
        .client
        .post(format!("{}{path}", w.url))
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}
async fn get(w: &World, path: &str, token: &str) -> (u16, Value) {
    let response = w
        .client
        .get(format!("{}{path}", w.url))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}
/// Forgetting the device at its current revision, detached from groups, bindings and scenes.
async fn forget(w: &World, resource: &str) -> Value {
    let mut body = request(
        "resource",
        resource,
        "device.forget",
        json!({"detach":true}),
    );
    body["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    body
}
async fn listed(w: &World, resource: &str) -> bool {
    w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"] == resource)
}
fn db(w: &World) -> rusqlite::Connection {
    rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap()
}
fn dangerous(actions: &Value, action: &str) -> bool {
    let found = actions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["action"] == action)
        .unwrap_or_else(|| panic!("{action} is not offered: {actions}"));
    found["dangerous"]
        .as_bool()
        .unwrap_or_else(|| panic!("{action} has no dangerous flag: {found}"))
}

#[tokio::test]
async fn dangerous_actions_run_on_their_scope_without_a_ticket() {
    let mut w = World::start(false).await;
    let (resource, _) = w.component().await;
    let viewer = w.grant("viewer", &["read", "control"], &[&resource]).await;
    let operator = w
        .grant("operator", &["read", "network.manage"], &[&resource])
        .await;
    let body = forget(&w, &resource).await;
    let (status, refused) = post(&w, "/api/v1/operations", &viewer, &body).await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (403, Some("permission_denied")),
        "{refused}"
    );
    assert!(listed(&w, &resource).await);
    assert!(
        w.get("/api/v1/operations").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o["action"] != "device.forget")
    );
    let (status, accepted) = post(&w, "/api/v1/operations", &operator, &body).await;
    assert_eq!(status, 202, "{accepted}");
    let id = accepted["operation_id"].as_str().unwrap();
    let done = w.complete(id).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["local_record_removed"], true, "{done}");
    assert!(done.get("confirmation").is_none(), "{done}");
    assert!(!listed(&w, &resource).await);
    assert_eq!(
        w.get("/api/v1/removed_devices").await["items"][0]["id"],
        resource.as_str()
    );
    // A repeated request returns the same durable operation.
    let (status, again) = post(&w, "/api/v1/operations", &operator, &body).await;
    assert_eq!((status, again["operation_id"].as_str()), (202, Some(id)));
}

/// Taking a coordinator's network over and starting a network over need network management;
/// the coordinator emulator's driver offers neither, which discovery and admission both say.
#[tokio::test]
async fn attach_and_reset_need_network_management_and_the_emulator_offers_neither() {
    let mut w = World::start(false).await;
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    let offered = |name: &str| {
        let item = actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == name)
            .unwrap_or_else(|| panic!("{name} is not listed: {actions}"))
            .clone();
        (
            item["available"].clone(),
            item["unavailable_reason"].clone(),
        )
    };
    assert_eq!(
        offered("network.reset"),
        (json!(false), json!("formation_unavailable"))
    );
    assert_eq!(
        offered("network.attach"),
        (json!(false), json!("attach_unavailable"))
    );
    let controller = w.grant("controller", &["read", "control"], &[]).await;
    let at_revision = async |action: &str| {
        let mut body = request("network", NETWORK, action, json!({}));
        body["expected_revision"] =
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
        body["timeout_ms"] = json!(30000);
        body
    };
    for action in ["network.reset", "network.attach"] {
        let (status, refused) = post(
            &w,
            "/api/v1/operations",
            &controller,
            &at_revision(action).await,
        )
        .await;
        assert_eq!(
            (status, refused["code"].as_str()),
            (403, Some("permission_denied")),
            "{action}: {refused}"
        );
    }
    let (status, accepted) = post(
        &w,
        "/api/v1/operations",
        &w.token,
        &at_revision("network.stop").await,
    )
    .await;
    assert_eq!(status, 202, "{accepted}");
    // Stop also saves the stopped coordinator's snapshot, which can take longer than a command.
    let id = accepted["operation_id"].as_str().unwrap();
    let deadline = tokio::time::Instant::now() + Wait::from_secs(40);
    let stopped = loop {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            break op;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Stop did not end: {op}"
        );
        tokio::time::sleep(Wait::from_millis(100)).await;
    };
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    for (action, code) in [
        ("network.reset", "formation_unavailable"),
        ("network.attach", "attach_unavailable"),
    ] {
        let (status, refused) = post(
            &w,
            "/api/v1/operations",
            &w.token,
            &at_revision(action).await,
        )
        .await;
        assert_eq!(
            (status, refused["code"].as_str()),
            (422, Some(code)),
            "{action}: {refused}"
        );
    }
    assert!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_identity"].is_object(),
        "the refused reset kept the network"
    );
}

#[tokio::test]
async fn action_discovery_marks_dangerous_actions_over_http_and_websocket() {
    let w = World::start(false).await;
    let (resource, component) = w.component().await;
    let device = w
        .get(&format!(
            "/api/v1/actions?target_kind=resource&target_id={resource}"
        ))
        .await;
    for action in ["device.forget", "device.leave", "device.replace"] {
        assert!(dangerous(&device, action), "{action}");
    }
    for action in ["device.rename", "device.interview", "device.settings"] {
        assert!(!dangerous(&device, action), "{action}");
    }
    let network = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    for action in [
        "network.remove",
        "network.create",
        "network.recover",
        "network.reset",
    ] {
        assert!(dangerous(&network, action), "{action}");
    }
    for action in [
        "network.stop",
        "network.permit_join",
        "network.backup",
        "network.attach",
    ] {
        assert!(!dangerous(&network, action), "{action}");
    }
    let mut upgrade = format!("{}/api/v1/ws", w.url.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    upgrade.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    upgrade
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    let (mut socket, _) = connect_async(upgrade).await.unwrap();
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":"actions","method":"actions.list","params":{"target":{"kind":"component","id":component}}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let reply = rpc_reply(&mut socket).await;
    assert!(!dangerous(&reply["result"], "switch.set"), "{reply}");
    // The published contract requires the flag on every action definition.
    let openapi = w.get("/api/v1/schema").await;
    let action = &openapi["components"]["schemas"]["Action"];
    assert!(
        action["required"]
            .as_array()
            .unwrap()
            .contains(&json!("dangerous")),
        "{action}"
    );
    assert_eq!(action["properties"]["dangerous"]["type"], "boolean");
}

#[tokio::test]
async fn the_removed_ticket_workflow_is_refused_everywhere() {
    let w = World::start(false).await;
    let (resource, _) = w.component().await;
    let mut body = forget(&w, &resource).await;
    body["confirmation_id"] = json!(Uuid::new_v4());
    let (status, error) = post(&w, "/api/v1/operations", &w.token, &body).await;
    assert_eq!(
        (status, error["code"].as_str()),
        (422, Some("invalid_request")),
        "{error}"
    );
    assert!(listed(&w, &resource).await);
    // The collection path still reads collections; it accepts no POST.
    assert_eq!(
        post(&w, "/api/v1/confirmations", &w.token, &body).await.0,
        405
    );
    let approve = format!("/api/v1/confirmations/{}/approve", Uuid::new_v4());
    assert_eq!(post(&w, &approve, &w.token, &body).await.0, 404);
    assert_eq!(get(&w, "/api/v1/confirmations", &w.token).await.0, 404);
    let issue = json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":"reviewer","scopes":["read","confirm"]});
    let (status, refused) = post(&w, "/api/v1/credentials", &w.token, &issue).await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(
        get(&w, "/api/v1/credentials/reviewer", &w.token).await.0,
        404
    );
    let mut upgrade = format!("{}/api/v1/ws", w.url.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    upgrade.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    upgrade
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    let (mut socket, _) = connect_async(upgrade).await.unwrap();
    for (id, method) in [
        ("submit", "operations.submit"),
        ("prepare", "confirmations.prepare"),
    ] {
        socket
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":body})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let reply = rpc_reply(&mut socket).await;
        assert!(reply.get("result").is_none(), "{method}: {reply}");
        assert!(reply["error"].is_object(), "{method}: {reply}");
    }
    assert!(listed(&w, &resource).await);
    // Without the stale field the same request runs over the WebSocket.
    body.as_object_mut().unwrap().remove("confirmation_id");
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":"forget","method":"operations.submit","params":body})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let reply = rpc_reply(&mut socket).await;
    let done = w
        .complete(
            reply["result"]["operation_id"]
                .as_str()
                .unwrap_or_else(|| panic!("{reply}")),
        )
        .await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert!(!listed(&w, &resource).await);
}

#[tokio::test]
async fn opening_schema_twelve_drops_the_confirm_scope_and_operation_approvals() {
    let mut w = World::start(false).await;
    let issue = |principal: &str, scopes: &[&str]| json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":principal,"scopes":scopes});
    let (status, operator) = post(
        &w,
        "/api/v1/credentials",
        &w.token,
        &issue("operator", &["read", "network.manage"]),
    )
    .await;
    assert_eq!(status, 200, "{operator}");
    let operator = operator["token"].as_str().unwrap().to_owned();
    let (status, approver) = post(
        &w,
        "/api/v1/credentials",
        &w.token,
        &issue("approver", &["read"]),
    )
    .await;
    assert_eq!(status, 200, "{approver}");
    let approver = approver["token"].as_str().unwrap().to_owned();
    let (resource, _) = w.component().await;
    let renamed = execute(
        &w,
        "resource",
        &resource,
        "device.settings",
        json!({"name":"Kitchen lamp"}),
    )
    .await;
    assert_eq!(renamed["status"], "succeeded");
    let id = renamed["operation_id"].as_str().unwrap().to_owned();
    w.daemon.take();
    // What a schema 12 database held: the confirm scope on stored credentials, among them the
    // administrator's own record holding every scope of that schema, and approvals on operations.
    let previous = [
        "read",
        "control",
        "network.manage",
        "profiles.manage",
        "configuration.manage",
        "backup.manage",
        "diagnostics",
        "confirm",
    ];
    let administrator = json!({"principal":"admin","generation":1,
        "token_hash":Sha256::digest(w.token.as_bytes()).to_vec(),"scopes":previous,
        "networks":[],"resources":[],"expires_at":null,"created_at":"2026-10-01T00:00:00Z"});
    let approval = json!({"confirmation_id":Uuid::new_v4(),"payload_hash":"0".repeat(64),
        "executor_principal":"admin","approved_by":"admin","approved_at":"2026-10-01T00:00:00Z"});
    let conn = db(&w);
    conn.execute(
        "INSERT INTO inventory_entries(section,key,body) VALUES('managed_credentials','admin',?1)",
        [administrator.to_string()],
    )
    .unwrap();
    conn.execute_batch(&format!("
        UPDATE inventory_entries SET body=json_set(body,'$.scopes',json('[\"read\",\"network.manage\",\"confirm\"]')) WHERE section='managed_credentials' AND key='operator';
        UPDATE inventory_entries SET body=json_set(body,'$.scopes',json('[\"confirm\"]')) WHERE section='managed_credentials' AND key='approver';
        UPDATE operations SET body=json_set(body,'$.confirmation',json('{approval}')) WHERE id='{id}';
        PRAGMA user_version=12; PRAGMA wal_checkpoint(TRUNCATE);")).unwrap();
    drop(conn);
    w.restart().await;
    assert_eq!(
        db(&w)
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        16
    );
    // The administrator authenticates through its migrated record, now with every scope.
    let admin = w.get("/api/v1/credentials/admin").await;
    assert_eq!(admin["source"], "managed", "{admin}");
    assert_eq!(
        admin["scopes"],
        json!([
            "read",
            "control",
            "network.manage",
            "profiles.manage",
            "configuration.manage",
            "backup.manage",
            "diagnostics"
        ])
    );
    assert_eq!(
        w.get("/api/v1/credentials/operator").await["scopes"],
        json!(["read", "network.manage"])
    );
    assert_eq!(get(&w, "/api/v1/resources", &operator).await.0, 200);
    // A credential that granted nothing but approvals is gone.
    assert_eq!(
        get(&w, "/api/v1/credentials/approver", &w.token).await.0,
        404
    );
    assert_eq!(get(&w, "/api/v1/resources", &approver).await.0, 401);
    let operation = w.get(&format!("/api/v1/operations/{id}")).await;
    assert_eq!(operation["status"], "succeeded");
    assert!(operation.get("confirmation").is_none(), "{operation}");
    let stored: String = db(&w)
        .query_row("SELECT body FROM operations WHERE id=?1", [&id], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(!stored.contains("confirmation_id"), "{stored}");
    // The operator's scope alone runs a dangerous action.
    let (status, accepted) = post(
        &w,
        "/api/v1/operations",
        &operator,
        &forget(&w, &resource).await,
    )
    .await;
    assert_eq!(status, 202, "{accepted}");
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
}

#[test]
fn a_configured_credential_listing_the_removed_confirm_scope_fails_validation() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("reviewer.token");
    std::fs::write(&token, "0".repeat(64)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let config = dir.path().join("config.toml");
    let write = |scopes: &str| {
        std::fs::write(&config, format!("schema_version=1\ndata_dir={:?}\n[ui]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:0\"\ntoken_file={:?}\n[[api.credentials]]\nprincipal=\"reviewer\"\ntoken_file={:?}\nscopes={scopes}\n",
            dir.path().join("data").to_string_lossy(), token.to_string_lossy(), token.to_string_lossy())).unwrap();
    };
    write("[\"read\",\"confirm\"]");
    let refused = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["validate", "--config"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(
        message.contains("confirm scope no longer exists"),
        "{message}"
    );
    write("[\"read\"]");
    let accepted = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["validate", "--config"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr)
    );
}
