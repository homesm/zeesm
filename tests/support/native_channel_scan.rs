//! Energy scan through a native driver, shared by the ZNP and XBee gateway tests.
use super::*;
pub struct Spec {
    pub source: &'static str,
    /// The driver reports received signal strength (dBm) rather than energy values.
    pub rssi: bool,
    /// The driver can scan with its network stopped.
    pub stopped: bool,
    /// The scan length the driver actually uses for the default request.
    pub duration: u8,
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
fn scan_request() -> Value {
    let mut r = request("network", NETWORK, "network.channel.scan", json!({}));
    r["timeout_ms"] = json!(15000);
    r
}
fn check(spec: &Spec, result: &Value, current: Value) {
    let channels = result["channels"].as_array().unwrap();
    assert_eq!(channels.len(), 16, "{result}");
    assert_eq!(result["source"], spec.source);
    assert_eq!(result["duration"], spec.duration);
    assert_eq!(channels[0]["rssi_dbm"].is_i64(), spec.rssi, "{result}");
    assert_eq!(channels[6]["level"], "busy", "{result}");
    assert_eq!(result["recommended_channel"], 25, "{result}");
    assert_eq!(result["reason"], "preferred");
    assert_eq!(result["current_channel"], current);
}

#[tokio::test]
async fn native_energy_scan_runs_on_the_running_network_and_reports_stopped_support() {
    let spec = &super::SCAN;
    let w = World::start(false).await;
    let action = availability(&w).await;
    assert_eq!(action["available"], true, "{action}");
    let accepted = w.submit(&scan_request()).await;
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    check(spec, &done["result"], json!(15));
    let mut stop = request("network", NETWORK, "network.stop", json!({}));
    stop["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    stop["timeout_ms"] = json!(60000);
    let accepted = w.submit(&stop).await;
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let action = availability(&w).await;
    if spec.stopped {
        assert_eq!(action["available"], true, "{action}");
        let accepted = w.submit(&scan_request()).await;
        let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
        assert_eq!(done["status"], "succeeded", "{done}");
        check(spec, &done["result"], Value::Null);
    } else {
        assert_eq!(action["available"], false, "{action}");
        assert_eq!(action["unavailable_reason"], "network_start_required");
        let refused = w
            .client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&w.token)
            .json(&scan_request())
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), 409);
        let body: Value = refused.json().await.unwrap();
        assert_eq!(body["code"], "network_start_required", "{body}");
    }
}
