use super::*;

pub(super) async fn networks_ready(w: &World, expected: usize) {
    for _ in 0..150 {
        if w.get("/api/v1/health").await["networks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["state"] == "ready")
            .count()
            == expected
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("expected {expected} ready networks");
}
fn switch(resource: &Value) -> &str {
    resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cap| cap["commands"].get("switch.toggle").is_some())
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
}
pub(super) async fn start_four(report_rate: u32) -> (World, Vec<String>, Vec<Process>) {
    let mut w = World::start_extra(
        false,
        0,
        200,
        report_rate,
        false,
        &["--workload", "twelve-properties"],
    )
    .await;
    w.daemon.take();
    let original = std::fs::read_to_string(&w.config).unwrap();
    let mut config = original;
    let mut networks = vec![NETWORK.to_string()];
    let mut emulators = vec![];
    for index in 1..4 {
        let id = Uuid::new_v4().to_string();
        let radio_port = port();
        config.push_str(&format!("\n[[networks]]\nid=\"{id}\"\nname=\"Network {index}\"\nbackend=\"emulator\"\ntransport=\"tcp:127.0.0.1:{radio_port}\"\nmode=\"attach\"\n"));
        emulators.push(Process(
            Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"))
                .args([
                    "--listen",
                    &format!("127.0.0.1:{radio_port}"),
                    "--network-id",
                    &id,
                    "--devices",
                    "200",
                    "--workload",
                    "twelve-properties",
                    "--reports-per-second",
                    &report_rate.to_string(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        ));
        networks.push(id);
    }
    std::fs::write(&w.config, config).unwrap();
    w.restart().await;
    networks_ready(&w, 4).await;
    (w, networks, emulators)
}
#[tokio::test]
async fn four_networks_with_two_hundred_devices_isolate_same_ieees_commands_outages_and_restart() {
    let (mut w, networks, mut emulators) = start_four(50).await;
    let resources = mixed_workload_tests::all(&w, "resources").await;
    assert_eq!(resources.len(), 800);
    let mut selected = vec![];
    for network in &networks {
        let mut devices = resources
            .iter()
            .filter(|r| r["network_id"] == *network)
            .collect::<Vec<_>>();
        assert_eq!(devices.len(), 200);
        devices.sort_by_key(|r| r["external_ids"]["ieee"].as_str().unwrap());
        selected.push(devices[0]);
    }
    assert!(
        selected
            .iter()
            .all(|r| r["external_ids"]["ieee"] == selected[0]["external_ids"]["ieee"])
    );
    assert_eq!(
        selected
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        4
    );
    let mut retries = vec![];
    for (network, resource) in networks.iter().zip(&selected) {
        let request = request("component", switch(resource), "switch.toggle", json!({}));
        let response = w.submit(&request).await;
        assert_eq!(response.status(), 202);
        let accepted: Value = response.json().await.unwrap();
        assert_eq!(
            w.complete(accepted["operation_id"].as_str().unwrap()).await["status"],
            "succeeded"
        );
        assert_eq!(
            execute(&w, "network", network, "diagnostics.scan", json!({})).await["result"]["actuations"],
            1
        );
        retries.push((request, accepted["operation_id"].clone()));
    }
    emulators[0].0.kill().unwrap();
    emulators[0].0.wait().unwrap();
    networks_ready(&w, 3).await;
    let offline = selected[1]["id"].as_str().unwrap();
    assert_eq!(
        w.get(&format!("/api/v1/resources/{offline}")).await["availability"],
        "unavailable"
    );
    assert!(
        w.get(&format!("/api/v1/resources/{offline}/state")).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["observation"]["stale"] == true)
    );
    assert_eq!(
        execute(
            &w,
            "component",
            switch(selected[2]),
            "switch.toggle",
            json!({})
        )
        .await["status"],
        "succeeded"
    );
    assert_eq!(
        execute(&w, "network", &networks[2], "diagnostics.scan", json!({})).await["result"]["actuations"],
        2
    );
    w.restart().await;
    networks_ready(&w, 3).await;
    let restored = mixed_workload_tests::all(&w, "resources").await;
    assert_eq!(restored.len(), 800);
    for resource in &resources {
        let current = restored.iter().find(|r| r["id"] == resource["id"]).unwrap();
        assert_eq!(current["components"], resource["components"]);
        assert_eq!(current["network_id"], resource["network_id"]);
    }
    for (body, operation) in retries {
        let response = w.submit(&body).await;
        assert_eq!(response.status(), 202);
        assert_eq!(
            response.json::<Value>().await.unwrap()["operation_id"],
            operation
        );
    }
    for index in [0, 2, 3] {
        assert_eq!(
            execute(
                &w,
                "network",
                &networks[index],
                "diagnostics.scan",
                json!({})
            )
            .await["result"]["actuations"],
            if index == 2 { 2 } else { 1 }
        );
    }
}
