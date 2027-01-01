use super::*;

/// The coordinator's answers to the emulated Zigbee 4.0 device's trust-center checks, as the
/// emulator records them: cluster, APS encryption and the ZCL frame.
async fn answers(path: &std::path::Path) -> Vec<String> {
    for _ in 0..100 {
        let lines = std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect::<Vec<_>>();
        if lines.len() >= 2 {
            return lines;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("the trust-center checks were not answered");
}

#[tokio::test]
async fn zigbee_4_devices_get_their_trust_center_checks_answered_and_report_their_stack_revision() {
    let temp = tempfile::tempdir().unwrap();
    let audit = temp.path().join("zigbee4-audit");
    let w = World::start_extra(false, &["--zigbee4-device", audit.to_str().unwrap()]).await;
    let lines = answers(&audit).await;
    // Keep Alive: a Read Attributes Response with the base (10 minutes, uint8) and the
    // jitter (300 s, uint16), APS-encrypted as BDB 3.1 requires.
    assert!(
        lines.contains(&"0025 encrypted=true 185101000000200a010000212c01".to_owned()),
        "{lines:?}"
    );
    // Check-in: a Check-in Response without fast polling, secured like the check-in.
    assert!(
        lines.contains(&"0020 encrypted=true 115200000000".to_owned()),
        "{lines:?}"
    );
    let resources = w.get("/api/v1/resources").await;
    let id = resources["items"][0]["id"].as_str().unwrap();
    let interview = w.get(&format!("/api/v1/resources/{id}/interview")).await;
    assert_eq!(
        interview["descriptor"]["node"],
        json!({"logical_type":1,"manufacturer_code":0x1234,"stack_revision":23}),
        "{interview}"
    );
}
