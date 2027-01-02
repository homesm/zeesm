use super::*;

/// What the emulated mesh received: router broadcasts, router unicasts and the
/// coordinator's own window.
async fn observed(w: &World) -> Value {
    let scan = execute(w, "network", NETWORK, "diagnostics.scan", json!({})).await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    let mut pairing = scan["result"]["pairing"].clone();
    pairing["coordinator"] = scan["result"]["permit_join_seconds"].clone();
    pairing
}
async fn pair(w: &World, arguments: Value) -> Value {
    execute(w, "network", NETWORK, "network.permit_join", arguments).await
}
/// Submit a router window that admission must refuse; returns the error message.
async fn refused(w: &World, via: Value) -> String {
    let body = request(
        "network",
        NETWORK,
        "network.permit_join",
        json!({"seconds":60,"via":via}),
    );
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 422);
    let error: Value = response.json().await.unwrap();
    error["message"].as_str().unwrap().to_owned()
}
/// Network Start and Stop can take longer than an ordinary command.
async fn settle(w: &World, id: &str) -> Value {
    for _ in 0..250 {
        let op = w.get(&format!("/api/v1/operations/{id}")).await;
        if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
            return op;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    panic!("network operation did not settle")
}
fn device(resources: &Value, ieee: &str) -> String {
    resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["external_ids"]["ieee"] == ieee)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn pairing_opens_the_whole_network_or_one_router_and_refuses_unsuitable_routers() {
    // The first device reports a battery; the second and third are mains-powered.
    let mut w = World::start_extra(false, 0, 3, 0, false, &["--extra-clusters", "0001"]).await;
    let resources = w.get("/api/v1/resources").await;
    let battery = device(&resources, "0x00124b0000000001");
    let sensor = device(&resources, "0x00124b0000000002");
    let plug = device(&resources, "0x00124b0000000003");
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["capabilities"]["permit_join_via_router"], true);

    // The whole network: the coordinator's window and a broadcast to every router.
    let open = pair(&w, json!({"seconds":60})).await;
    assert_eq!(open["status"], "succeeded", "{open}");
    assert_eq!(open["result"]["scope"], "network");
    assert!(open["result"].get("via").is_none());
    let mesh = observed(&w).await;
    assert_eq!(mesh["broadcasts"], json!([60]));
    assert_eq!(mesh["coordinator"], 60);
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert!(network["permit_join_until"].is_string());
    assert_eq!(network["permit_join_scope"], "network");
    assert!(network["permit_join_via"].is_null());

    // One router: the open window closes everywhere, the coordinator stays closed and only
    // the router's window opens.
    let through = pair(&w, json!({"seconds":90,"via":plug})).await;
    assert_eq!(through["status"], "succeeded", "{through}");
    assert_eq!(through["result"]["scope"], "router");
    assert_eq!(through["result"]["via"], plug);
    let mesh = observed(&w).await;
    assert_eq!(mesh["broadcasts"], json!([60, 0]));
    assert_eq!(mesh["routers"], json!({"0x00124b0000000003": 90}));
    assert_eq!(mesh["coordinator"], 0);
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["permit_join_scope"], "router");
    assert_eq!(network["permit_join_via"], plug);

    // Unsuitable routers are refused before any radio traffic.
    assert!(refused(&w, json!(battery)).await.contains("batteries"));
    assert!(refused(&w, json!(Uuid::new_v4())).await.contains("unknown"));
    let response = w
        .submit(&request(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60,"via":"Hall plug"}),
        ))
        .await;
    assert_eq!(response.status(), 422);
    let scan = execute(&w, "network", NETWORK, "network.map.scan", json!({})).await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    // The emulated map shows the second and third devices as end devices.
    for id in [&sensor, &plug] {
        assert!(refused(&w, json!(id)).await.contains("end device"));
    }
    assert_eq!(
        observed(&w).await["routers"],
        json!({"0x00124b0000000003": 90})
    );

    // Closing always closes the coordinator and every router.
    let close = pair(&w, json!({"seconds":0})).await;
    assert_eq!(close["status"], "succeeded", "{close}");
    assert_eq!(close["result"]["scope"], "network");
    assert!(close["result"]["permit_join_until"].is_null());
    let mesh = observed(&w).await;
    assert_eq!(mesh["broadcasts"], json!([60, 0, 0]));
    assert_eq!(mesh["routers"], json!({}));
    assert_eq!(mesh["coordinator"], 0);
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert!(network["permit_join_until"].is_null());
    assert!(network["permit_join_scope"].is_null() && network["permit_join_via"].is_null());

    // A device of another network is refused.
    w.daemon.take();
    let original = std::fs::read_to_string(&w.config).unwrap();
    let other = Uuid::new_v4().to_string();
    let radio_port = port();
    let mut config = original;
    config.push_str(&format!("\n[[networks]]\nid=\"{other}\"\nname=\"Workshop network\"\nbackend=\"emulator\"\ntransport=\"tcp:127.0.0.1:{radio_port}\"\nmode=\"attach\"\n"));
    std::fs::write(&w.config, config).unwrap();
    let _workshop = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"))
            .args([
                "--listen",
                &format!("127.0.0.1:{radio_port}"),
                "--network-id",
                &other,
                "--devices",
                "1",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    w.restart().await;
    multiple_network_tests::networks_ready(&w, 2).await;
    let resources = w.get("/api/v1/resources").await;
    let foreign = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["network_id"] == other.as_str())
        .unwrap()["id"]
        .clone();
    assert!(refused(&w, foreign).await.contains("another network"));
}

#[tokio::test]
async fn stopping_a_network_closes_a_router_window_everywhere() {
    let w = World::start(false).await;
    let resources = w.get("/api/v1/resources").await;
    let router = device(&resources, "0x00124b0000000001");
    let through = pair(&w, json!({"seconds":120,"via":router})).await;
    assert_eq!(through["status"], "succeeded", "{through}");
    let mut stop = request("network", NETWORK, "network.stop", json!({}));
    stop["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    stop["timeout_ms"] = json!(12000);
    let accepted: Value = w.submit(&stop).await.json().await.unwrap();
    let stopped = settle(&w, accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    assert_eq!(stopped["result"]["pairing_closed"], true);
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert!(network["permit_join_until"].is_null());
    assert!(network["permit_join_scope"].is_null() && network["permit_join_via"].is_null());
    let mut start = request("network", NETWORK, "network.start", json!({}));
    start["expected_revision"] = network["revision"].clone();
    start["timeout_ms"] = json!(12000);
    let accepted: Value = w.submit(&start).await.json().await.unwrap();
    let started = settle(&w, accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    multiple_network_tests::networks_ready(&w, 1).await;
    // The stop closed the router's window with a broadcast to every router.
    let mesh = observed(&w).await;
    assert_eq!(mesh["broadcasts"], json!([0]));
    assert_eq!(mesh["routers"], json!({}));
    assert_eq!(mesh["coordinator"], 0);
}
