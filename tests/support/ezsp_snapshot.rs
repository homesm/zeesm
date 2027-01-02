use super::*;
async fn capture(w: &World) -> Value {
    let mut r = request("network", NETWORK, "network.backup", json!({}));
    r["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    r["timeout_ms"] = json!(20000);
    w.submit(&r).await
}
#[tokio::test]
async fn native_live_snapshot_preserves_ready_session_for_all_protocol_versions() {
    for version in [13, 14, 16, 17, 18, 19] {
        let w = World::start_backend(
            false,
            &[
                "--protocol-version",
                &version.to_string(),
                "--backup-mode",
                "alternate",
            ],
            "ember",
        )
        .await;
        let resources = w.get("/api/v1/resources").await;
        let output = component(&resources["items"][0], "output");
        let before = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        let receipt = capture(&w).await;
        let op = w.complete(receipt["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"], "succeeded", "{op}");
        assert_eq!(op["result"]["restorable"], false);
        assert_eq!(op["result"]["source_state"], "ready");
        assert_eq!(
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
            "ready"
        );
        let toggle = w
            .execute("component", output, "switch.set", json!({"on":true}))
            .await;
        assert_eq!(toggle["status"], "succeeded", "{toggle}");
        let after = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        assert_eq!(after["revision"], before["revision"]);
        assert_eq!(
            after["coordinator_identity"],
            before["coordinator_identity"]
        );
        let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
        let bytes: Vec<u8> = db
            .query_row(
                "SELECT body FROM coordinator_checkpoints WHERE slot=0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let native = zeesm::backup_native_ember::Native::read(&mut bytes.as_slice()).unwrap();
        assert!(native.extra.alternate_network_key.is_some());
        assert_eq!(
            db.query_row("SELECT count(*) FROM artifacts", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            0
        );
    }
}
#[tokio::test]
async fn native_live_snapshot_yields_to_foreground_commands_and_blocks_conflicting_lifecycle() {
    let w = World::start_backend(false, &["--backup-delay-ms", "60"], "ember").await;
    let resources = w.get("/api/v1/resources").await;
    let output = component(&resources["items"][0], "output");
    let accepted = capture(&w).await;
    let id = accepted["operation_id"].as_str().unwrap();
    for _ in 0..60 {
        if w.get(&format!("/api/v1/operations/{id}")).await["status"] == "running" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    let op = w
        .execute("component", output, "switch.set", json!({"on":true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(
        w.get(&format!("/api/v1/operations/{id}")).await["status"],
        "running"
    );
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&request("network", NETWORK, "network.stop", json!({})))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    assert_eq!(w.complete(id).await["status"], "succeeded");
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready"
    );
}
#[tokio::test]
async fn native_live_snapshot_failure_does_not_close_radio_or_publish_partial_snapshot() {
    for mode in ["changed-key", "key-denied", "green-power"] {
        let w = World::start_backend(false, &["--backup-mode", mode], "ember").await;
        let resources = w.get("/api/v1/resources").await;
        let output = component(&resources["items"][0], "output");
        let before = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        let receipt = capture(&w).await;
        let op = w.complete(receipt["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"], "failed", "{op}");
        assert_eq!(
            w.execute("component", output, "switch.set", json!({"on":true}))
                .await["status"],
            "succeeded"
        );
        let after = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        assert_eq!(after["state"], "ready");
        assert_eq!(after["revision"], before["revision"]);
        let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM coordinator_checkpoints", [], |r| r
                .get::<_, u32>(0))
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn native_automatic_snapshot_uses_existing_session_without_network_restart() {
    let mut w = World::start_backend(false, &["--backup-mode", "alternate"], "ember").await;
    let config = std::fs::read_to_string(&w.config)
        .unwrap()
        .replace("automatic_refresh=false", "");
    std::fs::write(&w.config, config).unwrap();
    w.restart().await;
    let before = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let saved: u32 = db.query_row("SELECT count(*) FROM operations WHERE json_extract(body,'$.action')='network.backup' AND json_extract(body,'$.status')='succeeded'",[],|r|r.get(0)).unwrap();
        if saved == 1 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let after = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(after["state"], "ready");
    assert_eq!(after["revision"], before["revision"]);
    assert_eq!(
        after["coordinator_identity"],
        before["coordinator_identity"]
    );
    let bytes: Vec<u8> = db
        .query_row(
            "SELECT body FROM coordinator_checkpoints WHERE slot=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let native = zeesm::backup_native_ember::Native::read(&mut bytes.as_slice()).unwrap();
    assert!(native.extra.alternate_network_key.is_some());
    assert_eq!(
        db.query_row("SELECT count(*) FROM artifacts", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        0
    );
}

/// Every `network.backup` operation the daemon recorded, oldest first.
fn captures(w: &World) -> Vec<Value> {
    let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
    let mut query = db
        .prepare("SELECT body FROM operations WHERE json_extract(body,'$.action')='network.backup' ORDER BY json_extract(body,'$.created_at')")
        .unwrap();
    query
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
        .collect()
}
/// The first recorded `network.backup` operation `matching` holds, within 80 seconds.
async fn wait_capture(w: &World, matching: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + Wait::from_secs(80);
    loop {
        let rows = captures(w);
        if let Some(op) = rows.iter().find(|op| matching(op)) {
            return op.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "capture deadline: {rows:?}"
        );
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
}
fn time(value: &Value) -> chrono::DateTime<chrono::FixedOffset> {
    chrono::DateTime::parse_from_rfc3339(value.as_str().unwrap()).unwrap()
}
/// On EmberZNet 9.1.1 an automatic snapshot that fell due during a Touchlink scan read the
/// channels the scan moved the radio to and failed with "Ember state changed during live
/// capture" (hardware, 2026-10-12). Here the scan is admitted while
/// an automatic capture runs: the capture yields, and its retry falls due five seconds later,
/// inside the scan's sixteen 500 ms listen windows. It must wait for the scan and then succeed;
/// a manual snapshot is refused while the radio is away.
#[tokio::test]
async fn native_automatic_snapshot_waits_for_a_touchlink_scan_and_succeeds_after_it() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("touchlink.log");
    // Slow security reads keep the first automatic capture running until the scan arrives.
    let mut w = World::start_backend(
        false,
        &[
            "--backup-delay-ms",
            "100",
            "--touchlink-target",
            "20",
            "--touchlink-audit",
            log.to_str().unwrap(),
        ],
        "ember",
    )
    .await;
    let config = std::fs::read_to_string(&w.config)
        .unwrap()
        .replace("automatic_refresh=false", "");
    std::fs::write(&w.config, config).unwrap();
    w.restart().await;
    let first = wait_capture(&w, |op| op["status"] == "running").await;

    let mut body = request("network", NETWORK, "network.touchlink.scan", json!({}));
    body["timeout_ms"] = json!(60000);
    let accepted = w.submit(&body).await;
    let mut manual = request("network", NETWORK, "network.backup", json!({}));
    manual["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    manual["timeout_ms"] = json!(20000);
    let refused = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&manual)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 409);
    assert_eq!(refused.headers()["retry-after"], "1");
    let refusal: Value = refused.json().await.unwrap();
    assert_eq!(refusal["code"], "network_maintenance", "{refusal}");

    let scan = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    assert_eq!(scan["result"]["complete"], true, "{scan}");
    assert_eq!(scan["result"]["channel_restored"], true, "{scan}");
    let scan_ended = time(&scan["updated_at"]);
    // The yielded capture's retry was due 5 s after the scan was admitted, while it still ran.
    assert!(
        (scan_ended - time(&scan["created_at"])).num_milliseconds() > 5_000,
        "{scan}"
    );
    let yielded = captures(&w)
        .into_iter()
        .find(|op| op["operation_id"] == first["operation_id"])
        .unwrap();
    assert_eq!(yielded["status"], "cancelled", "{yielded}");
    assert_eq!(yielded["error"]["code"], "automatic_backup_deferred");

    let saved = wait_capture(&w, |op| op["status"] == "succeeded").await;
    assert_eq!(saved["result"]["source_state"], "ready", "{saved}");
    // The capture waits for the scan and starts once the radio is back, within the 30 s a
    // burst of changes may coalesce, not after the 60 s backoff of an attempt refused while
    // the scan held the radio.
    assert!(
        (time(&saved["created_at"]) - scan_ended).num_seconds() < 30,
        "the capture followed a refused attempt's backoff, not the scan: {saved}; scan {scan}"
    );
    for op in captures(&w)
        .iter()
        .filter(|op| op["operation_id"] != first["operation_id"])
    {
        assert!(
            time(&op["created_at"]) >= scan_ended,
            "capture started while the scan held the radio: {op}; scan {scan}"
        );
        assert_ne!(op["status"], "failed", "{op}");
    }
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready"
    );
}
