use super::*;
use rusqlite::Connection;

fn checkpoint(w: &World) {
    let conn = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
}

#[tokio::test]
async fn storage_schema_adopts_legacy_records_and_preserves_identity_and_retry() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "resource",
            &resource,
            "device.settings",
            json!({"name":"Storage identity"})
        )
        .await["status"],
        "succeeded"
    );
    let body = request("component", &component, "switch.toggle", json!({}));
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded");
    w.daemon.take();
    checkpoint(&w);
    {
        let conn = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
        conn.execute_batch("PRAGMA application_id=0; PRAGMA user_version=0;
            CREATE TABLE mqtt_discovery (network TEXT NOT NULL, topic TEXT NOT NULL, generation TEXT NOT NULL, stale INTEGER NOT NULL, PRIMARY KEY(network,topic));
            ALTER TABLE mqtt_discovery ADD COLUMN resource_id TEXT;
            CREATE TABLE mqtt_availability(network TEXT NOT NULL,topic TEXT NOT NULL,generation TEXT NOT NULL,stale INTEGER NOT NULL,PRIMARY KEY(network,topic));").unwrap();
    }
    w.restart().await;
    let state = w.get(&format!("/api/v1/resources/{resource}")).await;
    assert_eq!(state["name"], "Storage identity");
    assert_eq!(state["components"][0]["id"], component);
    let retry: Value = w.submit(&body).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], accepted["operation_id"]);
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        1
    );
    let conn = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    assert_eq!(
        conn.pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))
            .unwrap(),
        0x5a49_4744
    );
    assert_eq!(
        conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        16
    );
    // A marked schema-1 installation has no observation overlay table.
    w.daemon.take();
    conn.execute_batch(
        "DROP TABLE observation_deltas; PRAGMA user_version=1; PRAGMA wal_checkpoint(TRUNCATE)",
    )
    .unwrap();
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/resources/{resource}")).await["name"],
        "Storage identity"
    );
    let retry: Value = w.submit(&body).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], accepted["operation_id"]);
    assert_eq!(
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        16
    );
}

pub(super) async fn rejected(w: &World) {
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
    assert!(!output.status.success(), "invalid database was accepted");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "startup rewrote invalid data"
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("API ready"));
}

#[tokio::test]
async fn storage_rejects_incompatible_corrupt_and_inconsistent_records_without_rewriting_data() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    execute(
        &w,
        "resource",
        &resource,
        "device.settings",
        json!({"name":"Preserved"}),
    )
    .await;
    execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    )
    .await;
    w.daemon.take();
    checkpoint(&w);
    let path = w.dir.path().join("data/zeesm.sqlite");
    let clean = std::fs::read(&path).unwrap();
    for mutation in [
        "PRAGMA user_version=2147483647",
        "PRAGMA application_id=1234",
        "DROP TABLE operations",
        "CREATE TABLE unexpected(body TEXT)",
        "CREATE TRIGGER unexpected AFTER INSERT ON operations BEGIN DELETE FROM inventory_entries; END",
        "UPDATE inventory_entries SET body='{'",
        "UPDATE operations SET request_id='00000000-0000-0000-0000-000000000000' WHERE rowid=(SELECT min(rowid) FROM operations)",
        "UPDATE operations SET hash='invalid'",
        "UPDATE operations SET body=zeroblob(262145)",
    ] {
        std::fs::write(&path, &clean).unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(mutation).unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                .unwrap();
        }
        rejected(&w).await;
    }
    std::fs::write(&path, &clean).unwrap();
    std::fs::write(&path, []).unwrap();
    rejected(&w).await;
    let mut damaged = clean.clone();
    damaged[0..16].copy_from_slice(b"not a database!!");
    std::fs::write(&path, &damaged).unwrap();
    rejected(&w).await;
    std::fs::write(&path, &clean).unwrap();
    let (root, page_size) = {
        let conn = Connection::open(&path).unwrap();
        (
            conn.query_row(
                "SELECT rootpage FROM sqlite_schema WHERE name='operations'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            conn.pragma_query_value(None, "page_size", |row| row.get::<_, i64>(0))
                .unwrap(),
        )
    };
    let mut damaged = clean.clone();
    damaged[((root - 1) * page_size) as usize] = 0xff;
    std::fs::write(&path, &damaged).unwrap();
    rejected(&w).await;
    // Recovery uses the exact pre-corruption fixture copy and retains deduplication.
    std::fs::write(&path, &clean).unwrap();
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/resources/{resource}")).await["name"],
        "Preserved"
    );
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        1
    );
}

#[tokio::test]
async fn storage_wal_pressure_rejects_before_actuation_and_recovers_after_reader_release() {
    let w = World::start(false).await;
    let (_, component) = w.component().await;
    let path = w.dir.path().join("data/zeesm.sqlite");
    let writer = Connection::open(&path).unwrap();
    writer
        .execute_batch("PRAGMA wal_autocheckpoint=0; PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let reader = Connection::open(&path).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader
        .query_row("SELECT count(*) FROM inventory_entries", [], |row| {
            row.get(0)
        })
        .unwrap();
    // A separate SQLite writer grows a valid WAL pinned by the reader; no sparse
    // file or fabricated SQL error stands in for actual checkpoint pressure.
    writer.execute_batch("CREATE TABLE pressure_fixture(body BLOB); INSERT INTO pressure_fixture VALUES(zeroblob(33554432))").unwrap();
    let body = request("component", &component, "switch.toggle", json!({}));
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 503);
    assert_eq!(w.get("/api/v1/health").await["storage"], "unavailable");
    assert!(
        w.get("/api/v1/operations").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    reader.execute_batch("ROLLBACK").unwrap();
    drop(reader);
    writer
        .execute_batch("DROP TABLE pressure_fixture; PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(writer);
    let scan = execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await;
    assert_eq!(scan["result"]["actuations"], 0);
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["result"]["actuations"],
        1
    );
    assert_eq!(w.get("/api/v1/health").await["storage"], "ready");
}

#[tokio::test]
async fn storage_busy_writer_bounds_admission_and_keeps_readonly_diagnostics_available() {
    let w = World::start(false).await;
    let (_, component) = w.component().await;
    let conn = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let body = request("component", &component, "switch.toggle", json!({}));
    let started = std::time::Instant::now();
    assert_eq!(w.submit(&body).await.status(), 503);
    assert!(started.elapsed() < Wait::from_secs(1));
    assert_eq!(w.get("/api/v1/health").await["storage"], "unavailable");
    assert_eq!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    conn.execute_batch("ROLLBACK").unwrap();
    drop(conn);
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        0
    );
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["result"]["actuations"],
        1
    );
}
