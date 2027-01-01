use super::backup_export_tests::{run, stop};
use super::*;

fn scan(arguments: Value) -> Value {
    let mut body = request("network", NETWORK, "network.channel.scan", arguments);
    body["timeout_ms"] = json!(10000);
    body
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

#[tokio::test]
async fn emulator_channel_scan_advises_a_channel_and_needs_a_running_network() {
    let w = World::start(false).await;
    let action = availability(&w).await;
    assert_eq!(action["available"], true, "{action}");
    assert_eq!(action["running_network"], true);
    assert_eq!(action["permission"], "network.manage");
    for invalid in [
        json!({"duration":0}),
        json!({"duration":6}),
        json!({"channel":15}),
    ] {
        assert_eq!(w.submit(&scan(invalid)).await.status(), 422);
    }
    let done = run(&w, &scan(json!({"duration":2}))).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let result = &done["result"];
    assert_eq!(result["source"], "emulator");
    assert_eq!(result["duration"], 2);
    assert_eq!(result["current_channel"], 15);
    assert_eq!(result["channels"].as_array().unwrap().len(), 16);
    assert_eq!(result["channels"][0]["rssi_dbm"], Value::Null);
    assert_eq!(result["recommended_channel"], 25, "{result}");
    assert_eq!(result["reason"], "preferred");
    assert_eq!(result["recommended_level"], "quiet");
    assert_eq!(result["alternatives"].as_array().unwrap().len(), 2);
    // The scan result is retained with the operation history, nothing else changes.
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["channel"], 15);
    let saved = w
        .get(&format!(
            "/api/v1/operations/{}",
            done["operation_id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(saved["result"]["recommended_channel"], 25);

    stop(&w).await;
    let action = availability(&w).await;
    assert_eq!(action["available"], false, "{action}");
    assert_eq!(action["unavailable_reason"], "network_start_required");
    let refused = w.submit(&scan(json!({}))).await;
    assert_eq!(refused.status(), 409);
    let body: Value = refused.json().await.unwrap();
    assert_eq!(body["code"], "network_start_required", "{body}");
}
