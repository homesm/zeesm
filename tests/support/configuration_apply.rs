use super::*;

pub(super) async fn candidate(w: &World) -> (Value, zeesm::config::Config) {
    let current = w.get("/api/v1/configuration").await;
    let config = toml::from_str(current["document"].as_str().unwrap()).unwrap();
    (current, config)
}
pub(super) fn application(config: &zeesm::config::Config, revision: &Value) -> Value {
    let mut body = request(
        "service",
        "daemon",
        "configuration.apply",
        json!({"document":toml::to_string(config).unwrap()}),
    );
    body["expected_revision"] = revision.clone();
    body["timeout_ms"] = json!(30000);
    body
}
pub(super) async fn accepted(w: &World, body: &Value) -> Value {
    let response = w.submit_settled(body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    response.json().await.unwrap()
}
pub(super) async fn outcome(w: &World, id: &str) -> Value {
    for attempt in 0..100 {
        if let Ok(response) = w
            .client
            .get(format!("{}/api/v1/operations/{id}", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            && response.status() == 200
            && let Ok(op) = response.json::<Value>().await
            && !["queued", "running"].contains(&op["status"].as_str().unwrap_or("running"))
        {
            return op;
        }
        // Keep fast local completions responsive without exhausting the API's
        // request allowance while a radio operation or metadata fetch waits.
        tokio::time::sleep(Wait::from_millis(if attempt < 5 { 40 } else { 150 })).await;
    }
    panic!("configuration operation did not complete: {id}");
}
/// A committed activation is held open: Start is refused before admission, so no start
/// inspection and no restore can begin, and the same Start restores the blank coordinator
/// once the activation has finished.
#[tokio::test]
async fn configuration_activation_holds_back_starts_and_restores_until_it_ends() {
    use backup_export_tests::{control, run, stop_just_started};
    let mut w = World::start(false).await;
    let stopped = stop_just_started(&w).await;
    assert_eq!(
        stopped["result"]["checkpoint_refresh"], "saved",
        "{stopped}"
    );
    // Debug builds hold each committed activation open for this long.
    w.env
        .push(("ZEESM_TEST_ACTIVATION_HOLD_MS".into(), "6000".into()));
    w.launch().await;
    // Autostart may have started it again; it must be stopped before its radio is replaced.
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    if n["state"] != "stopped" {
        let stopped = stop_just_started(&w).await;
        assert_eq!(stopped["status"], "succeeded", "{stopped}");
    }
    // A start would now have to restore the coordinator.
    coordinator_recovery_tests::replace_radio(&mut w, "normal", 0).await;
    let (current, mut config) = candidate(&w).await;
    config.availability.ping = !config.availability.ping;
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    let apply = receipt["operation_id"].as_str().unwrap().to_owned();
    // The commit records the catalog fingerprint; the activation is held from then on.
    let mut committed = false;
    for _ in 0..100 {
        let op = w.get(&format!("/api/v1/operations/{apply}")).await;
        if op["result"]["catalog_fingerprint"].is_string() {
            assert_eq!(op["status"], "running", "{op}");
            committed = true;
            break;
        }
        // The credential allows 20 requests a second.
        tokio::time::sleep(Wait::from_millis(60)).await;
    }
    assert!(committed, "the activation was not committed");
    let refused = w
        .submit(&control(&w, "network.start", json!({})).await)
        .await;
    assert_eq!(refused.status(), 503);
    let refused: Value = refused.json().await.unwrap();
    assert_eq!(refused["code"], "configuration_activating", "{refused}");
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(n["state"], "stopped", "{n}");
    let applied = outcome(&w, &apply).await;
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let mut start = control(&w, "network.start", json!({})).await;
    start["timeout_ms"] = json!(30000);
    let started = run(&w, &start).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let operations = w.get("/api/v1/operations?limit=50").await;
    let recover = operations["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["action"] == "network.recover")
        .cloned()
        .unwrap_or_else(|| panic!("no automatic restore: {operations}"));
    assert_eq!(recover["status"], "succeeded", "{recover}");
    assert!(
        recover["created_at"].as_str() >= applied["updated_at"].as_str(),
        "{}",
        timeline(&[&applied, &recover])
    );
}
#[tokio::test]
async fn configuration_apply_live_is_durable_idempotent_and_keeps_device_control() {
    let mut w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let (current, mut config) = candidate(&w).await;
    assert_eq!(current["apply_available"], true);
    config.networks[0].name = "Applied live".into();
    let body = application(&config, &current["revision"]);
    let receipt = accepted(&w, &body).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["file_reconciled"], true);
    assert_eq!(
        w.get("/api/v1/info").await["epoch"],
        epoch,
        "live settings restarted the core"
    );
    assert_eq!(
        accepted(&w, &body).await["operation_id"],
        receipt["operation_id"]
    );
    assert_eq!(w.get("/api/v1/configuration").await["revision"], "2");
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["name"],
        "Applied live"
    );
    assert_eq!(
        zeesm::config::Config::load(&w.config).unwrap().networks[0].name,
        "Applied live"
    );
    let mut stale = body.clone();
    stale["request_id"] = json!(Uuid::new_v4());
    assert_eq!(w.submit(&stale).await.status(), 409);
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    w.restart().await;
    assert_eq!(w.get("/api/v1/configuration").await["revision"], "2");
    assert_eq!(
        accepted(&w, &body).await["operation_id"],
        receipt["operation_id"]
    );
    assert_eq!(
        w.get("/api/v1/configuration/previous").await["revision"],
        "1"
    );
}
#[tokio::test]
async fn configuration_apply_failed_preparation_preserves_effective_source_and_radio() {
    let w = World::start(false).await;
    let (current, original) = candidate(&w).await;
    let bytes = std::fs::read(&w.config).unwrap();
    let busy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    for mode in 0..3 {
        let mut config = original.clone();
        match mode {
            0 => config.api.token_file = Some(w.dir.path().join("missing-token")),
            1 => config.api.listen = busy.local_addr().unwrap(),
            _ => config.data_dir = w.dir.path().join("other-storage"),
        };
        let receipt = accepted(&w, &application(&config, &current["revision"])).await;
        let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"], "failed", "{op}");
        assert_eq!(std::fs::read(&w.config).unwrap(), bytes);
        assert_eq!(w.get("/api/v1/configuration").await, current);
    }
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
}
#[tokio::test]
async fn configuration_apply_restart_keeps_committed_settings_after_shutdown_warnings() {
    // The coordinator cannot be backed up, so the restart's shutdown checkpoint fails and leaves
    // a warning on the network; the committed settings still start.
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-mode", "invalid-page"]).await;
    let (current, mut config) = candidate(&w).await;
    config.api.listen = format!("127.0.0.1:{}", port()).parse().unwrap();
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    w.url = format!("http://{}", config.api.listen);
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let view = w.get("/api/v1/configuration").await;
    assert_eq!(
        view["configuration"]["api"]["listen"],
        config.api.listen.to_string()
    );
    assert_ne!(view["revision"], current["revision"]);
}
#[tokio::test]
async fn configuration_apply_restart_rebuilds_runtime_listener_and_preserves_identity() {
    let mut w = World::start(false).await;
    let devices = w.get("/api/v1/resources").await;
    let (current, mut config) = candidate(&w).await;
    config.api.listen = format!("127.0.0.1:{}", port()).parse().unwrap();
    let old_url = w.url.clone();
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    w.url = format!("http://{}", config.api.listen);
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    for _ in 0..100 {
        if w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"] == "ready" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(40)).await;
    }
    assert_eq!(
        w.get("/api/v1/configuration").await["configuration"]["api"]["listen"],
        config.api.listen.to_string()
    );
    let retained = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    assert_eq!(retained.query_row("SELECT count(*) FROM coordinator_checkpoints WHERE slot=0 AND json_extract(metadata,'$.restorable')=0", [], |r| r.get::<_, i64>(0)).unwrap(), 1,
        "activation shutdown must retain a checkpoint, invalidated by resumed traffic");
    assert!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["error"].is_null());
    assert!(
        w.client
            .get(format!("{old_url}/api/v1/info"))
            .bearer_auth(&w.token)
            .send()
            .await
            .is_err()
    );
    let after = w.get("/api/v1/resources").await;
    assert_eq!(
        devices["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].clone())
            .collect::<Vec<_>>(),
        after["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].clone())
            .collect::<Vec<_>>()
    );
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
}
#[tokio::test]
async fn configuration_apply_reloads_credentials_and_invalidates_existing_browser_authority() {
    let mut w = World::start(false).await;
    let (current, config) = candidate(&w).await;
    let session = w
        .client
        .post(format!("{}/api/v1/session", w.url))
        .bearer_auth(&w.token)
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
    let old = w.token.clone();
    let fresh = hex::encode(rand::random::<[u8; 32]>());
    std::fs::write(config.api.token_file.as_ref().unwrap(), &fresh).unwrap();
    let body = application(&config, &current["revision"]);
    let receipt = accepted(&w, &body).await;
    w.token = fresh;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/info", w.url))
            .bearer_auth(old)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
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
    assert_eq!(
        accepted(&w, &body).await["operation_id"],
        receipt["operation_id"]
    );
    assert_eq!(w.get("/api/v1/configuration").await["revision"], "2");
}
#[tokio::test]
async fn configuration_activation_recovers_committed_intent_and_rolls_back_unusable_inputs() {
    for broken in [false, true] {
        let mut w = World::start(false).await;
        let old_source = std::fs::read(&w.config).unwrap();
        let (current, mut config) = candidate(&w).await;
        config.networks[0].name = "Recovered activation".into();
        let body = application(&config, &current["revision"]);
        let receipt = accepted(&w, &body).await;
        let id = receipt["operation_id"].as_str().unwrap();
        let mut op = outcome(&w, id).await;
        assert_eq!(op["status"], "succeeded");
        w.daemon.take();
        if broken {
            config.api.token_file = Some(w.dir.path().join("missing-recovery-token"));
        }
        op["status"] = json!("running");
        op["evidence"] = json!([]);
        op["result"]["file_reconciled"] = json!(false);
        op["result"]["fingerprint"] = json!(zeesm::configuration::fingerprint(&config));
        let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
        conn.execute(
            "UPDATE configuration SET document=?1,fingerprint=?2 WHERE slot=0",
            rusqlite::params![
                toml::to_string(&config).unwrap(),
                zeesm::configuration::fingerprint(&config)
            ],
        )
        .unwrap();
        conn.execute(
            "UPDATE operations SET body=?1 WHERE id=?2",
            rusqlite::params![op.to_string(), id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO configuration_activation VALUES(1,?1,?2,'committed')",
            rusqlite::params![
                id,
                std::fs::canonicalize(&w.config).unwrap().to_str().unwrap()
            ],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        drop(conn);
        std::fs::write(&w.config, &old_source).unwrap();
        w.restart().await;
        let recovered = outcome(&w, id).await;
        assert_eq!(
            recovered["status"],
            if broken { "failed" } else { "succeeded" },
            "{recovered}"
        );
        let expected = if broken {
            "Test network"
        } else {
            "Recovered activation"
        };
        assert_eq!(w.get("/api/v1/configuration").await["revision"], "2");
        assert_eq!(
            zeesm::config::Config::load(&w.config).unwrap().networks[0].name,
            expected
        );
        assert_eq!(
            accepted(&w, &body).await["operation_id"],
            receipt["operation_id"]
        );
        let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM configuration_activation", [], |r| r
                .get::<_, i64>(
                0
            ))
            .unwrap(),
            0
        );
        let (_, component) = w.component().await;
        assert_eq!(
            execute(
                &w,
                "component",
                &component,
                "switch.set",
                json!({"on":true})
            )
            .await["status"],
            "succeeded"
        );
    }
}
#[cfg(feature = "ui")]
#[tokio::test]
async fn configuration_apply_enables_and_disables_ui_on_existing_http_connections() {
    let w = World::start(false).await;
    let package = super::ui_package_tests::package(&w);
    for enabled in [true, false, true] {
        let (current, mut config) = candidate(&w).await;
        config.ui.enabled = enabled;
        config.ui.assets_dir = package.clone();
        let receipt = accepted(&w, &application(&config, &current["revision"])).await;
        assert_eq!(
            outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
            "succeeded"
        );
        let response = w.client.get(&w.url).send().await.unwrap();
        assert_eq!(response.status(), if enabled { 200 } else { 404 });
        let _ = response.bytes().await.unwrap();
    }
}
#[tokio::test]
async fn configuration_schema_four_migration_preserves_revision_and_operation_receipts() {
    let mut w = World::start(false).await;
    let (current, mut config) = candidate(&w).await;
    config.networks[0].name = "Schema four".into();
    let body = application(&config, &current["revision"]);
    let receipt = accepted(&w, &body).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    w.daemon.take();
    let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    conn.execute_batch("DROP TABLE configuration_activation; PRAGMA user_version=4; PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    drop(conn);
    w.restart().await;
    assert_eq!(w.get("/api/v1/configuration").await["revision"], "2");
    assert_eq!(
        accepted(&w, &body).await["operation_id"],
        receipt["operation_id"]
    );
    let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    assert_eq!(
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        16
    );
}

#[tokio::test]
async fn configuration_apply_reloads_replaced_api_tls_files_and_keeps_other_live_changes_live() {
    let mut w = World::start(false).await;
    let generate = |name: &str| {
        let certificate = w.dir.path().join(format!("{name}.pem"));
        let key = w.dir.path().join(format!("{name}.key"));
        assert!(
            Command::new("openssl")
                .args([
                    "req",
                    "-x509",
                    "-newkey",
                    "rsa:2048",
                    "-nodes",
                    "-sha256",
                    "-days",
                    "1",
                    "-subj",
                    "/CN=localhost",
                    "-addext",
                    "subjectAltName=DNS:localhost,IP:127.0.0.1",
                    "-addext",
                    "basicConstraints=critical,CA:FALSE",
                    "-addext",
                    "extendedKeyUsage=serverAuth",
                    "-keyout"
                ])
                .arg(&key)
                .arg("-out")
                .arg(&certificate)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        (certificate, key)
    };
    let (first, key) = generate("first");
    let (second, second_key) = generate("second");
    let old_root = reqwest::Certificate::from_pem(&std::fs::read(&first).unwrap()).unwrap();
    let new_root = reqwest::Certificate::from_pem(&std::fs::read(&second).unwrap()).unwrap();
    let (current, mut config) = candidate(&w).await;
    config.api.tls = Some(zeesm::config::Tls {
        certificate_file: first.clone(),
        private_key_file: key.clone(),
    });
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    w.url = w.url.replace("http://", "https://");
    w.client = Client::builder()
        .add_root_certificate(old_root.clone())
        .add_root_certificate(new_root.clone())
        .build()
        .unwrap();
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let (current, mut config) = candidate(&w).await;
    config.networks[0].name = "TLS live label".into();
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    std::fs::copy(second, first).unwrap();
    std::fs::copy(second_key, key).unwrap();
    let (current, config) = candidate(&w).await;
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_ne!(w.get("/api/v1/info").await["epoch"], epoch);
    assert!(
        Client::builder()
            .add_root_certificate(old_root)
            .build()
            .unwrap()
            .get(format!("{}/api/v1/info", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .is_err()
    );
    assert_eq!(
        Client::builder()
            .add_root_certificate(new_root)
            .build()
            .unwrap()
            .get(format!("{}/api/v1/info", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

#[tokio::test]
async fn configuration_apply_requires_global_authority_and_rejects_invalid_service_targets() {
    let mut w = World::start(false).await;
    let (resource, _) = w.component().await;
    let reader = w.grant("config-reader", &["read"], &[]).await;
    let scoped = w
        .grant(
            "config-scoped",
            &["read", "configuration.manage"],
            &[&resource],
        )
        .await;
    let (current, config) = candidate(&w).await;
    let body = application(&config, &current["revision"]);
    for token in [reader, scoped] {
        let response = w
            .client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
    }
    let mut wrong = body.clone();
    wrong["target"]["id"] = json!(Uuid::new_v4());
    assert!(w.submit(&wrong).await.status().is_client_error());
    assert_eq!(w.get("/api/v1/configuration").await, current);
    assert_eq!(w.get("/api/v1/operations").await["items"], json!([]));
}

/// A configuration file the daemon cannot write fails the save as an operation: the gateway
/// keeps running with its previous settings, the activation intent ends, and a later save
/// works once the file can be written.
#[tokio::test]
async fn configuration_file_failure_fails_the_save_and_keeps_the_gateway_running() {
    let mut w = World::start(false).await;
    let (current, mut config) = candidate(&w).await;
    let saved = w.dir.path().join("config.saved");
    std::fs::rename(&w.config, &saved).unwrap();
    std::fs::create_dir(&w.config).unwrap();
    config.networks[0].name = "Must not become active".into();
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    let operation = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(operation["status"], "failed", "{operation}");
    assert_eq!(operation["error"]["code"], "configuration_file_failed");
    assert_eq!(operation["error"]["cause"], "write_failed");
    assert_eq!(operation["progress"]["stage"], "rolled_back");
    assert!(
        w.daemon.as_mut().unwrap().0.try_wait().unwrap().is_none(),
        "the failed save ended the daemon"
    );
    let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    assert_eq!(
        conn.query_row("SELECT count(*) FROM configuration_activation", [], |r| r
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        0,
        "the activation intent ended"
    );
    drop(conn);
    // The gateway runs on with the settings it had: the admitted revision stays monotonic.
    let after = w.get("/api/v1/configuration").await;
    assert_eq!(after["revision"], "2");
    assert_eq!(
        after["configuration"]["networks"][0]["name"],
        "Test network"
    );
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["name"],
        "Test network"
    );
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    // Once the file can be written, the next save applies.
    std::fs::remove_dir(&w.config).unwrap();
    std::fs::rename(saved, &w.config).unwrap();
    let (current, mut config) = candidate(&w).await;
    config.networks[0].name = "Saved later".into();
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    let operation = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(operation["status"], "succeeded", "{operation}");
    assert_eq!(
        zeesm::config::Config::load(&w.config).unwrap().networks[0].name,
        "Saved later"
    );
    w.restart().await;
    assert_eq!(w.get("/api/v1/configuration").await["revision"], "3");
}
