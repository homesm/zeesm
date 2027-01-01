use super::*;

async fn queued(w: &World, kind: &str, id: &str, action: &str, arguments: Value) -> String {
    let mut body = request(kind, id, action, arguments);
    body["timeout_ms"] = json!(10000);
    let response = w.submit(&body).await;
    assert_eq!(response.status(), 202);
    response.json::<Value>().await.unwrap()["operation_id"]
        .as_str()
        .unwrap()
        .into()
}

#[tokio::test]
async fn control_round_robin_preserves_physical_device_fifo_and_network_barriers() {
    let w = World::start_shape(false, 1200, 4, 0, true).await;
    let inventory = w.get("/api/v1/resources").await;
    let is_switch = |c: &Value| {
        c["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "zeesm.switch")
    };
    let composite = inventory["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["components"].as_array().unwrap().len() > 1)
        .unwrap();
    let first = composite["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| is_switch(c))
        .map(|c| c["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(first.len(), 2);
    let other = inventory["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["id"] != composite["id"])
        .flat_map(|r| r["components"].as_array().unwrap())
        .find(|c| is_switch(c))
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let sensor = inventory["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["id"] != composite["id"])
        .flat_map(|r| r["components"].as_array().unwrap())
        .find(|c| !is_switch(c))
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let world = &w;
    let finish = |id: String| async move { super::lifecycle_tests::finish_slow(world, &id).await };
    barrier(&w).await;
    let a1 = queued(&w, "component", first[0], "switch.set", json!({"on":true})).await;
    let a2 = queued(&w, "component", first[1], "switch.set", json!({"on":true})).await;
    let a3 = queued(&w, "component", first[0], "switch.toggle", json!({})).await;
    let b1 = queued(&w, "component", sensor, "device.read", json!({})).await;
    let c1 = queued(&w, "component", other, "switch.set", json!({"on":true})).await;
    // The emulator's independent actuation count proves ordering across physical endpoints.
    assert_eq!(finish(b1).await["result"]["actuations"], 1);
    assert_eq!(
        w.get(&format!("/api/v1/operations/{a2}")).await["status"],
        "queued"
    );
    assert_eq!(finish(c1).await["result"]["actuations"], 2);
    assert_eq!(finish(a2).await["result"]["actuations"], 3);
    assert_eq!(finish(a3).await["result"]["actuations"], 4);
    assert_eq!(finish(a1).await["result"]["actuations"], 1);
    barrier(&w).await;
    let a4 = queued(&w, "component", first[0], "switch.set", json!({"on":true})).await;
    let a5 = queued(&w, "component", first[1], "switch.toggle", json!({})).await;
    let middle = queued(&w, "network", NETWORK, "diagnostics.scan", json!({})).await;
    let b2 = queued(&w, "component", sensor, "device.read", json!({})).await;
    let a6 = queued(&w, "component", first[0], "switch.toggle", json!({})).await;
    assert_eq!(
        finish(middle).await["result"]["actuations"],
        6,
        "network-wide work must remain after earlier device work"
    );
    assert_eq!(
        finish(b2).await["result"]["actuations"],
        6,
        "later independent work cannot cross a management barrier"
    );
    assert_eq!(finish(a6).await["result"]["actuations"], 7);
    assert_eq!(finish(a4).await["result"]["actuations"], 5);
    assert_eq!(finish(a5).await["result"]["actuations"], 6);
}

async fn barrier(w: &World) -> Value {
    let mut body = request("network", NETWORK, "diagnostics.scan", json!({}));
    body["timeout_ms"] = json!(10000);
    let op: Value = w.submit(&body).await.json().await.unwrap();
    for _ in 0..50 {
        let current = w
            .get(&format!(
                "/api/v1/operations/{}",
                op["operation_id"].as_str().unwrap()
            ))
            .await;
        if current["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "transmitted")
        {
            return op;
        }
        tokio::time::sleep(Wait::from_millis(60)).await;
    }
    panic!("barrier not transmitted");
}
async fn rejected(w: &World, body: &Value, message: &str) {
    let response = w.submit(body).await;
    assert_eq!(response.status(), 429);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["code"], "resource_limit");
    assert!(
        error["message"].as_str().unwrap().contains(message),
        "{error}"
    );
}
#[tokio::test]
async fn queue_budget_counts_physical_devices_across_endpoints_and_management_before_durable_admission()
 {
    let w = World::start_shape(false, 3000, 2, 0, true).await;
    let inventory = w.get("/api/v1/resources").await;
    let resource = inventory["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["components"].as_array().unwrap().len() > 1)
        .unwrap();
    let ids = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["id"] == "zeesm.switch")
        })
        .map(|c| c["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 2);
    let mut scene = request(
        "network",
        NETWORK,
        "scene.store",
        json!({"name":"quota scene","execution":"host","values":[{"component_id":ids[0],"values":{"on":true}}]}),
    );
    scene["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    let created: Value = w.submit(&scene).await.json().await.unwrap();
    let created = w.complete(created["operation_id"].as_str().unwrap()).await;
    let scene_id = created["result"]["scene_id"].as_str().unwrap();
    let busy = barrier(&w).await;
    let mut accepted = Vec::new();
    for i in 0..16 {
        let mut body = request("component", ids[i % 2], "switch.toggle", json!({}));
        body["timeout_ms"] = json!(1000);
        let response = w.submit(&body).await;
        assert_eq!(response.status(), 202, "slot {i}");
        accepted.push((body, response.json::<Value>().await.unwrap()));
    }
    let extra = request("component", ids[1], "switch.toggle", json!({}));
    rejected(&w, &extra, "device command limit").await;
    // Idempotency does not acquire another reservation at saturation.
    assert_eq!(
        w.submit(&accepted[0].0)
            .await
            .json::<Value>()
            .await
            .unwrap()["operation_id"],
        accepted[0].1["operation_id"]
    );
    let mut group = request(
        "network",
        NETWORK,
        "group.create",
        json!({"name":"quota probe","zigbee_group_id":71,"members":ids}),
    );
    group["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    rejected(&w, &group, "device command limit").await;
    let mut binding = request(
        "network",
        NETWORK,
        "binding.set",
        json!({"source":ids[0],"cluster":6,"destination":{"kind":"network","id":NETWORK}}),
    );
    binding["expected_revision"] = group["expected_revision"].clone();
    rejected(&w, &binding, "device command limit").await;
    let mut recall = request("scene", scene_id, "scene.recall", json!({}));
    recall["expected_revision"] =
        w.get(&format!("/api/v1/scenes/{scene_id}")).await["revision"].clone();
    rejected(&w, &recall, "device command limit").await;
    assert!(
        w.get("/api/v1/groups").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        w.get("/api/v1/bindings").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let other = inventory["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] != resource["id"])
        .unwrap()["components"][0]["id"]
        .as_str()
        .unwrap();
    let mut unrelated = request("component", other, "device.read", json!({}));
    unrelated["timeout_ms"] = json!(1000);
    assert_eq!(
        w.submit(&unrelated).await.status(),
        202,
        "one device cannot spend another device's slots"
    );
    super::lifecycle_tests::finish_slow(&w, busy["operation_id"].as_str().unwrap()).await;
    for (_, op) in accepted {
        assert_eq!(
            w.get(&format!(
                "/api/v1/operations/{}",
                op["operation_id"].as_str().unwrap()
            ))
            .await["status"],
            "expired"
        );
    }
    tokio::time::sleep(Wait::from_millis(200)).await;
    let mut retry = extra;
    retry["timeout_ms"] = json!(5000);
    let response = w.submit(&retry).await;
    assert_eq!(
        response.status(),
        202,
        "discarding expired work must free reservations"
    );
    let accepted: Value = response.json().await.unwrap();
    let done =
        super::lifecycle_tests::finish_slow(&w, accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded");
    assert_eq!(done["result"]["actuations"], 1);
}
#[tokio::test]
async fn queue_byte_budget_bounds_expanded_group_work_and_releases_failed_admission() {
    let w = World::start_fixture(false, 3000, 64).await;
    let members = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r["components"].as_array().unwrap())
        .filter(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["id"] == "zeesm.switch")
        })
        .map(|c| c["id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(members.len(), 32);
    let revision = w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    let mut group = request(
        "network",
        NETWORK,
        "group.create",
        json!({"name":"allocation probe","zigbee_group_id":71,"members":members}),
    );
    group["expected_revision"] = revision;
    group["timeout_ms"] = json!(1000);
    // Failed SQLite admission must return every byte/device reservation.
    let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_queue BEFORE INSERT ON operations BEGIN SELECT RAISE(ABORT,'queue failure injection'); END;").unwrap();
    for _ in 0..12 {
        assert_eq!(w.submit(&group).await.status(), 503);
    }
    conn.execute_batch("DROP TRIGGER reject_queue;").unwrap();
    drop(conn);
    let busy = barrier(&w).await;
    let mut accepted = Vec::new();
    for index in 0..16 {
        group["request_id"] = json!(Uuid::new_v4());
        group["arguments"]["zigbee_group_id"] = json!(71 + index);
        let response = w.submit(&group).await;
        if response.status() == 429 {
            let error: Value = response.json().await.unwrap();
            assert!(
                error["message"].as_str().unwrap().contains("byte budget"),
                "{error}"
            );
            break;
        }
        assert_eq!(response.status(), 202);
        accepted.push(response.json::<Value>().await.unwrap());
    }
    assert!(
        (2..16).contains(&accepted.len()),
        "expanded data must hit byte capacity before the per-device or 128-item cap"
    );
    assert_eq!(
        w.get("/api/v1/groups").await["items"]
            .as_array()
            .unwrap()
            .len(),
        accepted.len()
    );
    super::lifecycle_tests::finish_slow(&w, busy["operation_id"].as_str().unwrap()).await;
    tokio::time::sleep(Wait::from_millis(200)).await;
    for op in accepted {
        assert_eq!(
            w.get(&format!(
                "/api/v1/operations/{}",
                op["operation_id"].as_str().unwrap()
            ))
            .await["status"],
            "expired"
        );
    }
    group["request_id"] = json!(Uuid::new_v4());
    group["arguments"]["zigbee_group_id"] = json!(170);
    group["timeout_ms"] = json!(5000);
    let response = w.submit(&group).await;
    assert_eq!(
        response.status(),
        202,
        "expired work releases radio byte budget"
    );
    let accepted: Value = response.json().await.unwrap();
    let done =
        super::lifecycle_tests::finish_slow(&w, accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded");
}
