//! Green Power on the host stack: the RCP emulator's light proxies for a switch
//! (src/bin/fixtures/green_power.rs). The coordinator hears the switch's frames itself and
//! checks their MIC on the host; the light tunnels its own notifications. Each press becomes
//! one button event; duplicates, a wrong MIC and replays (also after a restart) do not.
use super::*;
use crate::gp_stream as stream;

fn audit(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
fn actions(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|e| {
            e["data"]["parameters"]["action"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}
async fn switch(w: &World) -> Value {
    for _ in 0..400 {
        let resources = w.get("resources").await;
        if let Some(found) = resources["items"].as_array().unwrap().iter().find(|r| {
            r["model"] == "GreenPower_2"
                && r["components"].as_array().is_some_and(|c| !c.is_empty())
        }) {
            return found.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "the switch was not commissioned: {}",
        w.get("resources").await
    );
}

#[tokio::test]
async fn host_stack_green_power_switch_commissions_presses_and_leaves() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("green-power.jsonl");
    let mut w = World::start_with("light", &["--green-power", path.to_str().unwrap()]).await;
    let created = w
        .execute(
            "network",
            NETWORK,
            "network.create",
            json!({"channel":15,"pan_id":4242}),
        )
        .await;
    assert_eq!(created["status"], "succeeded", "{created}");
    assert_eq!(
        w.execute("network", NETWORK, "network.start", json!({}))
            .await["status"],
        "succeeded"
    );
    w.wait_state("ready").await;
    let open = json!({"seconds":120});
    assert_eq!(
        w.execute("network", NETWORK, "network.permit_join", open.clone())
            .await["status"],
        "succeeded"
    );
    w.devices(1).await;
    // The light joined after the first commissioning broadcast; opening again reaches it.
    assert_eq!(
        w.execute("network", NETWORK, "network.permit_join", open)
            .await["status"],
        "succeeded"
    );
    let switch = switch(&w).await;
    let id = switch["id"].as_str().unwrap().to_owned();
    assert_eq!(switch["name"], "EnOcean Pushbutton transmitter module");
    assert_eq!(switch["profile_id"], "standard.green_power");
    // The pairing crosses the air to the light after the sink stored the switch.
    let mut pairings = vec![];
    for _ in 0..100 {
        pairings = audit(&path)
            .into_iter()
            .filter(|r| r["pairing"] == "add")
            .collect();
        if !pairings.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(pairings.len(), 1, "{pairings:?}");
    assert_eq!(pairings[0]["key_matches"], true);
    assert_eq!(pairings[0]["counter"], 100);
    let mut socket = stream::connect(&w.url, &w.token).await;
    stream::subscribe(&mut socket, json!({"filter":{"kinds":["event"]}})).await;
    let close = json!({"seconds":0});
    assert_eq!(
        w.execute("network", NETWORK, "network.permit_join", close.clone())
            .await["status"],
        "succeeded"
    );
    let events = stream::events(&mut socket, 3).await;
    assert_eq!(
        actions(&events),
        ["press_1", "release_1", "press_energy_bar"]
    );
    for event in &events {
        assert_eq!(event["data"]["resource_id"], id.as_str());
    }
    assert_eq!(
        w.execute("network", NETWORK, "network.permit_join", close.clone())
            .await["status"],
        "succeeded"
    );
    assert_eq!(actions(&stream::events(&mut socket, 1).await), ["press_4"]);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let table = w
        .directory
        .path()
        .join("data/green-power")
        .join(format!("{NETWORK}.json"));
    let stored: Value = serde_json::from_slice(&std::fs::read(&table).unwrap()).unwrap();
    assert_eq!(stored["devices"][0]["counter"], 105);
    // After a restart the stored counter still refuses the replay.
    w.restart("stopped").await;
    assert_eq!(
        w.execute("network", NETWORK, "network.start", json!({}))
            .await["status"],
        "succeeded"
    );
    w.wait_state("ready").await;
    let mut socket = stream::connect(&w.url, &w.token).await;
    stream::subscribe(&mut socket, json!({"filter":{"kinds":["event"]}})).await;
    assert_eq!(
        w.execute("network", NETWORK, "network.permit_join", close)
            .await["status"],
        "succeeded"
    );
    assert_eq!(actions(&stream::events(&mut socket, 1).await), ["press_3"]);
    // A leave needs the resource revision.
    let body = json!({"request_id":Uuid::new_v4(),
        "admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
        "target":{"kind":"resource","id":id},"action":"device.leave","arguments":{},
        "timeout_ms":15000,"expected_revision":w.get(&format!("resources/{id}")).await["revision"]});
    let receipt: Value = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&w.token)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut leave = Value::Null;
    for _ in 0..200 {
        leave = w
            .get(&format!(
                "operations/{}",
                receipt["operation_id"].as_str().unwrap()
            ))
            .await;
        if !matches!(leave["status"].as_str(), Some("queued" | "running")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(leave["status"], "succeeded", "{leave}");
    assert_eq!(audit(&path).last().unwrap()["pairing"], "remove");
}
