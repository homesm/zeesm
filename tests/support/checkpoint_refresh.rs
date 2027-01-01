use super::*;
use backup_export_tests::{control, done, run};
use coordinator_recovery_tests::{replace_radio, restart_http};
use rusqlite::Connection;
fn db(w: &World) -> Connection {
    Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap()
}
fn fresh(w: &World) -> bool {
    db(w).query_row("SELECT EXISTS(SELECT 1 FROM coordinator_checkpoints WHERE slot=0 AND json_extract(metadata,'$.restorable')=1)",[],|r|r.get(0)).unwrap()
}
async fn capture_phase(w: &World) {
    for _ in 0..100 {
        if w.get(&format!("/api/v1/networks/{NETWORK}")).await["progress"]["stage"]
            == "capturing_checkpoint"
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    panic!("checkpoint capture did not start");
}
#[tokio::test]
async fn checkpoint_refresh_stop_restores_without_export_and_restart_invalidates_freshness() {
    let mut w = World::start(false).await;
    let ids = w.component().await;
    let request = control(&w, "network.stop", json!({})).await;
    let op = run(&w, &request).await;
    assert_eq!(op["result"]["checkpoint_refresh"], "saved", "{op}");
    assert!(fresh(&w));
    assert_eq!(run(&w, &request).await["operation_id"], op["operation_id"]);
    assert_eq!(
        db(&w)
            .query_row("SELECT count(*) FROM artifacts", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    replace_radio(&mut w, "normal", 0).await;
    assert_eq!(
        run(&w, &control(&w, "network.start", json!({})).await).await["status"],
        "succeeded"
    );
    assert_eq!(w.component().await, ids);
    assert!(!fresh(&w));
    let restarted = run(&w, &control(&w, "network.restart", json!({})).await).await;
    assert_eq!(restarted["status"], "succeeded", "{restarted}");
    assert_eq!(restarted["result"]["checkpoint_refresh"], "saved");
    assert!(!fresh(&w));
    assert!(
        db(&w)
            .query_row("SELECT count(*) FROM coordinator_checkpoints", [], |r| r
                .get::<_, i64>(0))
            .unwrap()
            <= 2
    );
}
#[tokio::test]
async fn checkpoint_refresh_failure_and_deadline_leave_stopped_with_explicit_outcomes() {
    for (mode, expected) in [
        ("invalid-page", "capture_failed"),
        ("wrong-identity", "capture_failed"),
        ("stall", "deadline_elapsed"),
    ] {
        let w = World::start_extra(false, 0, 2, 0, false, &["--backup-mode", mode]).await;
        let mut body = control(&w, "network.stop", json!({})).await;
        body["timeout_ms"] = json!(700);
        let op = run(&w, &body).await;
        assert_eq!(op["status"], "succeeded", "{op}");
        assert_eq!(op["result"]["checkpoint_refresh"], expected, "{op}");
        let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        assert_eq!(n["state"], "stopped");
        if expected == "deadline_elapsed" {
            // The capture continues after Stop and shows on the network; a later request on
            // the network, here Start, ends it.
            let follow = op["result"]["checkpoint_follow_up"].as_str().unwrap();
            assert_eq!(n["progress"]["stage"], "saving_checkpoint", "{n}");
            assert!(n["error"].is_null(), "{n}");
            let started = run(&w, &control(&w, "network.start", json!({})).await).await;
            assert_eq!(started["status"], "succeeded", "{started}");
            let ended = w.get(&format!("/api/v1/operations/{follow}")).await;
            assert_eq!(ended["status"], "cancelled", "{ended}");
            assert_eq!(ended["error"]["code"], "checkpoint_cancelled", "{ended}");
        } else {
            assert!(op["result"]["checkpoint_follow_up"].is_null(), "{op}");
            assert!(n["error"].as_str().unwrap().contains("checkpoint"));
        }
        assert!(!fresh(&w));
    }
}
#[tokio::test]
async fn checkpoint_refresh_stop_continues_a_slow_capture_after_the_network_is_down() {
    let w = World::start_extra(false, 0, 2, 0, false, &["--backup-delay-ms", "3000"]).await;
    let mut body = control(&w, "network.stop", json!({})).await;
    body["timeout_ms"] = json!(1500);
    let op = run(&w, &body).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(
        op["result"]["checkpoint_refresh"], "deadline_elapsed",
        "{op}"
    );
    let follow = op["result"]["checkpoint_follow_up"]
        .as_str()
        .unwrap_or_else(|| panic!("no follow-up: {op}"))
        .to_owned();
    // The network is down at once; its capture continues and shows on it.
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(n["state"], "stopped", "{n}");
    assert_eq!(n["progress"]["stage"], "saving_checkpoint", "{n}");
    assert!(n["error"].is_null(), "{n}");
    let saved = done(&w, &follow).await;
    assert_eq!(saved["status"], "succeeded", "{saved}");
    assert_eq!(saved["action"], "network.backup", "{saved}");
    assert_eq!(saved["result"]["source_state"], "stopped", "{saved}");
    assert!(fresh(&w));
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert!(n["progress"].is_null(), "{n}");
    assert!(n["error"].is_null(), "{n}");
}
/// Stop with a window shorter than the emulator's capture; returns the follow-up's ID once it
/// is capturing.
async fn stop_with_follow_up(w: &World) -> String {
    let mut body = control(w, "network.stop", json!({})).await;
    body["timeout_ms"] = json!(1500);
    let op = run(w, &body).await;
    assert_eq!(
        op["result"]["checkpoint_refresh"], "deadline_elapsed",
        "{op}"
    );
    let follow = op["result"]["checkpoint_follow_up"]
        .as_str()
        .unwrap_or_else(|| panic!("no follow-up: {op}"))
        .to_owned();
    for _ in 0..100 {
        if w.get(&format!("/api/v1/operations/{follow}")).await["status"] == "running" {
            return follow;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    panic!("follow-up never started capturing");
}
#[tokio::test]
async fn checkpoint_refresh_follow_up_yields_to_later_requests_and_ends_only_when_replaced() {
    let w = World::start_extra(false, 0, 2, 0, false, &["--backup-delay-ms", "3000"]).await;
    // A later request that leaves no checkpoint, here an export refused for its recipient:
    // the follow-up stops for it, then captures again and saves the checkpoint.
    let follow = stop_with_follow_up(&w).await;
    let refused = w
        .submit(
            &control(
                &w,
                "network.backup.export",
                json!({"recipients":["age1notakey"]}),
            )
            .await,
        )
        .await;
    assert!(refused.status().is_client_error(), "{}", refused.status());
    let saved = done(&w, &follow).await;
    assert_eq!(saved["status"], "succeeded", "{saved}");
    assert!(fresh(&w));
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert!(n["progress"].is_null() && n["error"].is_null(), "{n}");
    // An export that saves the checkpoint replaces the follow-up; nothing is left to warn about.
    assert_eq!(
        run(&w, &control(&w, "network.start", json!({})).await).await["status"],
        "succeeded"
    );
    let follow = stop_with_follow_up(&w).await;
    let key = zeesm::backup_archive::generate_identity();
    let mut export = control(
        &w,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    )
    .await;
    export["timeout_ms"] = json!(60000);
    let exported = run(&w, &export).await;
    assert_eq!(exported["status"], "succeeded", "{exported}");
    assert_eq!(exported["result"]["recovery_checkpoint_retained"], true);
    let replaced = w.get(&format!("/api/v1/operations/{follow}")).await;
    let order = timeline(&[&exported, &replaced]);
    assert_eq!(replaced["status"], "cancelled", "{order}");
    assert_eq!(replaced["error"]["code"], "checkpoint_replaced", "{order}");
    assert!(fresh(&w));
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert!(n["progress"].is_null() && n["error"].is_null(), "{n}");
}
#[tokio::test]
async fn checkpoint_refresh_storage_failure_is_visible_and_next_stop_can_retry() {
    let w = World::start(false).await;
    db(&w).execute_batch("CREATE TRIGGER reject_checkpoint BEFORE INSERT ON coordinator_checkpoints BEGIN SELECT RAISE(ABORT,'injected checkpoint failure'); END;").unwrap();
    let op = run(&w, &control(&w, "network.stop", json!({})).await).await;
    assert_eq!(op["status"], "succeeded");
    assert_eq!(op["result"]["checkpoint_refresh"], "storage_failed");
    assert!(!fresh(&w));
    db(&w)
        .execute_batch("DROP TRIGGER reject_checkpoint;")
        .unwrap();
    assert_eq!(
        run(&w, &control(&w, "network.start", json!({})).await).await["status"],
        "succeeded"
    );
    assert_eq!(
        run(&w, &control(&w, "network.stop", json!({})).await).await["result"]["checkpoint_refresh"],
        "saved"
    );
    assert!(fresh(&w));
}
#[tokio::test]
async fn checkpoint_refresh_rechecks_revocation_and_blocks_start_until_capture_releases() {
    let gate = Gate::new();
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-gate", &gate.path()]).await;
    let token = w
        .grant("stop-owner", &["read", "network.manage"], &[])
        .await;
    let body = control(&w, "network.stop", json!({})).await;
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let op: Value = response.json().await.unwrap();
    capture_phase(&w).await;
    assert_eq!(
        w.submit(&control(&w, "network.start", json!({})).await)
            .await
            .status(),
        409
    );
    let revoke=w.client.post(format!("{}/api/v1/credentials/stop-owner/revoke",w.url)).bearer_auth(&w.token).json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).send().await.unwrap();
    assert_eq!(revoke.status(), 202);
    let held = w
        .get(&format!(
            "/api/v1/operations/{}",
            op["operation_id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(held["status"], "running", "{}", timeline(&[&held]));
    gate.release();
    let outcome = done(&w, op["operation_id"].as_str().unwrap()).await;
    assert_eq!(
        outcome["status"],
        "failed",
        "{}",
        timeline(&[&held, &outcome])
    );
    assert_eq!(outcome["result"]["checkpoint_refresh"], "authority_changed");
    assert!(!fresh(&w));
    assert_eq!(
        run(&w, &control(&w, "network.start", json!({})).await).await["status"],
        "succeeded"
    );
}
#[tokio::test]
async fn checkpoint_refresh_shutdown_saves_and_autostart_restores_without_manual_export() {
    let mut w = World::start(false).await;
    let ids = w.component().await;
    assert!(shutdown_tests::stop(&mut w, libc::SIGTERM).await.success());
    assert!(fresh(&w));
    replace_radio(&mut w, "normal", 0).await;
    restart_http(&mut w).await;
    multiple_network_tests::networks_ready(&w, 1).await;
    assert_eq!(w.component().await, ids);
    assert!(!fresh(&w));
}
#[tokio::test]
async fn checkpoint_refresh_shutdown_failure_is_bounded_and_does_not_mark_stale_data_fresh() {
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-mode", "stall"]).await;
    // A capture that never answers holds the shutdown until its checkpoint deadline, two
    // seconds before the process deadline.
    let bound = zeesm::app::SHUTDOWN + Wait::from_secs(1);
    assert!(
        !shutdown_tests::stop_within(&mut w, libc::SIGTERM, bound)
            .await
            .success()
    );
    assert!(!fresh(&w));
    let body: String = db(&w)
        .query_row("SELECT json_group_object(name, json(value)) FROM (SELECT substr(section,2) AS name, body AS value FROM inventory_entries WHERE section LIKE '=%' UNION ALL SELECT section, json_group_object(key, json(body)) FROM inventory_entries WHERE section NOT LIKE '=%' GROUP BY section)", [], |r| r.get(0))
        .unwrap();
    let inventory: Value = serde_json::from_str(&body).unwrap();
    assert!(
        inventory["networks"][NETWORK]["error"]
            .as_str()
            .unwrap()
            .contains("checkpoint")
    );
}

#[tokio::test]
async fn checkpoint_refresh_neighbors_remain_usable_and_capture_in_their_own_lanes() {
    let gate = Gate::new();
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-gate", &gate.path()]).await;
    let id = Uuid::new_v4();
    let address = format!("127.0.0.1:{}", port());
    let _neighbor = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"))
            .args([
                "--listen",
                &address,
                "--network-id",
                &id.to_string(),
                "--devices",
                "2",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    let mut n = config.networks[0].clone();
    n.id = id;
    n.name = "Neighbor".into();
    n.transport = format!("tcp:{address}");
    config.networks.push(n);
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    multiple_network_tests::networks_ready(&w, 2).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let receipt: Value = w
        .submit(&control(&w, "network.stop", json!({})).await)
        .await
        .json()
        .await
        .unwrap();
    capture_phase(&w).await;
    assert_eq!(
        execute(
            &w,
            "network",
            &id.to_string(),
            "diagnostics.scan",
            json!({})
        )
        .await["status"],
        "succeeded"
    );
    // The neighbor's restart captures in its own lane while this network's capture is held,
    // and finishes first.
    let other =
        coordinator_recovery_tests::control(&w, &id.to_string(), "network.restart", json!({}))
            .await;
    let restarted = run(&w, &other).await;
    let stop = receipt["operation_id"].as_str().unwrap();
    let held = w.get(&format!("/api/v1/operations/{stop}")).await;
    let order = timeline(&[&restarted, &held]);
    assert_eq!(restarted["status"], "succeeded", "{order}");
    assert_eq!(
        restarted["result"]["checkpoint_refresh"], "saved",
        "{order}"
    );
    assert_eq!(held["status"], "running", "{order}");
    gate.release();
    let stopped = done(&w, stop).await;
    let order = timeline(&[&stopped, &restarted]);
    assert_eq!(stopped["result"]["checkpoint_refresh"], "saved", "{order}");
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
}
#[tokio::test]
async fn checkpoint_refresh_blank_neighbor_waits_for_the_executor_only_to_restore() {
    // Open for the Stop checkpoints; closed again so this network's export holds the shared
    // executor while the neighbor's blank coordinator needs restoring.
    let gate = Gate::new();
    gate.release();
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-gate", &gate.path()]).await;
    let id = Uuid::new_v4();
    let address = format!("127.0.0.1:{}", port());
    let state = w.dir.path().join("neighbor");
    std::fs::create_dir_all(&state).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let neighbor = |blank: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
        command.args([
            "--listen",
            &address,
            "--network-id",
            &id.to_string(),
            "--devices",
            "2",
        ]);
        if blank {
            command
                .arg("--blank")
                .arg("--security-state")
                .arg(state.join("radio.json"));
        }
        Process(
            command
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        )
    };
    let original = neighbor(false);
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    let mut n = config.networks[0].clone();
    n.id = id;
    n.name = "Neighbor".into();
    n.transport = format!("tcp:{address}");
    config.networks.push(n);
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    multiple_network_tests::networks_ready(&w, 2).await;
    let neighbor_id = id.to_string();
    let stopped = run(
        &w,
        &coordinator_recovery_tests::control(&w, &neighbor_id, "network.stop", json!({})).await,
    )
    .await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    // The neighbor's coordinator is replaced by a blank one.
    drop(original);
    let _blank = neighbor(true);
    let resolved = config.resolved_network(&config.networks[1]).unwrap();
    for _ in 0..100 {
        if zeesm::backup_radio::inspect(&resolved, tokio::time::Instant::now() + Wait::from_secs(1))
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    // This network's export holds the executor.
    assert_eq!(
        run(&w, &control(&w, "network.stop", json!({})).await).await["status"],
        "succeeded"
    );
    gate.close();
    let key = zeesm::backup_archive::generate_identity();
    let mut export = control(
        &w,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    )
    .await;
    export["timeout_ms"] = json!(60000);
    let export: Value = w.submit(&export).await.json().await.unwrap();
    let export = export["operation_id"].as_str().unwrap().to_owned();
    // The neighbor's start inspects without the executor, finds the blank coordinator and
    // waits for the executor only to restore it.
    let mut start =
        coordinator_recovery_tests::control(&w, &neighbor_id, "network.start", json!({})).await;
    start["timeout_ms"] = json!(30000);
    let start: Value = w.submit(&start).await.json().await.unwrap();
    let start = start["operation_id"].as_str().unwrap().to_owned();
    tokio::time::sleep(Wait::from_secs(3)).await;
    let waiting = w.get(&format!("/api/v1/operations/{start}")).await;
    let held = w.get(&format!("/api/v1/operations/{export}")).await;
    let order = timeline(&[&waiting, &held]);
    assert_eq!(waiting["status"], "running", "{order}");
    assert_eq!(held["status"], "running", "{order}");
    let n = w.get(&format!("/api/v1/networks/{neighbor_id}")).await;
    assert_ne!(n["progress"]["stage"], "restoring_coordinator", "{n}");
    gate.release();
    let exported = done(&w, &export).await;
    let started = done(&w, &start).await;
    let order = timeline(&[&exported, &started]);
    assert_eq!(exported["status"], "succeeded", "{order}");
    assert_eq!(started["status"], "succeeded", "{order}\n{started}");
    assert_eq!(
        w.get(&format!("/api/v1/networks/{neighbor_id}")).await["state"],
        "ready"
    );
    // The restore ran through the executor after the export released it.
    let operations = w.get("/api/v1/operations?limit=50").await;
    let recover = operations["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["action"] == "network.recover" && o["target"]["id"] == neighbor_id)
        .cloned()
        .unwrap_or_else(|| panic!("no automatic restore: {operations}"));
    assert_eq!(recover["status"], "succeeded", "{recover}");
    assert!(
        recover["created_at"].as_str() >= exported["updated_at"].as_str(),
        "{}",
        timeline(&[&exported, &recover])
    );
}
#[tokio::test]
async fn checkpoint_refresh_process_loss_never_publishes_partial_freshness() {
    // The capture stays held until the daemon is gone.
    let gate = Gate::new();
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-gate", &gate.path()]).await;
    let request = control(&w, "network.stop", json!({})).await;
    let receipt: Value = w.submit(&request).await.json().await.unwrap();
    capture_phase(&w).await;
    w.daemon.take();
    assert!(!fresh(&w));
    replace_radio(&mut w, "normal", 0).await;
    restart_http(&mut w).await;
    let outcome = done(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(outcome["status"], "unknown", "{outcome}");
    assert!(!fresh(&w));
    // After the restart the network can read as stopped before startup recovery records why;
    // wait for the recorded reason rather than the first stopped state.
    let mut last = Value::Null;
    for _ in 0..250 {
        let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        if n["state"] == "stopped" && n["error"].is_string() {
            // The blank radio cannot be restored: no fresh checkpoint was published.
            assert_eq!(n["diagnostic"], "blank_radio", "{n}");
            assert_eq!(n["blank_radio"]["checkpoint"]["available"], false, "{n}");
            return;
        }
        last = n;
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    panic!("blank radio with missing checkpoint was not left stopped with a reason: {last}");
}
