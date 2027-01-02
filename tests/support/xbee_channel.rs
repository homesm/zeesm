use super::*;

#[tokio::test]
async fn xbee_channel_change_broadcasts_restricts_scan_channels_and_reports_failures() {
    for (mode, status) in [
        ("normal", "succeeded"),
        ("reject", "failed"),
        ("ignore", "unknown"),
    ] {
        let mut w = World::start_extra(false, &["--channel-mode", mode]).await;
        let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        assert_eq!(network["channel"], 15);
        assert_eq!(network["capabilities"]["channel_management"], true);
        let mut body = request(
            "network",
            NETWORK,
            "network.channel.set",
            json!({"channel":20}),
        );
        body["expected_revision"] = network["revision"].clone();
        body["timeout_ms"] = json!(12000);
        let accepted = w.submit(&body).await;
        let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
        assert_eq!(done["status"], status, "{mode}: {done}");
        let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        if mode == "normal" {
            assert_eq!(done["result"]["previous_channel"], 15);
            assert_eq!(done["result"]["channel"], 20);
            assert!(done["result"]["nwk_update_id"].is_null());
            assert_eq!(done["result"]["broadcasts"], 5);
            assert!(done["result"]["rejoin_impact"].is_string());
            assert_eq!(network["channel"], 20);
            // The coordinator reports the new channel after reattachment.
            w.restart().await;
            assert_eq!(
                w.get(&format!("/api/v1/networks/{NETWORK}")).await["channel"],
                20
            );
            assert_eq!(
                w.get(&format!(
                    "/api/v1/operations/{}",
                    accepted["operation_id"].as_str().unwrap()
                ))
                .await["status"],
                "succeeded"
            );
        } else {
            assert_eq!(network["channel"], 15, "{mode}: {network}");
        }
    }
}
