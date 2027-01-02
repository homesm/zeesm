use super::*;
use rusqlite::Connection;

fn database(w: &World) -> Connection {
    Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap()
}
async fn previous(w: &World) -> reqwest::Response {
    w.client
        .get(format!("{}/api/v1/configuration/previous", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap()
}
async fn rejected_start(w: &World) {
    let path = w.dir.path().join("data/zeesm.sqlite");
    let before = std::fs::read(&path).unwrap();
    let output = tokio::time::timeout(
        Wait::from_secs(5),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["serve", "--config"])
            .arg(&w.config)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!output.status.success());
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!errors.contains("API ready"), "{errors}");
    assert!(!errors.contains("SECRET_MARKER"), "{errors}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "invalid history was modified"
    );
}

#[tokio::test]
async fn configuration_revisions_survive_crashes_retain_one_previous_and_detect_aba() {
    let mut w = World::start(false).await;
    let identities = w.component().await;
    let first = w.get("/api/v1/configuration").await;
    assert_eq!(first["revision"], "1");
    assert_eq!(previous(&w).await.status(), 404);
    let source = first["document"].as_str().unwrap();
    std::fs::write(&w.config, format!("# formatting only\n{source}")).unwrap();
    w.restart().await; // The fixture kills the process, exercising WAL recovery.
    assert_eq!(w.get("/api/v1/configuration").await, first);
    std::fs::write(
        &w.config,
        source.replace("Test network", "Second configuration"),
    )
    .unwrap();
    w.restart().await;
    let second = w.get("/api/v1/configuration").await;
    assert_eq!(second["revision"], "2");
    let response = previous(&w).await;
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.json::<Value>().await.unwrap(), first);
    assert_eq!(w.component().await, identities);
    // Returning to identical content must never resurrect the original revision.
    std::fs::write(&w.config, source).unwrap();
    w.restart().await;
    let third = w.get("/api/v1/configuration").await;
    assert_eq!(third["revision"], "3");
    assert_eq!(third["fingerprint"], first["fingerprint"]);
    assert_eq!(previous(&w).await.json::<Value>().await.unwrap(), second);
    let response=w.client.post(format!("{}/api/v1/configuration/validate",w.url))
        .bearer_auth(&w.token).json(&json!({"document":source,"base_revision":first["revision"],"base_fingerprint":first["fingerprint"]}))
        .send().await.unwrap();
    assert_eq!(response.status(), 409);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "configuration_changed"
    );
    let response = w
        .client
        .post(format!("{}/api/v1/configuration/validate", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"document":source,"base_revision":"3"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap()["current_revision"],
        "3"
    );
    assert_eq!(
        database(&w)
            .query_row("SELECT count(*) FROM configuration", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert!(!previous(&w).await.text().await.unwrap().contains(&w.token));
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
}

#[tokio::test]
async fn configuration_history_rejects_corrupt_records_before_contacting_a_radio() {
    let mut w = World::start(false).await;
    let source = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        source.replace("Test network", "Retained history"),
    )
    .unwrap();
    w.restart().await;
    w.daemon.take();
    database(&w)
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let path = w.dir.path().join("data/zeesm.sqlite");
    let clean = std::fs::read(&path).unwrap();
    let trap = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config: zeesm::config::Config = toml::from_str(&source).unwrap();
    config.networks[0].transport = format!("tcp:{}", trap.local_addr().unwrap());
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    for mutation in [
        "UPDATE configuration SET revision=0 WHERE slot=0",
        "UPDATE configuration SET revision=9 WHERE slot=1",
        "UPDATE configuration SET revision=1.5 WHERE slot=0",
        "UPDATE configuration SET fingerprint='invalid'",
        "UPDATE configuration SET fingerprint=replace(fingerprint,'a','b')||'a'",
        "UPDATE configuration SET document='SECRET_MARKER = [' WHERE slot=1",
        "UPDATE configuration SET document=CAST(zeroblob(65537) AS TEXT) WHERE slot=0",
        "UPDATE configuration SET document=replace(document,'Retained history','Other name') WHERE slot=0",
        "DELETE FROM configuration WHERE slot=0",
        "DELETE FROM configuration WHERE slot=1",
        "DROP TABLE configuration",
    ] {
        std::fs::write(&path, &clean).unwrap();
        database(&w).execute_batch(mutation).unwrap();
        database(&w)
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        rejected_start(&w).await;
        assert!(
            tokio::time::timeout(Wait::from_millis(30), trap.accept())
                .await
                .is_err()
        );
    }
    std::fs::write(&path, clean).unwrap();
    std::fs::write(
        &w.config,
        source.replace("Test network", "Retained history"),
    )
    .unwrap();
    w.restart().await;
    assert_eq!(w.get("/api/v1/configuration").await["revision"], "2");
    assert_eq!(
        previous(&w).await.json::<Value>().await.unwrap()["revision"],
        "1"
    );
}

#[tokio::test]
async fn configuration_schema_three_migration_preserves_identity_observations_and_idempotency() {
    let mut w = World::start(false).await;
    let identities = w.component().await;
    let body = request("component", &identities.1, "switch.toggle", json!({}));
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(
        execute(
            &w,
            "resource",
            &identities.0,
            "device.settings",
            json!({"name":"Migration retained state"})
        )
        .await["status"],
        "succeeded"
    );
    let state_path = format!("/api/v1/resources/{}/state", identities.0);
    let state = w.get(&state_path).await;
    w.daemon.take();
    database(&w)
        .execute_batch(
            "DROP TABLE configuration; PRAGMA user_version=3; PRAGMA wal_checkpoint(TRUNCATE)",
        )
        .unwrap();
    // Prevent fresh radio reports from hiding a lost stored observation.
    let original = std::fs::read_to_string(&w.config).unwrap();
    let trap = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config: zeesm::config::Config = toml::from_str(&original).unwrap();
    config.networks[0].transport = format!("tcp:{}", trap.local_addr().unwrap());
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.daemon = Some(Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["serve", "--config"])
            .arg(&w.config)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    ));
    let mut ready = false;
    for _ in 0..100 {
        if w.client
            .get(format!("{}/api/v1/health", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    assert!(ready, "offline migration did not expose the API");
    assert_eq!(w.component().await, identities);
    assert_eq!(
        database(&w)
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        16
    );
    assert_eq!(w.get("/api/v1/configuration").await["revision"], "1");
    assert_eq!(previous(&w).await.status(), 404);
    let retry: Value = w.submit(&body).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], accepted["operation_id"]);
    let after = w.get(&state_path).await;
    assert!(!state["items"].as_array().unwrap().is_empty());
    for value in state["items"].as_array().unwrap() {
        let restored = after["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == value["path"])
            .unwrap();
        assert_eq!(
            restored["observation"]["value"],
            value["observation"]["value"]
        );
        assert_eq!(restored["observation"]["stale"], true);
    }
    std::fs::write(&w.config, original).unwrap();
    w.restart().await;
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        1
    );
}

#[tokio::test]
async fn configuration_failed_startup_preserves_history_and_revisions_require_global_authority() {
    let mut w = World::start(false).await;
    let source = std::fs::read_to_string(&w.config).unwrap();
    let token = w.grant("configuration-reader", &["read"], &[]).await;
    let scoped = w
        .grant(
            "configuration-scoped",
            &["read", "configuration.manage"],
            &[&w.component().await.0],
        )
        .await;
    for token in [None, Some(&token), Some(&scoped)] {
        let mut request = w
            .client
            .get(format!("{}/api/v1/configuration/previous", w.url));
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), if token.is_some() { 403 } else { 401 });
    }
    let head = w.get("/api/v1/configuration").await;
    let retained = previous(&w).await.json::<Value>().await.unwrap();
    let valid = std::fs::read_to_string(&w.config).unwrap();
    w.daemon.take();
    database(&w)
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let mut invalid: zeesm::config::Config = toml::from_str(&valid).unwrap();
    invalid.api.token_file = Some(w.dir.path().join("missing.token"));
    std::fs::write(&w.config, toml::to_string(&invalid).unwrap()).unwrap();
    rejected_start(&w).await;
    std::fs::write(&w.config, &valid).unwrap();
    w.restart().await;
    assert_eq!(w.get("/api/v1/configuration").await, head);
    assert_eq!(previous(&w).await.json::<Value>().await.unwrap(), retained);
    for revision in [
        "",
        "0",
        "01",
        "-1",
        "+1",
        "1.0",
        "9223372036854775808",
        "123456789012345678901234567890",
    ] {
        let response = w
            .client
            .post(format!("{}/api/v1/configuration/validate", w.url))
            .bearer_auth(&w.token)
            .json(&json!({"document":source,"base_revision":revision}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 422, "{revision}");
    }
}
