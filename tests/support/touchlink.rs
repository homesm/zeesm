//! Touchlink on a driver without Inter-PAN frames (the application emulator), and the
//! published contract of the Touchlink actions.
use super::*;

const ACTIONS: [&str; 4] = [
    "network.touchlink.scan",
    "network.touchlink.identify",
    "network.touchlink.reset",
    "network.touchlink.hue_reset",
];
fn body(action: &str, arguments: Value) -> Value {
    let mut body = request("network", NETWORK, action, arguments);
    body["timeout_ms"] = json!(60000);
    body
}

#[tokio::test]
async fn touchlink_is_unavailable_where_the_driver_carries_no_inter_pan_frames() {
    let w = World::start(false).await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["capabilities"]["touchlink"], false, "{network}");
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    for name in ACTIONS {
        let action = actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == name)
            .unwrap_or_else(|| panic!("{name} not listed"));
        assert_eq!(action["available"], false, "{action}");
        assert_eq!(action["unavailable_reason"], "touchlink_unavailable");
        assert_eq!(action["permission"], "network.manage");
    }
    let refused = w.submit(&body("network.touchlink.scan", json!({}))).await;
    assert_eq!(refused.status(), 422);
    let error: Value = refused.json().await.unwrap();
    assert_eq!(error["code"], "touchlink_unavailable", "{error}");
    // Arguments outside the schema are refused before the driver is consulted.
    for (action, arguments) in [
        (
            "network.touchlink.identify",
            json!({"ieee":"0x0017880100abcdef","channel":27}),
        ),
        (
            "network.touchlink.identify",
            json!({"ieee":"0x0017880100abcdef"}),
        ),
        ("network.touchlink.scan", json!({"channel":11})),
    ] {
        let response = w.submit(&body(action, arguments.clone())).await;
        assert_eq!(response.status(), 422, "{action} {arguments}");
        let error: Value = response.json().await.unwrap();
        assert_ne!(
            error["code"], "touchlink_unavailable",
            "{action} {arguments}"
        );
    }
    // Resets must name the network's revision; then the driver refuses them here.
    let mut reset = body(
        "network.touchlink.reset",
        json!({"ieee":"0x0017880100abcdef","channel":20}),
    );
    let unnamed = w.submit(&reset).await;
    assert_eq!(unnamed.status(), 428);
    let error: Value = unnamed.json().await.unwrap();
    assert_eq!(error["code"], "revision_required");
    reset["expected_revision"] = network["revision"].clone();
    let refused = w.submit(&reset).await;
    assert_eq!(refused.status(), 422);
    let error: Value = refused.json().await.unwrap();
    assert_eq!(error["code"], "touchlink_unavailable");
}

#[tokio::test]
async fn the_contract_publishes_the_touchlink_actions_and_their_results() {
    let w = World::start(false).await;
    let schema = w.get("/api/v1/schema").await;
    let actions = schema["x-actions"].as_array().unwrap();
    for name in ACTIONS {
        let action = actions
            .iter()
            .find(|a| a["action"] == name)
            .unwrap_or_else(|| panic!("{name} missing"));
        assert_eq!(action["permission"], "network.manage");
        let reset = matches!(
            name,
            "network.touchlink.reset" | "network.touchlink.hue_reset"
        );
        assert_eq!(action["revision_required"], reset, "{name}");
        // Resets return devices outside the network to factory new.
        assert_eq!(action["dangerous"], reset, "{name}");
    }
    let schemas = &schema["components"]["schemas"];
    for name in [
        "TouchlinkScanResult",
        "TouchlinkIdentifyResult",
        "TouchlinkResetResult",
        "TouchlinkHueResetResult",
    ] {
        assert!(schemas[name]["properties"].is_object(), "{name}");
        assert!(
            schemas["Operation"]["allOf"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| rule["then"]["properties"]["result"]["$ref"]
                    == format!("#/components/schemas/{name}")),
            "{name} has no Operation rule"
        );
    }
    assert_eq!(
        schemas["CoordinatorCapabilities"]["properties"]["touchlink"]["type"],
        "boolean"
    );
    assert_eq!(
        schemas["Arguments.network.touchlink.hue_reset"]["properties"]["serial_numbers"]["maxItems"],
        16
    );
}
