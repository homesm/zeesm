use super::*;

#[tokio::test]
async fn cold_operation_history_preserves_evidence_scopes_retry_pagination_and_restart() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let client_token = w
        .grant("operator", &["read", "control"], &[&resource])
        .await;
    let original_token = w.token.clone();
    w.token = client_token.clone();
    let first = request("component", &component, "switch.toggle", json!({}));
    let receipt: Value = w.submit(&first).await.json().await.unwrap();
    let id = receipt["operation_id"].as_str().unwrap();
    let original = w.complete(id).await;
    assert_eq!(original["status"], "succeeded");
    assert!(
        original["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "observed_state")
    );
    for index in 0..64 {
        assert_eq!(
            execute(
                &w,
                "component",
                &component,
                "switch.set",
                json!({"on":index%2==0})
            )
            .await["status"],
            "succeeded"
        );
        tokio::time::sleep(Wait::from_millis(150)).await;
    }
    assert_eq!(w.get(&format!("/api/v1/operations/{id}")).await, original);
    let retry: Value = w.submit(&first).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], id);
    let mut conflict = first.clone();
    conflict["action"] = json!("switch.set");
    conflict["arguments"] = json!({"on":true});
    assert_eq!(w.submit(&conflict).await.status(), 409);
    let frozen = w.get("/api/v1/operations?limit=1").await;
    let snapshot = frozen["snapshot_id"].clone();
    let at = frozen["at"].clone();
    let after = execute(&w, "component", &component, "switch.toggle", json!({})).await;
    let mut items = frozen["items"].as_array().unwrap().clone();
    let mut cursor = frozen["next_cursor"].as_str().map(String::from);
    while let Some(next) = cursor {
        tokio::time::sleep(Wait::from_millis(150)).await;
        let page = w
            .get(&format!("/api/v1/operations?limit=25&cursor={next}"))
            .await;
        assert_eq!(page["snapshot_id"], snapshot);
        assert_eq!(page["at"], at);
        items.extend(page["items"].as_array().unwrap().iter().cloned());
        cursor = page["next_cursor"].as_str().map(String::from);
    }
    assert_eq!(items.len(), 65);
    assert!(items.iter().any(|o| o == &original));
    assert!(
        !items
            .iter()
            .any(|o| o["operation_id"] == after["operation_id"])
    );
    w.token = original_token.clone();
    // The same request UUID belongs to an independent principal namespace.
    let other: Value = w.submit(&first).await.json().await.unwrap();
    assert_ne!(other["operation_id"], id);
    w.complete(other["operation_id"].as_str().unwrap()).await;
    w.token = client_token.clone();
    assert_eq!(
        w.client
            .get(format!(
                "{}/api/v1/operations/{}",
                w.url,
                other["operation_id"].as_str().unwrap()
            ))
            .bearer_auth(&client_token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    w.restart().await;
    // A restarted gateway keeps finished operations only as compact index entries: reads,
    // identical retries and conflicting reuse of a request ID are answered from SQLite.
    assert_eq!(w.get(&format!("/api/v1/operations/{id}")).await, original);
    assert_eq!(
        w.submit(&first).await.json::<Value>().await.unwrap()["operation_id"],
        id
    );
    let mut reused = conflict.clone();
    reused["admit_before"] = json!(
        (Utc::now() + Duration::seconds(30)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    let refused = w.submit(&reused).await;
    assert_eq!(refused.status(), 409);
    assert_eq!(
        refused.json::<Value>().await.unwrap()["code"],
        "idempotency_conflict"
    );
    let scoped = mixed_workload_tests::all(&w, "operations").await;
    assert_eq!(scoped.len(), 66);
    w.token = original_token;
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        67
    );
}

#[tokio::test]
async fn cold_operation_read_failure_returns_error_without_replaying_or_hiding_inventory() {
    let w = World::start(false).await;
    let (_, component) = w.component().await;
    let body = request("component", &component, "switch.toggle", json!({}));
    let receipt: Value = w.submit(&body).await.json().await.unwrap();
    let id = receipt["operation_id"].as_str().unwrap();
    w.complete(id).await;
    let connection = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    connection
        .execute("DELETE FROM operations WHERE id=?1", [id])
        .unwrap();
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/operations/{id}", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    assert_eq!(w.get("/api/v1/health").await["storage"], "unavailable");
    assert_eq!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let retry: Value = w.submit(&body).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], id);
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        1
    );
}
