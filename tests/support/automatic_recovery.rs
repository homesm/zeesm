use super::*;
use backup_export_tests::{done, run};
use coordinator_recovery_tests::{control, export, replace_radio, restart_http};
use rusqlite::Connection;
pub(super) async fn policy(w: &World, network: &str, manual: bool) {
    let (current, mut config) = configuration_apply_tests::candidate(w).await;
    let n = config
        .networks
        .iter_mut()
        .find(|n| n.id.to_string() == network)
        .unwrap();
    n.recovery = if manual {
        zeesm::config::RecoveryPolicy::Manual
    } else {
        zeesm::config::RecoveryPolicy::RestoreBlank
    };
    let op = run(
        w,
        &network_configuration_tests::edit(n, &current["revision"]),
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
}
async fn start(w: &World) -> Value {
    run(w, &control(w, NETWORK, "network.start", json!({})).await).await
}
async fn assert_blank(config: &zeesm::config::NetworkConfig) {
    assert!(
        zeesm::backup_radio::inspect(config, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap()
            .network_id
            .is_none()
    );
}
#[tokio::test]
async fn automatic_recovery_start_restores_blank_and_preserves_identity_and_retry() {
    let mut w = World::start(false).await;
    let identities = w.component().await;
    export(&w, NETWORK).await;
    replace_radio(&mut w, "normal", 0).await;
    let request = control(&w, NETWORK, "network.start", json!({})).await;
    let op = run(&w, &request).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(run(&w, &request).await["operation_id"], op["operation_id"]);
    assert_eq!(w.component().await, identities);
    assert_eq!(
        execute(
            &w,
            "component",
            &identities.1,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    let db = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM coordinator_restores", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let restorable: bool = db.query_row("SELECT json_extract(metadata,'$.restorable') FROM coordinator_checkpoints WHERE slot=0", [], |r|r.get(0)).unwrap();
    assert!(
        !restorable,
        "ordinary ownership must invalidate the restored checkpoint"
    );
}
#[tokio::test]
async fn automatic_recovery_autostart_restores_before_invalidating_checkpoint() {
    let mut w = World::start(false).await;
    let identities = w.component().await;
    export(&w, NETWORK).await;
    replace_radio(&mut w, "normal", 0).await;
    w.restart().await;
    multiple_network_tests::networks_ready(&w, 1).await;
    assert_eq!(w.component().await, identities);
}
#[tokio::test]
async fn automatic_recovery_manual_policy_is_live_persistent_and_refuses_blank_writes() {
    let mut w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    policy(&w, NETWORK, true).await;
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready"
    );
    export(&w, NETWORK).await;
    let config = replace_radio(&mut w, "normal", 0).await;
    let denied = start(&w).await;
    assert_eq!(denied["status"], "failed", "{denied}");
    // The manual policy reports the blank radio and its ways back instead of restoring.
    assert_eq!(denied["error"]["code"], "blank_radio", "{denied}");
    assert_eq!(
        denied["error"]["details"]["checkpoint"]["available"], true,
        "{denied}"
    );
    assert_blank(&config).await;
    restart_http(&mut w).await;
    for _ in 0..100 {
        if w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"] == "stopped" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(30)).await;
    }
    assert_blank(&config).await;
    policy(&w, NETWORK, false).await;
    assert_eq!(start(&w).await["status"], "succeeded");
}
#[tokio::test]
async fn automatic_recovery_missing_and_stale_checkpoints_leave_radio_blank() {
    for stale in [false, true] {
        let mut w = World::start(false).await;
        if stale {
            export(&w, NETWORK).await;
            assert_eq!(start(&w).await["status"], "succeeded");
        }
        backup_export_tests::stop(&w).await;
        let db = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
        db.execute_batch(if stale {"UPDATE coordinator_checkpoints SET metadata=json_set(metadata,'$.restorable',json('false'));"} else {"DELETE FROM coordinator_checkpoints;"}).unwrap();
        let config = replace_radio(&mut w, "normal", 0).await;
        let op = start(&w).await;
        assert_eq!(op["status"], "failed", "{op}");
        // Start reports the blank radio and why its checkpoint cannot restore it.
        assert_eq!(op["error"]["code"], "blank_radio", "{op}");
        assert_eq!(
            op["error"]["details"]["checkpoint"],
            json!({"available":false,"reason":if stale {
                "checkpoint_stale"
            } else {
                "checkpoint_missing"
            }}),
            "{op}"
        );
        assert_blank(&config).await;
    }
}
#[tokio::test]
async fn automatic_recovery_reconciles_interrupted_write_on_next_start_without_rewriting() {
    let mut w = World::start(false).await;
    export(&w, NETWORK).await;
    replace_radio(&mut w, "stall", 0).await;
    let mut body = control(&w, NETWORK, "network.start", json!({})).await;
    body["timeout_ms"] = json!(1500);
    let uncertain = run(&w, &body).await;
    assert_eq!(uncertain["status"], "failed", "{uncertain}");
    // Wait until the executor has closed its timed-out session and released ownership.
    for _ in 0..100 {
        let ops = w.get("/api/v1/operations").await;
        if !ops["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["action"] == "network.recover" && o["status"] == "running")
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(30)).await;
    }
    let config = replace_radio(&mut w, "normal", 0).await;
    let before =
        zeesm::backup_radio::inspect(&config, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap();
    assert_eq!(before.network_id, Some(NETWORK.parse().unwrap()));
    // Persisted intent is reconciled during daemon autostart.
    w.restart().await;
    multiple_network_tests::networks_ready(&w, 1).await;
    let after =
        zeesm::backup_radio::inspect(&config, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap();
    assert_eq!(
        before.revision, after.revision,
        "readback reconciliation must not repeat the restore write"
    );
    let db = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM coordinator_restores", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}
#[tokio::test]
async fn automatic_recovery_rechecks_start_permission_before_restore_commit() {
    let mut w = World::start(false).await;
    let token = w
        .grant("start-owner", &["read", "network.manage"], &[])
        .await;
    export(&w, NETWORK).await;
    let config = replace_radio(&mut w, "normal", 1500).await;
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(token)
        .json(&control(&w, NETWORK, "network.start", json!({})).await)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let receipt: Value = response.json().await.unwrap();
    let db = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    for _ in 0..100 {
        if db
            .query_row("SELECT count(*) FROM coordinator_restores", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
            > 0
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(10)).await;
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM coordinator_restores", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let revoke=w.client.post(format!("{}/api/v1/credentials/start-owner/revoke",w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).send().await.unwrap();
    assert_eq!(revoke.status(), 202);
    assert_ne!(
        done(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    tokio::time::sleep(Wait::from_millis(1700)).await;
    assert_blank(&config).await;
}
#[tokio::test]
async fn automatic_recovery_restores_one_network_while_neighbors_accept_commands() {
    let (mut w, networks, _radios) = multiple_network_tests::start_four(2).await;
    export(&w, NETWORK).await;
    coordinator_recovery_tests::replace_radio_devices(&mut w, "normal", 25, 200).await;
    let response = w
        .submit(&control(&w, NETWORK, "network.start", json!({})).await)
        .await;
    assert_eq!(response.status(), 202);
    let receipt: Value = response.json().await.unwrap();
    let mut resources = w.get("/api/v1/resources?limit=250").await;
    while let Some(cursor) = resources["next_cursor"].as_str() {
        let page = w
            .get(&format!("/api/v1/resources?limit=250&cursor={cursor}"))
            .await;
        resources["items"]
            .as_array_mut()
            .unwrap()
            .extend(page["items"].as_array().unwrap().iter().cloned());
        resources["next_cursor"] = page["next_cursor"].clone();
    }
    let component = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["network_id"] == networks[1])
        .flat_map(|r| r["components"].as_array().unwrap())
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["commands"].get("switch.set").is_some())
        })
        .unwrap();
    assert_eq!(
        execute(
            &w,
            "component",
            component["id"].as_str().unwrap(),
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    let completed = done(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(completed["status"], "succeeded", "{completed}");
    multiple_network_tests::networks_ready(&w, 4).await;
}

#[tokio::test]
async fn automatic_recovery_rejects_mismatched_occupied_radio_without_overwriting_it() {
    let mut w = World::start(false).await;
    export(&w, NETWORK).await;
    let config = zeesm::config::Config::load(&w.config).unwrap();
    let network = config.resolved_network(&config.networks[0]).unwrap();
    let _ = w._emulator.0.kill();
    let _ = w._emulator.0.wait();
    let other = Uuid::new_v4();
    w._emulator = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"))
            .args([
                "--listen",
                network.transport.strip_prefix("tcp:").unwrap(),
                "--network-id",
                &other.to_string(),
                "--devices",
                "2",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    for _ in 0..100 {
        if zeesm::backup_radio::inspect(&network, tokio::time::Instant::now() + Wait::from_secs(1))
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    let before =
        zeesm::backup_radio::inspect(&network, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap();
    let op = start(&w).await;
    assert_eq!(op["status"], "failed");
    assert_eq!(op["error"]["code"], "coordinator_identity_mismatch");
    let after =
        zeesm::backup_radio::inspect(&network, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap();
    assert_eq!(after.network_id, Some(other));
    assert_eq!(before.revision, after.revision);
}
#[tokio::test]
async fn automatic_recovery_cannot_resume_when_checkpoint_invalidation_cannot_commit() {
    let w = World::start(false).await;
    export(&w, NETWORK).await;
    let db = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_checkpoint_invalidation BEFORE UPDATE ON coordinator_checkpoints BEGIN SELECT RAISE(ABORT,'injected checkpoint failure'); END;").unwrap();
    let op = start(&w).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "recovery_storage_unavailable");
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "stopped"
    );
    db.execute_batch("DROP TRIGGER fail_checkpoint_invalidation")
        .unwrap();
    assert_eq!(start(&w).await["status"], "succeeded");
}
