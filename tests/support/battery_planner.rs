use super::*;
use rusqlite::{Connection, params};

fn items(page: &Value) -> &[Value] {
    page["items"].as_array().unwrap()
}
fn has_battery(resource: &Value) -> bool {
    let components = resource["components"].as_array().unwrap();
    components.iter().any(|c| c["key"] == "battery")
}
/// The resource ID of the emulated device with this IEEE address.
fn device(resources: &Value, ieee: &str) -> String {
    let found = items(resources)
        .iter()
        .find(|r| r["external_ids"]["ieee"] == ieee);
    found.unwrap()["id"].as_str().unwrap().to_owned()
}
/// An attribute-file entry reporting Battery Percentage Remaining in half-percent units.
fn battery_report(raw: u8) -> String {
    format!(r#"[{{"endpoint":1,"cluster":1,"attribute":33,"value":{raw}}}]"#)
}
async fn planner(w: &World, token: &str, path: &str) -> Value {
    let response = w
        .client
        .get(format!("{}{path}", w.url))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    response.json().await.unwrap()
}
/// Poll the planner until its first item satisfies `accept`.
async fn settled(w: &World, accept: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    for _ in 0..100 {
        last = w.get("/api/v1/batteries").await;
        if items(&last).first().is_some_and(&accept) {
            return last;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("battery planner did not reach the expected state: {last}");
}
fn database(w: &World) -> Connection {
    let db = Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    db.busy_timeout(Wait::from_secs(1)).unwrap();
    db
}
/// Stored (day, level) samples of one device, oldest first.
fn samples(db: &Connection, id: &str) -> Vec<(i64, i64)> {
    let resource = Uuid::parse_str(id).unwrap();
    let sql = "SELECT day,level FROM battery_samples WHERE resource=?1 ORDER BY day";
    let mut query = db.prepare(sql).unwrap();
    let key = [resource.as_bytes().as_slice()];
    let rows = query.query_map(key, |r| Ok((r.get(0)?, r.get(1)?)));
    rows.unwrap().map(Result::unwrap).collect()
}

#[tokio::test]
async fn battery_reports_keep_one_daily_sample_and_estimate_from_their_history() {
    let simulation = tempfile::tempdir().unwrap();
    let attributes = simulation.path().join("attributes.json");
    std::fs::write(&attributes, "[]").unwrap();
    let mut w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &[
            "--extra-clusters",
            "0001",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resources = w.get("/api/v1/resources").await;
    let device = items(&resources).iter().find(|r| has_battery(r)).unwrap();
    let id = device["id"].as_str().unwrap().to_owned();
    // The coordinator's reading at startup (110 = 55 %) is the first reading of the day.
    let page = w.get("/api/v1/batteries").await;
    assert_eq!(items(&page).len(), 1, "{page}");
    assert!(page["next_cursor"].is_null());
    let first = &items(&page)[0];
    assert_eq!(first["resource_id"], id.as_str());
    assert_eq!(first["battery"], 55.0);
    assert_eq!(first["status"], "not_enough_history");
    assert_eq!(first["samples"], 1);
    assert!(first["days_left"].is_null());
    assert!(first["reported_at"].is_string());
    let db = database(&w);
    let stored = samples(&db, &id);
    assert_eq!(stored.len(), 1);
    let (today, level) = stored[0];
    assert_eq!(level, 110);

    // A later report the same day updates the reading but keeps the day's first sample.
    std::fs::write(&attributes, battery_report(80)).unwrap();
    let page = settled(&w, |item| item["battery"] == 40.0).await;
    assert_eq!(items(&page)[0]["samples"], 1);
    assert_eq!(samples(&db, &id), [(today, 110)]);

    // Seed four earlier weeks falling one percentage point a day to today's 55 %.
    drop(db);
    w.daemon.take();
    let db = database(&w);
    let resource = Uuid::parse_str(&id).unwrap();
    let key = resource.as_bytes().as_slice();
    let insert = "INSERT INTO battery_samples(resource,day,level) VALUES(?1,?2,?3)";
    for back in 1..30 {
        let level = 110 + 2 * back;
        db.execute(insert, params![key, today - back, level])
            .unwrap();
    }
    drop(db);
    w.restart().await;
    // The fitted level today is 55 %, which leaves 45 days to 10 % (44 after midnight).
    let page = settled(&w, |item| item["status"] == "estimate").await;
    let item = &items(&page)[0];
    let days_left = item["days_left"].as_u64().unwrap();
    assert!((44..=45).contains(&days_left), "{item}");
    assert_eq!(item["samples"], 30);
    assert_eq!(item["battery"], 40.0);
    let path = format!("/api/v1/networks/{NETWORK}/batteries");
    let network = w.get(&path).await;
    assert_eq!(items(&network)[0]["resource_id"], id.as_str());
    let missing = Uuid::new_v4();
    let unknown = format!("{}/api/v1/networks/{missing}/batteries", w.url);
    let response = w
        .client
        .get(unknown)
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // A low battery with a trend keeps its estimate; at the empty level it is due regardless.
    std::fs::write(&attributes, battery_report(30)).unwrap();
    let page = settled(&w, |item| item["battery"] == 15.0).await;
    assert_eq!(items(&page)[0]["status"], "estimate", "{page}");
    assert!(items(&page)[0]["days_left"].as_u64().is_some());
    std::fs::write(&attributes, battery_report(16)).unwrap();
    let page = settled(&w, |item| item["status"] == "replace_soon").await;
    assert_eq!(items(&page)[0]["battery"], 8.0);
    assert!(items(&page)[0]["days_left"].as_u64().is_some());
    let db = database(&w);
    assert_eq!(samples(&db, &id).len(), 30);
}

#[tokio::test]
async fn battery_planner_pages_by_grant_and_drops_forgotten_and_orphaned_history() {
    // The first device reports 20 %, the second 90 %; the third has no battery.
    let mut w = World::start_extra(false, 0, 3, 0, false, &["--battery-levels", "40,180"]).await;
    let resources = w.get("/api/v1/resources").await;
    let low = device(&resources, "0x00124b0000000001");
    let full = device(&resources, "0x00124b0000000002");
    let first = w.get("/api/v1/batteries?limit=1").await;
    assert_eq!(items(&first).len(), 1);
    assert_eq!(items(&first)[0]["resource_id"], low.as_str());
    assert_eq!(items(&first)[0]["status"], "replace_soon");
    let cursor = first["next_cursor"].as_str().unwrap();
    let path = format!("/api/v1/batteries?limit=1&cursor={cursor}");
    let second = w.get(&path).await;
    assert_eq!(items(&second)[0]["resource_id"], full.as_str());
    assert_eq!(items(&second)[0]["status"], "not_enough_history");
    assert!(second["next_cursor"].is_null());
    let db = database(&w);
    assert_eq!(samples(&db, &low).len(), 1);
    assert_eq!(samples(&db, &full).len(), 1);

    // Listings follow the caller's device grants.
    let token = w.grant("battery-viewer", &["read"], &[&full]).await;
    let scoped = planner(&w, &token, "/api/v1/batteries").await;
    assert_eq!(items(&scoped).len(), 1);
    assert_eq!(items(&scoped)[0]["resource_id"], full.as_str());
    let path = format!("/api/v1/networks/{NETWORK}/batteries");
    let network = planner(&w, &token, &path).await;
    assert_eq!(items(&network).len(), 1);

    // Forgetting a device deletes its battery history with its readings.
    let body = super::lifecycle_tests::forget_request(&w, &low, false).await;
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    let id = accepted["operation_id"].as_str().unwrap();
    let op = w.complete(id).await;
    assert_eq!(op["status"], "succeeded");
    for _ in 0..50 {
        if samples(&db, &low).is_empty() {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert!(samples(&db, &low).is_empty());
    assert_eq!(samples(&db, &full).len(), 1);
    let remaining = w.get("/api/v1/batteries").await;
    assert_eq!(items(&remaining).len(), 1);

    // Rows of a device that is no longer in the inventory are deleted at startup.
    drop(db);
    w.daemon.take();
    let db = database(&w);
    let orphan = Uuid::new_v4();
    let insert = "INSERT INTO battery_samples(resource,day,level) VALUES(?1,20000,100)";
    db.execute(insert, [orphan.as_bytes().as_slice()]).unwrap();
    drop(db);
    w.restart().await;
    let db = database(&w);
    assert!(samples(&db, &orphan.to_string()).is_empty());
    assert_eq!(samples(&db, &full).len(), 1);

    // A database from the previous schema gains an empty battery history. The device
    // reports again after the restart, so today's reading may already have joined it.
    drop(db);
    w.daemon.take();
    let db = database(&w);
    let previous = "DROP TABLE battery_samples; PRAGMA user_version=10";
    db.execute_batch(previous).unwrap();
    drop(db);
    w.restart().await;
    let db = database(&w);
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 16);
    drop(db);
    let migrated = w.get("/api/v1/batteries").await;
    assert_eq!(items(&migrated)[0]["resource_id"], full.as_str());
    let counted = items(&migrated)[0]["samples"].as_u64().unwrap();
    assert!(counted <= 1, "{migrated}");
    let today = Utc::now().timestamp().div_euclid(86_400);
    let kept = samples(&database(&w), &full);
    assert!(kept.len() <= 1, "{kept:?}");
    assert!(kept.iter().all(|(day, _)| *day >= today - 1), "{kept:?}");
}
