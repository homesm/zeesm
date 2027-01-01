use super::backup_export_tests::{control, done, run};
use super::*;
fn db(w: &World) -> rusqlite::Connection {
    rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap()
}
fn captures(w: &World) -> Vec<Value> {
    let connection = db(w);
    let mut query = connection.prepare("SELECT body FROM operations WHERE json_extract(body,'$.action')='network.backup' ORDER BY json_extract(body,'$.created_at')").unwrap();
    query
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
        .collect()
}
async fn enable(w: &mut World, period: Option<u64>) {
    let mut config = std::fs::read_to_string(&w.config)
        .unwrap()
        .replace("automatic_refresh=false", "");
    if let Some(seconds) = period {
        config = config.replace(
            "[backup]",
            &format!("[backup]\nrefresh_interval_seconds={seconds}"),
        );
    }
    std::fs::write(&w.config, config).unwrap();
    w.restart().await;
}
async fn wait_capture(w: &World, status: &str, after: usize) -> Value {
    let deadline = tokio::time::Instant::now() + Wait::from_secs(80);
    loop {
        let rows = captures(w);
        if rows.len() > after
            && let Some(op) = rows.iter().skip(after).find(|op| op["status"] == status)
        {
            return op.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "capture deadline: {rows:?}"
        );
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
}
#[tokio::test]
async fn automatic_backup_defaults_capture_and_refresh_without_artifacts_or_network_stop() {
    let mut w = World::start_reporting(false, 0, 50, 20).await;
    // Debug builds refresh every 35 s instead of the configured minute: still longer than the
    // 30 s in which changes coalesce, so a capture that reports wrongly triggered would come
    // early and fail the gap check below.
    w.env
        .push(("ZEESM_TEST_BACKUP_REFRESH_SECONDS".into(), "35".into()));
    enable(&mut w, Some(60)).await;
    let first = wait_capture(&w, "succeeded", 0).await;
    assert_eq!(first["result"]["source_state"], "ready");
    assert_eq!(first["result"]["restorable"], false);
    let first_time =
        chrono::DateTime::parse_from_rfc3339(first["updated_at"].as_str().unwrap()).unwrap();
    let second = wait_capture(&w, "succeeded", 1).await;
    let second_time =
        chrono::DateTime::parse_from_rfc3339(second["created_at"].as_str().unwrap()).unwrap();
    // The daemon times the period on the monotonic clock while these are wall-clock stamps,
    // which the host's time synchronisation can step back by a few milliseconds.
    assert!(
        (second_time - first_time).num_milliseconds() >= 34_500,
        "second capture {} ms after the first completed; first {first}",
        (second_time - first_time).num_milliseconds()
    );
    assert_eq!(
        captures(&w).len(),
        2,
        "ordinary reports must not trigger captures"
    );
    assert_eq!(
        db(&w)
            .query_row("SELECT count(*) FROM artifacts", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db(&w)
            .query_row("SELECT count(*) FROM coordinator_checkpoints", [], |r| r
                .get::<_, u32>(0))
            .unwrap(),
        1,
        "identical security payloads should reuse the existing checkpoint body"
    );
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready"
    );
    w.restart().await;
    let refreshed = wait_capture(&w, "succeeded", 2).await;
    assert_ne!(refreshed["operation_id"], second["operation_id"]);
}
#[tokio::test]
async fn automatic_backup_keeps_device_control_and_yields_to_stop_without_late_overwrite() {
    let gate = Gate::new();
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-gate", &gate.path()]).await;
    enable(&mut w, None).await;
    let capture = wait_capture(&w, "running", 0).await;
    let (_, component) = w.component().await;
    let action = execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    )
    .await;
    assert_eq!(action["status"], "succeeded", "{action}");
    // Device control finished while the capture is still held.
    let held = w
        .get(&format!(
            "/api/v1/operations/{}",
            capture["operation_id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(held["status"], "running", "{}", timeline(&[&held, &action]));
    // Stop makes the held capture yield; releasing it afterwards must not overwrite anything.
    let receipt: Value = w
        .submit(&control(&w, "network.stop", json!({})).await)
        .await
        .json()
        .await
        .unwrap();
    let yielded = wait_capture(&w, "cancelled", 0).await;
    gate.release();
    let stop = done(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(
        stop["status"],
        "succeeded",
        "{}",
        timeline(&[&yielded, &stop])
    );
    tokio::time::sleep(Wait::from_secs(2)).await;
    let rows = captures(&w);
    let all = rows.iter().collect::<Vec<_>>();
    assert_eq!(rows.len(), 1, "{}", timeline(&all));
    assert_eq!(rows[0]["status"], "cancelled", "{}", timeline(&all));
    assert_eq!(rows[0]["error"]["code"], "automatic_backup_deferred");
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "stopped"
    );
}
#[tokio::test]
async fn automatic_backup_failure_backs_off_and_preserves_previous_snapshot() {
    let mut w = World::start(false).await;
    assert_eq!(
        run(&w, &control(&w, "network.backup", json!({})).await).await["status"],
        "succeeded"
    );
    enable(&mut w, None).await;
    let old: String = db(&w)
        .query_row(
            "SELECT metadata FROM coordinator_checkpoints WHERE slot=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    db(&w).execute_batch("CREATE TRIGGER fail_auto BEFORE INSERT ON operations WHEN json_extract(NEW.body,'$.action')='network.backup' AND json_extract(NEW.body,'$.status')='succeeded' BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    wait_capture(&w, "failed", 1).await;
    tokio::time::sleep(Wait::from_secs(6)).await;
    assert_eq!(captures(&w).len(), 2, "failed backups must not busy-loop");
    assert_eq!(
        db(&w)
            .query_row(
                "SELECT metadata FROM coordinator_checkpoints WHERE slot=0",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        old
    );
    db(&w).execute_batch("DROP TRIGGER fail_auto").unwrap();
    assert_eq!(
        run(&w, &control(&w, "network.backup", json!({})).await).await["status"],
        "succeeded"
    );
}
#[tokio::test]
async fn automatic_backup_disabled_has_no_job_and_relevant_changes_refresh() {
    let mut w = World::start(false).await;
    tokio::time::sleep(Wait::from_secs(6)).await;
    assert!(captures(&w).is_empty());
    enable(&mut w, None).await;
    wait_capture(&w, "succeeded", 0).await;
    let (id, _) = w.component().await;
    let body = super::lifecycle_tests::forget_request(&w, &id, false).await;
    let changed = tokio::time::Instant::now();
    assert_eq!(run(&w, &body).await["status"], "succeeded");
    wait_capture(&w, "succeeded", 1).await;
    assert!(
        changed.elapsed() < Wait::from_secs(12),
        "device change refresh was delayed"
    );
    assert_eq!(captures(&w).len(), 2);
}

#[tokio::test]
async fn automatic_backup_live_policy_can_enable_and_disable_without_restart() {
    let gate = Gate::new();
    let w = World::start_extra(false, 0, 2, 0, false, &["--backup-gate", &gate.path()]).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let (current, mut config) = super::configuration_apply_tests::candidate(&w).await;
    config.backup.automatic_refresh = true;
    let body = super::configuration_apply_tests::application(&config, &current["revision"]);
    assert_eq!(run(&w, &body).await["status"], "succeeded");
    let capture = wait_capture(&w, "running", 0).await;
    // Disabling the policy while the capture is held cancels it; releasing it then changes
    // nothing.
    let (current, mut config) = super::configuration_apply_tests::candidate(&w).await;
    config.backup.automatic_refresh = false;
    let body = super::configuration_apply_tests::application(&config, &current["revision"]);
    let receipt: Value = w.submit(&body).await.json().await.unwrap();
    let yielded = wait_capture(&w, "cancelled", 0).await;
    gate.release();
    let applied = done(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(
        applied["status"],
        "succeeded",
        "{}",
        timeline(&[&capture, &yielded, &applied])
    );
    tokio::time::sleep(Wait::from_secs(6)).await;
    let rows = captures(&w);
    let all = rows.iter().collect::<Vec<_>>();
    assert_eq!(rows.len(), 1, "{}", timeline(&all));
    assert_eq!(rows[0]["status"], "cancelled", "{}", timeline(&all));
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
}
