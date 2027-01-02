use super::*;
use configuration_apply_tests::{accepted, outcome};

async fn post(w: &World, path: &str, token: &str, body: &Value) -> (u16, Value) {
    let response = w
        .client
        .post(format!("{}{path}", w.url))
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}
async fn removal(w: &World, arguments: Value) -> Value {
    let mut body = request("network", NETWORK, "network.remove", arguments);
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    body["timeout_ms"] = json!(30000);
    body
}
fn database(w: &World) -> rusqlite::Connection {
    rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap()
}
fn count(db: &rusqlite::Connection, sql: &str) -> i64 {
    db.query_row(sql, [NETWORK], |r| r.get(0)).unwrap()
}

#[tokio::test]
async fn network_removal_needs_a_stopped_network_and_configuration_scope_then_deletes_it_completely()
 {
    let mut w = World::start(false).await;
    // Removal edits saved settings: network management alone is not enough.
    let operator = w.grant("operator", &["read", "network.manage"], &[]).await;
    let (status, denied) = post(
        &w,
        "/api/v1/operations",
        &operator,
        &removal(&w, json!({})).await,
    )
    .await;
    assert_eq!(status, 403, "{denied}");

    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    let offered = actions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "network.remove")
        .cloned()
        .unwrap();
    assert_eq!(offered["available"], false, "{offered}");
    assert_eq!(offered["unavailable_reason"], "network_stop_required");

    let response = w.submit(&removal(&w, json!({})).await).await;
    assert_eq!(response.status(), 409);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "network_stop_required"
    );

    let mut stop = request("network", NETWORK, "network.stop", json!({}));
    stop["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    stop["timeout_ms"] = json!(12000);
    let stopped = outcome(
        &w,
        accepted(&w, &stop).await["operation_id"].as_str().unwrap(),
    )
    .await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    let db = database(&w);
    if count(
        &db,
        "SELECT count(*) FROM coordinator_checkpoints WHERE network=?1",
    ) == 0
    {
        let mut snapshot = request("network", NETWORK, "network.backup", json!({}));
        snapshot["expected_revision"] =
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
        snapshot["timeout_ms"] = json!(30000);
        let saved = outcome(
            &w,
            accepted(&w, &snapshot).await["operation_id"]
                .as_str()
                .unwrap(),
        )
        .await;
        assert_eq!(saved["status"], "succeeded", "{saved}");
    }
    assert!(
        count(
            &db,
            "SELECT count(*) FROM coordinator_checkpoints WHERE network=?1"
        ) > 0
    );
    // An encrypted export: removal without kept backups expires it at once, and the gateway
    // must still start afterwards.
    let key = zeesm::backup_archive::generate_identity();
    let mut export = request(
        "network",
        NETWORK,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    );
    export["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    export["timeout_ms"] = json!(30000);
    let exported = outcome(
        &w,
        accepted(&w, &export).await["operation_id"]
            .as_str()
            .unwrap(),
    )
    .await;
    assert_eq!(exported["status"], "succeeded", "{exported}");
    let export_id = exported["operation_id"].as_str().unwrap().to_owned();
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    assert!(
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "network.remove" && a["available"] == true)
    );

    let body = removal(&w, json!({"keep_backups":false})).await;
    let receipt = accepted(&w, &body).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["removed"]["devices"], 2, "{op}");
    assert_eq!(op["result"]["radio_changed"], false);
    assert_eq!(op["result"]["encrypted_exports_kept"], false);

    let missing = w
        .client
        .get(format!("{}/api/v1/networks/{NETWORK}", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
    assert_eq!(w.get("/api/v1/resources").await["items"], json!([]));
    assert!(
        !std::fs::read_to_string(&w.config)
            .unwrap()
            .contains(NETWORK)
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM coordinator_checkpoints WHERE network=?1"
        ),
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM inventory_entries WHERE instr(key,?1)>0 OR instr(body,?1)>0"
        ),
        0,
        "no inventory record may still name the removed network"
    );
    let (created, expires): (i64, i64) = db
        .query_row(
            "SELECT created_at,expires_at FROM artifacts WHERE id=?1",
            [&export_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        expires > created && expires <= Utc::now().timestamp() + 1,
        "{created} {expires}"
    );
    // A repeated removal under a new request finds nothing to remove.
    let mut again = body.clone();
    again["request_id"] = json!(Uuid::new_v4());
    assert_eq!(w.submit(&again).await.status(), 404);

    // Durable: a restart starts without the network or its devices.
    drop(db);
    w.launch().await;
    assert_eq!(w.get("/api/v1/networks").await["items"], json!([]));
    assert_eq!(w.get("/api/v1/resources").await["items"], json!([]));
    assert_eq!(
        w.get(&format!(
            "/api/v1/operations/{}",
            op["operation_id"].as_str().unwrap()
        ))
        .await["status"],
        "succeeded"
    );
}
