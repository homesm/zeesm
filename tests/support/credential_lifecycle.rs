use super::*;

fn admission() -> Value {
    json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})
}
fn issue(name: &str, scopes: &[&str], resources: &[&str]) -> Value {
    let mut value = admission();
    value["principal"] = json!(name);
    value["scopes"] = json!(scopes);
    value["resources"] = json!(resources);
    value
}
fn rotation(revision: &str) -> Value {
    let mut value = admission();
    value["expected_revision"] = json!(revision);
    value
}
async fn post(w: &World, path: &str, token: &str, body: &Value) -> reqwest::Response {
    w.client
        .post(format!("{}{path}", w.url))
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .unwrap()
}
async fn ok(response: reqwest::Response) -> Value {
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    response.json().await.unwrap()
}
async fn access(w: &World, token: &str) -> StatusCode {
    w.client
        .get(format!("{}/api/v1/resources", w.url))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn credentials_rotation_invalidates_sessions_streams_and_preserves_durable_identity() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let body = issue("controller", &["read", "control"], &[&resource]);
    let issued = ok(post(&w, "/api/v1/credentials", &w.token, &body).await).await;
    let token = issued["token"].as_str().unwrap();
    assert_eq!(token.len(), 64);
    let repeated = ok(post(&w, "/api/v1/credentials", &w.token, &body).await).await;
    assert_eq!(repeated["operation_id"], issued["operation_id"]);
    assert_eq!(repeated["secret_available"], false);
    assert!(repeated.get("token").is_none());
    assert_eq!(
        post(
            &w,
            "/api/v1/credentials",
            token,
            &issue("escalated", &["read"], &[])
        )
        .await
        .status(),
        403
    );
    let inventory: Value = w
        .client
        .get(format!("{}/api/v1/resources", w.url))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inventory["items"].as_array().unwrap().len(), 1);
    let session = w
        .client
        .post(format!("{}/api/v1/session", w.url))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(session.status(), 200);
    let cookie = session.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let mut upgrade = format!("{}/api/v1/ws", w.url.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    upgrade
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    upgrade
        .headers_mut()
        .insert("sec-websocket-protocol", "zeesm.v1".parse().unwrap());
    let (mut socket, _) = connect_async(upgrade).await.unwrap();
    let command = request("component", &component, "switch.toggle", json!({}));
    let receipt: Value = post(&w, "/api/v1/operations", token, &command)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        w.complete(receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let change = rotation("1");
    let rotated = ok(post(
        &w,
        "/api/v1/credentials/controller/rotate",
        &w.token,
        &change,
    )
    .await)
    .await;
    let replacement = rotated["token"].as_str().unwrap();
    assert_ne!(token, replacement);
    assert_eq!(rotated["credential"]["revision"], "2");
    assert_eq!(access(&w, token).await, 401);
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/session", w.url))
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    socket.send(Message::Text(json!({"jsonrpc":"2.0","id":"stale","method":"operations.submit","params":request("component",&component,"switch.toggle",json!({}))}).to_string().into())).await.unwrap();
    let denied = tokio::time::timeout(Wait::from_secs(3), async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    let value: Value = serde_json::from_str(&text).unwrap();
                    if value["id"] == "stale" {
                        break value;
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => break json!({"error":"transport closed"}),
            }
        }
    })
    .await
    .unwrap();
    assert!(denied.get("error").is_some(), "{denied}");
    assert_eq!(access(&w, replacement).await, 200);
    let retry: Value = post(&w, "/api/v1/operations", replacement, &command)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(retry["operation_id"], receipt["operation_id"]);
    let public = w.get("/api/v1/credentials").await.to_string();
    assert!(
        !public.contains(token) && !public.contains(replacement) && !public.contains("token_hash")
    );
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let inventory: String = db
        .query_row("SELECT json_group_object(name, json(value)) FROM (SELECT substr(section,2) AS name, body AS value FROM inventory_entries WHERE section LIKE '=%' UNION ALL SELECT section, json_group_object(key, json(body)) FROM inventory_entries WHERE section NOT LIKE '=%' GROUP BY section)", [], |r| r.get(0))
        .unwrap();
    assert!(!inventory.contains(token) && !inventory.contains(replacement));
    let audit = w
        .get(&format!(
            "/api/v1/operations/{}",
            rotated["operation_id"].as_str().unwrap()
        ))
        .await
        .to_string();
    assert!(!audit.contains(replacement) && !audit.contains("token_hash"));
    w.restart().await;
    assert_eq!(access(&w, token).await, 401);
    assert_eq!(access(&w, replacement).await, 200);
    let scan = execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await;
    assert_eq!(scan["result"]["actuations"], 1);
    assert_eq!(
        post(
            &w,
            "/api/v1/credentials/controller/revoke",
            &w.token,
            &admission()
        )
        .await
        .status(),
        202
    );
    assert_eq!(access(&w, replacement).await, 401);
    w.restart().await;
    assert_eq!(access(&w, replacement).await, 401);
}

#[tokio::test]
async fn credentials_rotation_cancels_queued_transmission_and_overrides_provisioned_tokens() {
    let mut w = World::start_options(false, 300).await;
    let (resource, component) = w.component().await;
    let token = w
        .grant("controller", &["read", "control"], &[&resource])
        .await;
    let busy: Value = w
        .submit(&request("network", NETWORK, "diagnostics.scan", json!({})))
        .await
        .json()
        .await
        .unwrap();
    for _ in 0..50 {
        if w.get(&format!(
            "/api/v1/operations/{}",
            busy["operation_id"].as_str().unwrap()
        ))
        .await["status"]
            == "running"
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(5)).await;
    }
    let queued: Value = post(
        &w,
        "/api/v1/operations",
        &token,
        &request("component", &component, "switch.toggle", json!({})),
    )
    .await
    .json()
    .await
    .unwrap();
    let rotated = ok(post(
        &w,
        "/api/v1/credentials/controller/rotate",
        &w.token,
        &rotation("0"),
    )
    .await)
    .await;
    assert_eq!(
        w.complete(queued["operation_id"].as_str().unwrap()).await["status"],
        "cancelled"
    );
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        0
    );
    w.restart().await;
    assert_eq!(access(&w, &token).await, 401);
    assert_eq!(access(&w, rotated["token"].as_str().unwrap()).await, 200);
}

#[tokio::test]
async fn credentials_failed_commit_and_revision_conflicts_leave_the_old_credential_valid() {
    let w = World::start(false).await;
    let issued = ok(post(
        &w,
        "/api/v1/credentials",
        &w.token,
        &issue("reader", &["read"], &[]),
    )
    .await)
    .await;
    let token = issued["token"].as_str().unwrap();
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER reject_credential BEFORE INSERT ON operations BEGIN SELECT RAISE(ABORT,'injected credential failure'); END;").unwrap();
    let change = rotation("1");
    assert_eq!(
        post(&w, "/api/v1/credentials/reader/rotate", &w.token, &change)
            .await
            .status(),
        503
    );
    assert_eq!(access(&w, token).await, 200);
    assert_eq!(w.get("/api/v1/credentials/reader").await["revision"], "1");
    db.execute_batch("DROP TRIGGER reject_credential").unwrap();
    let renewed = ok(post(&w, "/api/v1/credentials/reader/rotate", &w.token, &change).await).await;
    assert_eq!(access(&w, renewed["token"].as_str().unwrap()).await, 200);
    assert_eq!(
        post(
            &w,
            "/api/v1/credentials/reader/rotate",
            &w.token,
            &rotation("1")
        )
        .await
        .status(),
        409
    );
    let repeated = ok(post(&w, "/api/v1/credentials/reader/rotate", &w.token, &change).await).await;
    assert_eq!(repeated["operation_id"], renewed["operation_id"]);
    assert_eq!(repeated["secret_available"], false);
    let mut conflicting = change;
    conflicting["clear_expiry"] = json!(true);
    assert_eq!(
        post(
            &w,
            "/api/v1/credentials/reader/rotate",
            &w.token,
            &conflicting
        )
        .await
        .status(),
        409
    );
}

#[tokio::test]
async fn credentials_expiry_and_issuance_bounds_are_enforced_without_elevating_grants() {
    let w = World::start(false).await;
    for mut invalid in [
        issue("admin", &["read"], &[]),
        issue("mqtt", &["read"], &[]),
        issue("bad/name", &["read"], &[]),
        issue("reader", &["root"], &[]),
        issue("reader", &["read", "read"], &[]),
    ] {
        assert_eq!(
            post(&w, "/api/v1/credentials", &w.token, &invalid)
                .await
                .status(),
            422
        );
        invalid["principal"] = json!("reader");
    }
    let mut body = issue("reader", &["read"], &[]);
    body["expires_at"] = json!((Utc::now() + Duration::seconds(2)).to_rfc3339());
    let issued = ok(post(&w, "/api/v1/credentials", &w.token, &body).await).await;
    assert_eq!(access(&w, issued["token"].as_str().unwrap()).await, 200);
    tokio::time::sleep(Wait::from_millis(2100)).await;
    assert_eq!(access(&w, issued["token"].as_str().unwrap()).await, 401);
    let retry = ok(post(&w, "/api/v1/credentials", &w.token, &body).await).await;
    assert_eq!(retry["secret_available"], false);
    assert_eq!(
        post(
            &w,
            "/api/v1/credentials/reader/rotate",
            &w.token,
            &rotation("1")
        )
        .await
        .status(),
        422
    );
    let mut change = rotation("1");
    change["clear_expiry"] = json!(true);
    let renewed = ok(post(&w, "/api/v1/credentials/reader/rotate", &w.token, &change).await).await;
    assert_eq!(access(&w, renewed["token"].as_str().unwrap()).await, 200);
    assert_eq!(renewed["credential"]["scopes"], json!(["read"]));
    let (_, component) = w.component().await;
    assert_eq!(
        post(
            &w,
            "/api/v1/operations",
            renewed["token"].as_str().unwrap(),
            &request("component", &component, "switch.toggle", json!({}))
        )
        .await
        .status(),
        403
    );
}

#[cfg(unix)]
#[tokio::test]
async fn credentials_local_bootstrap_works_without_a_token_file_and_writes_private_secrets() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = World::start(false).await;
    w.daemon.take();
    let socket = w.dir.path().join("api.sock");
    let config = std::fs::read_to_string(&w.config)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("token_file="))
        .collect::<Vec<_>>()
        .join("\n")
        .replace(
            "unix_socket=\"\"",
            &format!(
                "unix_socket={:?}\nadministrator_uid={}",
                socket.to_string_lossy(),
                unsafe { libc::geteuid() }
            ),
        );
    std::fs::write(&w.config, config).unwrap();
    w.daemon = Some(Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["serve", "--config"])
            .arg(&w.config)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    ));
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Wait::from_millis(25)).await;
    }
    let path = w.dir.path().join("managed-admin.token");
    let result = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["admin", "--socket"])
        .arg(&socket)
        .args(["bootstrap", "--output-token"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    w.token = std::fs::read_to_string(&path).unwrap().trim().into();
    assert!(!String::from_utf8_lossy(&result.stdout).contains(&w.token));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(access(&w, &w.token).await, 200);
    assert_eq!(
        post(
            &w,
            "/api/v1/credentials/bootstrap",
            &w.token,
            &rotation("1")
        )
        .await
        .status(),
        403
    );
    assert_eq!(
        post(
            &w,
            "/api/v1/credentials/admin/rotate",
            &w.token,
            &rotation("1")
        )
        .await
        .status(),
        403
    );
    let duplicate = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["admin", "--socket"])
        .arg(&socket)
        .args(["bootstrap", "--expected-revision", "1", "--output-token"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(!duplicate.status.success());
    assert_eq!(
        access(&w, &w.token).await,
        200,
        "existing file must prevent mutation"
    );
    w.restart().await;
    let local = Client::builder()
        .unix_socket(socket.clone())
        .build()
        .unwrap();
    let mut expiring = rotation("1");
    expiring["expires_at"] = json!((Utc::now() + Duration::seconds(2)).to_rfc3339());
    let expiring = ok(local
        .post("http://localhost/api/v1/credentials/bootstrap")
        .json(&expiring)
        .send()
        .await
        .unwrap())
    .await;
    tokio::time::sleep(Wait::from_millis(2100)).await;
    assert_eq!(access(&w, expiring["token"].as_str().unwrap()).await, 401);
    let mut recover = rotation("2");
    recover["clear_expiry"] = json!(true);
    let recovered = ok(local
        .post("http://localhost/api/v1/credentials/bootstrap")
        .json(&recover)
        .send()
        .await
        .unwrap())
    .await;
    w.token = recovered["token"].as_str().unwrap().to_owned();
    w.restart().await;
    assert_eq!(access(&w, &w.token).await, 200);
}

#[tokio::test]
async fn credentials_combined_principal_and_resource_grant_quotas_bound_metadata() {
    let w = World::start(false).await;
    let ids = (0..1000)
        .map(|_| Uuid::new_v4().to_string())
        .collect::<Vec<_>>();
    let refs = ids.iter().map(String::as_str).collect::<Vec<_>>();
    for index in 0..4 {
        ok(post(
            &w,
            "/api/v1/credentials",
            &w.token,
            &issue(&format!("bounded-{index}"), &["read"], &refs),
        )
        .await)
        .await;
    }
    assert_eq!(
        post(
            &w,
            "/api/v1/credentials",
            &w.token,
            &issue("over-budget", &["read"], &refs[..1])
        )
        .await
        .status(),
        429
    );
    for index in 4..64 {
        tokio::time::sleep(Wait::from_millis(55)).await;
        ok(post(
            &w,
            "/api/v1/credentials",
            &w.token,
            &issue(&format!("bounded-{index}"), &["read"], &[]),
        )
        .await)
        .await;
    }
    let public = w.get("/api/v1/credentials").await;
    assert_eq!(public["items"].as_array().unwrap().len(), 65);
    assert!(public.to_string().len() < 256 * 1024);
    assert_eq!(
        post(
            &w,
            "/api/v1/credentials",
            &w.token,
            &issue("one-too-many", &["read"], &[])
        )
        .await
        .status(),
        429
    );
}

/// Poll `GET /api/v1/operations/{id}` with `token` every 50 ms until it leaves queued and
/// running, for at most ten seconds.
async fn settled(w: &World, token: &str, id: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Wait::from_secs(10);
    loop {
        let response = w
            .client
            .get(format!("{}/api/v1/operations/{id}", w.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let op: Value = response.json().await.unwrap();
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            return op;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "operation {id} did not finish: {op}"
        );
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn credentials_expiry_is_rechecked_at_radio_transmission_for_clients_and_admin() {
    for administrator in [false, true] {
        // The coordinator holds a network scan until the gate file exists, so the toggle queued
        // behind it reaches transmission only after its credential was seen to expire.
        let held = tempfile::tempdir().unwrap();
        let gate = held.path().join("open");
        let mut w = World::start_extra(
            false,
            0,
            2,
            0,
            false,
            &["--scan-gate", gate.to_str().unwrap()],
        )
        .await;
        let (_, component) = w.component().await;
        let socket = w.dir.path().join("expiry.sock");
        let config = std::fs::read_to_string(&w.config).unwrap().replace(
            "unix_socket=\"\"",
            &format!(
                "unix_socket={:?}
administrator_uid={}",
                socket.to_string_lossy(),
                unsafe { libc::geteuid() }
            ),
        );
        std::fs::write(&w.config, config).unwrap();
        w.restart().await;
        let local = Client::builder().unix_socket(socket).build().unwrap();
        // The probe reads the same device after the toggle: a device takes its commands in
        // queue order, so the probe's outcome follows the toggle's transmission check.
        let probe = ok(post(
            &w,
            "/api/v1/credentials",
            &w.token,
            &issue("probe", &["read"], &[]),
        )
        .await)
        .await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let expiry = (Utc::now() + Duration::seconds(4)).to_rfc3339();
        let issued = if administrator {
            let mut body = rotation("0");
            body["expires_at"] = json!(expiry);
            ok(local
                .post("http://localhost/api/v1/credentials/bootstrap")
                .json(&body)
                .send()
                .await
                .unwrap())
            .await
        } else {
            let mut body = issue("short-lived", &["read", "control"], &[]);
            body["expires_at"] = json!(expiry);
            ok(post(&w, "/api/v1/credentials", &w.token, &body).await).await
        };
        let short_lived = issued["token"].as_str().unwrap().to_owned();
        if administrator {
            w.token = short_lived.clone();
        }
        // Every command keeps its deadline while the scan is held and the credential expires.
        let held_request = |kind: &str, id: &str, action: &str| {
            let mut body = request(kind, id, action, json!({}));
            body["timeout_ms"] = json!(30000);
            body
        };
        let busy: Value = w
            .submit(&held_request("network", NETWORK, "diagnostics.scan"))
            .await
            .json()
            .await
            .unwrap();
        let busy = busy["operation_id"].as_str().unwrap().to_owned();
        let running = tokio::time::Instant::now() + Wait::from_secs(10);
        while w.get(&format!("/api/v1/operations/{busy}")).await["status"] != "running" {
            assert!(
                tokio::time::Instant::now() < running,
                "the scan did not reach the coordinator"
            );
            tokio::time::sleep(Wait::from_millis(20)).await;
        }
        let response = post(
            &w,
            "/api/v1/operations",
            &short_lived,
            &held_request("component", &component, "switch.toggle"),
        )
        .await;
        assert_eq!(response.status(), 202);
        let queued: Value = response.json().await.unwrap();
        let queued = queued["operation_id"].as_str().unwrap().to_owned();
        let response = post(
            &w,
            "/api/v1/operations",
            &probe,
            &held_request("component", &component, "device.read"),
        )
        .await;
        assert_eq!(response.status(), 202);
        let reading: Value = response.json().await.unwrap();
        // Both wait behind the held scan until the credential is refused at the API.
        let expired = tokio::time::Instant::now() + Wait::from_secs(10);
        while access(&w, &short_lived).await != StatusCode::UNAUTHORIZED {
            assert!(
                tokio::time::Instant::now() < expired,
                "the credential did not expire"
            );
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        std::fs::write(&gate, b"").unwrap();
        let read = settled(&w, &probe, reading["operation_id"].as_str().unwrap()).await;
        assert_eq!(read["status"], "succeeded", "{read}");
        // Recovery happens after transmission admission has rejected the token.
        // Rotating earlier would test rotation cancellation, not expiry.
        if administrator {
            let recovered=ok(local.post("http://localhost/api/v1/credentials/bootstrap").json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"expected_revision":"1","clear_expiry":true})).send().await.unwrap()).await;
            w.token = recovered["token"].as_str().unwrap().to_owned();
        }
        let op = w.complete(&queued).await;
        assert_eq!(op["status"], "cancelled");
        assert_eq!(op["error"]["code"], "credential_unavailable");
        assert_eq!(
            execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
            0
        );
        w.restart().await;
        assert_eq!(
            w.get(&format!("/api/v1/operations/{queued}")).await["status"],
            "cancelled"
        );
    }
}
