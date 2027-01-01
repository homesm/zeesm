use super::*;

async fn signal(w: &World, id: &str) -> Value {
    w.get(&format!("/api/v1/resources/{id}/signal")).await
}
fn offers_identify(actions: &Value) -> bool {
    actions["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["action"] == "device.identify")
}

#[tokio::test]
async fn reports_record_last_heard_and_link_quality_and_identify_reaches_the_device() {
    let files = tempfile::tempdir().unwrap();
    let attributes = files.path().join("attributes.json");
    let w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &[
            "--extra-clusters",
            "0003",
            "--attribute-file",
            attributes.to_str().unwrap(),
        ],
    )
    .await;
    let resources = w.get("/api/v1/resources").await;
    let id = |ieee: &str| {
        resources["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["external_ids"]["ieee"] == ieee)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let identifiable = id("0x00124b0000000001");
    let plain = id("0x00124b0000000002");

    // Values the coordinator held at attach are not frames heard from the device.
    let before = signal(&w, &identifiable).await;
    assert_eq!(before["last_heard_at"], Value::Null, "{before}");
    assert_eq!(before["lqi"], Value::Null, "{before}");
    assert_eq!(before["rssi"], Value::Null, "{before}");
    assert_eq!(before["quality"], "unknown", "{before}");
    assert_eq!(before["path"], "last_hop", "{before}");
    assert_eq!(
        before["reported_by_backend"],
        json!({"lqi":true,"rssi":true}),
        "{before}"
    );

    // One report from the device carries the emulator's last-hop reception.
    std::fs::write(
        &attributes,
        r#"[{"endpoint":1,"cluster":6,"attribute":0,"value":true}]"#,
    )
    .unwrap();
    let mut heard = Value::Null;
    for _ in 0..100 {
        heard = signal(&w, &identifiable).await;
        if !heard["last_heard_at"].is_null() {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(heard["lqi"], 200, "{heard}");
    assert_eq!(heard["rssi"], -51, "{heard}");
    assert_eq!(heard["quality"], "exceptional", "{heard}");
    let at = heard["last_heard_at"].as_str().unwrap();
    let at = chrono::DateTime::parse_from_rfc3339(at).unwrap();
    assert!(
        (Utc::now() - at.with_timezone(&Utc)).num_seconds() < 30,
        "{heard}"
    );
    // The other device has not been heard; reading the signal sent nothing to it.
    assert_eq!(signal(&w, &plain).await["last_heard_at"], Value::Null);

    // Identify is offered only where the interview found an Identify server cluster.
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=resource&target_id={identifiable}"
        ))
        .await;
    assert!(offers_identify(&actions), "{actions}");
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=resource&target_id={plain}"
        ))
        .await;
    assert!(!offers_identify(&actions), "{actions}");
    let refused = w
        .submit(&request("resource", &plain, "device.identify", json!({})))
        .await;
    assert_eq!(refused.status(), 422);
    for arguments in [json!({"identify_time":61}), json!({"seconds":5})] {
        let body = request("resource", &identifiable, "device.identify", arguments);
        let refused = w.submit(&body).await;
        assert!(
            matches!(refused.status().as_u16(), 400 | 422),
            "{}",
            refused.status()
        );
    }
    let op = execute(&w, "resource", &identifiable, "device.identify", json!({})).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["payload_hex"], "0a00", "{op}");
    let op = execute(
        &w,
        "resource",
        &identifiable,
        "device.identify",
        json!({"identify_time":3}),
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    // The emulated device recorded both requests on its Identify endpoint.
    let scan = execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await;
    assert_eq!(scan["result"]["identify_requests"], 2, "{scan}");
    assert_eq!(
        scan["result"]["last_identify"],
        json!({"ieee":"0x00124b0000000001","endpoint":1,"identify_time":3}),
        "{scan}"
    );
}
