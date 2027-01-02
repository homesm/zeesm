use super::*;
use rusqlite::{Connection, params};
pub(super) async fn control(w: &World, network: &str, action: &str, args: Value) -> Value {
    let mut body = request("network", network, action, args);
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{network}")).await["revision"].clone();
    body["timeout_ms"] = json!(10000);
    body
}
pub(super) async fn export(w: &World, network: &str) -> Value {
    let stopped =
        backup_export_tests::run(w, &control(w, network, "network.stop", json!({})).await).await;
    assert_eq!(stopped["status"], "succeeded");
    let identity = zeesm::backup_archive::generate_identity();
    let exported = backup_export_tests::run(
        w,
        &control(
            w,
            network,
            "network.backup.export",
            json!({"recipients":[identity.to_public().to_string()]}),
        )
        .await,
    )
    .await;
    assert_eq!(exported["status"], "succeeded", "{exported}");
    exported
}
#[tokio::test]
async fn coordinator_recovery_uncertain_write_survives_restart_without_blocking_neighbors() {
    let (mut w, networks, _emulators) = multiple_network_tests::start_four(2).await;
    let network = &networks[1];
    automatic_recovery_tests::policy(&w, network, true).await;
    let exported = export(&w, network).await;
    w.daemon.take();
    let mut conn = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let id = Uuid::new_v4();
    let created = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
    // Model a process loss after the atomic write-intent commit. Security comes
    // from a real stopped-emulator export; never print or retain its plaintext.
    let tx = conn.transaction().unwrap();
    let source: String = tx
        .query_row(
            "SELECT metadata FROM coordinator_checkpoints WHERE network=?1 AND slot=0",
            [network],
            |r| r.get(0),
        )
        .unwrap();
    let source: Value = serde_json::from_str(&source).unwrap();
    let intent = json!({"operation_id":id,"source":source,"target_coordinator_id":source["coordinator_id"],"target_backend":"emulator","target_fingerprint":"a".repeat(64),"created_at":created});
    tx.execute("INSERT INTO coordinator_restores SELECT network,?2,body FROM coordinator_checkpoints WHERE network=?1 AND slot=0",params![network,intent.to_string()]).unwrap();
    let mut op = exported.clone();
    op["operation_id"] = json!(id);
    op["request_id"] = json!(Uuid::new_v4());
    op["action"] = json!("network.restore");
    op["status"] = json!("running");
    op["created_at"] = json!(created);
    op["updated_at"] = json!(created);
    op["deadline"] = json!(created);
    op["result"] = Value::Null;
    op["progress"] = Value::Null;
    op["evidence"] = json!([]);
    tx.execute(
        "INSERT INTO operations VALUES(?1,'admin',?2,?3,?4)",
        params![
            id.to_string(),
            op["request_id"].as_str().unwrap(),
            "b".repeat(64),
            op.to_string()
        ],
    )
    .unwrap();
    tx.commit().unwrap();
    w.restart().await;
    multiple_network_tests::networks_ready(&w, 3).await;
    let n = w.get(&format!("/api/v1/networks/{network}")).await;
    assert_eq!(n["state"], "stopped");
    assert_eq!(n["desired_state"], "stopped");
    assert_eq!(n["lifecycle_operation"], id.to_string());
    assert!(n["error"].as_str().unwrap().contains("restore"));
    assert_eq!(
        w.get(&format!("/api/v1/operations/{id}")).await["status"],
        "unknown"
    );
    let start = control(&w, network, "network.start", json!({})).await;
    let response = w.submit(&start).await;
    assert_eq!(response.status(), 409);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("restore_unresolved")
    );
    let resources = w.get("/api/v1/resources?limit=250").await;
    let r = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["network_id"] == networks[0]
                && r["components"].as_array().unwrap().iter().any(|c| {
                    c["capabilities"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|cap| cap["commands"].get("switch.set").is_some())
                })
        })
        .unwrap();
    let c = r["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cap| cap["commands"].get("switch.set").is_some())
        })
        .unwrap();
    let changed = execute(
        &w,
        "component",
        c["id"].as_str().unwrap(),
        "switch.set",
        json!({"on":true}),
    )
    .await;
    assert_eq!(changed["status"], "succeeded");
    // Expired uncertainty cannot be pruned on the following startup.
    w.daemon.take();
    conn.execute(
        "UPDATE operations SET body=json_set(body,'$.updated_at',?2) WHERE id=?1",
        params![id.to_string(), created],
    )
    .unwrap();
    w.restart().await;
    multiple_network_tests::networks_ready(&w, 3).await;
    assert_eq!(
        w.get(&format!("/api/v1/operations/{id}")).await["status"],
        "unknown"
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM coordinator_restores", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}
#[tokio::test]
async fn coordinator_recovery_corrupt_checkpoint_rejects_startup_without_rewriting_database() {
    let mut w = World::start(false).await;
    export(&w, NETWORK).await;
    w.daemon.take();
    let conn = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    conn.execute(
        "UPDATE coordinator_checkpoints SET body=?1",
        [b"invalid-private-recovery-record".as_slice()],
    )
    .unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(conn);
    storage_recovery_tests::rejected(&w).await;
}

pub(super) async fn replace_radio(
    w: &mut World,
    mode: &str,
    delay: u64,
) -> zeesm::config::NetworkConfig {
    replace_radio_devices(w, mode, delay, 2).await
}
pub(super) async fn replace_radio_devices(
    w: &mut World,
    mode: &str,
    delay: u64,
    devices: usize,
) -> zeesm::config::NetworkConfig {
    let _ = w._emulator.0.kill();
    let _ = w._emulator.0.wait();
    let config = zeesm::config::Config::load(&w.config).unwrap();
    let network = config.resolved_network(&config.networks[0]).unwrap();
    let directory = w.dir.path().join("replacement");
    std::fs::create_dir_all(&directory).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    w._emulator = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"))
            .args([
                "--listen",
                network.transport.strip_prefix("tcp:").unwrap(),
                "--network-id",
                NETWORK,
                "--devices",
                &devices.to_string(),
                "--blank",
                "--backup-mode",
                mode,
                "--restore-delay-ms",
                &delay.to_string(),
                "--security-state",
            ])
            .arg(directory.join("radio.json"))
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
            return network;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    panic!("replacement coordinator did not become inspectable")
}
pub(super) async fn restart_http(w: &mut World) {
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
    for _ in 0..150 {
        if w.client
            .get(format!("{}/api/v1/health", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .is_ok_and(|r| r.status() == 200)
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(30)).await;
    }
    panic!("daemon API failed restart");
}
#[tokio::test]
async fn coordinator_recovery_restores_blank_radio_preserves_devices_and_idempotent_receipts() {
    let mut w = World::start(false).await;
    let identities = w.component().await;
    export(&w, NETWORK).await;
    let config = replace_radio(&mut w, "normal", 0).await;
    let before =
        zeesm::backup_radio::inspect(&config, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap();
    assert!(before.network_id.is_none());
    let body = control(&w, NETWORK, "network.recover", json!({})).await;
    let op = backup_export_tests::run(&w, &body).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["security_state_verified"], true);
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "stopped"
    );
    let after =
        zeesm::backup_radio::inspect(&config, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap();
    assert_eq!(after.network_id, Some(NETWORK.parse().unwrap()));
    assert_ne!(after.revision, before.revision);
    assert_eq!(
        backup_export_tests::run(&w, &body).await["operation_id"],
        op["operation_id"]
    );
    assert_eq!(
        backup_export_tests::run(&w, &control(&w, NETWORK, "network.start", json!({})).await).await
            ["status"],
        "succeeded"
    );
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
    w.restart().await;
    assert_eq!(
        backup_export_tests::run(&w, &body).await["operation_id"],
        op["operation_id"]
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
async fn coordinator_recovery_reconciles_committed_radio_after_lost_readback_and_daemon_restart() {
    let mut w = World::start(false).await;
    automatic_recovery_tests::policy(&w, NETWORK, true).await;
    export(&w, NETWORK).await;
    replace_radio(&mut w, "stall", 0).await;
    let mut body = control(&w, NETWORK, "network.recover", json!({})).await;
    body["timeout_ms"] = json!(1500);
    let uncertain = backup_export_tests::run(&w, &body).await;
    assert_eq!(uncertain["status"], "unknown", "{uncertain}");
    let first = uncertain["operation_id"].as_str().unwrap();
    assert_eq!(
        w.submit(&control(&w, NETWORK, "network.start", json!({})).await)
            .await
            .status(),
        409
    );
    restart_http(&mut w).await;
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "stopped"
    );
    let config = replace_radio(&mut w, "normal", 0).await;
    let before =
        zeesm::backup_radio::inspect(&config, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap();
    assert_eq!(before.network_id, Some(NETWORK.parse().unwrap()));
    let reconciled = backup_export_tests::run(
        &w,
        &control(&w, NETWORK, "network.recover", json!({})).await,
    )
    .await;
    assert_eq!(reconciled["status"], "succeeded", "{reconciled}");
    assert_eq!(reconciled["result"]["restored_operation_id"], first);
    assert_eq!(
        w.get(&format!("/api/v1/operations/{first}")).await["status"],
        "succeeded"
    );
    let after =
        zeesm::backup_radio::inspect(&config, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap();
    assert_eq!(
        before.revision, after.revision,
        "reconciliation must not rewrite an already restored radio"
    );
    assert_eq!(
        backup_export_tests::run(&w, &body).await["operation_id"],
        first
    );
}
#[tokio::test]
async fn coordinator_recovery_rejects_occupied_radios_and_stale_counter_evidence() {
    let mut w = World::start(false).await;
    export(&w, NETWORK).await;
    let occupied = backup_export_tests::run(
        &w,
        &control(&w, NETWORK, "network.recover", json!({})).await,
    )
    .await;
    assert_eq!(occupied["status"], "failed");
    assert_eq!(occupied["error"]["code"], "coordinator_not_blank");
    assert_eq!(
        backup_export_tests::run(&w, &control(&w, NETWORK, "network.start", json!({})).await).await
            ["status"],
        "succeeded"
    );
    backup_export_tests::stop(&w).await;
    Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap().execute_batch("UPDATE coordinator_checkpoints SET metadata=json_set(metadata,'$.restorable',json('false'));").unwrap();
    let config = replace_radio(&mut w, "normal", 0).await;
    let stale = backup_export_tests::run(
        &w,
        &control(&w, NETWORK, "network.recover", json!({})).await,
    )
    .await;
    assert_eq!(stale["status"], "failed");
    assert_eq!(stale["error"]["code"], "checkpoint_stale");
    assert!(
        zeesm::backup_radio::inspect(&config, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap()
            .network_id
            .is_none()
    );
}
#[tokio::test]
async fn coordinator_recovery_rechecks_revoked_authority_before_radio_commit() {
    let mut w = World::start(false).await;
    let token = w
        .grant(
            "recover-owner",
            &["read", "network.manage", "backup.manage"],
            &[],
        )
        .await;
    export(&w, NETWORK).await;
    let config = replace_radio(&mut w, "normal", 1500).await;
    let body = control(&w, NETWORK, "network.recover", json!({})).await;
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(token)
        .json(&body)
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
    let revoke=w.client.post(format!("{}/api/v1/credentials/recover-owner/revoke",w.url)).bearer_auth(&w.token).json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).send().await.unwrap();
    assert_eq!(revoke.status(), 202);
    let op = backup_export_tests::done(&w, receipt["operation_id"].as_str().unwrap()).await;
    // The writer stopped at the refused authority, before its radio commit: the recovery fails
    // with that refusal and leaves no journal behind.
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "unauthenticated", "{op}");
    assert_eq!(
        db.query_row("SELECT count(*) FROM coordinator_restores", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(
        zeesm::backup_radio::inspect(&config, tokio::time::Instant::now() + Wait::from_secs(2))
            .await
            .unwrap()
            .network_id
            .is_none(),
        "revoked caller must not commit radio state"
    );
    let result = backup_export_tests::run(
        &w,
        &control(&w, NETWORK, "network.recover", json!({})).await,
    )
    .await;
    assert_eq!(result["status"], "succeeded", "{result}");
}

#[tokio::test]
async fn coordinator_recovery_discovery_requires_management_and_stopped_identity() {
    let mut w = World::start(false).await;
    let limited = w
        .grant("backup-reader", &["read", "backup.manage"], &[])
        .await;
    let url = format!(
        "{}/api/v1/actions?target_kind=network&target_id={NETWORK}",
        w.url
    );
    let actions: Value = w
        .client
        .get(&url)
        .bearer_auth(&limited)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "network.recover")
    );
    let body = control(&w, NETWORK, "network.recover", json!({})).await;
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&limited)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    let action = actions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "network.recover")
        .unwrap();
    assert_eq!(action["available"], false);
    assert_eq!(action["unavailable_reason"], "network_stop_required");
    backup_export_tests::stop(&w).await;
    Connection::open(w.dir.path().join("data/zeesm.sqlite"))
        .unwrap()
        .execute_batch("DELETE FROM coordinator_checkpoints;")
        .unwrap();
    let missing = backup_export_tests::run(
        &w,
        &control(&w, NETWORK, "network.recover", json!({})).await,
    )
    .await;
    assert_eq!(missing["status"], "failed");
    assert_eq!(missing["error"]["code"], "checkpoint_missing");
    export(&w, NETWORK).await;
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    assert_eq!(
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == "network.recover")
            .unwrap()["available"],
        true
    );
}
