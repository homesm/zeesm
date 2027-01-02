use super::*;

#[tokio::test]
async fn emulator_channel_change_persists_and_survives_restart() {
    let mut w = World::start(false).await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["channel"], 15);
    assert_eq!(network["capabilities"]["channel_management"], true);
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    assert!(
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "network.channel.set"),
        "{actions}"
    );
    let mut invalid = request(
        "network",
        NETWORK,
        "network.channel.set",
        json!({"channel":27}),
    );
    invalid["expected_revision"] = network["revision"].clone();
    // Arguments are checked before anything is admitted.
    assert_eq!(w.submit(&invalid).await.status(), 422);
    let mut body = request(
        "network",
        NETWORK,
        "network.channel.set",
        json!({"channel":25}),
    );
    body["expected_revision"] = network["revision"].clone();
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    let done = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["previous_channel"], 15);
    assert_eq!(done["result"]["channel"], 25);
    assert_eq!(done["result"]["nwk_update_id"], 1);
    let changed = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(changed["channel"], 25);
    assert_ne!(changed["revision"], network["revision"]);
    // The coordinator readback, not only the stored record, carries the channel across restart.
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["channel"],
        25
    );
}
