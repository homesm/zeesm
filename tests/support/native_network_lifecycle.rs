use super::*;

async fn network_with(w: &World, field: &str, expected: Value) -> Value {
    for _ in 0..120 {
        let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        if network[field] == expected {
            return network;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("network never reached {field}={expected}");
}

fn replace_radio(w: &mut World, binary: &str, address: &str, pan: &str) {
    let _ = w._radio.0.kill();
    let _ = w._radio.0.wait();
    w._radio = Process(
        Command::new(binary)
            .args(["--listen", address, "--pan-id", pan])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
}

#[tokio::test]
async fn native_lifecycle_capabilities_expire_and_recover_only_after_verified_attach() {
    let mut w = World::start(false).await;
    let before = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    let resources = w.get("/api/v1/resources").await;
    let resource_id = resources["items"][0]["id"].as_str().unwrap();
    let config = zeesm::config::Config::load(&w.config).unwrap();
    let backend = &config.networks[0].backend;
    let address = config.networks[0].transport.strip_prefix("tcp:").unwrap();
    let binary = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(format!("zeesm-{backend}-emulator"));
    let binary = binary.to_str().unwrap();
    let cap = &before["capabilities"];
    assert_eq!(cap["permit_join_scope"], "network");
    // The ZNP emulator reports a Z-Stack build that cannot pair through one router alone.
    assert_eq!(cap["permit_join_via_router"], backend != "znp");
    assert_eq!(
        cap["network_create"],
        matches!(
            backend.as_str(),
            "deconz" | "xbee" | "znp" | "ezsp" | "ember"
        )
    );
    assert_eq!(
        cap["security_backup"],
        matches!(backend.as_str(), "ezsp" | "ember")
    );
    assert_eq!(cap["security_restore"], false);
    let payload = match backend.as_str() {
        "ezsp" => json!(82),
        "xbee" => json!(84),
        _ => Value::Null,
    };
    assert_eq!(cap["max_aps_payload"], payload);
    assert_eq!(
        cap["api_framing"],
        if backend == "xbee" {
            json!(2)
        } else {
            Value::Null
        }
    );
    match backend.as_str() {
        "ezsp" => {
            assert!([13, 14, 16, 17, 18, 19].contains(&cap["protocol_version"].as_u64().unwrap()))
        }
        "deconz" => assert_eq!(cap["protocol_version"], 267),
        _ => assert!(cap["protocol_version"].is_null()),
    }
    assert!(before["diagnostic"].is_null());
    assert!(before["error"].is_null());

    // No listener: current facts must vanish, and telemetry must become stale.
    w._radio.0.kill().unwrap();
    let _ = w._radio.0.wait();
    w._radio.0.wait().unwrap();
    let failed = network_with(&w, "diagnostic", json!("connection_failed")).await;
    assert_eq!(failed["state"], "disconnected");
    assert!(failed["capabilities"].is_null());
    assert_eq!(
        failed["coordinator_identity"],
        before["coordinator_identity"]
    );
    let resource = w.get(&format!("/api/v1/resources/{resource_id}")).await;
    assert_eq!(resource["availability"], "unavailable");
    let state = w
        .get(&format!("/api/v1/resources/{resource_id}/state"))
        .await;
    assert!(
        state["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["observation"]["stale"] == true)
    );

    // Valid host protocol but invalid network identity: inspection cannot imply support/readiness.
    replace_radio(&mut w, binary, address, "65535");
    let rejected = network_with(&w, "diagnostic", json!("coordinator_check_failed")).await;
    assert!(rejected["capabilities"].is_null());
    assert_eq!(
        rejected["coordinator_identity"],
        before["coordinator_identity"]
    );
    assert!(!rejected["error"].as_str().unwrap().contains(address));
    assert!(!rejected["error"].as_str().unwrap().contains(&w.token));

    // A different valid network remains blocked across repeated reconnects.
    replace_radio(&mut w, binary, address, "6755");
    let mismatch = network_with(&w, "diagnostic", json!("identity_mismatch")).await;
    assert_eq!(mismatch["state"], "degraded");
    assert!(mismatch["capabilities"].is_null());
    tokio::time::sleep(Wait::from_millis(1500)).await;
    let still = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    // The identity verdict and the failed attempt's reconnection record are separate updates,
    // and each later attempt reports its number and next time; nothing else may change, and
    // the revision moves once per reported attempt.
    let attempt = |n: &Value| n["reconnect_status"]["attempt"].as_u64().unwrap_or(0);
    let revision = |n: &Value| n["revision"].as_str().unwrap().parse::<u64>().unwrap();
    let settled = |n: &Value| {
        let mut n = n.clone();
        for field in ["revision", "reconnect_status", "progress"] {
            n[field] = Value::Null;
        }
        n
    };
    assert_eq!(
        settled(&still),
        settled(&mismatch),
        "unchanged failed attaches must not change public state beyond the reported attempt"
    );
    assert_eq!(
        revision(&still) - revision(&mismatch),
        attempt(&still) - attempt(&mismatch),
        "unchanged failed attaches must not churn revisions: {mismatch} {still}"
    );
    let rejected = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request(
            "component",
            component(&resources["items"][0], "output"),
            "switch.set",
            json!({"on":true}),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), 503);

    // Restoring the original radio re-verifies it, clears diagnostics and preserves device IDs.
    replace_radio(&mut w, binary, address, "6754");
    let restored = network_with(&w, "state", json!("ready")).await;
    assert!(restored["error"].is_null());
    assert!(restored["diagnostic"].is_null());
    assert_eq!(restored["capabilities"], before["capabilities"]);
    assert_eq!(
        restored["coordinator_identity"],
        before["coordinator_identity"]
    );
    assert!(
        restored["revision"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > before["revision"].as_str().unwrap().parse::<u64>().unwrap()
    );
    w.restart().await;
    assert_eq!(
        w.get("/api/v1/resources").await["items"][0]["id"],
        resources["items"][0]["id"]
    );
    let ready = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(ready["capabilities"], before["capabilities"]);
}

#[tokio::test]
async fn native_network_runtime_stop_start_restart_retain_verified_identity() {
    let w = World::start(false).await;
    let before = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    for (action, state) in [
        ("network.stop", "stopped"),
        ("network.start", "ready"),
        ("network.restart", "ready"),
    ] {
        let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        let body = json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),
            "target":{"kind":"network","id":NETWORK},"action":action,"arguments":{},"expected_revision":n["revision"],"timeout_ms":10000});
        let response = w
            .client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&w.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
        let receipt = response.json::<Value>().await.unwrap();
        let mut final_op = Value::Null;
        for _ in 0..120 {
            final_op = w
                .get(&format!(
                    "/api/v1/operations/{}",
                    receipt["operation_id"].as_str().unwrap()
                ))
                .await;
            if !["queued", "running"].contains(&final_op["status"].as_str().unwrap()) {
                break;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        assert_eq!(final_op["status"], "succeeded", "{final_op}");
        let current = network_with(&w, "state", json!(state)).await;
        assert_eq!(
            current["coordinator_identity"],
            before["coordinator_identity"]
        );
        if state == "stopped" {
            assert!(current["capabilities"].is_null());
        } else {
            assert_eq!(current["capabilities"], before["capabilities"]);
        }
    }
}
