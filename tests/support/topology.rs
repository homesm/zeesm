use super::*;
use configuration_apply_tests::{accepted, outcome};
async fn map(w: &World, limit: usize) -> Vec<Value> {
    let mut items = vec![];
    let mut cursor = None::<String>;
    loop {
        let path = format!(
            "/api/v1/networks/{NETWORK}/topology?limit={limit}{}",
            cursor
                .as_ref()
                .map(|c| format!("&cursor={c}"))
                .unwrap_or_default()
        );
        let value = w.get(&path).await;
        items.extend(value["items"].as_array().unwrap().iter().cloned());
        cursor = value["next_cursor"].as_str().map(String::from);
        if cursor.is_none() {
            break;
        }
    }
    items
}
#[tokio::test]
async fn topology_scan_pages_observed_links_and_retains_stale_snapshot_across_restart() {
    let mut w = World::start_fixture(false, 0, 50).await;
    assert_eq!(map(&w, 10).await[0]["coverage"], "unobserved");
    let op = execute(&w, "network", NETWORK, "network.map.scan", json!({})).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let records = map(&w, 10).await;
    assert_eq!(records[0]["coverage"], "partial");
    assert_eq!(records[0]["stale"], false);
    assert_eq!(records.iter().filter(|r| r["kind"] == "node").count(), 50);
    assert!(
        records
            .iter()
            .filter(|r| r["kind"] == "node")
            .all(|r| r["name"].is_string() && r.get("components").is_none())
    );
    let edges = records
        .iter()
        .filter(|p| p["kind"] == "neighbors")
        .map(|p| p["observation"]["neighbors"].as_array().unwrap().len())
        .sum::<usize>();
    assert_eq!(edges, 60);
    assert!(
        records
            .iter()
            .filter(|p| p["kind"] == "neighbors")
            .all(|p| p["observation"]["observed_at"].is_string())
    );
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    w.daemon.take();
    w.restart().await;
    let restored = map(&w, 10).await;
    assert_eq!(restored[0]["stale"], true);
    assert_eq!(restored[0]["operation_id"], records[0]["operation_id"]);
    assert_eq!(
        restored
            .iter()
            .filter(|r| r["kind"] == "neighbors")
            .collect::<Vec<_>>(),
        records
            .iter()
            .filter(|r| r["kind"] == "neighbors")
            .collect::<Vec<_>>()
    );
}
#[tokio::test]
async fn topology_partial_node_failures_are_explicit_and_unavailable_scan_does_not_forge_observations()
 {
    let w = World::start_extra(false, 0, 12, 0, false, &["--topology-mode", "partial"]).await;
    let op = execute(&w, "network", NETWORK, "network.map.scan", json!({})).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["failed_pages"], 1);
    assert!(
        map(&w, 250)
            .await
            .iter()
            .any(|r| r["observation"]["error"] == "unreachable")
    );
    let w = World::start_extra(false, 0, 2, 0, false, &["--topology-mode", "unreachable"]).await;
    let op = execute(&w, "network", NETWORK, "network.map.scan", json!({})).await;
    assert_eq!(op["status"], "failed");
    assert_eq!(map(&w, 250).await[0]["coverage"], "unobserved");
}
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
async fn topology_and_inventory_never_take_the_coordinator_for_a_device() {
    // The coordinator lists itself among its devices, and its router names it as its parent.
    let w = World::start_extra(false, 0, 2, 0, false, &["--coordinator-listed"]).await;
    let coordinator = w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_identity"]
        ["coordinator_ieee"]
        .as_str()
        .unwrap()
        .to_owned();
    let devices = vec!["0x00124b0000000001", "0x00124b0000000002"];
    assert_eq!(device_addresses(&w).await, devices);
    let op = execute(&w, "network", NETWORK, "network.map.scan", json!({})).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let records = map(&w, 250).await;
    let router = records
        .iter()
        .find(|r| r["kind"] == "neighbors" && r["observation"]["source_address"] != 0)
        .expect("router page");
    assert_eq!(
        router["observation"]["neighbors"][0]["ieee"], coordinator,
        "{router}"
    );
    assert_eq!(router["observation"]["neighbors"][0]["address"], 0);
    let mut nodes = records
        .iter()
        .filter(|r| r["kind"] == "node")
        .map(|r| r["ieee"].as_str().unwrap())
        .collect::<Vec<_>>();
    nodes.sort();
    assert_eq!(nodes, devices);
    assert_eq!(device_addresses(&w).await, devices);
}
#[tokio::test]
async fn topology_rejects_concurrent_scan_and_stopped_network_never_publishes_inflight_pages() {
    let w = World::start_extra(false, 0, 12, 0, false, &["--topology-mode", "stall"]).await;
    let mut body = request("network", NETWORK, "network.map.scan", json!({}));
    body["timeout_ms"] = json!(30000);
    let receipt = accepted(&w, &body).await;
    let duplicate = w
        .submit(&request("network", NETWORK, "network.map.scan", json!({})))
        .await;
    assert_eq!(duplicate.status(), 409);
    let mut stop = request("network", NETWORK, "network.stop", json!({}));
    stop["timeout_ms"] = json!(2000);
    stop["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    let stopped = accepted(&w, &stop).await;
    let stopped = outcome(&w, stopped["operation_id"].as_str().unwrap()).await;
    assert_eq!(stopped["status"], "succeeded", "{stopped}");
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert!(["cancelled", "unknown"].contains(&op["status"].as_str().unwrap()));
    assert_eq!(map(&w, 250).await[0]["coverage"], "unobserved");
}

#[tokio::test]
async fn topology_permissions_and_frozen_read_preserve_network_boundaries() {
    let mut w = World::start(false).await;
    let (resource, _) = w.component().await;
    let restricted = w
        .grant(
            "device-map-reader",
            &["read", "network.manage"],
            &[&resource],
        )
        .await;
    let reader = w.grant("network-map-reader", &["read"], &[]).await;
    let path = format!("{}/api/v1/networks/{NETWORK}/topology", w.url);
    assert_eq!(
        w.client
            .get(&path)
            .bearer_auth(&restricted)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for token in [&restricted, &reader] {
        assert_eq!(
            w.client
                .post(format!("{}/api/v1/operations", w.url))
                .bearer_auth(token)
                .json(&request("network", NETWORK, "network.map.scan", json!({})))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    assert_eq!(
        w.client
            .get(&path)
            .bearer_auth(&reader)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let first = execute(&w, "network", NETWORK, "network.map.scan", json!({})).await;
    assert_eq!(first["status"], "succeeded");
    let frozen = w
        .get(&format!("/api/v1/networks/{NETWORK}/topology?limit=1"))
        .await;
    let second = execute(&w, "network", NETWORK, "network.map.scan", json!({})).await;
    assert_eq!(second["status"], "succeeded");
    assert_ne!(first["operation_id"], second["operation_id"]);
    let cursor = frozen["next_cursor"].as_str().unwrap();
    let other = Uuid::new_v4();
    let cross = w
        .client
        .get(format!(
            "{}/api/v1/networks/{other}/topology?cursor={cursor}",
            w.url
        ))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_ne!(cross.status(), 200);
    let rest = w
        .get(&format!(
            "/api/v1/networks/{NETWORK}/topology?cursor={cursor}"
        ))
        .await;
    assert_eq!(rest["snapshot_id"], frozen["snapshot_id"]);
    assert_eq!(frozen["items"][0]["operation_id"], first["operation_id"]);
    assert_eq!(
        map(&w, 250).await[0]["operation_id"],
        second["operation_id"]
    );
    for action in ["network.stop", "network.start"] {
        let mut body = request("network", NETWORK, action, json!({}));
        body["expected_revision"] =
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
        body["timeout_ms"] = json!(10000);
        let accepted = accepted(&w, &body).await;
        assert_eq!(
            outcome(&w, accepted["operation_id"].as_str().unwrap()).await["status"],
            "succeeded"
        );
    }
    assert_eq!(map(&w, 250).await[0]["stale"], true);
}

#[tokio::test]
async fn topology_storage_failure_keeps_previous_snapshot_and_does_not_record_success() {
    let w = World::start(false).await;
    let first = execute(&w, "network", NETWORK, "network.map.scan", json!({})).await;
    assert_eq!(first["status"], "succeeded");
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    db.busy_timeout(Wait::from_secs(2)).unwrap();
    db.execute_batch("CREATE TRIGGER reject_map BEFORE UPDATE ON inventory_entries BEGIN SELECT RAISE(ABORT,'test'); END; CREATE TRIGGER reject_map_insert BEFORE INSERT ON inventory_entries BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    db.execute_batch("CREATE TRIGGER reject_map_outcome BEFORE INSERT ON operations WHEN json_extract(NEW.body,'$.action')='network.map.scan' AND json_extract(NEW.body,'$.status')='unknown' BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    let receipt = accepted(
        &w,
        &request("network", NETWORK, "network.map.scan", json!({})),
    )
    .await;
    tokio::time::sleep(Wait::from_millis(300)).await;
    let pending = w
        .get(&format!(
            "/api/v1/operations/{}",
            receipt["operation_id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(pending["status"], "running");
    db.execute_batch("DROP TRIGGER reject_map_outcome").unwrap();
    let failed = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(failed["status"], "unknown", "{failed}");
    assert_eq!(failed["error"]["code"], "topology_storage_failed");
    assert_eq!(map(&w, 250).await[0]["operation_id"], first["operation_id"]);
    db.execute_batch("DROP TRIGGER reject_map; DROP TRIGGER reject_map_insert")
        .unwrap();
    assert_eq!(
        execute(&w, "network", NETWORK, "network.map.scan", json!({})).await["status"],
        "succeeded"
    );
}
