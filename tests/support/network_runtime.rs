use super::*;
async fn control(w: &World, network: &str, action: &str, timeout: u64) -> Value {
    let mut body = request("network", network, action, json!({}));
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{network}")).await["revision"].clone();
    body["timeout_ms"] = json!(timeout);
    body
}
async fn done(w: &World, id: &str) -> Value {
    for _ in 0..250 {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            return op;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    panic!("network operation did not settle")
}
async fn run(w: &World, body: &Value) -> Value {
    let r = w.submit(body).await;
    assert_eq!(r.status(), 202, "{}", r.text().await.unwrap());
    let receipt = r.json::<Value>().await.unwrap();
    done(w, receipt["operation_id"].as_str().unwrap()).await
}
#[tokio::test]
async fn network_runtime_stop_start_restart_preserve_devices_and_other_networks() {
    let (w, networks, _emulators) = multiple_network_tests::start_four(2).await;
    let before = mixed_workload_tests::all(&w, "resources").await;
    let body = control(&w, &networks[1], "network.stop", 12000).await;
    let outcome = run(&w, &body).await;
    assert_eq!(outcome["status"], "succeeded", "{outcome}");
    assert_eq!(outcome["result"]["pairing_closed"], true);
    let stopped = w.get(&format!("/api/v1/networks/{}", networks[1])).await;
    assert_eq!(stopped["state"], "stopped");
    assert_eq!(stopped["desired_state"], "stopped");
    assert!(stopped["capabilities"].is_null());
    assert!(stopped["lifecycle_operation"].is_null());
    multiple_network_tests::networks_ready(&w, 3).await;
    let retry = w.submit(&body).await.json::<Value>().await.unwrap();
    assert_eq!(retry["operation_id"], outcome["operation_id"]);
    tokio::time::sleep(Wait::from_millis(1200)).await;
    assert_eq!(
        w.get(&format!("/api/v1/networks/{}", networks[1])).await["state"],
        "stopped"
    );
    let after = mixed_workload_tests::all(&w, "resources").await;
    assert_eq!(after.len(), before.len());
    for r in after
        .iter()
        .filter(|r| r["network_id"] == networks[1])
        .take(1)
    {
        assert_eq!(r["availability"], "unavailable");
        assert!(
            w.get(&format!(
                "/api/v1/resources/{}/state",
                r["id"].as_str().unwrap()
            ))
            .await["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["observation"]["stale"] == true)
        );
    }
    assert_eq!(
        execute(&w, "network", &networks[2], "diagnostics.scan", json!({})).await["status"],
        "succeeded"
    );
    for action in ["network.start", "network.restart"] {
        let op = run(&w, &control(&w, &networks[1], action, 12000).await).await;
        assert_eq!(op["status"], "succeeded", "{op}");
        multiple_network_tests::networks_ready(&w, 4).await;
    }
    let restored = mixed_workload_tests::all(&w, "resources").await;
    for r in &before {
        assert!(
            restored
                .iter()
                .any(|n| n["id"] == r["id"] && n["components"] == r["components"])
        );
    }
}
#[tokio::test]
async fn network_runtime_start_timeout_stays_stopped_and_retries_are_durable() {
    let mut w = World::start(false).await;
    assert_eq!(
        run(&w, &control(&w, NETWORK, "network.stop", 3000).await).await["status"],
        "succeeded"
    );
    w._emulator.0.kill().unwrap();
    w._emulator.0.wait().unwrap();
    let config = zeesm::config::Config::load(&w.config).unwrap();
    let network = config.resolved_network(&config.networks[0]).unwrap();
    // Keep the TCP handshake possible but send no inspection response. A refused
    // connection now fails immediately with an actionable inspection error.
    let _unresponsive =
        tokio::net::TcpListener::bind(network.transport.strip_prefix("tcp:").unwrap())
            .await
            .unwrap();
    let mut body = control(&w, NETWORK, "network.start", 500).await;
    let bad = w
        .submit(&{
            let mut bad = body.clone();
            bad["expected_revision"] = json!("0");
            bad
        })
        .await;
    assert_eq!(bad.status(), 409);
    let accepted = w.submit(&body).await.json::<Value>().await.unwrap();
    let conflict = w
        .submit(&control(&w, NETWORK, "network.stop", 2000).await)
        .await;
    assert_eq!(conflict.status(), 409);
    let outcome = done(&w, accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(outcome["status"], "failed", "{outcome}");
    assert_eq!(outcome["error"]["code"], "network_start_timeout");
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(n["state"], "stopped");
    assert!(n["progress"].is_null());
    tokio::time::sleep(Wait::from_millis(1200)).await;
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"],
        n["revision"]
    );
    assert_eq!(
        w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],
        accepted["operation_id"]
    );
    body["arguments"] = json!({"unknown":true});
    assert_eq!(w.submit(&body).await.status(), 409);
}
#[tokio::test]
async fn network_runtime_stop_cancels_queued_work_and_marks_unfinished_transmission_unknown() {
    let w = World::start_options(false, 2500).await;
    let (_, component) = w.component().await;
    let mut toggle = request("component", &component, "switch.toggle", json!({}));
    toggle["timeout_ms"] = json!(10000);
    let first = w.submit(&toggle).await.json::<Value>().await.unwrap();
    for _ in 0..100 {
        if w.get(&format!(
            "/api/v1/operations/{}",
            first["operation_id"].as_str().unwrap()
        ))
        .await["status"]
            == "running"
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(10)).await;
    }
    toggle["request_id"] = json!(Uuid::new_v4());
    let queued = w.submit(&toggle).await.json::<Value>().await.unwrap();
    let stopped = run(&w, &control(&w, NETWORK, "network.stop", 300).await).await;
    assert_eq!(stopped["status"], "succeeded");
    assert_eq!(
        done(&w, first["operation_id"].as_str().unwrap()).await["status"],
        "unknown"
    );
    assert_eq!(
        done(&w, queued["operation_id"].as_str().unwrap()).await["status"],
        "cancelled"
    );
    tokio::time::sleep(Wait::from_millis(2600)).await;
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "stopped"
    );
}
#[tokio::test]
async fn network_runtime_admission_storage_failure_keeps_live_network_and_config_default_fingerprint()
 {
    let w = World::start(false).await;
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let table: Option<String> = db
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='operations'",
            [],
            |r| r.get(0),
        )
        .ok();
    assert_eq!(table.as_deref(), Some("operations"));
    db.execute_batch("CREATE TRIGGER reject_lifecycle BEFORE INSERT ON operations BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    assert_eq!(
        w.submit(&control(&w, NETWORK, "network.stop", 2000).await)
            .await
            .status(),
        503
    );
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready"
    );
    db.execute_batch("DROP TRIGGER reject_lifecycle").unwrap();
    let config = zeesm::config::Config::load(&w.config).unwrap();
    let value = serde_json::to_value(&config).unwrap();
    assert!(
        value["networks"][0].get("autostart").is_none(),
        "default must preserve historical configuration fingerprints"
    );
}

#[tokio::test]
async fn network_runtime_autostart_is_live_config_and_controls_next_boot_only() {
    let mut w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let (current, mut candidate) = configuration_apply_tests::candidate(&w).await;
    candidate.networks[0].autostart = false;
    let body = configuration_apply_tests::application(&candidate, &current["revision"]);
    let receipt = configuration_apply_tests::accepted(&w, &body).await;
    assert_eq!(
        configuration_apply_tests::outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(n["state"], "ready");
    assert_eq!(n["autostart"], false);
    w.daemon.take();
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
        if let Ok(response) = w
            .client
            .get(format!("{}/api/v1/health", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            && response.status() == 200
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(n["state"], "stopped");
    assert_eq!(n["desired_state"], "stopped");
    assert_eq!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        run(&w, &control(&w, NETWORK, "network.start", 3000).await).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["autostart"],
        false
    );
}

#[tokio::test]
async fn network_runtime_terminal_storage_failure_retries_without_reviving_the_worker() {
    let w = World::start_options(false, 200).await;
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER reject_lifecycle_terminal BEFORE INSERT ON operations WHEN json_extract(NEW.body,'$.status')='succeeded' BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    let body = control(&w, NETWORK, "network.stop", 600).await;
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 202);
    let receipt = response.json::<Value>().await.unwrap();
    tokio::time::sleep(Wait::from_millis(1500)).await;
    assert_eq!(
        w.get(&format!(
            "/api/v1/operations/{}",
            receipt["operation_id"].as_str().unwrap()
        ))
        .await["status"],
        "running"
    );
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "stopped"
    );
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["lifecycle_operation"],
        receipt["operation_id"]
    );
    assert_eq!(
        w.submit(&control(&w, NETWORK, "network.start", 3000).await)
            .await
            .status(),
        409
    );
    db.execute_batch("DROP TRIGGER reject_lifecycle_terminal")
        .unwrap();
    assert_eq!(
        done(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(n["state"], "stopped");
    tokio::time::sleep(Wait::from_millis(1200)).await;
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"],
        n["revision"]
    );
}
#[tokio::test]
async fn network_runtime_network_grants_and_current_revocation_control_transition() {
    let mut w = World::start(false).await;
    let token = w
        .grant("network-operator", &["read", "network.manage"], &[])
        .await;
    let unrelated = w.grant("reader", &["read"], &[]).await;
    let body = control(&w, NETWORK, "network.stop", 2000).await;
    let denied = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&unrelated)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    assert_eq!(run(&w, &body).await["status"], "succeeded");
    w._emulator.0.kill().unwrap();
    w._emulator.0.wait().unwrap();
    let config = zeesm::config::Config::load(&w.config).unwrap();
    let network = config.resolved_network(&config.networks[0]).unwrap();
    // Keep startup pending so revocation, not a refused connection, determines its outcome.
    let _unresponsive =
        tokio::net::TcpListener::bind(network.transport.strip_prefix("tcp:").unwrap())
            .await
            .unwrap();
    let body = control(&w, NETWORK, "network.start", 10000).await;
    let admitted = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(admitted.status(), 202);
    let receipt = admitted.json::<Value>().await.unwrap();
    let revoked=w.client.post(format!("{}/api/v1/credentials/network-operator/revoke",w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).send().await.unwrap();
    assert_eq!(revoked.status(), 202, "{}", revoked.text().await.unwrap());
    let outcome = done(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(outcome["status"], "failed");
    assert_eq!(outcome["error"]["code"], "credential_unavailable");
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "stopped"
    );
}
