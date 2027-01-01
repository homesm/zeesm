use super::*;
use sha2::{Digest, Sha256};
pub(super) async fn control(w: &World, action: &str, args: Value) -> Value {
    let mut body = request("network", NETWORK, action, args);
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    body["timeout_ms"] = json!(10000);
    body
}
pub(super) async fn done(w: &World, id: &str) -> Value {
    for _ in 0..250 {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            return op;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    panic!("backup operation did not settle")
}
pub(super) async fn run(w: &World, body: &Value) -> Value {
    let response = w.submit(body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let receipt: Value = response.json().await.unwrap();
    done(w, receipt["operation_id"].as_str().unwrap()).await
}
/// Stops a network that has only just started: it may still record its first state, which gives it
/// a new revision between the question for it and the request, so a request refused for that is
/// made again.
pub(super) async fn stop_just_started(w: &World) -> Value {
    for _ in 0..50 {
        let response = w.submit(&control(w, "network.stop", json!({})).await).await;
        let status = response.status();
        let answer: Value = response.json().await.unwrap();
        if status == 409 && answer["code"] == "revision_conflict" {
            // The credential allows 20 requests a second.
            tokio::time::sleep(Wait::from_millis(100)).await;
            continue;
        }
        assert_eq!(status, 202, "{answer}");
        return done(w, answer["operation_id"].as_str().unwrap()).await;
    }
    panic!("the network's revision did not settle")
}
pub(super) async fn stop(w: &World) {
    assert_eq!(
        run(w, &control(w, "network.stop", json!({})).await).await["status"],
        "succeeded"
    );
}
async fn bytes(w: &World, id: &str) -> Vec<u8> {
    let response = w
        .client
        .get(format!("{}/api/v1/artifacts/{id}", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    response.bytes().await.unwrap().to_vec()
}
fn db(w: &World) -> rusqlite::Connection {
    rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap()
}
async fn no_reservations(w: &World) {
    for _ in 0..100 {
        if db(w)
            .query_row("SELECT count(*) FROM artifacts WHERE ready=0", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
            == 0
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    panic!("backup reservation not released")
}
#[tokio::test]
async fn backup_export_encrypts_consistent_identity_records_and_survives_retry_and_restart() {
    let mut w = World::start_fixture(false, 0, 50).await;
    let before = w.get("/api/v1/resources?limit=250").await;
    let key = zeesm::backup_archive::generate_identity();
    stop(&w).await;
    let body = control(
        &w,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    )
    .await;
    let op = run(&w, &body).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let id = op["operation_id"].as_str().unwrap();
    let data = bytes(&w, id).await;
    assert!(data.starts_with(b"age-encryption.org/v1\n"));
    assert_eq!(op["result"]["artifact"]["length"], data.len());
    assert_eq!(
        op["result"]["artifact"]["sha256"],
        hex::encode(Sha256::digest(&data))
    );
    let (manifest, parts) =
        zeesm::backup_archive::read(data.as_slice(), &key, |name, r| match name {
            "application.cbor" => {
                let snapshot = zeesm::backup_application::Snapshot::read(r)?;
                snapshot.validate()?;
                let ids: std::collections::BTreeSet<_> = snapshot
                    .inventory
                    .resources
                    .keys()
                    .map(ToString::to_string)
                    .collect();
                Ok((name.to_owned(), json!(ids)))
            }
            "coordinator.json" => {
                let b = zeesm::coordinator_backup::Backup::read(r)?;
                Ok((name.to_owned(), json!(b.identity())))
            }
            _ => Ok((name.to_owned(), serde_json::from_reader(r)?)),
        })
        .unwrap();
    assert!(manifest.security_state_complete);
    assert_eq!(manifest.source_backend, "emulator");
    let verified = zeesm::backup_bundle::read(data.as_slice(), &key).unwrap();
    assert_eq!(verified.report()["records"]["devices"], 50);
    assert_eq!(verified.report()["restore_authorized"], false);
    assert_eq!(verified.manifest().network_id.to_string(), NETWORK);
    let expected: std::collections::BTreeSet<_> = before["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        parts
            .iter()
            .find(|(name, _)| name == "application.cbor")
            .unwrap()
            .1,
        json!(expected)
    );
    assert_eq!(
        parts
            .iter()
            .find(|(name, _)| name == "coordinator.json")
            .unwrap()
            .1,
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_identity"]
    );
    assert_eq!(
        parts
            .iter()
            .find(|(name, _)| name == "connectors.json")
            .unwrap()
            .1["host_credentials_included"],
        false
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(w.dir.path().join(format!("data/artifacts/{id}.blob")))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let checkpoint_status = || {
        db(&w).query_row("SELECT json_extract(metadata,'$.restorable') FROM coordinator_checkpoints WHERE network=?1 AND slot=0",[NETWORK],|r|r.get::<_,bool>(0)).unwrap()
    };
    assert!(checkpoint_status());
    assert_eq!(run(&w, &body).await["operation_id"], id);
    w.restart().await;
    assert!(!db(&w).query_row("SELECT json_extract(metadata,'$.restorable') FROM coordinator_checkpoints WHERE network=?1 AND slot=0",[NETWORK],|r|r.get::<_,bool>(0)).unwrap());
    assert_eq!(run(&w, &body).await["operation_id"], id);
    assert_eq!(bytes(&w, id).await, data);
    assert_eq!(
        db(&w)
            .query_row("SELECT count(*) FROM artifacts WHERE ready=1", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}
#[tokio::test]
async fn backup_export_requires_stopped_network_and_scoped_read_authority() {
    let mut w = World::start(false).await;
    let no_read = w.grant("backup-only", &["backup.manage"], &[]).await;
    let other = w
        .grant("other-network", &["read", "backup.manage"], &[])
        .await;
    let reader = w.grant("reader", &["read"], &[]).await;
    let owner = w.grant("owner", &["read", "backup.manage"], &[]).await;
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    for c in &mut config.api.credentials {
        c.networks = vec![
            if c.principal == "other-network" {
                "66c94ee8-1825-4eb8-830c-68405559ccdc"
            } else {
                NETWORK
            }
            .parse()
            .unwrap(),
        ];
    }
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    let key = zeesm::backup_archive::generate_identity();
    let args = json!({"recipients":[key.to_public().to_string()]});
    let body = control(&w, "network.backup.export", args.clone()).await;
    assert_eq!(w.submit(&body).await.status(), 409);
    stop(&w).await;
    for arguments in [
        json!({}),
        json!({"recipients":["invalid"]}),
        json!({"recipients":[key.to_public().to_string(),key.to_public().to_string()]}),
    ] {
        let body = control(&w, "network.backup.export", arguments).await;
        assert_eq!(w.submit(&body).await.status(), 422);
    }
    for token in [&no_read, &other, &reader] {
        let body = control(&w, "network.backup.export", args.clone()).await;
        let r = w
            .client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert!(
            matches!(r.status().as_u16(), 403 | 404),
            "{}",
            r.text().await.unwrap()
        );
    }
    let body = control(&w, "network.backup.export", args).await;
    let receipt: Value = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&owner)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = receipt["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{receipt}"));
    assert_eq!(done(&w, id).await["status"], "succeeded");
    for token in [&no_read, &other, &reader] {
        let r = w
            .client
            .get(format!("{}/api/v1/artifacts/{id}", w.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert!(matches!(r.status().as_u16(), 403 | 404));
    }
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/artifacts/{id}", w.url))
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}
#[tokio::test]
async fn backup_export_rejects_hostile_radio_pages_identity_changes_and_timeouts() {
    for mode in ["invalid-page", "wrong-identity", "stall"] {
        let w = World::start_extra(false, 0, 2, 0, false, &["--backup-mode", mode]).await;
        stop(&w).await;
        let key = zeesm::backup_archive::generate_identity();
        let mut body = control(
            &w,
            "network.backup.export",
            json!({"recipients":[key.to_public().to_string()]}),
        )
        .await;
        body["timeout_ms"] = json!(500);
        let op = run(&w, &body).await;
        assert_ne!(op["status"], "succeeded", "{op}");
        no_reservations(&w).await;
        assert_eq!(
            db(&w)
                .query_row("SELECT count(*) FROM artifacts", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            run(&w, &control(&w, "network.start", json!({})).await).await["status"],
            "succeeded"
        );
    }
}
#[tokio::test]
async fn backup_export_publication_is_atomic_with_its_durable_outcome() {
    let w = World::start(false).await;
    stop(&w).await;
    let key = zeesm::backup_archive::generate_identity();
    db(&w).execute_batch("CREATE TRIGGER fail_backup BEFORE INSERT ON operations WHEN json_extract(NEW.body,'$.action')='network.backup.export' AND json_extract(NEW.body,'$.status')='succeeded' BEGIN SELECT RAISE(ABORT,'injected publication failure'); END;").unwrap();
    let body = control(
        &w,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    )
    .await;
    let op = run(&w, &body).await;
    assert_eq!(op["status"], "failed", "{op}");
    no_reservations(&w).await;
    assert_eq!(
        db(&w)
            .query_row("SELECT count(*) FROM artifacts WHERE ready=1", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    db(&w).execute_batch("DROP TRIGGER fail_backup").unwrap();
    let body = control(
        &w,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    )
    .await;
    assert_eq!(run(&w, &body).await["status"], "succeeded");
}
#[tokio::test]
async fn backup_export_blocks_selected_network_and_cleans_up_after_process_loss() {
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-mode", "stall"]).await;
    stop(&w).await;
    let key = zeesm::backup_archive::generate_identity();
    let body = control(
        &w,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    )
    .await;
    let receipt: Value = w.submit(&body).await.json().await.unwrap();
    let id = receipt["operation_id"].as_str().unwrap();
    for _ in 0..100 {
        if db(&w)
            .query_row("SELECT count(*) FROM artifacts WHERE ready=0", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
            == 1
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    assert_eq!(
        db(&w)
            .query_row("SELECT count(*) FROM artifacts WHERE ready=0", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let r = w
        .submit(&control(&w, "network.start", json!({})).await)
        .await;
    assert_eq!(r.status(), 409);
    assert_eq!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    w.restart().await;
    no_reservations(&w).await;
    assert_eq!(done(&w, id).await["status"], "unknown");
    assert_eq!(
        w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],
        id
    );
}

#[tokio::test]
async fn backup_export_leaves_other_network_commands_and_sessions_running() {
    // Open for Stop's checkpoint; closed again so the export's capture holds the shared
    // worker until the neighbor has restarted.
    let gate = Gate::new();
    gate.release();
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
    stop(&w).await;
    gate.close();
    let key = zeesm::backup_archive::generate_identity();
    let mut body = control(
        &w,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    )
    .await;
    // Held past the neighbor's whole Restart, which may take up to its 12 seconds.
    body["timeout_ms"] = json!(30000);
    let receipt: Value = w.submit(&body).await.json().await.unwrap();
    let operation = receipt["operation_id"].as_str().unwrap();
    for _ in 0..50 {
        if w.get(&format!("/api/v1/operations/{operation}")).await["status"] == "running" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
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
    let mut restart = request("network", &id.to_string(), "network.restart", json!({}));
    restart["expected_revision"] =
        w.get(&format!("/api/v1/networks/{id}")).await["revision"].clone();
    // Restart gives the capture a third of its time and keeps the rest to start the network.
    restart["timeout_ms"] = json!(12000);
    // The held export keeps the management executor, not the neighbor's coordinator: the
    // Restart captures in its own lane and succeeds on time. Every change of the operation's
    // and the network's stage is recorded with its time, so a failure shows where the time
    // went (capture wait, stop, start, ready).
    let began = std::time::Instant::now();
    let response = w.submit(&restart).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let receipt: Value = response.json().await.unwrap();
    let restart_id = receipt["operation_id"].as_str().unwrap().to_owned();
    let mut stages = vec![];
    let mut last = String::new();
    let restarted = loop {
        let op = w.get(&format!("/api/v1/operations/{restart_id}")).await;
        let n = w.get(&format!("/api/v1/networks/{id}")).await;
        let now = format!(
            "operation {} {} | network {} {}",
            op["status"], op["progress"]["stage"], n["state"], n["progress"]["stage"]
        );
        if now != last {
            stages.push(format!("{:6.2}s {now}", began.elapsed().as_secs_f64()));
            last = now;
        }
        if !matches!(op["status"].as_str(), Some("queued" | "running")) {
            break op;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    };
    let stages = stages.join("\n");
    eprintln!("neighbor restart stages:\n{stages}");
    let held = w.get(&format!("/api/v1/operations/{operation}")).await;
    let order = timeline(&[&restarted, &held]);
    assert_eq!(
        restarted["status"], "succeeded",
        "{order}\n{stages}\n{restarted}"
    );
    assert_eq!(
        restarted["result"]["checkpoint_refresh"], "saved",
        "{order}\n{stages}"
    );
    assert_eq!(held["status"], "running", "{order}");
    gate.release();
    assert_eq!(done(&w, operation).await["status"], "succeeded");
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        w.get(&format!("/api/v1/networks/{id}")).await["state"],
        "ready"
    );
}
#[tokio::test]
async fn backup_export_rechecks_revoked_owner_before_publication() {
    // Open for Stop's checkpoint; closed again for the export's capture.
    let gate = Gate::new();
    gate.release();
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-gate", &gate.path()]).await;
    let token = w
        .grant("backup-owner", &["read", "backup.manage"], &[])
        .await;
    stop(&w).await;
    gate.close();
    let key = zeesm::backup_archive::generate_identity();
    let body = control(
        &w,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    )
    .await;
    let receipt: Value = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&token)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = receipt["operation_id"].as_str().unwrap();
    for _ in 0..50 {
        if w.get(&format!("/api/v1/operations/{id}")).await["status"] == "running" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    let listing = w.get("/api/v1/credentials").await;
    let _revision = &listing["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["principal"] == "backup-owner")
        .unwrap()["revision"];
    let r=w.client.post(format!("{}/api/v1/credentials/backup-owner/revoke",w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),})).send().await.unwrap();
    assert_eq!(r.status(), 202, "{}", r.text().await.unwrap());
    // Revoked while the capture is held; the export then must not publish.
    let held = w.get(&format!("/api/v1/operations/{id}")).await;
    assert_eq!(held["status"], "running", "{}", timeline(&[&held]));
    gate.release();
    let outcome = done(&w, id).await;
    assert_ne!(
        outcome["status"],
        "succeeded",
        "{}",
        timeline(&[&held, &outcome])
    );
    no_reservations(&w).await;
    assert_eq!(
        db(&w)
            .query_row("SELECT count(*) FROM artifacts WHERE ready=1", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn backup_export_retains_download_authority_beyond_ordinary_operation_history() {
    let mut w = World::start(false).await;
    stop(&w).await;
    let key = zeesm::backup_archive::generate_identity();
    let op = run(
        &w,
        &control(
            &w,
            "network.backup.export",
            json!({"recipients":[key.to_public().to_string()]}),
        )
        .await,
    )
    .await;
    assert_eq!(op["status"], "succeeded");
    let id = op["operation_id"].as_str().unwrap();
    let expected = bytes(&w, id).await;
    w.daemon.take();
    let conn = db(&w);
    let body: String = conn
        .query_row("SELECT body FROM operations WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    let mut saved: Value = serde_json::from_str(&body).unwrap();
    saved["updated_at"] = json!((Utc::now() - Duration::hours(2)).to_rfc3339());
    conn.execute(
        "UPDATE operations SET body=?1 WHERE id=?2",
        rusqlite::params![saved.to_string(), id],
    )
    .unwrap();
    drop(conn);
    w.restart().await;
    assert_eq!(bytes(&w, id).await, expected);
    w.daemon.take();
    let conn = db(&w);
    saved["result"]["artifact"]["expires_at"] =
        json!((Utc::now() - Duration::seconds(1)).to_rfc3339());
    conn.execute(
        "UPDATE operations SET body=?1 WHERE id=?2",
        rusqlite::params![saved.to_string(), id],
    )
    .unwrap();
    drop(conn);
    w.restart().await;
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/artifacts/{id}", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

#[tokio::test]
async fn backup_export_binds_its_checkpoint_to_a_registered_coordinator_radio() {
    let mut w = World::start_fixture(false, 0, 2).await;
    // Bind the network to a registered coordinator's radio, whose ID differs from the
    // network's, starting from an empty store.
    w.daemon.take();
    std::fs::remove_dir_all(w.dir.path().join("data")).unwrap();
    let config = std::fs::read_to_string(&w.config).unwrap();
    let transport = config
        .split("transport=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    let radio = Uuid::new_v4();
    let inline = format!("backend=\"emulator\"\ntransport=\"{transport}\"\n");
    assert!(config.contains(&inline));
    let config = config.replace(&inline, &format!("coordinator_id=\"{radio}\"\n"))
        + &format!(
            "\n[[coordinators]]\nid=\"{}\"\nname=\"Registered stick\"\n[[coordinators.radios]]\nid=\"{radio}\"\nname=\"Radio\"\nbackend=\"emulator\"\ntransport=\"{transport}\"\n",
            Uuid::new_v4()
        );
    std::fs::write(&w.config, config).unwrap();
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_id"],
        radio.to_string()
    );
    stop(&w).await;
    let key = zeesm::backup_archive::generate_identity();
    let body = control(
        &w,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    )
    .await;
    let op = run(&w, &body).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["recovery_checkpoint_retained"], true);
}
