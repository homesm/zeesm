use super::*;
use rusqlite::{Connection, params};

fn database(w: &World) -> Connection {
    let db = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    db.busy_timeout(Wait::from_secs(1)).unwrap();
    db
}
fn base(db: &Connection) -> String {
    db.query_row("SELECT json_group_object(name, json(value)) FROM (SELECT substr(section,2) AS name, body AS value FROM inventory_entries WHERE section LIKE '=%' UNION ALL SELECT section, json_group_object(key, json(body)) FROM inventory_entries WHERE section NOT LIKE '=%' GROUP BY section)", [], |r| r.get(0))
        .unwrap()
}
fn rows(db: &Connection) -> Vec<(String, Value)> {
    let mut query = db
        .prepare("SELECT path,body FROM observation_deltas ORDER BY path")
        .unwrap();
    query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))).unwrap().map(|r| {
        let (path, bytes) = r.unwrap();
        let (value, quality, observed_at, source, revision, stale): (Value,String,Option<String>,String,String,bool) = ciborium::from_reader(bytes.as_slice()).unwrap();
        (path, json!({"value":value,"quality":quality,"observed_at":observed_at,"source":source,"revision":revision,"stale":stale}))
    }).collect()
}
async fn wait_rows(db: &Connection, minimum: usize) -> Vec<(String, Value)> {
    for _ in 0..150 {
        let values = rows(db);
        if values.len() >= minimum {
            return values;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("observation checkpoint did not reach {minimum} rows");
}
async fn start_offline(w: &mut World) {
    w.daemon = Some(Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["serve", "--config"])
            .arg(&w.config)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    ));
    for _ in 0..100 {
        if let Ok(r) = w
            .client
            .get(format!("{}/api/v1/health", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            && r.status().is_success()
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    panic!("offline daemon did not expose its API");
}

#[tokio::test]
async fn storage_observations_checkpoint_without_inventory_rewrites_and_recover_after_crash() {
    let mut w = World::start_extra(
        false,
        0,
        250,
        1000,
        false,
        &["--workload", "twelve-properties"],
    )
    .await;
    let db = database(&w);
    let initial = base(&db);
    wait_rows(&db, 500).await;
    // Kill the daemon first so a coordinator disconnect cannot force a full checkpoint.
    w.daemon.take();
    w._emulator.0.kill().unwrap();
    w._emulator.0.wait().unwrap();
    assert_eq!(base(&db), initial, "ordinary telemetry rewrote inventory");
    let saved = rows(&db);
    assert!(saved.len() >= 500 && saved.len() <= 3000);
    let initial: Value = serde_json::from_str(&initial).unwrap();
    assert!(
        saved
            .iter()
            .any(|(path, value)| initial["state"][path]["revision"] != value["revision"])
    );
    start_offline(&mut w).await;
    // Startup folds the recovered overlay into a stale full snapshot before exposing the API.
    let restored: Value = serde_json::from_str(&base(&db)).unwrap();
    assert!(rows(&db).is_empty());
    for (path, mut value) in saved {
        value["stale"] = json!(true);
        assert_eq!(restored["state"][&path], value, "lost checkpoint {path}");
    }
    let (id, resource) = restored["resources"]
        .as_object()
        .unwrap()
        .iter()
        .next()
        .unwrap();
    let response = w.get(&format!("/api/v1/resources/{id}/state")).await;
    assert_eq!(response["items"].as_array().unwrap().len(), 12);
    for item in response["items"].as_array().unwrap() {
        assert_eq!(
            item["observation"],
            restored["state"][item["path"].as_str().unwrap()]
        );
    }
    assert_eq!(
        w.get(&format!("/api/v1/resources/{id}")).await["components"],
        resource["components"]
    );
}

#[tokio::test]
async fn storage_observations_retry_failed_checkpoints_and_fold_device_removal_atomically() {
    let mut w = World::start_extra(
        false,
        0,
        250,
        1000,
        false,
        &["--workload", "twelve-properties"],
    )
    .await;
    let db = database(&w);
    db.execute_batch("CREATE TRIGGER reject_observation BEFORE INSERT ON observation_deltas BEGIN SELECT RAISE(ABORT,'injected checkpoint failure'); END;").unwrap();
    let initial = base(&db);
    let saved = rows(&db);
    let mut failed = false;
    for _ in 0..100 {
        if w.get("/api/v1/health").await["storage"] == "unavailable" {
            failed = true;
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert!(failed, "injected checkpoint failure was not visible");
    tokio::time::sleep(Wait::from_millis(1200)).await;
    assert_eq!(base(&db), initial);
    assert_eq!(rows(&db), saved, "failed batch partially committed");
    assert!(
        !w.get("/api/v1/resources?limit=1").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    db.execute_batch("DROP TRIGGER reject_observation").unwrap();
    wait_rows(&db, 500).await;
    for _ in 0..50 {
        if w.get("/api/v1/health").await["storage"] == "ready" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(w.get("/api/v1/health").await["storage"], "ready");
    let resource = w.get("/api/v1/resources?limit=1").await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let before = w.get(&format!("/api/v1/resources/{resource}")).await;
    let ids = before["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    let body = lifecycle_tests::forget_request(&w, &resource, false).await;
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    wait_rows(&db, 500).await;
    assert!(
        rows(&db)
            .iter()
            .all(|(path, _)| !ids.iter().any(|id| path.starts_with(id)))
    );
    let persisted: Value = serde_json::from_str(&base(&db)).unwrap();
    assert!(persisted["resources"].get(&resource).is_none());
    assert!(
        persisted["state"]
            .as_object()
            .unwrap()
            .keys()
            .all(|path| !ids.iter().any(|id| path.starts_with(id)))
    );
    w.restart().await;
    let response = w
        .client
        .get(format!("{}/api/v1/resources/{resource}", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        404,
        "removed device resurrected after overlay recovery"
    );
}

#[tokio::test]
async fn storage_observations_are_saved_with_every_fourth_checkpoint() {
    const CHECKPOINT: Wait = Wait::from_millis(500);
    const SAVES: u32 = 4;
    // Twenty readings a second of a few properties: never the 500 that do not wait.
    let mut w = World::start_reporting(false, 0, 3, 20).await;
    w.env.push((
        "ZEESM_TEST_CHECKPOINT_MS".into(),
        CHECKPOINT.as_millis().to_string(),
    ));
    let db = database(&w);
    let started = std::time::Instant::now();
    w.restart().await;
    let mut last = rows(&db);
    let mut saves = 0;
    while saves < SAVES {
        assert!(
            started.elapsed() < Wait::from_secs(60),
            "only {saves} saves of readings"
        );
        tokio::time::sleep(Wait::from_millis(50)).await;
        let current = rows(&db);
        if !current.is_empty() && current != last {
            saves += 1;
        }
        last = current;
    }
    // The first checkpoint comes at the start and every fourth one saves readings, so the last
    // of these saves needs `4 * SAVES - 1` periods, however slow the machine is.
    assert!(
        started.elapsed() >= CHECKPOINT * (4 * SAVES - 1),
        "{SAVES} saves of readings within {:?}",
        started.elapsed()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn storage_observations_waiting_for_their_checkpoint_survive_an_orderly_stop() {
    let mut w = World::start_reporting(false, 0, 1, 20).await;
    let (resource, _) = w.component().await;
    let revision = |value: &Value| value.as_str().unwrap().parse::<u64>().unwrap();
    let db = database(&w);
    let stored = |path: &str| {
        let inventory: Value = serde_json::from_str(&base(&db)).unwrap();
        revision(&inventory["state"][path]["revision"])
    };
    // A reading that arrived after the inventory was saved, which holds the ones before it.
    let mut waiting = None;
    for _ in 0..100 {
        let item = w.get(&format!("/api/v1/resources/{resource}/state")).await["items"][0].clone();
        let path = item["path"].as_str().unwrap().to_string();
        let reported = revision(&item["observation"]["revision"]);
        if reported > stored(&path) {
            waiting = Some((path, reported));
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    let (path, reported) = waiting.expect("no reading arrived after the inventory was saved");
    assert!(rows(&db).is_empty(), "the reading did not wait");
    assert!(shutdown_tests::stop(&mut w, libc::SIGTERM).await.success());
    assert!(stored(&path) >= reported, "an orderly stop lost a reading");
}

#[tokio::test]
async fn storage_observations_reject_corrupt_or_unowned_rows_before_rewriting() {
    let mut w = World::start(false).await;
    let (_, component) = w.component().await;
    w.daemon.take();
    let db = database(&w);
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    let path = format!("{component}/on");
    let mut valid = vec![];
    ciborium::into_writer(
        &(
            true,
            "known",
            Some("2026-10-02T00:00:00.000Z"),
            "zigbee.report",
            "12",
            false,
        ),
        &mut valid,
    )
    .unwrap();
    let mut trailing = valid.clone();
    trailing.push(0);
    let mut deep = vec![0x81; 34];
    deep.push(0xf6);
    for (key, bytes) in [
        (path.clone(), vec![0x86]),
        (path.clone(), trailing),
        (
            path.clone(),
            vec![0x9b, 255, 255, 255, 255, 255, 255, 255, 255],
        ),
        (path.clone(), deep),
        (path.clone(), vec![0; 12 * 1024 + 1]),
        (format!("{component}/unrecognized_property"), valid.clone()),
        (format!("{}/on", Uuid::new_v4()), valid),
    ] {
        db.execute("DELETE FROM observation_deltas", []).unwrap();
        db.execute(
            "INSERT INTO observation_deltas VALUES(?1,?2)",
            params![key, bytes],
        )
        .unwrap();
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        storage_recovery_tests::rejected(&w).await;
    }
    db.execute_batch("DELETE FROM observation_deltas").unwrap();
    // Adopt schema 1 only after every old record has passed validation.
    db.execute_batch(
        "DROP TABLE observation_deltas; PRAGMA user_version=1; UPDATE inventory_entries SET body='invalid' WHERE section='=catalog_revision'",
    )
    .unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    storage_recovery_tests::rejected(&w).await;
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='observation_deltas')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!exists, "failed adoption changed the legacy schema");
}
