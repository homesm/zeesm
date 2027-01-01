use super::*;
/// The IEEE addresses of the inventory's devices, sorted.
async fn device_addresses(w: &World) -> Vec<String> {
    let mut addresses: Vec<String> = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["external_ids"]["ieee"].as_str().unwrap().to_owned())
        .collect();
    addresses.sort();
    addresses
}
#[tokio::test]
async fn native_topology_reads_coordinator_neighbor_table_without_inventing_device_routes() {
    let w = World::start(false).await;
    let paired = device_addresses(&w).await;
    let op = w
        .execute("network", NETWORK, "network.map.scan", json!({}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["links_observed"], 1, "{op}");
    let map = w.get(&format!("/api/v1/networks/{NETWORK}/topology")).await;
    let observation = &map["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["kind"] == "neighbors")
        .unwrap()["observation"];
    let identity = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(
        observation["source_ieee"],
        identity["coordinator_identity"]["coordinator_ieee"]
    );
    assert_eq!(observation["source_address"], 0);
    assert_eq!(observation["neighbors"][0]["ieee"], "0x00124b0000000001");
    assert_eq!(observation["neighbors"][0]["device_type"], 2);
    assert_eq!(observation["neighbors"][0]["lqi"], 201);
    // Reading the coordinator's own table never makes the coordinator a device: the inventory
    // keeps exactly the paired devices for a while after the scan.
    let coordinator = identity["coordinator_identity"]["coordinator_ieee"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!paired.contains(&coordinator), "{paired:?}");
    let watched = tokio::time::Instant::now() + tokio::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < watched {
        assert_eq!(
            device_addresses(&w).await,
            paired,
            "coordinator {coordinator}"
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
    }
}
