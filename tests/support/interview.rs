#[tokio::test]
async fn native_reinterview_preserves_endpoints_settings_and_durable_operation() {
    let mut w = World::start(false).await;
    let before = w.get("/api/v1/resources").await["items"][0].clone();
    let id = before["id"].as_str().unwrap();
    let mut body = request("resource", id, "device.interview", json!({}));
    body["expected_revision"] = before["revision"].clone();
    body["timeout_ms"] = json!(10000);
    let accepted = w.submit(&body).await;
    let opid = accepted["operation_id"].as_str().unwrap();
    let done = w.complete(opid).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["progress"]["stage"], "complete");
    assert_eq!(done["result"]["descriptor"]["firmware"], "1.2.3");
    assert_eq!(done["result"]["descriptor"]["additional_endpoints"].as_array().unwrap().len(), 1);
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(after["components"], before["components"]);
    assert_eq!(after["name"], before["name"]);
    assert_eq!(after["revision"], before["revision"]);
    assert_eq!(w.submit(&body).await["operation_id"], accepted["operation_id"]);
    let component=after["components"].as_array().unwrap().iter().find(|c| c["key"]=="ep2.output").unwrap();
    assert_eq!(w.execute("component",component["id"].as_str().unwrap(),"switch.set",json!({"on":true})).await["status"],"succeeded");
    w.restart().await;
    assert_eq!(w.get(&format!("/api/v1/operations/{opid}")).await, done);
    assert_eq!(w.get(&format!("/api/v1/resources/{id}")).await["components"], before["components"]);
}

#[tokio::test]
async fn native_reinterview_identity_timeout_preserves_last_valid_descriptor() {
    let w = World::start_extra(false, &["--drop-reinterview-identity"]).await;
    let before = w.get("/api/v1/resources").await["items"][0].clone();
    let id = before["id"].as_str().unwrap();
    let diagnostic = w.get(&format!("/api/v1/resources/{id}/interview")).await;
    let mut body = request("resource", id, "device.interview", json!({}));
    body["expected_revision"] = before["revision"].clone();
    body["timeout_ms"] = json!(1500);
    let start = std::time::Instant::now();
    let accepted = w.submit(&body).await;
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert!(start.elapsed() < Wait::from_secs(5));
    assert_ne!(done["progress"]["stage"], "complete");
    assert_eq!(w.get(&format!("/api/v1/resources/{id}/interview")).await, diagnostic);
    assert_eq!(w.get(&format!("/api/v1/resources/{id}")).await, before);
}
