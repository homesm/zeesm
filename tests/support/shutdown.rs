use super::*;

#[tokio::test]
async fn shutdown_storage_failure_is_reported_and_restart_never_replays_pending_commands() {
    let mut w = World::start_options(false, 800).await;
    let (_, cid) = w.component().await;
    let body = request("component", &cid, "switch.toggle", json!({}));
    let running: Value = w.submit(&body).await.json().await.unwrap();
    transmitted(&w, &running["operation_id"]).await;
    let queued: Value = w
        .submit(&request("component", &cid, "switch.toggle", json!({})))
        .await
        .json()
        .await
        .unwrap();
    let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_shutdown BEFORE INSERT ON operations BEGIN SELECT RAISE(ABORT,'shutdown failure injection'); END;").unwrap();
    assert!(!stop(&mut w, libc::SIGTERM).await.success());
    conn.execute_batch("DROP TRIGGER reject_shutdown;").unwrap();
    drop(conn);
    w.restart().await;
    for id in [&running["operation_id"], &queued["operation_id"]] {
        assert_eq!(
            w.get(&format!("/api/v1/operations/{}", id.as_str().unwrap()))
                .await["status"],
            "unknown"
        );
    }
    let scan: Value = w
        .submit(&request("network", NETWORK, "diagnostics.scan", json!({})))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        super::lifecycle_tests::finish_slow(&w, scan["operation_id"].as_str().unwrap()).await["result"]
            ["actuations"],
        1
    );
}

/// Stops the daemon, whose captures are quick, so it exits within about ten seconds.
pub(super) async fn stop(w: &mut World, signal: i32) -> std::process::ExitStatus {
    stop_within(w, signal, Wait::from_secs(11)).await
}
pub(super) async fn stop_within(
    w: &mut World,
    signal: i32,
    bound: Wait,
) -> std::process::ExitStatus {
    let process = &mut w.daemon.as_mut().unwrap().0;
    assert_eq!(unsafe { libc::kill(process.id() as i32, signal) }, 0);
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = process.try_wait().unwrap() {
            assert!(start.elapsed() < bound);
            return status;
        }
        assert!(start.elapsed() < bound, "shutdown exceeded its deadline");
        tokio::time::sleep(Wait::from_millis(25)).await;
    }
}
fn saved(w: &World, id: &Value) -> Value {
    let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let text: String = conn
        .query_row(
            "SELECT body FROM operations WHERE id=?1",
            [id.as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&text).unwrap()
}
async fn transmitted(w: &World, id: &Value) {
    for _ in 0..50 {
        let op = w
            .get(&format!("/api/v1/operations/{}", id.as_str().unwrap()))
            .await;
        if op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "transmitted")
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(70)).await;
    }
    panic!("command was not transmitted");
}
#[tokio::test]
async fn shutdown_drains_inflight_cancels_queued_closes_pairing_and_restarts_without_replay() {
    let mut w = World::start_options(false, 800).await;
    let (_, cid) = w.component().await;
    let mut pair = request(
        "network",
        NETWORK,
        "network.permit_join",
        json!({"seconds":254}),
    );
    pair["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    let pair: Value = w.submit(&pair).await.json().await.unwrap();
    assert_eq!(
        super::lifecycle_tests::finish_slow(&w, pair["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let body = request("component", &cid, "switch.toggle", json!({}));
    let running: Value = w.submit(&body).await.json().await.unwrap();
    transmitted(&w, &running["operation_id"]).await;
    let queued_body = request("component", &cid, "switch.toggle", json!({}));
    let queued: Value = w.submit(&queued_body).await.json().await.unwrap();
    // Idle upgrades must not keep the service alive or allow new admission after the signal.
    let handshake = w.url.replace("http://", "ws://") + "/api/v1/ws";
    let mut upgrade = handshake.into_client_request().unwrap();
    upgrade.headers_mut().insert(
        "authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    upgrade
        .headers_mut()
        .insert("sec-websocket-protocol", "zeesm.v1".parse().unwrap());
    let (mut ws, _) = connect_async(upgrade).await.unwrap();
    assert!(stop(&mut w, libc::SIGTERM).await.success());
    assert_eq!(saved(&w, &running["operation_id"])["status"], "succeeded");
    let cancelled = saved(&w, &queued["operation_id"]);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["error"]["code"], "shutdown_cancelled");
    assert!(
        !cancelled["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "transmitted")
    );
    let _ = tokio::time::timeout(Wait::from_secs(1), ws.next())
        .await
        .unwrap();
    w.restart().await;
    assert_eq!(
        w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],
        running["operation_id"]
    );
    assert_eq!(
        w.submit(&queued_body).await.json::<Value>().await.unwrap()["operation_id"],
        queued["operation_id"]
    );
    let scan: Value = w
        .submit(&request("network", NETWORK, "diagnostics.scan", json!({})))
        .await
        .json()
        .await
        .unwrap();
    let scan =
        super::lifecycle_tests::finish_slow(&w, scan["operation_id"].as_str().unwrap()).await;
    assert_eq!(scan["result"]["actuations"], 1);
    assert_eq!(scan["result"]["permit_join_seconds"], 0);
}
#[tokio::test]
async fn shutdown_deadline_records_unknown_and_does_not_replay_stalled_actuation() {
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--stall-toggle-reply"]).await;
    let (_, cid) = w.component().await;
    let mut body = request("component", &cid, "switch.toggle", json!({}));
    body["timeout_ms"] = json!(60000);
    let running: Value = w.submit(&body).await.json().await.unwrap();
    transmitted(&w, &running["operation_id"]).await;
    let start = std::time::Instant::now();
    assert!(
        !stop(&mut w, libc::SIGINT).await.success(),
        "unconfirmed pairing close must be reported"
    );
    assert!(start.elapsed() >= Wait::from_secs(7));
    let unknown = saved(&w, &running["operation_id"]);
    assert_eq!(unknown["status"], "unknown");
    assert_eq!(unknown["error"]["code"], "shutdown_uncertain");
    w.restart().await;
    let retry: Value = w.submit(&body).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], running["operation_id"]);
    let scan = execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await;
    assert_eq!(scan["result"]["actuations"], 1);
    assert!(stop(&mut w, libc::SIGTERM).await.success());
}
