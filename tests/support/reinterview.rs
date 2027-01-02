use super::*;

#[tokio::test]
async fn reinterview_checks_revision_scope_conflict_and_preserves_settings() {
    let mut w = World::start_options(false, 500).await;
    let (id, _) = w.component().await;
    let mut before = w.get(&format!("/api/v1/resources/{id}")).await;
    let mut body = request("resource", &id, "device.interview", json!({}));
    assert_eq!(w.submit(&body).await.status(), 428);
    body["expected_revision"] = json!("0");
    assert_eq!(w.submit(&body).await.status(), 409);
    body["expected_revision"] = before["revision"].clone();
    let read = w.grant("interview-read-only", &["read"], &[&id]).await;
    for _ in 0..100 {
        if w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"] == "ready" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    before = w.get(&format!("/api/v1/resources/{id}")).await;
    body["expected_revision"] = before["revision"].clone();
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(read)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    let mut duplicate = body.clone();
    duplicate["request_id"] = json!(Uuid::new_v4());
    let rejected = w.submit(&duplicate).await;
    assert_eq!(rejected.status(), 409);
    assert_eq!(
        rejected.json::<Value>().await.unwrap()["code"],
        "operation_conflict"
    );
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(
        done["progress"],
        json!({"stage":"complete","completed":1,"total":1})
    );
    assert_eq!(w.get(&format!("/api/v1/resources/{id}")).await, before);
    w.restart().await;
    assert_eq!(
        w.get(&format!(
            "/api/v1/operations/{}",
            done["operation_id"].as_str().unwrap()
        ))
        .await,
        done
    );
    assert_eq!(
        w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],
        done["operation_id"]
    );
}

#[tokio::test]
async fn reinterview_rejects_malformed_or_foreign_identity_without_mutation() {
    for mode in ["wrong-device", "invalid"] {
        let w = World::start_extra(false, 0, 2, 0, false, &["--interview-result-mode", mode]).await;
        let (id, _) = w.component().await;
        let before = w.get(&format!("/api/v1/resources/{id}/interview")).await;
        let mut body = request("resource", &id, "device.interview", json!({}));
        body["expected_revision"] =
            w.get(&format!("/api/v1/resources/{id}")).await["revision"].clone();
        let accepted: Value = w.submit(&body).await.json().await.unwrap();
        let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
        assert_eq!(done["status"], "failed", "{done}");
        assert_eq!(done["error"]["code"], "invalid_coordinator_reply");
        assert_eq!(
            w.get(&format!("/api/v1/resources/{id}/interview")).await,
            before
        );
    }
}

#[tokio::test]
async fn reinterview_rebuild_removes_and_lists_records_using_vanished_parts() {
    let w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--interview-result-mode", "changed"],
    )
    .await;
    let (id, component) = w.component().await;
    let before = w.get(&format!("/api/v1/resources/{id}")).await;
    let group = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Interview protection","zigbee_group_id":91,"members":[component]}),
    )
    .await;
    assert_eq!(group["status"], "succeeded", "{group}");
    let gid = group["result"]["group_id"].as_str().unwrap().to_owned();
    let mut body = request("resource", &id, "device.interview", json!({}));
    body["expected_revision"] = before["revision"].clone();
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(
        done["result"]["removed"],
        json!([{"kind":"group","id":gid,"name":"Interview protection"}])
    );
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(after["id"], before["id"]);
    assert_eq!(after["name"], before["name"]);
    assert_ne!(after["components"], before["components"]);
    assert!(
        !after["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == component.as_str())
    );
    // The group stays; only the vanished member is removed.
    let kept = w.get(&format!("/api/v1/groups/{gid}")).await;
    assert_eq!(kept["members"], json!([]), "{kept}");
    let diagnostics = w.get(&format!("/api/v1/resources/{id}/interview")).await;
    assert_eq!(diagnostics["last_outcome"]["applied"], true);
    assert_eq!(
        diagnostics["last_outcome"]["removed"],
        done["result"]["removed"]
    );
    let state = w.get(&format!("/api/v1/resources/{id}/state")).await;
    assert!(
        state["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| !v["path"].as_str().unwrap().starts_with(&component))
    );
}

#[tokio::test]
async fn reinterview_names_identified_devices_until_someone_renames_them() {
    let w = World::start_extra(
        false,
        0,
        1,
        0,
        false,
        &["--identity", "LUMI:lumi.vibration.agl01"],
    )
    .await;
    let joined = w.get("/api/v1/resources").await["items"][0].clone();
    let id = joined["id"].as_str().unwrap().to_owned();
    assert_eq!(joined["model"], "lumi.vibration.agl01");
    assert_eq!(joined["name"], "Aqara Vibration sensor T1", "{joined}");
    assert!(joined.get("custom_name").is_none(), "{joined}");
    let mut rename = request(
        "resource",
        &id,
        "device.rename",
        json!({"name": "Garden gate"}),
    );
    rename["expected_revision"] = joined["revision"].clone();
    let accepted: Value = w.submit(&rename).await.json().await.unwrap();
    let renamed = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(renamed["status"], "succeeded", "{renamed}");
    let before = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(before["custom_name"], true);
    let mut body = request("resource", &id, "device.interview", json!({}));
    body["expected_revision"] = before["revision"].clone();
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(after["name"], "Garden gate");
    assert_eq!(after["custom_name"], true);
}
