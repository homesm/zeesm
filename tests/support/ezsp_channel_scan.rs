use super::*;

async fn scan(w: &World, arguments: Value) -> Value {
    let mut r = request("network", NETWORK, "network.channel.scan", arguments);
    r["timeout_ms"] = json!(15000);
    let accepted = w.submit(&r).await;
    w.complete(accepted["operation_id"].as_str().unwrap()).await
}
async fn availability(w: &World) -> Value {
    w.get(&format!(
        "/api/v1/actions?target_kind=network&target_id={NETWORK}"
    ))
    .await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "network.channel.scan")
        .cloned()
        .unwrap()
}
async fn stop(w: &World) {
    let mut r = request("network", NETWORK, "network.stop", json!({}));
    r["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    r["timeout_ms"] = json!(60000);
    let accepted = w.submit(&r).await;
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
}
fn check(result: &Value, current: Value) {
    let channels = result["channels"].as_array().unwrap();
    assert_eq!(channels.len(), 16, "{result}");
    assert!(
        channels
            .iter()
            .all(|c| c["rssi_dbm"].is_i64() && c["energy"].is_u64()),
        "{result}"
    );
    assert_eq!(channels[4]["rssi_dbm"], -84);
    assert_eq!(channels[6]["level"], "busy");
    // Channel 26 is quietest, but 25 is nearly as quiet and preferred.
    assert_eq!(result["recommended_channel"], 25, "{result}");
    assert_eq!(result["reason"], "preferred");
    assert_eq!(result["current_channel"], current);
    assert_eq!(result["source"], "ezsp");
}

#[tokio::test]
async fn ember_energy_scan_runs_live_and_stopped_and_advises_a_channel() {
    for version in ["13", "14"] {
        let w = World::start_extra(false, &["--protocol-version", version]).await;
        let action = availability(&w).await;
        assert_eq!(action["available"], true, "{action}");
        assert_eq!(action["running_network"], true);
        let refused = w
            .client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&w.token)
            .json(&request(
                "network",
                NETWORK,
                "network.channel.scan",
                json!({"duration":9}),
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), 422);
        let done = scan(&w, json!({"duration":2})).await;
        assert_eq!(done["status"], "succeeded", "{version}: {done}");
        assert_eq!(done["result"]["duration"], 2);
        check(&done["result"], json!(15));
        // The radio stays attached and serving the network after a live scan.
        let resources = w.get("/api/v1/resources").await;
        let output = component(&resources["items"][0], "output");
        assert_eq!(
            w.execute("component", output, "switch.set", json!({"on":true}))
                .await["status"],
            "succeeded"
        );
        stop(&w).await;
        let action = availability(&w).await;
        assert_eq!(action["available"], true, "{action}");
        assert_eq!(action["running_network"], false);
        let done = scan(&w, json!({})).await;
        assert_eq!(done["status"], "succeeded", "{version}: {done}");
        assert_eq!(done["progress"]["stage"], "scanned");
        assert_eq!(done["evidence"][0]["source"], "coordinator_energy_scan");
        check(&done["result"], Value::Null);
        assert_eq!(
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
            "stopped"
        );
    }
}

#[tokio::test]
async fn ember_energy_scan_repeats_skipped_channels_and_reports_refusal() {
    let w = World::start_extra(false, &["--scan-mode", "partial"]).await;
    let done = scan(&w, json!({})).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    check(&done["result"], json!(15));

    let w = World::start_extra(false, &["--scan-mode", "reject"]).await;
    let done = scan(&w, json!({})).await;
    assert_eq!(done["status"], "failed", "{done}");
    stop(&w).await;
    let done = scan(&w, json!({})).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert_eq!(done["error"]["code"], "channel_scan_failed");
    // A failed stopped scan leaves the network free to start.
    let mut r = request("network", NETWORK, "network.start", json!({}));
    r["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    r["timeout_ms"] = json!(60000);
    let accepted = w.submit(&r).await;
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
}
